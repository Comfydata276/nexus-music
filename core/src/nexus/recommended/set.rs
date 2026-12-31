//! The set the server keeps for one playlist of one person: when a new one is due, which songs
//! are picked, and how it goes on while the playlist changes a little.
//!
//! **What stays is the point.** A set lasts a week, or until a third of the playlist is other
//! than it was. In between only a row that has to go is replaced, where it stood: a song that is
//! in the playlist now, or that the library no longer has.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet, VecDeque};

use sha2::{Digest, Sha256};

use super::SHOWN;
use super::heard::Heard;
use crate::holdings::plain;
use crate::ids;
use crate::model::Song;

/// How many more are kept, for the places of rows that go.
pub const SPARE: usize = 30;
/// How long a set lasts.
pub const LASTS_MS: u64 = 7 * 24 * 60 * 60 * 1000;
/// A playlist has changed enough for a new one when one song in so many is another, and no
/// fewer than [`LEAST`].
const ONE_IN: usize = 3;
const LEAST: usize = 3;
/// How many by one artist, at most, of those shown and spare together: whichever of them are
/// shown, there are never more.
const BY_ONE: usize = 2;
/// How many songs of the playlist the music server is asked about, and for how many like each.
pub const SEEDS: usize = 3;
pub const ALIKE: usize = 30;
/// How many of the playlist's genre it is asked for where those are too few.
pub const OF_GENRE: usize = 40;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Set {
    /// Those shown, in order: never more than [`SHOWN`].
    pub songs: Vec<String>,
    /// The next ones, the best first.
    pub spare: Vec<String>,
    /// The playlist it was made for ([`basis`]).
    pub basis: Vec<u64>,
    pub made_ms: u64,
}

impl Set {
    /// Of what [`pick`] picked.
    pub fn of(mut picks: Vec<String>, listed: &[Song], now_ms: u64) -> Self {
        let spare = picks.split_off(picks.len().min(SHOWN));
        Self { songs: picks, spare, basis: basis(listed), made_ms: now_ms }
    }
}

/// Which recordings a playlist has, as a number for each, in the order of the numbers: enough to
/// tell how much of it has changed, and no more. Its order, and a second copy of a song, are not
/// in it.
pub fn basis(listed: &[Song]) -> Vec<u64> {
    let number = |song: &Song| {
        Sha256::digest(ids::recording(&song.id).as_bytes()).iter().take(8).fold(0u64, |number, &byte| (number << 8) | u64::from(byte))
    };
    let mut numbers: Vec<u64> = listed.iter().map(number).collect();
    numbers.sort_unstable();
    numbers.dedup();
    numbers
}

/// Whether so much came or went, whichever is more, that the set no longer fits. Both as
/// [`basis`] gives them.
fn changed(before: &[u64], now: &[u64]) -> bool {
    let both = now.iter().filter(|number| before.binary_search(number).is_ok()).count();
    let longer = before.len().max(now.len());
    let other = longer - both;
    other >= LEAST && other * ONE_IN >= longer
}

/// Whether a new set is to be made. While the page stays open (`opening` is false) only where
/// there is none at all.
pub fn due(set: Option<&Set>, listed: &[Song], opening: bool, now_ms: u64) -> bool {
    // (Made a week ahead of the clock: the clock was wrong then, or is now.)
    set.is_none_or(|set| opening && (now_ms.abs_diff(set.made_ms) >= LASTS_MS || changed(&set.basis, &basis(listed))))
}

/// Whether what was picked is to be the set for a week: not a short one that is short only
/// because a question had no answer.
pub fn worth_keeping(picks: usize, all_answered: bool) -> bool {
    picks >= SHOWN || picks > 0 && all_answered
}

/// The songs of the playlist to ask about: [`SEEDS`] of those the library has, drawn. `draw(n)`
/// gives a number below `n`.
pub fn seeds(listed: &[Song], mut draw: impl FnMut(usize) -> usize) -> Vec<&str> {
    let there: Vec<&Song> = listed.iter().filter(|song| offered(song)).collect();
    let mut left = ids::one_of_each(there, |song| &song.id);
    let mut drawn = Vec::with_capacity(SEEDS);
    while drawn.len() < SEEDS && !left.is_empty() {
        let at = draw(left.len()).min(left.len() - 1);
        drawn.push(left.swap_remove(at).id.as_str());
    }
    drawn
}

/// The genre most of the playlist is of; of two alike the first by name.
pub fn genre(listed: &[Song]) -> Option<&str> {
    let mut genres: HashMap<&str, usize> = HashMap::new();
    for song in listed.iter().filter(|song| !song.genre.is_empty()) {
        *genres.entry(&song.genre).or_default() += 1;
    }
    genres.into_iter().max_by_key(|&(name, songs)| (songs, Reverse(name))).map(|(name, _)| name)
}

/// A song that can be offered at all: one the library has, and with something to hear.
fn offered(song: &Song) -> bool {
    ids::ok(&song.id) && ids::may_like_or_add(&song.id, song.size) && !song.title.trim().eq_ignore_ascii_case("[silence]")
}

/// A title and its artist, as they are compared.
fn name(song: &Song) -> (String, String) {
    (plain(&song.title), plain(&song.artist))
}

/// Who a song is counted by: the artist its name leads to (the performer, on a compilation),
/// else the name.
fn artist(song: &Song) -> String {
    let link = song.artist_link();
    if link.is_empty() { format!("name:{}", plain(&song.artist)) } else { format!("id:{link}") }
}

/// Songs, as "is it one of them?" is asked: the recording, on whichever album, or another
/// recording of the same title by the same artist.
#[derive(Debug, Default)]
struct Songs {
    recordings: HashSet<String>,
    names: HashSet<(String, String)>,
}

impl Songs {
    fn of(songs: &[Song]) -> Self {
        let mut all = Self::default();
        songs.iter().for_each(|song| all.add(song));
        all
    }

    fn add(&mut self, song: &Song) {
        self.recordings.insert(ids::recording(&song.id).into_owned());
        self.names.insert(name(song));
    }

    fn has_id(&self, id: &str) -> bool {
        self.recordings.contains(&*ids::recording(id))
    }

    fn has(&self, song: &Song) -> bool {
        self.has_id(&song.id) || self.names.contains(&name(song))
    }
}

/// Up to [`SHOWN`] and [`SPARE`] songs for a playlist of `listed`, the best first.
///
/// `alike` has a list for each song asked about, the most like it first: one from each in turn.
/// Then `of_genre`. Never a song that is in the playlist, nor one of `taken` (rows that stay),
/// nor any twice, nor more than two by one artist.
pub fn pick(listed: &[Song], taken: &[Song], alike: &[Vec<Song>], of_genre: &[Song]) -> Vec<String> {
    let mut known = Songs::of(listed);
    let mut by: HashMap<String, usize> = HashMap::new();
    for song in taken {
        known.add(song);
        *by.entry(artist(song)).or_default() += 1;
    }
    let mut picks = Vec::new();
    let longest = alike.iter().map(Vec::len).max().unwrap_or(0);
    let in_turn = (0..longest).flat_map(|place| alike.iter().filter_map(move |list| list.get(place)));
    for song in in_turn.chain(of_genre) {
        if picks.len() == SHOWN + SPARE {
            break;
        }
        if !offered(song) || known.has(song) {
            continue;
        }
        let of_theirs = by.entry(artist(song)).or_default();
        if *of_theirs < BY_ONE {
            *of_theirs += 1;
            known.add(song);
            picks.push(song.id.clone());
        }
    }
    picks
}

/// A set that goes on, looked over against the playlist as it is now and against the library:
///
/// 1. [`Look::new`] takes out what is in the playlist and fills those places from the spare ones.
/// 2. As long as there is something [`Look::to_check`], the library is asked for each, and what it
///    said given to [`Look::checked`]. One that is gone is replaced, and its replacement checked.
/// 3. [`Look::short`]: a place could not be filled. More are picked, if they can be had, for
///    [`Look::add`]; then 2 again.
/// 4. [`Look::done`].
#[derive(Debug)]
pub struct Look {
    places: Vec<Option<String>>,
    spare: VecDeque<String>,
    listed: Songs,
    /// Those that were asked for, whatever was said.
    asked: HashSet<String>,
    there: Vec<(String, Song)>,
    basis: Vec<u64>,
    made_ms: u64,
}

impl Look {
    pub fn new(set: Set, listed: &[Song]) -> Self {
        let listed = Songs::of(listed);
        let places = set.songs.into_iter().map(|id| (!listed.has_id(&id)).then_some(id)).collect();
        let mut look = Self {
            places, spare: set.spare.into(), listed, asked: HashSet::new(), there: Vec::new(), basis: set.basis, made_ms: set.made_ms,
        };
        look.fill();
        look
    }

    fn fill(&mut self) {
        for at in 0..self.places.len() {
            while self.places[at].is_none() {
                let Some(next) = self.spare.pop_front() else { return };
                let shown = self.places.iter().flatten().any(|id| ids::same(id, &next));
                if !shown && !self.listed.has_id(&next) {
                    self.places[at] = Some(next);
                }
            }
        }
    }

    /// Of the songs to be shown, those the library has not been asked for in this look.
    pub fn to_check(&self) -> Vec<String> {
        self.places.iter().flatten().filter(|id| !self.asked.contains(*id)).cloned().collect()
    }

    /// What was said of one of [`Look::to_check`]. One nothing was said of stays: that the music
    /// server does not answer does not take a song away.
    pub fn checked(&mut self, id: &str, said: Heard<Song>) {
        self.asked.insert(id.to_owned());
        let goes = match said {
            Heard::Gone => true,
            // (By its name: another recording of it may have been put in the playlist.)
            Heard::There(song) if self.listed.has(&song) => true,
            Heard::There(song) => {
                self.there.push((id.to_owned(), song));
                false
            }
            Heard::Refused | Heard::Later => false,
        };
        if goes {
            self.places.iter_mut().filter(|place| place.as_deref() == Some(id)).for_each(|place| *place = None);
            self.fill();
        }
    }

    /// A row went, and nothing is left to take its place. (A set that was short from the start
    /// is not: it is asked about once a week, not at every opening.)
    pub fn short(&self) -> bool {
        self.places.iter().any(Option::is_none)
    }

    /// The rows that stay, for [`pick`].
    pub fn staying(&self) -> Vec<Song> {
        self.there.iter().filter(|(id, _)| self.places.iter().flatten().any(|shown| shown == id)).map(|(_, song)| song.clone()).collect()
    }

    pub fn add(&mut self, picks: Vec<String>) {
        self.spare.extend(picks);
        self.fill();
    }

    /// The set as it goes on. It is as old as it was, and still of the playlist it was made for.
    /// It has never more spare ones than a new one ([`SPARE`]).
    pub fn done(mut self) -> Set {
        self.spare.truncate(SPARE);
        Set { songs: self.places.into_iter().flatten().collect(), spare: self.spare.into(), basis: self.basis, made_ms: self.made_ms }
    }
}
