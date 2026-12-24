//! Music that isn't in the library, on a page: what the Nexus server found (`crate::asks`),
//! laid out, and how each of it stands with the person's own requests.
//!
//! The first is done once, when the answer comes, on any thread. The second, [`mark`], is done
//! on the window's thread each time a request changes, and only changes words and buttons: no
//! search is repeated for it, and nothing on the page moves.

use std::collections::HashMap;

use nexus_core::nexus::asks::{FoundAlbum, FoundArtist, FoundSong, Picture, Row, RowId, State, What};

use super::{CardData, Kind, OfferData, PageData, ShelfData};
use crate::asks::known::{Known, Mark};
use crate::asks::{Found, Trouble, album_here, song_here};
use crate::search::Index;

pub(crate) const COULD_NOT_LOOK: &str = "Couldn't look beyond your library just now.";
pub(crate) const FOUND: &str = "Request a song or a whole album.";
pub(crate) const NOTHING_ASKED: &str = "You haven't asked for any music yet. Search for something that isn't in your library.";

/// What the button beside something that is not in the library does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Offered {
    #[default]
    Free,
    /// Pressed, and not answered yet: no button.
    Asking,
    /// Leads to the Requests page.
    Requested,
    /// It couldn't be had: tried again.
    Again,
    /// Opens the library's own.
    Here,
}

impl Offered {
    pub fn to_ui(self) -> crate::ui::Offered {
        match self {
            Self::Free => crate::ui::Offered::Free,
            Self::Asking => crate::ui::Offered::Asking,
            Self::Requested => crate::ui::Offered::Requested,
            Self::Again => crate::ui::Offered::Again,
            Self::Here => crate::ui::Offered::Here,
        }
    }
}

impl From<Mark> for Offered {
    fn from(mark: Mark) -> Self {
        match mark {
            Mark::Free => Self::Free,
            Mark::Asking => Self::Asking,
            Mark::Requested(_) => Self::Requested,
            Mark::TryAgain(_) => Self::Again,
            Mark::Here(_) => Self::Here,
        }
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
    marks: HashMap<String, Offered>,
}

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

    pub fn offered(&self, album: &str) -> Offered {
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
}

/// The answer to a search, put under what the library has. `index`: this PC's copy, for what is
/// there under another name or came since.
pub(crate) fn searched(base: &PageData, connection: u64, found: Result<Found, Trouble>, index: Option<&Index>) -> PageData {
    let mut page = base.clone();
    looking(&mut page, connection);
    page.offers.clear();
    page.tail.clear();
    let found = match found {
        Ok(found) => {
            page.offers_retry = !found.looked;
            page.offers_note = if found.looked { FOUND } else { COULD_NOT_LOOK }.into();
            found
        }
        Err(trouble) => {
            page.offers_retry = !matches!(trouble, Trouble::Refused(reason) if !passing(reason));
            page.offers_note = if page.offers_retry { COULD_NOT_LOOK } else { trouble.sentence() }.into();
            Found::default()
        }
    };
    let nothing = found == Found { looked: true, ..Default::default() };
    if nothing {
        page.offers_note.clear();
    }
    // What the results above show already is not offered again. What the library has and they
    // do not show stays, with a tick.
    let shown = |id: &str| base.songs.iter().any(|song| crate::ids::same(&song.id, id));
    let card = |id: &str| base.lead.iter().chain(&base.shelves).flat_map(|shelf| &shelf.cards).any(|card| card.id == id);
    page.offers = found.songs.iter().map(|song| song_row(song, index)).filter(|row| row.own.as_deref().is_none_or(|own| !shown(own))).collect();
    let albums: Vec<CardData> = found.albums.iter().map(|album| album_card(album, index, false)).filter(|album| !card(&album.id)).collect();
    let artists: Vec<CardData> = found.artists.iter().filter(|artist| !card(&format!("artist:mbid:{}", artist.artist_id.as_str()))).map(artist_card).collect();
    for (title, cards) in [("Albums", albums), ("Artists", artists)] {
        if !cards.is_empty() {
            page.tail.push(ShelfData { title: title.into(), cards, ..Default::default() });
        }
    }
    page.beyond = Some(Beyond { connection, done: true, albums: found.albums, ..Default::default() });
    page
}

/// Whether trying again in a moment can help.
fn passing(reason: nexus_core::nexus::asks::Refusal) -> bool {
    use nexus_core::nexus::asks::Refusal;
    matches!(reason, Refusal::Busy | Refusal::Unreachable | Refusal::NotDealtWith)
}

/// An artist as the wider world knows them: what they have released, the library's own opening
/// as usual and the rest there to be asked for.
pub(crate) fn artist(connection: u64, artist: &FoundArtist, albums: Vec<FoundAlbum>, index: Option<&Index>) -> PageData {
    let cards = |single: bool| -> Vec<CardData> { albums.iter().filter(|album| album.single == single).map(|album| album_card(album, index, true)).collect() };
    let shelves = [("Albums", cards(false)), ("Singles and EPs", cards(true))];
    PageData {
        label: "Artist".into(),
        title: artist.name.as_str().into(),
        meta: artist.about.as_ref().map(|about| about.as_str().into()).unwrap_or_default(),
        cover: address(artist.picture.as_ref()),
        cover_round: true,
        empty: if albums.is_empty() { "No releases were found for this artist.".into() } else { String::new() },
        tail: shelves.into_iter().filter(|(_, cards)| !cards.is_empty())
            .map(|(title, cards)| ShelfData { title: title.into(), wrap: true, cards, ..Default::default() }).collect(),
        artist_id: artist.artist_id.as_str().into(),
        local: true,
        request_connection: connection,
        beyond: Some(Beyond { connection, done: true, albums, on: On::Artist, ..Default::default() }),
        ..Default::default()
    }
}

/// An album that isn't in the library, or not all of it: each song with a button of its own.
pub(crate) fn album(connection: u64, album: FoundAlbum, songs: &[FoundSong], index: Option<&Index>) -> PageData {
    let several = songs.iter().any(|song| song.song.disc.is_some_and(|disc| disc > 1));
    let rows = songs.iter().map(|found| {
        let number = match (found.song.disc.filter(|_| several), found.song.track) {
            (Some(disc), Some(track)) => format!("{disc}-{track}"),
            (None, Some(track)) => track.to_string(),
            _ => String::new(),
        };
        // The page says which album it is.
        OfferData { number, about: String::new(), cover: String::new(), ..song_row(found, index) }
    }).collect();
    PageData {
        label: if album.single { "Single or EP" } else { "Album" }.into(),
        title: album.album.title.as_str().into(),
        subtitle: album.album.artist.as_str().into(),
        subtitle_route: format!("outside-artist:{}", album.album.artist_id.as_str()),
        meta: with_year(&album, &here_words(&album).unwrap_or_else(|| if album.have { "In your library" } else { "Not in your library" }.into())),
        cover: address(album.picture.as_ref()),
        empty: if songs.is_empty() { "The songs on this album couldn't be read. It can still be asked for whole.".into() } else { String::new() },
        offers: rows,
        artist_id: album.album.artist_id.as_str().into(),
        local: true,
        request_connection: connection,
        beyond: Some(Beyond { connection, done: true, albums: vec![album], on: On::Album, ..Default::default() }),
        ..Default::default()
    }
}

/// What else an artist of the library has made, as a shelf on their own page. `shown`: whether
/// the page lists an album of that name already.
pub(crate) fn shelf(page: &mut PageData, connection: u64, artist: &FoundArtist, albums: Vec<FoundAlbum>, index: Option<&Index>, shown: impl Fn(&str) -> bool) {
    let missing: Vec<FoundAlbum> = albums.into_iter().filter(|album| !album.have && !album.single)
        .filter(|album| here_words(album).is_some() || !shown(album.album.title.as_str())).collect();
    let cards: Vec<CardData> = missing.iter().map(|album| album_card(album, index, true)).collect();
    if !cards.is_empty() {
        page.shelves.push(ShelfData { title: super::NOT_HERE.into(), route: format!("outside-artist:{}", artist.artist_id.as_str()), wrap: false, cards });
        page.request_connection = connection;
        page.beyond = Some(Beyond { connection, done: true, albums: missing, on: On::Shelf, ..Default::default() });
    }
}

fn song_row(found: &FoundSong, index: Option<&Index>) -> OfferData {
    let song = &found.song;
    let own = index.and_then(|index| song_here(index, song));
    let album = song.album.as_ref().map(|album| album.as_str()).unwrap_or_default();
    let year = found.year.map(|year| year.to_string()).unwrap_or_default();
    OfferData {
        album: song.album_id.as_ref().map(|id| id.as_str().into()).unwrap_or_default(),
        album_title: album.into(),
        title: song.title.as_str().into(),
        artist: song.artist.as_str().into(),
        artist_id: song.artist_id.as_ref().map(|id| id.as_str().into()).unwrap_or_default(),
        artist_name: song.artist.as_str().into(),
        about: [album, &year].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" • "),
        cover: address(found.picture.as_ref()),
        seconds: song.length_ms.map(|ms| ms.div_ceil(1000)).unwrap_or_default(),
        own: own.or_else(|| found.have.then(String::new)),
        what: Some(What::Song(song.clone())),
        ..Default::default()
    }
}

/// The library's own album where all of it is there; else a card that can be asked for.
fn album_card(found: &FoundAlbum, index: Option<&Index>, by_year: bool) -> CardData {
    let whole = index.filter(|_| found.have).and_then(|index| {
        let id = album_here(index, &found.album)?;
        index.library.albums.iter().find(|album| album.id == id)
    });
    let year = found.year.map(|year| year.to_string()).unwrap_or_default();
    match whole {
        Some(own) => CardData { subtitle: if year.is_empty() { own.subtitle.clone() } else { year }, ..own.clone() },
        None => CardData {
            kind: Kind::Request,
            id: found.album.album_id.as_str().into(),
            title: found.album.title.as_str().into(),
            subtitle: card_words(found, if found.have { Offered::Here } else { Offered::Free }, by_year),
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

fn address(picture: Option<&Picture>) -> String {
    picture.map(|picture| picture.as_str().to_owned()).unwrap_or_default()
}

/// Whether the library has some of its songs and not the others.
pub(crate) fn in_part(album: &FoundAlbum) -> bool {
    here_words(album).is_some()
}

/// "4 of 12 here", where a part of it is.
fn here_words(album: &FoundAlbum) -> Option<String> {
    match (album.here, album.of) {
        (Some(here), Some(of)) if !album.have && here > 0 && here < of => Some(format!("{here} of {of} here")),
        _ => None,
    }
}

fn with_year(album: &FoundAlbum, words: &str) -> String {
    album.year.map_or_else(|| words.to_owned(), |year| format!("{year} • {words}"))
}

/// How an album stands: where the library has it, that; else as the person's requests say.
pub(crate) fn offered(album: &FoundAlbum, known: &Known) -> Offered {
    if album.have { Offered::Here } else { known.mark(&What::Album(album.album.clone())).into() }
}

/// Puts on the page how each thing on it stands now.
pub(crate) fn mark(page: &mut PageData, known: &Known) {
    let Some(mut beyond) = page.beyond.take() else { return };
    // Another account's requests say nothing of what this page found.
    if beyond.connection == known.connection() {
        beyond.marks = beyond.albums.iter().map(|album| (album.album.album_id.as_str().to_owned(), offered(album, known))).collect();
        for offer in &mut page.offers {
            let Some(what) = &offer.what else { continue };
            offer.mark = if offer.own.is_some() { Offered::Here } else { known.mark(what).into() };
        }
        for card in page.tail.iter_mut().chain(&mut page.shelves).flat_map(|shelf| &mut shelf.cards).filter(|card| card.kind == Kind::Request) {
            if let Some(album) = beyond.album(&card.id) {
                card.subtitle = card_words(album, beyond.offered(&card.id), beyond.by_year());
            }
        }
        if beyond.on == On::Album {
            page.action = beyond.albums.first().map(|album| album_action(album, offered(album, known))).unwrap_or_default();
        } else if beyond.on == On::Artist {
            let open = to_ask(&beyond, known).len();
            page.action = if open > 1 { format!("Request all {open} albums") } else { String::new() };
        }
    }
    page.beyond = Some(beyond);
}

fn card_words(album: &FoundAlbum, offered: Offered, by_year: bool) -> String {
    let state = match offered {
        Offered::Asking => Some("Asking…".to_owned()),
        Offered::Requested => Some("Requested".to_owned()),
        Offered::Here => Some("In your library".to_owned()),
        Offered::Again => Some("Couldn't get it".to_owned()).filter(|_| here_words(album).is_none()).or_else(|| here_words(album)),
        Offered::Free => here_words(album),
    };
    let year = album.year.map(|year| year.to_string());
    let artist = (!by_year).then(|| album.album.artist.as_str().to_owned());
    // The state is never what is cut off for want of room.
    let last = state.or_else(|| year.clone().filter(|_| !by_year));
    [artist, year.filter(|_| by_year), last].into_iter().flatten().collect::<Vec<_>>().join(" • ")
}

fn album_action(album: &FoundAlbum, offered: Offered) -> String {
    match offered {
        Offered::Here => String::new(),
        Offered::Asking => "Asking…".into(),
        Offered::Requested => "Requested".into(),
        Offered::Free | Offered::Again => match (album.here, album.of) {
            (Some(here), Some(of)) if here > 0 && here < of => format!("Request the rest ({})", of - here),
            _ if offered == Offered::Again => "Try again".into(),
            _ => "Request album".into(),
        },
    }
}

/// What "Request all" asks for: the albums, not the singles and EPs, that are neither here nor
/// asked for.
pub(crate) fn to_ask(beyond: &Beyond, known: &Known) -> Vec<What> {
    beyond.albums.iter().filter(|album| !album.single && matches!(offered(album, known), Offered::Free | Offered::Again))
        .map(|album| What::Album(album.album.clone())).collect()
}

// ---- the Requests page ----------------------------------------------------------------------------

/// A row of the page: what its buttons and its menu act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Asked {
    pub row: RowId,
    pub what: What,
    pub may_take_back: bool,
    pub may_try_again: bool,
    /// Where it is in the library, once this PC's copy has it.
    pub own: Option<String>,
}

/// How many of what has arrived are listed before "Show all".
pub(crate) const ARRIVED_LISTED: usize = 4;

/// The page as it is known now. None: nothing to draw yet. `all`: everything that arrived is
/// wanted, not only the newest. `line` says how a row stands.
pub(crate) fn requests(known: &Known, now_ms: u64, all: bool, index: Option<&Index>, line: impl Fn(&Row) -> String) -> Option<PageData> {
    let parts = known.parts(now_ms);
    if !known.ready() && known.rows().next().is_none() {
        return None;
    }
    let listed = if all { parts.arrived.len() } else { ARRIVED_LISTED.min(parts.arrived.len()) };
    let mut page = PageData {
        request_connection: known.connection(), empty: String::new(), more_arrived: listed < parts.arrived.len(), ..super::opening_requests()
    };
    let sections = [("Arrived".to_owned(), &parts.arrived[..listed]), (format!("On their way ({})", parts.coming.len()), &parts.coming[..]), (format!("Couldn't get ({})", parts.missing.len()), &parts.missing[..])];
    for (title, rows) in sections {
        for (at, row) in rows.iter().enumerate() {
            let changing = known.changing(row.row);
            let own = index.filter(|_| row.state == State::Here).and_then(|index| match &row.what {
                What::Song(song) => song_here(index, song),
                What::Album(album) => album_here(index, album),
            });
            page.songs.push(crate::subsonic::Song {
                title: row.what.title().into(),
                artist: row.what.artist().into(),
                cover_art: address(row.picture.as_ref()),
                ..Default::default()
            });
            page.song_notes.push(line(row));
            page.asked.push(Asked {
                row: row.row, what: row.what.clone(), may_take_back: row.may_take_back && !changing, may_try_again: row.may_try_again && !changing, own,
            });
            page.asked_sections.push(if at == 0 { title.clone() } else { String::new() });
        }
    }
    if page.songs.is_empty() {
        page.empty = if known.ready() { NOTHING_ASKED.into() } else { super::opening_requests().empty };
    }
    Some(page)
}

/// The side bar's entry.
pub(crate) fn entry(on_their_way: usize) -> String {
    if on_their_way == 0 { "Requests".into() } else { format!("Requests ({on_their_way})") }
}

#[cfg(test)]
mod tests;
