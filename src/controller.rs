//! The UI-thread hub: owns the window, the server connection, navigation and the page on
//! screen. Playback lives in `playback.rs` and menus in `actions.rs`, as further `impl`s.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::diagnostics::{self, FaultPlace, FaultShape};
use crate::audio::engine::Engine;
use crate::audio::dsp::{EQ_BANDS, EQ_RANGE};
use crate::config::{self, EQ_PRESETS, Paths, QUALITIES, Settings, VOLUME_LEVELS};
use nexus_core::library::{Missing, Pace, Waits};
use nexus_core::update::{Answered, CheckDecision, Downloaded};
use crate::covers::Covers;
use crate::jam_guest::aims::Asked;
use crate::pages::{self, CardData, Kind, PageData};
use crate::playback::Playback;
use crate::pool::Pool;
use crate::subsonic::{ApiResult, Client, Playlist, Song};
use crate::ui;

mod asking;
mod sampling;
mod sounds;
mod habits;
mod december;
pub(crate) mod lyric_search;
pub(crate) mod jam;
pub(crate) mod jam_guest;
pub(crate) mod likes;
pub(crate) mod own_lists;


thread_local! {
    static CONTROLLER: RefCell<Option<Rc<Controller>>> = const { RefCell::new(None) };
}

/// Ends the window's thread in order, as the app ends and before `main` returns (C55), while
/// every value of this thread is whole; then nothing of the app's is left for the thread's
/// values to drop after `main`, when they go last-made first and one may already be gone:
/// 1. the taskbar buttons' and title bar's watchers come off the window, and the buttons go;
/// 2. this thread's timers stop, and what they hold goes (the Nexus component's own are
///    ended by `main` just before, as only `main` names it);
/// 3. the controller is let go, the last holder of it: the Slint window, the tray icon, the
///    mini player and their timers.
///
/// What this does not do: destroy the Windows window. Dropping the Slint window only has winit
/// post the window's own destroy message (winit 0.30's `Window::drop`); the window itself lives
/// on until something takes in its messages or the process ends. That is safe because by then
/// the app's two hooks are off the window and the controller's slot is empty, and winit's
/// handler of window events was cleared when the loop ended: no app or Slint code runs for a
/// message that arrives after this.
///
/// Each step is immediate: nothing here waits. Says whether the controller was the last one
/// (its Slint window went here); false means something still holds it.
pub fn end_window_thread(ctl: Rc<Controller>) -> bool {
    #[cfg(windows)]
    {
        crate::taskbar::uninstall();
        crate::frame::uninstall();
        crate::session::uninstall();
    }
    crate::listening::end_window_thread();
    drop(CONTROLLER.with(|slot| slot.borrow_mut().take()));
    Rc::into_inner(ctl).map(drop).is_some()
}

/// Puts the window's watchers on (`session`, then the title bar's, `frame`) once the window is
/// there: it is made as the event loop starts, and a start slower than the first try left both
/// off for the whole run before C57-2 (no title bar of the app's own, and nothing saved when
/// Windows ended the session). Tried every 60 ms, for about 10 s; the title bar then at every
/// tick and each time the window is shown, until it is taken over (C68 R1, F2). The session's
/// watcher keeps the line's timing (C68 F5).
#[cfg(windows)]
fn watch_window(tries: u32, session: bool) {
    slint::Timer::single_shot(std::time::Duration::from_millis(60), move || {
        with(|ctl| {
            let session = session || crate::session::install(&ctl.ui);
            ctl.watch_once();
            if !(session && crate::frame::taken()) && tries < 160 {
                watch_window(tries + 1, session);
            }
        });
    });
}

/// Runs `f` with the controller. Only meaningful on the UI thread.
pub fn with<R>(f: impl FnOnce(&Rc<Controller>) -> R) -> Option<R> {
    let ctl = CONTROLLER.with(|slot| slot.borrow().clone());
    ctl.map(|ctl| f(&ctl))
}

/// Queues `f` to run on the UI thread, from any thread.
pub fn post(f: impl FnOnce(&Rc<Controller>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        with(f);
    });
}

/// Tests whose work comes back through `post`: Slint keeps one event loop proxy for the whole
/// test process, so every such test shares this one, and they run one at a time.
#[cfg(test)]
pub(crate) mod test_loop {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
    use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
    use std::time::{Duration, Instant};

    pub(crate) type Job = Box<dyn FnOnce() + Send>;

    // The shared proxy is called on the posting thread. A worker must keep the sender
    // of the test that queued its job, even if the next test already has the proxy.
    // Direct calls from Slint and threads outside Pool still use the shared proxy.
    enum Target {
        Direct,
        Bound(Sender<Job>),
        NoWindow,
    }

    thread_local! {
        static TARGET: RefCell<Target> = const { RefCell::new(Target::Direct) };
    }

    fn within(target: Target, run: impl FnOnce()) {
        struct Restore(Target);
        impl Drop for Restore {
            fn drop(&mut self) {
                TARGET.set(std::mem::replace(&mut self.0, Target::Direct));
            }
        }
        let _restore = Restore(TARGET.replace(target));
        run();
    }

    /// A window of its own for a thread a test starts: what `run` posts comes to the receiver
    /// given, never to the loop that every other thread posts to (a machine worker left by an
    /// earlier test among them), so a test that runs what it was posted runs only its own.
    pub(crate) fn own_window(run: impl FnOnce() + Send + 'static) -> (impl FnOnce() + Send + 'static, Receiver<Job>) {
        let (sender, jobs) = channel();
        (move || within(Target::Bound(sender), run), jobs)
    }

    pub(crate) fn bind(job: impl FnOnce() + Send) -> impl FnOnce() + Send {
        let target = TARGET.with_borrow(|target| match target {
            Target::Bound(sender) => Target::Bound(sender.clone()),
            _ => Target::NoWindow,
        });
        move || within(target, job)
    }

    // Only workers launched by this call can answer here. Disconnection means the
    // last such worker has returned, even if it posted nothing.
    pub(super) fn single_reply(ask: impl FnOnce()) -> Job {
        let (sender, replies) = channel();
        let until = Instant::now() + Duration::from_secs(10);
        within(Target::Bound(sender), ask);
        let reply = replies.recv_timeout(until.saturating_duration_since(Instant::now())).expect("the artist's answer");
        assert!(matches!(replies.recv_timeout(until.saturating_duration_since(Instant::now())),
            Err(RecvTimeoutError::Disconnected)), "expected just the artist's answer and its worker to finish");
        reply
    }

    /// Where direct posts go now: the test holding the loop.
    static CURRENT: Mutex<Option<Sender<Job>>> = Mutex::new(None);
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    static PROXY_GIVEN: AtomicBool = AtomicBool::new(false);
    static STARTED: OnceLock<Instant> = OnceLock::new();
    thread_local! {
        /// The window's time while a test holds it: it moves only by `pass`, however slow the machine draws.
        static HELD: Cell<Option<Duration>> = const { Cell::new(None) };
    }

    struct Platform;

    impl slint::platform::Platform for Platform {
        fn create_window_adapter(&self) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::platform::PlatformError> {
            use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
            Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
        }

        fn duration_since_start(&self) -> Duration {
            HELD.get().unwrap_or_else(|| STARTED.get_or_init(Instant::now).elapsed())
        }

        fn new_event_loop_proxy(&self) -> Option<Box<dyn slint::platform::EventLoopProxy>> {
            // (Once for the process: Slint keeps the first.)
            (!PROXY_GIVEN.swap(true, Ordering::SeqCst)).then(|| Box::new(Proxy) as Box<dyn slint::platform::EventLoopProxy>)
        }
    }

    struct Proxy;

    impl slint::platform::EventLoopProxy for Proxy {
        fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> { Ok(()) }

        fn invoke_from_event_loop(&self, job: Job) -> Result<(), slint::EventLoopError> {
            let sender = TARGET.with_borrow(|target| match target {
                Target::Bound(sender) => Some(sender.clone()),
                Target::NoWindow => None,
                Target::Direct => CURRENT.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone(),
            });
            match sender {
                Some(sender) => sender.send(job).map_err(|_| slint::EventLoopError::EventLoopTerminated),
                None => Err(slint::EventLoopError::EventLoopTerminated),
            }
        }
    }

    /// The loop, held for a test's whole run: what is posted comes to `jobs`, for the test to
    /// run on its own thread (the window's).
    pub(crate) struct Loop {
        pub(crate) jobs: Receiver<Job>,
        _turn: MutexGuard<'static, ()>,
    }

    impl Loop {
        /// Holds the window's clock still while drawing so slow rendering cannot eat a timer's
        /// grace; advance it only with `pass`.
        pub(crate) fn hold_clock(&self) {
            HELD.set(Some(STARTED.get_or_init(Instant::now).elapsed()));
        }

        /// Advances a held window clock by `ms` milliseconds.
        pub(crate) fn pass(&self, ms: u64) {
            let now = HELD.get().expect("hold_clock first");
            HELD.set(Some(now + Duration::from_millis(ms)));
        }

        // Keep the first receiver as a witness to what arrived after its window left.
        pub(super) fn next_window(&mut self) -> Receiver<Job> {
            std::mem::replace(&mut self.jobs, install())
        }

        fn close(&self) {
            TARGET.set(Target::Direct);
            *CURRENT.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        }

        /// Runs what comes until nothing is left to come: none of the five workers that what is asked of
        /// the music server goes through (not the quick one, nor that of Requests) has a job of this
        /// window's, and what they posted has been run. However slow the machine is.
        pub(crate) fn rest(&self, ctl: &super::Controller) {
            let until = Instant::now() + Duration::from_secs(20);
            loop {
                assert!(Instant::now() < until, "it never came to rest");
                // (Looked at first: a job posts before it has ended.)
                let idle = [&ctl.api_pool, &ctl.playlist_pool, &ctl.art_pool, &ctl.download_pool, &ctl.lyrics_pool].iter().all(|pool| pool.idle());
                match self.jobs.try_recv() {
                    Ok(job) => job(),
                    Err(_) if idle => return,
                    Err(_) => if let Ok(job) = self.jobs.recv_timeout(Duration::from_millis(10)) { job() },
                }
            }
        }

        /// After the last assertion, keep the window and its fixtures alive until all
        /// queued workers have finished posting. Leave the UI frozen as the test did.
        pub(super) fn finish(&self) {
            self.close();
            Self::wait_for_workers(&self.jobs);
        }

        pub(super) fn wait_for_workers(jobs: &Receiver<Job>) {
            let until = Instant::now() + Duration::from_secs(10);
            loop {
                let left = until.saturating_duration_since(Instant::now());
                assert!(!left.is_zero(), "window workers still posting");
                match jobs.recv_timeout(left) {
                    Ok(_) => continue,
                    Err(RecvTimeoutError::Disconnected) => return,
                    Err(RecvTimeoutError::Timeout) => panic!("window workers did not finish"),
                }
            }
        }
    }

    impl Drop for Loop {
        fn drop(&mut self) { self.close(); }
    }

    pub(crate) fn take() -> Loop {
        let turn = ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        HELD.set(None);
        slint::platform::set_platform(Box::new(Platform)).unwrap();
        Loop { jobs: install(), _turn: turn }
    }

    fn install() -> Receiver<Job> {
        let (sender, jobs) = channel();
        TARGET.set(Target::Bound(sender.clone()));
        *CURRENT.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(sender);
        jobs
    }

    /// One window, for what its player says (WIN-TEST-PLAYER-WINDOWS). The player's thread is no
    /// worker of a pool: it posts to whichever loop is held by then, and outlives its window a
    /// little. So its words carry the window they are for, and no other takes them. (It keeps no
    /// sender: a loop is over once every sender of it is gone.)
    pub(crate) struct PlayerWindow(Arc<()>);

    #[derive(Clone)]
    pub(crate) struct PlayerOf(Weak<()>);

    impl PlayerWindow {
        pub(super) fn new() -> Self { Self(Arc::new(())) }

        pub(super) fn player(&self) -> PlayerOf { PlayerOf(Arc::downgrade(&self.0)) }

        pub(super) fn has(&self, player: &PlayerOf) -> bool {
            std::ptr::eq(Arc::as_ptr(&self.0), player.0.as_ptr())
        }
    }

    impl PlayerOf {
        pub(super) fn window_gone(&self) -> bool { self.0.strong_count() == 0 }
    }

    /// For a test whose code posts to the window without holding the loop (the sign-in
    /// machine's, a player window of its own): it waits its turn as `take` does, so what it
    /// posts is refused, as with no window, and never runs on another test's controller (K3:
    /// a sign-in test's "not kept" set aside the music login of an album page test's).
    pub(crate) fn apart() -> MutexGuard<'static, ()> {
        ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// A change to a playlist or to this player's queue that can be taken back.
pub enum Undo {
    /// Songs were taken out; `places` is where they were, lowest first.
    Removed { playlist: String, before: Vec<Song>, places: Vec<usize>, dates: Vec<crate::added::UndoDate> },
    /// The song at `from` was moved to `to`.
    Moved { playlist: String, before: Vec<Song>, from: usize, to: usize },
    /// The exact queue before clearing part of it. Only offered while its toast stands.
    QueueCleared(nexus_core::queue::Lineup),
}

impl Undo {
    /// The playlist the change was made to, if any.
    pub fn playlist(&self) -> Option<&str> {
        match self {
            Undo::Removed { playlist, .. } | Undo::Moved { playlist, .. } => Some(playlist),
            Undo::QueueCleared(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Route {
    Home,
    Search(String),
    Album(String),
    Artist(String),
    /// Every song in the library credited to an artist, ordered by title A to Z.
    ArtistSongs(String),
    Playlist(String),
    Liked,
    /// Every song in the library, newest first.
    Songs,
    /// Songs saved on this PC.
    Downloads,
    /// Carries the index of the chosen sort order.
    Albums(usize),
    Artists,
    Genres,
    Genre(String),
    Settings,
    Lyrics,
    /// The screen about the song that's playing.
    NowPlaying,
    /// How the last import of playlists went.
    Import,
    /// One of the "Made for you" mixes, by its id.
    Mix(String),
    /// Albums that have been asked for and haven't arrived.
    Requests,
    /// What's been played most, over a stretch of time: `pages::stats` says which number
    /// stands for which.
    Stats(usize),
    December { visit: crate::listening::DecemberVisit },
    /// An artist as the wider world knows them, by MusicBrainz's name for them: all their
    /// albums, in the library or not.
    OutsideArtist(String),
    /// An album that isn't in the library, by MusicBrainz's name for it.
    OutsideAlbum(String),
}

impl Route {
    pub fn parse(text: &str) -> Option<Route> {
        let (head, rest) = text.split_once(':').unwrap_or((text, ""));
        Some(match head {
            "home" => Route::Home,
            "search" => Route::Search(rest.to_string()),
            "album" => Route::Album(rest.to_string()),
            "artist" => Route::Artist(rest.to_string()),
            "artist-songs" => Route::ArtistSongs(rest.to_string()),
            "playlist" => Route::Playlist(rest.to_string()),
            "liked" => Route::Liked,
            "songs" => Route::Songs,
            "downloads" => Route::Downloads,
            "albums" => Route::Albums(rest.parse().unwrap_or(0)),
            "artists" => Route::Artists,
            "genres" => Route::Genres,
            "genre" => Route::Genre(rest.to_string()),
            "settings" => Route::Settings,
            "lyrics" => Route::Lyrics,
            "now-playing" => Route::NowPlaying,
            "import" => Route::Import,
            "mix" => Route::Mix(rest.to_string()),
            "requests" => Route::Requests,
            "stats" => Route::Stats(rest.parse().unwrap_or(0)),
            "outside-artist" => Route::OutsideArtist(rest.to_string()),
            "outside-album" => Route::OutsideAlbum(rest.to_string()),
            _ => return None,
        })
    }

    /// What the sidebar compares against to highlight the current section.
    fn key(&self) -> String {
        match self {
            Route::Home => "home".into(),
            Route::Search(_) => "search".into(),
            Route::Album(id) => format!("album:{id}"),
            Route::Artist(id) => format!("artist:{id}"),
            Route::ArtistSongs(id) => format!("artist-songs:{id}"),
            Route::Playlist(id) => format!("playlist:{id}"),
            Route::Liked => "liked".into(),
            Route::Songs => "songs".into(),
            Route::Downloads => "downloads".into(),
            Route::Albums(_) => "albums".into(),
            Route::Artists => "artists".into(),
            Route::Genres => "genres".into(),
            Route::Genre(name) => format!("genre:{name}"),
            Route::Settings => "settings".into(),
            Route::Lyrics => "lyrics".into(),
            Route::NowPlaying => "now-playing".into(),
            Route::Import => "import".into(),
            Route::Mix(id) => format!("mix:{id}"),
            Route::Requests => "requests".into(),
            Route::Stats(_) => "stats".into(),
            Route::December { .. } => "stats".into(),
            Route::OutsideArtist(id) => format!("outside-artist:{id}"),
            Route::OutsideAlbum(id) => format!("outside-album:{id}"),
        }
    }

    /// Identifies cached page data; distinct for anything that loads different content.
    pub fn cache_key(&self) -> String {
        match self {
            Route::Search(query) => format!("search:{query}"),
            Route::Albums(sort) => format!("albums:{sort}"),
            // (Not "stats:0": before 0.40 that was a different stretch of time.)
            Route::Stats(period) => format!("stats-{period}"),
            other => other.key(),
        }
    }

    fn page(&self) -> ui::Page {
        match self {
            Route::Home => ui::Page::Home,
            Route::Search(_) | Route::Import | Route::Requests | Route::Stats(_) => ui::Page::Search,
            Route::December { .. } => ui::Page::Search,
            Route::Album(_) | Route::Playlist(_) | Route::Liked | Route::Songs | Route::ArtistSongs(_) | Route::Downloads | Route::Mix(_) => {
                ui::Page::Tracklist
            }
            Route::Artist(_) | Route::OutsideArtist(_) | Route::OutsideAlbum(_) => ui::Page::Artist,
            Route::Albums(_) | Route::Artists | Route::Genres | Route::Genre(_) => ui::Page::Grid,
            Route::Settings => ui::Page::Settings,
            Route::Lyrics => ui::Page::Lyrics,
            Route::NowPlaying => ui::Page::NowPlaying,
        }
    }
}

/// Orders a song list can be shown in. The first is the list's own order.
pub const TRACK_SORTS: [&str; 6] = ["Custom order", "Title", "Artist", "Album", "Duration", "Date added"];
/// The position of "Date added" in `TRACK_SORTS`.
const SORT_ADDED: usize = 5;

/// How the song list on screen is narrowed and ordered.
#[derive(Default)]
pub struct TrackView {
    /// The page this applies to; moving to another page starts afresh.
    key: String,
    filter: String,
    sort: usize,
    descending: bool,
    /// For each row shown, the index of its song in the page's list.
    map: Vec<usize>,
}

impl TrackView {
    pub fn sort(&self) -> usize {
        self.sort
    }

    pub fn descending(&self) -> bool {
        self.descending
    }

    fn is_default(&self) -> bool {
        self.sort == 0 && self.filter.trim().is_empty()
    }

    /// Whether an order starts out reversed when first chosen: dates do, newest first.
    fn starts_descending(sort: usize) -> bool {
        sort == SORT_ADDED
    }

    /// Works out which songs to show, and in what order. `added` holds when each song was
    /// added to the list, where that's known.
    fn arrange(&mut self, songs: &[Song], added: &[i64]) {
        let needle = self.filter.trim().to_lowercase();
        let mut map: Vec<usize> = (0..songs.len())
            .filter(|&i| {
                let song = &songs[i];
                needle.is_empty()
                    || song.title.to_lowercase().contains(&needle)
                    || song.artist_label().to_lowercase().contains(&needle)
                    || song.album.to_lowercase().contains(&needle)
            })
            .collect();
        // On Songs, "Date added, newest first" is the page's own album-day block order: keep it
        // rather than reversing same-day ties (while leaving the sort button's choice untouched).
        if self.sort != 0 && !(self.key == "songs" && self.sort == SORT_ADDED && self.descending) {
            // Downloads' own order is newest first, so an album downloaded whole stands last track first:
            // under an artist its songs go by album and track instead.
            if self.key == "downloads" && self.sort == 2 {
                map.sort_by_cached_key(|&i| (songs[i].album.to_lowercase(), songs[i].album_place()));
            }
            let keep_ties = self.key == "songs"
                || self.key.starts_with("artist-songs:")
                || ((self.key == "liked"
                    || self.key.starts_with("playlist:")
                    || self.key == "downloads"
                    || self.key.starts_with("mix:"))
                    && matches!(self.sort, 2 | 3));
            if keep_ties && self.descending {
                // Reverse only the chosen key (on Songs and an artist's "All songs" for every sort,
                // and on Liked songs, playlists, Downloads, and mixes for Artist and Album) so ties
                // and tracks within each album stay in forward order instead of flipping albums
                // backwards (BA9 / ALL-SONGS-ZA / WIN-ALBUM-ZA / WIN-DOWNLOADS-ZA). Date added,
                // Title, and Duration on Liked songs, playlists, Downloads, and mixes keep their
                // full reversal below so the last song added stays on top.
                use std::cmp::Reverse;
                map.sort_by_cached_key(|&i| {
                    let song = &songs[i];
                    match self.sort {
                        1 => (Reverse(song.title.to_lowercase()), Reverse(0i64), 0, 0),
                        2 => (Reverse(song.artist_label().to_lowercase()), Reverse(0i64), 0, 0),
                        3 => {
                            let (disc, track) = song.album_place();
                            (Reverse(song.album.to_lowercase()), Reverse(0i64), disc, track)
                        }
                        4 => (Reverse(String::new()), Reverse(i64::from(song.duration)), 0, 0),
                        _ => (Reverse(String::new()), Reverse(added.get(i).copied().unwrap_or(0)), 0, 0),
                    }
                });
            } else {
                let key = |i: &usize| -> (String, i64, u32) {
                    let song = &songs[*i];
                    match self.sort {
                        1 => (song.title.to_lowercase(), 0, 0),
                        2 => (song.artist_label().to_lowercase(), 0, 0),
                        3 => {
                            let (disc, track) = song.album_place();
                            (song.album.to_lowercase(), i64::from(disc), track)
                        }
                        4 => (String::new(), i64::from(song.duration), 0),
                        _ => (String::new(), added.get(*i).copied().unwrap_or(0), 0),
                    }
                };
                // A stable sort, so songs that tie keep the list's own order.
                map.sort_by_cached_key(key);
                if self.descending {
                    map.reverse();
                }
            }
        }
        self.map = map;
    }
}

/// The rows as drawn before a change to the list (`Controller::patch_tracks`).
#[derive(Clone, Copy)]
enum Before<'a> {
    /// The page as it was.
    Page(&'a PageData),
    /// The same page changed where it is: where each of its songs went (None: taken out), and
    /// how many it had.
    Moved(&'a dyn Fn(usize) -> Option<usize>, usize),
}

#[cfg(test)]
thread_local! {
    /// Song rows made (`track_row_at`): B6's tests count them.
    pub(crate) static ROWS_MADE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Lets go of a page no longer wanted: a long list's away from the window's thread, where
/// freeing thousands of songs costs a frame (B6).
pub(crate) fn let_go(page: PageData) {
    if page.songs.len() > 2_000 {
        std::thread::spawn(move || drop(page));
    }
}

/// Whether this song of the page is known not to be in the library: an entry the music server keeps
/// for a song it lacks, or a row that only names one, once there was a copy of the library to go by.
fn not_here(page: &PageData, song: &Song) -> bool {
    crate::ids::not_in_library(song) || page.looked_up && song.id.is_empty()
}

/// Whether two songs draw the same song row: all of them that `Controller::track_row` and
/// `track_row_at` show (the rest of a song is not drawn in its row).
fn same_row(a: &Song, b: &Song) -> bool {
    a.id == b.id
        && a.title == b.title
        && a.artist_label() == b.artist_label()
        && a.artist_link() == b.artist_link()
        && a.artists == b.artists
        && a.album == b.album
        && a.album_id == b.album_id
        && a.cover_art == b.cover_art
        && a.duration == b.duration
        && a.track == b.track
        && a.starred.is_some() == b.starred.is_some()
        && a.suffix == b.suffix
        && a.bit_rate == b.bit_rate
}

/// Something offered under the search box.
#[derive(Clone)]
enum Suggestion {
    /// An artist or an album.
    Card(CardData),
    Song(Song),
}

struct HistoryEntry {
    route: Route,
    scroll: f32,
}

#[derive(Default)]
struct Nav {
    december_entry: Option<Route>,
    // The parent can be shorter than the saved offset until its read arrives.
    returning: Option<f32>,
    history: Vec<HistoryEntry>,
    index: usize,
    /// Bumped on every page change so late responses for an old page are dropped.
    generation: u64,
    /// Names learned from clicks while there is no copy of the library yet, so Back and refresh
    /// on a waiting performer's page keep their name instead of falling back to "Artist".
    artist_names: HashMap<String, String>,
}

/// A page whose reading had no answer, while the server is asked whether it is there.
struct LostPage {
    /// The opening it was read for (`Nav::generation`).
    generation: u64,
    /// A stored copy is on screen, and stays.
    shown: bool,
    /// It had been read again by itself already: not another time.
    again: bool,
    scroll: f32,
    /// What the page shows with the server away. (Gone once it was said.)
    says: Option<Box<dyn FnOnce(&Rc<Controller>)>>,
}

/// A page whose reading had no answer waits this long for the server to say whether it is there.
const LOST_PAGE_WAIT: Duration = Duration::from_secs(3);

/// A cached page younger than this is shown as is. Older copies are still shown at once, and
/// checked against the server in the background.
const FRESH_FOR: Duration = Duration::from_secs(30);
/// Pages kept in memory before the oldest are dropped.
const MEMORY_PAGES: usize = 300;
/// Cached pages bigger than this aren't written to disk.
const DISK_PAGE_LIMIT: usize = 3 * 1024 * 1024;
/// A search beyond the library that has no answer by then says so. (Its call goes on being
/// asked for 12 s while the server is busy, and may take some seconds itself.)
const SEARCH_WAIT: Duration = Duration::from_secs(20);

#[cfg(any(windows, test))]
#[derive(Clone, PartialEq, Eq)]
struct TrayState {
    shown: bool,
    playing: bool,
    has_track: bool,
    /// Its buttons do something: not for a song of a Jam whose host alone chooses what plays.
    can_press: bool,
    starred: bool,
    /// The song's like is known by its id (C58: not in the window for a song known only by
    /// its title and artist); else the taskbar's like button is blank and takes no press.
    can_like: bool,
    title: slint::SharedString,
    artist: slint::SharedString,
}

pub struct Controller {
    pub ui: ui::MainWindow,
    pub paths: Paths,
    pub api_pool: Pool,
    /// For what a person asks for and takes back: a press never waits for a page to load.
    requests_pool: Pool,
    /// For changes to playlists, one at a time and in the order they were made, so a later
    /// change is always applied to what an earlier one left.
    playlist_pool: Pool,
    /// The last change to a playlist that can still be taken back, and when it was made.
    pub undo: RefCell<Option<(Instant, Undo)>>,
    /// For looking things up in the copy of the library kept on this PC, which needs no
    /// network and so shouldn't wait behind anything that does.
    quick_pool: Pool,
    pub art_pool: Pool,
    pub download_pool: Pool,
    /// For lyrics fetched ahead, one song at a time and those of the newest queue first.
    pub lyrics_pool: Pool,
    /// The choices under way in the player: who chose what is being done to it now, from
    /// which both that order and whose the queue is are worked out (see `ways`).
    pub ways: crate::ways::Choices,
    pub(crate) link: crate::link::Link,
    pub downloads: RefCell<crate::downloads::Downloads>,
    pub covers: Covers,
    pub engine: Engine,
    /// Whose words `engine`'s are, in tests.
    #[cfg(test)]
    player_window: test_loop::PlayerWindow,
    pub settings: RefCell<Settings>,
    pub playback: RefCell<Playback>,
    pub playlists: RefCell<Vec<Playlist>>,
    /// What the page on screen was built from; the source for play and menu actions.
    pub page: RefCell<PageData>,
    pub tracks_model: Rc<VecModel<ui::Track>>,
    pub track_view: RefCell<TrackView>,
    /// When each of the page's songs was added to its list (0 where unknown); empty on
    /// pages that have no such date.
    page_added: RefCell<Vec<i64>>,
    /// The app's own note of when songs were added to playlists.
    pub added: RefCell<crate::added::Added>,
    /// Set just before `play_songs` by callers that know where the songs came from: the
    /// page's route key, and each song's position in that page's list.
    pub play_from: RefCell<Option<crate::playback::PlayFrom>>,
    /// Rows of the song list that are selected, and the row a Shift-click extends from.
    pub selection: RefCell<std::collections::BTreeSet<usize>>,
    selection_anchor: Cell<Option<usize>>,
    /// The row the keyboard is on.
    selection_cursor: Cell<Option<usize>>,
    /// The song a drag of the page's rows began on, and which copy of it (D3): the drag acts
    /// on that song wherever the list has moved it, or (a reorder) on nothing.
    drag_from: RefCell<Option<(String, usize)>>,
    pub queue_model: Rc<VecModel<ui::Track>>,
    /// The queue as `show_queue` last had it, from the song that plays: each song's id as a
    /// number, to see where the keyboard's song has gone (C101).
    pub queue_shown: RefCell<Vec<u64>>,
    /// Delete was pressed on a row of it, and what it is without that song is not shown yet:
    /// that song's number, as in `queue_shown` (C102: for that song only).
    pub queue_deleted: Cell<Option<u64>>,
    /// The first few rows of the queue, for Now Playing's glance at what's next.
    pub up_next_model: Rc<VecModel<ui::Track>>,
    /// Which rows of the song list on screen show each song, so one song's rows can be
    /// brought up to date without going through the whole list. Emptied when the list is
    /// rebuilt and filled in again when next needed.
    pub track_places: RefCell<HashMap<String, Vec<usize>>>,
    /// The downloads are on their way to another folder; nothing new is started meanwhile.
    pub moving_downloads: Cell<bool>,
    /// How the signed-in account's downloads stand with a move of them that a start found
    /// stopped (C57-3): while it is being finished or can't be settled, nothing that would
    /// write their list goes ahead.
    pub move_standing: RefCell<nexus_core::moving::Standing>,
    /// The mix made to rules whose menu is open.
    pub menu_rule: Cell<Option<u64>>,
    /// What sharing has said in Account (`sync_says`). Diagnostics drains these as typed counts
    /// on the window.
    pub said: RefCell<std::collections::VecDeque<(i64, String)>>,
    /// Something to say once the window is up (the settings file was damaged, say).
    startup_note: RefCell<Option<String>>,
    /// Songs that have been played, newest first, including the one playing now.
    pub history: RefCell<Vec<config::Played>>,
    pub history_model: Rc<VecModel<ui::Track>>,
    pub grid_model: Rc<VecModel<ui::CardRow>>,
    pub grid_columns: Cell<usize>,
    pub grid_loading: Cell<bool>,
    /// Likes changed in this session, ahead of whatever cached responses still say.
    pub stars: RefCell<HashMap<String, bool>>,
    /// When the sleep timer will pause playback.
    pub sleep_at: Cell<Option<Instant>>,
    /// The sleep timer is set to pause when the current song ends.
    pub sleep_after_song: Cell<bool>,
    pub menu: RefCell<crate::actions::MenuState>,
    pub prompt: RefCell<Option<crate::actions::PromptAction>>,
    pub lyrics: RefCell<crate::playback::LyricsState>,
    /// Songs whose lyrics have been fetched ahead in this session.
    pub lyrics_asked: RefCell<std::collections::HashSet<String>>,
    /// Coordinates the single-threaded lyrics prefetch pool with queue and offline changes.
    pub(crate) lyrics_ahead: std::sync::Arc<std::sync::Mutex<crate::playback::LyricsAhead>>,
    #[cfg(windows)]
    pub media: RefCell<Option<crate::media::MediaKeys>>,
    client: RefCell<Option<Client>>,
    /// The folder the signed-in person's things are kept under (`config::SignedIn::folder`).
    folder: RefCell<String>,
    /// Moved at every account entered and left: a late result of work begun for the account
    /// before is not taken for this one's (the review's MUST 16).
    pub turn: Cell<u64>,
    nav: RefCell<Nav>,
    cache: RefCell<HashMap<String, (Instant, PageData)>>,
    /// Pages being fetched ahead of a click, so a hover doesn't fetch the same thing twice.
    prefetching: RefCell<HashSet<String>>,
    /// How often the pages that hold something of Requests were wiped (`requests_changed`), for
    /// the workers to look at: a page fetched since before a wipe is not left on disk (`store_fetched`).
    wipes: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Liked songs and the playlists, kept up to date on screen (C59).
    own_lists: own_lists::OwnLists,
    likes: likes::LikeLedger,
    pub(crate) jam: jam::JamSide,
    guest: jam_guest::GuestSide,
    toast_timer: slint::Timer,
    pub tick_timer: slint::Timer,
    update_timer: slint::Timer,
    update_retry_timer: slint::Timer,
    /// A check for an update out of turn (`look_for_an_update_again`), waiting until it may be made.
    update_again_timer: slint::Timer,
    automatic_update_in_flight: Cell<bool>,
    /// Changes waiting to be sent to the server.
    pub pending: RefCell<Vec<crate::offline::Pending>>,
    /// The held changes being sent to the server right now.
    pub sending: RefCell<Vec<crate::offline::Pending>>,
    /// The server isn't answering.
    pub unreachable: Cell<bool>,
    /// What the page on screen says of a server out of reach (C89, `offline::reworded`).
    pub page_away: RefCell<String>,
    /// "Try again" from the offline chip is asking the server now (W27).
    pub retrying: Cell<bool>,
    pub reconnect_timer: slint::Timer,
    /// Runs out when the music server's own wait does (`wait_while_busy`).
    pub busy_timer: slint::Timer,
    /// Music checks in this account turn, and the earliest next check prompted by a failed page.
    pub server_checks: RefCell<std::sync::Arc<()>>,
    pub gateway_check_after_ms: Cell<u64>,
    /// The page on screen, its reading lost, while the server is asked (`page_lost`).
    lost_page: RefCell<Option<LostPage>>,
    /// Set for the one `show` that reads a lost page again: whether a stored copy is on screen.
    reread: Cell<Option<bool>>,
    /// Waits before asking again for a song whose stream stopped arriving.
    pub retry_timer: slint::Timer,
    /// Search: what's on offer under the search box, a count that tells a late answer from
    /// the current one, and the timer and flag for keeping the library copy up to date.
    /// How the last import of playlists went, as a page to show, and the songs it couldn't find.
    import_report: RefCell<Option<PageData>>,
    /// The import under way, if it still is, and the sign-in (`turn`) it is for.
    importing: RefCell<(u64, std::sync::Weak<()>)>,
    import_missing: RefCell<Vec<asking::ImportMissing>>,
    /// The same songs with the playlist each belongs in: (album, the song for that playlist).
    /// The copy of the library and the artist whose page could not be brought up to it (C98).
    arrived_in_vain: RefCell<Option<(u64, String)>>,
    /// What is known of the person's requests, and what of them is still to be told.
    asking: asking::Asking,
    sampling: sampling::Sampling,
    sounds: RefCell<sounds::Sounds>,
    /// Counts ticks, to refresh the Requests page now and then while it's open.
    requests_ticks: Cell<u32>,
    requests_was_visible: Cell<bool>,
    /// Settings, Account, Device name: what is in the box and not yet kept (W-SMALL).
    device_name_typed: RefCell<Option<String>>,
    requests_check_ticks: Cell<u32>,
    /// The search on screen: everything it found, which kind of result it's narrowed to
    /// (see `pages::SEARCH_FILTERS`), and the words that choice belongs to.
    search_whole: RefCell<Option<PageData>>,
    /// The (query, copy number) currently being looked up in this PC's copy of the library (OL1).
    search_looking: RefCell<Option<(String, u64)>>,
    lyric_search: lyric_search::State,
    search_filter: Cell<usize>,
    search_filter_query: RefCell<String>,
    /// Songs kept on this PC as they're played, what fetches the next few ahead of time,
    /// and counters that pace the two.
    pub song_cache: crate::songcache::SongCache,
    pub fetch_ahead: crate::songcache::Ahead,
    pub keep_ticks: Cell<u32>,
    pub keep_rounds: Cell<u32>,
    suggestions: RefCell<Vec<Suggestion>>,
    // The existing journal counts only what ordinary search returned.
    ordinary_suggestions: Cell<usize>,
    preview_count: Cell<u64>,
    /// The same count, where the search thread can see it: a search that is no longer the
    /// newest when its turn comes isn't run.
    preview_latest: std::sync::Arc<std::sync::atomic::AtomicU64>,
    library_timer: slint::Timer,
    library_busy: Cell<bool>,
    /// A song that showed to be gone while a look was under way (`library_lost`).
    lost_meanwhile: RefCell<Option<String>>,
    /// An arrival was observed while a library refresh was already in flight: run one more
    /// refresh as soon as it finishes so Play waits for a refresh begun after the arrival.
    arrival_refresh_needed: Cell<bool>,
    pub(crate) library_reads: Cell<crate::search::Reads>,
    /// For the look that reads what had to wait: so the last of what arrives is seen too, whatever
    /// else looks meanwhile.
    pub(crate) library_later: slint::Timer,
    /// How many looks in a row ended with no copy of the library here, and whether any look has.
    library_misses: Cell<Pace>,
    /// Sharing with the person's other devices (see `sync`), and what is said in Account when
    /// this PC isn't sharing as it should.
    pub(crate) sharing: crate::sync::shared::Sharing,
    pub sync_note: RefCell<String>,
    /// Whose the queue in the player is (another device's, taken up and not touched here
    /// since: kept with the queue's place between runs).
    pub queue_owner: crate::sync::QueueOwner,
    /// When the queue last changed here (or, for one taken from another device, there).
    pub queue_stamp: Cell<i64>,
    /// The number of the queue that is in the player now, for a move of music that waits
    /// for the sound of the queue it put in and of no other (`link`). **It moves at one
    /// point, `Controller::whole_queue`, each time a whole queue is in the player in
    /// place of what was there**: something chosen to play, a queue from another device
    /// or the server, the queue brought back at a start, the player emptied. Changing a
    /// queue in place (adding, removing, moving, shuffling, following its list) keeps it.
    pub queue_number: Cell<u64>,
    /// The shape (see `config::queue_shape`) of the queue as last written to disk.
    pub queue_saved: Cell<u64>,
    /// While set, emptying the queue leaves the saved copy alone.
    pub keep_saved_queue: Cell<bool>,
    /// Writes files in the background.
    pub saver: crate::saver::Saver,
    /// Set while the queue is being put in place from a saved copy, which isn't a change.
    pub queue_quiet: Cell<bool>,
    /// Whether the sound device is currently held in exclusive mode.
    pub output_exclusive: Cell<bool>,
    /// The output devices last listed in the device menu: (id, name).
    pub devices: RefCell<Vec<(String, String)>>,
    /// The newer release found by the last check, if any.
    update: RefCell<Option<crate::update::Release>>,
    offers: RefCell<nexus_core::update::Offers>,
    update_checker: crate::update::Checker,
    #[cfg(windows)]
    tray: RefCell<Option<ui::Tray>>,
    #[cfg(any(windows, test))]
    tray_state: RefCell<Option<TrayState>>,
    #[cfg(test)]
    pub(crate) tray_updates: Cell<usize>,
    /// The small player's window, once it's been opened, and whether it's showing.
    pub(crate) mini: RefCell<Option<ui::MiniPlayer>>,
    pub mini_open: Cell<bool>,
}

fn note_search_results(ticket: Option<crate::journal::SearchTicket>, page: &PageData) {
    if ticket.is_some() {
        let cards = page.lead.iter().chain(&page.shelves).map(|shelf| shelf.cards.len()).sum::<usize>();
        let library = page.songs.len() + cards;
        let outside = page.offers.len() + page.tail.iter().map(|shelf| shelf.cards.len()).sum::<usize>();
        crate::journal::search_results(ticket, library, Some(outside));
    }
}

impl Controller {
    pub fn install(ui: ui::MainWindow, paths: Paths) -> Rc<Controller> {
        let ctl = Rc::new(Self::assemble(ui, paths));
        CONTROLLER.with(|slot| *slot.borrow_mut() = Some(ctl.clone()));
        ctl.wire();
        ctl.start();
        ctl.say_startup_notes();
        ctl
    }

    pub(crate) fn assemble(ui: ui::MainWindow, paths: Paths) -> Self {
        // Files flushed on this thread are counted and, with NEXUS_TRACE, printed.
        config::mark_window_thread();
        {
            let menu = ui.global::<ui::Menu>();
            menu.on_place_sub_x(crate::actions::place_submenu_x);
            menu.on_place_sub_y(crate::actions::place_submenu_y);
        }
        let (mut settings, startup_note) = Settings::load_checked(&paths.settings);
        settings.settle_channel(crate::update::built_as_beta());
        settings.settle_update(crate::version::VERSION);
        // What writes killed part-way left beside the app's files: cleared now, once, before
        // anything is written (`config::clear_leftovers`). An account's own are cleared when
        // it is entered, before anything of it is written (`load_account`).
        {
            if let Some(dir) = paths.settings.parent() {
                config::clear_settings_leftovers(dir);
            }
            if let Some(dir) = paths.crash_log.parent() {
                config::clear_data_leftovers(dir);
            }
        }
        settings.settle_fresh(config::starts_fresh(), &paths.settings);
        ui.global::<ui::App>().set_starts_fresh(settings.starts_fresh);
        let settings_songs_dir = settings.songs_dir.clone();
        crate::mixes::set_rules(settings.rule_mixes.clone());
        crate::audio::source::clean_stale(&paths.buffers);
        // (Tests have many windows in one process: a player's words are for its own alone.)
        #[cfg(test)]
        let player_window = test_loop::PlayerWindow::new();
        #[cfg(test)]
        let player = player_window.player();
        let engine = Engine::new(paths.buffers.clone(), move |event| {
            #[cfg(test)]
            let player = player.clone();
            #[cfg(test)]
            if player.window_gone() {
                return;
            }
            post(move |ctl| {
                #[cfg(test)]
                if !ctl.player_window.has(&player) {
                    return;
                }
                ctl.on_engine_event(event);
            });
        });
        Self {
            #[cfg(test)]
            player_window,
            covers: Covers::new(paths.covers.clone()),
            api_pool: Pool::new("api", 4, false),
            requests_pool: Pool::new("requests", 2, false),
            playlist_pool: Pool::new("playlists", 1, false),
            undo: RefCell::default(),
            quick_pool: Pool::new("quick", 1, true),
            ways: Default::default(),
            link: crate::link::Link::new(),
            download_pool: Pool::new("download", 2, false),
            lyrics_pool: Pool::new("lyrics", 1, true),
            // Nobody is signed in yet: whose downloads to show is known in `enter`.
            downloads: RefCell::new(crate::downloads::Downloads::load(
                if settings.downloads_dir.is_empty() { paths.downloads.clone() } else { PathBuf::from(&settings.downloads_dir) },
                "",
            )),
            art_pool: Pool::new("art", 6, true),
            engine,
            playback: RefCell::new(Playback::new(&settings)),
            settings: RefCell::new(settings),
            playlists: RefCell::default(),
            page: RefCell::default(),
            tracks_model: Rc::new(VecModel::default()),
            track_view: RefCell::default(),
            page_added: RefCell::default(),
            added: RefCell::default(),
            play_from: RefCell::new(None),
            selection: RefCell::default(),
            selection_anchor: Cell::new(None),
            selection_cursor: Cell::new(None),
            drag_from: RefCell::default(),
            queue_model: Rc::new(VecModel::default()),
            queue_shown: RefCell::default(),
            queue_deleted: Cell::new(None),
            up_next_model: Rc::new(VecModel::default()),
            track_places: RefCell::default(),
            moving_downloads: Cell::new(false),
            move_standing: RefCell::default(),
            menu_rule: Cell::new(None),
            said: RefCell::default(),
            startup_note: RefCell::new(startup_note),
            history: RefCell::default(),
            history_model: Rc::new(VecModel::default()),
            grid_model: Rc::new(VecModel::default()),
            grid_columns: Cell::new(5),
            grid_loading: Cell::new(false),
            stars: RefCell::default(),
            sleep_at: Cell::new(None),
            sleep_after_song: Cell::new(false),
            menu: RefCell::default(),
            prompt: RefCell::new(None),
            lyrics: RefCell::default(),
            lyrics_asked: RefCell::default(),
            lyrics_ahead: std::sync::Arc::default(),
            #[cfg(windows)]
            media: RefCell::new(None),
            client: RefCell::new(None),
            folder: RefCell::new(String::new()),
            turn: Cell::new(0),
            nav: RefCell::default(),
            cache: RefCell::default(),
            prefetching: RefCell::default(),
            wipes: std::sync::Arc::default(),
            own_lists: own_lists::OwnLists::default(),
            jam: Default::default(),
            guest: Default::default(),
            likes: likes::LikeLedger::default(),
            toast_timer: slint::Timer::default(),
            tick_timer: slint::Timer::default(),
            update_timer: slint::Timer::default(),
            update_retry_timer: slint::Timer::default(),
            update_again_timer: slint::Timer::default(),
            automatic_update_in_flight: Cell::new(false),
            pending: RefCell::default(),
            sending: RefCell::default(),
            unreachable: Cell::new(false),
            page_away: RefCell::new("Can't reach your server.".into()),
            retrying: Cell::new(false),
            reconnect_timer: slint::Timer::default(),
            busy_timer: slint::Timer::default(),
            server_checks: RefCell::default(),
            gateway_check_after_ms: Cell::new(0),
            lost_page: RefCell::new(None),
            reread: Cell::new(None),
            retry_timer: slint::Timer::default(),
            import_report: RefCell::new(None),
            importing: Default::default(),
            import_missing: RefCell::default(),
            arrived_in_vain: Default::default(),
            asking: Default::default(),
            sampling: Default::default(),
            sounds: Default::default(),
            requests_ticks: Cell::new(0),
            requests_was_visible: Cell::new(true),
            device_name_typed: RefCell::new(None),
            requests_check_ticks: Cell::new(0),
            search_whole: RefCell::new(None),
            search_looking: RefCell::new(None),
            lyric_search: lyric_search::State::default(),
            search_filter: Cell::new(0),
            search_filter_query: RefCell::default(),
            // Somewhere of your choosing, if you've chosen. Then what was kept in the app's own
            // folder is of no more use, and is cleared.
            song_cache: if settings_songs_dir.is_empty() {
                crate::songcache::SongCache::new(paths.songs.clone())
            } else {
                crate::songcache::SongCache::new(paths.songs.clone()).clear();
                let _ = std::fs::create_dir_all(&settings_songs_dir);
                crate::songcache::SongCache::new(PathBuf::from(&settings_songs_dir))
            },
            fetch_ahead: crate::songcache::Ahead::new(),
            keep_ticks: Cell::new(0),
            keep_rounds: Cell::new(0),
            suggestions: RefCell::default(),
            ordinary_suggestions: Cell::new(0),
            preview_count: Cell::new(0),
            preview_latest: Default::default(),
            library_timer: slint::Timer::default(),
            library_busy: Cell::new(false),
            lost_meanwhile: RefCell::new(None),
            arrival_refresh_needed: Cell::new(false),
            library_reads: Cell::default(),
            library_later: slint::Timer::default(),
            library_misses: Cell::default(),
            sharing: Default::default(),
            sync_note: RefCell::default(),
            queue_owner: Default::default(),
            queue_stamp: Cell::new(0),
            queue_number: Cell::new(0),
            queue_quiet: Cell::new(false),
            queue_saved: Cell::new(0),
            keep_saved_queue: Cell::new(false),
            saver: crate::saver::Saver::new(),
            output_exclusive: Cell::new(false),
            devices: RefCell::default(),
            update: RefCell::new(None),
            offers: RefCell::new(Default::default()),
            update_checker: Default::default(),
            #[cfg(windows)]
            tray: RefCell::new(None),
            #[cfg(any(windows, test))]
            tray_state: RefCell::new(None),
            #[cfg(test)]
            tray_updates: Cell::new(0),
            mini: RefCell::new(None),
            mini_open: Cell::new(false),
            paths,
            ui,
        }
    }

    /// Says, once the window has had a moment to appear, anything that needs saying about
    /// how the app started: the settings file was damaged, or the app stopped by itself
    /// last time.
    fn say_startup_notes(self: &Rc<Self>) {
        // How much of the crash log has been mentioned already is kept beside it.
        let seen_file = config::crash_seen(&self.paths);
        let size = std::fs::metadata(&self.paths.crash_log).map(|meta| meta.len()).unwrap_or(0);
        let seen: u64 = std::fs::read_to_string(&seen_file).ok().and_then(|text| text.trim().parse().ok()).unwrap_or(0);
        let crashed = size > seen;
        if crashed {
            diagnostics::prior_crash(&self.paths.crash_log);
            // Whole or not at all: a number cut short would be taken for one that was seen.
            let _ = config::write_in_passing(&seen_file, size.to_string().as_bytes());
        }
        let note = self.startup_note.borrow_mut().take().or_else(|| {
            crashed.then(|| "The app stopped unexpectedly last time. “Save diagnostics” under Settings, About has what was noted.".to_string())
        });
        // (Said once ever, with whatever else is said now.)
        let links = config::no_links_note(&mut self.settings.borrow_mut().said_no_links);
        if links.is_some() {
            self.save_settings_in_passing();
        }
        let note = match (note, links) {
            (Some(note), Some(links)) => Some(format!("{note} {links}")),
            (note, links) => note.or(links.map(str::to_string)),
        };
        if let Some(note) = note {
            slint::Timer::single_shot(Duration::from_millis(1500), move || {
                with(|ctl| ctl.show_toast(note.into(), "", Some(Duration::from_secs(10)), false));
            });
        }
    }

    /// Tells the person, once ever, that the settings folder's drive can't make hard links,
    /// the first time that is found out after the app has started (`config::no_links_note`).
    #[cfg(not(windows))]
    pub fn say_no_links_once(&self) {
        let note = config::no_links_note(&mut self.settings.borrow_mut().said_no_links);
        if let Some(note) = note {
            self.save_settings_in_passing();
            self.show_toast(note.into(), "", Some(Duration::from_secs(10)), false);
        }
    }

    pub fn client(&self) -> Option<Client> {
        self.client.borrow().clone()
    }

    #[cfg(test)]
    pub(crate) fn set_test_client(&self, client: Client) {
        self.client.replace(Some(client));
    }

    /// Somebody's window: the queue and its place are kept, in files of their own.
    #[cfg(test)]
    pub(crate) fn set_test_folder(&self, folder: &str) {
        self.folder.replace(folder.into());
    }

    #[cfg(test)]
    pub(crate) fn test_window(paths: Paths) -> Rc<Self> {
        let ui = ui::MainWindow::new().unwrap();
        let ctl = Rc::new(Self::assemble(ui, paths));
        ctl.folder.replace("recap-fixture".into());
        CONTROLLER.with(|slot| slot.replace(Some(ctl.clone())));
        ctl
    }

    #[cfg(test)]
    pub(crate) fn install_test_window(self: &Rc<Self>) {
        CONTROLLER.with(|slot| slot.replace(Some(self.clone())));
    }

    #[cfg(test)]
    pub(crate) fn release_test_window(&self) {
        CONTROLLER.with(|slot| slot.take());
    }
}

#[cfg(test)]
impl Drop for Controller {
    fn drop(&mut self) {
        for pool in [
            &self.api_pool, &self.requests_pool, &self.playlist_pool, &self.quick_pool,
            &self.download_pool, &self.lyrics_pool, &self.art_pool,
        ] {
            pool.shutdown();
        }
    }
}

impl Controller {

    /// Runs a server call on the worker pool and hands the result back on the UI thread.
    pub fn request<T: Send + 'static>(
        &self,
        job: impl FnOnce(&Client) -> ApiResult<T> + Send + 'static,
        done: impl FnOnce(&Rc<Controller>, ApiResult<T>) + Send + 'static,
    ) {
        let Some(client) = self.client() else { return };
        let turn = self.turn.get();
        self.api_pool.spawn(move || {
            let result = job(&client);
            post(move |ctl| {
                // A reply for an account that has since been left (signed out, or another
                // signed in) is of no use, and is never taken for the one in now.
                if ctl.client().is_some() && ctl.turn.get() == turn {
                    done(ctl, result);
                }
            });
        });
    }

    pub fn toast(&self, text: impl Into<SharedString>) {
        self.show_toast(text.into(), "", Some(Duration::from_millis(3200)), false);
    }

    pub(crate) fn toast_note(&self, text: impl Into<SharedString>) {
        self.show_toast(text.into(), "", Some(Duration::from_millis(5200)), true);
    }

    /// What a Jam this person is in says of itself, for as long as the rules let it stand.
    pub(crate) fn toast_jam(&self, text: impl Into<SharedString>) {
        self.show_toast(text.into(), "", Some(Duration::from_millis(9_000)), true);
    }

    /// A link press's outcome. One with a reason (a refusal) is kept until read (F16 second
    /// closing round, M2): no timer takes it away; "OK" reads it.
    pub(crate) fn toast_link_outcome(&self, text: &str, refusal: bool) {
        let (action, shown_for) = if refusal { ("OK", None) } else { ("", Some(Duration::from_millis(5200))) };
        self.show_toast(text.into(), action, shown_for, true);
        self.ui.global::<ui::Toast>().set_link_outcome(true);
        self.link.toast_kept.set(refusal);
        self.sync_mini_link();
    }

    /// A toast with "Undo" on it, shown for longer so there's time to press it.
    pub fn toast_with_undo(&self, text: impl Into<SharedString>) {
        self.show_toast(text.into(), "Undo", Some(Duration::from_secs(8)), false);
    }

    pub(crate) fn offer_queue_undo(&self, before: nexus_core::queue::Lineup) {
        self.toast_with_undo("Queue cleared");
        *self.undo.borrow_mut() = Some((Instant::now(), Undo::QueueCleared(before)));
    }

    /// The queue an offered "Undo" would bring back, if there is one.
    pub(crate) fn in_queue_undo(&self, look: impl FnOnce(&mut nexus_core::queue::Lineup)) {
        if let Some((_, Undo::QueueCleared(before))) = self.undo.borrow_mut().as_mut() {
            look(before);
        }
    }

    pub(crate) fn discard_queue_undo(&self) {
        if self.drop_queue_undo() {
            // (A kept link notice the undo covered comes back: F16 M4.)
            self.link_reshow_kept();
        }
    }

    /// "Queue cleared · Undo" is showing: a link notice waits for it to end (C56 K4).
    pub(crate) fn queue_undo_showing(&self) -> bool {
        let toast = self.ui.global::<ui::Toast>();
        matches!(self.undo.borrow().as_ref(), Some((_, Undo::QueueCleared(_)))) && toast.get_visible() && toast.get_action() == "Undo"
    }

    fn drop_queue_undo(&self) -> bool {
        let mut undo = self.undo.borrow_mut();
        if matches!(undo.as_ref(), Some((_, Undo::QueueCleared(_)))) {
            *undo = None;
            let toast = self.ui.global::<ui::Toast>();
            toast.set_visible(false);
            toast.set_action("".into());
            return true;
        }
        false
    }

    /// `shown_for`: None for a toast that stays until it is acted on (a kept link notice).
    fn show_toast(&self, text: SharedString, action: &str, shown_for: Option<Duration>, wrap: bool) {
        self.drop_queue_undo();
        self.asking.forget_note();
        diagnostics::observe(diagnostics::Line::Note(diagnostics::Note::AppMessage));
        let toast = self.ui.global::<ui::Toast>();
        let was_link_outcome = toast.get_link_outcome();
        let had_mini = toast.get_visible() && !was_link_outcome && !mini_playback_status(&toast.get_text()).is_empty();
        let has_mini = !mini_playback_status(&text).is_empty();
        toast.set_link_outcome(false);
        toast.set_wrap_note(wrap);
        toast.set_text(text);
        toast.set_action(action.into());
        toast.set_visible(true);
        if was_link_outcome || had_mini || has_mini {
            self.sync_mini_link();
        }
        let Some(shown_for) = shown_for else {
            self.toast_timer.stop();
            return;
        };
        let weak = self.ui.as_weak();
        self.toast_timer.start(slint::TimerMode::SingleShot, shown_for, move || {
            with(|ctl| ctl.drop_queue_undo());
            if let Some(ui) = weak.upgrade() {
                let toast = ui.global::<ui::Toast>();
                let was_link = toast.get_link_outcome();
                let was_mini = !mini_playback_status(&toast.get_text()).is_empty();
                toast.set_visible(false);
                if was_link {
                    toast.set_link_outcome(false);
                }
                if was_link || was_mini {
                    with(|ctl| ctl.sync_mini_link());
                }
            }
            // An app toast never loses a kept link notice: it is shown again (F16 M4).
            with(|ctl| ctl.link_reshow_kept());
        });
    }

    /// Short playback status for the mini player's `mini-line`, active only during local playback:
    /// while the matching big-window toast is visible (WIN-MINI-WORDS), or the big window's bar
    /// says "Reconnecting…" (MINI-RECONNECTING).
    pub(crate) fn mini_playback_notice(&self) -> SharedString {
        if self.link_steering() || self.in_a_jam() {
            return "".into();
        }
        let toast = self.ui.global::<ui::Toast>();
        let notice = if toast.get_visible() && !toast.get_link_outcome() { mini_playback_status(&toast.get_text()) } else { "" };
        let player = self.ui.global::<ui::Player>();
        nexus_core::mini_line::in_place_of_artist(notice, player.get_playing(), player.get_reconnecting()).into()
    }

    pub(crate) fn listening_playlist_name(&self, id: &str) -> Option<String> {
        self.page.borrow().playlist.as_ref().filter(|playlist| playlist.id == id)
            .map(|playlist| playlist.name.clone())
            .or_else(|| self.playlists.borrow().iter().find(|playlist| playlist.id == id).map(|playlist| playlist.name.clone()))
    }

    /// Carries out a change to a playlist on the server. The playlist is looked at as it is
    /// there now, and the change applied to that, so songs added or removed somewhere else
    /// since the page loaded are neither lost nor mistaken for the ones meant. `expected` is
    /// what the page took the playlist to hold before the change.
    pub fn edit_playlist(self: &Rc<Self>, id: String, expected: Vec<String>, edit: crate::playlists::Edit) {
        self.edit_playlist_with_dates(id, expected, edit, None, None);
    }

    /// Removes `chosen` songs from playlist `id`, waiting for the server's yes before removing
    /// the rows, dropping counts, or showing "Removed from the playlist [Undo]" (C71 R3).
    pub(crate) fn remove_playlist_confirming(
        self: &Rc<Self>, id: String, expected: Vec<String>, chosen: Vec<(String, usize)>,
        dates: Vec<crate::added::UndoDate>,
    ) {
        self.edit_playlist_with_dates(id, expected, crate::playlists::Edit::Remove(Vec::new()), None, Some((chosen, dates)));
    }

    fn edit_playlist_with_dates(
        self: &Rc<Self>, id: String, expected: Vec<String>, mut edit: crate::playlists::Edit,
        dates: Option<Vec<crate::added::UndoDate>>, removing: Option<(Vec<(String, usize)>, Vec<crate::added::UndoDate>)>,
    ) {
        use crate::playlists::{Done, Edit, carry_out};
        let Some(client) = self.client() else { return };
        let key = format!("playlist:{id}");
        let is_remove = removing.is_some();
        let number = self.edit_waits(Box::new(|_| {}));
        let remove_dates = if let Some((chosen, undo_dates)) = removing {
            let claimed = self.start_pending_remove(number, &id, chosen);
            if claimed.is_empty() {
                let _ = self.edit_answered(number, &key);
                return;
            }
            let rows = nexus_core::own_lists::places_of(&expected, &claimed);
            edit = Edit::Remove(rows.iter().filter_map(|&row| crate::playlists::spot(&expected, row)).collect());
            self.sync_removing();
            Some(undo_dates)
        } else {
            None
        };
        let turn = self.turn.get();
        let name = self.listening_playlist_name(&id);
        let observed = crate::journal::ActionTime::now();
        // A reading of the playlist (and, for a remove, of the side bar count) asked meanwhile
        // may not have this edit (C59, C71 S2).
        self.list_changing(&key);
        if is_remove {
            self.sidebar_changing();
        }
        // Not answered by the limit, it ends as a refusal would (C66).
        self.edit_on_limit(number, {
            let id = id.clone();
            Box::new(move |ctl| {
                ctl.list_changed(&format!("playlist:{id}"));
                if is_remove {
                    ctl.sidebar_changed();
                }
                ctl.playlist_edit_failed(&id, is_remove.then_some(number), own_lists::NO_ANSWER);
            })
        });
        self.playlist_pool.spawn(move || {
            let result = carry_out(&client, &id, &expected, &edit);
            if let (Ok(Done { before, changed: true, .. }), Some(observed)) = (&result, &observed) {
                match &edit {
                    Edit::Remove(spots) => {
                        let rows = crate::playlists::positions(before, spots);
                        observed.playlist_songs(crate::journal::recap::SongsChange::Removed, &id, name.as_deref(),
                            rows.into_iter().map(|index| before[index].as_str()));
                    }
                    Edit::Insert(songs) => observed.playlist_songs(crate::journal::recap::SongsChange::Added, &id, name.as_deref(),
                        songs.iter().map(|(song, _)| song.as_str())),
                    Edit::Move { .. } => {}
                }
            }
            post(move |ctl| {
                if ctl.turn.get() != turn || (is_remove && ctl.list_is_gone(&key)) {
                    return;
                }
                // (Answered after the limit, only the server's truth is read again.)
                let late = !ctl.edit_answered(number, &key);
                if !late && !is_remove {
                    ctl.list_changed(&key);
                }
                if let Ok(Done { before, changed: true, .. }) = &result {
                    ctl.link_playlist_settled(Some(&id));
                    let (id, before, at) = (id.clone(), before.clone(), chrono::Utc::now().timestamp());
                    ctl.change_added(move |added| match dates {
                        Some(dates) => added.restored(&id, &before, &edit, &dates, at),
                        None => added.edited(&id, &before, &edit, at),
                    });
                }
                if late {
                    return;
                }
                match result {
                    Ok(Done { changed, .. }) => {
                        if let Some(undo_dates) = remove_dates {
                            let Some((_, spots, undo_wanted)) = ctl.finish_pending_remove(number) else { return };
                            if !changed {
                                ctl.sync_removing();
                                ctl.list_changed(&key);
                                ctl.sidebar_changed();
                                ctl.list_outdated(&key);
                                return;
                            }
                            let count = spots.len();
                            let before_songs = if ctl.page.borrow().playlist.as_ref().is_some_and(|p| p.id == id) {
                                Some(ctl.page.borrow().songs.clone())
                            } else {
                                ctl.kept_list(&key).map(|(_, p)| p.songs)
                            };
                            let armed = if let Some(before) = before_songs {
                                let cur_ids: Vec<&str> = before.iter().map(|s| s.id.as_str()).collect();
                                let places = nexus_core::own_lists::places_of(&cur_ids, &spots);
                                let dates = if places.len() == undo_dates.len() { undo_dates } else { ctl.added.borrow().undo_dates(&id, &before, &places) };
                                *ctl.undo.borrow_mut() = Some((Instant::now(), Undo::Removed { playlist: id.clone(), before, places, dates }));
                                true
                            } else {
                                false
                            };
                            ctl.playlist_edited_here(&id, own_lists::ListEdit::Remove(spots));
                            ctl.sync_removing();
                            ctl.list_changed(&key);
                            if undo_wanted && armed {
                                ctl.list_changed(nexus_core::own_lists::SIDEBAR);
                                ctl.undo_last();
                            } else {
                                ctl.sidebar_changed();
                                ctl.toast_with_undo(if count == 1 { "Removed from the playlist".into() } else { format!("{count} songs removed from the playlist") });
                                ctl.list_outdated(&key);
                            }
                            return;
                        }
                        ctl.list_outdated(&key);
                    }
                    // Gone, or somebody else's now.
                    Err(crate::subsonic::ApiError::Server { code: 70, .. }) => {
                        if is_remove {
                            ctl.finish_pending_remove(number);
                            ctl.list_changed(&key);
                        }
                        ctl.sidebar_changed();
                        ctl.playlist_gone(&key);
                    }
                    Err(e) => {
                        if is_remove {
                            ctl.list_changed(&key);
                            ctl.sidebar_changed();
                        }
                        ctl.playlist_edit_failed(&id, is_remove.then_some(number), &e.to_string());
                    }
                }
            });
        });
    }

    /// A playlist edit made here was not taken, or not answered by the limit (`why`).
    fn playlist_edit_failed(self: &Rc<Self>, id: &str, remove_number: Option<u64>, why: &str) {
        let key = format!("playlist:{id}");
        match remove_number {
            Some(number) => {
                self.finish_pending_remove(number);
                self.sync_removing();
                self.list_outdated(&key);
                self.toast(format!("Not removed from the playlist. {why}"));
            }
            None => {
                self.invalidate(&key);
                self.toast(format!("That didn't save. {why}"));
                if self.current_route() == Some(Route::Playlist(id.to_string())) {
                    self.refresh();
                }
            }
        }
    }

    /// Handles Ctrl+Z: while any remove for this account waits on the server, holds the undo
    /// for the latest waiting remove instead of falling through to an older edit (C71 M1/F1).
    pub fn undo_shortcut(self: &Rc<Self>) {
        if self.want_pending_remove_undo() {
            return;
        }
        self.undo_last();
    }

    /// Takes back a clear while its toast is visible, or a playlist edit from the last minute.
    pub fn undo_last(self: &Rc<Self>) {
        // A playlist's edit is not taken back offline (nor made): refused in words (B2).
        let of_a_playlist = self.undo.borrow().as_ref().is_some_and(|(_, undo)| undo.playlist().is_some());
        if of_a_playlist && self.refuse_playlist_edit_offline() {
            return;
        }
        let Some((at, undo)) = self.undo.borrow_mut().take() else { return };
        if at.elapsed() > Duration::from_secs(60) {
            return;
        }
        let toast = self.ui.global::<ui::Toast>();
        let was_visible = toast.get_visible();
        toast.set_visible(false);
        let (playlist, restored, edit, dates) = match undo {
            Undo::QueueCleared(before) => {
                toast.set_action("".into());
                if was_visible {
                    self.undo_queue_clear(before);
                }
                // A link notice that waited for this toast is shown now (C56 K4).
                self.link_reshow_kept();
                return;
            }
            Undo::Removed { playlist, before, places, dates } => {
                let ids: Vec<String> = before.iter().map(|song| song.id.clone()).collect();
                let edit = crate::playlists::restoring(&ids, &places);
                (playlist, before, edit, Some(dates))
            }
            Undo::Moved { playlist, before, from, to } => {
                // The list as it was after the move, and the move back.
                let mut ids: Vec<String> = before.iter().map(|song| song.id.clone()).collect();
                let moved = ids.remove(from);
                ids.insert(to, moved);
                let edit = crate::playlists::moving(&ids, to, from);
                (playlist, before, edit, None)
            }
        };
        // What the page (if it's still on this playlist) holds now is what the server is
        // expected to hold; then the page goes back to how it was.
        let showing = self.page.borrow().playlist.as_ref().is_some_and(|p| p.id == playlist);
        let expected: Vec<String> = if showing { self.page.borrow().songs.iter().map(|s| s.id.clone()).collect() } else { Vec::new() };
        if showing {
            // Back at once wherever the playlist is shown, its copies included (B2).
            let mut page = self.page.borrow().clone();
            page.songs = restored;
            self.playlist_page_now(&playlist, page);
        }
        self.toast("Put back");
        self.edit_playlist_with_dates(playlist, expected, edit, dates, None);
    }

    /// Saves the settings after a change the person made: flushed to the disk.
    pub fn save_settings(&self) {
        self.with_own_settings(|settings| settings.save(&self.paths.settings));
    }

    /// Saves the settings in passing, as a new queue starting does.
    pub fn save_settings_in_passing(&self) {
        self.with_own_settings(|settings| settings.save_in_passing(&self.paths.settings));
    }

    // ---- start-up and sign-in ----------------------------------------------------------------

    fn start(self: &Rc<Self>) {
        let app = self.ui.global::<ui::App>();
        let beta = if crate::update::built_as_beta() { " (beta)" } else { "" };
        app.set_app_version(format!("{}{beta}", crate::version::VERSION).into());
        let settings = self.settings.borrow().clone();
        app.set_server(settings.server.as_str().into());
        app.set_username(settings.username.as_str().into());
        app.set_queue_open(settings.queue_panel);
        self.push_settings();
        self.apply_audio_settings();
        self.ui.global::<ui::View>().set_tracks(ModelRc::from(self.tracks_model.clone()));
        self.ui.global::<ui::View>().set_grid(ModelRc::from(self.grid_model.clone()));
        self.ui.global::<ui::Player>().set_queue(ModelRc::from(self.queue_model.clone()));
        self.ui.global::<ui::Player>().set_up_next(ModelRc::from(self.up_next_model.clone()));
        self.ui.global::<ui::Player>().set_history(ModelRc::from(self.history_model.clone()));
        self.sync_history();
        self.sync_transport();
        self.sync_offline();

        let (covers_dir, pages_dir) = (self.paths.covers.clone(), self.paths.pages.clone());
        self.api_pool.spawn(move || {
            crate::covers::trim_disk(&covers_dir, 400 * 1024 * 1024);
            for server in std::fs::read_dir(&pages_dir).into_iter().flatten().flatten() {
                let dir = server.path();
                crate::search::Library::clear_stale_parts(&config::library_file(&dir));
                crate::covers::trim_disk(&dir, 48 * 1024 * 1024);
            }
        });

        // Coming back signed in is the Nexus server's component's: it starts the shared
        // library's machine from what is kept the moment the window exists, and the player is
        // handed a music login only by it (`signed_in_with`), never read here.

        let weak = Rc::downgrade(self);
        self.tick_timer.start(slint::TimerMode::Repeated, Duration::from_millis(250), move || {
            if let Some(ctl) = weak.upgrade() {
                ctl.tick();
            }
        });

        self.sync_downloads();
        self.apply_theme();
        // For looking at the window buttons on a development build, where there's no frame
        // to replace.
        #[cfg(not(windows))]
        app.set_custom_frame(std::env::var_os("NEXUS_SHOW_WINDOW_BUTTONS").is_some());
        // For looking at the layout in a window of a given size, e.g. `1000x650`.
        if let Some((width, height)) = std::env::var("NEXUS_WINDOW_SIZE").ok().and_then(|size| {
            let (width, height) = size.split_once('x')?;
            Some((width.parse::<f32>().ok()?, height.parse::<f32>().ok()?))
        }) {
            self.ui.window().set_size(slint::LogicalSize::new(width, height));
        }
        // The title bar can only be coloured once the window exists.
        #[cfg(windows)]
        slint::Timer::single_shot(Duration::from_millis(50), || {
            with(|ctl| ctl.apply_theme());
        });
        // Watch for Windows ending the session, and take over the title bar, once there is a
        // window to do it on: tried until there is (C57-2).
        #[cfg(windows)]
        watch_window(0, false);
        // Likewise the buttons on the taskbar thumbnail.
        #[cfg(windows)]
        slint::Timer::single_shot(Duration::from_millis(400), || {
            with(|ctl| {
                crate::taskbar::install(&ctl.ui);
                ctl.sync_tray();
            });
        });
        self.start_shell();
        // Look for a new version shortly after opening, then a few times a day.
        self.ui.global::<ui::Settings>().set_can_self_update(crate::update::installed_copy());
        slint::Timer::single_shot(Duration::from_secs(5), || {
            with(|ctl| ctl.check_for_updates(false));
        });
        self.update_timer.start(slint::TimerMode::Repeated, Duration::from_secs(6 * 3600), || {
            with(|ctl| ctl.check_for_updates(false));
        });
    }

    // ---- window, tray and quitting ------------------------------------------------------------

    /// Sets up what happens when the window is closed, and the tray icon.
    fn start_shell(self: &Rc<Self>) {
        // For the walks only (a development build): the app quits as its own Quit does when
        // this file appears, so that what it writes at its end is walked too (W7c item 6).
        #[cfg(debug_assertions)]
        if let Some(file) = std::env::var_os("NEXUS_TEST_QUIT_FILE") {
            std::thread::spawn(move || {
                let file = PathBuf::from(file);
                while !file.exists() {
                    std::thread::sleep(Duration::from_millis(300));
                }
                post(|ctl| ctl.quit());
            });
        }
        self.ui.window().on_close_requested(|| {
            with(|ctl| {
                // A device name still in its box is kept, as Enter keeps it (W-SMALL).
                ctl.keep_typed_device_name();
                // The window goes (to the tray, or the app ends): a sign-in form on it is
                // closed, and what was typed into it with it (SHOULD 17).
                let app = ctl.ui.global::<ui::App>();
                app.set_show_sign_in(false);
                // What was typed into the form and not sent goes too, whether the form stays
                // made or not (W7c item 13).
                app.set_form_wipe(app.get_form_wipe().wrapping_add(1));
                app.invoke_form_closed();
                // The recap dialog goes with the window: not on screen until it is back (C53).
                app.invoke_recap_hidden();
                // A2: the one-time notice, taken away without a press.
                ctl.recap_choice_gone_with_the_window();
                crate::listening::hide(ctl);
                ctl.requests_was_visible.set(false);
                if !ctl.stays_in_tray() {
                    ctl.quit();
                }
            });
            slint::CloseRequestResponse::HideWindow
        });
        #[cfg(windows)]
        if let Ok(tray) = ui::Tray::new() {
            tray.on_open(|| {
                with(|ctl| ctl.show_window());
            });
            tray.on_set_playing(|playing| {
                with(|ctl| ctl.set_playing(playing));
            });
            tray.on_next(|| {
                with(|ctl| ctl.next_track());
            });
            tray.on_previous(|| {
                with(|ctl| ctl.previous_track());
            });
            tray.on_quit(|| {
                with(|ctl| ctl.quit());
            });
            *self.tray.borrow_mut() = Some(tray);
            self.tray_state.borrow_mut().take();
            self.sync_tray();
        }
    }

    /// Paints the interface, and the window's title bar, in the chosen theme's colours.
    pub fn apply_theme(&self) {
        let colors = self.settings.borrow().theme();
        let color = |rgb: u32| slint::Color::from_argb_encoded(0xff00_0000 | rgb);
        let paint = |theme: ui::Theme| {
            theme.set_base(color(colors.base));
            theme.set_panel(color(colors.panel));
            theme.set_raised(color(colors.raised));
            theme.set_overlay(color(colors.overlay));
            theme.set_text(color(colors.text));
            theme.set_muted(color(colors.muted));
            theme.set_faint(color(colors.faint));
            theme.set_accent(color(colors.accent));
            theme.set_accent_bright(color(colors.accent_bright));
            theme.set_on_accent(color(colors.on_accent));
            theme.set_warm(color(colors.warm));
        };
        paint(self.ui.global::<ui::Theme>());
        #[cfg(windows)]
        crate::instance::tint_title_bar(self.ui.window(), colors.base, colors.muted);
        // The small player is a window of its own, with its own copy of the colours.
        if let Some(mini) = self.mini.borrow().as_ref() {
            paint(mini.global::<ui::Theme>());
            #[cfg(windows)]
            crate::instance::tint_title_bar(mini.window(), colors.base, colors.muted);
        }
    }

    // ---- the small player ----------------------------------------------------------------------

    /// Swaps the window for the small player, which stays on top of other apps.
    pub fn open_mini(self: &Rc<Self>) {
        if self.mini.borrow().is_none() {
            let Ok(mini) = ui::MiniPlayer::new() else { return self.toast("The mini player couldn't be opened.") };
            mini.on_toggle(|| {
                with(|ctl| ctl.toggle_play());
            });
            mini.on_set_playing(|playing| {
                with(|ctl| ctl.set_playing(playing));
            });
            mini.set_playing(self.ui.global::<ui::Player>().get_playing());
            mini.on_next(|| {
                with(|ctl| ctl.next_track());
            });
            mini.on_previous(|| {
                with(|ctl| ctl.previous_track());
            });
            mini.on_toggle_star(|| {
                with(|ctl| ctl.toggle_current_star());
            });
            mini.on_expand(|| {
                with(|ctl| ctl.close_mini());
            });
            // Closing it brings the full window back: the app isn't being quit.
            mini.window().on_close_requested(|| {
                with(|ctl| ctl.close_mini());
                slint::CloseRequestResponse::HideWindow
            });
            *self.mini.borrow_mut() = Some(mini);
            self.apply_theme();
        }
        if crate::link::one_host() {
            self.sync_mini_link();
        }
        self.sync_mini();
        let shown = self.mini.borrow().as_ref().is_some_and(|mini| mini.show().is_ok());
        if !shown {
            return self.toast("The mini player couldn't be opened.");
        }
        self.mini_open.set(true);
        self.sync_mini();
        // The colours of its title bar can only be set once it's on screen.
        self.apply_theme();
        crate::listening::hide(self);
        self.ui.window().set_minimized(true);
    }

    /// Puts the small player away and brings the full window back.
    pub fn close_mini(self: &Rc<Self>) {
        if !self.mini_open.replace(false) {
            return;
        }
        if let Some(mini) = self.mini.borrow().as_ref() {
            let _ = mini.hide();
        }
        self.show_window();
    }

    /// Update both transport buttons on the turn that paints local or linked playback.
    pub(crate) fn show_playing(&self, playing: bool) {
        self.ui.global::<ui::Player>().set_playing(playing);
        if let Some(mini) = self.mini.borrow().as_ref().filter(|_| !self.in_a_jam()) {
            mini.set_playing(playing);
        }
    }

    /// Paint the mini player's link state on the same turn as the main link view.
    pub(crate) fn sync_mini_link(&self) {
        let mini = self.mini.borrow();
        let Some(mini) = mini.as_ref() else { return };
        let linked = self.ui.global::<ui::Linked>();
        mini.set_can_press(self.guest_brief().is_none_or(|jam| jam.steers));
        if self.guest_mini_line(mini) {
            return;
        }
        let following = self.link_steering();
        mini.set_steering(if following { linked.get_steering() } else { "".into() });
        mini.set_awaiting_full(following && linked.get_awaiting_full());
        mini.set_transport_waiting(if following { linked.get_transport_waiting() } else { "".into() });
        mini.set_remote_sound(if following { linked.get_remote_sound() } else { "".into() });
        mini.set_following_host(following && linked.get_following_host());
        mini.set_held_reason(if following { linked.get_held_reason() } else { "".into() });
        mini.set_host_trouble(if following { linked.get_trouble() } else { "".into() });
        mini.set_press_notice(self.host_press_toast());
        mini.set_playback_notice(self.mini_playback_notice());
        mini.set_device_line(if following { linked.get_device_line() } else { "".into() });
        mini.set_device_status(if following { linked.get_device_status() } else { "".into() });
        mini.set_dimmed(following && linked.get_dimmed());
    }

    /// Tells the small player what's playing and how far through it is. Called four times
    /// a second while it's open.
    pub fn sync_mini(&self) {
        if !crate::link::one_host() {
            self.sync_mini_link();
        }
        let mini = self.mini.borrow();
        let Some(mini) = mini.as_ref() else { return };
        if self.guest_mini(mini) {
            return;
        }
        if !self.link_steering() {
            mini.set_can_like(!self.ui.global::<ui::Player>().get_track().no_heart);
        }
        let scale = mini.window().scale_factor();
        let edge = (mini.get_art_size() * scale).ceil() as i32;
        let old_request = (200.0 * scale.max(1.0)) as i32;
        let picture = |id: &str| self.covers.get(self, id, edge, old_request);
        if self.link_steering() {
            let player = self.ui.global::<ui::Player>();
            let linked = self.ui.global::<ui::Linked>();
            let track = player.get_track();
            let (position, length) = (player.get_position(), player.get_duration());
            // As the bar (C58): the clocks while the song shown is known, in the window too;
            // the heart while its like is known by the song's id.
            let details_known = linked.get_song_shown();
            mini.set_has_track(player.get_has_track());
            mini.set_song(track.title);
            mini.set_artist(track.artist);
            mini.set_starred(track.starred);
            mini.set_star_pending(track.star_pending);
            mini.set_can_like(linked.get_like_known() && !track.no_heart);
            mini.set_progress(if length > 0.0 { position / length } else { 0.0 });
            mini.set_elapsed(if details_known && player.get_has_track() { clock(position as u32).into() } else { "".into() });
            mini.set_total(if details_known && length > 0.0 { clock(length as u32).into() } else { "".into() });
            mini.set_picture(picture(&track.cover));
            return;
        }
        let pb = self.playback.borrow();
        let song = pb.current();
        mini.set_has_track(song.is_some());
        mini.set_song(song.map(|song| song.title.as_str()).unwrap_or_default().into());
        mini.set_artist(song.map(|song| song.artist_label()).unwrap_or_default().into());
        mini.set_playback_notice(self.mini_playback_notice());
        mini.set_starred(song.is_some_and(|song| self.is_starred(song)));
        mini.set_star_pending(song.is_some_and(|song| self.like_pending(&song.id)));
        let length = song.map(|song| song.duration as f64).unwrap_or(0.0);
        mini.set_progress(if length > 0.0 { (pb.position / length) as f32 } else { 0.0 });
        mini.set_elapsed(if song.is_some() { clock(pb.position as u32).into() } else { "".into() });
        mini.set_total(if length > 0.0 { clock(length as u32).into() } else { "".into() });
        mini.set_picture(picture(song.map(|song| song.cover_art.as_str()).unwrap_or_default()));
    }

    /// Whether closing the window should leave the app running in the notification area.
    fn stays_in_tray(&self) -> bool {
        #[cfg(windows)]
        let has_tray = self.tray.borrow().is_some();
        #[cfg(not(windows))]
        let has_tray = false;
        has_tray && self.settings.borrow().close_to_tray
    }

    /// Whether the taskbar's like button takes a press, as last sent (tests).
    #[cfg(test)]
    pub(crate) fn tray_can_like(&self) -> Option<bool> {
        self.tray_state.borrow().as_ref().map(|state| state.can_like)
    }

    /// Shows the tray icon only while it has a job: when closing hides the window to it.
    pub fn sync_tray(&self) {
        #[cfg(any(windows, test))]
        {
            let player = self.ui.global::<ui::Player>();
            let track = player.get_track();
            let has_track = player.get_has_track();
            let own = || TrayState {
                shown: self.settings.borrow().close_to_tray,
                playing: self.link_tray_playing().unwrap_or_else(|| player.get_playing()),
                has_track,
                can_press: has_track,
                starred: track.starred,
                can_like: !track.no_heart && (!self.link_steering() || self.ui.global::<ui::Linked>().get_like_known()),
                title: if has_track { track.title.clone() } else { "".into() },
                artist: if has_track { track.artist.clone() } else { "".into() },
            };
            let state = match self.guest_brief() {
                None => own(),
                Some(jam) => TrayState {
                    shown: self.settings.borrow().close_to_tray,
                    playing: jam.playing,
                    has_track: true,
                    can_press: jam.steers,
                    starred: false,
                    can_like: false,
                    title: jam.title.into(),
                    artist: jam.artist.into(),
                },
            };
            if self.tray_state.borrow().as_ref() == Some(&state) {
                return;
            }
            self.tray_state.replace(Some(state.clone()));
            #[cfg(test)]
            self.tray_updates.set(self.tray_updates.get() + 1);
            #[cfg(windows)]
            {
                crate::taskbar::update(state.playing, state.can_press, state.starred, state.can_like);
                if let Some(tray) = self.tray.borrow().as_ref() {
                    tray.set_shown(state.shown);
                    tray.set_playing(state.playing);
                    tray.set_has_track(state.can_press);
                    tray.set_now(if state.has_track {
                        format!("{} - {}", state.title, state.artist).into()
                    } else {
                        "".into()
                    });
                }
            }
        }
    }

    pub(crate) fn diagnostics_window_visible(&self) -> bool {
        let window = self.ui.window();
        (window.is_visible() && !window.is_minimized()) || self.mini_open.get()
    }

    /// Tries the title bar's takeover while it isn't done (`watch_window`). Its line goes to the
    /// PC's log, written by the Diagnostics worker (C68 R2, F3).
    #[cfg(windows)]
    pub(crate) fn watch_once(&self) {
        if crate::frame::taken() {
            return;
        }
        let own = !self.settings.borrow().standard_title_bar;
        for line in crate::frame::take_over(&self.ui, own) {
            diagnostics::title_bar(&self.paths, &line);
        }
        crate::frame::set_scale(self.ui.window().scale_factor());
        self.ui.global::<ui::App>().set_custom_frame(crate::frame::watching() && own);
    }

    /// Brings the window back from the tray or from behind other apps.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn show_window(self: &Rc<Self>) {
        #[cfg(windows)]
        self.watch_once();
        let was_visible = self.requests_window_visible();
        if !was_visible { crate::listening::restore(self); }
        let _ = self.ui.show();
        self.ui.window().set_minimized(false);
        // Back from the tray: the recap dialog, if drawn, is on screen again (C53).
        if self.ui.get_recap_drawn() {
            self.ui.global::<ui::App>().invoke_recap_shown();
        }
        #[cfg(windows)]
        crate::instance::focus(&self.ui);
        if !was_visible && self.requests_window_visible() {
            self.requests_was_visible.set(true);
            self.requests_ticks.set(0);
            crate::requests::refresh();
            self.look_when_due();
        }
        // Coming back to the app: see what's happened on other devices meanwhile.
        self.refresh_shared();
        self.came_to_front();
    }

    pub fn quit(self: &Rc<Self>) {
        // LEFT-PLACE B: one last save of the shared queue's place as it is now, asked for first,
        // so the phone that carries on from it starts where this PC was. The quit waits for its
        // answer within the bound it already had for the line, from now, and never past it.
        let last = self.save_shared_queue_at_leaving();
        let until = self.last_save_until();
        // One-host mode: the line says `leaving` first, so followers show nobody at once
        // rather than holding this computer for ten seconds (MUST 6). The windows go at once;
        // the app ends behind them as soon as the line has closed, bounded. Only the word is
        // handed over here: the wait for the line is a timer, which can't tick before this
        // returns.
        self.link_host_leave_then(true, move |ctl| ctl.after_last_save(last, until, Controller::finish_quit));
        // So what is local is on the disk before anything waits on another device or the
        // server (C57): the queue (its writer waited for), the settings and the downloads'
        // list. The end in `main` writes them once more, after the last of playback. Likes not
        // yet known to be on the server are written down too (C59 A2-1), and the copies of
        // the own lists still waiting are written (A2-7).
        self.likes_exit();
        self.write_lists_now();
        self.save_queue();
        self.keep_typed_device_name();
        self.save_settings();
        self.downloads.borrow_mut().save_if_due(true);
        self.saver.flush();
    }

    /// A2: the one-time notice at a server that takes choices, taken away by the window going
    /// (to the tray, or the app ending) without a press: core puts it off for this run.
    pub(crate) fn recap_choice_gone_with_the_window(&self) {
        if self.ui.get_recap_choice_drawn() {
            self.ui.global::<ui::RecapChoice>().invoke_press("closed".into());
        }
    }

    fn finish_quit(self: &Rc<Self>) {
        // From the first moment of shutting down, nothing more is asked of the Nexus server:
        // no ask is granted its send, no new helper starts, and what is running is ended by
        // its supervisor or at the end (`shutdown`).
        crate::nexus::quitting();
        self.save_queue();
        // (The settings are written once, waiting for the disk, as the app ends: `main`.)
        let _ = slint::quit_event_loop();
    }

    /// Windows ends the session (`session`): it may end the process as soon as this returns,
    /// and `main`'s end never runs, so everything a close saves is saved here (C57-2). What
    /// can't be had again comes first, in milliseconds: the word to the line, then what is
    /// local, as `quit` has it, and the journal's last records. Then what waits on others, each
    /// bounded: the line's close (at most 2 s; it ends as soon as the line has closed) and the
    /// diagnostics' last checkpoint (at most 5 s). (The Nexus server's helpers are ended after
    /// this, by `session`, as `main` ends them: at most 2 s for an in-flight start and 2 s for
    /// all helpers together.)
    #[cfg(windows)]
    pub(crate) fn end_windows_session(self: &Rc<Self>) {
        let waits = self.link_host_leave_word();
        // LEFT-PLACE B: the last save of the shared queue's place, waited for after the line,
        // within the same bound from here.
        let last = self.save_shared_queue_at_leaving();
        let until = self.last_save_until();
        self.likes_exit();
        self.write_lists_now();
        self.save_queue();
        self.keep_typed_device_name();
        self.save_settings();
        self.downloads.borrow_mut().save_if_due(true);
        self.saver.flush();
        crate::journal::finish();
        self.link_host_leave_wait(waits);
        self.last_save_wait(last, until);
        self.finish_quit();
        self.saver.flush();
        diagnostics::finish(self);
    }

    // ---- updates -------------------------------------------------------------------------------

    /// Asks GitHub whether a newer version exists. `manual` is a check the user asked for:
    /// it also runs in Offline mode, and reports problems instead of staying quiet.
    pub fn check_for_updates(self: &Rc<Self>, manual: bool) {
        // Offline mode means not going online for anything, unless asked to directly.
        if !manual && (!self.settings.borrow().check_updates || self.settings.borrow().offline || self.automatic_update_in_flight.get()) {
            return;
        }
        if self.offers.borrow().busy() {
            return;
        }
        let page = self.ui.global::<ui::Settings>();
        match self.update_checker.before(manual) {
            CheckDecision::Request => {}
            CheckDecision::Skip => return,
            CheckDecision::Show(limit) => {
                page.set_update_status(crate::update::local_rate_limit_message(limit).into());
                return;
            }
        }
        if manual {
            page.set_update_status("Checking…".into());
        } else {
            // A regular automatic check can use the retry if it is already due.
            if self.update_checker.take_automatic_retry() {
                self.update_retry_timer.stop();
            }
            self.automatic_update_in_flight.set(true);
        }
        let beta = self.settings.borrow().beta_channel();
        let ticket = self.offers.borrow().ticket();
        let checker = self.update_checker.clone();
        self.api_pool.spawn(move || {
            use crate::update::CheckOutcome;
            let outcome = checker.check(beta, manual);
            post(move |ctl| {
                if !manual {
                    ctl.automatic_update_in_flight.set(false);
                }
                let page = ctl.ui.global::<ui::Settings>();
                let result = match outcome {
                    CheckOutcome::Finished(result) => result,
                    CheckOutcome::Held(limit) => {
                        ctl.show_limited_update_check(limit, manual, ticket);
                        return;
                    }
                    CheckOutcome::Limited(recorded) => {
                        if recorded.changed {
                            diagnostics::fault(FaultPlace::Updates, FaultShape::Refused);
                            crate::update::trace_rate_limit(recorded.limit);
                        }
                        ctl.schedule_update_retry();
                        ctl.show_limited_update_check(recorded.limit, manual, ticket);
                        return;
                    }
                };
                if let Err(reason) = &result {
                    diagnostics::fault(FaultPlace::Updates, reason.fault_shape());
                }
                let found = match &result {
                    Ok(release) => release.as_ref().map(|release| (release.chosen, release.beta)),
                    Err(_) => {
                        // Errors change no offer; a check begun before a change of channel says nothing.
                        if ctl.offers.borrow().ticket() != ticket {
                            return;
                        }
                        if let Err(reason) = result {
                            if manual || reason == crate::update::CheckError::Refused {
                                page.set_update_status(format!("Couldn't check for updates. {reason}").into());
                            }
                        }
                        return;
                    }
                };
                let answered = ctl.offers.borrow_mut().answered(ticket, found);
                match (answered, result) {
                    (Answered::Stale, _) => {}
                    (Answered::Offered { .. }, Ok(Some(release))) => ctl.show_update_offer(release),
                    _ => {
                        ctl.clear_update_offer();
                        page.set_update_status("You have the latest version.".into());
                    }
                }
            });
        });
    }

    /// A check out of turn, by itself: a sign-in failed, or Offline mode has ended. The ordinary
    /// ones are 6 hours apart, one that failed too, and the sign-in screen has no "Check for
    /// updates": what repairs signing in must not be that long in coming. Core says when it may
    /// be made; asked for again meanwhile, it is still the one.
    pub(crate) fn look_for_an_update_again(&self) {
        {
            let settings = self.settings.borrow();
            if !settings.check_updates || settings.offline {
                return;
            }
        }
        self.update_again_timer.start(slint::TimerMode::SingleShot, self.update_checker.again_delay(), || {
            with(|ctl| ctl.check_for_updates(false));
        });
    }

    #[cfg(test)]
    pub(crate) fn an_update_is_to_be_looked_for(&self) -> bool {
        self.update_again_timer.running()
    }

    /// Puts `release` on offer: in About, on the sign-in screen, and as the dot on the cog.
    fn show_update_offer(&self, release: crate::update::Release) {
        let (app, page) = (self.ui.global::<ui::App>(), self.ui.global::<ui::Settings>());
        page.set_update_download_failed(false);
        page.set_update_version(release.version.as_str().into());
        let named = if release.beta { "Beta" } else { "Version" };
        let again = if self.settings.borrow().update_started == release.version { " Installing it didn't work last time." } else { "" };
        page.set_update_status(format!("{named} {} is available.{again}", release.version).into());
        app.set_update_available(true);
        // Mention each new version once; after that the dot on the cog is enough. Not while the
        // sign-in screen, or the one for no music sign-in, is up: the offer is on it, and
        // Settings can't be opened from there.
        let no_settings = app.get_show_sign_in() || (!app.get_signed_in() && !app.get_nexus_starting());
        if !no_settings && self.settings.borrow().update_notified != release.version {
            self.settings.borrow_mut().update_notified = release.version.clone();
            self.save_settings_in_passing();
            let beta = if release.beta { "beta " } else { "" };
            self.toast(format!("Nexus Music {beta}{} is available. Open Settings to update.", release.version));
        }
        *self.update.borrow_mut() = Some(release);
    }

    fn show_limited_update_check(&self, limit: nexus_core::update::RateLimit, manual: bool, ticket: u64) {
        if manual && self.offers.borrow().ticket() == ticket {
            self.ui.global::<ui::Settings>().set_update_status(crate::update::local_rate_limit_message(limit).into());
        }
    }

    fn schedule_update_retry(&self) {
        let Some(delay) = self.update_checker.automatic_retry_delay() else { return };
        self.update_retry_timer.start(slint::TimerMode::SingleShot, delay, || {
            with(|ctl| {
                if ctl.update_checker.take_automatic_retry() {
                    ctl.check_for_updates(false);
                } else {
                    // The wall clock may have moved or another reply extended the hold.
                    ctl.schedule_update_retry();
                }
            });
        });
    }

    /// No offer on screen: no version, no button, no dot on the cog.
    fn clear_update_offer(&self) {
        *self.update.borrow_mut() = None;
        let page = self.ui.global::<ui::Settings>();
        page.set_update_version("".into());
        page.set_update_status("".into());
        page.set_update_download_failed(false);
        page.set_update_busy(false);
        self.ui.global::<ui::App>().set_update_available(false);
    }

    /// Beta is looked at from the next check. Stable takes back a beta on offer at once, even
    /// one being downloaded, and never goes down: a release on offer stays. Either choice
    /// drops the answers of checks already under way.
    fn set_update_channel(self: &Rc<Self>, beta: bool) {
        self.change_setting(true, |s| s.update_channel = config::UPDATE_CHANNELS[beta as usize].into());
        let page = self.ui.global::<ui::Settings>();
        if self.offers.borrow_mut().channel_changed(beta) {
            self.clear_update_offer();
        } else if page.get_update_status() == "Checking…" {
            page.set_update_status("".into());
        }
    }

    /// Downloads the new version's installer and hands over to it. Only the offer on screen,
    /// and a beta only while Beta is chosen (`Offers` decides), is run or opened.
    fn install_update(self: &Rc<Self>) {
        let Some(release) = self.update.borrow().clone() else { return };
        let beta = self.settings.borrow().beta_channel();
        let Some(offer) = self.offers.borrow().offer().filter(|offer| self.offers.borrow().allowed(*offer, beta)) else {
            return self.clear_update_offer();
        };
        let page = self.ui.global::<ui::Settings>();
        if page.get_update_download_failed() {
            return crate::update::open_in_browser(&release.page);
        }
        let installer = match (&release.installer, crate::update::installed_copy()) {
            (Some(installer), true) => installer.clone(),
            // A portable copy, or a release without an installer: show where to get it.
            _ => return crate::update::open_in_browser(&release.page),
        };
        if self.offers.borrow_mut().start_download(beta) != Some(offer) {
            return;
        }
        page.set_update_busy(true);
        page.set_update_status("Downloading the update…".into());
        std::thread::spawn(move || {
            let mut last = -1;
            let result = crate::update::download(&installer, |fraction| {
                let percent = (fraction * 100.0) as i32;
                if percent != last {
                    last = percent;
                    post(move |ctl| {
                        if ctl.offers.borrow().offer() == Some(offer) {
                            let text = format!("Downloading the update… {percent}%");
                            ctl.ui.global::<ui::Settings>().set_update_status(text.into());
                        }
                    });
                }
            });
            post(move |ctl| {
                let page = ctl.ui.global::<ui::Settings>();
                // Checked here, on the window's thread, immediately before anything is run.
                let beta = ctl.settings.borrow().beta_channel();
                let done = ctl.offers.borrow_mut().download_done(offer, beta);
                if let Downloaded::Superseded { held_busy } = done {
                    if let Ok(path) = &result {
                        let _ = std::fs::remove_file(path);
                    }
                    if held_busy {
                        page.set_update_busy(false);
                    }
                    return;
                }
                page.set_update_busy(false);
                let path = match result {
                    Ok(path) => path,
                    Err(error) => {
                        diagnostics::fault(FaultPlace::Updates, error.shape);
                        page.set_update_download_failed(true);
                        page.set_update_status("The update couldn't be downloaded. Get it from the release page.".into());
                        return;
                    }
                };
                // The settings are on the disk first, as 0.40.10 had them, with what is tried now:
                // offered again, it didn't work (`show_update_offer`).
                ctl.settings.borrow_mut().update_started = release.version;
                ctl.save_settings();
                // Started while the app is fully alive, so that however its end goes the
                // installer is already running. The installer waits for the end (its saves,
                // the journal, the goodbye) before it replaces anything, and ends a copy still
                // running after its bound (installer/nexus-music.nsi, C57).
                match crate::update::run_installer(&path) {
                    // The installer replaces the program and opens the new version.
                    Ok(()) => ctl.quit(),
                    Err(reason) => {
                        diagnostics::fault(FaultPlace::Updates, FaultShape::Unavailable);
                        // Don't leave the user stuck: the same file is one click away in a browser.
                        page.set_update_status(format!("Couldn't start the installer: {reason} The download page has been opened instead.").into());
                        if let Some(release) = ctl.update.borrow().as_ref() {
                            crate::update::open_in_browser(&release.page);
                        }
                    }
                }
            });
        });
    }

    /// Signs in with a music login the Nexus server's machine has handed the player (design
    /// 9.4; its `Hand::Login`, the only way a login reaches the player), for the person whose
    /// things are under `folder`. `handed` is the login's number and the generation it was handed under: what a
    /// refusal of it carries back. Never called by anything that plays.
    pub(crate) fn signed_in_with_profile(
        self: &Rc<Self>,
        music: &config::MusicLogin,
        handed: (u64, u64),
        folder: &str,
        nexus: &str,
        email: &str,
        profile: crate::sync::shared::Opened,
        fresh_sign_in: bool,
    ) {
        let client = Client::from_pair(&music.server, &music.username, &music.salt, &music.token);
        client.handed_as(handed);
        if self.client().is_some() {
            self.leave("");
        }
        {
            let mut settings = self.settings.borrow_mut();
            settings.server = client.server().to_string();
            settings.username = client.username().to_string();
            settings.sign_in_address = nexus.to_string();
            settings.sign_in_email = email.to_string();
        }
        self.save_settings();
        *self.folder.borrow_mut() = folder.to_string();
        self.covers.reset();
        self.install_shared_profile(profile);
        if fresh_sign_in {
            // A failed check for the outgoing music account is not a check for this one.
            self.unreachable.set(false);
            self.reconnect_timer.stop();
            self.busy_timer.stop();
        }
        self.enter(client, None, fresh_sign_in);
        if fresh_sign_in {
            self.sync_offline();
        }
        // The server is plainly worth asking: stop treating it as out of reach, and send
        // whatever was being held for it.
        self.check_connection();
    }

    /// The machine set the login of this number aside (design 6.3): nothing more is begun with
    /// it, if it is the one in use.
    pub fn music_set_aside(&self, count: u64, generation: u64) {
        if let Some(client) = self.client()
            && client.handed() == (count, generation)
        {
            client.set_aside();
        }
    }

    /// The music server refused `client`'s sign-in (`Client::was_refused`): it sends nothing
    /// more. If it is the login in use (the same gate, whichever agent saw the refusal: the
    /// connection measurement's too), what is on this PC plays, and the machine is told, with
    /// the number and generation **that** login was handed under when the refusal was seen.
    pub fn music_refused(self: &Rc<Self>, client: &Client, handed: (u64, u64)) {
        if !self.client().is_some_and(|current| current.is(client)) {
            return;
        }
        self.set_unreachable(true);
        let (count, generation) = handed;
        crate::nexus::music_refused(count, generation);
    }

    /// The music login in use is replaced by `client` (or by none): the one before sends
    /// nothing more, whoever still holds it (W7c item 3).
    fn replace_client(&self, client: Option<Client>) {
        let before = std::mem::replace(&mut *self.client.borrow_mut(), client);
        if let Some(before) = before {
            let current = self.client.borrow();
            if !current.as_ref().is_some_and(|current| current.is(&before)) {
                before.retire();
            }
        }
    }

    /// A new music login for the person signed in (the machine's answer to a refusal, or to
    /// its number having gone up), already kept: the client replaced by one built from it.
    /// The person's folder does not change with it. **What waited is tried once more under
    /// it** (design 6.3; the review's MUST 7): the music server once, the song that was
    /// waiting, and the downloads the refusal held.
    pub fn music_login_renewed(self: &Rc<Self>, music: &config::MusicLogin, handed: (u64, u64)) {
        let Some(current) = self.client() else { return };
        let client = Client::from_pair(&music.server, &music.username, &music.salt, &music.token);
        // The same pair is the same login: kept as it is (refused, it stays set aside, and is
        // never sent again as it was), now under the number and generation handed; unless
        // core's check found it accepted again (C78): then it is made afresh, as a new one is.
        if current.kept_for(&client) {
            current.handed_as(handed);
            return;
        }
        client.handed_as(handed);
        if client.server() != current.server() || client.username() != current.username() {
            // Another music server or user for the same person: the same folder, and the
            // music that is shown changes with it.
            {
                let mut settings = self.settings.borrow_mut();
                settings.server = client.server().to_string();
                settings.username = client.username().to_string();
            }
            self.save_settings();
            let folder = self.folder.borrow().clone();
            self.leave("");
            *self.folder.borrow_mut() = folder;
            self.covers.reset();
            self.enter(client, None, false);
        } else {
            client.set_offline(self.settings.borrow().offline);
            self.replace_client(Some(client));
            self.covers.reset();
        }
        self.check_connection();
        self.retry_after_renewal();
    }

    /// Switches from the sign-in screen to the app proper.
    fn enter(self: &Rc<Self>, client: Client, version: Option<String>, fresh_sign_in: bool) {
        let app = self.ui.global::<ui::App>();
        app.set_server(client.server().into());
        app.set_username(client.username().into());
        app.set_server_version(version.unwrap_or_default().into());
        // Offline mode holds for whichever way this sign-in came: restored at start-up, or
        // typed in after signing out with it on. (Before the warm-up: nothing is sent.)
        client.set_offline(self.settings.borrow().offline);
        // Have connections open before the first clicks need them.
        let warm = client.clone();
        self.art_pool.spawn(move || warm.warm_up(6));
        self.replace_client(Some(client));
        // A new account's turn: what was begun for the one before is not taken for this one.
        self.turn.set(self.turn.get().wrapping_add(1));
        self.reset_lyrics_ahead();
        self.server_checks.replace(Default::default());
        self.gateway_check_after_ms.set(0);
        self.lost_page.replace(None);
        self.new_list_turn();
        self.preload_lists();
        // The songs kept from streaming are this person's and this music server's alone.
        self.song_cache.scope(&format!("{}\n{}\n{}", self.folder.borrow(), self.client().map(|c| c.server().to_string()).unwrap_or_default(), self.client().map(|c| c.username().to_string()).unwrap_or_default()));
        self.load_account();
        // Settings, Storage says this account's folder and downloads from now (X5): the
        // start-up's sync was before them.
        self.sync_downloads();
        // Recently played is this person's, but for what a listening deletion since took.
        let history = self.queue_files().map(|(_, _, path)| path);
        let cleared = history.as_ref().and_then(|path| {
            std::fs::read_to_string(path.with_extension("cleared")).ok()?.parse().ok()
        }).unwrap_or_default();
        *self.history.borrow_mut() = history.filter(|_| !fresh_sign_in)
            .map(|path| config::load_history(&path)).unwrap_or_default();
        self.history.borrow_mut().retain(|play| play.at > cleared);
        self.invalidate("stats");
        self.sync_history();
        app.set_signed_in(true);
        // Said until the first sign-in: the old songs may have been downloaded again by a later one.
        if self.settings.borrow().starts_fresh {
            self.settings.borrow_mut().starts_fresh = false;
            self.save_settings_in_passing();
        }
        app.set_starts_fresh(false);
        *self.nav.borrow_mut() = Nav::default();
        self.cache.borrow_mut().clear();
        self.restore_queue();
        self.reload_playlists();
        self.navigate(Route::Home);
        self.start_sync();
        self.library_reads.set(Default::default());
        self.library_misses.set(Pace::default());
        self.library_later.stop();
        self.load_library();
        self.library_timer.start(slint::TimerMode::Repeated, Duration::from_secs(5 * 60), || {
            with(|ctl| ctl.load_library());
        });
    }

    /// Who is signed in, as a name that can be part of a file's name; empty when nobody is.
    /// It is the folder the kept sign-in names (`config::person_folder`): tied to who the person
    /// is to the Nexus server, not to the music server and user.
    pub fn account(&self) -> String {
        if self.client().is_none() {
            return String::new();
        }
        self.folder.borrow().clone()
    }

    /// Where the changes held for the server are kept for whoever is signed in.
    pub fn pending_path(&self) -> Option<PathBuf> {
        let account = self.account();
        (!account.is_empty()).then(|| config::pending_file(&self.paths, &account))
    }

    /// Where this person's queue, its place and Recently played are kept: in files of their
    /// own (the review's MUST 16). **For nobody, nowhere** (W7c item 6).
    pub fn queue_files(&self) -> Option<(PathBuf, PathBuf, PathBuf)> {
        let folder = self.folder.borrow();
        (!folder.is_empty()).then(|| play_files(&self.paths, &folder))
    }

    /// Where this person's downloads are (`downloads::account_dir`): always a folder of their
    /// own inside the place chosen for them, or the place chosen for this PC, so that two
    /// people never share a file name (W7c item 5).
    pub fn downloads_dir_for(&self, folder: &str) -> PathBuf {
        let settings = self.settings.borrow();
        crate::downloads::account_dir(&settings, &self.paths.downloads, folder)
    }

    /// Brings in what belongs to the account that has just signed in: its downloads, and
    /// the likes, ratings and plays still waiting to be sent for it. Each account has its
    /// own, so one person's never show up for, or get sent as, another.
    pub(crate) fn load_account(&self) {
        let account = self.account();
        // A move of its downloads stopped part-way is settled first: it may change where they
        // are (C57-3). One that can't be settled yet leaves songs in its other folder: still
        // the account's, and the list is not written meanwhile.
        let elsewhere = if account.is_empty() {
            *self.move_standing.borrow_mut() = nexus_core::moving::Standing::Settled;
            None
        } else {
            self.settle_stopped_move(&account)
        };
        let dir = self.downloads_dir_for(&account);
        // What writes killed part-way left of this account's: once, before anything of it is
        // written.
        if !account.is_empty() {
            config::clear_account_leftovers(&self.paths, &dir, &account);
        }
        // While a move is unsettled its folder is never made (X1): `load_beside`.
        let settled = self.move_standing.borrow().may_write_list();
        let mut downloads = if settled {
            crate::downloads::Downloads::load(dir, &account)
        } else {
            crate::downloads::Downloads::load_beside(dir, &account, elsewhere.as_deref())
        };
        downloads.freeze(!settled);
        *self.downloads.borrow_mut() = downloads;
        self.restore_waiting();
        self.sending.borrow_mut().clear();
        let held = self.pending_path().map(|path| crate::offline::load_pending(&path));
        let held = held.unwrap_or_default();
        for change in &held { change.record(true); }
        // A song's like or unlike goes back to the ledger of likes, to be checked against the
        // server before it is sent (the newest for each song); the rest wait as they were.
        let (likes, held): (Vec<_>, Vec<_>) = held.into_iter()
            .partition(|change| matches!(change, crate::offline::Pending::Star { kind, .. } if kind == "id"));
        for like in likes {
            self.restore_like(like);
        }
        *self.pending.borrow_mut() = held;
    }

    /// After a renewed music login: what the refusal held is tried once under it (design 6.3).
    fn retry_after_renewal(self: &Rc<Self>) {
        self.ask_waiting();
        self.retry_current_now();
        self.sync_collections();
    }

    // ---- asking for albums that aren't in the library -------------------------------------------

    fn requests_folder(&self) -> PathBuf {
        self.paths.settings.parent().unwrap_or(&self.paths.pages).to_path_buf()
    }

    pub(crate) fn requests_source_changed(self: &Rc<Self>, changed: bool) {
        self.requests_changed(if changed { crate::requests::Change::Wipe } else { crate::requests::Change::None });
    }

    pub(crate) fn requests_changed(self: &Rc<Self>, change: crate::requests::Change) {
        let connection = crate::requests::current();
        let wipe = match change {
            crate::requests::Change::Wipe => true,
            crate::requests::Change::FirstSettled(settled) => {
                !settled.matches_remembered(&self.settings.borrow().requests_account)
            }
            crate::requests::Change::Redraw | crate::requests::Change::None => false,
        };
        let asking = !matches!(change, crate::requests::Change::None);
        self.remember_requests(connection.is_some(), crate::requests::account_status() == crate::requests::APP_DISABLED);
        let kept = self.requests_kept();
        let app = self.ui.global::<ui::App>();
        app.set_requests(connection.is_some() || kept);
        self.ui.global::<ui::Settings>().set_requests_account_note(crate::requests::account_status().into());
        if wipe {
            // (Not Home: nothing of Requests is kept with it. "Artists you might like" is put on it
            // as it is drawn. And its kept copy is what a start without the server has to show.)
            // Counted before they go: a page still being fetched is written before this, and goes
            // with the others, or its worker sees the count and takes it away itself.
            self.wipes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            for key in OF_REQUESTS {
                self.invalidate(key);
            }
        } else if let Some(connection) = connection.filter(|_| asking) {
            self.rebind_kept_artists(connection.number);
        }
        if asking {
            self.asking_changed();
        }
        if connection.is_none() && self.current_route() == Some(Route::Requests) && !kept {
            return self.leave_requests();
        }
        if wipe && let Some(route @ (Route::Home | Route::Artist(_) | Route::OutsideAlbum(_) | Route::OutsideArtist(_) | Route::Search(_) | Route::Import)) = self.current_route() {
            let scroll = self.ui.global::<ui::View>().get_scroll_y();
            self.show(route, scroll, true, None);
        } else if asking {
            let reload = match self.current_route() {
                Some(route @ (Route::Home | Route::OutsideAlbum(_) | Route::OutsideArtist(_) | Route::Search(_) | Route::Import)) => Some(route),
                Some(route @ Route::Artist(_)) if connection.is_some() && self.page.borrow().beyond.is_none() => Some(route),
                _ => None,
            };
            if let Some(route) = reload {
                let scroll = self.ui.global::<ui::View>().get_scroll_y();
                self.show(route, scroll, true, None);
            }
        }
        if self.current_route() == Some(Route::Requests) {
            if connection.is_some() {
                self.draw_requests();
            } else {
                // Its words say why there is no list.
                let scroll = self.ui.global::<ui::View>().get_scroll_y();
                self.show(Route::Requests, scroll, true, None);
            }
        }
    }

    /// After an offline or unverified spell for the same account whose Requests stayed on, kept
    /// artist pages keep their shelf and biography, so their request connection moves to the new
    /// active number. Artist pages cached in memory without a Requests shelf (`beyond: None`) are
    /// dropped from memory only (not disk) so they are looked at again. Never called when the
    /// settled decision or account changed (those wipe).
    fn rebind_kept_artists(&self, connection: u64) {
        let rebind = |page: &mut PageData| {
            if let Some(found) = page.beyond.as_mut() {
                found.connection = connection;
                page.request_connection = connection;
            }
        };
        self.cache.borrow_mut().retain(|key, (_, page)| {
            if !key.starts_with("artist:") {
                return true;
            }
            if page.beyond.is_none() {
                return false;
            }
            rebind(page);
            true
        });
        if matches!(self.current_route(), Some(Route::Artist(_))) {
            rebind(&mut self.page.borrow_mut());
        }
    }

    fn leave_requests(self: &Rc<Self>) {
        {
            let mut nav = self.nav.borrow_mut();
            let index = nav.index;
            if let Some(entry) = nav.history.get_mut(index).filter(|entry| entry.route == Route::Requests) {
                entry.route = Route::Home;
                entry.scroll = 0.0;
            }
        }
        self.show(Route::Home, 0.0, false, None);
        // (Never to a hidden window: it plays to nobody, and is stale by the time it is shown.)
        if !self.requests_window_visible() {
            return;
        }
        let note = if crate::requests::account_status() == crate::requests::APP_DISABLED {
            crate::requests::APP_REVOKED
        } else {
            crate::requests::status_text()
        };
        self.show_toast(note.into(), "", Some(Duration::from_secs(8)), true);
    }

    /// Plays a song that's suggested for the playlist on screen, by itself.
    fn play_suggestion(self: &Rc<Self>, song: &str) {
        let found = crate::search::current()
            .and_then(|index| index.song(song).cloned())
            .or_else(|| {
                let downloads = self.downloads.borrow();
                let id = downloads.plays_for(song, self.is_offline())?;
                downloads.entry(id).map(|entry| entry.song.clone())
            });
        let Some(found) = found else { return };
        let title = found.title.clone();
        self.play_songs(vec![found], 0, &title, Asked::Song);
    }

    /// Adds a suggested song to the playlist on screen. The row is ticked at once; the
    /// page then reloads with the song in the list and a fresh suggestion in its place.
    fn add_suggestion(self: &Rc<Self>, index: usize) {
        if self.refuse_playlist_edit_offline() {
            return;
        }
        let (playlist, song) = {
            let mut page = self.page.borrow_mut();
            let Some(playlist) = page.playlist.as_ref().map(|playlist| playlist.id.clone()) else { return };
            let Some(offer) = page.offers.get_mut(index).filter(|offer| !offer.requested) else { return };
            offer.requested = true;
            (playlist, offer.song.clone())
        };
        let Some(found) = crate::search::current().and_then(|index| index.song(&song).cloned()) else { return };
        let view = self.ui.global::<ui::View>();
        let offers = view.get_offers();
        if let Some(mut row) = offers.row_data(index) {
            row.requested = true;
            offers.set_row_data(index, row);
        }
        self.add_to_playlist(playlist, vec![found]);
    }

    pub(crate) fn requests_window_visible(&self) -> bool {
        let window = self.ui.window();
        window.is_visible() && !window.is_minimized()
    }

    /// Called four times a second. A hidden window never checks availability.
    pub fn tick_requests(self: &Rc<Self>) {
        let visible = self.requests_window_visible();
        let was_visible = self.requests_was_visible.replace(visible);
        if visible != was_visible { crate::listening::visibility_changed(self); }
        if !visible {
            self.requests_ticks.set(0);
            self.requests_check_ticks.set(0);
            return;
        }
        // C80b: a music notice told while the window was hidden, and still on, is told now.
        if crate::nexus::MUSIC_NOTICE_OWED.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.toast_note(self.ui.global::<ui::Settings>().get_nexus_music());
        }
        let on_requests = self.current_route() == Some(Route::Requests);
        let ticks = self.requests_ticks.get() + 1;
        crate::requests::refresh_when_due();
        self.look_when_due();
        self.look_at_sounds(asking::clock());
        if !was_visible || ticks >= if on_requests { 120 } else { 1_200 } {
            self.requests_ticks.set(0);
            crate::requests::refresh();
        } else {
            self.requests_ticks.set(ticks);
        }
        // Keep the existing library refresh for playlist fills while visible.
        let waited = self.requests_check_ticks.get() + 1;
        if waited >= 240 {
            self.requests_check_ticks.set(0);
            if crate::requests::current().is_some() || !self.downloads.borrow().wait_for_library().is_empty() {
                self.load_library();
            }
        } else {
            self.requests_check_ticks.set(waited);
        }
    }

    // ---- bringing playlists over from Spotify ---------------------------------------------------

    /// Asks which exported playlists to bring in, then brings them in.
    pub fn start_import(self: &Rc<Self>) {
        if self.is_offline() {
            return self.toast(self.unreached("Importing needs your server, which can't be reached right now."));
        }
        if crate::search::current().is_none() {
            return self.toast("Still fetching your library. Try again in a moment.");
        }
        if self.still_importing() {
            return;
        }
        #[cfg(windows)]
        if let Some(paths) = crate::picker::pick_exports(&self.ui) {
            if !paths.is_empty() {
                self.run_import(paths);
            }
            return;
        }
        // Without the system's file window: ask for the place by name.
        self.prompt_import_path();
    }

    /// One at a time: two would each find the playlists not there yet, and make them twice.
    fn still_importing(&self) -> bool {
        let still = {
            let importing = self.importing.borrow();
            importing.0 == self.turn.get() && importing.1.strong_count() > 0
        };
        if still {
            self.toast("Your playlists are still being imported.");
        }
        still
    }

    pub fn run_import(self: &Rc<Self>, paths: Vec<std::path::PathBuf>) {
        let (Some(client), Some(index)) = (self.client(), crate::search::current()) else { return };
        if self.still_importing() {
            return;
        }
        self.toast("Importing your playlists…");
        let turn = self.turn.get();
        // (Let go of when its report is there, or however else it ends.)
        let under_way = std::sync::Arc::new(());
        self.importing.replace((turn, std::sync::Arc::downgrade(&under_way)));
        let observed = crate::journal::ActionTime::now();
        self.api_pool.spawn(move || {
            let result = crate::import::run(&client, &index, &paths, observed.as_ref());
            // The songs that weren't found, as a file beside the ones that were chosen.
            let mut saved = None;
            if let Ok(reports) = &result {
                if reports.iter().any(|report| !report.missing.is_empty()) {
                    let folder = paths.first().map(|p| if p.is_dir() { p.clone() } else { p.parent().map(|d| d.to_path_buf()).unwrap_or_default() });
                    if let Some(file) = folder.map(|folder| folder.join("Nexus Music - not found.txt")) {
                        if std::fs::write(&file, crate::import::missing_text(reports)).is_ok() {
                            saved = Some(file);
                        }
                    }
                }
            }
            post(move |ctl| {
                drop(under_way);
                if ctl.turn.get() == turn {
                    ctl.import_finished(result, saved);
                }
            });
        });
    }

    fn import_finished(self: &Rc<Self>, result: Result<Vec<crate::import::ListReport>, String>, saved: Option<std::path::PathBuf>) {
        let reports = match result {
            Ok(reports) => reports,
            Err(reason) => return self.toast(reason),
        };
        // When each song was added on Spotify becomes its "Date added" here.
        let now = chrono::Utc::now().timestamp();
        for report in reports.iter().filter(|report| !report.dated.is_empty()) {
            let (playlist, dated, fresh) = (report.playlist.clone(), report.dated.clone(), !report.existed);
            self.change_added(move |added| {
                added.record_at(&playlist, &dated, fresh, now);
            });
        }
        self.invalidate("playlist:");
        self.sidebar_changed();
        if reports.iter().any(|report| report.added > 0) {
            self.link_playlist_settled(None);
        }

        let (total, found): (usize, usize) =
            reports.iter().fold((0, 0), |(total, found), report| (total + report.total, found + report.found));
        let cards: Vec<CardData> = reports
            .iter()
            .map(|report| CardData {
                kind: Kind::Playlist,
                id: report.playlist.clone(),
                title: report.name.clone(),
                subtitle: match (report.found, report.existed) {
                    _ if !report.failed.is_empty() && report.added == 0 => "Not brought over".into(),
                    _ if !report.failed.is_empty() => format!("{} added, then it stopped", report.added),
                    (0, _) => format!("None of its {} found", count(report.total as u32, "song")),
                    (_, true) => format!("{} of {} found, {} added", report.found, report.total, report.added),
                    (_, false) => format!("{} of {} found", report.found, count(report.total as u32, "song")),
                },
                cover: String::new(),
            })
            .collect();
        // The songs that weren't found, shown as rows (they can't be played: there's no file).
        let missing: Vec<Song> = reports
            .iter()
            .flat_map(|report| report.missing.iter())
            .map(|wanted| Song {
                title: wanted.title.clone(),
                artist: wanted.artists.join(", "),
                album: wanted.album.clone(),
                duration: wanted.seconds,
                ..Default::default()
            })
            .collect();
        // With requests switched on, those songs can be asked for.
        self.import_reported(reports.iter()
            .flat_map(|report| report.missing.iter().map(|wanted| asking::ImportMissing {
                song: wanted.clone(), playlist: report.playlist.clone(), name: report.name.clone(),
            }))
            .collect());
        let page = PageData {
            title: "Imported from Spotify".into(),
            notice: crate::import::not_brought(&reports),
            lead: vec![pages::ShelfData {
                title: format!("{} of {} found in your library", found, count(total as u32, "song")),
                route: String::new(),
                wrap: true,
                cards,
            }],
            tracks_title: match &saved {
                Some(file) => format!(
                    "Not in your library ({}). Also saved as “{}” beside your export.",
                    missing.len(),
                    file.file_name().map(|name| name.to_string_lossy().to_string()).unwrap_or_default()
                ),
                None => format!("Not in your library ({})", missing.len()),
            },
            empty: if missing.is_empty() { "Every song was found.".into() } else { String::new() },
            songs: missing,
            show_album: true,
            ..Default::default()
        };
        *self.import_report.borrow_mut() = Some(page);
        if self.current_route() == Some(Route::Import) {
            self.show(Route::Import, 0.0, true, None);
        } else {
            self.navigate(Route::Import);
        }
    }

    // ---- search --------------------------------------------------------------------------------

    /// Readies the app's own copy of the library, which search runs on: from disk at first,
    /// then from the server whenever that says the library has changed.
    pub(crate) fn load_library(self: &Rc<Self>) {
        self.load_library_at(asking::clock());
    }

    /// Somebody pressed something the library has and this PC's copy doesn't: it is looked at now,
    /// and read if it changed, however lately that was done.
    pub(crate) fn library_wanted(self: &Rc<Self>) {
        let mut reads = self.library_reads.get();
        reads.wanted();
        self.library_reads.set(reads);
        self.load_library();
    }

    /// Somebody pressed an arrived request that this PC's copy doesn't have yet: read at once,
    /// including when only `lastModified` moved with the same recording count.
    pub(crate) fn library_wanted_for_missing(self: &Rc<Self>) {
        let mut reads = self.library_reads.get();
        reads.wanted();
        reads.wrong = true;
        self.library_reads.set(reads);
        self.load_library();
    }

    /// An arrived request needs a library refresh that begins after the arrival: if one is
    /// already in flight, queue another immediately after it finishes.
    pub(crate) fn library_wanted_after_arrival(self: &Rc<Self>) {
        let mut reads = self.library_reads.get();
        reads.wanted();
        self.library_reads.set(reads);
        if self.library_busy.get() {
            self.arrival_refresh_needed.set(true);
            return;
        }
        self.load_library();
    }

    /// The server no longer has the song `id`. If this PC's copy of the library lists it, search and
    /// pages would offer it again and again: the copy is read again if the server has changed since.
    pub(crate) fn library_lost(self: &Rc<Self>, id: &str) {
        if !crate::search::current().is_some_and(|index| index.library.songs.iter().any(|song| song.id == id)) { return; }
        // That look may have begun before the song went, and then says nothing of it: asked again after it.
        if self.library_busy.get() {
            self.lost_meanwhile.replace(Some(id.into()));
            return;
        }
        let mut reads = self.library_reads.get();
        reads.wrong = true;
        self.library_reads.set(reads);
        self.load_library();
    }

    pub(crate) fn load_library_at(self: &Rc<Self>, now: u64) {
        let (Some(client), Some(dir)) = (self.client(), self.pages_dir()) else { return };
        if self.library_busy.replace(true) {
            return;
        }
        let library_gen = self.asking.known.borrow_mut().library_started();
        // Offline, the copy on disk still serves; there's just no asking for a newer one.
        let online = !self.is_offline();
        // Songs that may be downloads under a new id: only a copy read from now on can tell.
        let waited = self.downloads.borrow().wait_for_library();
        let anew = !waited.is_empty();
        // (For those that only weren't fetched ahead, it is read if the server has changed at all, and
        // not sooner than after any change.)
        let left = self.downloads.borrow().left_for_library();
        let reads = self.library_reads.get();
        let wrong = reads.wrong || !left.is_empty() || self.arrival_missing_from_copy();
        let later = reads.wait(now).is_some();
        let waited = [waited, left].concat();
        let turn = self.turn.get();
        self.api_pool.spawn(move || {
            let _ = std::fs::create_dir_all(&dir);
            let file = config::library_file(&dir);
            let mut renewed = false;
            let mut disk = None;
            if crate::search::current().is_none() {
                if let Some(library) = crate::search::Library::load(&file) {
                    let index = std::sync::Arc::new(crate::search::Index::new(library));
                    let for_ui = index.clone();
                    disk = Some(index);
                    renewed = true;
                    // S19j: the first copy after a start; the renewal below may take a while.
                    post(move |ctl| {
                        if ctl.turn.get() != turn { return; }
                        ctl.nav.borrow_mut().artist_names.clear();
                        crate::search::set_current_index(Some(for_ui));
                        ctl.draw_requests();
                        ctl.redraw_suggested();
                        crate::listening::candidates_changed(ctl);
                        ctl.look_for_search_finds(false);
                        ctl.fill_from_library();
                        ctl.refresh_recommended_from_library();
                        ctl.refresh_link_tracks();
                        ctl.redraw_unavailable();
                    });
                }
            }
            let existing = disk.or_else(crate::search::current);
            let renew = || crate::search::renew(&client, existing.as_ref().map(|index| &index.library), anew, later, wrong);
            let looked = if online { renew() } else { crate::search::Looked::Unsure };
            let put_off = matches!(looked, crate::search::Looked::Later);
            // What was found out of it, if anything: whether it was read.
            let read = match &looked {
                crate::search::Looked::Unsure | crate::search::Looked::SameCount | crate::search::Looked::Scanning | crate::search::Looked::Later => None,
                crate::search::Looked::Same => Some(false),
                crate::search::Looked::New(..) => Some(true),
            };
            // Whole, and as the server has it now (downloads go by the exact stamp including time).
            let current = match &looked {
                crate::search::Looked::Unsure | crate::search::Looked::SameCount | crate::search::Looked::Scanning | crate::search::Looked::Later => false,
                crate::search::Looked::Same => true,
                crate::search::Looked::New(_, whole) => *whole,
            };
            // For Requests arrivals: same recording count within the hour counts as refreshed,
            // because hearting any song moves `lastModified` alone (REQ-HEART-WIN).
            let refreshed = current || matches!(looked, crate::search::Looked::SameCount);
            let why = if matches!(looked, crate::search::Looked::Scanning) { Missing::Scanning } else { Missing::Failed };
            if let crate::search::Looked::New(library, _) = looked {
                library.save(&file);
                let index = std::sync::Arc::new(crate::search::Index::new(library));
                post(move |ctl| {
                    if ctl.turn.get() != turn { return; }
                    ctl.nav.borrow_mut().artist_names.clear();
                    crate::search::set_current_index(Some(index));
                    crate::listening::candidates_changed(ctl);
                    ctl.fill_from_library();
                    ctl.refresh_recommended_from_library();
                    ctl.refresh_link_tracks();
                });
                renewed = true;
            }
            let liked: Option<HashSet<String>> = (renewed && online)
                .then(|| client.starred().ok().map(|found| found.songs.into_iter().map(|song| song.id).collect()))
                .flatten();
            post(move |ctl| {
                ctl.library_busy.set(false);
                if ctl.turn.get() != turn {
                    // Signed out (and perhaps back in) during this read: the new sign-in's look
                    // was dropped while `library_busy` was set, so start it now.
                    if ctl.client().is_some() {
                        ctl.load_library();
                    }
                    return;
                }
                if let Some(liked) = liked {
                    crate::search::set_liked(liked);
                }
                if let Some(read) = read {
                    let mut reads = ctl.library_reads.get();
                    reads.looked(now, read);
                    ctl.library_reads.set(reads);
                }
                ctl.library_missing(why, online);
                if renewed { ctl.new_songs_may_be_there(); }
                ctl.downloads_after_library(current, &waited);
                ctl.look_for_arrived_albums();
                ctl.look_for_arrived_songs();
                ctl.look_for_search_finds(false);
                let lost = ctl.lost_meanwhile.take();
                if let Some(id) = lost { ctl.library_lost(&id); }
                let rerun_for_arrival = ctl.arrival_refresh_needed.replace(false);
                if put_off {
                    if rerun_for_arrival { ctl.library_wanted(); } else { ctl.library_put_off(); }
                    return;
                }
                // Has anything that was asked for turned up?
                ctl.library_looked_after(library_gen, refreshed);
                if rerun_for_arrival { ctl.library_wanted(); }
            });
        });
    }

    /// A look is over. If there is still no copy of the library, the page that waits for one says
    /// why, and it is looked at again by itself (core's `Missing` and `Pace`).
    fn library_missing(self: &Rc<Self>, why: Missing, asked: bool) {
        if crate::search::current().is_some() {
            let mut pace = self.library_misses.get();
            if pace.missing() {
                pace.clear();
                self.library_misses.set(pace);
                self.library_later.stop();
            }
            return;
        }
        let why = if self.settings.borrow().offline { Missing::Offline } else { why };
        crate::search::set_missing(why);
        self.fill_from_library();
        let mut pace = self.library_misses.get();
        let after = pace.missed(why, asked);
        self.library_misses.set(pace);
        match after {
            Some(after) => self.library_later.start(slint::TimerMode::SingleShot, Duration::from_millis(after), || {
                with(|ctl| ctl.load_library());
            }),
            None => self.library_later.stop(),
        }
    }

    /// The server can be asked again, or no longer: if the last look left no copy of the library
    /// here, it is looked at now.
    pub(crate) fn look_if_missing(self: &Rc<Self>) {
        if self.library_misses.get().missing() { self.load_library(); }
    }

    /// The page on screen was made from this PC's copy of the library before there was one, or had
    /// nothing from it: it is made again once another copy is here, once for each (core's `Waits`).
    /// A page with songs on it is left as it is. (Not `refresh_page`: that empties the search box,
    /// in which somebody may be typing.)
    pub(crate) fn fill_from_library(self: &Rc<Self>) {
        let Some(route) = self.current_route() else { return };
        // (While the page just opened is still coming, what is drawn is the one before it.)
        if self.asking.drawn.borrow().as_ref() != Some(&route) { return; }
        let copy = crate::search::numbered().map(|(number, _)| number);
        let waits = self.page.borrow().waits;
        if !waits.is_some_and(|waits| waits.over(copy)) {
            // Still none: why may have changed since the page was made.
            if copy.is_none() && waits.is_some_and(Waits::without_a_copy) && self.page.borrow().songs.is_empty() {
                let page = PageData { empty: crate::search::missing().words().into(), ..self.page.borrow().clone() };
                self.apply_if_changed(page);
            }
            return;
        }
        let downloads = matches!(route, Route::ArtistSongs(_)).then(|| self.downloads.borrow().songs()).unwrap_or_default();
        let key = route.cache_key();
        let generation = self.nav.borrow().generation;
        let performer = matches!(route, Route::Artist(_)).then(|| route.clone());
        self.request(
            move |client| pages::load_waited(client, &route, &downloads),
            move |ctl, page| {
                if ctl.nav.borrow().generation != generation { return; }
                let page = match page {
                    Ok(page) => page,
                    // (The copy is here, and the performer isn't in it.)
                    Err(error) => return ctl.page_failed(&error),
                };
                ctl.ui.global::<ui::View>().set_error("".into());
                ctl.remember(&key, Instant::now(), page.clone());
                ctl.apply_if_changed(page.clone());
                // What the server says of a performer goes with their songs, as when the page is opened.
                let Some(route) = performer else { return };
                ctl.request(
                    move |client| Ok(pages::enrich(client, &route, &page, &mut |_| {}, &crate::requests::always_wanted())),
                    move |ctl, whole| {
                        let Ok(Some(whole)) = whole else { return };
                        if ctl.nav.borrow().generation != generation { return; }
                        ctl.remember(&key, Instant::now(), whole.clone());
                        ctl.apply_if_changed(whole);
                    },
                );
            },
        );
    }

    /// The library has changed again, too soon after it was read. (Song-only arrivals stay
    /// pending until the deferred read lands so they are announced once with Play; album arrivals
    /// bypass this wait.)
    fn library_put_off(self: &Rc<Self>) {
        match self.library_reads.get().wait(asking::clock()) {
            Some(left) => self.library_later.start(slint::TimerMode::SingleShot, Duration::from_millis(left), || {
                with(|ctl| ctl.load_library());
            }),
            // Wanted while that look was under way, or time has gone by.
            None => self.load_library(),
        }
    }

    /// C98: an album that came in while its artist's page is open goes to the albums there by
    /// itself. Looked at whenever this PC's copy of the library has been (once a minute while
    /// Requests is on): only when the copy has an album the page still says is missing is the
    /// artist asked of the music server, once, and nobody else anything.
    fn look_for_arrived_albums(self: &Rc<Self>) {
        let Some(Route::Artist(id)) = self.current_route() else { return };
        let Some((number, index)) = crate::search::numbered() else { return };
        let shows = { let id = id.clone(); move |page: &PageData| page.tracks_route == format!("artist-songs:{id}") };
        let seen = (number, id.clone());
        if !shows(&self.page.borrow()) || !pages::an_album_came_in(&self.page.borrow(), index.as_ref())
            || self.arrived_in_vain.borrow().as_ref() == Some(&seen)
        {
            return;
        }
        let route = Route::Artist(id);
        let key = route.cache_key();
        let generation = self.nav.borrow().generation;
        self.request(
            move |client| pages::load(client, &route),
            move |ctl, now| {
                // `page` is still the artist's while another page loads or has no page of its own.
                // Coming back to the artist looks again, so nothing is kept for them either.
                if ctl.nav.borrow().generation != generation { return; }
                let Ok(now) = now else { return };
                if now.local || !shows(&ctl.page.borrow()) {
                    return;
                }
                let page = pages::with_library_albums(&ctl.page.borrow(), now);
                // (The server does not list it under this artist: not asked again for this copy.)
                if pages::an_album_came_in(&page, index.as_ref()) {
                    ctl.arrived_in_vain.replace(Some(seen));
                }
                ctl.remember(&key, Instant::now(), page.clone());
                ctl.apply_if_changed(page);
            },
        );
    }

    /// The same for the songs of an album whose page is open: only when the copy has one of that
    /// album that the page doesn't show is the music server asked for the album, once for a copy.
    fn look_for_arrived_songs(self: &Rc<Self>) {
        let Some(Route::Album(id)) = self.current_route() else { return };
        let Some((number, index)) = crate::search::numbered() else { return };
        let shows = { let id = id.clone(); move |page: &PageData| page.star.as_ref().is_some_and(|(kind, of)| kind == "albumId" && *of == id) };
        let seen = (number, id.clone());
        if !shows(&self.page.borrow()) || !pages::a_song_came_in(&self.page.borrow(), &id, index.as_ref())
            || self.arrived_in_vain.borrow().as_ref() == Some(&seen)
        {
            return;
        }
        let route = Route::Album(id.clone());
        let key = route.cache_key();
        let generation = self.nav.borrow().generation;
        self.request(
            move |client| pages::load(client, &route),
            move |ctl, now| {
                if ctl.nav.borrow().generation != generation { return; }
                let Ok(mut page) = now else { return };
                if page.local || !shows(&ctl.page.borrow()) {
                    return;
                }
                page.shelves.clone_from(&ctl.page.borrow().shelves);
                if pages::a_song_came_in(&page, &id, index.as_ref()) {
                    ctl.arrived_in_vain.replace(Some(seen));
                }
                ctl.remember(&key, Instant::now(), page.clone());
                // (The queue first, as at any reading: the row that plays is marked by its place there.)
                ctl.source_list_now(&key, &page.songs);
                ctl.apply_if_changed(page);
            },
        );
    }

    /// OL1 / LW4: whenever another copy of the library is in place, looks the open search's words
    /// up again in this PC's copy (once per copy) if the page had no copy yet, listed no library
    /// finds, had a listed find go away, or the person explicitly pressed Enter on the same words.
    /// A background refresh does not move live finds already on screen under the person's hand.
    fn look_for_search_finds(self: &Rc<Self>, explicit: bool) {
        let Some(Route::Search(query)) = self.current_route() else { return };
        if self.client().is_none() { return; }
        let Some((number, index)) = crate::search::numbered() else { return };
        let in_flight = self.search_looking.borrow().as_ref()
            .filter(|(q, _)| q == &query)
            .map(|(_, n)| *n);
        let copy = self.search_whole.borrow().as_ref().and_then(|page| {
            let no_finds = pages::has_no_library_finds(page);
            let gone = !no_finds && pages::a_find_has_gone(page, &index);
            page.search_copy.look_again(&query, &page.context, Some(number), in_flight, no_finds, gone, explicit)
        });
        let Some(copy) = copy else { return };
        self.search_looking.replace(Some((query.clone(), copy)));
        let route = Route::Search(query.clone());
        let key = route.cache_key();
        let context = format!("“{query}”");
        let query_done = query.clone();
        let generation = self.nav.borrow().generation;
        self.request(
            move |_| Ok(pages::search_in_copy(&query, copy, &index)),
            move |ctl, now| {
                {
                    let mut looking = ctl.search_looking.borrow_mut();
                    if looking.as_ref().is_some_and(|(q, n)| q == &query_done && *n == copy) {
                        *looking = None;
                    }
                }
                if ctl.nav.borrow().generation != generation { return; }
                let Ok(now) = now else { return };
                let page = ctl.search_whole.borrow().as_ref()
                    .filter(|page| page.context == context)
                    .map(|page| pages::with_library_finds(page, now));
                let Some(page) = page else { return };
                // Compare and draw before bumping `search_copy`, so an unchanged copy does not redraw.
                ctl.apply_if_changed(page);
                let stamped = nexus_core::library::SearchCopy::of(Some(copy));
                let remembered = {
                    let mut whole = ctl.search_whole.borrow_mut();
                    if let Some(whole) = whole.as_mut().filter(|p| p.context == context) {
                        whole.search_copy = stamped;
                        Some(whole.clone())
                    } else {
                        None
                    }
                };
                if let Some(whole) = remembered {
                    ctl.remember(&key, Instant::now(), whole);
                }
            },
        );
    }

    /// Keeps the library finds of a newer copy already shown for these search words when a late
    /// beyond-library answer built on an older copy lands (BA11).
    pub(super) fn keep_newer_library_finds(&self, arriving: PageData) -> PageData {
        let live = self.search_whole.borrow();
        let Some(live) = live.as_ref().filter(|live| live.context == arriving.context) else {
            return arriving;
        };
        let newer = match (live.search_copy.number(), arriving.search_copy.number()) {
            (Some(live_n), Some(arriving_n)) => live_n > arriving_n,
            (Some(_), None) => true,
            _ => false,
        };
        if !newer {
            return arriving;
        }
        let mut kept = pages::with_library_finds(&arriving, live.clone());
        kept.search_copy = live.search_copy;
        kept
    }

    /// Looks up what's being typed in the search box and offers the best few matches.
    fn search_preview(self: &Rc<Self>, text: &str) {
        let query = text.trim().to_string();
        let count = self.preview_count.get() + 1;
        self.preview_count.set(count);
        self.preview_latest.store(count, std::sync::atomic::Ordering::Relaxed);
        // (Nothing is looked for in the library by a link.)
        if query.is_empty() || asking::is_link(&query) {
            self.cancel_preview();
            return self.close_preview();
        }
        let Some(client) = self.client() else { return };
        let show = move |found: Option<crate::search::Results>| {
            post(move |ctl| {
                if let (Some(found), true) = (found, ctl.preview_count.get() == count) {
                    ctl.show_preview(found);
                    ctl.local_preview_ready();
                }
            });
        };
        match crate::search::current() {
            // The library is on this PC: search it on a thread kept for that, newest first,
            // passing over any search that more typing has already replaced.
            Some(index) => {
                let latest = self.preview_latest.clone();
                self.quick_pool.spawn(move || {
                    if latest.load(std::sync::atomic::Ordering::Relaxed) == count {
                        show(Some(index.search(&query, &crate::search::is_liked, 2, 2, 5)));
                    }
                });
            }
            // No copy of the library yet: the server's exact search will have to do.
            None => self.api_pool.spawn(move || {
                show(client.search(&query, 1, 2, 5).ok().map(|found| crate::search::Results {
                    artists: found.artists.iter().map(CardData::artist).collect(),
                    albums: found.albums.iter().map(CardData::album).collect(),
                    songs: found.songs,
                    artist_first: false,
                }))
            }),
        }
    }

    fn show_preview(&self, found: crate::search::Results) {
        let artists = found.artists.into_iter().map(Suggestion::Card);
        let albums = found.albums.into_iter().map(Suggestion::Card);
        let songs = found.songs.into_iter().map(Suggestion::Song);
        // An artist who matches what was typed leads; otherwise the songs do.
        let mut list: Vec<Suggestion> = if found.artist_first {
            artists.chain(songs).chain(albums).collect()
        } else {
            songs.chain(artists.take(1)).chain(albums).collect()
        };
        let search = self.ui.global::<ui::Search>();
        let continuing = self.continuing_preview() && search.get_open();
        let mut highlight = -1;
        let mut same_slots = false;
        if continuing {
            // Keep surviving suggestions in their slots. A disappearing row
            // must never hand its highlight to another result at that index.
            let old = self.suggestions.borrow();
            let same = |a: &Suggestion, b: &Suggestion| match (a, b) {
                (Suggestion::Song(a), Suggestion::Song(b)) => a.id == b.id,
                (Suggestion::Card(a), Suggestion::Card(b)) => a.kind == b.kind && a.id == b.id,
                _ => false,
            };
            for (i, item) in old.iter().take(list.len()).enumerate() {
                if let Some(j) = list.iter().position(|next| same(item, next)) { list.swap(i, j); }
            }
            if let Some(item) = old.get(search.get_highlight() as usize)
                && let Some(i) = list.iter().position(|next| same(item, next)) {
                highlight = i as i32;
            }
            same_slots = list.len() >= old.len() && old.iter().zip(&list).all(|(a, b)| same(a, b));
        }
        let rows: Vec<ui::Suggestion> = list
            .iter()
            .map(|suggestion| match suggestion {
                Suggestion::Card(card) => ui::Suggestion {
                    kind: if card.kind == Kind::Artist { 0 } else { 1 },
                    title: card.title.as_str().into(),
                    subtitle: match (card.kind, card.subtitle.is_empty()) {
                        (Kind::Artist, _) => "Artist".into(),
                        (_, true) => "Album".into(),
                        (_, false) => format!("Album • {}", card.subtitle).into(),
                    },
                    cover: card.cover.as_str().into(),
                    liked: false,
                },
                Suggestion::Song(song) => ui::Suggestion {
                    kind: 2,
                    title: song.title.as_str().into(),
                    subtitle: format!("Song • {}", song.artist_label()).into(),
                    cover: song.cover_art.as_str().into(),
                    liked: self.heart_known(&song.id).unwrap_or_else(|| crate::search::is_liked(song)),
                },
            })
            .collect();
        search.set_highlight(highlight);
        search.set_open(!rows.is_empty() || (continuing && self.has_lyric_preview()));
        if !same_slots || !update_slots(&search.get_items(), &rows) {
            search.set_items(ModelRc::new(VecModel::from(rows)));
        }
        self.ordinary_suggestions.set(list.len());
        *self.suggestions.borrow_mut() = list;
    }

    fn close_preview(&self) {
        let search = self.ui.global::<ui::Search>();
        search.set_open(false);
        search.set_highlight(-1);
    }

    /// A row of the preview was chosen: go to the artist or album, or play the song.
    fn open_suggestion(self: &Rc<Self>, index: usize) {
        let Some(suggestion) = self.suggestions.borrow().get(index).cloned() else { return };
        self.cancel_preview();
        self.close_preview();
        // The keyboard goes back to the player's shortcuts.
        let app = self.ui.global::<ui::App>();
        app.set_main_focus(app.get_main_focus().wrapping_add(1));
        let query = app.get_search_text();
        if !query.trim().is_empty() {
            crate::journal::begin_search(&query, false);
            crate::journal::search_results(
                crate::journal::search_ticket(&query), self.ordinary_suggestions.get(), None,
            );
        }
        match suggestion {
            Suggestion::Card(card) => self.open_card(&card.to_ui()),
            // A song picked from a search starts its radio: the song, then ones like it.
            Suggestion::Song(song) => self.play_radio(song, &query),
        }
    }

    pub fn leave(self: &Rc<Self>, message: &str) {
        self.retire_december(None);
        self.set_december_entry(None, String::new());
        crate::listening::leave();
        let view = self.ui.global::<ui::View>();
        view.set_stats_habits(Default::default());
        view.set_stats_habits_note(Default::default());
        self.page.borrow_mut().stats_habits.clear();
        self.page.borrow_mut().stats_habits_note.clear();
        // Nor this person's Home, which the next one's could show until theirs has come.
        view.set_tiles(Default::default());
        view.set_shelves(Default::default());
        self.page.borrow_mut().tiles.clear();
        self.page.borrow_mut().shelves.clear();
        self.asking.page_drawn(None);
        self.clear_lyrics();
        self.dismiss_prompt();
        crate::listening::dismiss(&self.ui);
        self.link_let_go();
        self.silence_samples();
        // Stopping empties the queue, and an empty queue isn't kept. Being turned away by the
        // server is no reason to lose it, so the saved copy stays for the next sign-in.
        // (Signing out by choice removes it first.)
        self.keep_saved_queue.set(true);
        self.stop_playback();
        self.keep_saved_queue.set(false);
        self.queue_saved.set(0);
        // What belongs to this account is on disk; none of it stays on screen or in hand.
        // Its downloads under way are cancelled, and a late result of anything begun for it
        // is not taken for the next account's (`turn`). Likes not yet known to be on the
        // server are written down under it first, to be checked at its next sign-in.
        self.leave_likes();
        self.forget_edits();
        self.turn.set(self.turn.get().wrapping_add(1));
        self.reset_lyrics_ahead();
        self.new_list_turn();
        {
            let mut downloads = self.downloads.borrow_mut();
            downloads.cancel_all();
            downloads.save_if_due(true);
            let folder = self.downloads_dir_for("");
            *downloads = crate::downloads::Downloads::load(folder, "");
        }
        *self.move_standing.borrow_mut() = nexus_core::moving::Standing::Settled;
        self.fetch_ahead.want(Vec::new());
        self.pending.borrow_mut().clear();
        self.sending.borrow_mut().clear();
        self.stop_sync();
        self.library_timer.stop();
        self.library_later.stop();
        self.library_misses.set(Pace::default());
        self.lost_meanwhile.take();
        self.search_looking.take();
        self.nav.borrow_mut().artist_names.clear();
        self.close_preview();
        crate::search::set_current(None);
        self.replace_client(None);
        self.cache.borrow_mut().clear();
        self.playlists.borrow_mut().clear();
        self.covers.forget_playlists();
        self.stars.borrow_mut().clear();
        let app = self.ui.global::<ui::App>();
        app.set_playlists(ModelRc::default());
        app.set_playlists_read(false);
        app.set_login_error(message.into());
        app.set_signed_in(false);
    }

    /// Releases the music login and removes the signed-out account's queue and recents.
    pub fn sign_out(
        self: &Rc<Self>, message: &str,
        owner: Option<crate::app_nexus_calls::JournalAccount>,
    ) {
        if let Some(owner) = owner {
            remove_account_plays(&self.saver, &self.paths, owner, None);
        } else if let Some((queue, place, history)) = self.queue_files() {
            self.saver.remove(crate::downloads::waiting_file(&self.paths.settings, &self.folder.borrow()));
            for path in [queue, place, history] {
                self.saver.remove(path);
            }
        }
        self.invalidate("stats");
        self.history.borrow_mut().clear();
        self.discard_shared_recent();
        self.sync_history();
        self.leave_player(message);
        // The queue starts from whatever the server has.
        self.queue_stamp.set(0);
        self.save_settings();
    }

    /// A delete done for `owner`, whose things are what this controller has in hand.
    fn clear_history_in_hand(self: &Rc<Self>, owner: crate::app_nexus_calls::JournalAccount) {
        let cleared = chrono::Utc::now().timestamp();
        // The Jams went with it on the server.
        self.forget_past_jams();
        self.history.borrow_mut().clear();
        self.invalidate("stats");
        self.discard_shared_recent();
        remove_account_plays(&self.saver, &self.paths, owner, Some(cleared));
        self.sync_history();
        self.shared_session_changed();
    }

    /// C61 (K7, L2): a delete done for `owner`. What this controller has in hand is that
    /// account's (read from the controller's own folder, never the published session, which lags
    /// a life move): all of it is cleared, as [`Self::clear_history_in_hand`]. Signed out of since
    /// (or another account in): what this PC keeps of that account's plays on disk goes, as on the
    /// ordinary path; nothing in hand is touched (not that account's).
    pub(crate) fn clear_listening_history_of(self: &Rc<Self>, owner: crate::app_nexus_calls::JournalAccount) {
        if *self.folder.borrow() == config::person_folder(&owner.backend_id.to_hex(), owner.account.get()) {
            return self.clear_history_in_hand(owner);
        }
        remove_account_plays(&self.saver, &self.paths, owner, Some(chrono::Utc::now().timestamp()));
    }

    /// The player lets go of the music login and the person's things in hand, **touching
    /// nothing on disk**: what was saved stays for that person's next sign-in (a hand-over of
    /// no music login, one not taken; W7c item 6).
    pub fn leave_player(self: &Rc<Self>, message: &str) {
        if self.client().is_some() {
            self.leave(message);
        } else {
            self.dismiss_prompt();
            crate::listening::dismiss(&self.ui);
            self.ui.global::<ui::App>().set_login_error(message.into());
        }
        self.end_shared_profile();
        self.folder.borrow_mut().clear();
    }

    // ---- navigation ---------------------------------------------------------------------------

    pub fn navigate(self: &Rc<Self>, route: Route) {
        self.navigate_with(route, None);
    }

    /// A page opened, moved to or refreshed, whichever it is: a person using the app wants it
    /// connected, so an unverified session is checked (C34; core asks nothing when verified,
    /// and at most once in 15 s). Called at the person's presses (a page chosen, Back or
    /// Forward, the refresh buttons) and by the few navigations that follow one answer: the
    /// first page after a start or a sign-in (`enter`), Home falling back to Downloads, the
    /// import's report, a deleted playlist's page. So once per press or sign-in; never from a
    /// timer or a redraw (but for that Home, once, when the server is slow: `LOST_PAGE_WAIT`).
    pub(crate) fn person_waits(&self) {
        crate::nexus::person_waiting();
    }

    /// The Requests entry and page stay while this account's session is unverified, or verified
    /// with its Requests status not yet answered as available or switched off (`probing`: no
    /// status asked yet, one out, or "can't be reached"), if Requests was available the last
    /// time a session of it was verified (C34).
    pub(crate) fn requests_kept(&self) -> bool {
        requests_kept_for(crate::app_nexus_calls::current(), crate::requests::probing(), &self.settings.borrow().requests_account)
    }

    /// Remembers whether this verified account has Requests, for its next unverified spell
    /// (C34): available, it is kept; switched off for it, it is forgotten.
    fn remember_requests(&self, available: bool, switched_off: bool) {
        let Some(now) = crate::app_nexus_calls::current().filter(|now| now.verified && !now.offline) else { return };
        let folder = config::person_folder(&now.backend.to_hex(), now.account.get());
        let kept = self.settings.borrow().requests_account.clone();
        let next = if available { folder.clone() } else if switched_off && kept == folder { String::new() } else { kept.clone() };
        if next != kept {
            self.settings.borrow_mut().requests_account = next;
            self.save_settings_in_passing();
        }
    }

    /// Navigates, drawing `hint` straight away if the page itself isn't cached yet.
    pub fn navigate_with(self: &Rc<Self>, route: Route, hint: Option<PageData>) {
        if self.current_route().is_some_and(|old| matches!(old, Route::Stats(_) | Route::December { .. }) && old != route) {
            crate::listening::changing_route();
        }
        self.person_waits();
        {
            let mut nav = self.nav.borrow_mut();
            let scroll = self.ui.global::<ui::View>().get_scroll_y();
            let at = nav.index;
            if let Some(current) = nav.history.get_mut(at) {
                if current.route == route {
                    // ("Your stats" clicked while its period choices have the keyboard: the
                    // window has it again, as after any page opened.)
                    if self.ui.global::<ui::View>().get_period_keys() {
                        let app = self.ui.global::<ui::App>();
                        app.set_main_focus(app.get_main_focus().wrapping_add(1));
                    }
                    return;
                }
                current.scroll = scroll;
                // Typing in the search box refines one history entry instead of adding many.
                let refining = matches!((&current.route, &route), (Route::Search(_), Route::Search(_)));
                if refining {
                    current.route = route.clone();
                    current.scroll = 0.0;
                } else {
                    nav.history.truncate(at + 1);
                    nav.history.push(HistoryEntry { route: route.clone(), scroll: 0.0 });
                    nav.index = nav.history.len() - 1;
                }
            } else {
                nav.history.push(HistoryEntry { route: route.clone(), scroll: 0.0 });
                nav.index = 0;
            }
        }
        self.nav.borrow_mut().returning = None;
        self.ui.global::<ui::View>().set_december_returning(false);
        self.show(route, 0.0, false, hint);
    }

    fn step(self: &Rc<Self>, delta: isize) {
        let (route, scroll) = {
            let mut nav = self.nav.borrow_mut();
            let target = nav.index as isize + delta;
            if target < 0 || target as usize >= nav.history.len() {
                return;
            }
            let scroll = self.ui.global::<ui::View>().get_scroll_y();
            let at = nav.index;
            nav.history[at].scroll = scroll;
            nav.index = target as usize;
            let destination = &nav.history[nav.index];
            let parent = delta < 0 && matches!(nav.history[at].route, Route::December { .. })
                && matches!(destination.route, Route::Stats(_));
            nav.returning = (parent || matches!(destination.route, Route::December { .. }))
                .then_some(destination.scroll);
            let entry = &nav.history[nav.index];
            (entry.route.clone(), entry.scroll)
        };
        crate::listening::changing_route();
        self.person_waits();
        // Give the entry focus on the short shell. Focusing after restoring
        // scroll would ask Slint to animate back to the top of the page.
        let returning = self.nav.borrow().returning.is_some();
        self.ui.global::<ui::View>().set_december_returning(returning);
        self.ui.global::<ui::View>().set_focus_december_entry(returning && matches!(route, Route::Stats(_))
            && self.ui.global::<ui::App>().get_keyboard_back());
        self.show(route, if returning { 0. } else { scroll }, false, None);
    }

    pub fn current_route(&self) -> Option<Route> {
        let nav = self.nav.borrow();
        nav.history.get(nav.index).map(|e| e.route.clone())
    }

    /// Reloads the page on screen from the server, and the side bar's playlists.
    pub fn refresh(self: &Rc<Self>) {
        self.refresh_page();
        self.reload_playlists();
    }

    /// Reloads the page on screen from the server.
    pub(crate) fn refresh_page(self: &Rc<Self>) {
        if let Some(route) = self.current_route() {
            if route == Route::Requests {
                self.requests_ticks.set(0);
                crate::requests::refresh();
            } else {
                let scroll = self.ui.global::<ui::View>().get_scroll_y();
                self.show(route, scroll, true, None);
            }
        }
    }

    /// The page read for `lost.generation` had no answer. That alone doesn't say the server is
    /// away: it is asked. The page goes on waiting meanwhile, for `LOST_PAGE_WAIT` at most.
    fn page_lost(self: &Rc<Self>, mut lost: LostPage) {
        // (Another page is on screen: only the server matters.)
        if self.nav.borrow().generation != lost.generation {
            return self.look_at_server();
        }
        if self.is_offline() {
            if let Some(says) = lost.says.take() {
                says(self);
            }
            return;
        }
        let generation = lost.generation;
        self.lost_page.replace(Some(lost));
        self.look_at_server();
        slint::Timer::single_shot(LOST_PAGE_WAIT, move || {
            with(|ctl| ctl.say_lost_page(generation));
        });
    }

    /// The server is slow to say whether it is there: the page says what it can. An answer that
    /// comes later still brings the page (`page_looked`).
    fn say_lost_page(self: &Rc<Self>, generation: u64) {
        if self.client().is_none() || self.nav.borrow().generation != generation {
            return;
        }
        let says = match self.lost_page.borrow_mut().as_mut() {
            Some(lost) if lost.generation == generation => lost.says.take(),
            _ => None,
        };
        if let Some(says) = says {
            says(self);
        }
    }

    /// The server was asked whether it is there, and what came of it is known. A page that was
    /// lost is read once more by itself if it is, and says what it can if not.
    pub(crate) fn page_looked(self: &Rc<Self>) {
        let Some(mut lost) = self.lost_page.take() else { return };
        if self.client().is_none() || self.nav.borrow().generation != lost.generation {
            return;
        }
        if self.is_offline() || lost.again {
            if let Some(says) = lost.says.take() {
                says(self);
            }
            return;
        }
        let Some(route) = self.current_route() else { return };
        let view = self.ui.global::<ui::View>();
        // (It said that it couldn't be read: it is on its way again.)
        if !view.get_error().is_empty() {
            view.set_loading(true);
        }
        self.reread.set(Some(lost.shown));
        self.show(route, lost.scroll, true, None);
    }

    /// Drops cached copies of pages whose content an action just changed.
    pub fn invalidate(&self, prefix: &str) {
        self.cache.borrow_mut().retain(|key, _| !key.starts_with(prefix));
        // An own list's copies: no write queued before now is made (C59).
        self.lists_dropped(prefix);
        let Some(dir) = self.pages_dir() else { return };
        let stem = file_stem(prefix);
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if entry.file_name().to_string_lossy().starts_with(&stem) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    /// Something on Home changed here: `change` is made to what is kept of it, which is read again
    /// when Home is next opened. Until that has come, it is what Home shows.
    pub(crate) fn home_changed(&self, change: impl FnOnce(&mut PageData)) {
        let key = Route::Home.cache_key();
        let Some((_, mut page)) = self.cached_page(&key) else { return };
        change(&mut page);
        if let Some(dir) = self.pages_dir() {
            store_page(&dir.join(file_name(&key)), &page);
        }
        self.remember(&key, Instant::now().checked_sub(FRESH_FOR).unwrap_or_else(Instant::now), page);
    }

    // ---- the page cache ------------------------------------------------------------------------

    /// Folder for this server and account's cached pages.
    pub(crate) fn pages_dir(&self) -> Option<PathBuf> {
        let client = self.client()?;
        let who = format!("{}|{}", client.server(), client.username());
        Some(self.paths.pages.join(file_stem(&who)))
    }

    /// Where lyrics are kept for the server that's signed in to (see `lyrics`).
    pub fn lyrics_dir(&self) -> Option<PathBuf> {
        Some(config::lyrics_dir(&self.pages_dir()?))
    }

    /// A stored copy of a page and its age: from memory, or from disk on the first visit of
    /// a session.
    fn cached_page(&self, key: &str) -> Option<(Duration, PageData)> {
        if let Some((at, data)) = self.cache.borrow().get(key) {
            return Some((at.elapsed(), data.clone()));
        }
        let path = self.pages_dir()?.join(file_name(key));
        let (age, data) = read_page(&path)?;
        let stored = Instant::now().checked_sub(age).unwrap_or_else(Instant::now);
        self.remember(key, stored, data.clone());
        Some((age, data))
    }

    /// A long playlist's stored copy is megabytes of text, and reading it back takes long
    /// enough to notice. The first time one is wanted it's read away from this thread, and
    /// the page is shown as soon as it's in memory. Returns whether that's under way.
    fn read_big_page(self: &Rc<Self>, key: &str, route: &Route, scroll: f32, hint: Option<PageData>, generation: u64) -> bool {
        const BIG: u64 = 256 * 1024;
        if self.cache.borrow().contains_key(key) {
            return false;
        }
        let Some(path) = self.pages_dir().map(|dir| dir.join(file_name(key))) else { return false };
        if !std::fs::metadata(&path).is_ok_and(|meta| meta.len() > BIG) {
            return false;
        }
        let (key, route, turn) = (key.to_string(), route.clone(), self.turn.get());
        self.quick_pool.spawn(move || {
            let read = read_page(&path);
            post(move |ctl| {
                // Another account's copy is never kept for this one.
                if ctl.turn.get() != turn {
                    return;
                }
                match read {
                    Some((age, data)) => {
                        ctl.remember(&key, Instant::now().checked_sub(age).unwrap_or_else(Instant::now), data)
                    }
                    // Not a page any more: without it the next look goes to the server.
                    None => {
                        let _ = std::fs::remove_file(&path);
                    }
                }
                if ctl.nav.borrow().generation == generation {
                    ctl.show(route, scroll, false, hint);
                }
            });
        });
        true
    }

    pub fn remember(&self, key: &str, at: Instant, data: PageData) {
        if data.waits.is_some_and(Waits::without_a_copy) { return; }
        let mut cache = self.cache.borrow_mut();
        // The first paint has no worker of its own. Back must start a new
        // lookup even if an earlier visit left a completed copy in memory.
        if data.beyond.as_ref().is_some_and(|found| !found.done) {
            if let Some((_, old)) = cache.remove(key) {
                let_go(old);
            }
            return;
        }
        if cache.len() >= MEMORY_PAGES {
            let mut ages: Vec<Instant> = cache.values().map(|(at, _)| *at).collect();
            ages.sort_unstable();
            let cutoff = ages[ages.len() / 2];
            // The own lists stay: they open at once from memory, never from a blank panel (B5).
            cache.retain(|key, (at, _)| *at > cutoff || key == own_lists::LIKED || key.starts_with("playlist:"));
        }
        if let Some((_, old)) = cache.insert(key.to_string(), (at, data)) {
            let_go(old);
        }
    }

    /// Fetches a page ahead of the click that would open it. Called when the pointer rests
    /// on something clickable.
    fn prefetch(self: &Rc<Self>, route: Route) {
        if !matches!(route, Route::Album(_) | Route::Artist(_) | Route::Playlist(_)) {
            return;
        }
        let key = route.cache_key();
        let (Some(client), Some(dir)) = (self.client(), self.pages_dir()) else { return };
        if self.cache.borrow().contains_key(&key) || dir.join(file_name(&key)).exists() {
            return;
        }
        // A playlist is read the one way an own list is, and kept by its rules (C59).
        if matches!(route, Route::Playlist(_)) {
            return self.read_list_ahead(route);
        }
        if !self.prefetching.borrow_mut().insert(key.clone()) {
            return;
        }
        let (turn, wipes) = (self.turn.get(), self.wipes.clone());
        self.api_pool.spawn(move || {
            let began = wipes.load(std::sync::atomic::Ordering::SeqCst);
            let page = fetch_whole(&client, &route, &dir, &wipes, began);
            post(move |ctl| {
                ctl.prefetching.borrow_mut().remove(&key);
                if ctl.turn.get() != turn {
                    return;
                }
                // (Nor is one kept in memory that was fetched since before a wipe.)
                if let Ok(page) = page && !page.local && !wiped_since(&ctl.wipes, began, &key) {
                    ctl.remember(&key, Instant::now(), page);
                }
            });
        });
    }

    pub(crate) fn render_stats(
        self: &Rc<Self>, period: usize, scroll: f32, first: Option<u64>, status: &str,
        data: Option<pages::StatsInput<'_>>,
    ) {
        let data = pages::stats_page(period, first, status, data, &self.playlists.borrow());
        self.apply_page(data, scroll);
    }

    pub(crate) fn show(self: &Rc<Self>, route: Route, scroll: f32, force: bool, hint: Option<PageData>) {
        // Whether this reads a lost page again by itself (`page_looked`).
        let reread = self.reread.take();
        if route == Route::Requests && crate::requests::current().is_none() && !self.requests_kept() {
            return self.leave_requests();
        }
        if !matches!(route, Route::Stats(_) | Route::December { .. }) {
            crate::listening::leave();
        }
        if !matches!(route, Route::Stats(_)) { self.set_december_entry(None, String::new()); }
        if !matches!(route, Route::December { .. }) { self.clear_december(); }
        let generation = {
            let mut nav = self.nav.borrow_mut();
            nav.generation += 1;
            nav.generation
        };
        // Which page is on screen, for a search's threads to ask (`pages::search_wanted`).
        if let Ok(mut searches) = pages::SEARCHES.lock() {
            searches.shown(generation, &route.cache_key());
        }
        let app = self.ui.global::<ui::App>();
        let (index, len) = {
            let nav = self.nav.borrow();
            (nav.index, nav.history.len())
        };
        app.set_can_go_back(index > 0);
        app.set_can_go_forward(index + 1 < len);
        self.lyrics_route(&route);
        app.set_route(route.key().into());
        app.set_page(route.page());
        if let Route::Search(query) = &route {
            if app.get_search_text() != query.as_str() {
                app.set_search_text(query.as_str().into());
            }
        } else {
            if !app.get_search_text().is_empty() {
                app.set_search_text("".into());
            }
            // Leaving search: give the keyboard back to the player shortcuts. (A refresh of
            // the page on screen isn't leaving anything, and mustn't interrupt typing. Nor is a
            // period of "Your stats" chosen by the keyboard, which stays on the choice.)
            let view = self.ui.global::<ui::View>();
            let choosing = matches!(route, Route::Stats(_)) && view.get_period_chosen();
            if !force && !choosing && !view.get_focus_december_entry() {
                app.set_main_focus(app.get_main_focus().wrapping_add(1));
            }
        }
        if !force {
            crate::keyboard::page_opened(&self.ui);
        }

        let view = self.ui.global::<ui::View>();
        if own_lists::own_key(&route).is_none() {
            self.left_own_lists();
        }
        match route {
            Route::Stats(period) => {
                crate::listening::show(self, period, scroll, force);
                return;
            }
            Route::December { .. } => {
                crate::listening::show_december(self, force);
                return;
            }
            // (Kept while unverified, with no connection: drawn at once with its words, C34.)
            Route::Requests if !force && crate::requests::current().is_some() => {
                self.requests_ticks.set(0);
                self.open_requests(scroll);
                crate::requests::refresh();
                return;
            }
            Route::Requests if crate::requests::current().is_some() => {
                view.set_error("".into());
                return self.look_at_requests();
            }
            Route::Settings => {
                view.set_loading(false);
                view.set_error("".into());
                self.refresh_cache_size();
                crate::requests::refresh();
                return;
            }
            Route::Lyrics | Route::NowPlaying => {
                view.set_loading(false);
                view.set_error("".into());
                self.load_lyrics();
                return;
            }
            Route::Downloads => {
                self.show_downloads(scroll);
                return;
            }
            Route::Import => {
                let mut page = self.import_report.borrow().clone().unwrap_or_else(|| PageData {
                    title: "Import from Spotify".into(),
                    empty: "Nothing has been imported yet. Use the + beside Playlists in the sidebar.".into(),
                    ..Default::default()
                });
                page.action = self.import_action();
                self.apply_page(page, scroll);
                return;
            }
            _ => {}
        }

        if matches!(route, Route::Search(_) | Route::Artist(_) | Route::OutsideArtist(_) | Route::OutsideAlbum(_)) {
            self.look_requests_if_stale();
        }
        let key = route.cache_key();
        // Liked songs and a playlist: read, taken and kept by their own rules (C59).
        if own_lists::own_key(&route).is_some() {
            return self.show_own(route, key, scroll, force, hint);
        }
        if !force && self.read_big_page(&key, &route, scroll, hint.clone(), generation) {
            // Until it's read: what's already known of the page, or a blank panel.
            match hint {
                Some(hint) => self.apply_page(hint, 0.0),
                None => {
                    view.set_loading(true);
                    view.set_scroll_y(0.0);
                }
            }
            return;
        }
        let search_ticket = match &route {
            Route::Search(query) => crate::journal::search_ticket(query),
            _ => None,
        };
        // A search whose outside lookups failed is looked up again, never shown as kept.
        // Do not draw a stale search before its new first stage. It could
        // supply different identities in the same slots and stale marks.
        let cached = if force { None } else {
            self.cached_page(&key).filter(|(age, data)| !data.offers_retry
                && data.beyond.as_ref().is_none_or(|found| found.done
                    && (data.search_session_current() || matches!(route, Route::Artist(_)))
                    && (*age < FRESH_FOR || !found.of_search())))
        };
        // A waiting artist page can keep the name already known from where the person clicked.
        let artist_name = match &route {
            Route::Artist(id) | Route::ArtistSongs(id) => {
                let from_hint = hint.as_ref().map(|page| page.title.as_str()).filter(|name| !name.is_empty() && *name != "Artist");
                if let Some(name) = from_hint {
                    if crate::search::current().is_none() {
                        let mut nav = self.nav.borrow_mut();
                        if nav.artist_names.len() < 64 {
                            nav.artist_names.insert(id.clone(), name.to_string());
                        }
                    }
                    Some(name.to_string())
                } else {
                    self.nav.borrow().artist_names.get(id).cloned()
                }
            }
            _ => None,
        };
        // Something to draw immediately: a stored copy, or failing that the hint.
        let shown = match cached {
            Some((age, data)) => {
                note_search_results(search_ticket, &data);
                self.apply_page(data, scroll);
                if age < FRESH_FOR {
                    self.look_for_arrived_albums();
                    self.look_for_arrived_songs();
                    self.look_for_search_finds(false);
                    self.fill_from_library();
                    self.read_album_again();
                    return;
                }
                true
            }
            None => {
                match hint {
                    Some(hint) if !force => self.apply_page(hint, 0.0),
                    // A refresh keeps what's on screen; a new page blanks the panel.
                    _ if force => {}
                    _ => {
                        view.set_loading(true);
                        view.set_scroll_y(0.0);
                    }
                }
                false
            }
        };
        // A lost page that is read again: the stored copy it was opened on is still there.
        let (shown, again) = (shown || reread == Some(true), reread.is_some());
        view.set_error("".into());
        let (Some(client), Some(dir)) = (self.client(), self.pages_dir()) else {
            crate::journal::search_results(search_ticket, 0, None);
            return;
        };
        let file = dir.join(file_name(&key));
        let search = matches!(route, Route::Search(_));
        if search && let Ok(mut searches) = pages::SEARCHES.lock() {
            searches.started(&key, generation);
        }
        if matches!(&route, Route::Search(query) if !query.is_empty()) {
            // The UI owns the backstop. A stuck transport, dropped completion
            // or lost worker cannot be responsible for ending its own page.
            Self::search_deadline(key.clone(), generation, SEARCH_WAIT);
        }
        // Both a stale copy and a refresh can leave a complete artist on
        // screen. The latter bypasses the cache, so "shown" alone misses it.
        // A page built offline from downloads alone (`local`) is not a kept server page.
        let refreshing_artist = (shown || force) && !view.get_loading()
            && matches!(&route, Route::Artist(id) if {
                let page = self.page.borrow();
                !page.local && page.tracks_route == format!("artist-songs:{id}")
            });
        let downloads = matches!(route, Route::Artist(_) | Route::ArtistSongs(_))
            .then(|| self.downloads.borrow().songs())
            .unwrap_or_default();
        let (turn, wipes) = (self.turn.get(), self.wipes.clone());
        self.api_pool.spawn(move || {
            let began = wipes.load(std::sync::atomic::Ordering::SeqCst);
            let mut page = match pages::load_with_downloads(&client, &route, &downloads) {
                Ok(page) => page,
                Err(e) => {
                    let network = matches!(e, crate::subsonic::ApiError::Network(_));
                    let home = matches!(route, Route::Home);
                    let offline_home = home && network;
                    return post(move |ctl| {
                        if ctl.client().is_none() || ctl.turn.get() != turn {
                            return;
                        }
                        if search {
                            if !pages::search_current(&key, generation) {
                                return;
                            }
                            if let Ok(mut searches) = pages::SEARCHES.lock() {
                                searches.finished(&key, generation);
                            }
                        }
                        crate::journal::search_results(search_ticket, 0, None);
                        let says = move |ctl: &Rc<Controller>| {
                            // A failed background check leaves the stored copy on screen.
                            if ctl.nav.borrow().generation != generation || shown {
                                return;
                            }
                            let view = ctl.ui.global::<ui::View>();
                            view.set_loading(false);
                            // Home was to be read again, so its kept copy wasn't drawn: it is what stays.
                            if home && let Some((_, kept)) = ctl.cached_page(&key) {
                                return ctl.apply_if_changed(kept);
                            }
                            ctl.page_failed(&e);
                            // With the server out of reach, open on what can still be played.
                            if offline_home && !ctl.downloads.borrow().is_empty() {
                                diagnostics::music_connection_failed(&e);
                                ctl.navigate(Route::Downloads);
                                ctl.toast(format!("{} Here are your downloads.", crate::offline::unreached(false, e.not_accepted(), "Can't reach your server.")));
                            }
                        };
                        if network {
                            ctl.page_lost(LostPage { generation, shown, again, scroll, says: Some(Box::new(says)) });
                        } else {
                            says(ctl);
                        }
                    });
                }
            };
            if let Some(name) = artist_name {
                pages::name_waiting_artist(&mut page, &name);
            }
            if matches!(route, Route::Artist(_)) && page.local {
                let busy = client.busy_for().is_some();
                post(move |ctl| {
                    if ctl.client().is_none() || ctl.turn.get() != turn {
                        return;
                    }
                    let says = move |ctl: &Rc<Controller>| {
                        if !shown && ctl.nav.borrow().generation == generation {
                            ctl.apply_page(page, scroll);
                        }
                    };
                    if busy {
                        says(ctl);
                    } else {
                        ctl.page_lost(LostPage { generation, shown, again, scroll, says: Some(Box::new(says)) });
                    }
                });
                return;
            }
            // With no copy of the library yet, a performer's page kept from before stays, as when the
            // server doesn't answer (also on a forced refresh, e.g. requests_source_changed).
            if (shown || refreshing_artist) && matches!(route, Route::Artist(_)) && page.waits.is_some_and(Waits::without_a_copy) {
                return;
            }
            if !shown && !refreshing_artist {
                // First paint as soon as the essentials are in; extras follow.
                let page = page.clone();
                let key = key.clone();
                post(move |ctl| {
                    if ctl.client().is_none() || ctl.turn.get() != turn {
                        return;
                    }
                    if search && !pages::search_current(&key, generation) {
                        return;
                    }
                    ctl.remember(&key, Instant::now(), page.clone());
                    ctl.observe_playlist(&page);
                    // (With no copy of the library yet, it says nothing of the list a queue came from.)
                    if !page.waits.is_some_and(Waits::without_a_copy) { ctl.source_list_now(&key, &page.songs); }
                    if ctl.nav.borrow().generation == generation {
                        ctl.apply_page(page, scroll);
                    }
                });
            }
            // Extras that take a while are shown part by part as they come in. A search's are
            // shown while it is wanted: its page is on screen, or the same words are and it is
            // their newest fetch (an earlier visit's lookup is still the one that answers
            // them). Its lookups stop waiting for the server's turn once it is not.
            let wanted: crate::requests::Wanted = if search {
                let key = key.clone();
                std::sync::Arc::new(move || pages::search_wanted(generation, &key))
            } else {
                crate::requests::always_wanted()
            };
            let on_screen = {
                let wanted = wanted.clone();
                move |ctl: &Controller| if search { wanted() } else { ctl.nav.borrow().generation == generation }
            };
            let on_screen = std::sync::Arc::new(on_screen);
            let mut publish = {
                let on_screen = on_screen.clone();
                move |mut part: PageData| {
                    let on_screen = on_screen.clone();
                    post(move |ctl| {
                        if ctl.client().is_none() || ctl.turn.get() != turn {
                            return;
                        }
                        if on_screen(ctl) && part.search_session_current() {
                            // Biography and popular tracks are ready. The missing
                            // albums are still being looked up. Keep the live
                            // shelf, including any request marks changed since
                            // the refresh began, until the final page replaces it.
                            if refreshing_artist
                                && let Some(shelf) = ctl.page.borrow().shelves.iter().find(|s| s.title == "Not in your library")
                            {
                                let mut shelf = shelf.clone();
                                shelf.cards.retain(|card| !part.has_artist_album(&card.title));
                                if !shelf.cards.is_empty() {
                                    part.shelves.push(shelf);
                                    // (What its buttons ask for goes with it.)
                                    part.beyond = ctl.page.borrow().beyond.clone();
                                    part.request_connection = ctl.page.borrow().request_connection;
                                }
                            }
                            ctl.apply_if_changed(part);
                        }
                    });
                }
            };
            let whole = pages::enrich(&client, &route, &page, &mut publish, &wanted).unwrap_or(page);
            // Only the newest fetch of a search's words keeps its page, and only a finished
            // one: a search that stopped (nobody wanted it) is still "Looking…", and coming
            // back to its words must look again, not show that with nothing in flight.
            let unfinished = search && whole.beyond.as_ref().is_some_and(|found| !found.done);
            let keep = !search || (!unfinished && pages::search_current(&key, generation));
            if keep {
                store_fetched(&file, &key, &whole, &wipes, began);
            }
            post(move |ctl| {
                if ctl.client().is_none() || ctl.turn.get() != turn {
                    return;
                }
                if search && !pages::search_current(&key, generation) {
                    return;
                }
                let current = whole.search_session_current();
                let whole = if search && current && !unfinished {
                    ctl.keep_newer_library_finds(whole)
                } else {
                    whole
                };
                note_search_results(search_ticket, &whole);
                if search && (unfinished || !current) {
                    ctl.end_unanswered_search(&key, generation);
                    return;
                }
                if keep && current {
                    ctl.remember(&key, Instant::now(), whole.clone());
                }
                ctl.observe_playlist(&whole);
                if !whole.waits.is_some_and(Waits::without_a_copy) { ctl.source_list_now(&key, &whole.songs); }
                if current && on_screen(ctl) {
                    ctl.apply_if_changed(whole);
                }
                if let Ok(mut searches) = pages::SEARCHES.lock() {
                    searches.finished(&key, generation);
                }
                // (It was put under what the library had when the search began.)
                ctl.look_for_search_finds(false);
                // (The copy may have come while the page was made.)
                ctl.fill_from_library();
            });
        });
    }

    /// The button under the page's title.
    fn page_action(self: &Rc<Self>) {
        let retry = self.page.borrow().offers_retry;
        match self.current_route() {
            Some(Route::Import) => self.prompt_request_missing_songs(),
            Some(route @ (Route::OutsideAlbum(_) | Route::OutsideArtist(_))) if retry => self.show(route, 0.0, false, None),
            Some(Route::OutsideAlbum(_)) => self.ask_for_album_shown(),
            Some(Route::OutsideArtist(_)) => self.prompt_request_all(),
            // "Find music": the cursor goes into the search box.
            Some(Route::Requests) => {
                let app = self.ui.global::<ui::App>();
                app.set_search_focus(app.get_search_focus() + 1);
            }
            _ => {}
        }
    }

    fn search_deadline(key: String, generation: u64, delay: Duration) {
        slint::Timer::single_shot(delay, move || {
            with(|ctl| ctl.end_unanswered_search(&key, generation));
        });
    }

    fn end_unanswered_search(self: &Rc<Self>, key: &str, generation: u64) {
        let (visible, page) = {
            let Ok(mut searches) = pages::SEARCHES.lock() else { return };
            if !searches.newest(key, generation) {
                return;
            }
            let visible = searches.wanted(generation, key);
            (visible, searches.expire(key, generation, self.search_whole.borrow().as_ref()))
        };
        self.cache.borrow_mut().remove(key);
        if !visible {
            return;
        }
        let view = self.ui.global::<ui::View>();
        if view.get_loading() {
            // No first paint arrived. The view may still hold the previous
            // query behind its loading screen. Never bring that page back.
            view.set_loading(false);
            view.set_error("The search couldn't finish.".into());
        } else if let Some(page) = page {
            self.apply_if_changed(page);
        }
    }

    /// Narrows the search on screen to one kind of result (or back to all of them).
    fn set_search_filter(self: &Rc<Self>, filter: usize) {
        if self.search_filter.get() == filter {
            return;
        }
        self.search_filter.set(filter);
        let whole = self.search_whole.borrow().clone();
        if let Some(whole) = whole {
            self.apply_page(whole, 0.0);
        }
    }

    /// Replaces the page on screen with a newer copy, unless nothing differs.
    fn apply_if_changed(self: &Rc<Self>, mut data: PageData) {
        self.with_marks(&mut data);
        // A search on screen is a view of what was found: compare with that, not the view.
        if self.search_whole.borrow().as_ref() == Some(&data) {
            return;
        }
        {
            let current = self.page.borrow();
            if *current == data {
                return;
            }
            // The grid on screen has scrolled further than the first page just checked.
            let grown = current.grid.len() > data.grid.len() && current.grid.starts_with(&data.grid);
            if grown && !data.grid.is_empty() {
                return;
            }
        }
        let scroll = self.ui.global::<ui::View>().get_scroll_y();
        self.draw_page(data, scroll, true);
    }

    /// Offline mode switched on or off by the person: from Settings' switch or from the
    /// offline chip's menu, by the one path (linking, sharing and Requests follow it).
    pub(crate) fn switch_offline(self: &Rc<Self>, on: bool) {
        let changed = self.settings.borrow().offline != on;
        if on {
            // Said, and written, while there is still a line to say it on.
            self.jam_goes_offline();
            self.guest_goes();
        }
        crate::nexus::offline_is(on);
        if changed && on {
            self.shared_session_changed();
            diagnostics::offline_changed(true);
        }
        self.set_offline_mode(on);
        if changed && !on {
            diagnostics::offline_changed(false);
            self.look_for_an_update_again();
        }
    }

    pub fn apply_page(self: &Rc<Self>, data: PageData, scroll: f32) {
        self.draw_page(data, scroll, false);
    }

    fn draw_page(self: &Rc<Self>, mut data: PageData, scroll: f32, updating: bool) {
        self.with_marks(&mut data);
        self.asking.page_drawn(self.current_route());
        let view = self.ui.global::<ui::View>();
        // A search is shown through whichever of its chips is chosen; everything it found is
        // kept, so choosing another needs no new search.
        let data = match self.current_route() {
            Some(Route::Search(query)) if !query.is_empty() => {
                if *self.search_filter_query.borrow() != query {
                    self.search_filter.set(0);
                    self.search_filter_query.replace(query);
                }
                let mut shown = pages::search_view(&data, self.search_filter.get());
                self.project_lyrics(&data, &mut shown);
                self.search_whole.replace(Some(data));
                show_chips(&view, &pages::SEARCH_FILTERS);
                view.set_kind(self.search_filter.get() as i32);
                shown
            }
            Some(Route::Stats(period)) => {
                // The chips choose how far back the figures go.
                self.search_whole.replace(None);
                show_chips(&view, &pages::STATS_PERIODS);
                view.set_kind(period.min(pages::STATS_PERIODS.len() - 1) as i32);
                data
            }
            _ => {
                self.search_whole.replace(None);
                if view.get_kinds().row_count() > 0 {
                    view.set_kinds(ModelRc::default());
                }
                data
            }
        };
        let mut scroll = scroll;
        if !crate::listening::checking_stats(&data) && !december::loading(&data)
            && let Some(saved) = self.nav.borrow_mut().returning.take() {
            if view.get_december_returning() && scroll == 0. && (!data.stats.is_empty() || data.december.is_some()) {
                scroll = saved;
            }
            view.set_december_returning(false);
        }
        // When every item retains its slot, keep the live viewport and the
        // models backing the controls under the pointer and keyboard focus.
        let anchored = updating && pages::same_search_slots(&self.page.borrow(), &data);
        // The finer choices under the chosen chip, where the page has any.
        let filters: Vec<SharedString> = data.filters.iter().map(|(name, _)| name.as_str().into()).collect();
        if filters.len() != view.get_sub_kinds().row_count() || filters.iter().zip(view.get_sub_kinds().iter()).any(|(a, b)| *a != b) {
            view.set_sub_kinds(ModelRc::new(VecModel::from(filters)));
        }
        view.set_sub_kind(data.filter as i32);
        let stats = view.get_stats();
        let figures = data.stats.iter().map(|(value, label)| ui::Stat { value: value.as_str().into(), label: label.as_str().into() });
        if stats.row_count() == data.stats.len() {
            for (index, (old, new)) in stats.iter().zip(figures).enumerate() {
                if old != new {
                    stats.set_row_data(index, new);
                }
            }
        } else {
            view.set_stats(ModelRc::new(VecModel::from(figures.collect::<Vec<_>>())));
        }
        self.draw_stats_charts(&data.stats_habits);
        if data.december.is_some() && data.december != self.page.borrow().december {
            self.clear_selection();
        }
        december::install(&view, self.page.borrow().december.as_deref(), data.december.as_deref());
        view.set_stats_habits_note(data.stats_habits_note.as_str().into());
        view.set_stats_note(data.stats_note.as_str().into());
        view.set_stats_first_lead(data.stats_first_lead.as_str().into());
        view.set_stats_first_title(data.stats_first_title.as_str().into());
        view.set_stats_first_artist(data.stats_first_artist.as_str().into());
        view.set_stats_first_time(data.stats_first_time.as_str().into());
        view.set_tracks_route(data.tracks_route.as_str().into());
        view.set_tracks_action(data.tracks_action.as_str().into());
        view.set_offers_route(data.offers_route.as_str().into());
        view.set_label(data.label.as_str().into());
        view.set_title(data.title.as_str().into());
        view.set_subtitle(data.subtitle.as_str().into());
        view.set_subtitle_route(data.subtitle_route.as_str().into());
        view.set_meta(data.meta.as_str().into());
        view.set_about(data.about.as_str().into());
        view.set_cover(data.cover.as_str().into());
        view.set_cover_round(data.cover_round);
        view.set_liked_songs(data.liked_songs);
        view.set_can_play(data.can_play);
        view.set_has_menu(data.has_menu);
        view.set_notice(data.notice.as_str().into());
        view.set_notice_calm(data.notice_calm);
        view.set_notice_action(data.notice_action.as_str().into());
        view.set_notice_other(data.notice_other.as_str().into());
        view.set_pending(data.pending);
        view.set_can_star(data.star.is_some());
        view.set_starred(match &data.star {
            Some((_, id)) => self.stars.borrow().get(id).copied().unwrap_or(data.starred),
            None => false,
        });
        // An artist can link to All songs even without any popular tracks.
        let empty_artist = data.songs.is_empty() && data.tracks_route.starts_with("artist-songs:");
        view.set_tracks_title(if empty_artist { "" } else { &data.tracks_title }.into());
        view.set_show_album(data.show_album);
        view.set_show_cover(data.show_cover);
        view.set_show_number(data.show_number);
        view.set_empty(data.empty.as_str().into());
        view.set_sorts(ModelRc::new(VecModel::from(
            data.sorts.iter().map(|s| SharedString::from(s.as_str())).collect::<Vec<_>>(),
        )));
        view.set_sort(data.sort as i32);

        // A different page starts with its list unfiltered and in its own order.
        let key = self.current_route().map(|route| route.cache_key()).unwrap_or_default();
        let same_view = self.track_view.borrow().key == key;
        if !same_view {
            // It opens in the order it was last left in. A playlist nobody has sorted yet
            // opens with the songs added most recently at the top.
            let (sort, descending) = self.list_sort(&key);
            *self.track_view.borrow_mut() = TrackView { key, sort, descending, ..Default::default() };
            view.set_filter("".into());
        }

        // Leave lists alone when their content didn't change, so a background refresh or the
        // arrival of a page's extras doesn't disturb what's being looked at.
        let (same_tracks, same_tiles, same_shelves, same_grid) = {
            let old = self.page.borrow();
            (
                same_view
                    && old.songs == data.songs
                    && old.song_notes == data.song_notes
                    && old.looked_up == data.looked_up
                    && old.album_numbers == data.album_numbers
                    && old.disc_sections == data.disc_sections
                    && old.asked == data.asked
                    && old.asked_sections == data.asked_sections
                    && self.tracks_model.row_count() == self.track_view.borrow().map.len(),
                old.tiles == data.tiles && !old.tiles.is_empty(),
                old.shelves == data.shelves && !old.shelves.is_empty(),
                old.grid == data.grid && !old.grid.is_empty(),
            )
        };
        if !same_tiles {
            view.set_tiles(cards_model(&data.tiles));
        }
        let shelves_model = |shelves: &[pages::ShelfData]| {
            ModelRc::new(VecModel::from(
                shelves
                    .iter()
                    .map(|shelf| ui::Shelf {
                        title: shelf.title.as_str().into(),
                        route: shelf.route.as_str().into(),
                        wrap: shelf.wrap,
                        cards: ModelRc::new(VecModel::from(shelf.cards.iter().map(|card| data.card_ui(card)).collect::<Vec<_>>())),
                    })
                    .collect::<Vec<_>>(),
            ))
        };
        if !same_shelves {
            view.set_shelves(shelves_model(&data.shelves));
        }
        view.set_action(data.action.as_str().into());
        let outside_search = data.beyond.as_ref().is_some_and(|found| found.of_search());
        view.set_outside_search(outside_search);
        view.set_looking_outside(data.beyond.as_ref().is_some_and(|found| !found.done));
        view.set_offers_title(data.offers_title.as_str().into());
        view.set_offers_heading(data.offers_heading.as_str().into());
        view.set_offers_note(data.offers_note.as_str().into());
        view.set_offers_retry(data.offers_retry);
        view.set_more_arrived(data.more_arrived);
        if self.page.borrow().offers != data.offers || data.offers.is_empty() {
            let offers = data.offers
                .iter()
                .map(|offer| {
                    let (artist, parts) = crate::artists::split_label(&offer.artist, &offer.artists, &offer.artist_id);
                    ui::Offer {
                        album: offer.album.as_str().into(),
                        album_title: offer.album_title.as_str().into(),
                        title: offer.title.as_str().into(),
                        artist: artist.into(),
                        artists: crate::artists::to_ui_parts(&parts),
                        artist_id: offer.artist_id.as_str().into(),
                        artist_name: offer.artist_name.as_str().into(),
                        about: offer.about.as_str().into(),
                        cover: offer.cover.as_str().into(),
                        duration: if offer.seconds > 0 { clock(offer.seconds).into() } else { "".into() },
                        requested: offer.requested,
                        unavailable: self.offer_unavailable(offer),
                        song: offer.song.as_str().into(),
                        mark: crate::pages::beyond::button(offer.mark),
                        number: offer.number.as_str().into(),
                        marked: offer.marked,
                        may_sample: self.clip_of(offer).0,
                        sample: self.clip_of(offer).1,
                    }
                })
                .collect::<Vec<_>>();
            if !anchored || !update_slots(&view.get_offers(), &offers) {
                view.set_offers(ModelRc::new(VecModel::from(offers)));
            }
        }
        if outside_search {
            let tail = view.get_tail();
            let mut shelves = Vec::new();
            for (index, shelf) in data.tail.iter().enumerate() {
                let cards = shelf.cards.iter().map(|card| data.card_ui(card)).collect::<Vec<_>>();
                if anchored && let Some(mut old) = tail.row_data(index) {
                    if !update_slots(&old.cards, &cards) {
                        old.cards = ModelRc::new(VecModel::from(cards));
                    } else if old.route.as_str() == shelf.route {
                        continue;
                    }
                    old.route = shelf.route.as_str().into();
                    tail.set_row_data(index, old);
                } else {
                    shelves.push(ui::Shelf {
                        title: shelf.title.as_str().into(),
                        route: shelf.route.as_str().into(),
                        wrap: shelf.wrap,
                        cards: ModelRc::new(VecModel::from(cards)),
                    });
                }
            }
            if !anchored {
                view.set_tail(ModelRc::new(VecModel::from(shelves)));
            }
        } else if self.page.borrow().tail != data.tail || data.tail.is_empty() {
            view.set_tail(shelves_model(&data.tail));
        }
        if self.page.borrow().lead != data.lead || data.lead.is_empty() {
            view.set_lead(shelves_model(&data.lead));
        }
        if !same_grid {
            self.grid_model.set_vec(grid_rows(&data.grid, self.grid_columns.get()));
        }
        self.grid_loading.set(false);
        let old_map = std::mem::take(&mut self.track_view.borrow_mut().map);
        let marks_changed = self.page.borrow().lyric_matches != data.lyric_matches;
        let old = std::mem::replace(&mut *self.page.borrow_mut(), data);
        self.show_samples();
        if !same_tracks {
            // A change to the list on screen draws only the rows it changes, where they are
            // few (B6).
            if !(same_view && self.patch_tracks(Before::Page(&old), &old_map)) {
                self.rebuild_tracks();
            }
            self.top_up_page();
            let_go(old);
        } else {
            self.track_view.borrow_mut().map = old_map;
            self.sync_track_view();
        }

        if marks_changed {
            self.sync_lyric_marks();
        }
        view.set_error("".into());
        view.set_loading(false);
        if !anchored {
            view.set_scroll_y(scroll);
        }
        self.mark_song_sought();
    }

    /// Rebuilds the song rows from the page's songs, as filtered and sorted.
    pub fn rebuild_tracks(&self) {
        let rows = {
            let page = self.page.borrow();
            let added = self.added_dates(&page);
            self.track_view.borrow_mut().arrange(&page.songs, &added);
            *self.page_added.borrow_mut() = added;
            self.track_rows(&page)
        };
        let sections = rows.last().map(|row| row.sections_before).unwrap_or(0);
        self.ui.global::<ui::View>().set_track_sections(sections);
        self.tracks_model.set_vec(rows);
        self.track_places.borrow_mut().clear();
        self.set_cursor_row(None, false);
        // The rows are new, so nothing is selected any more.
        self.selection.borrow_mut().clear();
        self.selection_anchor.set(None);
        self.ui.global::<ui::View>().set_selection_count(0);
        self.sync_track_view();
    }

    /// The song rows drawn again after a change to the list they show (`old`, arranged as
    /// `old_map`), replacing only the rows that differ when they are a short run together (a
    /// like, an unlike, a reading that adds or takes out a song or two): the rest of a long list
    /// is left as it is, so the change costs the same at 20,000 songs as at 300 (B6). Returns
    /// false, having changed nothing on screen, where the rows must all be drawn again.
    fn patch_tracks(&self, before: Before, old_map: &[usize]) -> bool {
        const MOST_ROWS: usize = 32;
        let page = self.page.borrow();
        let old_flags = match before {
            Before::Page(old) => (old.disc_sections || old.looked_up != page.looked_up, old.album_numbers),
            Before::Moved(..) => (page.disc_sections, page.album_numbers),
        };
        // (A request's row has more to it than the song it is drawn from.)
        if page.disc_sections || page.request_page || old_flags != (false, page.album_numbers) || self.tracks_model.row_count() != old_map.len() {
            return false;
        }
        let old_added = self.page_added.borrow().clone();
        let added = self.added_dates_after(&page, before, &old_added);
        self.track_view.borrow_mut().arrange(&page.songs, &added);
        let map = self.track_view.borrow().map.clone();
        let same = |o: usize, n: usize| {
            let (i, j) = (old_map[o], map[n]);
            match before {
                Before::Page(old) => {
                    old.songs.get(i).zip(page.songs.get(j)).is_some_and(|(a, b)| same_row(a, b))
                        && old_added.get(i) == added.get(j)
                        && old.song_notes.get(i) == page.song_notes.get(j)
                }
                // (The songs are the same ones, moved: so are when each was added and its note.)
                Before::Moved(moved, _) => moved(i) == Some(j),
            }
        };
        let (old_len, new_len) = (old_map.len(), map.len());
        let both = old_len.min(new_len);
        let first = (0..both).find(|&row| !same(row, row)).unwrap_or(both);
        let last = (0..both - first).find(|&back| !same(old_len - 1 - back, new_len - 1 - back)).unwrap_or(both - first);
        let (gone, came) = (old_len - last - first, new_len - last - first);
        if gone.max(came) > MOST_ROWS {
            return false;
        }
        *self.page_added.borrow_mut() = added;
        // Nothing is selected in the rows kept either (`take_list_in` chooses them again).
        for &row in self.selection.borrow().iter() {
            if let Some(mut track) = self.tracks_model.row_data(row).filter(|track| track.selected) {
                track.selected = false;
                self.tracks_model.set_row_data(row, track);
            }
        }
        let removing = self.pending_remove_places(&page);
        let rows: Vec<ui::Track> = (first..first + came)
            .map(|row| {
                let mut track = self.track_row_at(&page, map[row]);
                track.removing = removing.contains(&map[row]);
                track
            })
            .collect();
        // Where each song is among the rows, where noted (`each_row_of`), follows: the rows
        // after the change move by as many as came less those gone.
        {
            let mut places = self.track_places.borrow_mut();
            if !places.is_empty() {
                places.retain(|_, rows| {
                    rows.retain_mut(|row| {
                        if *row >= first + gone {
                            *row = *row + came - gone;
                            true
                        } else {
                            *row < first
                        }
                    });
                    !rows.is_empty()
                });
                for (at, row) in rows.iter().enumerate() {
                    let place = places.entry(crate::ids::recording(&row.id).into_owned()).or_default();
                    place.push(first + at);
                    place.sort_unstable();
                }
            }
        }
        for (at, row) in rows.iter().enumerate().take(gone) {
            self.tracks_model.set_row_data(first + at, row.clone());
        }
        for (at, row) in rows.into_iter().enumerate().skip(gone) {
            self.tracks_model.insert(first + at, row);
        }
        for _ in came..gone {
            self.tracks_model.remove(first + came);
        }
        drop(page);
        self.ui.global::<ui::View>().set_track_sections(0);
        self.set_cursor_row(None, false);
        self.selection.borrow_mut().clear();
        self.selection_anchor.set(None);
        self.ui.global::<ui::View>().set_selection_count(0);
        self.sync_track_view();
        self.sync_removing();
        true
    }

    /// The page on screen was changed where it is (`moved` gives each song's new place, or
    /// None for one taken out): its count and rows are drawn again, only those that changed
    /// where they are few (B6). The caller keeps the view and the selection.
    pub(crate) fn redraw_page_edited(self: &Rc<Self>, moved: &dyn Fn(usize) -> Option<usize>, had: usize) {
        let view = self.ui.global::<ui::View>();
        {
            let page = self.page.borrow();
            view.set_meta(page.meta.as_str().into());
            view.set_can_play(page.can_play);
        }
        let old_map = std::mem::take(&mut self.track_view.borrow_mut().map);
        if !self.patch_tracks(Before::Moved(moved, had), &old_map) {
            self.rebuild_tracks();
        }
        self.top_up_page();
    }

    /// Whether a playlist Recommended offer row cannot be played right now (same rule as song
    /// lists: offline or server unreachable and not downloaded or cached on this PC).
    pub(crate) fn offer_unavailable(&self, offer: &pages::OfferData) -> bool {
        if offer.song.is_empty() || !self.is_offline() {
            return false;
        }
        if self.downloads.borrow().plays_for(&offer.song, true).is_some() {
            return false;
        }
        crate::search::current()
            .and_then(|index| index.song(&offer.song).cloned())
            .is_none_or(|song| !self.plays_offline(&song))
    }

    /// Each row on screen dimmed or not as it can be played now, drawn again only where that
    /// changes: the rows, the selection and the view stay.
    pub fn redraw_unavailable(&self) {
        let offline = self.is_offline();
        let page = self.page.borrow();
        let map = self.track_view.borrow().map.clone();
        for (row, &index) in map.iter().enumerate() {
            let (Some(song), Some(mut track)) = (page.songs.get(index), self.tracks_model.row_data(row)) else { continue };
            let unavailable = not_here(&page, song) || offline && !self.plays_offline(song);
            if std::mem::replace(&mut track.unavailable, unavailable) != unavailable {
                self.tracks_model.set_row_data(row, track);
            }
        }
        if !page.offers.is_empty() {
            let offers = self.ui.global::<ui::View>().get_offers();
            for (row, offer_data) in page.offers.iter().enumerate() {
                let Some(mut offer) = offers.row_data(row) else { continue };
                let unavailable = self.offer_unavailable(offer_data);
                if std::mem::replace(&mut offer.unavailable, unavailable) != unavailable {
                    offers.set_row_data(row, offer);
                }
            }
        }
    }

    /// Updates dimmed state on playlist rows waiting for the server to confirm removal (C71 R3).
    pub(crate) fn sync_removing(&self) {
        let page = self.page.borrow();
        let removing = self.pending_remove_places(&page);
        let map = self.track_view.borrow().map.clone();
        for (row, &index) in map.iter().enumerate() {
            let Some(mut track) = self.tracks_model.row_data(row) else { continue };
            let is_removing = removing.contains(&index);
            if std::mem::replace(&mut track.removing, is_removing) != is_removing {
                self.tracks_model.set_row_data(row, track);
            }
        }
    }

    // ---- selecting songs -----------------------------------------------------------------------

    /// Replaces the selection, updating only the rows whose state changed.
    fn set_selection(&self, mut rows: std::collections::BTreeSet<usize>) {
        if let Some(songs) = self.december_songs() {
            rows.retain(|i| songs.rows.row_data(*i).is_some_and(|row| !row.track.id.is_empty()));
            for (i, mut row) in songs.rows.iter().enumerate() {
                if row.track.selected != rows.contains(&i) {
                    row.track.selected = !row.track.selected;
                    songs.rows.set_row_data(i, row);
                }
            }
        }
        let old = self.selection.replace(rows.clone());
        for &row in old.symmetric_difference(&rows) {
            if let Some(mut track) = self.tracks_model.row_data(row) {
                track.selected = rows.contains(&row);
                self.tracks_model.set_row_data(row, track);
            }
        }
        self.ui.global::<ui::View>().set_selection_count(rows.len() as i32);
    }

    /// A row was clicked: plain selects it alone, Ctrl adds or removes it, Shift selects
    /// everything from the last row clicked to this one.
    fn track_clicked(&self, row: usize, ctrl: bool, shift: bool) {
        let mut rows = self.selection.borrow().clone();
        match (shift, self.selection_anchor.get()) {
            (true, Some(anchor)) => {
                if !ctrl {
                    rows.clear();
                }
                rows.extend(row.min(anchor)..=row.max(anchor));
            }
            _ => {
                if ctrl {
                    if !rows.remove(&row) {
                        rows.insert(row);
                    }
                } else {
                    rows = [row].into();
                }
                self.selection_anchor.set(Some(row));
            }
        }
        self.set_cursor_row(Some(row), false);
        self.set_selection(rows);
        // The keyboard follows the click: out of the search box, if it was there, so the
        // arrow keys carry on from this row.
        let app = self.ui.global::<ui::App>();
        app.set_main_focus(app.get_main_focus().wrapping_add(1));
    }

    pub fn clear_selection(&self) {
        self.selection_anchor.set(None);
        self.set_cursor_row(None, false);
        self.set_selection(Default::default());
    }

    /// Notes which row the keyboard is on, and has it scrolled into view if asked.
    fn set_cursor_row(&self, row: Option<usize>, reveal: bool) {
        self.selection_cursor.set(row);
        let view = self.ui.global::<ui::View>();
        view.set_cursor_row(row.map_or(-1, |row| row as i32));
        if reveal {
            view.set_reveal_tick(view.get_reveal_tick().wrapping_add(1));
        }
    }

    /// An arrow key: moves the keyboard's row by `delta` and selects it, or with Shift held
    /// selects everything from where the selection started to it.
    fn move_selection(&self, delta: i32, extend: bool) {
        let count = self.tracks_model.row_count();
        if count == 0 {
            return;
        }
        let row = match self.selection_cursor.get() {
            Some(at) => (at as i64 + delta as i64).clamp(0, count as i64 - 1) as usize,
            // Nothing chosen yet: start at the top going down, at the bottom going up.
            None if delta > 0 => 0,
            None => count - 1,
        };
        let rows = match (extend, self.selection_anchor.get()) {
            (true, Some(anchor)) => (row.min(anchor)..=row.max(anchor)).collect(),
            _ => {
                self.selection_anchor.set(Some(row));
                [row].into()
            }
        };
        self.set_cursor_row(Some(row), true);
        self.set_selection(rows);
    }

    /// Delete: takes the selected songs out of the playlist on screen, the same as the menu's
    /// "Remove from this playlist". The lit ones, and only those (C101).
    fn remove_selection(self: &Rc<Self>) {
        let row = {
            let lit = self.selection.borrow();
            self.selection_cursor.get().filter(|row| lit.contains(row)).or_else(|| lit.first().copied())
        };
        let Some(row) = row else { return };
        match self.page.borrow().playlist.as_ref().map(|playlist| nexus_core::playlists::read_only(&playlist.id)) {
            None => return,
            Some(true) => return self.toast(crate::actions::READ_ONLY),
            Some(false) => {}
        }
        self.open_track_menu(row, 0.0, 0.0);
        self.act_on_menu("remove-playlist");
    }

    /// The rows an action on `row` applies to: the whole selection if `row` is part of one,
    /// otherwise that row alone (which becomes the selection, with the keyboard on it).
    pub fn rows_for(&self, row: usize) -> Vec<usize> {
        let selected = self.selection.borrow().clone();
        if selected.len() > 1 && selected.contains(&row) {
            return selected.into_iter().collect();
        }
        self.selection_anchor.set(Some(row));
        self.set_cursor_row(Some(row), false);
        self.set_selection([row].into());
        vec![row]
    }

    /// The songs on these rows, with each one's position in the page's own list.
    pub fn songs_on(&self, rows: &[usize]) -> Vec<(usize, Song)> {
        let page = self.page.borrow();
        rows.iter()
            .filter_map(|&row| self.song_index(row))
            .filter_map(|index| page.songs.get(index).map(|song| (index, song.clone())))
            .collect()
    }

    /// Rows were dragged onto a playlist in the sidebar or onto the queue panel.
    fn rows_dropped(self: &Rc<Self>, row: usize, target: &str) {
        // The song picked up, wherever an update has moved it (D3).
        let Some(row) = self.drag_row_now(row) else {
            return self.toast("That song has gone from the list meanwhile. Nothing was added.");
        };
        let songs: Vec<Song> = self.songs_on(&self.rows_for(row)).into_iter().map(|(_, song)| song).collect();
        let songs: Vec<Song> = songs.into_iter().filter(|s| !s.id.is_empty()).collect();
        if songs.is_empty() {
            return;
        }
        if let Some(id) = target.strip_prefix("playlist:") {
            // (It says itself which it leaves out.)
            return self.add_to_playlist(id.to_string(), songs);
        }
        let songs = crate::ids::in_library(songs);
        if songs.is_empty() {
            return self.toast(crate::ids::NOT_IN_LIBRARY);
        }
        if target == "queue" {
            let count = songs.len();
            self.enqueue(songs, false);
            self.toast(if count == 1 { "Added to queue".to_string() } else { format!("{count} songs added to queue") });
        }
    }

    /// Shows the state of the filter and sort controls.
    fn sync_track_view(&self) {
        let page = self.page.borrow();
        let state = self.track_view.borrow();
        let view = self.ui.global::<ui::View>();
        let can_filter = self.is_own_list(&page);
        view.set_can_filter(can_filter && !page.songs.is_empty());
        // The same column says how often each song was played, on a page that counts plays.
        view.set_show_added(can_filter || !page.song_notes.is_empty());
        view.set_track_sort_index(state.sort as i32);
        view.set_track_sort(
            match (state.sort, page.playlist.is_some()) {
                (0, false) => "Default order",
                (sort, _) => TRACK_SORTS[sort.min(TRACK_SORTS.len() - 1)],
            }
            .into(),
        );
        view.set_track_sort_custom(state.sort == 0);
        view.set_track_sort_descending(state.descending);
        view.set_can_reorder(page.playlist.as_ref().is_some_and(|playlist| !nexus_core::playlists::read_only(&playlist.id)) && state.is_default() && !page.pending);
        if !state.filter.trim().is_empty() && state.map.is_empty() {
            view.set_empty(format!("No songs here match “{}”.", state.filter.trim()).into());
        } else {
            view.set_empty(page.empty.as_str().into());
        }
        drop((page, state));
        self.sync_download_button();
        self.sync_playing();
        self.sync_page_shuffle();
    }

    /// Playlists, Liked songs and Downloads: lists of the user's own making, which can be
    /// filtered, show when each song was added, and remember how they were sorted.
    fn is_own_list(&self, page: &PageData) -> bool {
        page.playlist.is_some()
            || page.liked_songs
            || matches!(self.current_route(), Some(Route::Downloads | Route::Songs | Route::ArtistSongs(_)))
    }

    /// When each of the page's songs was added to it; empty if the page has no such date.
    fn added_dates(&self, page: &PageData) -> Vec<i64> {
        use crate::added::parse_time;
        if let Some(playlist) = &page.playlist {
            self.playlist_dates(&playlist.id, &page.songs)
        } else if page.liked_songs {
            page.songs.iter().map(|song| song.starred.as_deref().map(parse_time).unwrap_or(0)).collect()
        } else if matches!(self.current_route(), Some(Route::Downloads)) {
            let downloads = self.downloads.borrow();
            page.songs.iter().map(|song| downloads.added_at(&song.id)).collect()
        } else if matches!(self.current_route(), Some(Route::Songs | Route::ArtistSongs(_))) {
            // When each came into the library.
            page.songs.iter().map(|song| crate::added::day_start(parse_time(&song.created))).collect()
        } else {
            Vec::new()
        }
    }

    /// As `added_dates`, after a change to Liked songs (`before`, whose songs were added at
    /// `old_added`): the songs that stayed keep theirs, and only the rest are worked out (B6).
    fn added_dates_after(&self, page: &PageData, before: Before, old_added: &[i64]) -> Vec<i64> {
        let liked = |song: &Song| song.starred.as_deref().map(crate::added::parse_time).unwrap_or(0);
        if !page.liked_songs || page.playlist.is_some() || matches!(self.current_route(), Some(Route::Downloads | Route::Songs | Route::ArtistSongs(_))) {
            return self.added_dates(page);
        }
        match before {
            Before::Page(old) if old.liked_songs && old_added.len() == old.songs.len() => {
                let (new, old_songs) = (&page.songs, &old.songs);
                let both = new.len().min(old_songs.len());
                let same = |a: &Song, b: &Song| a.starred == b.starred;
                let first = (0..both).find(|&at| !same(&new[at], &old_songs[at])).unwrap_or(both);
                let last = (0..both - first)
                    .find(|&back| !same(&new[new.len() - 1 - back], &old_songs[old_songs.len() - 1 - back]))
                    .unwrap_or(both - first);
                let mut added = Vec::with_capacity(new.len());
                added.extend_from_slice(&old_added[..first]);
                added.extend(new[first..new.len() - last].iter().map(liked));
                added.extend_from_slice(&old_added[old_added.len() - last..]);
                added
            }
            Before::Moved(moved, had) if old_added.len() == had => {
                let mut added = vec![None; page.songs.len()];
                for (at, &when) in old_added.iter().enumerate() {
                    if let Some(place) = moved(at).filter(|&place| place < added.len()) {
                        added[place] = Some(when);
                    }
                }
                added.into_iter().zip(&page.songs).map(|(when, song)| when.unwrap_or_else(|| liked(song))).collect()
            }
            _ => self.added_dates(page),
        }
    }

    /// When each song of a playlist was added to it: the app's own note where it has one,
    /// otherwise the day the song joined the library, the nearest thing the server knows.
    fn playlist_dates(&self, id: &str, songs: &[Song]) -> Vec<i64> {
        use crate::added::{day_start, parse_time};
        let noted = self.added.borrow().dates(id, songs);
        songs
            .iter()
            .zip(noted)
            .map(|(song, at)| if at > 0 { at } else { day_start(parse_time(&song.created)) })
            .collect()
    }

    /// Notes which songs a playlist has, as just read from the server, so this PC can show
    /// when it first saw the ones that turn up later. (For its own display: what is only
    /// noticed is never dated for the other devices.)
    fn observe_playlist(&self, page: &PageData) {
        if let Some(playlist) = &page.playlist {
            self.notice_added(&playlist.id, &page.songs);
        }
    }

    /// The order a list opens in (an index into `TRACK_SORTS`, and whether it's reversed):
    /// the one it was last left in. A playlist nobody has sorted yet opens with the songs
    /// added most recently at the top.
    fn list_sort(&self, key: &str) -> (usize, bool) {
        let prefs = self.list_prefs(key);
        if !prefs.sort_chosen && prefs.sort == 0 && (key.starts_with("playlist:") || key == "liked") {
            return (SORT_ADDED, true);
        }
        let sort = prefs.sort.min(TRACK_SORTS.len() - 1);
        (sort, sort != 0 && prefs.descending)
    }

    /// The order the page for the list `key` shows these songs in, as positions in `songs`.
    pub fn order_for(&self, key: &str, songs: &[Song]) -> Vec<usize> {
        if let Some(id) = key.strip_prefix("playlist:") {
            return self.playlist_order(id, songs);
        }
        let (sort, descending) = self.list_sort(key);
        let added: Vec<i64> = if key == "liked" {
            songs.iter().map(|song| song.starred.as_deref().map(crate::added::parse_time).unwrap_or(0)).collect()
        } else if key == "songs" || key.starts_with("artist-songs:") {
            songs.iter().map(|song| crate::added::day_start(crate::added::parse_time(&song.created))).collect()
        } else {
            Vec::new()
        };
        let mut view = TrackView { key: key.into(), sort, descending, ..Default::default() };
        view.arrange(songs, &added);
        view.map
    }

    /// The order a playlist's page shows these songs in, as positions in `songs`. Playing
    /// the playlist from elsewhere (the sidebar, a menu) follows the same order.
    pub fn playlist_order(&self, id: &str, songs: &[Song]) -> Vec<usize> {
        self.notice_added(id, songs);
        let key = format!("playlist:{id}");
        let (sort, descending) = self.list_sort(&key);
        let mut view = TrackView { key, sort, descending, ..Default::default() };
        view.arrange(songs, &self.playlist_dates(id, songs));
        view.map
    }

    // ---- what's remembered about each list -----------------------------------------------------

    pub fn list_prefs(&self, key: &str) -> crate::config::ListPrefs {
        self.settings.borrow().lists.get(key).copied().unwrap_or_default()
    }

    /// The person chose whether the list `key` plays shuffled. (Kept as the change, and
    /// given its time when it is shared: see `sync::Controller::choose`.)
    pub fn choose_shuffle(&self, key: &str, on: bool) {
        self.choose_shuffle_saving(key, on, crate::config::Durable::Flushed);
    }

    /// `choose_shuffle`, for a choice that came from afar too: `InPassing` doesn't wait for
    /// the disk.
    pub fn choose_shuffle_saving(&self, key: &str, on: bool, durable: crate::config::Durable) {
        if !key.is_empty() {
            self.choose_saving(nexus_core::step::Change::Shuffle { key: key.to_string(), on }, durable);
        }
    }

    /// Shows the list on screen in this order, and remembers it for the next visit. The
    /// choice is saved first, and the list is drawn from it only once it has been: a sort
    /// that couldn't be saved leaves the list as it was, not in an order the settings
    /// don't have.
    fn sort_tracks(&self, sort: usize, descending: bool) {
        let key = self.track_view.borrow().key.clone();
        let own = self.is_own_list(&self.page.borrow());
        if own && !key.is_empty() && !self.choose(nexus_core::step::Change::Sort { key, sort, descending }) {
            return;
        }
        {
            let mut state = self.track_view.borrow_mut();
            state.sort = sort;
            state.descending = descending;
        }
        self.rebuild_tracks();
    }

    /// The choices for the list that is open have changed without the person choosing here
    /// (another device's sort has arrived): the list is drawn again in the order it now has.
    pub fn resort_page(&self) {
        let key = self.track_view.borrow().key.clone();
        if key.is_empty() || !self.is_own_list(&self.page.borrow()) {
            return;
        }
        let (sort, descending) = self.list_sort(&key);
        let same = {
            let state = self.track_view.borrow();
            (state.sort, state.descending) == (sort, descending)
        };
        if !same {
            {
                let mut state = self.track_view.borrow_mut();
                state.sort = sort;
                state.descending = descending;
            }
            self.redraw_keeping_view();
        }
    }

    /// The page's songs in the order they're shown.
    pub fn visible_songs(&self) -> Vec<Song> {
        let page = self.page.borrow();
        let state = self.track_view.borrow();
        state.map.iter().filter_map(|&i| page.songs.get(i).cloned()).collect()
    }

    /// The position in the page's own list of the song shown on `row`.
    pub fn song_index(&self, row: usize) -> Option<usize> {
        self.track_view.borrow().map.get(row).copied()
    }

    fn set_track_filter(&self, text: &str) {
        if self.track_view.borrow().filter == text {
            return;
        }
        self.track_view.borrow_mut().filter = text.to_string();
        self.rebuild_tracks();
        self.ui.global::<ui::View>().set_scroll_y(0.0);
    }

    /// Picking the order already in use flips its direction.
    pub fn set_track_sort(&self, sort: usize) {
        let sort = sort.min(TRACK_SORTS.len() - 1);
        let descending = {
            let state = self.track_view.borrow();
            match (sort, state.sort == sort) {
                (0, _) => false,
                (_, true) => !state.descending,
                (_, false) => TrackView::starts_descending(sort),
            }
        };
        self.sort_tracks(sort, descending);
    }

    /// A column heading was clicked: sort by it, then the other way, then back to the
    /// list's own order.
    fn cycle_track_sort(&self, column: usize) {
        if column == 0 || column >= TRACK_SORTS.len() {
            return;
        }
        let (sort, descending) = {
            let state = self.track_view.borrow();
            let first = TrackView::starts_descending(column);
            if state.sort != column {
                (column, first)
            } else if state.descending == first {
                (column, !first)
            } else {
                (0, false)
            }
        };
        self.sort_tracks(sort, descending);
    }

    /// Moves a playlist's song from one row to another and saves the new order.
    /// A row's drag has begun on `row`: which song that is, and which copy of it, is noted (D3).
    pub(crate) fn track_drag_started(&self, row: usize) {
        let ids: Vec<String> = self.tracks_model.iter().map(|track| track.id.to_string()).collect();
        *self.drag_from.borrow_mut() = nexus_core::own_lists::chosen_at(&ids, [row]).into_iter().next();
    }

    /// Where the song a drag began on is now among the rows (D3): `row` if no drag was noted,
    /// None if it has gone.
    fn drag_row_now(&self, row: usize) -> Option<usize> {
        let Some(picked) = self.drag_from.borrow_mut().take() else { return Some(row) };
        let ids: Vec<String> = self.tracks_model.iter().map(|track| track.id.to_string()).collect();
        nexus_core::own_lists::places_of(&ids, std::slice::from_ref(&picked)).first().copied()
    }

    /// A row dragged to a new place in its playlist: moved only if the song picked up is still
    /// on the row the drag began on; if an update moved the rows under the drag, nothing is
    /// moved and the person is told (D3).
    fn track_dragged_to(self: &Rc<Self>, from: usize, to: usize) {
        if self.drag_row_now(from) != Some(from) {
            return self.toast("The list changed while you were dragging. Nothing was moved.");
        }
        self.move_playlist_track(from, to);
    }

    fn move_playlist_track(self: &Rc<Self>, from: usize, to: usize) {
        if !self.track_view.borrow().is_default() || self.refuse_playlist_edit_offline() {
            return;
        }
        let (id, before) = {
            let mut page = self.page.borrow_mut();
            let Some(id) = page.playlist.as_ref().map(|p| p.id.clone()) else { return };
            if from == to || from >= page.songs.len() || to >= page.songs.len() {
                return;
            }
            let before = page.songs.clone();
            let song = page.songs.remove(from);
            page.songs.insert(to, song);
            (id, before)
        };
        let ids: Vec<String> = before.iter().map(|song| song.id.clone()).collect();
        let edit = crate::playlists::moving(&ids, from, to);
        *self.undo.borrow_mut() = Some((Instant::now(), Undo::Moved { playlist: id.clone(), before, from, to }));
        // If the queue is playing from this playlist, it follows the new order.
        let songs = self.page.borrow().songs.clone();
        self.source_list_now(&format!("playlist:{id}"), &songs);
        self.rebuild_tracks();
        if let Some(route) = self.current_route() {
            // Kept as it now is, in memory and on disk (B2).
            let data = self.page.borrow().clone();
            self.keep_list(&route.cache_key(), &data);
        }
        self.toast_with_undo("Moved");
        self.edit_playlist(id, ids, edit);
    }

    /// Builds the interface rows for the page's songs, in the order the view has arranged.
    fn track_rows(&self, data: &PageData) -> Vec<ui::Track> {
        let state = self.track_view.borrow();
        // Disc headings only make sense while the album is in its own order.
        let multi_disc = data.disc_sections && state.sort == 0 && data.songs.iter().any(|s| s.disc_number > 1);
        let mut last_disc = 0;
        let mut sections = 0;
        let removing = self.pending_remove_places(data);
        state
            .map
            .iter()
            .filter_map(|&i| data.songs.get(i).map(|song| (i, song)))
            .map(|(i, song)| {
                let mut row = self.track_row_at(data, i);
                row.removing = removing.contains(&i);
                if multi_disc && song.disc_number != last_disc {
                    last_disc = song.disc_number;
                    row.section = format!("Disc {}", song.disc_number.max(1)).into();
                    sections += 1;
                }
                if let Some(section) = data.asked_sections.get(i).filter(|section| !section.is_empty()) {
                    row.section = section.as_str().into();
                    sections += 1;
                }
                row.sections_before = sections;
                row
            })
            .collect()
    }

    /// The row of the page's song at `i`. Its number is the song's on its album where the page
    /// shows those; else the row shows its own place in the list (so a song added or taken
    /// out changes no other row).
    fn track_row_at(&self, data: &PageData, i: usize) -> ui::Track {
        #[cfg(test)]
        ROWS_MADE.with(|made| made.set(made.get() + 1));
        let song = &data.songs[i];
        let mut row = self.track_row(song);
        if not_here(data, song) {
            let (artist, parts) = crate::artists::for_missing_song(song, crate::ids::NOT_IN_LIBRARY);
            row.artist = artist.into();
            row.artists = crate::artists::to_ui_parts(&parts);
            row.unavailable = true;
        }
        if let Some(line) = data.lyric_matches.get(&song.id) {
            row.lyric_match = true;
            row.lyric_line = line.as_str().into();
        }
        row.added = match data.song_notes.get(i) {
            Some(note) => note.as_str().into(),
            None => crate::added::date_label(self.page_added.borrow().get(i).copied().unwrap_or(0)).into(),
        };
        if data.album_numbers && let Some(track) = song.shown_track() {
            row.number = track.to_string().into();
        }
        if let Some(asked) = data.asked.get(i) {
            row.standing = std::mem::take(&mut row.added);
            row.may_play = asked.may_play;
            row.may_try_now = asked.may_try_again;
            row.may_take_off = asked.may_take_back;
            row.may_list = asked.may_list();
            row.held_from = asked.held.start as i32;
            row.held_count = asked.held.len() as i32;
        }
        row
    }

    pub fn track_row(&self, song: &Song) -> ui::Track {
        // Said before the artist, so that no width cuts it off.
        let missing = crate::ids::not_in_library(song);
        let (artist, parts) = if missing {
            crate::artists::for_missing_song(song, crate::ids::NOT_IN_LIBRARY)
        } else {
            crate::artists::for_song(song)
        };
        ui::Track {
            lyric_match: false,
            lyric_line: SharedString::default(),
            id: song.id.as_str().into(),
            title: song.title.as_str().into(),
            artist: artist.into(),
            artists: crate::artists::to_ui_parts(&parts),
            artist_id: song.artist_link().into(),
            album: song.album.as_str().into(),
            album_id: song.album_id.as_str().into(),
            cover: song.cover_art.as_str().into(),
            // (The server may not say how long it is.)
            duration: if song.duration == 0 { SharedString::default() } else { clock(song.duration).into() },
            added: SharedString::default(),
            number: SharedString::default(),
            starred: self.is_starred(song),
            star_pending: self.like_pending(&song.id),
            no_heart: !crate::ids::may_like_or_add(song),
            section: SharedString::default(),
            sections_before: 0,
            playing: false,
            progress: self.downloads.borrow().progress_of(&song.id),
            selected: false,
            unavailable: missing || self.is_offline() && !self.plays_offline(song),
            removing: false,
            downloaded: self.downloads.borrow().has(&song.id),
            standing: SharedString::default(),
            may_play: false,
            may_try_now: false,
            may_take_off: false,
            may_list: false,
            held_from: 0,
            held_count: 0,
        }
    }

    /// The song's heart, from the one source (B1, `heart_known`), else its own word.
    pub fn is_starred(&self, song: &Song) -> bool {
        self.heart_known(&song.id).unwrap_or(song.starred.is_some())
    }

    // ---- library grid --------------------------------------------------------------------------

    fn set_columns(&self, columns: usize) {
        let columns = columns.max(1);
        if self.grid_columns.replace(columns) != columns {
            let rows = grid_rows(&self.page.borrow().grid, columns);
            self.grid_model.set_vec(rows);
        }
    }

    /// Fetches the next page of a long album list when the grid is scrolled near its end.
    fn load_more(self: &Rc<Self>) {
        let (list, offset) = {
            let page = self.page.borrow();
            match &page.more {
                Some(list) => (list.clone(), page.grid.len() as u32),
                None => return,
            }
        };
        if self.grid_loading.replace(true) {
            return;
        }
        let generation = self.nav.borrow().generation;
        self.request(
            move |client| client.album_list(&list, pages::GRID_PAGE, offset),
            move |ctl, result| {
                ctl.grid_loading.set(false);
                if ctl.nav.borrow().generation != generation {
                    return;
                }
                let Ok(albums) = result else { return };
                let mut page = ctl.page.borrow_mut();
                if (albums.len() as u32) < pages::GRID_PAGE {
                    page.more = None;
                }
                page.grid.extend(albums.iter().map(CardData::album));
                let rows = grid_rows(&page.grid, ctl.grid_columns.get());
                drop(page);
                // Rewrite only the rows that changed so the list keeps its place.
                let existing = ctl.grid_model.row_count();
                for (index, row) in rows.into_iter().enumerate().skip(existing.saturating_sub(1)) {
                    if index < existing {
                        ctl.grid_model.set_row_data(index, row);
                    } else {
                        ctl.grid_model.push(row);
                    }
                }
                // Keep the cached copy in step, so coming back shows everything loaded so far.
                if let Some(route) = ctl.current_route() {
                    let data = ctl.page.borrow().clone();
                    ctl.remember(&route.cache_key(), Instant::now(), data);
                }
            },
        );
    }

    // ---- sidebar -------------------------------------------------------------------------------

    /// The list of playlists has been read from the server, by [`Self::reload_playlists`].
    pub fn playlists_arrived(self: &Rc<Self>, playlists: Vec<Playlist>) {
        self.own_lists.sidebar_listed.set(true);
        for id in self.covers.playlists_listed(self, &playlists) {
            self.playlist_picture(&format!("playlist:{id}"), false);
        }
        self.counts_listed(&playlists);
        *self.playlists.borrow_mut() = playlists;
        self.preload_playlists();
        // (By the server's own counts, before those of the playlists as read take their place.)
        self.reload_changed_playlist();
        self.follow_playing_playlist();
        self.counts_as_read();
        self.show_playlists();
        // (In the side bar's order, which `show_playlists` puts them in, as it goes on in.)
        self.start_keep_listed_playlists();
    }

    /// A playlist renamed here, taken by the server: the side bar shows the new name at once
    /// (its next reading brings the rest).
    pub(crate) fn playlist_renamed_here(&self, id: &str, name: &str) {
        self.name_known_now(id);
        let changed = {
            let mut playlists = self.playlists.borrow_mut();
            match playlists.iter_mut().find(|p| p.id == id) {
                Some(p) if p.name != name => {
                    p.name = name.to_string();
                    true
                }
                _ => false,
            }
        };
        if changed {
            self.show_playlists();
        }
    }

    /// If the playlist the queue is playing from has gained or lost songs (added from another
    /// page, or on another device), fetches it so the queue can follow.
    fn follow_playing_playlist(self: &Rc<Self>) {
        let (key, known, knows) = {
            let pb = self.playback.borrow();
            (pb.source.clone(), pb.source_list.len(), pb.knows_its_list())
        };
        let Some(id) = key.strip_prefix("playlist:").map(str::to_string) else { return };
        // The page on screen looks after itself (see `reload_changed_playlist`).
        if !knows || self.current_route() == Some(Route::Playlist(id.clone())) {
            return;
        }
        let listed = self.playlists.borrow().iter().find(|p| p.id == id).map(|p| p.song_count as usize);
        if listed.is_some_and(|count| count != known) {
            // Read as any own list is: taken only as the one decision says (C59).
            self.playing_list_changed(&key);
        }
    }

    /// If the playlist on screen no longer has as many songs as the server says (they were
    /// added or removed on another device), fetches it again. One with songs that Aurral hasn't got
    /// counts those too, so it is fetched at every look: nothing else says for sure that one has arrived.
    fn reload_changed_playlist(self: &Rc<Self>) {
        let Some(Route::Playlist(id)) = self.current_route() else { return };
        let stale = {
            let page = self.page.borrow();
            let shown = page.playlist.as_ref().is_some_and(|p| p.id == id) && !page.pending;
            let listed = self.playlists.borrow().iter().find(|p| p.id == id).map(|p| p.song_count as usize);
            shown && listed.is_some_and(|count| count != page.songs.len())
        };
        if stale {
            // Asked for again and taken in without a jump, never reloaded from the top (C59).
            self.playlist_count_changed(&format!("playlist:{id}"));
        }
    }

    /// Lists the playlists in the sidebar: pinned ones first, in the order they were pinned,
    /// then the rest by name.
    pub fn show_playlists(&self) {
        let pinned = self.settings.borrow().pinned_playlists.clone();
        let place = |id: &str| pinned.iter().position(|p| p == id);
        let mut playlists = self.playlists.borrow_mut();
        playlists.sort_by_key(|p| (place(&p.id).unwrap_or(usize::MAX), p.name.to_lowercase()));
        let rows: Vec<ui::PlaylistRef> = playlists
            .iter()
            .map(|p| ui::PlaylistRef {
                id: p.id.as_str().into(),
                name: p.name.as_str().into(),
                subtitle: count(p.song_count, "song").into(),
                cover: p.cover_art.as_str().into(),
                pinned: place(&p.id).is_some(),
            })
            .collect();
        self.sync_playlists_note();
        // A search looks through them too.
        crate::search::set_playlists(
            playlists
                .iter()
                .map(|p| CardData {
                    kind: Kind::Playlist,
                    id: p.id.clone(),
                    title: p.name.clone(),
                    subtitle: count(p.song_count, "song"),
                    cover: p.cover_art.clone(),
                })
                .collect(),
        );
        // Left alone when nothing differs, so a routine check doesn't disturb the sidebar.
        let app = self.ui.global::<ui::App>();
        if app.get_playlists().iter().ne(rows.iter().cloned()) {
            app.set_playlists(ModelRc::new(VecModel::from(rows)));
            drop(playlists);
            crate::listening::candidates_changed(self);
        }
    }

    // ---- settings ------------------------------------------------------------------------------

    /// Copies the saved settings into the Settings page.
    pub fn push_settings(&self) {
        let settings = self.settings.borrow();
        let page = self.ui.global::<ui::Settings>();
        page.set_device_name(config::device_name(&settings.device_name).as_str().into());
        let strings = |items: Vec<&str>| {
            ModelRc::new(VecModel::from(items.into_iter().map(SharedString::from).collect::<Vec<_>>()))
        };
        page.set_qualities(ModelRc::new(VecModel::from(
            QUALITIES
                .iter()
                .map(|(title, detail, _)| ui::QualityOption { title: (*title).into(), detail: (*detail).into() })
                .collect::<Vec<_>>(),
        )));
        page.set_quality_names(strings(QUALITIES.iter().map(|q| q.0).collect()));
        page.set_download_sizes(ModelRc::new(VecModel::from(
            QUALITIES.iter().map(|quality| SharedString::from(config::download_size_words(quality.2))).collect::<Vec<_>>(),
        )));
        let quality = QUALITIES.iter().position(|q| q.2 == settings.bitrate).unwrap_or(QUALITIES.len() - 1);
        page.set_quality(quality as i32);
        page.set_crossfade(settings.crossfade);
        page.set_gapless(settings.gapless);
        page.set_autoplay(settings.autoplay);
        page.set_normalize(settings.normalize);
        page.set_volume_levels(strings(VOLUME_LEVELS.iter().map(|l| l.0).collect()));
        page.set_volume_level(settings.volume_level as i32);
        page.set_level_modes(strings(config::LEVEL_MODES.to_vec()));
        page.set_level_mode(settings.level_mode.min(2) as i32);
        page.set_songs_folder(if settings.songs_dir.is_empty() { self.paths.songs.display().to_string() } else { settings.songs_dir.clone() }.into());
        page.set_songs_folder_custom(!settings.songs_dir.is_empty());
        page.set_untagged_levels(strings(config::UNTAGGED_LEVELS.iter().map(|level| level.0).collect()));
        page.set_untagged_level(config::UNTAGGED_LEVELS.iter().position(|level| (level.1 - settings.untagged_db).abs() < 0.1).unwrap_or(0) as i32);
        page.set_preamps(strings(config::PREAMPS.iter().map(|preamp| preamp.0).collect()));
        page.set_preamp(config::PREAMPS.iter().position(|preamp| (preamp.1 - settings.eq_preamp).abs() < 0.1).unwrap_or(1) as i32);
        page.set_mono(settings.mono);
        page.set_scrobble(settings.scrobble);
        self.show_keeps_jams(&settings);
        page.set_equalizer(settings.equalizer);
        page.set_eq_gains(ModelRc::new(VecModel::from(settings.eq_gains.to_vec())));
        page.set_eq_labels(ModelRc::new(VecModel::from(
            EQ_BANDS
                .iter()
                .map(|hz| {
                    SharedString::from(if *hz >= 1000.0 {
                        format!("{} kHz", hz / 1000.0)
                    } else {
                        format!("{hz} Hz")
                    })
                })
                .collect::<Vec<_>>(),
        )));
        page.set_eq_preset(settings.eq_preset().into());
        page.set_output_device(
            if settings.output_device.is_empty() { "System default" } else { settings.output_device_name.as_str() }
                .into(),
        );
        page.set_exclusive(settings.exclusive);
        page.set_standard_title_bar(settings.standard_title_bar);
        page.set_themes(ModelRc::new(VecModel::from(
            config::THEMES
                .iter()
                .map(|t| ui::ThemeOption {
                    name: t.name.into(),
                    accent: slint::Color::from_argb_encoded(0xff00_0000 | t.accent_bright),
                    surface: slint::Color::from_argb_encoded(0xff00_0000 | t.panel),
                })
                .collect::<Vec<_>>(),
        )));
        page.set_theme(config::THEMES.iter().position(|t| t.name == settings.theme).unwrap_or(0) as i32);
        page.set_ui_scales(strings(config::UI_SCALES.iter().map(|s| s.0).collect()));
        page.set_cache_limits(strings(config::CACHE_LIMITS.iter().map(|limit| limit.0).collect()));
        page.set_cache_aheads(strings(config::CACHE_AHEAD_NAMES.to_vec()));
        page.set_cache_limits(strings(config::CACHE_LIMITS.iter().map(|limit| limit.0).collect()));
        page.set_cache_aheads(strings(config::CACHE_AHEAD.iter().map(|songs| if *songs == 0 { "Off" } else { ["", "1", "", "3", "", "5", "", "", "", "", "10"][*songs as usize] }).collect()));
        page.set_ui_scale(
            config::UI_SCALES.iter().position(|s| (s.1 - settings.ui_scale).abs() < 0.01).unwrap_or(1) as i32,
        );
        page.set_download_quality(
            QUALITIES.iter().position(|q| q.2 == settings.download_quality).unwrap_or(QUALITIES.len() - 1) as i32,
        );
        page.set_close_to_tray(settings.close_to_tray);
        page.set_check_updates(settings.check_updates);
        page.set_update_channel(settings.beta_channel() as i32);
        let mut channel = String::from("Beta builds arrive more often and may have faults.");
        if !settings.beta_channel() && crate::update::built_as_beta() {
            channel.push_str(" You stay on this build until a newer stable one is released.");
        }
        page.set_update_channel_detail(channel.into());
        page.set_sync_note(self.sync_note.borrow().as_str().into());
        page.set_cache_limit(config::CACHE_LIMITS.iter().position(|limit| limit.1 == settings.cache_limit_mb).unwrap_or(0) as i32);
        page.set_cache_ahead(config::CACHE_AHEAD.iter().position(|songs| *songs == settings.cache_ahead).unwrap_or(0) as i32);
        drop(settings);
    }

    /// Changes a setting, shows it, applies it to the audio and, when `save` is set, writes
    /// it to disk. Dragging a slider passes `save: false` until the drag ends.
    /// A slider's: saved, when its drag ends, in passing (a continuous control is no press).
    fn change_setting_slid(&self, save: bool, change: impl FnOnce(&mut Settings)) {
        self.change_setting(false, change);
        if save {
            self.save_settings_in_passing();
        }
    }

    /// Settings, Account, Device name: kept by Enter, and by the box losing the keyboard
    /// (`left`, the page's). What is typed and not yet kept is held here, for a close.
    pub(crate) fn wire_device_name(self: &Rc<Self>) {
        let settings = self.ui.global::<ui::Settings>();
        settings.on_set_device_name(|name| {
            with(|ctl| ctl.set_device_name(&name));
        });
        settings.on_device_name_typed(|name| {
            with(|ctl| *ctl.device_name_typed.borrow_mut() = Some(name.into()));
        });
        settings.on_device_name_gone(|| {
            with(|ctl| ctl.keep_typed_device_name());
        });
    }

    fn set_device_name(&self, name: &str) {
        self.device_name_typed.take();
        self.change_setting(true, |settings| settings.device_name = name.trim().to_string());
    }

    /// A name still in the box as the window closes, or the box goes with its page, is kept
    /// as Enter keeps it; nothing, if nothing was typed or it is the name shown.
    pub(crate) fn keep_typed_device_name(&self) {
        let Some(name) = self.device_name_typed.take() else { return };
        if name != self.ui.global::<ui::Settings>().get_device_name().as_str() {
            self.set_device_name(&name);
        }
    }

    fn change_setting(&self, save: bool, change: impl FnOnce(&mut Settings)) {
        change(&mut self.settings.borrow_mut());
        self.push_settings();
        self.apply_audio_settings();
        if save {
            self.save_settings();
        }
    }

    /// Plays through the device at `index` in the last device menu; `None` is the system default.
    pub fn choose_device(&self, index: Option<usize>) {
        let chosen = index.and_then(|i| self.devices.borrow().get(i).cloned()).unwrap_or_default();
        self.change_setting(true, |s| {
            s.output_device = chosen.0;
            s.output_device_name = chosen.1;
        });
    }

    fn refresh_cache_size(&self) {
        let (dir, pages) = (self.covers.dir().to_path_buf(), self.paths.pages.clone());
        let songs = self.song_cache.clone();
        self.api_pool.spawn(move || {
            let kept = storage_size(songs.size());
            post(move |ctl| ctl.ui.global::<ui::Settings>().set_kept_songs(kept.into()));
            let page_bytes: u64 = std::fs::read_dir(&pages)
                .into_iter()
                .flatten()
                .flatten()
                .map(|server| config::dir_size(&server.path()))
                .sum();
            let megabytes = (config::dir_size(&dir) + page_bytes) as f64 / (1024.0 * 1024.0);
            let text = if megabytes < 1.0 { "Under 1 MB".to_string() } else { format!("{megabytes:.0} MB") };
            post(move |ctl| ctl.ui.global::<ui::Settings>().set_cache_size(text.into()));
        });
        // How quick the server is to reach, which is what most waiting comes down to.
        self.ui.global::<ui::Settings>().set_connection("".into());
        self.request(
            |client| client.measure(),
            |ctl, result| {
                if let Ok((cold, warm)) = result {
                    let text = format!(
                        "Connecting takes {cold} ms; after that each request takes about {warm} ms."
                    );
                    ctl.ui.global::<ui::Settings>().set_connection(text.into());
                }
            },
        );
    }

    // ---- callbacks from the interface ----------------------------------------------------------

    pub(crate) fn wire(self: &Rc<Self>) {
        let app = self.ui.global::<ui::App>();
        // (Signing in and out are the Nexus server's component's: it sets `sign-in` and
        // `sign-out`, and calls `signed_in_with` and `sign_out` here.)
        app.on_set_queue_open(|open| {
            with(|ctl| {
                ctl.ui.global::<ui::App>().set_queue_open(open);
                ctl.settings.borrow_mut().queue_panel = open;
                ctl.save_settings();
            });
        });
        app.on_window_minimize(|| {
            with(|ctl| {
                crate::listening::hide(ctl);
                ctl.ui.window().set_minimized(true);
            });
        });
        app.on_window_maximize(|| {
            with(|ctl| {
                let window = ctl.ui.window();
                window.set_maximized(!window.is_maximized());
            });
        });
        app.on_offline_menu(|x, y, keyboard| {
            with(|ctl| ctl.open_offline_menu(x, y, keyboard));
        });
        app.on_window_close(|| {
            // The same as closing it any other way: to the tray, or quit, as set.
            with(|ctl| ctl.ui.window().dispatch_event(slint::platform::WindowEvent::CloseRequested));
        });
        app.on_titlebar_layout(|height, nav_right, search_left, search_right, controls_left| {
            #[cfg(windows)]
            with(|ctl| {
                let scale = ctl.ui.window().scale_factor();
                crate::frame::set_layout(height, nav_right, search_left, search_right, controls_left, scale);
            });
            #[cfg(not(windows))]
            let _ = (height, nav_right, search_left, search_right, controls_left);
        });
        self.wire_device_name();
        app.on_navigate(|route| {
            with(|ctl| {
                // "Show all" on a search's list chooses that kind's chip.
                if let Some(filter) = route.strip_prefix("filter:").and_then(|filter| filter.parse::<usize>().ok()) {
                    return ctl.set_search_filter(filter);
                }
                if let Some(route) = Route::parse(&route) {
                    let hint = match (&route, ctl.current_route()) {
                        (Route::ArtistSongs(id), Some(Route::Artist(current))) if *id == current => {
                            let page = ctl.page.borrow();
                            Some(PageData {
                                label: "All songs".into(),
                                title: page.title.clone(),
                                cover: page.cover.clone(),
                                cover_round: true,
                                show_album: true,
                                show_cover: true,
                                show_number: true,
                                pending: true,
                                ..Default::default()
                            })
                        }
                        (Route::Artist(id), _) if ctl.page.borrow().subtitle_route == format!("artist:{id}") => {
                            let name = ctl.page.borrow().subtitle.clone();
                            pages::hint(Kind::Artist, &name, "", "")
                        }
                        _ => None,
                    };
                    ctl.navigate_with(route, hint);
                }
            });
        });
        app.on_go_back(|| {
            with(|ctl| ctl.step(-1));
        });
        app.on_go_forward(|| {
            with(|ctl| ctl.step(1));
        });
        app.on_refresh(|| {
            with(|ctl| {
                ctl.person_waits();
                crate::listening::refresh_pressed();
                ctl.refresh();
            });
        });
        app.on_undo(|| {
            with(|ctl| ctl.undo_shortcut());
        });
        self.ui.global::<ui::Toast>().on_acted(|| {
            // "OK" on a kept link notice reads it (F16 M2); otherwise the toast's "Undo".
            with(|ctl| if ctl.link_toast_kept() { ctl.link_toast_read() } else if !ctl.note_pressed() { ctl.undo_last() });
        });
        let search = self.ui.global::<ui::Search>();
        search.on_edited(|text| {
            with(|ctl| ctl.edit_lyrics(&text));
        });
        search.on_left_box(|| {
            with(|ctl| ctl.leave_lyric_preview());
        });
        search.on_dismissed(|| {
            with(|ctl| ctl.cancel_preview());
        });
        search.on_preview(|text| {
            with(|ctl| ctl.search_preview(&text));
        });
        search.on_menu(|index, x, y| {
            with(|ctl| {
                let Some(suggestion) = ctl.suggestions.borrow().get(index.max(0) as usize).cloned() else { return };
                match suggestion {
                    Suggestion::Card(card) => ctl.open_card_menu(&card.to_ui(), x, y),
                    Suggestion::Song(song) => ctl.open_song_menu(song, x, y),
                }
            });
        });
        search.on_activate(|index| {
            with(|ctl| ctl.open_suggestion(index.max(0) as usize));
        });
        app.on_search(|text| {
            with(|ctl| {
                ctl.close_preview();
                let query = text.trim().to_string();
                // Clearing the box while browsing elsewhere shouldn't yank you to Search.
                let on_search = matches!(ctl.current_route(), Some(Route::Search(_)));
                if !query.is_empty() {
                    // (A pasted link is not a search for words, and is written down nowhere.)
                    if crate::journal::recording() && !asking::is_link(&query) {
                        crate::journal::begin_search(&query, crate::requests::current().is_some());
                    }
                    if matches!(ctl.current_route(), Some(Route::Search(ref current)) if *current == query) {
                        // Navigation to the current route is a no-op; look in the copy if a newer one is here.
                        ctl.resubmit_lyrics(&query);
                        ctl.look_for_search_finds(true);
                        if let Some(data) = ctl.search_whole.borrow().as_ref() {
                            note_search_results(crate::journal::search_ticket(&query), data);
                        }
                    }
                }
                if query.is_empty() { ctl.cancel_preview(); }
                if !query.is_empty() || on_search {
                    ctl.navigate(Route::Search(query));
                }
            });
        });
        app.on_new_playlist(|| {
            with(|ctl| ctl.prompt_new_playlist(Vec::new()));
        });
        app.on_playlist_menu(|x, y| {
            with(|ctl| ctl.open_playlist_menu(x, y));
        });

        let view = self.ui.global::<ui::View>();
        view.on_play(|playing| {
            with(|ctl| ctl.play_page(playing));
        });
        view.on_toggle_shuffle(|| {
            with(|ctl| ctl.toggle_page_shuffle());
        });
        view.on_sort_column(|column| {
            with(|ctl| ctl.cycle_track_sort(column.max(0) as usize));
        });
        view.on_toggle_star(|| {
            with(|ctl| ctl.toggle_page_star());
        });
        view.on_header_menu(|x, y| {
            with(|ctl| ctl.open_header_menu(x, y));
        });
        view.on_track_activated(|index| {
            with(|ctl| ctl.play_page_track(index as usize));
        });
        view.on_notice_acted(|| {
            with(|ctl| {
                match ctl.current_route() {
                    // Downloads that failed.
                    Some(Route::Downloads) => ctl.retry_downloads(),
                    // A history the server holds: the question about it.
                    Some(Route::Stats(_)) => crate::listening::answer_held(),
                    _ => {}
                }
            });
        });
        view.on_move_selection(|delta, extend| {
            with(|ctl| ctl.move_selection(delta, extend));
        });
        view.on_activate_selection(|| {
            with(|ctl| {
                if let Some(row) = ctl.selection_cursor.get() {
                    if let Some(songs) = ctl.december_songs() {
                        ctl.december_activate(songs.slot, row as i32);
                    } else {
                        ctl.play_page_track(row);
                    }
                }
            });
        });
        view.on_remove_selection(|| {
            with(|ctl| ctl.remove_selection());
        });
        view.on_track_moved(|index, delta| {
            with(|ctl| ctl.track_dragged_to(index.max(0) as usize, (index + delta).max(0) as usize));
        });
        view.on_track_drag_started(|index| {
            with(|ctl| ctl.track_drag_started(index.max(0) as usize));
        });
        view.on_track_clicked(|index, ctrl, shift| {
            with(|ctl| ctl.track_clicked(index.max(0) as usize, ctrl, shift));
        });
        view.on_rows_dropped(|index, target| {
            with(|ctl| ctl.rows_dropped(index.max(0) as usize, &target));
        });
        view.on_select_all(|| {
            with(|ctl| {
                // (December's songs are its own list; its missing ones are never lit.)
                let count = ctl.december_songs().map_or_else(|| ctl.tracks_model.row_count(), |songs| songs.rows.row_count());
                ctl.set_selection((0..count).collect());
            });
        });
        view.on_clear_selection(|| {
            with(|ctl| ctl.clear_selection());
        });
        view.on_download(|| {
            with(|ctl| ctl.toggle_page_download());
        });
        view.on_set_filter(|text| {
            with(|ctl| ctl.set_track_filter(&text));
        });
        view.on_choose_track_sort(|x, y| {
            with(|ctl| ctl.open_track_sort_menu(x, y));
        });
        view.on_track_star(|index| {
            with(|ctl| {
                let song = ctl
                    .song_index(index as usize)
                    .and_then(|i| ctl.page.borrow().songs.get(i).cloned());
                if let Some(song) = song {
                    ctl.toggle_song_star(&song);
                }
            });
        });
        view.on_track_menu(|index, x, y| {
            with(|ctl| ctl.open_track_menu(index as usize, x, y));
        });
        view.on_card_activated(|card| {
            with(|ctl| ctl.open_card(&card));
        });
        view.on_card_hovered(|card| {
            with(|ctl| {
                if let Some(route) = card_route(&card) {
                    ctl.prefetch(route);
                }
            });
        });
        view.on_card_play(|card, playing| {
            with(|ctl| ctl.play_card(&card, playing));
        });
        view.on_card_menu(|card, x, y| {
            with(|ctl| ctl.open_card_menu(&card, x, y));
        });
        view.on_set_sort(|index| {
            with(|ctl| {
                if let Some(Route::Albums(_)) = ctl.current_route() {
                    // Changing the order replaces this page instead of stacking history.
                    {
                        let mut nav = ctl.nav.borrow_mut();
                        let at = nav.index;
                        nav.history[at].route = Route::Albums(index as usize);
                        nav.history[at].scroll = 0.0;
                    }
                    ctl.show(Route::Albums(index as usize), 0.0, false, None);
                }
            });
        });
        view.on_columns_changed(|columns| {
            with(|ctl| ctl.set_columns(columns as usize));
        });
        view.on_near_end(|| {
            with(|ctl| ctl.load_more());
        });

        let covers = self.ui.global::<ui::Covers>();
        covers.on_get(|id, edge, old_request, _rev| {
            with(|ctl| ctl.covers.get(ctl, &id, edge, old_request)).unwrap_or_default()
        });
        covers.on_tint(|id, _rev| with(|ctl| ctl.covers.tint(&id)).unwrap_or_default());

        let settings = self.ui.global::<ui::Settings>();
        settings.on_set_quality(|index| {
            with(|ctl| {
                let bitrate = QUALITIES.get(index as usize).map(|q| q.2).unwrap_or(0);
                if ctl.settings.borrow().bitrate != bitrate {
                    ctl.change_setting(true, |s| s.bitrate = bitrate);
                    // Switch the song that's playing over to the new quality straight away.
                    ctl.reload_current();
                }
            });
        });
        settings.on_set_crossfade(|seconds, save| {
            with(|ctl| ctl.change_setting_slid(save, |s| s.crossfade = seconds.round().clamp(0.0, 12.0)));
        });
        settings.on_set_gapless(|on| {
            with(|ctl| ctl.change_setting(true, |s| s.gapless = on));
        });
        settings.on_set_autoplay(|on| {
            with(|ctl| ctl.change_setting(true, |s| s.autoplay = on));
        });
        settings.on_set_normalize(|on| {
            with(|ctl| {
                ctl.change_setting(true, |s| s.normalize = on);
                ctl.reload_current();
            });
        });
        settings.on_set_volume_level(|level| {
            with(|ctl| {
                ctl.change_setting(true, |s| s.volume_level = level.clamp(0, 2) as u8);
                ctl.reload_current();
            });
        });
        settings.on_set_level_mode(|mode| {
            with(|ctl| {
                ctl.change_setting(true, |s| s.level_mode = mode.clamp(0, 2) as u8);
                ctl.reload_current();
            });
        });
        settings.on_set_untagged_level(|index| {
            with(|ctl| {
                let (_, db) = config::UNTAGGED_LEVELS[(index.max(0) as usize).min(config::UNTAGGED_LEVELS.len() - 1)];
                ctl.change_setting(true, |s| s.untagged_db = db);
                // How loud a song plays is fixed when it loads.
                ctl.reload_current();
            });
        });
        settings.on_set_preamp(|index| {
            with(|ctl| {
                let (_, db) = config::PREAMPS[(index.max(0) as usize).min(config::PREAMPS.len() - 1)];
                ctl.change_setting(true, |s| s.eq_preamp = db);
            });
        });
        settings.on_set_mono(|on| {
            with(|ctl| ctl.change_setting(true, |s| s.mono = on));
        });
        settings.on_set_scrobble(|on| {
            with(|ctl| ctl.change_setting(true, |s| s.scrobble = on));
        });
        settings.on_set_equalizer(|on| {
            with(|ctl| ctl.change_setting(true, |s| s.equalizer = on));
        });
        settings.on_set_eq_band(|band, gain, save| {
            with(|ctl| {
                ctl.change_setting_slid(save, |s| {
                    if let Some(slot) = s.eq_gains.get_mut(band as usize) {
                        // Half-decibel steps are finer than anyone can hear and keep values tidy.
                        *slot = ((gain * 2.0).round() / 2.0).clamp(-EQ_RANGE, EQ_RANGE);
                    }
                });
            });
        });
        settings.on_reset_eq(|| {
            with(|ctl| ctl.change_setting(true, |s| s.eq_gains = [0.0; 6]));
        });
        settings.on_choose_preset(|x, y| {
            with(|ctl| ctl.open_preset_menu(x, y));
        });
        settings.on_choose_device(|x, y| {
            with(|ctl| ctl.open_device_menu(x, y));
        });
        settings.on_set_exclusive(|on| {
            with(|ctl| ctl.change_setting(true, |s| s.exclusive = on));
        });
        settings.on_set_standard_title_bar(|on| {
            with(|ctl| {
                ctl.change_setting(true, |s| s.standard_title_bar = on);
                #[cfg(windows)]
                {
                    crate::frame::set_enabled(!on);
                    ctl.ui.global::<ui::App>().set_custom_frame(!on && crate::frame::watching());
                }
            });
        });
        settings.on_set_theme(|index| {
            with(|ctl| {
                let Some(theme) = config::THEMES.get(index as usize) else { return };
                if ctl.choose(nexus_core::step::Change::Theme(theme.name.to_string())) {
                    ctl.push_settings();
                    ctl.apply_theme();
                }
            });
        });
        settings.on_set_ui_scale(|index| {
            with(|ctl| {
                let Some((_, scale)) = config::UI_SCALES.get(index as usize) else { return };
                if (ctl.settings.borrow().ui_scale - scale).abs() > 0.01 {
                    ctl.change_setting(true, |s| s.ui_scale = *scale);
                    ctl.toast("The new size takes effect the next time Nexus Music starts");
                }
            });
        });
        settings.on_set_close_to_tray(|on| {
            with(|ctl| {
                ctl.change_setting(true, |s| s.close_to_tray = on);
                ctl.sync_tray();
            });
        });
        settings.on_check_requests_source(crate::requests::refresh);
        view.on_action_clicked(|| {
            with(|ctl| ctl.page_action());
        });
        view.on_take_off(|index| {
            with(|ctl| ctl.request_row(index, asking::RowPress::TakeOff));
        });
        view.on_try_now(|index| {
            with(|ctl| ctl.request_row(index, asking::RowPress::TryNow));
        });
        view.on_held_listen(|at| {
            with(|ctl| ctl.held_pressed(at, asking::HeldPress::Listen));
        });
        view.on_held_keep(|at| {
            with(|ctl| ctl.held_pressed(at, asking::HeldPress::Keep));
        });
        view.on_held_another(|at| {
            with(|ctl| ctl.held_pressed(at, asking::HeldPress::Another));
        });
        view.on_offer_sample(|index| {
            with(|ctl| ctl.press_clip_of(index as usize));
        });
        view.on_show_arrived(|| {
            with(|ctl| ctl.show_arrived());
        });
        view.on_play_asked(|index| {
            with(|ctl| ctl.request_row(index, asking::RowPress::Play));
        });
        view.on_open_december(|| { with(crate::listening::open_december); });
        view.on_december_activate(|slot, row| { with(|ctl| ctl.december_activate(slot, row)); });
        view.on_set_kind(|index| {
            with(|ctl| match ctl.current_route() {
                Some(Route::Stats(period)) => {
                    if period != index.max(0) as usize {
                        ctl.navigate(Route::Stats(index.max(0) as usize));
                    }
                }
                _ => ctl.set_search_filter(index.max(0) as usize),
            });
        });
        view.on_set_sub_kind(|index| {
            with(|ctl| {
                let chosen = ctl.page.borrow().filters.get(index.max(0) as usize).map(|(_, period)| *period);
                if let (Some(period), Some(Route::Stats(now))) = (chosen, ctl.current_route()) {
                    if period != now {
                        ctl.navigate(Route::Stats(period));
                    }
                }
            });
        });
        view.on_offer_activated(|index| {
            with(|ctl| {
                let Some(offer) = ctl.page.borrow().offers.get(index as usize).cloned() else { return };
                if !offer.song.is_empty() {
                    // A song suggested for a playlist: hear it.
                    return ctl.play_suggestion(&offer.song);
                }
                ctl.open_offer(&offer);
            });
        });
        view.on_offers_refresh(|| {
            with(|ctl| {
                ctl.person_waits();
                ctl.refresh();
            });
        });
        view.on_offer_request(|index| {
            with(|ctl| {
                let Some(offer) = ctl.page.borrow().offers.get(index as usize).cloned() else { return };
                if !offer.song.is_empty() {
                    return ctl.add_suggestion(index as usize);
                }
                ctl.press_offer(offer);
            });
        });
        view.on_offer_menu(|index, x, y| {
            with(|ctl| {
                let Some(offer) = ctl.page.borrow().offers.get(index as usize).cloned() else { return };
                ctl.open_offer_menu(offer, x, y);
            });
        });
        settings.on_import_spotify(|| {
            with(|ctl| ctl.start_import());
        });
        settings.on_set_check_updates(|on| {
            with(|ctl| {
                ctl.change_setting(true, |s| s.check_updates = on);
                if on {
                    ctl.check_for_updates(false);
                }
            });
        });
        settings.on_set_update_channel(|index| {
            with(|ctl| ctl.set_update_channel(index == 1));
        });
        settings.on_check_updates_now(|| {
            with(|ctl| ctl.check_for_updates(true));
        });
        settings.on_install_update(|| {
            with(|ctl| ctl.install_update());
        });
        settings.on_set_download_quality(|index| {
            with(|ctl| {
                let bitrate = QUALITIES.get(index as usize).map(|q| q.2).unwrap_or(0);
                ctl.change_setting(true, |s| s.download_quality = bitrate);
            });
        });
        settings.on_set_offline(|on| {
            with(|ctl| ctl.switch_offline(on));
        });
        settings.on_change_songs_folder(|| {
            with(|ctl| ctl.change_songs_folder());
        });
        settings.on_reset_songs_folder(|| {
            with(|ctl| ctl.set_songs_folder(None));
        });
        settings.on_change_downloads_folder(|| {
            with(|ctl| ctl.change_downloads_folder());
        });
        settings.on_reset_downloads_folder(|| {
            with(|ctl| {
                let folder = ctl.paths.downloads.clone();
                ctl.move_downloads(folder);
            });
        });
        settings.on_save_diagnostics(|| {
            with(|ctl| crate::diagnostics::save(ctl));
        });
        settings.on_remove_downloads(|| {
            with(|ctl| ctl.confirm_remove_all_downloads());
        });
        settings.on_set_cache_limit(|index| {
            with(|ctl| {
                let megabytes = config::CACHE_LIMITS.get(index as usize).map_or(0, |limit| limit.1);
                ctl.select_cache_limit(megabytes);
            });
        });
        settings.on_set_cache_ahead(|index| {
            with(|ctl| {
                let songs = config::CACHE_AHEAD.get(index as usize).copied().unwrap_or(0);
                ctl.change_setting(true, |s| s.cache_ahead = songs);
                ctl.keep_ahead();
            });
        });
        settings.on_clear_cache(|| {
            with(|ctl| ctl.confirm_clear_cache());
        });

        self.wire_playback();
        self.wire_link();
        if crate::link::one_host() {
            self.wire_jam();
        }
        self.wire_guest();
        self.wire_actions();
    }

    fn confirm_clear_cache(&self) {
        let page = self.ui.global::<ui::Settings>();
        let (art, songs) = (page.get_cache_size(), page.get_kept_songs());
        self.confirm_action(
            "Clear the cache?",
            &crate::confirmation::Message::ClearCache { art: &art, songs: &songs }.text(),
            "Clear cache",
            |ctl| ctl.clear_cache(),
        );
    }

    fn clear_cache(&self) {
        self.covers.clear_disk();
        self.fetch_ahead.want(Vec::new());
        self.song_cache.clear();
        self.cache.borrow_mut().clear();
        self.clear_kept_list_marks();
        let _ = std::fs::remove_dir_all(&self.paths.pages);
        let _ = std::fs::create_dir_all(&self.paths.pages);
        self.refresh_cache_size();
        self.toast("Cache cleared");
    }

    fn select_cache_limit(&self, megabytes: u32) {
        let previous = self.settings.borrow().cache_limit_mb;
        if megabytes == previous {
            return;
        }
        let limit = u64::from(megabytes) * 1024 * 1024;
        // The size shown by Settings comes from a background scan. Consult the
        // current directory before approving a change that could remove copies.
        let kept = if megabytes == 0 {
            self.song_cache.size()
        } else if megabytes < previous {
            self.song_cache.completed_size()
        } else {
            0
        };
        if crate::confirmation::cache_limit_needs_question(previous, megabytes, kept) {
            self.confirm_action(
                "Reduce space for kept songs?",
                &crate::confirmation::Message::CacheLimit { kept, limit }.text(),
                "Reduce space",
                move |ctl| ctl.apply_cache_limit(megabytes, true),
            );
        } else {
            self.apply_cache_limit(megabytes, false);
        }
    }

    fn apply_cache_limit(&self, megabytes: u32, remove_now: bool) {
        self.change_setting(true, |s| s.cache_limit_mb = megabytes);
        if megabytes == 0 {
            self.fetch_ahead.want(Vec::new());
            self.song_cache.clear();
        } else if remove_now {
            let cache = self.song_cache.clone();
            self.api_pool.spawn(move || cache.trim(u64::from(megabytes) * 1024 * 1024, &HashSet::new()));
        }
        self.refresh_cache_size();
    }

    fn open_card(self: &Rc<Self>, card: &ui::Card) {
        let Some(route) = self.own_album(card).or_else(|| card_route(card)) else {
            // An artist of "Your stats" that isn't in the library: said as for a song there.
            if card.kind == ui::CardKind::Artist && self.page.borrow().looked_up {
                self.toast(crate::ids::NOT_IN_LIBRARY);
                self.library_wanted();
            }
            return;
        };
        // The card already says enough to draw the page's header before the server answers.
        let subtitle = match self.page.borrow().label.as_str() {
            // On an artist's page the cards are captioned with years, not the artist.
            "Artist" => self.page.borrow().title.clone(),
            _ if card.kind == ui::CardKind::Album => card.subtitle.to_string(),
            _ if card.kind == ui::CardKind::Request => {
                self.page.borrow().beyond.as_ref().and_then(|found| found.album(&card.id)).map(|found| found.album.artist.as_str().into()).unwrap_or_default()
            }
            _ => String::new(),
        };
        let title = if card.kind == ui::CardKind::Artist {
            self.known_artist_name(&card.id, &card.title)
        } else {
            card.title.to_string()
        };
        let hint = pages::hint(Kind::from_ui(card.kind), &title, &subtitle, &card.cover);
        self.navigate_with(route, hint);
    }

    /// The name of artist `id` from a song currently on screen or in the queue, if one credits it,
    /// else `fallback` (the card's title). On a song with several performers, the row's label
    /// names all of them while clicking it opens the first (`Song::linked_artist`).
    fn known_artist_name(&self, id: &str, fallback: &str) -> String {
        let page = self.page.borrow();
        let playback = self.playback.borrow();
        let credit = page.songs.iter().chain(playback.current()).chain(playback.queue.iter())
            .flat_map(|song| song.artists.iter().chain(&song.album_artists))
            .find(|credit| credit.id == id && !credit.name.is_empty());
        match credit {
            Some(credit) => credit.name.clone(),
            None => fallback.to_string(),
        }
    }
}

fn card_route(card: &ui::Card) -> Option<Route> {
    if card.id.is_empty() {
        return None;
    }
    let id = card.id.to_string();
    Some(match card.kind {
        ui::CardKind::Album => Route::Album(id),
        ui::CardKind::Artist => Route::Artist(id),
        ui::CardKind::Playlist => Route::Playlist(id),
        ui::CardKind::Genre => Route::Genre(id),
        ui::CardKind::Mix => Route::Mix(id),
        ui::CardKind::Request => Route::OutsideAlbum(id),
        ui::CardKind::OutsideArtist => Route::OutsideArtist(id),
    })
}

/// Loads a page with its extras and writes it to the disk cache, in `dir` (`store_fetched`).
fn fetch_whole(client: &Client, route: &Route, dir: &std::path::Path, wipes: &std::sync::atomic::AtomicU64, began: u64) -> ApiResult<PageData> {
    let page = pages::load(client, route)?;
    let whole = pages::enrich(client, route, &page, &mut |_| {}, &crate::requests::always_wanted()).unwrap_or(page);
    let key = route.cache_key();
    store_fetched(&dir.join(file_name(&key)), &key, &whole, wipes, began);
    Ok(whole)
}

/// The pages that hold something of Requests, by what their cache keys begin with. A wipe
/// (`Controller::requests_changed`) takes every copy of them.
const OF_REQUESTS: [&str; 4] = ["artist:", "search:", "outside-", "requests"];

/// Whether a wipe that takes the page `key` has come since `wipes` stood at `began`.
fn wiped_since(wipes: &std::sync::atomic::AtomicU64, began: u64, key: &str) -> bool {
    wipes.load(std::sync::atomic::Ordering::SeqCst) != began && OF_REQUESTS.iter().any(|of| key.starts_with(of))
}

/// Writes a page a worker has fetched. `began` is what `wipes` stood at when the fetch began: if a
/// wipe has come since, a page it takes is not left behind it.
fn store_fetched(file: &std::path::Path, key: &str, page: &PageData, wipes: &std::sync::atomic::AtomicU64, began: u64) {
    store_page(file, page);
    // Looked at after the writing: before it, a wipe that comes in between would be missed. (The
    // copy of a fetch begun since the wipe may go with it. It is fetched again when next opened.)
    if wiped_since(wipes, began, key) {
        let _ = std::fs::remove_file(file);
    }
}

pub(crate) fn store_page(file: &std::path::Path, page: &PageData) {
    store_page_within(file, page, Some(DISK_PAGE_LIMIT));
}

/// Writes a page's copy to disk, if it is no longer than `limit` (the person's own lists have
/// none: C59 A2-7). Returns whether the disk now holds what it should for it (its copy; or
/// none, for a page never kept or one too long).
pub(crate) fn store_page_within(file: &std::path::Path, page: &PageData, limit: Option<usize>) -> bool {
    // A page made from what's already on this PC is quicker made again than read back.
    // Nor is one that only says that there is no copy of the library yet.
    if page.local || page.waits.is_some_and(Waits::without_a_copy) {
        return false;
    }
    // The page of a playlist the app keeps for itself holds, as its comment, what the app
    // keeps there: for one of them that is a secret. It is never written to disk.
    if page.playlist.as_ref().is_some_and(|playlist| !nexus_core::playlists::page_may_be_kept(&playlist.comment)) {
        return true;
    }
    let Ok(json) = serde_json::to_vec(page) else { return false };
    // Too large to keep: the copy there goes too, rather than stay behind as a list older than
    // the one now known (the page is then read from the server when opened, C59).
    if limit.is_some_and(|limit| json.len() > limit) {
        return std::fs::remove_file(file).is_ok() || !file.exists();
    }
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // Replaced whole or not at all: written beside it and renamed over it, so a write cut
    // short leaves the copy before it (C59).
    config::write_whole(file, &json, config::Durable::InPassing, &config::REPLACING).is_ok()
}

/// A file-system-safe rendering of a cache key. Keys that differ only in characters this
/// replaces are told apart by the hash `file_name` appends.
fn file_stem(key: &str) -> String {
    key.chars()
        .take(80)
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
        .collect()
}

/// Reads a stored page, and how long ago it was stored.
pub(crate) fn read_page(path: &std::path::Path) -> Option<(Duration, PageData)> {
    let data: PageData = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    // A page that was written before it was known not to be (by an earlier version, or
    // while its playlist had another name) holds what the app keeps in that playlist's
    // comment. It is not read: it goes.
    if data.playlist.as_ref().is_some_and(|playlist| !nexus_core::playlists::page_may_be_kept(&playlist.comment)) {
        let _ = std::fs::remove_file(path);
        return None;
    }
    let age = std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|at| at.elapsed().ok()).unwrap_or(Duration::MAX);
    Some((age, data))
}

fn file_name(key: &str) -> String {
    // What tells two pages apart is the hash of the whole key: the ids of one artist's albums can
    // share all that is readable of them.
    format!("{}.{}.json", file_stem(key), crate::ids::file_key(key))
}

/// Only append or change a row in its existing slot. Replacing a model
/// would tear down controls while the user is pressing them.
fn update_slots<T: Clone + PartialEq + 'static>(model: &ModelRc<T>, rows: &[T]) -> bool {
    let Some(current) = model.as_any().downcast_ref::<VecModel<T>>() else { return false };
    for (at, row) in rows.iter().enumerate() {
        if at >= current.row_count() {
            current.push(row.clone());
        } else if current.row_data(at).as_ref() != Some(row) {
            current.set_row_data(at, row.clone());
        }
    }
    true
}

/// Puts these in a list on screen, in place where it can: a button under the mouse stays.
fn show_rows<T: Clone + PartialEq + 'static>(model: &ModelRc<T>, rows: &[T], set: impl FnOnce(ModelRc<T>)) {
    if model.row_count() != rows.len() || !update_slots(model, rows) {
        set(ModelRc::new(VecModel::from(rows.to_vec())));
    }
}

fn cards_model(cards: &[CardData]) -> ModelRc<ui::Card> {
    ModelRc::new(VecModel::from(cards.iter().map(CardData::to_ui).collect::<Vec<_>>()))
}

fn grid_rows(cards: &[CardData], columns: usize) -> Vec<ui::CardRow> {
    cards.chunks(columns.max(1)).map(|chunk| ui::CardRow { cards: cards_model(chunk) }).collect()
}

/// Short mini-player wording for playback notices that fit on `mini-line` (WIN-MINI-WORDS).
pub(crate) fn mini_playback_status(toast_text: &str) -> &'static str {
    match toast_text {
        "That isn't downloaded, so it can't play while you're offline" => "Not downloaded (offline)",
        "Lost the connection to the server. The music will carry on when it's back." => "Waiting for server\u{2026}",
        _ => "",
    }
}

/// Formats seconds as m:ss, or h:mm:ss past an hour.
pub fn clock(seconds: u32) -> String {
    let (h, m, s) = (seconds / 3600, seconds % 3600 / 60, seconds % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// "1 song", "12 songs".
pub fn count(n: u32, noun: &str) -> String {
    if n == 1 { format!("1 {noun}") } else { format!("{n} {noun}s") }
}

/// A rough running time for a header: "32 min", "2 hr 5 min".
pub fn length(seconds: u32) -> String {
    let minutes = (seconds + 30) / 60;
    if minutes >= 60 {
        format!("{} hr {} min", minutes / 60, minutes % 60)
    } else {
        format!("{} min", minutes.max(1))
    }
}

pub(crate) fn storage_size(bytes: u64) -> String {
    let megabytes = bytes as f64 / (1024.0 * 1024.0);
    if megabytes >= 1024.0 { format!("{:.1} GB", megabytes / 1024.0) } else { format!("{megabytes:.0} MB") }
}

impl Controller {
    /// Applies an equaliser preset chosen from the menu.
    pub fn choose_preset(&self, index: usize) {
        if let Some((_, gains)) = EQ_PRESETS.get(index) {
            self.change_setting(true, |s| {
                s.eq_gains = *gains;
                s.equalizer = true;
            });
        }
    }

    /// Applies one of your own saved equaliser curves.
    pub fn choose_saved_preset(&self, index: usize) {
        let saved = self.settings.borrow().eq_saved.get(index).map(|(_, gains)| *gains);
        if let Some(gains) = saved {
            self.change_setting(true, |s| {
                s.eq_gains = gains;
                s.equalizer = true;
            });
        }
    }

    /// Keeps the equaliser as it's set now under a name; the same name again replaces it.
    pub fn save_preset(&self, name: &str) {
        let name = name.trim().to_string();
        if name.is_empty() || EQ_PRESETS.iter().any(|(built_in, _)| *built_in == name) {
            return self.toast("That name is taken by one of the presets that come with the app.");
        }
        if self.settings.borrow().eq_saved.iter().any(|(other, _)| *other == name) {
            self.confirm_action(
                "Replace this preset?",
                &crate::confirmation::Message::ReplacePreset(&name).text(),
                "Replace preset",
                {
                    let name = name.clone();
                    move |ctl| ctl.keep_preset(&name)
                },
            );
        } else {
            self.keep_preset(&name);
        }
    }

    fn keep_preset(&self, name: &str) {
        self.change_setting(true, |s| {
            let gains = s.eq_gains;
            s.eq_saved.retain(|(other, _)| other != name);
            s.eq_saved.push((name.to_string(), gains));
        });
        self.toast(format!("Saved “{name}”"));
    }

    pub fn confirm_delete_preset(&self, index: usize) {
        let Some((name, _)) = self.settings.borrow().eq_saved.get(index).cloned() else { return };
        self.confirm_action(
            "Delete this preset?",
            &crate::confirmation::Message::DeletePreset(&name).text(),
            "Delete preset",
            move |ctl| ctl.delete_saved_preset(&name),
        );
    }

    fn delete_saved_preset(&self, name: &str) {
        self.change_setting(true, |s| s.eq_saved.retain(|(saved, _)| saved != name));
    }
}

/// The chips above the page (the search page's kinds, the stats page's periods): one model the
/// two pages share, set afresh only when it is not already these names. The search page set
/// its own only when there were none, so arriving from Your stats it kept the stats page's
/// four (F16, seen on 0e8fafa).
fn show_chips(view: &ui::View<'_>, names: &[&str]) {
    if chips_differ(&view.get_kinds(), names) {
        view.set_kinds(ModelRc::new(VecModel::from(names.iter().map(|name| SharedString::from(*name)).collect::<Vec<_>>())));
    }
}

fn chips_differ(shown: &ModelRc<SharedString>, names: &[&str]) -> bool {
    shown.row_count() != names.len() || shown.iter().zip(names).any(|(shown, name)| shown.as_str() != *name)
}

#[cfg(test)]
mod tests {
    /// F16 (ii): from Your stats to a search, the stats page's chips are replaced by the
    /// search's, and either page's own chips are left as they are.
    #[test]
    fn the_chips_are_replaced_when_they_are_another_page_s() {
        use slint::{ModelRc, SharedString, VecModel};
        let model = |names: &[&str]| ModelRc::new(VecModel::from(names.iter().map(|n| SharedString::from(*n)).collect::<Vec<_>>()));
        let stats = model(&crate::pages::STATS_PERIODS);
        let search = model(&crate::pages::SEARCH_FILTERS);
        assert!(super::chips_differ(&stats, &crate::pages::SEARCH_FILTERS));
        assert!(super::chips_differ(&search, &crate::pages::STATS_PERIODS));
        assert!(super::chips_differ(&ModelRc::default(), &crate::pages::SEARCH_FILTERS));
        assert!(!super::chips_differ(&search, &crate::pages::SEARCH_FILTERS));
        assert!(!super::chips_differ(&stats, &crate::pages::STATS_PERIODS));
        // The same count is not the same chips.
        assert!(super::chips_differ(&model(&["All", "Songs", "Artists", "Albums", "Lists"]), &crate::pages::SEARCH_FILTERS));
    }

    /// "Kept songs folder" set to a folder with a person's own files and a song that 0.x
    /// kept in it, the app started with it.
    struct ChosenSongs {
        dir: std::path::PathBuf,
        theirs: Vec<std::path::PathBuf>,
        ctl: std::rc::Rc<super::Controller>,
        kept: std::path::PathBuf,
    }

    impl ChosenSongs {
        fn started(name: &str) -> ChosenSongs {
            let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new(name)));
            let (paths, chosen) = (crate::config::Paths::in_dir(&dir), dir.join("Music"));
            std::fs::create_dir_all(&chosen).unwrap();
            std::fs::create_dir_all(&paths.songs).unwrap();
            // What was kept in the app's own folder is of no more use.
            let before = paths.songs.join("0123456789abcdef-0123456789abcdef0123456789abcdef.raw.flac");
            std::fs::write(&before, b"kept before").unwrap();
            let theirs: Vec<_> = ["My song.flac", "01 - Track.320.mp3", "202412241530-take.1.wav", "notes.fetch",
                "0123456789ab-2Fq7JxkP0aZs9LmWc4Tn8b.raw.flac"].map(|name| chosen.join(name)).into();
            crate::config::Settings { songs_dir: chosen.display().to_string(), cache_limit_mb: 2048, ..Default::default() }.save(&paths.settings);
            let lay = || theirs.iter().for_each(|file| std::fs::write(file, b"mine").unwrap());
            lay();
            let ctl = super::Controller::test_window(paths);
            assert!(!before.exists());
            ctl.song_cache.scope("nexus-7-ab");
            let kept = ctl.song_cache.file("song:recording:a5000000-0000-4000-a000-000000000001", 0, "flac");
            ChosenSongs { dir, theirs, ctl, kept }
        }

        /// What the start took is there again (that is a question of its own), and a song is kept.
        fn with_a_song(name: &str) -> ChosenSongs {
            let songs = ChosenSongs::started(name);
            songs.theirs.iter().for_each(|file| std::fs::write(file, b"mine").unwrap());
            std::fs::write(&songs.kept, b"kept").unwrap();
            songs
        }

        fn gone(&self) -> Vec<&std::path::PathBuf> {
            self.theirs.iter().filter(|file| !file.exists()).collect()
        }

        fn end(self) {
            self.ctl.release_test_window();
            drop(self.ctl);
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn a_start_with_a_chosen_folder_for_kept_songs_keeps_the_files_in_it() {
        let _event_loop = super::test_loop::take();
        let songs = ChosenSongs::started("nexus-chosen-start-window");
        assert!(songs.gone().is_empty(), "{:?}", songs.gone());
        songs.end();
    }

    #[test]
    fn clearing_the_cache_keeps_the_persons_files_in_a_chosen_folder() {
        let _event_loop = super::test_loop::take();
        let songs = ChosenSongs::with_a_song("nexus-chosen-clear-window");
        songs.ctl.confirm_clear_cache();
        songs.ctl.prompt_confirmed("");
        assert!(songs.gone().is_empty(), "{:?}", songs.gone());
        assert!(!songs.kept.exists());
        songs.end();
    }

    #[test]
    fn keeping_no_songs_any_more_keeps_the_persons_files_in_a_chosen_folder() {
        let _event_loop = super::test_loop::take();
        let songs = ChosenSongs::with_a_song("nexus-chosen-off-window");
        songs.ctl.select_cache_limit(0);
        songs.ctl.prompt_confirmed("");
        assert!(songs.gone().is_empty(), "{:?}", songs.gone());
        assert!(!songs.kept.exists());
        assert_eq!(songs.ctl.settings.borrow().cache_limit_mb, 0);
        songs.end();
    }

    /// Nothing kept: nothing is asked, whatever else is in the folder.
    #[test]
    fn a_smaller_limit_asks_nothing_about_the_persons_files() {
        let _event_loop = super::test_loop::take();
        let songs = ChosenSongs::with_a_song("nexus-chosen-ask-window");
        std::fs::remove_file(&songs.kept).unwrap();
        songs.ctl.select_cache_limit(0);
        assert!(songs.ctl.prompt.borrow().is_none(), "asked about files that aren't kept songs");
        assert_eq!(songs.ctl.settings.borrow().cache_limit_mb, 0);
        songs.end();
    }

    #[test]
    fn a_page_cut_short_is_not_there_and_is_fetched_again() {
        let path = std::env::temp_dir().join(format!("nexus-page-{}.json", std::process::id()));
        let page = crate::pages::PageData { title: "Road Trip".into(), ..Default::default() };
        let whole = serde_json::to_vec(&page).unwrap();
        std::fs::write(&path, &whole).unwrap();
        assert_eq!(super::read_page(&path).map(|(_, read)| read), Some(page));
        // Written in place (it can be fetched again): cut short, or emptied, it is no page,
        // and the page is fetched as if none was kept.
        for cut in [&whole[..0], &whole[..whole.len() / 2], &whole[..whole.len() - 1]] {
            std::fs::write(&path, cut).unwrap();
            assert!(super::read_page(&path).is_none(), "{}", String::from_utf8_lossy(cut));
        }
        let _ = std::fs::remove_file(&path);
    }
}

/// The rule of [`Controller::requests_kept`]: this account remembered, not Offline, and the
/// session unverified or its Requests status not yet answered (C34).
pub(crate) fn requests_kept_for(now: Option<crate::app_nexus_calls::Context>, probing: bool, remembered: &str) -> bool {
    now.is_some_and(|now| !now.offline && (!now.verified || probing)
        && remembered == config::person_folder(&now.backend.to_hex(), now.account.get()))
}

#[cfg(test)]
mod update_offer_tests;

#[cfg(test)]
mod first_copy_tests;

#[cfg(test)]
mod requests_kept_tests {
    use super::*;
    use crate::app_nexus_calls::{AccountId, BackendId, SessionId};

    /// C34, the walk's first fault: the page was left the moment the session verified, before
    /// the new session's Requests status had answered. Kept while unverified, and while
    /// verified with the status still being asked; not for another account, nor Offline, nor
    /// once the status has answered.
    #[test]
    fn the_requests_entry_is_kept_while_unverified_and_while_its_status_is_asked() {
        let now = crate::app_nexus_calls::Context {
            generation: 1, backend: BackendId::from_bytes([1; 16]), account: AccountId::new(7).unwrap(),
            session: SessionId::new(3).unwrap(), restore: 0, life: 1, offline: false, verified: false, checking: true,
        };
        let mine = config::person_folder(&now.backend.to_hex(), 7);
        assert!(requests_kept_for(Some(now), false, &mine), "unverified");
        assert!(requests_kept_for(Some(crate::app_nexus_calls::Context { verified: true, checking: false, ..now }), true, &mine),
            "verified, its status still being asked");
        assert!(!requests_kept_for(Some(crate::app_nexus_calls::Context { verified: true, checking: false, ..now }), false, &mine),
            "verified and answered: the connection decides");
        assert!(!requests_kept_for(Some(crate::app_nexus_calls::Context { offline: true, ..now }), false, &mine), "Offline");
        assert!(!requests_kept_for(Some(now), false, &config::person_folder(&now.backend.to_hex(), 8)), "another account");
        assert!(!requests_kept_for(Some(now), false, ""), "never remembered");
        assert!(!requests_kept_for(None, false, &mine), "signed out");
    }
}

#[cfg(test)]
mod person_waiting_tests {
    /// The source of the functions named, each from its `fn` line to the next line that
    /// closes a function at its indent.
    fn body(source: &str, name: &str) -> String {
        let start = source.find(&format!("fn {name}(")).unwrap_or_else(|| panic!("fn {name}"));
        let line_start = source[..start].rfind('\n').map_or(0, |at| at + 1);
        let indent = &source[line_start..start];
        let indent: String = indent.chars().take_while(|c| c.is_whitespace()).collect();
        let end = source[start..].find(&format!("\n{indent}}}\n")).map_or(source.len(), |at| start + at);
        source[start..end].to_owned()
    }

    /// C57: at a close, the `leaving` word is handed to the line first (the phone is told at
    /// once), then what is local is written (and the queue's writer waited for) in the same
    /// turn of the window's thread; the wait for the line is a timer, so it comes after them,
    /// never before.
    #[test]
    fn a_quit_saves_what_is_local_before_it_waits_on_the_line() {
        let quit = body(include_str!("controller.rs"), "quit");
        let order = ["self.link_host_leave_then(", "self.save_queue();", "self.save_settings();", ".save_if_due(true);",
            "self.saver.flush();"];
        let at: Vec<usize> = order.iter().map(|step| quit.find(step).unwrap_or_else(|| panic!("{step}"))).collect();
        assert!(at.windows(2).all(|pair| pair[0] < pair[1]), "{order:?} at {at:?}");
        // The leave waits only by a timer on this thread: nothing in it sleeps or blocks.
        let leave = body(include_str!("link.rs"), "link_host_leave_then");
        assert!(leave.contains("timer.start(slint::TimerMode::Repeated"), "the wait is a timer");
        assert!(!leave.contains("sleep(") && !leave.contains("recv("), "nothing in it waits");
        // A Jam is said to be over, at a quit and at a sign-out, before the word that this
        // computer leaves, which closes the line.
        for leave in [leave, body(include_str!("link.rs"), "link_host_leave_word")] {
            assert!(leave.find("crate::jam::happened(").unwrap() < leave.find("self.link_host_leave_start()").unwrap());
        }
    }

    /// C57-2: when Windows ends the session, everything a close saves is saved before the
    /// handler returns (`main`'s end never runs): the word first, what is local and the
    /// journal next, then the bounded waits. It is watched on its own, not by the title bar's
    /// watcher, and both are put on whenever the window is there, not only at 60 ms.
    #[test]
    fn a_session_end_saves_what_a_close_saves_and_is_watched_on_its_own() {
        let end = body(include_str!("controller.rs"), "end_windows_session");
        let order = ["self.link_host_leave_word();", "self.likes_exit();", "self.write_lists_now();", "self.save_queue();", "self.save_settings();", ".save_if_due(true);",
            "self.saver.flush();", "crate::journal::finish();", "self.link_host_leave_wait(", "self.finish_quit();",
            "diagnostics::finish(self);"];
        let at: Vec<usize> = order.iter().map(|step| end.find(step).unwrap_or_else(|| panic!("{step}"))).collect();
        assert!(at.windows(2).all(|pair| pair[0] < pair[1]), "{order:?} at {at:?}");
        // What `main` does after the event loop, the session's end does too.
        let main = include_str!("main.rs");
        let tail = &main[main.find("slint::run_event_loop_until_quit()").unwrap()..main.find("if !controller::end_window_thread(").unwrap()];
        for step in ["likes_exit()", "write_lists_now()", "save_queue()", "save_settings()", "save_if_due(true)", "saver.flush()",
            "journal::finish()", "diagnostics::finish("] {
            assert!(tail.contains(step) && end.contains(step), "{step}");
        }
        // Quit, the session's end and `main`'s end write down the likes not yet on the server and
        // the own lists' copies waiting, before the queue (C59 A2-1, A2-7).
        let quit = body(include_str!("controller.rs"), "quit");
        for text in [quit.as_str(), end.as_str(), tail] {
            let (likes, lists, queue) = (text.find("likes_exit()"), text.find("write_lists_now()"), text.find("save_queue()"));
            assert!(likes.is_some() && likes < lists && lists < queue, "likes, lists, then the queue");
        }
        // And the component's helpers ended after, from the watcher, as `main` ends them.
        let session = include_str!("session.rs");
        let (handled, helpers) = (session.find("ctl.end_windows_session()").unwrap(), session.find("::shutdown();").unwrap());
        assert!(handled < helpers && tail.contains("::shutdown();"));
        let frame = include_str!("frame.rs");
        assert!(!frame.contains("WM_ENDSESSION") && !frame.contains("WM_QUERYENDSESSION"), "not the title bar's watcher");
        let watch = body(include_str!("controller.rs"), "watch_window");
        assert!(watch.contains("crate::session::install(") && watch.contains("ctl.watch_once()") && watch.contains("watch_window(tries + 1"), "tried again until the window is there");
        // C68 R1: the title bar after those 10 s, at every tick and each time the window is
        // shown; the session's watcher only in those 10 s, as before (F5).
        let once = body(include_str!("controller.rs"), "watch_once");
        assert!(!once.contains("session::install") && once.contains("crate::frame::take_over("));
        assert!(body(include_str!("playback.rs"), "tick").contains("self.watch_once();"));
        assert!(body(include_str!("controller.rs"), "show_window").contains("self.watch_once();"));
    }

    /// LEFT-PLACE B: a quit (the tray's Quit, or the window closed with the tray off) and the end
    /// of the Windows session send one last save of the shared queue's place, asked for before
    /// the line is told this PC leaves, and wait for its answer only inside the bound they
    /// already had (`LEAVE_MS` from the start); `quitting` (no ask granted its send) comes after.
    #[test]
    fn a_quit_makes_one_last_shared_save_and_waits_for_it_inside_its_bound() {
        let in_order = |name: &str, text: &str, order: &[&str]| {
            let at: Vec<usize> = order.iter().map(|step| text.find(step).unwrap_or_else(|| panic!("{name}: {step}"))).collect();
            assert!(at.windows(2).all(|pair| pair[0] < pair[1]), "{name}: {order:?} at {at:?}");
        };
        let quit = body(include_str!("controller.rs"), "quit");
        in_order("quit", &quit, &["self.save_shared_queue_at_leaving()", "self.last_save_until()", "self.link_host_leave_then(", "after_last_save("]);
        let end = body(include_str!("controller.rs"), "end_windows_session");
        in_order("session end", &end, &["self.link_host_leave_word();", "self.save_shared_queue_at_leaving()", "self.last_save_until()",
            "self.saver.flush();", "self.link_host_leave_wait(", "self.last_save_wait(", "self.finish_quit();"]);
        assert!(body(include_str!("controller.rs"), "finish_quit").contains("crate::nexus::quitting();"));
        let player = include_str!("sync/shared/player.rs");
        assert!(body(player, "last_save_until").contains("crate::link::LEAVE_MS"), "the bound is the line's own");
        // The quit's wait is a timer on the window's thread that ends at the bound; nothing in it
        // sleeps. The session's end may block (its handler must not return first), bounded too.
        let after = body(player, "after_last_save");
        assert!(after.contains("timer.start(slint::TimerMode::Repeated") && after.contains("last_save_waits("));
        assert!(!after.contains("sleep(") && !after.contains("recv("), "nothing in it waits");
        assert!(body(player, "last_save_wait").contains("last_save_waits("));
        // Sent only for this PC's own queue, only while owed, and once.
        let last = body(player, "save_shared_queue_at_leaving");
        for guard in ["self.link_handed_queue()", "self.link_steering()", "last_save_owed(", "player.last."] {
            assert!(last.contains(guard), "{guard}");
        }
    }

    /// C32, C34: the person waiting is said at presses (any page opened, moved to in history
    /// or refreshed, which includes the few one-shot navigations an answer makes: `enter`,
    /// Home's fall-back to Downloads, the import report, a deleted playlist; Connect opened; the
    /// devices list, forcing out, the password; Try again), never by a timer or a redraw: the
    /// Requests and Stats refresh timers, the session's change and the pages filled in after it
    /// say nothing of the person.
    #[test]
    fn the_person_waiting_is_said_at_presses_and_never_by_a_timer() {
        let controller = include_str!("controller.rs");
        let listening = include_str!("listening.rs");
        let requests = include_str!("requests.rs");
        let asking = include_str!("controller/asking.rs");
        let signin = include_str!("nexus/signin.rs");
        let nexus = include_str!("nexus/mod.rs");
        let actions = include_str!("actions.rs");
        for name in ["navigate_with", "step"] {
            assert!(body(controller, name).contains("self.person_waits();"), "{name}");
        }
        let app = controller.split_once("mod person_waiting_tests").unwrap().0;
        assert_eq!(app.matches("ctl.person_waits();").count(), 2, "the two refresh presses");
        assert!(body(nexus, "request_link_devices").contains("signin::person_waiting();"), "Connect opened");
        for press in ["on_load_devices", "on_force_out", "on_change_password"] {
            let at = signin.find(&format!("settings.{press}(")).unwrap();
            let next = signin[at..].find("let weak").map_or(signin.len(), |end| at + end);
            assert!(signin[at..next].contains("person_waiting();"), "{press}");
        }
        assert!(body(actions, "retry_connection").contains("crate::nexus::person_waiting();"), "Try again");
        // C53: Accept on the recap notice needs the server's yes.
        let at = signin.find("app_global.on_recap_accept(").unwrap();
        assert!(signin[at..at + 200].contains("person_waiting();"), "the recap notice's Accept");
        for (source, name) in [(controller, "tick_requests"), (controller, "refresh"), (controller, "show"), (controller, "requests_source_changed"),
            (asking, "asked_changed"), (asking, "look_at_requests"), (asking, "library_looked"), (asking, "read_album_again"), (listening, "refresh_visible"), (listening, "session_changed"), (listening, "show"), (requests, "refresh")]
        {
            let text = body(source, name);
            assert!(!text.contains("person_wait"), "{name} says the person is waiting");
        }
        // Every place that says it (with the two functions that pass it on), and no other.
        let held = include_str!("nexus/signin/held.rs");
        let said: Vec<usize> = [app, listening, requests, signin, nexus, actions, held, asking].iter().map(|source| source.matches("person_waiting()").count()).collect();
        assert_eq!(said, [1, 0, 0, 5, 3, 1, 2, 0], "person_waiting() is said somewhere new: check it is a press");
    }

    /// C53: the recap notice's Later reaches core (a held Accept is dropped), and the dialog
    /// shows core's words with buttons whose words never change (so never their size).
    #[test]
    fn the_recap_notice_tells_core_later_and_shows_cores_words() {
        let signin = include_str!("nexus/signin.rs");
        let at = signin.find("app_global.on_recap_later(").unwrap();
        assert!(signin[at..at + 300].contains("tell(Happened::Recap(RecapInput::Later));"), "Later told to core");
        assert!(body(signin, "show_recap").contains("app.set_recap_words(status.words.unwrap_or_default().into());"));
        let overlay = include_str!("../ui/overlays.slint");
        let notice = &overlay[overlay.find("export component NoticeOverlay").unwrap()..];
        let notice = &notice[..notice.find("export component ToastOverlay").unwrap()];
        assert!(notice.contains("text: root.deferrable ? \"Accept\" : \"OK\";"), "Accept's words fixed");
        assert!(!notice.lines().any(|line| line.trim_start().starts_with("text:") && line.contains("Accepting")),
            "no second wording on the button");
    }

    /// C53 (S2): whenever the recap dialog stops being on screen (closed, replaced by the
    /// Nexus notice, covered by a prompt), core is told, so a held
    /// Accept is never sent for a dialog the person cannot see.
    #[test]
    fn the_recap_notice_tells_core_when_it_is_not_on_screen() {
        let app = include_str!("../ui/app.slint");
        // (When it is on screen, in the window itself: src/keyboard/notices.rs, C100.)
        let changed = &app[app.find("changed recap-drawn =>").unwrap()..];
        assert!(changed[..140].contains("if self.recap-drawn { App.recap-shown(); } else { App.recap-hidden(); }"));
        let signin = include_str!("nexus/signin.rs");
        assert!(signin.contains("app_global.on_recap_hidden(|| tell(Happened::Recap(RecapInput::Hidden)));"));
        assert!(signin.contains("app_global.on_recap_shown(|| tell(Happened::Recap(RecapInput::Shown)));"));
        // The window to the tray and back (C53 final round).
        let controller = include_str!("controller.rs");
        let close = &controller[controller.find("on_close_requested(").unwrap()..];
        assert!(close[..close.find("CloseRequestResponse").unwrap()].contains("app.invoke_recap_hidden();"), "to the tray");
        assert!(body(controller, "show_window").contains("if self.ui.get_recap_drawn() {"), "back from the tray");
        assert!(body(controller, "show_window").contains("invoke_recap_shown();"));
    }
}

/// The queue, its place and Recently played of the person whose folder this is.
fn play_files(paths: &config::Paths, folder: &str) -> (PathBuf, PathBuf, PathBuf) {
    let at = |kind| paths.settings.with_file_name(format!("{kind}-{folder}.json"));
    (at("queue"), at("queue-place"), at("history"))
}

/// Delete history keeps the queue and notes when it was done, so that nothing older comes
/// back into Recently played. Sign-out removes the queue and its saved position too.
fn remove_account_plays(
    saver: &crate::saver::Saver, paths: &config::Paths, owner: crate::app_nexus_calls::JournalAccount,
    history_cleared_at: Option<i64>,
) {
    let folder = config::person_folder(&owner.backend_id.to_hex(), owner.account.get());
    let (queue, place, history) = play_files(paths, &folder);
    if let Some(cleared) = history_cleared_at {
        let cutoff = history.with_extension("cleared");
        saver.write_durable(cutoff, move || Some(cleared.to_string().into_bytes()));
    } else {
        saver.remove(queue);
        saver.remove(place);
        saver.remove(crate::downloads::waiting_file(&paths.settings, &folder));
    }
    saver.remove(history);
}

#[cfg(test)]
mod account_play_tests {
    use super::*;
    use crate::app_nexus_calls::{AccountId, BackendId, JournalAccount};

    #[test]
    fn sign_out_and_delete_history_touch_only_the_owning_accounts_play_files() {
        let dir = std::env::temp_dir().join(format!("nexus-play-files-{}", fastrand::u64(..)));
        let paths = config::Paths::in_dir(&dir);
        let saver = crate::saver::Saver::new();
        let owner = JournalAccount { backend_id: BackendId::from_bytes([5; 16]), account: AccountId::new(7).unwrap() };
        let other = JournalAccount { account: AccountId::new(8).unwrap(), ..owner };
        let named = |who: JournalAccount| config::person_folder(&who.backend_id.to_hex(), who.account.get());
        let file_set = |who: JournalAccount| {
            let (queue, place, history) = play_files(&paths, &named(who));
            [queue, place, history]
        };
        let (own, another) = (file_set(owner), file_set(other));
        // What each still has to download.
        let waits = |who: JournalAccount| crate::downloads::waiting_file(&paths.settings, &named(who));
        let (own_waits, other_waits) = (waits(owner), waits(other));
        for path in own.iter().chain(&another).chain([&own_waits, &other_waits]) {
            std::fs::write(path, b"fixture").unwrap();
        }
        remove_account_plays(&saver, &paths, owner, Some(12));
        assert!(saver.flush());
        assert!(own_waits.exists() && other_waits.exists(), "deleting the history cancels no downloads");
        assert!(own[..2].iter().all(|path| path.exists()));
        assert!(own[2..].iter().all(|path| !path.exists()));
        assert_eq!(std::fs::read_to_string(own[2].with_extension("cleared")).unwrap(), "12");
        for path in &own[2..] { std::fs::write(path, b"fixture").unwrap(); }
        remove_account_plays(&saver, &paths, owner, None);
        assert!(saver.flush());
        assert!(own.iter().all(|path| !path.exists()));
        assert!(another.iter().all(|path| path.exists()));
        assert!(!own_waits.exists(), "signed out, and what waited would start again");
        assert!(other_waits.exists(), "another account's still waits");
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod delete_in_hand_tests {
    use super::*;
    use crate::app_nexus_calls::{AccountId, BackendId, JournalAccount};

    struct Software;

    impl slint::platform::Platform for Software {
        fn create_window_adapter(&self) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::platform::PlatformError> {
            use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
            Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
        }
    }

    fn song(id: &str) -> Song {
        Song { id: id.into(), title: "Made-up Song".into(), artist: "Fictional Artist".into(), ..Default::default() }
    }

    /// The song played now, as the player notes it: Recently played.
    fn play(ctl: &Rc<Controller>, id: &str) {
        {
            let mut playback = ctl.playback.borrow_mut();
            playback.queue = vec![song(id)];
            playback.order = vec![0];
            playback.cursor = 0;
        }
        ctl.record_played();
    }

    /// C61 (F1): a delete done for the account signed in here clears everything of its history
    /// in hand. Recently played is empty at once, and the next song writes nothing of the
    /// deleted history back.
    #[test]
    fn a_delete_for_the_account_in_hand_clears_its_history() {
        std::thread::spawn(|| {
            slint::platform::set_platform(Box::new(Software)).unwrap();
            let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-f1-delete")));
            let paths = Paths::in_dir(&dir);
            let owner = JournalAccount { backend_id: BackendId::from_bytes([6; 16]), account: AccountId::new(7).unwrap() };
            let ctl = Controller::test_window(paths.clone());
            ctl.folder.replace(config::person_folder(&owner.backend_id.to_hex(), 7));
            for id in ["old-one", "old-two", "old-three"] {
                play(&ctl, id);
            }
            let (_, _, history) = ctl.queue_files().unwrap();
            assert_eq!(config::load_history(&history).len(), 3, "three plays kept");
            // Another account's delete stays on its own path (L2): nothing in hand is touched.
            let other = JournalAccount { account: AccountId::new(8).unwrap(), ..owner };
            ctl.clear_listening_history_of(other);
            assert!(ctl.saver.flush());
            assert_eq!(ctl.history.borrow().len(), 3, "another account's delete leaves this one's");
            assert_eq!(config::load_history(&history).len(), 3, "and its file");

            ctl.clear_listening_history_of(owner);
            assert!(ctl.history.borrow().is_empty(), "Recently played is empty at once");
            // The delete's removals are the saver's: done in a moment, well before a next song.
            assert!(ctl.saver.flush());

            play(&ctl, "new-one");
            assert!(ctl.saver.flush());
            let kept: Vec<String> = config::load_history(&history).into_iter().map(|played| played.song.id).collect();
            assert_eq!(kept, ["new-one"], "only the song after the delete is on disk");
            let in_hand: Vec<String> = ctl.history.borrow().iter().map(|played| played.song.id.clone()).collect();
            assert_eq!(in_hand, ["new-one"], "only the song after the delete is in hand");
            ctl.release_test_window();
            drop(ctl);
            let _ = std::fs::remove_dir_all(&dir);
        }).join().unwrap();
    }
}

#[cfg(test)]
mod end_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    struct Software;

    impl slint::platform::Platform for Software {
        fn create_window_adapter(&self) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::platform::PlatformError> {
            use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
            Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
        }
    }

    /// Made after the controller, as the taskbar's buttons are: this thread's values go
    /// last-made first, so this one goes before the controller's slot. As it goes it notes
    /// whether the Slint window is still there, that is whether the controller and its window
    /// would be let go only after it. (A software window here; on Windows the window's own
    /// destruction is only posted by winit, see `end_window_thread`.)
    struct MadeAfter(slint::Weak<ui::MainWindow>, Arc<Mutex<Option<bool>>>);

    impl Drop for MadeAfter {
        fn drop(&mut self) {
            *self.1.lock().unwrap() = Some(self.0.upgrade().is_some());
        }
    }

    thread_local! {
        static MADE_AFTER: RefCell<Option<MadeAfter>> = const { RefCell::new(None) };
    }

    /// The window's thread, as the app runs it: the controller in its slot, a value made after
    /// it, then the end of `main` (`end`), then the thread's own end.
    fn window_alive_as_the_threads_values_go(end: fn(Rc<Controller>)) -> Option<bool> {
        let seen = Arc::new(Mutex::new(None));
        let noted = seen.clone();
        std::thread::spawn(move || {
            slint::platform::set_platform(Box::new(Software)).unwrap();
            let dir = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("nexus-c55-end")));
            let ctl = Controller::test_window(Paths::in_dir(&dir));
            MADE_AFTER.with(|slot| *slot.borrow_mut() = Some(MadeAfter(ctl.ui.as_weak(), noted)));
            end(ctl);
        }).join().unwrap();
        *seen.lock().unwrap()
    }

    /// C55: the window's thread ends before `main` returns, with nothing of the app's left for
    /// the thread's values to drop: the controller's slot is empty, the controller is let go
    /// by its last holder, and its Slint window is gone before any value made after it goes.
    /// The first half shows the shape before C55 (`main` only returned: the controller and its
    /// window outlived a value made after them); it is a demonstration that leans on the
    /// thread's last-made-first order, not a guard of the fix. The Windows half (the hooks off,
    /// `BAR` empty) is in `taskbar`'s and `frame`'s own Windows-target tests.
    #[test]
    fn the_controller_and_its_slint_window_go_before_main_returns_and_before_any_value_made_after_it() {
        let as_before = window_alive_as_the_threads_values_go(drop);
        assert_eq!(as_before, Some(true), "returning alone leaves the window to the thread's values");
        let now = window_alive_as_the_threads_values_go(|ctl| {
            assert!(with(|_| ()).is_some());
            assert!(end_window_thread(ctl), "the controller is let go by its last holder");
            assert!(with(|_| ()).is_none(), "the controller's slot is empty");
        });
        assert_eq!(now, Some(false), "the window went before the thread's values");
    }
}

#[test]
fn outside_search_window_deadline_replaces_the_spinner_even_without_a_worker() {
    let _event_loop = test_loop::take();
    let folder = std::env::temp_dir().join(config::temp_for(std::path::Path::new("outside-search")));
    let ctl = Controller::test_window(Paths::in_dir(&folder));
    let route = Route::Search("Lost answer".into());
    let key = route.cache_key();
    ctl.nav.borrow_mut().history.push(HistoryEntry { route, scroll: 0. });
    let mut searches = pages::SEARCHES.lock().unwrap();
    searches.shown(7, &key);
    searches.started(&key, 7);
    drop(searches);
    let page = PageData {
        context: "“Lost answer”".into(), beyond: Some(Default::default()),
        offers_note: "Looking for more matches…".into(), ..Default::default()
    };
    ctl.remember(&key, Instant::now(), page.clone());
    ctl.apply_page(page, 0.);
    let view = ctl.ui.global::<ui::View>();
    assert!(view.get_looking_outside() && !view.get_offers_retry());
    Controller::search_deadline(key.clone(), 7, Duration::ZERO);
    slint::platform::update_timers_and_animations();
    assert!(!view.get_looking_outside() && view.get_offers_retry());
    assert!(!view.get_offers_note().starts_with("Looking"));
    assert!(!ctl.cache.borrow().contains_key(&key));
    assert!(!pages::search_wanted(7, &key));

    // Losing the worker before its first paint uses the page's built-in retry.
    pages::SEARCHES.lock().unwrap().started(&key, 8);
    view.set_loading(true);
    Controller::search_deadline(key, 8, Duration::ZERO);
    slint::platform::update_timers_and_animations();
    assert!(!view.get_loading() && !view.get_error().is_empty());
    ctl.release_test_window();
    drop(ctl);
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn a_search_gone_back_to_during_its_first_paint_starts_a_new_lookup_and_finishes() {
    use crate::asks::scene::{Answer, Call};
    let event_loop = test_loop::take();
    let _scene = crate::asks::scene::server(|call| match call {
        Call::Find { .. } => Answer::Found { looked: true, songs: Vec::new(), albums: vec![crate::asks::scene::album(9, "Rain")], artists: Vec::new() },
        Call::Mine { .. } => Answer::Mine { rows: Vec::new(), more: false },
        other => panic!("{other:?}"),
    });
    crate::asks::scene::library(&[]);
    let folder = std::env::temp_dir().join(config::temp_for(std::path::Path::new("back-to-search")));
    let ctl = Controller::test_window(Paths::in_dir(&folder));
    ctl.set_test_client(Client::new("http://127.0.0.1:1", "fixture", "fixture"));
    ctl.asking_changed();
    let route = Route::Search("Rain".into());
    let key = route.cache_key();
    let first = PageData { local: true, beyond: Some(Default::default()), ..Default::default() };
    ctl.remember(&key, Instant::now(), first);
    let cached_first_paint = ctl.cache.borrow().contains_key(&key);
    {
        let mut nav = ctl.nav.borrow_mut();
        nav.history.push(HistoryEntry { route, scroll: 0. });
        nav.history.push(HistoryEntry { route: Route::OutsideAlbum("rain".into()), scroll: 0. });
        nav.index = 1;
        nav.generation = 2;
        pages::SEARCHES.lock().unwrap().started(&key, 1);
    }
    ctl.step(-1);
    assert!(pages::search_current(&key, 3));
    ctl.end_unanswered_search(&key, 1);
    let until = Instant::now() + Duration::from_secs(5);
    while pages::search_current(&key, 3) {
        event_loop.jobs.recv_timeout(until.saturating_duration_since(Instant::now())).unwrap()();
    }
    {
        let page = ctl.page.borrow();
        assert!(page.tail.iter().flat_map(|shelf| &shelf.cards).any(|card| card.id == crate::asks::scene::mbid(9).as_str()));
        assert!(!page.offers_retry && !page.offers_note.starts_with("Looking"));
        assert!(!cached_first_paint, "the unfinished first paint was offered to Back");
    }
    event_loop.finish();
    ctl.release_test_window();
    let _ = std::fs::remove_dir_all(folder);
}

/// A song's `artist_id` can be the album's owner, whom the name under the song doesn't say: on a
/// compilation "Various Artists". The name leads to who performs it.
#[cfg(test)]
mod artist_links {
    use super::*;
    use crate::subsonic::{Credit, fake};

    fn credit(id: &str, name: &str) -> Credit {
        Credit { id: id.into(), name: name.into(), ..Default::default() }
    }

    /// A song of a compilation, by these.
    fn sampled(id: &str, title: &str, by: &[(&str, &str)]) -> Song {
        Song {
            id: id.into(), title: title.into(), album: "Quayside Sampler".into(), album_id: "sampler".into(),
            artist: by.iter().map(|(_, name)| *name).collect::<Vec<_>>().join(", "), artist_id: "various".into(),
            artists: by.iter().map(|(id, name)| credit(id, name)).collect(),
            album_artists: vec![credit("various", "Various Artists")],
            size: 1, duration: 200, ..Default::default()
        }
    }

    #[test]
    fn a_song_on_a_compilation_leads_to_its_performer_wherever_its_artist_is_a_link() {
        let event_loop = test_loop::take();
        let folder = std::env::temp_dir().join(config::temp_for(std::path::Path::new("artist-links")));
        let ctl = Controller::test_window(Paths::in_dir(&folder));
        let server = fake::server(|_, _, stream| fake::ok(stream, ""));
        ctl.set_test_client(Client::new(&server, "fixture", "fixture"));
        let one = sampled("s1", "Leaves", &[("acacia", "Acacia")]);
        let two = sampled("s2", "Shade", &[("birch", "Birch"), ("acacia", "Acacia")]);
        let own = Song { artist_id: "acacia".into(), ..sampled("s3", "Roots", &[("acacia", "Acacia"), ("birch", "Birch")]) };

        // A list's row (and those of the queue, below).
        let leads = |song: &Song| ctl.track_row(song).artist_id.to_string();
        assert_eq!([leads(&one), leads(&two), leads(&own)], ["acacia", "birch", "acacia"]);

        // The playing bar and Now Playing, and the queue.
        ctl.play_songs(vec![one.clone(), two.clone(), own.clone()], 0, "", Asked::Song);
        assert_eq!(ctl.ui.global::<ui::Player>().get_track().artist_id, "acacia");
        ctl.sync_queue();
        assert_eq!(ctl.queue_model.iter().map(|row| row.artist_id.to_string()).collect::<Vec<_>>(), ["birch", "acacia"]);

        // The menu: one "Go to artist" row (submenu for several performers, direct for one).
        let ways = |song: &Song| {
            ctl.open_song_menu(song.clone(), 0., 0.);
            ctl.ui.global::<ui::Menu>().get_entries().iter().filter(|entry| entry.id.starts_with("go-artist")).map(|entry| (format!("{} {}", entry.id, entry.label), entry.submenu)).collect::<Vec<_>>()
        };
        assert_eq!(ways(&two), [("go-artist Go to artist".into(), true)]);
        let sub: Vec<String> = ctl.submenu_entries("go-artist").unwrap().into_iter().map(|entry| format!("{} {}", entry.id, entry.label)).collect();
        assert_eq!(sub, ["go-artist:birch Birch", "go-artist:acacia Acacia"]);
        assert_eq!(ways(&Song { artist_id: String::new(), ..one.clone() }), [("go-artist Go to artist".into(), false)]);
        assert_eq!(ways(&one), [("go-artist Go to artist".into(), false)]);
        ctl.menu_activated("go-artist");
        assert_eq!(ctl.current_route(), Some(Route::Artist("acacia".into())));

        event_loop.finish();
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn same_row_notices_when_a_songs_credited_performer_changes() {
        let one = sampled("s1", "Leaves", &[("acacia", "Acacia")]);
        let other = Song { artists: vec![credit("birch", "Acacia")], ..one.clone() };
        assert!(same_row(&one, &one.clone()));
        assert!(!same_row(&one, &other));
    }

    /// The server has no page for a performer without an album of their own ("couldn't find that
    /// item"): it is made from their songs in this PC's copy of the library. The server did answer,
    /// so nothing is taken for out of reach. With no song of theirs, what the server said stands.
    #[test]
    fn a_performer_the_server_has_no_page_for_has_one_of_their_songs() {
        let event_loop = test_loop::take();
        let folder = std::env::temp_dir().join(config::temp_for(std::path::Path::new("artist-of-songs")));
        let ctl = Controller::test_window(Paths::in_dir(&folder));
        let server = fake::server(|target, _, stream| if target.starts_with("/rest/getArtist?") { fake::failed(stream, 70) } else { fake::ok(stream, "") });
        ctl.set_test_client(Client::new(&server, "fixture", "fixture"));
        crate::search::set_current(Some(crate::search::Index::new(crate::search::Library {
            songs: vec![sampled("s1", "Leaves", &[("acacia", "Acacia")]), sampled("s2", "Shade", &[("birch", "Birch"), ("acacia", "Acacia")]), sampled("s3", "Roots", &[("cedar", "Acacia")])],
            ..Default::default()
        })));
        let view = ctl.ui.global::<ui::View>();
        let rows = || ctl.tracks_model.iter().map(|row| row.title.to_string()).collect::<Vec<_>>();
        // Opened, and read again: the songs stay.
        for _ in 0..2 {
            ctl.navigate(Route::Artist("acacia".into()));
            event_loop.rest(&ctl);
            assert_eq!((view.get_title().as_str(), view.get_error().as_str(), view.get_empty().as_str(), view.get_loading()), ("Acacia", "", "", false));
            assert_eq!(rows(), ["Leaves", "Shade"]);
            assert!(view.get_can_play() && !ctl.unreachable.get());
            ctl.refresh_page();
            event_loop.rest(&ctl);
            assert_eq!((view.get_title().as_str(), rows().len(), ctl.unreachable.get()), ("Acacia", 2, false));
            ctl.navigate(Route::Settings);
        }

        ctl.navigate(Route::Artist("dogwood".into()));
        event_loop.rest(&ctl);
        assert_eq!((view.get_error().as_str(), ctl.unreachable.get()), ("The server couldn't find that item.", false));

        crate::search::set_current(None);
        event_loop.finish();
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(folder);
    }
}

#[cfg(test)]
mod artist_revisit {
    use super::*;
    use crate::pages::ShelfData;
    use crate::subsonic::fake;

    #[test]
    fn an_empty_artist_track_list_keeps_all_songs_without_a_heading() {
        let _event_loop = test_loop::take();
        let folder = std::env::temp_dir().join(config::temp_for(std::path::Path::new("artist-heading")));
        let ctl = Controller::test_window(Paths::in_dir(&folder));
        ctl.nav.borrow_mut().history.push(HistoryEntry { route: Route::Artist("art".into()), scroll: 0. });
        ctl.apply_page(PageData {
            tracks_title: "Songs".into(), tracks_route: "artist-songs:art".into(), tracks_action: "All songs".into(),
            ..Default::default()
        }, 0.);
        let view = ctl.ui.global::<ui::View>();
        assert_eq!(view.get_tracks_action(), "All songs");
        assert_eq!(view.get_tracks_route(), "artist-songs:art");
        assert!(view.get_tracks_title().is_empty());
        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(folder);
    }

    /// C98: the copy of the library has an album the open page says is missing: the page is
    /// brought up to it by one question to the music server, none to the Nexus server, in one step.
    #[test]
    fn an_album_that_came_in_goes_to_the_albums_of_the_open_page_by_itself() {
        let event_loop = test_loop::take();
        let enter = |albums: &[(&str, &str)]| {
            crate::asks::scene::library(&albums.iter().map(|(id, title)| (*id, *title, "Slow Signal")).collect::<Vec<_>>());
        };
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let heard = asked.clone();
        let server = fake::server(move |target, _, stream| {
            heard.lock().unwrap().push(target.split('?').next().unwrap().to_string());
            fake::ok(stream, r#""artist":{"id":"art","name":"Slow Signal","album":[
                {"id":"a1","name":"Long Hours","artist":"Slow Signal","artistId":"art","year":2020},
                {"id":"a2","name":"Tides","artist":"Slow Signal","artistId":"art","year":2021}]}"#);
        });
        let folder = std::env::temp_dir().join(config::temp_for(std::path::Path::new("artist-arrival")));
        let ctl = Controller::test_window(Paths::in_dir(&folder));
        ctl.set_test_client(Client::new(&server, "fixture", "fixture"));
        ctl.nav.borrow_mut().history.push(HistoryEntry { route: Route::Artist("art".into()), scroll: 0. });
        let card = |kind: Kind, id: &str, title: &str| CardData { kind, id: id.into(), title: title.into(), ..Default::default() };
        ctl.apply_page(PageData {
            label: "Artist".into(), title: "Slow Signal".into(), about: "Who they are".into(), tracks_route: "artist-songs:art".into(),
            shelves: vec![
                ShelfData { title: "Albums".into(), cards: vec![card(Kind::Album, "a1", "Long Hours")], ..Default::default() },
                ShelfData { title: pages::NOT_HERE.into(), cards: vec![card(Kind::Request, "m1", "Sky"), card(Kind::Request, "m2", "Tides")], ..Default::default() },
            ],
            ..Default::default()
        }, 0.);
        let shown = || ctl.page.borrow().shelves.iter().map(|shelf| {
            format!("{}: {}", shelf.title, shelf.cards.iter().map(|card| card.title.as_str()).collect::<Vec<_>>().join(", "))
        }).collect::<Vec<_>>();

        enter(&[("a1", "Long Hours")]);
        ctl.look_for_arrived_albums();
        assert!(event_loop.jobs.recv_timeout(Duration::from_millis(200)).is_err());
        assert!(asked.lock().unwrap().is_empty(), "nothing came in: nothing is asked");

        enter(&[("a1", "Long Hours"), ("a2", "Tides")]);
        ctl.look_for_arrived_albums();
        event_loop.jobs.recv_timeout(Duration::from_secs(10)).expect("the artist as they are now")();
        assert_eq!(shown(), ["Albums: Tides, Long Hours", "Not in your library: Sky"]);
        assert_eq!(ctl.page.borrow().about, "Who they are");
        ctl.look_for_arrived_albums();
        // One the server does not list under this artist is asked about once for a copy.
        enter(&[("a1", "Long Hours"), ("a2", "Tides"), ("a3", "Sky")]);
        for _ in 0..2 {
            ctl.look_for_arrived_albums();
            while let Ok(job) = event_loop.jobs.recv_timeout(Duration::from_millis(500)) { job(); }
        }
        assert_eq!(*asked.lock().unwrap(), ["/rest/getArtist", "/rest/getArtist"]);
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(folder);
    }

    /// The rest of an album comes in while its page is open: its songs go onto the page by
    /// themselves, by one question to the music server, and what else stands there stays.
    #[test]
    fn songs_that_came_in_go_onto_the_open_page_of_their_album_by_themselves() {
        let event_loop = test_loop::take();
        let song = |id: &str, album: &str| Song { id: id.into(), title: id.into(), album_id: album.into(), size: 1, ..Default::default() };
        let enter = |ids: &[&str]| {
            let songs = ids.iter().map(|id| song(id, "al")).chain([song("other", "another")]).collect();
            crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { songs, ..Default::default() })));
        };
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let heard = asked.clone();
        let server = fake::server(move |target, _, stream| {
            heard.lock().unwrap().push(target.split('?').next().unwrap().to_string());
            fake::ok(stream, r#""album":{"id":"al","name":"Tides","artist":"Slow Signal","song":[
                {"id":"one","title":"one","albumId":"al"},{"id":"two","title":"two","albumId":"al"},{"id":"three","title":"three","albumId":"al"}]}"#);
        });
        let folder = std::env::temp_dir().join(config::temp_for(std::path::Path::new("album-arrival")));
        let ctl = Controller::test_window(Paths::in_dir(&folder));
        ctl.set_test_client(Client::new(&server, "fixture", "fixture"));
        ctl.nav.borrow_mut().history.push(HistoryEntry { route: Route::Album("al".into()), scroll: 0. });
        ctl.apply_page(PageData {
            label: "Album".into(), title: "Tides".into(), star: Some(("albumId".into(), "al".into())),
            songs: vec![song("one", "al")],
            shelves: vec![ShelfData { title: "More by Slow Signal".into(), cards: vec![CardData { kind: Kind::Album, id: "a1".into(), title: "Long Hours".into(), ..Default::default() }], ..Default::default() }],
            ..Default::default()
        }, 0.);
        let look = || {
            ctl.look_for_arrived_songs();
            while let Ok(job) = event_loop.jobs.recv_timeout(Duration::from_millis(500)) { job(); }
            let page = ctl.page.borrow();
            (page.songs.iter().map(|song| song.id.clone()).collect::<Vec<_>>().join(" "), page.shelves.len(), asked.lock().unwrap().len())
        };
        enter(&["one"]);
        assert_eq!(look(), ("one".into(), 1, 0), "nothing came in: nothing is asked");
        enter(&["one", "two", "three"]);
        assert_eq!(look(), ("one two three".into(), 1, 1));
        assert_eq!(look(), ("one two three".into(), 1, 1));
        // One the server doesn't give with this album is asked about once for a copy.
        enter(&["one", "two", "three", "four"]);
        assert_eq!((look().2, look().2), (2, 2));
        assert_eq!(asked.lock().unwrap()[0], "/rest/getAlbum");
        // On another page nothing is asked.
        enter(&["one", "two", "three", "four", "five"]);
        ctl.nav.borrow_mut().history.last_mut().unwrap().route = Route::Settings;
        assert_eq!(look().2, 2);
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn an_album_answer_posted_during_the_next_window_goes_only_to_its_own_loop() {
        use std::sync::{Mutex, mpsc::{channel, TryRecvError}};

        let mut events = test_loop::take();
        let (asked, started) = channel();
        let (answer, wait) = channel();
        let wait = Mutex::new(wait);
        let server = fake::server(move |target, _, stream| {
            if target.starts_with("/rest/getAlbum?") {
                asked.send(()).unwrap();
                wait.lock().unwrap().recv_timeout(Duration::from_secs(10)).unwrap();
                fake::ok(stream, r#""album":{"id":"other","name":"Late record"}"#);
            } else {
                fake::ok(stream, "");
            }
        });
        let folder = std::env::temp_dir().join(config::temp_for(std::path::Path::new("late-album")));
        let first = Controller::test_window(Paths::in_dir(&folder));
        first.set_test_client(Client::new(&server, "fixture", "fixture"));
        first.navigate(Route::Album("other".into()));
        started.recv_timeout(Duration::from_secs(10)).unwrap();
        first.release_test_window();
        let old = events.next_window();
        let next = Controller::test_window(Paths::in_dir(&folder.join("next")));
        answer.send(()).unwrap();
        let paint = old.recv_timeout(Duration::from_secs(10)).expect("the first window's Album paint");
        test_loop::Loop::wait_for_workers(&old);
        assert!(matches!(events.jobs.try_recv(), Err(TryRecvError::Empty)), "a post crossed windows");
        next.release_test_window();
        first.install_test_window();
        paint();
        assert_eq!(first.page.borrow().title, "Late record");
        events.finish();
        first.release_test_window();
        drop((next, first));
        let _ = std::fs::remove_dir_all(folder);
    }

    /// WIN-TEST-PLAYER-WINDOWS: a player says things from a thread of its own ("no sound device"
    /// among them), and may say them once a later window is there: its test's next one, or another
    /// test's. They are not that window's, and what plays there plays on. (On 7114ec2b it was
    /// paused, and tests were red by luck.) A window's own player is heard.
    #[test]
    fn what_an_earlier_windows_player_says_late_is_not_taken_by_a_later_window() {
        use crate::audio::engine::Event;

        let mut events = test_loop::take();
        let mut paused = Vec::new();
        for (how, another_test, gone) in [("its test's next window", false, false), ("another test's", true, false), ("another test's, its own gone", true, true)] {
            let folder = std::env::temp_dir().join(config::temp_for(std::path::Path::new("late-player")));
            let first = Controller::test_window(Paths::in_dir(&folder));
            let (speak, spoken) = first.engine.says_later(Event::NoDevice);
            first.release_test_window();
            let first = (!gone).then_some(first);
            // (What another test has when it takes the loop: posts come to a new receiver.)
            let _old = another_test.then(|| events.next_window());
            let later = Controller::test_window(Paths::in_dir(&folder.join("later")));
            {
                let mut pb = later.playback.borrow_mut();
                (pb.playing, pb.current_token) = (true, 77);
            }
            let hear = |(speak, spoken): (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)| {
                drop(speak);
                spoken.recv_timeout(Duration::from_secs(10)).expect("the player has spoken");
                while let Ok(job) = events.jobs.try_recv() { job(); }
                later.playback.borrow().playing
            };
            if !hear((speak, spoken)) {
                paused.push(how);
                later.playback.borrow_mut().playing = true;
            }
            assert!(!hear(later.engine.says_later(Event::NoDevice)), "{how}: its own player is heard");
            later.release_test_window();
            drop((later, first));
            let _ = std::fs::remove_dir_all(folder);
        }
        assert!(paused.is_empty(), "paused by an earlier window's player: {paused:?}");
    }

    /// C98, round 1: the person left the artist's page while the artist was asked of the music
    /// server. The answer draws nothing where they are now, and keeps nothing.
    fn the_artists_answer_comes_after_going_to(to: Route) {
        let event_loop = test_loop::take();
        crate::asks::scene::library(&[("a1", "Long Hours", "Slow Signal"), ("a2", "Tides", "Slow Signal")]);
        let server = fake::server(|target, _, stream| fake::ok(stream, if target.starts_with("/rest/getArtist?") {
            r#""artist":{"id":"art","name":"Slow Signal","album":[
                {"id":"a1","name":"Long Hours","artist":"Slow Signal","artistId":"art","year":2020},
                {"id":"a2","name":"Tides","artist":"Slow Signal","artistId":"art","year":2021}]}"#
        } else { "" }));
        let folder = std::env::temp_dir().join(config::temp_for(std::path::Path::new("artist-left")));
        let ctl = Controller::test_window(Paths::in_dir(&folder));
        ctl.set_test_client(Client::new(&server, "fixture", "fixture"));
        let artist = Route::Artist("art".into());
        ctl.nav.borrow_mut().history.push(HistoryEntry { route: artist.clone(), scroll: 0. });
        let card = |kind: Kind, id: &str, title: &str| CardData { kind, id: id.into(), title: title.into(), ..Default::default() };
        ctl.apply_page(PageData {
            label: "Artist".into(), title: "Slow Signal".into(), tracks_route: "artist-songs:art".into(),
            shelves: vec![
                ShelfData { title: "Albums".into(), cards: vec![card(Kind::Album, "a1", "Long Hours")], ..Default::default() },
                ShelfData { title: pages::NOT_HERE.into(), cards: vec![card(Kind::Request, "m2", "Tides")], ..Default::default() },
            ],
            ..Default::default()
        }, 0.);
        let before = ctl.page.borrow().clone();
        let late = test_loop::single_reply(|| ctl.look_for_arrived_albums());
        ctl.navigate(to.clone());
        let view = ctl.ui.global::<ui::View>();
        let (loading, list) = (view.get_loading(), ctl.track_view.borrow().key.clone());
        assert_eq!(loading, matches!(to, Route::Album(_) | Route::Search(_)), "{to:?}");
        late();
        assert_eq!(view.get_loading(), loading, "{to:?} is still what it was");
        assert!(*ctl.page.borrow() == before, "{to:?}: nothing was drawn");
        assert!(ctl.search_whole.borrow().is_none(), "{to:?}: an artist is nothing a search found");
        assert_eq!(ctl.track_view.borrow().key, list, "{to:?}");
        assert!(!ctl.cache.borrow().contains_key(&artist.cache_key()), "{to:?}");
        event_loop.finish();
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn an_album_that_came_in_is_not_drawn_on_a_page_that_is_loading() {
        the_artists_answer_comes_after_going_to(Route::Album("other".into()));
    }

    #[test]
    fn an_album_that_came_in_is_not_drawn_on_the_settings() {
        the_artists_answer_comes_after_going_to(Route::Settings);
    }

    #[test]
    fn an_album_that_came_in_is_not_drawn_on_now_playing() {
        the_artists_answer_comes_after_going_to(Route::NowPlaying);
    }

    #[test]
    fn an_album_that_came_in_is_not_drawn_on_a_search() {
        the_artists_answer_comes_after_going_to(Route::Search("Echo".into()));
    }

    #[test]
    fn an_artist_refresh_never_paints_the_library_only_or_drops_the_outside_shelf() {
        check_refresh(true);
    }

    #[test]
    fn an_old_artist_page_keeps_its_sections_until_the_new_ones_arrive() {
        check_refresh(false);
    }

    fn check_refresh(force: bool) {
        let event_loop = test_loop::take();
        use crate::asks::scene::{Answer, Call, FoundArtist, Mbid};
        const ACACIA: &str = "acac1a00-0000-4000-a000-000000000001";
        let _scene = crate::asks::scene::server(|call| match call {
            Call::Artist { artist_id } if artist_id.as_str() == ACACIA => Answer::Artist {
                artist: FoundArtist { artist_id: Mbid::new(ACACIA).unwrap(), name: crate::asks::scene::text("Acacia"), about: None, picture: None },
                albums: vec![crate::asks::scene::album(9, "New away")],
                beside: Default::default(),
            },
            other => panic!("{other:?}"),
        });
        let server = fake::server(|target, _, stream| {
            let reply = match target.split('?').next().unwrap() {
                "/rest/getArtist" => r#""artist":{"id":"art","name":"Acacia","album":[{"id":"own","name":"Home","artist":"Acacia","artistId":"art"}]}"#,
                "/rest/getArtistInfo2" => r#""artistInfo2":{"biography":"New bio","musicBrainzId":"acac1a00-0000-4000-a000-000000000001"}"#,
                "/rest/getTopSongs" => r#""topSongs":{"song":[{"id":"new","title":"Shade","artistId":"art","artist":"Acacia"}]}"#,
                _ => "",
            };
            fake::ok(stream, reply);
        });
        let folder = std::env::temp_dir().join(config::temp_for(std::path::Path::new("artist-revisit")));
        let ctl = Controller::test_window(Paths::in_dir(&folder));
        ctl.set_test_client(Client::new(&server, "fixture", "fixture"));
        let route = Route::Artist("art".into());
        let data = PageData {
            label: "Artist".into(), title: "Acacia".into(), about: "Old bio".into(),
            tracks_title: "Popular".into(), tracks_route: "artist-songs:art".into(), tracks_action: "All songs".into(),
            songs: vec![Song { id: "old".into(), title: "Leaves".into(), ..Default::default() }],
            shelves: vec![ShelfData {
                title: "Not in your library".into(),
                cards: ["HOME", "Still away"].map(|title| CardData {
                    kind: Kind::Request, title: title.into(), ..Default::default()
                }).to_vec(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let key = route.cache_key();
        ctl.nav.borrow_mut().history.push(HistoryEntry { route: route.clone(), scroll: 0. });
        ctl.remember(&key, Instant::now() - FRESH_FOR, data.clone());
        if force {
            ctl.apply_page(data, 0.);
        }
        ctl.show(route, 0., force, None);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut frames = Vec::new();
        loop {
            let page = ctl.page.borrow();
            let outside = page.shelves.iter().find(|s| s.title == "Not in your library");
            frames.push((page.tracks_title.clone(), page.songs.len(), page.about.clone(), outside.is_some()));
            if page.shelves.iter().any(|s| s.title == "Albums") && let Some(shelf) = outside {
                assert!(!shelf.cards.iter().any(|c| c.title == "HOME"), "the newly owned album still has a plus");
                assert!(shelf.cards.iter().any(|c| c.title == "Still away" || c.title == "New away"));
            }
            if outside.is_some_and(|s| s.cards.iter().any(|c| c.title == "New away")) {
                assert_eq!(page.songs[0].id, "new");
                assert_eq!(page.about, "New bio");
                break;
            }
            drop(page);
            let job = event_loop.jobs.recv_timeout(deadline.saturating_duration_since(Instant::now())).expect("new artist page");
            job();
        }
        event_loop.finish();
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(folder);
        assert!(frames.iter().all(|(title, count, bio, outside)| title == "Popular" && *count > 0 && !bio.is_empty() && *outside), "{frames:?}");
    }

    /// AT1: a track number above 9999 (such as a date prefix like 20241224 on an untagged file)
    /// is not shown as a track number on an album page; plausible track numbers 1..=9999 still are.
    #[test]
    fn an_implausible_track_number_is_not_shown_on_an_album_page() {
        let _loop = test_loop::take();
        let folder = std::env::temp_dir().join(config::temp_for(std::path::Path::new("track-numbers")));
        let ctl = Controller::test_window(Paths::in_dir(&folder));
        let song = |id: &str, track: u32| Song { id: id.into(), title: id.into(), track, ..Default::default() };
        let data = PageData {
            album_numbers: true,
            songs: vec![
                song("s0", 0),
                song("s1", 1),
                song("s9999", 9999),
                song("s10000", 10_000),
                song("sdate", 20_241_224),
            ],
            ..Default::default()
        };
        let shown: Vec<String> = (0..data.songs.len()).map(|i| ctl.track_row_at(&data, i).number.into()).collect();
        ctl.release_test_window();
        let _ = std::fs::remove_dir_all(folder);
        assert_eq!(shown, ["", "1", "9999", "", ""]);
    }

    /// AT1: sorting by album orders songs by `(disc, track)` as a pair rather than
    /// `disc * 1000 + track`, so disc numbers past four million never overflow/wrap and a track
    /// past 1000 stays on its own disc.
    #[test]
    fn sorting_by_album_orders_large_disc_and_track_numbers_as_a_pair() {
        let song = |id: &str, album: &str, disc: u32, track: u32| Song {
            id: id.into(), title: id.into(), album: album.into(), disc_number: disc, track, ..Default::default()
        };
        let songs = vec![
            song("d5m", "Field Notes", 5_000_000, 1),
            song("d1t2", "Field Notes", 1, 2),
            song("dmax", "Field Notes", u32::MAX, 1),
            song("d1t1", "Field Notes", 1, 1),
            song("a_d2t1", "Archive", 2, 1),
            song("a_d1t1005", "Archive", 1, 1005),
        ];
        let mut view = TrackView { sort: 3, ..TrackView::default() };
        view.arrange(&songs, &[]);
        let ordered: Vec<&str> = view.map.iter().map(|&i| songs[i].id.as_str()).collect();
        assert_eq!(ordered, ["a_d1t1005", "a_d2t1", "d1t1", "d1t2", "d5m", "dmax"]);
    }

    /// BT1 (O11 MUST): on the Songs page, sorting by "Date added" (newest first) keeps the page's
    /// own album-day block order rather than reversing same-day ties; a find text narrows it;
    /// the sort button still reports Date added descending; and oldest first is unchanged.
    #[test]
    fn songs_page_sorted_by_date_added_newest_first_keeps_album_order() {
        let _loop = test_loop::take();
        let folder = std::env::temp_dir().join(config::temp_for(std::path::Path::new("songs-date-added")));
        let _ = std::fs::create_dir_all(&folder);
        let ctl = Controller::test_window(Paths::in_dir(&folder));
        let make = |id: &str, album_id: &str, album: &str, disc: u32, track: u32, created: &str| Song {
            id: id.into(),
            title: id.into(),
            album_id: album_id.into(),
            album: album.into(),
            disc_number: disc,
            track,
            created: created.into(),
            ..Default::default()
        };
        let songs = vec![
            make("c11", "al-c", "Copper Rooms", 1, 1, "2026-12-21T12:05:00.001Z"),
            make("c12", "al-c", "Copper Rooms", 1, 2, "2026-12-21T12:05:00.002Z"),
            make("c21", "al-c", "Copper Rooms", 2, 1, "2026-12-21T12:05:00.003Z"),
            make("c22", "al-c", "Copper Rooms", 2, 2, "2026-12-21T12:05:00.004Z"),
            make("g1", "al-g", "Glass Harbour", 1, 1, "2026-12-21T12:05:00.005Z"),
            make("g2", "al-g", "Glass Harbour", 1, 2, "2026-12-21T12:05:00.006Z"),
            make("g3", "al-g", "Glass Harbour", 1, 3, "2026-12-21T12:05:00.007Z"),
        ];
        let client = Client::new("http://127.0.0.1:9", "walker", "made-up");
        crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { songs, ..Default::default() })));
        let page = crate::pages::load(&client, &Route::Songs).unwrap();
        crate::search::set_current(None);
        ctl.nav.borrow_mut().history.push(HistoryEntry { route: Route::Songs, scroll: 0. });
        ctl.apply_page(page, 0.);

        let shown = || ctl.visible_songs().into_iter().map(|song| song.id).collect::<Vec<_>>();
        assert_eq!(shown(), ["g1", "g2", "g3", "c11", "c12", "c21", "c22"]);

        // Date added (starts descending = newest first): keeps the page's own order,
        // and the sort button still reports Date added descending.
        ctl.set_track_sort(SORT_ADDED);
        let view = ctl.ui.global::<ui::View>();
        assert_eq!((view.get_track_sort_index(), view.get_track_sort_descending()), (SORT_ADDED as i32, true));
        assert_eq!(shown(), ["g1", "g2", "g3", "c11", "c12", "c21", "c22"]);
        let via_order = {
            let page = ctl.page.borrow();
            ctl.order_for("songs", &page.songs).into_iter().map(|i| page.songs[i].id.clone()).collect::<Vec<_>>()
        };
        assert_eq!(via_order, ["g1", "g2", "g3", "c11", "c12", "c21", "c22"]);

        // Once more with a find text: narrowed to Copper Rooms, still in album order.
        ctl.set_track_filter("copper");
        assert_eq!(shown(), ["c11", "c12", "c21", "c22"]);
        ctl.set_track_filter("");

        // Guard: oldest first puts an older day before a newer day, keeping same-day ties
        // in the page's own order (unchanged).
        let dated = vec![
            make("old1", "al-old", "Earlier", 1, 1, "2026-12-10T12:05:00.001Z"),
            make("old2", "al-old", "Earlier", 1, 2, "2026-12-10T12:05:00.002Z"),
            make("new1", "al-new", "Later", 1, 1, "2026-12-21T12:05:00.001Z"),
            make("new2", "al-new", "Later", 1, 2, "2026-12-21T12:05:00.002Z"),
        ];
        crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { songs: dated, ..Default::default() })));
        let page2 = crate::pages::load(&client, &Route::Songs).unwrap();
        crate::search::set_current(None);
        ctl.apply_page(page2, 0.);
        ctl.set_track_sort(SORT_ADDED);
        assert_eq!((view.get_track_sort_index(), view.get_track_sort_descending()), (SORT_ADDED as i32, false));
        assert_eq!(shown(), ["old1", "old2", "new1", "new2"]);
        let via_order_old = {
            let page = ctl.page.borrow();
            ctl.order_for("songs", &page.songs).into_iter().map(|i| page.songs[i].id.clone()).collect::<Vec<_>>()
        };
        assert_eq!(via_order_old, ["old1", "old2", "new1", "new2"]);

        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// BA9: on the Songs page, sorting by Artist Z to A reverses artists while keeping each
    /// artist's albums and tracks in forward order (newer album first, tracks 1..n).
    #[test]
    fn songs_page_sorted_by_artist_z_to_a_keeps_albums_in_order() {
        let _loop = test_loop::take();
        let folder = std::env::temp_dir().join(config::temp_for(std::path::Path::new("songs-artist-za")));
        let _ = std::fs::create_dir_all(&folder);
        let ctl = Controller::test_window(Paths::in_dir(&folder));
        let make = |id: &str, artist: &str, album_id: &str, album: &str, track: u32, created: &str| Song {
            id: id.into(),
            title: id.into(),
            artist: artist.into(),
            album_id: album_id.into(),
            album: album.into(),
            disc_number: 1,
            track,
            created: created.into(),
            ..Default::default()
        };
        let songs = vec![
            make("c1", "Alder", "al-c", "Copper Rooms", 1, "2026-12-21T12:05:00.001Z"),
            make("c2", "Alder", "al-c", "Copper Rooms", 2, "2026-12-21T12:05:00.002Z"),
            make("g1", "Alder", "al-g", "Glass Harbour", 1, "2026-12-21T12:05:00.003Z"),
            make("g2", "Alder", "al-g", "Glass Harbour", 2, "2026-12-21T12:05:00.004Z"),
            make("p1", "Birch", "al-p", "Pine", 1, "2026-12-21T12:05:00.005Z"),
            make("p2", "Birch", "al-p", "Pine", 2, "2026-12-21T12:05:00.006Z"),
        ];
        let client = Client::new("http://127.0.0.1:9", "walker", "made-up");
        crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { songs, ..Default::default() })));
        let page = crate::pages::load(&client, &Route::Songs).unwrap();
        crate::search::set_current(None);
        ctl.nav.borrow_mut().history.push(HistoryEntry { route: Route::Songs, scroll: 0. });
        ctl.apply_page(page, 0.);

        let shown = || ctl.visible_songs().into_iter().map(|song| song.id).collect::<Vec<_>>();
        let via_order = || {
            let page = ctl.page.borrow();
            ctl.order_for("songs", &page.songs).into_iter().map(|i| page.songs[i].id.clone()).collect::<Vec<_>>()
        };

        // Artist A to Z: Alder (Glass Harbour 1..2, Copper Rooms 1..2), then Birch (Pine 1..2).
        ctl.set_track_sort(2);
        assert_eq!(shown(), ["g1", "g2", "c1", "c2", "p1", "p2"]);
        // Artist Z to A: Birch before Alder, and every album stays forward 1..n (newer first).
        ctl.set_track_sort(2);
        assert_eq!(shown(), ["p1", "p2", "g1", "g2", "c1", "c2"]);
        assert_eq!(via_order(), ["p1", "p2", "g1", "g2", "c1", "c2"]);

        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// BA9 (same shape): on the Songs page, sorting by Album Z to A reverses albums while keeping
    /// each album's tracks forward in `album_place()` order; Title Z to A and Duration longest
    /// first keep ties forward too; playlists still reverse ties as before.
    #[test]
    fn songs_page_sorted_by_album_z_to_a_keeps_tracks_in_album_order() {
        let _loop = test_loop::take();
        let folder = std::env::temp_dir().join(config::temp_for(std::path::Path::new("songs-album-za")));
        let _ = std::fs::create_dir_all(&folder);
        let ctl = Controller::test_window(Paths::in_dir(&folder));
        let make = |id: &str, title: &str, album_id: &str, album: &str, disc: u32, track: u32, duration: u32, created: &str| Song {
            id: id.into(),
            title: title.into(),
            album_id: album_id.into(),
            album: album.into(),
            disc_number: disc,
            track,
            duration,
            created: created.into(),
            ..Default::default()
        };
        let songs = vec![
            make("c11", "Echo", "al-c", "Copper Rooms", 1, 1, 200, "2026-12-21T12:05:00.001Z"),
            make("c12", "Drift", "al-c", "Copper Rooms", 1, 2, 200, "2026-12-21T12:05:00.002Z"),
            make("c21", "Echo", "al-c", "Copper Rooms", 2, 1, 180, "2026-12-21T12:05:00.003Z"),
            make("g1", "Moss", "al-g", "Glass Harbour", 1, 1, 200, "2026-12-21T12:05:00.004Z"),
            make("g2", "Echo", "al-g", "Glass Harbour", 1, 2, 300, "2026-12-21T12:05:00.005Z"),
        ];
        let client = Client::new("http://127.0.0.1:9", "walker", "made-up");
        crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { songs, ..Default::default() })));
        let page = crate::pages::load(&client, &Route::Songs).unwrap();
        crate::search::set_current(None);
        ctl.nav.borrow_mut().history.push(HistoryEntry { route: Route::Songs, scroll: 0. });
        ctl.apply_page(page, 0.);

        let shown = || ctl.visible_songs().into_iter().map(|song| song.id).collect::<Vec<_>>();
        let via_order = || {
            let page = ctl.page.borrow();
            ctl.order_for("songs", &page.songs).into_iter().map(|i| page.songs[i].id.clone()).collect::<Vec<_>>()
        };

        // Album A to Z, then Album Z to A: Glass Harbour before Copper Rooms, tracks forward.
        ctl.set_track_sort(3);
        assert_eq!(shown(), ["c11", "c12", "c21", "g1", "g2"]);
        ctl.set_track_sort(3);
        assert_eq!(shown(), ["g1", "g2", "c11", "c12", "c21"]);
        assert_eq!(via_order(), ["g1", "g2", "c11", "c12", "c21"]);

        // Title Z to A: ties ("Echo") stay in Songs' forward own order (g2, c11, c21).
        ctl.set_track_sort(1);
        ctl.set_track_sort(1);
        assert_eq!(shown(), ["g1", "g2", "c11", "c21", "c12"]);

        // Duration longest first: ties (200 s) stay in Songs' forward own order (g1, c11, c12).
        ctl.set_track_sort(4);
        ctl.set_track_sort(4);
        assert_eq!(shown(), ["g2", "g1", "c11", "c12", "c21"]);

        // Guard: playlist arrange still reverses ties on Date added descending (unchanged).
        let playlist_songs = vec![
            Song { id: "first".into(), ..Default::default() },
            Song { id: "second".into(), ..Default::default() },
        ];
        let mut playlist_view = TrackView { key: "playlist:p".into(), sort: SORT_ADDED, descending: true, ..Default::default() };
        playlist_view.arrange(&playlist_songs, &[100, 100]);
        assert_eq!(playlist_view.map, [1, 0]);

        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// BA10: on an artist's "All songs" page (`artist-songs:<id>`) sorted by Date added,
    /// `order_for` uses the same creation dates as the page so a queue started there stays in the
    /// shown order when the list changes.
    #[test]
    fn artist_all_songs_order_for_matches_shown_rows_when_sorted_by_date_added() {
        let _loop = test_loop::take();
        let folder = std::env::temp_dir().join(config::temp_for(std::path::Path::new("artist-songs-order-for")));
        let _ = std::fs::create_dir_all(&folder);
        let ctl = Controller::test_window(Paths::in_dir(&folder));
        let make = |id: &str, title: &str, created: &str| Song {
            id: id.into(),
            title: title.into(),
            artist: "Alder".into(),
            artist_id: "art-1".into(),
            album: "Notes".into(),
            album_id: "al-1".into(),
            created: created.into(),
            ..Default::default()
        };
        let library = crate::search::Library {
            artists: vec![crate::pages::CardData {
                kind: crate::pages::Kind::Artist,
                id: "art-1".into(),
                title: "Alder".into(),
                ..Default::default()
            }],
            songs: vec![
                make("acorn", "Acorn", "2026-12-10T12:05:00Z"),
                make("birch", "Birch", "2026-12-21T12:05:00Z"),
                make("cedar", "Cedar", "2026-12-15T12:05:00Z"),
            ],
            ..Default::default()
        };
        let client = Client::new("http://127.0.0.1:9", "walker", "made-up");
        client.set_offline(true);
        let route = Route::ArtistSongs("art-1".into());
        crate::search::set_current(Some(crate::search::Index::new(library)));
        let page = crate::pages::load(&client, &route).unwrap();
        crate::search::set_current(None);
        ctl.nav.borrow_mut().history.push(HistoryEntry { route, scroll: 0. });
        ctl.apply_page(page, 0.);

        let shown = || ctl.visible_songs().into_iter().map(|song| song.id).collect::<Vec<_>>();
        let via_order = || {
            let page = ctl.page.borrow();
            ctl.order_for("artist-songs:art-1", &page.songs)
                .into_iter()
                .map(|i| page.songs[i].id.clone())
                .collect::<Vec<_>>()
        };

        // Date added (newest first): Birch (21 Dec), Cedar (15 Dec), Acorn (10 Dec).
        ctl.set_track_sort(SORT_ADDED);
        assert_eq!(shown(), ["birch", "cedar", "acorn"]);
        assert_eq!(via_order(), shown());

        // Flip to Date added (oldest first): Acorn (10 Dec), Cedar (15 Dec), Birch (21 Dec).
        ctl.set_track_sort(SORT_ADDED);
        assert_eq!(shown(), ["acorn", "cedar", "birch"]);
        assert_eq!(via_order(), shown());

        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// ALL-SONGS-ZA (case 15): on an artist's "All songs" page (`artist-songs:<id>`), descending
    /// Album, Artist, Title, and Duration sorts reverse only the chosen key so tracks within each
    /// album and ties stay forward, and `order_for` matches the rows shown. Playlists, Liked
    /// songs, and Downloads keep their existing tie reversal untouched.
    #[test]
    fn artist_all_songs_descending_sorts_keep_albums_and_ties_forward() {
        let _loop = test_loop::take();
        let folder = std::env::temp_dir().join(config::temp_for(std::path::Path::new("artist-songs-za")));
        let _ = std::fs::create_dir_all(&folder);
        let ctl = Controller::test_window(Paths::in_dir(&folder));
        let make = |id: &str, title: &str, artist: &str, artist_id: &str, album_id: &str, album: &str, disc: u32, track: u32, duration: u32| Song {
            id: id.into(),
            title: title.into(),
            artist: artist.into(),
            artist_id: artist_id.into(),
            album_id: album_id.into(),
            album: album.into(),
            disc_number: disc,
            track,
            duration,
            ..Default::default()
        };
        let mut g2 = make("g2", "Echo", "Birch feat. Alder", "art-2", "al-g", "Glass Harbour", 1, 2, 300);
        g2.artists = vec![
            nexus_core::model::Credit { id: "art-2".into(), name: "Birch".into(), ..Default::default() },
            nexus_core::model::Credit { id: "art-1".into(), name: "Alder".into(), ..Default::default() },
        ];
        let library = crate::search::Library {
            artists: vec![crate::pages::CardData {
                kind: crate::pages::Kind::Artist,
                id: "art-1".into(),
                title: "Alder".into(),
                ..Default::default()
            }],
            songs: vec![
                make("c11", "Echo", "Alder", "art-1", "al-c", "Copper Rooms", 1, 1, 200),
                make("c12", "Drift", "Alder", "art-1", "al-c", "Copper Rooms", 1, 2, 200),
                make("c21", "Echo", "Alder", "art-1", "al-c", "Copper Rooms", 2, 1, 180),
                make("g1", "Moss", "Alder", "art-1", "al-g", "Glass Harbour", 1, 1, 200),
                g2,
            ],
            ..Default::default()
        };
        let client = Client::new("http://127.0.0.1:9", "walker", "made-up");
        client.set_offline(true);
        let route = Route::ArtistSongs("art-1".into());
        crate::search::set_current(Some(crate::search::Index::new(library)));
        let page = crate::pages::load(&client, &route).unwrap();
        crate::search::set_current(None);
        ctl.nav.borrow_mut().history.push(HistoryEntry { route, scroll: 0. });
        ctl.apply_page(page, 0.);

        let shown = || ctl.visible_songs().into_iter().map(|song| song.id).collect::<Vec<_>>();
        let via_order = || {
            let page = ctl.page.borrow();
            ctl.order_for("artist-songs:art-1", &page.songs)
                .into_iter()
                .map(|i| page.songs[i].id.clone())
                .collect::<Vec<_>>()
        };

        // Own A-to-Z order.
        assert_eq!(shown(), ["c12", "c11", "c21", "g2", "g1"]);

        // Album A to Z, then Album Z to A: Glass Harbour before Copper Rooms, tracks forward 1..n.
        ctl.set_track_sort(3);
        assert_eq!(shown(), ["c11", "c12", "c21", "g1", "g2"]);
        ctl.set_track_sort(3);
        assert_eq!(shown(), ["g1", "g2", "c11", "c12", "c21"]);
        assert_eq!(via_order(), ["g1", "g2", "c11", "c12", "c21"]);

        // Artist Z to A: Birch feat. Alder before Alder, Alder ties stay in forward own order.
        ctl.set_track_sort(2);
        ctl.set_track_sort(2);
        assert_eq!(shown(), ["g2", "c12", "c11", "c21", "g1"]);
        assert_eq!(via_order(), ["g2", "c12", "c11", "c21", "g1"]);

        // Title Z to A: Moss, Echo ties in forward own order (c11, c21, g2), Drift.
        ctl.set_track_sort(1);
        ctl.set_track_sort(1);
        assert_eq!(shown(), ["g1", "c11", "c21", "g2", "c12"]);
        assert_eq!(via_order(), ["g1", "c11", "c21", "g2", "c12"]);

        // Duration longest first: 300 s, 200 s ties in forward own order (c12, c11, g1), 180 s.
        ctl.set_track_sort(4);
        ctl.set_track_sort(4);
        assert_eq!(shown(), ["g2", "c12", "c11", "g1", "c21"]);
        assert_eq!(via_order(), ["g2", "c12", "c11", "g1", "c21"]);

        // Guards: Date added desc keeps its reversal on playlists, Liked songs, and Downloads;
        // Album desc keeps tracks forward on all three (WIN-ALBUM-ZA / WIN-DOWNLOADS-ZA).
        let pair = vec![
            Song { id: "first".into(), album: "Same".into(), disc_number: 1, track: 1, ..Default::default() },
            Song { id: "second".into(), album: "Same".into(), disc_number: 1, track: 2, ..Default::default() },
        ];
        for key in ["playlist:p", "liked", "downloads"] {
            let mut by_added = TrackView { key: key.into(), sort: SORT_ADDED, descending: true, ..Default::default() };
            by_added.arrange(&pair, &[100, 100]);
            assert_eq!(by_added.map, [1, 0], "{key} Date added desc");
            let mut by_album = TrackView { key: key.into(), sort: 3, descending: true, ..Default::default() };
            by_album.arrange(&pair, &[]);
            assert_eq!(by_album.map, [0, 1], "{key} Album desc");
        }

        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// ALL-SONGS-ZA holding test (case 15, Date added): on an artist's "All songs" page sorted by
    /// Date added newest first, songs added on the same day stay in forward A-to-Z order (not
    /// reversed Z-to-A) through both `visible_songs()` and `order_for("artist-songs:...")`.
    #[test]
    fn artist_all_songs_date_added_newest_first_keeps_same_day_ties_a_to_z() {
        let _loop = test_loop::take();
        let folder = std::env::temp_dir().join(config::temp_for(std::path::Path::new("artist-songs-added-ties")));
        let _ = std::fs::create_dir_all(&folder);
        let ctl = Controller::test_window(Paths::in_dir(&folder));
        let make = |id: &str, title: &str, created: &str| Song {
            id: id.into(),
            title: title.into(),
            artist: "Alder".into(),
            artist_id: "art-1".into(),
            album: "Notes".into(),
            album_id: "al-1".into(),
            created: created.into(),
            ..Default::default()
        };
        let library = crate::search::Library {
            artists: vec![crate::pages::CardData {
                kind: crate::pages::Kind::Artist,
                id: "art-1".into(),
                title: "Alder".into(),
                ..Default::default()
            }],
            songs: vec![
                make("acorn", "Acorn", "2026-12-10T12:05:00.001Z"),
                make("dogwood", "Dogwood", "2026-12-10T12:05:00.002Z"),
                make("birch", "Birch", "2026-12-21T12:05:00.001Z"),
                make("cedar", "Cedar", "2026-12-21T12:05:00.002Z"),
            ],
            ..Default::default()
        };
        let client = Client::new("http://127.0.0.1:9", "walker", "made-up");
        client.set_offline(true);
        let route = Route::ArtistSongs("art-1".into());
        crate::search::set_current(Some(crate::search::Index::new(library)));
        let page = crate::pages::load(&client, &route).unwrap();
        crate::search::set_current(None);
        ctl.nav.borrow_mut().history.push(HistoryEntry { route, scroll: 0. });
        ctl.apply_page(page, 0.);

        let shown = || ctl.visible_songs().into_iter().map(|song| song.id).collect::<Vec<_>>();
        let via_order = || {
            let page = ctl.page.borrow();
            ctl.order_for("artist-songs:art-1", &page.songs)
                .into_iter()
                .map(|i| page.songs[i].id.clone())
                .collect::<Vec<_>>()
        };

        // Date added newest first: 21 Dec (Birch, Cedar A-to-Z), then 10 Dec (Acorn, Dogwood A-to-Z).
        ctl.set_track_sort(SORT_ADDED);
        assert_eq!(shown(), ["birch", "cedar", "acorn", "dogwood"]);
        assert_eq!(via_order(), ["birch", "cedar", "acorn", "dogwood"]);

        // Guard: Date added oldest first keeps same-day ties A-to-Z as well.
        ctl.set_track_sort(SORT_ADDED);
        assert_eq!(shown(), ["acorn", "dogwood", "birch", "cedar"]);
        assert_eq!(via_order(), ["acorn", "dogwood", "birch", "cedar"]);

        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// WIN-ALBUM-ZA: on Liked songs and playlists, Album Z to A reverses the order of albums while
    /// keeping each album's own tracks forward (disc, track; unnumbered tracks first, ties in list
    /// order), Artist Z to A reverses artists while keeping each artist's songs forward, Date
    /// added descending keeps its reversal (last added on top), and Play from a row queues the
    /// exact order drawn (matching `order_for` / `playlist_order`).
    #[test]
    fn liked_and_playlist_album_and_artist_z_to_a_keep_tracks_forward_and_queue_as_drawn() {
        let _loop = test_loop::take();
        let folder = std::env::temp_dir().join(config::temp_for(std::path::Path::new("win-album-za")));
        let _ = std::fs::create_dir_all(&folder);
        let ctl = Controller::test_window(Paths::in_dir(&folder));
        let client = Client::new("http://127.0.0.1:9", "walker", "made-up");
        client.set_offline(true);
        ctl.set_test_client(client);

        let make = |id: &str, artist: &str, album: &str, disc: u32, track: u32| Song {
            id: id.into(),
            title: id.into(),
            artist: artist.into(),
            album: album.into(),
            disc_number: disc,
            track,
            size: 1_000,
            starred: Some("2026-12-01T10:00:00Z".into()),
            ..Default::default()
        };
        // Two albums by Alder ("Copper" with 2 discs, "Amber" with an unnumbered track) and one
        // album by Birch ("Glass"), listed interleaved in custom order.
        let songs = vec![
            make("c2", "Alder", "Copper", 1, 2),
            make("g1", "Birch", "Glass", 1, 1),
            make("a1", "Alder", "Amber", 1, 1),
            make("c1", "Alder", "Copper", 1, 1),
            make("a2", "Alder", "Amber", 1, 2),
            make("g2", "Birch", "Glass", 1, 2),
            make("c3", "Alder", "Copper", 2, 1),
            make("a0", "Alder", "Amber", 0, 0),
        ];

        for (route, key, page) in [
            (
                Route::Playlist("p".into()),
                "playlist:p",
                PageData {
                    label: "Playlist".into(),
                    title: "Road".into(),
                    context: "Road".into(),
                    playlist: Some(crate::subsonic::Playlist { id: "p".into(), name: "Road".into(), ..Default::default() }),
                    songs: songs.clone(),
                    ..Default::default()
                },
            ),
            (
                Route::Liked,
                "liked",
                PageData {
                    label: "Liked songs".into(),
                    title: "Liked songs".into(),
                    context: "Liked songs".into(),
                    liked_songs: true,
                    songs: songs.clone(),
                    ..Default::default()
                },
            ),
        ] {
            ctl.nav.borrow_mut().history = vec![HistoryEntry { route, scroll: 0. }];
            ctl.nav.borrow_mut().index = 0;
            ctl.apply_page(page, 0.);

            let shown = || ctl.visible_songs().into_iter().map(|song| song.id).collect::<Vec<_>>();
            let via_order = || {
                let page = ctl.page.borrow();
                ctl.order_for(key, &page.songs)
                    .into_iter()
                    .map(|i| page.songs[i].id.clone())
                    .collect::<Vec<_>>()
            };

            // Album A to Z, then Album Z to A: Glass -> Copper -> Amber, each album forward 1..n.
            ctl.set_track_sort(3);
            assert_eq!(shown(), ["a0", "a1", "a2", "c1", "c2", "c3", "g1", "g2"], "{key} Album A-Z");
            ctl.set_track_sort(3);
            let album_za = ["g1", "g2", "c1", "c2", "c3", "a0", "a1", "a2"];
            assert_eq!(shown(), album_za, "{key} Album Z-A must keep tracks forward");
            assert_eq!(via_order(), album_za, "{key} order_for Album Z-A must match drawn order");

            // Play from the second album's first row ("c1", row 2): queue follows drawn order.
            ctl.play_page_track(2);
            let (queued, current) = {
                let pb = ctl.playback.borrow();
                let upcoming: Vec<String> = pb.order.iter().skip(pb.cursor).map(|&i| pb.queue[i].id.clone()).collect();
                (upcoming, pb.current().map(|song| song.id.clone()).unwrap_or_default())
            };
            assert_eq!(current, "c1", "{key} clicked row starts at Copper track 1");
            assert_eq!(queued, ["c1", "c2", "c3", "a0", "a1", "a2"], "{key} queue follows drawn Album Z-A order");

            // Artist A to Z, then Artist Z to A: Birch before Alder, each artist's songs forward.
            ctl.set_track_sort(2);
            ctl.set_track_sort(2);
            let artist_za = ["g1", "g2", "c2", "a1", "c1", "a2", "c3", "a0"];
            assert_eq!(shown(), artist_za, "{key} Artist Z-A must keep each artist's songs forward");
            assert_eq!(via_order(), artist_za, "{key} order_for Artist Z-A must match drawn order");

            // Guard: Date added descending still reverses ties (last one added stays on top).
            let pair = vec![
                Song { id: "first".into(), ..Default::default() },
                Song { id: "second".into(), ..Default::default() },
            ];
            let mut by_added = TrackView { key: key.into(), sort: SORT_ADDED, descending: true, ..Default::default() };
            by_added.arrange(&pair, &[100, 100]);
            assert_eq!(by_added.map, [1, 0], "{key} Date added desc keeps reversal");
        }

        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// WIN-DOWNLOADS-ZA: on Downloads (`downloads`) and all mixes (`mix:*`, both own rule mixes
    /// and Made-for-you mixes), Album Z to A reverses albums while keeping each album's own tracks
    /// forward (disc, track; unnumbered tracks first, ties in list order), Artist Z to A reverses
    /// artists while keeping each artist's songs forward, Play from the page and double-clicking a
    /// row queue the exact drawn order (matching `order_for` on Downloads), and Date added, Title,
    /// Duration and unsorted stay unchanged.
    #[test]
    fn downloads_and_mixes_album_and_artist_z_to_a_keep_tracks_forward_and_queue_as_drawn() {
        let _loop = test_loop::take();
        let folder = std::env::temp_dir().join(config::temp_for(std::path::Path::new("win-downloads-za")));
        let _ = std::fs::create_dir_all(&folder);
        let ctl = Controller::test_window(Paths::in_dir(&folder));
        let client = Client::new("http://127.0.0.1:9", "walker", "made-up");
        client.set_offline(true);
        ctl.set_test_client(client);

        let make = |id: &str, artist: &str, album: &str, disc: u32, track: u32| Song {
            id: id.into(),
            title: id.into(),
            artist: artist.into(),
            album: album.into(),
            disc_number: disc,
            track,
            size: 1_000,
            duration: 200,
            ..Default::default()
        };
        // Two albums by Alder ("Copper" with 2 discs, "Amber" with an unnumbered track) and one
        // album by Birch ("Glass"), listed interleaved in default order.
        let songs = vec![
            make("c2", "Alder", "Copper", 1, 2),
            make("g1", "Birch", "Glass", 1, 1),
            make("a1", "Alder", "Amber", 1, 1),
            make("c1", "Alder", "Copper", 1, 1),
            make("a2", "Alder", "Amber", 1, 2),
            make("g2", "Birch", "Glass", 1, 2),
            make("c3", "Alder", "Copper", 2, 1),
            make("a0", "Alder", "Amber", 0, 0),
        ];
        let default_order = ["c2", "g1", "a1", "c1", "a2", "g2", "c3", "a0"];
        let album_az = ["a0", "a1", "a2", "c1", "c2", "c3", "g1", "g2"];
        let album_za = ["g1", "g2", "c1", "c2", "c3", "a0", "a1", "a2"];
        let downloads_artist_za = ["g1", "g2", "a0", "a1", "a2", "c1", "c2", "c3"];
        let mix_artist_za = ["g1", "g2", "c2", "a1", "c1", "a2", "c3", "a0"];

        let queue_ids = || -> (Vec<String>, String) {
            let pb = ctl.playback.borrow();
            let upcoming: Vec<String> = pb.order.iter().skip(pb.cursor).map(|&i| pb.queue[i].id.clone()).collect();
            (upcoming, pb.current().map(|song| song.id.clone()).unwrap_or_default())
        };

        for (route, key, saved_sort, page) in [
            (
                Route::Downloads,
                "downloads",
                true,
                PageData {
                    label: "Offline".into(),
                    title: "Downloads".into(),
                    context: "Downloads".into(),
                    can_play: true,
                    show_album: true,
                    songs: songs.clone(),
                    ..Default::default()
                },
            ),
            (
                Route::Mix("rule:1".into()),
                "mix:rule:1",
                false,
                PageData {
                    label: "Made for you".into(),
                    title: "Night drive".into(),
                    context: "Night drive".into(),
                    can_play: true,
                    show_album: true,
                    songs: songs.clone(),
                    ..Default::default()
                },
            ),
            (
                Route::Mix("on-repeat".into()),
                "mix:on-repeat",
                false,
                PageData {
                    label: "Made for you".into(),
                    title: "On repeat".into(),
                    context: "On repeat".into(),
                    can_play: true,
                    show_album: true,
                    songs: songs.clone(),
                    ..Default::default()
                },
            ),
        ] {
            ctl.nav.borrow_mut().history = vec![HistoryEntry { route, scroll: 0. }];
            ctl.nav.borrow_mut().index = 0;
            ctl.apply_page(page, 0.);

            let shown = || ctl.visible_songs().into_iter().map(|song| song.id).collect::<Vec<_>>();
            let via_order = || {
                let page = ctl.page.borrow();
                ctl.order_for(key, &page.songs)
                    .into_iter()
                    .map(|i| page.songs[i].id.clone())
                    .collect::<Vec<_>>()
            };

            // Unsorted default order stays untouched.
            assert_eq!(shown(), default_order, "{key} unsorted default order");

            // Album A to Z, then Album Z to A (column header click on mixes, Sort menu on Downloads).
            if saved_sort {
                ctl.set_track_sort(3);
            } else {
                ctl.cycle_track_sort(3);
            }
            assert_eq!(shown(), album_az, "{key} Album A-Z");
            if saved_sort {
                ctl.set_track_sort(3);
            } else {
                ctl.cycle_track_sort(3);
            }
            assert_eq!(shown(), album_za, "{key} Album Z-A must keep tracks forward");
            if saved_sort {
                assert_eq!(via_order(), album_za, "{key} order_for Album Z-A must match drawn order");
            }

            // Play from the page queues the exact drawn Album Z-A order.
            ctl.playback.borrow_mut().source.clear();
            ctl.play_page(true);
            let (queued, current) = queue_ids();
            assert_eq!(current, "g1", "{key} Play from page starts at first shown row");
            assert_eq!(queued, album_za, "{key} Play from page queues drawn Album Z-A order");

            // Double-clicking the second album's first row ("c1", row 2) queues from there in drawn order.
            ctl.play_page_track(2);
            let (queued, current) = queue_ids();
            assert_eq!(current, "c1", "{key} clicked row starts at Copper track 1");
            assert_eq!(queued, ["c1", "c2", "c3", "a0", "a1", "a2"], "{key} clicked row queues drawn Album Z-A order");

            // On mixes, a third Album header click returns to unsorted default order.
            if !saved_sort {
                ctl.cycle_track_sort(3);
                assert_eq!(shown(), default_order, "{key} third Album header click returns to default order");
            }

            // Artist A to Z, then Artist Z to A: Birch before Alder; Downloads orders each
            // artist's songs by album and forward track, while mixes keep their own list order.
            let artist_za = if key == "downloads" { downloads_artist_za } else { mix_artist_za };
            ctl.set_track_sort(2);
            ctl.set_track_sort(2);
            assert_eq!(shown(), artist_za, "{key} Artist Z-A must keep each artist's songs forward");
            if saved_sort {
                assert_eq!(via_order(), artist_za, "{key} order_for Artist Z-A must match drawn order");
            }
            ctl.playback.borrow_mut().source.clear();
            ctl.play_page(true);
            let (queued, current) = queue_ids();
            assert_eq!(current, "g1", "{key} Play from page Artist Z-A starts at Birch track 1");
            assert_eq!(queued, artist_za, "{key} Play from page queues drawn Artist Z-A order");

            // Guards: Date added desc, Title Z-A, Duration longest first, and unsorted stay as before.
            let pair = vec![
                Song { id: "first".into(), title: "Echo".into(), artist: "Alder".into(), album: "Same".into(), disc_number: 1, track: 1, duration: 200, ..Default::default() },
                Song { id: "second".into(), title: "Echo".into(), artist: "Alder".into(), album: "Same".into(), disc_number: 1, track: 2, duration: 200, ..Default::default() },
            ];
            let mut by_added = TrackView { key: key.into(), sort: SORT_ADDED, descending: true, ..Default::default() };
            by_added.arrange(&pair, &[100, 100]);
            assert_eq!(by_added.map, [1, 0], "{key} Date added desc keeps reversal");
            let mut by_title = TrackView { key: key.into(), sort: 1, descending: true, ..Default::default() };
            by_title.arrange(&pair, &[]);
            assert_eq!(by_title.map, [1, 0], "{key} Title desc keeps reversal");
            let mut by_duration = TrackView { key: key.into(), sort: 4, descending: true, ..Default::default() };
            by_duration.arrange(&pair, &[]);
            assert_eq!(by_duration.map, [1, 0], "{key} Duration desc keeps reversal");
            let mut unsorted = TrackView { key: key.into(), sort: 0, descending: false, ..Default::default() };
            unsorted.arrange(&pair, &[]);
            assert_eq!(unsorted.map, [0, 1], "{key} unsorted keeps list order");
        }

        // Downloads' real page order is newest first (so a downloaded album stands last track
        // first): Artist A to Z and Artist Z to A must both put each album forward, track 1 up.
        let newest_first = vec![
            make("c3", "Alder", "Copper", 2, 1),
            make("c2", "Alder", "Copper", 1, 2),
            make("c1", "Alder", "Copper", 1, 1),
            make("g2", "Birch", "Glass", 1, 2),
            make("g1", "Birch", "Glass", 1, 1),
        ];
        ctl.nav.borrow_mut().history = vec![HistoryEntry { route: Route::Downloads, scroll: 0. }];
        ctl.nav.borrow_mut().index = 0;
        ctl.apply_page(
            PageData {
                label: "Offline".into(),
                title: "Downloads".into(),
                context: "Downloads".into(),
                can_play: true,
                show_album: true,
                songs: newest_first,
                ..Default::default()
            },
            0.,
        );
        let shown = || ctl.visible_songs().into_iter().map(|song| song.id).collect::<Vec<_>>();
        let via_order = || {
            let page = ctl.page.borrow();
            ctl.order_for("downloads", &page.songs)
                .into_iter()
                .map(|i| page.songs[i].id.clone())
                .collect::<Vec<_>>()
        };
        ctl.set_track_sort(0);
        assert_eq!(shown(), ["c3", "c2", "c1", "g2", "g1"], "downloads unsorted stays newest first");
        ctl.set_track_sort(2);
        assert_eq!(shown(), ["c1", "c2", "c3", "g1", "g2"], "downloads Artist A-Z puts albums forward");
        assert_eq!(via_order(), ["c1", "c2", "c3", "g1", "g2"], "downloads order_for Artist A-Z");
        ctl.set_track_sort(2);
        assert_eq!(shown(), ["g1", "g2", "c1", "c2", "c3"], "downloads Artist Z-A puts albums forward");
        assert_eq!(via_order(), ["g1", "g2", "c1", "c2", "c3"], "downloads order_for Artist Z-A");
        ctl.playback.borrow_mut().source.clear();
        ctl.play_page(true);
        let (queued, current) = queue_ids();
        assert_eq!(current, "g1", "downloads newest-first Artist Z-A Play starts at Glass track 1");
        assert_eq!(queued, ["g1", "g2", "c1", "c2", "c3"], "downloads newest-first Artist Z-A queues forward");

        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&folder);
    }
}

