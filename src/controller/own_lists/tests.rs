//! C59 on Windows: Liked songs and a playlist kept up to date on screen, against a stand-in
//! music server. Each like surface ends in one of the app's own functions; these call those
//! (the player bar, the mini player and the taskbar's LIKE all call `toggle_current_star`; a
//! row's heart calls `toggle_song_star` with the row's song; the menus go through
//! `menu_activated`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::*;
use crate::actions::Target;
use crate::subsonic::{Client, fake};

/// The stand-in music server's lists, as another device would change them.
#[derive(Default)]
struct Library {
    liked: Vec<&'static str>,
    playlist: Vec<&'static str>,
    /// Requests by path ("/rest/getStarred2"), counted.
    asked: HashMap<String, usize>,
    /// Likes are answered only once this is false (a like on its way).
    hold_likes: bool,
}

fn title(id: &str) -> String {
    let mut title = id.to_string();
    title[..1].make_ascii_uppercase();
    title
}

/// Songs as the server lists them; `liked` ones carry the date they were liked.
fn entries(ids: &[&str], liked: bool) -> String {
    let starred = if liked { r#","starred":"2026-12-01T09:00:00Z""# } else { "" };
    ids.iter().map(|id| format!(r#"{{"id":"{id}","title":"{}","artist":"Wren"{starred}}}"#, title(id))).collect::<Vec<_>>().join(",")
}

struct Rig {
    ctl: Rc<Controller>,
    event_loop: crate::controller::test_loop::Loop,
    library: Arc<Mutex<Library>>,
    folder: std::path::PathBuf,
}

impl Rig {
    fn new(liked: &[&'static str], playlist: &[&'static str]) -> Self {
        let folder = std::env::temp_dir().join(crate::config::temp_for(Path::new("nexus-c59-lists")));
        let paths = crate::config::Paths::in_dir(&folder);
        let event_loop = crate::controller::test_loop::take();
        let ctl = Controller::test_window(paths);
        let library = Arc::new(Mutex::new(Library { liked: liked.to_vec(), playlist: playlist.to_vec(), ..Default::default() }));
        let served = library.clone();
        let address = fake::server(move |target, _, stream| {
            let (path, query) = target.split_once('?').unwrap_or((target, ""));
            let id = query.split('&').find_map(|pair| pair.strip_prefix("id=")).unwrap_or_default().to_string();
            loop {
                let mut library = served.lock().unwrap();
                if matches!(path, "/rest/star" | "/rest/unstar") && library.hold_likes {
                    drop(library);
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                *library.asked.entry(path.to_string()).or_default() += 1;
                let fields = match path {
                    "/rest/getStarred2" => format!(r#""starred2":{{"song":[{}]}}"#, entries(&library.liked, true)),
                    "/rest/getPlaylist" => format!(r#""playlist":{{"id":"p","name":"Porch","songCount":{},"entry":[{}]}}"#,
                        library.playlist.len(), entries(&library.playlist, false)),
                    "/rest/getPlaylists" => r#""playlists":{"playlist":[{"id":"p","name":"Porch","songCount":1}]}"#.into(),
                    "/rest/star" => {
                        let id: &'static str = Box::leak(id.into_boxed_str());
                        if !library.liked.contains(&id) {
                            library.liked.insert(0, id);
                        }
                        String::new()
                    }
                    "/rest/unstar" => {
                        library.liked.retain(|liked| *liked != id);
                        String::new()
                    }
                    _ => String::new(),
                };
                drop(library);
                fake::ok(stream, &fields);
                break;
            }
        });
        ctl.set_test_client(Client::new(&address, "fixture", "fixture"));
        ctl.ui.show().unwrap();
        Self { ctl, event_loop, library, folder }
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

    fn shown(&self) -> Vec<String> {
        self.ctl.page.borrow().songs.iter().map(|song| song.id.clone()).collect()
    }

    fn kept(&self, key: &str) -> Option<Vec<String>> {
        self.ctl.cache.borrow().get(key).map(|(_, page)| page.songs.iter().map(|song| song.id.clone()).collect())
    }

    fn on_disk(&self, key: &str) -> Option<Vec<String>> {
        let (_, page) = read_page(&self.ctl.pages_dir()?.join(file_name(key)))?;
        Some(page.songs.iter().map(|song| song.id.clone()).collect())
    }

    fn asked(&self, path: &str) -> usize {
        self.library.lock().unwrap().asked.get(path).copied().unwrap_or(0)
    }

    fn open(&self, route: Route) {
        self.ctl.navigate(route);
    }

    /// Opens `route` and waits for its reading to be drawn.
    fn open_read(&self, route: Route, ids: &[&str]) {
        self.open(route);
        self.until("the page read", |_| self.shown() == ids && !self.ctl.ui.global::<ui::View>().get_loading());
    }

    /// Moves the lists' clock (and the age of every kept page) on by `ms`.
    fn later(&self, ms: u64) {
        self.ctl.own_lists.shift_ms.set(self.ctl.own_lists.shift_ms.get() + ms);
        for (at, _) in self.ctl.cache.borrow_mut().values_mut() {
            *at = at.checked_sub(Duration::from_millis(ms)).unwrap_or(*at);
        }
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        // What is still under way finishes here, not in the next test's window.
        self.library.lock().unwrap().hold_likes = false;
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

/// Rule 1: a like or unlike made here shows in Liked songs at once, from every surface:
/// on screen, in the copy kept in memory, and in the one on disk. (Before C59 a like never
/// went into the open page, and either one dropped the kept copy.)
#[test]
fn c59_a_like_or_unlike_from_every_surface_shows_in_liked_songs_at_once() {
    let rig = Rig::new(&["alder", "birch"], &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &["alder", "birch"]);
    let check = |surface: &str, want: &[&str]| {
        assert_eq!(rig.shown(), ids(want), "{surface}: on screen at once");
        assert_eq!(rig.kept(own_lists_key()), Some(ids(want)), "{surface}: the copy kept in memory");
        rig.until(&format!("{surface}: the copy on disk"), |_| rig.on_disk(own_lists_key()) == Some(ids(want)));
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

    // What the server was sent agrees with what is shown.
    rig.until("the server has every change", |_| rig.library.lock().unwrap().liked == ["birch", "alder"]);
}

fn own_lists_key() -> &'static str {
    LIKED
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
    rig.until("the like reached the server", |_| rig.library.lock().unwrap().liked.contains(&"cedar"));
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
    assert_eq!(rig.library.lock().unwrap().liked, ["cedar", "alder", "birch"], "nothing sent offline");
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
    rig.library.lock().unwrap().liked.insert(0, "zelkova");
    rig.later(25_000);
    ctl.own_list_tick();
    rig.settle();
    assert_eq!(reads(), before, "under 30 s since the last reading: not asked");
    rig.later(5_000);
    ctl.own_list_tick();
    rig.until("the other device's like, within 30 s", |_| rig.shown() == ids(&["zelkova", "alder", "birch"]));
    assert_eq!(reads(), before + 1);

    // Hidden: nothing, however long.
    rig.library.lock().unwrap().liked.insert(0, "yew");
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
/// server, taking its answer in (no blank, the row at the top of the view kept). Before
/// C59, a copy under 30 s old was shown and nothing asked.
#[test]
fn c59_a_playlist_opened_again_shows_the_kept_copy_and_takes_in_the_servers_answer() {
    let rig = Rig::new(&[], &["alder", "birch"]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Playlist("p".into()), &["alder", "birch"]);
    rig.open(Route::Settings);
    rig.library.lock().unwrap().playlist.insert(0, "cedar");
    rig.later(6_000);
    let reads = rig.asked("/rest/getPlaylist");
    rig.open(Route::Playlist("p".into()));
    assert!(!ctl.ui.global::<ui::View>().get_loading(), "the kept copy at once");
    assert_eq!(rig.shown(), ids(&["alder", "birch"]));
    rig.until("the server's answer taken in", |_| rig.shown() == ids(&["cedar", "alder", "birch"]));
    assert_eq!(rig.asked("/rest/getPlaylist"), reads + 1);
    // Straight back in again, under 5 s: the kept copy, not asked again.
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
    rig.library.lock().unwrap().hold_likes = true;
    ctl.toggle_song_star(&song("birch"));
    assert_eq!(rig.shown(), ids(&["birch", "alder"]));
    let reads = rig.asked("/rest/getStarred2");
    rig.later(31_000);
    ctl.own_list_tick();
    rig.until("the reading answered", |_| rig.asked("/rest/getStarred2") == reads + 1);
    rig.settle();
    assert_eq!(rig.shown(), ids(&["birch", "alder"]), "a reading without the like was not taken");
    rig.library.lock().unwrap().hold_likes = false;
    rig.until("the like answered", |_| rig.library.lock().unwrap().liked == ["birch", "alder"]);
    rig.settle();
    ctl.own_list_tick();
    rig.until("asked again at the next check", |_| rig.asked("/rest/getStarred2") == reads + 2);
    rig.settle();
    assert_eq!(rig.shown(), ids(&["birch", "alder"]));
}

/// Many likes and unlikes in a row: the copy on disk ends as the last one left it (the pool
/// that writes it runs the newest job first, so an older copy must not be written after).
#[test]
fn c59_quick_likes_leave_the_copy_on_disk_as_the_last_one_left_it() {
    let rig = Rig::new(&["alder"], &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &["alder"]);
    let mut want = vec!["alder"];
    for round in 0..12 {
        for id in ["birch", "cedar", "dogwood"] {
            let liked = want.contains(&id);
            let row = if liked { Song { starred: Some("2026-12-01T09:00:00Z".into()), ..song(id) } } else { song(id) };
            ctl.toggle_song_star(&row);
            if liked { want.retain(|other| *other != id) } else { want.insert(0, id) }
            assert_eq!(rig.shown(), ids(&want), "round {round}, {id}");
        }
    }
    rig.until("the copy on disk as the last change left it", |_| rig.on_disk(LIKED) == Some(ids(&want)));
    rig.settle();
    assert_eq!(rig.on_disk(LIKED), Some(ids(&want)), "an older copy written after");
}

/// A large Liked songs (over 256 KB on disk) not in memory: likes made while it is read are
/// put into it in order once it is in, on disk too, and opening it shows them.
#[test]
fn c59_likes_made_while_a_large_liked_songs_is_read_all_go_into_it() {
    let many: Vec<&'static str> = (0..3000).map(|n| &*Box::leak(format!("song{n:04}").into_boxed_str())).collect();
    let rig = Rig::new(&many, &[]);
    let ctl = &rig.ctl;
    rig.open_read(Route::Liked, &many);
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
    let mut want = vec!["bramble", "aspen"];
    want.extend(many.iter().skip(1));
    rig.until("in memory with every like", |_| rig.kept(LIKED) == Some(ids(&want)));
    rig.until("on disk with every like", |_| rig.on_disk(LIKED) == Some(ids(&want)));
    rig.open(Route::Liked);
    rig.until("opened with every like", |_| rig.shown().first().map(String::as_str) == Some("bramble"));
    assert_eq!(rig.shown(), ids(&want));
}

/// Rule 5: Ctrl+R still reads the page again at once, whatever its age.
#[test]
fn c59_ctrl_r_still_reads_the_list_again() {
    let rig = Rig::new(&["alder"], &[]);
    rig.open_read(Route::Liked, &["alder"]);
    rig.library.lock().unwrap().liked.insert(0, "birch");
    rig.ctl.refresh();
    rig.until("Ctrl+R", |_| rig.shown() == ids(&["birch", "alder"]));
}
