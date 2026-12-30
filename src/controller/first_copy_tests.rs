//! The first minute after a first sign-in: a page made from this PC's copy of the library, opened
//! before there is one, fills by itself when it comes.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nexus_core::library::{Missing, Waits};
use slint::{ComponentHandle, Model};

use super::{Controller, FRESH_FOR, Route, test_loop};
use crate::config::{self, Paths};
use crate::pages::PageData;
use crate::subsonic::{Client, Credit, Song, fake};
use crate::ui;

const WAITING: &str = "Your library is still being fetched. It'll be here in a moment.";
const SCANNING: &str = "Your music server is still going through its files. Your library will be here soon after it's done.";
const FAILED: &str = "Your library couldn't be fetched just now. It's tried again by itself.";
const OFFLINE: &str = "Your library hasn't been fetched to this PC yet. It will be once Offline mode is off.";

/// The music server's library, and whether it holds it back.
#[derive(Default)]
struct Shelf {
    songs: Vec<Song>,
    held: bool,
    /// Holds the final empty `search3` page (`songOffset > 0`), so a read retired mid-flight can
    /// still finish with its songs once released.
    held_last: bool,
    /// Holds `getAlbumList2` (Home) until released.
    held_home: bool,
    /// Closes the stream on `getAlbumList2` without replying, producing a network error.
    home_drops: bool,
    /// If set, `getAlbumList2` (`type=recent`) returns an album with this title.
    home_album: Option<String>,
    /// Whether `getAlbumList2` (`type=recent`) has arrived and is waiting on `held_home`.
    in_home: bool,
    /// It is going through its files.
    scanning: bool,
    /// It fails to hand its library out.
    broken: bool,
    /// It has no good answer to anything.
    away: bool,
    /// Closes every connection without replying, producing a network error.
    drops: bool,
    /// If set, answers every call with this HTTP status and a plain-text body (e.g. 502, 403).
    http_status: Option<u16>,
    /// If set, `/rest/getArtist` for Acacia lists an album and `/rest/getAlbum` answers with this HTTP status.
    album_http_status: Option<u16>,
    /// If set, answers every call with this Subsonic error code (e.g. 40, 50).
    error_code: Option<i64>,
    /// Songs returned by `/rest/getPlaylist`.
    playlist: Vec<Song>,
    /// How often it was asked how its library is.
    looks: usize,
    /// How often it was asked a live `search3` (no `songOffset`).
    searches: usize,
    /// Whether a `search3` call has arrived and is waiting on `held`.
    in_search: bool,
}

struct Rig {
    ctl: Rc<Controller>,
    shelf: Arc<Mutex<Shelf>>,
    folder: PathBuf,
    events: test_loop::Loop,
    _server: fake::StopServer,
}

impl Drop for Rig {
    fn drop(&mut self) {
        // (A test that failed leaves no answer held, nor its copy to the next.)
        if let Ok(mut shelf) = self.shelf.lock() {
            shelf.held = false;
            shelf.held_last = false;
            shelf.held_home = false;
        }
        crate::search::set_current(None);
        self.ctl.release_test_window();
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn song(number: usize) -> Song {
    Song {
        id: format!("s{number}"), title: format!("Tide {number:02}"), album: "Harbour".into(), album_id: "harbour".into(),
        artist: "Acacia".into(), artist_id: "acacia".into(), genre: "Shanty".into(), track: number as u32, size: 1, duration: 200,
        ..Default::default()
    }
}

/// One more song of the album, by somebody the server has no page for.
fn guests(number: usize) -> Song {
    Song { artist: "Birch".into(), artists: vec![Credit { id: "birch".into(), name: "Birch".into(), ..Default::default() }], ..song(number) }
}

impl Rig {
    /// Somebody signed in, on a PC with no copy of the library, whose server has `songs` songs
    /// and does not hand them out yet.
    fn held(name: &str, songs: usize) -> Rig {
        let events = test_loop::take();
        crate::search::set_current(None);
        let shelf = Arc::new(Mutex::new(Shelf { songs: (1..=songs).map(song).collect(), held: true, ..Default::default() }));
        let served = shelf.clone();
        let (address, server) = fake::stoppable_server(move |target, _, stream| {
            {
                let shelf = served.lock().unwrap();
                if shelf.drops { return; }
                if let Some(status) = shelf.http_status {
                    use std::io::Write;
                    let _ = write!(stream, "HTTP/1.1 {status} Error\r\nContent-Type: text/plain\r\nContent-Length: 5\r\nConnection: close\r\n\r\nError");
                    return;
                }
                if let Some(code) = shelf.error_code {
                    fake::failed(stream, code);
                    return;
                }
                if shelf.away {
                    fake::failed(stream, 0);
                    return;
                }
            }
            match target.split('?').next().unwrap() {
                "/rest/getScanStatus" => {
                    let mut shelf = served.lock().unwrap();
                    shelf.looks += 1;
                    fake::ok(stream, &format!(r#""scanStatus":{{"scanning":{},"count":{}}}"#, shelf.scanning, shelf.songs.len()));
                }
                "/rest/getIndexes" => fake::ok(stream, r#""indexes":{"lastModified":1}"#),
                "/rest/search3" => {
                    if !target.contains("&songOffset=") {
                        let mut shelf = served.lock().unwrap();
                        shelf.searches += 1;
                        let query = target.split("query=").nth(1).unwrap_or("").split('&').next().unwrap_or("");
                        let needle = query.replace('+', " ").replace("%20", " ").to_lowercase();
                        let songs: Vec<Song> = if needle.is_empty() {
                            Vec::new()
                        } else {
                            shelf.songs.iter().filter(|song| {
                                song.title.to_lowercase().contains(&needle)
                                    || song.artist.to_lowercase().contains(&needle)
                                    || song.album.to_lowercase().contains(&needle)
                            }).cloned().collect()
                        };
                        return fake::ok(stream, &format!(r#""searchResult3":{{"song":{}}}"#, serde_json::to_string(&songs).unwrap()));
                    }
                    let first = target.contains("&songOffset=0");
                    let holds = || {
                        let shelf = served.lock().unwrap();
                        if first { shelf.held } else { shelf.held_last }
                    };
                    if holds() {
                        served.lock().unwrap().in_search = true;
                        while holds() { std::thread::sleep(Duration::from_millis(5)); }
                    }
                    if served.lock().unwrap().broken { return fake::failed(stream, 0); }
                    let songs = if first { served.lock().unwrap().songs.clone() } else { Vec::new() };
                    fake::ok(stream, &format!(r#""searchResult3":{{"song":{}}}"#, serde_json::to_string(&songs).unwrap()));
                }
                "/rest/getArtist" if !target.contains("id=acacia") => fake::failed(stream, 70),
                "/rest/getArtistInfo2" => fake::ok(stream, r#""artistInfo2":{"biography":"From the coast."}"#),
                "/rest/getArtist" => {
                    if served.lock().unwrap().album_http_status.is_some() {
                        fake::ok(stream, r#""artist":{"id":"acacia","name":"Acacia","album":[{"id":"alb-1","name":"Harbour","artist":"Acacia","artistId":"acacia"}]}"#);
                    } else {
                        fake::ok(stream, r#""artist":{"id":"acacia","name":"Acacia"}"#);
                    }
                }
                "/rest/getAlbum" => {
                    if let Some(status) = served.lock().unwrap().album_http_status {
                        use std::io::Write;
                        let _ = write!(stream, "HTTP/1.1 {status} Error\r\nContent-Type: text/plain\r\nContent-Length: 5\r\nConnection: close\r\n\r\nError");
                    } else {
                        fake::ok(stream, "");
                    }
                }
                "/rest/getPlaylist" => {
                    let songs = served.lock().unwrap().playlist.clone();
                    fake::ok(stream, &format!(r#""playlist":{{"id":"p1","name":"Road","entry":{}}}"#, serde_json::to_string(&songs).unwrap()));
                }
                "/rest/getAlbumList2" => {
                    if served.lock().unwrap().held_home {
                        if target.contains("type=recent") {
                            served.lock().unwrap().in_home = true;
                        }
                        while served.lock().unwrap().held_home { std::thread::sleep(Duration::from_millis(5)); }
                    }
                    if served.lock().unwrap().home_drops { return; }
                    let album = served.lock().unwrap().home_album.clone();
                    match album {
                        Some(name) if target.contains("type=recent") => fake::ok(
                            stream,
                            &format!(r#""albumList2":{{"album":[{{"id":"alb-old","name":"{name}","artist":"Acacia"}}]}}"#),
                        ),
                        _ => fake::ok(stream, r#""albumList2":{"album":[]}"#),
                    }
                }
                _ => fake::ok(stream, ""),
            }
        });
        let folder = std::env::temp_dir().join(config::temp_for(Path::new(name)));
        let ctl = Controller::test_window(Paths::in_dir(&folder));
        ctl.set_test_client(Client::new(&address, "fixture", "fixture"));
        Rig { ctl, shelf, folder, events, _server: server }
    }

    /// Runs what comes to the window until `so`.
    fn until(&self, what: &str, so: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !so() {
            assert!(Instant::now() < end, "{what}");
            if let Ok(job) = self.events.jobs.recv_timeout(Duration::from_millis(10)) { job(); }
        }
    }

    /// Opens a page while there is no copy: it says so.
    fn opens_waiting(&self, route: Route, title: &str) {
        self.ctl.navigate(route);
        self.until("the page came", || {
            let view = self.view();
            view.get_title() == title && !view.get_loading()
        });
        assert_eq!((self.rows(), self.view().get_can_play()), (0, false));
        assert!(crate::search::current().is_none() && self.ctl.library_busy.get(), "the library is still being read");
    }

    /// The server hands its library out, and everything that follows from it has happened.
    fn lets_go(&self) {
        self.shelf.lock().unwrap().held = false;
        self.events.rest(&self.ctl);
        assert!(crate::search::current().is_some());
    }

    /// Waits until the library read has reached `search3` and is held there.
    fn wait_in_search(&self) {
        let end = Instant::now() + Duration::from_secs(20);
        while !self.shelf.lock().unwrap().in_search {
            assert!(Instant::now() < end, "search3 was never reached");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Waits until Home's `getAlbumList2` (`type=recent`) has arrived and is held there.
    fn wait_in_home(&self) {
        let end = Instant::now() + Duration::from_secs(20);
        while !self.shelf.lock().unwrap().in_home {
            assert!(Instant::now() < end, "getAlbumList2 was never reached");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The library is looked at, which comes to nothing: how long until it is by itself, in seconds.
    fn looks_in_vain(&self) -> Option<u64> {
        self.ctl.library_later.stop();
        self.ctl.load_library();
        self.events.rest(&self.ctl);
        assert!(crate::search::current().is_none());
        self.ctl.library_later.running().then(|| self.ctl.library_later.interval().as_secs())
    }

    /// The page on screen has no rows, and says this.
    fn says(&self, words: &str) {
        let view = self.view();
        assert_eq!((view.get_empty().as_str(), view.get_error().as_str(), view.get_loading(), self.rows()), (words, "", false, 0));
    }

    fn view(&self) -> ui::View<'_> {
        self.ctl.ui.global::<ui::View>()
    }

    fn rows(&self) -> usize {
        self.ctl.tracks_model.row_count()
    }
}

/// FS1. What is being typed in the search box meanwhile stays there.
#[test]
fn songs_opened_before_the_first_copy_of_the_library_fill_when_it_comes() {
    let rig = Rig::held("first-copy-songs", 13);
    rig.ctl.load_library();
    rig.opens_waiting(Route::Songs, "Songs");
    assert_eq!(rig.view().get_empty(), WAITING);
    let app = rig.ctl.ui.global::<ui::App>();
    app.set_search_text("Tid".into());
    rig.lets_go();
    assert_eq!((rig.rows(), rig.view().get_meta().as_str(), rig.view().get_can_play()), (13, "13 songs, newest first", true));
    assert_eq!((rig.ctl.current_route(), app.get_search_text().as_str()), (Some(Route::Songs), "Tid"));
}

/// FS1b. The page that listed nothing is not taken for a good one, however lately it was made.
#[test]
fn songs_left_before_the_first_copy_and_opened_again_at_once_after_it_are_there() {
    let rig = Rig::held("first-copy-back", 13);
    rig.ctl.load_library();
    rig.opens_waiting(Route::Songs, "Songs");
    rig.ctl.navigate(Route::Home);
    rig.lets_go();
    assert_eq!(rig.ctl.current_route(), Some(Route::Home));
    rig.ctl.navigate(Route::Songs);
    rig.events.rest(&rig.ctl);
    assert_eq!((rig.rows(), rig.view().get_meta().as_str()), (13, "13 songs, newest first"));
}

#[test]
fn all_songs_of_an_artist_opened_before_the_first_copy_fill_when_it_comes() {
    let rig = Rig::held("first-copy-artist", 13);
    rig.ctl.load_library();
    rig.opens_waiting(Route::ArtistSongs("acacia".into()), "Acacia");
    assert_eq!(rig.view().get_empty(), WAITING);
    rig.lets_go();
    assert_eq!((rig.rows(), rig.view().get_title().as_str(), rig.view().get_can_play()), (13, "Acacia", true));
}

/// A mix is made from the copy too. (Home, kept from the last time, shows its card at once.)
#[test]
fn a_mix_opened_before_the_first_copy_fills_when_it_comes() {
    let rig = Rig::held("first-copy-mix", 15);
    rig.ctl.load_library();
    rig.opens_waiting(Route::Mix("genre:Shanty".into()), "Mix");
    rig.lets_go();
    assert_eq!((rig.rows(), rig.view().get_title().as_str()), (15, "Shanty mix"));
}

/// At a later start the queue is back before the library is. The page that has nothing yet does not
/// say that the list is empty: the queue that came from it stays whole.
#[test]
fn a_queue_from_songs_stays_whole_when_songs_is_opened_before_the_copy() {
    let rig = Rig::held("first-copy-queue", 13);
    let songs = rig.shelf.lock().unwrap().songs.clone();
    {
        let mut playback = rig.ctl.playback.borrow_mut();
        playback.source = Route::Songs.cache_key();
        playback.source_list = songs.iter().map(|song| song.id.clone()).collect();
        playback.origins = (0..songs.len()).map(Some).collect();
        playback.order = (0..songs.len()).collect();
        playback.cursor = 0;
        playback.queue = songs;
    }
    let queued = || rig.ctl.playback.borrow().order.len();
    rig.ctl.load_library();
    rig.opens_waiting(Route::Songs, "Songs");
    assert_eq!(queued(), 13, "while there is no copy");
    rig.lets_go();
    assert_eq!((rig.rows(), queued()), (13, 13));
}

/// The page was made just before the copy came, and gets to the window just after it.
#[test]
fn a_page_made_before_the_copy_and_drawn_after_it_fills() {
    let rig = Rig::held("first-copy-between", 13);
    rig.ctl.navigate(Route::Songs);
    let end = Instant::now() + Duration::from_secs(20);
    while !rig.ctl.api_pool.idle() {
        assert!(Instant::now() < end, "the page was made");
        std::thread::sleep(Duration::from_millis(5));
    }
    let songs = rig.shelf.lock().unwrap().songs.clone();
    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { songs, ..Default::default() })));
    rig.events.rest(&rig.ctl);
    assert_eq!(rig.rows(), 13);
}

/// A page that lists songs is left alone by a later copy: it is not drawn again under somebody's hand.
#[test]
fn a_later_copy_does_not_draw_a_filled_page_again() {
    let rig = Rig::held("first-copy-later", 13);
    rig.ctl.load_library();
    rig.lets_go();
    rig.ctl.navigate(Route::Songs);
    rig.events.rest(&rig.ctl);
    assert_eq!(rig.rows(), 13);
    // (Written over by any drawing of the page.)
    rig.view().set_meta("as it was".into());
    rig.shelf.lock().unwrap().songs.push(song(14));
    rig.ctl.library_wanted();
    rig.events.rest(&rig.ctl);
    assert_eq!(crate::search::current().unwrap().library.songs.len(), 14, "the later copy is here");
    assert_eq!((rig.rows(), rig.view().get_meta().as_str()), (13, "as it was"));
}

/// Before there is a copy the page does not count what it doesn't know. A library with nothing in
/// it is said to be empty, not to be on its way; it is looked at once; and its first song comes by itself.
#[test]
fn an_empty_library_is_said_to_be_empty_and_its_first_song_comes_by_itself() {
    let rig = Rig::held("first-copy-empty", 0);
    rig.ctl.load_library();
    rig.opens_waiting(Route::Songs, "Songs");
    assert_eq!((rig.view().get_meta().as_str(), rig.view().get_empty().as_str()), ("", WAITING));
    rig.lets_go();
    assert_eq!((rig.rows(), rig.view().get_meta().as_str()), (0, "0 songs, newest first"));
    assert_eq!(rig.view().get_empty(), "Your library is empty. Add music to your music server and it will show up here.");
    rig.shelf.lock().unwrap().songs.push(song(1));
    rig.ctl.library_wanted();
    rig.events.rest(&rig.ctl);
    assert_eq!((rig.rows(), rig.view().get_meta().as_str()), (1, "1 song, newest first"));
}

/// A mix is kept on disk as well, for the next start: not one that only says there is no copy.
#[test]
fn a_page_made_with_no_copy_is_not_written_to_disk() {
    let folder = std::env::temp_dir().join(config::temp_for(Path::new("first-copy-disk")));
    let file = folder.join("page.json");
    let page = |copy| PageData { title: "Mix".into(), waits: Waits::of(copy, false), ..Default::default() };
    assert!(!super::store_page_within(&file, &page(None), None) && !file.exists());
    assert!(super::store_page_within(&file, &page(Some(1)), None) && file.exists());
    let _ = std::fs::remove_dir_all(folder);
}

/// The server has no page for a performer without an album of their own: theirs is made from the
/// copy. Until there is one it waits as the others do; then it has their songs, and what the server
/// says of them.
#[test]
fn a_performer_without_an_album_opened_before_the_first_copy_fills_when_it_comes() {
    let rig = Rig::held("first-copy-performer", 13);
    rig.shelf.lock().unwrap().songs.push(guests(14));
    rig.ctl.load_library();
    rig.opens_waiting(Route::Artist("birch".into()), "Artist");
    rig.says(WAITING);
    let app = rig.ctl.ui.global::<ui::App>();
    app.set_search_text("Tid".into());
    rig.lets_go();
    let view = rig.view();
    assert_eq!((rig.rows(), view.get_title().as_str(), view.get_meta().as_str(), view.get_error().as_str()), (1, "Birch", "1 song", ""));
    assert_eq!((view.get_can_play(), view.get_about().as_str(), app.get_search_text().as_str()), (true, "From the coast.", "Tid"));
    assert!(!rig.ctl.unreachable.get());
}

/// Only a library that is here can lack somebody.
#[test]
fn a_performer_who_is_not_in_the_library_is_said_not_to_be_found_once_it_is_here() {
    let rig = Rig::held("first-copy-nobody", 13);
    rig.ctl.load_library();
    rig.opens_waiting(Route::Artist("birch".into()), "Artist");
    rig.says(WAITING);
    rig.lets_go();
    assert_eq!((rig.view().get_error().as_str(), rig.view().get_loading()), ("The server couldn't find that item.", false));
    // Somebody new to the library is found with the copy that has them.
    rig.shelf.lock().unwrap().songs.push(guests(14));
    rig.ctl.library_wanted();
    rig.events.rest(&rig.ctl);
    assert_eq!((rig.rows(), rig.view().get_title().as_str(), rig.view().get_error().as_str()), (1, "Birch", ""));
}

/// A later start: the performer's page kept from before is shown, and stays while the library is
/// read from the disk.
#[test]
fn a_performers_page_kept_from_before_is_not_drawn_over_while_there_is_no_copy() {
    let rig = Rig::held("first-copy-kept", 0);
    let route = Route::Artist("birch".into());
    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { songs: vec![guests(1)], ..Default::default() })));
    rig.ctl.navigate(route.clone());
    rig.events.rest(&rig.ctl);
    let kept = rig.ctl.page.borrow().clone();
    rig.ctl.navigate(Route::Settings);
    crate::search::set_current(None);
    rig.ctl.remember(&route.cache_key(), Instant::now().checked_sub(FRESH_FOR).unwrap(), kept);
    rig.ctl.navigate(route);
    rig.events.rest(&rig.ctl);
    assert_eq!((rig.rows(), rig.view().get_title().as_str(), rig.view().get_error().as_str()), (1, "Birch", ""));
}

/// The server is going through its files: that is what the page says, and the library is looked at
/// again soon, then once a minute.
#[test]
fn while_the_server_goes_through_its_files_the_page_says_so_and_it_is_looked_at_again_soon() {
    let rig = Rig::held("first-copy-scan", 13);
    rig.shelf.lock().unwrap().scanning = true;
    rig.shelf.lock().unwrap().held = false;
    let waits: Vec<_> = (0..5).map(|_| rig.looks_in_vain()).collect();
    assert_eq!(waits, [Some(10), Some(20), Some(40), Some(60), Some(60)]);
    assert_eq!(rig.shelf.lock().unwrap().looks, 5, "one look, one question how it is");
    rig.ctl.navigate(Route::Songs);
    rig.events.rest(&rig.ctl);
    rig.says(SCANNING);
    rig.shelf.lock().unwrap().scanning = false;
    rig.ctl.load_library();
    rig.lets_go();
    assert_eq!(rig.rows(), 13);
    assert!(!rig.ctl.library_later.running());
}

/// The first reading breaks off while the page stands: the words on it change where they are. It is
/// tried again soon, more and more seldom, and after five minutes as often as ever.
#[test]
fn a_first_reading_that_fails_is_said_on_the_open_page_and_tried_again_soon() {
    let rig = Rig::held("first-copy-fails", 13);
    rig.ctl.load_library();
    rig.opens_waiting(Route::Songs, "Songs");
    rig.says(WAITING);
    rig.shelf.lock().unwrap().broken = true;
    rig.shelf.lock().unwrap().held = false;
    rig.events.rest(&rig.ctl);
    rig.says(FAILED);
    assert_eq!((rig.ctl.library_later.running(), rig.ctl.library_later.interval().as_secs()), (true, 10));
    let waits: Vec<_> = (0..6).map(|_| rig.looks_in_vain()).collect();
    assert_eq!(waits, [Some(20), Some(40), Some(80), Some(160), None, None]);
    rig.says(FAILED);
    rig.shelf.lock().unwrap().broken = false;
    rig.ctl.load_library();
    rig.lets_go();
    assert_eq!((rig.rows(), rig.view().get_meta().as_str()), (13, "13 songs, newest first"));
}

/// In Offline mode nothing is on its way, and nothing is asked. Off again, the library is looked at at once.
#[test]
fn in_offline_mode_a_page_without_a_copy_says_what_it_waits_for() {
    let rig = Rig::held("first-copy-offline", 13);
    rig.shelf.lock().unwrap().held = false;
    rig.ctl.set_offline_mode(true);
    assert_eq!(rig.looks_in_vain(), None);
    assert_eq!(rig.shelf.lock().unwrap().looks, 0);
    rig.ctl.navigate(Route::Songs);
    rig.events.rest(&rig.ctl);
    rig.says(OFFLINE);
    rig.ctl.set_offline_mode(false);
    rig.until("the library came", || rig.rows() == 13);
    rig.events.rest(&rig.ctl);
}

/// Offline mode is off again, and the reading takes its time: the page says that it is on its way, on
/// a page that isn't made again for it too (a mix).
#[test]
fn offline_mode_switched_off_the_page_says_that_the_library_is_being_fetched() {
    let rig = Rig::held("first-copy-online", 15);
    rig.ctl.set_offline_mode(true);
    assert_eq!(rig.looks_in_vain(), None);
    rig.ctl.navigate(Route::Mix("genre:Shanty".into()));
    rig.events.rest(&rig.ctl);
    rig.says(OFFLINE);
    rig.ctl.set_offline_mode(false);
    rig.says(WAITING);
    assert!(rig.ctl.library_busy.get(), "it is being read");
    rig.lets_go();
    assert_eq!((rig.rows(), rig.view().get_title().as_str()), (15, "Shanty mix"));
}

/// FM5b. Offline mode is off again, and the server isn't there: the page says so, and names Offline
/// mode no longer. It is tried again soon.
#[test]
fn offline_mode_switched_off_with_the_server_away_the_page_says_it_could_not_be_fetched() {
    let rig = Rig::held("first-copy-away", 13);
    rig.ctl.set_offline_mode(true);
    assert_eq!(rig.looks_in_vain(), None);
    rig.ctl.navigate(Route::Songs);
    rig.events.rest(&rig.ctl);
    rig.says(OFFLINE);
    rig.shelf.lock().unwrap().away = true;
    rig.ctl.set_offline_mode(false);
    rig.events.rest(&rig.ctl);
    rig.says(FAILED);
    assert!(rig.ctl.library_later.running());
}

/// L1. Looks made in Offline mode or while the server is known to be away ask nothing and must not
/// use up the retry pace: a failed look on return still tries again in 10 s (or at the next step).
#[test]
fn looks_while_offline_or_away_do_not_use_up_the_retry_pace() {
    let rig = Rig::held("first-copy-pace", 13);
    rig.shelf.lock().unwrap().held = false;
    rig.ctl.set_offline_mode(true);
    for _ in 0..6 {
        assert_eq!(rig.looks_in_vain(), None);
    }
    assert_eq!(rig.shelf.lock().unwrap().looks, 0);
    // Offline mode goes off while the server is away: that first real failure starts at 10 s.
    rig.shelf.lock().unwrap().away = true;
    rig.ctl.set_offline_mode(false);
    rig.events.rest(&rig.ctl);
    assert_eq!((rig.ctl.library_later.running(), rig.ctl.library_later.interval().as_secs()), (true, 10));
    assert!(rig.ctl.unreachable.get(), "the ping noted the server is away");
    // Further looks while away ask nothing and leave the pace where it was.
    for _ in 0..6 {
        assert_eq!(rig.looks_in_vain(), None);
    }
    // Back online, with search3 broken: the second real failure still tries again in 20 s.
    rig.shelf.lock().unwrap().away = false;
    rig.shelf.lock().unwrap().broken = true;
    rig.ctl.set_unreachable(false);
    rig.ctl.came_online();
    rig.events.rest(&rig.ctl);
    assert_eq!((rig.ctl.library_later.running(), rig.ctl.library_later.interval().as_secs()), (true, 20));
    // Once it succeeds, the pace clears and the timer stops.
    rig.shelf.lock().unwrap().broken = false;
    rig.ctl.load_library();
    rig.events.rest(&rig.ctl);
    assert_eq!(crate::search::current().unwrap().library.songs.len(), 13);
    assert!(!rig.ctl.library_later.running());
}

fn relogin_during_first_read(name: &str, old_fails: bool) {
    let rig = Rig::held(name, 13);
    if !old_fails {
        // Hold the final empty page so the retired old client still finishes with its 13 songs.
        let mut shelf = rig.shelf.lock().unwrap();
        shelf.held = false;
        shelf.held_last = true;
    }
    let second_songs: Vec<Song> = (1..=5).map(song).collect();
    let second_address = fake::server(move |target, _, stream| match target.split('?').next().unwrap() {
        "/rest/getScanStatus" => fake::ok(stream, r#""scanStatus":{"scanning":false,"count":5}"#),
        "/rest/getIndexes" => fake::ok(stream, r#""indexes":{"lastModified":1}"#),
        "/rest/search3" => {
            let songs = if target.contains("&songOffset=0") { second_songs.clone() } else { Vec::new() };
            fake::ok(stream, &format!(r#""searchResult3":{{"song":{}}}"#, serde_json::to_string(&songs).unwrap()));
        }
        "/rest/getAlbumList2" => fake::ok(stream, r#""albumList2":{"album":[]}"#),
        _ => fake::ok(stream, ""),
    });
    rig.ctl.load_library();
    rig.wait_in_search();
    // Sign out and sign in as another account while the first read is still in flight.
    rig.ctl.leave("");
    rig.ctl.enter(Client::new(&second_address, "second", "fixture"), None, true);
    rig.opens_waiting(Route::Songs, "Songs");
    {
        let mut shelf = rig.shelf.lock().unwrap();
        if old_fails {
            shelf.broken = true;
        }
        shelf.held = false;
        shelf.held_last = false;
    }
    rig.events.rest(&rig.ctl);
    assert_eq!(crate::search::current().as_ref().map(|index| index.library.songs.len()), Some(5), "old_fails={old_fails}");
    assert_eq!((rig.rows(), rig.view().get_meta().as_str()), (5, "5 songs, newest first"), "old_fails={old_fails}");
}

/// L2. Sign out and in again during the first read: when the old read ends with a library, the
/// old copy is not installed and the new account's library is read at once.
#[test]
fn signing_out_and_in_again_during_the_first_read_still_fetches_the_new_library() {
    relogin_during_first_read("first-copy-relogin-ok", false);
}

/// L2. The same when the old read ends in failure: the new sign-in's dropped look starts at once
/// instead of waiting up to five minutes.
#[test]
fn signing_out_and_in_again_during_a_failed_first_read_still_fetches_the_new_library() {
    relogin_during_first_read("first-copy-relogin-fail", true);
}

/// L2. Signing out while the first read is in flight: when that read ends with its library, it
/// does not put the signed-out account's library in place.
#[test]
fn signing_out_during_the_first_read_does_not_keep_the_old_accounts_library() {
    let rig = Rig::held("first-copy-signout", 13);
    {
        let mut shelf = rig.shelf.lock().unwrap();
        shelf.held = false;
        shelf.held_last = true;
    }
    rig.ctl.load_library();
    rig.wait_in_search();
    rig.ctl.leave("");
    rig.shelf.lock().unwrap().held_last = false;
    rig.events.rest(&rig.ctl);
    assert!(crate::search::current().is_none());
    assert!(!rig.ctl.library_busy.get());
}

/// L3. Opening a performer without an album before the first copy shows the name known from
/// where the person clicked (a card, a song row, a right-click menu, or Back), never "Artist".
#[test]
fn a_performers_waiting_page_shows_the_name_from_where_they_were_clicked() {
    let rig = Rig::held("first-copy-performer-name", 13);
    rig.shelf.lock().unwrap().songs.push(guests(14));
    rig.ctl.load_library();
    let waits_on = |id: &str| {
        rig.ctl.current_route() == Some(Route::Artist(id.into()))
            && !rig.view().get_loading()
            && !rig.ctl.page.borrow().pending
            && rig.view().get_empty() == WAITING
    };
    // Clicked from a search result card or a single-performer song row.
    rig.ctl.open_card(&ui::Card { kind: ui::CardKind::Artist, id: "birch".into(), title: "Birch".into(), ..Default::default() });
    rig.until("birch waits", || waits_on("birch"));
    assert_eq!((rig.view().get_title().as_str(), rig.view().get_error().as_str(), rig.rows()), ("Birch", "", 0));
    // Leave and press Back while there is still no copy: the name stays.
    rig.ctl.navigate(Route::Home);
    rig.until("home came", || rig.ctl.current_route() == Some(Route::Home) && !rig.view().get_loading());
    rig.ctl.step(-1);
    rig.until("back on birch", || waits_on("birch"));
    assert_eq!(rig.view().get_title().as_str(), "Birch");
    // Right-click menu on a song crediting two performers -> "Go to Cedar".
    let duet = Song {
        artist: "Alder, Cedar".into(),
        artists: vec![
            Credit { id: "alder".into(), name: "Alder".into(), ..Default::default() },
            Credit { id: "cedar".into(), name: "Cedar".into(), ..Default::default() },
        ],
        ..song(15)
    };
    rig.ctl.open_song_menu(duet.clone(), 0., 0.);
    rig.ctl.menu_activated("go-artist:cedar");
    rig.until("cedar waits", || waits_on("cedar"));
    assert_eq!(rig.view().get_title().as_str(), "Cedar");
    // Clicking the artist link on a multi-performer song row takes the linked credit's name.
    rig.ctl.page.borrow_mut().songs = vec![duet];
    rig.ctl.open_card(&ui::Card { kind: ui::CardKind::Artist, id: "alder".into(), title: "Alder, Cedar".into(), ..Default::default() });
    rig.until("alder waits", || waits_on("alder"));
    assert_eq!(rig.view().get_title().as_str(), "Alder");
    // Return to Birch and let the copy arrive: fills and keeps what is typed in the search box.
    rig.ctl.open_card(&ui::Card { kind: ui::CardKind::Artist, id: "birch".into(), title: "Birch".into(), ..Default::default() });
    rig.until("birch waits again", || waits_on("birch"));
    let app = rig.ctl.ui.global::<ui::App>();
    app.set_search_text("Tid".into());
    rig.lets_go();
    assert_eq!((rig.rows(), rig.view().get_title().as_str(), app.get_search_text().as_str()), (1, "Birch", "Tid"));
}

/// L4. Right-click Play, Play next and Add to queue on a performer without an album, before the
/// first copy arrives, say the waiting words instead of a false "couldn't find", and leave the
/// queue untouched. Once the copy is here, Play plays them and someone absent is said not to be found.
#[test]
fn right_click_play_on_a_performer_before_the_first_copy_says_the_library_waits() {
    let rig = Rig::held("first-copy-performer-play", 13);
    rig.shelf.lock().unwrap().songs.push(guests(14));
    {
        let mut playback = rig.ctl.playback.borrow_mut();
        playback.order = vec![0];
        playback.cursor = 0;
        playback.queue = vec![song(1)];
    }
    rig.ctl.load_library();
    let said = || rig.ctl.ui.global::<ui::Toast>().get_text().to_string();
    let queue = || rig.ctl.playback.borrow().queue.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
    let press = |artist: &str, name: &str, entry: &str| {
        rig.ctl.toast("");
        rig.ctl.open_card_menu(&ui::Card { kind: ui::CardKind::Artist, id: artist.into(), title: name.into(), ..Default::default() }, 0., 0.);
        rig.ctl.menu_activated(entry);
    };
    for entry in ["play", "add-queue"] {
        press("birch", "Birch", entry);
        rig.until("the toast came", || !said().is_empty());
        assert_eq!(said().as_str(), WAITING, "{entry}");
        assert_eq!(queue(), ["s1"], "queue left alone on {entry}");
    }
    // Reflects the current reason the library is missing (e.g. Scanning).
    crate::search::set_missing(Missing::Scanning);
    press("birch", "Birch", "play");
    rig.until("scanning toast came", || !said().is_empty());
    assert_eq!(said().as_str(), SCANNING);
    assert_eq!(queue(), ["s1"]);
    // Once the library arrives, Play plays Birch and an absent artist says couldn't find.
    rig.lets_go();
    press("birch", "Birch", "play");
    rig.until("birch played", || queue() == ["s14"]);
    let missing = "The server couldn't find that item.";
    press("cedar", "Cedar", "play");
    rig.until("cedar not found", || said() == missing);
    assert_eq!(queue(), ["s14"]);
}

/// FM6. A kept performer's page on screen, with no copy of the library yet: when Requests settles
/// after start (`requests_source_changed(true)`), its forced refresh does not replace the kept page
/// with the waiting words.
#[test]
fn a_kept_performers_page_stays_when_requests_refreshes_before_the_copy() {
    let rig = Rig::held("first-copy-kept-requests", 0);
    let route = Route::Artist("birch".into());
    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { songs: vec![guests(1)], ..Default::default() })));
    rig.ctl.navigate(route.clone());
    rig.events.rest(&rig.ctl);
    let kept = rig.ctl.page.borrow().clone();
    rig.ctl.navigate(Route::Settings);
    crate::search::set_current(None);
    rig.ctl.remember(&route.cache_key(), Instant::now(), kept);
    rig.ctl.navigate(route);
    rig.events.rest(&rig.ctl);
    assert_eq!((rig.rows(), rig.view().get_title().as_str()), (1, "Birch"));
    // Session verifies and Requests refreshes: invalidates `artist:` and forces a redraw.
    rig.ctl.requests_source_changed(true);
    rig.events.rest(&rig.ctl);
    assert_eq!((rig.rows(), rig.view().get_title().as_str(), rig.view().get_empty().as_str(), rig.view().get_error().as_str()), (1, "Birch", "", ""));
}

fn second_home_server() -> String {
    fake::server(move |target, _, stream| match target.split('?').next().unwrap() {
        "/rest/getScanStatus" => fake::ok(stream, r#""scanStatus":{"scanning":false,"count":0}"#),
        "/rest/getIndexes" => fake::ok(stream, r#""indexes":{"lastModified":1}"#),
        "/rest/search3" => fake::ok(stream, r#""searchResult3":{"song":[]}"#),
        "/rest/getAlbumList2" if target.contains("type=recent") => fake::ok(
            stream,
            r#""albumList2":{"album":[{"id":"alb-new","name":"New Lantern","artist":"Birch"}]}"#,
        ),
        "/rest/getAlbumList2" => fake::ok(stream, r#""albumList2":{"album":[]}"#),
        _ => fake::ok(stream, ""),
    })
}

/// FIRST-MOMENTS-4 (O10 LATER A). A page still loading when the person signs out and signs in as
/// another account (whose Home shares generation 1) must not be drawn, remembered in memory, or
/// written to disk under the new sign-in.
#[test]
fn a_page_still_loading_at_sign_out_is_not_shown_or_kept_under_the_new_sign_in() {
    let rig = Rig::held("first-copy-stale-page", 0);
    {
        let mut shelf = rig.shelf.lock().unwrap();
        shelf.held = false;
        shelf.held_home = true;
        shelf.home_album = Some("Old Harbour".into());
    }
    let second_address = second_home_server();
    // Account A opens Home (generation 1) and its answer is held in flight.
    rig.ctl.navigate(Route::Home);
    rig.wait_in_home();
    // Sign out and sign in as Account B: its Home is also generation 1.
    rig.ctl.leave("");
    rig.ctl.enter(Client::new(&second_address, "second", "fixture"), None, true);
    let tile_titles = || rig.view().get_tiles().iter().map(|card| card.title.to_string()).collect::<Vec<_>>();
    rig.until("new home loaded", || tile_titles() == ["New Lantern"]);
    // Account A's held Home now arrives.
    rig.shelf.lock().unwrap().held_home = false;
    rig.events.rest(&rig.ctl);
    assert_eq!(tile_titles(), ["New Lantern"], "old account's Home must not replace the new one");
    assert!(rig.ctl.page.borrow().tiles.iter().all(|card| card.title != "Old Harbour"));
    let cached = rig.ctl.cache.borrow().get("home")
        .map(|(_, page)| page.tiles.iter().map(|card| card.title.as_str().to_string()).collect::<Vec<_>>());
    assert_eq!(cached.as_deref(), Some(&["New Lantern".to_string()][..]), "old page must not enter the new sign-in's memory cache");
    let new_file = rig.ctl.pages_dir().unwrap().join(super::file_name("home"));
    let disk = std::fs::read_to_string(&new_file).unwrap_or_default();
    assert!(!disk.contains("Old Harbour"), "old page must not be kept on disk under the new sign-in");
}

/// FIRST-MOMENTS-4 (O10 LATER A). A page still loading from a signed-out account that fails with a
/// network error must not mark the new sign-in's server unreachable or put an error on its page.
#[test]
fn a_failed_page_from_a_signed_out_account_does_not_mark_the_new_server_unreachable() {
    let rig = Rig::held("first-copy-stale-page-fail", 0);
    {
        let mut shelf = rig.shelf.lock().unwrap();
        shelf.held = false;
        shelf.held_home = true;
    }
    let second_address = second_home_server();
    rig.ctl.navigate(Route::Home);
    rig.wait_in_home();
    rig.ctl.leave("");
    rig.ctl.enter(Client::new(&second_address, "second", "fixture"), None, true);
    let tile_titles = || rig.view().get_tiles().iter().map(|card| card.title.to_string()).collect::<Vec<_>>();
    rig.until("new home loaded", || tile_titles() == ["New Lantern"]);
    {
        let mut shelf = rig.shelf.lock().unwrap();
        shelf.home_drops = true;
        shelf.held_home = false;
    }
    rig.events.rest(&rig.ctl);
    assert!(!rig.ctl.unreachable.get(), "old account's network failure must not mark the new server unreachable");
    assert_eq!((rig.view().get_error().as_str(), tile_titles()), ("", vec!["New Lantern".to_string()]));
}

/// FIRST-MOMENTS-4 (O10 round 2 LATER E). A performer's page made from downloads while the server
/// was away is `local`, not a kept server page. When the server comes back while there is still no
/// copy of the library, the app's own refresh replaces it with the waiting page so it fills once
/// the copy arrives.
#[test]
fn an_offline_performers_page_made_from_downloads_is_replaced_when_the_server_returns() {
    let rig = Rig::held("first-copy-offline-downloads-return", 13);
    // Album owned by Acacia (`album_artists`), with Birch credited only as a guest performer.
    let guest = |number: usize| Song {
        album_artists: vec![Credit { id: "acacia".into(), name: "Acacia".into(), ..Default::default() }],
        ..guests(number)
    };
    {
        let mut shelf = rig.shelf.lock().unwrap();
        shelf.songs.push(guest(14));
        shelf.songs.push(guest(15));
        shelf.drops = true;
    }
    rig.ctl.downloads.borrow_mut().add(crate::downloads::Entry {
        song: guest(14),
        file: "tide14.flac".into(),
        bytes: 5,
        at: 1,
    });
    // Server away, no library copy: the page is made offline from the one downloaded song.
    rig.ctl.navigate(Route::Artist("birch".into()));
    rig.events.rest(&rig.ctl);
    assert!(rig.ctl.page.borrow().local, "built offline from downloads");
    assert!(rig.ctl.unreachable.get(), "the network failure noted the server is away");
    assert_eq!((rig.view().get_title().as_str(), rig.view().get_meta().as_str(), rig.view().get_empty().as_str()), ("Birch", "1 song", ""));
    // Server comes back while search3 is still held: check_connection refreshes the open page.
    rig.shelf.lock().unwrap().drops = false;
    rig.ctl.check_connection();
    rig.events.rest(&rig.ctl);
    assert!(!rig.ctl.unreachable.get());
    assert!(!rig.ctl.page.borrow().local, "the offline page must not be kept as a server page");
    assert_eq!((rig.view().get_title().as_str(), rig.view().get_empty().as_str(), rig.view().get_error().as_str()), ("Birch", WAITING, ""));
    // Once the library copy arrives, the waiting page fills with all of Birch's songs and biography.
    rig.ctl.load_library();
    rig.lets_go();
    assert_eq!((rig.rows(), rig.view().get_title().as_str(), rig.view().get_meta().as_str(), rig.view().get_about().as_str()), (2, "Birch", "2 songs", "From the coast."));
}

/// PERFORMER-OFFLINE (OL5). Offline, a performer with two songs on others' albums (one downloaded)
/// shows both rows with Play enabled, and Play plays the downloaded one. Guard: an artist who owns
/// albums still shows their Albums shelf with no song rows on the artist page.
#[test]
fn performer_without_an_album_opens_and_plays_offline_from_library_and_downloads() {
    let rig = Rig::held("performer-offline-page", 0);
    let comp = |number: usize| Song {
        album: "Comp".into(),
        album_id: "comp".into(),
        artist_id: "various".into(),
        album_artists: vec![Credit { id: "various".into(), name: "Various Artists".into(), ..Default::default() }],
        ..guests(number)
    };
    let own = |number: usize| Song {
        album_artists: vec![Credit { id: "acacia".into(), name: "Acacia".into(), ..Default::default() }],
        ..song(number)
    };
    let (birch_a, birch_b) = (comp(14), comp(15));
    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library {
        songs: vec![own(1), own(2), birch_a, birch_b.clone()],
        ..Default::default()
    })));
    rig.ctl.downloads.borrow_mut().add(crate::downloads::Entry {
        song: birch_b,
        file: "tide15.flac".into(),
        bytes: 5,
        at: 1,
    });
    rig.ctl.set_offline_mode(true);
    rig.ctl.navigate(Route::Artist("birch".into()));
    rig.events.rest(&rig.ctl);
    assert!(rig.ctl.page.borrow().local);
    assert_eq!((rig.rows(), rig.view().get_can_play(), rig.view().get_title().as_str(), rig.view().get_meta().as_str()), (2, true, "Birch", "2 songs"));
    rig.ctl.play_page(true);
    let queue = || rig.ctl.playback.borrow().queue.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
    assert_eq!(queue(), ["s15"], "Play plays only the downloaded song offline");
    // Guard: an artist who owns albums keeps their Albums shelf and no song rows, as before.
    rig.ctl.navigate(Route::Artist("acacia".into()));
    rig.events.rest(&rig.ctl);
    assert!(rig.ctl.page.borrow().local);
    assert_eq!((rig.rows(), rig.view().get_can_play(), rig.view().get_title().as_str()), (0, true, "Acacia"));
    assert!(rig.ctl.page.borrow().shelves.iter().any(|shelf| shelf.title == "Albums"));
}

/// PERFORMER-OFFLINE (OL5). In Offline mode, right-click Play on a performer without an album, an
/// artist with albums, or an album plays their downloaded songs from the library copy and downloads.
#[test]
fn right_click_play_on_an_artist_or_album_plays_downloaded_songs_while_offline() {
    let rig = Rig::held("performer-offline-menu", 0);
    let comp = |number: usize| Song {
        album: "Comp".into(),
        album_id: "comp".into(),
        artist_id: "various".into(),
        album_artists: vec![Credit { id: "various".into(), name: "Various Artists".into(), ..Default::default() }],
        ..guests(number)
    };
    let (birch_a, birch_b) = (comp(14), comp(15));
    let (acacia_a, acacia_b) = (song(1), song(2));
    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library {
        songs: vec![acacia_a, acacia_b.clone(), birch_a, birch_b.clone()],
        ..Default::default()
    })));
    rig.ctl.downloads.borrow_mut().add(crate::downloads::Entry {
        song: birch_b,
        file: "tide15.flac".into(),
        bytes: 5,
        at: 1,
    });
    rig.ctl.downloads.borrow_mut().add(crate::downloads::Entry {
        song: acacia_b,
        file: "tide02.flac".into(),
        bytes: 5,
        at: 1,
    });
    rig.ctl.set_offline_mode(true);
    let said = || rig.ctl.ui.global::<ui::Toast>().get_text().to_string();
    let queue = || rig.ctl.playback.borrow().queue.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
    let press = |kind: ui::CardKind, id: &str, title: &str| {
        rig.ctl.toast("");
        rig.ctl.open_card_menu(&ui::Card { kind, id: id.into(), title: title.into(), ..Default::default() }, 0., 0.);
        rig.ctl.menu_activated("play");
    };
    let offline = "Can't reach the server. Offline mode is on.";
    // Performer without an album: plays the one downloaded song.
    press(ui::CardKind::Artist, "birch", "Birch");
    rig.until("birch played", || queue() == ["s15"] || said() == offline);
    assert_eq!(queue(), ["s15"], "{}", said());
    // Artist with an album: plays their downloaded song.
    press(ui::CardKind::Artist, "acacia", "Acacia");
    rig.until("acacia played", || queue() == ["s2"] || said() == offline);
    assert_eq!(queue(), ["s2"], "{}", said());
    // Album card: plays its downloaded song.
    press(ui::CardKind::Album, "comp", "Comp");
    rig.until("comp played", || queue() == ["s15"] || said() == offline);
    assert_eq!(queue(), ["s15"], "{}", said());
    // Artist with nothing on this PC: still reports offline and leaves queue intact.
    press(ui::CardKind::Artist, "cedar", "Cedar");
    rig.until("cedar offline", || said() == offline);
    assert_eq!((said().as_str(), queue()), (offline, vec!["s15".to_string()]));
}

/// PERFORMER-OFFLINE (OL5). With the server away (not manual Offline mode), right-click Play on a
/// performer falls back to local songs, notes the server is unreachable, and plays what is downloaded.
#[test]
fn right_click_play_on_a_performer_falls_back_to_downloads_when_server_is_away() {
    let rig = Rig::held("performer-away-menu", 0);
    let comp = |number: usize| Song {
        album: "Comp".into(),
        album_id: "comp".into(),
        artist_id: "various".into(),
        album_artists: vec![Credit { id: "various".into(), name: "Various Artists".into(), ..Default::default() }],
        ..guests(number)
    };
    let (birch_a, birch_b) = (comp(14), comp(15));
    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library {
        songs: vec![birch_a, birch_b.clone()],
        ..Default::default()
    })));
    rig.ctl.downloads.borrow_mut().add(crate::downloads::Entry {
        song: birch_b,
        file: "tide15.flac".into(),
        bytes: 5,
        at: 1,
    });
    rig.shelf.lock().unwrap().drops = true;
    let said = || rig.ctl.ui.global::<ui::Toast>().get_text().to_string();
    let queue = || rig.ctl.playback.borrow().queue.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
    rig.ctl.toast("");
    rig.ctl.open_card_menu(&ui::Card { kind: ui::CardKind::Artist, id: "birch".into(), title: "Birch".into(), ..Default::default() }, 0., 0.);
    rig.ctl.menu_activated("play");
    rig.until("birch played while server away", || queue() == ["s15"] || said().starts_with("Can't reach the server."));
    assert_eq!(queue(), ["s15"], "{}", said());
    assert!(rig.ctl.unreachable.get(), "network failure noted the server is unreachable");
}

struct KeptArtistRig {
    ctl: Rc<Controller>,
    folder: PathBuf,
    events: test_loop::Loop,
    asked: Arc<std::sync::atomic::AtomicUsize>,
    _scene: crate::asks::scene::Scene,
}

impl Drop for KeptArtistRig {
    fn drop(&mut self) {
        self.ctl.release_test_window();
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

impl KeptArtistRig {
    fn open(name: &str) -> Self {
        let rig = Self::start(name, true);
        assert!(rig.ctl.page.borrow().shelves.iter().any(|shelf| shelf.title == crate::pages::NOT_HERE));
        rig
    }

    fn open_before_requests(name: &str) -> Self {
        let rig = Self::start(name, false);
        assert!(rig.ctl.page.borrow().beyond.is_none());
        assert!(!rig.ctl.page.borrow().shelves.iter().any(|shelf| shelf.title == crate::pages::NOT_HERE));
        rig
    }

    fn start(name: &str, with_requests: bool) -> Self {
        use crate::asks::scene::{self, Answer, Call};
        use nexus_core::nexus::asks::State;
        let events = test_loop::take();
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = asked.clone();
        let scene = scene::server(move |call| match call {
            Call::Artist { .. } => Answer::Artist {
                artist: scene::artist(1, "Acacia"),
                albums: vec![scene::album(9, "Still away")],
                beside: Default::default(),
            },
            Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
            Call::Ask { what, .. } => {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Answer::Row { row: scene::row(1, what, State::Asked) }
            }
            other => panic!("{other:?}"),
        });
        if !with_requests {
            scene::end(true);
        }
        let server = fake::server(|target, _, stream| {
            let reply = match target.split('?').next().unwrap() {
                "/rest/getArtist" => r#""artist":{"id":"acacia","name":"Acacia","album":[{"id":"harbour","name":"Harbour","artist":"Acacia","artistId":"acacia"}]}"#,
                "/rest/getArtistInfo2" => r#""artistInfo2":{"biography":"From the coast.","musicBrainzId":"a5000000-0000-4000-a000-000000000001"}"#,
                "/rest/getTopSongs" => r#""topSongs":{"song":[{"id":"s1","title":"Leaves","artistId":"acacia","artist":"Acacia"}]}"#,
                "/rest/getAlbumList2" => r#""albumList2":{"album":[]}"#,
                _ => "",
            };
            fake::ok(stream, reply);
        });
        let folder = std::env::temp_dir().join(config::temp_for(Path::new(name)));
        let ctl = Controller::test_window(Paths::in_dir(&folder));
        ctl.set_test_client(Client::new(&server, "fixture", "fixture"));
        ctl.asking_changed();
        ctl.navigate(Route::Artist("acacia".into()));
        let rig = Self { ctl, folder, events, asked, _scene: scene };
        rig.drain();
        assert_eq!((rig.view().get_about().as_str(), rig.rows()), ("From the coast.", 1));
        rig
    }

    fn drain(&self) {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            assert!(Instant::now() < end, "never came to rest");
            let idle = self.ctl.requests_pool.idle() && self.ctl.api_pool.idle();
            match self.events.jobs.try_recv() {
                Ok(job) => job(),
                Err(_) if idle => return,
                Err(_) => if let Ok(job) = self.events.jobs.recv_timeout(Duration::from_millis(10)) { job() },
            }
        }
    }

    fn view(&self) -> ui::View<'_> {
        self.ctl.ui.global::<ui::View>()
    }

    fn rows(&self) -> usize {
        self.ctl.tracks_model.row_count()
    }
}

/// OL2. A kept artist page (with biography, popular songs, and outside shelf) stays kept when
/// going offline, and opening it offline still shows its biography and popular songs while
/// refusing to send requests.
#[test]
fn a_kept_artist_page_stays_kept_when_going_offline_and_opening_it_offline() {
    let rig = KeptArtistRig::open("kept-artist-offline");
    rig.ctl.navigate(Route::Home);
    rig.drain();
    // Go offline (without wiping artist pages).
    crate::asks::scene::end(true);
    rig.ctl.set_offline_mode(true);
    rig.ctl.asking_changed();
    rig.ctl.navigate(Route::Artist("acacia".into()));
    rig.drain();
    assert_eq!((rig.view().get_about().as_str(), rig.rows()), ("From the coast.", 1));
    // Request button must not send anything while offline.
    rig.ctl.ask_for_album_card(crate::asks::scene::mbid(9).as_str());
    rig.drain();
    assert_eq!(rig.asked.load(std::sync::atomic::Ordering::SeqCst), 0);
}

/// OL2. A kept artist page's request buttons must not be pressable under an old connection number.
#[test]
fn a_kept_artist_page_refuses_requests_under_an_old_connection_number() {
    let rig = KeptArtistRig::open("kept-artist-old-conn");
    {
        let mut page = rig.ctl.page.borrow_mut();
        page.request_connection = 5;
        if let Some(beyond) = page.beyond.as_mut() {
            beyond.connection = 5;
        }
    }
    rig.ctl.ask_for_album_card(crate::asks::scene::mbid(9).as_str());
    let what = nexus_core::nexus::asks::What::Album(crate::asks::scene::album(9, "Still away").album);
    rig.ctl.outside_menu_chosen("ask", 5, &what, None);
    rig.drain();
    assert_eq!(rig.asked.load(std::sync::atomic::Ordering::SeqCst), 0, "stale connection number must not send requests");
}

/// OL2. Going offline and back online for the same account keeps the artist page in memory and on
/// disk, rebinds its request connection to the new active number, and its request button works.
#[test]
fn a_kept_artist_page_survives_offline_and_online_for_the_same_account_and_its_request_button_works() {
    let rig = KeptArtistRig::open("kept-artist-off-on");
    let key = Route::Artist("acacia".into()).cache_key();
    let disk = rig.ctl.pages_dir().unwrap().join(super::file_name(&key));
    assert!(rig.ctl.cache.borrow().contains_key(&key) && disk.exists());
    // Go offline: kept in memory and on disk; button refuses.
    crate::asks::scene::end(true);
    rig.ctl.set_offline_mode(true);
    rig.ctl.requests_changed(crate::requests::Change::Redraw);
    rig.drain();
    assert!(rig.ctl.cache.borrow().contains_key(&key) && disk.exists());
    rig.ctl.navigate(Route::Artist("acacia".into()));
    rig.drain();
    assert_eq!((rig.view().get_about().as_str(), rig.rows()), ("From the coast.", 1));
    rig.ctl.ask_for_album_card(crate::asks::scene::mbid(9).as_str());
    rig.drain();
    assert_eq!(rig.asked.load(std::sync::atomic::Ordering::SeqCst), 0);
    // Back online for the same account under a NEW connection number (9): kept, rebound, and works.
    crate::asks::scene::resume(9);
    rig.ctl.set_offline_mode(false);
    rig.ctl.requests_changed(crate::requests::Change::Redraw);
    rig.drain();
    assert!(rig.ctl.cache.borrow().contains_key(&key) && disk.exists());
    assert_eq!(rig.ctl.page.borrow().request_connection, 9);
    assert_eq!(rig.ctl.page.borrow().beyond.as_ref().map(|b| b.connection), Some(9));
    rig.ctl.ask_for_album_card(crate::asks::scene::mbid(9).as_str());
    rig.drain();
    assert_eq!(rig.asked.load(std::sync::atomic::Ordering::SeqCst), 1, "request button works under the new connection");
}

/// OL2 guards: when Requests is switched off by the admin (or another account settles), kept artist
/// pages are wiped from memory and disk and the open artist page has no "Not in your library" shelf.
#[test]
fn kept_artist_pages_are_wiped_when_requests_is_switched_off_or_another_account_settles() {
    let rig = KeptArtistRig::open("kept-artist-guards");
    let key = Route::Artist("acacia".into()).cache_key();
    let disk = rig.ctl.pages_dir().unwrap().join(super::file_name(&key));
    assert!(rig.ctl.cache.borrow().contains_key(&key) && disk.exists());
    // Guard 1: admin switches Requests off (connection ends + Wipe).
    crate::asks::scene::end(true);
    rig.ctl.requests_changed(crate::requests::Change::Wipe);
    rig.drain();
    assert!(!rig.ctl.page.borrow().shelves.iter().any(|shelf| shelf.title == crate::pages::NOT_HERE), "no outside shelf after Requests off");
    assert_eq!((rig.view().get_about().as_str(), rig.rows()), ("From the coast.", 1));
    // Guard 2: across a start (`FirstSettled`), matching the remembered setting keeps the page,
    // while differing from it wipes memory and disk.
    let who = crate::asks::scene::who();
    let folder = config::person_folder(&who.backend.to_hex(), who.account.get());
    rig.ctl.settings.borrow_mut().requests_account = folder.clone();
    assert!(rig.ctl.cache.borrow().contains_key(&key) && disk.exists());
    rig.ctl.requests_changed(crate::requests::Change::FirstSettled(crate::requests::Settled {
        backend: who.backend,
        account: who.account,
        on: true,
    }));
    rig.drain();
    assert!(rig.ctl.cache.borrow().contains_key(&key) && disk.exists(), "same settled On across start keeps page");
    // Now admin turned it off while app was closed: FirstSettled(off) vs remembered On -> wipes.
    rig.ctl.navigate(Route::Home);
    rig.drain();
    rig.ctl.requests_changed(crate::requests::Change::FirstSettled(crate::requests::Settled {
        backend: who.backend,
        account: who.account,
        on: false,
    }));
    rig.drain();
    assert!(!rig.ctl.cache.borrow().contains_key(&key) && !disk.exists(), "flipped off across start wipes memory and disk");
}

/// OL2 (O10 MUST 1). An artist opened while Requests is unavailable has no "Not in your library"
/// shelf (`beyond: None`). When Requests returns unchanged (`Redraw`), the open artist reloads its
/// shelf and its "+" button works, while other artist pages without `beyond` are dropped from
/// memory only (not disk).
#[test]
fn an_artist_opened_before_requests_returns_gets_its_shelf_on_redraw() {
    let rig = KeptArtistRig::open_before_requests("kept-artist-must1-redraw");
    let other_key = Route::Artist("birch".into()).cache_key();
    let other_disk = rig.ctl.pages_dir().unwrap().join(super::file_name(&other_key));
    let other_page = PageData { title: "Birch".into(), about: "Kept on disk.".into(), ..Default::default() };
    super::store_page(&other_disk, &other_page);
    rig.ctl.remember(&other_key, Instant::now(), other_page);
    assert!(rig.ctl.cache.borrow().contains_key(&other_key) && other_disk.exists());

    crate::asks::scene::resume(9);
    rig.ctl.requests_changed(crate::requests::Change::Redraw);
    rig.drain();

    assert!(!rig.ctl.cache.borrow().contains_key(&other_key), "artist page without beyond is dropped from memory");
    assert!(other_disk.exists(), "disk copy is not wiped");
    assert!(rig.ctl.page.borrow().shelves.iter().any(|shelf| shelf.title == crate::pages::NOT_HERE), "shelf returns without leaving the page");
    rig.ctl.ask_for_album_card(crate::asks::scene::mbid(9).as_str());
    rig.drain();
    assert_eq!(rig.asked.load(std::sync::atomic::Ordering::SeqCst), 1, "request button works under the new connection");
}

/// OL2 (O10 MUST 1). Same as above when Requests settles unchanged across a start (`FirstSettled`
/// matching the remembered `requests_account`).
#[test]
fn an_artist_opened_before_requests_settles_gets_its_shelf_on_matching_first_settled() {
    let rig = KeptArtistRig::open_before_requests("kept-artist-must1-first-settled");
    let who = crate::asks::scene::who();
    rig.ctl.settings.borrow_mut().requests_account = config::person_folder(&who.backend.to_hex(), who.account.get());

    crate::asks::scene::resume(9);
    rig.ctl.requests_changed(crate::requests::Change::FirstSettled(crate::requests::Settled {
        backend: who.backend,
        account: who.account,
        on: true,
    }));
    rig.drain();

    assert!(rig.ctl.page.borrow().shelves.iter().any(|shelf| shelf.title == crate::pages::NOT_HERE), "shelf appears once Requests settles");
    rig.ctl.ask_for_album_card(crate::asks::scene::mbid(9).as_str());
    rig.drain();
    assert_eq!(rig.asked.load(std::sync::atomic::Ordering::SeqCst), 1, "request button works under the settled connection");
}

/// OL1 (a). A search page that found nothing in the current copy shows a newly arrived song as
/// soon as a newer copy of the library is put in place.
#[test]
fn a_search_page_with_no_match_shows_a_newly_arrived_song_when_a_new_copy_comes() {
    let rig = Rig::held("search-newly-come", 2);
    rig.ctl.load_library();
    rig.lets_go();
    rig.ctl.navigate(Route::Search("Lantern".into()));
    rig.events.rest(&rig.ctl);
    assert_eq!(rig.rows(), 0);
    assert!(rig.view().get_empty().contains("Lantern"));

    rig.shelf.lock().unwrap().songs.push(Song { title: "Lantern".into(), ..song(99) });
    rig.ctl.library_wanted();
    rig.events.rest(&rig.ctl);
    assert_eq!(rig.rows(), 1);
    assert_eq!(rig.ctl.page.borrow().songs[0].title, "Lantern");
    assert_eq!(rig.view().get_empty().as_str(), "");
}

/// OL1 (Enter on the same words). Submitting the same search words again looks them up in a newer
/// copy of the library when one is in place.
#[test]
fn pressing_enter_on_the_same_search_words_looks_up_in_a_newer_copy() {
    let rig = Rig::held("search-enter-same", 2);
    rig.ctl.wire();
    rig.ctl.load_library();
    rig.lets_go();
    rig.ctl.navigate(Route::Search("Lantern".into()));
    rig.events.rest(&rig.ctl);
    assert_eq!(rig.rows(), 0);

    let arrived = Song { title: "Lantern".into(), ..song(99) };
    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library {
        songs: vec![song(1), song(2), arrived],
        ..Default::default()
    })));
    rig.ctl.ui.global::<ui::App>().invoke_search("Lantern".into());
    rig.events.rest(&rig.ctl);
    assert_eq!(rig.rows(), 1);
    assert_eq!(rig.ctl.page.borrow().songs[0].title, "Lantern");
    assert_eq!(rig.view().get_empty().as_str(), "");
}

/// OL1 (b). Before the first copy of the library arrives, a search asks the server (which forgives
/// no typing mistakes). Once the copy arrives, the open search page looks its words up in the copy
/// and shows the misspelt song.
#[test]
fn a_misspelt_search_before_the_first_copy_fills_once_the_copy_arrives() {
    let rig = Rig::held("search-misspelt-first-copy", 2);
    rig.shelf.lock().unwrap().songs.push(Song { title: "Lantern".into(), ..song(99) });
    rig.ctl.load_library();
    rig.wait_in_search();

    rig.ctl.navigate(Route::Search("Lantrn".into()));
    rig.until("server search finished", || !rig.view().get_loading() && rig.view().get_empty().contains("Lantrn"));
    assert_eq!(rig.rows(), 0);
    assert!(crate::search::current().is_none());
    assert_eq!(rig.shelf.lock().unwrap().searches, 1, "server was asked once while there was no copy");

    rig.lets_go();
    assert_eq!(rig.rows(), 1);
    assert_eq!(rig.ctl.page.borrow().songs[0].title, "Lantern");
    assert_eq!(rig.view().get_empty().as_str(), "");
    assert_eq!(rig.shelf.lock().unwrap().searches, 1, "filling from the copy does not ask the server again");
}

/// OL1 (c). Guard: the same copy again asks for nothing, and offers from beyond the library stay
/// both on the same copy and when a newer copy brings a library match.
#[test]
fn the_same_copy_asks_for_nothing_and_offers_from_beyond_the_library_stay() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use crate::asks::scene::{Answer, Call};

    let rig = Rig::held("search-guard-same-copy", 2);
    rig.ctl.wire();
    let finds = Arc::new(AtomicUsize::new(0));
    let finds_for_server = finds.clone();
    let _scene = crate::asks::scene::server(move |call| match call {
        Call::Find { .. } => {
            finds_for_server.fetch_add(1, Ordering::Relaxed);
            Answer::Found {
                looked: true,
                songs: Vec::new(),
                albums: vec![crate::asks::scene::album(9, "Harbour Moon")],
                artists: Vec::new(),
            }
        }
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        other => panic!("unexpected asks call: {other:?}"),
    });
    rig.ctl.asking_changed();
    rig.ctl.load_library();
    rig.lets_go();

    rig.ctl.navigate(Route::Search("Lantern".into()));
    rig.events.rest(&rig.ctl);
    let has_offer = || {
        let want = crate::asks::scene::mbid(9);
        rig.ctl.page.borrow().tail.iter().flat_map(|shelf| &shelf.cards).any(|card| card.id == want.as_str())
    };
    assert_eq!((rig.rows(), finds.load(Ordering::Relaxed), rig.shelf.lock().unwrap().searches), (0, 1, 0));
    assert!(has_offer(), "offer from beyond the library is shown");

    // Same copy again (periodic library check with no change, and Enter on the same words):
    // asks for nothing and keeps scroll and offers intact.
    rig.view().set_scroll_y(42.0);
    rig.ctl.library_wanted();
    rig.events.rest(&rig.ctl);
    rig.ctl.ui.global::<ui::App>().invoke_search("Lantern".into());
    rig.events.rest(&rig.ctl);
    assert_eq!((rig.rows(), finds.load(Ordering::Relaxed), rig.shelf.lock().unwrap().searches), (0, 1, 0));
    assert_eq!(rig.view().get_scroll_y(), 42.0);
    assert!(has_offer());

    // A newer copy with only an unrelated song does not redraw or ask beyond the library.
    rig.shelf.lock().unwrap().songs.push(Song { title: "Anchor".into(), ..song(98) });
    rig.ctl.library_wanted();
    rig.events.rest(&rig.ctl);
    assert_eq!((rig.rows(), finds.load(Ordering::Relaxed), rig.shelf.lock().unwrap().searches), (0, 1, 0));
    assert_eq!(rig.view().get_scroll_y(), 42.0);
    assert!(has_offer());

    // A newer copy with the searched song shows its row while keeping offers from beyond.
    rig.shelf.lock().unwrap().songs.push(Song { title: "Lantern".into(), ..song(99) });
    rig.ctl.library_wanted();
    rig.events.rest(&rig.ctl);
    assert_eq!((rig.rows(), finds.load(Ordering::Relaxed), rig.shelf.lock().unwrap().searches), (1, 1, 0));
    assert_eq!(rig.ctl.page.borrow().songs[0].title, "Lantern");
    assert_eq!(rig.view().get_scroll_y(), 42.0);
    assert!(has_offer(), "offers from beyond the library must stay when a library song arrives");

    // And the same newer copy again asks for nothing.
    rig.ctl.library_wanted();
    rig.events.rest(&rig.ctl);
    assert_eq!((rig.rows(), finds.load(Ordering::Relaxed), rig.shelf.lock().unwrap().searches), (1, 1, 0));
    assert!(has_offer());
}

/// BA2: pressing "+" on a kept artist shelf under an old connection number shows the out-of-date
/// toast and refreshes the page instead of failing silently; pressing again after refresh succeeds.
#[test]
fn stale_shelf_plus_toasts_and_refreshes_the_page() {
    let expected = "This page was out of date. Try again in a moment.";
    let rig = KeptArtistRig::open("ba2-stale-plus");
    {
        let mut page = rig.ctl.page.borrow_mut();
        page.request_connection = 5;
        if let Some(beyond) = page.beyond.as_mut() {
            beyond.connection = 5;
        }
    }
    rig.ctl.toast("");
    rig.ctl.ask_for_album_card(crate::asks::scene::mbid(9).as_str());
    assert_eq!(rig.ctl.ui.global::<ui::Toast>().get_text().as_str(), expected, "pressing + on stale shelf must say the page was out of date");
    rig.drain();
    assert_eq!(rig.asked.load(std::sync::atomic::Ordering::SeqCst), 0, "stale press must not send a request");
    assert_eq!(rig.ctl.page.borrow().request_connection, crate::asks::scene::ON, "page refreshed to active connection");
    // Pressing + again after the refresh succeeds.
    rig.ctl.ask_for_album_card(crate::asks::scene::mbid(9).as_str());
    rig.drain();
    assert_eq!(rig.asked.load(std::sync::atomic::Ordering::SeqCst), 1, "pressing + after refresh sends the request");
}

/// BA2: pressing "Request all" on an outside artist page under an old connection number shows the
/// out-of-date toast and refreshes the page instead of failing silently; pressing again opens the prompt.
#[test]
fn stale_request_all_toasts_and_refreshes_the_page() {
    let expected = "This page was out of date. Try again in a moment.";
    let rig = KeptArtistRig::open("ba2-stale-request-all");
    rig.ctl.navigate(Route::OutsideArtist(crate::asks::scene::mbid(1).as_str().into()));
    rig.drain();
    {
        let mut page = rig.ctl.page.borrow_mut();
        page.request_connection = 5;
        if let Some(beyond) = page.beyond.as_mut() {
            beyond.connection = 5;
        }
    }
    rig.ctl.toast("");
    rig.ctl.prompt_request_all();
    assert_eq!(rig.ctl.ui.global::<ui::Toast>().get_text().as_str(), expected, "pressing Request all on stale page must say it was out of date");
    assert!(rig.ctl.prompt.borrow().is_none(), "stale Request all must not open a prompt");
    rig.drain();
    assert_eq!(rig.ctl.page.borrow().request_connection, crate::asks::scene::ON, "outside artist page refreshed to active connection");
    // Pressing Request all again after the refresh opens the prompt.
    rig.ctl.prompt_request_all();
    assert!(rig.ctl.prompt.borrow().is_some(), "pressing Request all after refresh opens the prompt");
}

/// BA12: choosing "Request" from the right-click menu on a stale kept shelf shows the out-of-date
/// toast, asks nothing, and refreshes the page; choosing it again after refresh asks once.
#[test]
fn stale_menu_request_toasts_and_refreshes_the_page() {
    let expected = "This page was out of date. Try again in a moment.";
    let rig = KeptArtistRig::open("ba12-stale-menu-ask");
    {
        let mut page = rig.ctl.page.borrow_mut();
        page.request_connection = 5;
        if let Some(beyond) = page.beyond.as_mut() {
            beyond.connection = 5;
        }
    }
    rig.ctl.toast("");
    rig.ctl.open_outside_card_menu(crate::asks::scene::mbid(9).as_str(), 0., 0.);
    rig.ctl.menu_activated("ask");
    assert_eq!(rig.ctl.ui.global::<ui::Toast>().get_text().as_str(), expected, "right-click Request on stale shelf must say the page was out of date");
    rig.drain();
    assert_eq!(rig.asked.load(std::sync::atomic::Ordering::SeqCst), 0, "stale menu Request must not ask");
    assert_eq!(rig.ctl.page.borrow().request_connection, crate::asks::scene::ON, "page refreshed to active connection");
    // Opening the menu again after the refresh and choosing Request asks once.
    rig.ctl.open_outside_card_menu(crate::asks::scene::mbid(9).as_str(), 0., 0.);
    rig.ctl.menu_activated("ask");
    rig.drain();
    assert_eq!(rig.asked.load(std::sync::atomic::Ordering::SeqCst), 1, "menu Request after refresh asks once");
}

/// BA12: choosing "Request the whole album" from the right-click menu under an old connection
/// number shows the out-of-date toast, asks nothing, and refreshes the page; choosing it again
/// under the refreshed connection asks once for the whole album.
#[test]
fn stale_menu_request_whole_album_toasts_and_refreshes_the_page() {
    let expected = "This page was out of date. Try again in a moment.";
    let rig = KeptArtistRig::open("ba12-stale-menu-ask-album");
    {
        let mut page = rig.ctl.page.borrow_mut();
        page.request_connection = 5;
        if let Some(beyond) = page.beyond.as_mut() {
            beyond.connection = 5;
        }
    }
    let what = nexus_core::nexus::asks::What::Song(crate::asks::scene::song(8, "Slow Rain"));
    rig.ctl.toast("");
    rig.ctl.outside_menu_chosen("ask-album", 5, &what, None);
    assert_eq!(rig.ctl.ui.global::<ui::Toast>().get_text().as_str(), expected, "right-click Request the whole album on stale page must say it was out of date");
    assert!(rig.ctl.prompt.borrow().is_none(), "stale ask-album opens no prompt");
    rig.drain();
    assert_eq!(rig.asked.load(std::sync::atomic::Ordering::SeqCst), 0, "stale ask-album must not ask");
    assert_eq!(rig.ctl.page.borrow().request_connection, crate::asks::scene::ON, "page refreshed to active connection");
    // Choosing Request the whole album under the refreshed connection asks once.
    let refreshed = rig.ctl.page.borrow().request_connection;
    rig.ctl.outside_menu_chosen("ask-album", refreshed, &what, None);
    rig.drain();
    assert_eq!(rig.asked.load(std::sync::atomic::Ordering::SeqCst), 1, "ask-album after refresh asks once");
}

/// OFFLINE-MENU-LATERS (Item 1, O10 LATER 4). Right-click Play on a kept playlist card while
/// offline (in memory or on disk only) plays its downloaded songs via `own_lists`'s kept copy;
/// online uses the server, and a never-kept playlist still reports offline.
#[test]
fn right_click_play_on_a_playlist_plays_kept_copy_while_offline() {
    let rig = Rig::held("playlist-offline-menu", 0);
    let (s1, s2, s3) = (song(1), song(2), song(3));
    rig.shelf.lock().unwrap().playlist = vec![s3];
    rig.ctl.downloads.borrow_mut().add(crate::downloads::Entry {
        song: s2.clone(),
        file: "tide02.flac".into(),
        bytes: 5,
        at: 1,
    });
    let kept = PageData { title: "Road".into(), songs: vec![s1, s2], ..Default::default() };
    let key = "playlist:p1";
    let dir = rig.ctl.pages_dir().unwrap();
    super::store_page(&dir.join(super::file_name(key)), &kept);
    rig.ctl.remember(key, Instant::now(), kept);

    let said = || rig.ctl.ui.global::<ui::Toast>().get_text().to_string();
    let queue = || rig.ctl.playback.borrow().queue.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
    let press = |id: &str, name: &str| {
        rig.ctl.toast("");
        rig.ctl.open_card_menu(&ui::Card { kind: ui::CardKind::Playlist, id: id.into(), title: name.into(), ..Default::default() }, 0., 0.);
        rig.ctl.menu_activated("play");
    };
    let offline = "Can't reach the server. Offline mode is on.";

    // Guard: online uses the server's live playlist, not the stale kept copy.
    press("p1", "Road");
    rig.until("online playlist played", || queue() == ["s3"] || said() == offline);
    assert_eq!(queue(), ["s3"], "online must play the server's list");

    // Offline with kept playlist in memory: plays the one downloaded song.
    rig.ctl.set_offline_mode(true);
    press("p1", "Road");
    rig.until("offline memory playlist played", || queue() == ["s2"] || said() == offline);
    assert_eq!(queue(), ["s2"], "{}", said());

    // Offline with kept playlist on disk only (memory cache cleared): reads via own_lists disk pool.
    rig.ctl.cache.borrow_mut().clear();
    rig.ctl.playback.borrow_mut().queue.clear();
    press("p1", "Road");
    rig.until("offline disk playlist played", || queue() == ["s2"] || said() == offline);
    assert_eq!(queue(), ["s2"], "{}", said());

    // Guard: playlist never kept still reports offline and leaves the queue alone.
    press("p-never", "Never");
    rig.until("never-kept playlist offline", || said() == offline);
    assert_eq!((said().as_str(), queue()), (offline, vec!["s2".to_string()]));
}

/// OFFLINE-MENU-LATERS (Item 1, O10 LATER 4). With the server away (not manual Offline mode),
/// right-click Play on a kept playlist card (even on disk only) falls back to `own_lists`'s kept
/// copy, notes the server is unreachable, and plays what is downloaded.
#[test]
fn right_click_play_on_a_playlist_falls_back_to_kept_copy_when_server_is_away() {
    let rig = Rig::held("playlist-away-menu", 0);
    let (s1, s2) = (song(1), song(2));
    rig.ctl.downloads.borrow_mut().add(crate::downloads::Entry {
        song: s2.clone(),
        file: "tide02.flac".into(),
        bytes: 5,
        at: 1,
    });
    let kept = PageData { title: "Road".into(), songs: vec![s1, s2], ..Default::default() };
    let key = "playlist:p1";
    let dir = rig.ctl.pages_dir().unwrap();
    super::store_page(&dir.join(super::file_name(key)), &kept);
    rig.shelf.lock().unwrap().drops = true;

    let said = || rig.ctl.ui.global::<ui::Toast>().get_text().to_string();
    let queue = || rig.ctl.playback.borrow().queue.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
    let press = |id: &str, name: &str| {
        rig.ctl.toast("");
        rig.ctl.open_card_menu(&ui::Card { kind: ui::CardKind::Playlist, id: id.into(), title: name.into(), ..Default::default() }, 0., 0.);
        rig.ctl.menu_activated("play");
    };

    // Guard: never-kept playlist still reports network error and does not mark unreachable.
    press("p-never", "Never");
    rig.until("never-kept playlist away", || said().starts_with("Can't reach the server."));
    assert!(queue().is_empty(), "never-kept playlist must not queue anything");
    assert!(!rig.ctl.unreachable.get(), "no local fallback ran");

    // Kept playlist (on disk only): falls back through own_lists, plays s2, marks unreachable.
    press("p1", "Road");
    rig.until("away playlist played", || queue() == ["s2"] || said().starts_with("Can't reach the server."));
    assert_eq!(queue(), ["s2"], "{}", said());
    assert!(rig.ctl.unreachable.get(), "network failure noted the server is unreachable");
}

/// OFFLINE-MENU-LATERS (Item 2, O10 LATER 2). A proxy's HTTP 502 on a performer's page falls back
/// to the local copy and downloads, marks unreachable, and plays what is downloaded.
#[test]
fn performer_page_falls_back_to_downloads_on_gateway_502() {
    let rig = Rig::held("gateway-performer-page", 0);
    rig.ctl.client().unwrap().ping().unwrap();
    let comp = |number: usize| Song {
        album: "Comp".into(),
        album_id: "comp".into(),
        artist_id: "various".into(),
        album_artists: vec![Credit { id: "various".into(), name: "Various Artists".into(), ..Default::default() }],
        ..guests(number)
    };
    let (birch_a, birch_b) = (comp(14), comp(15));
    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library {
        songs: vec![birch_a, birch_b.clone()],
        ..Default::default()
    })));
    rig.ctl.downloads.borrow_mut().add(crate::downloads::Entry {
        song: birch_b,
        file: "tide15.flac".into(),
        bytes: 5,
        at: 1,
    });
    rig.shelf.lock().unwrap().http_status = Some(502);
    rig.ctl.navigate(Route::Artist("birch".into()));
    rig.until("performer page settled", || {
        !rig.view().get_loading() && (rig.rows() == 2 || !rig.view().get_error().is_empty())
    });
    assert_eq!((rig.rows(), rig.view().get_can_play(), rig.ctl.page.borrow().local), (2, true, true), "{}", rig.view().get_error());
    assert!(rig.ctl.unreachable.get(), "502 fallback noted the server is unreachable");
    rig.ctl.play_page(true);
    let queue: Vec<_> = rig.ctl.playback.borrow().queue.iter().map(|song| song.id.clone()).collect();
    assert_eq!(queue, ["s15"]);
}

/// OFFLINE-MENU-LATERS (Item 2, O10 LATER 2). A proxy's HTTP 502 on right-click Play for an artist
/// (`getArtist` returns 502) falls back to local songs and marks unreachable.
#[test]
fn right_click_play_on_an_artist_falls_back_on_gateway_502() {
    let rig = Rig::held("gateway-artist-menu", 0);
    rig.ctl.client().unwrap().ping().unwrap();
    let comp = |number: usize| Song {
        album: "Comp".into(),
        album_id: "comp".into(),
        artist_id: "various".into(),
        album_artists: vec![Credit { id: "various".into(), name: "Various Artists".into(), ..Default::default() }],
        ..guests(number)
    };
    let (birch_a, birch_b) = (comp(14), comp(15));
    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library {
        songs: vec![birch_a, birch_b.clone()],
        ..Default::default()
    })));
    rig.ctl.downloads.borrow_mut().add(crate::downloads::Entry {
        song: birch_b,
        file: "tide15.flac".into(),
        bytes: 5,
        at: 1,
    });
    rig.shelf.lock().unwrap().http_status = Some(502);
    let gateway = "Your music server isn't answering (HTTP status 502).";
    let said = || rig.ctl.ui.global::<ui::Toast>().get_text().to_string();
    let queue = || rig.ctl.playback.borrow().queue.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
    rig.ctl.toast("");
    rig.ctl.open_card_menu(&ui::Card { kind: ui::CardKind::Artist, id: "birch".into(), title: "Birch".into(), ..Default::default() }, 0., 0.);
    rig.ctl.menu_activated("play");
    rig.until("artist 502 played", || queue() == ["s15"] || said() == gateway);
    assert_eq!(queue(), ["s15"], "{}", said());
    assert!(rig.ctl.unreachable.get(), "502 fallback noted the server is unreachable");
}

/// OFFLINE-MENU-LATERS (Item 2, O10 LATER 2). A proxy's HTTP 502 while fetching an artist's album
/// (`getArtist` succeeds, `getAlbum` returns 502) falls back to local songs and marks unreachable.
#[test]
fn right_click_play_on_an_artist_album_falls_back_on_gateway_502() {
    let rig = Rig::held("gateway-artist-album-menu", 0);
    rig.ctl.client().unwrap().ping().unwrap();
    let (acacia_a, acacia_b) = (song(1), song(2));
    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library {
        songs: vec![acacia_a, acacia_b.clone()],
        ..Default::default()
    })));
    rig.ctl.downloads.borrow_mut().add(crate::downloads::Entry {
        song: acacia_b,
        file: "tide02.flac".into(),
        bytes: 5,
        at: 1,
    });
    rig.shelf.lock().unwrap().album_http_status = Some(502);
    let gateway = "Your music server isn't answering (HTTP status 502).";
    let said = || rig.ctl.ui.global::<ui::Toast>().get_text().to_string();
    let queue = || rig.ctl.playback.borrow().queue.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
    rig.ctl.toast("");
    rig.ctl.open_card_menu(&ui::Card { kind: ui::CardKind::Artist, id: "acacia".into(), title: "Acacia".into(), ..Default::default() }, 0., 0.);
    rig.ctl.menu_activated("play");
    rig.until("artist album 502 played", || queue() == ["s2"] || said() == gateway);
    assert_eq!(queue(), ["s2"], "{}", said());
    assert!(rig.ctl.unreachable.get(), "502 fallback on getAlbum noted the server is unreachable");
}

/// OFFLINE-MENU-LATERS (Item 2, O10 LATER 2). A proxy's HTTP 502 on right-click Play for an album
/// falls back to local songs and marks unreachable.
#[test]
fn right_click_play_on_an_album_falls_back_on_gateway_502() {
    let rig = Rig::held("gateway-album-menu", 0);
    rig.ctl.client().unwrap().ping().unwrap();
    let comp = |number: usize| Song {
        album: "Comp".into(),
        album_id: "comp".into(),
        artist_id: "various".into(),
        album_artists: vec![Credit { id: "various".into(), name: "Various Artists".into(), ..Default::default() }],
        ..guests(number)
    };
    let (birch_a, birch_b) = (comp(14), comp(15));
    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library {
        songs: vec![birch_a, birch_b.clone()],
        ..Default::default()
    })));
    rig.ctl.downloads.borrow_mut().add(crate::downloads::Entry {
        song: birch_b,
        file: "tide15.flac".into(),
        bytes: 5,
        at: 1,
    });
    rig.shelf.lock().unwrap().http_status = Some(502);
    let gateway = "Your music server isn't answering (HTTP status 502).";
    let said = || rig.ctl.ui.global::<ui::Toast>().get_text().to_string();
    let queue = || rig.ctl.playback.borrow().queue.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
    rig.ctl.toast("");
    rig.ctl.open_card_menu(&ui::Card { kind: ui::CardKind::Album, id: "comp".into(), title: "Comp".into(), ..Default::default() }, 0., 0.);
    rig.ctl.menu_activated("play");
    rig.until("album 502 played", || queue() == ["s15"] || said() == gateway);
    assert_eq!(queue(), ["s15"], "{}", said());
    assert!(rig.ctl.unreachable.get(), "502 fallback noted the server is unreachable");
}

/// OFFLINE-MENU-LATERS (Item 2, O10 LATER 2). A proxy's HTTP 502 on right-click Play for a kept
/// playlist falls back to `own_lists`'s kept copy and marks unreachable.
#[test]
fn right_click_play_on_a_playlist_falls_back_on_gateway_502() {
    let rig = Rig::held("gateway-playlist-menu", 0);
    rig.ctl.client().unwrap().ping().unwrap();
    let (s1, s2) = (song(1), song(2));
    rig.ctl.downloads.borrow_mut().add(crate::downloads::Entry {
        song: s2.clone(),
        file: "tide02.flac".into(),
        bytes: 5,
        at: 1,
    });
    let kept = PageData { title: "Road".into(), songs: vec![s1, s2], ..Default::default() };
    let key = "playlist:p1";
    let dir = rig.ctl.pages_dir().unwrap();
    super::store_page(&dir.join(super::file_name(key)), &kept);
    rig.shelf.lock().unwrap().http_status = Some(502);
    let gateway = "Your music server isn't answering (HTTP status 502).";
    let said = || rig.ctl.ui.global::<ui::Toast>().get_text().to_string();
    let queue = || rig.ctl.playback.borrow().queue.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
    rig.ctl.toast("");
    rig.ctl.open_card_menu(&ui::Card { kind: ui::CardKind::Playlist, id: "p1".into(), title: "Road".into(), ..Default::default() }, 0., 0.);
    rig.ctl.menu_activated("play");
    rig.until("playlist 502 played", || queue() == ["s2"] || said() == gateway);
    assert_eq!(queue(), ["s2"], "{}", said());
    assert!(rig.ctl.unreachable.get(), "502 fallback noted the server is unreachable");
}

fn setup_non_gateway_rig(name: &str) -> Rig {
    let rig = Rig::held(name, 0);
    rig.ctl.client().unwrap().ping().unwrap();
    let comp = |number: usize| Song {
        album: "Comp".into(),
        album_id: "comp".into(),
        artist_id: "various".into(),
        album_artists: vec![Credit { id: "various".into(), name: "Various Artists".into(), ..Default::default() }],
        ..guests(number)
    };
    let (birch_a, birch_b) = (comp(14), comp(15));
    let (s1, s2) = (song(1), song(2));
    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library {
        songs: vec![birch_a, birch_b.clone(), s1.clone(), s2.clone()],
        ..Default::default()
    })));
    rig.ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: birch_b, file: "tide15.flac".into(), bytes: 5, at: 1 });
    rig.ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: s2.clone(), file: "tide02.flac".into(), bytes: 5, at: 1 });
    let kept = PageData { title: "Road".into(), songs: vec![s1, s2], ..Default::default() };
    let key = "playlist:p1";
    let dir = rig.ctl.pages_dir().unwrap();
    super::store_page(&dir.join(super::file_name(key)), &kept);
    rig.ctl.remember(key, Instant::now(), kept);
    rig
}

fn assert_non_gateway_all_arms(name: &str, status: Option<u16>, code: Option<i64>, expected: &str) {
    let rig = setup_non_gateway_rig(name);
    {
        let mut shelf = rig.shelf.lock().unwrap();
        shelf.http_status = status;
        shelf.error_code = code;
    }
    let said = || rig.ctl.ui.global::<ui::Toast>().get_text().to_string();
    let queue = || rig.ctl.playback.borrow().queue.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
    for (kind, id, title) in [
        (ui::CardKind::Artist, "birch", "Birch"),
        (ui::CardKind::Album, "comp", "Comp"),
        (ui::CardKind::Playlist, "p1", "Road"),
    ] {
        rig.ctl.toast("");
        rig.ctl.open_card_menu(&ui::Card { kind, id: id.into(), title: title.into(), ..Default::default() }, 0., 0.);
        rig.ctl.menu_activated("play");
        rig.until("non-gateway menu error", || said() == expected || !queue().is_empty());
        assert_eq!(said(), expected, "{name} {id}");
        assert!(queue().is_empty(), "{name} {id} must not fall back");
        assert!(!rig.ctl.unreachable.get(), "{name} {id} must not mark unreachable");
    }
    rig.ctl.navigate(Route::Artist("birch".into()));
    rig.until("non-gateway artist page error", || !rig.view().get_loading() && !rig.view().get_error().is_empty());
    assert_eq!(rig.view().get_error().as_str(), expected, "{name} artist page");
    assert!(!rig.ctl.page.borrow().local && rig.rows() == 0, "{name} artist page must not fall back");
    assert!(!rig.ctl.unreachable.get(), "{name} artist page must not mark unreachable");
}

fn assert_wrong_password_menu_arm(name: &str, kind: ui::CardKind, id: &str, title: &str) {
    let rig = setup_non_gateway_rig(name);
    rig.shelf.lock().unwrap().error_code = Some(40);
    let said = || rig.ctl.ui.global::<ui::Toast>().get_text().to_string();
    let queue = || rig.ctl.playback.borrow().queue.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
    rig.ctl.toast("");
    rig.ctl.open_card_menu(&ui::Card { kind, id: id.into(), title: title.into(), ..Default::default() }, 0., 0.);
    rig.ctl.menu_activated("play");
    rig.until("refused menu error", || said() == crate::subsonic::REFUSED || !queue().is_empty());
    assert_eq!(said(), crate::subsonic::REFUSED, "{name}");
    assert!(queue().is_empty(), "{name} must not fall back on wrong password");
}

/// OFFLINE-MENU-LATERS (Item 2 guards). HTTP 4xx is NOT treated as "no answer" in any of the four fall-backs.
#[test]
fn non_gateway_errors_do_not_fall_back_to_local_copies() {
    assert_non_gateway_all_arms(
        "guard-403",
        Some(403),
        None,
        "That address didn't answer like a music server. Check the address (HTTP status 403).",
    );
}

/// OFFLINE-MENU-LATERS (Item 2 guard). Subsonic error code 50 is NOT treated as "no answer".
#[test]
fn subsonic_error_50_does_not_fall_back_to_local_copies() {
    assert_non_gateway_all_arms("guard-subsonic-50", None, Some(50), "This account isn't allowed to do that.");
}

/// OFFLINE-MENU-LATERS (Item 2 guard). Wrong password (code 40) does not fall back on artist menu.
#[test]
fn wrong_password_does_not_fall_back_on_artist_menu() {
    assert_wrong_password_menu_arm("guard-40-artist", ui::CardKind::Artist, "birch", "Birch");
}

/// OFFLINE-MENU-LATERS (Item 2 guard). Wrong password (code 40) does not fall back on album menu.
#[test]
fn wrong_password_does_not_fall_back_on_album_menu() {
    assert_wrong_password_menu_arm("guard-40-album", ui::CardKind::Album, "comp", "Comp");
}

/// OFFLINE-MENU-LATERS (Item 2 guard). Wrong password (code 40) does not fall back on playlist menu.
#[test]
fn wrong_password_does_not_fall_back_on_playlist_menu() {
    assert_wrong_password_menu_arm("guard-40-playlist", ui::CardKind::Playlist, "p1", "Road");
}

/// OFFLINE-MENU-LATERS (Item 2 guard). Wrong password (code 40) does not fall back on performer page.
#[test]
fn wrong_password_does_not_fall_back_on_performer_page() {
    let rig = setup_non_gateway_rig("guard-40-page");
    rig.shelf.lock().unwrap().error_code = Some(40);
    rig.ctl.navigate(Route::Artist("birch".into()));
    rig.until("refused artist page error", || !rig.view().get_loading() && !rig.view().get_error().is_empty());
    assert!(!rig.ctl.page.borrow().local && rig.rows() == 0, "wrong password artist page must not fall back");
}

const BT3_EXPECTED: [&str; 5] = ["s-new-1", "s-new-2", "s-new-3", "s-old-1", "s-old-2"];

fn seed_bt3_library(rig: &Rig) {
    let credit = |id: &str, name: &str| Credit { id: id.into(), name: name.into(), ..Default::default() };
    let album_song = |id: &str, title: &str, album_id: &str, album: &str, year: u32, disc: u32, track: u32| Song {
        id: id.into(),
        title: title.into(),
        album: album.into(),
        album_id: album_id.into(),
        year,
        disc_number: disc,
        track,
        artist: "Acacia".into(),
        artist_id: "acacia".into(),
        artists: vec![credit("acacia", "Acacia")],
        album_artists: vec![credit("acacia", "Acacia")],
        duration: 200,
        size: 1,
        ..Default::default()
    };
    let guest_song = Song {
        id: "s-guest".into(),
        title: "Aardvark".into(),
        album: "Guest Album".into(),
        album_id: "alb-other".into(),
        year: 2025,
        disc_number: 1,
        track: 1,
        artist: "Other, Acacia".into(),
        artist_id: "other".into(),
        artists: vec![credit("other", "Other"), credit("acacia", "Acacia")],
        album_artists: vec![credit("other", "Other")],
        duration: 200,
        size: 1,
        ..Default::default()
    };
    let comp_song = |id: &str, title: &str, track: u32| Song {
        id: id.into(),
        title: title.into(),
        album: "Comp".into(),
        album_id: "comp".into(),
        year: 2023,
        disc_number: 1,
        track,
        artist: "Birch".into(),
        artist_id: "various".into(),
        artists: vec![credit("birch", "Birch")],
        album_artists: vec![credit("various", "Various Artists")],
        duration: 200,
        size: 1,
        ..Default::default()
    };
    let songs = vec![
        // Newer album (2024): titles reverse track order so A-Z disagrees with disc/track order.
        album_song("s-new-1", "Zeta", "alb-new", "Zebra", 2024, 1, 1),
        album_song("s-new-2", "Beta", "alb-new", "Zebra", 2024, 1, 2),
        album_song("s-new-3", "Alpha", "alb-new", "Zebra", 2024, 2, 1),
        // Older album (2020).
        album_song("s-old-1", "Delta", "alb-old", "Harbour", 2020, 1, 1),
        album_song("s-old-2", "Gamma", "alb-old", "Harbour", 2020, 1, 2),
        // Guest appearance on another artist's newer album (title "Aardvark" would sort first A-Z).
        guest_song,
        // Performer without an album: credited songs stay A to Z (Alder before Willow).
        comp_song("s-birch-1", "Willow", 1),
        comp_song("s-birch-2", "Alder", 2),
    ];
    for (i, s) in songs.iter().enumerate() {
        rig.ctl.downloads.borrow_mut().add(crate::downloads::Entry {
            song: s.clone(),
            file: format!("bt3-{i}.flac").into(),
            bytes: 5,
            at: 1,
        });
    }
    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library {
        songs,
        ..Default::default()
    })));
}

/// OFFLINE-MENU-LATERS (Item 3, O10 BT3). Offline, right-click Play on an album artist queues their
/// own albums in the artist page's order (newest album first, disc/track/title within each album)
/// and excludes guest songs elsewhere; a performer with no albums keeps credited songs A to Z.
#[test]
fn right_click_play_on_an_album_artist_matches_artist_page_order_offline_and_away() {
    let rig = Rig::held("bt3-offline", 0);
    seed_bt3_library(&rig);
    rig.ctl.set_offline_mode(true);
    let queue = || rig.ctl.playback.borrow().queue.iter().map(|song| song.id.clone()).collect::<Vec<_>>();

    rig.ctl.navigate(Route::Artist("acacia".into()));
    rig.events.rest(&rig.ctl);
    assert!(rig.ctl.page.borrow().local);
    rig.ctl.play_page(true);
    rig.until("artist page played offline", || !queue().is_empty());
    let page_queue = queue();
    assert_eq!(page_queue, BT3_EXPECTED, "artist page plays newest album first in disc/track order without guest song");

    rig.ctl.playback.borrow_mut().queue.clear();
    rig.ctl.open_card_menu(&ui::Card { kind: ui::CardKind::Artist, id: "acacia".into(), title: "Acacia".into(), ..Default::default() }, 0., 0.);
    rig.ctl.menu_activated("play");
    rig.until("artist menu played offline", || !queue().is_empty());
    assert_eq!(queue(), page_queue, "right-click Play on album artist must match artist page queue");

    // Control: performer without an album keeps N5's credited A-Z order (Alder, Willow).
    rig.ctl.playback.borrow_mut().queue.clear();
    rig.ctl.open_card_menu(&ui::Card { kind: ui::CardKind::Artist, id: "birch".into(), title: "Birch".into(), ..Default::default() }, 0., 0.);
    rig.ctl.menu_activated("play");
    rig.until("performer menu played offline", || !queue().is_empty());
    assert_eq!(queue(), ["s-birch-2", "s-birch-1"], "performer without an album keeps credited A-Z order");
}

/// OFFLINE-MENU-LATERS (Item 3, O10 BT3). When the server falls away on `getArtist`, right-click
/// Play on an album artist falls back to the same artist-page album order without guest songs.
#[test]
fn right_click_play_on_an_album_artist_matches_page_order_when_get_artist_drops() {
    let rig = Rig::held("bt3-away-artist", 0);
    rig.ctl.client().unwrap().ping().unwrap();
    seed_bt3_library(&rig);
    rig.shelf.lock().unwrap().drops = true;
    let queue = || rig.ctl.playback.borrow().queue.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
    rig.ctl.open_card_menu(&ui::Card { kind: ui::CardKind::Artist, id: "acacia".into(), title: "Acacia".into(), ..Default::default() }, 0., 0.);
    rig.ctl.menu_activated("play");
    rig.until("artist away getArtist played", || !queue().is_empty());
    assert_eq!(queue(), BT3_EXPECTED, "getArtist failure falls back to artist page album order");
    assert!(rig.ctl.unreachable.get());
}

/// OFFLINE-MENU-LATERS (Item 3, O10 BT3). When `getArtist` succeeds and `getAlbum` fails with 502,
/// right-click Play on an album artist falls back to the same artist-page album order.
#[test]
fn right_click_play_on_an_album_artist_matches_page_order_when_get_album_502() {
    let rig = Rig::held("bt3-away-album", 0);
    rig.ctl.client().unwrap().ping().unwrap();
    seed_bt3_library(&rig);
    rig.shelf.lock().unwrap().album_http_status = Some(502);
    let queue = || rig.ctl.playback.borrow().queue.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
    rig.ctl.open_card_menu(&ui::Card { kind: ui::CardKind::Artist, id: "acacia".into(), title: "Acacia".into(), ..Default::default() }, 0., 0.);
    rig.ctl.menu_activated("play");
    rig.until("artist away getAlbum played", || !queue().is_empty());
    assert_eq!(queue(), BT3_EXPECTED, "getAlbum failure falls back to artist page album order");
    assert!(rig.ctl.unreachable.get());
}

struct FindGateState {
    in_find: usize,
    released: bool,
}

/// Deterministic hold/release hook for a call to a server (`Call::Find` first). Dropping it always releases the gate so a
/// failing assertion never leaves a worker parked.
struct FindGate {
    state: Arc<(Mutex<FindGateState>, std::sync::Condvar)>,
}

impl FindGate {
    fn wait_entered(&self, count: usize) {
        let (lock, cv) = &*self.state;
        let mut guard = lock.lock().unwrap();
        let end = Instant::now() + Duration::from_secs(20);
        while guard.in_find < count {
            let left = end.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "held call #{count} never arrived");
            let (g, _) = cv.wait_timeout(guard, left).unwrap();
            guard = g;
        }
    }

    fn release(&self) {
        let (lock, cv) = &*self.state;
        let mut guard = lock.lock().unwrap();
        guard.released = true;
        cv.notify_all();
    }
}

impl Drop for FindGate {
    fn drop(&mut self) {
        self.release();
    }
}

/// BA11 (SEARCH-STAYS, initial search). With matches on screen and `Call::Find` held, a newer
/// copy arrives and Enter shows the newly come song; when the held `Call::Find` lands, the newer
/// library rows stay on screen alongside the beyond-library offer.
#[test]
fn late_beyond_library_find_keeps_enter_refreshed_library_rows() {
    use crate::asks::scene::{Answer, Call};

    let rig = Rig::held("search-stays-show", 1);
    rig.shelf.lock().unwrap().songs.push(Song { title: "Lantern 1".into(), ..song(91) });
    rig.ctl.wire();

    let find_gate = Arc::new((Mutex::new(FindGateState { in_find: 0, released: false }), std::sync::Condvar::new()));
    let find_gate_server = find_gate.clone();
    let _scene = crate::asks::scene::server(move |call| match call {
        Call::Find { .. } => {
            let (lock, cv) = &*find_gate_server;
            let mut guard = lock.lock().unwrap();
            guard.in_find += 1;
            cv.notify_all();
            while !guard.released {
                guard = cv.wait(guard).unwrap();
            }
            Answer::Found {
                looked: true,
                songs: Vec::new(),
                albums: vec![crate::asks::scene::album(9, "Harbour Moon")],
                artists: Vec::new(),
            }
        }
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        other => panic!("unexpected asks call: {other:?}"),
    });
    let gate = FindGate { state: find_gate };

    rig.ctl.asking_changed();
    rig.ctl.load_library();
    rig.lets_go();
    let copy_1 = crate::search::numbered().unwrap().0;

    rig.ctl.navigate(Route::Search("Lantern".into()));
    gate.wait_entered(1);
    rig.until("first paint drew copy 1 match", || rig.rows() == 1 && !rig.view().get_loading());
    assert_eq!(rig.ctl.page.borrow().songs[0].title, "Lantern 1");
    assert_eq!(rig.ctl.search_whole.borrow().as_ref().unwrap().search_copy.number(), Some(copy_1));

    // A newer copy arrives while Call::Find is held: OL1 keeps rows still until Enter.
    rig.shelf.lock().unwrap().songs.push(Song { title: "Lantern 2".into(), ..song(92) });
    rig.ctl.library_wanted();
    rig.until("copy 2 loaded", || !rig.ctl.library_busy.get() && crate::search::numbered().is_some_and(|(n, _)| n > copy_1));
    let copy_2 = crate::search::numbered().unwrap().0;
    assert_eq!(rig.rows(), 1, "OL1: background library copy must leave live matches still until Enter");

    // Enter refreshes from copy 2 while Call::Find is still held.
    rig.ctl.ui.global::<ui::App>().invoke_search("Lantern".into());
    rig.until("Enter showed both library rows", || {
        rig.rows() == 2 && rig.ctl.search_whole.borrow().as_ref().is_some_and(|p| p.search_copy.number() == Some(copy_2))
    });

    // Release the late Call::Find built on copy 1: both library rows must stay and the offer lands.
    gate.release();
    rig.events.rest(&rig.ctl);

    let want = crate::asks::scene::mbid(9);
    let has_offer = rig.ctl.page.borrow().tail.iter().flat_map(|shelf| &shelf.cards).any(|card| card.id == want.as_str());
    assert!(has_offer, "late beyond-library offer must appear");
    let titles: Vec<String> = rig.ctl.page.borrow().songs.iter().map(|s| s.title.clone()).collect();
    assert_eq!(rig.rows(), 2, "late beyond-library find must keep Enter-refreshed library rows: {titles:?}");
    assert!(titles.iter().any(|t| t == "Lantern 1") && titles.iter().any(|t| t == "Lantern 2"), "both library songs must stay: {titles:?}");
    assert_eq!(rig.ctl.search_whole.borrow().as_ref().unwrap().search_copy.number(), Some(copy_2), "search_copy must stay at copy 2");
}

/// BA11 (SEARCH-STAYS, automatic retry via `looked_beyond_again`). When a retry `Call::Find` is
/// held, a newer copy arrives and Enter shows the newly come song; when the retry lands, the newer
/// library rows stay alongside the beyond-library offer.
#[test]
fn late_beyond_library_retry_keeps_enter_refreshed_library_rows() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use crate::asks::scene::{Answer, Call};

    let rig = Rig::held("search-stays-again", 1);
    rig.shelf.lock().unwrap().songs.push(Song { title: "Lantern 1".into(), ..song(91) });
    rig.ctl.wire();

    let finds = Arc::new(AtomicUsize::new(0));
    let finds_server = finds.clone();
    let find_gate = Arc::new((Mutex::new(FindGateState { in_find: 0, released: false }), std::sync::Condvar::new()));
    let find_gate_server = find_gate.clone();
    let _scene = crate::asks::scene::server(move |call| match call {
        Call::Find { .. } => {
            if finds_server.fetch_add(1, Ordering::SeqCst) == 0 {
                return Answer::Found { looked: false, songs: Vec::new(), albums: Vec::new(), artists: Vec::new() };
            }
            let (lock, cv) = &*find_gate_server;
            let mut guard = lock.lock().unwrap();
            guard.in_find += 1;
            cv.notify_all();
            while !guard.released {
                guard = cv.wait(guard).unwrap();
            }
            Answer::Found {
                looked: true,
                songs: Vec::new(),
                albums: vec![crate::asks::scene::album(9, "Harbour Moon")],
                artists: Vec::new(),
            }
        }
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        other => panic!("unexpected asks call: {other:?}"),
    });
    let gate = FindGate { state: find_gate };

    rig.ctl.asking_changed();
    rig.ctl.load_library();
    rig.lets_go();
    let copy_1 = crate::search::numbered().unwrap().0;

    rig.ctl.navigate(Route::Search("Lantern".into()));
    rig.events.rest(&rig.ctl);
    assert_eq!(rig.rows(), 1);
    assert!(rig.ctl.page.borrow().in_vain.is_some(), "initial find must record in_vain so retry runs");

    // Schedule and trigger the automatic beyond-library retry, held at the gate.
    rig.ctl.look_when_due();
    rig.ctl.asking.clock_advance.set(10_000);
    rig.ctl.look_when_due();
    gate.wait_entered(1);

    // Newer copy arrives and Enter refreshes while the retry is in flight.
    rig.shelf.lock().unwrap().songs.push(Song { title: "Lantern 2".into(), ..song(92) });
    rig.ctl.library_wanted();
    rig.until("copy 2 loaded", || !rig.ctl.library_busy.get() && crate::search::numbered().is_some_and(|(n, _)| n > copy_1));
    let copy_2 = crate::search::numbered().unwrap().0;
    assert_eq!(rig.rows(), 1, "OL1: background library copy must leave live matches still until Enter");

    rig.ctl.ui.global::<ui::App>().invoke_search("Lantern".into());
    rig.until("Enter showed both library rows", || {
        rig.rows() == 2 && rig.ctl.search_whole.borrow().as_ref().is_some_and(|p| p.search_copy.number() == Some(copy_2))
    });

    gate.release();
    rig.events.rest(&rig.ctl);

    let want = crate::asks::scene::mbid(9);
    let has_offer = rig.ctl.page.borrow().tail.iter().flat_map(|shelf| &shelf.cards).any(|card| card.id == want.as_str());
    assert!(has_offer, "retry beyond-library offer must appear");
    let titles: Vec<String> = rig.ctl.page.borrow().songs.iter().map(|s| s.title.clone()).collect();
    assert_eq!(rig.rows(), 2, "late retry find must keep Enter-refreshed library rows: {titles:?}");
    assert!(titles.iter().any(|t| t == "Lantern 1") && titles.iter().any(|t| t == "Lantern 2"), "both library songs must stay: {titles:?}");
    assert_eq!(rig.ctl.search_whole.borrow().as_ref().unwrap().search_copy.number(), Some(copy_2), "search_copy must stay at copy 2");
}

/// BA11 guard (OL1 preserved). Without Enter, a newer copy arriving while `Call::Find` is held
/// must still leave live library rows still when `Call::Find` lands; pressing Enter afterwards
/// brings in the new song while keeping the beyond-library offer.
#[test]
fn late_beyond_library_find_without_enter_leaves_live_rows_still() {
    use crate::asks::scene::{Answer, Call};

    let rig = Rig::held("search-stays-guard-ol1", 1);
    rig.shelf.lock().unwrap().songs.push(Song { title: "Lantern 1".into(), ..song(91) });
    rig.ctl.wire();

    let find_gate = Arc::new((Mutex::new(FindGateState { in_find: 0, released: false }), std::sync::Condvar::new()));
    let find_gate_server = find_gate.clone();
    let _scene = crate::asks::scene::server(move |call| match call {
        Call::Find { .. } => {
            let (lock, cv) = &*find_gate_server;
            let mut guard = lock.lock().unwrap();
            guard.in_find += 1;
            cv.notify_all();
            while !guard.released {
                guard = cv.wait(guard).unwrap();
            }
            Answer::Found {
                looked: true,
                songs: Vec::new(),
                albums: vec![crate::asks::scene::album(9, "Harbour Moon")],
                artists: Vec::new(),
            }
        }
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        other => panic!("unexpected asks call: {other:?}"),
    });
    let gate = FindGate { state: find_gate };

    rig.ctl.asking_changed();
    rig.ctl.load_library();
    rig.lets_go();
    let copy_1 = crate::search::numbered().unwrap().0;

    rig.ctl.navigate(Route::Search("Lantern".into()));
    gate.wait_entered(1);
    rig.until("first paint drew copy 1 match", || rig.rows() == 1 && !rig.view().get_loading());

    rig.shelf.lock().unwrap().songs.push(Song { title: "Lantern 2".into(), ..song(92) });
    rig.ctl.library_wanted();
    rig.until("copy 2 loaded", || !rig.ctl.library_busy.get() && crate::search::numbered().is_some_and(|(n, _)| n > copy_1));

    // Release without Enter: OL1 rule holds (rows do not jump while choosing).
    gate.release();
    rig.events.rest(&rig.ctl);
    let want = crate::asks::scene::mbid(9);
    let has_offer = || rig.ctl.page.borrow().tail.iter().flat_map(|shelf| &shelf.cards).any(|card| card.id == want.as_str());
    assert!(has_offer(), "beyond-library offer appears");
    assert_eq!(rig.rows(), 1, "OL1: without Enter, live rows must stay still when Call::Find lands");
    assert_eq!(rig.ctl.page.borrow().songs[0].title, "Lantern 1");

    // Pressing Enter afterwards shows both rows and keeps the beyond-library offer.
    rig.ctl.ui.global::<ui::App>().invoke_search("Lantern".into());
    rig.events.rest(&rig.ctl);
    assert_eq!(rig.rows(), 2, "Enter afterwards brings in the newly come song");
    assert!(has_offer(), "beyond-library offer stays after Enter");
}

/// BA13 (SEARCH-ONCE, Order 1: late beyond-library answer lands after Enter). When a song arrives
/// in a newer copy while `Call::Find` is held, Enter shows it among the library rows, and when the
/// held `Call::Find` lands listing that same song alongside other offers, the just-come song stands
/// once (as the library row) while the other offers and buttons stay untouched.
#[test]
fn just_come_song_stands_once_when_late_find_lands_after_enter() {
    use crate::asks::scene::{Answer, Call};
    use nexus_core::nexus::asks::{FoundSong, Mark};

    let rig = Rig::held("search-once-after-enter", 1);
    rig.shelf.lock().unwrap().songs.push(Song { title: "Lantern 1".into(), ..song(91) });
    rig.ctl.wire();

    let find_gate = Arc::new((Mutex::new(FindGateState { in_find: 0, released: false }), std::sync::Condvar::new()));
    let find_gate_server = find_gate.clone();
    let _scene = crate::asks::scene::server(move |call| match call {
        Call::Find { .. } => {
            let (lock, cv) = &*find_gate_server;
            let mut guard = lock.lock().unwrap();
            guard.in_find += 1;
            cv.notify_all();
            while !guard.released {
                guard = cv.wait(guard).unwrap();
            }
            Answer::Found {
                looked: true,
                songs: vec![
                    FoundSong { song: crate::asks::scene::song(92, "Lantern 2"), have: true, year: Some(1998), picture: None },
                    FoundSong { song: crate::asks::scene::song(93, "Distant Lantern"), have: false, year: Some(1998), picture: None },
                ],
                albums: vec![crate::asks::scene::album(9, "Harbour Moon")],
                artists: Vec::new(),
            }
        }
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        other => panic!("unexpected asks call: {other:?}"),
    });
    let gate = FindGate { state: find_gate };

    rig.ctl.asking_changed();
    rig.ctl.load_library();
    rig.lets_go();
    let copy_1 = crate::search::numbered().unwrap().0;

    rig.ctl.navigate(Route::Search("Lantern".into()));
    gate.wait_entered(1);
    rig.until("first paint drew copy 1 match", || rig.rows() == 1 && !rig.view().get_loading());

    // Newer copy brings "Lantern 2" with the matching recording id; OL1 keeps rows still until Enter.
    let arrived_id = format!("song:recording:{}", crate::asks::scene::mbid(92).as_str());
    rig.shelf.lock().unwrap().songs.push(Song {
        id: arrived_id,
        title: "Lantern 2".into(),
        artist: "Brindle Hollow".into(),
        ..song(92)
    });
    rig.ctl.library_wanted();
    rig.until("copy 2 loaded", || !rig.ctl.library_busy.get() && crate::search::numbered().is_some_and(|(n, _)| n > copy_1));
    let copy_2 = crate::search::numbered().unwrap().0;
    assert_eq!(rig.rows(), 1, "OL1: background library copy must leave live matches still until Enter");

    rig.ctl.ui.global::<ui::App>().invoke_search("Lantern".into());
    rig.until("Enter showed both library rows", || {
        rig.rows() == 2 && rig.ctl.search_whole.borrow().as_ref().is_some_and(|p| p.search_copy.number() == Some(copy_2))
    });

    gate.release();
    rig.events.rest(&rig.ctl);

    let page = rig.ctl.page.borrow();
    let library_titles: Vec<&str> = page.songs.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(rig.rows(), 2, "both library songs must stay above: {library_titles:?}");
    assert!(library_titles.contains(&"Lantern 1") && library_titles.contains(&"Lantern 2"), "library rows: {library_titles:?}");
    let offer_titles: Vec<&str> = page.offers.iter().map(|o| o.title.as_str()).collect();
    assert_eq!(offer_titles, ["Distant Lantern"], "just-come song must not stand twice below: {offer_titles:?}");
    assert_eq!(page.offers[0].mark, Mark::Free, "remaining offer button stays untouched");
    let want_album = crate::asks::scene::mbid(9);
    assert!(page.tail.iter().flat_map(|s| &s.cards).any(|c| c.id == want_album.as_str()), "beyond-library album offer stays");
}

/// BA13 (SEARCH-ONCE, Order 2: beyond-library answer lands first, then copy arrives, then Enter).
/// While choosing before Enter, OL1 keeps the live rows still; once Enter brings the just-come song
/// into the library rows above, it no longer stands twice with a tick below, while other offers and
/// buttons stay untouched.
#[test]
fn just_come_song_stands_once_when_find_lands_before_enter() {
    use crate::asks::scene::{Answer, Call};
    use nexus_core::nexus::asks::{FoundSong, Mark};

    let rig = Rig::held("search-once-before-enter", 1);
    rig.shelf.lock().unwrap().songs.push(Song { title: "Lantern 1".into(), ..song(91) });
    rig.ctl.wire();

    let find_gate = Arc::new((Mutex::new(FindGateState { in_find: 0, released: false }), std::sync::Condvar::new()));
    let find_gate_server = find_gate.clone();
    let _scene = crate::asks::scene::server(move |call| match call {
        Call::Find { .. } => {
            let (lock, cv) = &*find_gate_server;
            let mut guard = lock.lock().unwrap();
            guard.in_find += 1;
            cv.notify_all();
            while !guard.released {
                guard = cv.wait(guard).unwrap();
            }
            Answer::Found {
                looked: true,
                songs: vec![
                    FoundSong { song: crate::asks::scene::song(92, "Lantern 2"), have: false, year: Some(1998), picture: None },
                    FoundSong { song: crate::asks::scene::song(93, "Distant Lantern"), have: false, year: Some(1998), picture: None },
                ],
                albums: vec![crate::asks::scene::album(9, "Harbour Moon")],
                artists: Vec::new(),
            }
        }
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        other => panic!("unexpected asks call: {other:?}"),
    });
    let gate = FindGate { state: find_gate };

    rig.ctl.asking_changed();
    rig.ctl.load_library();
    rig.lets_go();

    rig.ctl.navigate(Route::Search("Lantern".into()));
    gate.wait_entered(1);
    gate.release();
    rig.events.rest(&rig.ctl);

    {
        let page = rig.ctl.page.borrow();
        let offer_titles: Vec<&str> = page.offers.iter().map(|o| o.title.as_str()).collect();
        assert_eq!(rig.rows(), 1);
        assert_eq!(offer_titles, ["Lantern 2", "Distant Lantern"]);
        assert_eq!((page.offers[0].mark, page.offers[1].mark), (Mark::Free, Mark::Free));
    }

    // Newer copy arrives with "Lantern 2": OL1 keeps rows still before Enter (tick shows below).
    let arrived_id = format!("song:recording:{}", crate::asks::scene::mbid(92).as_str());
    rig.shelf.lock().unwrap().songs.push(Song {
        id: arrived_id,
        title: "Lantern 2".into(),
        artist: "Brindle Hollow".into(),
        ..song(92)
    });
    rig.ctl.library_wanted();
    rig.events.rest(&rig.ctl);
    {
        let page = rig.ctl.page.borrow();
        assert_eq!(rig.rows(), 1, "OL1: background library copy must leave live matches still until Enter");
        assert_eq!(page.offers.len(), 2, "offers stay still until Enter");
        assert_eq!(page.offers[0].mark, Mark::Here, "just-come song is ticked before Enter");
    }

    // Enter brings "Lantern 2" into the library rows above and removes its duplicate below.
    rig.ctl.ui.global::<ui::App>().invoke_search("Lantern".into());
    rig.events.rest(&rig.ctl);

    let page = rig.ctl.page.borrow();
    let library_titles: Vec<&str> = page.songs.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(rig.rows(), 2, "both library songs shown after Enter: {library_titles:?}");
    assert!(library_titles.contains(&"Lantern 1") && library_titles.contains(&"Lantern 2"), "library rows: {library_titles:?}");
    let offer_titles: Vec<&str> = page.offers.iter().map(|o| o.title.as_str()).collect();
    assert_eq!(offer_titles, ["Distant Lantern"], "just-come song must not stand twice below after Enter: {offer_titles:?}");
    assert_eq!(page.offers[0].mark, Mark::Free, "remaining offer button stays untouched");
    let want_album = crate::asks::scene::mbid(9);
    assert!(page.tail.iter().flat_map(|s| &s.cards).any(|c| c.id == want_album.as_str()), "beyond-library album offer stays");
}

/// BA1. Home is on screen and Requests is there. What an artist's page asks for last (their albums
/// that aren't here) is held until the gate lets go, and so is an album.
fn late_pages(name: &str) -> (KeptArtistRig, FindGate) {
    use crate::asks::scene::{self, Answer, Call};
    let events = test_loop::take();
    let state = Arc::new((Mutex::new(FindGateState { in_find: 0, released: false }), std::sync::Condvar::new()));
    let gate = FindGate { state: state.clone() };
    let wait = move || {
        let (lock, cv) = &*state;
        let mut guard = lock.lock().unwrap();
        guard.in_find += 1;
        cv.notify_all();
        while !guard.released {
            guard = cv.wait(guard).unwrap();
        }
    };
    let wait_for_album = wait.clone();
    let scene = scene::server(move |call| match call {
        Call::Artist { .. } => {
            wait();
            Answer::Artist { artist: scene::artist(1, "Acacia"), albums: vec![scene::album(9, "Still away")], beside: Default::default() }
        }
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        other => panic!("{other:?}"),
    });
    let server = fake::server(move |target, _, stream| {
        let reply = match target.split('?').next().unwrap() {
            "/rest/getArtist" => r#""artist":{"id":"acacia","name":"Acacia","album":[{"id":"harbour","name":"Harbour","artist":"Acacia","artistId":"acacia"}]}"#,
            "/rest/getArtistInfo2" => r#""artistInfo2":{"biography":"From the coast.","musicBrainzId":"a5000000-0000-4000-a000-000000000001"}"#,
            "/rest/getAlbum" => {
                wait_for_album();
                r#""album":{"id":"harbour","name":"Harbour","artist":"Acacia","artistId":"acacia","song":[{"id":"s1","title":"Leaves","artistId":"acacia","artist":"Acacia"}]}"#
            }
            "/rest/getAlbumList2" => r#""albumList2":{"album":[]}"#,
            _ => "",
        };
        fake::ok(stream, reply);
    });
    let folder = std::env::temp_dir().join(config::temp_for(Path::new(name)));
    let ctl = Controller::test_window(Paths::in_dir(&folder));
    ctl.set_test_client(Client::new(&server, "fixture", "fixture"));
    ctl.asking_changed();
    ctl.navigate(Route::Home);
    let rig = KeptArtistRig { ctl, folder, events, asked: Arc::default(), _scene: scene };
    rig.drain();
    (rig, gate)
}

impl KeptArtistRig {
    /// Where the copy of this page is kept.
    fn file_of(&self, key: &str) -> PathBuf {
        self.ctl.pages_dir().unwrap().join(super::file_name(key))
    }

    /// Requests is somebody else's now: every page that holds something of it goes.
    fn another_account_settles(&self) {
        crate::asks::scene::resume(9);
        self.ctl.requests_changed(crate::requests::Change::Wipe);
    }
}

/// What was left on disk of a page wiped while it was being fetched, for the words of a failure.
fn left_after_the_wipe(file: &Path) -> Option<&'static str> {
    let left = std::fs::read_to_string(file).ok()?;
    Some(if left.contains(crate::pages::NOT_HERE) { "the page, with its shelf of what isn't here" } else { "the page" })
}

/// BA1. An artist's page is still loading when Requests is switched off or becomes another
/// person's. What comes in afterwards is the old page: it is not left on disk behind the wipe.
#[test]
fn an_artist_page_that_comes_in_after_a_wipe_is_not_left_on_disk() {
    let (rig, gate) = late_pages("late-page-opened");
    let route = Route::Artist("acacia".into());
    let file = rig.file_of(&route.cache_key());
    rig.ctl.navigate(route);
    gate.wait_entered(1);
    // (Away from it, so that the wipe doesn't fetch it anew.)
    rig.ctl.navigate(Route::Home);
    rig.another_account_settles();
    gate.release();
    rig.drain();
    assert_eq!(left_after_the_wipe(&file), None, "written after the wipe");
}

/// BA1. The same for a page read ahead, with the pointer resting on the artist.
#[test]
fn an_artist_page_read_ahead_that_comes_in_after_a_wipe_is_not_left_on_disk() {
    let (rig, gate) = late_pages("late-page-ahead");
    let route = Route::Artist("acacia".into());
    let file = rig.file_of(&route.cache_key());
    rig.ctl.prefetch(route);
    gate.wait_entered(1);
    rig.another_account_settles();
    gate.release();
    rig.drain();
    assert_eq!(left_after_the_wipe(&file), None, "written after the wipe");
}

/// BA1 guard. Where nothing is wiped, both ways of fetching keep their page, also when Requests is
/// only drawn again meanwhile.
#[test]
fn pages_that_come_in_with_no_wipe_are_on_disk() {
    let (rig, gate) = late_pages("late-page-no-wipe");
    let (opened, ahead) = (Route::Artist("acacia".into()), Route::Artist("birch".into()));
    let files = [rig.file_of(&opened.cache_key()), rig.file_of(&ahead.cache_key())];
    let keys = [opened.cache_key(), ahead.cache_key()];
    rig.ctl.navigate(opened);
    gate.wait_entered(1);
    rig.ctl.navigate(Route::Home);
    rig.ctl.prefetch(ahead);
    gate.wait_entered(2);
    rig.ctl.requests_changed(crate::requests::Change::Redraw);
    gate.release();
    rig.drain();
    assert_eq!(files.map(|file| file.exists()), [true, true]);
    assert_eq!(keys.map(|key| rig.ctl.cache.borrow().contains_key(&key)), [true, true], "in memory");
}

/// BA1 guard. A page whose fetch began after the wipe is the new one, and stays.
#[test]
fn an_artist_page_opened_after_a_wipe_is_on_disk() {
    let (rig, gate) = late_pages("late-page-after");
    let route = Route::Artist("acacia".into());
    let file = rig.file_of(&route.cache_key());
    rig.another_account_settles();
    gate.release();
    rig.drain();
    rig.ctl.navigate(route);
    rig.drain();
    assert!(file.exists());
}

/// BA1 guard. A wipe takes no album and no playlist: an album that comes in after it is written,
/// and the copies there stay.
#[test]
fn an_album_that_comes_in_after_a_wipe_is_on_disk_and_a_playlist_stays() {
    let (rig, gate) = late_pages("late-page-album");
    let playlist = rig.file_of("playlist:road");
    super::store_page(&playlist, &PageData { title: "Road".into(), ..Default::default() });
    let route = Route::Album("harbour".into());
    let file = rig.file_of(&route.cache_key());
    rig.ctl.navigate(route);
    gate.wait_entered(1);
    rig.another_account_settles();
    gate.release();
    rig.drain();
    assert_eq!((file.exists(), playlist.exists()), (true, true));
}

/// BA1 guard. Which pages go when a wipe came during their fetch: those the wipe itself takes.
#[test]
fn only_pages_that_hold_something_of_requests_go_with_a_wipe() {
    let folder = std::env::temp_dir().join(config::temp_for(Path::new("late-page-kinds")));
    let wipes = std::sync::atomic::AtomicU64::new(4);
    let page = PageData { title: "Acacia".into(), ..Default::default() };
    let stays = |key: &str, began: u64| {
        let file = folder.join(super::file_name(key));
        super::store_fetched(&file, key, &page, &wipes, began);
        file.exists()
    };
    for key in ["artist:a", "search:a", "outside-artist:a", "outside-album:a", "requests"] {
        assert_eq!((stays(key, 4), stays(key, 3)), (true, false), "{key}");
    }
    for key in ["home", "liked", "album:a", "playlist:a", "artist-songs:a", "artists"] {
        assert_eq!((stays(key, 4), stays(key, 3)), (true, true), "{key}");
    }
    let _ = std::fs::remove_dir_all(&folder);
}

/// BA1. Nor is the page read ahead kept in memory: opened after the wipe, the artist's page is the
/// one of whoever Requests is there for now.
#[test]
fn an_artist_page_read_ahead_before_a_wipe_is_not_shown_after_it() {
    let (rig, gate) = late_pages("late-page-memory");
    let route = Route::Artist("acacia".into());
    rig.ctl.prefetch(route.clone());
    gate.wait_entered(1);
    rig.another_account_settles();
    gate.release();
    rig.drain();
    rig.ctl.navigate(route);
    rig.drain();
    assert_eq!(rig.ctl.page.borrow().beyond.as_ref().map(|found| found.connection), Some(9), "shown from before the wipe");
}
