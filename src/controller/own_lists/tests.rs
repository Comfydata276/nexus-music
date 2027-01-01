//! C59 on Windows: Liked songs and a playlist kept up to date on screen, against a stand-in
//! music server whose answers can be held and let go one by one. Each surface ends in one of
//! the app's own functions, and these call those: the player bar, the mini player and the
//! taskbar's LIKE call `toggle_current_star`; a row's heart `toggle_song_star`; a menu
//! `open_track_menu` or `open_menu` and then `menu_activated`; Ctrl+R `refresh`; the window
//! coming to the front `came_to_front`; the check's timer `own_list_tick`; hover `prefetch`.
//!
//! The closing round's tests (named `c59_closing_…`) hold and release the real callbacks in the
//! orders the reader named; each fails on 3871d3b.
//!
//! Part A2's tests (named `c59_a2_…`) do the same for the replay of b72f739. A restart is
//! `Rig::restart`: what the app's end does (Quit, the end of `main`, a Windows session end: each
//! calls `likes_exit` and `write_lists_now`), then a new window over the same folder, signed in
//! as the same person.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::*;
use crate::actions::Target;
use crate::subsonic::{Client, fake};

/// How a held request is let go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Release {
    /// Answered as the server would (a reading as it stood when the request came in; a write
    /// carried out now).
    Answer,
    /// The server says no, with this error code; nothing is changed.
    Refuse(i64),
    /// Something else answers in the server's place (a proxy's error page): whether it was
    /// done is not known. Nothing is changed.
    Garbage,
    /// As `Garbage`, but the write was carried out first.
    DoneThenGarbage,
    /// Closes the connection without answering (network error).
    Close,
}

struct Held {
    path: String,
    release: Option<Release>,
}

/// The stand-in music server's lists, as another device would change them.
#[derive(Default)]
struct Library {
    liked: Vec<String>,
    /// Another account's ("other") liked songs.
    other_liked: Vec<String>,
    playlist: Vec<String>,
    /// Songs of it that aren't in the library (yet): the list of playlists counts them, the
    /// playlist itself leaves them out.
    missing: usize,
    /// Optional second playlist ("q") for multi-playlist hint tests (C72 F4).
    second_playlist: Option<(String, Vec<String>)>,
    /// Optional `changed` stamps on "p" and "q" (WIN-FIX-10).
    changed: String,
    second_changed: String,
    /// Optional third playlist ("r"), listed after the other two.
    third_playlist: Option<(String, Vec<String>)>,
    /// The songs of the album "a".
    album: Vec<String>,
    /// Popular songs returned by `/rest/getTopSongs`.
    top_songs: Vec<String>,
    /// Similar songs returned by `/rest/getSimilarSongs`.
    similar: Vec<String>,
    /// The picture `/rest/getSong` names for a song, by its id (none: it names no picture).
    covers: HashMap<String, String>,
    name: String,
    deleted: bool,
    /// Requests by path ("/rest/getStarred2"), counted.
    asked: HashMap<String, usize>,
    /// The next requests to these paths are held (how many; `usize::MAX`: all, until stopped).
    hold: HashMap<String, usize>,
    held: Vec<Held>,
    /// Every request to these paths is refused with this code, until taken out.
    refuse: HashMap<String, i64>,
    /// The playlist whose every reading ends without an answer, as one too big to be made in time
    /// (or more than one, as "p,q").
    lost: Option<String>,
}

fn title(id: &str) -> String {
    let mut title = id.to_string();
    title[..1].make_ascii_uppercase();
    title
}

/// Songs as the server lists them; `liked` ones carry the date they were liked.
fn entries(ids: &[String], liked: bool) -> String {
    let starred = if liked { r#","starred":"2026-12-01T09:00:00Z""# } else { "" };
    ids.iter().map(|id| format!(r#"{{"id":"{id}","title":"{}","artist":"Wren"{starred}}}"#, title(id))).collect::<Vec<_>>().join(",")
}

fn params<'a>(query: &'a str, name: &str) -> Vec<&'a str> {
    query.split('&').filter_map(|pair| pair.strip_prefix(name).and_then(|rest| rest.strip_prefix('='))).collect()
}

enum Reply {
    Ok(String),
    Fail(i64),
}

impl Library {
    /// A reading's answer, as the server stands now (None: not a reading).
    fn read(&self, path: &str, query: &str) -> Option<Reply> {
        let other = params(query, "u").contains(&"other");
        let id = params(query, "id").first().copied().unwrap_or_default().replace("%3A", ":");
        let id = id.as_str();
        let stamp = |value: &str| if value.is_empty() { String::new() } else { format!(r#","changed":"{value}""#) };
        Some(match path {
            "/rest/getStarred2" => {
                let liked = if other { &self.other_liked } else { &self.liked };
                Reply::Ok(format!(r#""starred2":{{"song":[{}]}}"#, entries(liked, true)))
            }
            "/rest/getPlaylist" if id == "q" && self.second_playlist.is_some() => {
                let (name, songs) = self.second_playlist.as_ref().unwrap();
                Reply::Ok(format!(
                    r#""playlist":{{"id":"q","name":"{name}","songCount":{}{},"entry":[{}]}}"#,
                    songs.len(),
                    stamp(&self.second_changed),
                    songs.iter().map(|id| entries(&[id.clone()], self.likes(id))).collect::<Vec<_>>().join(",")
                ))
            }
            "/rest/getPlaylist" if id == "r" && self.third_playlist.is_some() => {
                let (name, songs) = self.third_playlist.as_ref().unwrap();
                Reply::Ok(format!(r#""playlist":{{"id":"r","name":"{name}","songCount":{},"entry":[{}]}}"#, songs.len(), entries(songs, false)))
            }
            "/rest/getPlaylist" if self.deleted => Reply::Fail(70),
            "/rest/getPlaylist" => Reply::Ok(format!(
                r#""playlist":{{"id":"p","name":"{}","songCount":{}{},"entry":[{}]}}"#,
                self.name, self.playlist.len(), stamp(&self.changed),
                self.playlist.iter().map(|id| entries(&[id.clone()], self.likes(id))).collect::<Vec<_>>().join(",")
            )),
            "/rest/getPlaylists" if self.deleted => Reply::Ok(r#""playlists":{"playlist":[]}"#.into()),
            "/rest/getPlaylists" => {
                let mut rows = vec![format!(
                    r#"{{"id":"p","name":"{}","songCount":{}{}}}"#,
                    self.name, self.playlist.len() + self.missing, stamp(&self.changed)
                )];
                if let Some((name, songs)) = &self.second_playlist {
                    rows.push(format!(r#"{{"id":"q","name":"{name}","songCount":{}{}}}"#, songs.len(), stamp(&self.second_changed)));
                }
                if let Some((name, songs)) = &self.third_playlist {
                    rows.push(format!(r#"{{"id":"r","name":"{name}","songCount":{}}}"#, songs.len()));
                }
                Reply::Ok(format!(r#""playlists":{{"playlist":[{}]}}"#, rows.join(",")))
            }
            "/rest/getAlbum" => Reply::Ok(format!(
                r#""album":{{"id":"a","name":"Field","songCount":{},"song":[{}]}}"#,
                self.album.len(),
                self.album.iter().map(|id| entries(&[id.clone()], self.likes(id))).collect::<Vec<_>>().join(",")
            )),
            "/rest/getArtist" => Reply::Ok(
                r#""artist":{"id":"art-1","name":"Slow Signal","coverArt":"ar-1","album":[{"id":"al-1","name":"Long Hours","artist":"Slow Signal","artistId":"art-1","year":2023}]}"#.into(),
            ),
            "/rest/getArtistInfo2" => Reply::Ok(r#""artistInfo2":{"biography":""}"#.into()),
            "/rest/getTopSongs" => Reply::Ok(format!(r#""topSongs":{{"song":[{}]}}"#, entries(&self.top_songs, false))),
            "/rest/getSong" => {
                let liked = self.likes(id);
                let mut song = entries(&[id.to_string()], liked);
                if let Some(cover) = self.covers.get(id) {
                    song.insert_str(1, &format!(r#""coverArt":"{cover}","#));
                }
                Reply::Ok(format!(r#""song":{song}"#))
            }
            "/rest/getSimilarSongs" => Reply::Ok(format!(r#""similarSongs":{{"song":[{}]}}"#, entries(&self.similar, false))),
            "/rest/ping" => Reply::Ok(String::new()),
            _ => return None,
        })
    }

    /// One heart for a recording, whichever of its albums' ids it is asked by, as Aurral has it.
    fn likes(&self, id: &str) -> bool {
        self.liked.iter().any(|liked| crate::ids::same(liked, id))
    }

    /// A write, carried out now.
    fn write(&mut self, path: &str, query: &str) -> Reply {
        let id = params(query, "id").first().copied().unwrap_or_default().replace("%3A", ":");
        match path {
            "/rest/star" => {
                if !self.likes(&id) {
                    self.liked.insert(0, id);
                }
            }
            "/rest/unstar" => self.liked.retain(|liked| !crate::ids::same(liked, &id)),
            "/rest/updatePlaylist" => {
                if let Some(name) = params(query, "name").first() {
                    self.name = name.to_string();
                }
                let mut gone: Vec<usize> = params(query, "songIndexToRemove").iter().filter_map(|at| at.parse().ok()).collect();
                gone.sort_unstable();
                for at in gone.into_iter().rev() {
                    if at < self.playlist.len() {
                        self.playlist.remove(at);
                    }
                }
                // (Aurral keeps a song once.)
                for id in params(query, "songIdToAdd") {
                    if !self.playlist.iter().any(|there| there == id) {
                        self.playlist.push(id.to_string());
                    }
                }
            }
            "/rest/createPlaylist" => {
                let name = params(query, "name")
                    .first()
                    .copied()
                    .unwrap_or_default()
                    .replace('+', " ")
                    .replace("%20", " ");
                let songs: Vec<String> = params(query, "songId")
                    .into_iter()
                    .map(|id| id.replace("%3A", ":"))
                    .collect();
                let count = songs.len();
                self.second_playlist = Some((name.clone(), songs));
                return Reply::Ok(format!(r#""playlist":{{"id":"q","name":"{name}","songCount":{count}}}"#));
            }
            "/rest/deletePlaylist" => self.deleted = true,
            _ => {}
        }
        Reply::Ok(String::new())
    }
}

fn answer(stream: &mut std::net::TcpStream, reply: Reply) {
    use std::io::Write;
    match reply {
        Reply::Ok(fields) => fake::ok(stream, &fields),
        Reply::Fail(code) => {
            let body = format!(r#"{{"subsonic-response":{{"status":"failed","version":"1.16.1","error":{{"code":{code},"message":"No"}}}}}}"#);
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    }
}

fn garbage(stream: &mut std::net::TcpStream) {
    use std::io::Write;
    let body = "<html>Bad gateway</html>";
    let _ = write!(stream, "HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
}

struct Rig {
    ctl: Rc<Controller>,
    event_loop: crate::controller::test_loop::Loop,
    library: Arc<Mutex<Library>>,
    address: String,
    folder: std::path::PathBuf,
}

impl Rig {
    fn new(liked: &[&str], playlist: &[&str]) -> Self {
        let folder = std::env::temp_dir().join(crate::config::temp_for(Path::new("nexus-c59-lists")));
        let paths = crate::config::Paths::in_dir(&folder);
        let event_loop = crate::controller::test_loop::take();
        let ctl = Controller::test_window(paths);
        let library = Arc::new(Mutex::new(Library {
            liked: ids(liked),
            playlist: ids(playlist),
            name: "Porch".into(),
            ..Default::default()
        }));
        let served = library.clone();
        let address = fake::server(move |target, _, stream| {
            let (path, query) = target.split_once('?').unwrap_or((target, ""));
            let mut library = served.lock().unwrap();
            *library.asked.entry(path.to_string()).or_default() += 1;
            if path == "/rest/getPlaylist" && library.lost.as_deref().is_some_and(|lost| lost.split(',').any(|lost| params(query, "id").contains(&lost))) {
                return;
            }
            // A reading answers as the server stood when it came in.
            let reading = library.read(path, query);
            let held = match library.hold.get_mut(path) {
                Some(left) if *left > 0 => {
                    if *left != usize::MAX {
                        *left -= 1;
                    }
                    library.held.push(Held { path: path.to_string(), release: None });
                    Some(library.held.len() - 1)
                }
                _ => None,
            };
            let release = match held {
                None => match library.refuse.get(path) {
                    Some(&code) => Release::Refuse(code),
                    None => Release::Answer,
                },
                Some(number) => loop {
                    if let Some(release) = library.held[number].release {
                        break release;
                    }
                    drop(library);
                    std::thread::sleep(Duration::from_millis(5));
                    library = served.lock().unwrap();
                },
            };
            match release {
                Release::Answer => {
                    if path == "/rest/stream" {
                        use std::io::Write;
                        drop(library);
                        let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/flac\r\nContent-Length: 5\r\nConnection: close\r\n\r\nmusic");
                    } else {
                        let reply = reading.unwrap_or_else(|| library.write(path, query));
                        drop(library);
                        answer(stream, reply);
                    }
                }
                Release::Refuse(code) => {
                    drop(library);
                    answer(stream, Reply::Fail(code));
                }
                Release::Garbage => {
                    drop(library);
                    garbage(stream);
                }
                Release::DoneThenGarbage => {
                    if reading.is_none() {
                        library.write(path, query);
                    }
                    drop(library);
                    garbage(stream);
                }
                Release::Close => {
                    drop(library);
                }
            }
        });
        ctl.set_test_client(Client::new(&address, "fixture", "fixture"));
        ctl.ui.show().unwrap();
        Self { ctl, event_loop, library, address, folder }
    }

    /// Runs what the app's threads hand back until `done` holds (20 s at most: under a full
    /// test run the app's threads may be slow to come round).
    fn until(&self, what: &str, done: impl Fn(&Rc<Controller>) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done(&self.ctl) {
            assert!(Instant::now() < deadline, "waited 20 s for: {what}");
            if let Ok(job) = self.event_loop.jobs.recv_timeout(Duration::from_millis(10)) {
                job();
            }
            self.ctl.write_lists_due();
            self.ctl.sidebar_wake_due();
        }
    }

    /// Runs what is handed back for a moment, to see that nothing more comes.
    fn settle(&self) {
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline {
            if let Ok(job) = self.event_loop.jobs.recv_timeout(Duration::from_millis(10)) {
                job();
            }
            self.ctl.write_lists_due();
            self.ctl.sidebar_wake_due();
        }
    }

    fn lib(&self) -> std::sync::MutexGuard<'_, Library> {
        self.library.lock().unwrap()
    }

    /// Holds the next `count` requests to `path` (`usize::MAX`: every one, until `stop`).
    fn hold(&self, path: &str, count: usize) {
        self.lib().hold.insert(path.to_string(), count);
    }

    /// Requests to `path` are no longer held (those held stay held until let go).
    fn stop(&self, path: &str) {
        self.lib().hold.remove(path);
    }

    /// Waits for a request to `path` to be held, and gives its number (the oldest not let go).
    fn held(&self, path: &str) -> usize {
        let find = || self.lib().held.iter().position(|held| held.path == path && held.release.is_none());
        self.until(&format!("a request to {path} held"), |_| find().is_some());
        find().unwrap()
    }

    /// Held requests to `path` not yet let go.
    fn waiting(&self, path: &str) -> usize {
        self.lib().held.iter().filter(|held| held.path == path && held.release.is_none()).count()
    }

    fn release(&self, number: usize, release: Release) {
        self.lib().held[number].release = Some(release);
    }

    /// Lets go every held request to `path`.
    fn release_all(&self, path: &str, release: Release) {
        for held in self.lib().held.iter_mut().filter(|held| held.path == path && held.release.is_none()) {
            held.release = Some(release);
        }
    }

    fn shown(&self) -> Vec<String> {
        self.ctl.page.borrow().songs.iter().map(|song| song.id.clone()).collect()
    }

    /// The row on screen (as sorted) of the song `id`.
    fn row_of(&self, id: &str) -> usize {
        self.ctl.tracks_model.iter().position(|track| track.id == id).expect("a row for the song")
    }

    fn kept(&self, key: &str) -> Option<Vec<String>> {
        self.ctl.cache.borrow().get(key).map(|(_, page)| page.songs.iter().map(|song| song.id.clone()).collect())
    }

    fn on_disk(&self, key: &str) -> Option<Vec<String>> {
        let (_, page) = read_page(&self.ctl.pages_dir()?.join(file_name(key)))?;
        Some(page.songs.iter().map(|song| song.id.clone()).collect())
    }

    fn asked(&self, path: &str) -> usize {
        self.lib().asked.get(path).copied().unwrap_or(0)
    }

    fn liked_on_server(&self) -> Vec<String> {
        self.lib().liked.clone()
    }

    fn open(&self, route: Route) {
        self.ctl.navigate(route);
    }

    /// Opens `route` and waits for its reading to be drawn.
    fn open_read(&self, route: Route, want: &[&str]) {
        self.open(route);
        self.until("the page read", |_| self.shown() == ids(want) && !self.ctl.ui.global::<ui::View>().get_loading());
        self.settle();
    }

    /// Moves the lists' clock (and the age of every kept page) on by `ms`.
    fn later(&self, ms: u64) {
        self.ctl.own_lists.shift_ms.set(self.ctl.own_lists.shift_ms.get() + ms);
        for (at, _) in self.ctl.cache.borrow_mut().values_mut() {
            *at = at.checked_sub(Duration::from_millis(ms)).unwrap_or(*at);
        }
    }

    fn toast(&self) -> String {
        self.ctl.ui.global::<ui::Toast>().get_text().to_string()
    }

    /// The app ends as Quit (or a Windows session end) ends it, and starts again over the same
    /// folder, signed in as the same person: what the last run had on its way is never answered
    /// to this one.
    fn restart(&mut self) {
        self.settle();
        self.ctl.likes_exit();
        self.ctl.write_lists_now();
        let turn = self.ctl.turn.get();
        self.ctl.release_test_window();
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&self.folder));
        ctl.turn.set(turn.wrapping_add(1));
        ctl.new_list_turn();
        ctl.set_test_client(Client::new(&self.address, "fixture", "fixture"));
        ctl.ui.show().unwrap();
        // As signing in does: the presses written down read back, and Liked songs' copy.
        ctl.load_account();
        ctl.preload_lists();
        self.ctl = ctl;
    }

    /// The presses written down in the file of what waits.
    fn written_down(&self) -> Vec<(String, bool)> {
        let Some(path) = self.ctl.pending_path() else { return Vec::new() };
        crate::offline::load_pending(&path)
            .into_iter()
            .filter_map(|change| match change {
                crate::offline::Pending::Star { id, starred, .. } => Some((id, starred)),
                _ => None,
            })
            .collect()
    }

    /// Holds the copies' own thread until the sender is dropped or sent to, as a slow disk.
    fn hold_disk(&self) -> std::sync::mpsc::Sender<()> {
        let (gate, wait) = std::sync::mpsc::channel::<()>();
        self.ctl.own_lists.disk.spawn(move || {
            let _ = wait.recv();
        });
        gate
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        // What is still under way finishes here, not in the next test's window.
        {
            let mut library = self.lib();
            library.hold.clear();
            for held in library.held.iter_mut().filter(|held| held.release.is_none()) {
                held.release = Some(Release::Answer);
            }
        }
        self.settle();
        self.ctl.release_test_window();
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn song(id: &str) -> Song {
    Song { id: id.into(), title: title(id), artist: "Wren".into(), ..Default::default() }
}

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|id| id.to_string()).collect()
}

const PLAYLIST: &str = "playlist:p";

// ---- the first hand-in's tests, on the new rig ----------------------------------------------

/// Rule 1: a like or unlike made here shows in Liked songs at once, from every surface:
/// on screen, in the copy kept in memory, and in the one on disk.
#[test]
fn c59_a_like_or_unlike_from_every_surface_shows_in_liked_songs_at_once() {
    let rig = Rig::new(&["alder", "birch"], &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &["alder", "birch"]);
    let check = |surface: &str, want: &[&str]| {
        assert_eq!(rig.shown(), ids(want), "{surface}: on screen at once");
        assert_eq!(rig.kept(LIKED), Some(ids(want)), "{surface}: the copy kept in memory");
        rig.until(&format!("{surface}: the copy on disk"), |_| rig.on_disk(LIKED) == Some(ids(want)));
    };

    // The player bar's heart, the mini player's and the taskbar's LIKE: the song playing.
    {
        let mut playback = ctl.playback.borrow_mut();
        playback.queue = vec![song("cedar")];
        playback.order = vec![0];
        playback.cursor = 0;
    }
    ctl.toggle_current_star();
    check("the player bar's heart (like)", &["cedar", "alder", "birch"]);
    ctl.toggle_current_star();
    check("the player bar's heart (unlike)", &["alder", "birch"]);

    // A row's heart: the row's song (on Liked songs, an unlike; elsewhere a like).
    let row = ctl.page.borrow().songs[1].clone();
    ctl.toggle_song_star(&row);
    check("a row's heart (unlike)", &["alder"]);
    ctl.toggle_song_star(&row);
    check("a row's heart (like)", &["birch", "alder"]);

    // A song's menu: "Add to Liked songs" and "Remove from Liked songs".
    let menu = |target: Target, id: &str| {
        ctl.open_menu(target, "Song", Vec::new(), 0., 0.);
        ctl.menu_activated(id);
    };
    menu(Target::Song { song: song("dogwood"), playlist: None, upcoming: None, opened_on: None }, "star");
    check("a song's menu (add)", &["dogwood", "birch", "alder"]);
    menu(Target::Song { song: song("dogwood"), playlist: None, upcoming: None, opened_on: None }, "unstar");
    check("a song's menu (remove)", &["birch", "alder"]);

    // A selection's menu: "Like all" and "Remove from Liked songs".
    menu(Target::Songs { songs: vec![song("elm"), song("fir"), song("birch")], playlist: None }, "star-all");
    check("Like all", &["fir", "elm", "birch", "alder"]);
    menu(Target::Songs { songs: vec![song("elm"), song("fir")], playlist: None }, "unstar-all");
    check("Remove all from Liked songs", &["birch", "alder"]);

    // What the server ends with agrees with what is shown.
    rig.until("the server has every change", |_| rig.liked_on_server() == ids(&["birch", "alder"]));
}

/// Rule 1 and rule 4: with Liked songs not open, a like or unlike is in it the moment it is
/// opened, drawn at once from the kept copy (no blank page), online and in Offline mode.
#[test]
fn c59_liked_songs_opens_at_once_with_a_change_made_while_it_was_closed_online_and_offline() {
    let rig = Rig::new(&["alder", "birch"], &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &["alder", "birch"]);
    rig.open(Route::Settings);
    ctl.toggle_song_star(&song("cedar"));
    rig.open(Route::Liked);
    assert!(!ctl.ui.global::<ui::View>().get_loading(), "a blank page while the server is asked");
    assert_eq!(rig.shown(), ids(&["cedar", "alder", "birch"]), "online: the like is there at once");
    rig.until("the like reached the server", |_| rig.liked_on_server().contains(&"cedar".to_string()));
    rig.settle();

    ctl.set_offline_mode(true);
    rig.open(Route::Settings);
    // (A liked song as a row shows it: with the date it was liked.)
    ctl.toggle_song_star(&Song { starred: Some("2026-12-01T09:00:00Z".into()), ..song("alder") });
    rig.open(Route::Liked);
    let view = ctl.ui.global::<ui::View>();
    assert!(!view.get_loading() && view.get_error().is_empty(), "offline: the kept copy, not an error");
    assert_eq!(rig.shown(), ids(&["cedar", "birch"]), "offline: the unlike is there at once");
    rig.until("written down for later", |_| rig.on_disk(LIKED) == Some(ids(&["cedar", "birch"])));
    assert_eq!(rig.liked_on_server(), ids(&["cedar", "alder", "birch"]), "nothing sent offline");
}

/// Rule 3: a change made on another device shows while Liked songs is on screen, within
/// 30 s; at once when the window comes to the front. Nothing is asked while the window is
/// hidden, in Offline mode, or with another page on screen.
#[test]
fn c59_a_change_made_elsewhere_shows_within_thirty_seconds_and_nothing_is_asked_unseen() {
    let rig = Rig::new(&["alder", "birch"], &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &["alder", "birch"]);
    let reads = || rig.asked("/rest/getStarred2");
    let before = reads();
    rig.lib().liked.insert(0, "zelkova".into());
    rig.later(25_000);
    ctl.own_list_tick();
    rig.settle();
    assert_eq!(reads(), before, "under 30 s since the last reading: not asked");
    rig.later(5_000);
    ctl.own_list_tick();
    rig.until("the other device's like, within 30 s", |_| rig.shown() == ids(&["zelkova", "alder", "birch"]));
    assert_eq!(reads(), before + 1);

    // Hidden: nothing, however long.
    rig.lib().liked.insert(0, "yew".into());
    ctl.ui.hide().unwrap();
    rig.later(120_000);
    ctl.own_list_tick();
    ctl.came_to_front();
    rig.settle();
    assert_eq!(reads(), before + 1, "nothing asked while hidden");
    // Back to the front: asked at once.
    ctl.ui.show().unwrap();
    ctl.came_to_front();
    rig.until("coming to the front", |_| rig.shown() == ids(&["yew", "zelkova", "alder", "birch"]));
    assert_eq!(reads(), before + 2);

    // Offline (which opens Downloads): Liked songs opened again shows the kept copy, and
    // nothing is asked.
    ctl.set_offline_mode(true);
    rig.later(120_000);
    rig.open(Route::Liked);
    assert_eq!(rig.shown(), ids(&["yew", "zelkova", "alder", "birch"]));
    ctl.own_list_tick();
    ctl.came_to_front();
    rig.settle();
    assert_eq!(reads(), before + 2, "nothing asked offline");
    assert_eq!(rig.shown(), ids(&["yew", "zelkova", "alder", "birch"]));
    ctl.set_offline_mode(false);

    // Another page on screen: nothing.
    rig.open(Route::Settings);
    rig.later(120_000);
    ctl.own_list_tick();
    ctl.came_to_front();
    rig.settle();
    assert_eq!(reads(), before + 2, "nothing asked for a list not on screen");
}

/// Rule 2: going out of a playlist and back in draws the kept copy at once and asks the
/// server, taking its answer in (no blank).
#[test]
fn c59_a_playlist_opened_again_shows_the_kept_copy_and_takes_in_the_servers_answer() {
    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch"]);
    rig.open(Route::Settings);
    rig.lib().playlist.insert(0, "cedar".into());
    rig.later(6_000);
    let reads = rig.asked("/rest/getPlaylist");
    rig.open(Route::Playlist("p".into()));
    assert!(!ctl.ui.global::<ui::View>().get_loading(), "the kept copy at once");
    assert_eq!(rig.shown(), ids(&["alder", "birch"]));
    rig.until("the server's answer taken in", |_| rig.shown() == ids(&["cedar", "alder", "birch"]));
    assert_eq!(rig.asked("/rest/getPlaylist"), reads + 1);
    // Straight back in again, under 5 s: the kept copy, not asked again at once.
    rig.open(Route::Settings);
    rig.open(Route::Playlist("p".into()));
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), reads + 1, "read under 5 s ago");
    assert_eq!(rig.shown(), ids(&["cedar", "alder", "birch"]));
}

/// A reading asked while a like here was on its way is not taken (it may be from before the
/// like): the like does not flicker out and back, and the list is asked again after.
#[test]
fn c59_a_reading_from_before_a_like_reached_the_server_is_not_taken() {
    let rig = Rig::new(&["alder"], &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &["alder"]);
    let reads = rig.asked("/rest/getStarred2");
    rig.hold("/rest/getStarred2", 1);
    rig.later(31_000);
    ctl.own_list_tick();
    let reading = rig.held("/rest/getStarred2");
    rig.hold("/rest/star", 1);
    ctl.toggle_song_star(&song("birch"));
    let like = rig.held("/rest/star");
    assert_eq!(rig.shown(), ids(&["birch", "alder"]));
    rig.release(reading, Release::Answer);
    rig.until("the reading answered", |_| rig.asked("/rest/getStarred2") == reads + 1);
    rig.settle();
    assert_eq!(rig.shown(), ids(&["birch", "alder"]), "a reading without the like was not taken");
    rig.release(like, Release::Answer);
    rig.until("the like answered", |_| rig.liked_on_server() == ids(&["birch", "alder"]));
    rig.settle();
    rig.later(5_000);
    ctl.own_list_tick();
    rig.until("asked again at the next check", |_| rig.asked("/rest/getStarred2") == reads + 2);
    rig.settle();
    assert_eq!(rig.shown(), ids(&["birch", "alder"]));
}

/// Ctrl+R is still allowed while a like is on its way, so a reading can still start then;
/// its answer without the like must be passed over, leaving the liked song on screen and
/// reading the page once when the like settles.
#[test]
fn c59_a_ctrl_r_reading_while_a_like_waits_is_not_taken() {
    let rig = Rig::new(&["alder"], &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &["alder"]);
    rig.hold("/rest/star", 1);
    ctl.toggle_song_star(&song("birch"));
    let like = rig.held("/rest/star");
    assert_eq!(rig.shown(), ids(&["birch", "alder"]));
    rig.lib().liked.push("cedar".into());
    let reads = rig.asked("/rest/getStarred2");
    ctl.refresh();
    rig.until("the Ctrl+R reading answered", |ctl| {
        rig.asked("/rest/getStarred2") == reads + 1
            && !ctl.own_lists.lists.borrow().reading(LIKED, ctl.list_now_ms())
    });
    rig.settle();
    assert_eq!(rig.asked("/rest/getStarred2"), reads + 1, "only the Ctrl+R reading went out while the like waits");
    assert_eq!(rig.shown(), ids(&["birch", "alder"]), "a Ctrl+R reading without the like was not taken");
    assert_eq!(rig.kept(LIKED), Some(ids(&["birch", "alder"])), "the kept copy was not overwritten by the passed-over reading");
    rig.release(like, Release::Answer);
    rig.until("the like answered and Liked songs read once", |ctl| {
        rig.liked_on_server() == ids(&["birch", "alder", "cedar"])
            && rig.shown() == ids(&["birch", "alder", "cedar"])
            && !ctl.own_lists.lists.borrow().reading(LIKED, ctl.list_now_ms())
    });
    rig.settle();
    assert_eq!(rig.asked("/rest/getStarred2"), reads + 2, "read once after the like settled");
    assert_eq!(rig.shown(), ids(&["birch", "alder", "cedar"]));
    assert_eq!(rig.kept(LIKED), Some(ids(&["birch", "alder", "cedar"])));
}

/// Many likes and unlikes in a row: the copy on disk ends as the last one left it, and so
/// does the server.
#[test]
fn c59_quick_likes_leave_the_copy_on_disk_as_the_last_one_left_it() {
    let rig = Rig::new(&["alder"], &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &["alder"]);
    let mut want = vec!["alder"];
    for round in 0..12 {
        for id in ["birch", "cedar", "dogwood"] {
            let liked = want.contains(&id);
            ctl.toggle_song_star(&song(id));
            if liked { want.retain(|other| *other != id) } else { want.insert(0, id) }
            assert_eq!(rig.shown(), ids(&want), "round {round}, {id}");
        }
    }
    rig.until("the copy on disk as the last change left it", |_| rig.on_disk(LIKED) == Some(ids(&want)));
    let mut server = want.clone();
    server.sort_unstable();
    rig.until("the server as the last change left it", |_| {
        let mut liked = rig.liked_on_server();
        liked.sort_unstable();
        liked == ids(&server)
    });
    rig.settle();
    assert_eq!(rig.on_disk(LIKED), Some(ids(&want)), "an older copy written after");
}

/// A large Liked songs (over 256 KB on disk) not in memory: likes made then go into it, on
/// disk too, and opening it shows them at once (no blank panel while it is read).
#[test]
fn c59_likes_made_while_a_large_liked_songs_is_on_disk_only_all_go_into_it() {
    let many: Vec<String> = (0..3000).map(|n| format!("song{n:04}")).collect();
    let many_str: Vec<&str> = many.iter().map(String::as_str).collect();
    let rig = Rig::new(&many_str, &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &many_str);
    rig.until("the copy on disk", |_| rig.on_disk(LIKED).is_some_and(|kept| kept.len() == many.len()));
    let file = ctl.pages_dir().unwrap().join(file_name(LIKED));
    assert!(std::fs::metadata(&file).unwrap().len() > 256 * 1024, "a large copy");
    // As at the start of a session: on disk only.
    rig.open(Route::Settings);
    rig.settle();
    ctl.cache.borrow_mut().clear();
    ctl.toggle_song_star(&song("aspen"));
    ctl.toggle_song_star(&Song { starred: Some("2026-12-01T09:00:00Z".into()), ..song("song0000") });
    ctl.toggle_song_star(&song("bramble"));
    let mut want = vec!["bramble".to_string(), "aspen".to_string()];
    want.extend(many.iter().skip(1).cloned());
    rig.until("in memory with every like", |_| rig.kept(LIKED) == Some(want.clone()));
    rig.until("on disk with every like", |_| rig.on_disk(LIKED) == Some(want.clone()));
    ctl.cache.borrow_mut().clear();
    // (Read away from the window's thread, A2-7: drawn as soon as it is in, and the server is
    // asked then.)
    let reads = rig.asked("/rest/getStarred2");
    rig.open(Route::Liked);
    assert_eq!(rig.asked("/rest/getStarred2"), reads, "asked before the copy on disk was read");
    rig.until("drawn from the copy on disk", |_| rig.shown() == want);
}

/// Rule 5: Ctrl+R still reads the page again at once, whatever its age.
#[test]
fn c59_ctrl_r_still_reads_the_list_again() {
    let rig = Rig::new(&["alder"], &[]);
    rig.open_read(Route::Liked, &["alder"]);
    rig.lib().liked.insert(0, "birch".into());
    rig.ctl.refresh();
    rig.until("Ctrl+R", |_| rig.shown() == ids(&["birch", "alder"]));
}

// ---- the closing round, part A: held and released in the reader's orders ------------------

/// A1 (MUST 1): like, unlike, like with the first like held; the first like's refusal comes
/// last. It never undoes the newest press: the heart, the rows and the server end liked. On
/// 3871d3b the three went out side by side and the late refusal took the like out.
#[test]
fn c59_closing_a_refusal_of_an_older_like_never_undoes_the_newest_press() {
    let rig = Rig::new(&["alder"], &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &["alder"]);
    let birch = song("birch");
    rig.hold("/rest/star", 1);
    ctl.toggle_song_star(&birch);
    let first = rig.held("/rest/star");
    ctl.toggle_song_star(&birch);
    ctl.toggle_song_star(&birch);
    rig.settle();
    rig.release(first, Release::Refuse(50));
    rig.until("the server has the newest press", |_| rig.liked_on_server() == ids(&["birch", "alder"]));
    rig.settle();
    assert!(ctl.is_starred(&birch), "the heart was put back by an older press's refusal");
    assert_eq!(rig.shown(), ids(&["birch", "alder"]), "the row was taken out by an older press's refusal");
    assert_eq!(rig.kept(LIKED), Some(ids(&["birch", "alder"])));
}

/// A1 (MUST 1): a like whose answer is lost (something else answers in the server's place)
/// is checked against the server before anything more is sent; a newer unlike is what the
/// server ends with, whether or not the lost like was carried out. On 3871d3b the lost like
/// was held and sent again when the server came back, over the newer unlike.
#[test]
fn c59_closing_a_like_with_no_answer_is_checked_and_never_sent_over_a_newer_unlike() {
    let rig = Rig::new(&["alder"], &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &["alder"]);
    for (id, release) in [("birch", Release::Garbage), ("cedar", Release::DoneThenGarbage)] {
        let one = song(id);
        rig.hold("/rest/star", 1);
        ctl.toggle_song_star(&one);
        let like = rig.held("/rest/star");
        ctl.toggle_song_star(&one);
        rig.settle();
        rig.release(like, release);
        rig.settle();
        // The app finds the server there again (as its check every 15 s would).
        ctl.check_connection();
        rig.settle();
        rig.until(&format!("{id}: the server without the like"), |_| !rig.liked_on_server().contains(&id.to_string()));
        rig.settle();
        rig.settle();
        assert!(!rig.liked_on_server().contains(&id.to_string()), "{id}: the lost like was sent over the newer unlike");
        assert!(!ctl.is_starred(&one), "{id}: the heart");
        assert_eq!(rig.shown(), ids(&["alder"]), "{id}: the rows");
    }
}

/// A1 (MUST 1): while a like has not reached the server the person can tell: a quiet sign on
/// its heart, gone once the server has it. (Not on 3871d3b: the sign did not exist, and this
/// test does not build there.)
#[test]
fn c59_closing_a_like_on_its_way_shows_a_quiet_sign_until_the_server_has_it() {
    let rig = Rig::new(&["alder"], &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &["alder"]);
    let sign = |id: &str| ctl.tracks_model.iter().find(|track| track.id == id).map(|track| track.star_pending);
    rig.hold("/rest/star", 1);
    ctl.toggle_song_star(&song("birch"));
    let like = rig.held("/rest/star");
    assert_eq!(sign("birch"), Some(true), "on its way: the sign");
    rig.release(like, Release::Answer);
    rig.until("the sign goes once the server has it", |_| sign("birch") == Some(false));
    // Offline: held, and the sign stays until it is sent.
    ctl.set_offline_mode(true);
    rig.open(Route::Liked);
    // (A liked song as a row shows it: with the date it was liked.) Unlike and like again.
    let alder = Song { starred: Some("2026-12-01T09:00:00Z".into()), ..song("alder") };
    ctl.toggle_song_star(&alder);
    ctl.toggle_song_star(&alder);
    assert_eq!(sign("alder"), Some(true), "held offline: the sign");
    ctl.set_offline_mode(false);
    rig.until("sent when the server is there", |_| sign("alder") == Some(false));
}

/// A2 (MUST 2): Ctrl+R's answer held, a like made from the bar meanwhile, then the answer let
/// go: it is not drawn, kept or written (it may not have the like). On 3871d3b the forced
/// reading was drawn though the decision had passed it over, and the row went.
#[test]
fn c59_closing_ctrl_r_answered_after_a_like_is_not_drawn() {
    let rig = Rig::new(&["alder"], &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &["alder"]);
    rig.hold("/rest/getStarred2", 1);
    ctl.refresh();
    let reading = rig.held("/rest/getStarred2");
    {
        let mut playback = ctl.playback.borrow_mut();
        playback.queue = vec![song("birch")];
        playback.order = vec![0];
        playback.cursor = 0;
    }
    ctl.toggle_current_star();
    rig.until("the like reached the server", |_| rig.liked_on_server() == ids(&["birch", "alder"]));
    rig.settle();
    rig.release(reading, Release::Answer);
    rig.settle();
    assert_eq!(rig.shown(), ids(&["birch", "alder"]), "the held reading was drawn");
    assert_eq!(rig.kept(LIKED), Some(ids(&["birch", "alder"])), "the held reading was kept");
    rig.until("the copy on disk", |_| rig.on_disk(LIKED) == Some(ids(&["birch", "alder"])));
}

/// A2 (MUST 2): a reading asked before a rename is never taken after it: a reading ahead of a
/// click, on its way while the playlist is renamed from the side bar, is not kept, and the
/// playlist opens with its new name. On 3871d3b that reading was kept (as fresh) and the old
/// name shown, with nothing asked again for 30 s.
#[test]
fn c59_closing_a_reading_from_before_a_rename_is_not_taken() {
    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    ctl.wire_actions();
    rig.open(Route::Settings);
    rig.hold("/rest/getPlaylist", 1);
    ctl.prefetch(Route::Playlist("p".into()));
    let before = rig.held("/rest/getPlaylist");
    ctl.open_menu(Target::Playlist { id: "p".into(), name: "Porch".into() }, "Porch", Vec::new(), 0., 0.);
    ctl.menu_activated("rename");
    ctl.ui.global::<ui::Prompt>().invoke_confirmed("Veranda".into());
    rig.until("renamed on the server", |_| rig.lib().name == "Veranda");
    rig.settle();
    rig.release(before, Release::Answer);
    rig.settle();
    rig.settle();
    rig.open(Route::Playlist("p".into()));
    rig.until("opened with the new name", |ctl| ctl.page.borrow().title == "Veranda");
    assert_ne!(rig.ctl.cache.borrow().get(PLAYLIST).map(|(_, page)| page.title.clone()).as_deref(), Some("Porch"));
}

/// A3 (MUST 3): one account's Ctrl+R answered after another account signed in is never kept
/// or shown as the new account's. On 3871d3b its first part went into the shared memory copy
/// and the new account's Liked songs opened on it.
#[test]
fn c59_closing_an_old_accounts_reading_is_never_kept_for_the_next() {
    let rig = Rig::new(&["alder"], &[]);
    let ctl = &rig.ctl;
    rig.lib().other_liked = ids(&["oak"]);
    rig.open_read(Route::Liked, &["alder"]);
    rig.hold("/rest/getStarred2", 1);
    ctl.refresh();
    let reading = rig.held("/rest/getStarred2");
    ctl.leave("");
    ctl.set_test_client(Client::new(&rig.address, "other", "other"));
    // (Signing in opens another page.)
    rig.open(Route::Settings);
    rig.release(reading, Release::Answer);
    rig.settle();
    assert_ne!(rig.kept(LIKED), Some(ids(&["alder"])), "the last account's list kept for this one");
    rig.open(Route::Liked);
    // (While this account's is read, the panel says so: whatever page data is behind it is
    // not drawn.)
    let loading = ctl.ui.global::<ui::View>().get_loading();
    assert!(loading || rig.shown() != ids(&["alder"]), "the last account's list shown as this one's");
    rig.until("this account's own list", |_| rig.shown() == ids(&["oak"]));
    rig.until("this account's own list on disk", |_| rig.on_disk(LIKED) == Some(ids(&["oak"])));
}

/// A4 (MUST 4): a reading on its way when the playlist is deleted here does not make its copy
/// again. On 3871d3b it was taken and written to memory and disk.
#[test]
fn c59_closing_a_deleted_playlist_is_not_kept_again_by_a_late_reading() {
    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    ctl.wire_actions();
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch"]);
    rig.later(31_000);
    rig.hold("/rest/getPlaylist", 1);
    ctl.own_list_tick();
    let reading = rig.held("/rest/getPlaylist");
    ctl.open_menu(Target::Playlist { id: "p".into(), name: "Porch".into() }, "Porch", Vec::new(), 0., 0.);
    ctl.menu_activated("delete");
    ctl.ui.global::<ui::Prompt>().invoke_confirmed("".into());
    rig.until("deleted on the server", |_| rig.lib().deleted);
    rig.settle();
    rig.release(reading, Release::Answer);
    rig.settle();
    rig.settle();
    assert_eq!(rig.kept(PLAYLIST), None, "kept again in memory");
    assert_eq!(rig.on_disk(PLAYLIST), None, "written to disk again");
}

/// A4 (MUST 4, the reader's order): hover a playlist with no kept copy; its reading ahead
/// stalls on `/rest/getPlaylist`; a newer add lands and the page is opened; then the reading
/// ahead finishes. Memory and disk keep the newer list. On 3871d3b the reading ahead wrote
/// the old list over both.
#[test]
fn c59_closing_a_reading_ahead_of_a_click_never_overwrites_a_newer_copy() {
    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    rig.hold("/rest/getPlaylist", 1);
    ctl.prefetch(Route::Playlist("p".into()));
    let ahead = rig.held("/rest/getPlaylist");
    ctl.add_to_playlist("p".into(), vec![song("cedar")]);
    rig.until("added on the server", |_| rig.lib().playlist == ids(&["alder", "birch", "cedar"]));
    rig.open(Route::Playlist("p".into()));
    rig.release(ahead, Release::Answer);
    rig.until("the newer list drawn and kept", |_| {
        rig.shown() == ids(&["alder", "birch", "cedar"])
            && rig.kept(PLAYLIST) == Some(ids(&["alder", "birch", "cedar"]))
    });
    rig.settle();
    // What waits is written, and its thread waited for: the disk is looked at once it is quiet.
    ctl.write_lists_now();
    assert_eq!(rig.kept(PLAYLIST), Some(ids(&["alder", "birch", "cedar"])), "memory: the old list written over the newer");
    assert_eq!(rig.on_disk(PLAYLIST), Some(ids(&["alder", "birch", "cedar"])), "disk: the old list written over the newer");
}

/// An entry of a playlist whose song isn't in the library (Aurral: no file, an id of the
/// playlist's own) is on the page and dimmed, can be moved and taken out, and is left out of
/// everything that would ask the server for the song.
#[test]
fn an_entry_that_is_not_in_the_library_is_shown_and_never_asked_for() {
    const GONE: &str = "shared-song:6f0d2f2e:81c0a9f8";
    let rig = Rig::new(&[], &["alder", GONE, "birch"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", GONE, "birch"]);
    // (In the playlist's own order, not the last added first.)
    ctl.set_track_sort(0);
    let row = |id: &str| ctl.tracks_model.row_data(rig.row_of(id)).unwrap();
    assert!(row(GONE).unavailable && !row("alder").unavailable);
    assert_eq!(row(GONE).artist, "Not in your library · Wren");
    ctl.redraw_unavailable();
    assert!(row(GONE).unavailable, "a look at what plays offline lit it");
    let queue = || -> Vec<String> {
        let pb = ctl.playback.borrow();
        pb.order.iter().map(|&at| pb.queue[at].id.clone()).collect()
    };

    // Pressed: it says so, and nothing plays.
    ctl.play_page_track(rig.row_of(GONE));
    assert_eq!((rig.toast().as_str(), queue().len()), ("Not in your library", 0));
    // The song after it: that one, with the places of both as they are on the page.
    ctl.play_page_track(rig.row_of("birch"));
    {
        let pb = ctl.playback.borrow();
        assert_eq!(pb.current().map(|song| song.id.as_str()), Some("birch"));
        assert_eq!(pb.origins, [Some(0), Some(2)]);
    }
    assert_eq!(queue(), ids(&["alder", "birch"]));
    // Its menu: only the way out of the playlist; several together are queued without it.
    ctl.open_track_menu(rig.row_of(GONE), 0., 0.);
    let offered = |ctl: &Controller| ctl.ui.global::<ui::Menu>().get_entries().iter().map(|entry| entry.id.to_string()).collect::<Vec<_>>();
    assert_eq!(offered(ctl), ["remove-playlist"]);
    ctl.set_selection([rig.row_of("alder"), rig.row_of(GONE)].into());
    ctl.open_track_menu(rig.row_of(GONE), 0., 0.);
    ctl.menu_activated("add-queue");
    rig.settle();
    assert_eq!(queue(), ids(&["alder", "birch", "alder"]));
    // The heart; the download button, which counts the two there are.
    ctl.toggle_song_star(&song(GONE));
    rig.settle();
    assert_eq!((rig.toast().as_str(), rig.asked("/rest/star")), ("Not in your library", 0));
    assert_eq!(ctl.ui.global::<ui::View>().get_download_total(), 2);
    ctl.toggle_page_download();
    assert!(ctl.downloads.borrow().progress_of(GONE) < 0.0);

    // The phone puts it first and one more after it: neither joins the queue.
    rig.lib().playlist = ids(&["shared-song:6f0d2f2e:0b", GONE, "alder", "birch"]);
    rig.later(31_000);
    ctl.own_list_tick();
    rig.until("the phone's change taken in", |_| rig.shown().len() == 4);
    rig.settle();
    assert!(queue().iter().all(|id| !id.starts_with("shared-song:")), "{:?}", queue());
    // Taken out like any other, by itself: "alder" is still chosen with it from before.
    ctl.set_selection([].into());
    ctl.open_track_menu(rig.row_of(GONE), 0., 0.);
    ctl.menu_activated("remove-playlist");
    rig.until("taken out", |_| rig.lib().playlist.len() == 3);
    rig.settle();
    assert_eq!(rig.lib().playlist, ids(&["shared-song:6f0d2f2e:0b", "alder", "birch"]));
}

/// Played from the side bar, a card or its menu, a playlist is counted with its entries that
/// aren't in the library: the row marked is the song's own, and "Date added" of what is missing
/// stays what it was.
#[test]
fn a_playlist_with_a_missing_song_played_from_its_menu_keeps_places_and_dates() {
    const GONE: &str = "shared-song:6f0d2f2e:81c0a9f8";
    let rig = Rig::new(&[], &["alder", GONE, "birch"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", GONE, "birch"]);
    ctl.set_track_sort(0);
    let dates = || ctl.added.borrow().dates("p", &ctl.page.borrow().songs);
    // (All there when the list was first seen: no date is known for any.)
    assert_eq!(dates(), [0, 0, 0]);
    ctl.open_menu(Target::Playlist { id: "p".into(), name: "Porch".into() }, "Porch", Vec::new(), 0., 0.);
    ctl.menu_activated("play");
    rig.until("the playlist plays", |ctl| ctl.playback.borrow().queue.len() == 2);
    rig.settle();
    assert_eq!(ctl.playback.borrow().origins, [Some(0), Some(2)]);
    // Read again: the missing one hadn't gone, so it isn't new.
    let songs = ctl.page.borrow().songs.clone();
    ctl.playlist_order("p", &songs);
    assert_eq!(dates(), [0, 0, 0]);

    // Nothing in it is in the library: said, and what plays goes on.
    rig.lib().playlist = ids(&[GONE]);
    ctl.open_menu(Target::Playlist { id: "p".into(), name: "Porch".into() }, "Porch", Vec::new(), 0., 0.);
    ctl.menu_activated("play");
    rig.until("said", |_| rig.toast() == "Not in your library");
    assert_eq!(ctl.playback.borrow().queue.len(), 2);
}

/// A server that has been asked for too much at once (429) is there: the app isn't offline, what
/// is pressed waits as long as the server says and then goes, and so does the song playing.
#[test]
fn too_much_asked_for_at_once_is_waited_out_and_is_not_out_of_reach() {
    use std::io::Write;
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    let over = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (rated, open) = (Arc::new(Mutex::new(0)), over.clone());
    let count = rated.clone();
    let address = fake::server(move |target, _, stream| {
        if !open.load(std::sync::atomic::Ordering::SeqCst) {
            let _ = write!(stream, "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 780\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            return;
        }
        if target.starts_with("/rest/setRating") { *count.lock().unwrap() += 1; }
        fake::ok(stream, "");
    });
    ctl.set_test_client(Client::new(&address, "fixture", "fixture"));
    let app = ctl.ui.global::<ui::App>();
    ctl.submit(crate::offline::Pending::Rating { id: "alder".into(), rating: 3 }, |_, _| panic!("refused"));
    rig.until("held", |ctl| ctl.pending.borrow().len() == 1);
    assert!(!app.get_offline() && ctl.busy_timer.running() && !ctl.reconnect_timer.running());
    // The look once a minute finds the same.
    ctl.check_server();
    rig.settle();
    assert!(!app.get_offline());

    // The song playing: said as what it is, at once, and it waits where it is.
    ctl.play_songs(vec![song("alder")], 0, "", crate::jam_guest::aims::Asked::Song);
    let token = ctl.playback.borrow().current_token;
    ctl.on_engine_event(crate::audio::engine::Event::Failed {
        token, message: "HTTP status 429.".into(), unsupported: false, network: true, silent: false, shape: crate::diagnostics::FaultShape::Connection,
    });
    assert_eq!(rig.toast(), "Your music server has been asked for too much at once. The music will carry on in 13 minutes.");
    assert!(!app.get_offline() && ctl.waits_for_server() && !ctl.retry_timer.running());

    // The wait is over (the timer's own call): both go.
    over.store(true, std::sync::atomic::Ordering::SeqCst);
    ctl.busy_over();
    assert!(!ctl.waits_for_server());
    rig.until("the rating sent", |ctl| *rated.lock().unwrap() == 1 && ctl.pending.borrow().is_empty());
    assert!(!app.get_offline());
}

/// A playlist the server makes by itself is played, queued and downloaded like any other;
/// nothing offers to change it, and what is tried all the same is said and not sent.
#[test]
fn a_playlist_the_server_makes_cannot_be_edited() {
    const FLOW: &str = "flow:6f0d2f2e";
    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch"]);
    let view = ctl.ui.global::<ui::View>();
    let offered = || ctl.ui.global::<ui::Menu>().get_entries().iter().map(|entry| entry.id.to_string()).collect::<Vec<_>>();
    ctl.set_track_sort(0);
    assert!(view.get_can_reorder());
    ctl.open_header_menu(0., 0.);
    assert!(offered().contains(&"rename".to_string()) && offered().contains(&"delete".to_string()));

    ctl.page.borrow_mut().playlist.as_mut().unwrap().id = FLOW.into();
    ctl.rebuild_tracks();
    assert!(!view.get_can_reorder());
    ctl.open_header_menu(0., 0.);
    assert!(offered().contains(&"add-queue".to_string()));
    assert!(!offered().contains(&"rename".to_string()) && !offered().contains(&"delete".to_string()));
    ctl.open_track_menu(0, 0., 0.);
    assert!(offered().contains(&"add-queue".to_string()) && !offered().contains(&"remove-playlist".to_string()));
    ctl.set_selection([0, 1].into());
    ctl.open_track_menu(0, 0., 0.);
    assert!(!offered().contains(&"remove-playlist".to_string()));
    ctl.remove_selection();
    assert!(rig.toast().contains("can't be changed"), "{}", rig.toast());
    // Dropped on it in the side bar.
    ctl.add_to_playlist(FLOW.into(), vec![song("cedar")]);
    rig.settle();
    assert!(rig.toast().contains("can't be changed"), "{}", rig.toast());
    assert_eq!(rig.asked("/rest/updatePlaylist") + rig.asked("/rest/createPlaylist"), 0);
    assert_eq!(rig.lib().playlist, ids(&["alder", "birch"]));
}

/// A5 (MUST 7): a song's menu left open while the phone reorders the playlist removes that
/// song, not the one now in its old place; if it has gone, nothing is removed and the person
/// is told; a selection's menu the same. On 3871d3b the remembered row was removed.
#[test]
fn c59_closing_a_menu_removes_the_songs_it_was_opened_on() {
    let rig = Rig::new(&[], &["alder", "birch", "cedar"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch", "cedar"]);
    let reorder = |to: &[&str]| {
        rig.lib().playlist = ids(to);
        rig.later(31_000);
        ctl.own_list_tick();
        rig.until("the phone's change taken in", |_| rig.shown() == ids(to));
        rig.settle();
    };
    // One song: the menu on alder; the phone moves birch into its place.
    ctl.open_track_menu(rig.row_of("alder"), 0., 0.);
    reorder(&["birch", "alder", "cedar"]);
    ctl.menu_activated("remove-playlist");
    rig.until("one song removed", |_| rig.lib().playlist.len() == 2);
    rig.settle();
    assert_eq!(rig.lib().playlist, ids(&["birch", "cedar"]), "the song now in the menu's row was removed");

    // Gone meanwhile: the menu on birch; the phone takes birch out.
    ctl.open_track_menu(rig.row_of("birch"), 0., 0.);
    reorder(&["cedar"]);
    ctl.menu_activated("remove-playlist");
    rig.settle();
    assert_eq!(rig.lib().playlist, ids(&["cedar"]), "something else was removed");
    assert!(rig.toast().contains("Nothing was removed"), "the person was not told: {}", rig.toast());

    // A selection: the menu on dogwood and elm; the phone puts fir first.
    rig.lib().playlist = ids(&["dogwood", "elm", "cedar"]);
    rig.later(31_000);
    ctl.own_list_tick();
    rig.until("taken in", |_| rig.shown() == ids(&["dogwood", "elm", "cedar"]));
    rig.settle();
    let (dogwood, elm) = (rig.row_of("dogwood"), rig.row_of("elm"));
    ctl.set_selection([dogwood, elm].into());
    ctl.open_track_menu(dogwood, 0., 0.);
    reorder(&["fir", "dogwood", "elm", "cedar"]);
    ctl.menu_activated("remove-playlist");
    rig.until("two songs removed", |_| rig.lib().playlist.len() == 2);
    rig.settle();
    assert_eq!(rig.lib().playlist, ids(&["fir", "cedar"]), "the selection's menu removed other songs");
}

/// C101: Delete takes what is lit. On c42b9e4c a click on one song, the menu of another put
/// away again, and Delete took the first.
#[test]
fn c101_delete_takes_the_songs_that_are_lit() {
    const ALL: [&str; 5] = ["alder", "birch", "cedar", "dogwood", "elm"];
    // Each: what is done, and what is left in the playlist after Delete.
    type Does = fn(&Rc<Controller>, &dyn Fn(&str) -> usize);
    let cases: [(&str, Does, &[&str]); 8] = [
        ("one clicked, the menu of another put away", |ctl, row| {
            ctl.track_clicked(row("alder"), false, false);
            ctl.open_track_menu(row("cedar"), 0., 0.);
            ctl.ui.global::<ui::Menu>().set_open(false);
        }, &["alder", "birch", "dogwood", "elm"]),
        ("the same, and then Down", |ctl, row| {
            ctl.sort_tracks(0, false);
            ctl.track_clicked(row("alder"), false, false);
            ctl.open_track_menu(row("cedar"), 0., 0.);
            ctl.ui.global::<ui::Menu>().set_open(false);
            ctl.move_selection(1, false);
        }, &["alder", "birch", "cedar", "elm"]),
        ("several, and the menu of one of them put away", |ctl, row| {
            ctl.track_clicked(row("alder"), false, false);
            ctl.track_clicked(row("cedar"), true, false);
            ctl.open_track_menu(row("alder"), 0., 0.);
            ctl.ui.global::<ui::Menu>().set_open(false);
        }, &["birch", "dogwood", "elm"]),
        ("several, and the menu of another put away", |ctl, row| {
            ctl.track_clicked(row("alder"), false, false);
            ctl.track_clicked(row("cedar"), true, false);
            ctl.open_track_menu(row("elm"), 0., 0.);
            ctl.ui.global::<ui::Menu>().set_open(false);
        }, &["alder", "birch", "cedar", "dogwood"]),
        ("one added with Ctrl and taken off again", |ctl, row| {
            ctl.track_clicked(row("alder"), false, false);
            ctl.track_clicked(row("cedar"), true, false);
            ctl.track_clicked(row("cedar"), true, false);
        }, &["birch", "cedar", "dogwood", "elm"]),
        ("the only one taken off with Ctrl", |ctl, row| {
            ctl.track_clicked(row("cedar"), false, false);
            ctl.track_clicked(row("cedar"), true, false);
        }, &ALL),
        ("from one to another with Shift", |ctl, row| {
            ctl.sort_tracks(0, false);
            ctl.track_clicked(row("birch"), false, false);
            ctl.track_clicked(row("dogwood"), false, true);
        }, &["alder", "elm"]),
        ("the keyboard, and Shift with Down", |ctl, row| {
            ctl.sort_tracks(0, false);
            ctl.track_clicked(row("alder"), false, false);
            ctl.move_selection(1, false);
            ctl.move_selection(1, true);
        }, &["alder", "dogwood", "elm"]),
    ];
    let mut wrong = Vec::new();
    let rig = Rig::new(&[], &ALL);
    rig.open_read(Route::Playlist("p".into()), &ALL);
    for (what, does, left) in cases {
        does(&rig.ctl, &|id| rig.row_of(id));
        rig.ctl.remove_selection();
        if left.len() < ALL.len() { rig.until(what, |_| rig.lib().playlist.len() < ALL.len()); }
        rig.settle();
        let now = rig.lib().playlist.clone();
        if now != ids(left) { wrong.push(format!("{what}: {now:?}")); }
        // All of them again, as put back on the phone.
        rig.lib().playlist = ids(&ALL);
        rig.later(31_000);
        rig.ctl.own_list_tick();
        rig.until("all of them again", |_| rig.ctl.tracks_model.row_count() == ALL.len());
        rig.settle();
        rig.ctl.clear_selection();
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A6 (MUST 12): the side bar is read once when the window comes to the front, at most once
/// in 30 s, and never while hidden. On 3871d3b it was read again 6 s later.
#[test]
fn c59_closing_the_side_bar_is_read_on_coming_to_the_front_at_most_every_thirty_seconds() {
    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    rig.open(Route::Settings);
    rig.settle();
    let reads = || rig.asked("/rest/getPlaylists");
    let before = reads();
    ctl.came_to_front();
    rig.until("read on coming to the front", |_| reads() == before + 1);
    rig.later(6_000);
    ctl.came_to_front();
    rig.settle();
    assert_eq!(reads(), before + 1, "read again within 30 s");
    rig.later(25_000);
    ctl.came_to_front();
    rig.until("read again after 30 s", |_| reads() == before + 2);
    ctl.ui.hide().unwrap();
    rig.later(60_000);
    ctl.came_to_front();
    rig.settle();
    assert_eq!(reads(), before + 2, "read while hidden");
}

/// A6 (MUST 12): an add to the playlist on screen that succeeds while the window is in the
/// tray asks for nothing until the window is back. On 3871d3b its success asked for the
/// playlist and the side bar while hidden.
#[test]
fn c59_closing_nothing_is_asked_while_hidden_even_from_a_success() {
    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder"]);
    rig.hold("/rest/updatePlaylist", 1);
    ctl.add_to_playlist("p".into(), vec![song("cedar")]);
    let add = rig.held("/rest/updatePlaylist");
    ctl.ui.hide().unwrap();
    let (list, sidebar) = (rig.asked("/rest/getPlaylist"), rig.asked("/rest/getPlaylists"));
    rig.release(add, Release::Answer);
    rig.until("added on the server", |_| rig.lib().playlist == ids(&["alder", "cedar"]));
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), list, "the playlist was asked for while hidden");
    assert_eq!(rig.asked("/rest/getPlaylists"), sidebar, "the side bar was asked for while hidden");
    ctl.ui.show().unwrap();
    ctl.came_to_front();
    rig.until("read on coming back", |_| rig.shown() == ids(&["alder", "cedar"]));
}

/// A6 (MUST 12): an answer on its way when Offline mode is switched on changes nothing kept.
/// On 3871d3b it replaced the kept copy.
#[test]
fn c59_closing_an_answer_on_its_way_when_offline_is_switched_on_changes_nothing() {
    let rig = Rig::new(&["alder"], &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &["alder"]);
    rig.until("the copy on disk", |_| rig.on_disk(LIKED) == Some(ids(&["alder"])));
    rig.lib().liked.insert(0, "zelkova".into());
    rig.hold("/rest/getStarred2", 1);
    ctl.refresh();
    let reading = rig.held("/rest/getStarred2");
    ctl.set_offline_mode(true);
    rig.release(reading, Release::Answer);
    rig.settle();
    rig.settle();
    assert_eq!(rig.kept(LIKED), Some(ids(&["alder"])), "kept in memory while offline");
    assert_eq!(rig.on_disk(LIKED), Some(ids(&["alder"])), "written to disk while offline");
}

/// A6 (MUST 12): a failed ask backs off (30 s, then longer), rather than asking at every
/// check. On 3871d3b it asked again 5 s later.
#[test]
fn c59_closing_a_failed_ask_backs_off() {
    let rig = Rig::new(&["alder"], &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &["alder"]);
    let reads = || rig.asked("/rest/getStarred2");
    let before = reads();
    rig.lib().refuse.insert("/rest/getStarred2".into(), 0);
    rig.later(31_000);
    ctl.own_list_tick();
    rig.until("asked, and refused", |_| reads() == before + 1);
    rig.settle();
    for _ in 0..5 {
        rig.later(5_000);
        ctl.own_list_tick();
        rig.settle();
    }
    assert_eq!(reads(), before + 1, "asked again within the back-off");
    rig.later(5_000);
    ctl.own_list_tick();
    rig.until("asked once the back-off has passed", |_| reads() == before + 2);
}

/// A6 (MUST 12): one ask per list out at a time, measured from when it truly started: one
/// waiting behind busy threads is never taken to be lost and asked again. On 3871d3b a second
/// was queued 60 s after the first was handed over.
#[test]
fn c59_closing_an_ask_waiting_for_a_thread_is_not_asked_again() {
    let rig = Rig::new(&["alder"], &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &["alder"]);
    let before = rig.asked("/rest/getStarred2");
    // Every thread for the server's answers busy.
    rig.hold("/rest/ping", usize::MAX);
    for _ in 0..4 {
        ctl.request(|client| client.ping().map(drop), |_, _| {});
    }
    rig.until("the threads busy", |_| rig.waiting("/rest/ping") == 4);
    rig.later(31_000);
    ctl.own_list_tick();
    for _ in 0..3 {
        rig.later(61_000);
        ctl.own_list_tick();
        rig.settle();
    }
    rig.stop("/rest/ping");
    rig.release_all("/rest/ping", Release::Answer);
    rig.until("the ask answered", |_| rig.asked("/rest/getStarred2") > before);
    rig.settle();
    assert_eq!(rig.asked("/rest/getStarred2"), before + 1, "asked again while the first waited for a thread");
}

/// A6 (MUST 12): opening a list within 5 s of a reading does not miss a change made then: it
/// is asked once the reading is 5 s old. On 3871d3b nothing was asked for 30 s.
#[test]
fn c59_closing_a_reopen_within_five_seconds_does_not_miss_a_change() {
    let rig = Rig::new(&["alder"], &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &["alder"]);
    rig.lib().liked.insert(0, "zelkova".into());
    rig.open(Route::Settings);
    rig.later(2_000);
    rig.open(Route::Liked);
    rig.settle();
    assert_eq!(rig.shown(), ids(&["alder"]));
    rig.later(3_000);
    ctl.own_list_tick();
    rig.until("the change read once the reading is 5 s old", |_| rig.shown() == ids(&["zelkova", "alder"]));
}

// ---- part A2: the replay of b72f739 -------------------------------------------------------

/// A2-1 (MUST 1): like, then unlike before the like is answered, then Quit; the like is
/// carried out after the app has gone; at the restart the server ends unliked, the heart is
/// empty and nothing stays written down. On b72f739 nothing was written down at Quit (and a
/// press replacing one written down was not), so the server kept the like.
/// Aurral lists a recording once for each album it is on, and keeps one heart for it. A heart
/// pressed on the second album shows on every row of the song, settles, and leaves all of them
/// again; Liked songs has it once.
#[test]
fn a_heart_pressed_on_a_songs_second_album_is_that_songs_heart() {
    const FIRST: &str = "song:recording:tide";
    const SECOND: &str = "album-song:18:recording:tide";
    let rig = Rig::new(&["alder"], &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &["alder"]);
    rig.lib().album = ids(&[SECOND, "cedar", FIRST]);
    rig.open_read(Route::Album("a".into()), &[SECOND, "cedar", FIRST]);
    on_bar(ctl, FIRST);
    let bar = || ctl.ui.global::<ui::Player>().get_track();
    let row = |id: &str| ctl.tracks_model.row_data(rig.row_of(id)).unwrap();
    rig.hold("/rest/star", 1);
    ctl.toggle_song_star(&song(SECOND));
    let sent = rig.held("/rest/star");
    for track in [row(FIRST), row(SECOND), bar()] {
        assert!(track.starred && track.star_pending, "every heart of it, on its way: {track:?}");
    }
    assert!(!row("cedar").starred);
    assert!(ctl.like_pending(FIRST) && ctl.like_pending(SECOND));
    rig.release(sent, Release::Answer);
    rig.until("settled", |ctl| !ctl.like_pending(SECOND));
    rig.settle();
    for track in [row(FIRST), row(SECOND), bar()] {
        assert!(track.starred && !track.star_pending, "{track:?}");
    }
    assert_eq!(rig.liked_on_server(), [FIRST, "alder"], "asked for as the recording");
    assert_eq!(rig.kept(LIKED).unwrap().len(), 2, "once in Liked songs");
    // Taken off by the other of its rows.
    ctl.toggle_song_star(&Song { starred: Some(String::new()), ..song(FIRST) });
    rig.until("settled", |ctl| !ctl.like_pending(FIRST));
    rig.settle();
    for track in [row(FIRST), row(SECOND), bar()] {
        assert!(!track.starred && !track.star_pending, "{track:?}");
    }
    assert_eq!(rig.kept(LIKED), Some(ids(&["alder"])));
    assert!(rig.written_down().is_empty());
}

#[test]
fn c59_a2_quit_with_an_unlike_behind_a_like_on_its_way_ends_unliked_after_a_restart() {
    let mut rig = Rig::new(&["alder"], &[]);
    rig.open_read(Route::Liked, &["alder"]);
    let birch = song("birch");
    rig.hold("/rest/star", 1);
    rig.ctl.toggle_song_star(&birch);
    let like = rig.held("/rest/star");
    rig.ctl.toggle_song_star(&birch);
    rig.restart();
    assert_eq!(rig.written_down(), vec![("birch".to_string(), false)], "the unlike written down at Quit");
    rig.release(like, Release::Answer);
    rig.until("the like carried out after Quit", |_| rig.liked_on_server().contains(&"birch".to_string()));
    rig.ctl.check_connection();
    rig.until("the server ends unliked", |_| !rig.liked_on_server().contains(&"birch".to_string()));
    rig.until("settled", |ctl| !ctl.like_pending("birch"));
    rig.settle();
    assert!(!rig.ctl.is_starred(&birch), "the heart");
    assert!(rig.written_down().is_empty(), "a settled press left on disk");
    assert_eq!(rig.liked_on_server(), ids(&["alder"]));
}

/// A2-1 (MUST 1): like in Offline mode (written down), back online (the like goes out),
/// unlike while it is out, both settle, restart: the old like is never sent again. On b72f739
/// the unlike replaced the written like in memory only, and the file kept the like, which the
/// restart sent again.
#[test]
fn c59_a2_an_offline_like_replayed_then_unliked_is_not_sent_again_after_a_restart() {
    let mut rig = Rig::new(&["alder"], &[]);
    rig.open_read(Route::Liked, &["alder"]);
    let birch = song("birch");
    rig.ctl.set_offline_mode(true);
    rig.ctl.toggle_song_star(&birch);
    assert_eq!(rig.written_down(), vec![("birch".to_string(), true)], "the offline like written down");
    rig.hold("/rest/star", 1);
    rig.ctl.set_offline_mode(false);
    let like = rig.held("/rest/star");
    rig.ctl.toggle_song_star(&birch);
    assert_eq!(rig.written_down(), vec![("birch".to_string(), false)], "the unlike replaced the written like on disk");
    rig.release(like, Release::Answer);
    rig.until("both settled", |ctl| !ctl.like_pending("birch") && !rig.liked_on_server().contains(&"birch".to_string()));
    rig.settle();
    assert!(rig.written_down().is_empty(), "a settled press left on disk");
    let sent = rig.asked("/rest/star") + rig.asked("/rest/unstar");
    rig.restart();
    rig.ctl.check_connection();
    rig.settle();
    rig.settle();
    assert_eq!(rig.asked("/rest/star") + rig.asked("/rest/unstar"), sent, "a press sent again after the restart");
    assert_eq!(rig.liked_on_server(), ids(&["alder"]));
    assert!(!rig.ctl.is_starred(&birch));
}

/// A2-2 (MUST 2): like on the bar online with its answer slow, Offline on, unlike on the bar,
/// Offline off, and only then the like's answer: the unlike goes out and nothing stays dimmed.
/// On b72f739 coming back skipped the song (its write was out) and the like's answer did not
/// send the held unlike: it stayed unsent and dimmed.
#[test]
fn c59_a2_an_unlike_made_offline_behind_a_slow_like_is_sent_when_its_answer_comes_after_coming_back() {
    let rig = Rig::new(&["alder"], &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &["alder"]);
    {
        let mut playback = ctl.playback.borrow_mut();
        playback.queue = vec![song("birch")];
        playback.order = vec![0];
        playback.cursor = 0;
    }
    rig.hold("/rest/star", 1);
    ctl.toggle_current_star();
    let like = rig.held("/rest/star");
    ctl.set_offline_mode(true);
    ctl.toggle_current_star();
    ctl.set_offline_mode(false);
    rig.until("back online", |ctl| !ctl.is_offline());
    rig.settle();
    rig.release(like, Release::Answer);
    rig.until("the unlike sent and taken", |_| rig.asked("/rest/unstar") == 1 && rig.liked_on_server() == ids(&["alder"]));
    rig.until("nothing dimmed", |ctl| !ctl.like_pending("birch"));
}

/// A2-2 (MUST 2): the same with the like's answer in while still offline, before Offline off.
#[test]
fn c59_a2_an_unlike_made_offline_behind_a_slow_like_is_sent_when_its_answer_comes_before_coming_back() {
    let rig = Rig::new(&["alder"], &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &["alder"]);
    {
        let mut playback = ctl.playback.borrow_mut();
        playback.queue = vec![song("birch")];
        playback.order = vec![0];
        playback.cursor = 0;
    }
    rig.hold("/rest/star", 1);
    ctl.toggle_current_star();
    let like = rig.held("/rest/star");
    ctl.set_offline_mode(true);
    ctl.toggle_current_star();
    rig.release(like, Release::Answer);
    rig.until("the like carried out", |_| rig.liked_on_server().contains(&"birch".to_string()));
    rig.settle();
    assert_eq!(rig.asked("/rest/unstar"), 0, "sent while offline");
    ctl.set_offline_mode(false);
    rig.until("the unlike sent and taken", |_| rig.asked("/rest/unstar") == 1 && rig.liked_on_server() == ids(&["alder"]));
    rig.until("nothing dimmed", |ctl| !ctl.like_pending("birch"));
}

/// A2-3 (MUST 3): a like with no answer is read back; a press made while the read-back is out
/// waits for it; a failed read-back is asked again after the lists' back-off (the timer's call,
/// made here at once); the newest press is what the server ends with. On b72f739 a failed
/// read-back was dropped and the song stayed unsent until a reconnect.
#[test]
fn c59_a2_a_failed_read_back_is_asked_again_and_a_press_meanwhile_waits_for_it() {
    let rig = Rig::new(&["alder"], &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &["alder"]);
    let birch = song("birch");
    rig.hold("/rest/star", 1);
    rig.hold("/rest/getSong", 1);
    ctl.toggle_song_star(&birch);
    let like = rig.held("/rest/star");
    rig.release(like, Release::DoneThenGarbage);
    let check = rig.held("/rest/getSong");
    ctl.toggle_song_star(&birch);
    rig.settle();
    assert_eq!(rig.asked("/rest/unstar"), 0, "a press sent while the read-back was out");
    rig.release(check, Release::Refuse(0));
    rig.until("asked again after a back-off", |ctl| ctl.likes.retries.borrow().contains_key("birch"));
    assert_eq!(rig.asked("/rest/unstar"), 0, "sent without knowing what the server has");
    ctl.retry_like_check("birch");
    rig.until("the server ends unliked", |_| rig.asked("/rest/unstar") == 1 && rig.liked_on_server() == ids(&["alder"]));
    rig.until("nothing dimmed", |ctl| !ctl.like_pending("birch"));
}

/// A2-4 (MUST 4): a reading that fails while a like is on its way (an answer to it would have
/// been passed over) changes nothing a person sees and nothing that paces later asks: no
/// "can't reach", no back-off; its slot is freed and the list is asked again as soon as the
/// like is answered. On b72f739 it backed off (and could say the server can't be reached).
#[test]
fn c59_a2_a_failed_reading_that_would_have_been_passed_over_changes_nothing() {
    let rig = Rig::new(&["alder"], &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &["alder"]);
    let reads = rig.asked("/rest/getStarred2");
    rig.hold("/rest/getStarred2", 1);
    rig.later(31_000);
    ctl.own_list_tick();
    let reading = rig.held("/rest/getStarred2");
    rig.hold("/rest/star", 1);
    ctl.toggle_song_star(&song("birch"));
    let like = rig.held("/rest/star");
    rig.release(reading, Release::Garbage);
    rig.settle();
    assert!(!ctl.unreachable.get(), "\"can't reach\" from a failure that would have been passed over");
    assert_eq!(ctl.ui.global::<ui::View>().get_error(), "", "an error painted");
    rig.release(like, Release::Answer);
    rig.until("asked again at once, without a back-off", |_| rig.asked("/rest/getStarred2") == reads + 2);
    rig.settle();
    assert_eq!(rig.shown(), ids(&["birch", "alder"]));
}

/// A2-5 (MUST 5): the window comes to the front with a slow side bar reading out; the playlist
/// is renamed here and the rename is done; then the old reading arrives. The new name stays,
/// and the side bar is right after one further reading. On b72f739 the old reading was taken
/// and the side bar went back to the old name.
#[test]
fn c59_a2_a_side_bar_reading_from_before_a_rename_here_is_not_taken() {
    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    ctl.wire_actions();
    rig.open(Route::Settings);
    rig.settle();
    let name = || ctl.playlists.borrow().iter().find(|p| p.id == "p").map(|p| p.name.clone());
    let reads = rig.asked("/rest/getPlaylists");
    rig.hold("/rest/getPlaylists", 1);
    ctl.came_to_front();
    let old = rig.held("/rest/getPlaylists");
    ctl.open_menu(Target::Playlist { id: "p".into(), name: "Porch".into() }, "Porch", Vec::new(), 0., 0.);
    ctl.menu_activated("rename");
    ctl.ui.global::<ui::Prompt>().invoke_confirmed("Veranda".into());
    rig.until("renamed on the server", |_| rig.lib().name == "Veranda");
    rig.settle();
    rig.release(old, Release::Answer);
    rig.settle();
    assert_ne!(name().as_deref(), Some("Porch"), "the old reading was taken");
    rig.until("one further reading, and the side bar right", |_| {
        rig.asked("/rest/getPlaylists") == reads + 2 && name().as_deref() == Some("Veranda")
    });
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylists"), reads + 2);
    assert_eq!(name().as_deref(), Some("Veranda"));
}

/// A2-5 (MUST 5): Ctrl+R pressed while a look at the playlist is out is owed, reloads the
/// playlist once that look ends, and asks Nexus for Recommended with `opening: false`.
#[test]
fn c59_a2_ctrl_r_during_a_reading_reloads_the_suggestions_once_it_ends() {
    use nexus_core::nexus::recommended::Answer as RecAnswer;

    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    let _lib = LibraryGuard::set(vec![song("fern"), song("gorse")]);
    let calls: Arc<Mutex<Vec<(String, bool)>>> = Arc::new(Mutex::new(Vec::new()));
    let next_answer: Arc<Mutex<Option<RecAnswer>>> = Arc::new(Mutex::new(Some(RecAnswer::Songs(ids(&["fern"])))));
    let _rec = {
        let calls = calls.clone();
        let next_answer = next_answer.clone();
        RecommendedTest::install(true, move |playlist, opening| {
            calls.lock().unwrap().push((playlist, opening));
            next_answer.lock().unwrap().clone()
        })
    };
    rig.open_read(Route::Playlist("p".into()), &["alder"]);
    rig.until("the first opening asked Nexus for Recommended", |ctl| shown_offer_ids(ctl) == ids(&["fern"]));
    assert_eq!(*calls.lock().unwrap(), vec![("p".to_string(), true)]);
    rig.hold("/rest/getPlaylist", 1);
    rig.later(31_000);
    ctl.own_list_tick();
    let look = rig.held("/rest/getPlaylist");
    rig.lib().playlist.push("cedar".into());
    *next_answer.lock().unwrap() = Some(RecAnswer::Songs(ids(&["gorse"])));
    ctl.refresh();
    rig.release(look, Release::Answer);
    rig.until("Ctrl+R reloaded list and Recommended once the look ended", |ctl| {
        rig.shown() == ids(&["alder", "cedar"]) && shown_offer_ids(ctl) == ids(&["gorse"])
    });
    assert_eq!(*calls.lock().unwrap(), vec![("p".to_string(), true), ("p".to_string(), false)]);
    assert_eq!(rig.asked("/rest/getSimilarSongs"), 0);
}

/// A2-6 (MUST 7): signing out and back in as the same person shares one order for the copies on
/// disk: a write queued before is not made over a newer one queued after, and a copy read
/// from the disk behind them is the newest. On b72f739 each sign-in had its own order, and the
/// older write could land last.
#[test]
fn c59_a2_signing_out_and_back_in_keeps_one_order_for_the_copies_on_disk() {
    let rig = Rig::new(&["alder"], &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &["alder"]);
    rig.until("the copy on disk", |_| rig.on_disk(LIKED) == Some(ids(&["alder"])));
    let page = |list: &[&str]| PageData { songs: list.iter().map(|id| song(id)).collect(), liked_songs: true, ..ctl.page.borrow().clone() };
    let gate = rig.hold_disk();
    ctl.keep_list(LIKED, &page(&["birch", "alder"]));
    ctl.own_lists.write_due.set(Some(Instant::now()));
    ctl.write_lists_due();
    // Out and back in as the same person: a new turn, the same folder.
    ctl.turn.set(ctl.turn.get() + 1);
    ctl.new_list_turn();
    ctl.keep_list(LIKED, &page(&["cedar", "alder"]));
    ctl.own_lists.write_due.set(Some(Instant::now()));
    ctl.write_lists_due();
    ctl.cache.borrow_mut().clear();
    assert!(ctl.read_kept(LIKED, None));
    drop(gate);
    rig.until("the copy read back", |_| rig.kept(LIKED).is_some());
    assert_eq!(rig.kept(LIKED), Some(ids(&["cedar", "alder"])), "read back");
    rig.settle();
    assert_eq!(rig.on_disk(LIKED), Some(ids(&["cedar", "alder"])), "an older write made last");
}

/// A2-6 (MUST 7): a copy read from the disk at a cold open is taken only by the rule every
/// writer goes by: one handed over while it was being read is newer, and the older copy on
/// disk is never drawn or kept.
#[test]
fn c59_a2_a_copy_read_from_the_disk_is_not_taken_over_a_newer_one() {
    let rig = Rig::new(&["birch", "alder"], &[]);
    let ctl = &rig.ctl;
    rig.lib().liked = ids(&["alder"]);
    rig.open_read(Route::Liked, &["alder"]);
    rig.until("the copy on disk", |_| rig.on_disk(LIKED) == Some(ids(&["alder"])));
    rig.lib().liked = ids(&["birch", "alder"]);
    rig.open(Route::Settings);
    ctl.cache.borrow_mut().clear();
    let gate = rig.hold_disk();
    rig.hold("/rest/getStarred2", 1);
    rig.open(Route::Liked);
    let page = PageData { songs: vec![song("birch"), song("alder")], liked_songs: true, title: "Liked songs".into(), ..Default::default() };
    ctl.keep_list(LIKED, &page);
    drop(gate);
    rig.until("the read done, and the page drawn", |ctl| ctl.own_lists.cold.borrow().is_empty() && !ctl.ui.global::<ui::View>().get_loading());
    assert_eq!(rig.shown(), ids(&["birch", "alder"]), "the older copy on disk drawn");
    assert_eq!(rig.kept(LIKED), Some(ids(&["birch", "alder"])), "the older copy on disk kept");
    rig.release_all("/rest/getStarred2", Release::Answer);
}

fn many(count: usize, prefix: &str) -> Vec<String> {
    (0..count).map(|n| format!("{prefix}{n:05}")).collect()
}

/// A2-7: a Liked songs of 20,000 songs is kept whatever its length, and opens in Offline mode
/// after a restart, read away from the window's thread. On b72f739 its copy was over 3 MiB and
/// not kept: "This list isn't kept on this PC".
#[test]
fn c59_a2_twenty_thousand_liked_songs_are_kept_and_open_offline_after_a_restart() {
    let all = many(20_000, "song");
    let refs: Vec<&str> = all.iter().map(String::as_str).collect();
    let mut rig = Rig::new(&refs, &[]);
    rig.open(Route::Liked);
    rig.until("the long list read", |_| rig.shown().len() == all.len());
    rig.until("its copy on disk", |_| rig.on_disk(LIKED).is_some_and(|kept| kept.len() == all.len()));
    let file = rig.ctl.pages_dir().unwrap().join(file_name(LIKED));
    assert!(std::fs::metadata(&file).unwrap().len() > 3 * 1024 * 1024, "over the old bound");
    rig.restart();
    rig.ctl.set_offline_mode(true);
    rig.settle();
    // (At the start of a session it is read into memory as the account is entered; here the
    // read from disk at the opening itself is tried too.)
    rig.until("read into memory at the start", |_| rig.kept(LIKED).is_some_and(|kept| kept.len() == all.len()));
    rig.ctl.cache.borrow_mut().clear();
    rig.open(Route::Liked);
    rig.until("opened in Offline mode", |_| rig.shown() == all && !rig.ctl.ui.global::<ui::View>().get_loading());
    assert_eq!(rig.ctl.ui.global::<ui::View>().get_error(), "");
}

/// A2-7: quick likes on a long Liked songs rewrite its copy once per burst, not once per press,
/// and the copy ends as the last press left it.
#[test]
fn c59_a2_quick_likes_on_a_long_list_write_its_copy_once_per_burst() {
    let all = many(3_000, "song");
    let refs: Vec<&str> = all.iter().map(String::as_str).collect();
    let rig = Rig::new(&refs, &[]);
    let ctl = &rig.ctl;
    rig.open(Route::Liked);
    rig.until("the long list read", |_| rig.shown().len() == all.len());
    rig.until("its copy on disk", |_| rig.on_disk(LIKED).is_some_and(|kept| kept.len() == all.len()));
    let before = ctl.own_lists.disk_writes.load(std::sync::atomic::Ordering::SeqCst);
    let extra = many(20, "new");
    for id in &extra {
        ctl.toggle_song_star(&song(id));
    }
    let mut want: Vec<String> = extra.iter().rev().cloned().collect();
    want.extend(all.iter().cloned());
    rig.until("the copy on disk as the last press left it", |_| rig.on_disk(LIKED) == Some(want.clone()));
    rig.settle();
    let writes = ctl.own_lists.disk_writes.load(std::sync::atomic::Ordering::SeqCst) - before;
    assert!(writes <= 2, "{writes} writes for 20 quick presses");
}

/// A2-7: how long a long list's copy takes to write and read back, and a like on a Liked songs
/// of 20,000 songs on the window's thread. Run by hand, in release:
/// `cargo test --release -p nexus-music --bin nexus-music -- c59_a2_measure --ignored --nocapture`
#[test]
#[ignore]
fn c59_a2_measure_long_lists_on_disk() {
    let folder = std::env::temp_dir().join(crate::config::temp_for(Path::new("nexus-c59-measure")));
    let realistic = realistic_song;
    for count in [5_000, 20_000] {
        let page = PageData { songs: (0..count).map(realistic).collect(), liked_songs: true, ..Default::default() };
        let file = folder.join(format!("liked-{count}.json"));
        let started = Instant::now();
        assert!(store_page_within(&file, &page, None));
        let write = started.elapsed();
        let bytes = std::fs::metadata(&file).unwrap().len();
        let started = Instant::now();
        let (_, read) = read_page(&file).unwrap();
        let cold = started.elapsed();
        assert_eq!(read.songs.len(), count);
        eprintln!("{count} songs: {:.1} MiB on disk, written in {write:?}, read back in {cold:?}", bytes as f64 / 1048576.0);
    }
    let _ = std::fs::remove_dir_all(&folder);
    let all = many(20_000, "song");
    let refs: Vec<&str> = all.iter().map(String::as_str).collect();
    let rig = Rig::new(&refs, &[]);
    let ctl = &rig.ctl;
    rig.open(Route::Liked);
    rig.until("the long list read", |_| rig.shown().len() == all.len());
    rig.until("its copy on disk", |_| rig.on_disk(LIKED).is_some_and(|kept| kept.len() == all.len()));
    rig.settle();
    for (place, open) in [("on screen", true), ("not on screen", false)] {
        if !open {
            rig.open(Route::Settings);
            rig.settle();
        }
        let started = Instant::now();
        ctl.toggle_song_star(&song(&format!("press-{place}")));
        let press = started.elapsed();
        rig.until("the press settled", |ctl| !ctl.like_pending(&format!("press-{place}")));
        eprintln!("a like on Liked songs of 20,000 ({place}): {press:?} on the window's thread");
    }
}

/// R1 (the last replay's MUST 1): a press made in Offline mode is shown as not saved yet at once,
/// on the bar and on every row already drawn, and the words said at the press do not claim it is
/// saved. On 6d5ee33 the bar and the row showed a full heart with no sign, and "Added to Liked
/// songs", though nothing was sent.
#[test]
fn c59_r1_an_offline_press_shows_not_saved_yet_on_the_bar_and_every_row_at_once() {
    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch"]);
    let player = ctl.ui.global::<ui::Player>();
    player.set_track_id("alder".into());
    player.set_track(ctl.track_row(&song("alder")));
    ctl.set_offline_mode(true);
    // (Offline mode opens Downloads: back to the playlist, drawn from its kept copy.)
    rig.open(Route::Playlist("p".into()));
    rig.until("the playlist drawn", |_| rig.shown() == ids(&["alder", "birch"]));
    rig.settle();
    ctl.toggle_song_star(&song("alder"));
    let row = ctl.tracks_model.row_data(rig.row_of("alder")).unwrap();
    assert!(row.starred && row.star_pending, "the row drawn before the press: {row:?}");
    let track = player.get_track();
    assert!(track.starred && track.star_pending, "the bar");
    assert!(rig.toast().contains("not saved yet"), "the words: {}", rig.toast());
    rig.settle();
    assert_eq!(rig.asked("/rest/star"), 0, "nothing sent in Offline mode");
}

/// R2 (the last replay's MUST 2): a Ctrl+R pressed while slow readings are out, and those
/// readings fail once: the Ctrl+R is still done, as a Ctrl+R, without waiting out the back-off
/// and with nothing else touched; the side bar and the page come right. On 6d5ee33 the owed
/// readings were held behind the back-off with nothing to wake them.
#[test]
fn c59_r2_a_ctrl_r_owed_behind_failed_readings_is_still_done() {
    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder"]);
    let name = || ctl.playlists.borrow().iter().find(|p| p.id == "p").map(|p| p.name.clone());
    rig.hold("/rest/getPlaylists", 1);
    rig.hold("/rest/getPlaylist", 1);
    rig.later(31_000);
    ctl.came_to_front();
    let side = rig.held("/rest/getPlaylists");
    let page = rig.held("/rest/getPlaylist");
    {
        let mut library = rig.lib();
        library.name = "Veranda".into();
        library.playlist.push("cedar".into());
    }
    ctl.refresh();
    rig.release(side, Release::Garbage);
    rig.release(page, Release::Garbage);
    rig.until("the side bar right", |_| name().as_deref() == Some("Veranda"));
    rig.until("the page right", |_| rig.shown() == ids(&["alder", "cedar"]));
    assert!(!ctl.unreachable.get());
}

/// R2: an automatic side bar reading owed while one is out, and that one fails: it is asked by
/// itself once the back-off allows, without the window being brought to the front again. On
/// 6d5ee33 nothing woke for it, and the side bar kept the old name.
#[test]
fn c59_r2_an_owed_side_bar_reading_held_back_by_a_failure_is_asked_once_the_back_off_allows() {
    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    rig.open(Route::Settings);
    rig.settle();
    let name = || ctl.playlists.borrow().iter().find(|p| p.id == "p").map(|p| p.name.clone());
    rig.hold("/rest/getPlaylists", 1);
    rig.later(31_000);
    ctl.came_to_front();
    let first = rig.held("/rest/getPlaylists");
    rig.lib().name = "Veranda".into();
    // The server back: a reading of the side bar is owed while one is out.
    ctl.lists_back_online();
    rig.release(first, Release::Garbage);
    rig.settle();
    assert_ne!(name().as_deref(), Some("Veranda"), "asked inside the back-off");
    let asked = rig.asked("/rest/getPlaylists");
    rig.later(31_000);
    rig.until("asked by itself once the back-off allows", |_| name().as_deref() == Some("Veranda"));
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylists"), asked + 1);
}

/// R3 (the last replay's MUST 3): Ctrl+R while a list's copy is still being read from the disk
/// never leaves "This list isn't kept on this PC" or a network error standing over the copy that
/// then comes: it is drawn when it comes, and online the forced reading still goes out. On
/// 6d5ee33 the error stayed and the copy was not drawn until the page was opened again.
#[test]
fn c59_r3_ctrl_r_while_a_copy_is_read_from_the_disk_draws_it_when_it_comes_online() {
    ctrl_r_during_a_cold_read(false);
}

/// R3, in Offline mode.
#[test]
fn c59_r3_ctrl_r_while_a_copy_is_read_from_the_disk_draws_it_when_it_comes_offline() {
    ctrl_r_during_a_cold_read(true);
}

fn ctrl_r_during_a_cold_read(offline: bool) {
    {
        let rig = Rig::new(&[], &["alder", "birch"]);
        let ctl = &rig.ctl;
        let route = Route::Playlist("p".into());
        rig.open_read(route.clone(), &["alder", "birch"]);
        rig.until("the copy on disk", |_| rig.on_disk("playlist:p") == Some(ids(&["alder", "birch"])));
        rig.open(Route::Settings);
        ctl.cache.borrow_mut().clear();
        if offline {
            ctl.set_offline_mode(true);
            rig.settle();
        }
        let asked = rig.asked("/rest/getPlaylist");
        if !offline {
            rig.hold("/rest/getPlaylist", 1);
        }
        let gate = rig.hold_disk();
        rig.open(route.clone());
        ctl.refresh();
        if !offline {
            let forced = rig.held("/rest/getPlaylist");
            rig.release(forced, Release::Garbage);
        }
        rig.settle();
        let view = ctl.ui.global::<ui::View>();
        assert_eq!(view.get_error(), "", "offline {offline}: said while its copy is coming");
        drop(gate);
        rig.until("the copy drawn when it came", |_| rig.shown() == ids(&["alder", "birch"]) && !view.get_loading());
        rig.settle();
        assert_eq!(view.get_error(), "", "offline {offline}: an error left over the copy");
        if !offline {
            assert_eq!(rig.asked("/rest/getPlaylist"), asked + 1, "the forced reading went out");
        }
    }
}

/// B1 (MUST 8): a song followed from another device carries no like; its heart on the player
/// bar (and the taskbar's) is what Liked songs says, read for it in a shown window, and it
/// follows an unlike made on that device within one further reading. On 6d5ee33 it was empty
/// for a song liked on the server.
#[test]
fn c59_b1_a_followed_songs_heart_is_liked_songs_word_and_follows_an_unlike_there() {
    let rig = Rig::new(&["birch"], &[]);
    let ctl = &rig.ctl;
    rig.open(Route::Settings);
    rig.settle();
    ctl.set_link_steering(true);
    let player = ctl.ui.global::<ui::Player>();
    let followed = Song { id: "birch".into(), title: "Birch".into(), artist: "Wren".into(), ..Default::default() };
    player.set_track_id("birch".into());
    player.set_track(ctl.track_row(&followed));
    ctl.sync_tray();
    let reads = rig.asked("/rest/getStarred2");
    ctl.hearts_look();
    rig.until("Liked songs read for the heart", |_| player.get_track().starred);
    assert_eq!(rig.asked("/rest/getStarred2"), reads + 1);
    assert!(ctl.tray_state.borrow().as_ref().is_some_and(|state| state.starred), "the taskbar's like");
    // Not read again inside 30 s.
    ctl.hearts_look();
    rig.settle();
    assert_eq!(rig.asked("/rest/getStarred2"), reads + 1);
    // Unliked on the other device: the next reading has it.
    rig.lib().liked.clear();
    rig.later(31_000);
    ctl.hearts_look();
    rig.until("the heart follows the unlike made there", |_| !player.get_track().starred);
    assert!(ctl.tray_state.borrow().as_ref().is_some_and(|state| !state.starred), "the taskbar's like");
    ctl.set_link_steering(false);
}

/// D5 (MUST 1): the hearts in an open search popup follow the one source: a song unliked on
/// the other device shows empty in the popup once Liked songs is read, as in the player bar,
/// and a press anywhere shows there at once. On 3aee909 the popup kept the heart it was
/// built with until the search was made again.
#[test]
fn c59_d5_the_open_search_popups_hearts_follow_the_one_source() {
    use slint::Model as _;
    let rig = Rig::new(&["birch"], &[]);
    let ctl = &rig.ctl;
    rig.open(Route::Settings);
    rig.settle();
    ctl.set_link_steering(true);
    let player = ctl.ui.global::<ui::Player>();
    let birch = Song { id: "birch".into(), title: "Birch".into(), artist: "Wren".into(), ..Default::default() };
    player.set_track_id("birch".into());
    player.set_track(ctl.track_row(&birch));
    ctl.hearts_look();
    rig.until("liked", |_| player.get_track().starred);
    // The popup open on Birch, as `search_preview` builds it.
    *ctl.suggestions.borrow_mut() = vec![crate::controller::Suggestion::Song(birch.clone())];
    let search = ctl.ui.global::<ui::Search>();
    let item = ui::Suggestion { kind: 2, title: "Birch".into(), liked: true, ..Default::default() };
    search.set_items(slint::ModelRc::new(slint::VecModel::from(vec![item])));
    search.set_open(true);
    let popup = || search.get_items().row_data(0).unwrap().liked;
    rig.lib().liked.clear();
    rig.later(31_000);
    ctl.hearts_look();
    rig.until("the bar's heart empty", |_| !player.get_track().starred);
    assert!(!popup(), "the popup's heart follows the reading");
    // A press (a row's heart, on the song): the popup at once.
    ctl.toggle_song_star(&birch);
    assert!(popup(), "the popup's heart follows a press");
    rig.settle();
    ctl.set_link_steering(false);
}

/// B1: a song unliked on another device: once Liked songs is read, the player bar and every row
/// show it empty, a kept page's own word for the song notwithstanding; and liked there, full.
/// On 6d5ee33 the album's or playlist's rows kept the song's old word.
#[test]
fn c59_b1_every_heart_follows_liked_songs_as_last_read_over_a_kept_pages_word() {
    let rig = Rig::new(&["alder"], &["alder", "birch"]);
    let ctl = &rig.ctl;
    let route = Route::Playlist("p".into());
    rig.open_read(route.clone(), &["alder", "birch"]);
    let row = |id: &str| ctl.tracks_model.row_data(rig.row_of(id)).unwrap().starred;
    assert!(row("alder") && !row("birch"));
    let player = ctl.ui.global::<ui::Player>();
    player.set_track_id("alder".into());
    player.set_track(ctl.track_row(&ctl.page.borrow().songs[0].clone()));
    assert!(player.get_track().starred);
    // On the phone: alder unliked, birch liked.
    rig.lib().liked = ids(&["birch"]);
    rig.open_read(Route::Liked, &["birch"]);
    assert!(!player.get_track().starred, "the bar");
    // The playlist from its kept copy (whose songs still say alder is liked).
    rig.open(route);
    rig.until("the playlist drawn", |_| rig.shown() == ids(&["alder", "birch"]));
    assert!(!row("alder"), "a row from the kept page's word");
    assert!(row("birch"));
}

/// B2 / C71 R3: online, a song taken out of a playlist dims while waiting (counts and copies
/// stay as the server has them, no "Removed" toast yet); once the server says yes, it leaves
/// its rows, counts, side bar, and both copies together with the Undo toast.
#[test]
fn c59_b2_a_removal_shows_at_once_in_the_rows_the_counts_and_both_copies() {
    let rig = Rig::new(&[], &["alder", "birch", "cedar"]);
    let ctl = &rig.ctl;
    let key = "playlist:p";
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch", "cedar"]);
    rig.until("the copy on disk", |_| rig.on_disk(key) == Some(ids(&["alder", "birch", "cedar"])));
    let listed = || ctl.playlists.borrow().iter().find(|p| p.id == "p").map(|p| p.song_count);
    ctl.reload_playlists();
    rig.until("the side bar read", |_| listed() == Some(3));
    rig.hold("/rest/updatePlaylist", 1);
    ctl.open_track_menu(rig.row_of("birch"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    let write = rig.held("/rest/updatePlaylist");
    // While waiting: row stays dimmed, counts and copies stay as the server has them, no "Removed" toast.
    assert_eq!(rig.shown(), ids(&["alder", "birch", "cedar"]), "row stays until server says yes");
    assert!(ctl.tracks_model.row_data(rig.row_of("birch")).unwrap().removing, "waiting row is dimmed");
    assert!(ctl.page.borrow().meta.starts_with("3 songs"), "count stays: {}", ctl.page.borrow().meta);
    assert_eq!(listed(), Some(3), "side bar count stays");
    assert!(!rig.toast().contains("Removed"), "never claims Removed before server says yes: {}", rig.toast());
    rig.release(write, Release::Answer);
    rig.until("done on the server", |_| rig.lib().playlist == ids(&["alder", "cedar"]));
    rig.until("rows updated after yes", |_| rig.shown() == ids(&["alder", "cedar"]));
    assert!(ctl.page.borrow().meta.starts_with("2 songs"), "the count: {}", ctl.page.borrow().meta);
    assert_eq!(listed(), Some(2), "the side bar's count");
    assert_eq!(rig.kept(key), Some(ids(&["alder", "cedar"])), "the copy in memory");
    rig.until("the copy on disk", |_| rig.on_disk(key) == Some(ids(&["alder", "cedar"])));
    assert!(rig.toast().contains("Removed from the playlist"), "toast with Undo after yes: {}", rig.toast());
    assert!(ctl.undo.borrow().is_some(), "Undo armed after yes");
}

/// B2: online, songs added to a playlist go into its rows (if on screen), its count, the side
/// bar's count and both copies at once, before the server has answered; and the same for a
/// playlist kept but not on screen. On 6d5ee33 the kept copy stayed old until a reading.
#[test]
fn c59_b2_an_add_shows_at_once_wherever_the_playlist_is_shown() {
    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    let key = "playlist:p";
    rig.open_read(Route::Playlist("p".into()), &["alder"]);
    let listed = || ctl.playlists.borrow().iter().find(|p| p.id == "p").map(|p| p.song_count);
    ctl.reload_playlists();
    rig.until("the side bar read", |_| listed() == Some(1));
    rig.hold("/rest/updatePlaylist", 1);
    ctl.add_to_playlist("p".into(), vec![song("birch")]);
    let write = rig.held("/rest/updatePlaylist");
    assert_eq!(rig.shown(), ids(&["alder", "birch"]), "the rows");
    assert!(ctl.page.borrow().meta.starts_with("2 songs"), "the count: {}", ctl.page.borrow().meta);
    assert_eq!(listed(), Some(2), "the side bar's count");
    assert_eq!(rig.kept(key), Some(ids(&["alder", "birch"])), "the copy in memory");
    rig.until("the copy on disk", |_| rig.on_disk(key) == Some(ids(&["alder", "birch"])));
    rig.release(write, Release::Answer);
    rig.until("done on the server", |_| rig.lib().playlist == ids(&["alder", "birch"]));
    rig.settle();
    // Not on screen: its kept copy and the side bar.
    rig.open(Route::Settings);
    rig.settle();
    rig.hold("/rest/updatePlaylist", 1);
    ctl.add_to_playlist("p".into(), vec![song("cedar")]);
    let write = rig.held("/rest/updatePlaylist");
    assert_eq!(rig.kept(key), Some(ids(&["alder", "birch", "cedar"])), "the copy in memory");
    assert_eq!(listed(), Some(3), "the side bar's count");
    rig.until("the copy on disk", |_| rig.on_disk(key) == Some(ids(&["alder", "birch", "cedar"])));
    rig.release(write, Release::Answer);
    rig.until("done on the server", |_| rig.lib().playlist.len() == 3);
    rig.settle();
}

/// D1 (MUST 3, a regression of af08997): an add the server does not take leaves everything as
/// it was before the press: the rows, the count and summary, the side bar, the queue playing
/// from the playlist, the copy in memory and the one on disk, and the person is told it was not
/// added. The connection goes after the duplicate check and the reading after the failure fails
/// too: nothing changes, and the playlist opened later in Offline mode is as it was. On 3aee909
/// the new row stayed on screen and the kept copy was deleted.
#[test]
fn c59_d1_an_add_not_taken_leaves_everything_as_before_even_when_the_reading_fails_too() {
    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    let key = "playlist:p";
    let route = Route::Playlist("p".into());
    rig.open_read(route.clone(), &["alder"]);
    let listed = || ctl.playlists.borrow().iter().find(|p| p.id == "p").map(|p| p.song_count);
    ctl.reload_playlists();
    rig.until("the side bar read", |_| listed() == Some(1));
    rig.until("the copy on disk", |_| rig.on_disk(key) == Some(ids(&["alder"])));
    let meta = ctl.page.borrow().meta.clone();
    {
        let mut playback = ctl.playback.borrow_mut();
        playback.queue = vec![song("alder")];
        playback.origins = vec![Some(0)];
        playback.order = vec![0];
        playback.cursor = 0;
        playback.source = key.into();
        playback.source_list = ids(&["alder"]);
    }
    let queue = || ctl.playback.borrow().queue.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
    rig.hold("/rest/updatePlaylist", 1);
    ctl.add_to_playlist("p".into(), vec![song("birch")]);
    let write = rig.held("/rest/updatePlaylist");
    assert_eq!(rig.shown(), ids(&["alder", "birch"]), "shown at once");
    assert!(queue().contains(&"birch".to_string()), "the queue followed: {:?}", queue());
    // The connection goes: the add's answer never comes, and the reading after it fails too.
    rig.lib().refuse.insert("/rest/getPlaylist".into(), 0);
    rig.release(write, Release::Garbage);
    rig.until("told", |_| rig.toast().contains("Not added to"));
    rig.settle();
    assert_eq!(rig.shown(), ids(&["alder"]), "the rows");
    assert_eq!(ctl.page.borrow().meta, meta, "the count and summary");
    assert_eq!(listed(), Some(1), "the side bar's count");
    assert_eq!(queue(), ids(&["alder"]), "the queue");
    assert_eq!(rig.kept(key), Some(ids(&["alder"])), "the copy in memory");
    rig.until("the copy on disk", |_| rig.on_disk(key) == Some(ids(&["alder"])));
    assert_eq!(rig.lib().playlist, ids(&["alder"]), "not on the server");
    // Later, in Offline mode: the playlist as it was.
    ctl.set_offline_mode(true);
    rig.open(Route::Settings);
    rig.open(route);
    rig.until("drawn offline as it was", |_| rig.shown() == ids(&["alder"]));
    assert_eq!(ctl.page.borrow().meta, meta, "offline: the count and summary");
}

/// D1: an add not taken while another add to the same playlist, made here meanwhile, was:
/// the other stands, only the failed one is taken out. And an add whose answer is lost but
/// which was done: taken out at once, then shown by the next reading, never added twice.
#[test]
fn c59_d1_only_the_add_not_taken_is_undone_and_one_done_after_all_comes_back_once() {
    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    let key = "playlist:p";
    rig.open_read(Route::Playlist("p".into()), &["alder"]);
    rig.hold("/rest/updatePlaylist", 1);
    ctl.add_to_playlist("p".into(), vec![song("birch")]);
    let write = rig.held("/rest/updatePlaylist");
    ctl.add_to_playlist("p".into(), vec![song("cedar")]);
    rig.until("the other add done", |_| rig.lib().playlist == ids(&["alder", "cedar"]));
    assert_eq!(rig.shown(), ids(&["alder", "birch", "cedar"]));
    rig.release(write, Release::Refuse(0));
    rig.until("told", |_| rig.toast().contains("Not added to"));
    rig.until("the failed add taken out", |_| rig.shown() == ids(&["alder", "cedar"]));
    rig.settle();
    assert_eq!(rig.shown(), ids(&["alder", "cedar"]), "the other add stands");
    assert_eq!(rig.kept(key), Some(ids(&["alder", "cedar"])), "the copy in memory");
    rig.until("the copy on disk", |_| rig.on_disk(key) == Some(ids(&["alder", "cedar"])));

    // Done, but its answer lost: out at once, back by the reading, once.
    rig.hold("/rest/updatePlaylist", 1);
    ctl.add_to_playlist("p".into(), vec![song("dogwood")]);
    let write = rig.held("/rest/updatePlaylist");
    rig.release(write, Release::DoneThenGarbage);
    rig.until("told", |_| rig.toast().contains("Not added to"));
    rig.until("shown by the next reading", |_| rig.shown() == ids(&["alder", "cedar", "dogwood"]));
    rig.settle();
    assert_eq!(rig.lib().playlist, ids(&["alder", "cedar", "dogwood"]), "added once");
    assert_eq!(rig.kept(key), Some(ids(&["alder", "cedar", "dogwood"])));
}

/// Aurral keeps a song once: one that is in the playlist is said to be, and nothing is sent; of
/// several, the others go in; and "not found" on an add says that the playlist is gone.
#[test]
fn an_add_leaves_out_what_the_playlist_has() {
    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch"]);
    ctl.add_to_playlist("p".into(), vec![song("birch")]);
    rig.until("told", |_| rig.toast() == "Already in this playlist");
    rig.settle();
    assert_eq!((rig.asked("/rest/updatePlaylist"), rig.shown()), (0, ids(&["alder", "birch"])));

    ctl.add_to_playlist("p".into(), vec![song("cedar"), song("alder"), song("cedar")]);
    rig.until("told", |_| rig.toast().starts_with("Added to"));
    rig.settle();
    assert_eq!(rig.lib().playlist, ids(&["alder", "birch", "cedar"]));
    assert_eq!(rig.shown(), ids(&["alder", "birch", "cedar"]));
    assert!(!rig.toast().contains(crate::ids::LEFT_OUT));

    // With them, one that Aurral picked for a playlist of its own: left out, and that is said.
    ctl.add_to_playlist("p".into(), vec![song("flow-song:6f0d2f2e:1"), song("elder")]);
    rig.until("told", |_| rig.toast().starts_with("Added to") && rig.toast().ends_with(crate::ids::LEFT_OUT));
    rig.settle();
    assert_eq!(rig.lib().playlist, ids(&["alder", "birch", "cedar", "elder"]));
    ctl.add_to_playlist("p".into(), vec![song("elder"), song("flow-song:6f0d2f2e:1")]);
    rig.until("told", |_| rig.toast() == format!("Already in this playlist. {}", crate::ids::LEFT_OUT));

    rig.hold("/rest/updatePlaylist", 1);
    ctl.add_to_playlist("p".into(), vec![song("dogwood")]);
    let write = rig.held("/rest/updatePlaylist");
    rig.lib().deleted = true;
    rig.release(write, Release::Refuse(70));
    rig.until("told", |_| rig.toast().contains("That playlist is no longer on your server."));
}

/// D1 / C71 R3: a removal the server does not take un-dims the row, keeps counts and copies
/// intact, and tells the person; no Undo was ever armed.
#[test]
fn c59_d1_a_removal_not_taken_puts_the_song_back_and_keeps_the_copy() {
    let rig = Rig::new(&[], &["alder", "birch", "cedar"]);
    let ctl = &rig.ctl;
    let key = "playlist:p";
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch", "cedar"]);
    rig.until("the copy on disk", |_| rig.on_disk(key) == Some(ids(&["alder", "birch", "cedar"])));
    let meta = ctl.page.borrow().meta.clone();
    rig.hold("/rest/updatePlaylist", 1);
    ctl.open_track_menu(rig.row_of("birch"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    let write = rig.held("/rest/updatePlaylist");
    assert_eq!(rig.shown(), ids(&["alder", "birch", "cedar"]), "row stays while waiting");
    assert!(ctl.tracks_model.row_data(rig.row_of("birch")).unwrap().removing, "dimmed while waiting");
    rig.lib().refuse.insert("/rest/getPlaylist".into(), 0);
    rig.release(write, Release::Refuse(0));
    rig.until("told", |_| rig.toast().contains("Not removed"));
    rig.settle();
    assert_eq!(rig.shown(), ids(&["alder", "birch", "cedar"]), "still where it was");
    assert!(!ctl.tracks_model.row_data(rig.row_of("birch")).unwrap().removing, "un-dimmed after refusal");
    assert_eq!(ctl.page.borrow().meta, meta, "the count and summary");
    assert_eq!(rig.kept(key), Some(ids(&["alder", "birch", "cedar"])), "the copy in memory");
    rig.until("the copy on disk", |_| rig.on_disk(key) == Some(ids(&["alder", "birch", "cedar"])));
    assert!(ctl.undo.borrow().is_none(), "no Undo left");
}

/// B2: in Offline mode a playlist edit is not held: adding, taking out and moving are refused in
/// words at once, and nothing changes on screen or on disk. On 6d5ee33 a removal vanished at
/// first, then came back with "That didn't save" and the kept copy dropped.
#[test]
fn c59_b2_offline_a_playlist_edit_is_refused_in_words_and_changes_nothing() {
    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    let key = "playlist:p";
    let route = Route::Playlist("p".into());
    rig.open_read(route.clone(), &["alder", "birch"]);
    rig.until("the copy on disk", |_| rig.on_disk(key) == Some(ids(&["alder", "birch"])));
    ctl.set_offline_mode(true);
    rig.open(route);
    rig.until("the playlist drawn", |_| rig.shown() == ids(&["alder", "birch"]));
    rig.settle();
    let asked = rig.lib().asked.values().sum::<usize>();
    ctl.open_track_menu(rig.row_of("birch"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    assert!(rig.toast().contains("can't be changed in Offline mode"), "{}", rig.toast());
    assert_eq!(rig.shown(), ids(&["alder", "birch"]));
    ctl.ui.global::<ui::Toast>().set_text("".into());
    ctl.add_to_playlist("p".into(), vec![song("cedar")]);
    assert!(rig.toast().contains("can't be changed in Offline mode"), "{}", rig.toast());
    rig.settle();
    assert_eq!(rig.shown(), ids(&["alder", "birch"]), "the rows");
    assert_eq!(rig.kept(key), Some(ids(&["alder", "birch"])), "the copy in memory");
    assert_eq!(rig.on_disk(key), Some(ids(&["alder", "birch"])), "the copy on disk");
    assert_eq!(rig.lib().asked.values().sum::<usize>(), asked, "nothing sent");
}

/// B3 (MUST 5): on a PC that never kept Liked songs, a like made offline shows in Liked songs
/// opened offline, with a word that the rest is not on this PC (not an error); and when the
/// server refuses that like once it is back, the heart, the rows and Liked songs go back and
/// the person is told. On 6d5ee33 Liked songs showed "This list isn't kept on this PC".
#[test]
fn c59_b3_an_offline_like_shows_in_liked_songs_never_kept_and_a_refusal_takes_it_back_everywhere() {
    let rig = Rig::new(&["alder"], &["birch"]);
    let ctl = &rig.ctl;
    let route = Route::Playlist("p".into());
    rig.open_read(route.clone(), &["birch"]);
    ctl.set_offline_mode(true);
    rig.open(route.clone());
    rig.until("the playlist drawn", |_| rig.shown() == ids(&["birch"]));
    let birch = ctl.page.borrow().songs[0].clone();
    ctl.toggle_song_star(&birch);
    rig.settle();
    let view = ctl.ui.global::<ui::View>();
    rig.open(Route::Liked);
    rig.until("Liked songs drawn from what is known", |_| rig.shown() == ids(&["birch"]) && !view.get_loading());
    rig.settle();
    assert_eq!(view.get_error(), "", "an error over what is known");
    assert!(ctl.page.borrow().notice.contains("isn't kept on this PC"), "the word: {}", ctl.page.borrow().notice);
    assert!(ctl.like_pending("birch") && ctl.is_starred(&birch));
    // Back online, and the server refuses the held like.
    rig.lib().refuse.insert("/rest/star".into(), 50);
    ctl.set_offline_mode(false);
    rig.until("the heart back", |ctl| !ctl.is_starred(&birch) && !ctl.like_pending("birch"));
    assert!(rig.toast().contains("couldn't be changed"), "the person told: {}", rig.toast());
    // (The list's check, due at once with nothing read, as its timer would.)
    ctl.own_list_tick();
    rig.until("Liked songs as the server has it", |_| rig.shown() == ids(&["alder"]));
    assert!(ctl.page.borrow().notice.is_empty(), "the word gone with the server's reading");
    rig.until("its copy on disk", |_| rig.on_disk(LIKED) == Some(ids(&["alder"])));
    rig.open(route);
    rig.until("the playlist drawn", |_| rig.shown() == ids(&["birch"]));
    assert!(!ctl.tracks_model.row_data(rig.row_of("birch")).unwrap().starred, "the row's heart");
}

/// B4 (MUST 9): a playlist deleted on another device while its page is open: the page is
/// retired (nothing playable left on it) and the person told, its kept copies go, and the side
/// bar drops it. On 6d5ee33 the side bar kept it and nobody was told.
#[test]
fn c59_b4_a_playlist_deleted_elsewhere_while_open_is_retired_and_the_person_told() {
    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    let key = "playlist:p";
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch"]);
    rig.until("the copy on disk", |_| rig.on_disk(key).is_some());
    ctl.reload_playlists();
    let listed = || ctl.playlists.borrow().iter().any(|p| p.id == "p");
    rig.until("the side bar read", |_| listed());
    rig.lib().deleted = true;
    rig.later(31_000);
    ctl.own_list_tick();
    let view = ctl.ui.global::<ui::View>();
    rig.until("the page retired", |_| view.get_error() == "This playlist has been deleted.");
    assert!(rig.shown().is_empty(), "rows left on a deleted playlist");
    assert!(rig.toast().contains("has been deleted"), "the person told: {}", rig.toast());
    assert!(!listed(), "the side bar still lists it");
    assert_eq!(rig.kept(key), None);
    rig.until("its copy on disk gone", |_| rig.on_disk(key).is_none());
}

/// D2 (MUST 6): the page of a playlist deleted elsewhere goes on saying so through Ctrl+R and
/// any later reading, never an empty panel with no words, and asks nothing of the server; a
/// rename prompt or a song's menu left open on it ends with no request and no failure notice
/// of its own. On 3aee909 Ctrl+R cleared the words and left an empty panel, and the rename
/// prompt sent a rename that failed.
#[test]
fn c59_d2_a_deleted_playlist_page_says_so_through_ctrl_r_and_a_rename_prompt_ends_quietly() {
    deleted_page_says_so("rename");
}

/// D2: as above, with a song's menu left open on the page.
#[test]
fn c59_d2_a_deleted_playlist_page_says_so_through_ctrl_r_and_a_song_menu_ends_quietly() {
    deleted_page_says_so("song menu");
}

fn deleted_page_says_so(open: &str) {
    let words = "This playlist has been deleted.";
    {
        let rig = Rig::new(&[], &["alder", "birch"]);
        let ctl = &rig.ctl;
        let route = Route::Playlist("p".into());
        rig.open_read(route.clone(), &["alder", "birch"]);
        let view = ctl.ui.global::<ui::View>();
        if open == "rename" {
            ctl.open_menu(Target::Playlist { id: "p".into(), name: "Porch".into() }, "Porch", Vec::new(), 0., 0.);
            ctl.menu_activated("rename");
            assert!(ctl.ui.global::<ui::Prompt>().get_open(), "the rename prompt open");
        } else {
            ctl.open_track_menu(rig.row_of("birch"), 0., 0.);
            assert!(ctl.ui.global::<ui::Menu>().get_open(), "the song's menu open");
        }
        rig.lib().deleted = true;
        rig.later(31_000);
        ctl.own_list_tick();
        rig.until("the page retired", |_| view.get_error() == words);
        let asked = rig.lib().asked.clone();
        let count = |path: &str| asked.get(path).copied().unwrap_or(0);
        // The prompt or menu has ended; pressing Save on it anyway does nothing.
        assert!(!ctl.ui.global::<ui::Prompt>().get_open(), "{open}: the prompt ended");
        assert!(!ctl.ui.global::<ui::Menu>().get_open(), "{open}: the menu ended");
        ctl.ui.global::<ui::Prompt>().invoke_confirmed("Veranda".into());
        ctl.menu_activated("remove-playlist");
        let told = rig.toast();
        // Ctrl+R, twice, and a later automatic reading: the words stay, nothing is asked.
        ctl.refresh();
        rig.settle();
        ctl.refresh();
        rig.later(31_000);
        ctl.own_list_tick();
        rig.settle();
        assert_eq!(view.get_error(), words, "{open}: the words stay");
        assert!(!view.get_loading(), "{open}: no loading panel");
        assert!(rig.shown().is_empty(), "{open}: no rows");
        assert_eq!(rig.toast(), told, "{open}: no notice of its own");
        assert!(!told.contains("couldn't") && !told.contains("didn't"), "{open}: {told}");
        let now = rig.lib().asked.clone();
        for path in ["/rest/getPlaylist", "/rest/updatePlaylist", "/rest/deletePlaylist"] {
            assert_eq!(now.get(path).copied().unwrap_or(0), count(path), "{open}: {path} asked");
        }
    }
}

/// B4: a playlist deleted on another device while not on screen: the side bar's reading no
/// longer lists it, so its kept copies go, and opening it again shows nothing playable. On
/// 6d5ee33 the kept copy opened as if it were there.
#[test]
fn c59_b4_a_playlist_the_side_bar_no_longer_lists_is_retired_with_its_copies() {
    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    let key = "playlist:p";
    rig.open_read(Route::Playlist("p".into()), &["alder"]);
    rig.until("the copy on disk", |_| rig.on_disk(key).is_some());
    ctl.reload_playlists();
    rig.until("the side bar read", |_| ctl.playlists.borrow().iter().any(|p| p.id == "p"));
    rig.open(Route::Settings);
    rig.settle();
    rig.lib().deleted = true;
    rig.later(31_000);
    ctl.came_to_front();
    rig.until("dropped from the side bar", |_| ctl.playlists.borrow().is_empty());
    assert_eq!(rig.kept(key), None, "the copy in memory");
    rig.until("its copy on disk gone", |_| rig.on_disk(key).is_none());
    rig.open(Route::Playlist("p".into()));
    let view = ctl.ui.global::<ui::View>();
    rig.until("opened: deleted", |_| !view.get_error().is_empty());
    assert!(rig.shown().is_empty(), "a deleted playlist opened with its songs");
}

/// B4: a rename or a changed count of songs that a reading of the playlist brings reaches the
/// side bar too. On 6d5ee33 the side bar kept the old name and count until its own reading.
#[test]
fn c59_b4_a_rename_or_count_from_a_reading_reaches_the_side_bar() {
    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder"]);
    // Read the side bar at +20 s so its own 30 s tick is not yet due when the playlist ticks at +31 s.
    rig.later(20_000);
    ctl.reload_playlists();
    let listed = || ctl.playlists.borrow().iter().find(|p| p.id == "p").map(|p| (p.name.clone(), p.song_count));
    rig.until("the side bar read", |_| listed() == Some(("Porch".into(), 1)));
    let sidebar_reads = rig.asked("/rest/getPlaylists");
    {
        let mut library = rig.lib();
        library.name = "Veranda".into();
        library.playlist.push("birch".into());
    }
    rig.later(11_000);
    ctl.own_list_tick();
    rig.until("the reading taken", |_| rig.shown() == ids(&["alder", "birch"]));
    assert_eq!(listed(), Some(("Veranda".into(), 2)), "the side bar");
    assert_eq!(rig.asked("/rest/getPlaylists"), sidebar_reads, "not by a reading of the side bar");
}

/// D4 (MUST 5): a side bar listing asked before this PC learnt better is void for that
/// playlist: answered after the page's own reading found the playlist deleted, it does not
/// bring it back; answered after a reading with a newer name, the older name does not come
/// back over it. On 3aee909 the deleted playlist reappeared in the side bar.
#[test]
fn c59_d4_an_older_side_bar_listing_brings_back_neither_a_deleted_playlist_nor_an_older_name() {
    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder"]);
    ctl.reload_playlists();
    let listed = || ctl.playlists.borrow().iter().find(|p| p.id == "p").map(|p| p.name.clone());
    rig.until("the side bar read", |_| listed() == Some("Porch".into()));
    // Renamed elsewhere: a listing asked before the page's reading has the old name.
    rig.hold("/rest/getPlaylists", 1);
    ctl.reload_playlists();
    let old = rig.held("/rest/getPlaylists");
    rig.lib().name = "Veranda".into();
    rig.later(31_000);
    ctl.own_list_tick();
    rig.until("the new name read", |_| listed() == Some("Veranda".into()));
    rig.release(old, Release::Answer);
    rig.settle();
    assert_eq!(listed(), Some("Veranda".into()), "the older name came back");
    // Deleted elsewhere: a listing asked before the page's reading still lists it.
    rig.hold("/rest/getPlaylists", 1);
    ctl.reload_playlists();
    let old = rig.held("/rest/getPlaylists");
    rig.lib().deleted = true;
    rig.later(31_000);
    ctl.own_list_tick();
    let view = ctl.ui.global::<ui::View>();
    rig.until("the page retired", |_| view.get_error() == "This playlist has been deleted.");
    assert_eq!(listed(), None);
    rig.release(old, Release::Answer);
    rig.settle();
    assert_eq!(listed(), None, "the deleted playlist came back");
}

/// B5 (MUST 10): scrolled far enough for the controls to stick, with rows selected, a song put
/// in on the phone between the row behind the controls and the first row seen: taken in by
/// itself, the first row seen stays where it was and the selection stays on its songs, at
/// 820x560 and 1143x746. On 6d5ee33 the anchor was the row behind the controls, and the row
/// seen moved down by a row.
#[test]
fn c59_b5_an_update_by_itself_keeps_the_first_row_seen_below_the_controls_and_the_selection() {
    let all = many(60, "s");
    let refs: Vec<&str> = all.iter().map(String::as_str).collect();
    let rig = Rig::new(&[], &refs);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &refs);
    ctl.sort_tracks(0, false);
    let display = || ctl.tracks_model.iter().map(|track| track.id.to_string()).collect::<Vec<_>>();
    assert_eq!(display(), all, "in the playlist's own order");
    let view = ctl.ui.global::<ui::View>();
    for (at, (width, height)) in [(820.0, 560.0), (1143.0, 746.0)].into_iter().enumerate() {
        ctl.ui.window().set_size(slint::LogicalSize::new(width, height));
        let top = view.get_rows_top();
        let k = 20 + at * 5;
        // Row k is the first row seen below the stuck controls; row k - 1 is behind them.
        let scrolled = top - rule::BAR_HEIGHT + k as f32 * rule::ROW_HEIGHT + 20.0;
        view.set_scroll_y(-scrolled);
        assert_eq!(rule::first_visible_row(scrolled, top), Some(k));
        let shown = display();
        let seen = shown[k].clone();
        ctl.set_selection([k + 1, k + 2].into());
        let chosen = vec![shown[k + 1].clone(), shown[k + 2].clone()];
        rig.lib().playlist.insert(k, format!("new{at}"));
        rig.later(31_000);
        ctl.own_list_tick();
        rig.until("taken in", |_| display().len() == shown.len() + 1);
        let first = rule::first_visible_row(-view.get_scroll_y(), view.get_rows_top()).expect("among the rows");
        assert_eq!(display()[first], seen, "{width}x{height}: the first row seen moved");
        let selected: Vec<String> = ctl.selection.borrow().iter().map(|&row| display()[row].clone()).collect();
        assert_eq!(selected, chosen, "{width}x{height}: the selection");
    }
}

/// B5 (MUST 10): a song put in on the phone also sends when it was added, and the PC takes
/// those dates in apart from the reading (`sync.rs`, `sync/shared.rs`); another device's
/// order arrives the same way. Either draws the rows again by itself: the first row seen
/// below the stuck controls keeps its song and the selection stays on its songs. On af08997
/// these redraws built the rows anew, and the selection was cleared (walk at 820x560, the
/// phone adding "Hour Four").
#[test]
fn c59_b5_dates_added_or_an_order_from_another_device_keep_the_view_and_the_selection() {
    let all = many(60, "s");
    let refs: Vec<&str> = all.iter().map(String::as_str).collect();
    let rig = Rig::new(&[], &refs);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &refs);
    let display = || ctl.tracks_model.iter().map(|track| track.id.to_string()).collect::<Vec<_>>();
    let view = ctl.ui.global::<ui::View>();
    let changes: [&dyn Fn(usize); 2] = [
        // Another device says a song further down was added just now: it goes to the top.
        &|at| {
            let late = display()[50 - at].clone();
            let now = chrono::Utc::now().timestamp() + 60 + at as i64;
            let note = nexus_core::notes::Note { times: vec![now], at: now };
            let theirs: nexus_core::notes::Notes = [("p".to_string(), [(late, note)].into())].into();
            let mut kept = ctl.added.borrow().kept().clone();
            assert!(kept.take(&theirs), "taken in");
            *ctl.added.borrow_mut() = crate::added::Added::of(kept);
            ctl.redraw_keeping_view();
        },
        // Another device's order (the list reversed by title) arrives.
        &|at| {
            let prefs = nexus_core::sync::ListPrefs { sort: 1, descending: at == 0, sort_chosen: true, ..ctl.list_prefs("playlist:p") };
            ctl.settings.borrow_mut().lists.insert("playlist:p".into(), prefs);
            ctl.resort_page();
        },
    ];
    for (which, change) in changes.iter().enumerate() {
        for (at, (width, height)) in [(820.0, 560.0), (1143.0, 746.0)].into_iter().enumerate() {
            ctl.ui.window().set_size(slint::LogicalSize::new(width, height));
            let top = view.get_rows_top();
            let k = 20 + at * 5;
            let scrolled = top - rule::BAR_HEIGHT + k as f32 * rule::ROW_HEIGHT + 20.0;
            view.set_scroll_y(-scrolled);
            assert_eq!(rule::first_visible_row(scrolled, top), Some(k));
            let shown = display();
            let seen = shown[k].clone();
            ctl.set_selection([k + 1, k + 2].into());
            let chosen: std::collections::BTreeSet<String> = [shown[k + 1].clone(), shown[k + 2].clone()].into();
            change(at);
            assert_ne!(display(), shown, "{which}, {width}x{height}: the rows were drawn in a new order");
            let first = rule::first_visible_row(-view.get_scroll_y(), view.get_rows_top()).expect("among the rows");
            assert_eq!(display()[first], seen, "{which}, {width}x{height}: the first row seen moved");
            let selected: std::collections::BTreeSet<String> = ctl.selection.borrow().iter().map(|&row| display()[row].clone()).collect();
            assert_eq!(selected, chosen, "{which}, {width}x{height}: the selection");
            assert!(ctl.selection.borrow().iter().all(|&row| ctl.tracks_model.row_data(row).unwrap().selected), "{which}: drawn selected");
        }
    }
}

/// B5: the server going out of reach (an update that comes by itself) dims the rows that can't
/// be played without clearing the selection or moving the view. On 6d5ee33 the rows were built
/// again and the selection cleared.
#[test]
fn c59_b5_the_server_going_out_of_reach_keeps_the_selection() {
    let rig = Rig::new(&[], &["alder", "birch", "cedar"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch", "cedar"]);
    ctl.set_selection([1].into());
    ctl.set_unreachable(true);
    assert_eq!(*ctl.selection.borrow(), [1].into(), "the selection");
    assert!(ctl.tracks_model.row_data(1).unwrap().unavailable, "dimmed");
    ctl.set_unreachable(false);
    rig.settle();
}

/// D3 (MUST 8): a drag acts on the song picked up, by what it is and which copy, never on a
/// neighbour: a drag begun on a row, the phone putting a song in above it before the release.
/// Dropped on the queue or a playlist, the song picked up goes; dragged to a new place, nothing
/// moves (the rows moved under it) and the person is told. On 3aee909 the drop took the row
/// now at the place the drag began, the song above it.
#[test]
fn c59_d3_a_drag_acts_on_the_song_picked_up_or_on_nothing_when_the_rows_move_under_it() {
    let rig = Rig::new(&[], &["alder", "birch", "cedar"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch", "cedar"]);
    ctl.sort_tracks(0, false);
    let display = || ctl.tracks_model.iter().map(|track| track.id.to_string()).collect::<Vec<_>>();
    assert_eq!(display(), ids(&["alder", "birch", "cedar"]));
    let queue = || ctl.playback.borrow().queue.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
    let put_in_above_birch = |id: &str| {
        let at = rig.lib().playlist.iter().position(|song| song == "birch").unwrap();
        rig.lib().playlist.insert(at, id.into());
        rig.later(31_000);
        ctl.own_list_tick();
        rig.until("taken in", |_| display().contains(&id.to_string()));
    };
    // Dropped on the queue: birch goes, not the song now where birch was.
    let birch = 1;
    ctl.track_drag_started(birch);
    put_in_above_birch("dogwood");
    assert_eq!(display()[birch], "dogwood", "the rows moved under the drag");
    ctl.rows_dropped(birch, "queue");
    assert_eq!(queue(), ids(&["birch"]), "the song picked up was queued");
    // Dragged to the end: nothing moves.
    let birch = display().iter().position(|id| id == "birch").unwrap();
    rig.settle();
    let before = rig.lib().playlist.clone();
    let shown = display();
    ctl.track_drag_started(birch);
    put_in_above_birch("elm");
    let now = display();
    ctl.track_dragged_to(birch, now.len() - 1);
    rig.settle();
    assert!(rig.toast().contains("Nothing was moved"), "{}", rig.toast());
    assert_eq!(display(), now, "nothing moved on screen");
    let mut expected = before.clone();
    expected.insert(expected.iter().position(|song| song == "birch").unwrap(), "elm".into());
    assert_eq!(rig.lib().playlist, expected, "nothing moved on the server");
    assert_ne!(shown, now);
    // Undisturbed, a drag moves the song as before.
    let birch = display().iter().position(|id| id == "birch").unwrap();
    ctl.track_drag_started(birch);
    ctl.track_dragged_to(birch, display().len() - 1);
    rig.until("moved on the server", |_| rig.lib().playlist.last().map(String::as_str) == Some("birch"));
}

/// B5 (MUST 11): a playlist with a kept copy opens drawn, never on a blank or loading panel,
/// after a restart (its copy is read into memory as the side bar lists it), and after the
/// memory's pages are thinned. On 6d5ee33 it opened on a loading panel until its copy was read.
#[test]
fn c59_b5_a_kept_playlist_opens_drawn_after_a_restart_and_after_memory_is_thinned() {
    let mut rig = Rig::new(&[], &["alder", "birch"]);
    let route = Route::Playlist("p".into());
    let key = "playlist:p";
    rig.open_read(route.clone(), &["alder", "birch"]);
    rig.until("the copy on disk", |_| rig.on_disk(key).is_some());
    rig.restart();
    rig.ctl.reload_playlists();
    rig.until("read into memory as the side bar lists it", |_| rig.kept(key).is_some());
    let view = rig.ctl.ui.global::<ui::View>();
    rig.open(route.clone());
    assert!(!view.get_loading(), "a loading panel");
    assert_eq!(rig.shown(), ids(&["alder", "birch"]), "drawn at once");
    rig.settle();
    rig.open(Route::Settings);
    for n in 0..320 {
        rig.ctl.remember(&format!("album:{n}"), Instant::now(), PageData::default());
    }
    assert!(rig.kept(key).is_some(), "an own list's copy thinned out of memory");
    rig.open(route);
    assert!(!view.get_loading(), "a loading panel after thinning");
    assert_eq!(rig.shown(), ids(&["alder", "birch"]));
}

/// The song rows on screen as the person sees them, against all of them drawn afresh from the
/// page: a row's place gives its number unless it shows its album's.
fn rows_drawn_and_fresh(ctl: &Controller) -> (Vec<(String, String, bool, String, String)>, Vec<(String, String, bool, String, String)>) {
    let look = |track: ui::Track| (track.id.to_string(), track.title.to_string(), track.starred, track.number.to_string(), track.added.to_string());
    let drawn = ctl.tracks_model.iter().map(look).collect();
    let made = crate::controller::ROWS_MADE.with(|made| made.get());
    let fresh = ctl.track_rows(&ctl.page.borrow()).into_iter().map(look).collect();
    crate::controller::ROWS_MADE.with(|counted| counted.set(made));
    (drawn, fresh)
}

fn rows_made() -> usize {
    crate::controller::ROWS_MADE.with(|made| made.replace(0))
}

/// B6: a like, an unlike, or a reading that changes a row draws only the rows it changes (the
/// rest of a long list stays as drawn, and each row's number is its place, so no other row
/// changes); a reading that changes nothing draws nothing and writes nothing to disk; a reading
/// that changes much draws the list again. Every time the rows are what drawing the list
/// afresh gives, and a song's row is still found where it now is.
#[test]
fn c59_b6_a_change_draws_only_the_rows_it_changes_and_an_unchanged_reading_nothing() {
    let all = many(600, "song");
    let refs: Vec<&str> = all.iter().map(String::as_str).collect();
    let rig = Rig::new(&refs, &[]);
    let ctl = &rig.ctl;
    rig.open(Route::Liked);
    rig.until("the long list read", |_| rig.shown().len() == all.len());
    rig.until("its copy on disk", |_| rig.on_disk(LIKED).is_some_and(|kept| kept.len() == all.len()));
    rig.settle();
    let check = |what: &str| {
        let (drawn, fresh) = rows_drawn_and_fresh(ctl);
        assert_eq!(drawn, fresh, "{what}: the rows as drawn afresh");
        assert!(drawn.iter().all(|row| row.3.is_empty()), "{what}: each row shows its place for a number");
    };
    check("read");
    // Where a song's row is gets noted (the hearts and download marks find rows by it).
    ctl.song_like_sign("song00300");
    rows_made();

    ctl.toggle_song_star(&song("wren"));
    assert_eq!(rows_made(), 1, "a like draws its own row only");
    check("a like");
    assert_eq!(rig.shown()[0], "wren");
    ctl.each_row_of("song00300", |track| !std::mem::replace(&mut track.star_pending, true));
    let marked: Vec<String> = ctl.tracks_model.iter().filter(|track| track.star_pending && track.id != "wren").map(|track| track.id.to_string()).collect();
    assert_eq!(marked, ["song00300"], "a song's row is found where it is after the like");
    ctl.each_row_of("song00300", |track| std::mem::replace(&mut track.star_pending, false));
    rig.until("the like on the server", |_| rig.liked_on_server().contains(&"wren".to_string()) && !ctl.like_pending("wren"));
    rig.settle();
    rows_made();

    ctl.toggle_song_star(&song("song00010"));
    assert_eq!(rows_made(), 0, "an unlike draws no row");
    check("an unlike");
    rig.until("the unlike on the server", |_| !ctl.like_pending("song00010"));
    rig.settle();
    rows_made();

    // A reading the same as the copy kept: nothing drawn, nothing written.
    // Wait for any earlier unlike's delayed disk write to finish on the single-thread disk pool
    // before snapshotting `disk_writes`, so the assertion measures from a quiet disk.
    ctl.write_lists_now();
    let kept = ctl.cache.borrow().get(LIKED).map(|(_, page)| page.clone()).expect("kept in memory");
    let writes = ctl.own_lists.disk_writes.load(std::sync::atomic::Ordering::SeqCst);
    ctl.take_reading(LIKED, kept.clone(), None);
    assert!(ctl.own_lists.writes.borrow().is_empty(), "an unchanged reading queues no write");
    // (A write is made half a second after the change that queued it.)
    std::thread::sleep(Duration::from_millis(700));
    rig.settle();
    assert_eq!(rows_made(), 0, "an unchanged reading draws nothing");
    assert_eq!(ctl.own_lists.disk_writes.load(std::sync::atomic::Ordering::SeqCst), writes, "an unchanged reading writes nothing");
    check("an unchanged reading");

    // One song renamed on the server: its row only.
    let mut renamed = kept.clone();
    renamed.songs[200].title = "Alder (live)".into();
    ctl.take_reading(LIKED, renamed.clone(), None);
    assert_eq!(rows_made(), 1, "a reading that changes one row draws that row");
    check("one renamed");
    assert!(ctl.tracks_model.iter().any(|track| track.title == "Alder (live)"));
    rig.until("the renamed copy on disk", |_| ctl.own_lists.disk_writes.load(std::sync::atomic::Ordering::SeqCst) > writes);

    // Much changed at once: the list drawn again.
    let mut much = renamed.clone();
    for song in much.songs.iter_mut().skip(100).take(100) {
        song.title.push_str(" (remastered)");
    }
    ctl.take_reading(LIKED, much, None);
    assert_eq!(rows_made(), rig.shown().len(), "a reading that changes much draws every row");
    check("much changed");
}

/// A song as the server describes one, for measuring.
fn realistic_song(n: usize) -> Song {
    Song {
        id: format!("a1b2c3d4e5f6a7b8c9d0e1f2{n:08}"),
        title: format!("A Fairly Ordinary Song Title {n}"),
        album: format!("An Album Called Something Long {}", n / 12),
        artist: "Wren and the Lanterns".into(),
        display_artist: "Wren and the Lanterns".into(),
        album_id: format!("b2c3d4e5f6a7b8c9d0e1f2a3{:08}", n / 12),
        artist_id: "c3d4e5f6a7b8c9d0e1f2a3b4".into(),
        cover_art: format!("al-b2c3d4e5f6a7b8c9d0e1f2a3{:08}_0", n / 12),
        track: (n % 12) as u32 + 1,
        year: 2019,
        duration: 215,
        suffix: "flac".into(),
        size: 31_457_280,
        bit_rate: 1011,
        genre: "Indie Folk".into(),
        starred: Some(format!("2026-11-{:02}T09:{:02}:{:02}Z", 1 + n % 28, (n / 60) % 60, n % 60)),
        created: "2026-11-02T10:11:12Z".into(),
        ..Default::default()
    }
}

/// B6: what the window's thread spends on a like, an unlike, and a reading of Liked songs that
/// changes one row or nothing, at 300, 5,000 and 20,000 songs (on screen and not), and on a
/// changed reading of a playlist of 1,000 songs with 500 selected. A reading comes with the
/// copy of it to keep, as the app makes them both away from the window's thread (`read_list`);
/// they are made before the clock starts. Release build:
/// `cargo test --release -p nexus-music --bin nexus-music -- c59_b6_measure --ignored --nocapture`
#[test]
#[ignore]
fn c59_b6_measure_the_window_threads_cost() {
    let rig = Rig::new(&["alder"], &["alder"]);
    let ctl = &rig.ctl;
    // The best of three runs of `run` after one to warm up; `run` makes `changes` changes,
    // and the time given is for one. (A pause before each, as readings and presses come
    // seconds apart: a long list let go of by the one before is gone by then.)
    let time = |what: &str, changes: u32, run: &dyn Fn()| {
        run();
        let mut best = Duration::MAX;
        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(300));
            let started = Instant::now();
            run();
            best = best.min(started.elapsed() / changes);
        }
        eprintln!("  {what}: {best:.1?} ({:.1} frames at 60 Hz)", best.as_secs_f64() * 60.0);
    };
    // A reading of `page` as it comes to the window's thread: with its copy, made beforehand.
    let readings = |pages: &[&PageData]| -> RefCell<Vec<(PageData, PageData)>> {
        RefCell::new((0..4).flat_map(|_| pages.iter().map(|page| ((*page).clone(), (*page).clone()))).rev().collect())
    };
    let take = |key: &str, copies: &RefCell<Vec<(PageData, PageData)>>| {
        let (page, spare) = copies.borrow_mut().pop().expect("a copy made");
        ctl.take_reading(key, page, Some(spare));
    };
    for count in [300, 5_000, 20_000] {
        eprintln!("Liked songs of {count}:");
        let page = crate::pages::liked_page((0..count).map(realistic_song).collect());
        rig.open(Route::Liked);
        rig.settle();
        ctl.take_reading(LIKED, page.clone(), None);
        assert_eq!(rig.shown().len(), count);
        rig.settle();
        let extra = realistic_song(9_000_000);
        let like_and_unlike = || {
            ctl.press_likes(std::slice::from_ref(&extra), true);
            ctl.press_likes(std::slice::from_ref(&extra), false);
        };
        time("a like or an unlike (on screen)", 2, &like_and_unlike);
        let mut fewer = page.clone();
        fewer.songs.remove(count / 2);
        let same = readings(&[&page]);
        time("a reading that changes nothing (on screen)", 1, &|| take(LIKED, &same));
        let changed = readings(&[&fewer, &page]);
        time("a reading that changes one row (on screen)", 2, &|| {
            take(LIKED, &changed);
            take(LIKED, &changed);
        });
        assert_eq!(rig.shown().len(), count, "the list as read");
        rig.open(Route::Settings);
        rig.settle();
        time("a like or an unlike (not on screen)", 2, &like_and_unlike);
        let same = readings(&[&page]);
        time("a reading that changes nothing (not on screen)", 1, &|| take(LIKED, &same));
        let changed = readings(&[&fewer, &page]);
        time("a reading that changes one row (not on screen)", 2, &|| {
            take(LIKED, &changed);
            take(LIKED, &changed);
        });
        rig.settle();
    }
    eprintln!("A playlist of 1,000 with 500 selected:");
    rig.open_read(Route::Playlist("p".into()), &["alder"]);
    let mut page = ctl.page.borrow().clone();
    page.songs = (0..1_000).map(realistic_song).collect();
    ctl.take_reading("playlist:p", page.clone(), None);
    ctl.set_selection((0..1_000).step_by(2).collect::<std::collections::BTreeSet<usize>>());
    let mut more = page.clone();
    more.songs.insert(500, realistic_song(7_000_000));
    let changed = readings(&[&more, &page]);
    time("a reading that changes one row", 2, &|| {
        take("playlist:p", &changed);
        take("playlist:p", &changed);
    });
    assert_eq!(ctl.selection.borrow().len(), 500, "the selection kept");
}

/// C65 (D6): the song on the player bar, playing here, is read by itself for its heart: a like
/// made on another device reaches the bar within the pace, with one small reading of the song
/// and no reading of Liked songs; Liked songs on screen takes the song in as a like made here
/// does. Hidden, nothing is asked; shown again inside the pace, nothing twice. On 09b51ee the
/// bar's heart waited for the track to change or Liked songs to be read: 60 to 80 s and more.
#[test]
fn c65_the_bars_heart_follows_a_like_made_elsewhere_by_a_reading_of_the_song() {
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &[]);
    let player = ctl.ui.global::<ui::Player>();
    let birch = Song { id: "birch".into(), title: "Birch".into(), artist: "Wren".into(), ..Default::default() };
    player.set_track_id("birch".into());
    player.set_track(ctl.track_row(&birch));
    let (songs, lists) = (rig.asked("/rest/getSong"), rig.asked("/rest/getStarred2"));
    // The song came to the bar: read at once.
    ctl.bar_heart_look();
    rig.until("the bar's song read", |_| rig.asked("/rest/getSong") == songs + 1);
    rig.settle();
    assert!(!player.get_track().starred);
    // Liked on another device; inside the pace nothing is asked.
    rig.lib().liked = ids(&["birch"]);
    rig.later(10_000);
    ctl.bar_heart_look();
    rig.settle();
    assert_eq!(rig.asked("/rest/getSong"), songs + 1, "inside the pace");
    rig.later(21_000);
    ctl.bar_heart_look();
    rig.until("the bar's heart follows the like made there", |_| player.get_track().starred);
    assert_eq!(rig.asked("/rest/getSong"), songs + 2);
    assert_eq!(rig.asked("/rest/getStarred2"), lists, "no reading of the whole of Liked songs");
    assert_eq!(rig.shown(), ids(&["birch"]), "Liked songs on screen takes the song in");
    assert_eq!(rig.kept(LIKED), Some(ids(&["birch"])), "and its kept copy");
    assert!(ctl.tray_state.borrow().as_ref().is_some_and(|state| state.starred), "the taskbar's like");
    // Hidden: nothing is asked, however long.
    ctl.ui.hide().unwrap();
    rig.lib().liked.clear();
    rig.later(120_000);
    ctl.bar_heart_look();
    rig.settle();
    assert_eq!(rig.asked("/rest/getSong"), songs + 2, "nothing asked while hidden");
    // Shown again: read once (the pace is long past), and not twice.
    ctl.ui.show().unwrap();
    ctl.bar_heart_look();
    ctl.bar_heart_look();
    rig.until("the unlike made there", |_| !player.get_track().starred);
    rig.settle();
    assert_eq!(rig.asked("/rest/getSong"), songs + 3);
    assert_eq!(rig.shown(), Vec::<String>::new(), "Liked songs on screen lets the song go");
}

/// C65: a press made while a reading of the bar's song is out stands: the reading, asked
/// before it, says the server does not have the like, and the heart stays as pressed, on the bar
/// and in Liked songs. A reading asked after the press is taken as the server's word.
#[test]
fn c65_a_press_made_while_the_bars_reading_is_out_stands_over_it() {
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    rig.open(Route::Settings);
    rig.settle();
    let player = ctl.ui.global::<ui::Player>();
    let birch = Song { id: "birch".into(), title: "Birch".into(), artist: "Wren".into(), ..Default::default() };
    player.set_track_id("birch".into());
    player.set_track(ctl.track_row(&birch));
    rig.hold("/rest/getSong", 1);
    ctl.bar_heart_look();
    let reading = rig.held("/rest/getSong");
    // The person likes the song; the like reaches the server.
    ctl.toggle_song_star(&birch);
    rig.until("the like on the server", |ctl| rig.liked_on_server() == ids(&["birch"]) && !ctl.like_pending("birch"));
    assert!(player.get_track().starred);
    // The reading, asked before the press, says not liked: the press stands.
    rig.release(reading, Release::Answer);
    rig.settle();
    assert!(player.get_track().starred, "an older reading never turns the heart back");
    assert_eq!(ctl.heart_known("birch"), Some(true));
    // The next reading (after the pace) is the server's word, and agrees.
    rig.later(31_000);
    let songs = rig.asked("/rest/getSong");
    ctl.bar_heart_look();
    rig.until("read again", |_| rig.asked("/rest/getSong") == songs + 1);
    rig.settle();
    assert!(player.get_track().starred);
}

/// C65: the song on the bar changes while its reading is out (another device skipped on): the
/// answer is for the old song and changes nothing on the new one, and the new one is read once
/// the old answer is in, never two at once.
#[test]
fn c65_the_song_changing_while_its_reading_is_out_changes_nothing_on_the_new_one() {
    let rig = Rig::new(&["birch"], &[]);
    let ctl = &rig.ctl;
    rig.open(Route::Settings);
    rig.settle();
    let player = ctl.ui.global::<ui::Player>();
    let bar = |id: &str| {
        let song = Song { id: id.into(), title: title(id), artist: "Wren".into(), ..Default::default() };
        player.set_track_id(id.into());
        player.set_track(ctl.track_row(&song));
    };
    bar("alder");
    rig.hold("/rest/getSong", 1);
    ctl.bar_heart_look();
    let old = rig.held("/rest/getSong");
    bar("birch");
    ctl.bar_heart_look();
    rig.settle();
    assert_eq!(rig.waiting("/rest/getSong"), 1, "no second reading while one is out");
    let songs = rig.asked("/rest/getSong");
    // The old song's answer (not liked) is in: nothing on Birch.
    rig.release(old, Release::Answer);
    rig.until("Birch read once Alder's answer is in", |_| rig.asked("/rest/getSong") == songs + 1);
    rig.until("Birch's heart from its own reading", |_| player.get_track().starred);
    assert_eq!(ctl.heart_known("alder"), None, "the old song's answer was not taken");
}

/// The song `id` on the player bar, as a followed device's song is put there.
fn on_bar(ctl: &Rc<Controller>, id: &str) {
    let song = Song { id: id.into(), title: title(id), artist: "Wren".into(), ..Default::default() };
    let player = ctl.ui.global::<ui::Player>();
    player.set_track_id(id.into());
    player.set_track(ctl.track_row(&song));
}

/// BW7: with the music server away, and in Offline mode, Home is what was kept of it: on screen
/// while Requests goes off and it is read again in vain, when it is opened, and at the next start.
#[test]
fn home_stays_as_it_was_kept_when_requests_goes_off_and_no_server_answers() {
    use crate::pages::{CardData, ShelfData};
    const LISTS: &str = "/rest/getAlbumList2";
    let mut rig = Rig::new(&[], &[]);
    rig.lib().hold.insert(LISTS.into(), usize::MAX);
    rig.hold("/rest/ping", usize::MAX);
    // Kept an hour ago.
    let card = |id: &str| CardData { id: id.into(), title: title(id), ..Default::default() };
    let shelf = |name: &str, id: &str| ShelfData { title: name.into(), cards: vec![card(id)], ..Default::default() };
    let kept = PageData { title: "Good evening".into(), shelves: vec![shelf("Made for you", "on-repeat"), shelf("Recently played", "field")], ..Default::default() };
    let file = rig.ctl.pages_dir().unwrap().join(file_name("home"));
    crate::controller::store_page(&file, &kept);
    let hour = std::time::SystemTime::now() - Duration::from_secs(3600);
    std::fs::File::options().write(true).open(&file).unwrap().set_modified(hour).unwrap();
    // Every question for Home's lists that is out, or comes in the next moments, gets no answer,
    // nor does one whether the server is there.
    let none_answers = |rig: &Rig| for _ in 0..4 {
        rig.release_all(LISTS, Release::Close);
        rig.release_all("/rest/ping", Release::Close);
        rig.settle();
    };
    let stands = |rig: &Rig, when: &str| {
        let titles = rig.ctl.page.borrow().shelves.iter().map(|shelf| shelf.title.clone()).collect::<Vec<_>>();
        let view = rig.ctl.ui.global::<ui::View>();
        assert_eq!((rig.ctl.current_route(), view.get_error().as_str(), view.get_loading()), (Some(Route::Home), "", false), "{when}");
        assert_eq!(titles, ["Made for you", "Recently played"], "{when}");
    };
    rig.open(Route::Home);
    stands(&rig, "opened");
    none_answers(&rig);
    assert!(rig.ctl.is_offline());
    stands(&rig, "read in vain");
    // Requests has no server either: Home is drawn anew.
    let asked = rig.asked(LISTS);
    rig.ctl.requests_source_changed(true);
    rig.until("Home read again", |_| rig.asked(LISTS) > asked);
    none_answers(&rig);
    stands(&rig, "Requests went off");
    // Not what happens to be on screen, as after another person's sign-in: what is kept of this one's.
    rig.ctl.apply_page(PageData { title: "Good evening".into(), shelves: vec![shelf("Most played", "another")], ..Default::default() }, 0.);
    let asked = rig.asked(LISTS);
    rig.ctl.requests_source_changed(true);
    rig.until("Home read again", |_| rig.asked(LISTS) > asked);
    none_answers(&rig);
    stands(&rig, "another's Home on screen");

    // Offline mode, which takes Requests off too; Home is pressed, and the app started again.
    rig.ctl.set_offline_mode(true);
    rig.ctl.requests_source_changed(true);
    rig.open(Route::Home);
    rig.settle();
    stands(&rig, "in Offline mode");
    rig.restart();
    assert!(rig.ctl.settings.borrow().offline);
    rig.ctl.client().unwrap().set_offline(true);
    rig.open(Route::Home);
    rig.settle();
    stands(&rig, "at a start in Offline mode");
}

/// Signed out, nothing of that person's Home is left on the page: the next one's may take a while.
#[test]
fn nothing_of_home_is_left_for_the_next_person_after_a_sign_out() {
    use crate::pages::{CardData, ShelfData};
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    let card = || vec![CardData { id: "a".into(), title: "Field".into(), ..Default::default() }];
    let kept = PageData { title: "Good evening".into(), tiles: card(), shelves: vec![ShelfData { title: "Recently played".into(), cards: card(), ..Default::default() }], ..Default::default() };
    crate::controller::store_page(&ctl.pages_dir().unwrap().join(file_name("home")), &kept);
    rig.open(Route::Home);
    rig.settle();
    let view = ctl.ui.global::<ui::View>();
    let left = || (view.get_tiles().row_count(), view.get_shelves().row_count(), ctl.page.borrow().shelves.len());
    assert_eq!(left(), (1, 1, 1));
    ctl.leave("");
    assert_eq!(left(), (0, 0, 0));
    assert_eq!(*ctl.asking.drawn.borrow(), None, "news of Requests would draw it again");
}

/// The rules of a mix changed with no server to read Home from: Home stays, with the mix under its
/// new name, or without the one that was deleted; and it is read again when it is next opened.
#[test]
fn a_mix_changed_in_offline_mode_leaves_home_as_it_was_kept_but_for_that_mix() {
    use crate::pages::{CardData, Kind, ShelfData};
    const LISTS: &str = "/rest/getAlbumList2";
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    let mix = |id: &str, title: &str| CardData { kind: Kind::Mix, id: id.into(), title: title.into(), ..Default::default() };
    let shelf = |name: &str, cards: Vec<CardData>| ShelfData { title: name.into(), cards, ..Default::default() };
    let made = |cards| PageData { title: "Good evening".into(), shelves: vec![shelf("Made for you", cards), shelf("Recently played", vec![CardData { id: "a".into(), title: "Field".into(), ..Default::default() }])], ..Default::default() };
    crate::controller::store_page(&ctl.pages_dir().unwrap().join(file_name("home")), &made(vec![mix("rule:7", "Evenings"), mix("rule:8", "Rain"), mix("on-repeat", "On repeat")]));
    // (From another page, as a person comes: Home pressed on Home does nothing.)
    let shown = || {
        rig.open(Route::Settings);
        rig.open(Route::Home);
        rig.settle();
        let view = ctl.ui.global::<ui::View>();
        assert_eq!((ctl.current_route(), view.get_error().as_str(), view.get_loading()), (Some(Route::Home), "", false));
        let page = ctl.page.borrow();
        page.shelves.iter().map(|shelf| shelf.cards.iter().map(|card| card.title.clone()).collect::<Vec<_>>().join(", ")).collect::<Vec<_>>()
    };
    let rules = |id: u64, name: &str| crate::mixes::Rules { id, name: name.into(), size: 1, ..Default::default() };
    ctl.settings.borrow_mut().rule_mixes = vec![rules(7, "Evenings"), rules(8, "Rain")];
    ctl.set_offline_mode(true);
    assert_eq!(shown(), ["Evenings, Rain, On repeat", "Field"]);

    ctl.settings.borrow_mut().rule_mixes[0].name = "Late evenings".into();
    ctl.rule_mixes_changed(7);
    assert_eq!(shown(), ["Late evenings, Rain, On repeat", "Field"]);
    ctl.settings.borrow_mut().rule_mixes.remove(1);
    ctl.rule_mixes_changed(8);
    assert_eq!(shown(), ["Late evenings, On repeat", "Field"]);
    // A new one is there at once, behind the others of the person's own.
    ctl.settings.borrow_mut().rule_mixes.push(rules(9, "Mornings"));
    ctl.rule_mixes_changed(9);
    assert_eq!(shown(), ["Late evenings, Mornings, On repeat", "Field"]);
    // On the disk too, for the next start.
    ctl.cache.borrow_mut().clear();
    assert_eq!(shown(), ["Late evenings, Mornings, On repeat", "Field"]);
    // The first mix there is, on a Home without that row.
    let mut home = made(Vec::new());
    home.shelves.remove(0);
    crate::pages::mix_changed(&mut home, 9, Some(&rules(9, "Mornings")));
    let titles = home.shelves.iter().map(|shelf| (shelf.title.as_str(), shelf.cards[0].title.as_str())).collect::<Vec<_>>();
    assert_eq!(titles, [("Made for you", "Mornings"), ("Recently played", "Field")]);

    // With the server there it is read again at once, though it was drawn a moment ago.
    ctl.client().unwrap().set_offline(false);
    ctl.settings.borrow_mut().offline = false;
    let asked = rig.asked(LISTS);
    ctl.settings.borrow_mut().rule_mixes.clear();
    ctl.rule_mixes_changed(7);
    rig.open(Route::Settings);
    rig.open(Route::Home);
    rig.until("Home read again", |_| rig.asked(LISTS) >= asked + 4);
    rig.settle();
    crate::mixes::set_rules(Vec::new());
}

/// An album that is half here plays from its open page, and a song before the one playing comes in:
/// it joins the queue in its place, as when the page is read, and the mark stays on what plays.
#[test]
fn a_song_that_joins_the_open_album_joins_the_queue_and_leaves_the_mark_where_it_is() {
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    rig.hold("/rest/stream", usize::MAX);
    rig.lib().album = ids(&["alder", "cedar"]);
    rig.open_read(Route::Album("a".into()), &["alder", "cedar"]);
    ctl.play_page_track(rig.row_of("cedar"));
    let stands = || {
        let marked = ctl.tracks_model.iter().filter(|track| track.playing).map(|track| track.id.to_string()).collect::<Vec<_>>();
        let pb = ctl.playback.borrow();
        (marked, pb.current().map(|song| song.id.clone()), pb.order.iter().map(|&at| pb.queue[at].id.clone()).collect::<Vec<_>>())
    };
    assert_eq!(stands(), (ids(&["cedar"]), Some("cedar".into()), ids(&["alder", "cedar"])));
    let whole = ids(&["alder", "birch", "cedar"]);
    rig.lib().album.clone_from(&whole);
    let songs = whole.iter().map(|id| Song { album_id: "a".into(), size: 1, ..song(id) }).collect();
    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { songs, ..Default::default() })));
    ctl.look_for_arrived_songs();
    rig.until("the new song on the page", |_| rig.shown() == whole);
    rig.settle();
    crate::search::set_current(None);
    assert_eq!(stands(), (ids(&["cedar"]), Some("cedar".into()), whole));
}

/// J15: Aurral empties a flow before it fills it again. Read just then, it takes nothing out of the
/// queue that plays it, and Next goes on; filled again, the queue has its new songs. A playlist
/// somebody emptied empties the queue, as it did.
#[test]
fn a_flow_read_while_it_is_empty_leaves_the_queue_as_it_is() {
    const FLOW: &str = "playlist:flow:6f0d2f2e";
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    rig.hold("/rest/stream", usize::MAX);
    let plays = |key: &str| {
        // (In the list's own order.)
        let prefs = nexus_core::sync::ListPrefs { sort: 0, sort_chosen: true, ..ctl.list_prefs(key) };
        ctl.settings.borrow_mut().lists.insert(key.into(), prefs);
        let mut playback = ctl.playback.borrow_mut();
        playback.queue = vec![song("alder"), song("birch"), song("cedar")];
        playback.origins = vec![Some(0), Some(1), Some(2)];
        playback.order = vec![0, 1, 2];
        playback.cursor = 0;
        playback.source = key.into();
        playback.source_list = ids(&["alder", "birch", "cedar"]);
        playback.source_list_emptied = false;
    };
    // What the queue has, in playing order, and what plays.
    let stands = || {
        let playback = ctl.playback.borrow();
        (playback.order.iter().map(|&at| playback.queue[at].id.clone()).collect::<Vec<_>>(), playback.current().map(|song| song.id.clone()))
    };
    let all = ids(&["alder", "birch", "cedar"]);
    plays(FLOW);
    ctl.source_list_now(FLOW, &[]);
    assert_eq!(stands(), (all.clone(), Some("alder".into())), "read while it is empty");
    ctl.next_track_here();
    assert_eq!(stands(), (all, Some("birch".into())), "Next goes on");
    // Its songs come in one at a time.
    ctl.source_list_now(FLOW, &[song("dogwood")]);
    assert_eq!(stands(), (ids(&["birch", "dogwood"]), Some("birch".into())));
    ctl.source_list_now(FLOW, &[song("dogwood"), song("elm")]);
    assert_eq!(stands(), (ids(&["birch", "dogwood", "elm"]), Some("birch".into())));
    ctl.next_track_here();
    assert_eq!(stands().1, Some("dogwood".into()));

    plays("playlist:p");
    ctl.source_list_now("playlist:p", &[]);
    assert_eq!(stands(), (ids(&["alder"]), Some("alder".into())), "somebody emptied it");
}

/// B6: this PC steers a phone that plays a flow. A song names its picture by its own id there,
/// and the music server has none under a flow song's: the bar gets the one named by the reading
/// already made for the heart, with no reading more. A reading that fails, or names no picture,
/// leaves the bar as it is; a library song keeps the picture it has; and playing here, nothing.
#[test]
fn b6_steering_a_phone_that_plays_a_flow_shows_the_picture_its_heart_reading_names() {
    const FLOW: &str = "flow-song:6f0d2f2e:81c0a9f8";
    const NO_PICTURE: &str = "flow-song:6f0d2f2e:92d1ba09";
    const ALBUM: &str = "album:release-group:0f3b1c2d";
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    rig.open(Route::Settings);
    rig.settle();
    rig.lib().covers = [(FLOW, ALBUM), ("birch", ALBUM)].map(|(id, cover)| (id.to_string(), cover.to_string())).into();
    let player = ctl.ui.global::<ui::Player>();
    let followed = |id: &str| {
        on_bar(ctl, id);
        let mut track = player.get_track();
        track.cover = id.into();
        player.set_track(track);
    };
    // One reading of the song `id` for its heart: the picture on the bar after it.
    let read = |id: &str| {
        rig.later(60_000);
        followed(id);
        let asked = rig.asked("/rest/getSong");
        ctl.bar_heart_look();
        rig.until("the bar's song read", |_| rig.asked("/rest/getSong") > asked);
        rig.settle();
        player.get_track().cover.to_string()
    };
    assert_eq!(read(FLOW), FLOW, "playing here");
    ctl.set_link_steering(true);

    // Refused, and then answered with an error page: as it was.
    rig.hold("/rest/getSong", 1);
    rig.later(60_000);
    ctl.bar_heart_look();
    let refused = rig.held("/rest/getSong");
    rig.release(refused, Release::Refuse(70));
    rig.settle();
    assert_eq!(player.get_track().cover.as_str(), FLOW, "not on the server");
    rig.hold("/rest/getSong", 1);
    rig.later(60_000);
    ctl.bar_heart_look();
    let garbage = rig.held("/rest/getSong");
    rig.release(garbage, Release::Garbage);
    rig.settle();
    assert_eq!(player.get_track().cover.as_str(), FLOW, "the reading failed");

    // Read: its picture, by that one reading.
    let asked = rig.asked("/rest/getSong");
    rig.later(120_000);
    ctl.bar_heart_look();
    rig.until("the picture the reading names", |_| player.get_track().cover.as_str() == ALBUM);
    rig.settle();
    assert_eq!(rig.asked("/rest/getSong"), asked + 1, "the heart's reading, and no other");
    assert_eq!(player.get_track().title.as_str(), title(FLOW), "the rest of the row stands");

    assert_eq!(read(NO_PICTURE), NO_PICTURE, "the server names no picture");
    assert_eq!(read("birch"), "birch", "a library song has its picture under its own id");
    ctl.set_link_steering(false);
}

/// The heart drawn on the row of `id` in the list on screen.
fn row_heart(rig: &Rig, id: &str) -> bool {
    rig.ctl.tracks_model.row_data(rig.row_of(id)).expect("the row").starred
}

/// C66 R1 (X19 fault 5): an album page left open while the bar follows the phone: a like and an
/// unlike pressed on the phone's Now Playing just after the bar's reading of that song reach the
/// page's row hearts once the song leaves the bar (its reading as it leaves), without the page
/// being opened again and without a reading of Liked songs. On 5f83bc1 the row stayed empty
/// for over 3 minutes: the like was made ~0.2 s after the song's only reading, and the next one
/// was dropped as the song left the bar.
#[test]
fn c66_an_open_album_pages_hearts_follow_likes_made_elsewhere_after_the_bars_reading() {
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    rig.lib().album = ids(&["alder", "birch", "cedar"]);
    rig.open_read(Route::Album("a".into()), &["alder", "birch", "cedar"]);
    let lists = rig.asked("/rest/getStarred2");
    let songs = || rig.asked("/rest/getSong");
    for (like, next) in [(true, "cedar"), (false, "alder")] {
        on_bar(ctl, "birch");
        let asked = songs();
        ctl.bar_heart_look();
        rig.until("the bar's song read", |_| songs() == asked + 1);
        rig.settle();
        // (The song before, on the bar long enough, is read as it leaves too.)
        let asked = songs();
        // Pressed on the phone just after that reading.
        if like { rig.lib().liked = ids(&["birch"]) } else { rig.lib().liked.clear() }
        rig.later(26_000);
        on_bar(ctl, next);
        ctl.bar_heart_look();
        rig.until("the open page's row follows the phone", |_| row_heart(&rig, "birch") == like);
        rig.until("the new song and the one that left both read", |_| songs() == asked + 2);
        rig.settle();
        assert_eq!(songs(), asked + 2, "one reading each");
        assert!(!row_heart(&rig, next));
        rig.later(31_000);
    }
    assert_eq!(rig.asked("/rest/getStarred2"), lists, "no reading of the whole of Liked songs");
}

/// C66 R1, hostile: the album page is opened while the first reading of Liked songs is still out
/// (asked before the phone's like): the like learned as the song leaves the bar shows on the
/// row, and that older reading, answered after, does not turn it back.
#[test]
fn c66_an_album_page_opened_before_the_first_liked_reading_keeps_a_like_learned_meanwhile() {
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    rig.lib().album = ids(&["alder", "birch"]);
    rig.hold("/rest/getStarred2", 1);
    let ticket = ctl.list_ask(LIKED, Moment::Hearts).expect("a first reading");
    ctl.read_list(Route::Liked, LIKED.to_string(), ticket, Stage::of(ticket, Stage::List));
    let first = rig.held("/rest/getStarred2");
    rig.open_read(Route::Album("a".into()), &["alder", "birch"]);
    on_bar(ctl, "birch");
    ctl.bar_heart_look();
    rig.until("the bar's song read", |_| rig.asked("/rest/getSong") == 1);
    rig.settle();
    rig.lib().liked = ids(&["birch"]);
    rig.later(26_000);
    on_bar(ctl, "alder");
    ctl.bar_heart_look();
    rig.until("the row follows the phone", |_| row_heart(&rig, "birch"));
    rig.release(first, Release::Answer);
    rig.settle();
    assert!(row_heart(&rig, "birch"), "a reading asked before the like never turns the row back");
    assert_eq!(ctl.heart_known("birch"), Some(true));
}

/// C66, hostile: the phone unlikes the bar's song between a reading's ask and its answer: the
/// answer (liked, as the server stood when asked) is drawn, and the next reading, at the pace,
/// takes the unlike; the heart is not left liked.
#[test]
fn c66_an_unlike_between_a_readings_ask_and_its_answer_is_taken_at_the_next_reading() {
    let rig = Rig::new(&["birch"], &[]);
    let ctl = &rig.ctl;
    rig.lib().album = ids(&["alder", "birch"]);
    rig.open_read(Route::Album("a".into()), &["alder", "birch"]);
    assert!(row_heart(&rig, "birch"));
    on_bar(ctl, "birch");
    rig.hold("/rest/getSong", 1);
    ctl.bar_heart_look();
    let reading = rig.held("/rest/getSong");
    rig.lib().liked.clear();
    rig.release(reading, Release::Answer);
    rig.settle();
    assert!(row_heart(&rig, "birch"), "as the server stood when asked");
    rig.later(31_000);
    ctl.bar_heart_look();
    rig.until("the unlike at the next reading", |_| !row_heart(&rig, "birch"));
    assert!(!ctl.ui.global::<ui::Player>().get_track().starred);
}

/// C66 R3 / C71 R3: a removal the server does not answer dims the row without claiming
/// "Removed" or dropping counts; at the 20 s limit it un-dims with words. Its answer coming
/// just after (done after all) says nothing more: the playlist is read again from the server
/// and shows what it has.
#[test]
fn c66_a_removal_not_answered_ends_in_words_at_the_limit_and_a_late_answer_says_nothing_twice() {
    let rig = Rig::new(&[], &["alder", "birch", "cedar"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch", "cedar"]);
    rig.hold("/rest/getPlaylist", usize::MAX);
    ctl.open_track_menu(rig.row_of("birch"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    let first = rig.held("/rest/getPlaylist");
    assert_eq!(rig.shown(), ids(&["alder", "birch", "cedar"]));
    assert!(ctl.tracks_model.row_data(rig.row_of("birch")).unwrap().removing, "dimmed while waiting");
    assert!(!rig.toast().contains("Removed"), "never claims Removed while held: {}", rig.toast());
    rig.later(nexus_core::own_lists::EDIT_LIMIT_MS - 1_000);
    ctl.edits_due();
    rig.settle();
    assert_eq!(rig.shown(), ids(&["alder", "birch", "cedar"]), "still waiting before the limit");
    assert!(ctl.tracks_model.row_data(rig.row_of("birch")).unwrap().removing, "still dimmed before limit");
    rig.later(1_000);
    ctl.edits_due();
    rig.settle();
    assert_eq!(rig.toast(), "Not removed from the playlist. The server didn't answer in time.");
    assert_eq!(rig.shown(), ids(&["alder", "birch", "cedar"]), "still in place");
    assert!(!ctl.tracks_model.row_data(rig.row_of("birch")).unwrap().removing, "un-dimmed at limit");
    assert!(ctl.undo.borrow().is_none(), "no Undo left");
    // The server answers just after, and carries the removal out.
    ctl.ui.global::<ui::Toast>().set_text("".into());
    let reads = rig.asked("/rest/getPlaylist");
    rig.stop("/rest/getPlaylist");
    rig.release(first, Release::Answer);
    // (And the reading asked at the limit, from before the removal was done.)
    rig.release_all("/rest/getPlaylist", Release::Answer);
    rig.until("done on the server", |_| rig.lib().playlist == ids(&["alder", "cedar"]));
    rig.until("the server's truth read again and drawn", |_| rig.shown() == ids(&["alder", "cedar"]));
    rig.settle();
    assert!(rig.asked("/rest/getPlaylist") > reads, "read again after the late answer");
    assert_eq!(rig.shown(), ids(&["alder", "cedar"]), "no older reading drawn over it");
    assert_eq!(rig.toast(), "", "nothing said twice");
}

/// C66 R3: an add whose duplicate check the server does not answer ends in words at the same
/// limit (on 5f83bc1, 61 s: the check and the add each waited the client's 30 s), nothing is
/// added, and the check answering late adds nothing and says nothing.
#[test]
fn c66_an_add_whose_check_is_not_answered_ends_in_words_at_the_limit() {
    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder"]);
    rig.hold("/rest/getPlaylist", 1);
    ctl.add_to_playlist("p".into(), vec![song("cedar")]);
    let check = rig.held("/rest/getPlaylist");
    rig.later(nexus_core::own_lists::EDIT_LIMIT_MS);
    ctl.edits_due();
    rig.settle();
    assert_eq!(rig.toast(), "Not added to “Porch”. The server didn't answer in time.");
    assert_eq!(rig.shown(), ids(&["alder"]));
    ctl.ui.global::<ui::Toast>().set_text("".into());
    rig.release(check, Release::Answer);
    rig.settle();
    assert_eq!(rig.asked("/rest/updatePlaylist"), 0, "not added after the words");
    assert_eq!(rig.toast(), "", "nothing said twice");
}

/// C66 R3: an add whose check answered but whose write is not answered ends at the limit counted
/// from the press (not from the write): the song comes out again with words; the write answered
/// just after (done after all) says nothing more, and the playlist read again shows it.
#[test]
fn c66_an_add_whose_write_is_not_answered_ends_at_the_limit_from_the_press() {
    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder"]);
    rig.hold("/rest/updatePlaylist", 1);
    ctl.add_to_playlist("p".into(), vec![song("cedar")]);
    let write = rig.held("/rest/updatePlaylist");
    assert_eq!(rig.shown(), ids(&["alder", "cedar"]), "in at once");
    rig.later(nexus_core::own_lists::EDIT_LIMIT_MS);
    ctl.edits_due();
    rig.settle();
    assert_eq!(rig.toast(), "Not added to “Porch”. The server didn't answer in time.");
    assert_eq!(rig.shown(), ids(&["alder"]), "out again");
    ctl.ui.global::<ui::Toast>().set_text("".into());
    rig.release(write, Release::Answer);
    rig.until("the server's truth read again and drawn", |_| rig.shown() == ids(&["alder", "cedar"]));
    rig.settle();
    assert_eq!(rig.toast(), "", "nothing said twice");
}

/// C66 R3: an edit waiting at sign-out ends in no words under the next account.
#[test]
fn c66_an_edit_waiting_at_sign_out_says_nothing_after() {
    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder"]);
    rig.hold("/rest/updatePlaylist", 1);
    ctl.add_to_playlist("p".into(), vec![song("cedar")]);
    let write = rig.held("/rest/updatePlaylist");
    ctl.leave("");
    ctl.ui.global::<ui::Toast>().set_text("".into());
    rig.later(nexus_core::own_lists::EDIT_LIMIT_MS);
    ctl.edits_due();
    rig.release(write, Release::Answer);
    rig.settle();
    assert_eq!(rig.toast(), "");
}

#[test]
fn c70_only_settled_likes_enter_outbox_and_bulk_collapses_to_all() {
    use nexus_core::link::message::LikeHint;
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    let take = |after_ms: u64| ctl.link.like_outbox.borrow_mut().take(crate::nexus::link_now_ms() + after_ms, 1);

    // Offline press: nothing enters outbox.
    ctl.settings.borrow_mut().offline = true;
    ctl.toggle_song_star(&song("alder"));
    rig.settle();
    assert_eq!(take(200), None, "offline must not queue a hint");
    ctl.settings.borrow_mut().offline = false;
    ctl.likes_reconnected();
    rig.until("reconnected press settled", |_| rig.lib().liked == ids(&["alder"]));
    rig.settle();
    assert_eq!(take(200), Some(LikeHint::Songs(vec!["alder".into()])), "settled online write queues hint");

    // Server refusal: nothing enters outbox.
    rig.hold("/rest/star", 1);
    ctl.toggle_song_star(&song("birch"));
    assert_eq!(take(200), None, "never sent at the press before server answers");
    let refused = rig.held("/rest/star");
    rig.release(refused, Release::Refuse(50));
    rig.settle();
    assert_eq!(take(200), None, "refused write must not queue a hint");

    // Unknown outcome (garbage/network error): nothing enters outbox before the check + retry settles.
    rig.hold("/rest/star", 1);
    rig.hold("/rest/getSong", 1);
    ctl.toggle_song_star(&song("cedar"));
    let dropped = rig.held("/rest/star");
    rig.release(dropped, Release::Garbage);
    let check = rig.held("/rest/getSong");
    assert_eq!(take(200), None, "unknown outcome must not queue a hint");
    rig.release(check, Release::Answer);
    rig.until("cedar retry settled", |_| !ctl.like_pending("cedar"));
    rig.settle();
    assert_eq!(take(1_500), Some(LikeHint::Songs(vec!["cedar".into()])), "retry Done queues hint");

    // 5+ settled songs collapse to All.
    let batch: Vec<Song> = (0..6).map(|n| song(&format!("s{n}"))).collect();
    ctl.press_likes(&batch, true);
    rig.until("all 6 settled", |_| batch.iter().all(|s| !ctl.like_pending(&s.id)));
    rig.settle();
    assert_eq!(take(2_500), Some(LikeHint::All), ">4 settled songs collapse to All");
}

#[test]
fn c70_received_hint_updates_bar_open_album_and_liked_page_without_loop_or_disturbing_pending() {
    use nexus_core::link::message::LikeHint;
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    let outbox_empty = || ctl.link.like_outbox.borrow().next_ms(0).is_none();
    rig.lib().album = ids(&["alder", "birch", "cedar"]);
    rig.open_read(Route::Album("a".into()), &["alder", "birch", "cedar"]);
    on_bar(ctl, "birch");
    let player = ctl.ui.global::<ui::Player>();
    assert!(!player.get_track().starred && !row_heart(&rig, "birch"));

    // Peer likes birch -> 1 getSong updates bar heart + album row heart, zero outgoing hints (R5).
    rig.lib().liked = ids(&["birch"]);
    let before = rig.asked("/rest/getSong");
    ctl.like_hint_received(LikeHint::Songs(vec!["birch".into()]));
    rig.until("bar and album row follow like hint", |_| player.get_track().starred && row_heart(&rig, "birch"));
    rig.settle();
    assert_eq!(rig.asked("/rest/getSong"), before + 1);
    assert!(outbox_empty(), "receiving a hint must never send a hint");

    // Open Liked songs page -> peer unlikes birch -> row disappears and bar heart clears.
    rig.open_read(Route::Liked, &["birch"]);
    rig.lib().liked.clear();
    ctl.like_hint_received(LikeHint::Songs(vec!["birch".into()]));
    rig.until("liked page and bar follow unlike hint", |_| rig.shown().is_empty() && !player.get_track().starred);
    rig.settle();
    assert!(outbox_empty(), "receiving unlike hint must never send a hint");

    // Pending own press (including dimmed heart): hint is ignored, zero getSong calls.
    rig.open_read(Route::Album("a".into()), &["alder", "birch", "cedar"]);
    rig.hold("/rest/star", 1);
    ctl.toggle_song_star(&song("cedar"));
    let write = rig.held("/rest/star");
    assert!(ctl.like_pending("cedar") && row_heart(&rig, "cedar"));
    let asked = rig.asked("/rest/getSong");
    ctl.like_hint_received(LikeHint::Songs(vec!["cedar".into()]));
    rig.settle();
    assert_eq!(rig.asked("/rest/getSong"), asked, "pending own press ignores peer hint");
    assert!(row_heart(&rig, "cedar"));
    rig.release(write, Release::Answer);
    rig.until("cedar settled", |_| !ctl.like_pending("cedar"));
}

#[test]
fn c70_hint_reading_beaten_by_concurrent_reading_retries_once_and_settles() {
    use nexus_core::link::message::LikeHint;
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    rig.lib().album = ids(&["alder", "birch"]);
    rig.open_read(Route::Album("a".into()), &["alder", "birch"]);
    rig.open_read(Route::Liked, &[]);
    rig.open_read(Route::Album("a".into()), &["alder", "birch"]);

    // Hold the hint's getSong; meanwhile a concurrent reading completes with the old state,
    // advancing Likes's mark so the hint's first getSong comes back Stale -> retries once.
    rig.hold("/rest/getSong", 1);
    rig.lib().liked = ids(&["birch"]);
    ctl.like_hint_received(LikeHint::Songs(vec!["birch".into()]));
    let first = rig.held("/rest/getSong");
    // Simulate a concurrent reading of Liked songs completing while the hint read is out.
    ctl.took_liked(&[], false);
    let before = rig.asked("/rest/getSong");
    rig.release(first, Release::Answer);
    rig.until("retry updates album row heart", |_| row_heart(&rig, "birch"));
    rig.settle();
    assert_eq!(rig.asked("/rest/getSong"), before + 1, "retried exactly once on Stale");
}

#[test]
fn c70_bulk_all_hint_reads_open_liked_list_and_wakes_bar_heart() {
    use nexus_core::link::message::LikeHint;
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    on_bar(ctl, "birch");
    ctl.bar_heart_look();
    rig.until("initial bar read", |_| rig.asked("/rest/getSong") == 1);
    rig.settle();
    rig.open_read(Route::Liked, &[]);
    let lists_before = rig.asked("/rest/getStarred2");
    let songs_before = rig.asked("/rest/getSong");

    // 2 s later (< 30 s periodic pace): All hint reads Liked songs AND wakes bar heart (both counted in MAX_HINT_OUT=2).
    rig.later(2_000);
    rig.lib().liked = ids(&["birch", "cedar"]);
    ctl.like_hint_received(LikeHint::All);
    rig.until("liked list and bar heart updated", |_| {
        rig.shown() == ids(&["birch", "cedar"])
            && ctl.ui.global::<ui::Player>().get_track().starred
            && rig.asked("/rest/getSong") > songs_before
    });
    rig.settle();
    assert!(rig.asked("/rest/getStarred2") > lists_before);
    assert!(rig.asked("/rest/getSong") > songs_before, "BarHeart woken inside 30 s pace");

    // F3: second bulk hint arrives inside the 5 s gate -> owed trailing read runs once after gate opens.
    let lists_after_first = rig.asked("/rest/getStarred2");
    rig.later(1_000);
    rig.lib().liked = ids(&["birch", "cedar", "elm"]);
    ctl.like_hint_received(LikeHint::All);
    rig.settle();
    assert_eq!(rig.asked("/rest/getStarred2"), lists_after_first, "still inside 5 s gate");
    assert!(ctl.like_hint_has_owed(), "trailing bulk refresh marked owed");
    rig.later(4_000);
    ctl.drain_like_inbox();
    rig.until("trailing bulk refresh completes", |_| rig.shown() == ids(&["birch", "cedar", "elm"]));
    rig.settle();
    assert_eq!(rig.asked("/rest/getStarred2"), lists_after_first + 1, "exactly one trailing Liked read");
    assert!(!ctl.like_hint_has_owed());
}

#[test]
fn c70_pending_press_cancels_queued_followup_on_controller() {
    use nexus_core::link::message::LikeHint;
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    rig.lib().album = ids(&["alder", "birch"]);
    rig.open_read(Route::Album("a".into()), &["alder", "birch"]);

    // First hint starts getSong; hold it; second hint queues follow-up; user presses heart; release first read.
    rig.hold("/rest/getSong", 1);
    ctl.like_hint_received(LikeHint::Songs(vec!["birch".into()]));
    let first = rig.held("/rest/getSong");
    ctl.like_hint_received(LikeHint::Songs(vec!["birch".into()]));

    rig.hold("/rest/star", 1);
    ctl.toggle_song_star(&song("birch"));
    let write = rig.held("/rest/star");
    assert!(ctl.like_pending("birch"));

    let songs_before = rig.asked("/rest/getSong");
    rig.release(first, Release::Answer);
    rig.settle();
    assert_eq!(rig.asked("/rest/getSong"), songs_before, "no follow-up read while own press pending");
    assert!(ctl.like_pending("birch") && row_heart(&rig, "birch"));

    rig.release(write, Release::Answer);
    rig.until("own press settles untouched", |_| !ctl.like_pending("birch"));
    assert!(row_heart(&rig, "birch"));
}

/// C71 R1 + hostile ordering 5: a playlist made, renamed, or deleted elsewhere shows in the
/// side bar on the 30 s look (including from the empty state, on any page); a side bar look
/// answering after sign-out or an account switch changes nothing.
#[test]
fn c71_r1_sidebar_follows_playlists_created_renamed_and_deleted_elsewhere_from_empty_and_rejects_stale_turn() {
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    // Start with an empty side bar on a non-own-list page (Settings).
    rig.lib().deleted = true;
    rig.open(Route::Settings);
    ctl.reload_playlists();
    rig.until("empty side bar loaded", |_| ctl.playlists.borrow().is_empty());
    assert_eq!(ctl.ui.global::<ui::App>().get_playlists().row_count(), 0);

    // Playlist created elsewhere appears on the 30 s look without pressing Ctrl+R.
    {
        let mut lib = rig.lib();
        lib.deleted = false;
        lib.name = "Evening Walk".into();
        lib.playlist = ids(&["alder", "birch"]);
    }
    rig.later(31_000);
    ctl.own_list_tick();
    rig.until("created playlist appears in side bar", |_| {
        ctl.playlists.borrow().iter().any(|p| p.id == "p" && p.name == "Evening Walk" && p.song_count == 2)
    });

    // Playlist renamed elsewhere updates on the next 30 s look.
    rig.lib().name = "Morning Walk".into();
    rig.later(31_000);
    ctl.own_list_tick();
    rig.until("renamed playlist updates in side bar", |_| {
        ctl.playlists.borrow().iter().any(|p| p.id == "p" && p.name == "Morning Walk")
    });

    // Playlist deleted elsewhere disappears on the next 30 s look.
    rig.lib().deleted = true;
    rig.later(31_000);
    ctl.own_list_tick();
    rig.until("deleted playlist leaves side bar", |_| ctl.playlists.borrow().is_empty());

    // Hostile ordering 5: side bar look held in flight while account switches -> late answer ignored.
    rig.lib().deleted = false;
    rig.lib().name = "Old Account List".into();
    rig.hold("/rest/getPlaylists", 1);
    rig.later(31_000);
    ctl.own_list_tick();
    let held = rig.held("/rest/getPlaylists");
    ctl.turn.set(ctl.turn.get().wrapping_add(1));
    ctl.new_list_turn();
    rig.release(held, Release::Answer);
    rig.settle();
    assert!(ctl.playlists.borrow().is_empty(), "stale side bar reading from previous account must not populate new account");
}

/// C71 R2 + hostile ordering 6: Offline switched on while the artist page is loading falls
/// back cleanly to the offline artist page without a load error.
#[test]
fn c71_r2_offline_switched_on_while_artist_page_is_loading_opens_cleanly_without_error() {
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    rig.hold("/rest/getArtist", 1);
    rig.open(Route::Artist("art-1".into()));
    let held = rig.held("/rest/getArtist");
    // Server drops / Offline switched on while artist load is in flight -> falls back to offline artist page.
    ctl.client().unwrap().set_offline(true);
    rig.release(held, Release::Close);
    let view = ctl.ui.global::<ui::View>();
    rig.until("artist page settled without error", |_| !view.get_loading());
    assert_eq!(view.get_error(), "", "offline artist page must never show load error");
    assert_eq!(ctl.page.borrow().label, "Artist");
    assert!(ctl.page.borrow().local);
    // And opening another uncached artist while Offline mode is on also opens cleanly without error.
    ctl.set_offline_mode(true);
    rig.open(Route::Artist("art-2".into()));
    rig.until("second offline artist settled", |_| !view.get_loading() && ctl.current_route() == Some(Route::Artist("art-2".into())));
    assert_eq!(view.get_error(), "", "offline artist page must never show load error");
    assert!(ctl.page.borrow().empty.contains("Nothing by this artist"));
}

/// C71 R3 hostile ordering 1: the 30 s look landing while a remove waits must not flicker the
/// row back undimmed or make it vanish early.
#[test]
fn c71_r3_look_landing_while_remove_waits_keeps_row_dimmed_without_flicker_or_early_vanish() {
    let rig = Rig::new(&[], &["alder", "birch", "cedar"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch", "cedar"]);

    // Hold the look's getPlaylist so it lands AFTER remove starts, and hold updatePlaylist so remove waits.
    rig.hold("/rest/getPlaylist", 1);
    rig.later(31_000);
    ctl.own_list_tick();
    let look = rig.held("/rest/getPlaylist");

    rig.hold("/rest/updatePlaylist", 1);
    ctl.open_track_menu(rig.row_of("birch"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    let write = rig.held("/rest/updatePlaylist");
    assert!(ctl.tracks_model.row_data(rig.row_of("birch")).unwrap().removing);

    // The 30 s look answers while remove is waiting: row stays dimmed and does not vanish early.
    rig.release(look, Release::Answer);
    rig.settle();
    assert_eq!(rig.shown(), ids(&["alder", "birch", "cedar"]), "must not vanish early");
    assert!(ctl.tracks_model.row_data(rig.row_of("birch")).unwrap().removing, "must not flicker back undimmed");

    rig.release(write, Release::Answer);
    rig.until("removed after yes", |_| rig.shown() == ids(&["alder", "cedar"]));
    assert!(rig.toast().contains("Removed from the playlist"));
}

/// C71 R3 hostile ordering 2: two removes on the same playlist while the first waits dim both
/// rows independently and settle cleanly in order without losing the second dim.
#[test]
fn c71_r3_two_removes_while_first_waits_settle_independently_and_keep_remaining_dimmed() {
    let rig = Rig::new(&[], &["alder", "birch", "cedar", "dogwood"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch", "cedar", "dogwood"]);

    rig.hold("/rest/updatePlaylist", usize::MAX);
    ctl.open_track_menu(rig.row_of("birch"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    let write1 = rig.held("/rest/updatePlaylist");

    // Second remove on cedar while first remove on birch is still waiting.
    ctl.open_track_menu(rig.row_of("cedar"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    assert_eq!(rig.shown(), ids(&["alder", "birch", "cedar", "dogwood"]));
    assert!(ctl.tracks_model.row_data(rig.row_of("birch")).unwrap().removing);
    assert!(ctl.tracks_model.row_data(rig.row_of("cedar")).unwrap().removing);
    assert!(!ctl.tracks_model.row_data(rig.row_of("alder")).unwrap().removing);

    // First remove confirms -> birch leaves, cedar STAYS dimmed until its own write confirms.
    rig.release(write1, Release::Answer);
    let write2 = rig.held("/rest/updatePlaylist");
    rig.until("birch removed", |_| rig.shown() == ids(&["alder", "cedar", "dogwood"]));
    assert!(ctl.tracks_model.row_data(rig.row_of("cedar")).unwrap().removing, "second pending remove stays dimmed");

    rig.stop("/rest/updatePlaylist");
    rig.release(write2, Release::Answer);
    rig.until("cedar removed", |_| rig.shown() == ids(&["alder", "dogwood"]));
    assert!(!ctl.tracks_model.row_data(rig.row_of("alder")).unwrap().removing);
    assert!(!ctl.tracks_model.row_data(rig.row_of("dogwood")).unwrap().removing);
}

/// C71 R3 hostile ordering 3: remove then Undo then late answer from an earlier timed-out
/// remove keeps the put-back intact and never says "Removed" twice.
#[test]
fn c71_r3_remove_then_undo_then_late_answer_keeps_put_back_without_false_toast() {
    let rig = Rig::new(&[], &["alder", "birch", "cedar"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch", "cedar"]);

    // Remove 1 times out at 20 s (no Undo, row un-dimmed).
    rig.hold("/rest/getPlaylist", 1);
    ctl.open_track_menu(rig.row_of("birch"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    let stale_get = rig.held("/rest/getPlaylist");
    rig.later(nexus_core::own_lists::EDIT_LIMIT_MS);
    ctl.edits_due();
    rig.settle();
    assert_eq!(rig.toast(), "Not removed from the playlist. The server didn't answer in time.");
    assert!(!ctl.tracks_model.row_data(rig.row_of("birch")).unwrap().removing);

    // Release Remove 1's held getPlaylist now, holding its updatePlaylist so it arrives late AFTER Undo!
    rig.hold("/rest/updatePlaylist", 1);
    rig.release(stale_get, Release::Answer);
    let late_write = rig.held("/rest/updatePlaylist");
    rig.release(late_write, Release::Answer);
    rig.until("server carried out late remove", |_| rig.lib().playlist == ids(&["alder", "cedar"]));
    rig.until("UI synced to server truth", |_| rig.shown() == ids(&["alder", "cedar"]));

    // Now test fresh remove -> server yes -> Undo -> song put back on screen and on server.
    ctl.open_track_menu(rig.row_of("cedar"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    rig.until("cedar removed", |_| rig.shown() == ids(&["alder"]));
    assert!(rig.toast().contains("Removed from the playlist"));
    ctl.undo_last();
    rig.until("Undo puts cedar back on server", |_| rig.lib().playlist == ids(&["alder", "cedar"]));
    rig.settle();
    assert_eq!(rig.shown(), ids(&["alder", "cedar"]));
    assert_eq!(rig.toast(), "Put back");
}

/// C71 R3 hostile ordering 4: playlist deleted elsewhere while its page is open and a remove
/// waits -> retires the page cleanly without later showing "Not removed…".
#[test]
fn c71_r3_playlist_deleted_elsewhere_while_remove_waits_retires_page_without_not_removed_toast() {
    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch"]);

    rig.hold("/rest/getPlaylist", 1);
    ctl.open_track_menu(rig.row_of("birch"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    let held = rig.held("/rest/getPlaylist");
    assert!(ctl.tracks_model.row_data(rig.row_of("birch")).unwrap().removing);

    // Playlist is deleted on the server while remove is waiting; server answers code 70.
    rig.lib().deleted = true;
    rig.release(held, Release::Answer);
    let view = ctl.ui.global::<ui::View>();
    rig.until("page retired as deleted", |_| view.get_error() == "This playlist has been deleted.");
    assert!(!rig.toast().contains("Not removed"), "must not say Not removed on deleted playlist: {}", rig.toast());
    // Advancing past the 20 s limit must not fire a stale timeout toast either.
    let toast_before = rig.toast();
    rig.later(nexus_core::own_lists::EDIT_LIMIT_MS + 1_000);
    ctl.edits_due();
    rig.settle();
    assert_eq!(rig.toast(), toast_before, "cancelled timeout must not fire");
}

/// C71 M1 (order 1): Ctrl+Z while a remove waits must never undo an older edit; once the
/// server says yes to the waiting remove, it is undone at once with one toast ("Put back").
#[test]
fn c71_m1_ctrl_z_while_remove_waits_holds_undo_for_latest_remove_without_undoing_older_edit() {
    let rig = Rig::new(&[], &["alder", "birch", "cedar"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch", "cedar"]);

    // First remove settles and arms Undo for "alder".
    ctl.open_track_menu(rig.row_of("alder"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    rig.until("alder removed", |_| rig.shown() == ids(&["birch", "cedar"]));
    assert!(rig.toast().contains("Removed from the playlist"));

    // Start removing "birch" while updatePlaylist is held, then press Ctrl+Z.
    rig.hold("/rest/updatePlaylist", 1);
    ctl.open_track_menu(rig.row_of("birch"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    let write = rig.held("/rest/updatePlaylist");
    assert!(ctl.tracks_model.row_data(rig.row_of("birch")).unwrap().removing);

    ctl.undo_shortcut();
    rig.settle();
    assert_eq!(rig.shown(), ids(&["birch", "cedar"]), "Ctrl+Z must not undo older edit (alder)");
    assert_eq!(rig.lib().playlist, ids(&["birch", "cedar"]), "server must still not have alder back");
    assert!(ctl.tracks_model.row_data(rig.row_of("birch")).unwrap().removing, "birch stays dimmed while waiting");

    // Server confirms birch's removal -> immediately undone ("Put back"), alder stays removed.
    rig.release(write, Release::Answer);
    rig.until("birch put back on server and toast says Put back", |_| {
        rig.toast() == "Put back" && rig.lib().playlist == ids(&["birch", "cedar"]) && !ctl.tracks_model.row_data(rig.row_of("birch")).unwrap().removing
    });
    assert_eq!(rig.shown(), ids(&["birch", "cedar"]), "birch stays restored and alder stays gone");
}

/// C71 M1 (order 2): Ctrl+Z while a remove waits, then the remove times out -> older edit is
/// never undone, the waiting row un-dims with the timeout toast.
#[test]
fn c71_m1_ctrl_z_while_remove_waits_then_timeout_does_not_undo_older_edit() {
    let rig = Rig::new(&[], &["alder", "birch", "cedar"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch", "cedar"]);

    ctl.open_track_menu(rig.row_of("alder"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    rig.until("alder removed", |_| rig.shown() == ids(&["birch", "cedar"]));

    rig.hold("/rest/updatePlaylist", 1);
    ctl.open_track_menu(rig.row_of("birch"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    let _write = rig.held("/rest/updatePlaylist");

    ctl.undo_shortcut();
    rig.settle();
    assert_eq!(rig.shown(), ids(&["birch", "cedar"]), "older edit must not be undone");

    rig.later(nexus_core::own_lists::EDIT_LIMIT_MS);
    ctl.edits_due();
    rig.settle();
    assert_eq!(rig.toast(), "Not removed from the playlist. The server didn't answer in time.");
    assert_eq!(rig.shown(), ids(&["birch", "cedar"]), "alder stays removed, birch stays present");
    assert!(!ctl.tracks_model.row_data(rig.row_of("birch")).unwrap().removing);
}

/// C71 M2(a): hover prefetch during an outage must never store a fallback artist page in the
/// memory cache; opening after recovery asks the server and shows Popular.
#[test]
fn c71_m2a_prefetch_during_outage_does_not_cache_fallback_artist_page() {
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    rig.lib().top_songs = ids(&["alder", "birch"]);

    rig.hold("/rest/getArtist", 1);
    ctl.prefetch(Route::Artist("art-1".into()));
    let held = rig.held("/rest/getArtist");
    rig.release(held, Release::Close);
    rig.until("prefetch finished", |_| !ctl.prefetching.borrow().contains("artist:art-1"));
    assert!(!ctl.cache.borrow().contains_key("artist:art-1"), "fallback artist page must never enter memory cache");

    // Server recovered: opening the artist asks the server and loads Popular.
    let asked = rig.asked("/rest/getArtist");
    rig.open(Route::Artist("art-1".into()));
    rig.until("full artist page with Popular loaded", |_| {
        !ctl.page.borrow().local && ctl.page.borrow().tracks_title == "Popular" && !ctl.page.borrow().songs.is_empty()
    });
    assert!(rig.asked("/rest/getArtist") > asked, "server must be asked after outage prefetch");
}

/// C71 M2(b): a network failure behind an artist fallback still reaches the connection check
/// (which has no answer either: `set_unreachable(true)`), and recovery refreshes the open artist
/// page with Popular.
#[test]
fn c71_m2b_artist_fallback_on_network_error_marks_unreachable_and_recovers_with_popular() {
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    rig.lib().top_songs = ids(&["alder"]);

    rig.hold("/rest/getArtist", 1);
    rig.hold("/rest/ping", 1);
    rig.open(Route::Artist("art-1".into()));
    let held = rig.held("/rest/getArtist");
    rig.release(held, Release::Close);
    let look = look_after_a_drop(&rig);
    rig.release(look, Release::Close);
    let view = ctl.ui.global::<ui::View>();
    rig.until("fallback artist shown and server marked unreachable", |_| {
        !view.get_loading() && ctl.page.borrow().local && ctl.unreachable.get()
    });
    assert_eq!(view.get_error(), "");

    // Server back: connection check succeeds and recovery refreshes the open artist page with Popular.
    ctl.check_connection();
    rig.until("artist page refreshed with Popular after recovery", |_| {
        !ctl.unreachable.get() && !ctl.page.borrow().local && ctl.page.borrow().tracks_title == "Popular" && !ctl.page.borrow().songs.is_empty()
    });
}

/// C71 M3: Play on a full online artist page with a failed album lookup shows the failure and
/// leaves the queue untouched (no silent partial local queue); fallback/offline plays locally.
#[test]
fn c71_m3_play_on_full_online_artist_page_fails_loudly_without_partial_queue_while_fallback_plays_local() {
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    let mut local_song = song("alder");
    local_song.album_id = "al-1".into();
    local_song.artist_id = "art-1".into();
    local_song.album = "Long Hours".into();
    let dl_dir = rig.folder.join("dl-m3");
    std::fs::create_dir_all(&dl_dir).unwrap();
    std::fs::write(dl_dir.join("alder.mp3"), b"fake-audio").unwrap();
    let entry = crate::downloads::Entry { song: local_song.clone(), file: "alder.mp3".into(), bytes: 10, at: 1 };
    std::fs::write(crate::downloads::index_file(&dl_dir, "test"), serde_json::to_vec(&[entry]).unwrap()).unwrap();
    *ctl.downloads.borrow_mut() = crate::downloads::Downloads::load(dl_dir, "test");

    rig.open(Route::Artist("art-1".into()));
    rig.until("online artist page loaded", |_| !ctl.page.borrow().local && ctl.page.borrow().title == "Slow Signal");

    // Fail getAlbum on the full online page -> toast reports error, queue stays empty.
    rig.hold("/rest/getAlbum", 1);
    ctl.play_page(true);
    let held = rig.held("/rest/getAlbum");
    rig.release(held, Release::Close);
    rig.until("failure toast shown", |_| rig.toast().contains("Can't reach the server"));
    assert!(ctl.playback.borrow().order.is_empty(), "online album lookup failure must leave queue untouched");

    // Offline fallback page (uncached): Play uses local album songs without hitting getAlbum.
    ctl.invalidate("artist:art-1");
    ctl.set_offline_mode(true);
    rig.open(Route::Artist("art-1".into()));
    rig.until("offline fallback artist page loaded", |_| ctl.page.borrow().local && ctl.page.borrow().can_play);
    let album_asks = rig.asked("/rest/getAlbum");
    ctl.play_page(true);
    rig.until("fallback artist page plays local album songs", |_| !ctl.playback.borrow().order.is_empty());
    assert_eq!(rig.asked("/rest/getAlbum"), album_asks, "offline fallback must not call getAlbum");
}

/// C71 S1: a second remove of a song while the first waits is ignored; a zero-write
/// outcome (song already gone elsewhere) un-dims and re-reads without "Removed" or Undo.
#[test]
fn c71_s1_second_remove_ignored_while_waiting_and_zero_write_ends_without_removed_toast() {
    let rig = Rig::new(&[], &["alder", "birch", "cedar"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch", "cedar"]);

    rig.hold("/rest/updatePlaylist", 1);
    let alder = rig.row_of("alder");
    ctl.open_track_menu(alder, 0., 0.);
    ctl.menu_activated("remove-playlist");
    let write = rig.held("/rest/updatePlaylist");
    assert!(ctl.tracks_model.row_data(alder).unwrap().removing);

    let writes_before = rig.asked("/rest/updatePlaylist");
    ctl.open_track_menu(alder, 0., 0.);
    ctl.menu_activated("remove-playlist");
    rig.settle();
    rig.release(write, Release::Answer);
    rig.until("alder removed", |_| rig.shown() == ids(&["birch", "cedar"]));
    assert_eq!(rig.asked("/rest/updatePlaylist"), writes_before, "no second write");
    assert_eq!(rig.lib().playlist, ids(&["birch", "cedar"]));

    // Zero-write outcome: another device already removed "birch" on server before our worker reads it.
    *ctl.undo.borrow_mut() = None;
    ctl.toast("Ready");
    rig.lib().playlist = ids(&["cedar"]);
    ctl.open_track_menu(rig.row_of("birch"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    rig.until("page re-read to server truth", |_| rig.shown() == ids(&["cedar"]));
    rig.settle();
    assert!(!rig.toast().contains("Removed"), "zero-write must not claim Removed: {}", rig.toast());
    assert!(ctl.undo.borrow().is_none(), "zero-write must not arm Undo");
}

/// C71 S2: a remove fences the side bar count through settlement and asks for a fresh side bar
/// listing afterward so a pre-write listing cannot revert the count.
#[test]
fn c71_s2_remove_fences_stale_sidebar_listing_and_refreshes_sidebar_after_settlement() {
    let rig = Rig::new(&[], &["alder", "birch", "cedar"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch", "cedar"]);
    let listed = || ctl.playlists.borrow().iter().find(|p| p.id == "p").map(|p| p.song_count);
    ctl.reload_playlists();
    rig.until("side bar has 3", |_| listed() == Some(3));

    // Hold a pre-write getPlaylists (count 3) before starting the remove.
    rig.hold("/rest/getPlaylists", 1);
    rig.later(31_000);
    ctl.own_list_tick();
    let stale_sidebar = rig.held("/rest/getPlaylists");

    // Remove birch and let it settle -> count drops to 2 and a fresh getPlaylists runs.
    let before_fresh = rig.asked("/rest/getPlaylists");
    ctl.open_track_menu(rig.row_of("birch"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    rig.until("birch removed", |_| rig.shown() == ids(&["alder", "cedar"]) && listed() == Some(2));

    // Release the pre-write getPlaylists (which carried count 3): fenced, must not revert count to 3!
    // As soon as it has ended, a fresh one is asked for.
    rig.release(stale_sidebar, Release::Answer);
    rig.until("a fresh listing asked", |_| {
        assert_eq!(listed(), Some(2), "pre-write sidebar listing must not revert count to 3");
        rig.asked("/rest/getPlaylists") > before_fresh
    });
    rig.settle();
    assert_eq!(listed(), Some(2));
}

/// C71 S3: deleting the playlist on this PC cancels waiting removes and their timers so no
/// "Not removed…" can follow "Playlist deleted".
#[test]
fn c71_s3_local_playlist_delete_cancels_waiting_remove_and_its_timer() {
    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch"]);

    rig.hold("/rest/updatePlaylist", 1);
    ctl.open_track_menu(rig.row_of("birch"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    let held_remove = rig.held("/rest/updatePlaylist");
    assert!(ctl.tracks_model.row_data(rig.row_of("birch")).unwrap().removing);

    // Delete the playlist locally via its menu.
    ctl.list_deleted("playlist:p");
    ctl.toast("Playlist deleted");

    // Advancing past the 20 s limit must NOT fire "Not removed…".
    rig.later(nexus_core::own_lists::EDIT_LIMIT_MS + 1_000);
    ctl.edits_due();
    rig.settle();
    assert_eq!(rig.toast(), "Playlist deleted", "cancelled remove timer must not say Not removed");

    // Releasing the held remove late is also silent.
    rig.release(held_remove, Release::Answer);
    rig.settle();
    assert_eq!(rig.toast(), "Playlist deleted");
}

/// C71 F1: Ctrl+Z after leaving the playlist while a remove waits still marks that waiting
/// remove instead of falling through to an older edit, and puts it back once confirmed.
#[test]
fn c71_f1_ctrl_z_after_leaving_playlist_holds_undo_for_waiting_remove() {
    let rig = Rig::new(&[], &["alder", "birch", "cedar"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch", "cedar"]);

    // Remove alder and settle (arms Undo for alder).
    ctl.open_track_menu(rig.row_of("alder"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    rig.until("alder removed", |_| rig.shown() == ids(&["birch", "cedar"]));

    // Start held remove of birch, navigate away from the playlist, then press Ctrl+Z.
    rig.hold("/rest/updatePlaylist", 1);
    ctl.open_track_menu(rig.row_of("birch"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    let write = rig.held("/rest/updatePlaylist");
    rig.open(Route::Settings);
    rig.settle();

    ctl.undo_shortcut();
    rig.settle();
    assert_eq!(rig.lib().playlist, ids(&["birch", "cedar"]), "Ctrl+Z off-page must not restore alder");

    // Server confirms birch's removal -> birch is immediately put back with "Put back", alder stays gone.
    rig.release(write, Release::Answer);
    rig.until("birch put back with Put back toast", |_| {
        rig.toast() == "Put back" && rig.lib().playlist == ids(&["birch", "cedar"])
    });
    assert_eq!(rig.lib().playlist, ids(&["birch", "cedar"]));
}

/// C71 F5: Play on a full online artist page when unreachable is set (but Offline mode setting
/// is off) still asks getAlbum and fails loudly with the queue untouched.
#[test]
fn c71_f5_play_on_full_artist_page_with_unreachable_flag_and_offline_setting_off_asks_album_and_fails_loudly() {
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    let mut local_song = song("alder");
    local_song.album_id = "al-1".into();
    local_song.artist_id = "art-1".into();
    local_song.album = "Long Hours".into();
    let dl_dir = rig.folder.join("dl-f5");
    std::fs::create_dir_all(&dl_dir).unwrap();
    std::fs::write(dl_dir.join("alder.mp3"), b"fake-audio").unwrap();
    let entry = crate::downloads::Entry { song: local_song, file: "alder.mp3".into(), bytes: 10, at: 1 };
    std::fs::write(crate::downloads::index_file(&dl_dir, "test"), serde_json::to_vec(&[entry]).unwrap()).unwrap();
    *ctl.downloads.borrow_mut() = crate::downloads::Downloads::load(dl_dir, "test");

    rig.open(Route::Artist("art-1".into()));
    rig.until("full online artist page loaded", |_| !ctl.page.borrow().local && ctl.page.borrow().title == "Slow Signal");

    // Mark server unreachable while Offline mode setting stays off.
    ctl.set_unreachable(true);
    assert!(ctl.is_offline() && !ctl.settings.borrow().offline);

    let asks_before = rig.asked("/rest/getAlbum");
    rig.hold("/rest/getAlbum", 1);
    ctl.play_page(true);
    let held = rig.held("/rest/getAlbum");
    assert_eq!(rig.asked("/rest/getAlbum"), asks_before + 1, "full artist page must ask getAlbum when Offline setting is off");
    rig.release(held, Release::Close);
    rig.until("error toast shown", |_| rig.toast().contains("Can't reach the server"));
    assert!(ctl.playback.borrow().order.is_empty(), "queue must stay untouched on getAlbum failure");
}

/// C71 F6: Turning Offline mode off while an uncached fallback artist page is open refreshes it
/// immediately to the full online artist page with Popular.
#[test]
fn c71_f6_turning_offline_mode_off_with_fallback_artist_page_open_loads_popular() {
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    rig.lib().top_songs = ids(&["alder", "birch"]);

    ctl.set_offline_mode(true);
    rig.open(Route::Artist("art-1".into()));
    rig.until("offline fallback artist page loaded", |_| ctl.page.borrow().local && ctl.page.borrow().label == "Artist");
    assert_ne!(ctl.page.borrow().tracks_title, "Popular");

    // Turn Offline mode off without leaving the page -> full page with Popular loads.
    ctl.set_offline_mode(false);
    rig.until("full artist page with Popular loaded after turning Offline off", |_| {
        !ctl.page.borrow().local && ctl.page.borrow().tracks_title == "Popular" && !ctl.page.borrow().songs.is_empty()
    });
}

/// C72: a received playlist hint updates the side bar, the open playlist page, and an off-screen
/// playlist the queue follows, without queueing any outgoing hint (no echo).
#[test]
fn c72_received_hint_updates_sidebar_open_playlist_and_playing_queue_without_echo() {
    use nexus_core::link::message::PlaylistHint;
    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch"]);
    ctl.reload_playlists();
    rig.until("side bar has Porch (2)", |_| {
        ctl.playlists.borrow().iter().any(|p| p.id == "p" && p.name == "Porch" && p.song_count == 2)
    });

    // External rename + add on server; hint arrives without waiting 30 s.
    {
        let mut lib = rig.lib();
        lib.name = "Veranda".into();
        lib.playlist = ids(&["alder", "birch", "cedar"]);
    }
    ctl.playlist_hint_received(PlaylistHint::Ids(vec!["p".into()]));
    rig.until("side bar and open page updated from hint", |_| {
        rig.shown() == ids(&["alder", "birch", "cedar"])
            && ctl.playlists.borrow().iter().any(|p| p.id == "p" && p.name == "Veranda" && p.song_count == 3)
    });
    assert_eq!(ctl.link.playlist_outbox.borrow().next_ms(0), None, "received hint must never echo to outbox");

    // Queue playing from playlist:p while user is on Settings (off-screen).
    ctl.play_page(true);
    rig.until("queue started from playlist:p", |_| {
        ctl.playback.borrow().source == "playlist:p" && ctl.playback.borrow().queue.len() == 3
    });
    rig.open(Route::Settings);
    rig.settle();
    rig.lib().playlist = ids(&["alder", "birch", "cedar", "dogwood"]);
    ctl.playlist_hint_received(PlaylistHint::Ids(vec!["p".into()]));
    rig.until("off-screen playing queue updated from hint", |_| {
        ctl.playback.borrow().queue.iter().any(|s| s.id == "dogwood")
    });
    assert_eq!(ctl.link.playlist_outbox.borrow().next_ms(0), None, "off-screen hint read must never echo");
}

/// C72 F3: a playlist hint arriving while an own edit waits asks nothing and remembers nothing;
/// settlement reads each fenced key once and shows the other device's change.
#[test]
fn c72_hint_while_own_edit_waits_asks_nothing_and_settlement_reads_once() {
    use nexus_core::link::message::PlaylistHint;
    let rig = Rig::new(&[], &["alder", "birch", "cedar"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch", "cedar"]);
    ctl.reload_playlists();
    rig.until("side bar loaded", |_| ctl.playlists.borrow().len() == 1);

    rig.hold("/rest/updatePlaylist", 1);
    ctl.open_track_menu(rig.row_of("birch"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    let write = rig.held("/rest/updatePlaylist");

    // Hint arrives while remove waits (reads.changing > 0): asks nothing, remembers nothing, and
    // a periodic check tick before 30 s must not fire a read either.
    let pl_before = rig.asked("/rest/getPlaylist");
    let sb_before = rig.asked("/rest/getPlaylists");
    ctl.playlist_hint_received(PlaylistHint::Ids(vec!["p".into()]));
    rig.settle();
    rig.later(5_000);
    ctl.own_list_tick();
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), pl_before, "hint must ask nothing while own edit waits");
    assert_eq!(rig.asked("/rest/getPlaylists"), sb_before, "hint must ask no sidebar read while remove waits");

    // Another device added dogwood; our remove confirms -> settlement reads each key exactly once.
    // Hold getPlaylists until getPlaylist finishes so pre-existing reload_changed_playlist (which
    // checks listed song_count against the local page when getPlaylists arrives first on api_pool)
    // does not race ahead of list_outdated's concurrent getPlaylist.
    rig.lib().playlist.push("dogwood".into());
    rig.hold("/rest/getPlaylists", 1);
    rig.release(write, Release::Answer);
    rig.until("merged truth shown after own edit settles", |_| {
        rig.shown() == ids(&["alder", "cedar", "dogwood"])
    });
    let sb_read = rig.held("/rest/getPlaylists");
    rig.release(sb_read, Release::Answer);
    rig.until("side bar updated after settlement", |_| {
        ctl.playlists.borrow().iter().any(|p| p.id == "p" && p.song_count == 3)
    });
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), pl_before + 1, "exactly one fresh playlist read at settlement");
    assert_eq!(rig.asked("/rest/getPlaylists"), sb_before + 1, "exactly one fresh sidebar read at settlement");
}

/// C72: the periodic reads of the page and side bar both have the old two-song snapshot.
/// Hold both and their trailing reads so the two responses can be delivered in either order.
fn hint_during_playlist_read() -> (Rig, usize, usize) {
    use nexus_core::link::message::PlaylistHint;
    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch"]);
    rig.hold("/rest/getPlaylist", 2);
    rig.hold("/rest/getPlaylists", 2);
    rig.later(31_000);
    ctl.own_list_tick();
    let inflight = rig.held("/rest/getPlaylist");
    let sidebar = rig.held("/rest/getPlaylists");
    rig.lib().playlist = ids(&["alder", "birch", "cedar"]);
    let gets_during = rig.asked("/rest/getPlaylist");
    assert_eq!(gets_during, 2);
    ctl.playlist_hint_received(PlaylistHint::Ids(vec!["p".into()]));
    ctl.playlist_hint_received(PlaylistHint::Ids(vec!["p".into()]));
    assert_eq!(rig.asked("/rest/getPlaylist"), gets_during, "no second concurrent read while one is out");

    rig.release(inflight, Release::Answer);
    let trailing = rig.held("/rest/getPlaylist");
    assert_eq!(rig.asked("/rest/getPlaylist"), gets_during + 1, "exactly one trailing read");
    (rig, trailing, sidebar)
}

fn playlist_reads_finished(rig: &Rig, reads: usize) {
    rig.until("both reads settled", |ctl| {
        assert!(rig.asked("/rest/getPlaylist") <= reads, "unexpected further read");
        let lists = ctl.own_lists.lists.borrow();
        [SIDEBAR, "playlist:p"].iter().all(|key| !lists.reading(key, ctl.list_now_ms()))
    });
    let lists = rig.ctl.own_lists.lists.borrow();
    assert!(!lists.owed_now("playlist:p") && !lists.owed_now(SIDEBAR));
    assert_eq!(rig.asked("/rest/getPlaylist"), reads);
    assert_eq!(rig.asked("/rest/getPlaylists"), 2);
}

/// C72: two hints arriving during a read trigger just one trailing read. Let the old side
/// bar finish before the page paints, and the changed count arrive after it paints.
#[test]
fn c72_hint_during_inflight_read_triggers_one_trailing_read() {
    let (rig, trailing, sidebar) = hint_during_playlist_read();
    rig.release(sidebar, Release::Answer);
    let changed = rig.held("/rest/getPlaylists");
    rig.release(trailing, Release::Answer);
    rig.until("trailing read picked up cedar", |_| rig.shown() == ids(&["alder", "birch", "cedar"]));
    rig.release(changed, Release::Answer);
    playlist_reads_finished(&rig, 3);
    assert_eq!(rig.shown(), ids(&["alder", "birch", "cedar"]));
}

fn sidebar_count_during_trailing_read(last: &str) {
    let (rig, trailing, sidebar) = hint_during_playlist_read();
    // The trailing page has already read cedar. The side bar samples the server later.
    rig.lib().playlist = ids(&["alder", "birch", last]);
    rig.release(sidebar, Release::Answer);
    let changed = rig.held("/rest/getPlaylists");
    rig.release(changed, Release::Answer);
    rig.until("changed count arrived before the page", |ctl| {
        ctl.playlists.borrow().iter().any(|p| p.id == "p" && p.song_count == 3)
    });
    assert_eq!(rig.shown(), ids(&["alder", "birch"]));
    assert_eq!(rig.asked("/rest/getPlaylist"), 3, "still only one read in flight");
    rig.hold("/rest/getPlaylist", 1);
    rig.release(trailing, Release::Answer);
    let check = rig.held("/rest/getPlaylist");
    assert_eq!(rig.shown(), ids(&["alder", "birch", "cedar"]));
    rig.release(check, Release::Answer);
    playlist_reads_finished(&rig, 4);
    assert_eq!(rig.shown(), ids(&["alder", "birch", last]));
}

#[test]
fn c72_changed_sidebar_count_during_the_trailing_read_asks_once_more_and_stops() {
    sidebar_count_during_trailing_read("cedar");
}

#[test]
fn c72_the_later_count_can_hide_a_second_edit_of_the_same_size() {
    sidebar_count_during_trailing_read("dogwood");
}

/// C72: a playlist hint for a playlist deleted elsewhere retires the open page and drops it
/// from the side bar without waiting 30 s.
#[test]
fn c72_hint_for_deleted_playlist_retires_open_page_and_sidebar() {
    use nexus_core::link::message::PlaylistHint;
    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch"]);
    ctl.reload_playlists();
    rig.until("side bar lists Porch", |_| ctl.playlists.borrow().iter().any(|p| p.id == "p"));

    rig.lib().deleted = true;
    ctl.playlist_hint_received(PlaylistHint::Ids(vec!["p".into()]));
    let view = ctl.ui.global::<ui::View>();
    rig.until("open playlist retired and side bar cleared", |_| {
        view.get_error() == "This playlist has been deleted." && ctl.playlists.borrow().is_empty()
    });
}

/// C72: a playlist hint is ignored while Offline, while the window is hidden, and late reads
/// from before an account switch are dropped.
#[test]
fn c72_hint_ignored_when_offline_hidden_or_after_account_switch() {
    use nexus_core::link::message::PlaylistHint;
    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch"]);
    ctl.reload_playlists();
    rig.until("side bar loaded", |_| ctl.playlists.borrow().len() == 1);

    // Offline mode: hint sends zero server requests.
    ctl.set_offline_mode(true);
    let asks = rig.asked("/rest/getPlaylists") + rig.asked("/rest/getPlaylist");
    ctl.playlist_hint_received(PlaylistHint::All);
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylists") + rig.asked("/rest/getPlaylist"), asks, "offline must ask nothing");
    ctl.set_offline_mode(false);
    rig.settle();

    // Account switch while a hint-started getPlaylists is in flight: stale reply dropped.
    rig.lib().name = "Old Account List".into();
    rig.hold("/rest/getPlaylists", 1);
    ctl.playlist_hint_received(PlaylistHint::Ids(vec!["p".into()]));
    let held = rig.held("/rest/getPlaylists");
    ctl.playlists.borrow_mut().clear();
    ctl.turn.set(ctl.turn.get().wrapping_add(1));
    ctl.new_list_turn();
    rig.release(held, Release::Answer);
    rig.settle();
    assert!(ctl.playlists.borrow().is_empty(), "stale hint read after account switch must be dropped");
}

/// C72: only server-confirmed writes queue outgoing playlist hints; refusals, zero-writes, and
/// periodic polls queue nothing.
#[test]
fn c72_only_confirmed_writes_send_hints_never_refusals_zero_writes_or_polls() {
    use nexus_core::link::message::PlaylistHint;
    let rig = Rig::new(&[], &["alder", "birch", "cedar"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch", "cedar"]);

    // 1. Periodic poll queues no hint.
    rig.later(31_000);
    ctl.own_list_tick();
    rig.settle();
    assert_eq!(ctl.link.playlist_outbox.borrow().next_ms(0), None, "poll must not queue a hint");

    // 2. Server refusal on remove queues no hint.
    rig.hold("/rest/updatePlaylist", 1);
    ctl.open_track_menu(rig.row_of("birch"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    let refused = rig.held("/rest/updatePlaylist");
    rig.release(refused, Release::Refuse(50));
    rig.until("refusal toast", |_| rig.toast().contains("Not removed"));
    assert_eq!(ctl.link.playlist_outbox.borrow().next_ms(0), None, "refused write must not queue a hint");

    // 3. Zero-write (song already gone elsewhere) queues no hint.
    rig.lib().playlist = ids(&["alder", "cedar"]);
    ctl.open_track_menu(rig.row_of("birch"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    rig.until("zero-write reconciled", |_| rig.shown() == ids(&["alder", "cedar"]));
    assert_eq!(ctl.link.playlist_outbox.borrow().next_ms(0), None, "zero-write must not queue a hint");

    // 4. Confirmed remove queues a hint ONLY after server confirms (never at press).
    rig.hold("/rest/updatePlaylist", 1);
    ctl.open_track_menu(rig.row_of("cedar"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    let held = rig.held("/rest/updatePlaylist");
    assert_eq!(ctl.link.playlist_outbox.borrow().next_ms(0), None, "never queued at press before server answers");
    rig.release(held, Release::Answer);
    rig.until("cedar removed", |_| rig.shown() == ids(&["alder"]));
    let hint = ctl.link.playlist_outbox.borrow_mut().take(crate::nexus::link_now_ms() + 200, 1);
    assert_eq!(hint, Some(PlaylistHint::Ids(vec!["p".into()])));
}

/// C72 F4: a hint naming both the open playlist and the followed (playing) playlist reads both
/// (along with the side bar) without dropping the followed playlist behind a two-key cap.
#[test]
fn c72_hint_naming_both_open_and_followed_playlist_reads_both() {
    use nexus_core::link::message::PlaylistHint;
    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    rig.lib().second_playlist = Some(("Harbour".into(), ids(&["elm", "fir"])));

    // Start playing from playlist:q, then open playlist:p on screen.
    rig.open_read(Route::Playlist("q".into()), &["elm", "fir"]);
    ctl.play_page(true);
    rig.until("playing from playlist:q", |_| {
        ctl.playback.borrow().source == "playlist:q" && ctl.playback.borrow().queue.len() == 2
    });
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch"]);
    ctl.reload_playlists();
    rig.until("side bar lists both playlists", |_| ctl.playlists.borrow().len() == 2);

    // Another device changes both playlists; one hint naming both updates open page, playing queue, and sidebar.
    {
        let mut lib = rig.lib();
        lib.playlist = ids(&["alder", "birch", "cedar"]);
        lib.second_playlist = Some(("Harbour".into(), ids(&["elm", "fir", "gorse"])));
    }
    ctl.playlist_hint_received(PlaylistHint::Ids(vec!["p".into(), "q".into()]));
    rig.until("open page, playing queue, and sidebar all updated", |_| {
        rig.shown() == ids(&["alder", "birch", "cedar"])
            && ctl.playback.borrow().queue.iter().any(|s| s.id == "gorse")
            && ctl.playlists.borrow().iter().any(|p| p.id == "p" && p.song_count == 3)
            && ctl.playlists.borrow().iter().any(|p| p.id == "q" && p.song_count == 3)
    });
}

/// C72 F2: an import that matched/added zero songs sends no playlist hint; one that added songs
/// sends a bulk All hint.
#[test]
fn c72_import_with_zero_added_sends_no_hint_while_added_sends_all() {
    use crate::import::ListReport;
    use nexus_core::link::message::PlaylistHint;
    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;

    let empty = ListReport {
        name: "Unmatched".into(),
        playlist: String::new(),
        total: 3,
        ..Default::default()
    };
    ctl.import_finished(Ok(vec![empty]), None);
    assert_eq!(ctl.link.playlist_outbox.borrow().next_ms(0), None, "zero-added import must queue no hint");

    let written = ListReport {
        name: "Matched".into(),
        playlist: "p".into(),
        total: 2,
        found: 1,
        added: 1,
        ..Default::default()
    };
    ctl.import_finished(Ok(vec![written]), None);
    let hint = ctl.link.playlist_outbox.borrow_mut().take(crate::nexus::link_now_ms() + 200, 1);
    assert_eq!(hint, Some(PlaylistHint::All), "import with added > 0 must queue All hint");
}

/// Nothing is said while a long import runs, so Import is pressed again: that begins no second one,
/// which would make each playlist twice. When it is done, it may be pressed again.
#[test]
fn an_import_pressed_again_while_one_runs_begins_no_second_one() {
    use crate::search::{Index, Library as Copy, set_current};
    let events = crate::controller::test_loop::take();
    let dir = std::env::temp_dir().join(crate::config::temp_for(Path::new("nexus-import-twice")));
    let ctl = Controller::test_window(crate::config::Paths::in_dir(&dir));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("Winter.csv");
    std::fs::write(&file, "Track Name,Artist Name(s)\nAlder,Pine\nNever here,Nobody\n").unwrap();
    let alder = Song { id: "alder".into(), title: "Alder".into(), artist: "Pine".into(), ..Default::default() };
    set_current(Some(Index::new(Copy { songs: vec![alder], ..Default::default() })));
    let (let_go, held) = std::sync::mpsc::channel::<()>();
    let held = Mutex::new(held);
    let (asked, made) = (Arc::new(Mutex::new(0)), Arc::new(Mutex::new(0)));
    let (asks, makes) = (asked.clone(), made.clone());
    let address = fake::server(move |target, _, stream| {
        if target.starts_with("/rest/createPlaylist") {
            *makes.lock().unwrap() += 1;
            let _ = held.lock().unwrap().recv_timeout(Duration::from_secs(20));
            return fake::ok(stream, r#""playlist":{"id":"p","name":"Winter","songCount":1}"#);
        }
        if target.starts_with("/rest/getPlaylists") { *asks.lock().unwrap() += 1; }
        fake::ok(stream, r#""playlists":{}"#);
    });
    ctl.set_test_client(Client::new(&address, "walker", "made-up"));
    let said = || ctl.ui.global::<ui::Toast>().get_text().to_string();

    ctl.run_import(vec![file.clone()]);
    assert_eq!(said(), "Importing your playlists…");
    let until = Instant::now() + Duration::from_secs(10);
    while *made.lock().unwrap() == 0 {
        assert!(Instant::now() < until, "the first import asked for nothing");
        std::thread::sleep(Duration::from_millis(5));
    }
    ctl.start_import();
    assert_eq!(said(), "Your playlists are still being imported.");
    ctl.run_import(vec![file.clone()]);
    assert_eq!(said(), "Your playlists are still being imported.");
    let read = *asked.lock().unwrap();
    let_go.send(()).unwrap();
    let_go.send(()).unwrap();
    events.rest(&ctl);
    assert_eq!((read, *made.lock().unwrap()), (1, 1));
    let report = ctl.import_report.borrow().clone().expect("its report");
    assert_eq!((report.notice.as_str(), report.songs.len()), ("", 1));

    ctl.run_import(vec![file]);
    assert_eq!(said(), "Importing your playlists…");
    let_go.send(()).unwrap();
    events.rest(&ctl);
    assert_eq!(*made.lock().unwrap(), 2);
    set_current(None);
    events.finish();
    ctl.release_test_window();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The page of an import with a playlist that failed says which and why, whole; its card in short.
#[test]
fn the_report_of_an_import_names_the_playlist_that_failed_and_dates_the_others() {
    use crate::import::ListReport;
    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    let list = |name: &str, id: &str, found: usize, added: usize, failed: &str| ListReport {
        name: name.into(), playlist: id.into(), total: 4, found, added, failed: failed.into(),
        dated: (0..added).map(|n| (format!("s{n}"), 1_700_000_000 + n as i64)).collect(), ..Default::default()
    };
    ctl.import_finished(Ok(vec![
        list("First", "p", 4, 4, ""), list("Second", "", 3, 0, "The server didn't answer."), list("Third", "q", 4, 2, "The server didn't answer."),
    ]), None);
    let page = ctl.import_report.borrow().clone().unwrap();
    assert_eq!(page.notice, "Not brought over: “Second”. The server didn't answer. Brought over only in part: “Third”. The server didn't answer.");
    assert_eq!(page.lead[0].cards.iter().map(|card| card.subtitle.as_str()).collect::<Vec<_>>(),
        ["4 of 4 songs found", "Not brought over", "2 added, then it stopped"]);
    assert_eq!(ctl.ui.global::<ui::View>().get_notice(), page.notice);
    // What came over has its date on Spotify, whole playlist or not.
    let dates = |id: &str| ctl.added.borrow().dates(id, &["s0", "s1", "s2", "s3"].map(song));
    assert_eq!(dates("p"), [0, 1, 2, 3].map(|n| 1_700_000_000 + n));
    assert_eq!(dates("q")[..2], [1_700_000_000, 1_700_000_001]);

    // A playlist that was there with three of its songs, and got one of the other two: only that one
    // is this import's.
    ctl.import_finished(Ok(vec![ListReport { existed: true, total: 5, ..list("Third", "q", 5, 1, "The server didn't answer.") }]), None);
    let page = ctl.import_report.borrow().clone().unwrap();
    assert_eq!(page.lead[0].cards[0].subtitle, "1 added, then it stopped");
}

/// Core holds the music sign-in as refused (or no longer), as the sign-in's component says it.
fn refuse(ctl: &Rc<Controller>, refused: bool) {
    crate::offline::MUSIC_REFUSED.store(refused, std::sync::atomic::Ordering::SeqCst);
    ctl.sync_offline();
}

/// C89: an error already drawn on a page follows the chip between "can't be reached" and the
/// refused sign-in, both ways, whichever it was opened under; nothing is asked of the server
/// for it, and another error stays as it is.
#[test]
fn c89_a_page_s_error_says_what_the_chip_says() {
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    let refused = crate::subsonic::REFUSED;
    let error = || ctl.ui.global::<ui::View>().get_error().to_string();
    let notice = || ctl.ui.global::<ui::View>().get_notice().to_string();
    let asked = || rig.lib().asked.values().sum::<usize>();

    // An album opened with the server out of reach: it comes back refusing, and is gone again.
    rig.hold("/rest/getAlbum", usize::MAX);
    rig.open(Route::Album("a".into()));
    rig.until("the album's error", |_| {
        rig.release_all("/rest/getAlbum", Release::Close);
        !error().is_empty()
    });
    let away = error();
    assert!(away.starts_with("Can't reach the server."), "{away}");
    rig.settle();
    let calls = asked();
    refuse(ctl, true);
    assert_eq!(error(), refused);
    refuse(ctl, false);
    assert_eq!(error(), away);
    rig.settle();
    assert_eq!(asked(), calls, "words only: the server was asked for nothing");

    // The same with a proxy before the server, which answers for it while it is down.
    rig.open(Route::Album("d".into()));
    rig.until("the proxy's error", |_| {
        rig.release_all("/rest/getAlbum", Release::Garbage);
        error() == "Your music server isn't answering (HTTP status 502)."
    });
    let proxy = error();
    refuse(ctl, true);
    assert_eq!(error(), refused);
    refuse(ctl, false);
    assert_eq!(error(), proxy);

    // Opened while refused: then the server is out of reach.
    rig.stop("/rest/getAlbum");
    rig.lib().refuse.insert("/rest/getAlbum".into(), 40);
    refuse(ctl, true);
    rig.open(Route::Album("b".into()));
    rig.until("the second album's error", |_| error() == refused);
    refuse(ctl, false);
    assert_eq!(error(), "Can't reach your server.");

    // An album the server hasn't got: nothing to do with the connection.
    rig.lib().refuse.insert("/rest/getAlbum".into(), 70);
    ctl.set_test_client(Client::new(&rig.address, "fixture", "fixture"));
    rig.open(Route::Album("c".into()));
    rig.until("the third album's error", |_| !error().is_empty());
    let gone = error();
    refuse(ctl, true);
    assert_eq!(error(), gone);

    // Own lists, with no copy kept: a playlist, and Liked songs with a like made here.
    ctl.set_unreachable(true);
    rig.open(Route::Playlist("p".into()));
    rig.until("the playlist's error", |_| error() == refused);
    refuse(ctl, false);
    assert_eq!(error(), "This list isn't kept on this PC, and the server can't be reached.");
    ctl.toggle_song_star(&song("alder"));
    rig.open(Route::Liked);
    rig.until("the liked songs known here", |_| !notice().is_empty());
    assert_eq!(notice(), "The rest of Liked songs isn't kept on this PC. It shows here once the server can be reached.");
    refuse(ctl, true);
    assert_eq!(notice(), format!("The rest of Liked songs isn't kept on this PC. {refused}"));
    refuse(ctl, false);
    assert_eq!(notice(), "The rest of Liked songs isn't kept on this PC. It shows here once the server can be reached.");
}

/// C89: while the playlists have not been read, the side bar says why and not that there are
/// none; read, they show, or it says there are none.
#[test]
fn c89_the_side_bar_claims_no_playlists_only_once_it_has_read_them() {
    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    let says = || ctl.ui.global::<ui::App>().get_playlists_note().to_string();
    ctl.sync_offline();
    assert_eq!(says(), "", "not read yet: nothing is claimed");
    ctl.set_unreachable(true);
    assert_eq!(says(), "Can't reach your server");
    refuse(ctl, true);
    assert_eq!(says(), "The music server didn't accept the sign-in");
    refuse(ctl, false);
    ctl.settings.borrow_mut().offline = true;
    ctl.sync_offline();
    assert_eq!(says(), "Offline mode is on");
    ctl.settings.borrow_mut().offline = false;
    ctl.set_unreachable(false);
    assert_eq!(says(), "");
    rig.hold("/rest/getPlaylists", 1);
    ctl.reload_playlists();
    let first = rig.held("/rest/getPlaylists");
    rig.release(first, Release::Garbage);
    rig.until("that they could not be read", |_| says() == "Your playlists could not be read. Trying again.");
    // By itself, long before the half minute a list that has been read waits.
    rig.later(2_500);
    rig.until("the playlists", |_| !ctl.playlists.borrow().is_empty());
    assert_eq!(says(), "Playlists you create show up here.");
    rig.lib().deleted = true;
    ctl.sidebar_changed();
    rig.until("none any more", |_| ctl.playlists.borrow().is_empty());
    assert_eq!(says(), "Playlists you create show up here.");
    ctl.set_unreachable(true);
    assert_eq!(says(), "Playlists you create show up here.", "read, and none: still so");
}

#[test]
fn c93_only_a_failed_confirmation_of_a_gateway_page_starts_reconnect() {
    for (status, body, away) in [
        (502, "<html>Bad gateway</html>", true),
        (503, "{}", true),
        (504, "", true),
        (200, "{}", false),
        (404, "<html>Missing</html>", false),
        (200, r#"{"subsonic-response":{"status":"failed","error":{"code":70}}}"#, false),
    ] {
        // Slint's platform is installed once per thread.
        std::thread::spawn(move || check_gateway(status, body, away)).join().unwrap();
    }
}

fn check_gateway(status: u16, body: &'static str, away: bool) {
    use std::io::Write;
    let rig = Rig::new(&[], &[]);
    let asked = Arc::new(Mutex::new(Vec::new()));
    let calls = asked.clone();
    let address = fake::server(move |target, _, stream| {
        let path = target.split('?').next().unwrap();
        calls.lock().unwrap().push(path.to_string());
        if path == "/rest/ping" { return garbage(stream); }
        if path != "/rest/getAlbum" { return fake::ok(stream, ""); }
        let _ = write!(stream, "HTTP/1.1 {status} Reply\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    });
    rig.ctl.set_test_client(Client::new(&address, "fixture", "fixture"));
    rig.open(Route::Album("a".into()));
    rig.until("album error", |ctl| !ctl.ui.global::<ui::View>().get_error().is_empty());
    let app = rig.ctl.ui.global::<ui::App>();
    assert!(!app.get_offline(), "the page alone must not decide");
    if away { rig.until("failed confirmation", |_| app.get_offline()); }
    rig.settle();
    assert_eq!(app.get_offline(), away, "{status}: {body}");
    assert_eq!(rig.ctl.reconnect_timer.running(), away);
    if away { assert_eq!(app.get_offline_label(), "Can't reach server"); }
    if away {
        assert_eq!(asked.lock().unwrap().as_slice(), ["/rest/getAlbum", "/rest/ping"]);
        rig.ctl.check_connection(); // the existing tick, still away
        rig.until("second failed ping", |_| asked.lock().unwrap().len() == 3);
        rig.settle();
        assert_eq!(asked.lock().unwrap().as_slice(), ["/rest/getAlbum", "/rest/ping", "/rest/ping"]);
        // The same account is reachable again on the next tick.
        rig.ctl.set_test_client(Client::new(&rig.address, "fixture", "fixture"));
        rig.ctl.check_connection();
        rig.until("album reloaded", |_| rig.asked("/rest/getAlbum") == 1);
        assert!(!app.get_offline());
        assert!(!rig.ctl.reconnect_timer.running());
        assert_eq!(rig.toast(), "Back online");
    } else {
        assert_eq!(asked.lock().unwrap().as_slice(), ["/rest/getAlbum"]);
    }
}

fn slow_album() -> Rig {
    use std::io::Write;
    let rig = Rig::new(&[], &[]);
    let library = rig.library.clone();
    let address = fake::server(move |target, _, stream| {
        let path = target.split('?').next().unwrap();
        *library.lock().unwrap().asked.entry(path.to_string()).or_default() += 1;
        if path == "/rest/getAlbum" {
            let _ = write!(stream, "HTTP/1.1 504 Gateway Timeout\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        } else {
            fake::ok(stream, "");
        }
    });
    rig.ctl.set_test_client(Client::new(&address, "fixture", "fixture"));
    // A mistaken recovery would flush this even without a visible reload.
    rig.ctl.pending.borrow_mut().push(crate::offline::Pending::Rating { id: "a".into(), rating: 3 });
    rig
}

fn failed_album(rig: &Rig, id: &str) {
    rig.open(Route::Album(id.into()));
    rig.until("page timeout", |ctl| ctl.ui.global::<ui::View>().get_error().contains("504"));
}

fn page_only(rig: &Rig, albums: usize, pings: usize) {
    assert!(!rig.ctl.is_offline());
    assert!(!rig.ctl.reconnect_timer.running());
    assert!(rig.ctl.ui.global::<ui::View>().get_error().contains("504"));
    assert!(rig.toast().is_empty());
    assert_eq!(rig.ctl.pending.borrow().len(), 1);
    assert_eq!(rig.asked("/rest/getAlbum"), albums);
    assert_eq!(rig.asked("/rest/ping"), pings);
    assert_eq!(rig.lib().asked.len(), 2, "no catch-up calls");
}

#[test]
fn c93_one_slow_album_does_not_start_a_recovery_loop() {
    let rig = slow_album();
    failed_album(&rig, "a");
    rig.settle();
    for _ in 0..4 {
        rig.later(15_000);
        if rig.ctl.reconnect_timer.running() { rig.ctl.check_connection(); }
        rig.settle();
        page_only(&rig, 1, 1);
    }
}

#[test]
fn c93_persistent_timeouts_check_only_when_the_person_loads_the_page_again() {
    let rig = slow_album();
    failed_album(&rig, "a");
    rig.settle();
    for count in 1..=4 {
        rig.later(15_000);
        if rig.ctl.reconnect_timer.running() { rig.ctl.check_connection(); }
        rig.settle();
        page_only(&rig, count, count);
        rig.ctl.refresh_page();
        rig.until("another timeout", |ctl| ctl.ui.global::<ui::View>().get_error().contains("504"));
        rig.settle();
        page_only(&rig, count + 1, count + 1);
    }
}

#[test]
fn c93_ten_failed_pages_in_five_seconds_share_one_confirmation() {
    let rig = slow_album();
    for n in 0..10 {
        failed_album(&rig, &n.to_string());
        rig.later(400);
    }
    rig.settle();
    page_only(&rig, 10, 1);
}

#[test]
fn c93_no_confirmation_during_another_check_or_offline() {
    let rig = Rig::new(&[], &[]);
    rig.hold("/rest/ping", 1);
    rig.ctl.check_connection();
    let held = rig.held("/rest/ping");
    let fail = || rig.ctl.page_failed(&crate::subsonic::ApiError::Gateway(504));
    fail();
    rig.later(16_000);
    fail();
    rig.settle();
    assert!(!rig.ctl.is_offline());
    assert_eq!(rig.asked("/rest/ping"), 1);
    rig.release(held, Release::Answer);
    rig.settle();
    rig.ctl.settings.borrow_mut().offline = true;
    fail();
    rig.ctl.settings.borrow_mut().offline = false;
    assert!(!rig.ctl.is_offline());
    rig.ctl.set_unreachable(true);
    fail();
    rig.settle();
    assert_eq!(rig.asked("/rest/ping"), 1);
}

#[test]
fn c93_a_ping_reply_belongs_to_the_window_that_asked_even_if_the_turn_is_reused() {
    let mut rig = Rig::new(&[], &[]);
    rig.hold("/rest/ping", 1);
    rig.ctl.check_server();
    let held = rig.held("/rest/ping");
    let turn = rig.ctl.turn.get();
    rig.restart();
    // A fresh window can start its numbering over, as in the download restart test.
    rig.ctl.turn.set(turn);
    rig.release(held, Release::Garbage);
    rig.settle();
    assert!(!rig.ctl.is_offline());
    rig.ctl.page_failed(&crate::subsonic::ApiError::Gateway(504));
    rig.until("the new window can still confirm", |_| rig.asked("/rest/ping") == 2);
    rig.settle();
    assert!(!rig.ctl.is_offline());
}

/// The look at the server that follows a list's or a page's dropped reading (`/rest/ping` is
/// held): its number. Until it is answered the server is not taken to be away.
fn look_after_a_drop(rig: &Rig) -> usize {
    rig.until("the server asked, or taken to be away", |ctl| ctl.unreachable.get() || rig.waiting("/rest/ping") > 0);
    assert!(!rig.ctl.unreachable.get(), "taken to be away on that reading's word alone");
    rig.held("/rest/ping")
}

/// The reading of `path` that is due by itself, and is never answered.
fn drop_the_next_reading(rig: &Rig, path: &str) {
    rig.hold(path, 1);
    rig.later(31_000);
    rig.ctl.own_list_tick();
    let reading = rig.held(path);
    rig.release(reading, Release::Close);
}

/// WIN-AWAY-ON-ONE-DROP: one reading of Liked songs, or of the playlist on screen, gets no answer
/// and the server answers when it is asked: nothing is said or dimmed, and the list is read again.
#[test]
fn a_dropped_list_reading_with_the_server_there_changes_nothing_and_is_read_again() {
    let rig = Rig::new(&["alder"], &["birch"]);
    let ctl = &rig.ctl;
    for (route, path, had) in [
        (Route::Liked, "/rest/getStarred2", "alder"),
        (Route::Playlist("p".into()), "/rest/getPlaylist", "birch"),
    ] {
        rig.open_read(route, &[had]);
        rig.hold("/rest/ping", 1);
        drop_the_next_reading(&rig, path);
        let look = look_after_a_drop(&rig);
        rig.release(look, Release::Answer);
        rig.settle();
        assert!(!ctl.is_offline() && !ctl.reconnect_timer.running(), "{path}");
        assert_eq!((rig.toast().as_str(), ctl.ui.global::<ui::View>().get_error().as_str()), ("", ""), "{path}");
        assert_eq!(rig.shown(), ids(&[had]), "{path}");

        {
            let mut library = rig.lib();
            let list = if had == "alder" { &mut library.liked } else { &mut library.playlist };
            list.push("cedar".into());
        }
        rig.later(31_000);
        ctl.own_list_tick();
        rig.until("the list read again", |_| rig.shown() == ids(&[had, "cedar"]));
        assert_eq!(rig.toast(), "", "{path}");
    }
}

/// The server doesn't answer when it is asked either: it is away, and is asked for as ever.
#[test]
fn a_dropped_list_reading_with_the_server_gone_marks_it_away_once_it_was_asked() {
    let rig = Rig::new(&["alder"], &[]);
    rig.open_read(Route::Liked, &["alder"]);
    rig.hold("/rest/ping", 1);
    drop_the_next_reading(&rig, "/rest/getStarred2");
    let look = look_after_a_drop(&rig);
    rig.release(look, Release::Close);
    rig.until("the server away", |ctl| ctl.unreachable.get());
    assert!(rig.ctl.reconnect_timer.running());
    assert_eq!(rig.ctl.ui.global::<ui::App>().get_offline_label(), "Can't reach server");
}

/// Two lists' readings dropped together: the server is asked once.
#[test]
fn two_lists_dropped_together_ask_the_server_once() {
    let rig = Rig::new(&["alder"], &["birch"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["birch"]);
    let pings = rig.asked("/rest/ping");
    rig.hold("/rest/ping", usize::MAX);
    rig.hold("/rest/getPlaylist", 1);
    rig.hold("/rest/getStarred2", 1);
    rig.later(31_000);
    ctl.own_list_tick();
    assert!(ctl.like_hint_read_list(), "Liked songs read beside it");
    let (playlist, liked) = (rig.held("/rest/getPlaylist"), rig.held("/rest/getStarred2"));
    rig.release(playlist, Release::Close);
    rig.release(liked, Release::Close);
    let look = look_after_a_drop(&rig);
    rig.until("both readings failed", |ctl| {
        let (now, lists) = (ctl.list_now_ms(), ctl.own_lists.lists.borrow());
        !lists.reading(PLAYLIST, now) && !lists.reading(LIKED, now)
    });
    rig.settle();
    assert_eq!(rig.asked("/rest/ping"), pings + 1);
    rig.release(look, Release::Answer);
    rig.settle();
    assert_eq!(rig.asked("/rest/ping"), pings + 1);
    assert!(!ctl.is_offline());
}

/// The account changes while the server is being asked: the last one's answer is not this one's.
#[test]
fn a_look_after_a_dropped_list_says_nothing_of_the_next_accounts_server() {
    let rig = Rig::new(&["alder"], &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &["alder"]);
    rig.hold("/rest/ping", 1);
    drop_the_next_reading(&rig, "/rest/getStarred2");
    let look = look_after_a_drop(&rig);
    ctl.leave("");
    ctl.set_test_client(Client::new(&rig.address, "other", "other"));
    rig.open(Route::Settings);
    rig.release(look, Release::Close);
    rig.settle();
    assert!(!ctl.is_offline() && !ctl.reconnect_timer.running());
}

/// Opens a page whose reading of `path` has no answer. The look at the server that follows
/// (held): its number.
fn drop_a_page(rig: &Rig, route: Route, path: &str) -> usize {
    rig.hold("/rest/ping", 1);
    rig.hold(path, 1);
    rig.open(route);
    let reading = rig.held(path);
    rig.release(reading, Release::Close);
    look_after_a_drop(rig)
}

/// What a page says of itself: its title, whether it is still coming, and its error.
fn page_says(rig: &Rig) -> (String, bool, String) {
    let view = rig.ctl.ui.global::<ui::View>();
    (view.get_title().to_string(), view.get_loading(), view.get_error().to_string())
}

/// WIN-PAGE-ONE-DROP: the one reading of an album's or an artist's page gets no answer, and the
/// server answers when it is asked. Nothing is said or dimmed, and the page comes by itself.
#[test]
fn a_dropped_page_reading_with_the_server_there_is_read_again_by_itself() {
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    rig.lib().album = ids(&["alder"]);
    rig.lib().top_songs = ids(&["birch"]);
    for (route, path, title, song) in [
        (Route::Album("a".into()), "/rest/getAlbum", "Field", "alder"),
        (Route::Artist("art-1".into()), "/rest/getArtist", "Slow Signal", "birch"),
    ] {
        let look = drop_a_page(&rig, route, path);
        rig.settle();
        let (_, coming, error) = page_says(&rig);
        assert_eq!((coming, error.as_str()), (true, ""), "{path}: still coming while the server is asked");
        rig.release(look, Release::Answer);
        rig.until("the page by itself", |_| rig.shown() == ids(&[song]));
        rig.settle();
        assert_eq!(page_says(&rig), (title.to_owned(), false, String::new()), "{path}");
        assert!(!ctl.page.borrow().local, "{path}");
        assert!(!ctl.is_offline() && !ctl.reconnect_timer.running(), "{path}");
        assert_eq!((rig.toast().as_str(), rig.asked(path)), ("", 2), "{path}");
    }
    assert_eq!(ctl.page.borrow().tracks_title, "Popular");
}

/// The server doesn't answer when it is asked either: it is away, which the page says, and the
/// page comes with "Back online".
#[test]
fn a_dropped_page_reading_with_the_server_gone_says_so_and_comes_back_with_it() {
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    rig.lib().album = ids(&["alder"]);
    let look = drop_a_page(&rig, Route::Album("a".into()), "/rest/getAlbum");
    rig.release(look, Release::Close);
    rig.until("the server away", |ctl| ctl.unreachable.get());
    let (_, coming, error) = page_says(&rig);
    assert!(!coming && error.starts_with("Can't reach the server."), "{error}");
    assert!(ctl.reconnect_timer.running());
    assert_eq!(ctl.ui.global::<ui::App>().get_offline_label(), "Can't reach server");
    rig.settle();
    assert_eq!(rig.asked("/rest/getAlbum"), 1, "not read again while the server is away");
    ctl.check_connection();
    rig.until("the page with the server back", |_| rig.shown() == ids(&["alder"]));
    assert_eq!((rig.toast().as_str(), page_says(&rig).2.as_str()), ("Back online", ""));
}

/// Read again by itself once for each opening: a page that is lost again says so, with the server
/// there, and is asked for no more until the person does.
#[test]
fn a_page_dropped_twice_is_not_read_a_third_time_by_itself() {
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    rig.lib().album = ids(&["alder"]);
    let first = drop_a_page(&rig, Route::Album("a".into()), "/rest/getAlbum");
    rig.hold("/rest/getAlbum", 1);
    rig.hold("/rest/ping", 1);
    rig.release(first, Release::Answer);
    let again = rig.held("/rest/getAlbum");
    rig.release(again, Release::Close);
    let second = look_after_a_drop(&rig);
    rig.release(second, Release::Answer);
    rig.until("the page's error", |_| !page_says(&rig).2.is_empty());
    rig.settle();
    let (_, coming, error) = page_says(&rig);
    assert!(!coming && error.starts_with("Can't reach the server."), "{error}");
    assert!(!ctl.is_offline() && !ctl.reconnect_timer.running());
    assert_eq!((rig.asked("/rest/getAlbum"), rig.asked("/rest/ping")), (2, 2));
    ctl.refresh_page();
    rig.until("the page, asked for by the person", |_| rig.shown() == ids(&["alder"]));
    assert_eq!(page_says(&rig).2, "");
}

/// A kept copy of the page is on screen: it stays through a lost check, which is made again once,
/// and through a second one that is lost too.
#[test]
fn a_kept_page_stays_through_a_dropped_check_that_is_made_again() {
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    rig.lib().album = ids(&["alder"]);
    rig.open_read(Route::Album("a".into()), &["alder"]);
    let kept = ("Field".to_owned(), false, String::new());

    rig.open(Route::Settings);
    rig.later(31_000);
    rig.lib().album.push("cedar".into());
    let look = drop_a_page(&rig, Route::Album("a".into()), "/rest/getAlbum");
    assert_eq!((rig.shown(), page_says(&rig)), (ids(&["alder"]), kept.clone()));
    rig.release(look, Release::Answer);
    rig.until("the page as it is now", |_| rig.shown() == ids(&["alder", "cedar"]));
    assert_eq!(page_says(&rig), kept);

    rig.open(Route::Settings);
    rig.later(31_000);
    let look = drop_a_page(&rig, Route::Album("a".into()), "/rest/getAlbum");
    rig.hold("/rest/getAlbum", 1);
    rig.release(look, Release::Answer);
    let again = rig.held("/rest/getAlbum");
    rig.release(again, Release::Close);
    rig.settle();
    assert_eq!((rig.shown(), page_says(&rig)), (ids(&["alder", "cedar"]), kept));
    assert!(!ctl.is_offline());
}

/// Another page was opened before the server answered: the answer reads neither again.
#[test]
fn a_dropped_page_that_was_left_is_not_read_again() {
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    rig.lib().album = ids(&["alder"]);
    let look = drop_a_page(&rig, Route::Album("a".into()), "/rest/getAlbum");
    rig.open(Route::Artist("art-1".into()));
    rig.until("the artist's page", |_| page_says(&rig) == ("Slow Signal".into(), false, String::new()));
    rig.settle();
    rig.release(look, Release::Answer);
    rig.settle();
    assert_eq!((rig.asked("/rest/getAlbum"), rig.asked("/rest/getArtist")), (1, 1));
    assert_eq!(page_says(&rig), ("Slow Signal".into(), false, String::new()));
    assert!(!ctl.is_offline());
}

/// The server gives neither a yes nor a no for 3 s: the page says what it said until now, without
/// the server being taken to be away. The answer, when it comes, still brings the page.
#[test]
fn a_dropped_page_waits_three_seconds_at_most_for_a_slow_server() {
    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    rig.lib().album = ids(&["alder"]);
    rig.event_loop.hold_clock();
    let look = drop_a_page(&rig, Route::Album("a".into()), "/rest/getAlbum");
    rig.event_loop.pass(2_900);
    slint::platform::update_timers_and_animations();
    assert_eq!(page_says(&rig).2, "");
    rig.event_loop.pass(200);
    slint::platform::update_timers_and_animations();
    let (_, coming, error) = page_says(&rig);
    assert!(!coming && error.starts_with("Can't reach the server."), "{error}");
    assert!(!ctl.is_offline());
    rig.release(look, Release::Answer);
    rig.until("the page after all", |_| rig.shown() == ids(&["alder"]));
    assert_eq!((page_says(&rig).2.as_str(), rig.toast().as_str(), rig.asked("/rest/getAlbum")), ("", "", 2));
}

/// Opens Home, with a song downloaded and nothing kept of Home, whose lists have no answer: the
/// look at the server that follows (held).
fn drop_home(rig: &Rig) -> usize {
    rig.ctl.downloads.borrow_mut().add(crate::downloads::Entry { song: song("alder"), file: "alder.mp3".into(), bytes: 10, at: 1 });
    rig.hold("/rest/ping", 1);
    rig.hold("/rest/getAlbumList2", usize::MAX);
    rig.open(Route::Home);
    // (Four lists, not all asked at once.)
    rig.until("the server asked, or taken to be away", |ctl| {
        rig.release_all("/rest/getAlbumList2", Release::Close);
        ctl.unreachable.get() || rig.waiting("/rest/ping") > 0
    });
    look_after_a_drop(rig)
}

/// At a start without a server, Home still ends on the downloads.
#[test]
fn home_with_the_server_gone_ends_on_downloads() {
    let rig = Rig::new(&[], &[]);
    let look = drop_home(&rig);
    assert_eq!(rig.ctl.current_route(), Some(Route::Home), "the server is asked first");
    rig.release(look, Release::Close);
    rig.until("Downloads", |ctl| ctl.current_route() == Some(Route::Downloads));
    assert!(rig.ctl.is_offline());
    assert_eq!(rig.toast(), "Can't reach your server. Here are your downloads.");
}

/// With the server there, one lost reading of Home doesn't take the person to the downloads.
#[test]
fn home_dropped_once_with_the_server_there_stays_home_and_is_read_again() {
    let rig = Rig::new(&[], &[]);
    let look = drop_home(&rig);
    rig.stop("/rest/getAlbumList2");
    let asked = rig.asked("/rest/getAlbumList2");
    rig.release(look, Release::Answer);
    rig.until("Home read again", |_| rig.asked("/rest/getAlbumList2") >= asked + 4);
    rig.settle();
    assert_eq!((rig.ctl.current_route(), rig.toast().as_str()), (Some(Route::Home), ""));
    assert!(!rig.ctl.is_offline());
}

/// C102 item 3: songs taken off the playlist the queue plays from, then put back by Undo.
/// What is to come follows the playlist back, and the song that plays is never listed twice.
/// On 1e4c3e53 the playing song came back as a second copy among those to come, and after
/// every song was taken off (Ctrl+A, Delete) the queue did not follow the put-back at all.
#[test]
fn c102_undo_on_the_playing_playlist_brings_back_what_was_to_come_and_the_playing_song_once() {
    const ALL: [&str; 4] = ["alder", "birch", "cedar", "dogwood"];
    let rig = Rig::new(&[], &ALL);
    let ctl = &rig.ctl;
    let key = "playlist:p";
    rig.open_read(Route::Playlist("p".into()), &ALL);
    // Played from the page as it shows the playlist (newest first), "birch" playing.
    let playing = |id: &str| {
        let view = ctl.order_for(key, &ctl.page.borrow().songs);
        let mut playback = ctl.playback.borrow_mut();
        playback.queue = view.iter().map(|&at| song(ALL[at])).collect();
        playback.origins = view.iter().map(|&at| Some(at)).collect();
        playback.order = (0..ALL.len()).collect();
        playback.cursor = playback.queue.iter().position(|song| song.id == id).unwrap();
        playback.source = key.into();
        playback.source_list = ids(&ALL);
    };
    // The queue in playing order, the song that plays in brackets.
    let queue = || {
        let playback = ctl.playback.borrow();
        let names: Vec<String> = playback.order.iter().enumerate().map(|(at, &entry)| {
            let id = &playback.queue[entry].id;
            if at == playback.cursor { format!("[{id}]") } else { id.clone() }
        }).collect();
        names.join(" ")
    };
    let put_back = |what: &str| {
        ctl.undo_last();
        rig.until(what, |_| rig.lib().playlist == ids(&ALL));
        rig.until("shown again", |_| rig.shown() == ids(&ALL));
        rig.settle();
    };
    // The song that plays, taken off and put back.
    playing("birch");
    let before = queue();
    assert_eq!(before, "dogwood cedar [birch] alder");
    ctl.clear_selection();
    ctl.track_clicked(rig.row_of("birch"), false, false);
    ctl.remove_selection();
    rig.until("birch taken off", |_| rig.lib().playlist == ids(&["alder", "cedar", "dogwood"]));
    rig.settle();
    assert_eq!(queue(), before, "taken off: it still plays, the rest as they were");
    put_back("birch put back");
    assert_eq!(queue(), before, "put back: birch once, and what was to come");
    // Every song taken off (Ctrl+A, Delete) and put back.
    ctl.set_selection((0..ALL.len()).collect());
    ctl.remove_selection();
    rig.until("all taken off", |_| rig.lib().playlist.is_empty());
    rig.settle();
    assert_eq!(queue(), "[birch]", "all taken off: only the one that plays");
    put_back("all put back");
    assert_eq!(queue(), before, "all put back: what was to come is to come again");
}

/// C102 fix round 2, must-fix 1: Repeat one on, the song that plays taken off the playlist, and
/// it starts again (the same entry, a new play); then Undo: it is listed once, what was to come
/// is to come. On 35f67522 the restart dropped where it stood, and the put-back copy joined the
/// queue as a second "birch".
#[test]
fn c102_repeat_one_keeps_where_the_playing_song_stood_through_its_restart() {
    const ALL: [&str; 3] = ["alder", "birch", "cedar"];
    let rig = Rig::new(&[], &ALL);
    let ctl = &rig.ctl;
    let key = "playlist:p";
    rig.open_read(Route::Playlist("p".into()), &ALL);
    {
        let view = ctl.order_for(key, &ctl.page.borrow().songs);
        let mut playback = ctl.playback.borrow_mut();
        playback.queue = view.iter().map(|&at| song(ALL[at])).collect();
        playback.origins = view.iter().map(|&at| Some(at)).collect();
        playback.order = (0..ALL.len()).collect();
        playback.cursor = playback.queue.iter().position(|song| song.id == "birch").unwrap();
        playback.source = key.into();
        playback.source_list = ids(&ALL);
        playback.repeat = 2;
        playback.current_token = 7;
    }
    let queue = || {
        let playback = ctl.playback.borrow();
        let names: Vec<String> = playback.order.iter().enumerate().map(|(at, &entry)| {
            let id = &playback.queue[entry].id;
            if at == playback.cursor { format!("[{id}]") } else { id.clone() }
        }).collect();
        names.join(" ")
    };
    let before = queue();
    assert_eq!(before, "cedar [birch] alder");
    ctl.clear_selection();
    ctl.track_clicked(rig.row_of("birch"), false, false);
    ctl.remove_selection();
    rig.until("birch taken off", |_| rig.lib().playlist == ids(&["alder", "cedar"]));
    rig.settle();
    assert_eq!(queue(), before, "taken off: it still plays");
    // The song ends; Repeat one starts the same entry again.
    let turn = ctl.playback.borrow().turn;
    ctl.on_engine_event(crate::audio::engine::Event::Finished);
    assert_eq!((queue(), ctl.playback.borrow().turn), (before.clone(), turn + 1), "started again: a new play of the same entry");
    ctl.undo_last();
    rig.until("birch put back", |_| rig.lib().playlist == ids(&ALL));
    rig.until("shown again", |_| rig.shown() == ids(&ALL));
    rig.settle();
    assert_eq!(queue(), before, "put back after the restart: birch once");
}

/// Aurral counts a playlist's songs that never came in its list of playlists, and leaves them out of
/// the playlist itself. Once it was read, the side bar goes on saying what the playlist has. It is
/// still read again while it is open: one that arrives changes nothing in the list of playlists.
#[test]
fn a_playlist_with_songs_that_never_came_keeps_its_count_in_the_side_bar() {
    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    let row = || ctl.ui.global::<ui::App>().get_playlists().iter().find(|row| row.id == "p").map(|row| row.subtitle.to_string());
    rig.lib().missing = 2;
    ctl.reload_playlists();
    rig.until("the side bar read", |_| row().as_deref() == Some("4 songs"));
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch"]);
    rig.until("the side bar follows", |_| row().as_deref() == Some("2 songs"));

    {
        let mut library = rig.lib();
        (library.playlist, library.missing) = (ids(&["alder", "birch", "cedar"]), 1);
    }
    rig.hold("/rest/getPlaylist", 1);
    rig.later(31_000);
    ctl.reload_playlists();
    let read = rig.held("/rest/getPlaylist");
    assert_eq!(row().as_deref(), Some("2 songs"), "the same playlist as was read");
    rig.release(read, Release::Answer);
    rig.until("the one that arrived", |_| rig.shown() == ids(&["alder", "birch", "cedar"]));
    rig.until("the side bar follows", |_| row().as_deref() == Some("3 songs"));

    // Two more were put in elsewhere, while the playlist is neither open nor playing.
    rig.open(Route::Settings);
    rig.settle();
    rig.later(31_000);
    ctl.reload_playlists();
    rig.settle();
    assert_eq!(row().as_deref(), Some("3 songs"));
    rig.lib().missing = 3;
    rig.later(31_000);
    ctl.reload_playlists();
    rig.until("another playlist than was read", |_| row().as_deref() == Some("6 songs"));
}

/// A playlist (or flow) kept downloaded opens with its older copy: what only that has is not fetched.
/// The songs of the server's answer are, also where that says the same as the copy.
#[test]
fn a_kept_playlist_fetches_what_the_server_says_it_has_not_its_older_copy() {
    let rig = Rig::new(&["dogwood"], &["alder", "birch"]);
    let ctl = &rig.ctl;
    let to_come = || ["alder", "birch", "cedar"].map(|id| ctl.downloads.borrow().to_come(id));
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch"]);
    // (Another list between: a page with the same songs as the one before isn't drawn anew.)
    rig.open_read(Route::Liked, &["dogwood"]);
    rig.later(6_000);
    ctl.keep_downloaded("p", true);
    rig.hold("/rest/stream", usize::MAX);
    rig.hold("/rest/getPlaylist", 1);
    rig.lib().playlist = ids(&["birch", "cedar"]);
    rig.open(Route::Playlist("p".into()));
    assert_eq!(rig.shown(), ids(&["alder", "birch"]), "the kept copy at once");
    let read = rig.held("/rest/getPlaylist");
    assert_eq!(to_come(), [false; 3], "nothing for an older copy");
    rig.release(read, Release::Answer);
    rig.until("the server's answer", |_| rig.shown() == ids(&["birch", "cedar"]));
    rig.settle();
    assert_eq!(to_come(), [false, true, true]);
}

#[test]
fn a_kept_playlist_that_is_as_its_copy_said_is_fetched_once_that_is_known() {
    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder"]);
    rig.open(Route::Settings);
    rig.later(6_000);
    ctl.keep_downloaded("p", true);
    rig.hold("/rest/stream", usize::MAX);
    rig.open(Route::Playlist("p".into()));
    rig.until("its song is on its way", |ctl| ctl.downloads.borrow().to_come("alder"));
}

/// BA14 (OFFLINE-PLAYLISTS): starting in Offline mode fills the side bar (and search) from kept
/// playlist pages on disk without asking the server, without counting the side bar as read or
/// writing/deleting anything, and clicking the playlist opens its kept songs with no `getPlaylist`.
#[test]
fn ba14_offline_start_fills_sidebar_from_kept_pages_without_asking_server() {
    use std::sync::atomic::Ordering;

    let mut rig = Rig::new(&[], &["alder", "birch"]);
    let route = Route::Playlist("p".into());
    rig.open_read(route.clone(), &["alder", "birch"]);
    rig.until("kept playlist on disk", |_| rig.on_disk("playlist:p").is_some());
    rig.ctl.set_offline_mode(true);
    let get_playlists_before = rig.asked("/rest/getPlaylists");
    let get_playlist_before = rig.asked("/rest/getPlaylist");

    rig.restart();
    assert!(rig.ctl.settings.borrow().offline);
    rig.ctl.client().unwrap().set_offline(true);
    rig.ctl.sync_offline();
    rig.ctl.reload_playlists();

    rig.until("kept playlist fills side bar offline", |ctl| {
        ctl.playlists.borrow().iter().any(|p| p.id == "p" && p.name == "Porch" && p.song_count == 2)
    });
    rig.settle();

    let app = rig.ctl.ui.global::<ui::App>();
    assert_eq!(app.get_playlists().row_count(), 1);
    let row = app.get_playlists().row_data(0).unwrap();
    assert_eq!((row.id.as_str(), row.name.as_str(), row.subtitle.as_str()), ("p", "Porch", "2 songs"));
    assert_eq!(app.get_playlists_note().as_str(), "Offline mode is on", "side bar still says why");
    assert!(!rig.ctl.own_lists.lists.borrow().sidebar_read(), "kept pages never count as read from the server");
    assert_eq!(rig.ctl.own_lists.disk_writes.load(Ordering::Relaxed), 0, "nothing written on kept pages' word");
    assert_eq!(rig.asked("/rest/getPlaylists"), get_playlists_before, "no getPlaylists asked while offline");
    assert!(crate::search::playlists_matching("Porch").iter().any(|card| card.id == "p"), "search finds kept playlists offline");

    // Opening the playlist from the side bar draws from the kept copy with no getPlaylist asked.
    let view = rig.ctl.ui.global::<ui::View>();
    rig.open(route);
    assert!(!view.get_loading(), "opens drawn at once");
    assert_eq!(rig.shown(), ids(&["alder", "birch"]));
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), get_playlist_before, "no getPlaylist asked offline");
}

/// BA14 (OFFLINE-PLAYLISTS, Condition 2 & c89): when the server cannot be reached at start, kept
/// playlists fill the side bar without being counted as read, the side bar still says why, nothing
/// is written or deleted, and the automatic retry still runs and replaces the list once online.
#[test]
fn ba14_unreachable_start_keeps_note_and_retries_without_counting_kept_as_read() {
    use std::sync::atomic::Ordering;

    let mut rig = Rig::new(&[], &["alder", "birch"]);
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch"]);
    rig.until("kept playlist on disk", |_| rig.on_disk("playlist:p").is_some());

    rig.hold("/rest/getPlaylists", 1);
    rig.restart();
    rig.ctl.reload_playlists();
    let first = rig.held("/rest/getPlaylists");
    rig.release(first, Release::Garbage);

    let says = || rig.ctl.ui.global::<ui::App>().get_playlists_note().to_string();
    rig.until("kept playlist shown and failure noted", |ctl| {
        ctl.playlists.borrow().iter().any(|p| p.id == "p" && p.name == "Porch")
            && says() == "Your playlists could not be read. Trying again."
    });
    assert!(!rig.ctl.own_lists.lists.borrow().sidebar_read(), "kept pages never count as read");
    assert_eq!(rig.ctl.own_lists.disk_writes.load(Ordering::Relaxed), 0, "nothing written on kept pages' word");
    assert!(rig.on_disk("playlist:p").is_some(), "kept copy not deleted");

    // While server is unreachable, the side bar note reflects the chip (c89).
    rig.ctl.set_unreachable(true);
    assert_eq!(says(), "Can't reach your server");
    rig.ctl.set_unreachable(false);
    assert_eq!(says(), "Your playlists could not be read. Trying again.");

    // Automatic first-tries retry still fires (to_show was not set for SIDEBAR) and replaces the list.
    // (`test_loop` runs no Slint timers, so fire `own_lists.timer` via `own_list_tick()` after the backoff.)
    assert!(rig.ctl.own_lists.timer.running(), "list check timer is armed for first-tries retry");
    rig.lib().name = "Back Online".into();
    rig.later(2_500);
    rig.ctl.own_list_tick();
    rig.until("server retry replaces kept list", |ctl| {
        ctl.playlists.borrow().iter().any(|p| p.id == "p" && p.name == "Back Online")
    });
    assert!(rig.ctl.own_lists.lists.borrow().sidebar_read());
    assert_eq!(says(), "Playlists you create show up here.");
}

/// BA14 (OFFLINE-PLAYLISTS, Condition 3): when Offline mode is switched off after an offline start
/// with kept playlists, the server's first answer replaces the side bar whole.
#[test]
fn ba14_server_first_answer_replaces_kept_playlists_whole() {
    let mut rig = Rig::new(&[], &["alder", "birch"]);
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch"]);
    rig.until("kept playlist on disk", |_| rig.on_disk("playlist:p").is_some());
    rig.ctl.set_offline_mode(true);

    rig.restart();
    rig.ctl.client().unwrap().set_offline(true);
    rig.ctl.sync_offline();
    rig.ctl.reload_playlists();
    rig.until("kept playlist in side bar offline", |ctl| {
        ctl.playlists.borrow().iter().any(|p| p.id == "p" && p.name == "Porch")
    });

    // Server changed while offline: renamed "p" with a new song and added "q".
    {
        let mut lib = rig.lib();
        lib.name = "After Trip".into();
        lib.playlist = ids(&["alder", "birch", "cedar"]);
        lib.second_playlist = Some(("Harbour".into(), ids(&["dogwood"])));
    }
    rig.ctl.set_offline_mode(false);
    // `lists_offline(false)` arms `own_lists.timer` (250 ms in the real app); `test_loop` runs no Slint timers.
    assert!(rig.ctl.own_lists.timer.running(), "list check timer is armed after Offline mode goes off");
    rig.ctl.own_list_tick();
    rig.until("server list replaces kept list whole", |ctl| {
        let playlists = ctl.playlists.borrow();
        playlists.len() == 2
            && playlists.iter().any(|p| p.id == "p" && p.name == "After Trip" && p.song_count == 3)
            && playlists.iter().any(|p| p.id == "q" && p.name == "Harbour" && p.song_count == 1)
    });
    assert!(rig.ctl.own_lists.lists.borrow().sidebar_read());
    assert_eq!(rig.ctl.ui.global::<ui::App>().get_playlists_note().as_str(), "Playlists you create show up here.");
}

/// BA14 (OFFLINE-PLAYLISTS, Conditions 1 & 3): reading kept playlist pages runs off the window's
/// thread (`own_lists.disk`), and if the server's list arrives first, a slower disk scan never
/// overwrites it.
#[test]
fn ba14_off_thread_disk_scan_never_overwrites_earlier_server_list() {
    let mut rig = Rig::new(&[], &["alder", "birch"]);
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch"]);
    rig.until("kept playlist on disk", |_| rig.on_disk("playlist:p").is_some());
    rig.restart();
    rig.settle();

    // Condition 1: holding the disk thread holds kept-playlist loading until released (off UI thread).
    rig.ctl.playlists.borrow_mut().clear();
    rig.ctl.cache.borrow_mut().clear();
    rig.ctl.turn.set(rig.ctl.turn.get().wrapping_add(1));
    rig.ctl.new_list_turn();
    rig.ctl.settings.borrow_mut().offline = true;
    rig.ctl.client().unwrap().set_offline(true);
    rig.ctl.sync_offline();
    let gate = rig.hold_disk();
    rig.ctl.preload_lists();
    rig.settle();
    assert!(rig.ctl.playlists.borrow().is_empty(), "kept playlist scan must run off the window's thread");
    drop(gate);
    rig.until("kept playlist arrives once disk thread runs", |ctl| {
        ctl.playlists.borrow().iter().any(|p| p.id == "p" && p.name == "Porch")
    });

    // Condition 3: server answers while disk scan is held; releasing disk never overwrites server list.
    rig.ctl.playlists.borrow_mut().clear();
    rig.ctl.cache.borrow_mut().clear();
    rig.ctl.turn.set(rig.ctl.turn.get().wrapping_add(1));
    rig.ctl.new_list_turn();
    rig.ctl.settings.borrow_mut().offline = false;
    rig.ctl.client().unwrap().set_offline(false);
    rig.ctl.sync_offline();
    rig.lib().name = "From Server".into();
    let gate = rig.hold_disk();
    rig.ctl.preload_lists();
    rig.ctl.reload_playlists();
    rig.until("server list arrives while disk is held", |ctl| {
        ctl.playlists.borrow().iter().any(|p| p.id == "p" && p.name == "From Server")
    });
    drop(gate);
    rig.settle();
    let playlists = rig.ctl.playlists.borrow();
    assert_eq!(playlists.len(), 1);
    assert_eq!((playlists[0].id.as_str(), playlists[0].name.as_str()), ("p", "From Server"), "late disk scan must not overwrite server list");
}

/// BA14 (O10 SHOULD 1): kept playlists loaded into the side bar at an offline start are listed
/// with `covers` so their picture is drawn from cached song covers on disk instead of showing the
/// plain list icon for the whole session.
#[test]
fn ba14_offline_start_draws_kept_playlist_picture_from_cached_song_covers() {
    let mut rig = Rig::new(&[], &["alder"]);
    let kept = PageData {
        label: "Playlist".into(),
        title: "Porch".into(),
        songs: vec![Song {
            id: "alder".into(),
            title: "Alder".into(),
            artist: "Wren".into(),
            cover_art: "art-alder".into(),
            ..Default::default()
        }],
        playlist: Some(Playlist {
            id: "p".into(),
            name: "Porch".into(),
            cover_art: "pl-p".into(),
            song_count: 1,
            ..Default::default()
        }),
        ..Default::default()
    };
    let pages = rig.ctl.pages_dir().unwrap();
    crate::controller::store_page(&pages.join(file_name("playlist:p")), &kept);
    let covers_dir = rig.ctl.covers.dir().to_path_buf();
    std::fs::create_dir_all(&covers_dir).unwrap();
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(64, 64, image::Rgb([200, 40, 40])).write_to(&mut png, image::ImageFormat::Png).unwrap();
    std::fs::write(covers_dir.join(format!("{}.{}", crate::ids::file_key("art-alder"), nexus_core::cover::MEDIUM)), png.into_inner()).unwrap();

    rig.ctl.set_offline_mode(true);
    rig.restart();
    rig.ctl.client().unwrap().set_offline(true);
    rig.ctl.sync_offline();
    rig.ctl.reload_playlists();
    rig.until("kept playlist in side bar offline", |ctl| {
        ctl.playlists.borrow().iter().any(|p| p.id == "p" && p.cover_art == "pl-p")
    });

    // Request the playlist's cover offline: must be drawn from the cached song cover on disk.
    let _ = rig.ctl.covers.get(&rig.ctl, "pl-p", 64, 48);
    rig.until("cover load finished", |ctl| ctl.art_pool.idle());
    rig.settle();
    let drawn = rig.ctl.covers.get(&rig.ctl, "pl-p", 64, 48).to_rgba8();
    assert!(drawn.is_some(), "kept playlist picture must be drawn from cached song covers offline");
    let pixel = drawn.unwrap().as_slice()[0];
    assert_eq!([pixel.r, pixel.g, pixel.b], [200, 40, 40]);
}

/// OFFLINE-PLAYLISTS-DL: a playlist downloaded from its right-click menu without ever opening it
/// keeps its page on disk (even while songs are still queued/downloading), so an offline start
/// lists it in the side bar and opens it from disk with no server calls.
#[test]
fn offline_playlists_dl_right_click_download_without_opening_lists_and_opens_offline() {
    use std::sync::atomic::Ordering;

    let mut rig = Rig::new(&[], &["alder", "birch"]);
    rig.hold("/rest/stream", usize::MAX);
    rig.ctl.open_card_menu(
        &ui::Card { kind: ui::CardKind::Playlist, id: "p".into(), title: "Porch".into(), ..Default::default() },
        0.0,
        0.0,
    );
    rig.ctl.menu_activated("download");
    rig.until("download queued", |ctl| ctl.downloads.borrow().to_come("alder"));
    rig.ctl.write_lists_now();
    assert_eq!(
        rig.on_disk("playlist:p"),
        Some(ids(&["alder", "birch"])),
        "right-click download of a never-opened playlist must keep its page on disk"
    );

    rig.release_all("/rest/stream", Release::Close);
    rig.stop("/rest/stream");
    rig.ctl.set_offline_mode(true);
    let get_playlists_before = rig.asked("/rest/getPlaylists");
    let get_playlist_before = rig.asked("/rest/getPlaylist");

    rig.restart();
    assert!(rig.ctl.settings.borrow().offline);
    rig.ctl.client().unwrap().set_offline(true);
    rig.ctl.sync_offline();
    rig.ctl.reload_playlists();

    rig.until("downloaded playlist fills side bar offline", |ctl| {
        ctl.playlists.borrow().iter().any(|p| p.id == "p" && p.name == "Porch" && p.song_count == 2)
    });
    rig.settle();

    let app = rig.ctl.ui.global::<ui::App>();
    assert_eq!(app.get_playlists().row_count(), 1);
    let row = app.get_playlists().row_data(0).unwrap();
    assert_eq!((row.id.as_str(), row.name.as_str(), row.subtitle.as_str()), ("p", "Porch", "2 songs"));
    assert_eq!(app.get_playlists_note().as_str(), "Offline mode is on");
    assert!(!rig.ctl.own_lists.lists.borrow().sidebar_read(), "kept page never counts as read");
    assert_eq!(rig.ctl.own_lists.disk_writes.load(Ordering::Relaxed), 0, "nothing written on kept pages' word");
    assert_eq!(rig.asked("/rest/getPlaylists"), get_playlists_before, "no getPlaylists asked offline");

    let view = rig.ctl.ui.global::<ui::View>();
    rig.open(Route::Playlist("p".into()));
    assert!(!view.get_loading(), "opens from kept copy at once");
    assert_eq!(rig.shown(), ids(&["alder", "birch"]));
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), get_playlist_before, "no getPlaylist asked offline");
}

/// OFFLINE-PLAYLISTS-DL: `sync_collections` keeps and refreshes the page of a downloaded playlist
/// that was never opened, so an unreachable start lists its latest songs, and the server's first
/// answer replaces the kept list whole (retiring a deleted playlist).
#[test]
fn offline_playlists_dl_sync_collections_keeps_and_updates_page_for_unreachable_start() {
    let mut rig = Rig::new(&[], &["alder", "birch"]);
    rig.hold("/rest/stream", usize::MAX);
    rig.ctl.keep_downloaded("p", true);
    rig.ctl.sync_collections();
    rig.until("sync_collections queued songs", |ctl| ctl.downloads.borrow().to_come("alder"));
    rig.ctl.write_lists_now();
    assert_eq!(
        rig.on_disk("playlist:p"),
        Some(ids(&["alder", "birch"])),
        "sync_collections must keep a downloaded playlist's page"
    );

    {
        let mut lib = rig.lib();
        lib.name = "Road Trip".into();
        lib.playlist = ids(&["alder", "birch", "cedar"]);
    }
    rig.ctl.sync_collections();
    rig.until("sync_collections queued added song", |ctl| ctl.downloads.borrow().to_come("cedar"));
    rig.ctl.write_lists_now();
    assert_eq!(
        rig.on_disk("playlist:p"),
        Some(ids(&["alder", "birch", "cedar"])),
        "sync_collections must refresh the kept page when songs are added on the server"
    );

    rig.release_all("/rest/stream", Release::Close);
    rig.stop("/rest/stream");
    rig.hold("/rest/getPlaylists", 1);
    rig.restart();
    rig.ctl.reload_playlists();
    let first = rig.held("/rest/getPlaylists");
    rig.release(first, Release::Garbage);

    let says = || rig.ctl.ui.global::<ui::App>().get_playlists_note().to_string();
    rig.until("downloaded playlist shown when server unreachable", |ctl| {
        ctl.playlists.borrow().iter().any(|p| p.id == "p" && p.name == "Road Trip" && p.song_count == 3)
            && says() == "Your playlists could not be read. Trying again."
    });
    assert!(!rig.ctl.own_lists.lists.borrow().sidebar_read());
    rig.open(Route::Playlist("p".into()));
    assert_eq!(rig.shown(), ids(&["alder", "birch", "cedar"]));

    // Condition 3: once the server answers and the playlist was deleted, the server's list
    // replaces the kept row whole and retires its kept page.
    rig.lib().deleted = true;
    rig.later(2_500);
    rig.ctl.own_list_tick();
    rig.until("server list retires deleted playlist", |ctl| {
        ctl.own_lists.lists.borrow().sidebar_read() && ctl.playlists.borrow().is_empty()
    });
    rig.ctl.write_lists_now();
    assert!(rig.on_disk("playlist:p").is_none(), "deleted playlist's kept page is retired");
}

/// WIN-FIX-10 (W20): reading the side bar's playlist list quietly keeps pages for listed
/// playlists that were never opened or downloaded, so after Offline mode and a restart they stay
/// listed in the side bar with their name and count and open with their songs, asking no
/// `getPlaylist` offline.
#[test]
fn win_fix_10_listed_unopened_playlists_are_kept_and_open_offline() {
    let mut rig = Rig::new(&[], &["alder", "birch"]);
    rig.lib().second_playlist = Some(("Offline Test".into(), ids(&["cedar", "elm"])));

    rig.ctl.reload_playlists();
    rig.until("listed playlists p and q kept on disk", |_| {
        rig.on_disk("playlist:p") == Some(ids(&["alder", "birch"]))
            && rig.on_disk("playlist:q") == Some(ids(&["cedar", "elm"]))
    });

    rig.ctl.set_offline_mode(true);
    let get_playlists_before = rig.asked("/rest/getPlaylists");
    let get_playlist_before = rig.asked("/rest/getPlaylist");

    rig.restart();
    assert!(rig.ctl.settings.borrow().offline);
    rig.ctl.client().unwrap().set_offline(true);
    rig.ctl.sync_offline();
    rig.ctl.reload_playlists();

    rig.until("unopened playlist q listed in side bar offline", |ctl| {
        ctl.playlists
            .borrow()
            .iter()
            .any(|p| p.id == "q" && p.name == "Offline Test" && p.song_count == 2)
    });
    rig.settle();

    let app = rig.ctl.ui.global::<ui::App>();
    let row = app
        .get_playlists()
        .iter()
        .find(|row| row.id == "q")
        .expect("Offline Test row missing from side bar offline");
    assert_eq!((row.name.as_str(), row.subtitle.as_str()), ("Offline Test", "2 songs"));
    assert_eq!(rig.asked("/rest/getPlaylists"), get_playlists_before, "no getPlaylists asked offline");

    let view = rig.ctl.ui.global::<ui::View>();
    rig.open(Route::Playlist("q".into()));
    assert!(!view.get_loading(), "opens from kept copy at once");
    assert_eq!(rig.shown(), ids(&["cedar", "elm"]));
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), get_playlist_before, "no getPlaylist asked offline");
}

/// WIN-FIX-10: an unchanged list (even with a song-count mismatch or after a restart) asks no
/// further `getPlaylist`, while a new `changed` stamp or rename reads that playlist once.
#[test]
fn win_fix_10_unchanged_asks_nothing_more_and_changed_or_rename_reads_once() {
    let mut rig = Rig::new(&[], &["alder", "birch"]);
    {
        let mut lib = rig.lib();
        lib.changed = "t1".into();
        lib.missing = 3;
        lib.second_playlist = Some(("Harbour".into(), ids(&["cedar"])));
        lib.second_changed = "s1".into();
    }

    rig.ctl.reload_playlists();
    rig.until("both listed playlists kept on disk", |_| {
        rig.on_disk("playlist:p") == Some(ids(&["alder", "birch"]))
            && rig.on_disk("playlist:q") == Some(ids(&["cedar"]))
    });
    assert_eq!(rig.asked("/rest/getPlaylist"), 2);

    // Unchanged list (even though listed songCount=5 != kept 2): asks nothing more.
    rig.later(31_000);
    rig.ctl.reload_playlists();
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), 2, "unchanged list and count mismatch must not re-read");

    // Restart with unchanged pages on disk: disk preload populates cache, zero server getPlaylist.
    rig.restart();
    let before_restart = rig.asked("/rest/getPlaylist");
    rig.ctl.reload_playlists();
    rig.until("sidebar read and disk pages loaded after restart", |ctl| {
        ctl.own_lists.lists.borrow().sidebar_read()
            && rig.kept("playlist:p").is_some()
            && rig.kept("playlist:q").is_some()
    });
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), before_restart, "restart with unchanged kept pages asks no getPlaylist");

    // New `changed` stamp on "p": reads "p" once and not again on the next look.
    {
        let mut lib = rig.lib();
        lib.playlist = ids(&["alder", "birch", "dogwood"]);
        lib.changed = "t2".into();
    }
    rig.later(31_000);
    rig.ctl.reload_playlists();
    rig.until("p refreshed on disk after changed moved", |_| {
        rig.on_disk("playlist:p") == Some(ids(&["alder", "birch", "dogwood"]))
    });
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), before_restart + 1, "only changed playlist p read once");

    rig.later(31_000);
    rig.ctl.reload_playlists();
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), before_restart + 1, "no repeat read once p matches t2");

    // Rename on "q" (even with empty `changed`): reads "q" once and not again.
    {
        let mut lib = rig.lib();
        lib.second_playlist = Some(("Harbour Renamed".into(), ids(&["cedar", "elm"])));
        lib.second_changed.clear();
    }
    rig.later(31_000);
    rig.ctl.reload_playlists();
    rig.until("q refreshed on disk after rename", |_| {
        rig.on_disk("playlist:q") == Some(ids(&["cedar", "elm"]))
    });
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), before_restart + 2, "renamed playlist q read once");

    rig.later(31_000);
    rig.ctl.reload_playlists();
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), before_restart + 2, "no repeat read after rename settled");
}

/// WIN-FIX-10: a failing playlist is not asked again at every 30 s look while unchanged, until
/// Clear cache resets the per-run marks.
#[test]
fn win_fix_10_failing_playlist_not_retried_every_look_until_clear_cache() {
    let rig = Rig::new(&[], &["alder"]);
    rig.lib().refuse.insert("/rest/getPlaylist".into(), 50);
    rig.ctl.reload_playlists();
    rig.until("failing playlist tried once", |_| rig.asked("/rest/getPlaylist") == 1);
    rig.settle();

    rig.later(31_000);
    rig.ctl.reload_playlists();
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), 1, "failing playlist must not be asked at every sidebar look");

    rig.lib().refuse.remove("/rest/getPlaylist");
    rig.ctl.confirm_clear_cache();
    rig.ctl.prompt_confirmed("");
    rig.later(31_000);
    rig.ctl.reload_playlists();
    rig.until("playlist kept after clear_cache resets marks", |_| {
        rig.on_disk("playlist:p") == Some(ids(&["alder"]))
    });
    assert_eq!(rig.asked("/rest/getPlaylist"), 2);
}

/// WIN-FIX-10: the first network/gateway error stops the quiet keep round before asking the next
/// playlist, clears the failed playlist's tried mark, and the next online sidebar list resumes
/// and keeps both.
#[test]
fn win_fix_10_network_error_stops_quiet_keep_round_and_resumes_next_look() {
    let rig = Rig::new(&[], &["alder"]);
    rig.lib().second_playlist = Some(("Harbour".into(), ids(&["cedar"])));
    rig.hold("/rest/getPlaylist", 1);
    rig.ctl.reload_playlists();
    let first = rig.held("/rest/getPlaylist");
    rig.release(first, Release::Garbage);
    rig.until("the failed reading is in", |ctl| !ctl.own_lists.keep_busy.get());
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), 1, "network/gateway error must stop the round before asking q");

    rig.later(31_000);
    rig.ctl.reload_playlists();
    rig.until("both playlists kept on next online sidebar list", |_| {
        rig.on_disk("playlist:p") == Some(ids(&["alder"]))
            && rig.on_disk("playlist:q") == Some(ids(&["cedar"]))
    });
}

/// WIN-KEPT-LIST-TIMEOUT: the first playlist listed never answers in time. The one after it is
/// kept for Offline mode all the same, from the next look on; the first is still tried, once a look.
#[test]
fn a_playlist_that_never_answers_does_not_keep_those_after_it_from_being_kept() {
    let rig = Rig::new(&[], &["alder"]);
    // (After "Porch" by its name, as the side bar has them: they are read in that order.)
    rig.lib().second_playlist = Some(("Tide".into(), ids(&["cedar"])));
    rig.lib().lost = Some("p".into());
    let look = || {
        rig.later(31_000);
        rig.ctl.reload_playlists();
    };
    look();
    rig.until("the first look's reading is lost", |ctl| rig.asked("/rest/getPlaylist") == 1 && !ctl.own_lists.keep_busy.get());
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), 1, "a lost answer still ends the look's readings");

    look();
    rig.until("the playlist after it kept", |_| rig.on_disk("playlist:q") == Some(ids(&["cedar"])));
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), 3, "and the first tried once more, after it");
    look();
    rig.until("the first tried at the next look", |_| rig.asked("/rest/getPlaylist") >= 4);
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), 4, "once a look");

    rig.lib().lost = None;
    look();
    rig.until("the first kept once it answers", |_| rig.on_disk("playlist:p") == Some(ids(&["alder"])));
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), 5, "nothing kept is read again");
}

/// WIN-KEPT-LIST-GAP: two playlists never answer in time, "Porch" (never kept here) and "Harbour"
/// (kept here before it changed). "Tide" is kept all the same, whatever order the server has them
/// in: here Porch, Harbour, Tide, where the side bar has Harbour, Porch, Tide.
#[test]
fn two_playlists_that_never_answer_do_not_keep_a_third_from_being_kept() {
    let rig = Rig::new(&[], &["alder"]);
    {
        let mut lib = rig.lib();
        lib.second_playlist = Some(("Harbour".into(), ids(&["birch"])));
        lib.second_changed = "s1".into();
        lib.third_playlist = Some(("Tide".into(), ids(&["cedar"])));
    }
    rig.open_read(Route::Playlist("q".into()), &["birch"]);
    rig.open(Route::Settings);
    {
        let mut lib = rig.lib();
        lib.second_changed = "s2".into();
        lib.lost = Some("p,q".into());
    }
    // (Each look ends with a reading that is lost: there is always one of the two to try.)
    for _ in 0..4 {
        let asked = rig.asked("/rest/getPlaylist");
        rig.later(31_000);
        rig.ctl.reload_playlists();
        rig.until("the look's readings over", |ctl| rig.asked("/rest/getPlaylist") > asked && !ctl.own_lists.keep_busy.get());
        rig.settle();
    }
    rig.until("the one that answers kept", |_| rig.on_disk("playlist:r") == Some(ids(&["cedar"])));
    assert_eq!(rig.on_disk("playlist:p"), None);
    assert_eq!(rig.on_disk("playlist:q"), Some(ids(&["birch"])), "the older copy stays");
}

/// WIN-FIX-10: an in-flight quiet playlist answer that lands after a change of account is not
/// kept in memory or written to disk.
#[test]
fn win_fix_10_late_answer_after_account_switch_is_not_kept() {
    let rig = Rig::new(&[], &["alder"]);
    rig.hold("/rest/getPlaylist", 1);
    rig.ctl.reload_playlists();
    let req = rig.held("/rest/getPlaylist");

    rig.ctl.playlists.borrow_mut().clear();
    rig.ctl.turn.set(rig.ctl.turn.get().wrapping_add(1));
    rig.ctl.new_list_turn();

    rig.release(req, Release::Answer);
    rig.settle();
    rig.ctl.write_lists_now();
    assert!(rig.kept("playlist:p").is_none(), "late answer after account switch must not be kept in memory");
    assert!(rig.on_disk("playlist:p").is_none(), "late answer after account switch must not be kept on disk");
}

/// WIN-FIX-10 ("deleted elsewhere"): when the server's list arrives before the startup disk
/// scan finishes, kept pages absent from the server's list are retired once the disk scan ends
/// (and do not come back offline), while a playlist made/kept here after that reading is kept.
#[test]
fn win_fix_10_deleted_elsewhere_retired_when_disk_scan_finishes_after_server_list() {
    let mut rig = Rig::new(&[], &["alder", "birch"]);
    rig.lib().second_playlist = Some(("Gone Elsewhere".into(), ids(&["cedar"])));
    rig.ctl.reload_playlists();
    rig.until("both playlists kept on disk", |_| {
        rig.on_disk("playlist:p") == Some(ids(&["alder", "birch"]))
            && rig.on_disk("playlist:q") == Some(ids(&["cedar"]))
    });

    // "q" is deleted elsewhere before the next start; simulate the server's list arriving while
    // the startup disk scan is held.
    rig.lib().second_playlist = None;
    rig.ctl.playlists.borrow_mut().clear();
    rig.ctl.cache.borrow_mut().clear();
    rig.ctl.turn.set(rig.ctl.turn.get().wrapping_add(1));
    rig.ctl.new_list_turn();

    let gate = rig.hold_disk();
    rig.ctl.preload_lists();
    rig.ctl.reload_playlists();
    rig.until("server list arrived while disk scan held", |ctl| {
        ctl.own_lists.lists.borrow().sidebar_read()
            && ctl.playlists.borrow().len() == 1
            && ctl.playlists.borrow()[0].id == "p"
    });

    // A playlist made/kept here after that reading (even if its file is on disk when the scan
    // runs) must NOT be retired when the scan ends.
    let made_here = crate::pages::playlist_page(Playlist {
        id: "r".into(),
        name: "Made Here".into(),
        song_count: 1,
        songs: vec![song("elm")],
        ..Default::default()
    });
    rig.ctl.keep_list("playlist:r", &made_here);
    crate::controller::store_page(&rig.ctl.pages_dir().unwrap().join(file_name("playlist:r")), &made_here);

    drop(gate);
    rig.until("stale q retired from disk once scan finishes", |_| rig.on_disk("playlist:q").is_none());
    rig.ctl.write_lists_now();
    assert_eq!(rig.on_disk("playlist:r"), Some(ids(&["elm"])), "playlist made here after reading must stay");
    assert_eq!(rig.on_disk("playlist:p"), Some(ids(&["alder", "birch"])), "listed playlist p must stay");

    // Next offline start must not bring "q" back.
    rig.ctl.set_offline_mode(true);
    rig.restart();
    rig.ctl.client().unwrap().set_offline(true);
    rig.ctl.sync_offline();
    rig.ctl.reload_playlists();
    rig.until("listed p fills side bar offline", |ctl| {
        ctl.playlists.borrow().iter().any(|p| p.id == "p")
    });
    rig.settle();
    assert!(!rig.ctl.playlists.borrow().iter().any(|p| p.id == "q"), "retired q must not return offline");
}

/// WIN-FIX-10 (O10 SHOULD): if Offline mode is turned on while a quiet playlist read is in
/// flight, that answer is not kept AND the playlist must not stay marked as tried, so once back
/// online the next sidebar reading keeps it on disk.
#[test]
fn win_fix_10_offline_during_quiet_read_does_not_strand_playlist_as_tried() {
    let rig = Rig::new(&[], &["alder", "birch"]);
    rig.hold("/rest/getPlaylist", 1);
    rig.ctl.reload_playlists();
    let req = rig.held("/rest/getPlaylist");

    rig.ctl.set_offline_mode(true);
    rig.release(req, Release::Answer);
    rig.settle();
    rig.ctl.write_lists_now();
    assert!(rig.on_disk("playlist:p").is_none(), "answer landing while offline must not be kept");

    rig.ctl.set_offline_mode(false);
    rig.later(31_000);
    rig.ctl.reload_playlists();
    rig.until("playlist p kept on disk once back online", |_| {
        rig.on_disk("playlist:p") == Some(ids(&["alder", "birch"]))
    });
}

/// WIN-FIX-10 (create/add gap): a playlist created in this app must have its page kept
/// immediately, without waiting for the follow-up `getPlaylists` + `getPlaylist` round trips, so
/// switching to Offline mode right after the toast and restarting still shows it and its songs.
#[test]
fn win_fix_10_created_playlist_is_kept_immediately_before_sidebar_reload() {
    let mut rig = Rig::new(&[], &["alder"]);
    rig.hold("/rest/getPlaylists", usize::MAX);
    rig.ctl.prompt_new_playlist(vec![song("cedar")]);
    rig.ctl.prompt_confirmed("Offline Test");
    rig.until("created toast shown", |_| rig.toast().contains("Offline Test"));

    rig.ctl.set_offline_mode(true);
    let sidebar_rows = || {
        rig.ctl
            .ui
            .global::<ui::App>()
            .get_playlists()
            .iter()
            .map(|row| (row.id.to_string(), row.name.to_string(), row.subtitle.to_string()))
            .collect::<Vec<_>>()
    };
    assert!(
        sidebar_rows().iter().any(|(id, name, sub)| id == "q" && name == "Offline Test" && sub == "1 song"),
        "created playlist must appear in side bar before any restart: {:?}",
        sidebar_rows()
    );
    rig.stop("/rest/getPlaylists");
    rig.release_all("/rest/getPlaylists", Release::Close);
    rig.restart();
    assert!(rig.ctl.settings.borrow().offline);
    rig.ctl.client().unwrap().set_offline(true);
    rig.ctl.sync_offline();
    rig.ctl.reload_playlists();
    rig.until("created playlist q listed in side bar offline", |ctl| {
        ctl.playlists
            .borrow()
            .iter()
            .any(|p| p.id == "q" && p.name == "Offline Test" && p.song_count == 1)
    });
    rig.open(Route::Playlist("q".into()));
    assert_eq!(rig.shown(), ids(&["cedar"]));
}

/// WIN-FIX-10-SIDEBAR: a playlist created here appears in the side bar immediately before
/// `getPlaylists` answers, and once the server's list arrives it stands once (no duplicate row).
#[test]
fn win_fix_10_created_playlist_in_sidebar_is_not_duplicated_when_server_list_arrives() {
    let rig = Rig::new(&[], &["alder"]);
    rig.hold("/rest/getPlaylists", 1);
    rig.ctl.prompt_new_playlist(vec![song("cedar")]);
    rig.ctl.prompt_confirmed("Offline Test");
    rig.until("created toast shown", |_| rig.toast().contains("Offline Test"));

    let rows_for_q = || {
        rig.ctl
            .ui
            .global::<ui::App>()
            .get_playlists()
            .iter()
            .filter(|row| row.id == "q" && row.name == "Offline Test" && row.subtitle == "1 song")
            .count()
    };
    assert_eq!(
        rows_for_q(),
        1,
        "created playlist must appear in side bar before getPlaylists answers"
    );

    let req = rig.held("/rest/getPlaylists");
    rig.release(req, Release::Answer);
    rig.until("server list arrived", |ctl| ctl.own_lists.lists.borrow().sidebar_read());
    rig.settle();
    assert_eq!(rows_for_q(), 1, "server list must leave exactly one row for the created playlist");
    assert_eq!(
        rig.ctl.ui.global::<ui::App>().get_playlists().row_count(),
        2,
        "side bar holds Porch and Offline Test once each"
    );
}

/// WIN-FIX-10 (create/add gap): adding songs to a listed playlist that has not yet been quietly
/// kept must keep its page immediately, without waiting for the follow-up `getPlaylists` +
/// `getPlaylist` round trips.
#[test]
fn win_fix_10_added_playlist_is_kept_immediately_before_sidebar_reload() {
    let rig = Rig::new(&[], &["alder"]);
    rig.ctl.playlists.borrow_mut().push(crate::subsonic::Playlist {
        id: "p".into(),
        name: "Porch".into(),
        song_count: 1,
        ..Default::default()
    });
    rig.hold("/rest/getPlaylists", usize::MAX);
    rig.ctl.add_to_playlist("p".into(), vec![song("birch")]);
    rig.until("added toast shown", |_| rig.toast().starts_with("Added to"));
    rig.ctl.write_lists_now();
    assert_eq!(
        rig.on_disk("playlist:p"),
        Some(ids(&["alder", "birch"])),
        "adding to a listed unkept playlist must keep its page immediately",
    );
    assert_eq!(rig.asked("/rest/getPlaylist"), 1, "kept from add's own read without a second getPlaylist");
    rig.stop("/rest/getPlaylists");
    rig.release_all("/rest/getPlaylists", Release::Close);
}

/// OFFLINE-PLAYLISTS-DL guards: a non-downloaded playlist menu action does not keep a page, a
/// stale collection sync never resurrects a deleted playlist, and turning off a playlist's
/// download keeps its page (matching an opened playlist).
#[test]
fn offline_playlists_dl_guards_non_downloaded_deleted_and_removed_download() {
    let rig = Rig::new(&[], &["alder", "birch"]);
    rig.lib().second_playlist = Some(("Harbour".into(), ids(&["cedar"])));

    // Guard 1: a menu action that does not download "p" does not keep its page.
    rig.ctl.open_card_menu(
        &ui::Card { kind: ui::CardKind::Playlist, id: "p".into(), title: "Porch".into(), ..Default::default() },
        0.0,
        0.0,
    );
    rig.ctl.menu_activated("pl-new");
    rig.until("playlist read for menu action", |_| rig.asked("/rest/getPlaylist") == 1);
    rig.settle();
    rig.ctl.write_lists_now();
    assert!(rig.on_disk("playlist:p").is_none(), "non-downloaded menu action must not create a kept page");

    // Guard 2: a collection sync that finishes after the playlist was deleted must not keep it.
    rig.hold("/rest/getPlaylist", 1);
    rig.ctl.keep_downloaded("p", true);
    rig.ctl.sync_collections();
    let req = rig.held("/rest/getPlaylist");
    rig.ctl.list_deleted("playlist:p");
    rig.release(req, Release::Answer);
    rig.settle();
    rig.ctl.write_lists_now();
    assert!(rig.on_disk("playlist:p").is_none(), "late collection sync must not resurrect a deleted playlist");
    assert!(rig.kept("playlist:p").is_none());

    // Guard 3: taking a playlist's download off leaves its kept page as an opened playlist's does.
    rig.hold("/rest/stream", usize::MAX);
    rig.ctl.open_card_menu(
        &ui::Card { kind: ui::CardKind::Playlist, id: "q".into(), title: "Harbour".into(), ..Default::default() },
        0.0,
        0.0,
    );
    rig.ctl.menu_activated("download");
    rig.until("second playlist download queued", |ctl| ctl.downloads.borrow().to_come("cedar"));
    rig.ctl.write_lists_now();
    assert_eq!(rig.on_disk("playlist:q"), Some(ids(&["cedar"])));
    rig.ctl.keep_downloaded("q", false);
    rig.settle();
    rig.ctl.write_lists_now();
    assert_eq!(rig.on_disk("playlist:q"), Some(ids(&["cedar"])), "taking download off leaves kept page");
    rig.release_all("/rest/stream", Release::Close);
    rig.stop("/rest/stream");
}

/// OFFLINE-PLAYLISTS-ADD (O10 SHOULD 1): a `sync_collections` look asked while an own add is
/// still on its way must not overwrite the kept copy with an answer lacking the added song,
/// either while the add is still in flight or after `list_changed` settles it; a fresh look
/// asked after the add has settled updates the kept copy as usual.
#[test]
fn offline_playlists_add_in_flight_edit_is_not_overwritten_by_collection_sync() {
    let rig = Rig::new(&[], &["alder", "birch"]);
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch"]);
    rig.open(Route::Home);
    rig.ctl.keep_downloaded("p", true);

    rig.ctl.list_changing("playlist:p");
    rig.ctl.playlist_edited_here("p", ListEdit::Append(vec![song("cedar")]));
    assert_eq!(rig.kept("playlist:p"), Some(ids(&["alder", "birch", "cedar"])));
    rig.hold("/rest/stream", usize::MAX);

    // Part A: collection sync asked and answered while the add is still in flight.
    rig.hold("/rest/getPlaylist", 1);
    rig.ctl.sync_collections();
    let req = rig.held("/rest/getPlaylist");
    rig.release(req, Release::Answer);
    rig.settle();
    rig.ctl.write_lists_now();
    assert_eq!(
        rig.kept("playlist:p"),
        Some(ids(&["alder", "birch", "cedar"])),
        "look answered while add is in flight must not overwrite kept copy"
    );
    assert_eq!(rig.on_disk("playlist:p"), Some(ids(&["alder", "birch", "cedar"])));

    // Part B: collection sync asked while the add is in flight, answered after `list_changed`.
    rig.hold("/rest/getPlaylist", 1);
    rig.ctl.sync_collections();
    let req2 = rig.held("/rest/getPlaylist");
    rig.ctl.list_changed("playlist:p");
    rig.release(req2, Release::Answer);
    rig.settle();
    rig.ctl.write_lists_now();
    assert_eq!(
        rig.kept("playlist:p"),
        Some(ids(&["alder", "birch", "cedar"])),
        "look asked before add settled must not overwrite kept copy after list_changed"
    );
    assert_eq!(rig.on_disk("playlist:p"), Some(ids(&["alder", "birch", "cedar"])));

    // Guard: a fresh look asked after the add settled updates the kept copy.
    rig.lib().playlist = ids(&["alder", "birch", "cedar", "elm"]);
    rig.ctl.sync_collections();
    rig.until("sync after settled add updates kept copy", |_| {
        rig.kept("playlist:p") == Some(ids(&["alder", "birch", "cedar", "elm"]))
    });
    rig.ctl.write_lists_now();
    assert_eq!(rig.on_disk("playlist:p"), Some(ids(&["alder", "birch", "cedar", "elm"])));

    rig.release_all("/rest/stream", Release::Close);
    rig.stop("/rest/stream");
}

/// WIN-FIX-9 (W01): a playlist first kept while empty, with songs added later, must load its
/// Recommended section on the next ordinary open without Ctrl+R, asking Nexus once per opening.
#[test]
fn fix9_playlist_kept_while_empty_shows_recommended_once_songs_are_added() {
    use nexus_core::nexus::recommended::{Answer as RecAnswer, Why as RecWhy};

    let rig = Rig::new(&[], &[]);
    let ctl = &rig.ctl;
    let _lib = LibraryGuard::set(vec![song("fern"), song("gorse")]);
    let calls: Arc<Mutex<Vec<(String, bool)>>> = Arc::new(Mutex::new(Vec::new()));
    let _rec = {
        let calls = calls.clone();
        let lib = rig.library.clone();
        RecommendedTest::install(true, move |playlist, opening| {
            calls.lock().unwrap().push((playlist, opening));
            if lib.lock().unwrap().playlist.is_empty() {
                Some(RecAnswer::None(RecWhy::Nothing))
            } else {
                Some(RecAnswer::Songs(ids(&["fern", "gorse"])))
            }
        })
    };

    // 1. Open while empty -> kept with 0 songs and 0 offers.
    rig.open(Route::Playlist("p".into()));
    rig.until("empty playlist kept", |_| rig.kept(PLAYLIST) == Some(Vec::new()));
    rig.until("empty open asked Nexus once", |_| calls.lock().unwrap().len() == 1);
    assert_eq!(ctl.ui.global::<ui::View>().get_offers().row_count(), 0);
    assert_eq!(rig.asked("/rest/getSimilarSongs"), 0);

    // 2. Navigate away and add songs to the playlist (off-screen add makes no Nexus call).
    rig.open(Route::Settings);
    ctl.add_to_playlist("p".into(), vec![song("alder"), song("birch")]);
    rig.until("songs added on server", |_| rig.lib().playlist == ids(&["alder", "birch"]));
    rig.settle();
    assert_eq!(calls.lock().unwrap().len(), 1, "adding while away must not ask Nexus");

    // 3. Ordinary open (no Ctrl+R): Recommended must appear.
    rig.open(Route::Playlist("p".into()));
    rig.until("Recommended appears without Ctrl+R", |ctl| {
        ctl.ui.global::<ui::View>().get_offers().row_count() == 2
    });
    assert_eq!(ctl.ui.global::<ui::View>().get_offers_heading().as_str(), "Recommended");
    assert_eq!(*calls.lock().unwrap(), vec![("p".to_string(), true), ("p".to_string(), true)]);

    // 4. Subsequent ordinary open after FRESH_MS asks getPlaylist and Nexus once with `opening: true`, never getSimilarSongs.
    // (Recommended may be drawn before the playlist's own answer is in, and an opening asks nothing while a reading is out.
    // Or that reading is owed and not asked yet: the app's check asks it a moment later, by a timer these tests don't run.)
    ctl.own_list_tick();
    readings_in(&rig);
    let gets_after = rig.asked("/rest/getPlaylist");
    rig.open(Route::Settings);
    rig.later(6_000);
    rig.open(Route::Playlist("p".into()));
    rig.until("second open refreshed list", |_| rig.asked("/rest/getPlaylist") == gets_after + 1);
    rig.until("second open asked Nexus once", |_| calls.lock().unwrap().len() == 3);
    rig.settle();
    assert_eq!(rig.asked("/rest/getSimilarSongs"), 0);
    assert_eq!(ctl.ui.global::<ui::View>().get_offers().row_count(), 2);
}

/// WIN-FIX-9: if the first Nexus Recommended request fails/refuses, the playlist still shows its
/// songs cleanly without retrying while open, and the next ordinary open tries again without Ctrl+R.
#[test]
fn fix9_failed_first_offers_try_retries_on_later_ordinary_open() {
    use nexus_core::nexus::recommended::Answer as RecAnswer;

    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    let _lib = LibraryGuard::set(vec![song("fern"), song("gorse")]);
    let calls: Arc<Mutex<Vec<(String, bool)>>> = Arc::new(Mutex::new(Vec::new()));
    let next_answer: Arc<Mutex<Option<RecAnswer>>> = Arc::new(Mutex::new(None));
    let _rec = {
        let calls = calls.clone();
        let next_answer = next_answer.clone();
        RecommendedTest::install(true, move |playlist, opening| {
            calls.lock().unwrap().push((playlist, opening));
            next_answer.lock().unwrap().clone()
        })
    };

    // 1. First open: songs load, Nexus refuses -> 0 offers, songs stay shown cleanly, no retry while open.
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch"]);
    rig.until("first open tried Nexus once", |_| calls.lock().unwrap().len() == 1);
    rig.settle();
    assert_eq!(*calls.lock().unwrap(), vec![("p".to_string(), true)]);
    assert_eq!(ctl.ui.global::<ui::View>().get_offers().row_count(), 0);

    // 2. Server recovers; next ordinary open (no Ctrl+R) tries again and shows Recommended.
    *next_answer.lock().unwrap() = Some(RecAnswer::Songs(ids(&["fern", "gorse"])));
    rig.open(Route::Settings);
    rig.open(Route::Playlist("p".into()));
    rig.until("Recommended appears on ordinary reopen after earlier failure", |ctl| {
        ctl.ui.global::<ui::View>().get_offers().row_count() == 2
    });
    assert_eq!(ctl.ui.global::<ui::View>().get_offers_heading().as_str(), "Recommended");
    assert_eq!(*calls.lock().unwrap(), vec![("p".to_string(), true), ("p".to_string(), true)]);
    assert_eq!(rig.asked("/rest/getSimilarSongs"), 0);
}

/// WIN-FIX-9 (O10 FIX-10 trap): a playlist whose kept page was saved by the download path
/// (has songs, no offers) must not ask Nexus while downloading, loads Recommended on its first
/// ordinary open online without Ctrl+R, and asks nothing in Offline mode.
#[test]
fn fix9_downloaded_kept_playlist_without_offers_loads_recommended_once_on_first_open() {
    use nexus_core::nexus::recommended::Answer as RecAnswer;

    let rig = Rig::new(&[], &["alder", "birch"]);
    rig.hold("/rest/stream", usize::MAX);
    let ctl = &rig.ctl;
    let _lib = LibraryGuard::set(vec![song("fern"), song("gorse")]);
    let calls: Arc<Mutex<Vec<(String, bool)>>> = Arc::new(Mutex::new(Vec::new()));
    let _rec = {
        let calls = calls.clone();
        RecommendedTest::install(true, move |playlist, opening| {
            calls.lock().unwrap().push((playlist, opening));
            Some(RecAnswer::Songs(ids(&["fern", "gorse"])))
        })
    };

    // 1. Keep playlist page via download path without ever opening it.
    ctl.keep_downloaded("p", true);
    ctl.sync_collections();
    rig.until("download path kept playlist page", |_| rig.kept(PLAYLIST) == Some(ids(&["alder", "birch"])));
    assert!(calls.lock().unwrap().is_empty(), "download path does not ask Nexus for Recommended");
    assert_eq!(rig.asked("/rest/getSimilarSongs"), 0, "download path does not fetch offers");

    // 2. First ordinary open online (no Ctrl+R): Recommended appears.
    rig.open(Route::Playlist("p".into()));
    rig.until("Recommended appears on first open of downloaded playlist", |ctl| {
        ctl.ui.global::<ui::View>().get_offers().row_count() == 2
    });
    assert_eq!(ctl.ui.global::<ui::View>().get_offers_heading().as_str(), "Recommended");
    assert_eq!(*calls.lock().unwrap(), vec![("p".to_string(), true)]);

    // 3. Guard: Offline mode opens the kept page at once and asks nothing.
    rig.open(Route::Settings);
    ctl.set_offline_mode(true);
    let gets_offline = rig.asked("/rest/getPlaylist");
    let rec_offline = calls.lock().unwrap().len();
    rig.open(Route::Playlist("p".into()));
    rig.settle();
    assert_eq!(rig.shown(), ids(&["alder", "birch"]));
    assert_eq!(ctl.ui.global::<ui::View>().get_offers().row_count(), 2);
    assert_eq!(rig.asked("/rest/getPlaylist"), gets_offline, "offline open asks no getPlaylist");
    assert_eq!(calls.lock().unwrap().len(), rec_offline, "offline open asks no Nexus Recommended");
    assert_eq!(rig.asked("/rest/getSimilarSongs"), 0);

    rig.release_all("/rest/stream", Release::Close);
    rig.stop("/rest/stream");
}

/// WIN-FIX-11: in Offline mode and while the server can't be reached, playlist Recommended rows
/// that are not on this PC are marked unavailable (dimmed) like ordinary song rows, downloaded
/// Recommended rows stay available, and adding a suggestion offline does not tick the row.
#[test]
fn fix11_offline_and_unreachable_dim_unkept_recommended_and_refuse_add() {
    use nexus_core::nexus::recommended::Answer as RecAnswer;

    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    let _lib = LibraryGuard::set(vec![song("fern"), song("gorse")]);
    let _rec = RecommendedTest::install(true, |_, _| Some(RecAnswer::Songs(ids(&["fern", "gorse"]))));

    // Download "fern" onto this PC; leave "gorse" server-only.
    ctl.download_songs(vec![song("fern")]);
    rig.until("fern downloaded", |ctl| ctl.downloads.borrow().has("fern"));

    rig.open(Route::Playlist("p".into()));
    rig.until("Recommended loaded", |ctl| ctl.ui.global::<ui::View>().get_offers().row_count() == 2);

    let offer_by_id = |id: &str| {
        ctl.ui
            .global::<ui::View>()
            .get_offers()
            .iter()
            .find(|offer| offer.song.as_str() == id)
            .unwrap_or_else(|| panic!("missing offer {id}"))
    };

    // 1. Online: both Recommended rows are available.
    assert!(!offer_by_id("fern").unavailable);
    assert!(!offer_by_id("gorse").unavailable);

    // 2. Offline mode ON: Offline mode opens Downloads by itself, so reopen the playlist from its
    // kept copy; unkept "gorse" becomes unavailable while downloaded "fern" stays available.
    ctl.set_offline_mode(true);
    rig.open(Route::Playlist("p".into()));
    rig.until("Recommended drawn from the kept copy", |ctl| {
        ctl.ui.global::<ui::View>().get_offers().row_count() == 2
    });
    assert!(!offer_by_id("fern").unavailable, "downloaded recommended song stays available offline");
    assert!(offer_by_id("gorse").unavailable, "unkept recommended song must be dimmed offline");

    // Pressing add offline must not tick the row and must toast the offline refusal.
    ctl.add_suggestion(0);
    assert!(!ctl.ui.global::<ui::View>().get_offers().row_data(0).unwrap().requested, "add offline must not tick row");
    assert_eq!(rig.toast(), "Playlists can't be changed in Offline mode.");

    // 3. Offline mode OFF: both rows brighten again.
    ctl.set_offline_mode(false);
    assert!(!offer_by_id("fern").unavailable);
    assert!(!offer_by_id("gorse").unavailable);

    // 4. Server unreachable: same dimming rule as Offline mode.
    ctl.set_unreachable(true);
    assert!(!offer_by_id("fern").unavailable, "downloaded recommended song stays available while unreachable");
    assert!(offer_by_id("gorse").unavailable, "unkept recommended song must be dimmed while unreachable");

    ctl.set_unreachable(false);
    assert!(!offer_by_id("gorse").unavailable);

    // 5. Opening the kept playlist while already offline sets unavailable immediately.
    rig.open(Route::Settings);
    ctl.set_offline_mode(true);
    rig.open(Route::Playlist("p".into()));
    rig.until("Recommended drawn on offline reopen", |ctl| {
        ctl.ui.global::<ui::View>().get_offers().row_count() == 2
    });
    assert!(!offer_by_id("fern").unavailable);
    assert!(offer_by_id("gorse").unavailable);
}

/// BORROW-AUDIT-REPAIR (O10 SHOULD): taking a song out of a playlist, switching Offline mode on,
/// and pressing Undo (`undo_last`) refuses with the Offline mode toast and keeps the undo armed.
#[test]
fn undo_last_refuses_playlist_undo_offline_and_keeps_it_armed() {
    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch"]);

    // 1. Remove a song online so `self.undo` holds a playlist edit (`Undo::Removed`).
    ctl.open_track_menu(rig.row_of("birch"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    rig.until("birch removed", |_| rig.shown() == ids(&["alder"]));
    assert!(ctl.undo.borrow().is_some(), "Undo armed after removing a song");

    // 2. Turn Offline mode on and press Undo: refused in words, undo kept armed.
    ctl.set_offline_mode(true);
    ctl.undo_last();
    assert_eq!(rig.toast(), "Playlists can't be changed in Offline mode.");
    assert!(ctl.undo.borrow().is_some(), "refused offline undo must stay armed");
    assert_eq!(rig.lib().playlist, ids(&["alder"]), "server untouched while offline");
}

/// WIN-SERVER-502: when the music server stops behind a proxy (502) while nothing is playing,
/// the side bar's reading confirms with one quiet ping; if the ping also returns 502, the
/// unreachable chip appears and an open playlist's unkept rows dim immediately.
#[test]
fn win_server_502_sidebar_and_ping_502_marks_unreachable_and_dims_open_playlist() {
    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder"]);
    assert!(!ctl.tracks_model.row_data(0).unwrap().unavailable, "open playlist song starts bright");

    rig.hold("/rest/getPlaylists", 1);
    rig.hold("/rest/ping", 1);
    ctl.reload_playlists();
    let sidebar = rig.held("/rest/getPlaylists");
    rig.release(sidebar, Release::Garbage);

    let ping = rig.held("/rest/ping");
    rig.release(ping, Release::Garbage);

    let app = ctl.ui.global::<ui::App>();
    rig.until("502 sidebar + 502 ping marks server unreachable", |_| app.get_offline());
    rig.settle();
    assert_eq!(app.get_offline_label(), "Can't reach server");
    assert!(ctl.reconnect_timer.running());
    assert_eq!(rig.asked("/rest/ping"), 1, "one confirmation ping only");
    assert!(
        ctl.tracks_model.row_data(0).unwrap().unavailable,
        "open playlist song dims once server is marked unreachable"
    );
}

/// WIN-SERVER-502 guard: a single 502 on the side bar reading followed by a healthy ping must
/// leave the app online and the open playlist bright.
#[test]
fn win_server_502_sidebar_502_with_healthy_ping_stays_online() {
    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder"]);

    rig.hold("/rest/getPlaylists", 1);
    ctl.reload_playlists();
    let sidebar = rig.held("/rest/getPlaylists");
    rig.release(sidebar, Release::Garbage);

    rig.until("quiet confirmation ping sent", |_| rig.asked("/rest/ping") == 1);
    rig.settle();
    let app = ctl.ui.global::<ui::App>();
    assert!(!app.get_offline(), "healthy ping must not mark server unreachable");
    assert!(!ctl.reconnect_timer.running());
    assert_eq!(rig.asked("/rest/ping"), 1);
    assert!(!ctl.tracks_model.row_data(0).unwrap().unavailable, "open playlist stays bright");
}

/// WIN-SERVER-502: a 502 on refreshing an already-drawn playlist (`list_answer`) confirms via
/// one quiet ping and marks the server unreachable (dimming rows) if the ping also fails with 502.
#[test]
fn win_server_502_open_playlist_look_502_and_ping_502_marks_unreachable() {
    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder"]);
    assert!(!ctl.tracks_model.row_data(0).unwrap().unavailable);

    rig.hold("/rest/getPlaylist", 1);
    rig.hold("/rest/ping", 1);
    ctl.refresh_page();
    let list = rig.held("/rest/getPlaylist");
    rig.release(list, Release::Garbage);

    let ping = rig.held("/rest/ping");
    rig.release(ping, Release::Garbage);

    let app = ctl.ui.global::<ui::App>();
    rig.until("502 playlist look + 502 ping marks server unreachable", |_| app.get_offline());
    rig.settle();
    assert_eq!(app.get_offline_label(), "Can't reach server");
    assert_eq!(rig.asked("/rest/ping"), 1);
    assert!(ctl.tracks_model.row_data(0).unwrap().unavailable);
}

/// WIN-OFFLINE-START-GREY: at an Offline start, a Recommended song that has a cached audio
/// copy on this PC (not in `downloads`) starts dimmed while the library copy has not yet been
/// read from disk, and must brighten immediately once `load_library` installs the disk copy.
#[test]
fn win_offline_start_grey_cached_recommended_brightens_when_disk_library_loads() {
    use nexus_core::nexus::recommended::Answer as RecAnswer;

    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    let _lib = LibraryGuard::set(vec![song("fern"), song("gorse")]);
    let _rec = RecommendedTest::install(true, |_, _| Some(RecAnswer::Songs(ids(&["fern", "gorse"]))));

    // 1. Open playlist online so its kept page holds Recommended rows ("fern" and "gorse").
    rig.open(Route::Playlist("p".into()));
    rig.until("Recommended loaded", |ctl| ctl.ui.global::<ui::View>().get_offers().row_count() == 2);

    // 2. Cache "fern" in `song_cache` (heard before, NOT downloaded).
    ctl.settings.borrow_mut().cache_limit_mb = 2048;
    let mut fern = song("fern");
    fern.suffix = "flac".into();
    let cached_file = ctl.song_cache.file(&fern.id, 0, "flac");
    std::fs::create_dir_all(cached_file.parent().unwrap()).unwrap();
    std::fs::write(&cached_file, b"cached-audio").unwrap();
    ctl.song_cache.forget_listing();
    assert!(ctl.plays_offline(&fern), "cached fern must play offline once known");

    // 3. Switch to Offline mode with no disk library yet, wait for `look_if_missing` to finish,
    // then open the kept playlist: both Recommended rows start grey because `search::current()`
    // is `None`.
    crate::search::set_current_index(None);
    ctl.set_offline_mode(true);
    rig.until("offline look without disk library done", |ctl| !ctl.library_busy.get());
    assert!(crate::search::current().is_none());

    rig.open(Route::Playlist("p".into()));
    rig.until("Recommended drawn offline", |ctl| {
        ctl.ui.global::<ui::View>().get_offers().row_count() == 2
    });
    let offer_by_id = |id: &str| {
        ctl.ui
            .global::<ui::View>()
            .get_offers()
            .iter()
            .find(|offer| offer.song.as_str() == id)
            .unwrap_or_else(|| panic!("missing offer {id}"))
    };
    assert!(offer_by_id("fern").unavailable, "without library copy, cached Recommended song starts grey");
    assert!(offer_by_id("gorse").unavailable, "unkept Recommended song starts grey");

    // 4. Write the disk library copy and run `load_library()` offline: cached "fern" must brighten
    // immediately once the disk copy is installed, while unkept "gorse" stays grey.
    let pages_dir = ctl.pages_dir().expect("pages dir");
    std::fs::create_dir_all(&pages_dir).unwrap();
    let library = crate::search::Library {
        stamp: nexus_core::library::Stamp::default(),
        fetched: 1,
        songs: vec![fern, song("gorse")],
        albums: Vec::new(),
        artists: Vec::new(),
    };
    library.save(&crate::config::library_file(&pages_dir));
    ctl.load_library();
    rig.until("disk library copy installed", |_| crate::search::current().is_some());
    rig.until("load_library finished", |ctl| !ctl.library_busy.get());
    rig.settle();

    assert!(!offer_by_id("fern").unavailable, "cached Recommended song must brighten once disk library loads");
    assert!(offer_by_id("gorse").unavailable, "unkept Recommended song must stay grey offline");

    crate::search::set_current_index(None);
}

/// Clears the global library copy when dropped so a panicking test cannot leak it.
struct LibraryGuard;

impl LibraryGuard {
    fn set(songs: Vec<Song>) -> Self {
        let library = crate::search::Library { songs, ..Default::default() };
        crate::search::set_current_index(Some(Arc::new(crate::search::Index::new(library))));
        Self
    }
}

impl Drop for LibraryGuard {
    fn drop(&mut self) {
        crate::search::set_current_index(None);
    }
}

fn shown_offer_ids(ctl: &Controller) -> Vec<String> {
    ctl.ui.global::<ui::View>().get_offers().iter().map(|offer| offer.song.to_string()).collect()
}

/// WIN-RECOMMENDED-FROM-SERVER (9.7, 9.8): opening a playlist asks Nexus once with `opening: true`,
/// Ctrl+R asks with `opening: false`, adding a suggested song replaces only the gap in place via
/// `opening: false`, a new library copy updates shown rows without any server call, the note is
/// always "Based on what's in this playlist.", and `/rest/getSimilarSongs` is never called.
#[test]
fn recommended_opening_asks_nexus_once_with_true_and_ctrl_r_add_library_never_with_true() {
    use nexus_core::nexus::recommended::Answer as RecAnswer;

    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    let _lib = LibraryGuard::set(vec![song("fern"), song("gorse"), song("hazel")]);
    let calls: Arc<Mutex<Vec<(String, bool)>>> = Arc::new(Mutex::new(Vec::new()));
    let next_answer: Arc<Mutex<Option<RecAnswer>>> = Arc::new(Mutex::new(Some(RecAnswer::Songs(ids(&["fern", "gorse", "ivy"])))));
    let _rec = {
        let calls = calls.clone();
        let next_answer = next_answer.clone();
        RecommendedTest::install(true, move |playlist, opening| {
            calls.lock().unwrap().push((playlist, opening));
            next_answer.lock().unwrap().clone()
        })
    };

    // 1. Opening asks Nexus once with `opening: true`; "ivy" is omitted because it isn't in the library copy yet.
    rig.open(Route::Playlist("p".into()));
    rig.until("Recommended shown from Nexus", |ctl| shown_offer_ids(ctl) == ids(&["fern", "gorse"]));
    rig.settle();
    assert_eq!(*calls.lock().unwrap(), vec![("p".to_string(), true)]);
    assert_eq!(rig.asked("/rest/getSimilarSongs"), 0, "PC must not call getSimilarSongs for Recommended");
    assert_eq!(ctl.ui.global::<ui::View>().get_offers_heading().as_str(), "Recommended");
    assert_eq!(ctl.ui.global::<ui::View>().get_offers_note().as_str(), "Based on what's in this playlist.");

    // 2. Ctrl+R while open asks with `opening: false`, never `true`, and keeps the same set.
    ctl.refresh();
    rig.until("Ctrl+R asked Nexus with opening: false", |_| calls.lock().unwrap().len() == 2);
    rig.settle();
    assert_eq!(*calls.lock().unwrap(), vec![("p".to_string(), true), ("p".to_string(), false)]);
    assert_eq!(shown_offer_ids(ctl), ids(&["fern", "gorse"]));

    // 3. Adding the first Recommended song ("fern") ticks it, saves to server, then asks with
    // `opening: false` and fills the gap in place while keeping "gorse" at row 1.
    *next_answer.lock().unwrap() = Some(RecAnswer::Songs(ids(&["hazel", "gorse", "ivy"])));
    ctl.add_suggestion(0);
    rig.until("gap filled in place after add", |ctl| shown_offer_ids(ctl) == ids(&["hazel", "gorse"]));
    rig.settle();
    assert_eq!(
        *calls.lock().unwrap(),
        vec![("p".to_string(), true), ("p".to_string(), false), ("p".to_string(), false)],
        "add must ask Nexus with opening: false, never true"
    );

    // 4. A new library copy containing "ivy" brings "ivy" into view via `recommended::shown`
    // without making another server call.
    let calls_before_library = calls.lock().unwrap().len();
    let pages_dir = ctl.pages_dir().expect("pages dir");
    std::fs::create_dir_all(&pages_dir).unwrap();
    let library = crate::search::Library {
        stamp: nexus_core::library::Stamp::default(),
        fetched: 2,
        songs: vec![song("fern"), song("gorse"), song("hazel"), song("ivy")],
        albums: Vec::new(),
        artists: Vec::new(),
    };
    library.save(&crate::config::library_file(&pages_dir));
    ctl.set_offline_mode(true);
    rig.until("offline look done", |ctl| !ctl.library_busy.get());
    rig.open(Route::Playlist("p".into()));
    rig.until("kept playlist drawn offline", |ctl| shown_offer_ids(ctl) == ids(&["hazel", "gorse"]));
    crate::search::set_current_index(None);
    ctl.load_library();
    rig.until("new library copy reveals ivy", |ctl| shown_offer_ids(ctl) == ids(&["hazel", "gorse", "ivy"]));
    rig.until("library load finished", |ctl| !ctl.library_busy.get());
    rig.settle();
    assert_eq!(calls.lock().unwrap().len(), calls_before_library, "library copy update makes no Nexus call");
    assert_eq!(rig.asked("/rest/getSimilarSongs"), 0);
}

/// WIN-RECOMMENDED-FROM-SERVER (9.7, 9.8): refusal (`None`) and `Later` keep existing rows and do
/// not retry while open; `NotYours` (shared playlist owned by another) and `Nothing` clear them;
/// an older server (`recommended` not in `hello`) makes no calls and keeps existing rows.
#[test]
fn recommended_refusal_later_nothing_not_yours_and_older_server_follow_contract() {
    use nexus_core::nexus::recommended::{Answer as RecAnswer, Why as RecWhy};

    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    let _lib = LibraryGuard::set(vec![song("fern"), song("gorse")]);
    let calls: Arc<Mutex<Vec<(String, bool)>>> = Arc::new(Mutex::new(Vec::new()));
    let next_answer: Arc<Mutex<Option<RecAnswer>>> = Arc::new(Mutex::new(Some(RecAnswer::Songs(ids(&["fern", "gorse"])))));
    let rec = {
        let calls = calls.clone();
        let next_answer = next_answer.clone();
        RecommendedTest::install(true, move |playlist, opening| {
            calls.lock().unwrap().push((playlist, opening));
            next_answer.lock().unwrap().clone()
        })
    };

    // Seed kept Recommended rows.
    rig.open(Route::Playlist("p".into()));
    rig.until("initial Recommended shown", |ctl| shown_offer_ids(ctl) == ids(&["fern", "gorse"]));

    // 1. Refusal (`None`) on reopen keeps existing rows and does not retry while open.
    *next_answer.lock().unwrap() = None;
    rig.open(Route::Settings);
    rig.open(Route::Playlist("p".into()));
    rig.until("reopen tried Nexus once", |_| calls.lock().unwrap().len() == 2);
    rig.settle();
    assert_eq!(calls.lock().unwrap().len(), 2, "refusal must not retry before next opening");
    assert_eq!(shown_offer_ids(ctl), ids(&["fern", "gorse"]), "refusal keeps existing rows");

    // 2. `Why::Later` keeps existing rows too.
    *next_answer.lock().unwrap() = Some(RecAnswer::None(RecWhy::Later));
    rig.open(Route::Settings);
    rig.open(Route::Playlist("p".into()));
    rig.until("Later received", |_| calls.lock().unwrap().len() == 3);
    rig.settle();
    assert_eq!(shown_offer_ids(ctl), ids(&["fern", "gorse"]), "Later keeps existing rows");

    // 3. Older server (`recommended` not in `hello`) makes 0 calls and keeps existing rows.
    rec.set_offered(false);
    rig.open(Route::Settings);
    rig.open(Route::Playlist("p".into()));
    rig.settle();
    assert_eq!(calls.lock().unwrap().len(), 3, "older server without capability must not be asked");
    assert_eq!(shown_offer_ids(ctl), ids(&["fern", "gorse"]), "older server keeps existing rows");
    rec.set_offered(true);

    // 4. `Why::NotYours` (shared playlist owned by someone else) clears Recommended and forgets the last set.
    *next_answer.lock().unwrap() = Some(RecAnswer::None(RecWhy::NotYours));
    rig.open(Route::Settings);
    rig.open(Route::Playlist("p".into()));
    rig.until("NotYours clears Recommended", |ctl| shown_offer_ids(ctl).is_empty());
    assert_eq!(ctl.ui.global::<ui::View>().get_offers_heading().as_str(), "");
    assert_eq!(ctl.ui.global::<ui::View>().get_offers_note().as_str(), "");

    // Re-seed, then confirm `Why::Nothing` also clears Recommended.
    *next_answer.lock().unwrap() = Some(RecAnswer::Songs(ids(&["fern", "gorse"])));
    rig.open(Route::Settings);
    rig.open(Route::Playlist("p".into()));
    rig.until("re-seeded Recommended", |ctl| shown_offer_ids(ctl) == ids(&["fern", "gorse"]));

    *next_answer.lock().unwrap() = Some(RecAnswer::None(RecWhy::Nothing));
    rig.open(Route::Settings);
    rig.open(Route::Playlist("p".into()));
    rig.until("Nothing clears Recommended", |ctl| shown_offer_ids(ctl).is_empty());
    assert_eq!(ctl.ui.global::<ui::View>().get_offers_heading().as_str(), "");
}

/// WIN-RECOMMENDED-FROM-SERVER (9.7, 9.8): preloading, quiet sidebar keeping, hover prefetch,
/// and opening a read-only playlist (`flow:*`) never ask Nexus or `/rest/getSimilarSongs`.
#[test]
fn recommended_preload_prefetch_and_read_only_ask_nothing() {
    use nexus_core::nexus::recommended::Answer as RecAnswer;

    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    let _lib = LibraryGuard::set(vec![song("fern"), song("gorse")]);
    let calls: Arc<Mutex<Vec<(String, bool)>>> = Arc::new(Mutex::new(Vec::new()));
    let _rec = {
        let calls = calls.clone();
        RecommendedTest::install(true, move |playlist, opening| {
            calls.lock().unwrap().push((playlist, opening));
            Some(RecAnswer::Songs(ids(&["fern", "gorse"])))
        })
    };

    // 1. Hover prefetch (`read_list_ahead`).
    ctl.prefetch(Route::Playlist("p".into()));
    rig.until("prefetch kept playlist", |_| rig.kept(PLAYLIST) == Some(ids(&["alder", "birch"])));
    rig.settle();
    assert!(calls.lock().unwrap().is_empty(), "prefetch must not ask Nexus for Recommended");
    assert_eq!(rig.asked("/rest/getSimilarSongs"), 0);

    // 2. Preload lists from disk.
    ctl.preload_playlists();
    rig.settle();
    assert!(calls.lock().unwrap().is_empty(), "preload must not ask Nexus for Recommended");

    // 3. Read-only Aurral playlist (`flow:1`) asks nothing even when opened.
    rig.open(Route::Playlist("flow:1".into()));
    rig.settle();
    assert!(calls.lock().unwrap().is_empty(), "read-only playlist must not ask Nexus for Recommended");
    assert_eq!(rig.asked("/rest/getSimilarSongs"), 0);
}

/// WIN-RECOMMENDED-FROM-SERVER (single-in-flight rule): only one Recommended question is out at a
/// time so feature-call slots stay free; opening another playlist while one is out queues the
/// newer page behind it and drops the older page's answer when it arrives.
#[test]
fn recommended_keeps_only_one_call_in_flight_and_drops_stale_page_answer() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc::channel;
    use nexus_core::nexus::recommended::Answer as RecAnswer;

    let rig = Rig::new(&[], &["alder"]);
    rig.lib().second_playlist = Some(("Second".into(), ids(&["birch"])));
    let ctl = &rig.ctl;
    let _lib = LibraryGuard::set(vec![song("fern"), song("gorse"), song("hazel"), song("ivy")]);

    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_in_flight = Arc::new(AtomicUsize::new(0));
    let calls: Arc<Mutex<Vec<(String, bool)>>> = Arc::new(Mutex::new(Vec::new()));
    let p_entered = Arc::new(AtomicBool::new(false));
    let (release_p_tx, release_p_rx) = channel::<()>();
    let release_p_rx = Arc::new(Mutex::new(release_p_rx));

    let _rec = {
        let in_flight = in_flight.clone();
        let max_in_flight = max_in_flight.clone();
        let calls = calls.clone();
        let p_entered = p_entered.clone();
        let release_p_rx = release_p_rx.clone();
        RecommendedTest::install(true, move |playlist, opening| {
            let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            max_in_flight.fetch_max(now, Ordering::SeqCst);
            calls.lock().unwrap().push((playlist.clone(), opening));
            let answer = if playlist == "p" {
                p_entered.store(true, Ordering::SeqCst);
                let _ = release_p_rx.lock().unwrap().recv_timeout(Duration::from_secs(10));
                Some(RecAnswer::Songs(ids(&["fern", "gorse"])))
            } else {
                Some(RecAnswer::Songs(ids(&["hazel", "ivy"])))
            };
            in_flight.fetch_sub(1, Ordering::SeqCst);
            answer
        })
    };

    // 1. Open "p" and wait (pumping the event loop so `kept_read` completes and starts the call)
    // until its Recommended call is held in flight.
    rig.open(Route::Playlist("p".into()));
    rig.until("p's Recommended call started", |_| p_entered.load(Ordering::SeqCst));

    // 2. While "p" is in flight, switch to "q": "q" must NOT start a second concurrent call.
    rig.open(Route::Playlist("q".into()));
    rig.until("q songs drawn", |_| rig.shown() == ids(&["birch"]));
    rig.settle();
    assert_eq!(max_in_flight.load(Ordering::SeqCst), 1, "at most one Recommended call in flight");
    assert_eq!(*calls.lock().unwrap(), vec![("p".to_string(), true)], "q waits until p finishes");

    // 3. Release "p": its answer is dropped (not drawn on "q"), then "q" asks and draws its own rows.
    release_p_tx.send(()).unwrap();
    rig.until("q's Recommended rows drawn", |ctl| shown_offer_ids(ctl) == ids(&["hazel", "ivy"]));
    rig.settle();
    assert_eq!(max_in_flight.load(Ordering::SeqCst), 1, "never more than one Recommended call in flight");
    assert_eq!(
        *calls.lock().unwrap(),
        vec![("p".to_string(), true), ("q".to_string(), true)],
        "q followed p once p finished"
    );
    assert!(
        ctl.cache.borrow().get(PLAYLIST).is_none_or(|(_, page)| page.offers.is_empty()),
        "p's answer arriving after leaving p must be dropped"
    );
}

/// WIN-RECOMMENDED-FROM-SERVER (MUST 1): after "+", the music server's playlist reading normally
/// arrives before Nexus's Recommended answer; while Recommended is in flight for this playlist,
/// the rows must stay where they were with the added row ticked (no jump up then down). Once
/// Nexus answers with a replacement, only that row changes; if Nexus gives no answer, the
/// ticked row is tidied cleanly then.
#[test]
fn recommended_add_keeps_ticked_row_in_place_until_nexus_answers() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc::channel;
    use nexus_core::nexus::recommended::Answer as RecAnswer;

    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    let _lib = LibraryGuard::set(vec![song("fern"), song("gorse"), song("hazel"), song("ivy")]);

    let call_n = Arc::new(AtomicUsize::new(0));
    let call2_entered = Arc::new(AtomicBool::new(false));
    let call3_entered = Arc::new(AtomicBool::new(false));
    let (release2_tx, release2_rx) = channel::<()>();
    let (release3_tx, release3_rx) = channel::<()>();
    let release2_rx = Arc::new(Mutex::new(release2_rx));
    let release3_rx = Arc::new(Mutex::new(release3_rx));

    let _rec = {
        let call_n = call_n.clone();
        let call2_entered = call2_entered.clone();
        let call3_entered = call3_entered.clone();
        let release2_rx = release2_rx.clone();
        let release3_rx = release3_rx.clone();
        RecommendedTest::install(true, move |_playlist, _opening| {
            match call_n.fetch_add(1, Ordering::SeqCst) {
                0 => Some(RecAnswer::Songs(ids(&["fern", "gorse", "hazel"]))),
                1 => {
                    call2_entered.store(true, Ordering::SeqCst);
                    let _ = release2_rx.lock().unwrap().recv_timeout(Duration::from_secs(10));
                    Some(RecAnswer::Songs(ids(&["ivy", "gorse", "hazel"])))
                }
                _ => {
                    call3_entered.store(true, Ordering::SeqCst);
                    let _ = release3_rx.lock().unwrap().recv_timeout(Duration::from_secs(10));
                    None
                }
            }
        })
    };

    // 1. Open playlist and get initial three Recommended rows.
    rig.open(Route::Playlist("p".into()));
    rig.until("initial three Recommended rows", |ctl| shown_offer_ids(ctl) == ids(&["fern", "gorse", "hazel"]));

    // 2. Press "+" on row 0 ("fern") while Nexus is held: getPlaylist arrives first,
    // and the three rows must stay in place with row 0 ticked (no jump up).
    let gets_before = rig.asked("/rest/getPlaylist");
    ctl.add_suggestion(0);
    rig.until("playlist read arrived while Nexus call 2 is held", |_| {
        call2_entered.load(Ordering::SeqCst)
            && rig.asked("/rest/getPlaylist") > gets_before
            && rig.shown() == ids(&["alder", "fern"])
    });
    rig.settle();
    assert_eq!(
        shown_offer_ids(ctl),
        ids(&["fern", "gorse", "hazel"]),
        "rows must not jump while Recommended replacement is in flight"
    );
    assert!(ctl.ui.global::<ui::View>().get_offers().row_data(0).unwrap().requested, "added row stays ticked");
    assert!(!ctl.ui.global::<ui::View>().get_offers().row_data(1).unwrap().requested);

    // 3. Release Nexus: only row 0 changes ("fern" -> "ivy"); rows 1 and 2 stayed put.
    release2_tx.send(()).unwrap();
    rig.until("first row replaced in place", |ctl| shown_offer_ids(ctl) == ids(&["ivy", "gorse", "hazel"]));
    assert!(!ctl.ui.global::<ui::View>().get_offers().row_data(0).unwrap().requested);

    // 4. Press "+" on row 0 ("ivy") with Nexus returning no answer: stays in place while in
    // flight, then the ticked row is tidied once Nexus ends with None.
    let gets_before_2 = rig.asked("/rest/getPlaylist");
    ctl.add_suggestion(0);
    rig.until("second playlist read arrived while Nexus call 3 is held", |_| {
        call3_entered.load(Ordering::SeqCst)
            && rig.asked("/rest/getPlaylist") > gets_before_2
            && rig.shown() == ids(&["alder", "fern", "ivy"])
    });
    rig.settle();
    assert_eq!(
        shown_offer_ids(ctl),
        ids(&["ivy", "gorse", "hazel"]),
        "rows must stay in place until Nexus call ends"
    );
    assert!(ctl.ui.global::<ui::View>().get_offers().row_data(0).unwrap().requested);

    release3_tx.send(()).unwrap();
    rig.until("ticked row tidied after Nexus no-answer", |ctl| shown_offer_ids(ctl) == ids(&["gorse", "hazel"]));
}

/// WIN-RECOMMENDED-FROM-SERVER (MUST 1): two quick "+" presses on the same playlist must not
/// draw the first Recommended answer while the second question for the same playlist is waiting.
#[test]
fn recommended_two_quick_adds_do_not_jump_on_first_answer() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc::channel;
    use nexus_core::nexus::recommended::Answer as RecAnswer;

    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    let _lib = LibraryGuard::set(vec![song("fern"), song("gorse"), song("hazel"), song("ivy"), song("juniper")]);

    let call_n = Arc::new(AtomicUsize::new(0));
    let call2_entered = Arc::new(AtomicBool::new(false));
    let call3_entered = Arc::new(AtomicBool::new(false));
    let (release2_tx, release2_rx) = channel::<()>();
    let (release3_tx, release3_rx) = channel::<()>();
    let release2_rx = Arc::new(Mutex::new(release2_rx));
    let release3_rx = Arc::new(Mutex::new(release3_rx));

    let _rec = {
        let call_n = call_n.clone();
        let call2_entered = call2_entered.clone();
        let call3_entered = call3_entered.clone();
        let release2_rx = release2_rx.clone();
        let release3_rx = release3_rx.clone();
        RecommendedTest::install(true, move |_playlist, _opening| {
            match call_n.fetch_add(1, Ordering::SeqCst) {
                0 => Some(RecAnswer::Songs(ids(&["fern", "gorse", "hazel"]))),
                1 => {
                    call2_entered.store(true, Ordering::SeqCst);
                    let _ = release2_rx.lock().unwrap().recv_timeout(Duration::from_secs(10));
                    Some(RecAnswer::Songs(ids(&["ivy", "gorse", "hazel"])))
                }
                _ => {
                    call3_entered.store(true, Ordering::SeqCst);
                    let _ = release3_rx.lock().unwrap().recv_timeout(Duration::from_secs(10));
                    Some(RecAnswer::Songs(ids(&["ivy", "juniper", "hazel"])))
                }
            }
        })
    };

    rig.open(Route::Playlist("p".into()));
    rig.until("initial rows drawn", |ctl| shown_offer_ids(ctl) == ids(&["fern", "gorse", "hazel"]));

    // Press "+" on row 0 ("fern"), wait for call 2 to enter, then press "+" on row 1 ("gorse").
    ctl.add_suggestion(0);
    rig.until("call 2 in flight", |_| call2_entered.load(Ordering::SeqCst));
    ctl.add_suggestion(1);
    rig.until("second add queued call 3 behind call 2", |ctl| {
        rig.shown() == ids(&["alder", "fern", "gorse"])
            && ctl.own_lists.recommended_pending.borrow().is_some()
    });
    rig.settle();
    assert_eq!(shown_offer_ids(ctl), ids(&["fern", "gorse", "hazel"]));
    assert!(ctl.ui.global::<ui::View>().get_offers().row_data(0).unwrap().requested);
    assert!(ctl.ui.global::<ui::View>().get_offers().row_data(1).unwrap().requested);

    // Release call 2: call 3 starts, and call 2's older answer must NOT be drawn meanwhile.
    release2_tx.send(()).unwrap();
    rig.until("call 3 started", |_| call3_entered.load(Ordering::SeqCst));
    rig.settle();
    assert_eq!(
        shown_offer_ids(ctl),
        ids(&["fern", "gorse", "hazel"]),
        "older answer must not be drawn while a newer question for the same playlist is waiting"
    );

    // Release call 3: both rows update cleanly in place.
    release3_tx.send(()).unwrap();
    rig.until("final rows drawn", |ctl| shown_offer_ids(ctl) == ids(&["ivy", "juniper", "hazel"]));
}

/// WIN-RECOMMENDED-FROM-SERVER (SHOULD 1): a playlist opened before the server's first `hello`
/// (when `recommended` is not yet offered) is asked once with `opening: true` as soon as the
/// server becomes known, and not asked a second time if `recommended_became_offered` fires again.
#[test]
fn recommended_asks_once_when_server_becomes_known_after_open() {
    use nexus_core::nexus::recommended::Answer as RecAnswer;

    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    let _lib = LibraryGuard::set(vec![song("fern"), song("gorse")]);
    let calls: Arc<Mutex<Vec<(String, bool)>>> = Arc::new(Mutex::new(Vec::new()));
    let rec = {
        let calls = calls.clone();
        RecommendedTest::install(false, move |playlist, opening| {
            calls.lock().unwrap().push((playlist, opening));
            Some(RecAnswer::Songs(ids(&["fern", "gorse"])))
        })
    };

    // 1. Open before `hello`: no Nexus call yet.
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch"]);
    rig.settle();
    assert!(calls.lock().unwrap().is_empty(), "must not ask before server offers recommended");
    assert!(shown_offer_ids(ctl).is_empty());

    // 2. First `hello` turns `recommended` on: open playlist is asked once with `opening: true`.
    rec.set_offered(true);
    ctl.recommended_became_offered();
    rig.until("Recommended loaded once server became known", |ctl| shown_offer_ids(ctl) == ids(&["fern", "gorse"]));
    assert_eq!(*calls.lock().unwrap(), vec![("p".to_string(), true)]);

    // 3. A later `publish` turning ready again while still on the same opening does not re-ask.
    ctl.recommended_became_offered();
    rig.settle();
    assert_eq!(*calls.lock().unwrap(), vec![("p".to_string(), true)], "opening: true asked at most once");
}

/// WIN-RECOMMENDED-FROM-SERVER (SHOULD 3): a Recommended answer held across a sign-out and
/// sign-in to a second account is neither drawn nor kept for the second account.
#[test]
fn recommended_late_answer_after_account_change_is_dropped() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc::channel;
    use nexus_core::nexus::recommended::Answer as RecAnswer;

    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    let _lib = LibraryGuard::set(vec![song("fern"), song("gorse"), song("hazel"), song("ivy")]);

    let call_n = Arc::new(AtomicUsize::new(0));
    let call1_entered = Arc::new(AtomicBool::new(false));
    let call1_done = Arc::new(AtomicBool::new(false));
    let (release1_tx, release1_rx) = channel::<()>();
    let release1_rx = Arc::new(Mutex::new(release1_rx));

    let _rec = {
        let call_n = call_n.clone();
        let call1_entered = call1_entered.clone();
        let call1_done = call1_done.clone();
        let release1_rx = release1_rx.clone();
        RecommendedTest::install(true, move |_playlist, _opening| {
            if call_n.fetch_add(1, Ordering::SeqCst) == 0 {
                call1_entered.store(true, Ordering::SeqCst);
                let _ = release1_rx.lock().unwrap().recv_timeout(Duration::from_secs(10));
                call1_done.store(true, Ordering::SeqCst);
                Some(RecAnswer::Songs(ids(&["fern", "gorse"])))
            } else {
                Some(RecAnswer::Songs(ids(&["hazel", "ivy"])))
            }
        })
    };

    // 1. Account 1 opens "p" and holds its Recommended call in flight.
    rig.open(Route::Playlist("p".into()));
    rig.until("account 1 call started", |_| call1_entered.load(Ordering::SeqCst));

    // 2. Switch to account 2 (`turn` advances, `new_list_turn()` clears in-flight/answers/pending,
    // and `nav` resets as in `Controller::enter`) and open "p": account 2 gets its own Recommended set.
    ctl.turn.set(ctl.turn.get() + 1);
    ctl.new_list_turn();
    ctl.cache.borrow_mut().clear();
    *ctl.nav.borrow_mut() = crate::controller::Nav::default();
    rig.open(Route::Playlist("p".into()));
    rig.until("account 2 Recommended drawn", |ctl| shown_offer_ids(ctl) == ids(&["hazel", "ivy"]));

    // 3. Release account 1's held call: its answer must be dropped, neither drawn nor kept.
    release1_tx.send(()).unwrap();
    rig.until("account 1 call returned", |_| call1_done.load(Ordering::SeqCst));
    rig.settle();
    assert_eq!(
        shown_offer_ids(ctl),
        ids(&["hazel", "ivy"]),
        "account 1's late Recommended answer must not be drawn on account 2"
    );
    assert_eq!(
        ctl.cache.borrow().get(PLAYLIST).map(|(_, page)| page.offers.iter().map(|o| o.song.clone()).collect::<Vec<_>>()),
        Some(ids(&["hazel", "ivy"])),
        "account 1's late Recommended answer must not be kept for account 2"
    );
}

/// WIN-RECOMMENDED-FROM-SERVER (round 2 MUST 1): if the first "+"'s Recommended answer (or a new
/// library copy) arrives while a second "+"'s `/rest/updatePlaylist` is still in flight (before
/// the second Recommended question is queued), the first row gets its new song, and the second keeps
/// its tick and its place until its own add settles; no other row moves (WIN-ADD-HELD-ROWS).
#[test]
fn recommended_add_answer_while_second_add_is_in_flight_does_not_jump() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc::channel;
    use nexus_core::nexus::recommended::Answer as RecAnswer;

    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    let _lib = LibraryGuard::set(vec![song("fern"), song("gorse"), song("hazel"), song("ivy"), song("juniper")]);

    let call_n = Arc::new(AtomicUsize::new(0));
    let call2_entered = Arc::new(AtomicBool::new(false));
    let call2_done = Arc::new(AtomicBool::new(false));
    let (release2_tx, release2_rx) = channel::<()>();
    let release2_rx = Arc::new(Mutex::new(release2_rx));

    let _rec = {
        let call_n = call_n.clone();
        let call2_entered = call2_entered.clone();
        let call2_done = call2_done.clone();
        let release2_rx = release2_rx.clone();
        RecommendedTest::install(true, move |_playlist, _opening| {
            match call_n.fetch_add(1, Ordering::SeqCst) {
                0 => Some(RecAnswer::Songs(ids(&["fern", "gorse", "hazel"]))),
                1 => {
                    call2_entered.store(true, Ordering::SeqCst);
                    let _ = release2_rx.lock().unwrap().recv_timeout(Duration::from_secs(10));
                    call2_done.store(true, Ordering::SeqCst);
                    Some(RecAnswer::Songs(ids(&["ivy", "gorse", "hazel"])))
                }
                _ => Some(RecAnswer::Songs(ids(&["ivy", "juniper", "hazel"]))),
            }
        })
    };

    rig.open(Route::Playlist("p".into()));
    rig.until("initial rows drawn", |ctl| shown_offer_ids(ctl) == ids(&["fern", "gorse", "hazel"]));

    // 1. First "+": finishes on server, Recommended call 2 is held in flight.
    ctl.add_suggestion(0);
    rig.until("call 2 in flight", |_| call2_entered.load(Ordering::SeqCst) && rig.shown() == ids(&["alder", "fern"]));

    // 2. Second "+": hold its `/rest/updatePlaylist` so its add is still in flight (no second
    // Recommended question queued yet) while "gorse" is already in `page.songs`.
    rig.hold("/rest/updatePlaylist", 1);
    ctl.add_suggestion(1);
    let update2 = rig.held("/rest/updatePlaylist");
    assert_eq!(rig.shown(), ids(&["alder", "fern", "gorse"]));
    assert!(ctl.own_lists.recommended_pending.borrow().is_none());

    // 3. Release Recommended call 2 while update2 is still in flight: the answered row is replaced
    // in its place, and "gorse" stays though it is in the playlist (otherwise it drops and "hazel"
    // jumps up). A library-copy refresh in this window must hold too.
    release2_tx.send(()).unwrap();
    rig.until("call 2 finished", |ctl| {
        call2_done.load(Ordering::SeqCst) && ctl.own_lists.recommended_in_flight.borrow().is_none()
    });
    ctl.refresh_recommended_from_library();
    rig.settle();
    assert_eq!(
        shown_offer_ids(ctl),
        ids(&["ivy", "gorse", "hazel"]),
        "only the answered row changes while a second add is still in flight"
    );
    assert!(!ctl.ui.global::<ui::View>().get_offers().row_data(0).unwrap().requested);
    assert!(ctl.ui.global::<ui::View>().get_offers().row_data(1).unwrap().requested);

    // 4. Release update2: second add settles, call 3 answers, its row updates cleanly in place.
    rig.release(update2, Release::Answer);
    rig.until("final rows drawn after both adds settle", |ctl| {
        shown_offer_ids(ctl) == ids(&["ivy", "juniper", "hazel"])
    });
}

const TEN: [&str; 10] = ["fern", "gorse", "hazel", "iris", "juniper", "kelp", "lotus", "moss", "nettle", "oak"];

/// The ten, but for these places.
fn ten_with(changed: &[(usize, &str)]) -> Vec<String> {
    let mut ten = ids(&TEN);
    for (place, song) in changed {
        ten[*place] = song.to_string();
    }
    ten
}

fn ticked_offers(ctl: &Controller) -> Vec<usize> {
    ctl.ui.global::<ui::View>().get_offers().iter().enumerate().filter(|(_, offer)| offer.requested).map(|(place, _)| place).collect()
}

/// WIN-ADD-HELD-ROWS: ten rows, and "+" on the second, third and fourth, the add of the second held, the other two
/// answered, by the music server and by Nexus. What the rows show meanwhile is for the test to say. Gives the held add.
/// `taken`: the music server has done the held add, and only its answer is missing: then the second song has given its
/// place to another ("reed") in every later answer of Nexus.
fn three_adds_the_first_held(rig: &Rig, taken: bool) -> (RecommendedTest, usize) {
    use nexus_core::nexus::recommended::Answer as RecAnswer;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let ctl = &rig.ctl;
    let asks = Arc::new(AtomicUsize::new(0));
    let asked = asks.clone();
    let rec = RecommendedTest::install(true, move |_, _| {
        let mut changed = match asked.fetch_add(1, Ordering::SeqCst) {
            0 => vec![],
            1 => vec![(2, "poppy")],
            2 => vec![(2, "poppy"), (3, "quince")],
            _ => vec![(1, "reed"), (2, "poppy"), (3, "quince")],
        };
        if taken && !changed.is_empty() {
            changed.push((1, "reed"));
        }
        Some(RecAnswer::Songs(ten_with(&changed)))
    });
    rig.open(Route::Playlist("p".into()));
    rig.until("the ten drawn", |ctl| shown_offer_ids(ctl) == ids(&TEN));

    rig.hold("/rest/updatePlaylist", 1);
    ctl.add_suggestion(1);
    let held = rig.held("/rest/updatePlaylist");
    if taken {
        rig.lib().playlist.push("gorse".into());
    }
    assert_eq!((shown_offer_ids(ctl), ticked_offers(ctl)), (ids(&TEN), vec![1]));

    for (row, answers) in [(2, 2), (3, 3)] {
        ctl.add_suggestion(row);
        rig.until("added, and Nexus has answered", |ctl| {
            asks.load(Ordering::SeqCst) == answers && ctl.own_lists.recommended_in_flight.borrow().is_none()
        });
    }
    rig.settle();
    assert_eq!(rig.waiting("/rest/updatePlaylist"), 1, "the first add still waits");
    (rec, held)
}

fn library_of_thirteen() -> LibraryGuard {
    LibraryGuard::set(TEN.iter().chain(&["poppy", "quince", "reed"]).map(|id| song(id)).collect())
}

/// WIN-ADD-HELD-ROWS: the held add answered: its row gets its new song, and nothing else changes.
#[test]
fn recommended_rows_of_answered_adds_change_while_an_earlier_add_waits_and_its_own_when_answered() {
    let rig = Rig::new(&[], &["alder"]);
    let _lib = library_of_thirteen();
    let (_rec, held) = three_adds_the_first_held(&rig, false);
    let now = (shown_offer_ids(&rig.ctl), ticked_offers(&rig.ctl));
    assert_eq!(now, (ten_with(&[(2, "poppy"), (3, "quince")]), vec![1]), "the two answered have their new songs, the held one its tick");

    rig.release(held, Release::Answer);
    let last = ten_with(&[(1, "reed"), (2, "poppy"), (3, "quince")]);
    rig.until("the second row has its new song", |ctl| shown_offer_ids(ctl) == last);
    rig.settle();
    assert_eq!((shown_offer_ids(&rig.ctl), ticked_offers(&rig.ctl)), (last, vec![]));
}

/// WIN-ADD-HELD-ROWS: the held add refused: its row has its + again, where it stood.
#[test]
fn recommended_row_of_a_held_add_that_is_refused_has_its_plus_again_in_its_place() {
    let rig = Rig::new(&[], &["alder"]);
    let _lib = library_of_thirteen();
    let (_rec, held) = three_adds_the_first_held(&rig, false);

    rig.release(held, Release::Refuse(0));
    rig.until("not added, as said", |_| rig.toast().starts_with("Not added"));
    rig.settle();
    assert_eq!((shown_offer_ids(&rig.ctl), ticked_offers(&rig.ctl)), (ten_with(&[(2, "poppy"), (3, "quince")]), vec![]));
    assert_eq!(rig.shown(), ids(&["alder", "hazel", "iris"]));
}

/// WIN-ADD-HELD-ROWS: the held add never answered, and not done either: at the limit its row has its + again, where it stood.
#[test]
fn recommended_row_of_an_add_never_done_has_its_plus_again_at_the_limit() {
    let rig = Rig::new(&[], &["alder"]);
    let _lib = library_of_thirteen();
    let (_rec, held) = three_adds_the_first_held(&rig, false);

    rig.later(nexus_core::own_lists::EDIT_LIMIT_MS + 1_000);
    rig.ctl.edits_due();
    assert!(rig.toast().starts_with("Not added"), "{}", rig.toast());
    rig.until("the playlist read again", |_| rig.shown() == ids(&["alder", "hazel", "iris"]));
    rig.settle();
    assert_eq!((shown_offer_ids(&rig.ctl), ticked_offers(&rig.ctl)), (ten_with(&[(2, "poppy"), (3, "quince")]), vec![]));
    rig.release(held, Release::Close);
}

/// WIN-ADD-HELD-ROWS: the music server did the held add and its answer never comes. The row stays with its tick, though
/// Nexus names it no more; at the limit the playlist is read again, has the song, and the row gives its place to the next.
#[test]
fn recommended_row_of_an_add_done_but_never_answered_stays_until_the_limit() {
    let rig = Rig::new(&[], &["alder"]);
    let _lib = library_of_thirteen();
    let (_rec, held) = three_adds_the_first_held(&rig, true);
    assert_eq!(shown_offer_ids(&rig.ctl)[1], "gorse");
    assert!(ticked_offers(&rig.ctl).contains(&1), "it stays with its tick");

    rig.later(nexus_core::own_lists::EDIT_LIMIT_MS + 1_000);
    rig.ctl.edits_due();
    assert!(rig.toast().starts_with("Not added"), "{}", rig.toast());
    assert!(ticked_offers(&rig.ctl).is_empty());
    let last = ten_with(&[(1, "reed"), (2, "poppy"), (3, "quince")]);
    rig.until("the second row has its new song", |ctl| shown_offer_ids(ctl) == last);
    assert_eq!(rig.shown(), ids(&["alder", "gorse", "hazel", "iris"]));
    assert_eq!(rig.lib().playlist, ids(&["alder", "gorse", "hazel", "iris"]), "once, and no second add was sent");
    assert_eq!(rig.asked("/rest/updatePlaylist"), 3);
    rig.release(held, Release::Answer);
    rig.settle();
    assert_eq!((shown_offer_ids(&rig.ctl), ticked_offers(&rig.ctl)), (last, vec![]));
}

/// WIN-ADD-HELD-LATERS: ten rows, and "+" on the second, its add held until the limit has passed and "Not added" was said.
/// `taken`: the music server has done it, and only its answer is missing. Nexus names "reed" in that place from its second
/// answer on, or gives none (`answers`: false). Gives how often Nexus was asked, and the held add.
fn one_add_given_up(rig: &Rig, taken: bool, answers: bool) -> (RecommendedTest, Arc<std::sync::atomic::AtomicUsize>, usize) {
    let held = one_add_held(rig, taken, answers);
    the_add_given_up(rig);
    held
}

/// The limit passes for the add held: "Not added".
fn the_add_given_up(rig: &Rig) {
    rig.later(nexus_core::own_lists::EDIT_LIMIT_MS + 1_000);
    rig.ctl.edits_due();
    assert!(rig.toast().starts_with("Not added"), "{}", rig.toast());
}

/// `one_add_given_up` up to the limit: the add is held, and nothing said of it yet.
fn one_add_held(rig: &Rig, taken: bool, answers: bool) -> (RecommendedTest, Arc<std::sync::atomic::AtomicUsize>, usize) {
    use nexus_core::nexus::recommended::Answer as RecAnswer;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let asks = Arc::new(AtomicUsize::new(0));
    let asked = asks.clone();
    let rec = RecommendedTest::install(true, move |_, _| match asked.fetch_add(1, Ordering::SeqCst) {
        0 => Some(RecAnswer::Songs(ids(&TEN))),
        _ => answers.then(|| RecAnswer::Songs(ten_with(&[(1, "reed")]))),
    });
    rig.open(Route::Playlist("p".into()));
    rig.until("the ten drawn", |ctl| shown_offer_ids(ctl) == ids(&TEN));
    rig.hold("/rest/updatePlaylist", 1);
    rig.ctl.add_suggestion(1);
    let held = rig.held("/rest/updatePlaylist");
    if taken {
        rig.lib().playlist.push("gorse".into());
    }
    rig.settle();
    assert_eq!(asks.load(Ordering::SeqCst), 1, "as the page was opened");
    (rec, asks, held)
}

/// No reading of the playlist or the side bar is out, and none is owed: every answer is in and taken up.
fn readings_in(rig: &Rig) {
    rig.until("every reading in", |ctl| {
        let lists = ctl.own_lists.lists.borrow();
        [SIDEBAR, PLAYLIST].iter().all(|key| !lists.reading(key, ctl.list_now_ms()) && !lists.owed_now(key))
    });
}

/// The playlist on screen is read again by itself, as it is every so often. (Nothing is asked at a check while a reading
/// is out. After "Not added" there may be a second one: the side bar's answer, in before the playlist's, asks for it. In
/// the app the check is set again by each answer; here it is made once, when they are in.)
fn read_again(rig: &Rig) {
    readings_in(rig);
    rig.later(nexus_core::own_lists::LOOK_EVERY_MS + 1_000);
    rig.ctl.own_list_tick();
    assert!(rig.ctl.own_lists.lists.borrow().reading(PLAYLIST, rig.ctl.list_now_ms()), "asked for at the check");
    readings_in(rig);
    rig.settle();
}

/// WIN-ADD-HELD-LATERS (L1): a single add the music server did, its answer lost. At the limit the playlist is read again and
/// has the song: Nexus is asked once more, and the row gets its new song in place. There are never nine rows, and neither
/// later readings nor the add's answer, come at last, ask again.
#[test]
fn recommended_row_of_a_single_add_done_but_never_answered_gets_its_new_song_in_place() {
    use std::sync::atomic::Ordering;

    let rig = Rig::new(&[], &["alder"]);
    let _lib = library_of_thirteen();
    let (_rec, asks, held) = one_add_given_up(&rig, true, true);

    let last = ten_with(&[(1, "reed")]);
    rig.until("the second row has its new song", |ctl| {
        let rows = shown_offer_ids(ctl);
        assert_eq!(rows.len(), 10, "no row moves up: {rows:?}");
        rows == last
    });
    assert_eq!(asks.load(Ordering::SeqCst), 2);
    read_again(&rig);
    rig.release(held, Release::Answer);
    rig.settle();
    assert_eq!((shown_offer_ids(&rig.ctl), ticked_offers(&rig.ctl)), (last, vec![]));
    assert_eq!(rig.shown(), ids(&["alder", "gorse"]));
    assert_eq!(asks.load(Ordering::SeqCst), 2, "once for this ending");
}

/// WIN-ADD-HELD-LATERS (L1): the side bar's answer is in before the playlist's and counts the song, so the playlist is read
/// a second time, and that reading is still out when Nexus answers. The row gets its new song all the same, Nexus is not
/// asked for the second reading, and the playlist goes on being read at every check.
#[test]
fn recommended_row_of_an_add_found_done_gets_its_new_song_while_a_second_reading_is_out() {
    use std::sync::atomic::Ordering;

    let rig = Rig::new(&[], &["alder"]);
    let _lib = library_of_thirteen();
    let (_rec, asks, held) = one_add_held(&rig, true, true);
    rig.hold("/rest/getPlaylist", 2);
    the_add_given_up(&rig);
    let first = rig.held("/rest/getPlaylist");
    rig.until("the side bar counts two", |ctl| {
        ctl.playlists.borrow().iter().any(|listed| listed.id == "p" && listed.song_count == 2)
    });
    assert_eq!(asks.load(Ordering::SeqCst), 1, "the song is not seen in the playlist yet");

    rig.release(first, Release::Answer);
    let second = rig.held("/rest/getPlaylist");
    let last = ten_with(&[(1, "reed")]);
    rig.until("the second row has its new song", |ctl| {
        let rows = shown_offer_ids(ctl);
        assert_eq!(rows.len(), 10, "no row moves up: {rows:?}");
        rows == last
    });
    let before = rig.asked("/rest/getPlaylist");
    rig.later(nexus_core::own_lists::LOOK_EVERY_MS + 1_000);
    rig.ctl.own_list_tick();
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), before, "due again, but one at a time");

    rig.release(second, Release::Answer);
    read_again(&rig);
    rig.release(held, Release::Answer);
    rig.settle();
    assert_eq!((shown_offer_ids(&rig.ctl), ticked_offers(&rig.ctl)), (last, vec![]));
    assert_eq!(rig.shown(), ids(&["alder", "gorse"]));
    assert_eq!(asks.load(Ordering::SeqCst), 2, "once for this ending");
}

/// WIN-ADD-HELD-LATERS (L1): that one question without an answer: the row goes, as before, and Nexus is not asked again.
#[test]
fn recommended_is_asked_once_for_an_add_done_but_never_answered_though_it_has_no_answer() {
    use std::sync::atomic::Ordering;

    let rig = Rig::new(&[], &["alder"]);
    let _lib = library_of_thirteen();
    let (_rec, asks, held) = one_add_given_up(&rig, true, false);

    let nine: Vec<String> = ids(&TEN).into_iter().filter(|id| id != "gorse").collect();
    rig.until("the row gone", |ctl| shown_offer_ids(ctl) == nine);
    assert_eq!(asks.load(Ordering::SeqCst), 2, "asked once for this ending");
    read_again(&rig);
    read_again(&rig);
    rig.release(held, Release::Answer);
    rig.settle();
    assert_eq!(shown_offer_ids(&rig.ctl), nine);
    assert_eq!(asks.load(Ordering::SeqCst), 2, "and never again");
}

/// WIN-ADD-HELD-LATERS (L4): the music server does the add only after the limit, and says so. Until then the row has its +
/// again and Nexus is not asked; then it is asked once, and the row gets its new song in place.
#[test]
fn recommended_row_of_an_add_done_after_the_limit_gets_its_new_song_in_place() {
    use std::sync::atomic::Ordering;

    let rig = Rig::new(&[], &["alder"]);
    let _lib = library_of_thirteen();
    let (_rec, asks, held) = one_add_given_up(&rig, false, true);

    rig.settle();
    read_again(&rig);
    assert_eq!(rig.shown(), ids(&["alder"]));
    assert_eq!((shown_offer_ids(&rig.ctl), ticked_offers(&rig.ctl)), (ids(&TEN), vec![]), "its + again, where it stood");
    assert_eq!(asks.load(Ordering::SeqCst), 1, "nothing to ask for: the song is not in the playlist");

    rig.release(held, Release::Answer);
    let last = ten_with(&[(1, "reed")]);
    rig.until("the second row has its new song", |ctl| {
        let rows = shown_offer_ids(ctl);
        assert_eq!(rows.len(), 10, "no row moves up: {rows:?}");
        rows == last
    });
    rig.settle();
    assert_eq!((rig.shown(), rig.lib().playlist.clone()), (ids(&["alder", "gorse"]), ids(&["alder", "gorse"])), "once");
    assert_eq!(asks.load(Ordering::SeqCst), 2);
}

/// WIN-ADD-HELD-LATERS (L1): an add not done, and then pressed again and done, asks Nexus once, as any add does.
#[test]
fn recommended_is_asked_once_for_an_add_pressed_again_after_it_was_given_up() {
    use std::sync::atomic::Ordering;

    let rig = Rig::new(&[], &["alder"]);
    let _lib = library_of_thirteen();
    let (_rec, asks, held) = one_add_given_up(&rig, false, true);
    rig.release(held, Release::Refuse(0));
    rig.settle();
    assert_eq!(asks.load(Ordering::SeqCst), 1);

    rig.ctl.add_suggestion(1);
    let last = ten_with(&[(1, "reed")]);
    rig.until("the second row has its new song", |ctl| shown_offer_ids(ctl) == last);
    rig.settle();
    read_again(&rig);
    assert_eq!((rig.shown(), shown_offer_ids(&rig.ctl)), (ids(&["alder", "gorse"]), last));
    assert_eq!(asks.load(Ordering::SeqCst), 2);
}

/// WIN-ADD-HELD-LATERS (L2): an add answered, for which Nexus gave no new song, and the playlist read again while the next
/// add still looks at what the playlist holds: no row moves up under the person's hand.
#[test]
fn recommended_rows_do_not_move_up_by_a_reading_while_another_add_looks_at_the_playlist() {
    use nexus_core::nexus::recommended::Answer as RecAnswer;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    let _lib = library_of_thirteen();
    let asks = Arc::new(AtomicUsize::new(0));
    let (no_answer, wait) = std::sync::mpsc::channel::<()>();
    let _rec = {
        let (asks, wait) = (asks.clone(), Mutex::new(wait));
        RecommendedTest::install(true, move |_, _| match asks.fetch_add(1, Ordering::SeqCst) {
            0 => Some(RecAnswer::Songs(ids(&TEN))),
            1 => {
                let _ = wait.lock().unwrap().recv_timeout(Duration::from_secs(10));
                None
            }
            _ => Some(RecAnswer::Songs(ten_with(&[(1, "reed"), (2, "poppy")]))),
        })
    };
    rig.open(Route::Playlist("p".into()));
    rig.until("the ten drawn", |ctl| shown_offer_ids(ctl) == ids(&TEN));

    // The first add is done; the reading after it, and then the second add's look, are held.
    rig.hold("/rest/updatePlaylist", 1);
    ctl.add_suggestion(1);
    let write = rig.held("/rest/updatePlaylist");
    rig.hold("/rest/getPlaylist", 2);
    rig.release(write, Release::Answer);
    let reading = rig.held("/rest/getPlaylist");
    ctl.add_suggestion(2);
    rig.until("the second add's look held", |_| rig.waiting("/rest/getPlaylist") == 2);
    no_answer.send(()).unwrap();
    rig.until("Nexus has no answer", |ctl| {
        asks.load(Ordering::SeqCst) == 2 && ctl.own_lists.recommended_in_flight.borrow().is_none()
    });
    assert_eq!((shown_offer_ids(ctl), ticked_offers(ctl)), (ids(&TEN), vec![1, 2]));

    rig.release(reading, Release::Answer);
    rig.until("the reading in", |ctl| !ctl.own_lists.lists.borrow().reading(PLAYLIST, ctl.list_now_ms()));
    rig.settle();
    assert_eq!((shown_offer_ids(ctl), ticked_offers(ctl)), (ids(&TEN), vec![1, 2]), "no row moves while the second add is on its way");

    let look = rig.held("/rest/getPlaylist");
    rig.release(look, Release::Answer);
    let last = ten_with(&[(1, "reed"), (2, "poppy")]);
    rig.until("both rows have their new songs", |ctl| shown_offer_ids(ctl) == last);
    rig.settle();
    assert_eq!((shown_offer_ids(ctl), ticked_offers(ctl)), (last, vec![]));
}

/// WIN-RECOMMENDED-FROM-SERVER (round 2 MUST 2): a failed or timed-out "+" must clear the row's
/// tick on screen and in the kept copy, stay unticked after Ctrl+R, and let a second "+" add it.
#[test]
fn recommended_failed_add_clears_tick_and_allows_retry() {
    use nexus_core::nexus::recommended::Answer as RecAnswer;

    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    let _lib = LibraryGuard::set(vec![song("fern"), song("gorse")]);
    let _rec = RecommendedTest::install(true, |_, _| Some(RecAnswer::Songs(ids(&["fern", "gorse"]))));

    rig.open(Route::Playlist("p".into()));
    rig.until("initial rows drawn", |ctl| shown_offer_ids(ctl) == ids(&["fern", "gorse"]));

    // 1. Refuse `/rest/updatePlaylist` (`not_added` path): tick clears on screen and in cache,
    // and stays cleared after Ctrl+R.
    rig.lib().refuse.insert("/rest/updatePlaylist".into(), 0);
    ctl.add_suggestion(0);
    rig.until("not added toast shown", |_| rig.toast().starts_with("Not added"));
    rig.settle();
    assert_eq!(rig.shown(), ids(&["alder"]));
    assert_eq!(shown_offer_ids(ctl), ids(&["fern", "gorse"]));
    assert!(
        !ctl.ui.global::<ui::View>().get_offers().row_data(0).unwrap().requested,
        "failed add must clear the tick on screen"
    );
    assert!(
        !ctl.cache.borrow().get(PLAYLIST).unwrap().1.offers[0].requested,
        "failed add must clear the tick in the kept copy"
    );

    ctl.refresh();
    rig.settle();
    assert!(
        !ctl.ui.global::<ui::View>().get_offers().row_data(0).unwrap().requested,
        "tick must stay cleared after Ctrl+R"
    );

    // 2. Time out the initial playlist check in `add_to_playlist` (`at_limit` path): tick clears.
    rig.lib().refuse.remove("/rest/updatePlaylist");
    rig.hold("/rest/getPlaylist", 1);
    ctl.add_suggestion(0);
    let check = rig.held("/rest/getPlaylist");
    assert!(ctl.ui.global::<ui::View>().get_offers().row_data(0).unwrap().requested);
    rig.later(nexus_core::own_lists::EDIT_LIMIT_MS + 1_000);
    ctl.edits_due();
    assert!(
        !ctl.ui.global::<ui::View>().get_offers().row_data(0).unwrap().requested,
        "timed-out add must clear the tick on screen"
    );
    assert!(
        !ctl.cache.borrow().get(PLAYLIST).unwrap().1.offers[0].requested,
        "timed-out add must clear the tick in the kept copy"
    );
    rig.release(check, Release::Answer);
    rig.settle();

    // 3. Server works again: a second "+" adds the song.
    ctl.add_suggestion(0);
    rig.until("second press adds fern", |_| rig.lib().playlist == ids(&["alder", "fern"]));
}

/// WIN-ADD-NO-REASK: while an add to an open playlist waits for the server (even when the page
/// is already due for a periodic check), ticks ask nothing for the playlist; once the add ends
/// (by answering or by hitting the 20 s limit) the playlist is read once; three quick adds
/// settle cleanly with one read at the end.
#[test]
fn win_add_no_reask_waits_while_add_is_in_flight_and_reads_once_when_it_ends_or_times_out() {
    use nexus_core::own_lists::{EDIT_LIMIT_MS, LOOK_EVERY_MS};

    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    let key = "playlist:p";
    rig.open_read(Route::Playlist("p".into()), &["alder"]);
    ctl.reload_playlists();
    rig.until("side bar loaded", |_| ctl.playlists.borrow().len() == 1);

    // Part A: add waits while page is due for a check -> 0 playlist reads during ticks, then
    // exactly 1 when the add answers.
    rig.later(LOOK_EVERY_MS - 1_000);
    rig.hold("/rest/updatePlaylist", 1);
    ctl.add_to_playlist("p".into(), vec![song("birch")]);
    let write1 = rig.held("/rest/updatePlaylist");
    rig.later(1_500);
    let pl_before_a = rig.asked("/rest/getPlaylist");
    let sb_before_a = rig.asked("/rest/getPlaylists");
    for _ in 0..5 {
        rig.later(300);
        ctl.own_list_tick();
        rig.settle();
    }
    assert_eq!(rig.asked("/rest/getPlaylist"), pl_before_a, "Part A: no playlist reads while add waits");
    assert_eq!(rig.asked("/rest/getPlaylists"), sb_before_a, "Part A: no sidebar reads while add waits");

    rig.release(write1, Release::Answer);
    rig.until("Part A settled and read once", |ctl| {
        ctl.own_lists.lists.borrow().in_flight(key) == 0
            && !ctl.own_lists.lists.borrow().reading(key, ctl.list_now_ms())
            && rig.asked("/rest/getPlaylist") >= pl_before_a + 1
    });
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), pl_before_a + 1, "Part A: exactly one playlist read on settlement");
    assert_eq!(rig.shown(), ids(&["alder", "birch"]));

    // Part B: add that never answers (hits EDIT_LIMIT_MS) -> 0 playlist reads while waiting,
    // then exactly 1 when the limit ends it.
    rig.later(LOOK_EVERY_MS - 1_000);
    rig.hold("/rest/updatePlaylist", 1);
    ctl.add_to_playlist("p".into(), vec![song("cedar")]);
    let write2 = rig.held("/rest/updatePlaylist");
    rig.later(1_500);
    let pl_before_b = rig.asked("/rest/getPlaylist");
    let sb_before_b = rig.asked("/rest/getPlaylists");
    for _ in 0..5 {
        rig.later(300);
        ctl.own_list_tick();
        rig.settle();
    }
    assert_eq!(rig.asked("/rest/getPlaylist"), pl_before_b, "Part B: no playlist reads while unanswered add waits");
    assert_eq!(rig.asked("/rest/getPlaylists"), sb_before_b, "Part B: no sidebar reads while unanswered add waits");

    rig.later(EDIT_LIMIT_MS);
    ctl.edits_due();
    rig.until("Part B timeout read once", |ctl| {
        rig.toast().contains("Not added to")
            && ctl.own_lists.lists.borrow().in_flight(key) == 0
            && !ctl.own_lists.lists.borrow().reading(key, ctl.list_now_ms())
            && rig.asked("/rest/getPlaylist") >= pl_before_b + 1
    });
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), pl_before_b + 1, "Part B: exactly one playlist read at timeout");
    assert_eq!(rig.shown(), ids(&["alder", "birch"]));

    // Clean up held write2 (late failure triggers a late truth-read; wait by count so it cannot
    // spill into Part C on a busy machine).
    rig.release(write2, Release::Garbage);
    rig.until("Part B late truth-read settled", |ctl| {
        rig.asked("/rest/getPlaylist") == pl_before_b + 2
            && !ctl.own_lists.lists.borrow().reading(key, ctl.list_now_ms())
    });

    // Part C: three quick adds on one page -> 0 playlist reads until the third settles, then
    // exactly 1 read and all three songs present.
    rig.hold("/rest/updatePlaylist", 3);
    ctl.add_to_playlist("p".into(), vec![song("dogwood")]);
    rig.until("quick add 1 held", |_| rig.waiting("/rest/updatePlaylist") == 1);
    ctl.add_to_playlist("p".into(), vec![song("elm")]);
    rig.until("quick add 2 held", |_| rig.waiting("/rest/updatePlaylist") == 2);
    ctl.add_to_playlist("p".into(), vec![song("fir")]);
    rig.until("quick add 3 held", |_| rig.waiting("/rest/updatePlaylist") == 3);
    let writes: Vec<usize> = rig
        .lib()
        .held
        .iter()
        .enumerate()
        .filter(|(_, held)| held.path == "/rest/updatePlaylist" && held.release.is_none())
        .map(|(index, _)| index)
        .collect();
    assert_eq!(writes.len(), 3);

    let pl_before_c = rig.asked("/rest/getPlaylist");
    rig.release(writes[0], Release::Answer);
    rig.until("quick add 1 settled", |ctl| ctl.own_lists.lists.borrow().in_flight(key) == 2);
    rig.later(300);
    ctl.own_list_tick();
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), pl_before_c, "Part C: no read while adds 2 and 3 still wait");

    rig.release(writes[1], Release::Answer);
    rig.until("quick add 2 settled", |ctl| ctl.own_lists.lists.borrow().in_flight(key) == 1);
    rig.later(300);
    ctl.own_list_tick();
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), pl_before_c, "Part C: no read while add 3 still waits");

    rig.release(writes[2], Release::Answer);
    rig.until("Part C all three adds settled and read once", |ctl| {
        ctl.own_lists.lists.borrow().in_flight(key) == 0
            && !ctl.own_lists.lists.borrow().reading(key, ctl.list_now_ms())
            && rig.asked("/rest/getPlaylist") >= pl_before_c + 1
    });
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylist"), pl_before_c + 1, "Part C: exactly one playlist read after all three settle");
    assert_eq!(rig.shown(), ids(&["alder", "birch", "dogwood", "elm", "fir"]));
}

/// WIN-ADD-NO-REASK (SHOULD 1): when a Ctrl+R is owed for the side bar while it is backed off
/// after an earlier failure, settling an own sidebar change still asks at once as `Forced`.
#[test]
fn win_add_no_reask_sidebar_changed_honors_owed_ctrl_r_past_backoff() {
    use nexus_core::own_lists::SIDEBAR;

    let rig = Rig::new(&[], &["alder"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder"]);
    ctl.reload_playlists();
    rig.until("side bar loaded", |_| ctl.playlists.borrow().len() == 1);

    // Put SIDEBAR into 30 s back-off after a failed periodic read.
    rig.later(31_000);
    rig.hold("/rest/getPlaylists", 1);
    ctl.own_list_tick();
    let failed = rig.held("/rest/getPlaylists");
    rig.release(failed, Release::Garbage);
    rig.until("sidebar failed into back-off", |ctl| {
        !ctl.own_lists.lists.borrow().reading(SIDEBAR, ctl.list_now_ms())
    });

    // Ctrl+R #1 starts a read past the back-off; Ctrl+R #2 while it is out marks `forced_owed`.
    rig.hold("/rest/getPlaylists", 1);
    ctl.reload_playlists();
    let first_forced = rig.held("/rest/getPlaylists");
    ctl.reload_playlists();

    // An own change begins before Ctrl+R #1 answers, so Ctrl+R #1 is passed over and back-off
    // stays in place with `forced_owed` still set.
    ctl.sidebar_changing();
    rig.release(first_forced, Release::Answer);
    rig.until("first forced read passed over", |ctl| {
        !ctl.own_lists.lists.borrow().reading(SIDEBAR, ctl.list_now_ms())
    });

    // Settling the own change must ask immediately as `Forced` despite the back-off.
    let sb_before = rig.asked("/rest/getPlaylists");
    ctl.sidebar_changed();
    rig.until("owed Ctrl+R asked immediately on sidebar_changed", |_| {
        rig.asked("/rest/getPlaylists") == sb_before + 1
    });
    rig.settle();
    assert_eq!(rig.asked("/rest/getPlaylists"), sb_before + 1);
}
