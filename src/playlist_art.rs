//! A playlist's picture where the music server has none: drawn from the covers of its songs, in
//! memory, each time it is needed. What is kept on disk is the songs' covers, as for any other use.
//!
//! The first half is the rule, with nothing of this app in it: the phone is to draw the same.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use image::{DynamicImage, RgbaImage, imageops};

use crate::subsonic::Playlist;

/// A picture has four places.
pub const PLACES: usize = 4;
/// How many of a playlist's covers are tried for them: an album may have no picture.
const TRIED: usize = 8;

/// The covers to try for a playlist's picture, given its songs' in the playlist's order: the
/// first eight different ones. The first four of them that there is a picture of are drawn.
pub fn covers<'a>(songs: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut seen = HashSet::new();
    songs.into_iter().filter(|cover| !cover.is_empty() && seen.insert(*cover)).take(TRIED).map(String::from).collect()
}

/// Which of the `found` pictures goes top left, top right, bottom left and bottom right. (One is
/// drawn whole, not four times.)
pub fn places(found: usize) -> [usize; PLACES] {
    match found {
        0 | 1 => [0; PLACES],
        2 => [0, 1, 1, 0],
        3 => [0, 1, 2, 0],
        _ => [0, 1, 2, 3],
    }
}

/// How many songs the server says a playlist has, and how long they are together.
pub type Listed = (u32, u32);

/// Whether the covers chosen from `known` songs are still the playlist's own, now that the server
/// lists it as `now` and listed it as `before`. If not, its songs are to be read again.
pub fn still_so(before: Listed, now: Listed, known: usize) -> bool {
    before == now || (before.0 != now.0 && now.0 as usize == known)
}

/// `tiles` as one picture, `edge` pixels a side.
pub fn drawn(tiles: &[DynamicImage], edge: u32) -> DynamicImage {
    let half = edge.div_ceil(2);
    let tiles: Vec<RgbaImage> =
        tiles.iter().take(PLACES).map(|tile| tile.resize_to_fill(half, half, imageops::FilterType::Triangle).into_rgba8()).collect();
    let mut whole = RgbaImage::new(half * 2, half * 2);
    for (place, tile) in places(tiles.len()).into_iter().enumerate() {
        let (x, y) = (place as u32 % 2 * half, place as u32 / 2 * half);
        imageops::replace(&mut whole, &tiles[tile], x.into(), y.into());
    }
    whole.into()
}

/// One playlist, as far as its picture goes.
#[derive(Clone, Default)]
pub struct Own {
    pub id: String,
    listed: Listed,
    /// The covers to draw from, and of how many songs they were chosen.
    pub covers: Vec<String>,
    known: Option<usize>,
    /// Those are the playlist's songs now, as far as anybody has said.
    pub sure: bool,
    /// Counts the changes of `covers`: a picture drawn from others is drawn again.
    pub turn: u64,
    /// When the server last said that it has no picture of its own.
    none_at: Option<Instant>,
}

impl Own {
    pub fn server_has_none(&self, rest: Duration) -> bool {
        self.none_at.is_some_and(|at| at.elapsed() < rest)
    }

    fn choose(&mut self, songs: &[crate::subsonic::Song]) {
        let covers = covers(songs.iter().map(|song| song.cover_art.as_str()));
        if covers != self.covers {
            self.covers = covers;
            self.turn += 1;
        }
        self.known = Some(songs.len());
    }
}

/// The playlists listed, by the name their picture goes by. (The threads that draw read it too.)
#[derive(Clone, Default)]
pub struct Playlists(Arc<Mutex<HashMap<String, Own>>>);

impl Playlists {
    fn all(&self) -> MutexGuard<'_, HashMap<String, Own>> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn get(&self, cover: &str) -> Option<Own> {
        self.all().get(cover).cloned()
    }

    pub fn turn(&self, cover: &str) -> Option<u64> {
        self.all().get(cover).map(|own| own.turn)
    }

    pub fn clear(&self) {
        self.all().clear();
    }

    /// The server's list of playlists is in. Returns those not heard of before, and whether the
    /// songs of any of the others are to be read again for its picture.
    pub fn listed(&self, playlists: &[Playlist]) -> (Vec<String>, bool) {
        let mut all = self.all();
        let mut before: HashMap<String, (String, Own)> = all.drain().map(|(cover, own)| (own.id.clone(), (cover, own))).collect();
        let (mut new, mut changed) = (Vec::new(), false);
        for playlist in playlists.iter().filter(|playlist| !playlist.cover_art.is_empty()) {
            let now = (playlist.song_count, playlist.duration);
            let own = match before.remove(&playlist.id) {
                Some((cover, mut own)) => {
                    if !still_so(own.listed, now, own.known.unwrap_or(usize::MAX)) {
                        own.sure = false;
                        own.turn += 1;
                        changed = true;
                    }
                    if cover != playlist.cover_art {
                        own.none_at = None;
                    }
                    Own { listed: now, ..own }
                }
                None => {
                    new.push(playlist.id.clone());
                    Own { id: playlist.id.clone(), listed: now, ..Own::default() }
                }
            };
            all.insert(playlist.cover_art.clone(), own);
        }
        (new, changed)
    }

    /// The songs of the playlist `id`: as the server has them now (`fresh`), or as this PC kept
    /// them. Kept ones are only sure while their number is right, and never for a playlist that
    /// Aurral fills by itself. Returns whether its picture is to be drawn again.
    pub fn songs(&self, id: &str, songs: &[crate::subsonic::Song], fresh: bool) -> bool {
        let mut all = self.all();
        let Some(own) = all.values_mut().find(|own| own.id == id) else { return false };
        if own.sure && !fresh {
            return false;
        }
        let before = own.turn;
        own.choose(songs);
        own.sure = fresh || (own.listed.0 as usize == songs.len() && !nexus_core::playlists::read_only(id));
        own.turn != before
    }

    /// As `songs`, by a thread that read them for the picture as it stood at `turn`: what came
    /// from elsewhere meanwhile is newer. Returns how the playlist stands now.
    pub fn read(&self, cover: &str, turn: u64, songs: &[crate::subsonic::Song]) -> Option<Own> {
        let mut all = self.all();
        let own = all.get_mut(cover)?;
        if own.turn == turn && !own.sure {
            own.choose(songs);
            own.sure = true;
        }
        Some(own.clone())
    }

    /// The server has no picture under the name `cover`.
    pub fn none(&self, cover: &str) {
        if let Some(own) = self.all().get_mut(cover) {
            own.none_at = Some(Instant::now());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subsonic::Song;

    fn songs(covers: &[&str]) -> Vec<Song> {
        covers.iter().map(|cover| Song { cover_art: (*cover).into(), ..Default::default() }).collect()
    }

    fn playlist(id: &str, cover: &str, songs: u32, length: u32) -> Playlist {
        Playlist { id: id.into(), cover_art: cover.into(), song_count: songs, duration: length, ..Default::default() }
    }

    #[test]
    fn the_first_different_covers_in_the_playlists_order() {
        assert_eq!(covers(["b", "", "a", "b", "c", "a"]), ["b", "a", "c"]);
        assert_eq!(covers(["", ""]), [""; 0]);
        let many: Vec<String> = (0..20).map(|n| n.to_string()).collect();
        assert_eq!(covers(many.iter().map(String::as_str)), many[..8]);
    }

    /// As Navidrome placed them: beside each other never the same one.
    #[test]
    fn two_or_three_covers_fill_the_four_places() {
        assert_eq!([places(2), places(3), places(4)], [[0, 1, 1, 0], [0, 1, 2, 0], [0, 1, 2, 3]]);
        let tile = |shade: u8, width| DynamicImage::from(RgbaImage::from_pixel(width, 40, image::Rgba([shade, 0, 0, 255])));
        // (One is not square: its middle.)
        let whole = drawn(&[tile(10, 40), tile(20, 90), tile(30, 40)], 64).into_rgba8();
        assert_eq!(whole.dimensions(), (64, 64));
        assert_eq!([(0, 0), (63, 0), (0, 63), (63, 63), (31, 31), (32, 31)].map(|(x, y)| whole.get_pixel(x, y).0[0]), [10, 20, 30, 10, 10, 20]);
    }

    #[test]
    fn the_songs_are_read_again_when_the_list_of_playlists_says_so() {
        assert!(still_so((10, 1000), (10, 1000), 9), "said before, and read since");
        assert!(still_so((10, 1000), (11, 1100), 11), "the song was added here");
        assert!(!still_so((10, 1000), (11, 1100), 10), "added on another device");
        assert!(!still_so((10, 1000), (10, 1040), 10), "one changed for another");
    }

    #[test]
    fn songs_as_kept_are_used_while_they_are_likely_right() {
        let known = Playlists::default();
        assert_eq!(known.listed(&[playlist("shared:1", "c1", 2, 0), playlist("flow:1", "c2", 2, 0), playlist("shared:2", "", 2, 0)]), (vec!["shared:1".into(), "flow:1".into()], false));
        for id in ["shared:1", "flow:1"] {
            assert!(known.songs(id, &songs(&["a", "b"]), false));
        }
        assert!(known.get("c1").unwrap().sure);
        // Aurral fills this one again by itself, with as many songs.
        assert!(!known.get("c2").unwrap().sure);
        assert_eq!(known.get("c2").unwrap().covers, ["a", "b"], "still good while the server is away");
        // Read, and changed here meanwhile: the change stands.
        let turn = known.turn("c2").unwrap();
        assert!(known.songs("flow:1", &songs(&["x"]), true));
        assert_eq!(known.read("c2", turn, &songs(&["old"])).unwrap().covers, ["x"]);
        // A kept copy that comes late changes nothing, and nor does the same again.
        assert!(!known.songs("flow:1", &songs(&["a", "b"]), false));
        assert!(!known.songs("flow:1", &songs(&["x", "x"]), true));
        assert_eq!(known.get("c2").unwrap().covers, ["x"]);

        // The next list: one has changed elsewhere, and one has been given a picture.
        known.none("c1");
        let rest = Duration::from_secs(60);
        assert!(known.get("c1").unwrap().server_has_none(rest));
        assert_eq!(known.listed(&[playlist("shared:1", "c3", 2, 0), playlist("flow:1", "c2", 5, 0)]), (vec![], true));
        assert!(known.get("c1").is_none());
        let given = known.get("c3").unwrap();
        assert!(given.sure && !given.server_has_none(rest));
        assert!(!known.get("c2").unwrap().sure && known.turn("c2").unwrap() > turn);
        // Fewer songs than are listed, but as the server gives them: not read at every list.
        known.songs("flow:1", &songs(&["x"]), true);
        assert!(!known.listed(&[playlist("shared:1", "c3", 2, 0), playlist("flow:1", "c2", 5, 0)]).1);
    }
}
