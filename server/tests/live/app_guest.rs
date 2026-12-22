//! A guest inside one of our own apps (`docs/JAMS.md`, "A guest in an app"): the socket opened
//! as the app opens one, by `tungstenite` from the Jam's link alone, through the real door, to a
//! Jam that the hosting app's own rules ([`Host`]) run over a real line.

use super::jam::JamHost;
use super::*;
use nexus_core::model::Song;
use nexus_core::nexus::jam::guest::{self, FromGuest, Join, State, ToGuest, View, Welcome};
use nexus_core::nexus::jam::host::{Ahead, Current, Do, Host, Measure, Queue, Seat, Steering};
use nexus_core::nexus::jam::ids::{Link, Pixels};
use nexus_core::nexus::jam::joined::shown::{By, Jam, Line, Press, Stage};
use nexus_core::nexus::jam::joined::{self, Heard, Joined};
use nexus_core::nexus::jam::text::Typed;
use nexus_core::nexus::jam::{Time, app::ToHost};
use std::io::{Read, Write};
use std::sync::mpsc;
use tungstenite::client::IntoClientRequest;
use tungstenite::http::{HeaderValue, header};
use tungstenite::protocol::Message;
use tungstenite::{Error, HandshakeError, WebSocket};

// ----- The host ------------------------------------------------------------------------------

/// The hosting app: its rules, its line, and a player that plays the first of its songs. Its
/// library has every "Song" there is a number for.
pub(super) struct Hosting {
    jam: JamHost,
    machine: Host,
    began: Instant,
    songs: Vec<Song>,
    turn: u64,
}

fn song(number: u32) -> Song {
    Song { id: format!("id-{number}"), title: format!("Song {number}"), artist: "A band".into(), cover_art: format!("art-{number}"), duration: 200, entry: u64::from(number), ..Song::default() }
}

impl Hosting {
    /// A Jam begun while the first of so many songs plays.
    pub(super) async fn start(rig: &Rig, songs: u32) -> (Self, Link) {
        let mut jam = rig.open_jam(0).await;
        jam.line.report(Some(1), true).await;
        let mut drawn = 0u8;
        let machine = Host::new(move |bytes| {
            drawn += 1;
            bytes.fill(drawn);
            true
        });
        let mut hosting = Self { jam, machine, began: Instant::now(), songs: (1..=songs).map(song).collect(), turn: 1 };
        let now = hosting.now();
        hosting.machine.indexed(Some(1));
        hosting.machine.connected(now);
        let queue = hosting.queue();
        hosting.machine.player(queue, true, false, now);
        hosting.machine.seated(Seat::Mine, now);
        hosting.machine.measured(Measure { position_ms: 0, sounding: true, at: now }, now);
        hosting.machine.start(false, now);
        while hosting.machine.link().is_none() {
            hosting.turn().await;
        }
        let link = hosting.machine.link().unwrap().clone();
        (hosting, link)
    }

    fn now(&self) -> Time {
        1_000_000 + self.began.elapsed().as_millis() as Time
    }

    fn queue(&self) -> Queue {
        Queue {
            now: self.songs.first().map(|song| Current { turn: self.turn, song: song.clone() }),
            ahead: self.songs.iter().skip(1).map(|song| Ahead {
                mark: song.request, entry: song.entry, id: song.id.clone(), title: song.title.clone(), artist: song.artist.clone(), queued: song.queued,
            }).collect(),
            newest: self.songs.iter().map(|song| song.entry).max().unwrap_or(0),
            ..Queue::default()
        }
    }

    /// What there is to say is said, and what comes in the next moment is heard.
    async fn turn(&mut self) {
        while let Some(said) = self.machine.next(self.now()) {
            self.jam.say(&said).await;
        }
        let now = self.now();
        let mut todo = if self.machine.due(now).is_some_and(|due| due <= now) { self.machine.tick(now) } else { Vec::new() };
        match self.jam.line.wire.frame_within(Duration::from_millis(10)).await {
            Ok(Some(ServerFrame::Jam(envelope))) => {
                let now = self.now();
                todo.extend(self.machine.told(ToHost::read(envelope.bytes()).unwrap(), now));
            }
            Ok(None) => panic!("the host's line closed"),
            _ => {}
        }
        while !todo.is_empty() {
            todo = todo.into_iter().flat_map(|what| self.does(what)).collect();
        }
    }

    /// As the app does it, as far as these tests ask for it.
    fn does(&mut self, what: Do) -> Vec<Do> {
        let now = self.now();
        match what {
            Do::Cover { song, .. } => {
                self.machine.pixels(song, Pixels::new(&[7; Pixels::BYTES]));
                Vec::new()
            }
            Do::Search { query, text } => {
                let number = text.as_str().rsplit(' ').next().and_then(|number| number.parse().ok());
                self.machine.found(query, 1, Some(number.map(song).into_iter().collect()), now);
                Vec::new()
            }
            Do::Queue { edit, songs, .. } => {
                self.machine.checks(edit, now).expect("still to be made");
                let newest = self.songs.iter().map(|song| song.entry).max().unwrap_or(0);
                self.songs.splice(1..1, songs.into_iter().zip(newest + 1..).map(|(song, entry)| Song { entry, queued: true, ..song }));
                self.machine.edited(edit, Ok(()), self.queue(), now)
            }
            Do::Steer { edit, steering: Steering::Jump { entry } } => {
                self.machine.checks(edit, now).expect("still to be made");
                let at = self.songs.iter().position(|song| song.entry == entry).expect("in the queue");
                let song = self.songs.remove(at);
                self.songs[0] = song;
                self.turn += 1;
                self.machine.edited(edit, Ok(()), self.queue(), now)
            }
            _ => panic!("nothing here asks for that"),
        }
    }

    /// The host goes on until the guest is done.
    pub(super) async fn until<T>(&mut self, guest: JoinHandle<T>) -> T {
        timeout(4 * WAIT, async {
            while !guest.is_finished() {
                self.turn().await;
            }
            guest.await.expect("the guest's side")
        }).await.expect("in time")
    }
}

// ----- The guest -----------------------------------------------------------------------------

/// The app's connection, which keeps what the app wrote to open its socket. The scheme's header
/// is the proxy's, which adds it to whatever comes in over HTTPS.
struct Stream {
    tcp: std::net::TcpStream,
    wrote: Vec<u8>,
}

impl Read for Stream {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        self.tcp.read(bytes)
    }
}

impl Write for Stream {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.wrote.is_empty() {
            self.wrote = bytes.to_vec();
            let head = bytes.strip_suffix(b"\r\n\r\n").expect("the whole head at once");
            self.tcp.write_all(&[head, b"\r\nX-Nexus-Scheme: https\r\n\r\n"].concat())?;
            return Ok(bytes.len());
        }
        self.tcp.write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.tcp.flush()
    }
}

/// An app's own end of a Jam's socket: blocking, on a thread of its own.
struct App {
    socket: WebSocket<Stream>,
}

/// The names of the headers an app sends, in order.
fn names(head: &[u8]) -> Vec<String> {
    let head = std::str::from_utf8(head).unwrap().strip_suffix("\r\n\r\n").unwrap();
    head.split("\r\n").skip(1).map(|line| line.split_once(": ").unwrap().0.to_ascii_lowercase()).collect()
}

impl App {
    /// From the link alone, and nothing else the app holds. `origin`: what it says it is from.
    /// The status it is refused with, if it is.
    fn open(at: SocketAddr, link: &Link, origin: Option<&str>) -> Result<Self, u16> {
        let page = link.text();
        let socket = format!("{}/live", page.replacen("https://", "wss://", 1));
        let mut request = socket.into_client_request().unwrap();
        if let Some(origin) = origin {
            request.headers_mut().insert(header::ORIGIN, HeaderValue::from_str(origin).unwrap());
        }
        let tcp = std::net::TcpStream::connect(at).unwrap();
        tcp.set_read_timeout(Some(WAIT)).unwrap();
        match tungstenite::client::client_with_config(request, Stream { tcp, wrote: Vec::new() }, None) {
            Ok((socket, answer)) => {
                assert_eq!(answer.status(), 101);
                for not in [header::SEC_WEBSOCKET_EXTENSIONS, header::SEC_WEBSOCKET_PROTOCOL, header::SET_COOKIE] {
                    assert!(!answer.headers().contains_key(not), "it asked for none");
                }
                Ok(Self { socket })
            }
            Err(HandshakeError::Failure(Error::Http(answer))) => Err(answer.status().as_u16()),
            Err(other) => panic!("{other}"),
        }
    }

    fn say(&mut self, said: &FromGuest) {
        let body = said.encode().unwrap();
        self.socket.send(Message::Text(std::str::from_utf8(body.bytes()).unwrap().into())).unwrap();
    }

    /// The next message; none once the server has closed.
    fn told(&mut self) -> Option<ToGuest> {
        loop {
            match self.socket.read() {
                Ok(Message::Text(text)) => return Some(ToGuest::read(text.as_bytes()).expect("one a guest reads")),
                Ok(Message::Ping(_)) => {}
                Ok(Message::Close(_)) | Err(Error::ConnectionClosed) => return None,
                other => panic!("{other:?}"),
            }
        }
    }

    fn join(&mut self, name: &str) -> Welcome {
        self.say(&FromGuest::Join(Join { name: Typed::new(name), terms: guest::TERMS }));
        match self.told() {
            Some(ToGuest::Welcome(welcome)) => welcome,
            other => panic!("{other:?}"),
        }
    }

    fn view(&mut self, wanted: impl Fn(&View) -> bool) -> View {
        loop {
            if let ToGuest::View(view) = self.told().expect("still open")
                && wanted(&view)
            {
                return view;
            }
        }
    }
}

/// The guest's side runs while the runtime goes on with the server's and the host's.
fn aside<T: Send + 'static>(what: impl FnOnce() -> T + Send + 'static) -> JoinHandle<T> {
    tokio::task::spawn_blocking(what)
}

#[tokio::test]
async fn an_app_opens_the_socket_from_the_link_alone_and_joins() {
    let rig = Rig::with_jams("app-guest", &[1]).await;
    let (mut host, link) = Hosting::start(&rig, 3).await;
    let at = rig.at;
    let (send, heads) = mpsc::channel();
    let guest = aside(move || {
        let mut app = App::open(at, &link, Some(link.origin())).expect("the door lets an app in");
        send.send(app.socket.get_ref().wrote.clone()).unwrap();
        let me = app.join("Sam");
        assert_eq!((me.name.as_str(), me.next, me.next_search, me.terms), ("Sam", 1, 1, guest::TERMS));
        // (What is ahead goes to the guests once the Jam is on, a state after its first.)
        let view = app.view(|view| view.state == State::Playing && view.here == 1 && view.queue.len() == 2);
        assert_eq!(view.run, me.run);
        assert_eq!(view.people.iter().map(|person| (person.participant, person.name.as_str())).collect::<Vec<_>>(), [(me.participant, "Sam")]);
        let now = view.now.expect("a song plays");
        assert_eq!((now.title.as_str(), now.artist.as_str(), now.duration_ms), ("Song 1", "A band", 200_000));
        assert_eq!(view.queue.iter().map(|entry| entry.title.as_str()).collect::<Vec<_>>(), ["Song 2", "Song 3"]);
        loop {
            if let ToGuest::Cover(cover) = app.told().expect("still open") {
                assert_eq!(cover.song, now.song);
                break;
            }
        }
    });
    host.until(guest).await;
    // Exactly what the upgrade needs, and where it is from: nothing of the person's account.
    let head = heads.recv().unwrap();
    assert!(head.starts_with(b"GET /jam/") && head[..head.iter().position(|byte| *byte == b'\r').unwrap()].ends_with(b"/live HTTP/1.1"));
    assert_eq!(names(&head), ["host", "connection", "upgrade", "sec-websocket-version", "sec-websocket-key", "origin"]);
}

#[tokio::test]
async fn an_app_is_let_in_only_as_from_the_jams_own_server() {
    let rig = Rig::with_jams("app-guest-origin", &[1]).await;
    let (mut host, link) = Hosting::start(&rig, 1).await;
    let at = rig.at;
    let guest = aside(move || {
        for wrong in [None, Some("https://music.invalid"), Some("https://fixture.invalid")] {
            assert_eq!(App::open(at, &link, wrong).err(), Some(403), "{wrong:?}");
        }
        // A link that is nobody's opens, is told so in one word, and is closed.
        let nobody = Link::parse(&format!("{ORIGIN}/jam/{}", "5a".repeat(24))).unwrap();
        let mut app = App::open(at, &nobody, Some(nobody.origin())).expect("open");
        assert!(matches!(app.told(), Some(ToGuest::No(no)) if no.why == guest::Why::Unavailable && no.n.is_none()));
        assert!(app.told().is_none());
    });
    host.until(guest).await;
}

// ----- The whole of it -----------------------------------------------------------------------

/// The app's own rules ([`Joined`]) on its own socket, as an app runs them.
struct Guest {
    machine: Joined,
    line: Option<(u64, App)>,
    at: SocketAddr,
    began: Instant,
}

impl Guest {
    fn new(at: SocketAddr) -> Self {
        Self { machine: Joined::new(|bytes| { bytes.fill(0x80); true }), line: None, at, began: Instant::now() }
    }

    fn now(&self) -> Time {
        5_000_000 + self.began.elapsed().as_millis() as Time
    }

    fn does(&mut self, todo: Vec<joined::Do>) {
        for what in todo {
            match what {
                joined::Do::Open { line, link } => {
                    let heard = match App::open(self.at, &link, Some(link.origin())) {
                        Ok(app) => {
                            app.socket.get_ref().tcp.set_read_timeout(Some(Duration::from_millis(10))).unwrap();
                            self.line = Some((line, app));
                            Heard::Opened
                        }
                        Err(status) => Heard::Refused(status),
                    };
                    let todo = self.machine.line(line, heard, self.now());
                    self.does(todo);
                }
                joined::Do::Send { line, text } => {
                    let (_, app) = self.line.as_mut().filter(|(open, _)| *open == line).expect("a line there is");
                    app.socket.send(Message::Text(text.into())).unwrap();
                }
                joined::Do::Close { line } => {
                    if let Some((_, mut app)) = self.line.take_if(|(open, _)| *open == line) {
                        let _ = app.socket.close(None);
                        let _ = app.socket.flush();
                    }
                }
            }
        }
    }

    fn press(&mut self, press: Press) {
        let todo = self.machine.press(press, self.now());
        self.does(todo);
    }

    /// The app goes on until this is so.
    fn until(&mut self, what: &str, so: impl Fn(&joined::shown::Shown) -> bool) {
        let began = Instant::now();
        while !so(&self.machine.shown()) {
            assert!(began.elapsed() < WAIT, "{what}: {:?}", self.machine.shown());
            if self.machine.due().is_some_and(|due| due <= self.now()) {
                let todo = self.machine.tick(self.now());
                self.does(todo);
            }
            let Some((line, app)) = &mut self.line else {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            };
            let line = *line;
            let text = match app.socket.read() {
                Ok(Message::Text(text)) => Some(text),
                Ok(Message::Close(_)) | Err(Error::ConnectionClosed | Error::AlreadyClosed) => {
                    self.line = None;
                    None
                }
                Ok(_) => continue,
                Err(Error::Io(it)) if matches!(it.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
                Err(other) => panic!("{other}"),
            };
            let heard = text.as_ref().map_or(Heard::Closed, |text| Heard::Message(text.as_bytes()));
            let todo = self.machine.line(line, heard, self.now());
            self.does(todo);
        }
    }

    /// In the Jam, and as this says.
    fn jam(&mut self, what: &str, so: impl Fn(&Jam) -> bool) -> Jam {
        self.until(what, |shown| shown.jam.as_ref().is_some_and(&so));
        self.machine.shown().jam.unwrap()
    }
}

fn plays(jam: &Jam, title: &str) -> bool {
    jam.song.as_ref().is_some_and(|song| song.title == title)
}

/// The link pasted, a song looked for and played at once, a line cut and come back, and out.
#[tokio::test]
async fn an_app_joins_plays_a_song_comes_back_and_leaves() {
    let rig = Rig::with_jams("app-guest-whole", &[1]).await;
    let (mut host, link) = Hosting::start(&rig, 3).await;
    let at = rig.at;
    let guest = aside(move || {
        let mut app = Guest::new(at);
        app.press(Press::Join { link: link.text(), name: "Sam".into() });
        let jam = app.jam("joined", |jam| jam.queue.len() == 2 && jam.song.as_ref().is_some_and(|song| song.picture.is_some()));
        assert_eq!((jam.me.whole().as_str(), jam.strip.as_str(), jam.steering), ("Sam", "In a Jam · 2 people here", true));
        // Play now, from a search.
        app.press(Press::Type("song 41".into()));
        app.press(Press::Search);
        let found = app.jam("found", |jam| !jam.find.results.is_empty()).find.results.remove(0);
        app.press(Press::Choose(found.handle));
        let jam = app.jam("played", |jam| plays(jam, "Song 41") && jam.working.is_empty());
        assert!(jam.song.unwrap().by == Some(By::You) && jam.queue.len() == 2);
        // One of one's own library.
        app.press(Press::Own { title: "song 42".into(), artist: "a band".into(), when: joined::shown::When::Later });
        app.jam("added", |jam| jam.queue.first().is_some_and(|row| row.title == "Song 42" && row.by == Some(By::You)) && jam.working.is_empty());
        // The line is cut, and nobody says so but the socket.
        let (_, cut) = app.line.as_ref().unwrap();
        cut.socket.get_ref().tcp.shutdown(std::net::Shutdown::Both).unwrap();
        let (line, _) = app.line.take().unwrap();
        let todo = app.machine.line(line, Heard::Closed, app.now());
        app.does(todo);
        assert_eq!(app.machine.shown().jam.unwrap().line, Line::Reconnecting);
        let jam = app.jam("back", |jam| jam.line == Line::Steady && jam.people.len() == 2);
        assert_eq!((jam.me.whole().as_str(), jam.queue.len()), ("Sam", 3));
        app.press(Press::Leave);
        app.until("gone", |shown| shown.stage == Stage::Door);
        // The goodbye goes a moment later.
        while app.line.is_some() {
            std::thread::sleep(Duration::from_millis(10));
            let todo = app.machine.tick(app.now());
            app.does(todo);
        }
        // A link that is nobody's, through the same door.
        app.press(Press::Join { link: format!("{ORIGIN}/jam/{}", "5a".repeat(24)), name: "Sam".into() });
        app.until("refused", |shown| shown.door.link_wrong.is_some());
    });
    host.until(guest).await;
}
