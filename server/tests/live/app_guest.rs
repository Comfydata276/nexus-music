//! A guest inside one of our own apps (`docs/JAMS.md`, "A guest in an app"): the socket opened
//! as the app opens one, by `tungstenite` from the Jam's link alone, through the real door, to a
//! Jam that the hosting app's own rules ([`Host`]) run over a real line.

use super::jam::JamHost;
use super::*;
use nexus_core::model::Song;
use nexus_core::nexus::jam::guest::{self, FromGuest, Join, State, ToGuest, View, Welcome};
use nexus_core::nexus::jam::host::{Ahead, Current, Do, Host, Measure, Queue, Seat};
use nexus_core::nexus::jam::ids::{Link, Pixels};
use nexus_core::nexus::jam::text::Typed;
use nexus_core::nexus::jam::{Time, app::ToHost};
use std::io::{Read, Write};
use std::sync::mpsc;
use tungstenite::client::IntoClientRequest;
use tungstenite::http::{HeaderValue, header};
use tungstenite::protocol::Message;
use tungstenite::{Error, HandshakeError, WebSocket};

// ----- The host ------------------------------------------------------------------------------

/// The hosting app: its rules, its line, and a player that plays the first of its songs.
pub(super) struct Hosting {
    jam: JamHost,
    machine: Host,
    began: Instant,
    songs: Vec<Song>,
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
        let mut hosting = Self { jam, machine, began: Instant::now(), songs: (1..=songs).map(song).collect() };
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
            now: self.songs.first().map(|song| Current { turn: 1, song: song.clone() }),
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
        for what in todo {
            if let Do::Cover { song, .. } = what {
                self.machine.pixels(song, Pixels::new(&[7; Pixels::BYTES]));
            }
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
