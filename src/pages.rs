//! Turns server responses into the content of each page. Runs on worker threads.
//!
//! A page loads in two steps. `load` fetches only what the page can't be drawn without, in as
//! few round trips as possible. `enrich` then adds the extras (other albums by the artist,
//! biography, popular songs), which can be slow because the server may ask Last.fm for them.

use serde::{Deserialize, Serialize};

use crate::controller::{Route, count, length};
use crate::subsonic::{Album, AlbumList, ApiResult, Artist, Client, Playlist, Song};
use crate::ui;

mod stats;
pub(crate) mod december;
mod outside_search;
use outside_search::{OutsideSearch, begin_outside, search_update};
pub(crate) use outside_search::{carry_search_changes, same_search_slots};
pub(crate) use nexus_core::nexus::events::lookback::StatsData;
pub(crate) use nexus_core::nexus::events::stats::PERIODS as STATS_PERIODS;

pub(crate) struct StatsInput<'a> {
    pub data: &'a StatsData,
    pub calendar: Option<nexus_core::nexus::events::habits::Calendar<'a>>,
}

pub(crate) fn stats_page(
    period: usize, first: Option<u64>, status: &str,
    data: Option<StatsInput<'_>>, playlists: &[Playlist],
) -> PageData {
    if let Some(input) = data {
        let index = crate::search::current();
        let mut page = stats::project(period, input.data, index.as_deref().map(|index| &index.library), playlists, input.calendar);
        if !status.is_empty() {
            page.notice = if page.notice.is_empty() { status.into() } else { format!("{status} {}", page.notice) };
        }
        return page;
    }
    // H1: nothing to show until the person has answered, which they can do from here.
    if status == nexus_core::nexus::client::words::HELD_STATS {
        return PageData {
            notice: status.into(), notice_action: nexus_core::nexus::client::words::HELD_ANSWER.into(), ..stats::blank(period, first)
        };
    }
    PageData { empty: status.into(), ..stats::blank(period, first) }
}

/// Albums fetched per request in the library grid.
pub const GRID_PAGE: u32 = 60;

/// Sort orders offered on the Albums page, in display order.
pub const ALBUM_SORTS: [(&str, AlbumList); 7] = [
    ("Recently added", AlbumList::Newest),
    ("A to Z", AlbumList::AlphabeticalByName),
    ("By artist", AlbumList::AlphabeticalByArtist),
    ("Recently played", AlbumList::Recent),
    ("Most played", AlbumList::Frequent),
    ("Newest releases", AlbumList::ByYearDescending),
    ("Liked", AlbumList::Starred),
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub enum Kind {
    #[default]
    Album,
    Artist,
    Playlist,
    Genre,
    /// A list of songs the app puts together from what's been played.
    Mix,
    /// An album that isn't in the library, which could be asked for.
    Request,
    /// An artist as the wider world knows them, whether or not the library has their music.
    OutsideArtist,
}

impl Kind {
    pub fn from_ui(kind: ui::CardKind) -> Kind {
        match kind {
            ui::CardKind::Album => Kind::Album,
            ui::CardKind::Artist => Kind::Artist,
            ui::CardKind::Playlist => Kind::Playlist,
            ui::CardKind::Genre => Kind::Genre,
            ui::CardKind::Mix => Kind::Mix,
            ui::CardKind::Request => Kind::Request,
            ui::CardKind::OutsideArtist => Kind::OutsideArtist,
        }
    }

    fn to_ui(self) -> ui::CardKind {
        match self {
            Kind::Album => ui::CardKind::Album,
            Kind::Artist => ui::CardKind::Artist,
            Kind::Playlist => ui::CardKind::Playlist,
            Kind::Genre => ui::CardKind::Genre,
            Kind::Mix => ui::CardKind::Mix,
            Kind::Request => ui::CardKind::Request,
            Kind::OutsideArtist => ui::CardKind::OutsideArtist,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CardData {
    pub kind: Kind,
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub cover: String,
}

impl CardData {
    pub fn album(album: &Album) -> CardData {
        CardData {
            kind: Kind::Album,
            id: album.id.clone(),
            title: album.name.clone(),
            subtitle: album.artist_label().to_string(),
            cover: album.cover_art.clone(),
        }
    }

    /// An album on its artist's page, where the year says more than repeating the name.
    fn album_by_year(album: &Album) -> CardData {
        let kind = release_kind(album);
        let subtitle =
            if album.year > 0 { format!("{}, {kind}", album.year) } else { kind.to_string() };
        CardData { subtitle, ..CardData::album(album) }
    }

    pub fn artist(artist: &Artist) -> CardData {
        CardData {
            kind: Kind::Artist,
            id: artist.id.clone(),
            title: artist.name.clone(),
            subtitle: "Artist".into(),
            cover: artist.cover_art.clone(),
        }
    }

    pub fn to_ui(&self) -> ui::Card {
        ui::Card {
            kind: self.kind.to_ui(),
            requested: false,
            id: self.id.as_str().into(),
            title: self.title.as_str().into(),
            subtitle: self.subtitle.as_str().into(),
            cover: self.cover.as_str().into(),
        }
    }
}

/// A song that isn't in the library, which could be had by asking for the album it's on.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OfferData {
    /// The album it's on: Lidarr's name for it, and its title.
    pub album: String,
    pub album_title: String,
    pub title: String,
    pub artist: String,
    /// The first artist credited: Lidarr's name for them, and what they're called.
    pub artist_id: String,
    pub artist_name: String,
    /// Restore a song-derived album's label after a cancellation.
    #[serde(skip)]
    pub year: String,
    /// E.g. "…Something to Be • 2005".
    pub about: String,
    pub cover: String,
    pub seconds: u32,
    pub requested: bool,
    /// "EP" or "Single" when that's what it's on; empty for an album.
    pub kind: String,
    /// Set when it's a song the library has, suggested for a playlist: the song's id. The
    /// album and artist ids are then the library's, and `requested` means it's been added.
    pub song: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ShelfData {
    pub title: String,
    pub route: String,
    pub wrap: bool,
    pub cards: Vec<CardData>,
}

/// What the header's play button starts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub enum PlaySource {
    /// The songs listed on the page.
    #[default]
    Songs,
    /// Every song on these albums, fetched when asked.
    Albums(Vec<String>),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PageData {
    pub label: String,
    pub title: String,
    pub subtitle: String,
    pub subtitle_route: String,
    pub meta: String,
    /// Figures across the top of the page: each a number and what it counts.
    pub stats: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stats_note: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stats_first_lead: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stats_first_title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stats_first_artist: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stats_first_time: String,
    // Local to this read. Keep listening history out of page caches and pins.
    #[serde(skip)]
    pub stats_habits: Vec<nexus_core::nexus::events::habits::HabitChart>,
    #[serde(skip)]
    pub stats_habits_note: String,
    #[serde(skip)]
    pub(crate) december: Option<Box<december::Content>>,
    pub about: String,
    pub cover: String,
    pub cover_round: bool,
    pub liked_songs: bool,
    pub can_play: bool,
    pub has_menu: bool,
    /// Made from the copy of the library on this PC, not asked of the server: there's no
    /// call to keep a copy of it on disk as well.
    #[serde(skip)]
    pub local: bool,
    /// Something that went wrong on this page, and the name of what can be done about it.
    #[serde(default)]
    pub notice: String,
    #[serde(default)]
    pub notice_action: String,
    /// A second thing that can be done about it.
    #[serde(default)]
    pub notice_other: String,
    /// The API parameter and id used to like this page's subject, e.g. `("albumId", id)`.
    pub star: Option<(String, String)>,
    pub starred: bool,
    pub songs: Vec<Song>,
    /// Something to say beside each of `songs` (how often it was played), where there is.
    pub song_notes: Vec<String>,
    /// Finer choices under the page's chosen chip, as (name, what choosing it leads to), and
    /// which of them this page is.
    pub filters: Vec<(String, usize)>,
    pub filter: usize,
    pub tracks_title: String,
    pub show_album: bool,
    pub show_cover: bool,
    pub show_number: bool,
    /// Number rows by the files' track numbers instead of list position.
    pub album_numbers: bool,
    pub disc_sections: bool,
    pub shelves: Vec<ShelfData>,
    /// Shelves that go above the songs instead of below them.
    pub lead: Vec<ShelfData>,
    /// The label of a button beside the title, if the page has something to offer.
    pub action: String,
    /// On the Requests page: Lidarr's number for the album on each row.
    pub request_ids: Vec<i64>,
    /// And what the album is: its MusicBrainz id and its artist, to forget the note of it
    /// once it's taken off the list. (Not among what the pins compare: the old code that
    /// recorded them had no such thing.)
    #[serde(skip)]
    pub request_albums: Vec<(String, String)>,
    /// The number of the verified Requests connection that supplied the rows.
    #[serde(skip)]
    pub request_connection: u64,
    #[serde(skip)]
    pub request_page: bool,
    /// Music that isn't in the library: the section's heading, songs that could be asked
    /// for, and the shelves beneath them.
    #[serde(skip)]
    pub(crate) outside_search: Option<OutsideSearch>,
    /// Only on the view. Never write matched text into a page or song cache.
    #[serde(skip)]
    pub(crate) lyric_matches: std::collections::HashMap<String, String>,
    pub offers_title: String,
    pub offers_note: String,
    /// What's beyond the library couldn't all be looked up (core's `Outside.failed`): the
    /// note says so and "Try again" is offered. Such a page is never kept as fresh.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub offers_retry: bool,
    /// What the songs among them are headed, if not "Songs".
    pub offers_heading: String,
    /// That section goes at the top of the page, not the foot.
    pub offers_first: bool,
    /// Where "Show all" (or `tracks_action`, if set) beside the songs leads, and the
    /// same for the songs that aren't in the library.
    pub tracks_route: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub tracks_action: String,
    pub offers_route: String,
    pub offers: Vec<OfferData>,
    pub tail: Vec<ShelfData>,
    pub tiles: Vec<CardData>,
    pub grid: Vec<CardData>,
    /// The list to keep fetching from as the grid scrolls; `None` once it's all loaded.
    pub more: Option<AlbumList>,
    pub sorts: Vec<String>,
    pub sort: usize,
    pub empty: String,
    /// Name shown in the queue for what's playing from this page.
    pub context: String,
    pub play: PlaySource,
    /// Set on playlist pages, so rows can be removed.
    pub playlist: Option<Playlist>,
    /// The subject's artist, for the extras fetched by `enrich`.
    pub artist_id: String,
    /// Only the header is known so far; the rest is still on its way.
    #[serde(skip)]
    pub pending: bool,
}

/// A page to draw the instant something is clicked, from what the clicked item already says.
pub fn hint(kind: Kind, title: &str, subtitle: &str, cover: &str) -> Option<PageData> {
    if title.is_empty() {
        return None;
    }
    let (label, round) = match kind {
        Kind::Album | Kind::Request => ("Album", false),
        Kind::Artist | Kind::OutsideArtist => ("Artist", true),
        Kind::Playlist => ("Playlist", false),
        Kind::Genre | Kind::Mix => return None,
    };
    Some(PageData {
        label: label.into(),
        title: title.into(),
        subtitle: subtitle.into(),
        cover: cover.into(),
        cover_round: round,
        show_album: !matches!(kind, Kind::Album | Kind::Request),
        show_cover: !matches!(kind, Kind::Album | Kind::Request),
        show_number: true,
        pending: true,
        ..Default::default()
    })
}

pub fn load(client: &Client, route: &Route) -> ApiResult<PageData> {
    load_with_downloads(client, route, &[])
}

pub fn load_with_downloads(client: &Client, route: &Route, downloads: &[Song]) -> ApiResult<PageData> {
    match route {
        Route::Home => home(client),
        Route::Search(query) => search(client, query),
        Route::Album(id) => album(client, id),
        Route::Artist(id) => artist_with_downloads(client, id, downloads),
        Route::ArtistSongs(id) => Ok(artist_songs_with_downloads(client, id, downloads)),
        Route::Playlist(id) => playlist(client, id),
        Route::Liked => liked(client),
        Route::Songs => Ok(all_songs()),
        Route::Radio => radio(client),
        Route::Mix(id) => Ok(mix(id)),
        // (With a connection the page has reads of its own, `Controller::read_asked_for`.)
        Route::Requests => Ok(requests_off("Requests")),
        Route::Stats(period) => Ok(stats::blank(*period, None)),
        Route::December { .. } => Ok(PageData::default()),
        Route::OutsideArtist(id) => Ok(outside_artist(id)),
        Route::OutsideAlbum(id) => Ok(outside_album(id)),
        Route::Albums(sort) => albums(client, *sort),
        Route::Artists => artists(client),
        Route::Genres => genres(client),
        Route::Genre(name) => genre(client, name),
        Route::Settings | Route::Lyrics | Route::NowPlaying | Route::Downloads | Route::Import => {
            Ok(PageData::default())
        }
    }
}

/// Fetches a page's extras. Returns `None` when the route has none.
/// `publish` is handed the page whenever more of it is known before the whole is.
/// `wanted` says whether a search is still wanted (`search_wanted`); other pages ignore it.
pub fn enrich(client: &Client, route: &Route, page: &PageData, publish: &mut dyn FnMut(PageData), wanted: &crate::requests::Wanted) -> Option<PageData> {
    match route {
        Route::Search(query) if !query.is_empty() => search_extras(query, page, publish, wanted),
        Route::Album(id) => album_extras(client, id, page),
        Route::Home => home_extras(client, page),
        Route::Artist(id) => artist_extras(client, id, page, publish),
        Route::OutsideArtist(id) => outside_artist_extras(id, page),
        Route::Playlist(_) => playlist_extras(client, page),
        _ => None,
    }
}

fn greeting() -> &'static str {
    use chrono::Timelike;
    match crate::local_time::now().hour() {
        5..=11 => "Good morning",
        12..=17 => "Good afternoon",
        _ => "Good evening",
    }
}

fn shelf(title: &str, route: &str, albums: &[Album]) -> Option<ShelfData> {
    (!albums.is_empty()).then(|| ShelfData {
        title: title.into(),
        route: route.into(),
        wrap: false,
        cards: albums.iter().map(CardData::album).collect(),
    })
}

/// Text as it's compared: folded, with runs of spaces closed up.
fn plain(text: &str) -> String {
    crate::search::fold(text).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Which page is on screen and the newest fetch of each search's words, readable from every
/// thread: a search's lookups give up waiting for the server's turn once nobody wants them
/// (W25), and only the newest fetch of some words keeps its page.
pub(crate) struct Searches {
    /// The generation of the page on screen, and its cache key.
    shown: (u64, String),
    /// For each search's words (cache key), the generation of its newest fetch.
    newest: std::collections::BTreeMap<String, u64>,
}

impl Searches {
    pub(crate) const fn new() -> Self {
        Self { shown: (0, String::new()), newest: std::collections::BTreeMap::new() }
    }

    pub(crate) fn shown(&mut self, generation: u64, key: &str) {
        self.shown = (generation, key.to_owned());
    }

    pub(crate) fn started(&mut self, key: &str, generation: u64) {
        self.newest.insert(key.to_owned(), generation);
    }

    pub(crate) fn finished(&mut self, key: &str, generation: u64) {
        if self.newest.get(key) == Some(&generation) {
            self.newest.remove(key);
        }
    }

    /// The newest fetch of those words: only it keeps its page.
    pub(crate) fn newest(&self, key: &str, generation: u64) -> bool {
        self.newest.get(key) == Some(&generation)
    }

    /// Its page is on screen, or the same words are and it is their newest fetch.
    pub(crate) fn wanted(&self, generation: u64, key: &str) -> bool {
        // Finishing or expiring a search also fences late deliveries from
        // that very generation, even if the window never navigated away.
        self.shown.1 == key && self.newest(key, generation)
    }
}

pub(crate) static SEARCHES: std::sync::Mutex<Searches> = std::sync::Mutex::new(Searches::new());

/// Whether it is still the latest unfinished fetch of this query.
pub(crate) fn search_current(key: &str, generation: u64) -> bool {
    SEARCHES.lock().is_ok_and(|searches| searches.newest(key, generation))
}

/// Whether the search fetched as `generation` for the words `key` is still wanted.
pub(crate) fn search_wanted(generation: u64, key: &str) -> bool {
    SEARCHES.lock().map_or(true, |searches| searches.wanted(generation, key))
}

/// The kinds of thing a search can be narrowed to, as its chips name them.
pub const SEARCH_FILTERS: [&str; 5] = ["All", "Songs", "Artists", "Albums", "Playlists"];
/// How many songs each list shows before "Show all", and how many cards make a shelf worth
/// a "Show all" of its own.
const TOP_SONGS: usize = nexus_core::search::lyrics::ALL_SONGS;
const SHELF_ROW: usize = 5;

/// A search page as it's shown with one of its chips chosen. `whole` holds everything that
/// was found; "All" shows the top few of each kind, the others one kind in full.
pub fn search_view(whole: &PageData, filter: usize) -> PageData {
    let mut page = whole.clone();
    let looking = whole.offers_note.starts_with("Looking");
    if filter == 0 || filter >= SEARCH_FILTERS.len() {
        if page.songs.len() > TOP_SONGS {
            page.songs.truncate(TOP_SONGS);
            page.tracks_route = "filter:1".into();
        }
        if page.offers.len() > TOP_SONGS {
            page.offers.truncate(TOP_SONGS);
            page.offers_route = "filter:1".into();
        }
        for shelf in page.lead.iter_mut().chain(&mut page.shelves).chain(&mut page.tail) {
            if shelf.cards.len() > SHELF_ROW {
                if let Some(kind) = SEARCH_FILTERS.iter().position(|name| *name == shelf.title) {
                    shelf.route = format!("filter:{kind}");
                }
            }
        }
        outside_search::reserve(&mut page, 0);
        return page;
    }
    // Every card of the kind chosen, on as many rows as they need.
    let of = |shelves: &[ShelfData], title: &str| -> Vec<ShelfData> {
        shelves.iter().filter(|shelf| shelf.title == title).cloned().map(|shelf| ShelfData { wrap: true, route: String::new(), ..shelf }).collect()
    };
    page.lead.clear();
    if filter == 1 {
        page.shelves.clear();
        page.tail.clear();
    } else {
        let title = SEARCH_FILTERS[filter];
        page.shelves = of(&whole.lead, title).into_iter().chain(of(&whole.shelves, title)).collect();
        page.tail = of(&whole.tail, title);
        page.songs.clear();
        page.offers.clear();
    }
    outside_search::reserve(&mut page, filter);
    if page.outside_search.is_some() {
        return page;
    }
    let outside = !page.offers.is_empty() || !page.tail.is_empty();
    // A lookup that failed is said to have failed, with "Try again", never left out.
    if !outside && !looking && !whole.offers_retry {
        page.offers_title.clear();
        page.offers_note.clear();
    }
    let nothing = page.songs.is_empty() && page.shelves.is_empty() && !outside;
    page.empty = if nothing && !looking {
        format!("No {} found for {}.", SEARCH_FILTERS[filter].to_lowercase(), whole.context)
    } else {
        String::new()
    };
    page
}

/// Update the search rows that represent an album whose request just changed.
pub fn mark_search_album(page: &mut PageData, album: &str, requested: bool, subtitle: Option<&str>) -> Option<String> {
    if let Some(state) = &mut page.outside_search {
        state.changed(album, requested);
    }
    for offer in page.offers.iter_mut().filter(|offer| offer.album == album) {
        offer.requested = requested;
    }
    // A recording can supply an album that Lidarr never offered. Use
    // the same first matching song that supplied that card in core.
    let subtitle = subtitle.map(str::to_owned).or_else(|| {
        let song = page.offers.iter().find(|song| song.album == album)?;
        Some(request_subtitle(&song.artist_name, &song.year, requested))
    });
    if let Some(label) = &subtitle {
        for old in page.tail.iter_mut().flat_map(|shelf| &mut shelf.cards)
            .filter(|old| old.kind == Kind::Request && old.id == album)
        {
            old.subtitle.clone_from(label);
        }
    }
    subtitle
}

/// A song that could be asked for, as a row on a page.
fn offer_data(song: &crate::musicbrainz::SongOffer, requested: bool) -> OfferData {
    // An album or EP by its name; a single is named after the song, so it's just called
    // what it is.
    let on = match song.kind.as_str() {
        "Single" => "Single".to_string(),
        "EP" => format!("{} (EP)", song.album_title),
        _ => song.album_title.clone(),
    };
    OfferData {
        album: song.album.clone(),
        album_title: song.album_title.clone(),
        title: song.title.clone(),
        artist: song.artist.clone(),
        artist_id: song.artist_id.clone(),
        artist_name: song.artist_name.clone(),
        year: song.year.clone(),
        about: if song.year.is_empty() { on } else { format!("{on} • {}", song.year) },
        kind: song.kind.clone(),
        cover: crate::musicbrainz::cover(&song.album),
        seconds: song.seconds,
        requested,
        song: String::new(),
    }
}

/// What's been found beyond the library so far, put onto a copy of the search page.
fn with_outside(page: &PageData, found: &nexus_core::requests::Outside) -> PageData {
    let mut page = page.clone();
    if !(found.songs.is_empty() && found.artists.is_empty() && found.albums.is_empty()) {
        page.empty.clear();
    }
    page.offers_title = "Not in your library".into();
    page.offers_note = found.note.clone();
    page.offers_retry = found.failed;
    page.offers = found.songs.iter().map(|(song, requested)| offer_data(song, *requested)).collect();
    page.tail.clear();
    if !found.artists.is_empty() {
        page.tail.push(ShelfData { title: "Artists".into(), route: String::new(), wrap: false, cards: found.artists.iter().map(outside_artist_card).collect() });
    }
    if !found.albums.is_empty() {
        page.tail.push(ShelfData { title: "Albums".into(), route: String::new(), wrap: false, cards: found.albums.iter().map(request_card).collect() });
    }
    page
}

/// The services the requests pages ask, as the app has them.
fn services(lidarr: &dyn nexus_core::lidarr::RequestLidarr) -> nexus_core::requests::Services<'_> {
    nexus_core::requests::Services { lidarr, musicbrainz: crate::musicbrainz::service(), listenbrainz: crate::listenbrainz::service() }
}

/// The library as the requests pages ask it, as it is when they ask: the window's index, or
/// nothing before it's in.
fn library() -> std::sync::Arc<dyn nexus_core::requests::Library> {
    match crate::search::current() {
        Some(index) => index,
        None => std::sync::Arc::new(nexus_core::requests::Snapshot::default()),
    }
}

/// The submitted query owns one request history read. Leave local results
/// alone when Requests is unavailable or the account has changed.
fn search_extras(query: &str, page: &PageData, publish: &mut dyn FnMut(PageData), wanted: &crate::requests::Wanted) -> Option<PageData> {
    let connection = crate::requests::current()?.for_search(wanted.clone());
    // The original direct-Lidarr fixtures pin the old entry point and wire order.
    #[cfg(test)]
    if matches!(connection, crate::requests::Connection::Fixture(_)) {
        let found = nexus_core::requests::search(
            services(connection.lidarr()), &library, connection.offers(), &crate::requests::singles, &|| connection.asked(), query,
            &mut |stage| publish(with_outside(page, &stage)),
        ).ok()?;
        return Some(with_outside(page, &found));
    }
    if page.outside_search.is_none() || connection.server()?.2 != page.request_connection {
        return None;
    }
    let live: crate::requests::Wanted = {
        let selected = connection.clone();
        let wanted = wanted.clone();
        std::sync::Arc::new(move || wanted() && selected.still_selected())
    };
    let found = nexus_core::requests::search_progressive(
        services(connection.lidarr()), &library, connection.offers(), &crate::requests::singles, &|| connection.asked_once(), live.clone(), query,
        &mut |stage| {
            if live() {
                publish(search_update(page, &stage, false));
            }
        },
    ).ok().filter(|_| live())?;
    let mut page = search_update(page, &found, true);
    // A lasting refusal is said for what it is, with nothing to try again; switched off or
    // Lidarr not set up goes where the Requests page sends it.
    use nexus_core::nexus::requests::Refusal;
    match connection.last_refusal().filter(|_| found.outside.failed) {
        Some(Refusal::SwitchedOff | Refusal::LidarrNotSetUp) => {
            if let Some((context, ..)) = connection.server() {
                crate::requests::switched_off(context);
            }
            return None;
        }
        Some(reason @ (Refusal::LidarrNoProfiles | Refusal::LidarrSinglesProfileNoNumber | Refusal::LidarrSoundtracksProfileNoNumber
            | Refusal::LidarrBehindSignIn | Refusal::LidarrSignInRejected | Refusal::LidarrKeyRefused | Refusal::LidarrUnrecognized
            | Refusal::Incompatible | Refusal::NotAllowed | Refusal::NotSignedIn | Refusal::StartAgain)) => {
            page.offers_note = reason.app_sentence().into_owned();
            page.offers_retry = false;
        }
        _ => {}
    }
    Some(page)
}

fn outside_artist_card(artist: &nexus_core::lidarr::ArtistOffer) -> CardData {
    CardData {
        kind: Kind::OutsideArtist,
        id: artist.id.clone(),
        title: artist.name.clone(),
        subtitle: if artist.about.is_empty() { "Artist".into() } else { artist.about.clone() },
        cover: artist.cover.clone(),
    }
}

pub(crate) fn requests_off(title: &str) -> PageData {
    PageData { title: title.into(), empty: crate::requests::status_text().into(), ..Default::default() }
}

/// An artist as the wider world knows them: every studio album they've made, with the ones
/// in the library opening as usual and the rest there to be asked for (see
/// `nexus_core::requests::artist`).
fn outside_artist(id: &str) -> PageData {
    let Some(connection) = crate::requests::current() else { return requests_off("Artist") };
    // (Nothing on Windows stops a request, so "stopped" can't come of it.)
    let Ok(found) = nexus_core::requests::artist(services(connection.lidarr()), &library, connection.offers(), &crate::requests::singles, id) else {
        return PageData { label: "Artist".into(), cover_round: true, ..Default::default() };
    };
    if found.failed {
        return PageData { label: "Artist".into(), title: found.name, cover_round: true, empty: found.empty, local: connection.server().is_some(), ..Default::default() };
    }
    let card = |release: &nexus_core::requests::Release| -> CardData {
        match &release.library {
            Some(mine) => CardData { kind: Kind::Album, id: mine.id.clone(), title: mine.title.clone(), subtitle: release.caption.clone(), cover: mine.cover.clone() },
            None => CardData { subtitle: release.caption.clone(), ..request_card(&release.offer) },
        }
    };
    let cards: Vec<CardData> = found.albums.iter().map(card).collect();
    let smaller: Vec<CardData> = found.smaller.iter().map(card).collect();
    PageData {
        label: "Artist".into(),
        title: found.name,
        meta: found.about,
        cover: found.cover,
        cover_round: true,
        action: if found.open > 0 { "Add artist".into() } else { String::new() },
        empty: found.empty,
        // Beneath the songs they're most played for, which arrive after (see
        // `outside_artist_extras`); that's where the page puts `tail`.
        tail: [("Albums", cards), ("Singles and EPs", smaller)]
            .into_iter()
            .filter(|(_, cards)| !cards.is_empty())
            .map(|(title, cards)| ShelfData { title: title.into(), route: String::new(), wrap: true, cards })
            .collect(),
        artist_id: id.to_string(),
        local: connection.server().is_some(),
        ..Default::default()
    }
}

/// The songs an artist is most played for, for the top of their page. Found after the page
/// itself, since it takes a few more questions.
fn outside_artist_extras(id: &str, page: &PageData) -> Option<PageData> {
    let connection = crate::requests::current()?;
    if page.title.is_empty() || !page.offers.is_empty() {
        return None;
    }
    let popular = nexus_core::requests::artist_popular(
        services(connection.lidarr()),
        &library,
        connection.offers(),
        &crate::requests::singles,
        &|| connection.asked(),
        id,
        &page.title,
    )
    .ok()??;
    let mut page = page.clone();
    page.local |= connection.server().is_some();
    page.offers_heading = popular.heading;
    page.offers = popular.songs.iter().map(|(song, requested)| offer_data(song, *requested)).collect();
    Some(page)
}

/// An album that isn't in the library: what's on it, and a button to ask for it (see
/// `nexus_core::requests::album`).
fn outside_album(id: &str) -> PageData {
    let Some(connection) = crate::requests::current() else { return requests_off("Album") };
    // (Nothing on Windows stops a request, so "stopped" can't come of it.)
    let found = match nexus_core::requests::album(services(connection.lidarr()), connection.offers(), id) {
        Ok(nexus_core::requests::AlbumPage::Found(found)) => found,
        Ok(nexus_core::requests::AlbumPage::Unavailable(reason)) => return PageData { label: "Album".into(), empty: reason, ..Default::default() },
        Err(_) => return PageData { label: "Album".into(), ..Default::default() },
    };
    let offer = found.offer;
    let discs = found.tracks.iter().map(|track| track.disc).max().unwrap_or(1);
    PageData {
        label: offer.kind().into(),
        title: offer.title.clone(),
        subtitle: offer.artist.clone(),
        subtitle_route: if offer.artist_id.is_empty() { String::new() } else { format!("outside-artist:{}", offer.artist_id) },
        meta: found.about,
        cover: found.cover,
        action: found.action,
        songs: found
            .tracks
            .into_iter()
            .map(|track| Song {
                title: track.title,
                artist: offer.artist.clone(),
                track: track.number,
                disc_number: track.disc,
                duration: track.seconds,
                ..Default::default()
            })
            .collect(),
        show_number: true,
        album_numbers: true,
        disc_sections: discs > 1,
        empty: found.tracks_failed,
        artist_id: offer.artist_id,
        local: connection.server().is_some(),
        ..Default::default()
    }
}

fn request_subtitle(artist: &str, year: &str, requested: bool) -> String {
    match (requested, year.is_empty()) {
        (true, _) => format!("{artist} • Requested"),
        (false, true) => artist.to_owned(),
        (false, false) => format!("{artist} • {year}"),
    }
}

pub fn request_card(offer: &nexus_core::offer::Offer) -> CardData {
    CardData {
        kind: Kind::Request,
        id: offer.album.clone(),
        title: offer.title.clone(),
        subtitle: request_subtitle(&offer.artist, &offer.year, offer.requested),
        cover: offer.cover.clone(),
    }
}

/// Queue and import progress can be drawn before the access check returns.
pub(crate) fn opening_requests() -> PageData {
    PageData { title: "Requests".into(), request_page: true, local: true, empty: "Checking requests…".into(), ..Default::default() }
}

/// The Requests page with nothing but words.
pub(crate) fn asked_for_words(connection: u64, words: &str) -> PageData {
    PageData { request_connection: connection, empty: words.into(), ..opening_requests() }
}

/// The Requests page as it is known now (`None`: it is not ready to be drawn). The history,
/// and what was last known of the rest, is shown while the first answer about what is still to
/// arrive is waited for. Only that answer gives a right to remove.
pub(crate) fn asked_for_page(connection: u64, known: &nexus_core::requests::AskedFor) -> Option<PageData> {
    use nexus_core::requests::AskedRow;
    if !known.ready() {
        return None;
    }
    let mut page = asked_for_words(connection, known.words());
    let arrived = known.arrived().map(|row| CardData {
        kind: Kind::Album,
        id: row.library_album.clone(),
        title: row.title.clone(),
        subtitle: row.artist.clone(),
        cover: row.cover.clone(),
    }).collect::<Vec<_>>();
    if !arrived.is_empty() {
        page.lead.push(ShelfData { title: "Arrived".into(), cards: arrived, wrap: true, ..Default::default() });
    }
    for row in known.rows() {
        let (id, album, title, artist, state) = match row {
            AskedRow::Asked(row) => (0, row.album, row.title, row.artist, "Asked".to_string()),
            AskedRow::Coming(row) => {
                let state = row.progress.map_or_else(|| "Being looked for".to_string(), |percent| format!("Downloading, {percent}%"));
                (if known.checking() { 0 } else { crate::requests::removal_id(&row) }, row.album.into(), row.title, row.artist, state)
            }
        };
        page.songs.push(Song { title, artist: format!("{artist} • {state}"), ..Default::default() });
        page.request_ids.push(id);
        page.request_albums.push((album, artist));
    }
    if !page.songs.is_empty() {
        page.tracks_title = if known.checking() { "Asked for · Checking progress…" } else { "Asked for" }.into();
    } else if page.lead.is_empty() && page.empty.is_empty() {
        page.empty = nexus_core::nexus::requests::APP_EMPTY.into();
    }
    Some(page)
}

/// The page for one of the "Made for you" mixes.
fn mix(id: &str) -> PageData {
    let made = crate::search::current().and_then(|index| crate::mixes::one(&index, id));
    let Some(mut made) = made else {
        return PageData {
            label: "Made for you".into(),
            title: "Mix".into(),
            show_number: true,
            empty: "There isn't enough listening to make this mix from yet.".into(),
            ..Default::default()
        };
    };
    for song in &mut made.songs {
        // Whether it's liked may have changed since the copy of the library was made.
        song.starred = crate::search::is_liked(song).then(|| song.starred.clone().unwrap_or_default());
    }
    PageData {
        label: "Made for you".into(),
        title: made.title.clone(),
        subtitle: made.about,
        meta: format!(
            "{}, {}",
            count(made.songs.len() as u32, "song"),
            length(made.songs.iter().map(|s| s.duration).sum())
        ),
        cover: made.songs.first().map(|song| song.cover_art.clone()).unwrap_or_default(),
        can_play: true,
        has_menu: true,
        show_album: true,
        show_cover: true,
        show_number: true,
        context: made.title,
        songs: made.songs,
        ..Default::default()
    }
}

fn home(client: &Client) -> ApiResult<PageData> {
    // Four independent lists: ask for them all at once.
    let (recent, newest, frequent, random) = std::thread::scope(|scope| {
        let list = |kind: AlbumList, size: u32| scope.spawn(move || client.album_list(&kind, size, 0));
        let (a, b, c, d) = (
            list(AlbumList::Recent, 12),
            list(AlbumList::Newest, 12),
            // More of these than are shown, to find old favourites among.
            list(AlbumList::Frequent, 60),
            list(AlbumList::Random, 12),
        );
        let join = |h: std::thread::ScopedJoinHandle<ApiResult<Vec<Album>>>| {
            h.join().unwrap_or_else(|_| Ok(Vec::new()))
        };
        (join(a), join(b), join(c), join(d))
    });
    let recent = recent?;
    // The remaining rows are extras: one failing shouldn't blank the page.
    let (newest, frequent, random) =
        (newest.unwrap_or_default(), frequent.unwrap_or_default(), random.unwrap_or_default());

    // Quick picks: what you played lately, topped up with the newest arrivals.
    let mut tiles: Vec<CardData> = Vec::new();
    for album in recent.iter().chain(newest.iter()) {
        if tiles.len() < 8 && !tiles.iter().any(|t| t.id == album.id) {
            tiles.push(CardData::album(album));
        }
    }
    // Lists put together from what's been played.
    let mixes: Vec<CardData> = crate::search::current()
        .map(|index| crate::mixes::all(&index))
        .unwrap_or_default()
        .into_iter()
        .map(|mix| CardData {
            kind: Kind::Mix,
            id: mix.id,
            title: mix.title,
            subtitle: mix.about,
            cover: mix.songs.iter().map(|song| song.cover_art.clone()).find(|cover| !cover.is_empty()).unwrap_or_default(),
        })
        .collect();
    let made = (!mixes.is_empty()).then(|| ShelfData { title: "Made for you".into(), route: String::new(), wrap: false, cards: mixes });
    // Artists that aren't here but might be wanted, if there's a way to ask for them.
    let discover = crate::requests::current().zip(crate::search::current())
        .and_then(|(connection, index)| discover_shelf(&crate::discover::shown(&index), connection.offers()));
    // Albums played a lot, but not for a while.
    let now = chrono::Utc::now().timestamp();
    let neglected: Vec<Album> = frequent
        .iter()
        .filter(|album| {
            let last = crate::added::parse_time(&album.played);
            last > 0 && now - last > 45 * 24 * 3600
        })
        .take(12)
        .cloned()
        .collect();
    let frequent = &frequent[..frequent.len().min(12)];
    let shelves: Vec<ShelfData> = [
        made,
        shelf("Recently added", "albums:0", &newest),
        shelf("Recently played", "albums:3", &recent),
        discover,
        shelf("Most played", "albums:4", frequent),
        (neglected.len() >= 4).then(|| shelf("It's been a while", "", &neglected)).flatten(),
        shelf("Something different", "", &random),
    ]
    .into_iter()
    .flatten()
    .collect();
    let empty = if shelves.is_empty() {
        "Your library is empty. Add music to your music server and it will show up here.".into()
    } else {
        String::new()
    };
    Ok(PageData { title: greeting().into(), tiles, shelves, empty, ..Default::default() })
}

const DISCOVER: &str = "Artists you might like";

/// The row of artists that aren't in the library but are like the ones played most.
fn discover_shelf(artists: &[crate::discover::Suggestion], remembered: &nexus_core::lidarr::Offers) -> Option<ShelfData> {
    if artists.is_empty() {
        return None;
    }
    // Their pages are opened by Lidarr's name for them, and want their name and picture.
    let offers: Vec<nexus_core::lidarr::ArtistOffer> = artists
        .iter()
        .map(|artist| nexus_core::lidarr::ArtistOffer { id: artist.id.clone(), name: artist.name.clone(), cover: artist.cover.clone(), ..Default::default() })
        .collect();
    remembered.remember_artists(&offers);
    Some(ShelfData {
        title: DISCOVER.into(),
        route: String::new(),
        wrap: false,
        cards: artists
            .iter()
            .map(|artist| CardData { kind: Kind::OutsideArtist, id: artist.id.clone(), title: artist.name.clone(), subtitle: format!("Like {}", artist.like), cover: artist.cover.clone() })
            .collect(),
    })
}

/// Looks for artists worth suggesting, when that's due. It takes a while, so Home is
/// on screen long before; the row joins it when it's ready.
fn home_extras(client: &Client, page: &PageData) -> Option<PageData> {
    let connection = crate::requests::current()?;
    let index = crate::search::current()?;
    let now = chrono::Utc::now().timestamp();
    if crate::discover::fresh(now) || index.library.songs.is_empty() {
        return None;
    }
    crate::discover::find(client, &index, connection.lidarr(), now);
    let shelf = discover_shelf(&crate::discover::shown(&index), connection.offers())?;
    let mut page = page.clone();
    page.shelves.retain(|shelf| shelf.title != DISCOVER);
    // After what's been played lately, as on the page when it's loaded with them known.
    let place = page.shelves.iter().position(|shelf| shelf.title == "Recently played").map_or(page.shelves.len().min(1), |at| at + 1);
    page.shelves.insert(place, shelf);
    Some(page)
}

fn search(client: &Client, query: &str) -> ApiResult<PageData> {
    if query.is_empty() {
        let mut genres = client.genres()?;
        genres.retain(|g| !g.name.is_empty());
        genres.sort_by(|a, b| b.album_count.cmp(&a.album_count).then(a.name.cmp(&b.name)));
        let cards = genres.iter().map(genre_card).collect::<Vec<_>>();
        let shelves = if cards.is_empty() {
            Vec::new()
        } else {
            vec![ShelfData { title: "Browse by genre".into(), route: String::new(), wrap: true, cards }]
        };
        return Ok(PageData { title: "Search".into(), shelves, ..Default::default() });
    }
    // The app's own copy of the library forgives typing mistakes; the server doesn't, and
    // is only asked while that copy hasn't arrived yet.
    let found = match crate::search::current() {
        Some(index) => {
            let mut found = index.search(query, &crate::search::is_liked, 24, 36, nexus_core::search::lyrics::SONGS_LIMIT);
            for song in &mut found.songs {
                // Whether it's liked may have changed since the copy was made.
                song.starred = crate::search::is_liked(song).then(|| song.starred.clone().unwrap_or_default());
            }
            found
        }
        None => {
            let found = client.search(query, 24, 36, nexus_core::search::lyrics::SONGS_LIMIT as u32)?;
            crate::search::Results {
                artists: found.artists.iter().map(CardData::artist).collect(),
                albums: found.albums.iter().map(CardData::album).collect(),
                songs: crate::ids::one_of_each(found.songs, |song| &song.id),
                artist_first: false,
            }
        }
    };
    let row = |title: &str, cards: Vec<CardData>| {
        (!cards.is_empty()).then(|| ShelfData { title: title.into(), route: String::new(), wrap: false, cards })
    };
    let artists = row("Artists", found.artists);
    let albums = row("Albums", found.albums);
    let playlists = row("Playlists", crate::search::playlists_matching(query));
    // An artist who matches what was typed goes above the songs.
    let (lead, shelves): (Vec<ShelfData>, Vec<ShelfData>) = if found.artist_first {
        (artists.into_iter().collect(), albums.into_iter().chain(playlists).collect())
    } else {
        (Vec::new(), artists.into_iter().chain(albums).chain(playlists).collect())
    };
    let empty = if found.songs.is_empty() && shelves.is_empty() && lead.is_empty() {
        format!("Nothing in your library matches “{query}”. Check the spelling or try fewer words.")
    } else {
        String::new()
    };
    let mut page = PageData {
        tracks_title: "Songs".into(),
        songs: found.songs,
        show_album: true,
        show_cover: true,
        show_number: false,
        shelves,
        lead,
        empty,
        context: format!("“{query}”"),
        ..Default::default()
    };
    if let Some(connection) = crate::requests::current()
        && let Some((_, _, number)) = connection.server()
    {
        begin_outside(&mut page, number);
    }
    Ok(page)
}

fn release_kind(album: &Album) -> &'static str {
    let has = |name: &str| album.release_types.iter().any(|t| t.eq_ignore_ascii_case(name));
    if has("single") {
        "Single"
    } else if has("ep") {
        "EP"
    } else if has("compilation") {
        "Compilation"
    } else {
        "Album"
    }
}

fn album(client: &Client, id: &str) -> ApiResult<PageData> {
    let album = client.album(id)?;
    let mut parts = Vec::new();
    if album.year > 0 {
        parts.push(album.year.to_string());
    }
    parts.push(count(album.songs.len() as u32, "song"));
    parts.push(length(album.songs.iter().map(|s| s.duration).sum()));

    Ok(PageData {
        label: release_kind(&album).into(),
        title: album.name.clone(),
        subtitle: album.artist_label().to_string(),
        subtitle_route: if album.artist_id.is_empty() {
            String::new()
        } else {
            format!("artist:{}", album.artist_id)
        },
        meta: parts.join(", "),
        cover: album.cover_art.clone(),
        can_play: !album.songs.is_empty(),
        has_menu: true,
        star: Some(("albumId".into(), album.id.clone())),
        starred: album.starred.is_some(),
        show_number: true,
        album_numbers: true,
        disc_sections: true,
        empty: "This album has no songs.".into(),
        context: album.name.clone(),
        artist_id: album.artist_id.clone(),
        songs: album.songs,
        ..Default::default()
    })
}

/// Other releases by the album's artist.
fn album_extras(client: &Client, id: &str, page: &PageData) -> Option<PageData> {
    if page.artist_id.is_empty() {
        return None;
    }
    let artist = client.artist(&page.artist_id).ok()?;
    let others: Vec<CardData> =
        artist.albums.iter().filter(|a| a.id != id).map(CardData::album_by_year).collect();
    if others.is_empty() {
        return None;
    }
    let mut page = page.clone();
    page.shelves = vec![ShelfData {
        title: format!("More by {}", page.subtitle),
        route: format!("artist:{}", page.artist_id),
        wrap: false,
        cards: others,
    }];
    Some(page)
}

/// A playlist page's count of songs and running time.
pub fn playlist_meta(songs: &[Song]) -> String {
    let mut parts = vec![count(songs.len() as u32, "song")];
    if !songs.is_empty() {
        parts.push(length(songs.iter().map(|s| s.duration).sum()));
    }
    parts.join(", ")
}

fn playlist(client: &Client, id: &str) -> ApiResult<PageData> {
    let mut playlist = client.playlist(id)?;
    let songs = std::mem::take(&mut playlist.songs);
    Ok(PageData {
        label: "Playlist".into(),
        title: playlist.name.clone(),
        subtitle: playlist.owner.clone(),
        meta: playlist_meta(&songs),
        cover: playlist.cover_art.clone(),
        can_play: !songs.is_empty(),
        has_menu: true,
        show_album: true,
        show_cover: true,
        show_number: true,
        empty: "This playlist is empty. Right-click any song and choose Add to playlist.".into(),
        context: playlist.name.clone(),
        songs,
        playlist: Some(playlist),
        ..Default::default()
    })
}

/// How many songs are suggested for a playlist.
const SUGGESTED: usize = 10;

/// Songs from the library that would suit a playlist: ones the server reckons similar to a
/// few of the songs in it, picked afresh each time, so asking again gives different ones.
/// If the server has nothing to go on, songs of the kind the playlist is mostly made of.
fn playlist_extras(client: &Client, page: &PageData) -> Option<PageData> {
    // (Nothing can be added to a playlist Aurral makes.)
    page.playlist.as_ref().filter(|playlist| !nexus_core::playlists::read_only(&playlist.id))?;
    if page.songs.is_empty() {
        return None;
    }
    let listed: std::collections::HashSet<_> = page.songs.iter().map(|song| crate::ids::recording(&song.id)).collect();
    // The same song from another album is no suggestion either, nor another recording of it.
    let named: std::collections::HashSet<(String, String)> = page.songs.iter().map(|song| (plain(&song.title), plain(&song.artist))).collect();
    let mut seeds: Vec<&Song> = page.songs.iter().filter(|song| song.radio_url.is_empty() && !crate::ids::not_in_library(song)).collect();
    fastrand::shuffle(&mut seeds);
    seeds.truncate(3);
    let similar: Vec<Vec<Song>> = std::thread::scope(|scope| {
        let asked: Vec<_> = seeds.iter().map(|seed| scope.spawn(|| client.similar_songs(&seed.id, 30).unwrap_or_default())).collect();
        asked.into_iter().map(|asked| asked.join().unwrap_or_default()).collect()
    });
    let mut picks: Vec<Song> = Vec::new();
    let take = |song: &Song, picks: &mut Vec<Song>| {
        let known = listed.contains(&crate::ids::recording(&song.id)) || named.contains(&(plain(&song.title), plain(&song.artist))) || picks.iter().any(|pick| crate::ids::same(&pick.id, &song.id));
        // No more than two by one artist, so one seed's artist doesn't fill the list.
        let by = picks.iter().filter(|pick| pick.artist_id == song.artist_id).count();
        if !known && by < 2 && picks.len() < SUGGESTED {
            picks.push(song.clone());
        }
    };
    // A song from each seed's list in turn, the most alike first.
    for place in 0..30 {
        for list in &similar {
            if let Some(song) = list.get(place) {
                take(song, &mut picks);
            }
        }
    }
    let mut note = "Based on what's in this playlist.";
    if picks.len() < SUGGESTED {
        // The kind of music most of it is.
        let mut kinds: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
        for song in page.songs.iter().filter(|song| !song.genre.is_empty()) {
            *kinds.entry(song.genre.as_str()).or_default() += 1;
        }
        if let Some((genre, _)) = kinds.into_iter().max_by_key(|(genre, count)| (*count, std::cmp::Reverse(*genre))) {
            if picks.is_empty() {
                note = "More of the kind of music this playlist is mostly made of.";
            }
            for song in client.random_songs(40, Some(genre)).unwrap_or_default() {
                take(&song, &mut picks);
            }
        }
    }
    if picks.is_empty() {
        return None;
    }
    let mut page = page.clone();
    page.offers_heading = "Recommended".into();
    page.offers_note = note.into();
    page.offers = picks
        .iter()
        .map(|song| OfferData {
            album: song.album_id.clone(),
            album_title: song.album.clone(),
            title: song.title.clone(),
            artist: song.artist_label().to_string(),
            artist_id: song.artist_id.clone(),
            artist_name: song.artist.clone(),
            year: String::new(),
            about: song.album.clone(),
            cover: song.cover_art.clone(),
            seconds: song.duration,
            requested: false,
            kind: String::new(),
            song: song.id.clone(),
        })
        .collect();
    Some(page)
}

/// Every song in the library, the newest arrivals first. Made from the copy of the library
/// kept on this PC, so it's there at once and without the server.
fn all_songs() -> PageData {
    let songs = crate::search::current().map(|index| index.library.songs.clone()).unwrap_or_default();
    let mut songs = crate::ids::one_of_each(songs, |song| &song.id);
    // The server's dates are text that sorts as time does; the title settles ties (a whole
    // album arrives at once).
    songs.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| a.album.cmp(&b.album)).then_with(|| a.track.cmp(&b.track)));
    for song in &mut songs {
        // Whether it's liked may have changed since the copy of the library was made.
        song.starred = crate::search::is_liked(song).then(|| song.starred.clone().unwrap_or_default());
    }
    PageData {
        label: "Library".into(),
        title: "Songs".into(),
        meta: format!("{}, newest first", count(songs.len() as u32, "song")),
        can_play: !songs.is_empty(),
        show_album: true,
        show_cover: true,
        show_number: true,
        local: true,
        empty: "Your library is still being fetched. It'll be here in a moment.".into(),
        context: "Songs".into(),
        songs,
        ..Default::default()
    }
}

/// Every song in the library credited to an artist, ordered by title A to Z. Made from the
/// copy of the library kept on this PC, so it works offline and without blocking the window.
fn local_artist_parts(index: Option<&crate::search::Index>, downloads: &[Song], id: &str) -> (Vec<Song>, String, String, bool) {
    let combined: Vec<Song> = index.map(|i| i.library.songs.as_slice()).unwrap_or(&[])
        .iter().chain(downloads.iter()).filter(|song| song.credited_to(id)).cloned().collect();
    let songs = crate::ids::one_of_each(nexus_core::model::artist_songs(&combined, id), |song| &song.id);
    let card = index.and_then(|i| i.library.artists.iter().find(|artist| artist.id == id));
    let mut name = card.map(|artist| artist.title.clone()).unwrap_or_default();
    if name.is_empty() {
        name = songs.iter().flat_map(|s| s.artists.iter().chain(&s.album_artists))
            .find(|c| c.id == id && !c.name.is_empty()).map(|c| c.name.clone())
            .or_else(|| songs.iter().find(|s| s.artist_id == id && !s.artist.is_empty()).map(|s| s.artist.clone()))
            .unwrap_or_default();
    }
    let mut cover = card.map(|artist| artist.cover.clone()).unwrap_or_default();
    if cover.is_empty() {
        cover = songs.iter().find(|s| !s.cover_art.is_empty()).map(|s| s.cover_art.clone()).unwrap_or_default();
    }
    (songs, name, cover, card.is_some())
}

fn artist_songs_with_downloads(client: &Client, id: &str, downloads: &[Song]) -> PageData {
    artist_songs_from(crate::search::current().as_deref(), downloads, client, id)
}

fn artist_songs_from(index: Option<&crate::search::Index>, downloads: &[Song], client: &Client, id: &str) -> PageData {
    let library_loaded = index.is_some();
    let (mut songs, mut name, mut cover, _) = local_artist_parts(index, downloads, id);
    if name.is_empty() {
        if let Ok(artist) = client.artist(id) {
            name = artist.name;
            if cover.is_empty() {
                cover = artist.cover_art;
            }
        }
    }
    if name.is_empty() {
        name = "Artist".into();
    }
    for song in &mut songs {
        // Whether it's liked may have changed since the copy of the library was made.
        song.starred = crate::search::is_liked(song).then(|| song.starred.clone().unwrap_or_default());
    }
    PageData {
        label: "All songs".into(),
        title: name.clone(),
        meta: playlist_meta(&songs),
        cover,
        cover_round: true,
        can_play: !songs.is_empty(),
        show_album: true,
        show_cover: true,
        show_number: true,
        local: true,
        empty: if library_loaded {
            "No songs by this artist in your library.".into()
        } else {
            "Your library is still being fetched. It'll be here in a moment.".into()
        },
        context: name,
        songs,
        ..Default::default()
    }
}

fn liked(client: &Client) -> ApiResult<PageData> {
    Ok(liked_page(client.starred()?.songs))
}

/// The Liked songs page listing `songs`.
pub fn liked_page(songs: Vec<Song>) -> PageData {
    PageData {
        label: "Playlist".into(),
        title: "Liked songs".into(),
        meta: count(songs.len() as u32, "song"),
        liked_songs: true,
        can_play: !songs.is_empty(),
        show_album: true,
        show_cover: true,
        show_number: true,
        empty: "Songs you like show up here. Click the heart next to any song to save it.".into(),
        context: "Liked songs".into(),
        songs,
        ..Default::default()
    }
}

fn radio(client: &Client) -> ApiResult<PageData> {
    let songs = client.radio_stations()?;
    Ok(PageData {
        label: "Live streams".into(),
        title: "Radio".into(),
        meta: count(songs.len() as u32, "station"),
        can_play: !songs.is_empty(),
        show_number: true,
        empty: "No stations yet. Add them in Navidrome's web interface, under Radios, and they'll appear here.".into(),
        context: "Radio".into(),
        songs,
        ..Default::default()
    })
}

/// Last.fm biographies arrive with a trailing HTML link; show the prose only.
fn plain_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    let out = out.replace("&amp;", "&").replace("&quot;", "\"").replace("&#39;", "'");
    out.trim().trim_end_matches("Read more on Last.fm").trim().to_string()
}

#[cfg(test)]
fn artist(client: &Client, id: &str) -> ApiResult<PageData> {
    artist_with_downloads(client, id, &[])
}

fn artist_with_downloads(client: &Client, id: &str, downloads: &[Song]) -> ApiResult<PageData> {
    let artist = match client.artist(id) {
        Ok(artist) => artist,
        Err(crate::subsonic::ApiError::Network(_)) => {
            return Ok(artist_offline(crate::search::current().as_deref(), downloads, id));
        }
        Err(other) => return Err(other),
    };
    let mut albums: Vec<&Album> = artist.albums.iter().collect();
    albums.sort_by(|a, b| b.year.cmp(&a.year).then(a.name.cmp(&b.name)));
    let (singles, full): (Vec<&Album>, Vec<&Album>) =
        albums.iter().partition(|a| matches!(release_kind(a), "Single" | "EP"));

    let mut shelves = Vec::new();
    for (title, group) in [("Albums", &full), ("Singles and EPs", &singles)] {
        if !group.is_empty() {
            shelves.push(ShelfData {
                title: title.into(),
                route: String::new(),
                wrap: true,
                cards: group.iter().map(|a| CardData::album_by_year(a)).collect(),
            });
        }
    }

    Ok(PageData {
        label: "Artist".into(),
        title: artist.name.clone(),
        meta: count(artist.albums.len() as u32, "album"),
        cover: artist.cover_art.clone(),
        cover_round: true,
        can_play: !artist.albums.is_empty(),
        tracks_title: "Songs".into(),
        tracks_route: format!("artist-songs:{id}"),
        tracks_action: "All songs".into(),
        show_album: true,
        show_cover: true,
        show_number: true,
        shelves,
        context: artist.name.clone(),
        play: PlaySource::Albums(albums.iter().map(|a| a.id.clone()).collect()),
        ..Default::default()
    })
}

/// Builds an artist page from what this PC holds (library copy and downloads) when Offline
/// mode is on or the server cannot be reached (C71 R2).
fn artist_offline(index: Option<&crate::search::Index>, downloads: &[Song], id: &str) -> PageData {
    let (songs, mut name, cover, has_card) = local_artist_parts(index, downloads, id);
    let albums = nexus_core::model::artist_albums(&songs, id);
    if name.is_empty() { name = "Artist".into(); }
    if !has_card && songs.is_empty() && albums.is_empty() {
        return PageData {
            label: "Artist".into(), title: name.clone(), cover_round: true, local: true,
            empty: "Nothing by this artist is kept on this PC while offline.".into(), context: name, ..Default::default()
        };
    }
    let shelves = (!albums.is_empty()).then(|| ShelfData {
        title: "Albums".into(), route: String::new(), wrap: true, cards: albums.iter().map(CardData::album_by_year).collect(),
    }).into_iter().collect();
    let meta = if !albums.is_empty() { count(albums.len() as u32, "album") } else if !songs.is_empty() { count(songs.len() as u32, "song") } else { String::new() };
    let (tracks_title, tracks_route, tracks_action) = if !songs.is_empty() {
        ("Songs".into(), format!("artist-songs:{id}"), "All songs".into())
    } else { Default::default() };
    PageData {
        label: "Artist".into(), title: name.clone(), meta, cover, cover_round: true, local: true,
        can_play: !albums.is_empty(), tracks_title, tracks_route, tracks_action,
        show_album: true, show_cover: true, show_number: true, shelves,
        empty: if albums.is_empty() && songs.is_empty() { "Nothing by this artist is kept on this PC while offline.".into() } else { String::new() },
        context: name, play: PlaySource::Albums(albums.iter().map(|a| a.id.clone()).collect()), ..Default::default()
    }
}

/// The shelf of what an artist made that the library has not.
pub(crate) const NOT_HERE: &str = "Not in your library";

impl PageData {
    pub(crate) fn has_artist_album(&self, title: &str) -> bool {
        self.shelves.iter().flat_map(|s| &s.cards)
            .any(|card| card.kind == Kind::Album && crate::musicbrainz::same_words(&card.title, title))
    }
}

/// Whether the library now has an album this artist's page still shows as not in it (C98).
pub(crate) fn an_album_came_in(page: &PageData, library: &dyn nexus_core::requests::Library) -> bool {
    let offered: Vec<&str> = page.shelves.iter().filter(|shelf| shelf.title == NOT_HERE).flat_map(|shelf| &shelf.cards).map(|card| card.title.as_str()).collect();
    let listed: Vec<&str> = page.shelves.iter().flat_map(|shelf| &shelf.cards).filter(|card| card.kind == Kind::Album).map(|card| card.id.as_str()).collect();
    !page.local && nexus_core::requests::came_in(library, &page.title, &offered, &listed)
}

/// An artist's page with the albums the library has now, as `now` gives them, and everything
/// else on it left as it is: an album that came in goes from one shelf to the other in one step.
pub(crate) fn with_library_albums(page: &PageData, now: PageData) -> PageData {
    let mut shown = page.clone();
    let rest = std::mem::take(&mut shown.shelves).into_iter().filter(|shelf| !matches!(shelf.title.as_str(), "Albums" | "Singles and EPs")).map(|mut shelf| {
        if shelf.title == NOT_HERE {
            shelf.cards.retain(|card| !now.has_artist_album(&card.title));
        }
        shelf
    }).filter(|shelf| !shelf.cards.is_empty()).collect::<Vec<_>>();
    shown.shelves = now.shelves.into_iter().chain(rest).collect();
    (shown.meta, shown.can_play, shown.play) = (now.meta, now.can_play, now.play);
    shown
}

/// Popular songs, biography and (with requests on) missing albums. The server gets popular
/// songs and biography from Last.fm, which can take seconds, so the artist's own albums are
/// on screen long before.
/// The studio albums by an artist that the library doesn't have, as a shelf to ask for them
/// from. `mbid` is MusicBrainz's name for the artist if the server knows it; otherwise Lidarr
/// is asked who goes by `name`.
fn missing_albums(name: &str, mbid: &str, page: &PageData) -> Option<ShelfData> {
    let connection = crate::requests::current()?;
    let lidarr = connection.lidarr();
    let artist = if mbid.is_empty() {
        let found = lidarr.find_artists(name).ok()?;
        let mut same = found.into_iter().filter(|artist| crate::musicbrainz::same_words(&artist.name, name));
        // Of several by that name, the one of some note.
        let first = same.next()?;
        if first.cover.is_empty() { same.find(|artist| !artist.cover.is_empty()).unwrap_or(first) } else { first }
    } else {
        nexus_core::lidarr::ArtistOffer { id: mbid.to_string(), name: name.to_string(), ..Default::default() }
    };
    connection.offers().remember_artists(std::slice::from_ref(&artist));
    let albums: Vec<(nexus_core::offer::Offer, bool)> = match lidarr.known_artist(&artist.id).ok().flatten() {
        Some((number, known)) => lidarr.albums_of(number, &known).ok()?,
        None => crate::musicbrainz::artist_albums(&artist.id).ok()?.1.into_iter().map(|album| (album, false)).collect(),
    };
    // What the page already lists is what the library has.
    let missing: Vec<nexus_core::offer::Offer> = albums
        .into_iter()
        .filter(|(offer, arrived)| !arrived && !page.has_artist_album(&offer.title))
        .map(|(offer, _)| offer)
        .collect();
    if missing.is_empty() {
        return None;
    }
    connection.offers().remember(&missing);
    Some(ShelfData {
        title: "Not in your library".into(),
        route: format!("outside-artist:{}", artist.id),
        wrap: false,
        cards: missing
            .iter()
            .map(|offer| CardData {
                subtitle: match (offer.year.is_empty(), offer.requested) {
                    (true, true) => "Requested".into(),
                    (true, false) => "Album".into(),
                    (false, true) => format!("{} • Requested", offer.year),
                    (false, false) => offer.year.clone(),
                },
                ..request_card(offer)
            })
            .collect(),
    })
}

/// The songs by an artist that the library has, most played in the world first.
fn library_top(name: &str, mbid: &str) -> Vec<Song> {
    let Some(index) = crate::search::current() else { return Vec::new() };
    let Ok((_, releases)) = crate::musicbrainz::artist_releases(mbid, crate::requests::singles()) else { return Vec::new() };
    // (Nothing on Windows stops a request, so "stopped" can't come of it.)
    let top = nexus_core::requests::top_of(crate::musicbrainz::service(), crate::listenbrainz::service(), mbid, &releases).unwrap_or_default();
    let theirs: Vec<&Song> = index.library.songs.iter().filter(|song| plain(song.artist_label()) == plain(name)).collect();
    let mut songs: Vec<Song> = Vec::new();
    for wanted in &top {
        let title = plain(crate::musicbrainz::base(&wanted.title));
        if songs.iter().any(|song| plain(crate::musicbrainz::base(&song.title)) == title) {
            continue;
        }
        if let Some(song) = theirs.iter().find(|song| plain(crate::musicbrainz::base(&song.title)) == title) {
            songs.push((*song).clone());
            if songs.len() == 5 {
                break;
            }
        }
    }
    songs
}

fn artist_extras(client: &Client, id: &str, page: &PageData, publish: &mut dyn FnMut(PageData)) -> Option<PageData> {
    artist_extras_with(client, id, page, crate::requests::current().is_some(), publish)
}

fn artist_extras_with(
    client: &Client, id: &str, page: &PageData, asking: bool, publish: &mut dyn FnMut(PageData),
) -> Option<PageData> {
    if page.local || client.is_offline() {
        return None;
    }
    let name = page.title.clone();
    let (info, top) = std::thread::scope(|scope| {
        let info = scope.spawn(|| client.artist_info(id).unwrap_or_default());
        let top = scope.spawn(|| client.top_songs(&name, 5).unwrap_or_default());
        (info.join().unwrap_or_default(), top.join().unwrap_or_default())
    });
    let about = plain_text(&info.biography);
    // The server can only say what's popular if it has somewhere to ask. With requests
    // switched on there's ListenBrainz, whose list is matched to the songs that are here.
    let top = if top.is_empty() && asking && !info.music_brainz_id.is_empty() { library_top(&name, &info.music_brainz_id) } else { top };
    let tracks_title = if top.is_empty() { "Songs" } else { "Popular" };
    let tracks_route = format!("artist-songs:{id}");
    if top.is_empty() && about.is_empty() && !asking
        && page.songs.is_empty() && page.about.is_empty()
        && page.tracks_title == tracks_title
        && page.tracks_route == tracks_route
        && page.tracks_action == "All songs"
        && !page.shelves.iter().any(|s| s.title == "Fans also like")
    {
        return None;
    }
    let mut page = page.clone();
    page.tracks_title = tracks_title.into();
    page.tracks_route = tracks_route;
    page.tracks_action = "All songs".into();
    page.songs = top;
    for song in &mut page.songs {
        for credit in song.artists.iter_mut().chain(&mut song.album_artists) {
            if credit.id == id && credit.music_brainz_id.is_empty() {
                credit.music_brainz_id.clone_from(&info.music_brainz_id);
            }
        }
    }
    page.about = about;
    page.shelves.retain(|s| s.title != "Fans also like" && s.title != "Not in your library");
    if !asking {
        return Some(page);
    }
    // With requests switched on: what they've made that isn't here, which takes a moment
    // longer to find, so the rest is shown meanwhile.
    publish(page.clone());
    page.shelves.extend(missing_albums(&name, &info.music_brainz_id, &page));
    Some(page)
}

fn albums(client: &Client, sort: usize) -> ApiResult<PageData> {
    let sort = sort.min(ALBUM_SORTS.len() - 1);
    let list = ALBUM_SORTS[sort].1.clone();
    let albums = client.album_list(&list, GRID_PAGE, 0)?;
    let more = (albums.len() as u32 == GRID_PAGE).then(|| list.clone());
    Ok(PageData {
        title: "Albums".into(),
        empty: match (albums.is_empty(), &list) {
            (false, _) => String::new(),
            (true, AlbumList::Starred) => {
                "Albums you like show up here. Open an album and click its heart.".into()
            }
            (true, _) => "No albums in your library yet.".into(),
        },
        grid: albums.iter().map(CardData::album).collect(),
        more,
        sorts: ALBUM_SORTS.iter().map(|s| s.0.to_string()).collect(),
        sort,
        ..Default::default()
    })
}

fn artists(client: &Client) -> ApiResult<PageData> {
    let artists = client.artists()?;
    Ok(PageData {
        title: "Artists".into(),
        empty: if artists.is_empty() { "No artists in your library yet.".into() } else { String::new() },
        grid: artists
            .iter()
            .map(|a| CardData { subtitle: count(a.album_count, "album"), ..CardData::artist(a) })
            .collect(),
        ..Default::default()
    })
}

fn genre_card(genre: &crate::subsonic::Genre) -> CardData {
    CardData {
        kind: Kind::Genre,
        id: genre.name.clone(),
        title: genre.name.clone(),
        subtitle: format!("{}, {}", count(genre.album_count, "album"), count(genre.song_count, "song")),
        cover: String::new(),
    }
}

fn genres(client: &Client) -> ApiResult<PageData> {
    let mut genres = client.genres()?;
    genres.retain(|g| !g.name.is_empty());
    genres.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Ok(PageData {
        title: "Genres".into(),
        empty: if genres.is_empty() { "None of your music has a genre tag.".into() } else { String::new() },
        grid: genres.iter().map(genre_card).collect(),
        ..Default::default()
    })
}

fn genre(client: &Client, name: &str) -> ApiResult<PageData> {
    let list = AlbumList::ByGenre(name.to_string());
    let albums = client.album_list(&list, GRID_PAGE, 0)?;
    let more = (albums.len() as u32 == GRID_PAGE).then_some(list);
    Ok(PageData {
        title: name.to_string(),
        empty: if albums.is_empty() { "No albums are tagged with this genre.".into() } else { String::new() },
        grid: albums.iter().map(CardData::album).collect(),
        more,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(album: &str, at: i64) -> crate::asked::Asked {
        crate::asked::Asked { album: album.into(), title: format!("Album {at}"), artist: "Finch".into(), at, ..Default::default() }
    }

    fn coming(album: &str, number: i64, progress: Option<u8>) -> crate::requests::wire::PendingView {
        use crate::requests::wire::{LidarrNumber, MusicBrainzId};
        crate::requests::wire::PendingView {
            id: LidarrNumber::new(number).unwrap(), album: MusicBrainzId::new(album).unwrap(),
            title: format!("Album {number}"), artist: "Finch".into(), removable: true, progress,
        }
    }

    const ALBUMS: [&str; 4] = ["", "c9800000-0000-4000-a000-000000000001", "c9800000-0000-4000-a000-000000000002", "c9800000-0000-4000-a000-000000000003"];

    /// C98: the newest request is the first row whatever its state. (Before: one that was being
    /// looked for stood below every older one that was only "Asked", at the very bottom.)
    #[test]
    fn c98_the_newest_request_is_the_first_row_of_asked_for() {
        let mut known = nexus_core::requests::AskedFor::default();
        let turn = known.ask(11);
        let _ = known.history(11, turn, vec![asked(ALBUMS[3], 3), asked(ALBUMS[2], 2), asked(ALBUMS[1], 1)]);
        let rows = |page: &PageData| page.songs.iter().map(|row| format!("{}: {}", row.title, row.artist)).collect::<Vec<_>>();
        let first = asked_for_page(11, &known).unwrap();
        assert_eq!(rows(&first), ["Album 3: Finch • Asked", "Album 2: Finch • Asked", "Album 1: Finch • Asked"]);
        assert_eq!((first.tracks_title.as_str(), &first.request_ids), ("Asked for · Checking progress…", &vec![0, 0, 0]));
        let _ = known.pending(11, Ok(vec![coming(ALBUMS[1], 1, Some(42)), coming(ALBUMS[3], 3, None)]), true);
        let page = asked_for_page(11, &known).unwrap();
        assert_eq!(rows(&page), ["Album 3: Finch • Being looked for", "Album 2: Finch • Asked", "Album 1: Finch • Downloading, 42%"]);
        assert_eq!((page.tracks_title.as_str(), &page.request_ids), ("Asked for", &vec![3, 0, 1]), "the menus' numbers go with their rows");
    }

    /// C95's rule, with C98's: a new album joins the rows on screen, which keep their
    /// progress, their order and their menus; never bare history in their place.
    #[test]
    fn c95_a_new_album_does_not_replace_progress_with_bare_history() {
        let mut known = nexus_core::requests::AskedFor::default();
        let turn = known.ask(11);
        let _ = known.history(11, turn, vec![asked(ALBUMS[2], 2), asked(ALBUMS[1], 1)]);
        let _ = known.pending(11, Ok(vec![coming(ALBUMS[1], 1, Some(42)), coming(ALBUMS[2], 2, Some(7))]), true);
        let before = asked_for_page(11, &known).unwrap();
        let turn = known.ask(11);
        let _ = known.history(11, turn, vec![asked(ALBUMS[3], 3), asked(ALBUMS[2], 2), asked(ALBUMS[1], 1)]);
        let page = asked_for_page(11, &known).unwrap();
        assert_eq!((page.songs[0].artist.as_str(), &page.songs[1..], &page.request_ids), ("Finch • Asked", &before.songs[..], &vec![0, 2, 1]));
        assert_eq!(page.tracks_title, "Asked for");
        // Never removal rights across connections.
        let turn = known.ask(12);
        let _ = known.history(12, turn, vec![asked(ALBUMS[2], 2)]);
        assert_eq!(asked_for_page(12, &known).unwrap().request_ids, [0]);
    }

    #[test]
    fn c95_the_history_answer_survives_a_failed_progress_read_without_removal_rights() {
        let mut known = nexus_core::requests::AskedFor::default();
        let turn = known.ask(11);
        assert!(asked_for_page(11, &known).is_none(), "nothing read yet: \u{201c}Checking requests…\u{201d} stays");
        let _ = known.history(11, turn, vec![asked(ALBUMS[1], 1)]);
        let first = asked_for_page(11, &known).unwrap();
        assert!(first.local && first.request_page && first.empty.is_empty() && first.request_connection == 11);
        let _ = known.pending(11, Err("Can't be read.".into()), true);
        let page = asked_for_page(11, &known).unwrap();
        assert_eq!((page.songs[0].artist.as_str(), page.request_ids.as_slice(), page.empty.as_str()), ("Finch • Asked", &[0][..], "Can't be read."));
        // Nothing asked for at all: said, once it is known.
        let turn = known.ask(12);
        let _ = known.history(12, turn, Vec::new());
        assert!(asked_for_page(12, &known).is_none());
        let _ = known.pending(12, Ok(Vec::new()), true);
        assert_eq!(asked_for_page(12, &known).unwrap().empty, nexus_core::nexus::requests::APP_EMPTY);
    }

    /// C98: the album goes from "Not in your library" to "Albums" in one step, and nothing
    /// else on the page changes.
    #[test]
    fn c98_an_album_that_came_in_goes_to_the_albums_and_the_rest_stays() {
        let card = |kind: Kind, id: &str, title: &str| CardData { kind, id: id.into(), title: title.into(), ..Default::default() };
        let shelf = |title: &str, cards: Vec<CardData>| ShelfData { title: title.into(), cards, ..Default::default() };
        let page = PageData {
            title: "Slow Signal".into(), meta: "1 album".into(), about: "Who they are".into(), tracks_title: "Popular".into(),
            songs: vec![Song { id: "s".into(), ..Default::default() }],
            shelves: vec![
                shelf("Albums", vec![card(Kind::Album, "a1", "Long Hours")]),
                shelf("Singles and EPs", vec![card(Kind::Album, "a0", "First")]),
                shelf(NOT_HERE, vec![card(Kind::Request, "m1", "Sky"), card(Kind::Request, "m2", "Tides")]),
            ],
            ..Default::default()
        };
        let album = |id: &str, title: &str| nexus_core::requests::LibraryAlbum { id: id.into(), title: title.into(), artist: "Slow Signal".into(), ..Default::default() };
        let mut library = nexus_core::requests::Snapshot { albums: vec![album("a1", "Long Hours"), album("a0", "First")], ..Default::default() };
        assert!(!an_album_came_in(&page, &library));
        library.albums.push(album("a2", "Tides"));
        assert!(an_album_came_in(&page, &library));

        let now = PageData {
            title: "Slow Signal".into(), meta: "2 albums".into(), can_play: true, play: PlaySource::Albums(vec!["a2".into(), "a1".into()]),
            shelves: vec![
                shelf("Albums", vec![card(Kind::Album, "a2", "Tides"), card(Kind::Album, "a1", "Long Hours")]),
                shelf("Singles and EPs", vec![card(Kind::Album, "a0", "First")]),
            ],
            ..Default::default()
        };
        let shown = with_library_albums(&page, now.clone());
        assert!(!an_album_came_in(&shown, &library));
        let mut rest = shown.shelves.clone();
        assert_eq!(rest.pop(), Some(shelf(NOT_HERE, vec![card(Kind::Request, "m1", "Sky")])));
        assert_eq!(rest, now.shelves);
        assert_eq!((shown.about, shown.songs, shown.tracks_title, shown.meta, shown.play), (page.about.clone(), page.songs.clone(), page.tracks_title.clone(), now.meta, now.play.clone()));
        // The last one: the shelf goes with it. None of it on a page made while out of reach.
        let last = PageData { shelves: vec![shelf(NOT_HERE, vec![card(Kind::Request, "m2", "Tides")])], ..page.clone() };
        assert_eq!(with_library_albums(&last, PageData { shelves: rest.clone(), ..Default::default() }).shelves, rest);
        assert!(!an_album_came_in(&PageData { local: true, ..page }, &library));
    }

    #[test]
    fn strips_markup_from_biographies() {
        let bio = "A trio from Leeds &amp; beyond. <a target='_blank' href=\"https://last.fm/x\">Read more on Last.fm</a>";
        assert_eq!(plain_text(bio), "A trio from Leeds & beyond.");
    }

    #[test]
    fn narrows_a_search_to_one_kind() {
        let cards = |count: usize, kind: Kind| -> Vec<CardData> {
            (0..count).map(|n| CardData { kind, id: n.to_string(), title: format!("Card {n}"), ..Default::default() }).collect()
        };
        let shelf = |title: &str, count: usize, kind: Kind| ShelfData { title: title.into(), route: String::new(), wrap: false, cards: cards(count, kind) };
        let whole = PageData {
            songs: (0..9).map(|n| Song { id: n.to_string(), title: format!("Song {n}"), ..Default::default() }).collect(),
            lead: vec![shelf("Artists", 2, Kind::Artist)],
            shelves: vec![shelf("Albums", 8, Kind::Album)],
            offers_title: "Not in your library".into(),
            offers_note: nexus_core::nexus::requests::APP_REQUEST_ANY.into(),
            offers: (0..6).map(|n| OfferData { title: format!("Offer {n}"), ..Default::default() }).collect(),
            tail: vec![shelf("Artists", 7, Kind::OutsideArtist)],
            context: "“words”".into(),
            ..Default::default()
        };
        // All: the top few songs of each list, with a way to the rest.
        let all = search_view(&whole, 0);
        assert_eq!((all.songs.len(), all.offers.len()), (4, 4));
        assert_eq!((all.tracks_route.as_str(), all.offers_route.as_str()), ("filter:1", "filter:1"));
        assert_eq!(all.lead[0].route, "");
        assert_eq!((all.shelves[0].route.as_str(), all.tail[0].route.as_str()), ("filter:3", "filter:2"));
        // Songs: every song, in the library and out of it, and nothing else.
        let songs = search_view(&whole, 1);
        assert_eq!((songs.songs.len(), songs.offers.len()), (9, 6));
        assert!(songs.lead.is_empty() && songs.shelves.is_empty() && songs.tail.is_empty() && songs.tracks_route.is_empty());
        // Artists: the library's and the others', on as many rows as they need.
        let artists = search_view(&whole, 2);
        assert!(artists.songs.is_empty() && artists.offers.is_empty() && artists.lead.is_empty());
        assert_eq!((artists.shelves.len(), artists.shelves[0].cards.len(), artists.shelves[0].wrap), (1, 2, true));
        assert_eq!((artists.tail[0].cards.len(), artists.tail[0].wrap, artists.offers_title.as_str()), (7, true, "Not in your library"));
        // Albums: there are none beyond the library, so that heading goes.
        let albums = search_view(&whole, 3);
        assert_eq!((albums.shelves[0].cards.len(), albums.tail.len(), albums.offers_title.as_str()), (8, 0, ""));
        // A kind with nothing says so, unless more is still being looked for.
        let bare = PageData { songs: whole.songs.clone(), context: "“words”".into(), ..Default::default() };
        assert_eq!(search_view(&bare, 3).empty, "No albums found for “words”.");
        let looking = PageData { offers_title: "Not in your library".into(), offers_note: "Looking for songs…".into(), ..bare.clone() };
        assert_eq!(search_view(&looking, 3).empty, "");
        assert_eq!(search_view(&looking, 3).offers_note, "Looking for songs…");
    }

    #[test]
    fn a_search_whose_outside_lookups_failed_keeps_saying_so_with_try_again() {
        // Nothing in the library and nothing found beyond it, because the lookups failed:
        // the note and "Try again" stay, in every chip, never a bare "nothing".
        let found = nexus_core::requests::Outside { note: nexus_core::requests::COULD_NOT_LOOK.into(), failed: true, ..Default::default() };
        let base = PageData { empty: "Nothing in your library matches “words”.".into(), context: "“words”".into(), ..Default::default() };
        let whole = with_outside(&base, &found);
        assert!(whole.offers_retry);
        for filter in 0..SEARCH_FILTERS.len() {
            let shown = search_view(&whole, filter);
            assert_eq!((shown.offers_title.as_str(), shown.offers_note.as_str(), shown.offers_retry),
                ("Not in your library", nexus_core::requests::COULD_NOT_LOOK, true), "chip {filter}");
        }
        // Found nothing and nothing failed: said as before, with nothing to try again.
        let quiet = nexus_core::requests::Outside { note: "Nothing else was found beyond your library.".into(), ..Default::default() };
        let shown = search_view(&with_outside(&base, &quiet), 0);
        assert_eq!((shown.offers_note.as_str(), shown.offers_retry), ("Nothing else was found beyond your library.", false));
        assert_eq!(search_view(&with_outside(&base, &quiet), 1).offers_title, "");
    }

    #[test]
    fn a_search_is_wanted_while_it_is_on_screen_or_the_newest_for_the_words_on_screen() {
        let mut searches = Searches::new();
        searches.shown(1, "search:a");
        searches.started("search:a", 1);
        assert!(searches.wanted(1, "search:a") && searches.newest("search:a", 1));
        // Other words searched: A's fetch is no longer wanted, though still A's newest.
        searches.shown(2, "search:b");
        searches.started("search:b", 2);
        assert!(!searches.wanted(1, "search:a"));
        assert!(searches.newest("search:a", 1));
        // Back to A with the page kept (no new fetch): A's fetch is wanted again.
        searches.shown(3, "search:a");
        assert!(searches.wanted(1, "search:a"));
        // A fetched again ("Try again"): the earlier fetch is neither wanted nor the newest.
        searches.shown(4, "search:a");
        searches.started("search:a", 4);
        assert!(!searches.wanted(1, "search:a") && !searches.newest("search:a", 1));
        assert!(searches.wanted(4, "search:a"));
        // An album opened: no search is wanted.
        searches.shown(5, "album:x");
        assert!(!searches.wanted(4, "search:a") && !searches.wanted(2, "search:b"));
        // A finished fetch is no longer listed; an earlier one finishing leaves the newest.
        searches.finished("search:a", 1);
        assert!(searches.newest("search:a", 4));
        searches.finished("search:a", 4);
        assert!(!searches.newest("search:a", 4));
    }

    #[test]
    fn cached_pages_survive_a_round_trip() {
        let page = PageData {
            title: "Glass Meridian".into(),
            star: Some(("albumId".into(), "al-1".into())),
            songs: vec![Song { id: "s1".into(), title: "Aperture".into(), duration: 45, ..Default::default() }],
            more: Some(AlbumList::ByGenre("Jazz".into())),
            play: PlaySource::Albums(vec!["al-1".into()]),
            ..Default::default()
        };
        let json = serde_json::to_string(&page).unwrap();
        assert_eq!(serde_json::from_str::<PageData>(&json).unwrap(), page);
    }

    #[test]
    fn artist_page_with_popular_shows_all_songs_control_and_never_builds_or_requests_fans_also_like() {
        use std::io::Write;
        use std::sync::{Arc, Mutex};

        let asked: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        let server = crate::subsonic::fake::server(move |path, _, stream| {
            seen.lock().unwrap().push(path.to_string());
            if path.starts_with("/rest/getArtist?") {
                crate::subsonic::fake::ok(
                    stream,
                    r#""artist":{"id":"art-1","name":"Alder","coverArt":"ar-1","album":[{"id":"al-1","name":"First Light","artist":"Alder","artistId":"art-1","year":2022}]}"#,
                );
            } else if path.starts_with("/rest/getArtistInfo2?") {
                crate::subsonic::fake::ok(
                    stream,
                    r#""artistInfo2":{"biography":"Formed in Leeds.","musicBrainzId":"mbid-alder","similarArtist":[{"id":"art-sim","name":"Should Not Show"}]}"#,
                );
            } else if path.starts_with("/rest/getTopSongs?") {
                crate::subsonic::fake::ok(
                    stream,
                    r#""topSongs":{"song":[{"id":"s1","title":"Beacon","artist":"Alder","artistId":"art-1","artists":[{"id":"art-1","name":"Alder"}]},{"id":"s2","title":"Lantern","artist":"Alder","artistId":"art-1"}]}"#,
                );
            } else {
                crate::subsonic::fake::ok(stream, "");
            }
            let _ = stream.flush();
        });
        let client = Client::new(&server, "tester", "secret");

        let base = artist(&client, "art-1").unwrap();
        assert_eq!((base.tracks_title.as_str(), base.tracks_route.as_str(), base.tracks_action.as_str()), ("Songs", "artist-songs:art-1", "All songs"));
        assert!(base.songs.is_empty());
        assert!(!base.shelves.iter().any(|s| s.title == "Fans also like"));

        let enriched = artist_extras_with(&client, "art-1", &base, false, &mut |_| {}).unwrap();
        assert_eq!((enriched.tracks_title.as_str(), enriched.tracks_route.as_str(), enriched.tracks_action.as_str()), ("Popular", "artist-songs:art-1", "All songs"));
        assert_eq!(enriched.songs.len(), 2);
        assert_eq!(enriched.about, "Formed in Leeds.");
        assert_eq!(enriched.songs[0].artists[0].music_brainz_id, "mbid-alder");
        assert!(!enriched.shelves.iter().any(|s| s.title == "Fans also like"));

        let requests = asked.lock().unwrap();
        let info_calls: Vec<&String> = requests.iter().filter(|p| p.starts_with("/rest/getArtistInfo2?")).collect();
        assert_eq!(info_calls.len(), 1);
        assert!(info_calls[0].contains("count=0"), "artist info must ask for 0 similar artists: {}", info_calls[0]);
        assert!(!requests.iter().any(|p| p.contains("includeNotPresent=true") || p.starts_with("/rest/getSimilarSongs")));
    }

    #[test]
    fn artist_page_without_popular_uses_songs_heading_and_keeps_all_songs_control() {
        use std::io::Write;

        let server = crate::subsonic::fake::server(move |path, _, stream| {
            if path.starts_with("/rest/getArtist?") {
                crate::subsonic::fake::ok(
                    stream,
                    r#""artist":{"id":"art-2","name":"Quiet Cove","coverArt":"ar-2","album":[{"id":"al-2","name":"Low Tide","artist":"Quiet Cove","artistId":"art-2","year":2021}]}"#,
                );
            } else if path.starts_with("/rest/getArtistInfo2?") {
                crate::subsonic::fake::ok(
                    stream,
                    r#""artistInfo2":{"biography":"","musicBrainzId":"","similarArtist":[{"id":"art-sim","name":"Ignored"}]}"#,
                );
            } else if path.starts_with("/rest/getTopSongs?") {
                crate::subsonic::fake::ok(stream, r#""topSongs":{"song":[]}"#);
            } else {
                crate::subsonic::fake::ok(stream, "");
            }
            let _ = stream.flush();
        });
        let client = Client::new(&server, "tester", "secret");

        let base = artist(&client, "art-2").unwrap();
        let final_page = artist_extras_with(&client, "art-2", &base, false, &mut |_| {}).unwrap_or(base.clone());
        assert_eq!((final_page.tracks_title.as_str(), final_page.tracks_route.as_str(), final_page.tracks_action.as_str()), ("Songs", "artist-songs:art-2", "All songs"));
        assert!(final_page.songs.is_empty());
        assert!(!final_page.shelves.iter().any(|s| s.title == "Fans also like"));

        // Even a stale cached page carrying old Popular rows and "Fans also like" is cleaned up.
        let stale = PageData {
            tracks_title: "Popular".into(),
            songs: vec![Song { id: "old".into(), title: "Old".into(), ..Default::default() }],
            shelves: vec![ShelfData { title: "Fans also like".into(), ..Default::default() }],
            ..base
        };
        let cleaned = artist_extras_with(&client, "art-2", &stale, false, &mut |_| {}).unwrap();
        assert_eq!((cleaned.tracks_title.as_str(), cleaned.tracks_route.as_str(), cleaned.tracks_action.as_str()), ("Songs", "artist-songs:art-2", "All songs"));
        assert!(cleaned.songs.is_empty());
        assert!(!cleaned.shelves.iter().any(|s| s.title == "Fans also like"));
    }

    #[test]
    fn artist_page_with_requests_on_keeps_not_in_your_library_and_omits_fans_also_like() {
        use std::io::Write;
        use std::sync::{Arc, Mutex};

        let asked: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        let server = crate::subsonic::fake::server(move |path, _, stream| {
            seen.lock().unwrap().push(path.to_string());
            if path.starts_with("/rest/getArtist?") {
                crate::subsonic::fake::ok(
                    stream,
                    r#""artist":{"id":"art-req","name":"Alder","coverArt":"ar-req","album":[{"id":"al-1","name":"Owned Record","artist":"Alder","artistId":"art-req","year":2020}]}"#,
                );
            } else if path.starts_with("/rest/getArtistInfo2?") {
                crate::subsonic::fake::ok(
                    stream,
                    r#""artistInfo2":{"biography":"Bio.","musicBrainzId":"mbid-alder","similarArtist":[{"id":"art-sim","name":"No Shelf"}]}"#,
                );
            } else if path.starts_with("/rest/getTopSongs?") {
                crate::subsonic::fake::ok(stream, r#""topSongs":{"song":[]}"#);
            } else {
                crate::subsonic::fake::ok(stream, "");
            }
            let _ = stream.flush();
        });

        let _scene = crate::pins::Scene::new()
            .answer("GET lidarr.test/api/v1/artist", "[]")
            .answer(
                "GET musicbrainz.org/ws/2/release-group?artist=mbid-alder",
                r#"{"release-groups":[{"id":"rg-miss","title":"Missing Record","primary-type":"Album","first-release-date":"2024-05-01"}]}"#,
            )
            .answer("GET api.listenbrainz.org/1/popularity/top-recordings-for-artist/mbid-alder", "[]")
            .enter();

        let client = Client::new(&server, "tester", "secret");
        let base = artist(&client, "art-req").unwrap();
        let page = artist_extras(&client, "art-req", &base, &mut |_| {}).unwrap();
        let missing = page.shelves.iter().find(|s| s.title == "Not in your library").expect("Requests shelf must remain");
        assert_eq!(missing.cards.len(), 1);
        assert_eq!(missing.cards[0].title, "Missing Record");
        assert!(!page.shelves.iter().any(|s| s.title == "Fans also like"));
        assert!(asked.lock().unwrap().iter().any(|p| p.starts_with("/rest/getArtistInfo2?") && p.contains("count=0")));
    }

    #[test]
    fn artist_all_songs_page_works_offline_from_library_copy_in_a_to_z_order() {
        use nexus_core::model::Credit;

        let credit = |id: &str, name: &str| Credit { id: id.into(), name: name.into(), music_brainz_id: String::new() };
        let library = crate::search::Library {
            artists: vec![CardData { kind: Kind::Artist, id: "art-1".into(), title: "Alder".into(), cover: "ar-1".into(), ..Default::default() }],
            songs: vec![
                Song { id: "s2".into(), title: "Pinecone".into(), album: "Own".into(), artist: "Alder".into(), artist_id: "art-1".into(), duration: 200, ..Default::default() },
                Song {
                    id: "s1".into(),
                    title: "Acorn".into(),
                    album: "Guest Record".into(),
                    artist: "Birch feat. Alder".into(),
                    artist_id: "art-2".into(),
                    artists: vec![credit("art-2", "Birch"), credit("art-1", "Alder")],
                    duration: 180,
                    ..Default::default()
                },
                Song { id: "s3".into(), title: "Other Alder".into(), album: "Different".into(), artist: "Alder".into(), artist_id: "art-other".into(), duration: 150, ..Default::default() },
            ],
            ..Default::default()
        };
        let index = crate::search::Index::new(library);
        let offline = Client::new("http://127.0.0.1:9", "tester", "secret");
        offline.set_offline(true);

        let page = artist_songs_from(Some(&index), &[], &offline, "art-1");
        assert_eq!((page.label.as_str(), page.title.as_str(), page.cover.as_str()), ("All songs", "Alder", "ar-1"));
        assert!(page.local && page.can_play && page.show_album && page.show_cover && page.show_number && page.cover_round);
        let titles: Vec<&str> = page.songs.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Acorn", "Pinecone"]);
        assert_eq!(Route::parse("artist-songs:art-1"), Some(Route::ArtistSongs("art-1".into())));
        assert_eq!(Route::ArtistSongs("art-1".into()).cache_key(), "artist-songs:art-1");
    }

    #[test]
    fn c71_r2_artist_page_opens_offline_from_library_and_downloads_without_popular_or_load_error() {
        use nexus_core::model::Credit;
        let credit = |id: &str, name: &str| Credit { id: id.into(), name: name.into(), music_brainz_id: String::new() };
        let library = crate::search::Library {
            artists: vec![CardData { kind: Kind::Artist, id: "art-1".into(), title: "Slow Signal".into(), cover: "ar-1".into(), ..Default::default() }],
            songs: vec![
                Song { id: "s1".into(), title: "Hour One".into(), album: "Long Hours".into(), album_id: "al-1".into(), year: 2023, artist: "Slow Signal".into(), artist_id: "art-1".into(), album_artists: vec![credit("art-1", "Slow Signal")], cover_art: "c-1".into(), duration: 240, ..Default::default() },
                Song { id: "s2".into(), title: "Hour Two".into(), album: "Long Hours".into(), album_id: "al-1".into(), year: 2023, artist: "Slow Signal".into(), artist_id: "art-1".into(), album_artists: vec![credit("art-1", "Slow Signal")], cover_art: "c-1".into(), duration: 200, ..Default::default() },
            ],
            ..Default::default()
        };
        let index = crate::search::Index::new(library);
        let dl_only = Song { id: "s3".into(), title: "Bonus Signal".into(), album: "Side B".into(), album_id: "al-2".into(), year: 2025, artist: "Slow Signal".into(), artist_id: "art-1".into(), album_artists: vec![credit("art-1", "Slow Signal")], cover_art: "c-2".into(), duration: 180, ..Default::default() };

        let page = artist_offline(Some(&index), &[dl_only.clone()], "art-1");
        assert!(page.local && page.empty.is_empty());
        assert_eq!((page.label.as_str(), page.title.as_str(), page.cover.as_str()), ("Artist", "Slow Signal", "ar-1"));
        assert_eq!((page.tracks_title.as_str(), page.tracks_route.as_str(), page.tracks_action.as_str()), ("Songs", "artist-songs:art-1", "All songs"));
        assert!(page.songs.is_empty(), "Popular is left out offline");
        let albums = page.shelves.iter().find(|s| s.title == "Albums").expect("Albums shelf");
        let album_ids: Vec<&str> = albums.cards.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(album_ids, ["al-2", "al-1"], "newest album first, including download-only album");

        // All songs also merges downloads with library copy offline.
        let offline = Client::new("http://127.0.0.1:9", "tester", "secret");
        offline.set_offline(true);
        let all = artist_songs_from(Some(&index), &[dl_only], &offline, "art-1");
        let titles: Vec<&str> = all.songs.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Bonus Signal", "Hour One", "Hour Two"]);

        // artist_extras does nothing for an offline/local artist page.
        assert!(artist_extras_with(&offline, "art-1", &page, false, &mut |_| {}).is_none());
    }

    #[test]
    fn c71_r2_artist_page_offline_with_nothing_kept_uses_page_words_not_load_error() {
        let offline = Client::new("http://127.0.0.1:9", "tester", "secret");
        offline.set_offline(true);
        let page = artist_with_downloads(&offline, "art-unknown", &[]).expect("opens without load error");
        assert!(page.local && !page.can_play);
        assert!(page.shelves.is_empty() && page.tracks_route.is_empty());
        assert!(page.empty.contains("Nothing by this artist"), "page's own words: {}", page.empty);
    }
}

#[cfg(test)]
mod outside_search_tests {
    use super::*;
    use nexus_core::requests::{Outside, SearchUpdate};

    fn initial() -> PageData {
        let mut page = PageData { context: "“Low Tide”".into(), empty: "No local matches".into(), ..Default::default() };
        begin_outside(&mut page, 42);
        page
    }

    fn snapshot(ready: bool, requested: bool) -> SearchUpdate {
        let song = crate::musicbrainz::SongOffer { album: "r".into(), title: "Low Tide".into(), ..Default::default() };
        let album = nexus_core::offer::Offer { album: "r".into(), title: "Rain".into(), requested, ..Default::default() };
        SearchUpdate {
            outside: Outside { note: "More".into(), songs: vec![(song, requested)], albums: vec![album], ..Default::default() },
            marks_ready: ready,
        }
    }

    #[test]
    fn outside_search_ends_while_a_recording_body_is_still_held() {
        use nexus_core::http::{Failure, Http, Request, Response};
        use nexus_core::requests::{Library, Services, Snapshot, search_progressive};
        use std::sync::{Arc, Mutex, mpsc};
        use std::time::Duration;

        struct Held(mpsc::Sender<()>, Arc<Mutex<mpsc::Receiver<()>>>);
        impl Http for Held {
            fn send(&self, request: &Request) -> Result<Response, Failure> {
                if request.url.contains("/recording?") {
                    let (began, body) = (self.0.clone(), self.1.clone());
                    return Ok(Response::new(200, vec![], move || {
                        began.send(()).unwrap();
                        // Never reply. The test closes the socket only after the page has ended.
                        let _ = body.lock().unwrap().recv();
                        Err("closed".into())
                    }));
                }
                Ok(Response::new(200, vec![], || Ok("[]".into())))
            }
        }
        let (began, waiting) = mpsc::channel();
        let (socket, body) = mpsc::channel();
        let mut page = initial();
        page.songs.push(Song { id: "local".into(), ..Default::default() });
        let key = "search:Low Tide";
        let state = Arc::new(Mutex::new(Searches::new()));
        state.lock().unwrap().shown(7, key);
        state.lock().unwrap().started(key, 7);
        let active = state.clone();
        let worker = std::thread::spawn(move || {
            let http = Arc::new(Held(began, Arc::new(Mutex::new(body))));
            let lidarr = nexus_core::lidarr::Lidarr::new("http://lidarr.test", "fixture", None, http.clone());
            let listenbrainz = nexus_core::listenbrainz::ListenBrainz::new(http.clone());
            let musicbrainz = nexus_core::musicbrainz::MusicBrainz::new(http, listenbrainz.clone());
            search_progressive(
                Services { lidarr: &lidarr, musicbrainz: &musicbrainz, listenbrainz: &listenbrainz },
                &|| Arc::new(Snapshot::default()) as Arc<dyn Library>, &nexus_core::lidarr::Offers::new(), &|| true, &|| Some(vec![]),
                Arc::new(move || active.lock().unwrap().wanted(7, key)), "Low Tide",
                &mut |_| panic!("a lost answer published a result"),
            )
        });
        waiting.recv_timeout(Duration::from_secs(5)).unwrap();
        // Fire the window's deadline without spending a real server turn in the test.
        let failed = state.lock().unwrap().expire(key, 7, Some(&page)).unwrap();
        assert!(failed.offers_retry && failed.outside_search.as_ref().unwrap().done);
        assert!(!failed.offers_note.starts_with("Looking") && !failed.can_request("r"));
        assert_eq!(failed.songs[0].id, "local");
        assert!(!state.lock().unwrap().wanted(7, key));
        assert!(!worker.is_finished());
        drop(socket);
        assert!(worker.join().unwrap().is_err());
    }

    #[test]
    fn outside_search_timeout_keeps_cards_and_cannot_end_a_retry_or_a_finished_page() {
        let mut searches = Searches::new();
        let page = search_update(&initial(), &snapshot(true, true), false);
        let key = "search:Low Tide";
        searches.shown(1, key);
        searches.started(key, 1);
        searches.shown(2, key);
        searches.started(key, 2);
        assert!(searches.expire(key, 1, Some(&page)).is_none());
        let failed = searches.expire(key, 2, Some(&page)).unwrap();
        assert!(same_search_slots(&search_view(&page, 0), &search_view(&failed, 0)));
        assert!(!failed.can_request("r") && failed.offers_retry);
        searches.shown(3, key);
        searches.started(key, 3);
        searches.finished(key, 3);
        assert!(searches.expire(key, 3, Some(&page)).is_none());
    }

    #[test]
    fn outside_search_reserves_both_shelves_and_keeps_the_local_items() {
        let mut base = initial();
        assert!(base.empty.is_empty());
        base.songs.push(Song { id: "local".into(), ..Default::default() });
        let first = search_view(&base, 0);
        let album = search_update(&base, &snapshot(false, false), false);
        let second = search_view(&album, 0);
        let mut found = snapshot(true, false);
        found.outside.artists.push(nexus_core::lidarr::ArtistOffer { id: "ck".into(), ..Default::default() });
        let last = search_view(&search_update(&base, &found, true), 0);
        for page in [&first, &second, &last] {
            assert_eq!(page.tail.iter().map(|s| s.title.as_str()).collect::<Vec<_>>(), ["Artists", "Albums"]);
            assert_eq!(page.songs[0].id, "local");
            assert!(page.empty.is_empty());
        }
        assert!(first.tail[1].cards.is_empty());
        assert_eq!(second.tail[1].cards[0].id, "r");
        assert_eq!(last.tail[1].cards[0].id, "r");
        assert_eq!(last.tail[0].cards[0].id, "ck");
        assert!(same_search_slots(&second, &last));
        let mut replaced = last.clone();
        replaced.tail[1].cards[0].id = "other".into();
        assert!(!same_search_slots(&last, &replaced));
        assert_eq!(search_view(&base, 2).tail[0].title, "Artists");
        assert_eq!(search_view(&base, 3).tail[0].title, "Albums");
        assert!(search_view(&base, 4).offers_title.is_empty());
    }

    #[test]
    fn outside_search_requires_confirmed_marks_and_preserves_a_later_change() {
        let base = initial();
        let pending = search_update(&base, &snapshot(false, false), false);
        assert!(!pending.can_request("r"));
        let mut confirmed = search_update(&base, &snapshot(true, false), false);
        assert!(confirmed.can_request("r"));
        let asked = search_update(&base, &snapshot(true, true), true);
        assert!(!asked.can_request("r") && asked.offers[0].requested);
        let mut missed = snapshot(false, false);
        missed.outside.failed = true;
        let failed = search_update(&base, &missed, true);
        assert!(failed.offers_retry && !failed.can_request("r"));
        mark_search_album(&mut confirmed, "r", true, None);
        let mut final_page = search_update(&base, &snapshot(true, false), true);
        carry_search_changes(&mut final_page, &confirmed);
        assert!(final_page.offers[0].requested && !final_page.can_request("r"));
        let mut another = search_update(&base, &snapshot(true, false), true);
        another.request_connection = 99;
        carry_search_changes(&mut another, &confirmed);
        assert!(another.can_request("r"));
        assert!(!serde_json::to_value(another).unwrap().as_object().unwrap().contains_key("outside_search"));
    }

    #[test]
    fn outside_search_sketch_follows_a_confirmation_before_the_card_arrives() {
        let mut found = snapshot(true, false);
        found.outside.songs[0].0.artist_name = "Skies".into();
        found.outside.albums[0].artist = "Skies".into();
        found.outside.albums[0].year = "2020".into();
        found.outside.songs[0].0.year = "2020".into();
        let mut songs_only = found.clone();
        songs_only.outside.albums.clear();
        let mut early = search_update(&initial(), &songs_only, false);
        mark_search_album(&mut early, "r", true, None);
        let mut late = search_update(&initial(), &found, true);
        carry_search_changes(&mut late, &early);
        assert!(late.offers[0].requested && late.requested("r"));
        assert_eq!(late.tail[0].cards[0].subtitle, "Skies • Requested");
        mark_search_album(&mut late, "r", false, None);
        assert_eq!(late.tail[0].cards[0].subtitle, "Skies • 2020");
    }

    #[test]
    fn outside_search_empty_and_error_states_keep_the_same_slots() {
        let base = initial();
        for failed in [false, true] {
            let update = SearchUpdate { outside: Outside { failed, ..Default::default() }, marks_ready: true };
            let page = search_update(&base, &update, true);
            for filter in 0..=3 {
                let first = search_view(&base, filter);
                let last = search_view(&page, filter);
                assert!(last.empty.is_empty() && same_search_slots(&first, &last));
                assert_eq!(first.offers_title, last.offers_title);
                assert_eq!(last.offers_retry, failed);
            }
        }
    }
}
