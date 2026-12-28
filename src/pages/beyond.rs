//! Music that isn't in the library, on a page: what the Nexus server found, laid out, and how
//! each of it stands with the person's own requests. The words and the rules are core's
//! (`nexus_core::nexus::asks`).
//!
//! The first is done once, when the answer comes, on any thread. The second, [`mark`], is done
//! on the window's thread each time a request changes, and only changes words and buttons: no
//! search is repeated for it, and nothing on the page moves.

use std::collections::HashMap;

use nexus_core::nexus::asks::{self, Beside, Found, FoundAlbum, FoundArtist, FoundSong, Known, Mark, Page, Picture, RowId, State, Suggestion, This, Trouble, UnderAlbum, UnderSong, What};

use super::{CardData, Kind, OfferData, PageData, ShelfData};
use crate::asks::Here;
use crate::search::Index;

/// The button beside something that is not in the library.
pub(crate) fn button(mark: Mark) -> crate::ui::Offered {
    match mark {
        Mark::Free => crate::ui::Offered::Free,
        Mark::Asking => crate::ui::Offered::Asking,
        Mark::Requested(_) => crate::ui::Offered::Requested,
        Mark::TryAgain(_) => crate::ui::Offered::Again,
        Mark::CannotAsk(_) => crate::ui::Offered::CannotAsk,
        Mark::Here => crate::ui::Offered::Here,
    }
}

/// What a page shows from beyond the library, for its buttons and its marks.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Beyond {
    /// The connection that found it. Nothing is asked for under another.
    pub connection: u64,
    pub done: bool,
    pub albums: Vec<FoundAlbum>,
    on: On,
    /// How each album stands, as last marked.
    marks: HashMap<String, Mark>,
    /// Of an album's page: how many of its songs were here when it was read.
    here: usize,
}

/// A look beyond the library that came to nothing, and why. None: there was an answer, and it
/// said that the server could not look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct InVain(pub Option<Trouble>);

/// Which page it is on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum On {
    #[default]
    Search,
    Artist,
    Album,
    /// The page of an artist the library has: a shelf of the rest.
    Shelf,
}

impl Beyond {
    pub fn of_search(&self) -> bool {
        self.on == On::Search
    }

    /// A card need not name the artist whose page it is on.
    fn by_year(&self) -> bool {
        matches!(self.on, On::Artist | On::Shelf)
    }

    pub fn mark(&self, album: &str) -> Mark {
        self.marks.get(album).copied().unwrap_or_default()
    }

    pub fn album(&self, id: &str) -> Option<&FoundAlbum> {
        self.albums.iter().find(|album| album.album.album_id.as_str() == id)
    }
}

/// Before the answer: four grey rows, and nothing else that could move.
pub(crate) fn looking(page: &mut PageData, connection: u64) {
    page.local = true;
    page.request_connection = connection;
    page.beyond = Some(Beyond { connection, ..Default::default() });
    page.empty.clear();
    page.offers_title = "Not in your library".into();
    page.offers_note = "Looking beyond your library…".into();
    page.offers_retry = false;
    page.in_vain = None;
}

/// The answer to a search, put under what the library has. `index`: this PC's copy, for what is
/// there under another name or came since.
pub(crate) fn searched(base: &PageData, connection: u64, found: Result<Found, Trouble>, index: Option<&Index>) -> PageData {
    let mut page = base.clone();
    looking(&mut page, connection);
    page.tail.clear();
    let above: Vec<&str> = base.songs.iter().map(|song| song.id.as_str())
        .chain(base.lead.iter().chain(&base.shelves).flat_map(|shelf| &shelf.cards).map(|card| card.id.as_str())).collect();
    page.in_vain = match &found {
        Ok(found) => (!found.looked).then_some(InVain(None)),
        Err(trouble) => Some(InVain(Some(*trouble))),
    };
    let under = asks::under(found, &Here::of(index), |id| above.iter().any(|shown| crate::ids::same(shown, id)));
    (page.offers_note, page.offers_retry) = (under.words.into(), under.try_again);
    let albums: Vec<CardData> = under.albums.iter().map(|album| album_card(album, index, false)).collect();
    let artists: Vec<CardData> = under.artists.iter().map(artist_card).collect();
    for (title, cards) in [("Albums", albums), ("Artists", artists)] {
        if !cards.is_empty() {
            page.tail.push(ShelfData { title: title.into(), cards, ..Default::default() });
        }
    }
    page.offers = under.songs.iter().map(song_row).collect();
    if under.words.is_empty() && page.offers.is_empty() && page.tail.is_empty() {
        // There is no such part then; and with nothing above it either, nothing was found.
        page.offers_title.clear();
        if above.is_empty() {
            page.empty = format!("No matches for {}.", page.context);
        }
    }
    page.beyond = Some(Beyond { connection, done: true, albums: under.albums.into_iter().map(|album| album.found).collect(), ..Default::default() });
    page
}

/// An artist as the wider world knows them: what they have released, the library's own opening
/// as usual and the rest there to be asked for. Above it their songs people play most, below it
/// who is like them and what is written of them, each if there is any.
pub(crate) fn artist(connection: u64, artist: &FoundArtist, albums: Vec<FoundAlbum>, beside: Beside, index: Option<&Index>) -> PageData {
    let own = Here::of(index);
    let popular: Vec<OfferData> = beside.popular.into_iter().take(asks::POPULAR_SHOWN).map(|song| song_row(&UnderSong::of(song, &own))).collect();
    let similar = ShelfData { title: "Similar artists".into(), cards: beside.similar.iter().map(|artist| own_artist(artist, index).unwrap_or_else(|| artist_card(artist))).collect(), ..Default::default() };
    let albums: Vec<UnderAlbum> = under_albums(albums, index);
    let cards = |single: bool| -> Vec<CardData> { albums.iter().filter(|album| album.found.single == single).map(|album| album_card(album, index, true)).collect() };
    let shelves = [("Albums", cards(false)), ("Singles and EPs", cards(true))];
    PageData {
        label: "Artist".into(),
        title: artist.name.as_str().into(),
        meta: artist.about.as_ref().map(|about| about.as_str().into()).unwrap_or_default(),
        cover: address(artist.picture.as_ref()),
        cover_round: true,
        empty: if albums.is_empty() { "No releases were found for this artist.".into() } else { String::new() },
        tail: shelves.into_iter().filter(|(_, cards)| !cards.is_empty())
            .map(|(title, cards)| ShelfData { title: title.into(), wrap: true, cards, ..Default::default() })
            .chain(Some(similar).filter(|shelf| !shelf.cards.is_empty())).collect(),
        offers_heading: "Popular".into(),
        offers: popular,
        about: beside.story.map(|story| story.as_str().to_owned()).unwrap_or_default(),
        artist_id: artist.artist_id.as_str().into(),
        local: true,
        request_connection: connection,
        beyond: Some(Beyond { connection, done: true, albums: albums.into_iter().map(|album| album.found).collect(), on: On::Artist, ..Default::default() }),
        ..Default::default()
    }
}

/// An album that isn't in the library, or not all of it: each song with a button of its own.
pub(crate) fn album(connection: u64, album: FoundAlbum, songs: &[FoundSong], index: Option<&Index>) -> PageData {
    let several = songs.iter().any(|song| song.song.disc.is_some_and(|disc| disc > 1));
    let own = Here::of(index);
    let rows: Vec<OfferData> = songs.iter().map(|found| {
        let number = match (found.song.disc.filter(|_| several), found.song.track) {
            (Some(disc), Some(track)) => format!("{disc}-{track}"),
            (None, Some(track)) => track.to_string(),
            _ => String::new(),
        };
        // The page says which album it is.
        OfferData { number, about: String::new(), cover: String::new(), ..song_row(&UnderSong::of(found.clone(), &own)) }
    }).collect();
    let here = here_of(&rows);
    PageData {
        label: if album.single { "Single or EP" } else { "Album" }.into(),
        title: album.album.title.as_str().into(),
        subtitle: album.album.artist.as_str().into(),
        subtitle_route: format!("outside-artist:{}", album.album.artist_id.as_str()),
        meta: album.page_line(),
        cover: address(album.picture.as_ref()),
        empty: if songs.is_empty() { "The songs on this album couldn't be read. It can still be asked for whole.".into() } else { String::new() },
        offers: rows,
        artist_id: album.album.artist_id.as_str().into(),
        local: true,
        request_connection: connection,
        beyond: Some(Beyond { connection, done: true, albums: vec![album], on: On::Album, here, ..Default::default() }),
        ..Default::default()
    }
}

/// What else an artist of the library has made, as a shelf on their own page. `shown`: whether
/// the page lists an album of that name already.
pub(crate) fn shelf(page: &mut PageData, connection: u64, artist: &FoundArtist, albums: Vec<FoundAlbum>, index: Option<&Index>, shown: impl Fn(&str) -> bool) {
    let missing = under_albums(asks::not_shown(albums, shown), index);
    let cards: Vec<CardData> = missing.iter().map(|album| album_card(album, index, true)).collect();
    if !cards.is_empty() {
        page.shelves.push(ShelfData { title: super::NOT_HERE.into(), route: format!("outside-artist:{}", artist.artist_id.as_str()), wrap: false, cards });
        page.request_connection = connection;
        page.beyond = Some(Beyond { connection, done: true, albums: missing.into_iter().map(|album| album.found).collect(), on: On::Shelf, ..Default::default() });
    }
}

fn under_albums(albums: Vec<FoundAlbum>, index: Option<&Index>) -> Vec<UnderAlbum> {
    let own = Here::of(index);
    albums.into_iter().map(|album| UnderAlbum::of(album, &own)).collect()
}

fn song_row(under: &UnderSong) -> OfferData {
    let (found, song) = (&under.found, &under.found.song);
    OfferData {
        album: song.album_id.as_ref().map(|id| id.as_str().into()).unwrap_or_default(),
        album_title: song.album.as_ref().map(|album| album.as_str().into()).unwrap_or_default(),
        title: song.title.as_str().into(),
        artist: song.artist.as_str().into(),
        artist_id: song.artist_id.as_ref().map(|id| id.as_str().into()).unwrap_or_default(),
        artist_name: song.artist.as_str().into(),
        about: found.about(),
        cover: address(found.picture.as_ref()),
        seconds: song.length_ms.map(|ms| ms.div_ceil(1000)).unwrap_or_default(),
        own: under.own.clone().or_else(|| found.have.then(String::new)),
        what: Some(What::Song(song.clone())),
        ..Default::default()
    }
}

/// The library's own album where all of it is there; else a card that can be asked for.
fn album_card(under: &UnderAlbum, index: Option<&Index>, by_year: bool) -> CardData {
    let found = &under.found;
    let own = under.own.as_ref().and_then(|id| index?.library.albums.iter().find(|album| album.id == *id));
    match own {
        Some(own) => CardData { subtitle: found.year.filter(|_| by_year).map_or_else(|| own.subtitle.clone(), |year| year.to_string()), ..own.clone() },
        None => CardData {
            kind: Kind::Request,
            id: found.album.album_id.as_str().into(),
            title: found.album.title.as_str().into(),
            subtitle: found.line(if found.have { Mark::Here } else { Mark::Free }, by_year),
            cover: address(found.picture.as_ref()),
        },
    }
}

fn artist_card(found: &FoundArtist) -> CardData {
    CardData {
        kind: Kind::OutsideArtist,
        id: found.artist_id.as_str().into(),
        title: found.name.as_str().into(),
        subtitle: found.about.as_ref().map_or("Artist", |about| about.as_str()).into(),
        cover: address(found.picture.as_ref()),
    }
}

/// An artist the library has is shown, and opens, as its own.
fn own_artist(found: &FoundArtist, index: Option<&Index>) -> Option<CardData> {
    let id = nexus_core::ids::of_artist(&found.artist_id);
    index?.library.artists.iter().find(|artist| artist.id == id).cloned()
}

fn address(picture: Option<&Picture>) -> String {
    picture.map(|picture| picture.as_str().to_owned()).unwrap_or_default()
}

/// How many of these songs the library has.
fn here_of(offers: &[OfferData]) -> usize {
    offers.iter().filter(|offer| offer.own.is_some()).count()
}

/// Puts on the page how each thing on it stands now. `index`: this PC's copy of the library,
/// which may have got since what the page found missing.
pub(crate) fn mark(page: &mut PageData, known: &Known, index: Option<&Index>) {
    let Some(mut beyond) = page.beyond.take() else { return };
    // Another account's requests say nothing of what this page found.
    if beyond.connection == known.connection() {
        beyond.marks = beyond.albums.iter().map(|album| (album.album.album_id.as_str().to_owned(), known.mark_album(album))).collect();
        let own = Here::of(index);
        for offer in &mut page.offers {
            let Some(what) = &offer.what else { continue };
            if offer.own.as_ref().is_none_or(String::is_empty) && let Some(id) = what.own(&own) {
                offer.own = Some(id);
            }
            offer.mark = if offer.own.is_some() { Mark::Here } else { known.mark(what) };
        }
        for card in page.tail.iter_mut().chain(&mut page.shelves).flat_map(|shelf| &mut shelf.cards).filter(|card| card.kind == Kind::Request) {
            if let Some(album) = beyond.album(&card.id) {
                card.subtitle = album.line(beyond.mark(&card.id), beyond.by_year());
            }
        }
        if let (On::Album, Some(album)) = (beyond.on, beyond.albums.first()) {
            let mark = known.mark_album(album);
            let songs: Vec<Mark> = page.offers.iter().map(|offer| offer.mark).collect();
            page.action = album.page_button(mark, &songs).unwrap_or_default();
            // (It came while the page was open: the page is read again for the rest, `came_since`.)
            page.meta = if mark == Mark::Here { FoundAlbum { have: true, ..album.clone() }.page_line() } else { album.page_line() };
        } else if beyond.on == On::Artist {
            page.action = asks::all_albums(known.to_ask(&beyond.albums).len()).unwrap_or_default();
        }
    }
    page.beyond = Some(beyond);
}

/// More of the album whose page this is came since the page was read: whether all of it did, by
/// the list of requests, and how many of its songs this PC's copy of the library has. None:
/// the page says it as it is.
pub(crate) fn came_since(page: &PageData) -> Option<(bool, usize)> {
    let beyond = page.beyond.as_ref().filter(|beyond| beyond.on == On::Album)?;
    let album = beyond.albums.first().filter(|album| !album.have)?;
    let now = (beyond.mark(album.album.album_id.as_str()) == Mark::Here, here_of(&page.offers));
    (now.0 || now.1 > beyond.here).then_some(now)
}

/// The shelf of artists somebody might like, put on Home after what was played lately, where it
/// always was; or taken off it where there is nobody to suggest.
pub(crate) fn suggest(page: &mut PageData, artists: &[&Suggestion]) {
    page.shelves.retain(|shelf| shelf.title != asks::SUGGESTED_TITLE);
    if artists.is_empty() { return; }
    let cards = artists.iter().map(|one| CardData { subtitle: one.line(), ..artist_card(&one.artist) }).collect();
    let at = page.shelves.iter().position(|shelf| shelf.route == super::RECENTLY_PLAYED).map_or(page.shelves.len(), |at| at + 1);
    page.shelves.insert(at, ShelfData { title: asks::SUGGESTED_TITLE.into(), cards, ..Default::default() });
}

// ---- the Requests page ----------------------------------------------------------------------------

/// A row of the page: what its buttons and its menu act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Asked {
    pub row: RowId,
    pub what: What,
    pub may_take_back: bool,
    pub may_try_again: bool,
    /// Ordinary Play button and menu entry are offered (false while updating or short).
    pub may_play: bool,
    /// Where it is in the library, once this PC's copy has it (kept even while an arrived album
    /// is still short so the person can open it and play individual tracks).
    pub own: Option<String>,
    /// The files that need a check, which this person may decide on. (Here themselves and not
    /// where they are on the page: a menu goes on being of what it was opened for.)
    pub to_check: Vec<HeldFile>,
    /// Where those that are listed under the row are in the page's `held`. (A song's always is;
    /// an album's are once its row is pressed.)
    pub held: std::ops::Range<usize>,
}

impl Asked {
    /// An album can have many: pressing its row lists them.
    pub fn may_list(&self) -> bool {
        !self.to_check.is_empty() && matches!(self.what, What::Album(_))
    }

    /// The one file that a song waits for.
    pub fn song_to_check(&self) -> Option<&HeldFile> {
        self.to_check.first().filter(|_| !self.may_list())
    }
}

/// A file under a row, with its buttons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HeldFile {
    pub this: This,
    /// The song it is held for.
    pub title: String,
    /// What doesn't fit. Empty for a song: its row says so already.
    pub words: String,
    /// It can be kept, or another looked for. Not while a press on its row is out: until the
    /// answer it stays where it is, and can be listened to.
    pub free: bool,
}

/// The page as core lays it out, in the window's list of songs. `listed`: the album whose files
/// to check are listed.
pub(crate) fn requests(asked: &Page<'_>, connection: u64, index: Option<&Index>, listed: Option<RowId>) -> PageData {
    let mut page = PageData { request_connection: connection, more_arrived: asked.more_arrived, ..super::opening_requests() };
    let own = Here::of(index);
    for section in &asked.sections {
        for (at, shown) in section.rows.iter().enumerate() {
            let what = &shown.row.what;
            page.songs.push(crate::subsonic::Song {
                title: what.title().into(),
                artist: what.artist().into(),
                cover_art: address(shown.row.picture.as_ref()),
                ..Default::default()
            });
            page.song_notes.push(shown.line.clone());
            let album = matches!(what, What::Album(_));
            let to_check: Vec<HeldFile> = shown.row.held.iter().filter(|_| shown.row.may_decide).map(|file| HeldFile {
                this: file.this(shown.row.row), title: file.title.as_str().into(), words: if album { file.words() } else { String::new() }, free: shown.may_decide,
            }).collect();
            let from = page.held.len();
            if !album || listed == Some(shown.row.row) { page.held.extend(to_check.iter().cloned()); }
            let own_id = (shown.row.state == State::Here).then(|| what.own(&own)).flatten();
            page.asked.push(Asked {
                row: shown.row.row, what: what.clone(), may_take_back: shown.may_take_back, may_try_again: shown.may_try_again,
                may_play: shown.here && own_id.is_some(), own: own_id, to_check, held: from..page.held.len(),
            });
            page.asked_sections.push(if at == 0 { section.title.clone() } else { String::new() });
        }
    }
    if !asked.opening {
        let words = asked.words.unwrap_or_default().to_owned();
        (page.empty, page.notice) = if page.songs.is_empty() { (words, String::new()) } else { (String::new(), words) };
    }
    page
}

#[cfg(test)]
mod tests;
