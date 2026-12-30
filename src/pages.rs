//! Turns server responses into the content of each page. Runs on worker threads.
//!
//! A page loads in two steps. `load` fetches only what the page can't be drawn without, in as
//! few round trips as possible. `enrich` then adds the extras (other albums by the artist,
//! biography, popular songs), which can be slow because the server may ask others for them.

use nexus_core::library::{SearchCopy, Waits};
use serde::{Deserialize, Serialize};

use crate::controller::{Route, count, length};
use crate::subsonic::{Album, AlbumList, ApiResult, Artist, Client, Credit, Playlist, Song};
use crate::ui;

mod stats;
pub(crate) mod december;
pub(crate) mod beyond;
mod outside_search;
pub(crate) use outside_search::same_search_slots;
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
            offered: ui::Offered::Free,
            plus: format!("Request “{}”", self.title).into(),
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
    /// The album it's on: MusicBrainz's name for it, and its title.
    pub album: String,
    pub album_title: String,
    pub title: String,
    pub artist: String,
    /// Performers credited on library songs shown as playlist recommendations (not persisted).
    #[serde(skip)]
    pub artists: Vec<Credit>,
    /// The first artist credited: MusicBrainz's name for them, and what they're called.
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
    /// Set when it's music that could be asked for: what is asked for by its button, how that
    /// stands, and where the library has it (empty: it does, and this PC doesn't know where).
    #[serde(skip)]
    pub(crate) what: Option<nexus_core::nexus::asks::What>,
    #[serde(skip)]
    pub(crate) mark: nexus_core::nexus::asks::Mark,
    #[serde(skip)]
    pub(crate) own: Option<String>,
    /// Its place on the album whose page this is.
    #[serde(skip)]
    pub(crate) number: String,
    /// It is the song that the page was opened for.
    #[serde(skip)]
    pub(crate) marked: bool,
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
    /// It was made from that copy too, and there was none, or nothing in it for this page: a
    /// newer copy has it made again (`Controller::fill_from_library`).
    #[serde(skip)]
    pub waits: Option<Waits>,
    /// Which copy of the library this search page's library finds came from (OL1).
    #[serde(skip)]
    pub(crate) search_copy: SearchCopy,
    /// Something that went wrong on this page, and the name of what can be done about it.
    #[serde(default)]
    pub notice: String,
    /// Nothing went wrong: it only says how something stands.
    #[serde(default)]
    pub notice_calm: bool,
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
    /// The songs were looked up in this PC's copy of the library: one without an id isn't in it.
    #[serde(skip)]
    pub looked_up: bool,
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
    /// On Home: the albums played most, more of them than its shelf shows (`been_a_while`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub often: Vec<CardData>,
    /// Shelves that go above the songs instead of below them.
    pub lead: Vec<ShelfData>,
    /// The label of a button beside the title, if the page has something to offer.
    pub action: String,
    /// The number of the verified Requests connection that supplied the rows.
    #[serde(skip)]
    pub request_connection: u64,
    #[serde(skip)]
    pub request_page: bool,
    /// What each row of the Requests page is, and the heading above it where a part begins.
    #[serde(skip)]
    pub(crate) asked: Vec<beyond::Asked>,
    /// The files on it that wait for somebody to say whether they are the right ones, as each
    /// row of `asked` has them (`Asked::held`).
    #[serde(skip)]
    pub(crate) held: Vec<beyond::HeldFile>,
    #[serde(skip)]
    pub(crate) asked_sections: Vec<String>,
    /// More has arrived than is listed.
    #[serde(skip)]
    pub(crate) more_arrived: bool,
    /// What the page shows that isn't in the library.
    #[serde(skip)]
    pub(crate) beyond: Option<beyond::Beyond>,
    /// Only on the view. Never write matched text into a page or song cache.
    #[serde(skip)]
    pub(crate) lyric_matches: std::collections::HashMap<String, String>,
    /// Music that isn't in the library: the section's heading, songs that could be asked
    /// for, and the shelves beneath them.
    pub offers_title: String,
    pub offers_note: String,
    /// What's beyond the library couldn't all be looked up (core's `Outside.failed`): the
    /// note says so and "Try again" is offered. Such a page is never kept as fresh.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub offers_retry: bool,
    /// The look beyond the library came to nothing. Such a page is looked for again by itself.
    #[serde(skip)]
    pub(crate) in_vain: Option<beyond::InVain>,
    /// What the songs among them are headed, if not "Songs".
    pub offers_heading: String,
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
        Route::Search(query) if !query.is_empty() => search_extras(query, page, wanted),
        Route::Album(id) => album_extras(client, id, page),
        Route::Artist(id) => artist_extras(client, id, page, publish),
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

/// Whether the page opened as `generation` is still the one on screen.
pub(crate) fn still_open(generation: u64) -> bool {
    SEARCHES.lock().is_ok_and(|searches| searches.shown.0 == generation)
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
        outside_search::narrow(&mut page, 0);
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
    outside_search::narrow(&mut page, filter);
    if page.beyond.is_some() && !page.offers_title.is_empty() {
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

pub(crate) fn requests_off(title: &str) -> PageData {
    PageData { title: title.into(), empty: crate::requests::status_text().into(), ..Default::default() }
}

/// The call this page is made from, or the page that says why there is none.
fn asking(label: &str) -> Result<(crate::requests::Connection, crate::asks::Client<'static>), PageData> {
    let connection = crate::requests::current().ok_or_else(|| requests_off(label))?;
    Ok((connection, crate::asks::Client::new(connection.context)))
}

/// (With "Try again" where that may help; and it is asked for again each time it is opened.)
fn no_answer(label: &str, trouble: nexus_core::nexus::asks::Trouble) -> PageData {
    PageData {
        label: label.into(), cover_round: label == "Artist", empty: trouble.sentence().into(), local: true,
        action: if trouble.may_pass() { "Try again".into() } else { String::new() }, offers_retry: true,
        in_vain: Some(beyond::InVain(Some(trouble))), ..Default::default()
    }
}

/// An artist as the wider world knows them (`beyond::artist`).
fn outside_artist(id: &str) -> PageData {
    let (connection, client) = match asking("Artist") { Ok(asking) => asking, Err(page) => return page };
    let Some(id) = nexus_core::nexus::asks::Mbid::new(id) else { return no_answer("Artist", nexus_core::nexus::asks::Trouble::NoAnswer) };
    match client.artist(id) {
        Ok((artist, albums, beside)) => beyond::artist(connection.number, &artist, albums, beside, crate::search::current().as_deref()),
        Err(trouble) => no_answer("Artist", trouble),
    }
}

/// An album that isn't in the library, or not all of it (`beyond::album`).
pub(crate) fn outside_album(id: &str) -> PageData {
    let (connection, client) = match asking("Album") { Ok(asking) => asking, Err(page) => return page };
    let Some(id) = nexus_core::nexus::asks::Mbid::new(id) else { return no_answer("Album", nexus_core::nexus::asks::Trouble::NoAnswer) };
    match client.album(id) {
        Ok((album, songs)) => beyond::album(connection.number, album, &songs, crate::search::current().as_deref()),
        Err(trouble) => no_answer("Album", trouble),
    }
}

/// What there is beyond the library for the words of a search, in one answer.
fn search_extras(query: &str, page: &PageData, wanted: &crate::requests::Wanted) -> Option<PageData> {
    let connection = crate::requests::current()?;
    if page.beyond.is_none() || page.request_connection != connection.number {
        return None;
    }
    let live: crate::requests::Wanted = {
        let wanted = wanted.clone();
        std::sync::Arc::new(move || wanted() && connection.still_selected())
    };
    let words = match nexus_core::nexus::asks::link(query) {
        Some(link) => link.ok()?,
        None => nexus_core::nexus::asks::Words::new(query)?,
    };
    let found = crate::asks::Client::for_search(connection.context, live.clone()).find(words, nexus_core::nexus::asks::Kinds::All);
    if !live() {
        return None;
    }
    if found.as_ref().is_err_and(|trouble| crate::asks::turned_away(*trouble)) {
        crate::requests::switched_off(connection.context);
        return None;
    }
    Some(beyond::searched(page, connection.number, found, crate::search::current().as_deref()))
}

/// What is on `page`, opened as `generation`, looked for once more beyond the library, without a
/// first drawing. None: nobody wants it any more, or requests went off.
pub(crate) fn again(route: &Route, page: &PageData, generation: u64) -> Option<PageData> {
    match route {
        Route::OutsideArtist(id) => Some(outside_artist(id)),
        Route::OutsideAlbum(id) => Some(outside_album(id)),
        Route::Search(query) => {
            let mut page = page.clone();
            // (The connection may be another than the one it was looked for under.)
            beyond::looking(&mut page, crate::requests::current()?.number);
            search_extras(query, &page, &(std::sync::Arc::new(move || still_open(generation)) as crate::requests::Wanted))
        }
        _ => None,
    }
}

/// Queue and import progress can be drawn before the access check returns.
pub(crate) fn opening_requests() -> PageData {
    PageData { title: "Requests".into(), request_page: true, local: true, action: "Find music".into(), empty: "Checking requests…".into(), ..Default::default() }
}

const MADE_FOR_YOU: &str = "Made for you";

/// The mix made to `rules` as Home names it, or no longer names it (None: it was deleted). A new one
/// goes where Home has it when it is read: behind the others of the person's own.
pub(crate) fn mix_changed(home: &mut PageData, rule: u64, rules: Option<&crate::mixes::Rules>) {
    let id = format!("rule:{rule}");
    let mut there = false;
    for shelf in &mut home.shelves {
        shelf.cards.retain_mut(|card| {
            if card.kind != Kind::Mix || card.id != id { return true; }
            there = true;
            let Some(rules) = rules else { return false };
            (card.title, card.subtitle) = (rules.name.clone(), rules.summary());
            true
        });
    }
    home.shelves.retain(|shelf| !shelf.cards.is_empty());
    let Some(rules) = rules.filter(|_| !there) else { return };
    let card = CardData { kind: Kind::Mix, id, title: rules.name.clone(), subtitle: rules.summary(), ..Default::default() };
    match home.shelves.iter_mut().find(|shelf| shelf.title == MADE_FOR_YOU) {
        Some(shelf) => {
            let at = shelf.cards.iter().rposition(|card| card.id.starts_with("rule:")).map_or(0, |at| at + 1);
            shelf.cards.insert(at, card);
        }
        None => home.shelves.insert(0, ShelfData { title: MADE_FOR_YOU.into(), cards: vec![card], ..Default::default() }),
    }
}

/// Adds the "Made for you" shelf at the front of Home from this PC's copy of the library,
/// if Home does not already have it (for example when Home was read before the first copy
/// arrived). Returns true if the shelf was added.
pub(crate) fn with_made_for_you(home: &mut PageData, index: Option<&crate::search::Index>) -> bool {
    if home.shelves.iter().any(|shelf| shelf.title == MADE_FOR_YOU) {
        return false;
    }
    let Some(shelf) = made_for_you_shelf(index) else { return false };
    home.shelves.insert(0, shelf);
    if home.empty == EMPTY_LIBRARY {
        home.empty.clear();
    }
    true
}

fn made_for_you_shelf(index: Option<&crate::search::Index>) -> Option<ShelfData> {
    let mixes: Vec<CardData> = index
        .map(crate::mixes::all)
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
    (!mixes.is_empty()).then(|| ShelfData { title: MADE_FOR_YOU.into(), route: String::new(), wrap: false, cards: mixes })
}

/// What Home and Songs say of a library with nothing in it.
const EMPTY_LIBRARY: &str = "Your library is empty. Add music to your music server and it will show up here.";

/// The page for one of the "Made for you" mixes.
fn mix(id: &str) -> PageData {
    let (copy, index) = crate::search::numbered().unzip();
    let made = index.and_then(|index| crate::mixes::one(&index, id));
    let waits = Waits::of(copy, made.as_ref().is_some_and(|made| !made.songs.is_empty()));
    let Some(mut made) = made else {
        return PageData {
            label: "Made for you".into(),
            title: "Mix".into(),
            show_number: true,
            empty: if copy.is_some() { "There isn't enough listening to make this mix from yet." } else { crate::search::missing().words() }.into(),
            waits,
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
        waits,
        context: made.title,
        songs: made.songs,
        ..Default::default()
    }
}

/// When each of the albums `wanted` was last heard, going by its songs: Aurral says it of a song
/// and never of an album. By `plays` (Recently played) too, as this PC's copy of the library can
/// be a day old. An album nobody has played isn't in it. (The phone's is `Mixes.albumsHeard`.)
fn last_heard<'a>(songs: &'a [Song], plays: &[(String, i64)], wanted: impl Fn(&str) -> bool) -> std::collections::HashMap<&'a str, i64> {
    let mut lately = std::collections::HashMap::new();
    for (id, at) in plays {
        let last = lately.entry(crate::ids::recording(id)).or_insert(*at);
        *last = (*last).max(*at);
    }
    let mut heard = std::collections::HashMap::new();
    for song in songs.iter().filter(|song| !song.album_id.is_empty() && wanted(&song.album_id)) {
        let here = lately.get(&*crate::ids::recording(&song.id)).copied().unwrap_or(0);
        let at = crate::added::parse_time(&song.played).max(here);
        if at > 0 {
            let last = heard.entry(song.album_id.as_str()).or_insert(at);
            *last = at.max(*last);
        }
    }
    heard
}

/// Home's shelf of albums played a lot, but not for a while.
const BEEN_A_WHILE: &str = "It's been a while";

/// Puts that shelf on Home as it is at `now`, or takes it off. Each time Home is drawn, not as it
/// is read: at a start Recently played comes after Home, and a Home kept from before is shown
/// again, when one of its albums may have been played since.
pub(crate) fn been_a_while(page: &mut PageData, songs: &[Song], plays: &[(String, i64)], now: i64) {
    page.shelves.retain(|shelf| shelf.title != BEEN_A_WHILE);
    let often: std::collections::HashSet<&str> = page.often.iter().map(|album| album.id.as_str()).collect();
    let heard = last_heard(songs, plays, |album| often.contains(album));
    let cards: Vec<CardData> = page
        .often
        .iter()
        .filter(|album| heard.get(album.id.as_str()).is_some_and(|last| now - last > 45 * 24 * 3600))
        .take(12)
        .cloned()
        .collect();
    if cards.len() < 4 {
        return;
    }
    let at = page.shelves.iter().position(|shelf| shelf.route == MOST_PLAYED).map_or(page.shelves.len(), |at| at + 1);
    page.shelves.insert(at, ShelfData { title: BEEN_A_WHILE.into(), cards, ..Default::default() });
}

/// Where the title of Home's shelf of what was played lately leads.
const RECENTLY_PLAYED: &str = "albums:3";
/// And that of what was played most.
const MOST_PLAYED: &str = "albums:4";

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
    let index = crate::search::current();
    let made = made_for_you_shelf(index.as_deref());
    let often = frequent.iter().map(CardData::album).collect();
    let frequent = &frequent[..frequent.len().min(12)];
    let shelves: Vec<ShelfData> = [
        made,
        shelf("Recently added", "albums:0", &newest),
        shelf("Recently played", RECENTLY_PLAYED, &recent),
        // ("It's been a while" goes after it, as Home is drawn: `been_a_while`.)
        shelf("Most played", MOST_PLAYED, frequent),
        shelf("Something different", "", &random),
    ]
    .into_iter()
    .flatten()
    .collect();
    let empty = if shelves.is_empty() {
        EMPTY_LIBRARY.into()
    } else {
        String::new()
    };
    Ok(PageData { title: greeting().into(), tiles, shelves, often, empty, ..Default::default() })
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
    // (Nothing is looked for in the library by a link.)
    if let Some(link) = nexus_core::nexus::asks::link(query) {
        let mut page = PageData { context: "that link".into(), ..Default::default() };
        match (link, crate::requests::current()) {
            (Err(refusal), _) => page.empty = refusal.sentence().into(),
            (Ok(_), Some(connection)) => beyond::looking(&mut page, connection.number),
            (Ok(_), None) => page.empty = crate::requests::status_text().into(),
        }
        return Ok(page);
    }
    // The app's own copy of the library forgives typing mistakes; the server doesn't, and
    // is only asked while that copy hasn't arrived yet.
    let (search_copy, found) = match crate::search::numbered() {
        Some((copy, index)) => (SearchCopy::of(Some(copy)), found_in_copy(query, &index)),
        None => {
            let found = client.search(query, 24, 36, nexus_core::search::lyrics::SONGS_LIMIT as u32)?;
            (
                SearchCopy::of(None),
                crate::search::Results {
                    artists: found.artists.iter().map(CardData::artist).collect(),
                    albums: found.albums.iter().map(CardData::album).collect(),
                    songs: crate::ids::one_of_each(found.songs, |song| &song.id),
                    artist_first: false,
                },
            )
        }
    };
    let mut page = search_page(query, found, search_copy);
    if let Some(connection) = crate::requests::current() {
        beyond::looking(&mut page, connection.number);
    }
    Ok(page)
}

fn found_in_copy(query: &str, index: &crate::search::Index) -> crate::search::Results {
    let mut found = index.search(query, &crate::search::is_liked, 24, 36, nexus_core::search::lyrics::SONGS_LIMIT);
    for song in &mut found.songs {
        // Whether it's liked may have changed since the copy was made.
        song.starred = crate::search::is_liked(song).then(|| song.starred.clone().unwrap_or_default());
    }
    found
}

fn search_page(query: &str, found: crate::search::Results, search_copy: SearchCopy) -> PageData {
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
    PageData {
        tracks_title: "Songs".into(),
        songs: found.songs,
        show_album: true,
        show_cover: true,
        show_number: false,
        shelves,
        lead,
        empty,
        context: format!("“{query}”"),
        search_copy,
        ..Default::default()
    }
}

/// Looks `query` up in this PC's copy `index` alone, without asking any server.
pub(crate) fn search_in_copy(query: &str, copy: u64, index: &crate::search::Index) -> PageData {
    search_page(query, found_in_copy(query, index), SearchCopy::of(Some(copy)))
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
    Ok(playlist_page(client.playlist(id)?))
}

pub(crate) fn playlist_page(mut playlist: Playlist) -> PageData {
    let songs = std::mem::take(&mut playlist.songs);
    PageData {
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
        // (Nothing can be added to one that Aurral makes itself.)
        empty: match nexus_core::playlists::read_only(&playlist.id) {
            true => "This playlist is empty.".into(),
            false => "This playlist is empty. Right-click any song and choose Add to playlist.".into(),
        },
        context: playlist.name.clone(),
        songs,
        playlist: Some(playlist),
        ..Default::default()
    }
}

/// How many songs are suggested for a playlist.
const SUGGESTED: usize = 10;

/// Songs from the library that would suit a playlist: ones the server reckons similar to a
/// few of the songs in it, picked afresh each time, so asking again gives different ones.
/// If the server has nothing to go on, songs of the kind the playlist is mostly made of.
/// Returns `Err(())` when a server call failed and left no picks, so a later open can retry.
pub(crate) fn playlist_extras_checked(client: &Client, page: &PageData) -> Result<Option<PageData>, ()> {
    // (Nothing can be added to a playlist Aurral makes.)
    if page.playlist.as_ref().filter(|playlist| !nexus_core::playlists::read_only(&playlist.id)).is_none()
        || page.songs.is_empty()
    {
        return Ok(None);
    }
    let listed: std::collections::HashSet<_> = page.songs.iter().map(|song| crate::ids::recording(&song.id)).collect();
    // The same song from another album is no suggestion either, nor another recording of it.
    let named: std::collections::HashSet<(String, String)> = page.songs.iter().map(|song| (plain(&song.title), plain(&song.artist))).collect();
    let mut seeds: Vec<&Song> = page.songs.iter().filter(|song| !crate::ids::not_in_library(song)).collect();
    fastrand::shuffle(&mut seeds);
    seeds.truncate(3);
    let results: Vec<ApiResult<Vec<Song>>> = std::thread::scope(|scope| {
        let asked: Vec<_> = seeds.iter().map(|seed| scope.spawn(|| client.similar_songs(&seed.id, 30))).collect();
        asked.into_iter().map(|asked| asked.join().unwrap_or_else(|_| Ok(Vec::new()))).collect()
    });
    let mut any_err = false;
    let similar: Vec<Vec<Song>> = results
        .into_iter()
        .map(|res| match res {
            Ok(songs) => songs,
            Err(_) => {
                any_err = true;
                Vec::new()
            }
        })
        .collect();
    let mut picks: Vec<Song> = Vec::new();
    let take = |song: &Song, picks: &mut Vec<Song>| {
        let known = listed.contains(&crate::ids::recording(&song.id)) || named.contains(&(plain(&song.title), plain(&song.artist))) || picks.iter().any(|pick| crate::ids::same(&pick.id, &song.id));
        // No more than two by one artist, so one seed's artist doesn't fill the list.
        let by = picks.iter().filter(|pick| pick.artist_link() == song.artist_link()).count();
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
            match client.random_songs(40, Some(genre)) {
                Ok(songs) => {
                    for song in songs {
                        take(&song, &mut picks);
                    }
                }
                Err(_) => any_err = true,
            }
        }
    }
    if picks.is_empty() {
        return if any_err { Err(()) } else { Ok(None) };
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
            artists: song.artists.clone(),
            artist_id: song.artist_link().to_string(),
            artist_name: song.artist.clone(),
            year: String::new(),
            about: song.album.clone(),
            cover: song.cover_art.clone(),
            seconds: song.duration,
            requested: false,
            kind: String::new(),
            song: song.id.clone(),
            ..Default::default()
        })
        .collect();
    Ok(Some(page))
}

fn playlist_extras(client: &Client, page: &PageData) -> Option<PageData> {
    playlist_extras_checked(client, page).ok().flatten()
}

/// Every song in the library, the newest arrivals first. Made from the copy of the library
/// kept on this PC, so it's there at once and without the server.
fn all_songs() -> PageData {
    let (copy, index) = crate::search::numbered().unzip();
    let songs = index.map(|index| index.library.songs.clone()).unwrap_or_default();
    let mut songs = crate::ids::one_of_each(songs, |song| &song.id);
    // Group same-day arrivals of each album in album order, newest block first (BT1).
    nexus_core::model::sort_newest_first(&mut songs, crate::local_time::now().offset().local_minus_utc());
    for song in &mut songs {
        // Whether it's liked may have changed since the copy of the library was made.
        song.starred = crate::search::is_liked(song).then(|| song.starred.clone().unwrap_or_default());
    }
    PageData {
        label: "Library".into(),
        title: "Songs".into(),
        meta: if copy.is_some() { format!("{}, newest first", count(songs.len() as u32, "song")) } else { String::new() },
        can_play: !songs.is_empty(),
        show_album: true,
        show_cover: true,
        show_number: true,
        local: true,
        waits: Waits::of(copy, !songs.is_empty()),
        empty: if copy.is_some() { EMPTY_LIBRARY } else { crate::search::missing().words() }.into(),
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

/// Songs for an artist from this PC's copy of the library and its downloads, with current likes.
/// When this PC has albums of theirs, returns up to 40 albums in the artist page's order (newest
/// first, each album by disc/track/title); otherwise returns every credited song A to Z.
pub(crate) fn local_artist_songs(index: Option<&crate::search::Index>, downloads: &[Song], id: &str) -> Vec<Song> {
    let (mut songs, ..) = local_artist_parts(index, downloads, id);
    let albums = nexus_core::model::artist_albums(&songs, id);
    if !albums.is_empty() {
        let ids: Vec<&str> = albums.iter().map(|album| album.id.as_str()).collect();
        return local_albums_songs(index, downloads, &ids);
    }
    for song in &mut songs {
        song.starred = crate::search::is_liked(song).then(|| song.starred.clone().unwrap_or_default());
    }
    songs
}

/// Songs of up to 40 albums in `ids`'s order, from this PC's copy of the library and its
/// downloads, each album in disc/track/title order with current likes.
pub(crate) fn local_albums_songs<S: AsRef<str>>(
    index: Option<&crate::search::Index>,
    downloads: &[Song],
    ids: &[S],
) -> Vec<Song> {
    let pool = index.map(|i| i.library.songs.as_slice()).unwrap_or(&[]);
    let mut seen = std::collections::HashSet::new();
    let mut all = Vec::new();
    for id in ids.iter().take(40) {
        let id = id.as_ref();
        let mut local: Vec<Song> = pool
            .iter()
            .chain(downloads.iter())
            .filter(|song| song.album_id == id && (song.id.is_empty() || seen.insert(song.id.clone())))
            .cloned()
            .collect();
        local.sort_by_key(|song| (song.disc_number, song.track, song.title.to_lowercase()));
        all.extend(local);
    }
    for song in &mut all {
        song.starred = crate::search::is_liked(song).then(|| song.starred.clone().unwrap_or_default());
    }
    all
}

/// Songs of album `id` from this PC's copy of the library and its downloads, in disc/track order.
pub(crate) fn local_album_songs(index: Option<&crate::search::Index>, downloads: &[Song], id: &str) -> Vec<Song> {
    local_albums_songs(index, downloads, std::slice::from_ref(&id))
}

fn artist_songs_with_downloads(client: &Client, id: &str, downloads: &[Song]) -> PageData {
    let (copy, index) = crate::search::numbered().unzip();
    let page = artist_songs_from(index.as_deref(), downloads, client, id);
    PageData { waits: Waits::of(copy, !page.songs.is_empty()), ..page }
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
        meta: if library_loaded || !songs.is_empty() { playlist_meta(&songs) } else { String::new() },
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
            crate::search::missing().words().into()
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

/// A biography can come with markup in it, and a link to its source at the end: the prose only.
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
        Err(crate::subsonic::ApiError::Network(_) | crate::subsonic::ApiError::Gateway(_)) => {
            return Ok(artist_offline(crate::search::current().as_deref(), downloads, id));
        }
        Err(crate::subsonic::ApiError::Server { code: 70, message }) => {
            let index = crate::search::current();
            // With no copy yet nobody knows whether a song credits them: the page waits for it.
            if index.is_none() { return Ok(artist_waiting(downloads, id)); }
            return artist_of_songs(index.as_deref(), id).ok_or(crate::subsonic::ApiError::Server { code: 70, message });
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

/// The page of an artist the server says it can't find, though songs of the library credit them:
/// it keeps one only for the owner of an album, so a performer on a compilation has none. Made
/// of those songs. (Not `local`: that says the server is out of reach, and it has answered.)
pub(crate) fn artist_of_songs(index: Option<&crate::search::Index>, id: &str) -> Option<PageData> {
    let (mut songs, name, cover, _) = local_artist_parts(index, &[], id);
    if songs.is_empty() {
        return None;
    }
    for song in &mut songs {
        // Whether it's liked may have changed since the copy of the library was made.
        song.starred = crate::search::is_liked(song).then(|| song.starred.clone().unwrap_or_default());
    }
    let name = if name.is_empty() { "Artist".into() } else { name };
    Some(PageData {
        label: "Artist".into(),
        title: name.clone(),
        meta: count(songs.len() as u32, "song"),
        cover,
        cover_round: true,
        can_play: true,
        tracks_title: "Songs".into(),
        tracks_route: format!("artist-songs:{id}"),
        tracks_action: "All songs".into(),
        show_album: true,
        show_cover: true,
        show_number: true,
        context: name,
        play: PlaySource::Songs,
        songs,
        ..Default::default()
    })
}

/// The same page while there is no copy of the library to make it from.
fn artist_waiting(downloads: &[Song], id: &str) -> PageData {
    let (_, name, ..) = local_artist_parts(None, downloads, id);
    let name = if name.is_empty() { "Artist".into() } else { name };
    PageData {
        label: "Artist".into(),
        title: name.clone(),
        cover_round: true,
        waits: Waits::of(None, false),
        empty: crate::search::missing().words().into(),
        context: name,
        ..Default::default()
    }
}

/// Gives a waiting artist page the name already known from where the person clicked, if neither
/// downloads nor the server had one.
pub(crate) fn name_waiting_artist(page: &mut PageData, name: &str) {
    if page.waits.is_some_and(Waits::without_a_copy) && page.title == "Artist" && !name.is_empty() {
        page.title = name.to_string();
        page.context = name.to_string();
    }
}

/// A page that waited for a copy of the library, made again now that another is here. Only an
/// artist the server had no page for waits: theirs is made from the copy, and nothing is asked.
pub(crate) fn load_waited(client: &Client, route: &Route, downloads: &[Song]) -> ApiResult<PageData> {
    match route {
        Route::Artist(id) => artist_of_songs(crate::search::current().as_deref(), id)
            .ok_or_else(|| crate::subsonic::ApiError::Server { code: 70, message: String::new() }),
        _ => load_with_downloads(client, route, downloads),
    }
}

/// Builds an artist page from what this PC holds (library copy and downloads) when Offline
/// mode is on or the server cannot be reached (C71 R2).
fn artist_offline(index: Option<&crate::search::Index>, downloads: &[Song], id: &str) -> PageData {
    let (mut songs, mut name, cover, has_card) = local_artist_parts(index, downloads, id);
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
    // A performer with no album of their own lists their songs on the page itself, as
    // `artist_of_songs` does online; an artist with albums keeps their Albums shelf.
    let (play, listed) = if albums.is_empty() && !songs.is_empty() {
        for song in &mut songs {
            song.starred = crate::search::is_liked(song).then(|| song.starred.clone().unwrap_or_default());
        }
        (PlaySource::Songs, songs)
    } else {
        (PlaySource::Albums(albums.iter().map(|a| a.id.clone()).collect()), Vec::new())
    };
    let can_play = !albums.is_empty() || !listed.is_empty();
    let empty = if !can_play {
        "Nothing by this artist is kept on this PC while offline.".into()
    } else {
        String::new()
    };
    PageData {
        label: "Artist".into(), title: name.clone(), meta, cover, cover_round: true, local: true,
        can_play, tracks_title, tracks_route, tracks_action,
        show_album: true, show_cover: true, show_number: true, shelves,
        empty, context: name, play, songs: listed, ..Default::default()
    }
}

/// The shelf of what an artist made that the library has not.
pub(crate) const NOT_HERE: &str = "Not in your library";

impl PageData {
    pub(crate) fn has_artist_album(&self, title: &str) -> bool {
        self.shelves.iter().flat_map(|s| &s.cards)
            .any(|card| card.kind == Kind::Album && nexus_core::text::same_words(&card.title, title))
    }
}

/// Whether the library now has an album this artist's page still shows as not in it (C98).
pub(crate) fn an_album_came_in(page: &PageData, library: &crate::search::Index) -> bool {
    let offered: Vec<&str> = page.shelves.iter().filter(|shelf| shelf.title == NOT_HERE).flat_map(|shelf| &shelf.cards).map(|card| card.title.as_str()).collect();
    let listed: Vec<&str> = page.shelves.iter().flat_map(|shelf| &shelf.cards).filter(|card| card.kind == Kind::Album).map(|card| card.id.as_str()).collect();
    !page.local && !offered.is_empty() && library.library.albums.iter().any(|album| {
        !listed.contains(&album.id.as_str()) && offered.iter().any(|title| nexus_core::text::same_words(&album.title, title))
            && nexus_core::text::same_credit(&album.subtitle, &page.title)
    })
}

/// Whether the library now has a song of the album `id` that this page of it doesn't show.
pub(crate) fn a_song_came_in(page: &PageData, id: &str, library: &crate::search::Index) -> bool {
    !page.local && library.library.songs.iter().any(|song| {
        song.album_id == id && !page.songs.iter().any(|shown| crate::ids::same(&shown.id, &song.id))
    })
}

/// Whether a search page currently lists nothing from the library itself (offers from beyond
/// the library live in `offers`/`tail`, not `songs`/`lead`/`shelves`).
pub(crate) fn has_no_library_finds(page: &PageData) -> bool {
    page.songs.is_empty() && page.lead.is_empty() && page.shelves.is_empty()
}

/// Whether a song, an album or an artist that this search found in the library is no longer there
/// under its id (LW4): the song may well be there under another.
pub(crate) fn a_find_has_gone(page: &PageData, library: &crate::search::Index) -> bool {
    fn cards(page: &PageData, kind: Kind) -> impl Iterator<Item = &str> {
        page.lead.iter().chain(&page.shelves).flat_map(|shelf| &shelf.cards).filter(move |card| card.kind == kind).map(|card| card.id.as_str())
    }
    fn gone<'a>(shown: impl Iterator<Item = &'a str>, there: impl Iterator<Item = &'a str>) -> bool {
        let mut left: std::collections::HashSet<&str> = shown.collect();
        if !left.is_empty() {
            for id in there { left.remove(id); }
        }
        !left.is_empty()
    }
    let library = &library.library;
    gone(page.songs.iter().map(|song| song.id.as_str()), library.songs.iter().map(|song| song.id.as_str()))
        || gone(cards(page, Kind::Album), library.albums.iter().map(|card| card.id.as_str()))
        || gone(cards(page, Kind::Artist), library.artists.iter().map(|card| card.id.as_str()))
}

/// A search with what the library has for its words now, as `now` gives it, and what was found
/// beyond the library left as it is — except anything the rows above now show is taken out below,
/// by the same rule as `asks::under` (BA13).
pub(crate) fn with_library_finds(page: &PageData, now: PageData) -> PageData {
    use nexus_core::nexus::asks::Own;

    let had_beyond = !page.offers.is_empty() || !page.tail.is_empty();
    let mut shown = PageData { songs: now.songs, lead: now.lead, shelves: now.shelves, ..page.clone() };
    if had_beyond {
        let above: Vec<&str> = shown.songs.iter().map(|song| song.id.as_str())
            .chain(shown.lead.iter().chain(&shown.shelves).flat_map(|shelf| &shelf.cards).map(|card| card.id.as_str()))
            .collect();
        if !above.is_empty() {
            let index = crate::search::current();
            let own = crate::asks::Here::of(index.as_deref());
            let has_above = |id: &str| above.iter().any(|shown| crate::ids::same(shown, id));
            shown.offers.retain(|offer| {
                let recorded = offer.own.as_deref().filter(|id| !id.is_empty());
                if recorded.is_some_and(&has_above) {
                    return false;
                }
                !offer.what.as_ref().and_then(|what| what.own(&own)).is_some_and(|id| has_above(&id))
            });
            let beyond = shown.beyond.as_ref();
            for shelf in &mut shown.tail {
                shelf.cards.retain(|card| match card.kind {
                    Kind::Album => !has_above(&card.id),
                    Kind::OutsideArtist => !has_above(&format!("artist:mbid:{}", card.id)),
                    Kind::Request => {
                        let lib_id = format!("album:release-group:{}", card.id);
                        if !has_above(&lib_id) {
                            return true;
                        }
                        beyond.and_then(|beyond| beyond.album(&card.id)).is_some_and(|album| {
                            !album.have
                                && album.of.is_some_and(|of| of > 0 && own.album_songs(&lib_id).map_or(album.in_part().is_some(), |n| n < of))
                        })
                    }
                    _ => true,
                });
            }
            shown.tail.retain(|shelf| !shelf.cards.is_empty());
            if let Some(beyond) = &mut shown.beyond {
                beyond.albums.retain(|album| {
                    let mbid = album.album.album_id.as_str();
                    let lib_id = format!("album:release-group:{mbid}");
                    shown.tail.iter().flat_map(|shelf| &shelf.cards).any(|card| card.id == mbid || crate::ids::same(&card.id, &lib_id))
                });
            }
            if shown.offers.is_empty() && shown.tail.is_empty() && !shown.offers_retry && shown.in_vain.is_none() {
                shown.offers_title.clear();
                shown.offers_note.clear();
            }
        }
    }
    let nothing = shown.songs.is_empty() && shown.lead.is_empty() && shown.shelves.is_empty() && shown.offers.is_empty() && shown.tail.is_empty();
    if !nothing {
        shown.empty.clear();
    } else if shown.offers_title.is_empty() && shown.empty.is_empty() {
        shown.empty = format!("No matches for {}.", shown.context);
    }
    shown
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

/// The albums by an artist that the library doesn't have, or not all of, as a shelf to ask for
/// them from. `mbid` is MusicBrainz's name for the artist, by the server or by the artist's id;
/// without one nobody can say whose albums they would be.
fn missing_albums(id: &str, mbid: &str, page: &mut PageData) {
    let Some(connection) = crate::requests::current() else { return };
    let Some(artist_id) = [mbid, id.strip_prefix("artist:mbid:").unwrap_or_default()].into_iter().find_map(nexus_core::nexus::asks::Mbid::new) else { return };
    let Ok((artist, albums, _)) = crate::asks::Client::new(connection.context).artist(artist_id) else { return };
    let listed = page.clone();
    beyond::shelf(page, connection.number, &artist, albums, crate::search::current().as_deref(), |title| listed.has_artist_album(title));
}

/// Popular songs, biography and (with requests on) missing albums. The server gets popular
/// songs and biography from others, which can take seconds, so the artist's own albums are
/// on screen long before.
fn artist_extras(client: &Client, id: &str, page: &PageData, publish: &mut dyn FnMut(PageData)) -> Option<PageData> {
    artist_extras_with(client, id, page, crate::requests::current().is_some(), publish)
}

fn artist_extras_with(
    client: &Client, id: &str, page: &PageData, asking: bool, publish: &mut dyn FnMut(PageData),
) -> Option<PageData> {
    if page.local || page.waits.is_some() || client.is_offline() {
        return None;
    }
    let name = page.title.clone();
    // A page made of the artist's songs (`artist_of_songs`) keeps them: they are what it plays.
    let of_songs = page.play == PlaySource::Songs && !page.songs.is_empty();
    let theirs = of_songs.then(|| page.songs.clone());
    let (info, top) = std::thread::scope(|scope| {
        let info = scope.spawn(|| client.artist_info(id).unwrap_or_default());
        let top = scope.spawn(|| theirs.unwrap_or_else(|| client.top_songs(&name, 5).unwrap_or_default()));
        (info.join().unwrap_or_default(), top.join().unwrap_or_default())
    });
    let about = plain_text(&info.biography);
    let tracks_title = if top.is_empty() || of_songs { "Songs" } else { "Popular" };
    let tracks_route = format!("artist-songs:{id}");
    if (of_songs || top.is_empty() && page.songs.is_empty())
        && about.is_empty() && !asking && page.about.is_empty()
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
    missing_albums(id, &info.music_brainz_id, &mut page);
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

    const NOW: i64 = 1_795_000_000;
    const DAY: i64 = 24 * 3600;

    /// The song of this recording on this album, last played so many days ago by the server's word.
    fn heard_song(recording: &str, album: &str, days_ago: Option<i64>) -> Song {
        let played = days_ago.map(|days| chrono::DateTime::from_timestamp(NOW - days * DAY, 0).unwrap().to_rfc3339()).unwrap_or_default();
        Song { id: format!("song:recording:{recording}"), album_id: album.into(), played, ..Default::default() }
    }

    /// LW4: only a song, an album or an artist of the library counts as gone, and only what the
    /// library had for the words is exchanged.
    #[test]
    fn a_search_takes_what_the_library_has_now_once_something_it_found_has_gone() {
        let card = |kind: Kind, id: &str| CardData { kind, id: id.into(), ..Default::default() };
        let shelf = |title: &str, card: CardData| ShelfData { title: title.into(), cards: vec![card], ..Default::default() };
        let song = |id: &str| Song { id: id.into(), ..Default::default() };
        let holds = |songs: &[&str], albums: &[&str], artists: &[&str]| crate::search::Index::new(crate::search::Library {
            songs: songs.iter().map(|id| song(id)).collect(),
            albums: albums.iter().map(|id| card(Kind::Album, id)).collect(),
            artists: artists.iter().map(|id| card(Kind::Artist, id)).collect(),
            ..Default::default()
        });
        let page = PageData {
            songs: vec![song("s")],
            lead: vec![shelf("Artists", card(Kind::Artist, "r"))],
            shelves: vec![shelf("Albums", card(Kind::Album, "a")), shelf("Playlists", card(Kind::Playlist, "flow:1"))],
            tail: vec![shelf("Albums", card(Kind::Request, "elsewhere"))],
            context: "\u{201c}tide\u{201d}".into(),
            offers_title: "Not in your library".into(),
            ..Default::default()
        };
        assert!(!a_find_has_gone(&page, &holds(&["s", "more"], &["a"], &["r"])));
        assert!(a_find_has_gone(&page, &holds(&["new"], &["a"], &["r"])));
        assert!(a_find_has_gone(&page, &holds(&["s"], &[], &["r"])));
        assert!(a_find_has_gone(&page, &holds(&["s"], &["a"], &["a"])));
        assert!(!a_find_has_gone(&PageData::default(), &holds(&[], &[], &[])));

        let shown = with_library_finds(&page, PageData { songs: vec![song("new")], context: "other".into(), ..Default::default() });
        assert_eq!(shown, PageData { songs: vec![song("new")], lead: Vec::new(), shelves: Vec::new(), ..page.clone() });
        // Nothing at all is left: that is said, unless it still looks beyond the library.
        let bare = PageData { tail: Vec::new(), offers_title: String::new(), ..page.clone() };
        assert_eq!(with_library_finds(&bare, PageData::default()).empty, "No matches for \u{201c}tide\u{201d}.");
        let looking = PageData { tail: Vec::new(), ..page };
        assert_eq!(with_library_finds(&looking, PageData::default()).empty, "");
    }

    /// The cases are the phone's (`MixesTest.kt`, anAlbumWasLastHeardWhenTheNewestOfItsSongsWas):
    /// they hold the two apps' rules together. Change them in both.
    #[test]
    fn an_album_was_last_heard_when_the_newest_of_its_songs_was() {
        let songs = [
            heard_song("1", "a", Some(90)), heard_song("2", "a", Some(60)), heard_song("3", "a", None), heard_song("4", "b", None),
            heard_song("5", "", Some(1)), heard_song("6", "c", Some(80)), heard_song("7", "d", None),
        ];
        let every = |_: &str| true;
        // An album nobody has played, and songs of no album, aren't in it.
        assert_eq!(last_heard(&songs, &[], every), std::collections::HashMap::from([("a", NOW - 60 * DAY), ("c", NOW - 80 * DAY)]));
        // What was played since the copy of the library was made; the same recording from another album too.
        let plays = [
            ("album-song:12:recording:6".to_string(), NOW - 60), ("song:recording:6".into(), NOW - 5 * DAY),
            ("song:recording:7".into(), NOW - 50 * DAY), ("song:recording:1".into(), NOW - 95 * DAY),
        ];
        assert_eq!(last_heard(&songs, &plays, every), std::collections::HashMap::from([("a", NOW - 60 * DAY), ("c", NOW - 60), ("d", NOW - 50 * DAY)]));
        assert_eq!(last_heard(&songs, &plays, |album| album == "d"), std::collections::HashMap::from([("d", NOW - 50 * DAY)]));
    }

    /// The phone's too (`HomeModelTest.kt`, oldFavouritesNeedFourAndFortyFiveDays), and more.
    #[test]
    fn old_favourites_need_four_albums_and_forty_five_days() {
        let songs: Vec<Song> = [("a", 50), ("b", 50), ("c", 50), ("d", 5), ("e", 46)].into_iter().map(|(id, days)| heard_song(id, id, Some(days))).collect();
        let home = |albums: &[&str]| PageData {
            shelves: vec![ShelfData { title: "Most played".into(), route: MOST_PLAYED.into(), ..Default::default() }, ShelfData { title: "Something different".into(), ..Default::default() }],
            often: albums.iter().map(|id| CardData { id: (*id).into(), ..Default::default() }).collect(),
            ..Default::default()
        };
        let shown = |page: &PageData| page.shelves.iter().find(|shelf| shelf.title == BEEN_A_WHILE).map(|shelf| shelf.cards.iter().map(|card| card.id.clone()).collect::<Vec<_>>());
        let mut three = home(&["a", "b", "c", "d", "never played"]);
        been_a_while(&mut three, &songs, &[], NOW);
        assert_eq!((shown(&three), three.shelves.len()), (None, 2));
        let mut four = home(&["e", "a", "d", "b", "c"]);
        for _drawn_again in 0..2 {
            been_a_while(&mut four, &songs, &[], NOW);
            assert_eq!(shown(&four).unwrap(), ["e", "a", "b", "c"], "in the order of the most played");
            assert_eq!(four.shelves.iter().map(|shelf| shelf.title.as_str()).collect::<Vec<_>>(), ["Most played", BEEN_A_WHILE, "Something different"]);
        }
        // One of them is played: three are left, and the shelf goes.
        been_a_while(&mut four, &songs, &[("song:recording:a".into(), NOW - 60)], NOW);
        assert_eq!((shown(&four), four.shelves.len()), (None, 2));
        // At most a row of them, though more would fit.
        let ids: Vec<String> = (0..20).map(|n| n.to_string()).collect();
        let many: Vec<Song> = ids.iter().map(|id| heard_song(id, id, Some(60))).collect();
        let mut row = home(&ids.iter().map(String::as_str).collect::<Vec<_>>());
        been_a_while(&mut row, &many, &[("song:recording:0".into(), NOW)], NOW);
        assert_eq!(shown(&row).unwrap(), ids[1..13], "the next one takes the place of the one just played");
        // Nor on any other page.
        let mut other = PageData { shelves: home(&[]).shelves, ..Default::default() };
        been_a_while(&mut other, &many, &[], NOW);
        assert_eq!(other.shelves.len(), 2);
    }

    #[test]
    fn made_for_you_is_added_first_once_and_does_not_duplicate_kept_shelf() {
        let songs: Vec<Song> = (1..=10).map(|n| Song { id: format!("song:recording:{n}"), title: format!("Song {n}"), play_count: 3, ..Default::default() }).collect();
        let index = crate::search::Index::new(crate::search::Library { songs, ..Default::default() });
        let mut page = PageData {
            shelves: vec![ShelfData { title: "Recently added".into(), ..Default::default() }],
            ..Default::default()
        };
        assert!(!with_made_for_you(&mut page, None));
        assert_eq!(page.shelves.iter().map(|shelf| shelf.title.as_str()).collect::<Vec<_>>(), ["Recently added"]);
        assert!(with_made_for_you(&mut page, Some(&index)));
        assert_eq!(page.shelves.iter().map(|shelf| shelf.title.as_str()).collect::<Vec<_>>(), [MADE_FOR_YOU, "Recently added"]);
        assert!(!with_made_for_you(&mut page, Some(&index)));
        assert_eq!(page.shelves.iter().map(|shelf| shelf.title.as_str()).collect::<Vec<_>>(), [MADE_FOR_YOU, "Recently added"]);
        let mut kept = PageData {
            shelves: vec![
                ShelfData { title: MADE_FOR_YOU.into(), cards: vec![CardData { kind: Kind::Mix, id: "rule:1".into(), title: "Custom".into(), ..Default::default() }], ..Default::default() },
                ShelfData { title: "Recently played".into(), ..Default::default() },
            ],
            ..Default::default()
        };
        assert!(!with_made_for_you(&mut kept, Some(&index)));
        assert_eq!(kept.shelves.iter().map(|shelf| shelf.title.as_str()).collect::<Vec<_>>(), [MADE_FOR_YOU, "Recently played"]);
        assert_eq!(kept.shelves[0].cards.iter().map(|card| card.title.as_str()).collect::<Vec<_>>(), ["Custom"]);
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
        let library = |albums: &[(&str, &str)]| crate::search::Index::new(crate::search::Library {
            albums: albums.iter().map(|(id, title)| CardData { subtitle: "Slow Signal".into(), ..card(Kind::Album, id, title) }).collect(), ..Default::default()
        });
        assert!(!an_album_came_in(&page, &library(&[("a1", "Long Hours"), ("a0", "First")])));
        let library = library(&[("a1", "Long Hours"), ("a0", "First"), ("a2", "Tides")]);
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
            offers_note: "Request any of these.".into(),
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
    fn a_search_that_could_not_look_beyond_keeps_saying_so_with_try_again() {
        // Nothing in the library, and nobody could look beyond it: the note and "Try again"
        // stay, in every chip, never a bare "nothing". Playlists are looked for here alone.
        let base = PageData { empty: "Nothing in your library matches “words”.".into(), context: "“words”".into(), ..Default::default() };
        let whole = beyond::searched(&base, 1, Ok(nexus_core::nexus::asks::Found::default()), None);
        assert!(whole.offers_retry);
        for filter in 0..4 {
            let shown = search_view(&whole, filter);
            assert_eq!((shown.offers_title.as_str(), shown.offers_note.as_str(), shown.offers_retry, shown.empty.as_str()),
                ("Not in your library", "Couldn't look beyond your library just now.", true, ""), "chip {filter}");
        }
        assert_eq!(search_view(&whole, 4).offers_title, "");
        assert_eq!(search_view(&whole, 4).empty, "No playlists found for “words”.");
        // It looked, and nothing is there: with nothing to try again.
        let quiet = beyond::searched(&base, 1, Ok(nexus_core::nexus::asks::Found { looked: true, ..Default::default() }), None);
        let shown = search_view(&quiet, 0);
        assert_eq!((shown.offers_title.as_str(), shown.offers_retry, shown.empty.as_str()), ("", false, "No matches for “words”."));
        assert_eq!(search_view(&quiet, 3).empty, "No albums found for “words”.");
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

    /// Nothing can be added to a playlist that Aurral makes itself, so nobody is told to.
    #[test]
    fn an_empty_playlist_says_how_to_add_to_it_only_where_that_can_be_done() {
        let server = crate::subsonic::fake::server(|path, _, stream| {
            let id = if path.contains("flow") { "flow:1" } else { "p1" };
            crate::subsonic::fake::ok(stream, &format!(r#""playlist":{{"id":"{id}","name":"Low tide"}}"#));
        });
        let client = Client::new(&server, "walker", "made-up");
        assert_eq!(playlist(&client, "flow:1").unwrap().empty, "This playlist is empty.");
        assert_eq!(playlist(&client, "p1").unwrap().empty, "This playlist is empty. Right-click any song and choose Add to playlist.");
    }

    /// The name under a song recommended for a playlist leads to who performs it, not to the owner
    /// of the compilation it is on.
    #[test]
    fn a_recommended_song_s_artist_is_its_performer() {
        let server = crate::subsonic::fake::server(|path, _, stream| {
            crate::subsonic::fake::ok(stream, if path.starts_with("/rest/getSimilarSongs?") {
                r#""similarSongs":{"song":[{"id":"s2","title":"Shade","artist":"Acacia","artistId":"various","albumId":"sampler",
                    "artists":[{"id":"acacia","name":"Acacia"}],"albumArtists":[{"id":"various","name":"Various Artists"}]}]}"#
            } else { "" });
        });
        let page = PageData {
            playlist: Some(crate::subsonic::Playlist { id: "p1".into(), ..Default::default() }),
            songs: vec![Song { id: "s1".into(), title: "Leaves".into(), artist: "Birch".into(), size: 1, ..Default::default() }],
            ..Default::default()
        };
        let page = playlist_extras(&Client::new(&server, "tester", "secret"), &page).expect("a recommendation");
        assert_eq!(page.offers.iter().map(|offer| (offer.artist.as_str(), offer.artist_id.as_str())).collect::<Vec<_>>(), [("Acacia", "acacia")]);
    }

    /// Recommendations under a playlist cap songs per credited performer, not per album owner,
    /// so three compilation songs by three performers are all taken while a third by one performer
    /// is still left out.
    #[test]
    fn playlist_recommendations_count_compilation_songs_by_performer_not_album_owner() {
        let server = crate::subsonic::fake::server(|path, _, stream| {
            crate::subsonic::fake::ok(stream, if path.starts_with("/rest/getSimilarSongs?") {
                r#""similarSongs":{"song":[
                    {"id":"s2","title":"Shade","artist":"Acacia","artistId":"various","albumId":"sampler","artists":[{"id":"acacia","name":"Acacia"}]},
                    {"id":"s3","title":"Moss","artist":"Birch","artistId":"various","albumId":"sampler","artists":[{"id":"birch","name":"Birch"}]},
                    {"id":"s4","title":"Bark","artist":"Cedar","artistId":"various","albumId":"sampler","artists":[{"id":"cedar","name":"Cedar"}]},
                    {"id":"s5","title":"Root","artist":"Acacia","artistId":"various","albumId":"sampler","artists":[{"id":"acacia","name":"Acacia"}]},
                    {"id":"s6","title":"Leaf","artist":"Acacia","artistId":"various","albumId":"sampler","artists":[{"id":"acacia","name":"Acacia"}]}
                ]}"#
            } else { "" });
        });
        let page = PageData {
            playlist: Some(crate::subsonic::Playlist { id: "p1".into(), ..Default::default() }),
            songs: vec![Song { id: "s1".into(), title: "Seed".into(), artist: "Alder".into(), size: 1, ..Default::default() }],
            ..Default::default()
        };
        let page = playlist_extras(&Client::new(&server, "tester", "secret"), &page).expect("recommendations");
        let artists: Vec<&str> = page.offers.iter().map(|offer| offer.artist_id.as_str()).collect();
        assert_eq!(artists, ["acacia", "birch", "cedar", "acacia"]);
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
                    r#""artistInfo2":{"biography":"Formed in Leeds.","musicBrainzId":"a1de0000-0000-4000-a000-000000000001","similarArtist":[{"id":"art-sim","name":"Should Not Show"}]}"#,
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
        assert_eq!(enriched.songs[0].artists[0].music_brainz_id, "a1de0000-0000-4000-a000-000000000001");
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
                    r#""artistInfo2":{"biography":"Bio.","musicBrainzId":"a1de0000-0000-4000-a000-000000000001","similarArtist":[{"id":"art-sim","name":"No Shelf"}]}"#,
                );
            } else if path.starts_with("/rest/getTopSongs?") {
                crate::subsonic::fake::ok(stream, r#""topSongs":{"song":[]}"#);
            } else {
                crate::subsonic::fake::ok(stream, "");
            }
            let _ = stream.flush();
        });

        use nexus_core::nexus::asks::{Answer, Call, FoundArtist, Mbid};
        const ALDER: &str = "a1de0000-0000-4000-a000-000000000001";
        let _turn = crate::controller::test_loop::apart();
        let _scene = crate::asks::scene::server(|call| match call {
            Call::Artist { artist_id } if artist_id.as_str() == ALDER => Answer::Artist {
                artist: FoundArtist { artist_id: Mbid::new(ALDER).unwrap(), name: crate::asks::scene::text("Alder"), about: None, picture: None },
                albums: vec![crate::asks::scene::album(9, "Missing Record")],
                beside: Default::default(),
            },
            other => panic!("{other:?}"),
        });

        let client = Client::new(&server, "tester", "secret");
        let base = artist(&client, "art-req").unwrap();
        let page = artist_extras(&client, "art-req", &base, &mut |_| {}).unwrap();
        let missing = page.shelves.iter().find(|s| s.title == "Not in your library").expect("Requests shelf must remain");
        assert_eq!(missing.cards.len(), 1);
        assert_eq!(missing.cards[0].title, "Missing Record");
        assert!(!page.shelves.iter().any(|s| s.title == "Fans also like"));
        assert!(asked.lock().unwrap().iter().any(|p| p.starts_with("/rest/getArtistInfo2?") && p.contains("count=0")));
    }

    /// A performer without an album of their own: the server says it can't find them, and their page
    /// is made from the songs that credit them, by id. What the server adds to it leaves them there.
    #[test]
    fn an_artist_the_server_can_t_find_has_a_page_of_the_songs_that_credit_them() {
        use crate::subsonic::{ApiError, Credit, fake};
        use std::sync::{Arc, Mutex};

        let _turn = crate::controller::test_loop::apart();
        let asked: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        let server = fake::server(move |path, _, stream| {
            seen.lock().unwrap().push(path.split('?').next().unwrap().to_string());
            match path.split('?').next().unwrap() {
                "/rest/getArtist" if path.contains("id=refused") => fake::failed(stream, 0),
                "/rest/getArtist" => fake::failed(stream, 70),
                "/rest/getArtistInfo2" => fake::ok(stream, r#""artistInfo2":{"biography":"From the coast."}"#),
                "/rest/getTopSongs" => fake::ok(stream, r#""topSongs":{"song":[{"id":"namesake","title":"Another's"}]}"#),
                _ => fake::ok(stream, ""),
            }
        });
        let client = Client::new(&server, "tester", "secret");
        let credit = |id: &str, name: &str| Credit { id: id.into(), name: name.into(), ..Default::default() };
        let song = |id: &str, title: &str, artist: Credit| Song {
            id: id.into(), title: title.into(), artist: "As the row says it".into(), artist_id: "various".into(), cover_art: format!("cover-{id}"),
            artists: vec![artist], album_artists: vec![credit("various", "Various Artists")], ..Default::default()
        };
        crate::search::set_current(Some(crate::search::Index::new(crate::search::Library {
            songs: vec![song("s2", "Shade", credit("acacia", "Acacia")), song("s1", "Leaves", credit("acacia", "Acacia")), song("s3", "Roots", credit("cedar", "Acacia"))],
            ..Default::default()
        })));

        let page = artist(&client, "acacia").expect("a page of their songs");
        let titles = |page: &PageData| page.songs.iter().map(|song| song.title.clone()).collect::<Vec<_>>();
        assert_eq!((page.label.as_str(), page.title.as_str(), page.meta.as_str(), page.cover.as_str()), ("Artist", "Acacia", "2 songs", "cover-s1"));
        assert_eq!(titles(&page), ["Leaves", "Shade"]);
        assert_eq!((page.tracks_title.as_str(), page.tracks_route.as_str(), page.tracks_action.as_str()), ("Songs", "artist-songs:acacia", "All songs"));
        // Its Play button plays them; and it isn't a page made for want of the server.
        assert!(page.can_play && page.play == PlaySource::Songs && page.empty.is_empty() && !page.local && page.shelves.is_empty());

        let whole = artist_extras_with(&client, "acacia", &page, false, &mut |_| {}).expect("a biography");
        assert_eq!((titles(&whole), whole.tracks_title.as_str(), whole.about.as_str()), (titles(&page), "Songs", "From the coast."));
        assert!(!asked.lock().unwrap().iter().any(|path| path == "/rest/getTopSongs"), "Popular goes by the name alone");

        // Nobody credited by that id, or another answer than "can't find": what the server said.
        assert!(matches!(artist(&client, "dogwood"), Err(ApiError::Server { code: 70, .. })));
        assert!(matches!(artist(&client, "refused"), Err(ApiError::Server { code: 0, .. })));
        // Without a copy of the library nobody can say that: the page waits for one.
        crate::search::set_current(None);
        let page = artist(&client, "acacia").expect("a page that waits");
        assert!(page.waits.is_some_and(Waits::without_a_copy) && !page.can_play && !page.local && page.songs.is_empty());
        assert!(artist_extras_with(&client, "acacia", &page, false, &mut |_| {}).is_none(), "there is nothing to add to yet");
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

    /// BT1: Songs (newest first) keeps each album's same-day arrivals together in album order
    /// (newest block first), even when files arrived 1 ms apart in rising order; a song added to
    /// an earlier album a week later stands alone at the top; two albums of one name do not mix;
    /// and a song without an album stands as its own block.
    #[test]
    fn songs_page_keeps_same_day_albums_in_album_order_newest_block_first() {
        let _loop = crate::controller::test_loop::take();
        let make = |id: &str, album_id: &str, album: &str, disc: u32, track: u32, created: &str| Song {
            id: id.into(),
            title: id.into(),
            album_id: album_id.into(),
            album: album.into(),
            disc_number: disc,
            track,
            created: created.into(),
            ..Default::default()
        };
        let songs = vec![
            make("c11", "al-copper", "Copper Rooms", 1, 1, "2026-12-21T12:05:00.001Z"),
            make("c12", "al-copper", "Copper Rooms", 1, 2, "2026-12-21T12:05:00.002Z"),
            make("c21", "al-copper", "Copper Rooms", 2, 1, "2026-12-21T12:05:00.003Z"),
            make("c22", "al-copper", "Copper Rooms", 2, 2, "2026-12-21T12:05:00.004Z"),
            make("solo", "", "", 0, 0, "2026-12-21T12:05:00.005Z"),
            make("g1", "al-glass", "Glass Harbour", 1, 1, "2026-12-21T12:05:00.006Z"),
            make("g2", "al-glass", "Glass Harbour", 1, 2, "2026-12-21T12:05:00.007Z"),
            make("g3", "al-glass", "Glass Harbour", 1, 3, "2026-12-21T12:05:00.008Z"),
            make("c23", "al-copper", "Copper Rooms", 2, 3, "2026-12-28T12:05:00.000Z"),
            make("ea1", "al-echo-a", "Echoes", 1, 1, "2026-12-20T12:05:00.001Z"),
            make("eb1", "al-echo-b", "Echoes", 1, 1, "2026-12-20T12:05:00.002Z"),
            make("ea2", "al-echo-a", "Echoes", 1, 2, "2026-12-20T12:05:00.003Z"),
            make("eb2", "al-echo-b", "Echoes", 1, 2, "2026-12-20T12:05:00.004Z"),
        ];
        crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { songs, ..Default::default() })));
        let page = all_songs();
        crate::search::set_current(None);
        let ids: Vec<&str> = page.songs.iter().map(|song| song.id.as_str()).collect();
        assert_eq!(ids, ["c23", "g1", "g2", "g3", "solo", "c11", "c12", "c21", "c22", "eb1", "eb2", "ea1", "ea2"]);
    }
}

#[cfg(test)]
mod outside_search_tests {
    use super::*;
    use crate::asks::scene;
    use nexus_core::nexus::asks::Found;

    fn initial() -> PageData {
        let mut page = PageData { context: "“Low Tide”".into(), empty: "No local matches".into(), ..Default::default() };
        beyond::looking(&mut page, scene::ON);
        page
    }

    /// The answer: these songs and albums.
    fn found(songs: &[(u64, &str)], albums: &[(u64, &str)]) -> Found {
        let songs = songs.iter().map(|(n, title)| nexus_core::nexus::asks::FoundSong { song: scene::song(*n, title), have: false, year: None, picture: None }).collect();
        Found { looked: true, songs, albums: albums.iter().map(|(n, title)| scene::album(*n, title)).collect(), artists: Vec::new() }
    }

    #[test]
    fn outside_search_timeout_keeps_the_page_and_cannot_end_a_retry_or_a_finished_page() {
        let mut searches = Searches::new();
        let mut page = initial();
        page.songs.push(Song { id: "local".into(), ..Default::default() });
        let key = "search:Low Tide";
        searches.shown(1, key);
        searches.started(key, 1);
        searches.shown(2, key);
        searches.started(key, 2);
        assert!(searches.expire(key, 1, Some(&page)).is_none());
        let failed = searches.expire(key, 2, Some(&page)).unwrap();
        assert!(same_search_slots(&search_view(&page, 0), &search_view(&failed, 0)));
        assert!(failed.offers_retry && failed.beyond.as_ref().unwrap().done);
        assert_eq!((failed.offers_note.as_str(), failed.songs[0].id.as_str()), ("Couldn't look beyond your library just now.", "local"));
        assert!(!searches.wanted(2, key), "an answer that comes now is not drawn");
        searches.shown(3, key);
        searches.started(key, 3);
        searches.finished(key, 3);
        assert!(searches.expire(key, 3, Some(&page)).is_none());
    }

    /// A pasted link is looked up by the server alone, without what a service adds to follow it.
    #[test]
    fn a_pasted_link_is_not_looked_for_in_the_library() {
        let _loop = crate::controller::test_loop::take();
        let link = "https://tidal.com/browse/track/7?u=somebody";
        let nobody = Client::new("http://127.0.0.1:9", "someone", "secret");
        let _scene = scene::server(|call| match call {
            nexus_core::nexus::asks::Call::Find { words, .. } => {
                assert_eq!(words.as_str(), "https://tidal.com/browse/track/7");
                let song = nexus_core::nexus::asks::FoundSong { song: scene::song(1, "Low Tide"), have: false, year: None, picture: None };
                nexus_core::nexus::asks::Answer::Found { looked: true, songs: vec![song], albums: Vec::new(), artists: Vec::new() }
            }
            other => panic!("{other:?}"),
        });
        // (Neither the copy of the library nor the music server is asked: this one is not there.)
        let page = search(&nobody, link).unwrap();
        assert!(page.offers_note.starts_with("Looking") && page.empty.is_empty());
        let wanted: crate::requests::Wanted = std::sync::Arc::new(|| true);
        let whole = search_extras(link, &page, &wanted).unwrap();
        assert_eq!((whole.offers.len(), whole.offers[0].title.as_str()), (1, "Low Tide"));

        let never = search(&nobody, "https://tidal.com:8080/browse").unwrap();
        assert_eq!(never.empty, nexus_core::nexus::asks::Refusal::LinkNotKnown.sentence());
        assert!(never.beyond.is_none() && search_extras("https://tidal.com:8080/browse", &never, &wanted).is_none());
    }

    #[test]
    fn outside_search_answers_once_and_leaves_what_the_library_has_where_it_was() {
        let mut base = initial();
        assert!(base.empty.is_empty());
        base.songs.push(Song { id: "local".into(), ..Default::default() });
        let first = search_view(&base, 0);
        assert!(first.offers.is_empty() && first.tail.is_empty() && first.offers_note.starts_with("Looking"));
        let whole = beyond::searched(&base, scene::ON, Ok(found(&[(1, "Low Tide")], &[(9, "Rain")])), None);
        let last = search_view(&whole, 0);
        for page in [&first, &last] {
            assert_eq!((page.songs[0].id.as_str(), page.empty.as_str()), ("local", ""));
        }
        assert_eq!((last.offers.len(), last.tail.len(), last.offers_retry), (1, 1, false));
        assert_eq!(search_view(&whole, 3).tail[0].cards[0].title, "Rain");
        assert!(search_view(&whole, 2).tail.is_empty() && search_view(&whole, 4).offers_title.is_empty());
        // The same page with other marks on it keeps its place; another card in a slot doesn't.
        assert!(same_search_slots(&last, &last.clone()));
        let mut replaced = last.clone();
        replaced.tail[0].cards[0].id = "other".into();
        assert!(!same_search_slots(&last, &replaced));
        assert!(!serde_json::to_value(&whole).unwrap().as_object().unwrap().contains_key("beyond"), "who may ask is never written down");
    }
}
