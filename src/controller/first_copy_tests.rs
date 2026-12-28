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
    /// Whether a `search3` call has arrived and is waiting on `held`.
    in_search: bool,
}

struct Rig {
    ctl: Rc<Controller>,
    shelf: Arc<Mutex<Shelf>>,
    folder: PathBuf,
    events: test_loop::Loop,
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
        let address = fake::server(move |target, _, stream| {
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
        Rig { ctl, shelf, folder, events }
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
    for entry in ["play", "play-next", "add-queue"] {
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
