//! The same file under a new id. The music server names a song by its tags until it has matched it
//! to MusicBrainz. Of a recording that is on several albums, the lowest-numbered one whose file is
//! there has the plain `song:` id and the others one with their album's number: when that album
//! goes, or its disk is away for a day, **the plain id passes to another album's file**, and stays
//! there; so does an id with the number of an album that has gone. A download
//! is kept by the id: with this it is given the one that its file has now, and is not fetched again.
//!
//! So that an id is still in the library says nothing by itself: the question is always whether it
//! is there **for this file**.
//!
//! **Never across different files** (the contract, 1.2.1). The copies of a recording on two albums
//! are two files. When in doubt nothing is given, and the song is fetched again: that is always
//! right, and a wrong song under a name would stay.
use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::holdings::plain;
use crate::ids;
use crate::model::Song;

/// As many bytes, and of one kind. `size` and `suffix` are the server's, also of a download that
/// was converted. With no size nobody can tell.
fn as_large(a: &Song, b: &Song) -> bool {
    a.size > 0 && a.size == b.size && !a.suffix.is_empty() && a.suffix.eq_ignore_ascii_case(&b.suffix)
}

/// Whether both are the same file at the music server, whatever their ids: as large, and either the
/// same recording or alike in name, place and length. (As large says little of two MP3s of one
/// rate: that grows by a thousand bytes at a time.)
///
/// If the file was written again (new tags), it mostly has another size. Then this says no.
fn same_file(a: &Song, b: &Song) -> bool {
    let alike = |of: fn(&Song) -> &str| { let name = plain(of(a)); !name.is_empty() && name == plain(of(b)) };
    let place = |song: &Song| (song.disc_number.max(1), song.track);
    let named_alike = || {
        a.track > 0 && place(a) == place(b) && a.duration > 0 && a.duration == b.duration
            && alike(|song| &song.title) && (alike(|song| &song.artist) || alike(|song| &song.album))
    };
    as_large(a, b) && (ids::same(&a.id, &b.id) || named_alike())
}

/// Whether the library still has this download's file under its id. What is not known does not speak
/// against it.
fn in_place(had: &Song, now: Option<&Song>) -> bool {
    let differ = |now: &Song| {
        had.size > 0 && now.size > 0 && had.size != now.size
            || !had.suffix.is_empty() && !now.suffix.is_empty() && !had.suffix.eq_ignore_ascii_case(&now.suffix)
    };
    now.is_some_and(|now| !differ(now))
}

/// A download that gets another id.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Renamed<'a> {
    pub old: &'a str,
    pub new: &'a str,
    /// The song as the library has it now, to be kept in the place of the one that was saved. None:
    /// the library has this file no more, and the id it had is another download's now. It only gives
    /// that up: its song stays as it was saved, but for the id. [`Renamed::to_save`] sees to it.
    pub song: Option<&'a Song>,
}

impl Renamed<'_> {
    /// The song to save with this download from now on. `had`: the one saved with it so far. The
    /// file, its date and its quality stay.
    pub fn to_save(&self, had: &Song) -> Song {
        Song { id: self.new.to_owned(), ..self.song.unwrap_or(had).clone() }
    }
}

/// The new ids of an answer of [`renamed`], for all that is kept by an id beside the downloads
/// themselves. An app whose lists are in another file than its downloads writes it with these, to
/// carry it out on the lists after a kill between the two: **once**, as doing it twice undoes an
/// exchange.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct NewIds(BTreeMap<String, String>);

impl NewIds {
    pub fn of(all: &[Renamed<'_>]) -> Self {
        Self(all.iter().map(|one| (one.old.to_owned(), one.new.to_owned())).collect())
    }

    /// The id that what was kept under this one has now.
    pub fn now<'a>(&'a self, id: &'a str) -> &'a str {
        self.0.get(id).map_or(id, String::as_str)
    }

    /// A downloaded list as it is after it, in its own order. (Never id after id by hand: an id may be
    /// given up by one download and got by another.) An id is in it once.
    pub fn list(&self, songs: &[String]) -> Vec<String> {
        let mut seen = HashSet::new();
        songs.iter().map(|id| self.now(id)).filter(|id| seen.insert(*id)).map(str::to_owned).collect()
    }

    /// Whether a fetch that waits or is under way for this id must have ended before it is carried
    /// out. One for a new id would put its file in the place of the download that gets it; one for an
    /// old id (a fresh copy) would come to the wrong download, or to none.
    pub fn stops(&self, fetched: &str) -> bool {
        self.0.iter().any(|(old, new)| old == fetched || new == fetched)
    }
}

/// The name for the file of a new download. `stem`: made of its id by the app; `ending`: without the
/// dot. `taken`: whether **another** download names that file, or it may not be replaced: after
/// [`renamed`] a file can have the name that another id would give it, and belongs to the download
/// that names it. It goes by the app's list and by what is being fetched now, and never says yes
/// because of an error, as with a folder that cannot be read.
///
/// None: a hundred names are taken, which no list comes to. Then this fetch has failed, as over a
/// file that cannot be written: no file is ever replaced for it.
pub fn file_name(stem: &str, ending: &str, taken: impl Fn(&str) -> bool) -> Option<String> {
    let numbered = (2..=100).map(|number| format!("{stem}.{number}.{ending}"));
    std::iter::once(format!("{stem}.{ending}")).chain(numbered).find(|name| !taken(name))
}

/// The downloads that get another id: asked each time the app has a new, whole and settled copy of
/// the library, before anything more is fetched. `downloads`: all of them, each as it was saved;
/// `library`: all of its songs.
///
/// **Do all of it in one step** (the contract, 1.2.1), as one download may get the id that another has
/// until then: take all the old ones out, put all in with [`Renamed::to_save`], and [`NewIds`] for
/// the rest. No two ever have the same id afterwards. Where more than one file could be meant, on either side, none
/// is given: those downloads stay as they are, and so does one whose file was only written again.
pub fn renamed<'a>(downloads: impl IntoIterator<Item = &'a Song>, library: impl IntoIterator<Item = &'a Song>) -> Vec<Renamed<'a>> {
    let mut by_id: HashMap<&'a str, &'a Song> = HashMap::new();
    for song in library {
        by_id.entry(&song.id).or_insert(song);
    }
    let now = |had: &Song| by_id.get(had.id.as_str()).copied();
    let (settled, astray): (Vec<&'a Song>, Vec<&'a Song>) = downloads.into_iter().partition(|had| in_place(had, now(had)));
    let settled: HashSet<&str> = settled.into_iter().map(|had| had.id.as_str()).collect();
    let sizes: HashSet<u64> = astray.iter().map(|had| had.size).collect();
    let mut free: HashMap<u64, Vec<&'a Song>> = HashMap::new();
    for song in by_id.values().filter(|song| sizes.contains(&song.size) && !settled.contains(song.id.as_str())) {
        free.entry(song.size).or_default().push(*song);
    }

    // By the new id: the download whose file it is, or None where that can't be told.
    let mut taken: HashMap<&'a str, Option<(&'a str, &'a Song)>> = HashMap::new();
    for had in &astray {
        let alike: Vec<&'a Song> = free.get(&had.size).into_iter().flatten().copied().filter(|song| same_file(had, song)).collect();
        for song in &alike {
            taken.entry(&song.id).and_modify(|other| *other = None).or_insert((alike.len() == 1).then_some((had.id.as_str(), *song)));
        }
    }
    let taken: HashMap<&'a str, (&'a str, &'a Song)> = taken.into_iter().filter_map(|(new, by)| Some((new, by?))).collect();
    let moved: HashSet<&str> = taken.values().map(|(old, _)| *old).collect();

    let mut all: Vec<Renamed<'a>> = taken.iter().map(|(new, (old, song))| Renamed { old: *old, new: *new, song: Some(*song) }).collect();
    // One that loses its id and has no other gets the one given up for it: so there are as many ids
    // as before, and one each.
    for had in astray.iter().filter(|had| !moved.contains(had.id.as_str()) && taken.contains_key(had.id.as_str())) {
        let mut left = had.id.as_str();
        while let Some((old, _)) = taken.get(left) {
            left = *old;
        }
        all.push(Renamed { old: &had.id, new: left, song: None });
    }
    all.sort_unstable_by_key(|one| one.old);
    all
}

/// A list says this song is wanted, and it is not downloaded: whether to wait with it until the app
/// has a new copy of the library, as it is the file of a download that is about to get this id.
/// `library`: the song that the app's copy has under an id. `copy_is_newer`: that copy was read after
/// the list; then there is nothing to wait for.
pub fn may_be_here<'a, 'b>(
    song: &Song, downloads: impl IntoIterator<Item = &'a Song>, library: impl Fn(&str) -> Option<&'b Song>, copy_is_newer: bool,
) -> bool {
    let known = || library(&song.id).is_some_and(|known| as_large(known, song));
    !copy_is_newer && !known() && downloads.into_iter().any(|had| same_file(had, song))
}

/// Whether a new copy may be fetched for a download whose file **still plays**: to have it in
/// another quality, or as it was written again. `had`: the song as it was saved; `now`: what the
/// library has under its id. Only for the same file or for one on the same album: an id that has
/// passed to another album, or whose album has gone, still gives a file, and it would be that other
/// album's. (A download whose own file is lost or damaged is fetched again without asking.)
pub fn may_fetch_afresh(had: &Song, now: Option<&Song>) -> bool {
    let same_album = |now: &Song| !had.album_id.is_empty() && had.album_id == now.album_id;
    now.is_some_and(|now| as_large(had, now) || same_album(now))
}

/// The id an album downloaded whole has now, if the library no longer has its own. `songs`: all that
/// the album had, each as it was saved, with what the library has under the id it has after
/// [`renamed`]. Only a song that is still the same file says anything: more than half of them must be,
/// and all of those on one album. None: the album is gone, or was divided, and the list stays as it
/// is. (One song of it that is on a compilation as well never makes it that.)
pub fn album_now<'a>(songs: impl IntoIterator<Item = (&'a Song, Option<&'a Song>)>) -> Option<&'a str> {
    let (mut all, mut albums) = (0, Vec::new());
    for (had, now) in songs {
        all += 1;
        albums.extend(now.filter(|now| same_file(had, now)).map(|now| now.album_id.as_str()));
    }
    let album = *albums.first().filter(|album| !album.is_empty())?;
    (albums.len() * 2 > all && albums.iter().all(|other| *other == album)).then_some(album)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::samples::{SONG, SONG_BY_NAME, SONG_COPY};

    fn song(id: &str, size: u64, title: &str, track: u32) -> Song {
        Song {
            id: id.into(), size, title: title.into(), track, disc_number: 1, duration: 200, suffix: "flac".into(),
            artist: "The Salt Road".into(), album: "Lanterns".into(), album_id: "album:a".into(), ..Song::default()
        }
    }

    /// (The old id, the new one, whether it has a song of the library.) What must hold of any answer
    /// is looked at here.
    fn pairs(downloads: &[Song], library: &[Song]) -> Vec<(String, String, bool)> {
        let all = renamed(downloads, library);
        let after = |had: &Song| all.iter().find(|one| one.old == had.id).map_or(had.id.clone(), |one| one.new.to_owned());
        let ids: HashSet<String> = downloads.iter().map(after).collect();
        assert_eq!(ids.len(), downloads.len(), "one id each");
        assert!(all.iter().all(|one| one.old != one.new && one.song.is_none_or(|song| song.id == one.new)));
        all.iter().map(|one| (one.old.to_owned(), one.new.to_owned(), one.song.is_some())).collect()
    }

    fn to(old: &str, new: &str) -> (String, String, bool) {
        (old.into(), new.into(), true)
    }

    /// What the downloads are after it, each told by its size.
    fn after(downloads: &[Song], library: &[Song]) -> Vec<Song> {
        let all = renamed(downloads, library);
        downloads.iter().map(|had| all.iter().find(|one| one.old == had.id).map_or(had.clone(), |one| one.to_save(had))).collect()
    }

    fn ids_and_sizes(songs: &[Song]) -> Vec<(&str, u64)> {
        songs.iter().map(|song| (song.id.as_str(), song.size)).collect()
    }

    #[test]
    fn a_download_gets_the_new_id_of_its_file() {
        // Matched to MusicBrainz; and the other album it was on is gone, whatever it is called now.
        let had = [song(SONG_BY_NAME, 900, "Low tide", 4), song("album-song:4:name:b", 700, "Tram", 2), song("song:name:still", 600, "Still", 3)];
        let library = [song(SONG, 900, "Low  Tide", 4), song("song:name:b", 700, "Halfway Tram", 9), song("song:name:still", 600, "Still", 3), song("song:name:c", 500, "Isobar", 1)];
        assert_eq!(pairs(&had, &library), [to("album-song:4:name:b", "song:name:b"), to(SONG_BY_NAME, SONG)]);
        // The server gives no disc for some, and a kind in capitals. A row that comes twice is one.
        let new = Song { disc_number: 0, suffix: "FLAC".into(), ..song(SONG, 900, "Low tide", 4) };
        assert_eq!(pairs(&had[..1], &[new.clone(), new]), [to(SONG_BY_NAME, SONG)]);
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
            ("of another length", Song { duration: 201, ..new.clone() }),
            ("somebody else's, on another album", Song { artist: "Saffron Pylon".into(), album: "Marsh Bell".into(), ..new.clone() }),
        ] {
            assert!(pairs(std::slice::from_ref(&old), &[new]).is_empty(), "{what}");
        }
        // The album was named anew, or the artist.
        for new in [Song { album: "Lanterns (2024)".into(), ..new.clone() }, Song { artist: "Salt Road".into(), ..new.clone() }] {
            assert_eq!(pairs(std::slice::from_ref(&old), &[new]), [to(SONG_BY_NAME, SONG)]);
        }
        // What is not known, or says nothing, is not alike.
        let blank: [(&str, fn(&mut Song)); 5] = [
            ("no size", |song| song.size = 0), ("no kind", |song| song.suffix.clear()), ("no title", |song| song.title.clear()),
            ("no track", |song| song.track = 0), ("no length", |song| song.duration = 0),
        ];
        for (what, blank) in blank {
            let (mut old, mut new) = (old.clone(), new.clone());
            blank(&mut old);
            blank(&mut new);
            assert!(pairs(&[old], &[new]).is_empty(), "{what}");
        }
        let titled = |song: &Song, title: &str| Song { title: title.into(), ..song.clone() };
        assert!(pairs(&[titled(&old, " ")], &[titled(&new, "  ")]).is_empty());
        assert!(pairs(&[titled(&old, "???")], &[titled(&new, "!!!")]).is_empty());
    }

    #[test]
    fn where_two_could_be_meant_none_is() {
        let of = |id: &str| song(id, 900, "Low tide", 4);
        assert!(pairs(&[of("a")], &[of("x"), of("y")]).is_empty());
        assert!(pairs(&[of("a"), of("b")], &[of("x")]).is_empty());
        assert!(pairs(&[of("a"), of("b"), of("c")], &[of("x")]).is_empty());
        // One that is sure by itself is not, where another might be it as well; in either order.
        let (loose, sure) = (of("song:name:s"), song("album-song:1:name:x", 900, "Tide", 9));
        let library = [of("song:name:x"), of("song:name:y")];
        assert_eq!(pairs(std::slice::from_ref(&sure), &library), [to("album-song:1:name:x", "song:name:x")]);
        assert!(pairs(&[loose.clone(), sure.clone()], &library).is_empty());
        assert!(pairs(&[sure, loose], &library).is_empty());
    }

    /// One recording on two albums. The first album's file has the plain id for as long as it is there.
    fn on_two_albums() -> (Song, Song, Song) {
        let first = song(SONG, 905_851, "Low tide", 4);
        let second = Song { album: "Harbours".into(), album_id: "album:b".into(), ..song(SONG_COPY, 873_495, "Low tide", 9) };
        let second_alone = Song { id: SONG.into(), ..second.clone() };
        (first, second, second_alone)
    }

    #[test]
    fn a_download_goes_with_its_file_as_the_plain_id_passes_there_and_back() {
        let (first, second, second_alone) = on_two_albums();
        let both = [first.clone(), second.clone()];
        let away = after(std::slice::from_ref(&second), std::slice::from_ref(&second_alone));
        assert_eq!(away, [second_alone.clone()]);
        assert_eq!(after(&away, &both), [second.clone()], "the first album is back: its id is not this file's");
        // The first album's own download is no other file's, and waits for its own.
        let had = [first.clone()];
        assert_eq!(after(&had, std::slice::from_ref(&second_alone)), had);
        assert_eq!(after(&had, &both), had);
    }

    #[test]
    fn with_both_downloaded_they_change_ids_and_change_back() {
        let (first, second, second_alone) = on_two_albums();
        let both = [first, second];
        let away = after(&both, std::slice::from_ref(&second_alone));
        assert_eq!(ids_and_sizes(&away), [(SONG_COPY, 905_851), (SONG, 873_495)]);
        assert_eq!(away[0].album, "Lanterns", "it is as it was saved");
        assert!(pairs(&away, std::slice::from_ref(&second_alone)).is_empty(), "asked once more, nothing");
        assert_eq!(after(&away, &both), both);
        // Three albums, the first gone: each file with the id it has now, and the lost one with the
        // one that is over.
        let third = Song { album: "Tidewrack".into(), ..song("album-song:30:recording:0f3b1c2d-4e5f-4a6b-8c7d-9e0f1a2b3c4d", 869_430, "Low tide", 1) };
        let all = [both[0].clone(), both[1].clone(), third.clone()];
        let next = [Song { id: SONG.into(), ..both[1].clone() }, Song { id: SONG_COPY.into(), ..third.clone() }];
        assert_eq!(pairs(&all, &next), [
            to(SONG_COPY, SONG), to(&third.id, SONG_COPY), (SONG.into(), third.id.clone(), false),
        ]);
        // Two that only change places.
        let crossed = [Song { id: SONG_COPY.into(), ..both[0].clone() }, Song { id: SONG.into(), ..both[1].clone() }];
        assert_eq!(after(&both, &crossed), crossed);
    }

    #[test]
    fn what_is_kept_by_id_follows_an_exchange_at_once() {
        let (first, second, second_alone) = on_two_albums();
        let untagged = song(SONG_BY_NAME, 700, "Isobar", 2);
        let library = [second_alone.clone(), song("song:recording:isobar", 700, "Isobar", 2)];
        let had = [first.clone(), second, untagged];
        let all = renamed(&had, &library);
        let ids = NewIds::of(&all);
        let list = |songs: &[&str]| ids.list(&songs.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>());
        // The first album's list too, though its file has left the library.
        assert_eq!(list(&["x", SONG, SONG_BY_NAME]), ["x", SONG_COPY, "song:recording:isobar"]);
        assert_eq!(list(&[SONG_COPY, "y"]), [SONG, "y"]);
        assert_eq!(list(&[SONG, "z", SONG_COPY]), [SONG_COPY, "z", SONG]);
        assert_eq!(list(&[SONG_BY_NAME, "song:recording:isobar", "x"]), ["song:recording:isobar", "x"], "once");
        // What is saved: of the one that is lost to the library, as it was but for its id.
        let lost = all.iter().find(|one| one.song.is_none()).unwrap();
        assert_eq!(lost.to_save(&first), Song { id: SONG_COPY.into(), ..first.clone() });
        let found = all.iter().find(|one| one.new == SONG).unwrap();
        assert_eq!(found.to_save(&had[1]), second_alone);
        // Fetches: for an id that is given, and a fresh copy of one that is given up.
        let stopped: Vec<&str> = [SONG, SONG_COPY, SONG_BY_NAME, "song:recording:isobar", "x"].into_iter().filter(|id| ids.stops(id)).collect();
        assert_eq!(stopped, [SONG, SONG_COPY, SONG_BY_NAME, "song:recording:isobar"]);
        // Written down and read again after a kill.
        let read: NewIds = serde_json::from_str(&serde_json::to_string(&ids).unwrap()).unwrap();
        assert_eq!(read, ids);
        assert_eq!(NewIds::default().list(&["x".into()]), ["x"]);
    }

    #[test]
    fn a_new_file_never_has_the_name_of_another_downloads() {
        let named = |names: &'static [&'static str]| file_name("5f", "flac", |name| names.contains(&name));
        assert_eq!(named(&[]).as_deref(), Some("5f.flac"));
        assert_eq!(named(&["5f.mp3", "6a.flac"]).as_deref(), Some("5f.flac"));
        assert_eq!(named(&["5f.flac"]).as_deref(), Some("5f.2.flac"));
        assert_eq!(named(&["5f.2.flac", "5f.flac"]).as_deref(), Some("5f.3.flac"));
    }

    #[test]
    fn a_download_that_plays_is_never_replaced_by_another_albums_file() {
        let had = song(SONG, 900, "Low tide", 4);
        let on = |album: &str, size| Song { album_id: album.into(), ..song(SONG, size, "Low tide", 4) };
        for (what, now, may) in [
            ("as it was", Some(on("album:a", 900)), true),
            ("written again", Some(on("album:a", 912)), true),
            ("the same file, its album has another id now", Some(on("album:b", 900)), true),
            ("its id has passed to another album", Some(on("album:b", 880)), false),
            ("the library has the id no more", None, false),
        ] {
            assert_eq!(may_fetch_afresh(&had, now.as_ref()), may, "{what}");
        }
        // No album known on either side: that is not the same one.
        assert!(!may_fetch_afresh(&Song { album_id: String::new(), ..had }, Some(&on("", 880))));
    }

    #[test]
    fn looking_for_a_free_name_ends_and_gives_none_that_is_taken() {
        let asked = std::cell::Cell::new(0);
        let always = |_: &str| {
            asked.set(asked.get() + 1);
            assert!(asked.get() <= 100, "it goes on asking");
            true
        };
        assert_eq!(file_name("5f", "flac", always), None);
        assert_eq!(asked.get(), 100);
    }

    #[test]
    fn a_file_written_again_under_its_own_id_stays_as_it_is() {
        let had = [song(SONG, 900, "Low tide", 4), song("song:name:f", 0, "Isobar", 1), Song { suffix: String::new(), ..song("song:name:k", 700, "Tram", 2) }];
        assert!(pairs(&had, &[song(SONG, 912, "Low tide", 4), song("song:name:f", 500, "Isobar", 1), song("song:name:k", 700, "Tram", 2)]).is_empty());
        assert!(pairs(&had, &[]).is_empty());
    }

    #[test]
    fn a_song_of_a_list_waits_for_the_library_only_if_it_may_be_here() {
        let (old, new) = (song(SONG_BY_NAME, 900, "Low tide", 4), song(SONG, 900, "Low tide", 4));
        assert!(may_be_here(&new, [&old], |_| None, false));
        assert!(!may_be_here(&new, [&old], |_| None, true), "that copy was read since");
        assert!(!may_be_here(&new, [&old], |id| (id == SONG).then_some(&new), false), "the copy has it: what is the same was seen to");
        assert!(!may_be_here(&song("song:name:n", 800, "Isobar", 1), [&old], |_| None, false), "a new song");
        // The copy still has the plain id for the album that is gone.
        let (first, second, second_alone) = on_two_albums();
        assert!(may_be_here(&second_alone, [&second], |id| (id == SONG).then_some(&first), false));
        assert!(!may_be_here(&second_alone, [&first], |id| (id == SONG).then_some(&first), false), "that is another file");
    }

    #[test]
    fn an_album_is_where_most_of_its_files_are_and_all_of_those() {
        let had: Vec<Song> = (1..=10).map(|n| song(&format!("song:name:{n}"), 1_000 + u64::from(n), &format!("Song {n}"), n)).collect();
        // Of the first `n`, the same files on that album.
        let now = |n: usize, album: &str| -> Vec<Song> { had.iter().take(n).map(|song| Song { album_id: album.into(), ..song.clone() }).collect() };
        let of = |now: &[Song]| album_now(had.iter().enumerate().map(|(at, had)| (had, now.get(at)))).map(str::to_owned);
        assert_eq!(of(&now(10, "album:b")).as_deref(), Some("album:b"));
        assert_eq!(of(&now(6, "album:b")).as_deref(), Some("album:b"));
        assert_eq!((of(&now(5, "album:b")), of(&[])), (None, None));
        assert_eq!(of(&now(10, "")), None);
        // Nine are gone. The tenth is on a compilation, and has its id from there: another file, or even the same.
        let compilation = Song { size: 7, ..now(1, "album:compilation").remove(0) };
        assert_eq!((of(&[compilation]), of(&now(1, "album:compilation"))), (None, None));
        // All ids are there, for other files.
        assert_eq!(of(&now(10, "album:b").into_iter().map(|song| Song { size: 7, ..song }).collect::<Vec<_>>()), None);
        let mut divided = now(10, "album:b");
        divided[3].album_id = "album:c".into();
        assert_eq!(of(&divided), None);
        assert_eq!(album_now([]), None);
    }
}
