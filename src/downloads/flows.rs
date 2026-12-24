//! Songs that have left a downloaded flow (a playlist Aurral fills by itself).
//!
//! Aurral throws a flow's songs away and picks others, every week or whenever it is asked to.
//! What left a flow kept downloaded is taken off this PC at the first look at the kept lists
//! after the queue has moved on from it, as on the phone.
//!
//! **Only a song noted as fetched for a flow's sake alone ever goes**, whatever its id (liked, a
//! flow's song is given an id of the library's within seconds): `downloads-for-flows-<account>.json`
//! says which flow each was fetched for. Without that note (lost, damaged, or never made) it
//! stays. It is never made for a song that is here already, and is taken back when the person asks
//! for the song (by itself, among others, or with its album), or if its file turns out to be in the
//! folder already; and when the song leaves the flow while a kept list of the person's own has it,
//! or is put into one here. One that another kept flow has stays while it has it. Nothing goes on an
//! answer that says nothing: a list that couldn't be read, or a flow with no songs, which is one being
//! filled.
//!
//! **A wanted song must never be left looking like a flow's.** So the note is taken back on the
//! disk before the press does anything else; and making one, or losing one, is in passing: at
//! worst a song stays.

use super::*;
use crate::config::Durable;
use nexus_core::renamed::NewIds;

fn file(settings: &Path, account: &str) -> PathBuf {
    settings.with_file_name(format!("downloads-for-flows-{account}.json"))
}

/// Why some songs are to be downloaded.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum For<'a> {
    /// The person asked for them, by themselves or among others chosen: they are never let go.
    Themselves,
    /// They are in this list, which is kept downloaded.
    List(&'a str),
    /// They were asked for before, for whatever it was.
    Again,
}

/// The songs fetched for a flow, and what the look under way has heard.
#[derive(Default)]
pub(super) struct Flows {
    /// By song, the flow it was fetched for. Empty: that flow's downloads have been removed since,
    /// and the song waits only for the queue.
    songs: HashMap<String, String>,
    /// What each kept list answered: its songs, or that it couldn't be read.
    heard: HashMap<String, Option<HashSet<String>>>,
}

impl Flows {
    pub(super) fn of(settings: &Path, account: &str) -> Flows {
        let songs = fs::read(file(settings, account)).ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
        Flows { songs, heard: HashMap::new() }
    }

    pub(super) fn any(&self) -> bool {
        !self.songs.is_empty()
    }

    pub(super) fn look_begins(&mut self) {
        self.heard.clear();
    }

    /// Of `flow`'s own list, or `None` if it tells nothing of what is in it.
    fn believed(&self, flow: &str) -> Option<&HashSet<String>> {
        self.heard.get(flow)?.as_ref().filter(|songs| !songs.is_empty())
    }

    /// Which songs may go now: each has left the flow it was fetched for, is in no kept list, and
    /// is not in the queue. None until every kept list has answered; a list that isn't a flow and
    /// couldn't be read may want any of them.
    fn leaving(&self, kept: &[String], queued: &HashSet<&str>) -> Vec<String> {
        let answered = kept.iter().all(|list| match self.heard.get(list) {
            Some(songs) => songs.is_some() || nexus_core::playlists::read_only(list),
            None => false,
        });
        if !answered {
            return Vec::new();
        }
        self.songs.iter().filter(|(song, flow)| {
            // (A flow that is not kept, and wasn't seen to be given up: its list may be one that
            // couldn't be read.)
            (flow.is_empty() || kept.contains(flow) && self.believed(flow).is_some())
                && !queued.contains(song.as_str())
                && !self.heard.values().flatten().any(|songs| songs.contains(*song))
        }).map(|(song, _)| song.clone()).collect()
    }

    /// Those that have left the flow they were fetched for while a kept list of the person's own has
    /// them: that list's from now on, and they stay as its other songs do.
    fn passed_on(&self, kept: &[String]) -> Vec<String> {
        let own: Vec<&HashSet<String>> = kept.iter().filter(|list| !nexus_core::playlists::read_only(list))
            .filter_map(|list| self.heard.get(list)?.as_ref()).collect();
        self.songs.iter().filter(|(song, flow)| {
            let left = flow.is_empty() || self.believed(flow).is_some_and(|songs| !songs.contains(*song));
            left && own.iter().any(|songs| songs.contains(*song))
        }).map(|(song, _)| song.clone()).collect()
    }

    /// The notes once the downloads have these new `ids`: a note goes along with its song. None:
    /// there is none to change. `coming`: the songs that were to be fetched under one of the ids. If
    /// one of those was wanted for more than a flow's sake, so is the download that is it now.
    pub(super) fn under_new_ids(&self, ids: &NewIds, coming: &[String]) -> Option<HashMap<String, String>> {
        if !self.songs.keys().any(|song| ids.stops(song)) {
            return None;
        }
        let wanted = |id: &str| !self.songs.contains_key(id) && coming.iter().any(|song| song == id);
        Some(self.songs.iter().filter_map(|(song, flow)| {
            let now = ids.now(song);
            // (One that had its note as it was fetched, under an id that is another download's now.)
            let stays = if now == song { !ids.stops(song) } else { !wanted(now) };
            stays.then(|| (now.to_owned(), flow.clone()))
        }).collect())
    }
}

impl Downloads {
    /// Whether a song is downloaded for more than a flow's sake: asked for, or in `list`, which is
    /// kept downloaded. Only then does a page or a choice of songs count as downloaded.
    pub(crate) fn stays(&self, id: &str, list: Option<&str>) -> bool {
        self.own(id).is_some_and(|id| !self.flows.songs.contains_key(id) || list.is_some_and(|list| self.collections.iter().any(|kept| kept == list)))
    }
}

impl Controller {
    /// `durable`: whether it waits for the disk, as a note taken back does. That can't be written
    /// (a full disk): the notes are given up, and no song goes.
    fn save_flows(&self, downloads: &Downloads, durable: Durable) {
        if downloads.account.is_empty() { return; }
        let path = file(&self.paths.settings, &downloads.account);
        let written = !downloads.flows.songs.is_empty() && serde_json::to_vec(&downloads.flows.songs)
            .is_ok_and(|json| crate::config::write_whole(&path, &json, durable, &crate::config::REPLACING).is_ok());
        if !written {
            let _ = crate::config::remove_surely(&path);
        }
    }

    /// Takes the notes of all songs that get or give up an id off the disk. Gives back those there were.
    pub(super) fn take_notes_off(&self, downloads: &mut Downloads, ids: &NewIds) -> HashMap<String, String> {
        let others = downloads.flows.songs.iter().filter(|(song, _)| !ids.stops(song)).map(|(song, flow)| (song.clone(), flow.clone())).collect();
        let before = std::mem::replace(&mut downloads.flows.songs, others);
        self.save_flows(downloads, Durable::Flushed);
        before
    }

    pub(super) fn put_notes(&self, downloads: &mut Downloads, notes: HashMap<String, String>) {
        downloads.flows.songs = notes;
        self.save_flows(downloads, Durable::InPassing);
    }

    /// Asked for by the person: no longer a flow's, whatever becomes of the flow. Says whether one
    /// was.
    pub(super) fn asked_for_themselves(&self, downloads: &mut Downloads, songs: &[Song], durable: Durable) -> bool {
        let before = downloads.flows.songs.len();
        for song in songs {
            let id = downloads.own(&song.id).unwrap_or(&song.id).to_owned();
            downloads.flows.songs.remove(&id);
        }
        let taken = before != downloads.flows.songs.len();
        if taken { self.save_flows(downloads, durable); }
        taken
    }

    /// `list`, a flow, has these songs: one that its removal left behind (`flow_given_up`) is its
    /// own again.
    pub(super) fn in_it_again(&self, downloads: &mut Downloads, list: &str, songs: &[Song]) {
        if !nexus_core::playlists::read_only(list) { return; }
        let mut some = false;
        for song in songs {
            let id = downloads.own(&song.id).unwrap_or(&song.id).to_owned();
            if let Some(flow) = downloads.flows.songs.get_mut(&id).filter(|flow| flow.is_empty()) {
                list.clone_into(flow);
                some = true;
            }
        }
        if some { self.save_flows(downloads, Durable::InPassing); }
    }

    /// `songs`, of which none is here or on its way, are to be fetched because `list` has them.
    pub(super) fn fetched_for(&self, downloads: &mut Downloads, list: &str, songs: &[Song]) {
        if !nexus_core::playlists::read_only(list) {
            // (Fetched for the person's own list: it stays when it leaves that, as ever.)
            self.asked_for_themselves(downloads, songs, Durable::InPassing);
            return;
        }
        let mut new = false;
        // (One that waits for the server, or failed, and is not noted was asked for by itself.)
        let asked: HashSet<String> = downloads.held.iter().chain(downloads.failed.iter().map(|(song, _)| song)).map(|song| song.id.clone())
            .filter(|id| !downloads.flows.songs.contains_key(id)).collect();
        for song in songs.iter().filter(|song| !asked.contains(&song.id)) {
            new |= downloads.flows.songs.insert(song.id.clone(), list.into()).as_deref() != Some(list);
        }
        if new { self.save_flows(downloads, Durable::InPassing); }
    }

    /// The person removed this list's downloads: what the queue still held back goes too, once it
    /// may.
    pub(super) fn flow_given_up(&self, list: &str) {
        let mut downloads = self.downloads.borrow_mut();
        let mut some = false;
        for flow in downloads.flows.songs.values_mut().filter(|flow| *flow == list) {
            flow.clear();
            some = true;
        }
        if some { self.save_flows(&downloads, Durable::InPassing); }
    }

    /// What a kept list answered in the look under way: its songs, or that it couldn't be read.
    pub(super) fn list_heard(self: &Rc<Self>, list: String, songs: Option<HashSet<String>>) {
        {
            let mut downloads = self.downloads.borrow_mut();
            // (The flow may name a song by an id that its download had before.)
            let songs: Option<HashSet<String>> = songs.map(|songs| songs.into_iter().map(|id| downloads.own(&id).map_or(id.clone(), str::to_owned)).collect());
            downloads.flows.heard.insert(list, songs);
        }
        self.let_go();
    }

    /// The page of a kept list was read. If songs may have left it, all the kept lists are looked
    /// at, as whether they may go hangs on the others too.
    pub(crate) fn flow_page_read(self: &Rc<Self>, list: &str, songs: &[Song]) {
        let look = {
            let (downloads, playback) = (self.downloads.borrow(), self.playback.borrow());
            let of_it = |song: &&String| downloads.flows.songs.get(*song).is_some_and(|flow| flow == list);
            !songs.is_empty() && downloads.collections.iter().any(|kept| kept == list)
                && downloads.flows.songs.keys().filter(of_it).any(|id| {
                    !songs.iter().chain(&playback.queue).any(|song| downloads.own(&song.id) == Some(id.as_str()))
                })
        };
        if look { self.read_collections(false); }
    }

    /// Takes off this PC what may go (`Flows::leaving`), if all is known by now.
    pub(super) fn let_go(self: &Rc<Self>) {
        if self.downloads_held(Asked::Removal, true) { return; }
        {
            let mut downloads = self.downloads.borrow_mut();
            let passed_on = downloads.flows.passed_on(&downloads.collections);
            if !passed_on.is_empty() {
                downloads.flows.songs.retain(|song, _| !passed_on.contains(song));
                self.save_flows(&downloads, Durable::InPassing);
            }
        }
        let ids = {
            let (downloads, playback) = (self.downloads.borrow(), self.playback.borrow());
            if downloads.unreadable { return; }
            let queued = playback.queue.iter().map(|song| downloads.own(&song.id).unwrap_or(&song.id)).collect();
            downloads.flows.leaving(&downloads.collections, &queued)
        };
        if ids.is_empty() { return; }
        {
            let mut downloads = self.downloads.borrow_mut();
            for id in &ids {
                downloads.remove(id);
                downloads.flows.songs.remove(id);
            }
            self.save_flows(&downloads, Durable::InPassing);
        }
        self.stop_downloads(&ids);
    }
}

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
            self.events.rest(ctl);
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

    /// The list of downloads was lost, and a flow has a song the person had downloaded: its file is
    /// taken as it is, and stays when the song has left the flow.
    #[test]
    fn a_song_whose_file_was_here_before_the_flow_had_it_stays() {
        let rig = Rig::new("flow-found");
        let ctl = rig.start();
        let ours = "song:recording:ours".to_string();
        ctl.download_songs(vec![song(&ours)]);
        rig.settle(&ctl);
        let list = { let downloads = ctl.downloads.borrow(); index_file(&downloads.dir, &downloads.account) };
        rig.close(ctl);
        fs::remove_file(&list).unwrap();

        let ctl = rig.start();
        assert!(ctl.downloads.borrow().is_empty());
        let first = [ours, picked("one")];
        rig.has(FLOW, &first);
        rig.download_page(&ctl, &first);
        assert_eq!(here(&ctl), ["one", "ours"]);
        rig.has(FLOW, &[picked("new")]);
        rig.look(&ctl);
        assert_eq!(here(&ctl), ["new", "ours"]);
        assert_eq!(*rig.streams.lock().unwrap(), ["ours", "one", "new"], "the file that was here was taken as it is");
        rig.close(ctl);
        let _ = fs::remove_dir_all(&rig.dir);
    }

    /// Another kept list has the song as it leaves the flow: from then on it is that list's, and stays
    /// when it leaves that, as all that list's songs do.
    #[test]
    fn a_song_that_left_the_flow_while_another_kept_list_had_it_is_that_lists() {
        let rig = Rig::new("flow-then-liked");
        let ctl = rig.start();
        let first = [picked("one"), picked("liked")];
        rig.has(FLOW, &first);
        rig.download_page(&ctl, &first);
        ctl.keep_downloaded(LIKED, true);
        rig.has(LIKED, &[picked("liked")]);
        rig.look(&ctl);
        assert!(ctl.downloads.borrow().flows.songs.contains_key(&picked("liked")), "still in the flow, and here for it");
        rig.has(FLOW, &[picked("new")]);
        rig.look(&ctl);
        assert_eq!(here(&ctl), ["liked", "new"]);
        rig.has(LIKED, &[]);
        rig.look(&ctl);
        assert_eq!(here(&ctl), ["liked", "new"]);
        rig.close(ctl);
        let _ = fs::remove_dir_all(&rig.dir);
    }

    /// Put into another kept list by the person, after that list had answered in the look that
    /// finds the song gone from the flow: it isn't taken away to be fetched again.
    #[test]
    fn a_song_put_into_a_kept_list_during_the_look_stays() {
        let rig = Rig::new("flow-added");
        let ctl = rig.start();
        let first = [picked("one"), picked("added")];
        ctl.keep_downloaded("ferry", true);
        rig.has(FLOW, &first);
        rig.download_page(&ctl, &first);
        rig.has(FLOW, &[picked("new")]);
        // (The other list answers as it was before the press.)
        assert!(ctl.adding_to_kept("ferry", &[song(&picked("added"))]));
        rig.look(&ctl);
        assert_eq!(here(&ctl), ["added", "new"]);
        rig.close(ctl);
        let _ = fs::remove_dir_all(&rig.dir);
    }

    /// Asked for by itself, and it failed for good. That a flow then brings it doesn't make it the
    /// flow's.
    #[test]
    fn a_song_that_had_failed_when_asked_for_by_itself_stays() {
        let rig = Rig::new("flow-failed");
        let ctl = rig.start();
        ctl.downloads.borrow_mut().failed.push((song(&picked("asked")), "No".into()));
        let first = [picked("one"), picked("asked")];
        rig.has(FLOW, &first);
        rig.download_page(&ctl, &first);
        assert_eq!(here(&ctl), ["asked", "one"]);
        rig.has(FLOW, &[picked("new")]);
        rig.look(&ctl);
        assert_eq!(here(&ctl), ["asked", "new"]);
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
