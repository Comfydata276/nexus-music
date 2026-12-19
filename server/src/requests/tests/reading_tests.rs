//! A Lidarr that reads its artists in a few at a time and lists their albums only then, with
//! an import's artists in its line and a request made by hand beside them.

use super::*;

mod at_risk_tests;
mod passing_error_tests;
mod taken_up_tests;
mod way_back_tests;

/// Artist `i` is number 100 + i, with "BatchAlbum" (200 + i), "BatchOther" (300 + i), which
/// nobody asks for, and "BatchSingle" (400 + i) and "BatchFlip" (500 + i), two singles.
struct Artist {
    number: i64,
    added: bool,
    profile: i64,
    new_releases: String,
    /// What it was added with, marked when it has been read in for the first time.
    named: Option<Vec<String>>,
    /// What was wanted when Lidarr began to read it in: written back at the end, as Lidarr
    /// 3.1.6 does, whatever was marked meanwhile.
    was: Option<Vec<i64>>,
    albums: Vec<Album>,
}

struct Album {
    number: i64,
    title: &'static str,
    listed: bool,
    wanted: bool,
}

pub(super) struct ReadingIn {
    artists: Vec<Artist>,
    /// The artists in Lidarr's line, and since when and for how long each is being read in.
    line: Vec<(i64, Option<(Instant, Duration)>)>,
    at_once: usize,
    each: Duration,
    /// When true, artists enter "started" up to `at_once` (and list early if `lists_early`),
    /// but none complete until released by the test.
    hold: bool,
    /// Lists an artist's albums as it begins with them, and marks them at the end all the same.
    lists_early: bool,
    /// The albums searched for, each time.
    searched: Vec<i64>,
    /// The artists it was asked to read in again, each time.
    read_again: Vec<i64>,
    /// How many others Lidarr still had when each artist was added, by artist.
    had_left: Vec<(i64, usize)>,
}

const SINGLES: i64 = 2;

fn artist_id(number: i64) -> String {
    format!("40000000-0000-4000-8000-{:012}", number - 100)
}

fn album_id(number: i64) -> String {
    format!("50000000-0000-4000-8000-{number:012}")
}

impl ReadingIn {
    fn new(artists: i64, known: &[i64], each: Duration) -> Self {
        let artists = (1..=artists).map(|i| {
            let added = known.contains(&i);
            let albums = [(200, "BatchAlbum"), (300, "BatchOther"), (400, "BatchSingle"), (500, "BatchFlip")].into_iter()
                .map(|(from, title)| Album { number: from + i, title, listed: added && from < 400, wanted: false }).collect();
            Artist { number: 100 + i, added, profile: 1, new_releases: "all".into(), named: None, was: None, albums }
        }).collect();
        Self { artists, line: Vec::new(), at_once: 2, each, hold: false, lists_early: false, searched: Vec::new(), read_again: Vec::new(), had_left: Vec::new() }
    }

    fn artist(&mut self, number: i64) -> &mut Artist {
        self.artists.iter_mut().find(|artist| artist.number == number).unwrap()
    }

    fn album(&mut self, number: i64) -> &mut Album {
        self.artists.iter_mut().flat_map(|artist| &mut artist.albums).find(|album| album.number == number).unwrap()
    }

    fn wanted(&self) -> Vec<i64> {
        let mut wanted: Vec<_> = self.artists.iter().flat_map(|artist| &artist.albums).filter(|album| album.wanted).map(|album| album.number).collect();
        wanted.sort_unstable();
        wanted
    }

    /// Lidarr's own work up to now.
    fn go_on(&mut self) {
        // A test may have begun a reading, or dropped one, itself.
        for artist in &mut self.artists {
            let being_read = self.line.iter().any(|(number, at)| *number == artist.number && at.is_some());
            artist.was = being_read.then(|| artist.was.take().unwrap_or_else(|| artist.wanted()));
        }
        let mut free = None;
        loop {
            let each = self.each;
            let next = self.line.iter().filter(|(_, at)| at.is_some()).count() < self.at_once;
            if next && let Some((number, at)) = self.line.iter_mut().find(|(_, at)| at.is_none()) {
                *at = Some((free.take().unwrap_or_else(Instant::now), each));
                let (number, early) = (*number, self.lists_early);
                let artist = self.artist(number);
                if early { artist.list(); }
                artist.was = Some(artist.wanted());
                continue;
            }
            if self.hold {
                return;
            }
            let ended = self.line.iter().enumerate().filter_map(|(at, (_, since))| since.map(|(since, each)| (since + each, at))).min();
            let Some((end, at)) = ended.filter(|(end, _)| *end <= Instant::now()) else { return };
            let (number, _) = self.line.remove(at);
            free = Some(end);
            let artist = self.artist(number);
            let was = artist.was.take().unwrap();
            artist.albums.iter_mut().for_each(|album| album.wanted &= was.contains(&album.number));
            artist.list();
            if let Some(named) = artist.named.take() {
                artist.albums.iter_mut().for_each(|album| album.wanted = named.contains(&album_id(album.number)));
            }
        }
    }

    pub(super) fn answer(&mut self, request: &Question, target: &str) -> Option<Value> {
        self.go_on();
        let input = || serde_json::from_slice::<Value>(&request.body).unwrap();
        let number = |text: &str| text.parse::<i64>().ok();
        Some(match (request.method.as_str(), target) {
            ("GET", "artist") => json!(self.artists.iter().filter(|artist| artist.added).map(Artist::record).collect::<Vec<_>>()),
            ("GET", "command") => json!(self.line.iter().enumerate().map(|(id, (number, at))| json!({
                "id": id + 1, "name": "RefreshArtist", "status": if at.is_some() { "started" } else { "queued" }, "body": { "artistIds": [number] }
            })).chain(self.searched.iter().map(|album| json!({ "name": "AlbumSearch", "status": "completed", "body": { "albumIds": [album] } })))
                .collect::<Vec<_>>()),
            ("GET", "metadataprofile") => {
                let profile = |id, name, list: &[&str]| json!({ "id": id, "name": name, "primaryAlbumTypes":
                    list.iter().map(|kind| json!({ "allowed": true, "albumType": { "name": kind } })).collect::<Vec<_>>() });
                json!([profile(1, "Standard", &["Album"]), profile(SINGLES, "Albums, EPs and singles", &["Album", "Single"])])
            }
            ("POST", "artist") => {
                let input = input();
                let left = self.line.len();
                let artist = self.artists.iter_mut().find(|artist| input["foreignArtistId"] == artist_id(artist.number)).unwrap();
                assert!(!artist.added, "added twice");
                artist.added = true;
                artist.profile = input["metadataProfileId"].as_i64().unwrap();
                artist.new_releases = input["monitorNewItems"].as_str().unwrap().into();
                artist.named = Some(input["addOptions"]["albumsToMonitor"].as_array().into_iter().flatten().map(|id| id.as_str().unwrap().into()).collect());
                let (number, record) = (artist.number, artist.record());
                self.had_left.push((number, left));
                self.line.push((number, None));
                record
            }
            ("PUT", "album/monitor") => {
                let input = input();
                for id in input["albumIds"].as_array().unwrap() {
                    self.album(id.as_i64().unwrap()).wanted = input["monitored"].as_bool().unwrap();
                }
                json!({})
            }
            ("POST", "command") => {
                let input = input();
                if input["name"] == "RefreshArtist" {
                    let artist = input["artistId"].as_i64().unwrap();
                    self.read_again.push(artist);
                    self.line.push((artist, None));
                }
                self.searched.extend(input["albumIds"].as_array().into_iter().flatten().filter_map(Value::as_i64));
                json!({ "id": 100 })
            }
            ("GET", search) if search.starts_with("album/lookup?term=Batch") => json!(self.artists.iter().flat_map(|artist| {
                artist.albums.iter().filter(|album| search.contains(&format!("{}{:02}", album.title, artist.number - 100)))
                    .map(|album| album.record(artist)).collect::<Vec<_>>()
            }).collect::<Vec<_>>()),
            ("GET", search) if let Some(name) = search.strip_prefix("artist/lookup?term=") =>
                json!(self.artists.iter().map(Artist::record).filter(|artist| artist["artistName"] == name).collect::<Vec<_>>()),
            ("GET", path) if let Some(of) = path.strip_prefix("album?artistId=").and_then(number) => {
                let artist = self.artist(of);
                json!(artist.albums.iter().filter(|album| album.listed).map(|album| album.record(artist)).collect::<Vec<_>>())
            }
            ("GET", path) if let Some(of) = path.strip_prefix("album/").and_then(number) => {
                let artist = self.artists.iter().find(|artist| artist.albums.iter().any(|album| album.number == of)).unwrap();
                artist.albums.iter().find(|album| album.number == of).unwrap().record(artist)
            }
            ("GET", path) if let Some(of) = path.strip_prefix("artist/").and_then(number) => self.artist(of).record(),
            ("PUT", path) if let Some(of) = path.strip_prefix("artist/").and_then(number) => {
                let input = input();
                let artist = self.artist(of);
                artist.new_releases = input["monitorNewItems"].as_str().unwrap().into();
                let profile = input["metadataProfileId"].as_i64().unwrap();
                if std::mem::replace(&mut artist.profile, profile) != profile {
                    self.line.push((of, None));
                }
                json!({})
            }
            _ => return None,
        })
    }
}

impl Artist {
    fn record(&self) -> Value {
        json!({ "id": if self.added { self.number } else { 0 }, "artistName": format!("BatchArtist{:02}", self.number - 100), "monitored": true,
            "foreignArtistId": artist_id(self.number), "monitorNewItems": self.new_releases, "metadataProfileId": self.profile })
    }

    fn wanted(&self) -> Vec<i64> {
        self.albums.iter().filter(|album| album.wanted).map(|album| album.number).collect()
    }

    /// What its profile lists is listed; of what it already had, what is new is wanted if
    /// Lidarr takes new releases of theirs.
    fn list(&mut self) {
        let (singles, take) = (self.profile == SINGLES, self.named.is_none() && self.new_releases == "all");
        for album in self.albums.iter_mut().filter(|album| !album.listed && (singles || album.number < 400)) {
            album.listed = true;
            album.wanted = take;
        }
    }
}

impl Album {
    fn record(&self, artist: &Artist) -> Value {
        let mut record = album(self.wanted);
        record["id"] = json!(if self.listed { self.number } else { 0 });
        record["title"] = json!(format!("{}{:02}", self.title, artist.number - 100));
        record["foreignAlbumId"] = json!(album_id(self.number));
        record["albumType"] = json!(if self.number < 400 { "Album" } else { "Single" });
        record["artistId"] = json!(if artist.added { artist.number } else { 0 });
        record["artist"] = artist.record();
        record
    }
}

/// Which of an artist's releases, by hand.
fn by_hand(server: &TestServer, who: &Person, title: &str, i: i64) -> Change {
    let search = Search::new(&format!("{title}{i:02} BatchArtist{i:02}")).unwrap();
    let Answer::FoundAny { albums, .. } = server.call(who, Call::FindAny { search, after: None }) else { panic!("no offer") };
    assert_eq!(albums.len(), 1);
    Change::Request { offer: albums[0].album.clone() }
}

fn within(seconds: u64, what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(seconds);
    while !done() {
        assert!(Instant::now() < until, "{what} did not happen");
        thread::sleep(Duration::from_millis(20));
    }
}

fn ended(server: &TestServer, who: &Person, job: JobId, seconds: u64) -> Result<Completed, Refusal> {
    let until = Instant::now() + Duration::from_secs(seconds);
    loop {
        match server.call(who, Call::After { job }) {
            Answer::Done { result } => return Ok(result),
            Answer::Failed { reason, .. } => return Err(reason),
            Answer::Working => assert!(Instant::now() < until, "the job did not end"),
            other => panic!("unexpected answer: {other:?}"),
        }
        thread::sleep(Duration::from_millis(40));
    }
}

/// Starts the import of artists 1 to `lines`, all new to Lidarr, and waits until it has
/// asked for every one of them: the first is read in at once, the rest take `each`.
fn all_asked_for(lidarr: &MockLidarr, server: &TestServer, who: &Person, lines: u16, each: Duration) -> JobId {
    let import = begun(server.call(who, begin(1, import_of(1..=i64::from(lines)))));
    let reading = |look: &dyn Fn(&mut ReadingIn) -> bool| look(lock(&lidarr.state).reading_in.as_mut().unwrap());
    within(20, "the first artist read in", || reading(&|state| state.artist(101).albums[0].listed));
    reading(&|state| { state.each = each; true });
    within(40, "every artist asked for", || in_batch(server, who, import).iter().all(|line| matches!(line, BatchLineProgress::Asked { .. })));
    import
}

/// Freezes Lidarr's in-progress readings until [`release_reading`] is called.
fn hold_reading(lidarr: &MockLidarr) {
    let mut state = lock(&lidarr.state);
    let reading = state.reading_in.as_mut().unwrap();
    reading.hold = true;
    reading.go_on();
}

/// Lets held Lidarr readings complete with duration `each` (preserving long > 60 s holds).
fn release_reading(lidarr: &MockLidarr, each: Duration) {
    let mut state = lock(&lidarr.state);
    let reading = state.reading_in.as_mut().unwrap();
    reading.hold = false;
    reading.each = each;
    let now = Instant::now();
    for (_, at) in &mut reading.line {
        if let Some((since, dur)) = at
            && *dur <= 60 * SECOND
        {
            *since = now;
            *dur = each;
        }
    }
    reading.go_on();
}

/// Starts the import of artists 1 to `lines`, all new to Lidarr, and waits until every one
/// has been asked for while Lidarr holds the remaining artists until [`release_reading`].
fn all_asked_for_held(lidarr: &MockLidarr, server: &TestServer, who: &Person, lines: u16) -> JobId {
    let import = begun(server.call(who, begin(1, import_of(1..=i64::from(lines)))));
    let reading = |look: &dyn Fn(&mut ReadingIn) -> bool| look(lock(&lidarr.state).reading_in.as_mut().unwrap());
    within(40, "the first artist read in", || {
        reading(&|state| {
            state.go_on();
            state.artist(101).albums[0].listed
                && !state.line.iter().any(|(number, _)| *number == 101)
        })
    });
    reading(&|state| { state.hold = true; state.go_on(); true });
    within(60, "every artist asked for", || in_batch(server, who, import).iter().all(|line| matches!(line, BatchLineProgress::Asked { .. })));
    import
}

fn start(lidarr: &MockLidarr, name: &str, state: ReadingIn) -> (TestServer, [Person; 2]) {
    lock(&lidarr.state).reading_in = Some(state);
    let (server, [admin, member, other]) = TestServer::start(name, Some(endpoint(lidarr.address)));
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let people = [server.redeem(member, 2, ""), server.redeem(other, 3, "")];
    (server, people)
}

const SECOND: Duration = Duration::from_secs(1);

fn had_left(lidarr: &MockLidarr, artist: i64) -> Option<usize> {
    lock(&lidarr.state).reading_in.as_ref().unwrap().had_left.iter().find(|(known, _)| *known == artist).map(|(_, left)| *left)
}

/// What Lidarr has now: how many artists in its line, and what is wanted.
fn lidarr_now(lidarr: &MockLidarr) -> (usize, Vec<i64>) {
    let mut state = lock(&lidarr.state);
    let state = state.reading_in.as_mut().unwrap();
    state.go_on();
    (state.line.len(), state.wanted())
}

/// The whole of it at a slow Lidarr's pace, minutes long: a request that stood in Lidarr's
/// line behind the import's artists ended as failed after a minute and a half.
#[test]
#[ignore = "takes five minutes"]
fn s19b_slow_an_album_of_a_new_artist_asked_for_while_lidarr_reads_twenty_in_is_done() {
    let lidarr = MockLidarr::start();
    let (server, [member, _]) = start(&lidarr, "s19b-slow-album", ReadingIn::new(21, &[], SECOND));
    let wanted = by_hand(&server, &member, "BatchAlbum", 21);
    let import = all_asked_for(&lidarr, &server, &member, 20, 20 * SECOND);
    let single = begun(server.call(&member, begin(2, wanted)));
    let single = ended(&server, &member, single, 400);
    let import = ended(&server, &member, import, 400);
    thread::sleep(5 * SECOND);
    assert_eq!((single, import), (Ok(Completed::Requested { placed: true }), Ok(Completed::Batch)));
    assert_eq!(lidarr_now(&lidarr), (0, (201..=221).collect()));
}

/// An album of an artist Lidarr has goes between two artists, and what Lidarr does for the
/// others is nothing to it: it has not to wait for a Lidarr that does nothing at all.
#[test]
fn s19g_an_album_of_a_known_artist_is_asked_for_at_once_while_lidarr_reads_others_in() {
    let lidarr = MockLidarr::start();
    let (server, [member, _]) = start(&lidarr, "s19g-known", ReadingIn::new(13, &[13], SECOND));
    let wanted = by_hand(&server, &member, "BatchAlbum", 13);
    let import = all_asked_for_held(&lidarr, &server, &member, 12);
    let single = begun(server.call(&member, begin(2, wanted)));
    assert_eq!(ended(&server, &member, single, 60), Ok(Completed::Requested { placed: true }));
    assert!(lidarr_now(&lidarr).0 > 2, "Lidarr was done by then");
    assert!(lidarr_now(&lidarr).1.contains(&213));
    assert!(!all_done(&server, &member, import));
    release_reading(&lidarr, Duration::ZERO);
    assert_eq!(ended(&server, &member, import, 120), Ok(Completed::Batch));
    assert_eq!(lidarr_now(&lidarr), (0, (201..=213).collect()));
    assert_eq!(lock(&lidarr.state).reading_in.as_ref().unwrap().searched, [213]);
}

/// Told done, and then lost: Lidarr lists the album as it begins with the artist and marks
/// everything of theirs unwanted as it ends, later than the request waits.
#[test]
#[ignore = "takes three minutes"]
fn s19b_slow_an_album_said_to_be_asked_for_is_still_wanted_when_lidarr_has_read_everything_in() {
    let lidarr = MockLidarr::start();
    let (server, [member, _]) = start(&lidarr, "s19b-slow-lost", ReadingIn { lists_early: true, ..ReadingIn::new(6, &[], SECOND) });
    let wanted = by_hand(&server, &member, "BatchAlbum", 6);
    let import = all_asked_for(&lidarr, &server, &member, 5, 40 * SECOND);
    let single = begun(server.call(&member, begin(2, wanted)));
    assert_eq!(ended(&server, &member, single, 400), Ok(Completed::Requested { placed: true }));
    assert_eq!(ended(&server, &member, import, 400), Ok(Completed::Batch));
    within(120, "Lidarr has read everything in", || lidarr_now(&lidarr).0 == 0);
    assert_eq!(lidarr_now(&lidarr).1, (201..=206).collect::<Vec<_>>());
}

/// A single of an artist Lidarr has: it is listed once Lidarr has read the artist in again,
/// and the "new releases" setting must stay off until then, or Lidarr takes every single.
#[test]
#[ignore = "takes five minutes"]
fn s19b_slow_a_single_asked_for_while_lidarr_reads_twenty_in_brings_no_other_single() {
    let lidarr = MockLidarr::start();
    let (server, [member, _]) = start(&lidarr, "s19b-slow-single", ReadingIn::new(21, &[21], SECOND));
    let wanted = by_hand(&server, &member, "BatchSingle", 21);
    let import = all_asked_for(&lidarr, &server, &member, 20, 20 * SECOND);
    let single = begun(server.call(&member, begin(2, wanted)));
    let single = ended(&server, &member, single, 400);
    let import = ended(&server, &member, import, 400);
    within(120, "Lidarr has read everything in", || lidarr_now(&lidarr).0 == 0);
    assert_eq!((single, import, lidarr_now(&lidarr).1),
        (Ok(Completed::Requested { placed: true }), Ok(Completed::Batch), (201..=220).chain([421]).collect()));
    assert_eq!(lock(&lidarr.state).reading_in.as_mut().unwrap().artist(121).new_releases, "all");
}

#[test]
fn s19b_an_album_of_a_new_artist_waits_for_lidarr_and_one_of_a_known_artist_does_not() {
    let lidarr = MockLidarr::start();
    let (server, [member, other]) = start(&lidarr, "s19b-reading", ReadingIn::new(14, &[12], SECOND));
    let Change::Request { offer } = by_hand(&server, &member, "BatchAlbum", 14) else { unreachable!() };
    let chosen = Change::AddWanting { artist: wire::MusicBrainzId::new(&artist_id(114)).unwrap(), offers: vec![offer] };
    let new = by_hand(&server, &member, "BatchAlbum", 11);
    let known = by_hand(&server, &member, "BatchAlbum", 12);
    let others = by_hand(&server, &other, "BatchAlbum", 13);
    let import = all_asked_for_held(&lidarr, &server, &member, 10);
    let new = begun(server.call(&member, begin(2, new)));
    let others = begun(server.call(&other, begin(2, others)));
    let rooms = requests_of(&server).rooms.clone();
    waiting_for("both wait for Lidarr", || in_line_again(&server, &[new, others]));
    let chosen = begun(server.call(&member, begin(3, chosen)));
    assert_eq!(server.outcome(&member, chosen).map(drop), Ok(()));
    assert!(had_left(&lidarr, 114).is_some_and(|left| left > 2), "the chosen releases did not go ahead");
    lidarr.hold_response(Some(MARKING));
    let known = begun(server.call(&member, begin(4, known)));
    within(40, "the known artist's album is marked", || lock(&lidarr.state).calls.iter().any(|call| call == MARKED));
    assert!(lidarr_now(&lidarr).0 > 2);
    let row = QueueState::BatchWorking { added: 0, total: 10 };
    assert_eq!(states(&server, &member), [(import, row), (known, QueueState::Working), (new, QueueState::Queued)]);
    assert_eq!(states(&server, &other), [(others, QueueState::Queued)]);
    // In line as if never taken up, and not taken up again until Lidarr has been looked at.
    let counts = { let rooms = lock(&rooms); (rooms.jobs.len(), rooms.held.len()) };
    assert_eq!(counts, (2, 2));
    lidarr.hold_response(None);
    assert_eq!(ended(&server, &member, known, 60), Ok(Completed::Requested { placed: true }));
    release_reading(&lidarr, Duration::ZERO);
    for (who, job) in [(&member, new), (&other, others)] {
        assert_eq!(ended(&server, who, job, 120), Ok(Completed::Requested { placed: true }));
        let db = Connection::open(server.root.join("data/nexus.db")).unwrap();
        assert_eq!(read_work(&db, row_id(job).unwrap()).unwrap().returns, 0);
    }
    assert_eq!(ended(&server, &member, import, 120), Ok(Completed::Batch));
    assert!(had_left(&lidarr, 111).is_some_and(|left| left <= 1) && had_left(&lidarr, 113).is_some_and(|left| left <= 1));
    assert_eq!(lidarr_now(&lidarr), (0, (201..=214).collect()));
    assert!(lock(&rooms).held.is_empty());
}

/// Lidarr lists them already, and is to mark them unwanted as it ends with the artist.
#[test]
fn s19b_another_album_of_an_artist_someone_elses_import_just_added_waits_for_lidarr() {
    let lidarr = MockLidarr::start();
    let (server, [member, other]) = start(&lidarr, "s19b-reading-other", ReadingIn { lists_early: true, ..ReadingIn::new(5, &[], SECOND) });
    let wanted = by_hand(&server, &other, "BatchOther", 2);
    let import = all_asked_for_held(&lidarr, &server, &member, 5);
    assert!(lock(&lidarr.state).reading_in.as_mut().unwrap().artist(102).albums[1].listed);
    let wanted = begun(server.call(&other, begin(2, wanted)));
    waiting_for("it waits for Lidarr", || in_line_again(&server, &[wanted]));
    assert_eq!(states(&server, &other), [(wanted, QueueState::Queued)]);
    release_reading(&lidarr, Duration::ZERO);
    assert_eq!(ended(&server, &other, wanted, 120), Ok(Completed::Requested { placed: true }));
    assert_eq!(ended(&server, &member, import, 120), Ok(Completed::Batch));
    assert_eq!(lidarr_now(&lidarr), (0, (201..=205).chain([302]).collect()));
}

#[test]
fn s19b_a_single_waits_for_lidarr_before_its_artists_setting_is_touched() {
    let lidarr = MockLidarr::start();
    let (server, [member, _]) = start(&lidarr, "s19b-reading-single", ReadingIn::new(11, &[11], SECOND));
    let wanted = by_hand(&server, &member, "BatchSingle", 11);
    let import = all_asked_for_held(&lidarr, &server, &member, 10);
    // Lidarr can't be asked whether the artist's profile lists singles: it waits as well.
    for _ in 0..3 { lock(&lidarr.state).failing.push(("GET", "metadataprofile".into(), "500 Internal Server Error")); }
    lidarr.take_calls();
    let single = begun(server.call(&member, begin(2, wanted)));
    waiting_for("the single waits", || in_line_again(&server, &[single]));
    assert!(!lock(&lidarr.state).calls.iter().any(|call| call == "PUT artist/111"));
    release_reading(&lidarr, Duration::ZERO);
    within(60, "the setting is turned off", || lock(&lidarr.state).calls.iter().any(|call| call == "PUT artist/111"));
    assert!(lidarr_now(&lidarr).0 <= 1, "Lidarr still had others to read in");
    assert_eq!(ended(&server, &member, single, 120), Ok(Completed::Requested { placed: true }));
    assert_eq!(ended(&server, &member, import, 120), Ok(Completed::Batch));
    assert_eq!(lidarr_now(&lidarr), (0, (201..=210).chain([411]).collect()));
    assert_eq!(lock(&lidarr.state).reading_in.as_mut().unwrap().artist(111).new_releases, "all");
}

/// It would go between two artists, and could only not be asked about: it has not to wait for
/// Lidarr to be done with all of them.
#[test]
fn s19c_an_ordinary_album_held_by_a_failed_read_goes_at_the_next_look_lidarr_answers() {
    let lidarr = MockLidarr::start();
    let (server, [member, other]) = start(&lidarr, "s19c-unread", ReadingIn::new(14, &[13], SECOND));
    let lines = kept_lines(&server);
    let known = by_hand(&server, &member, "BatchAlbum", 13);
    let new = by_hand(&server, &other, "BatchAlbum", 14);
    let import = all_asked_for_held(&lidarr, &server, &member, 12);
    let new = begun(server.call(&other, begin(2, new)));
    waiting_for("the new artist's album waits", || in_line_again(&server, &[new]));
    // Each time it is read again as well.
    for _ in 0..3 { lock(&lidarr.state).failing.push(("GET", "album?artistId=113".into(), "500 Internal Server Error")); }
    let known = begun(server.call(&member, begin(2, known)));
    waiting_for("the ordinary album waits too", || in_line_again(&server, &[new, known]));
    lidarr.hold_response(Some(MARKING));
    within(40, "the ordinary album has its turn again", || lock(&lidarr.state).calls.iter().any(|call| call == MARKED));
    assert!(lidarr_now(&lidarr).0 > 2, "Lidarr was done by then");
    assert_eq!(states(&server, &member)[1], (known, QueueState::Working));
    // The other was let wait, and has not had to find out again that it must.
    assert!(in_line_again(&server, &[new]));
    assert_eq!(lock(&lines).iter().filter(|line| line.ends_with("waits for an import")).count(), 2);
    lidarr.hold_response(None);
    assert_eq!(ended(&server, &member, known, 60), Ok(Completed::Requested { placed: true }));
    assert_eq!(kept(&server, known).1, 0);
    release_reading(&lidarr, Duration::ZERO);
    assert_eq!(ended(&server, &other, new, 120), Ok(Completed::Requested { placed: true }));
    assert_eq!(kept(&server, new).1, 0);
    assert_eq!(ended(&server, &member, import, 120), Ok(Completed::Batch));
    assert_eq!(lidarr_now(&lidarr), (0, (201..=214).collect()));
}

#[test]
fn s19b_with_no_import_at_work_a_busy_lidarr_holds_nobody() {
    let lidarr = MockLidarr::start();
    let mut state = ReadingIn::new(12, &[1, 2, 3, 4, 5, 6], SECOND);
    state.line = (101..=106).map(|artist| (artist, None)).collect();
    state.hold = true;
    let (server, [member, _]) = start(&lidarr, "s19b-reading-alone", state);
    let wanted = by_hand(&server, &member, "BatchAlbum", 11);
    let single = begun(server.call(&member, begin(2, wanted)));
    waiting_for("the artist was added", || had_left(&lidarr, 111).is_some_and(|left| left > 2));
    release_reading(&lidarr, Duration::ZERO);
    assert_eq!(ended(&server, &member, single, 60), Ok(Completed::Requested { placed: true }));
    assert_eq!(lidarr_now(&lidarr), (0, vec![211]));
}

#[test]
fn s19b_the_wait_for_lidarr_ends_with_the_import_whatever_lidarr_is_still_at() {
    let lidarr = MockLidarr::start();
    let (server, [member, _]) = start(&lidarr, "s19b-reading-ends", ReadingIn::new(13, &[13], SECOND));
    let [first, second] = [11, 12].map(|i| by_hand(&server, &member, "BatchAlbum", i));
    let import = all_asked_for_held(&lidarr, &server, &member, 4);
    // Something of Lidarr's own, which goes on for an hour.
    lock(&lidarr.state).reading_in.as_mut().unwrap().line.push((113, Some((Instant::now(), 3600 * SECOND))));
    let first = begun(server.call(&member, begin(2, first)));
    let second = begun(server.call(&member, begin(3, second)));
    let rooms = requests_of(&server).rooms.clone();
    waiting_for("both wait", || in_line_again(&server, &[first, second]));
    // One that waits can be taken back.
    assert!(matches!(server.call(&member, Call::CancelQueued { job: first }), Answer::QueueCancelled));
    assert_eq!(lock(&rooms).held.len(), 1);
    release_reading(&lidarr, Duration::ZERO);
    assert_eq!(ended(&server, &member, import, 120), Ok(Completed::Batch));
    waiting_for("the other goes as the import has ended", || had_left(&lidarr, 112).is_some());
    assert_eq!(states(&server, &member), [(second, QueueState::Working)]);
    assert_eq!(had_left(&lidarr, 111), None);
    // (Not waited for: Lidarr never has nothing to do here.)
    lock(&lidarr.state).reading_in.as_mut().unwrap().line.retain(|(artist, _)| *artist != 113);
    assert_eq!(ended(&server, &member, second, 60), Ok(Completed::Requested { placed: true }));
}

/// A server in a child: the import is the later account's, so that after a restart the other
/// account's request stands before it.
fn start_to_restart(lidarr: &MockLidarr, name: &str, state: ReadingIn) -> (TestServer, [Person; 2]) {
    lock(&lidarr.state).reading_in = Some(state);
    let (server, [admin, member, other]) = TestServer::start_child(name, lidarr.address);
    server.configure(&server.redeem(admin, 1, TEST_PAGE));
    let people = [server.redeem(member, 2, ""), server.redeem(other, 3, "")];
    (server, people)
}

/// Its stage, and how many tries it has used up.
fn kept(server: &TestServer, job: JobId) -> (i64, u8) {
    let db = Connection::open(server.root.join("data/nexus.db")).unwrap();
    let stage = db.query_row("SELECT stage FROM requests_jobs WHERE id = ?1", [row_id(job).unwrap()], |row| row.get(0)).unwrap();
    (stage, read_work(&db, row_id(job).unwrap()).unwrap().returns)
}

fn queue_state(server: &TestServer, who: &Person, job: JobId) -> Option<QueueState> {
    let Answer::Queue { items, .. } = server.call(who, Call::Queue { after: None }) else { panic!("no queue") };
    items.into_iter().find(|item| item.job == job).map(|item| item.state)
}

/// Whether just these wait for Lidarr, each written down as not taken up.
fn in_line_again(server: &TestServer, jobs: &[JobId]) -> bool {
    let held = lock(&requests_of(server).rooms).held.clone();
    held.len() == jobs.len() && jobs.iter().all(|&job| held.contains_key(&row_id(job).unwrap()) && kept(server, job).0 == QUEUED)
}

fn each_searched_once(lidarr: &MockLidarr, albums: &[i64]) {
    let state = lock(&lidarr.state);
    let searched = &state.reading_in.as_ref().unwrap().searched;
    assert!(albums.iter().all(|album| searched.iter().filter(|known| *known == album).count() == 1));
}

#[test]
fn s19b_a_restart_in_the_middle_of_an_imports_asking_keeps_requests_waiting_for_lidarr() {
    let lidarr = MockLidarr::start();
    let mut state = ReadingIn::new(13, &[13], 2 * SECOND);
    // Something of Lidarr's own besides, until it is taken out below.
    state.line.push((113, Some((Instant::now(), 3600 * SECOND))));
    let (mut server, [member, other]) = start_to_restart(&lidarr, "s19b-reading-restart", state);
    let own = by_hand(&server, &other, "BatchAlbum", 11);
    let anothers = by_hand(&server, &member, "BatchAlbum", 12);
    let import = begun(server.call(&other, begin(1, import_of(1..=10))));
    let added = || lock(&lidarr.state).reading_in.as_ref().unwrap().had_left.len();
    within(20, "the import's first artist added", || added() == 1);
    let own = begun(server.call(&other, begin(2, own)));
    let anothers = begun(server.call(&member, begin(2, anothers)));
    within(40, "some of the import's artists added", || added() >= 4);
    server.kill_child();
    assert!(added() < 10, "the import had asked for all of them");
    assert_eq!([kept(&server, own), kept(&server, anothers)], [(QUEUED, 0); 2]);
    server.launch(lidarr.address);
    within(40, "the import's last artist added", || had_left(&lidarr, 110).is_some());
    assert_eq!((had_left(&lidarr, 111), had_left(&lidarr, 112)), (None, None));
    thread::sleep(SECOND);
    assert_eq!([kept(&server, own), kept(&server, anothers)], [(QUEUED, 0); 2]);
    lock(&lidarr.state).reading_in.as_mut().unwrap().line.retain(|(artist, _)| *artist != 113);
    for (who, job, artist) in [(&other, own, 111), (&member, anothers, 112)] {
        assert_eq!(ended(&server, who, job, 90), Ok(Completed::Requested { placed: true }));
        assert_eq!(kept(&server, job).1, 0);
        assert!(had_left(&lidarr, artist).is_some_and(|left| left <= 1));
    }
    assert_eq!(ended(&server, &other, import, 90), Ok(Completed::Batch));
    // All of them but perhaps the one the restart cut off, which is not sent a second time.
    let (left, wanted) = lidarr_now(&lidarr);
    assert!(left == 0 && wanted.len() >= 11 && wanted.contains(&211) && wanted.contains(&212), "{left}, {wanted:?}");
    each_searched_once(&lidarr, &[211, 212]);
}

/// An import cut off while it settles ends at once, and with it the wait: an album not listed
/// by then is said to have failed, though Lidarr goes on to fetch it.
#[test]
fn s19b_a_restart_while_an_import_settles_sends_each_waiting_request_once() {
    let lidarr = MockLidarr::start();
    let (mut server, [member, other]) = start_to_restart(&lidarr, "s19b-reading-cut", ReadingIn::new(12, &[], SECOND));
    let own = by_hand(&server, &other, "BatchAlbum", 11);
    let anothers = by_hand(&server, &member, "BatchAlbum", 12);
    let import = all_asked_for_held(&lidarr, &server, &other, 10);
    let before_artists = lock(&lidarr.state).calls.iter().filter(|call| *call == "GET artist").count();
    let own = begun(server.call(&other, begin(2, own)));
    let anothers = begun(server.call(&member, begin(2, anothers)));
    // Wait until both waiting requests have been looked at and put back in line.
    within(40, "both requests looked at and held", || {
        let artists = lock(&lidarr.state).calls.iter().filter(|call| *call == "GET artist").count();
        artists >= before_artists + 2
            && kept(&server, own) == (QUEUED, 0)
            && kept(&server, anothers) == (QUEUED, 0)
    });
    server.kill_child();
    assert_eq!([kept(&server, own), kept(&server, anothers)], [(QUEUED, 0); 2]);
    assert_eq!((had_left(&lidarr, 111), had_left(&lidarr, 112)), (None, None));
    lidarr.take_calls();
    server.launch(lidarr.address);
    within(60, "restarted import settles", || {
        lock(&lidarr.state).calls.iter().any(|call| call == "GET command")
    });
    release_reading(&lidarr, Duration::ZERO);
    assert_eq!(ended(&server, &other, import, 120), Ok(Completed::Batch));
    for (who, job) in [(&other, own), (&member, anothers)] {
        assert_eq!(ended(&server, who, job, 120), Ok(Completed::Requested { placed: true }));
        assert_eq!(kept(&server, job).1, 0);
    }
    assert_eq!(lidarr_now(&lidarr), (0, (201..=212).collect()));
    each_searched_once(&lidarr, &[211, 212]);
}
