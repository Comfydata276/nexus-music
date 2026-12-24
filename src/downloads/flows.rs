//! Songs that have left a downloaded flow (a playlist Aurral fills by itself).

#[cfg(test)]
mod tests {
    use super::super::*;
    use crate::controller::test_loop;
    use crate::subsonic::Playlist;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    const FLOW: &str = "flow:6f0d2f2e";
    const LIKED: &str = "liked";

    fn song(id: &str) -> Song {
        Song { id: id.into(), title: "Low tide".into(), suffix: "flac".into(), duration: 200, ..Default::default() }
    }

    fn picked(name: &str) -> String {
        format!("flow-song:6f0d2f2e:{name}")
    }

    /// What the music server says of a list: its songs; or how it fails to.
    #[derive(Clone)]
    enum Says { Songs(Vec<String>), Refuses(i64), Breaks, Broken }

    struct Rig {
        dir: PathBuf,
        address: String,
        lists: Arc<Mutex<HashMap<&'static str, Says>>>,
        streams: Arc<Mutex<Vec<String>>>,
        /// No song is sent while this holds.
        hold: Arc<AtomicBool>,
        events: test_loop::Loop,
    }

    impl Rig {
        fn new(name: &str) -> Rig {
            let events = test_loop::take();
            let dir = std::env::temp_dir().join(crate::config::temp_for(Path::new(name)));
            let lists: Arc<Mutex<HashMap<&'static str, Says>>> = Arc::default();
            let streams: Arc<Mutex<Vec<String>>> = Arc::default();
            let hold: Arc<AtomicBool> = Arc::default();
            let (told, asked, held) = (lists.clone(), streams.clone(), hold.clone());
            let address = crate::subsonic::fake::server(move |target, _, stream| {
                let (path, query) = target.split_once('?').unwrap_or((target, ""));
                let (list, field) = match path {
                    "/rest/getStarred2" => (LIKED, "starred2"),
                    "/rest/getPlaylist" if query.contains("ferry") => ("ferry", "playlist"),
                    "/rest/getPlaylist" => (FLOW, "playlist"),
                    "/rest/stream" => {
                        let id = query.split('&').find_map(|part| part.strip_prefix("id=")).unwrap_or_default();
                        asked.lock().unwrap().push(id.rsplit("%3A").next().unwrap_or_default().to_string());
                        while held.load(Ordering::Relaxed) { std::thread::sleep(Duration::from_millis(5)); }
                        let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/flac\r\nContent-Length: 5\r\nConnection: close\r\n\r\nmusic");
                        return;
                    }
                    _ => return crate::subsonic::fake::ok(stream, ""),
                };
                let says = told.lock().unwrap().get(list).cloned().unwrap_or(Says::Songs(Vec::new()));
                match says {
                    Says::Songs(ids) => {
                        let rows: Vec<_> = ids.iter().map(|id| format!(r#"{{"id":"{id}","title":"Low tide","suffix":"flac","duration":200}}"#)).collect();
                        let songs = if list == LIKED { "song" } else { "entry" };
                        crate::subsonic::fake::ok(stream, &format!(r#""{field}":{{"id":"{list}","{songs}":[{}]}}"#, rows.join(",")));
                    }
                    Says::Refuses(code) => crate::subsonic::fake::failed(stream, code),
                    Says::Breaks => { let _ = write!(stream, "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"); }
                    Says::Broken => { let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 9\r\nConnection: close\r\n\r\n{{\"subsoni"); }
                }
            });
            Rig { dir, address, lists, streams, hold, events }
        }

        fn says(&self, list: &'static str, says: Says) {
            self.lists.lock().unwrap().insert(list, says);
        }

        fn has(&self, list: &'static str, ids: &[String]) {
            self.says(list, Says::Songs(ids.to_vec()));
        }

        fn start(&self) -> Rc<Controller> {
            let ctl = Controller::test_window(crate::config::Paths::in_dir(&self.dir));
            ctl.set_test_client(Client::new(&self.address, "walker", "made-up"));
            ctl.load_account();
            ctl
        }

        fn close(&self, ctl: Rc<Controller>) {
            ctl.downloads.borrow_mut().save_if_due(true);
            assert!(ctl.saver.flush());
            ctl.turn.set(ctl.turn.get().wrapping_add(1));
            ctl.release_test_window();
        }

        fn until(&self, what: &str, done: impl Fn() -> bool) {
            let end = Instant::now() + Duration::from_secs(10);
            while !done() {
                assert!(Instant::now() < end, "waited 10 s for: {what}");
                if let Ok(job) = self.events.jobs.recv_timeout(Duration::from_millis(10)) { job(); }
            }
        }

        /// The lists are looked at, as when the server is back, and all that came of it is done.
        fn look(&self, ctl: &Rc<Controller>) {
            assert!(!ctl.is_offline());
            ctl.sync_collections();
            self.settle(ctl);
        }

        fn settle(&self, ctl: &Rc<Controller>) {
            let mut quiet = Instant::now();
            let end = quiet + Duration::from_secs(10);
            while quiet.elapsed() < Duration::from_millis(250) || !ctl.downloads.borrow().jobs.is_empty() {
                assert!(Instant::now() < end, "the downloads never ended");
                if let Ok(job) = self.events.jobs.recv_timeout(Duration::from_millis(10)) {
                    job();
                    quiet = Instant::now();
                }
            }
        }

        /// The flow's page is opened, and Download pressed on it.
        fn download_page(&self, ctl: &Rc<Controller>, ids: &[String]) {
            ctl.page.replace(crate::pages::PageData {
                playlist: Some(Playlist { id: FLOW.into(), ..Default::default() }),
                songs: ids.iter().map(|id| song(id)).collect(),
                ..Default::default()
            });
            ctl.toggle_page_download();
            self.settle(ctl);
        }
    }

    /// The names of the songs downloaded, and of the files there: the same, in order.
    fn here(ctl: &Controller) -> Vec<String> {
        let downloads = ctl.downloads.borrow();
        let files = fs::read_dir(&downloads.dir).unwrap().flatten().filter(|file| file.path().extension().is_some_and(|end| end == "flac")).count();
        assert_eq!(files, downloads.entries.len(), "a file for each, and no other");
        let mut names: Vec<String> = downloads.entries.iter().map(|entry| entry.song.id.rsplit(':').next().unwrap().to_string()).collect();
        names.sort();
        names
    }

    fn queue(ctl: &Controller, ids: &[String]) {
        ctl.playback.borrow_mut().queue = ids.iter().map(|id| song(id)).collect();
    }

    fn file(ctl: &Controller) -> PathBuf {
        ctl.paths.settings.with_file_name(format!("downloads-for-flows-{}.json", ctl.account()))
    }

    /// Aurral filled the flow anew: what left it goes, whatever its id, but for a song downloaded
    /// by itself and one another kept list has.
    #[test]
    fn a_song_that_left_a_downloaded_flow_goes_unless_something_else_wants_it() {
        let rig = Rig::new("flow-left");
        let ctl = rig.start();
        let first = [picked("old"), picked("liked"), picked("chosen"), "song:recording:ours".to_string()];
        ctl.keep_downloaded(LIKED, true);
        rig.has(LIKED, &[picked("liked")]);
        ctl.download_songs(vec![song(&first[2])]);
        rig.settle(&ctl);
        // Another was asked for by itself, and waits for the server.
        ctl.downloads.borrow_mut().held.push(song(&picked("asked")));
        let first = [&first[..], &[picked("asked")]].concat();
        rig.has(FLOW, &first);
        rig.download_page(&ctl, &first);
        assert_eq!(here(&ctl), ["asked", "chosen", "liked", "old", "ours"]);
        rig.look(&ctl);
        assert_eq!(here(&ctl), ["asked", "chosen", "liked", "old", "ours"], "all still in it");

        rig.has(FLOW, &[picked("new")]);
        rig.look(&ctl);
        assert_eq!(here(&ctl), ["asked", "chosen", "liked", "new"]);
        assert!(!ctl.downloads.borrow().cancelled.contains(&first[0]), "not one the person stopped");
        // Back in the flow another day: fetched again.
        rig.has(FLOW, &[picked("new"), picked("old")]);
        rig.look(&ctl);
        assert_eq!(here(&ctl), ["asked", "chosen", "liked", "new", "old"]);
        rig.close(ctl);
        let _ = fs::remove_dir_all(&rig.dir);
    }

    /// A like turns a flow's song into one of the library's within seconds: the flow then has it
    /// under that id, and it goes with the others when the flow drops it. (Liked songs are not
    /// kept downloaded here.)
    #[test]
    fn a_liked_song_that_left_the_flow_goes() {
        let rig = Rig::new("flow-like");
        let ctl = rig.start();
        let first = [picked("one"), picked("low")];
        rig.has(FLOW, &first);
        rig.download_page(&ctl, &first);
        rig.has(LIKED, &["song:recording:low-ours".into()]);
        rig.has(FLOW, &[picked("one"), "song:recording:low-ours".into()]);
        rig.look(&ctl);
        assert_eq!(here(&ctl), ["low-ours", "one"], "under its new id");
        rig.has(FLOW, &[picked("new")]);
        rig.look(&ctl);
        assert_eq!(here(&ctl), ["new"]);
        rig.close(ctl);
        let _ = fs::remove_dir_all(&rig.dir);
    }

    /// An album whose every song is here only because of a flow offers Download, not Remove; pressed,
    /// it is the person's, and stays. The flow's own page offers Remove.
    #[test]
    fn an_album_that_is_here_only_for_a_flow_can_be_asked_for() {
        let rig = Rig::new("flow-whole-album");
        let ctl = rig.start();
        let songs = ["song:recording:a".to_string(), "song:recording:b".to_string()];
        rig.has(FLOW, &songs);
        // From the playlist's card: the same as from its page.
        ctl.open_menu(crate::actions::Target::Playlist { id: FLOW.into(), name: "Tides".into() }, "Tides", Vec::new(), 0., 0.);
        ctl.menu_activated("download");
        rig.until("both here", || ctl.downloads.borrow().entries.len() == 2);
        rig.settle(&ctl);
        let view = ctl.ui.global::<ui::View>();
        let page = |list: Option<&str>| {
            ctl.page.replace(crate::pages::PageData {
                playlist: list.map(|id| Playlist { id: id.into(), ..Default::default() }),
                songs: songs.iter().map(|id| song(id)).collect(), ..Default::default()
            });
            ctl.sync_download_button();
            view.get_download_state()
        };
        assert_eq!((page(Some(FLOW)), page(None)), (2, 0));
        ctl.toggle_page_download();
        assert_eq!((view.get_download_state(), page(None), page(Some(FLOW))), (2, 2, 2), "asked for, and it says so");
        assert!(!file(&ctl).exists() && rig.streams.lock().unwrap().len() == 2, "nothing is fetched twice");
        rig.has(FLOW, &[picked("new")]);
        rig.look(&ctl);
        assert_eq!(here(&ctl), ["a", "b", "new"]);
        rig.close(ctl);
        let _ = fs::remove_dir_all(&rig.dir);
    }

    /// The same song, in a downloaded album: it stays, whether the album was downloaded before the
    /// flow or after. That it is wanted is on the disk as soon as the press is over.
    #[test]
    fn a_song_of_a_downloaded_album_stays_when_it_has_left_the_flow() {
        let rig = Rig::new("flow-album");
        let ctl = rig.start();
        let (before, after) = ("song:recording:before".to_string(), "song:recording:after".to_string());
        let album = |ids: &[&String]| {
            ctl.page.replace(crate::pages::PageData { songs: ids.iter().map(|id| song(id)).collect(), ..Default::default() });
            ctl.toggle_page_download();
        };
        album(&[&before]);
        rig.settle(&ctl);
        let first = [before.clone(), after.clone(), picked("one")];
        rig.has(FLOW, &first);
        rig.download_page(&ctl, &first);
        let noted = || String::from_utf8(fs::read(file(&ctl)).unwrap_or_default()).unwrap();
        assert!(noted().contains(&after) && noted().contains(&first[2]) && !noted().contains(&before));
        album(&[&after, &"song:recording:other".to_string()]);
        assert!(!noted().contains(&after) && noted().contains(&first[2]), "before anything came of the press");
        rig.settle(&ctl);
        rig.has(FLOW, &[picked("new")]);
        rig.look(&ctl);
        assert_eq!(here(&ctl), ["after", "before", "new", "other"]);
        rig.close(ctl);
        let _ = fs::remove_dir_all(&rig.dir);
    }

    /// The queue still has them: they play on from this PC, and go at the first look after it has
    /// moved on. Across a restart too, and when it is the flow's page that is read.
    #[test]
    fn the_songs_of_the_queue_stay_until_it_has_moved_on() {
        let rig = Rig::new("flow-queue");
        let ctl = rig.start();
        let first = [picked("one"), picked("two"), picked("three")];
        rig.has(FLOW, &first);
        rig.download_page(&ctl, &first);
        queue(&ctl, &first[..2]);
        rig.has(FLOW, &[picked("new")]);
        rig.look(&ctl);
        assert_eq!(here(&ctl), ["new", "one", "two"]);
        rig.look(&ctl);
        assert_eq!(here(&ctl), ["new", "one", "two"]);
        rig.close(ctl);

        let ctl = rig.start();
        queue(&ctl, &first[1..2]);
        rig.look(&ctl);
        assert_eq!(here(&ctl), ["new", "two"]);
        queue(&ctl, &[]);
        ctl.navigate(Route::Playlist(FLOW.into()));
        rig.until("the page read", || here(&ctl) == ["new"]);
        rig.settle(&ctl);
        rig.close(ctl);
        let _ = fs::remove_dir_all(&rig.dir);
    }

    /// An answer that tells nothing of the flow, or of another list that may want a song, takes
    /// nothing away; nor does a record of them that is gone or can't be read.
    #[test]
    fn what_cannot_be_read_loses_nothing() {
        let rig = Rig::new("flow-unread");
        let ctl = rig.start();
        let first = [picked("one"), picked("two")];
        ctl.keep_downloaded("ferry", true);
        rig.has(FLOW, &first);
        rig.download_page(&ctl, &first);
        for says in [Says::Songs(Vec::new()), Says::Refuses(70), Says::Refuses(0), Says::Breaks, Says::Broken] {
            rig.says(FLOW, says);
            rig.look(&ctl);
            assert_eq!(here(&ctl), ["one", "two"]);
        }
        rig.has(FLOW, &[picked("one")]);
        for says in [Says::Refuses(0), Says::Breaks, Says::Broken] {
            rig.says("ferry", says);
            rig.look(&ctl);
            assert_eq!(here(&ctl), ["one", "two"]);
        }
        assert!(ctl.saver.flush());
        let (path, kept) = (file(&ctl), fs::read(file(&ctl)).unwrap());
        rig.close(ctl);
        // The other list is gone from the server: it wants nothing.
        rig.says("ferry", Says::Refuses(70));
        for damaged in [None, Some(&b"{\"brok"[..])] {
            match damaged { Some(bytes) => fs::write(&path, bytes).unwrap(), None => fs::remove_file(&path).unwrap() }
            let ctl = rig.start();
            rig.look(&ctl);
            assert_eq!(here(&ctl), ["one", "two"]);
            rig.close(ctl);
        }
        fs::write(&path, kept).unwrap();
        let ctl = rig.start();
        rig.look(&ctl);
        assert_eq!(here(&ctl), ["one"], "and with all of it read, it goes");
        rig.close(ctl);
        let _ = fs::remove_dir_all(&rig.dir);
    }

    /// Left while still to come: it is not asked for any more, nor said to have failed; and what
    /// the queue held back goes, once the flow is no longer downloaded, all the same.
    #[test]
    fn one_still_to_come_is_let_go_and_so_is_what_a_removed_flow_left_behind() {
        let rig = Rig::new("flow-coming");
        let ctl = rig.start();
        let first = [picked("one"), picked("two")];
        rig.has(FLOW, &first);
        rig.download_page(&ctl, &first[..1]);
        rig.hold.store(true, Ordering::Relaxed);
        ctl.sync_collections();
        rig.until("two on its way", || ctl.downloads.borrow().to_come(&first[1]));
        rig.has(FLOW, &[picked("new")]);
        ctl.sync_collections();
        rig.until("two let go", || !ctl.downloads.borrow().to_come(&first[1]));
        rig.hold.store(false, Ordering::Relaxed);
        rig.settle(&ctl);
        assert_eq!(here(&ctl), ["new"]);
        assert!(ctl.downloads.borrow().failed.is_empty() && !ctl.downloads.borrow().cancelled.contains(&first[1]));

        // "new" is in the queue as it leaves; then the flow's downloads are removed.
        queue(&ctl, &[picked("new")]);
        rig.has(FLOW, &[picked("newer")]);
        rig.look(&ctl);
        assert_eq!(here(&ctl), ["new", "newer"]);
        ctl.confirm_remove_downloads(vec![picked("newer")], Some(FLOW.into()));
        ctl.prompt_confirmed("");
        rig.settle(&ctl);
        rig.look(&ctl);
        assert_eq!(here(&ctl), ["new"], "it may be playing");
        queue(&ctl, &[]);
        rig.look(&ctl);
        assert_eq!(here(&ctl), Vec::<String>::new());
        assert!(ctl.saver.flush() && !file(&ctl).exists(), "nothing left to tell of");
        assert_eq!(*rig.streams.lock().unwrap(), ["one", "two", "new", "newer"], "each asked for once");
        rig.close(ctl);
        let _ = fs::remove_dir_all(&rig.dir);
    }
}
