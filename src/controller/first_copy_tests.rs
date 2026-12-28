//! The first minute after a first sign-in: a page made from this PC's copy of the library, opened
//! before there is one, fills by itself when it comes.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nexus_core::library::Waits;
use slint::{ComponentHandle, Model};

use super::{Controller, Route, test_loop};
use crate::config::{self, Paths};
use crate::pages::PageData;
use crate::subsonic::{Client, Song, fake};
use crate::ui;

const WAITING: &str = "Your library is still being fetched. It'll be here in a moment.";

/// The music server's library, and whether it holds it back.
#[derive(Default)]
struct Shelf {
    songs: Vec<Song>,
    held: bool,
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
        if let Ok(mut shelf) = self.shelf.lock() { shelf.held = false; }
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

impl Rig {
    /// Somebody signed in, on a PC with no copy of the library, whose server has `songs` songs
    /// and does not hand them out yet.
    fn held(name: &str, songs: usize) -> Rig {
        let events = test_loop::take();
        crate::search::set_current(None);
        let shelf = Arc::new(Mutex::new(Shelf { songs: (1..=songs).map(song).collect(), held: true }));
        let served = shelf.clone();
        let address = fake::server(move |target, _, stream| match target.split('?').next().unwrap() {
            "/rest/getScanStatus" => {
                let count = served.lock().unwrap().songs.len();
                fake::ok(stream, &format!(r#""scanStatus":{{"scanning":false,"count":{count}}}"#));
            }
            "/rest/getIndexes" => fake::ok(stream, r#""indexes":{"lastModified":1}"#),
            "/rest/search3" => {
                while served.lock().unwrap().held { std::thread::sleep(Duration::from_millis(5)); }
                let songs = if target.contains("&songOffset=0") { served.lock().unwrap().songs.clone() } else { Vec::new() };
                fake::ok(stream, &format!(r#""searchResult3":{{"song":{}}}"#, serde_json::to_string(&songs).unwrap()));
            }
            "/rest/getArtist" => fake::ok(stream, r#""artist":{"id":"acacia","name":"Acacia"}"#),
            "/rest/getAlbumList2" => fake::ok(stream, r#""albumList2":{"album":[]}"#),
            _ => fake::ok(stream, ""),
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
