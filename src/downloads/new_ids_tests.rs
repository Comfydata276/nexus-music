//! What the downloads do when the music server gives their files other ids (`new_ids`): a stand-in
//! server whose library, lists and files a test changes.

use super::*;
use crate::controller::test_loop;
use slint::Model;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const LIST: &str = "ferry";
const FLOW: &str = "flow:6f0d2f2e";
/// An untagged song, and what it is once matched; the copies of one recording on three albums.
const UNTAGGED: &str = "song:name:low-tide";
const PLAIN: &str = "song:recording:low";
const FOUR: &str = "album-song:4:recording:low";
const NINE: &str = "album-song:9:recording:low";

/// The file of `size` bytes, as song `id`.
fn song(id: &str, size: u64) -> Song {
    Song {
        id: id.into(), title: "Low tide".into(), artist: "Salt".into(), album: format!("Album of {size}"), album_id: format!("album:{size}"),
        track: 3, duration: 200, suffix: "flac".into(), size, ..Default::default()
    }
}

#[derive(Default)]
struct Server {
    library: Vec<Song>,
    /// When it last changed.
    changed: u64,
    scanning: bool,
    /// Songs come in all the time: each time it is asked, it has one more by its count.
    growing: bool,
    more: usize,
    /// Once the library has been read, it doesn't say how it is any more.
    mute: bool,
    muted: bool,
    lists: HashMap<&'static str, Vec<Song>>,
    /// What is sent for an id that has another file than the library says: its kind and its bytes.
    sends: HashMap<&'static str, (&'static str, usize)>,
    /// No song is sent while this holds.
    hold: bool,
    /// Nor is the library.
    hold_library: bool,
    /// Nor when it last changed: what is said once it is, is as it was when it was asked.
    hold_changed: bool,
    /// How often that was asked.
    looks: usize,
    streams: Vec<String>,
    /// How often the whole library was read.
    reads: usize,
}

struct Rig {
    dir: PathBuf,
    address: String,
    server: Arc<Mutex<Server>>,
    events: test_loop::Loop,
}

impl Drop for Rig {
    fn drop(&mut self) {
        crate::search::set_current(None);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Rig {
    fn new(name: &str) -> Rig {
        let events = test_loop::take();
        crate::search::set_current(None);
        let dir = std::env::temp_dir().join(crate::config::temp_for(Path::new(name)));
        let server: Arc<Mutex<Server>> = Arc::default();
        let served = server.clone();
        let address = crate::subsonic::fake::server(move |target, _, stream| {
            use crate::subsonic::fake::ok;
            let (path, query) = target.split_once('?').unwrap_or((target, ""));
            let of = |name: &str| query.split('&').find_map(|part| part.strip_prefix(name)?.strip_prefix('=')).unwrap_or_default().replace("%3A", ":");
            let rows = |songs: &[Song]| serde_json::to_string(songs).unwrap();
            let mut server = served.lock().unwrap();
            match path {
                "/rest/getScanStatus" if server.muted => crate::subsonic::fake::failed(stream, 0),
                "/rest/getScanStatus" => {
                    if server.growing { server.more += 1; }
                    ok(stream, &format!(r#""scanStatus":{{"scanning":{},"count":{}}}"#, server.scanning, server.library.len() + server.more));
                }
                "/rest/getIndexes" => {
                    server.looks += 1;
                    let changed = server.changed;
                    while server.hold_changed {
                        drop(server);
                        std::thread::sleep(Duration::from_millis(5));
                        server = served.lock().unwrap();
                    }
                    ok(stream, &format!(r#""indexes":{{"lastModified":{changed}}}"#));
                }
                "/rest/search3" => {
                    let first = of("songOffset") == "0";
                    if first { server.reads += 1; }
                    while server.hold_library {
                        drop(server);
                        std::thread::sleep(Duration::from_millis(5));
                        server = served.lock().unwrap();
                    }
                    server.muted = server.mute;
                    ok(stream, &format!(r#""searchResult3":{{"song":{}}}"#, rows(if first { &server.library[..] } else { &[] })));
                }
                "/rest/getPlaylist" => {
                    let id = of("id");
                    let songs = server.lists.get(id.as_str()).map_or(&[][..], Vec::as_slice);
                    ok(stream, &format!(r#""playlist":{{"id":"{id}","entry":{}}}"#, rows(songs)));
                }
                "/rest/stream" => {
                    let id = of("id");
                    server.streams.push(id.clone());
                    let size = server.library.iter().find(|song| song.id == id).map_or(5, |song| song.size as usize);
                    let (kind, size) = server.sends.get(id.as_str()).copied().unwrap_or(("audio/flac", size));
                    while server.hold {
                        drop(server);
                        std::thread::sleep(Duration::from_millis(5));
                        server = served.lock().unwrap();
                    }
                    drop(server);
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n");
                    let _ = stream.write_all(&vec![b'0' + size as u8; size]);
                }
                _ => ok(stream, ""),
            }
        });
        Rig { dir, address, server, events }
    }

    /// The library as it is from now on. (Songs that get other ids are as many as before.)
    fn holds(&self, songs: &[Song]) {
        let mut server = self.server.lock().unwrap();
        server.library = songs.to_vec();
        server.changed += 1;
    }

    fn lists(&self, list: &'static str, songs: &[Song]) {
        self.server.lock().unwrap().lists.insert(list, songs.to_vec());
    }

    fn hold(&self, hold: bool) {
        self.server.lock().unwrap().hold = hold;
    }

    fn streams(&self) -> Vec<String> {
        self.server.lock().unwrap().streams.clone()
    }

    fn start(&self) -> Rc<Controller> {
        let ctl = Controller::test_window(crate::config::Paths::in_dir(&self.dir));
        ctl.set_test_client(Client::new(&self.address, "walker", "made-up"));
        ctl.load_account();
        self.read_library(&ctl);
        ctl
    }

    fn close(&self, ctl: Rc<Controller>) {
        ctl.downloads.borrow_mut().save_if_due(true);
        assert!(ctl.saver.flush());
        ctl.turn.set(ctl.turn.get().wrapping_add(1));
        ctl.release_test_window();
        crate::search::set_current(None);
    }

    fn until(&self, what: &str, done: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < end, "waited 10 s for: {what}");
            if let Ok(job) = self.events.jobs.recv_timeout(Duration::from_millis(10)) { job(); }
        }
    }

    /// Until all that was begun is done.
    fn settle(&self, ctl: &Rc<Controller>) {
        self.events.rest(ctl);
    }

    /// The hourly look at the library: this PC's copy is made anew.
    fn read_library(&self, ctl: &Rc<Controller>) {
        crate::search::set_current(None);
        let _ = ctl.pages_dir().map(|dir| fs::remove_file(crate::config::library_file(&dir)));
        ctl.load_library();
        self.settle(ctl);
    }

    fn download(&self, ctl: &Rc<Controller>, songs: &[Song]) {
        ctl.download_songs(songs.to_vec());
        self.settle(ctl);
    }

    fn look(&self, ctl: &Rc<Controller>) {
        ctl.sync_collections();
        self.settle(ctl);
    }
}

/// Each download by its id, with the size its song has, and what is in its file: by its first byte.
/// The files in the folder are theirs, and no other.
fn here(ctl: &Controller) -> Vec<(String, u64, u64)> {
    let downloads = ctl.downloads.borrow();
    let mut files: Vec<_> = fs::read_dir(&downloads.dir).unwrap().flatten().filter_map(|file| file.file_name().into_string().ok())
        .filter(|name| !name.ends_with(".json")).collect();
    files.sort();
    let mut named: Vec<_> = downloads.entries.iter().map(|entry| entry.file.clone()).collect();
    named.sort();
    assert_eq!(files, named, "a file for each, and no other");
    let mut all: Vec<_> = downloads.entries.iter().map(|entry| {
        let id = &entry.song.id;
        assert!(downloads.has(id) && downloads.added_at(id) == entry.at && downloads.path_of(id) == Some(downloads.dir.join(&entry.file)));
        (id.clone(), entry.song.size, u64::from(fs::read(downloads.dir.join(&entry.file)).unwrap()[0] - b'0'))
    }).collect();
    all.sort();
    all
}

fn is(all: &[(&str, u64)]) -> Vec<(String, u64, u64)> {
    let mut all: Vec<_> = all.iter().map(|(id, size)| (id.to_string(), *size, *size)).collect();
    all.sort();
    all
}

/// What the list of downloads on the disk has: each song's id, and its file.
fn on_disk(ctl: &Controller) -> Vec<(String, String)> {
    let downloads = ctl.downloads.borrow();
    let entries: Vec<Entry> = serde_json::from_slice(&fs::read(index_file(&downloads.dir, &downloads.account)).unwrap()).unwrap();
    entries.into_iter().map(|entry| (entry.song.id, entry.file)).collect()
}

fn plays(ctl: &Controller, id: &str) -> Option<String> {
    ctl.downloads.borrow().plays_for(id, false).map(str::to_owned)
}

/// Aurral has matched a downloaded song. The playlist kept downloaded has the new id before this
/// PC's copy of the library does: the library is read first, and nothing is fetched. What still
/// has the old id plays on.
#[test]
fn a_matched_song_is_not_fetched_again() {
    let rig = Rig::new("ids-matched");
    rig.holds(&[song(UNTAGGED, 5)]);
    rig.lists(LIST, &[song(UNTAGGED, 5)]);
    let ctl = rig.start();
    ctl.keep_downloaded(LIST, true);
    rig.look(&ctl);
    assert_eq!(here(&ctl), is(&[(UNTAGGED, 5)]));
    let file = on_disk(&ctl).remove(0).1;

    // As many songs as before; and the copy here is far from an hour old.
    rig.holds(&[song(PLAIN, 5)]);
    rig.lists(LIST, &[song(PLAIN, 5)]);
    let reads = rig.server.lock().unwrap().reads;
    rig.look(&ctl);
    assert_eq!(here(&ctl), is(&[(PLAIN, 5)]));
    assert_eq!(on_disk(&ctl), [(PLAIN.to_string(), file)], "at once, and its file stays");
    assert_eq!((rig.streams(), rig.server.lock().unwrap().reads), (vec![UNTAGGED.to_string()], reads + 1));
    assert_eq!(plays(&ctl, UNTAGGED).as_deref(), Some(PLAIN), "a queue that still has the old id");
    // Asked for under either: it is here.
    rig.download(&ctl, &[song(UNTAGGED, 5), song(PLAIN, 5)]);
    assert_eq!(rig.streams().len(), 1);
    rig.close(ctl);

    let ctl = rig.start();
    rig.look(&ctl);
    assert_eq!((here(&ctl), rig.streams().len()), (is(&[(PLAIN, 5)]), 1));
    // Another id once more. Removed by a row that still has the last one it goes, and its list doesn't
    // bring it back.
    rig.holds(&[song(FOUR, 5)]);
    rig.lists(LIST, &[song(FOUR, 5)]);
    rig.read_library(&ctl);
    assert_eq!(here(&ctl), is(&[(FOUR, 5)]));
    assert!(ctl.remove_downloads(&[PLAIN.into()]));
    rig.look(&ctl);
    assert_eq!((here(&ctl), rig.streams().len()), (is(&[]), 1));
    rig.close(ctl);
}

/// Both rounds of a test, each in a thread of its own: a thread takes the window's loop once
/// (`test_loop::take`). The second runs whatever became of the first; then what failed is passed on.
fn in_two_rounds(round: fn(bool)) {
    let rounds = [true, false].map(|which| std::thread::spawn(move || round(which)).join());
    for ended in rounds {
        if let Err(why) = ended { std::panic::resume_unwind(why); }
    }
}

/// `songs` are the queue, played from the playlist; the first is the one playing.
fn queue(ctl: &Controller, songs: &[Song]) {
    let mut pb = ctl.playback.borrow_mut();
    pb.queue = songs.to_vec();
    pb.origins = (0..songs.len()).map(Some).collect();
    pb.order = (0..songs.len()).collect();
    pb.cursor = 0;
    pb.source = format!("playlist:{LIST}");
    pb.source_list = songs.iter().map(|song| song.id.clone()).collect();
}

/// The queue follows its playlist, and so has the new id before the downloads do, which wait for the
/// library: what is fetched ahead of its turn leaves the song alone until then. Also with the song
/// downloaded by itself, where nothing else has the library read.
#[test]
fn a_matched_song_is_not_fetched_ahead_of_its_turn() {
    const NEXT: &str = "song:name:isobar";
    in_two_rounds(|kept| {
        let rig = Rig::new("ids-ahead");
        let now = song(NINE, 9);
        rig.holds(&[now.clone(), song(UNTAGGED, 5)]);
        rig.lists(LIST, &[now.clone(), song(UNTAGGED, 5)]);
        let ctl = rig.start();
        if kept {
            ctl.keep_downloaded(LIST, true);
            rig.look(&ctl);
        } else {
            rig.download(&ctl, &[now.clone(), song(UNTAGGED, 5)]);
        }
        assert_eq!(here(&ctl), is(&[(NINE, 9), (UNTAGGED, 5)]));
        queue(&ctl, &[now.clone(), song(UNTAGGED, 5)]);
        let (fetched, reads) = (rig.streams().len(), rig.server.lock().unwrap().reads);

        rig.server.lock().unwrap().hold_library = true;
        rig.holds(&[now.clone(), song(PLAIN, 5)]);
        rig.lists(LIST, &[now.clone(), song(PLAIN, 5)]);
        // (In its own order: the newest would come before the song that plays.)
        let prefs = nexus_core::sync::ListPrefs { sort: 0, sort_chosen: true, ..ctl.list_prefs(&format!("playlist:{LIST}")) };
        ctl.settings.borrow_mut().lists.insert(format!("playlist:{LIST}"), prefs);
        ctl.source_list_now(&format!("playlist:{LIST}"), &[now.clone(), song(PLAIN, 5)]);
        if kept {
            ctl.sync_collections();
            rig.until("the download waits for the library", || ctl.downloads.borrow().to_come(PLAIN));
        }
        {
            // One after it that nothing speaks against: they are fetched one by one, in their order.
            let mut pb = ctl.playback.borrow_mut();
            let coming: Vec<String> = pb.order.iter().map(|&at| pb.queue[at].id.clone()).collect();
            assert_eq!((coming, pb.cursor), (vec![NINE.to_string(), PLAIN.to_string()], 0));
            let at = pb.queue.len();
            pb.queue.push(song(NEXT, 7));
            pb.origins.push(None);
            pb.order.push(at);
        }
        ctl.keep_ahead();
        rig.until("the one after it was fetched ahead", || rig.streams().iter().any(|id| id == NEXT));
        assert_eq!(rig.streams()[fetched..], [NEXT], "kept: {kept}");

        rig.server.lock().unwrap().hold_library = false;
        rig.settle(&ctl);
        assert_eq!(here(&ctl), is(&[(NINE, 9), (PLAIN, 5)]), "kept: {kept}");
        ctl.keep_ahead();
        rig.settle(&ctl);
        assert_eq!(rig.server.lock().unwrap().reads, reads + 1, "the library was read once, kept: {kept}");
        rig.close(ctl);
    });
}

/// One that only looks like a download is fetched ahead once the library was looked at, whether it
/// has the song or not; and it isn't looked at again and again for it.
#[test]
fn a_song_that_only_looks_like_a_download_is_fetched_ahead_once_that_is_known() {
    in_two_rounds(|listed| {
        let rig = Rig::new("ids-ahead-alike");
        let both = [song(NINE, 9), song(UNTAGGED, 5)];
        rig.holds(&both);
        let ctl = rig.start();
        rig.download(&ctl, &both[1..]);
        let reads = rig.server.lock().unwrap().reads;
        if listed { rig.holds(&[song(NINE, 9), song(UNTAGGED, 5), song(PLAIN, 5)]); }
        queue(&ctl, &[song(NINE, 9), song(PLAIN, 5)]);
        ctl.keep_ahead();
        rig.settle(&ctl);
        ctl.keep_ahead();
        rig.until("it was fetched ahead", || rig.streams().iter().any(|id| id == PLAIN));
        ctl.keep_ahead();
        rig.settle(&ctl);
        assert_eq!(rig.server.lock().unwrap().reads, reads + usize::from(listed), "listed: {listed}");
        assert_eq!(here(&ctl), is(&[(UNTAGGED, 5)]), "it is no download");
        rig.close(ctl);
    });
}

/// This PC's copy of the library has the new id, but was read while songs came in: the downloads
/// haven't been given their ids by it, so it isn't a reason to fetch the song either.
#[test]
fn a_matched_song_is_not_fetched_while_the_library_is_growing() {
    let rig = Rig::new("ids-growing");
    rig.holds(&[song(UNTAGGED, 5)]);
    rig.lists(LIST, &[song(UNTAGGED, 5)]);
    let ctl = rig.start();
    ctl.keep_downloaded(LIST, true);
    rig.look(&ctl);
    rig.holds(&[song(PLAIN, 5)]);
    rig.lists(LIST, &[song(PLAIN, 5)]);
    rig.server.lock().unwrap().growing = true;
    rig.read_library(&ctl);
    assert!(crate::search::current().unwrap().song(PLAIN).is_some(), "it is searched all the same");
    rig.look(&ctl);
    assert_eq!((here(&ctl), rig.streams().len()), (is(&[(UNTAGGED, 5)]), 1));
    assert!(ctl.downloads.borrow().to_come(PLAIN), "it waits");
    rig.server.lock().unwrap().growing = false;
    ctl.load_library();
    rig.settle(&ctl);
    assert_eq!((here(&ctl), rig.streams().len()), (is(&[(PLAIN, 5)]), 1));
    assert!(!ctl.downloads.borrow().to_come(PLAIN));
    rig.close(ctl);
}

/// One that only looks like a download, and is none after the library was read: fetched then.
/// Not before, as long as the server is reading its files.
#[test]
fn a_song_that_only_looks_like_a_download_is_fetched_once_that_is_known() {
    let rig = Rig::new("ids-alike");
    rig.holds(&[song(UNTAGGED, 5)]);
    let ctl = rig.start();
    rig.download(&ctl, &[song(UNTAGGED, 5)]);
    // Another copy of as many bytes came to the library, beside it.
    rig.holds(&[song(UNTAGGED, 5), song(PLAIN, 5)]);
    rig.server.lock().unwrap().scanning = true;
    ctl.download_songs(vec![song(PLAIN, 5)]);
    rig.settle(&ctl);
    assert!(ctl.downloads.borrow().to_come(PLAIN));
    assert_eq!(here(&ctl), is(&[(UNTAGGED, 5)]));
    rig.server.lock().unwrap().scanning = false;
    ctl.load_library();
    rig.settle(&ctl);
    assert_eq!(here(&ctl), is(&[(UNTAGGED, 5), (PLAIN, 5)]));
    assert_eq!(rig.streams(), [UNTAGGED, PLAIN]);
    rig.close(ctl);
}

/// Two copies of a recording exchange their ids. Each keeps its file; what is removed or fetched
/// after that never touches the other's, though the names are made of the other's id.
#[test]
fn two_downloads_exchange_their_ids_and_each_keeps_its_file() {
    let rig = Rig::new("ids-exchange");
    rig.holds(&[song(PLAIN, 5), song(FOUR, 7)]);
    let ctl = rig.start();
    // (Asked for together they could come in either order.)
    rig.download(&ctl, &[song(PLAIN, 5)]);
    rig.download(&ctl, &[song(FOUR, 7)]);
    let before: HashMap<String, String> = on_disk(&ctl).into_iter().collect();
    rig.holds(&[song(FOUR, 5), song(PLAIN, 7)]);
    rig.read_library(&ctl);
    assert_eq!(here(&ctl), is(&[(FOUR, 5), (PLAIN, 7)]));
    let after: HashMap<String, String> = on_disk(&ctl).into_iter().collect();
    assert_eq!((&after[FOUR], &after[PLAIN]), (&before[PLAIN], &before[FOUR]), "no file moved");
    // Read again, and at the next start: not exchanged back.
    rig.read_library(&ctl);
    rig.close(ctl);
    let ctl = rig.start();
    assert_eq!(here(&ctl), is(&[(FOUR, 5), (PLAIN, 7)]));

    assert!(ctl.remove_downloads(&[PLAIN.into()]));
    assert_eq!(here(&ctl), is(&[(FOUR, 5)]));
    // Its name of old is the other's file by now, and even as long as it.
    rig.holds(&[song(FOUR, 5), Song { title: "High tide".into(), ..song(PLAIN, 5) }]);
    rig.server.lock().unwrap().sends.insert(PLAIN, ("audio/flac", 5));
    rig.read_library(&ctl);
    rig.download(&ctl, &[Song { title: "High tide".into(), ..song(PLAIN, 5) }]);
    assert_eq!(here(&ctl).len(), 2);
    let files: HashMap<String, String> = on_disk(&ctl).into_iter().collect();
    assert_ne!(files[FOUR], files[PLAIN]);
    assert_eq!(rig.streams(), [PLAIN, FOUR, PLAIN], "fetched, not taken from the other");
    assert!(ctl.remove_downloads(&[PLAIN.into()]));
    assert_eq!(here(&ctl), is(&[(FOUR, 5)]));
    rig.close(ctl);
}

/// The album of a download went, and its id passed to another download's file: it plays on, under
/// the id that one gave up, and says what it is.
#[test]
fn a_download_whose_file_the_server_no_longer_has_only_gives_up_its_id() {
    let rig = Rig::new("ids-gone");
    rig.holds(&[song(PLAIN, 5), song(NINE, 7)]);
    let ctl = rig.start();
    rig.download(&ctl, &[song(PLAIN, 5), song(NINE, 7)]);
    rig.holds(&[song(PLAIN, 7)]);
    rig.read_library(&ctl);
    assert_eq!(here(&ctl), is(&[(NINE, 5), (PLAIN, 7)]));
    assert_eq!(ctl.downloads.borrow().entry(NINE).unwrap().song.album, "Album of 5");
    rig.download(&ctl, &[song(PLAIN, 7)]);
    assert_eq!(rig.streams().len(), 2, "one that plays is never fetched anew");
    rig.close(ctl);
}

/// A song is on its way under an id that a download gets meanwhile: it is stopped, and what it still
/// brings neither takes the download's place nor stays in the folder.
#[test]
fn a_fetch_under_an_id_that_a_download_gets_is_stopped() {
    let rig = Rig::new("ids-fetch");
    rig.holds(&[song(UNTAGGED, 5), song(PLAIN, 7)]);
    let ctl = rig.start();
    rig.download(&ctl, &[song(UNTAGGED, 5)]);
    rig.hold(true);
    ctl.download_songs(vec![song(PLAIN, 7)]);
    rig.until("it is on its way", || rig.streams().len() == 2);
    rig.holds(&[song(PLAIN, 5)]);
    crate::search::set_current(None);
    let _ = fs::remove_file(crate::config::library_file(&ctl.pages_dir().unwrap()));
    ctl.load_library();
    rig.until("the download has its id", || plays(&ctl, PLAIN).is_some());
    assert!(!ctl.downloads.borrow().to_come(PLAIN));
    rig.hold(false);
    rig.settle(&ctl);
    assert_eq!(here(&ctl), is(&[(PLAIN, 5)]));
    assert!(ctl.downloads.borrow().failed.is_empty());
    rig.close(ctl);
}

/// The list of downloads can't be written: nothing has changed then, and it is done at a later look.
/// Until then the song isn't fetched for the playlist that has it by its new id.
#[test]
fn new_ids_that_cannot_be_written_wait() {
    let rig = Rig::new("ids-unwritten");
    rig.holds(&[song(UNTAGGED, 5)]);
    rig.lists(LIST, &[song(UNTAGGED, 5)]);
    let ctl = rig.start();
    ctl.keep_downloaded(LIST, true);
    rig.look(&ctl);
    ctl.downloads.borrow_mut().save_if_due(true);
    let list = { let downloads = ctl.downloads.borrow(); index_file(&downloads.dir, &downloads.account) };
    let kept = fs::read(&list).unwrap();
    fs::remove_file(&list).unwrap();
    fs::create_dir_all(list.join("in the way")).unwrap();
    rig.holds(&[song(PLAIN, 5)]);
    rig.lists(LIST, &[song(PLAIN, 5)]);
    rig.read_library(&ctl);
    rig.look(&ctl);
    let has = |id: &str| ctl.downloads.borrow().entries.iter().any(|entry| entry.song.id == id);
    assert!(has(UNTAGGED) && !has(PLAIN));
    assert_eq!(rig.streams(), [UNTAGGED]);
    fs::remove_dir_all(&list).unwrap();
    fs::write(&list, kept).unwrap();
    ctl.load_library();
    rig.settle(&ctl);
    assert_eq!(here(&ctl), is(&[(PLAIN, 5)]));
    assert_eq!((on_disk(&ctl)[0].0.as_str(), rig.streams().len()), (PLAIN, 1));
    rig.close(ctl);
}

/// A download is saved as the file that came, not as the list said: the server gives another
/// album's file for an id whose album has gone. So that never gets the id of the file it isn't.
#[test]
fn a_download_is_saved_with_the_size_and_the_kind_that_came() {
    let rig = Rig::new("ids-came");
    rig.holds(&[song(PLAIN, 5)]);
    rig.server.lock().unwrap().sends.insert(PLAIN, ("audio/mpeg", 7));
    let ctl = rig.start();
    rig.download(&ctl, &[song(PLAIN, 5)]);
    let saved = ctl.downloads.borrow().entry(PLAIN).unwrap().clone();
    assert_eq!((saved.song.size, saved.song.suffix.as_str(), saved.bytes), (7, "mp3", 7));
    assert_eq!(saved.file, format!("{}.mp3", crate::ids::file_key(PLAIN)), "and its file is named by the kind that came");
    // The file it was to be has another id now.
    rig.holds(&[song(NINE, 5), song(PLAIN, 6)]);
    rig.read_library(&ctl);
    assert_eq!(here(&ctl), is(&[(PLAIN, 7)]));
    // Found in the folder, as after a kill before the list was written: with the size it has.
    let (list, folder) = { let downloads = ctl.downloads.borrow(); (index_file(&downloads.dir, &downloads.account), downloads.dir.clone()) };
    rig.close(ctl);
    fs::remove_file(&list).unwrap();
    fs::write(folder.join(format!("{}.flac", crate::ids::file_key("flow-song:6f0d2f2e:a"))), "8888 888").unwrap();
    fs::remove_file(folder.join(&saved.file)).unwrap();
    let ctl = rig.start();
    rig.download(&ctl, &[song("flow-song:6f0d2f2e:a", 0)]);
    assert_eq!(here(&ctl), is(&[("flow-song:6f0d2f2e:a", 8)]));
    rig.close(ctl);
}

/// The note that a song is here for a flow goes along with it: the song goes when the flow drops
/// it, under whichever id. One that the person had asked for under the new id stays.
#[test]
fn the_note_of_a_flows_song_goes_along() {
    let rig = Rig::new("ids-flow");
    let (one, two) = ("flow-song:6f0d2f2e:one", "flow-song:6f0d2f2e:two");
    let other = |id: &str, size: u64| Song { title: "High tide".into(), track: 4, ..song(id, size) };
    let high = "song:recording:high";
    let first = [song(one, 0), other(two, 0)];
    rig.holds(&[]);
    rig.lists(FLOW, &first);
    rig.server.lock().unwrap().sends.extend([(one, ("audio/flac", 5)), (two, ("audio/flac", 6))]);
    let ctl = rig.start();
    ctl.keep_downloaded(FLOW, true);
    rig.look(&ctl);
    assert_eq!(here(&ctl), is(&[(one, 5), (two, 6)]));
    // The second is asked for by the person as the library's song, but it has not come yet.
    ctl.downloads.borrow_mut().held.push(other(high, 6));
    rig.holds(&[song(PLAIN, 5), other(high, 6)]);
    rig.lists(FLOW, &[song(PLAIN, 5), other(high, 6)]);
    rig.read_library(&ctl);
    rig.look(&ctl);
    assert_eq!((here(&ctl), rig.streams().len()), (is(&[(PLAIN, 5), (high, 6)]), 2));
    // The queue holds the first by its old id.
    ctl.playback.borrow_mut().queue = vec![song(one, 0)];
    rig.lists(FLOW, &[song(NINE, 9)]);
    rig.look(&ctl);
    assert_eq!(here(&ctl), is(&[(PLAIN, 5), (high, 6), (NINE, 5)]));
    ctl.playback.borrow_mut().queue.clear();
    rig.look(&ctl);
    assert_eq!(here(&ctl), is(&[(NINE, 5), (high, 6)]));
    rig.close(ctl);
}

/// The library was read, but the server didn't say afterwards whether it had changed meanwhile: the
/// copy is used, and no download gets another id by it until a look finds it unchanged.
#[test]
fn a_copy_the_server_said_nothing_of_afterwards_gives_no_ids_yet() {
    let rig = Rig::new("ids-mute");
    rig.holds(&[song(UNTAGGED, 5)]);
    let ctl = rig.start();
    rig.download(&ctl, &[song(UNTAGGED, 5)]);
    rig.holds(&[song(PLAIN, 5)]);
    rig.server.lock().unwrap().mute = true;
    rig.read_library(&ctl);
    assert!(crate::search::current().unwrap().song(PLAIN).is_some());
    assert_eq!(here(&ctl), is(&[(UNTAGGED, 5)]));
    let reads = {
        let mut server = rig.server.lock().unwrap();
        (server.mute, server.muted) = (false, false);
        server.reads
    };
    ctl.load_library();
    rig.settle(&ctl);
    assert_eq!((here(&ctl), rig.server.lock().unwrap().reads), (is(&[(PLAIN, 5)]), reads), "without reading it again");
    rig.close(ctl);
}

/// Asked for from a page that still had the old id, it comes when the downloads have had their ids by
/// this copy of the library. It gets its own too, before a list has the song fetched a second time.
#[test]
fn a_song_that_came_under_an_id_the_library_no_longer_has_gets_the_new_one() {
    let rig = Rig::new("ids-late");
    rig.holds(&[song(PLAIN, 5)]);
    rig.lists(LIST, &[song(PLAIN, 5)]);
    let ctl = rig.start();
    rig.download(&ctl, &[song(UNTAGGED, 5)]);
    assert_eq!(here(&ctl), is(&[(UNTAGGED, 5)]));
    ctl.keep_downloaded(LIST, true);
    rig.look(&ctl);
    assert_eq!((here(&ctl), rig.streams()), (is(&[(PLAIN, 5)]), vec![UNTAGGED.to_string()]));
    rig.close(ctl);
}

/// The connection goes just as the downloads get their ids, so the kept lists aren't read again.
/// What a flow said before was said of the old id: an answer that still comes takes no song away.
#[test]
fn what_a_flow_said_of_the_old_ids_takes_nothing_away() {
    let rig = Rig::new("ids-said");
    rig.holds(&[song(UNTAGGED, 5)]);
    rig.lists(FLOW, &[song(UNTAGGED, 5)]);
    let ctl = rig.start();
    ctl.keep_downloaded(FLOW, true);
    ctl.keep_downloaded(LIST, true);
    rig.look(&ctl);
    rig.look(&ctl);
    ctl.settings.borrow_mut().offline = true;
    crate::search::set_current(Some(crate::search::Index::new(crate::search::Library { songs: vec![song(PLAIN, 5)], ..Default::default() })));
    ctl.downloads_after_library(true, &[]);
    assert_eq!(here(&ctl), is(&[(PLAIN, 5)]));
    ctl.list_heard(LIST.into(), Some(HashSet::new()));
    assert_eq!(here(&ctl), is(&[(PLAIN, 5)]));
    rig.close(ctl);
}

/// A row still has the id the download had before. The download is removed by it: no row says it is
/// here any more.
#[test]
fn a_row_with_the_old_id_shows_that_the_download_is_removed() {
    let rig = Rig::new("ids-row");
    rig.holds(&[song(UNTAGGED, 5)]);
    let ctl = rig.start();
    rig.download(&ctl, &[song(UNTAGGED, 5)]);
    rig.holds(&[song(PLAIN, 5)]);
    rig.read_library(&ctl);
    for id in [UNTAGGED, PLAIN] {
        ctl.tracks_model.push(ctl.track_row(&song(id, 5)));
    }
    let shown = || [0, 1].map(|row| ctl.tracks_model.row_data(row).unwrap().downloaded);
    assert_eq!(shown(), [true, true]);
    assert!(ctl.remove_downloads(&[UNTAGGED.into()]));
    assert_eq!((here(&ctl), shown()), (is(&[]), [false, false]));
    rig.close(ctl);
}

// ---- songs taken out of a kept list's downloads (the contract, 1.2.3) -----------------------------

/// What the file of them says: the id each song has, and those it had before.
fn taken_out(ctl: &Controller) -> Vec<(String, Vec<String>)> {
    assert!(ctl.saver.flush());
    let Ok(bytes) = fs::read(cancelled_file(&ctl.paths.settings, &ctl.account())) else { return Vec::new() };
    let all: Vec<serde_json::Value> = serde_json::from_slice(&bytes).unwrap();
    let id = |value: &serde_json::Value| value.as_str().unwrap_or("no id").to_string();
    all.iter().map(|one| (id(&one["song"]["id"]), one["also"].as_array().map_or(Vec::new(), |also| also.iter().map(id).collect()))).collect()
}

fn out(id: &str, also: &[&str]) -> (String, Vec<String>) {
    (id.into(), also.iter().map(|id| id.to_string()).collect())
}

/// Aurral has matched it since. The playlist has the new id before this PC's copy of the library
/// does. It stays out under both ids, over a restart, until no kept list names either.
#[test]
fn a_song_taken_out_stays_out_under_its_new_id() {
    let rig = Rig::new("out-removed");
    rig.holds(&[song(UNTAGGED, 5)]);
    rig.lists(LIST, &[song(UNTAGGED, 5)]);
    let ctl = rig.start();
    ctl.keep_downloaded(LIST, true);
    rig.look(&ctl);
    assert!(ctl.remove_downloads(&[UNTAGGED.into()]));
    rig.look(&ctl);
    assert_eq!(rig.streams(), [UNTAGGED]);
    rig.holds(&[song(PLAIN, 5)]);
    rig.lists(LIST, &[song(PLAIN, 5)]);
    rig.look(&ctl);
    assert_eq!((here(&ctl), rig.streams()), (is(&[]), vec![UNTAGGED.to_string()]));
    assert!(!ctl.downloads.borrow().to_come(PLAIN), "nor does it wait");
    assert_eq!(taken_out(&ctl), [out(PLAIN, &[UNTAGGED])]);
    // A list read just before that still has the old one.
    rig.lists(LIST, &[song(UNTAGGED, 5)]);
    rig.look(&ctl);
    rig.close(ctl);
    let ctl = rig.start();
    rig.look(&ctl);
    rig.lists(LIST, &[song(PLAIN, 5)]);
    rig.look(&ctl);
    assert_eq!((rig.streams().len(), taken_out(&ctl)), (1, vec![out(PLAIN, &[UNTAGGED])]));
    // It has left the playlist; and comes into it again another day.
    rig.lists(LIST, &[]);
    rig.look(&ctl);
    assert!(taken_out(&ctl).is_empty());
    rig.lists(LIST, &[song(PLAIN, 5)]);
    rig.look(&ctl);
    assert_eq!(rig.streams(), [UNTAGGED, PLAIN]);
    rig.close(ctl);
}

/// Stopped while it was still coming, and matched while the app was closed.
#[test]
fn a_song_stopped_stays_out_under_the_id_it_gets_while_the_app_is_closed() {
    let rig = Rig::new("out-stopped");
    rig.holds(&[song(UNTAGGED, 5)]);
    rig.lists(LIST, &[song(UNTAGGED, 5)]);
    let ctl = rig.start();
    ctl.keep_downloaded(LIST, true);
    rig.hold(true);
    ctl.sync_collections();
    rig.until("it is on its way", || rig.streams().len() == 1);
    ctl.cancel_downloads(&[UNTAGGED.into()]);
    rig.hold(false);
    rig.settle(&ctl);
    rig.close(ctl);
    rig.holds(&[song(PLAIN, 5)]);
    rig.lists(LIST, &[song(PLAIN, 5)]);
    let ctl = rig.start();
    rig.look(&ctl);
    assert_eq!((here(&ctl), rig.streams()), (is(&[]), vec![UNTAGGED.to_string()]));
    assert_eq!(taken_out(&ctl), [out(PLAIN, &[UNTAGGED])]);
    rig.close(ctl);
}

/// The person asks for it again: under an id it had before, and under one this PC doesn't know yet to
/// be its own. Either way it comes, and is no longer among those taken out.
#[test]
fn a_song_taken_out_comes_when_it_is_asked_for_by_any_of_its_ids() {
    let rig = Rig::new("out-asked");
    rig.holds(&[song(UNTAGGED, 5)]);
    rig.lists(LIST, &[song(UNTAGGED, 5)]);
    let ctl = rig.start();
    ctl.keep_downloaded(LIST, true);
    rig.look(&ctl);
    assert!(ctl.remove_downloads(&[UNTAGGED.into()]));
    rig.holds(&[song(PLAIN, 5)]);
    rig.lists(LIST, &[song(PLAIN, 5)]);
    rig.look(&ctl);
    assert_eq!(rig.streams(), [UNTAGGED]);
    rig.download(&ctl, &[song(UNTAGGED, 5)]);
    rig.look(&ctl);
    assert_eq!((here(&ctl), taken_out(&ctl)), (is(&[(PLAIN, 5)]), vec![]));
    assert_eq!(rig.streams(), [UNTAGGED, UNTAGGED]);

    assert!(ctl.remove_downloads(&[PLAIN.into()]));
    rig.holds(&[song(FOUR, 5)]);
    rig.lists(LIST, &[song(FOUR, 5)]);
    rig.download(&ctl, &[song(FOUR, 5)]);
    rig.read_library(&ctl);
    rig.look(&ctl);
    assert_eq!((here(&ctl), taken_out(&ctl)), (is(&[(FOUR, 5)]), vec![]));
    assert_eq!(rig.streams(), [UNTAGGED, UNTAGGED, FOUR]);
    rig.close(ctl);
}

/// When in doubt it is fetched: two songs could be the one taken out; or its file was written again,
/// with another size.
#[test]
fn a_song_that_may_not_be_the_one_taken_out_is_fetched() {
    let rig = Rig::new("out-doubt");
    rig.holds(&[song(UNTAGGED, 5)]);
    rig.lists(LIST, &[song(UNTAGGED, 5)]);
    let ctl = rig.start();
    ctl.keep_downloaded(LIST, true);
    rig.look(&ctl);
    assert!(ctl.remove_downloads(&[UNTAGGED.into()]));
    rig.holds(&[song(PLAIN, 5), song(NINE, 5)]);
    rig.lists(LIST, &[song(PLAIN, 5)]);
    rig.look(&ctl);
    assert_eq!((here(&ctl), rig.streams()), (is(&[(PLAIN, 5)]), vec![UNTAGGED.to_string(), PLAIN.to_string()]));
    rig.look(&ctl);
    assert!(taken_out(&ctl).is_empty(), "no list has it any more");

    assert!(ctl.remove_downloads(&[PLAIN.into()]));
    rig.holds(&[song(FOUR, 6)]);
    rig.lists(LIST, &[song(FOUR, 6)]);
    rig.look(&ctl);
    assert_eq!((here(&ctl), rig.streams().len()), (is(&[(FOUR, 6)]), 3));
    rig.close(ctl);
}

/// The id it gets was a download's until then: that has its own new one first. Then the two exchange
/// theirs: what a download has is never taken out.
#[test]
fn a_song_taken_out_gets_the_id_that_a_download_gives_up() {
    let rig = Rig::new("out-after");
    rig.holds(&[song(UNTAGGED, 5), song(PLAIN, 7)]);
    rig.lists(LIST, &[song(UNTAGGED, 5), song(PLAIN, 7)]);
    let ctl = rig.start();
    ctl.keep_downloaded(LIST, true);
    rig.look(&ctl);
    assert!(ctl.remove_downloads(&[UNTAGGED.into()]));
    rig.holds(&[song(PLAIN, 5), song(NINE, 7)]);
    rig.lists(LIST, &[song(PLAIN, 5), song(NINE, 7)]);
    rig.look(&ctl);
    rig.look(&ctl);
    assert_eq!((here(&ctl), rig.streams().len()), (is(&[(NINE, 7)]), 2));
    assert_eq!(taken_out(&ctl), [out(PLAIN, &[UNTAGGED])]);
    rig.holds(&[song(PLAIN, 7), song(NINE, 5)]);
    rig.lists(LIST, &[song(PLAIN, 7), song(NINE, 5)]);
    rig.read_library(&ctl);
    rig.look(&ctl);
    assert_eq!((here(&ctl), rig.streams().len()), (is(&[(PLAIN, 7)]), 2));
    assert_eq!(taken_out(&ctl), [out(NINE, &[UNTAGGED])]);
    rig.close(ctl);
}

/// The library has one file left of two that were alike: one downloaded, one taken out. The download
/// gets its id. (Asked about both at once core gives it to neither, and the download would be fetched
/// again.)
#[test]
fn a_song_taken_out_never_costs_a_download_its_new_id() {
    const TWIN: &str = "song:name:low-tide-2";
    let rig = Rig::new("out-twin");
    rig.holds(&[song(UNTAGGED, 5), song(TWIN, 5)]);
    rig.lists(LIST, &[song(UNTAGGED, 5), song(TWIN, 5)]);
    let ctl = rig.start();
    ctl.keep_downloaded(LIST, true);
    rig.look(&ctl);
    assert_eq!(here(&ctl), is(&[(UNTAGGED, 5), (TWIN, 5)]));
    assert!(ctl.remove_downloads(&[UNTAGGED.into()]));
    rig.holds(&[song(PLAIN, 5)]);
    rig.lists(LIST, &[song(PLAIN, 5)]);
    rig.look(&ctl);
    rig.look(&ctl);
    assert_eq!((here(&ctl), rig.streams().len()), (is(&[(PLAIN, 5)]), 2));
    assert!(taken_out(&ctl).iter().all(|(id, also)| id != PLAIN && !also.iter().any(|id| id == PLAIN)));
    rig.close(ctl);
}

/// Its lyrics are kept by its id. They are there under the new one too, for when the server isn't.
/// What is kept of the new id already stays; the old id, which the queue may hold, keeps its own.
#[test]
fn the_kept_lyrics_of_a_download_go_along() {
    use crate::subsonic::{LyricLine, Lyrics};
    let rig = Rig::new("ids-lyrics");
    let words = |value: &str| Some(Lyrics { synced: false, line: vec![LyricLine { start: None, value: value.into() }] });
    let high = |id: &str| Song { title: "High tide".into(), track: 4, ..song(id, 6) };
    let (name, matched) = ("song:name:high-tide", "song:recording:high");
    rig.holds(&[song(UNTAGGED, 5), high(name)]);
    let ctl = rig.start();
    rig.download(&ctl, &[song(UNTAGGED, 5), high(name)]);
    let folder = ctl.lyrics_dir().unwrap();
    fs::create_dir_all(&folder).unwrap();
    for (id, lyrics) in [(UNTAGGED, words("a tin lantern")), (PLAIN, None), (name, words("a paper kite")), (matched, words("the server's own"))] {
        fs::write(folder.join(format!("{}.json", crate::ids::file_key(id))), serde_json::to_vec(&lyrics).unwrap()).unwrap();
    }
    let kept = |id: &str| crate::lyrics::kept(&folder, id).and_then(|kept| kept.lyrics);
    rig.holds(&[song(PLAIN, 5), high(matched)]);
    rig.read_library(&ctl);
    assert_eq!(here(&ctl), is(&[(PLAIN, 5), (matched, 6)]));
    rig.until("the lyrics under the new id", || kept(PLAIN) == words("a tin lantern"));
    rig.settle(&ctl);
    assert_eq!([kept(UNTAGGED), kept(name), kept(matched)], [words("a tin lantern"), words("a paper kite"), words("the server's own")]);
    rig.close(ctl);
}

/// An album, or a list that was asked for, comes in a song at a time. One read of the whole library is
/// some thirty calls: at once at the first, then every five minutes, and once after the last.
#[test]
fn while_music_arrives_the_library_is_read_at_once_and_then_every_five_minutes() {
    let rig = Rig::new("reads-spaced");
    let mut songs = vec![song("song:0", 10)];
    rig.holds(&songs);
    let ctl = rig.start();
    let before = rig.server.lock().unwrap().reads;
    let mut seen = Vec::new();
    // The look of each minute, with a song more at each of the first eight.
    for minute in 0..13 {
        if minute < 8 {
            songs.push(song(&format!("song:{}", minute + 1), 11 + minute));
            rig.holds(&songs);
        }
        ctl.load_library_at(3_600_000 + minute * 60_000);
        rig.settle(&ctl);
        seen.push((rig.server.lock().unwrap().reads - before, crate::search::current().unwrap().library.songs.len()));
    }
    let expected: Vec<_> = (0..13).map(|minute| match minute { 0..=4 => (1, 2), 5..=9 => (2, 7), _ => (3, 9) }).collect();
    assert_eq!(seen, expected, "(reads, songs known) after each minute");
    rig.close(ctl);
}

/// A download that is pressed, and may be here under another id, waits for no five minutes.
#[test]
fn a_pressed_download_has_the_library_read_at_once_while_music_arrives() {
    let rig = Rig::new("reads-pressed");
    rig.holds(&[song(UNTAGGED, 5)]);
    let ctl = rig.start();
    rig.download(&ctl, &[song(UNTAGGED, 5)]);
    let reads = || rig.server.lock().unwrap().reads;
    let before = reads();
    rig.holds(&[song(UNTAGGED, 5), song("song:1", 11)]);
    ctl.load_library();
    rig.settle(&ctl);
    rig.holds(&[song(UNTAGGED, 5), song("song:1", 11), song("song:2", 12)]);
    ctl.load_library();
    rig.settle(&ctl);
    assert_eq!(reads(), before + 1, "the second change waits");
    rig.holds(&[song(PLAIN, 5), song("song:1", 11), song("song:2", 12)]);
    rig.download(&ctl, &[song(PLAIN, 5)]);
    assert_eq!((reads(), here(&ctl), rig.streams().len()), (before + 2, is(&[(PLAIN, 5)]), 1));
    rig.close(ctl);
}

/// What has come is pressed before this PC's copy of the library has it: it is read then. And what had
/// to wait is read by itself, whatever else looks at the library meanwhile.
#[test]
fn what_is_pressed_has_the_library_read_at_once_while_music_arrives() {
    let rig = Rig::new("reads-wanted");
    let mut songs = vec![song("song:0", 10)];
    rig.holds(&songs);
    let ctl = rig.start();
    let known = || crate::search::current().unwrap().library.songs.len();
    let mut comes = |n: u64| { songs.push(song(&format!("song:{n}"), 10 + n)); rig.holds(&songs); };
    comes(1);
    ctl.load_library();
    rig.settle(&ctl);
    assert!((known(), ctl.library_later.running()) == (2, false));
    comes(2);
    ctl.load_library();
    rig.settle(&ctl);
    assert!((known(), ctl.library_later.running()) == (2, true));
    ctl.library_wanted();
    rig.settle(&ctl);
    assert_eq!(known(), 3);
    rig.close(ctl);
}

/// Aurral gives a file another id once it knows what it is, and has as many songs as before: this PC's
/// copy, which would be left for an hour, lists a song under an id that is gone. Once that has shown,
/// the copy is read; not if nothing has changed on the server, and not again and again.
#[test]
fn a_song_that_is_gone_from_the_server_has_a_copy_that_lists_it_read_again() {
    let rig = Rig::new("copy-lost");
    rig.holds(&[song(UNTAGGED, 5), song("song:1", 11)]);
    let ctl = rig.start();
    let reads = || rig.server.lock().unwrap().reads;
    let look = || { rig.settle(&ctl); (reads(), crate::search::current().unwrap().library.songs[0].id.clone()) };
    let first = look().0;
    // Its file is away, and the server knows of no change.
    ctl.library_lost(UNTAGGED);
    assert_eq!(look(), (first, UNTAGGED.to_string()));
    rig.holds(&[song(PLAIN, 5), song("song:1", 11)]);
    ctl.load_library();
    assert_eq!(look(), (first, UNTAGGED.to_string()), "it is left for its hour");
    ctl.library_lost("flow-song:6f0d2f2e:one");
    assert_eq!(look(), (first, UNTAGGED.to_string()), "the copy never had that one");
    ctl.library_lost(UNTAGGED);
    assert_eq!(look(), (first + 1, PLAIN.to_string()));
    // Another right after it waits, as every change does: five minutes from that read, and no more.
    rig.holds(&[song(FOUR, 5), song("song:1", 11)]);
    ctl.library_lost(PLAIN);
    ctl.library_lost(PLAIN);
    assert_eq!(look(), (first + 1, PLAIN.to_string()));
    assert!(ctl.library_later.running() && ctl.library_reads.get().wrong, "the look after that is set");
    ctl.load_library_at(u64::MAX / 2);
    assert_eq!(look(), (first + 2, FOUR.to_string()));
    rig.close(ctl);
}

/// LW4: a song found by a search has another id by the time it is pressed, and the library is read
/// anew at once. The search that is open shows it under its new id by itself, so pressing it again
/// plays it. It changes only once something on it has gone, and what is being typed stays.
#[test]
fn an_open_search_has_a_song_s_new_id_once_the_library_was_read() {
    let rig = Rig::new("ids-search");
    let other = song("song:1", 11);
    rig.holds(&[song(UNTAGGED, 5), other.clone()]);
    let ctl = rig.start();
    let app = ctl.ui.global::<ui::App>();
    let found = || ctl.page.borrow().songs.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
    let search = || Route::Search("low tide".into());
    ctl.navigate(search());
    rig.settle(&ctl);
    assert_eq!(found(), [UNTAGGED, "song:1"]);
    app.set_search_text("low tide and".into());
    // It was pressed, and the server no longer has it.
    rig.holds(&[song(PLAIN, 5), other.clone()]);
    ctl.library_lost(UNTAGGED);
    rig.settle(&ctl);
    assert_eq!(found(), [PLAIN, "song:1"]);
    assert_eq!(app.get_search_text().as_str(), "low tide and");
    // One more comes that would be found too: what is on screen doesn't move for it.
    rig.holds(&[song(PLAIN, 5), song("song:2", 12), other.clone()]);
    rig.read_library(&ctl);
    assert_eq!(found(), [PLAIN, "song:1"]);
    // The id changes while another page is open: coming back to the search shows the new one.
    ctl.navigate(Route::Settings);
    rig.holds(&[song(FOUR, 5), other]);
    rig.read_library(&ctl);
    ctl.navigate(search());
    rig.settle(&ctl);
    assert_eq!(found(), [FOUR, "song:1"]);
    rig.close(ctl);
}

/// LW4: a song shows that it is gone while a look at the library is under way that began before it
/// went, and finds nothing new. One press is enough all the same: the library is looked at once more,
/// and read. Not if that look has the song's new id already.
#[test]
fn a_song_that_is_gone_while_the_library_is_looked_at_has_it_looked_at_once_more() {
    let rig = Rig::new("copy-lost-meanwhile");
    rig.holds(&[song(UNTAGGED, 5), song("song:1", 11)]);
    let ctl = rig.start();
    let counts = || { let server = rig.server.lock().unwrap(); (server.reads, server.looks) };
    let has = || crate::search::current().unwrap().library.songs[0].id.clone();
    let (reads, looks) = counts();
    rig.server.lock().unwrap().hold_changed = true;
    ctl.load_library();
    rig.until("a look under way", || counts().1 == looks + 1);
    rig.holds(&[song(PLAIN, 5), song("song:1", 11)]);
    ctl.library_lost(UNTAGGED);
    rig.server.lock().unwrap().hold_changed = false;
    rig.settle(&ctl);
    assert_eq!((counts(), has()), ((reads + 1, looks + 2), PLAIN.to_string()));

    // It is read already when the song is pressed again.
    let (reads, looks) = counts();
    rig.holds(&[song(FOUR, 5), song("song:1", 11)]);
    ctl.library_reads.set(Default::default());
    rig.server.lock().unwrap().hold_library = true;
    ctl.library_lost(PLAIN);
    rig.until("the library being read", || counts().0 == reads + 1);
    ctl.library_lost(PLAIN);
    rig.server.lock().unwrap().hold_library = false;
    rig.settle(&ctl);
    assert_eq!((counts(), has()), ((reads + 1, looks + 1), FOUR.to_string()));
    rig.close(ctl);
}
