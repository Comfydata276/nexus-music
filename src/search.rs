//! Search that forgives typing mistakes.
//!
//! The server only finds exact words, so the app keeps its own list of every song, album and
//! artist and searches that. It's fetched once, kept on disk, and fetched again when the
//! server says the library has changed. Until the first copy has arrived, searches go to
//! the server as before.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};

use crate::pages::CardData;
use crate::subsonic::{ApiResult, Client, Song};
use nexus_core::library::{Look, Missing, Stamp};

/// How many of each kind to ask the server for at a time.
const PAGE: u32 = 500;
/// Bound the up-front allocation based on the server's advisory count.
const TRACK_RESERVE_LIMIT: usize = 64 * 1024 * 1024 / std::mem::size_of::<Song>();
/// No library has this many pages: a server that keeps answering with the same one is left.
const MOST_PAGES: u32 = 2000;

// The Windows app has one instance. Its workers take the same turn for cleanup and writes.
static LIBRARY_WRITE: Mutex<()> = Mutex::new(());

/// The library as fetched from the server.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Library {
    /// What the server said of its library when this was fetched, and when that was.
    pub stamp: Stamp,
    pub fetched: i64,
    pub songs: Vec<Song>,
    pub albums: Vec<CardData>,
    pub artists: Vec<CardData>,
}

impl Library {
    /// Fetches the whole library, which the server stamped `stamp` just before, a page at a
    /// time and to the first empty one (one in the middle can be short). The pages go by position, so a song added
    /// or removed while they arrive shifts the rest along: one can fall between two pages, or
    /// come twice. So the server is asked about its library again at the end. The copy is
    /// used either way, but if the server has more or fewer songs by then, or it's scanning,
    /// the copy gets a stamp no server gives (`Stamp::unsure`) and is fetched again at the next
    /// look. If only the time of its last change moved (a heart does that too), or the server
    /// can't say, the copy keeps the stamp from before: the next looks see the difference. Says
    /// too whether the server did say, and the copy is of one library.
    fn fetch(client: &Client, stamp: Stamp) -> ApiResult<(Library, bool)> {
        let mut library = Library {
            stamp,
            fetched: chrono::Utc::now().timestamp(),
            ..Default::default()
        };
        let (mut artists, mut albums, mut songs) = (true, true, true);
        let mut page = 0;
        while (artists || albums || songs) && page < MOST_PAGES {
            let offset = page * PAGE;
            let found = client.library_page(
                if artists { PAGE } else { 0 },
                if albums { PAGE } else { 0 },
                if songs { PAGE } else { 0 },
                offset,
            )?;
            artists = artists && !found.artists.is_empty();
            albums = albums && !found.albums.is_empty();
            songs = songs && !found.songs.is_empty();
            library.artists.extend(found.artists.iter().map(CardData::artist));
            library.albums.extend(found.albums.iter().map(CardData::album));
            if page == 0 && songs {
                let expected = stamp.count.min(TRACK_RESERVE_LIMIT as u64) as usize;
                let _ = library.songs.try_reserve_exact(expected);
            }
            library.songs.extend(found.songs);
            page += 1;
        }
        // A slow answer doesn't hold up a copy that's ready.
        let whole = client
            .scan_status_within(std::time::Duration::from_secs(5))
            .map(|after| !after.scanning && after.count == stamp.count);
        if let Ok(false) = whole {
            library.stamp = Stamp::unsure();
        }
        library.compact();
        Ok((library, whole.unwrap_or(false)))
    }

    /// The song with this id; or, where a kept id has changed its form since (an album with a
    /// lower number came or went), the same recording. Only if neither is there is it gone.
    pub fn song(&self, id: &str) -> Option<&Song> {
        let songs = &self.songs;
        songs.iter().find(|song| song.id == id).or_else(|| {
            let recording = crate::ids::recording(id);
            crate::ids::one_of_each(songs.iter().filter(|song| crate::ids::recording(&song.id) == recording).collect(), |song| &song.id).pop()
        })
    }

    pub fn load(path: &Path) -> Option<Library> {
        let mut library: Library = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        library.compact();
        Some(library)
    }

    fn compact(&mut self) {
        self.songs.shrink_to_fit();
        self.albums.shrink_to_fit();
        self.artists.shrink_to_fit();
        self.songs.iter_mut().for_each(Song::compact_lists);
    }

    pub fn clear_stale_parts(path: &Path) {
        let Ok(_turn) = LIBRARY_WRITE.lock() else { return };
        Self::clear_parts(path);
    }

    fn clear_parts(path: &Path) {
        if let Some((dir, name)) = path.parent().zip(path.file_name().and_then(|name| name.to_str())) {
            crate::config::clear_leftovers(dir, |file| file == name);
        }
    }

    pub fn save(&self, path: &Path) {
        let Ok(_turn) = LIBRARY_WRITE.lock() else { return };
        Self::clear_parts(path);
        let _ = crate::config::write_in_passing_with(path, |file| {
            let mut buffer = BufWriter::new(file);
            serde_json::to_writer(&mut buffer, self)?;
            buffer.flush()
        });
    }
}

/// What came of a look at the server's library.
pub enum Looked {
    /// The copy in use stays; whether it is as the server has it isn't known.
    Unsure,
    /// The same, as the server is going through its files.
    Scanning,
    /// The copy in use has the same recording count as the server, though `lastModified` moved
    /// within the hour (e.g. a heart): counts as refreshed for Requests arrivals, not as an exact
    /// match for downloads or library spacing.
    SameCount,
    /// The copy in use is as the server has it.
    Same,
    /// A new copy, and whether it is known to be as the server has it.
    New(Library, bool),
    /// The server has another; it is not time yet to read it (`Reads`).
    Later,
}

/// When a copy was last read because the library had changed. The whole of it is some thirty calls
/// for ten thousand songs, and three hundred for a hundred thousand; while music arrives a song at a
/// time, each look finds another library.
#[derive(Clone, Copy, Default)]
pub struct Reads {
    /// The first look since the sign-in is over: what that read is no arrival.
    looked: bool,
    last: Option<u64>,
    /// Somebody pressed what this PC's copy hasn't got, and no look has ended since.
    wanted: bool,
    /// This PC's copy lists a song that the server no longer has, and no look has settled it since.
    pub wrong: bool,
}

impl Reads {
    /// So long after one read begins the next, in ms.
    const APART_MS: u64 = 5 * 60 * 1000;

    /// How much longer a changed library is left at `now`; None: it is read at once.
    pub fn wait(self, now: u64) -> Option<u64> {
        self.last.map(|last| (last + Self::APART_MS).saturating_sub(now)).filter(|left| *left > 0)
    }

    /// A look that began at `began` found out how the library is, and read it if it was `new`.
    pub fn looked(&mut self, began: u64, new: bool) {
        // (That look may have begun before what was pressed came: then the next change is read at once.)
        if new && self.looked { self.last = (!self.wanted).then_some(began); }
        (self.looked, self.wanted, self.wrong) = (true, false, false);
    }

    /// Somebody waits for it: it is read at once.
    pub fn wanted(&mut self) {
        (self.last, self.wanted) = (None, true);
    }
}

/// Looks at the server's library, and fetches a new copy if `current`, the one in use, is out
/// of date, or there is none; `anew`: in any case; `later`: only if there is none; `wrong`: at any
/// change, as it lists a song that is gone. Not while the server is scanning: half a library is no use.
pub fn renew(client: &Client, current: Option<&Library>, anew: bool, later: bool, wrong: bool) -> Looked {
    let Ok((stamp, scanning)) = client.library_stamp() else { return Looked::Unsure };
    let look = match current {
        _ if scanning => Look::Wait,
        Some(library) if !anew => library.stamp.look(stamp, scanning, chrono::Utc::now().timestamp() - library.fetched),
        _ => Look::Fetch,
    };
    match look {
        // (Another id for a song moves the time alone, which else is left for an hour.)
        Look::Same if wrong && later && current.is_some_and(|library| library.stamp != stamp) => Looked::Later,
        Look::Same if wrong && current.is_some_and(|library| library.stamp != stamp) =>
            Library::fetch(client, stamp).map_or(Looked::Unsure, |(library, whole)| Looked::New(library, whole)),
        Look::Fetch if later && !anew && current.is_some() => Looked::Later,
        Look::Fetch => Library::fetch(client, stamp).map_or(Looked::Unsure, |(library, whole)| Looked::New(library, whole)),
        // (A change can wait for its hour, and the copy is in use until then.)
        Look::Same if current.is_some_and(|library| library.stamp == stamp) => Looked::Same,
        Look::Wait => Looked::Scanning,
        Look::Same => Looked::SameCount,
    }
}

/// The words of a song, as positions in the index's word list.
struct SongWords {
    title: Vec<u32>,
    artist: Vec<u32>,
    album: Vec<u32>,
}

/// A library made ready for searching.
pub struct Index {
    pub library: Library,
    /// Every distinct word in the library.
    words: Vec<Vec<char>>,
    songs: Vec<SongWords>,
    /// Each album's name and artist.
    albums: Vec<(Vec<u32>, Vec<u32>)>,
    artists: Vec<Vec<u32>>,
    /// How many recordings the songs are: what the server counts.
    pub recordings: usize,
}

#[derive(Default)]
pub struct Results {
    pub artists: Vec<CardData>,
    pub albums: Vec<CardData>,
    pub songs: Vec<Song>,
    /// An artist matches what was typed at least as well as any song's title does.
    pub artist_first: bool,
}

// How names are folded and how a match is scored are the library's; going through this
// PC's copy of the library with them is below.
pub use nexus_core::search::slips;
use nexus_core::search::{Name, has_and_sign, joining_ands, likeness, rate};
pub use nexus_core::text::fold;

impl Index {
    pub fn new(library: Library) -> Index {
        let mut ids: HashMap<String, u32> = HashMap::new();
        let mut words: Vec<Vec<char>> = Vec::new();
        let mut split = |text: &str| -> Vec<u32> {
            fold(text)
                .split_whitespace()
                .map(|word| {
                    *ids.entry(word.to_string()).or_insert_with(|| {
                        words.push(word.chars().collect());
                        (words.len() - 1) as u32
                    })
                })
                .collect()
        };
        let songs = library
            .songs
            .iter()
            .map(|song| SongWords { title: split(&song.title), artist: split(song.artist_label()), album: split(&song.album) })
            .collect();
        let albums = library.albums.iter().map(|album| (split(&album.title), split(&album.subtitle))).collect();
        let artists = library.artists.iter().map(|artist| split(&artist.title)).collect();
        let recordings = library.songs.iter().map(|song| crate::ids::recording(&song.id)).collect::<HashSet<_>>().len();
        Index { library, words, songs, albums, artists, recordings }
    }

    /// `Library::song`.
    pub fn song(&self, id: &str) -> Option<&Song> {
        self.library.song(id)
    }

    /// Finds what matches `query`, best first. `liked` says whether a song is liked: those
    /// come ahead of others that match as well.
    pub fn search(&self, query: &str, liked: &dyn Fn(&Song) -> bool, artists: usize, albums: usize, songs: usize) -> Results {
        let folded = fold(query);
        let typed: Vec<&str> = folded.split_whitespace().collect();
        let ands = joining_ands(&typed);
        let typed: Vec<Vec<char>> = typed.into_iter().map(|word| word.chars().collect()).collect();
        if typed.is_empty() {
            return Results::default();
        }
        // Compare each typed word with each distinct word once, however many songs use it.
        let scores: Vec<Vec<f32>> =
            typed.iter().map(|typed| self.words.iter().map(|word| likeness(typed, word)).collect()).collect();

        // The names are looked through for a sign only when an "and" could be found in it.
        let joining = ands.contains(&true);
        fn name<'a>(words: &'a [u32], written: &str, joining: bool) -> Name<'a> {
            Name { words, and_sign: joining && has_and_sign(written) }
        }

        fn best<T>(mut found: Vec<(f32, usize)>, keep: usize, pick: impl Fn(usize) -> T) -> Vec<T> {
            // Equal matches stay in the library's own order.
            found.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
            found.into_iter().take(keep).map(|(_, index)| pick(index)).collect()
        }

        let mut top_title = 0.0f32;
        let mut found = Vec::new();
        for (index, words) in self.songs.iter().enumerate() {
            let song = &self.library.songs[index];
            let artist = name(&words.artist, song.artist_label(), joining);
            let album = name(&words.album, &song.album, joining);
            let title = name(&words.title, &song.title, joining);
            let Some(rated) = rate(&scores, &ands, title, &[(artist, 0.9), (album, 0.8)]) else { continue };
            top_title = top_title.max(rated.name);
            let liked = if liked(song) { 0.25 } else { 0.0 };
            found.push((rated.score + liked, index));
        }
        // One of each recording, where the best of its albums' copies matched.
        let every = best(found, usize::MAX, |index| &self.library.songs[index]);
        let song_results = crate::ids::one_of_each(every, |song| &song.id).into_iter().take(songs).cloned().collect();

        let mut top_artist = 0.0f32;
        let mut found = Vec::new();
        for (index, words) in self.artists.iter().enumerate() {
            let artist = name(words, &self.library.artists[index].title, joining);
            let Some(rated) = rate(&scores, &ands, artist, &[]) else { continue };
            top_artist = top_artist.max(rated.score);
            found.push((rated.score, index));
        }
        let artist_results = best(found, artists, |index| self.library.artists[index].clone());

        let mut found = Vec::new();
        for (index, (title, artist)) in self.albums.iter().enumerate() {
            let album = &self.library.albums[index];
            let artist = name(artist, &album.subtitle, joining);
            let Some(rated) = rate(&scores, &ands, name(title, &album.title, joining), &[(artist, 0.85)]) else { continue };
            found.push((rated.score, index));
        }
        let album_results = best(found, albums, |index| self.library.albums[index].clone());

        Results {
            artist_first: top_artist > 0.0 && top_artist >= top_title,
            artists: artist_results,
            albums: album_results,
            songs: song_results,
        }
    }
}

// ---- the copy in use -----------------------------------------------------------------------------

static CURRENT: RwLock<Option<Arc<Index>>> = RwLock::new(None);
/// How many copies there have been: which one [`CURRENT`] is, moved under its lock.
static NUMBER: AtomicU64 = AtomicU64::new(0);
/// Recordings that are liked (`ids::recording`): the library's own word on it goes out of date as hearts are clicked.
static LIKED: RwLock<Option<HashSet<String>>> = RwLock::new(None);

/// The library as the requests pages ask it (see `nexus_core::holdings::Library`), over the
/// index as it is: nothing is copied or rebuilt to answer.
impl nexus_core::holdings::Library for Index {
    fn albums(&self) -> Box<dyn Iterator<Item = nexus_core::holdings::AlbumRef<'_>> + '_> {
        Box::new(self.library.albums.iter().map(|album| nexus_core::holdings::AlbumRef { id: &album.id, title: &album.title, artist: &album.subtitle, cover: &album.cover }))
    }

    fn songs(&self) -> Box<dyn Iterator<Item = nexus_core::holdings::SongRef<'_>> + '_> {
        Box::new(self.library.songs.iter().map(|song| nexus_core::holdings::SongRef { title: &song.title, artist: song.artist_label() }))
    }

    fn artists(&self) -> Box<dyn Iterator<Item = &str> + '_> {
        Box::new(self.library.artists.iter().map(|artist| artist.title.as_str()))
    }

    fn has_songs(&self, ids: &[String]) -> Vec<bool> {
        let has: HashSet<_> = self.library.songs.iter().map(|song| crate::ids::recording(&song.id)).collect();
        ids.iter().map(|id| has.contains(&crate::ids::recording(id))).collect()
    }
}

pub fn current() -> Option<Arc<Index>> {
    CURRENT.read().ok()?.clone()
}

/// The copy in use and its number, which no other copy has.
pub fn numbered() -> Option<(u64, Arc<Index>)> {
    let current = CURRENT.read().ok()?;
    Some((NUMBER.load(Ordering::Relaxed), current.clone()?))
}

/// Why there is no copy, as the last look found it. Of no meaning while there is one.
static MISSING: RwLock<Missing> = RwLock::new(Missing::Coming);

pub fn missing() -> Missing {
    MISSING.read().map(|why| *why).unwrap_or_default()
}

pub fn set_missing(why: Missing) {
    if let Ok(mut missing) = MISSING.write() {
        *missing = why;
    }
}

pub fn set_current(index: Option<Index>) {
    set_current_index(index.map(Arc::new));
}

pub fn set_current_index(index: Option<Arc<Index>>) {
    set_missing(Missing::Coming);
    if let Ok(mut current) = CURRENT.write() {
        if index.is_none() {
            if let Ok(mut liked) = LIKED.write() {
                *liked = None;
            }
        }
        *current = index;
        NUMBER.fetch_add(1, Ordering::Relaxed);
    }
    if crate::nexus::lyrics_enabled() {
        crate::controller::post(|ctl| ctl.discard_stale_lyrics());
    }
    crate::jam::indexed(numbered().map(|(number, _)| number));
}

pub fn set_liked(ids: HashSet<String>) {
    if let Ok(mut liked) = LIKED.write() {
        *liked = Some(ids.into_iter().map(|id| crate::ids::recording(&id).into_owned()).collect());
    }
}

/// Notes a song being liked or unliked here.
pub fn note_liked(id: &str, liked: bool) {
    if let Ok(mut all) = LIKED.write() {
        if let Some(all) = all.as_mut() {
            if liked {
                all.insert(crate::ids::recording(id).into_owned());
            } else {
                all.remove(&*crate::ids::recording(id));
            }
        }
    }
}

pub fn is_liked(song: &Song) -> bool {
    match LIKED.read().ok().as_ref().and_then(|liked| liked.as_ref()) {
        Some(liked) => liked.contains(&*crate::ids::recording(&song.id)),
        None => song.starred.is_some(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The new copy, if the look made one.
    fn renewed(client: &Client, current: Option<&Library>) -> Option<Library> {
        match renew(client, current, false, false, false) { Looked::New(library, _) => Some(library), _ => None }
    }
    use crate::pages::Kind;

    /// A pretend server's library: its songs, when it last changed and whether it's scanning; whether
    /// it fails to say how its library is; and where each page of songs asked for started.
    struct Shelf {
        songs: Vec<String>,
        changed: u64,
        scanning: bool,
        silent: bool,
        pages: Vec<u32>,
    }

    /// A server holding `songs` songs. `meanwhile` is called after each page of songs is sent,
    /// with where that page started, to change the library as a scan would.
    fn library_server(songs: usize, meanwhile: impl Fn(&mut Shelf, u32) + Send + Sync + 'static) -> (Client, Arc<std::sync::Mutex<Shelf>>) {
        use crate::subsonic::fake;
        let songs = (0..songs).map(|n| format!("s{n}")).collect();
        let shelf = Arc::new(std::sync::Mutex::new(Shelf { songs, changed: 1, scanning: false, silent: false, pages: Vec::new() }));
        let served = shelf.clone();
        let address = fake::server(move |target, _, stream| {
            let number = |name: &str| {
                let at = target.find(&format!("&{name}=")).map(|at| at + name.len() + 2);
                at.map_or(0, |at| target[at..].split('&').next().unwrap().parse::<usize>().unwrap())
            };
            let mut shelf = served.lock().unwrap();
            if target.starts_with("/rest/getScanStatus") && shelf.silent {
                let _ = std::io::Write::write_all(stream, b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            } else if target.starts_with("/rest/getScanStatus") {
                fake::ok(stream, &format!(r#""scanStatus":{{"scanning":{},"count":{}}}"#, shelf.scanning, shelf.songs.len()));
            } else if target.starts_with("/rest/getIndexes") {
                assert!(target.contains("ifModifiedSince=253402300799999"), "the artists left out: {target}");
                fake::ok(stream, &format!(r#""indexes":{{"ignoredArticles":"The","lastModified":{}}}"#, shelf.changed));
            } else if target.starts_with("/rest/search3") {
                let (offset, count) = (number("songOffset"), number("songCount"));
                let page: Vec<String> = shelf.songs.iter().skip(offset).take(count).map(|id| format!(r#"{{"id":"{id}","title":"Song {id}"}}"#)).collect();
                fake::ok(stream, &format!(r#""searchResult3":{{"song":[{}]}}"#, page.join(",")));
                if count > 0 {
                    shelf.pages.push(offset as u32);
                    meanwhile(&mut shelf, offset as u32);
                }
            } else {
                fake::ok(stream, "");
            }
        });
        (Client::new(&address, "someone", "secret"), shelf)
    }

    fn ids(library: &Library) -> Vec<String> {
        library.songs.iter().map(|song| song.id.clone()).collect()
    }

    #[test]
    fn a_copy_taken_while_the_library_changed_is_used_and_fetched_again_at_the_next_look() {
        // After the first page, a scan adds a song at the start: everything moves along one, so
        // the last song of the first page comes again on the second and the new one is missed.
        let (client, shelf) = library_server(700, |shelf, offset| {
            if offset == 0 && shelf.changed == 1 {
                shelf.songs.insert(0, "new".into());
                shelf.changed = 2;
            }
        });
        let first = renewed(&client, None).expect("the copy is used");
        assert_eq!(first.songs.len(), 701);
        assert_eq!(first.stamp, Stamp::unsure(), "marked as out of date");
        // The next look fetches it again, and that copy holds.
        let second = renewed(&client, Some(&first)).expect("fetched again");
        assert_eq!(ids(&second), shelf.lock().unwrap().songs);
        assert_eq!(second.stamp, Stamp { count: 701, changed_ms: 2 });
        assert!(renewed(&client, Some(&second)).is_none());
        assert_eq!(shelf.lock().unwrap().pages, [0, 500, 1000, 0, 500, 1000]);
    }

    /// A change is read at once, and the next one five minutes after that; at once if somebody waits.
    #[test]
    fn a_library_that_keeps_changing_is_read_every_five_minutes() {
        let mut reads = Reads::default();
        reads.looked(1_000, true);
        assert_eq!(reads.wait(2_000), None, "the first after a start is no arrival");
        reads.looked(60_000, false);
        reads.looked(120_000, true);
        assert_eq!((reads.wait(120_000), reads.wait(419_000), reads.wait(420_000)), (Some(300_000), Some(1_000), None));
        reads.looked(180_000, false);
        assert_eq!(reads.wait(180_000), Some(240_000), "a look that read nothing changes nothing");
        // Pressed while a look is out: that one's read doesn't count, the one after does.
        reads.wanted();
        assert_eq!(reads.wait(180_000), None);
        reads.looked(175_000, true);
        assert_eq!(reads.wait(181_000), None);
        reads.looked(181_000, true);
        assert_eq!(reads.wait(181_000), Some(300_000));

        let (client, shelf) = library_server(3, |_, _| {});
        let first = renewed(&client, None).expect("read");
        shelf.lock().unwrap().songs.push("new".into());
        let look = |current, anew| renew(&client, current, anew, true, false);
        assert!(matches!(look(Some(&first), false), Looked::Later));
        assert!(matches!(look(Some(&first), true), Looked::New(..)), "a download waits for it");
        assert!(matches!(look(None, false), Looked::New(..)), "there is no copy yet");
    }

    #[test]
    fn a_copy_the_server_cant_say_about_afterwards_is_stamped_as_usual() {
        // Once the songs are sent, the server stops answering how its library is.
        let (client, shelf) = library_server(700, |shelf, offset| shelf.silent = offset == 1000);
        let library = renewed(&client, None).expect("the copy is used");
        assert_eq!(ids(&library), shelf.lock().unwrap().songs);
        assert_eq!(library.stamp, Stamp { count: 700, changed_ms: 1 });
        // It answers again, and the copy isn't fetched again.
        shelf.lock().unwrap().silent = false;
        assert!(renewed(&client, Some(&library)).is_none());
        assert_eq!(shelf.lock().unwrap().pages, [0, 500, 1000]);
    }

    /// A heart pressed while the copy arrives moves the time and nothing else: the copy keeps the
    /// stamp from before, is not fetched again at once, and is once it's an hour old.
    #[test]
    fn a_heart_while_the_copy_arrives_does_not_fetch_it_again_at_once() {
        let (client, _) = library_server(700, |shelf, offset| if offset == 0 { shelf.changed = 9 });
        let mut library = renewed(&client, None).expect("fetched");
        assert_eq!(library.stamp, Stamp { count: 700, changed_ms: 1 });
        assert!(renewed(&client, Some(&library)).is_none());
        library.fetched -= nexus_core::library::SETTLE_S;
        assert_eq!(renewed(&client, Some(&library)).expect("fetched again").stamp, Stamp { count: 700, changed_ms: 9 });
    }

    /// REQ-HEART-WIN: a heart moves `lastModified` with the same recording count within the hour,
    /// producing `Looked::SameCount` (distinct from `Same` and `Unsure`), while `wrong`,
    /// `scanning`, server failures, and the 1-hour settle bound keep their existing outcomes.
    #[test]
    fn a_heart_moving_time_with_same_count_returns_same_count() {
        let (client, shelf) = library_server(5, |_, _| {});
        let mut library = renewed(&client, None).expect("fetched");
        assert!(matches!(renew(&client, Some(&library), false, false, false), Looked::Same));

        // Heart moves lastModified alone within the hour: SameCount (not Unsure, not Same).
        shelf.lock().unwrap().changed = 2;
        assert!(matches!(renew(&client, Some(&library), false, false, false), Looked::SameCount));
        // `wrong` still fetches on time-only change (downloads/lost-song rule unchanged).
        assert!(matches!(renew(&client, Some(&library), false, false, true), Looked::New(..)));

        // Scanning and server failures never count as SameCount.
        shelf.lock().unwrap().scanning = true;
        assert!(matches!(renew(&client, Some(&library), false, false, false), Looked::Scanning));
        shelf.lock().unwrap().scanning = false;
        shelf.lock().unwrap().silent = true;
        assert!(matches!(renew(&client, Some(&library), false, false, false), Looked::Unsure));
        shelf.lock().unwrap().silent = false;

        // Past the 1-hour settle window, a time-only change still fetches anew.
        library.fetched -= nexus_core::library::SETTLE_S;
        assert!(matches!(renew(&client, Some(&library), false, false, false), Looked::New(..)));
    }

    #[test]
    fn a_quiet_library_is_fetched_once() {
        let (client, shelf) = library_server(700, |_, _| {});
        let library = renewed(&client, None).expect("fetched");
        assert_eq!(ids(&library), shelf.lock().unwrap().songs);
        assert_eq!(library.stamp, Stamp { count: 700, changed_ms: 1 });
        assert_eq!(library.songs.capacity(), 700);
        assert!(renewed(&client, Some(&library)).is_none());
        assert_eq!(shelf.lock().unwrap().pages, [0, 500, 1000]);
    }

    #[test]
    fn nothing_is_fetched_during_a_scan() {
        let (client, shelf) = library_server(10, |_, _| {});
        shelf.lock().unwrap().scanning = true;
        let out_of_date = Library { stamp: Stamp::unsure(), ..Default::default() };
        assert!(renewed(&client, None).is_none());
        assert!(renewed(&client, Some(&out_of_date)).is_none());
        assert!(shelf.lock().unwrap().pages.is_empty());
        // Once it's over, the copy comes.
        shelf.lock().unwrap().scanning = false;
        assert_eq!(renewed(&client, Some(&out_of_date)).expect("fetched").songs.len(), 10);
    }

    fn song(id: &str, title: &str, artist: &str, album: &str) -> Song {
        Song { id: id.into(), title: title.into(), artist: artist.into(), album: album.into(), ..Default::default() }
    }

    fn card(kind: Kind, title: &str, subtitle: &str) -> CardData {
        CardData { kind, id: title.into(), title: title.into(), subtitle: subtitle.into(), cover: String::new() }
    }

    fn library() -> Index {
        Index::new(Library {
            songs: vec![
                song("1", "Psycho", "Maisie Peters", "You Signed Up for This"),
                song("2", "Sweet but Psycho", "Ava Max", "Heaven & Hell"),
                song("3", "Psychosocial", "Slipknot", "All Hope Is Gone"),
                song("4", "Psycho", "Taylor Acorn", "Psycho"),
                song("5", "Lost the Breakup", "Maisie Peters", "The Good Witch"),
                song("6", "Déjà Vu", "Beyoncé", "B'Day"),
                song("7", "Don't Stop Me Now", "Queen", "Jazz"),
                song("8", "Masterpiece", "Madonna", "MDNA"),
            ],
            albums: vec![
                card(Kind::Album, "The Good Witch", "Maisie Peters"),
                card(Kind::Album, "Psycho", "Taylor Acorn"),
                card(Kind::Album, "Jazz", "Queen"),
            ],
            artists: vec![
                card(Kind::Artist, "Maisie Peters", ""),
                card(Kind::Artist, "Ava Max", ""),
                card(Kind::Artist, "Beyoncé", ""),
                card(Kind::Artist, "Queen", ""),
            ],
            ..Default::default()
        })
    }

    fn titles(songs: &[Song]) -> Vec<String> {
        songs.iter().map(|song| format!("{} / {}", song.title, song.artist)).collect()
    }

    #[test]
    fn short_words_only_match_words_that_start_the_same_way() {
        let chars = |text: &str| text.chars().collect::<Vec<char>>();
        let like = |typed: &str, word: &str| likeness(&chars(typed), &chars(word));
        // One letter out, and it's the first: a different word altogether.
        assert_eq!(like("home", "someday"), 0.0);
        assert_eq!(like("home", "come"), 0.0);
        assert_eq!(like("lost", "most"), 0.0);
        // A slip later in the word is still a slip.
        assert!(like("masi", "maisie") > 0.0);
        assert!(like("quen", "queen") > 0.0);
        assert!(like("jaz", "jazz") > 0.8);
        // Longer words are forgiven a wrong first letter, as before.
        assert!(like("saisie", "maisie") > 0.0);
        // And through the whole search: "tazz" isn't taken for "Jazz", "masi" still finds Maisie.
        let found = library().search("tazz", &|_| false, 5, 5, 5);
        assert!(found.songs.is_empty() && found.albums.is_empty(), "{:?}", titles(&found.songs));
        let found = library().search("masi", &|_| false, 5, 5, 5);
        assert_eq!(found.artists.first().map(|artist| artist.title.as_str()), Some("Maisie Peters"));
    }

    #[test]
    fn forgives_a_typo_and_puts_the_artist_first() {
        let index = library();
        let none = |_: &Song| false;
        // The misspelling from the bug report.
        let found = index.search("masie", &none, 5, 5, 10);
        assert_eq!(found.artists[0].title, "Maisie Peters");
        assert!(found.artist_first);
        // Her songs come before one whose title merely starts something like it.
        assert_eq!(
            titles(&found.songs),
            ["Psycho / Maisie Peters", "Lost the Breakup / Maisie Peters", "Masterpiece / Madonna"]
        );
        assert_eq!(found.albums[0].title, "The Good Witch");
        // Still being typed, and already wrong.
        assert_eq!(index.search("masi", &none, 5, 5, 10).artists[0].title, "Maisie Peters");
        // Accents and apostrophes needn't be typed.
        assert_eq!(index.search("beyonce", &none, 5, 5, 10).artists[0].title, "Beyoncé");
        assert_eq!(index.search("dont stop", &none, 5, 5, 10).songs[0].title, "Don't Stop Me Now");
        // Short words have to be right: "mas" is the start of "Masterpiece", not a typo for "Max".
        assert_eq!(titles(&index.search("mas", &none, 5, 5, 10).songs), ["Masterpiece / Madonna"]);
        assert!(index.search("zzzz", &none, 5, 5, 10).songs.is_empty());
    }

    /// Aurral lists a recording once for each album it is on.
    #[test]
    fn a_recording_on_two_albums_is_found_once_and_by_either_id() {
        let index = Index::new(Library {
            songs: vec![
                song("album-song:4:recording:low", "Low Tide", "The Salt Road", "Lanterns"),
                song("song:recording:low", "Low Tide", "The Salt Road", "Low Tide"),
                song("song:recording:high", "High Tide", "The Salt Road", "Lanterns"),
            ],
            ..Default::default()
        });
        assert_eq!(index.recordings, 2);
        let found = index.search("tide", &|_: &Song| false, 5, 5, 2).songs;
        let mut shown: Vec<&str> = found.iter().map(|song| song.id.as_str()).collect();
        shown.sort_unstable();
        assert_eq!(shown, ["song:recording:high", "song:recording:low"], "two places, two songs");
        // An id as it was kept; then, as the server writes it now.
        assert_eq!(index.song("album-song:4:recording:low").unwrap().album, "Lanterns");
        assert_eq!(index.song("album-song:9:recording:low").unwrap().album, "Low Tide");
        assert_eq!(index.song("album-song:9:recording:high").unwrap().title, "High Tide");
        assert!(index.song("song:recording:gone").is_none());
    }

    #[test]
    fn ranks_closer_titles_and_liked_songs_first() {
        let index = library();
        let found = index.search("psycho", &|_: &Song| false, 5, 5, 10);
        // A song called exactly that beats ones that merely contain or start with it.
        assert_eq!(
            titles(&found.songs),
            ["Psycho / Maisie Peters", "Psycho / Taylor Acorn", "Psychosocial / Slipknot", "Sweet but Psycho / Ava Max"]
        );
        // No artist is called anything like it, so songs lead.
        assert!(!found.artist_first);
        // Of equal matches, the liked one comes first.
        let found = index.search("psycho", &|song: &Song| song.id == "4", 5, 5, 10);
        assert_eq!(found.songs[0].artist, "Taylor Acorn");
        // Words can come from the title and the artist together.
        let found = index.search("psycho maisie", &|_: &Song| false, 5, 5, 10);
        assert_eq!(titles(&found.songs), ["Psycho / Maisie Peters"]);
    }

    /// Names with "&" in them, and names with a real "and".
    fn joined() -> Library {
        Library {
            songs: vec![
                song("1", "Bookends", "Simon & Garfunkel", "Bookends"),
                song("2", "Scarborough Fair", "Simon & Garfunkel", "Parsley, Sage, Rosemary and Thyme"),
                song("3", "Kiss on My List", "Daryl Hall & John Oates", "Voices"),
                song("4", "And I Love Her", "The Beatles", "A Hard Day's Night"),
                song("5", "Military Fashion Show", "And One", "Bodypop"),
                song("6", "You and Me", "Lifehouse", "Lifehouse"),
                song("7", "You & Me", "The Salt Road", "Lanterns"),
                song("8", "Me Before You", "The Salt Road", "Lanterns"),
                song("9", "One & Only", "Amber Rook", "Small Hours"),
                song("10", "Low Tide", "Harbour and Vale", "Low Tide"),
            ],
            albums: vec![
                card(Kind::Album, "Bookends", "Simon & Garfunkel"),
                card(Kind::Album, "Parsley, Sage, Rosemary and Thyme", "Simon & Garfunkel"),
                card(Kind::Album, "Voices", "Daryl Hall & John Oates"),
                card(Kind::Album, "Bodypop", "And One"),
            ],
            artists: vec![
                card(Kind::Artist, "Amber Rook", ""),
                card(Kind::Artist, "And One", ""),
                card(Kind::Artist, "Daryl Hall & John Oates", ""),
                card(Kind::Artist, "Harbour and Vale", ""),
                card(Kind::Artist, "Simon & Garfunkel", ""),
                card(Kind::Artist, "The Beatles", ""),
            ],
            ..Default::default()
        }
    }

    /// Everything a search finds, in order: the artists' names, the albums' and the songs' ids.
    fn all_of(index: &Index, query: &str) -> [Vec<String>; 3] {
        let found = index.search(query, &|_| false, 50, 50, 50);
        let names = |cards: &[CardData]| cards.iter().map(|card| card.title.clone()).collect::<Vec<_>>();
        [names(&found.artists), names(&found.albums), found.songs.iter().map(|song| song.id.clone()).collect()]
    }

    #[test]
    fn simon_and_garfunkel_finds_the_artist_written_with_the_sign() {
        let index = Index::new(joined());
        let [artists, albums, songs] = all_of(&index, "simon and garfunkel");
        assert_eq!(artists, ["Simon & Garfunkel"]);
        assert_eq!(songs, ["1", "2"], "both songs, not only the one whose album has an \"and\"");
        assert_eq!(albums, ["Parsley, Sage, Rosemary and Thyme", "Bookends"]);
        assert!(index.search("simon and garfunkel", &|_| false, 5, 5, 5).artist_first);
        // Mistyped, and not all typed yet.
        assert_eq!(all_of(&index, "simn and garfunkle")[0], ["Simon & Garfunkel"]);
        assert_eq!(all_of(&index, "simon and")[0], ["Simon & Garfunkel"]);
    }

    #[test]
    fn hall_and_oates_finds_the_artist_with_both_first_names() {
        let index = Index::new(joined());
        let [artists, albums, songs] = all_of(&index, "hall and oates");
        assert_eq!(artists, ["Daryl Hall & John Oates"]);
        assert_eq!(albums, ["Voices"]);
        assert_eq!(songs, ["3"]);
    }

    #[test]
    fn a_title_is_found_by_and_whichever_way_it_is_written() {
        let index = Index::new(joined());
        // Both, and not the song that has the other two words but nothing between them.
        assert_eq!(all_of(&index, "you and me")[2], ["6", "7"]);
    }

    #[test]
    fn a_playlist_with_the_sign_is_found_by_and() {
        let all = [
            card(Kind::Playlist, "Rock & Roll", ""),
            card(Kind::Playlist, "Rock Rolling", ""),
            card(Kind::Playlist, "Rock and Roll Mornings", ""),
        ];
        let named = |query: &str| playlists_named(&all, query).into_iter().map(|list| list.title).collect::<Vec<_>>();
        assert_eq!(named("rock and roll"), ["Rock & Roll", "Rock and Roll Mornings"]);
        assert_eq!(named("and"), ["Rock and Roll Mornings"], "alone, it is only the word");
        assert_eq!(named("rock & roll"), ["Rock & Roll", "Rock Rolling", "Rock and Roll Mornings"]);
    }

    #[test]
    fn and_alone_finds_only_the_word() {
        let index = Index::new(joined());
        for query in ["and", "And", "and and", "and &"] {
            let [artists, albums, songs] = all_of(&index, query);
            assert_eq!(artists, ["And One", "Harbour and Vale"], "{query}");
            assert_eq!(albums, ["Parsley, Sage, Rosemary and Thyme", "Bodypop"], "{query}");
            let mut songs = songs;
            songs.sort_unstable();
            assert_eq!(songs, ["10", "2", "4", "5", "6"], "{query}");
        }
    }

    #[test]
    fn a_name_that_starts_with_and_is_found_by_the_word_alone() {
        let index = Index::new(joined());
        assert_eq!(all_of(&index, "and i love her")[2], ["4"]);
        let [artists, albums, songs] = all_of(&index, "and one");
        assert_eq!(artists, ["And One"]);
        assert_eq!(albums, ["Bodypop"]);
        assert_eq!(songs, ["5"], "not \"One & Only\": an \"and\" typed first joins nothing");
        assert_eq!(all_of(&index, "harbour and vale")[0], ["Harbour and Vale"]);
    }

    #[test]
    fn the_sign_typed_finds_either_spelling() {
        let index = Index::new(joined());
        assert_eq!(all_of(&index, "simon & garfunkel")[0], ["Simon & Garfunkel"]);
        assert_eq!(all_of(&index, "harbour & vale")[0], ["Harbour and Vale"]);
    }

    /// The same names with commas for the signs fold to the same words and have no sign to be
    /// found in: what they are found by is what was found before "and" could be a sign.
    #[test]
    fn whatever_was_found_before_is_found_in_the_same_order() {
        let mut plain = joined();
        let unsigned = |name: &mut String| *name = name.replace('&', ",");
        for song in &mut plain.songs {
            [&mut song.title, &mut song.artist, &mut song.album].into_iter().for_each(unsigned);
        }
        // (The names stay as they were where the answers are compared by them.)
        let named = plain.albums.iter().chain(&plain.artists).map(|card| card.title.clone()).collect::<Vec<_>>();
        for card in plain.albums.iter_mut().chain(&mut plain.artists) {
            [&mut card.title, &mut card.subtitle].into_iter().for_each(unsigned);
        }
        let (now, before) = (Index::new(joined()), Index::new(plain));
        let ids = |found: &[String]| {
            found.iter().map(|one| named.iter().find(|name| name.replace('&', ",") == one.replace('&', ",")).unwrap_or(one).clone()).collect::<Vec<_>>()
        };
        // Without an "and": the same, to the last one.
        for query in ["simon garfunkel", "simon & garfunkel", "masie", "one", "you me", "me", "an", "salt road", "hal oates", "low tide"] {
            assert_eq!(all_of(&now, query), all_of(&before, query).map(|found| ids(&found)), "{query}");
            let first = |index: &Index| index.search(query, &|_| false, 5, 5, 5).artist_first;
            assert_eq!(first(&now), first(&before), "{query}");
        }
        // With one: more may be found, among them the same ones in the same order.
        for query in ["simon and garfunkel", "you and me", "and one", "and i love her", "rosemary and thyme", "and", "andy"] {
            for (now, before) in all_of(&now, query).into_iter().zip(all_of(&before, query)) {
                let before = ids(&before);
                let kept: Vec<String> = now.into_iter().filter(|one| before.contains(one)).collect();
                assert_eq!(kept, before, "{query}");
            }
        }
    }
}

// ---- playlists ------------------------------------------------------------------------------------

/// The playlists, as cards, for a search to look through. Kept up to date by whatever lists
/// them in the sidebar.
static PLAYLISTS: std::sync::RwLock<Vec<CardData>> = std::sync::RwLock::new(Vec::new());

pub fn set_playlists(playlists: Vec<CardData>) {
    if let Ok(mut all) = PLAYLISTS.write() {
        *all = playlists;
    }
}

/// The playlists whose name has every word that was typed, or the start of it; an "and" may be
/// its "&".
pub fn playlists_matching(query: &str) -> Vec<CardData> {
    PLAYLISTS.read().map(|all| playlists_named(&all, query)).unwrap_or_default()
}

fn playlists_named(all: &[CardData], query: &str) -> Vec<CardData> {
    let typed = nexus_core::text::words(query);
    if typed.is_empty() {
        return Vec::new();
    }
    let ands = joining_ands(&typed);
    all.iter()
        .filter(|playlist| {
            let name = nexus_core::text::words(&playlist.title);
            typed.iter().zip(&ands).all(|(word, &and)| {
                name.iter().any(|part| part.starts_with(word.as_str())) || and && has_and_sign(&playlist.title)
            })
        })
        .cloned()
        .collect()
}

/// The window's index answers the library's questions as the plain lists do.
#[cfg(test)]
mod library {
    use super::*;
    use crate::pages::Kind;

    #[test]
    fn a_copy_of_the_library_cut_short_is_none_and_is_fetched_again() {
        let path = std::env::temp_dir().join(format!("nexus-library-{}.json", std::process::id()));
        let library = Library { songs: vec![Song { id: "s1".into(), title: "Yellow".into(), ..Default::default() }], ..Default::default() };
        library.save(&path);
        let whole = std::fs::read(&path).unwrap();
        assert!(Library::load(&path).is_some_and(|read| read.songs.len() == 1));
        let mut damaged = whole.clone();
        damaged.push(b'!');
        std::fs::write(&path, &damaged).unwrap();
        assert!(Library::load(&path).is_none());
        // Renamed into place without being flushed: after a power cut it can hold nothing,
        // or part of the copy. Either is no copy, and a new one is fetched from the server.
        for cut in [&whole[..0], &whole[..whole.len() / 2], &whole[..whole.len() - 1]] {
            std::fs::write(&path, cut).unwrap();
            assert!(Library::load(&path).is_none(), "{}", String::from_utf8_lossy(cut));
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn abandoned_library_parts_are_cleared_at_start_and_before_save() {
        let dir = std::env::temp_dir().join(format!("nexus-library-parts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = crate::config::library_file(&dir);
        let abandoned = dir.join("library.json.123.4.tmp");
        let unrelated = dir.join("playlist.json.123.4.tmp");
        std::fs::write(&unrelated, b"other data").unwrap();
        let library = Library { stamp: Stamp { count: 3, changed_ms: 0 }, ..Default::default() };
        library.save(&path);
        let whole = std::fs::read(&path).unwrap();

        for at_start in [true, false] {
            std::fs::write(&abandoned, b"incomplete").unwrap();
            if at_start {
                Library::clear_stale_parts(&path);
                assert_eq!(std::fs::read(&path).unwrap(), whole);
            } else {
                Library { stamp: Stamp { count: 4, changed_ms: 0 }, ..Default::default() }.save(&path);
                assert_eq!(Library::load(&path).unwrap().stamp.count, 4);
            }
            assert!(!abandoned.exists());
            assert_eq!(std::fs::read(&unrelated).unwrap(), b"other data");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_library_file_is_the_same_however_it_is_written() {
        let path = std::env::temp_dir().join(format!("nexus-library-compat-{}.json", std::process::id()));
        let library = Library {
            stamp: Stamp { count: 1, changed_ms: 1_766_540_000_000 },
            fetched: 42,
            songs: vec![Song {
                id: "s1".into(),
                title: "Une chanson — \"live\"".into(),
                artists: vec![nexus_core::model::Credit { id: "ar1".into(), name: "Beyoncé".into(), ..Default::default() }],
                genres: vec![nexus_core::model::SongGenre { name: "Pop".into() }],
                ..Default::default()
            }],
            albums: vec![CardData { kind: Kind::Album, id: "a1".into(), title: "The album".into(), subtitle: "Beyoncé".into(), cover: "al-a1".into() }],
            artists: vec![CardData { kind: Kind::Artist, id: "ar1".into(), title: "Beyoncé".into(), subtitle: String::new(), cover: String::new() }],
        };
        let old_bytes = serde_json::to_vec(&library).unwrap();
        std::fs::write(&path, &old_bytes).unwrap();
        let loaded = Library::load(&path).unwrap();
        assert_eq!(serde_json::to_vec(&loaded).unwrap(), old_bytes);
        assert_eq!(loaded.songs.capacity(), 1);
        assert_eq!(loaded.albums.capacity(), 1);
        assert_eq!(loaded.artists.capacity(), 1);
        assert_eq!(loaded.songs[0].artists.capacity(), 1);
        assert_eq!(loaded.songs[0].genres.capacity(), 1);

        loaded.save(&path);
        let new_bytes = std::fs::read(&path).unwrap();
        assert_eq!(new_bytes, old_bytes);
        let old_reader: Library = serde_json::from_slice(&new_bytes).unwrap();
        assert_eq!(serde_json::to_vec(&old_reader).unwrap(), old_bytes);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_warm_index_accepts_reordered_fields_and_compacts_decoded_tracks() {
        let path = std::env::temp_dir().join(format!("nexus-library-warm-{}.json", std::process::id()));
        let title = "Álbum with a \"quote\" and a newline\n".repeat(500);
        let track = Song { id: "s1".into(), title: title.clone(), ..Default::default() };
        let song = serde_json::to_string(&track).unwrap();
        fs::write(&path, format!(" {{\"songs\":[{song}],\"fetched\":42,\"stamp\":{{\"count\":1,\"changed_ms\":7}}}} \n")).unwrap();

        let index = Index::new(Library::load(&path).unwrap());
        assert_eq!(index.library.songs[0].title, title);
        assert_eq!(index.library.songs.capacity(), 1);
        assert_eq!(index.library.stamp, Stamp { count: 1, changed_ms: 7 });
        assert_eq!(index.library.fetched, 42);
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn the_windows_library_answers_as_the_plain_lists_do() {
        // The window's index and the plain lists the phone hands across, made from the same
        // library, give the same answer to every question.
        use nexus_core::holdings::{Library as _, LibraryAlbum, Snapshot};
        let albums = [("a1", "…Something to Be", "Rob Thomas"), ("a2", "Parachutes", "Coldplay"), ("a3", "Parachutes ", "coldplay"), ("a4", "X&Y", "Coldplay"), ("a5", "Beyoncé", "Beyoncé"), ("a6", "Harbour Lights: A Compilation", "Various Artists")];
        let songs = [("s1", "Yellow (Live)", "Coldplay", ""), ("s2", "Lonely No More", "Rob Thomas", ""), ("s3", "Fix You", "Coldplay", "Coldplay & Friends"), ("s4", "Halo", "Beyonce", ""), ("s5", "Harbour Song", "Various Artists", "The Quiet Harbour")];
        let artists = ["Coldplay", "Rob Thomas", "Beyoncé", "Various Artists"];
        let index = Index::new(Library {
            albums: albums.iter().map(|(id, title, artist)| CardData { kind: Kind::Album, id: (*id).into(), title: (*title).into(), subtitle: (*artist).into(), cover: format!("al-{id}") }).collect(),
            songs: songs.iter().map(|(id, title, artist, shown)| Song { id: (*id).into(), title: (*title).into(), artist: (*artist).into(), display_artist: (*shown).into(), ..Default::default() }).collect(),
            artists: artists.iter().map(|name| CardData { kind: Kind::Artist, id: format!("ar-{name}"), title: (*name).into(), subtitle: String::new(), cover: String::new() }).collect(),
            ..Default::default()
        });
        let snapshot = Snapshot {
            albums: albums.iter().map(|(id, title, artist)| LibraryAlbum { id: (*id).into(), title: (*title).into(), artist: (*artist).into(), cover: format!("al-{id}") }).collect(),
            songs: songs.iter().map(|(_, title, artist, shown)| ((*title).into(), if shown.is_empty() { (*artist).into() } else { (*shown).into() })).collect(),
            artists: artists.iter().map(|name| (*name).into()).collect(),
            ids: songs.iter().map(|(id, ..)| (*id).into()).collect(),
        };
        // Which songs each has, by id: asked the same of both.
        let asked: Vec<String> = songs.iter().map(|(id, ..)| (*id).to_string()).chain(["not-a-song".to_string()]).collect();
        assert_eq!(nexus_core::holdings::Library::has_songs(&index, &asked), snapshot.has_songs(&asked));
        assert_eq!(snapshot.has_songs(&asked).iter().filter(|has| **has).count(), songs.len());
        assert_eq!(index.album_names(), snapshot.album_names());
        assert_eq!(index.song_names(), snapshot.song_names());
        assert_eq!(index.artist_names(), snapshot.artist_names());
        for name in ["Coldplay", "coldplay", "Rob Thomas", "Beyonce", "Beyoncé", "Nobody", "", "Coldplay & Friends", "Various Artists", "The Quiet Harbour"] {
            assert_eq!(index.songs_by(name), snapshot.songs_by(name), "songs by {name}");
            assert_eq!(index.album_titles_by(name), snapshot.album_titles_by(name), "albums by {name}");
            assert_eq!(index.albums_by(name), snapshot.albums_by(name), "albums by {name}");
            for title in ["Parachutes", "...Something To Be", "x & y", "Beyonce", "Nothing", "Harbour Lights: A Compilation"] {
                assert_eq!(index.same_album(title, name), snapshot.same_album(title, name), "{title} by {name}");
            }
        }
        assert!(!index.songs_by("Coldplay").is_empty() && index.same_album("Parachutes", "Coldplay").is_some());
        assert!(index.same_album("Harbour Lights: A Compilation", "Various Artists").is_some() && !index.songs_by("The Quiet Harbour").is_empty());
    }
}
