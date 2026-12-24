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

/// What the server says of a playlist's songs, in its list of playlists as in the playlist itself:
/// how many, how long together, and when it was last changed.
#[derive(Clone, Default, PartialEq)]
pub struct Figures {
    songs: u32,
    length: u32,
    changed: String,
}

impl Figures {
    pub fn of(playlist: &Playlist) -> Self {
        Self { songs: playlist.song_count, length: playlist.duration, changed: playlist.changed.clone() }
    }

    /// Whether the songs read with these figures are still the playlist's, now that they are
    /// `now`. All three are needed: another order is only a later change, and a file that is gone
    /// only another number. (From a server that doesn't say when it changed, the other two decide.)
    pub fn still(&self, now: &Self) -> bool {
        self == now
    }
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
    /// As the server last listed it.
    listed: Figures,
    /// The covers to draw from, and the figures that came with the songs they were chosen of.
    pub covers: Vec<String>,
    read: Figures,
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

    fn choose(&mut self, read: Figures, songs: &[crate::subsonic::Song]) {
        let covers = covers(songs.iter().map(|song| song.cover_art.as_str()));
        if covers != self.covers {
            self.covers = covers;
            self.turn += 1;
        }
        self.read = read;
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
            let now = Figures::of(playlist);
            let own = match before.remove(&playlist.id) {
                Some((cover, mut own)) => {
                    // (Listed as before: what was changed here meanwhile stands.)
                    if !own.listed.still(&now) {
                        own.sure = own.read.still(&now);
                        if !own.sure {
                            own.turn += 1;
                            changed = true;
                        }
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

    /// The `songs` of `playlist`: as the server has them now (`fresh`), or as this PC kept them,
    /// which are only sure if the server lists it with the same figures. Returns whether its
    /// picture is to be drawn again.
    pub fn songs(&self, playlist: &Playlist, songs: &[crate::subsonic::Song], fresh: bool) -> bool {
        let mut all = self.all();
        let Some(own) = all.values_mut().find(|own| own.id == playlist.id) else { return false };
        if own.sure && !fresh {
            return false;
        }
        let before = own.turn;
        own.choose(Figures::of(playlist), songs);
        own.sure = fresh || own.read.still(&own.listed);
        own.turn != before
    }

    /// As `songs`, by a thread that read the playlist for the picture as it stood at `turn`: what
    /// came from elsewhere meanwhile is newer. Returns how the playlist stands now.
    pub fn read(&self, cover: &str, turn: u64, playlist: &Playlist) -> Option<Own> {
        let mut all = self.all();
        let own = all.get_mut(cover)?;
        if own.turn == turn && !own.sure {
            own.choose(Figures::of(playlist), &playlist.songs);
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

    fn playlist(id: &str, cover: &str, songs: u32, length: u32, changed: &str) -> Playlist {
        Playlist { id: id.into(), cover_art: cover.into(), song_count: songs, duration: length, changed: changed.into(), ..Default::default() }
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

    /// The figures of the recorded answers (Aurral 3.5.2).
    #[test]
    fn the_songs_are_read_again_when_any_of_the_three_figures_moved() {
        let of = |songs, length, changed: &str| Figures { songs, length, changed: changed.into() };
        let read = of(5, 275, "24.964Z");
        assert!(read.still(&read.clone()));
        assert!(!read.still(&of(5, 275, "24.980Z")), "another order");
        assert!(!read.still(&of(4, 203, "24.964Z")), "a file has gone");
        assert!(!read.still(&of(5, 203, "24.964Z")), "another file of a song");
        assert!(of(5, 275, "").still(&of(5, 275, "")), "not said: number and length decide, and it is not read at every list");
        assert!(!of(5, 275, "").still(&read), "kept before it was noted");
    }

    #[test]
    fn songs_as_kept_are_used_while_they_are_right() {
        let known = Playlists::default();
        let (mine, flow) = (playlist("shared:1", "c1", 2, 90, "a"), playlist("flow:1", "c2", 2, 90, "b"));
        assert_eq!(known.listed(&[mine.clone(), flow.clone(), playlist("shared:2", "", 2, 90, "a")]), (vec!["shared:1".into(), "flow:1".into()], false));
        assert!(known.songs(&mine, &songs(&["a", "b"]), false));
        assert!(known.get("c1").unwrap().sure);
        // Kept before Aurral filled it again, with as many songs.
        assert!(known.songs(&playlist("flow:1", "c2", 2, 90, "a"), &songs(&["a", "b"]), false));
        assert!(!known.get("c2").unwrap().sure);
        assert_eq!(known.get("c2").unwrap().covers, ["a", "b"], "still good while the server is away");
        // Read, and changed here meanwhile: the change stands.
        let turn = known.turn("c2").unwrap();
        assert!(known.songs(&flow, &songs(&["x"]), true));
        assert_eq!(known.read("c2", turn, &Playlist { songs: songs(&["old"]), ..flow.clone() }).unwrap().covers, ["x"]);
        // A kept copy that comes late changes nothing, and nor does the same again.
        assert!(!known.songs(&flow, &songs(&["a", "b"]), false));
        assert!(!known.songs(&flow, &songs(&["x", "x"]), true));
        assert_eq!(known.get("c2").unwrap().covers, ["x"]);

        // The next list: one has changed elsewhere, and one has been given a picture.
        known.none("c1");
        let rest = Duration::from_secs(60);
        assert!(known.get("c1").unwrap().server_has_none(rest));
        let given = playlist("shared:1", "c3", 2, 90, "a");
        let filled = playlist("flow:1", "c2", 2, 90, "c");
        assert_eq!(known.listed(&[given.clone(), filled.clone()]), (vec![], true));
        assert!(known.get("c1").is_none());
        let own = known.get("c3").unwrap();
        assert!(own.sure && !own.server_has_none(rest));
        assert!(!known.get("c2").unwrap().sure && known.turn("c2").unwrap() > turn);
        // Read again; the next lists say the same, and it is not read at each of them.
        known.songs(&filled, &songs(&["x"]), true);
        for _ in 0..2 {
            assert!(!known.listed(&[given.clone(), filled.clone()]).1);
        }
        assert!(known.get("c2").unwrap().sure);

        // Changed here: it stands while the server lists it as before, and is read once after.
        assert!(known.songs(&playlist("shared:1", "c3", 1, 40, "a"), &songs(&["b"]), true));
        assert!(!known.listed(&[given, filled.clone()]).1);
        assert_eq!(known.get("c3").unwrap().covers, ["b"]);
        let taken = playlist("shared:1", "c3", 1, 40, "d");
        assert!(known.listed(&[taken.clone(), filled.clone()]).1);
        known.read("c3", known.turn("c3").unwrap(), &Playlist { songs: songs(&["b"]), ..taken.clone() });
        assert!(!known.listed(&[taken, filled]).1);
    }
}
