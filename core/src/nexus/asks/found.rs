//! Music that isn't in the library, as a search or a page found it: what is offered, and how
//! each of it is said to stand.

use super::said::counted;
use super::{Album, FoundAlbum, FoundArtist, FoundSong, Here, Mark, Refusal, Row, Song, State, Trouble, What};
use serde::Serialize;

const REQUEST: &str = "Request a song or a whole album.";
/// Said also by an app whose question never left (nobody is signed in).
pub const COULD_NOT_LOOK: &str = "Couldn't look beyond your library just now.";

/// The app's own copy of the library, as it is asked here.
pub trait Own {
    /// The song that is this recording ([`crate::ids::same`]), by its id in the copy.
    fn song(&self, id: &str) -> Option<String>;
    /// The songs of this title and this artist, case aside, by their ids.
    fn named(&self, title: &str, artist: &str) -> Vec<String>;
    /// Whether there is an album of this id.
    fn album(&self, id: &str) -> bool;
    /// How many songs of this album are in the copy, when known. None: only presence is known
    /// ([`Own::album`]).
    fn album_songs(&self, _id: &str) -> Option<u32> {
        None
    }
}

impl Song {
    /// Where it is in the app's own copy. By its recording; a song nobody has a MusicBrainz id
    /// for, by its names, if only one goes by them.
    pub fn own(&self, own: &dyn Own) -> Option<String> {
        if let Some(recording) = &self.recording_id {
            return own.song(&format!("song:recording:{}", recording.as_str()));
        }
        let mut one = crate::ids::one_of_each(own.named(self.title.as_str(), self.artist.as_str()), |id| id);
        if one.len() == 1 { one.pop() } else { None }
    }
}

impl Album {
    /// The same for an album: only its release group says which it is.
    pub fn own(&self, own: &dyn Own) -> Option<String> {
        let id = self.library_id();
        own.album(&id).then_some(id)
    }

    fn library_id(&self) -> String {
        format!("album:release-group:{}", self.album_id.as_str())
    }
}

impl What {
    pub fn own(&self, own: &dyn Own) -> Option<String> {
        match self {
            Self::Song(song) => song.own(own),
            Self::Album(album) => album.own(own),
        }
    }
}

impl Row {
    /// Whether `own` has this arrived request ready to play: for a song, the song itself; for an
    /// album, the album with at least `self.of` songs when that total is known (`self.of > 0`)
    /// and `own` reports song counts.
    pub fn ready_in(&self, own: &dyn Own) -> bool {
        match &self.what {
            What::Song(song) => song.own(own).is_some(),
            What::Album(album) => {
                let Some(id) = album.own(own) else { return false };
                match own.album_songs(&id) {
                    None => true,
                    Some(0) => false,
                    Some(count) if self.of > 0 => count >= self.of,
                    Some(_) => true,
                }
            }
        }
    }

    /// When this is an arrived album whose expected total is known (`self.of > 0`) and `own`
    /// still has fewer than `self.of` songs of it, says how many are on `here` so ordinary album
    /// Play stays withheld.
    pub fn short_line(&self, own: &dyn Own, here: Here) -> Option<String> {
        if self.state != State::Here {
            return None;
        }
        album_short(&self.what, self.of, own, here)
    }
}

/// When `what` is an album whose expected total `of` is known (`> 0`) and `own` still has fewer
/// than `of` songs of it, returns `"<count> of <of> songs on this PC"` or `"… on this phone"`.
pub(super) fn album_short(what: &What, of: u32, own: &dyn Own, here: Here) -> Option<String> {
    if of == 0 {
        return None;
    }
    let What::Album(album) = what else { return None };
    let id = album.own(own)?;
    let count = own.album_songs(&id)?;
    (count < of).then(|| format!("{count} of {of} songs on {}", here.this_lower()))
}

/// The answer to a `find`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    /// False: the server could not look. Nothing found is then not "nothing there".
    pub looked: bool,
    pub songs: Vec<FoundSong>,
    pub albums: Vec<FoundAlbum>,
    pub artists: Vec<FoundArtist>,
}

/// "Not in your library", under what the library has: songs, then albums, then artists.
///
/// With no words and nothing in it, there is no such part; and if the library had nothing
/// either, that is the only time "No matches" is said.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Under {
    pub words: &'static str,
    /// "Try again" stands beside the words.
    pub try_again: bool,
    /// While all kinds are shown, 4 and then "Show all".
    pub songs: Vec<UnderSong>,
    pub albums: Vec<UnderAlbum>,
    pub artists: Vec<FoundArtist>,
}

/// `have`: it is in the library, by the server or by the app's own copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnderSong {
    pub found: FoundSong,
    /// Its id in the app's own copy, which it opens as.
    pub own: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UnderAlbum {
    pub found: FoundAlbum,
    /// Its id in the app's own copy, where all of it is there: it is drawn and opens as that.
    pub own: Option<String>,
}

/// Between two looks for the same thing where the one before came to nothing: after the first, and
/// twice as long each time, up to once a minute. After so many of them, about an hour, whatever is
/// wrong will not be over in a minute: a page left open overnight looks every ten.
const AGAIN_MS: u64 = 5_000;
const AGAIN_LONGEST_MS: u64 = 60_000;
const AGAIN_WITHIN_THE_HOUR: u32 = 62;
const AGAIN_LATER_MS: u64 = 10 * 60_000;

/// A search beyond the library, a pasted link, or the page of an artist or an album that is not
/// here came to nothing: how long until it is looked for again **by itself**, for as long as it
/// stays on screen in an app that is in front. None: not by itself.
///
/// `why`: None where there was an answer, and it said that the server could not look
/// ([`Found::looked`] is false). `failures`: how many looks for this same thing have come to
/// nothing in a row, with this one; "Try again" pressed begins at one again, and so does somebody
/// coming back to the app. It never ends: after the longest outage the page still comes by itself.
///
/// The words and "Try again" stay meanwhile: nothing goes grey for a look nobody asked for.
/// (The app need not know that the server is back: the status it asks for now and then may not
/// have been asked while it was away.)
pub fn look_again_ms(why: Option<Trouble>, failures: u32) -> Option<u64> {
    let least = match why {
        // Nobody waits for it; or this server would say the same again.
        Some(Trouble::Stopped | Trouble::Refused { reason: Refusal::NotDealtWith }) => return None,
        Some(trouble) if !trouble.may_pass() => return None,
        Some(Trouble::Busy { wait_ms }) => wait_ms,
        _ => 0,
    };
    let wait = match failures {
        0..=AGAIN_WITHIN_THE_HOUR => (AGAIN_MS << failures.saturating_sub(1).min(10)).min(AGAIN_LONGEST_MS),
        _ => AGAIN_LATER_MS,
    };
    Some(wait.max(least))
}

/// Lays out the answer to a search. `shown`: whether the results above show this id already
/// (compared by [`crate::ids::same`]): that is not offered again. What the library has and they
/// do not show stays, with a tick.
///
/// Done once for an answer. How each of it stands ([`super::Known::mark_song`]) is asked again
/// each time a request changes, and nothing moves for it.
pub fn under(found: Result<Found, Trouble>, own: &dyn Own, shown: impl Fn(&str) -> bool) -> Under {
    let found = match found {
        Ok(found) => found,
        Err(trouble) => {
            let words = match trouble {
                Trouble::Refused { reason: reason @ (Refusal::LinkNotReached | Refusal::LinkNotFound | Refusal::LinkNotKnown) } => reason.sentence(),
                _ if trouble.may_pass() => COULD_NOT_LOOK,
                _ => trouble.sentence(),
            };
            return Under { words, try_again: trouble.may_pass(), ..Under::default() };
        }
    };
    let songs: Vec<UnderSong> = found.songs.into_iter().map(|found| UnderSong::of(found, own))
        .filter(|song| song.own.as_deref().is_none_or(|id| !shown(id))).collect();
    let albums: Vec<UnderAlbum> = found.albums.into_iter().map(|found| UnderAlbum::of(found, own))
        .filter(|album| album.own.as_deref().is_none_or(|id| !shown(id)))
        // One of which nobody knows that anything is missing is not offered under itself.
        .filter(|album| album.found.some_here().is_none() || !shown(&album.found.album.library_id())).collect();
    let artists: Vec<FoundArtist> = found.artists.into_iter()
        .filter(|artist| !shown(&format!("artist:mbid:{}", artist.artist_id.as_str()))).collect();
    let nothing = songs.is_empty() && albums.is_empty() && artists.is_empty();
    let words = if !found.looked { COULD_NOT_LOOK } else if nothing { "" } else { REQUEST };
    Under { words, try_again: !found.looked, songs, albums, artists }
}

impl UnderSong {
    /// Also for the songs of an album's page.
    pub fn of(found: FoundSong, own: &dyn Own) -> Self {
        let own = found.song.own(own);
        Self { found: FoundSong { have: found.have || own.is_some(), ..found }, own }
    }
}

impl UnderAlbum {
    /// Also for the albums of an artist's page.
    pub fn of(found: FoundAlbum, own: &dyn Own) -> Self {
        let own = found.album.own(own).filter(|_| found.have);
        Self { found, own }
    }
}

/// The shelf on the page of an artist the library has: the albums it does not have, or not all
/// of. `named`: whether the page lists an album of that title already.
pub fn not_shown(albums: Vec<FoundAlbum>, named: impl Fn(&str) -> bool) -> Vec<FoundAlbum> {
    albums.into_iter().filter(|album| !album.have && !album.single && (album.in_part().is_some() || !named(album.album.title.as_str()))).collect()
}

/// The button of an artist's page, for so many albums ([`super::Known::to_ask`]); it asks first
/// ([`super::Question::all_albums`]). None: with one album or none there is no such button.
pub fn all_albums(count: usize) -> Option<String> {
    (count > 1).then(|| format!("Request all {}", counted(count, false)))
}

impl FoundSong {
    /// "Cartography of Rain • 1998", of what is known.
    pub fn about(&self) -> String {
        joined([self.song.album.as_ref().map(|album| album.as_str().to_owned()), self.year.map(|year| year.to_string())])
    }
}

impl FoundAlbum {
    /// Where the library has some of its songs and not the others: how many, and of how many.
    pub fn in_part(&self) -> Option<(u32, u32)> {
        match (self.here, self.of) {
            (Some(here), Some(of)) if !self.have && here > 0 && here < of => Some((here, of)),
            _ => None,
        }
    }

    /// Where the library has songs of it, and nobody knows of how many: Aurral has no whole list of
    /// its songs. All of it may be here. (A server that came before gives as many as it knows of.)
    fn some_here(&self) -> Option<u32> {
        self.here.filter(|here| !self.have && *here > 0 && self.in_part().is_none())
    }

    fn here_words(&self) -> Option<String> {
        let some = || self.some_here().map(|here| format!("{} here", counted(here as usize, true)));
        self.in_part().map(|(here, of)| format!("{here} of {of} here")).or_else(some)
    }

    /// Under its title in a list: "Brindle Hollow • Requested". `by_year`: on the page of its
    /// artist, who need not be named. The last part says how it stands and is never cut off for
    /// want of room.
    pub fn line(&self, mark: Mark, by_year: bool) -> String {
        let stands = match mark {
            Mark::Asking => Some("Asking…".to_owned()),
            Mark::Requested(_) => Some("Requested".to_owned()),
            Mark::Here => Some("In your library".to_owned()),
            Mark::TryAgain(_) | Mark::CannotAsk(_) => self.here_words().or_else(|| Some("Couldn't get it".to_owned())),
            Mark::Free => self.here_words(),
        };
        let year = self.year.map(|year| year.to_string());
        if by_year {
            joined([year, stands])
        } else {
            joined([Some(self.album.artist.as_str().to_owned()), stands.or(year)])
        }
    }

    /// Under its title on its own page: "1998 • 4 of 12 here", "1998 • 4 songs here".
    pub fn page_line(&self) -> String {
        let stands = self.here_words().unwrap_or_else(|| if self.have { "In your library" } else { "Not in your library" }.into());
        joined([self.year.map(|year| year.to_string()), Some(stands)])
    }

    /// The button of its page. None: it is all here. Under [`Mark::Asking`] it can't be pressed.
    pub fn button(&self, mark: Mark) -> Option<String> {
        Some(match (mark, self.in_part()) {
            (Mark::Here | Mark::CannotAsk(_), _) => return None,
            (Mark::Asking, _) => "Asking…".into(),
            (Mark::Requested(_), _) => "Requested".into(),
            (_, Some((here, of))) => format!("Request the rest ({})", of - here),
            (Mark::TryAgain(_), None) if self.some_here().is_none() => "Try again".into(),
            (_, None) => self.entry().into(),
        })
    }

    /// The button of its page, given the marks of its listed songs. Hidden only when songs of this
    /// album are already here with no known total (`some_here`), every listed song is already here
    /// (`Mark::Here`), and the album is free or retryable (leaving in-flight `Asking…` /
    /// `Requested` visible, and keeping `Request album` / `Request the rest` when the album itself
    /// is not here or is known to be short). An empty song list falls back to
    /// [`FoundAlbum::button`] so an album whose track list could not be read can still be asked for.
    pub fn page_button(&self, mark: Mark, songs: &[Mark]) -> Option<String> {
        if self.some_here().is_some()
            && matches!(mark, Mark::Free | Mark::TryAgain(_))
            && !songs.is_empty()
            && songs.iter().all(|song| *song == Mark::Here)
        {
            return None;
        }
        self.button(mark)
    }

    /// The entry in its menu that asks for it.
    pub fn entry(&self) -> &'static str {
        match (self.in_part(), self.some_here()) {
            (Some(_), _) => "Request the rest",
            // (Nobody knows that there is a rest.)
            (_, Some(_)) => "Request any missing songs",
            _ => "Request album",
        }
    }

    /// What its plus is called.
    pub fn plus(&self) -> String {
        let title = self.album.title.as_str();
        match (self.in_part(), self.some_here()) {
            (None, None) => format!("Request “{title}”"),
            _ => format!("{} of “{title}”", self.entry()),
        }
    }
}

fn joined<const N: usize>(parts: [Option<String>; N]) -> String {
    parts.into_iter().flatten().collect::<Vec<_>>().join(" • ")
}

#[cfg(test)]
mod tests;
