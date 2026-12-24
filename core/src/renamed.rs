//! The same file under a new id. The music server names a song by its tags until it has matched it
//! to MusicBrainz, and by its album's number while another album has the song too; when that
//! changes, the song gets another id and the old one is gone. A download is kept by the id: with
//! this it is given the new one, and is not fetched again.
//!
//! **Never across different files** (the contract, 1.2). The copies of a recording on two albums
//! are two files. And it is asked only once the old id is gone: while the library has both, they
//! are two songs, even if their files are alike.
use std::collections::HashMap;

use crate::holdings::plain;
use crate::ids;
use crate::model::Song;

/// Whether both are the same file at the music server, as far as its answers can tell: as many
/// bytes, of one kind, and either the same recording or of the same name in the same place of an
/// album. `size` and `suffix` are the server's, also of a download that was converted.
///
/// If the file was written again (new tags), it mostly has another size. Then this says no, and
/// the song is fetched.
fn same_file(a: &Song, b: &Song) -> bool {
    let place = |song: &Song| (song.disc_number.max(1), song.track);
    let named_alike = || !a.title.is_empty() && place(a) == place(b) && plain(&a.title) == plain(&b.title);
    a.size > 0 && a.size == b.size && !a.suffix.is_empty() && a.suffix.eq_ignore_ascii_case(&b.suffix) && (ids::same(&a.id, &b.id) || named_alike())
}

/// The downloads that have a new id, as (the old id, the song as the library has it now): asked
/// each time the app has a new and whole copy of the library, before anything more is fetched.
///
/// `gone`: the downloads whose exact id the library no longer has. `here`: the library's songs that
/// are not downloaded; those of other sizes than `gone` has can be left out. Where more than one could
/// be meant, on either side, none is given: that download stays as it is.
pub fn renamed<'a>(gone: impl IntoIterator<Item = &'a Song>, here: impl IntoIterator<Item = &'a Song>) -> Vec<(&'a str, &'a Song)> {
    let mut by_size: HashMap<u64, Vec<&'a Song>> = HashMap::new();
    for song in here {
        by_size.entry(song.size).or_default().push(song);
    }
    // By the new id: the download it is, or None where that can't be told.
    let mut taken: HashMap<&str, Option<(&'a str, &'a Song)>> = HashMap::new();
    for old in gone {
        let alike: Vec<&'a Song> = by_size.get(&old.size).into_iter().flatten().copied().filter(|new| same_file(old, new)).collect();
        for new in &alike {
            taken.entry(&new.id).and_modify(|other| *other = None).or_insert((alike.len() == 1).then_some((&*old.id, *new)));
        }
    }
    let mut found: Vec<_> = taken.into_values().flatten().collect();
    found.sort_unstable_by_key(|(old, _)| *old);
    found
}

/// A list says this song is wanted, and it is not downloaded: whether to wait with it until the app
/// has a new copy of the library, as it looks like a download that is about to get this id. (A list
/// is often newer than the copy.) If it is still so with a copy read since, fetch it.
pub fn may_be_here<'a>(song: &Song, downloads: impl IntoIterator<Item = &'a Song>, in_library: impl Fn(&str) -> bool) -> bool {
    !in_library(&song.id) && downloads.into_iter().any(|had| had.id != song.id && same_file(had, song))
}

/// The id an album downloaded whole has now, if the library no longer has it: that of the album
/// that all of its songs are on. `songs`: each as the library has it, by the ids they have now;
/// None for one it has not, which says nothing. None: it is gone, or was divided.
pub fn album_now<'a>(songs: impl IntoIterator<Item = Option<&'a Song>>) -> Option<&'a str> {
    let mut albums = songs.into_iter().flatten().map(|song| song.album_id.as_str());
    let album = albums.next().filter(|album| !album.is_empty())?;
    albums.all(|other| other == album).then_some(album)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::samples::{SONG, SONG_BY_NAME, SONG_COPY};

    fn song(id: &str, size: u64, title: &str, track: u32) -> Song {
        Song { id: id.into(), size, title: title.into(), track, disc_number: 1, suffix: "flac".into(), album_id: "album:a".into(), ..Song::default() }
    }

    fn pairs<'a>(gone: &'a [Song], here: &'a [Song]) -> Vec<(&'a str, &'a str)> {
        renamed(gone, here).into_iter().map(|(old, new)| (old, new.id.as_str())).collect()
    }

    #[test]
    fn a_download_gets_the_new_id_of_its_file() {
        // Matched to MusicBrainz; and the other album it was on is gone, whatever it is called now.
        let gone = [song(SONG_BY_NAME, 900, "Low tide", 4), song("album-song:4:name:b", 700, "Tram", 2)];
        let here = [song(SONG, 900, "Low  Tide", 4), song("song:name:b", 700, "Halfway Tram", 9), song("song:name:c", 500, "Isobar", 1)];
        assert_eq!(pairs(&gone, &here), [("album-song:4:name:b", "song:name:b"), (SONG_BY_NAME, SONG)]);
        // The server gives no disc for some, and a kind in capitals.
        let new = Song { disc_number: 0, suffix: "FLAC".into(), ..song(SONG, 900, "Low tide", 4) };
        assert_eq!(pairs(&gone, &[new]), [(SONG_BY_NAME, SONG)]);
    }

    #[test]
    fn another_file_is_never_taken_for_it() {
        let old = song(SONG_BY_NAME, 900, "Low tide", 4);
        let new = song(SONG, 900, "Low tide", 4);
        for (what, new) in [
            ("a better copy", Song { size: 901, ..new.clone() }),
            ("another kind", Song { suffix: "mp3".into(), ..new.clone() }),
            ("another song that happens to be as large", Song { title: "High tide".into(), ..new.clone() }),
            ("another track", Song { track: 5, ..new.clone() }),
            ("on another disc", Song { disc_number: 2, ..new.clone() }),
        ] {
            assert!(pairs(std::slice::from_ref(&old), &[new]).is_empty(), "{what}");
        }
        // The same recording from the other album is another file.
        assert!(pairs(&[song(SONG_COPY, 905_851, "Low tide", 4)], &[song(SONG, 873_495, "Low tide", 4)]).is_empty());
        // Nothing is known of it: no size, no kind, no title.
        let unknown = |song: Song| [Song { size: 0, ..song.clone() }, Song { suffix: String::new(), ..song.clone() }, Song { title: String::new(), ..song }];
        for (old, new) in unknown(old).into_iter().zip(unknown(new)) {
            assert!(pairs(&[old], &[new]).is_empty());
        }
    }

    #[test]
    fn where_two_could_be_meant_none_is() {
        let of = |id: &str| song(id, 900, "Low tide", 4);
        assert!(pairs(&[of("a")], &[of("x"), of("y")]).is_empty());
        assert!(pairs(&[of("a"), of("b")], &[of("x")]).is_empty());
        assert!(pairs(&[of("a"), of("b"), of("c")], &[of("x")]).is_empty());
        // One that is sure by itself is not, where another might be it as well; in either order.
        let (loose, sure) = (of("song:name:s"), song("album-song:1:name:x", 900, "Tide", 9));
        let here = [of("song:name:x"), of("song:name:y")];
        assert_eq!(pairs(std::slice::from_ref(&sure), &here), [("album-song:1:name:x", "song:name:x")]);
        assert!(pairs(&[loose.clone(), sure.clone()], &here).is_empty());
        assert!(pairs(&[sure, loose], &here).is_empty());
    }

    #[test]
    fn a_song_of_a_list_waits_for_the_library_only_if_it_may_be_here() {
        let (old, new) = (song(SONG_BY_NAME, 900, "Low tide", 4), song(SONG, 900, "Low tide", 4));
        assert!(may_be_here(&new, [&old], |_| false));
        assert!(!may_be_here(&new, [&old], |id| id == SONG), "the copy has it: what is the same was seen to");
        assert!(!may_be_here(&song("song:name:n", 800, "Isobar", 1), [&old], |_| false), "a new song");
    }

    #[test]
    fn an_album_is_where_all_its_songs_are() {
        let (a, b) = (song("a", 1, "A", 1), song("b", 2, "B", 2));
        let moved = Song { album_id: "album:b".into(), ..b.clone() };
        assert_eq!(album_now([Some(&a), None, Some(&b)]), Some("album:a"));
        assert_eq!(album_now([Some(&a), Some(&moved)]), None, "divided");
        assert_eq!(album_now([None, None]), None);
        assert_eq!(album_now([Some(&Song::default())]), None);
    }
}
