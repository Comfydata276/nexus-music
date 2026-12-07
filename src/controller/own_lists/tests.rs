//! C59 on Windows: Liked songs and a playlist kept up to date on screen, against a stand-in
//! music server whose answers can be held and let go one by one. Each surface ends in one of
//! the app's own functions, and these call those: the player bar, the mini player and the
//! taskbar's LIKE call `toggle_current_star`; a row's heart `toggle_song_star`; a menu
//! `open_track_menu` or `open_menu` and then `menu_activated`; Ctrl+R `refresh`; the window
//! coming to the front `came_to_front`; the check's timer `own_list_tick`; hover `prefetch`.
//!
//! The closing round's tests (named `c59_closing_…`) hold and release the real callbacks in the
//! orders the reader named; each fails on 3871d3b.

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
    name: String,
    deleted: bool,
    /// Requests by path ("/rest/getStarred2"), counted.
    asked: HashMap<String, usize>,
    /// The next requests to these paths are held (how many; `usize::MAX`: all, until stopped).
    hold: HashMap<String, usize>,
    held: Vec<Held>,
    /// Every request to these paths is refused with this code, until taken out.
    refuse: HashMap<String, i64>,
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
        let id = params(query, "id").first().copied().unwrap_or_default();
        Some(match path {
            "/rest/getStarred2" => {
                let liked = if other { &self.other_liked } else { &self.liked };
                Reply::Ok(format!(r#""starred2":{{"song":[{}]}}"#, entries(liked, true)))
            }
            "/rest/getPlaylist" if self.deleted => Reply::Fail(70),
            "/rest/getPlaylist" => Reply::Ok(format!(
                r#""playlist":{{"id":"p","name":"{}","songCount":{},"entry":[{}]}}"#,
                self.name, self.playlist.len(), entries(&self.playlist, false)
            )),
            "/rest/getPlaylists" if self.deleted => Reply::Ok(r#""playlists":{"playlist":[]}"#.into()),
            "/rest/getPlaylists" => Reply::Ok(format!(
                r#""playlists":{{"playlist":[{{"id":"p","name":"{}","songCount":{}}}]}}"#, self.name, self.playlist.len()
            )),
            "/rest/getSong" => {
                let liked = self.liked.iter().any(|liked| liked == id);
                Reply::Ok(format!(r#""song":{}"#, entries(&[id.to_string()], liked)))
            }
            "/rest/getSimilarSongs2" => Reply::Ok(r#""similarSongs2":{"song":[]}"#.into()),
            "/rest/ping" => Reply::Ok(String::new()),
            _ => return None,
        })
    }

    /// A write, carried out now.
    fn write(&mut self, path: &str, query: &str) -> Reply {
        let id = params(query, "id").first().copied().unwrap_or_default().to_string();
        match path {
            "/rest/star" => {
                if !self.liked.contains(&id) {
                    self.liked.insert(0, id);
                }
            }
            "/rest/unstar" => self.liked.retain(|liked| *liked != id),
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
                self.playlist.extend(params(query, "songIdToAdd").iter().map(|id| id.to_string()));
            }
            "/rest/createPlaylist" if !params(query, "playlistId").is_empty() => {
                self.playlist = params(query, "songId").iter().map(|id| id.to_string()).collect();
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
                    let reply = reading.unwrap_or_else(|| library.write(path, query));
                    drop(library);
                    answer(stream, reply);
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
        }
    }

    /// Runs what is handed back for a moment, to see that nothing more comes.
    fn settle(&self) {
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline {
            if let Ok(job) = self.event_loop.jobs.recv_timeout(Duration::from_millis(10)) {
                job();
            }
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
    menu(Target::Song { song: song("dogwood"), playlist: None, upcoming: None }, "star");
    check("a song's menu (add)", &["dogwood", "birch", "alder"]);
    menu(Target::Song { song: song("dogwood"), playlist: None, upcoming: None }, "unstar");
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
    rig.hold("/rest/star", 1);
    ctl.toggle_song_star(&song("birch"));
    let like = rig.held("/rest/star");
    assert_eq!(rig.shown(), ids(&["birch", "alder"]));
    let reads = rig.asked("/rest/getStarred2");
    rig.later(31_000);
    ctl.own_list_tick();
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
    rig.open(Route::Liked);
    assert!(!ctl.ui.global::<ui::View>().get_loading(), "a blank panel while a large copy is read");
    assert_eq!(rig.shown(), want);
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
    rig.settle();
    assert_eq!(rig.on_disk(LIKED), Some(ids(&["oak"])));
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

/// A4 (MUST 4, the reader's order): hover a playlist with no kept copy, its reading ahead
/// stalls on its suggestions; open it, remove a song, let the newer reading in; then the
/// reading ahead finishes. Memory and disk keep the newer list. On 3871d3b the reading ahead
/// wrote the old list over both.
#[test]
fn c59_closing_a_reading_ahead_of_a_click_never_overwrites_a_newer_copy() {
    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    rig.hold("/rest/getSimilarSongs2", usize::MAX);
    ctl.prefetch(Route::Playlist("p".into()));
    rig.held("/rest/getSimilarSongs2");
    rig.open(Route::Playlist("p".into()));
    rig.until("the playlist drawn", |_| rig.shown() == ids(&["alder", "birch"]));
    ctl.open_track_menu(rig.row_of("birch"), 0., 0.);
    ctl.menu_activated("remove-playlist");
    rig.until("removed on the server", |_| rig.lib().playlist == ids(&["alder"]));
    rig.until("the newer list kept", |_| rig.kept(PLAYLIST) == Some(ids(&["alder"])));
    rig.stop("/rest/getSimilarSongs2");
    rig.release_all("/rest/getSimilarSongs2", Release::Answer);
    rig.settle();
    rig.settle();
    assert_eq!(rig.kept(PLAYLIST), Some(ids(&["alder"])), "memory: the old list written over the newer");
    assert_eq!(rig.on_disk(PLAYLIST), Some(ids(&["alder"])), "disk: the old list written over the newer");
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

/// A4 (SHOULD 2): a list grown past what is kept on disk (3 MiB) takes its old copy off the
/// disk, rather than leave a list older than the one known; opened again after a restart it
/// is read from the server. On 3871d3b the old copy stayed.
#[test]
fn c59_closing_a_list_grown_past_the_size_kept_leaves_no_old_copy_on_disk() {
    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch"]);
    rig.until("the copy on disk", |_| rig.on_disk(PLAYLIST) == Some(ids(&["alder", "birch"])));
    let many: Vec<String> = (0..20_000).map(|n| format!("track{n:05}")).collect();
    rig.lib().playlist = many.clone();
    rig.later(31_000);
    ctl.own_list_tick();
    rig.until("the long list read", |_| rig.shown().len() == many.len());
    rig.settle();
    rig.settle();
    assert_eq!(rig.on_disk(PLAYLIST), None, "an old copy left on disk");
    assert_eq!(rig.kept(PLAYLIST).map(|kept| kept.len()), Some(many.len()), "kept in memory");
}
