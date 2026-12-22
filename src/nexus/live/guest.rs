//! The socket of a Jam this person joins, which may be on anybody's server. It has the account
//! line's way of connecting, waiting and being woken, and nothing else of it: no session, no
//! permit and no word of the account's ever comes here. What is said and what is heard are the
//! rules' (`nexus_core::nexus::jam::joined`); there is no retry here, and nothing is traced.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::sync::Arc;

use nexus_core::nexus::jam::ids::{LIVE, Link};
use nexus_core::nexus::jam::joined::Heard;
use nexus_core::nexus::jam::limits::GUEST_VIEW_MAX;
use tungstenite::client::IntoClientRequest;
use tungstenite::http::{HeaderValue, header};
use tungstenite::protocol::{Message, WebSocketConfig};
use tungstenite::{Error, HandshakeError, WebSocket};

use super::*;

/// From nothing to an open socket.
const OPENS_WITHIN_MS: u64 = 15_000;
/// The rules let one go every 300 ms: more than these wait only if the server takes none.
const WAITING: usize = 32;

/// The lines whose threads have not ended.
static THERE: AtomicUsize = AtomicUsize::new(0);

struct There;

impl Drop for There {
    fn drop(&mut self) {
        THERE.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Waits until every line has ended (each was let go, and what it had to say went first), and no
/// longer than this.
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn said_goodbye(within: std::time::Duration) {
    let until = std::time::Instant::now() + within;
    while THERE.load(Ordering::Acquire) > 0 && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

enum Out {
    Say(String),
    Close,
}

/// One line. Dropped, it says what it was given to say, and closes.
pub(crate) struct GuestLine {
    cancel: Arc<Cancel>,
    opened: Arc<AtomicBool>,
    inbox: SyncSender<Out>,
}

impl GuestLine {
    /// `heard` is told everything that comes of it, on the line's own thread, and last of all
    /// that it is gone. None: there is no thread to be had.
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn open(link: &Link, heard: impl Fn(Heard<'_>) + Send + 'static) -> Option<Self> {
        let plain = test_var("NEXUS_TEST_JAM_LOOPBACK_PORT").or_else(|| test_var("NEXUS_TEST_LIVE_LOOPBACK_PORT")).and_then(|port| port.parse().ok());
        Self::start(link, plain, signin::jam_io_allowed, heard)
    }

    fn start(link: &Link, plain: Option<u16>, allowed: fn() -> bool, heard: impl Fn(Heard<'_>) + Send + 'static) -> Option<Self> {
        let cancel = Arc::new(Cancel::new(allowed));
        let opened = Arc::new(AtomicBool::new(false));
        let (inbox, incoming) = sync_channel(WAITING);
        let (stops, opens, link) = (cancel.clone(), opened.clone(), link.clone());
        THERE.fetch_add(1, Ordering::AcqRel);
        let there = There;
        std::thread::Builder::new().name("nexus-jam-guest".into()).spawn(move || {
            let _there = there;
            if let Ok(wake) = stops.wake_pair() {
                let wait = Wait { cancel: &stops, wake };
                if let Some(status) = run(&link, plain, &wait, &opens, &incoming, &heard) {
                    stops.stop();
                    return heard(Heard::Refused(status));
                }
            }
            stops.stop();
            heard(Heard::Closed);
        }).ok()?;
        Some(Self { cancel, opened, inbox })
    }

    /// False if it cannot be said any more: the line is as good as gone, and says so itself.
    pub(crate) fn say(&self, text: String) -> bool {
        let taken = self.inbox.try_send(Out::Say(text)).is_ok();
        if taken { self.cancel.notify() } else { self.cancel.stop() }
        taken
    }

    /// At once, with nothing more said.
    #[cfg(test)]
    pub(crate) fn cut(&self) {
        self.cancel.stop();
    }
}

impl Drop for GuestLine {
    fn drop(&mut self) {
        // One that was never open has nobody to say goodbye to.
        if self.opened.load(Ordering::Acquire) && self.inbox.try_send(Out::Close).is_ok() {
            self.cancel.notify();
        } else {
            self.cancel.stop();
        }
    }
}

fn settings() -> WebSocketConfig {
    WebSocketConfig::default().read_buffer_size(16 * 1024).write_buffer_size(0).max_frame_size(Some(GUEST_VIEW_MAX)).max_message_size(Some(GUEST_VIEW_MAX))
}

/// The status the server answered with, if it opened no socket.
fn run(link: &Link, plain: Option<u16>, wait: &Wait<'_>, opened: &AtomicBool, inbox: &Receiver<Out>, heard: &dyn Fn(Heard<'_>)) -> Option<u16> {
    let page = link.text();
    let mut request = format!("wss://{}{LIVE}", page.strip_prefix("https://")?).into_client_request().ok()?;
    let host = request.uri().host()?.trim_matches(['[', ']']).to_owned();
    let port = request.uri().port_u16().unwrap_or(443);
    request.headers_mut().insert(header::ORIGIN, HeaderValue::from_str(link.origin()).ok()?);
    let deadline = now_ms().saturating_add(OPENS_WITHIN_MS);
    let stream = connected(&host, port, plain, wait, deadline).ok()?;
    let (ws, answer) = match tungstenite::client::client_with_config(request, stream, Some(settings())) {
        Ok(upgraded) => upgraded,
        // (A redirect is an answer like any other: it is followed nowhere.)
        Err(HandshakeError::Failure(Error::Http(answer))) => return Some(answer.status().as_u16()),
        Err(_) => return None,
    };
    if answer.headers().contains_key(header::SEC_WEBSOCKET_EXTENSIONS) || answer.headers().contains_key(header::SEC_WEBSOCKET_PROTOCOL) {
        return None;
    }
    opened.store(true, Ordering::Release);
    heard(Heard::Opened);
    talk(ws, wait, inbox, heard);
    None
}

fn connected<'a>(host: &str, port: u16, plain: Option<u16>, wait: &'a Wait<'a>, deadline: u64) -> io::Result<Transport<'a>> {
    within(wait.cancel, deadline)?;
    let mut addresses = resolve(host, port, wait.cancel, deadline)?;
    let plain = loopback_port(&mut addresses, plain);
    let tcp = SocketIo { tcp: connect_any(addresses, wait, deadline)?, wait, deadline: Some(deadline), interest: Interest::Read, sent: 0 };
    if plain {
        return Ok(Transport::Plain(tcp));
    }
    let tls = native_tls::TlsConnector::new().map_err(|_| io::ErrorKind::ConnectionAborted)?;
    within(wait.cancel, deadline)?;
    tls.connect(host, tcp).map(Transport::Tls).map_err(|_| io::ErrorKind::ConnectionAborted.into())
}

/// Until either side has done.
fn talk(mut ws: WebSocket<Transport<'_>>, wait: &Wait<'_>, inbox: &Receiver<Out>, heard: &dyn Fn(Heard<'_>)) {
    ws.get_mut().raw().deadline = None;
    loop {
        loop {
            let out = match inbox.try_recv() {
                Ok(out) => out,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => Out::Close,
            };
            ws.get_mut().raw().deadline = Some(now_ms().saturating_add(WRITE_WAIT_MS));
            let sent = match out {
                Out::Say(text) => ws.send(Message::Text(text.into())),
                Out::Close => {
                    let _ = ws.close(None).and_then(|()| ws.flush());
                    return;
                }
            };
            ws.get_mut().raw().deadline = None;
            if sent.is_err() {
                return;
            }
        }
        loop {
            match ws.read() {
                Ok(Message::Text(text)) => heard(Heard::Message(text.as_str().as_bytes())),
                // (A sign of life, and no more.)
                Ok(Message::Ping(_) | Message::Pong(_)) => {}
                Err(Error::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => break,
                Ok(Message::Close(_)) | Err(Error::Io(_) | Error::ConnectionClosed | Error::AlreadyClosed) => return,
                // Nothing a Jam says: the rules leave it for that.
                Ok(Message::Binary(_) | Message::Frame(_)) | Err(Error::Capacity(_) | Error::Utf8(_)) => heard(Heard::Message(&[])),
                Err(_) => return,
            }
            if wait.cancel.check().is_err() {
                return;
            }
        }
        let raw = ws.get_mut().raw();
        if wait.ready(&raw.tcp, raw.interest, None).is_err() || check_network(wait.cancel, (wait.cancel.network_allowed)()).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;
    use tungstenite::handshake::server::{Request, Response};

    #[derive(Debug, PartialEq)]
    enum It {
        Opened,
        Refused(u16),
        Message(Vec<u8>),
        Closed,
    }

    fn link(port: u16) -> Link {
        Link::parse(&format!("https://127.0.0.1:{port}/jam/{}", "a1".repeat(24))).expect("a link")
    }

    fn listening(allowed: fn() -> bool) -> (TcpListener, GuestLine, Receiver<It>) {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let (send, heard) = channel();
        let line = GuestLine::start(&link(port), Some(port), allowed, move |it| {
            let _ = send.send(match it {
                Heard::Opened => It::Opened,
                Heard::Refused(status) => It::Refused(status),
                Heard::Message(body) => It::Message(body.to_vec()),
                Heard::Closed => It::Closed,
            });
        }).unwrap();
        (server, line, heard)
    }

    fn next(heard: &Receiver<It>) -> It {
        heard.recv_timeout(Duration::from_secs(5)).expect("something comes of it")
    }

    type Server = WebSocket<TcpStream>;

    #[allow(clippy::result_large_err)]
    fn accept(server: &TcpListener, names: &mut Vec<(String, String)>) -> Server {
        let (tcp, _) = server.accept().unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        tungstenite::accept_hdr(tcp, |request: &Request, answer: Response| {
            names.push(("path".into(), request.uri().to_string()));
            names.extend(request.headers().iter().map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_owned())));
            Ok(answer)
        }).unwrap()
    }

    #[test]
    fn it_says_and_hears_whole_messages_and_nothing_of_the_account() {
        let (server, line, heard) = listening(|| true);
        let port = server.local_addr().unwrap().port();
        let mut asked = Vec::new();
        let mut ws = accept(&server, &mut asked);
        assert_eq!(next(&heard), It::Opened);
        assert_eq!(asked[0].1, format!("/jam/{}/live", "a1".repeat(24)));
        let mut names: Vec<&str> = asked[1..].iter().map(|(name, _)| name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["connection", "host", "origin", "sec-websocket-key", "sec-websocket-version", "upgrade"]);
        assert!(asked.contains(&("origin".into(), format!("https://127.0.0.1:{port}"))));

        assert!(line.say("one".into()) && line.say("two".into()));
        assert_eq!((ws.read().unwrap(), ws.read().unwrap()), (Message::text("one"), Message::text("two")));
        ws.send(Message::text("three")).unwrap();
        ws.send(Message::Ping(vec![1].into())).unwrap();
        ws.send(Message::text("four")).unwrap();
        assert_eq!((next(&heard), next(&heard)), (It::Message(b"three".to_vec()), It::Message(b"four".to_vec())));
        assert_eq!(ws.read().unwrap(), Message::Pong(vec![1].into()));
        // As long as a state may be, in pieces; and what is no message of a Jam's.
        let long = "x".repeat(GUEST_VIEW_MAX);
        ws.send(Message::text(long.clone())).unwrap();
        assert_eq!(next(&heard), It::Message(long.into_bytes()));
        ws.send(Message::binary(vec![1])).unwrap();
        assert_eq!(next(&heard), It::Message(vec![]));

        // The last word goes before it closes.
        assert!(line.say("goodbye".into()));
        drop(line);
        assert_eq!(ws.read().unwrap(), Message::text("goodbye"));
        assert!(matches!(ws.read().unwrap(), Message::Close(_)));
        assert_eq!(next(&heard), It::Closed);
        assert!(heard.recv_timeout(Duration::from_millis(50)).is_err(), "and that is the last of it");
    }

    #[test]
    fn a_message_too_long_is_one_that_cannot_be_read() {
        let (server, _line, heard) = listening(|| true);
        let mut ws = accept(&server, &mut Vec::new());
        assert_eq!(next(&heard), It::Opened);
        ws.send(Message::text("x".repeat(GUEST_VIEW_MAX + 1))).unwrap();
        assert_eq!(next(&heard), It::Message(vec![]));
    }

    /// Whatever it answers with instead of a socket is its number, and a redirect is followed
    /// nowhere.
    #[test]
    fn a_refusal_is_its_status() {
        for (head, status) in [("403 Forbidden", 403), ("429 Too Many Requests", 429), ("302 Found\r\nLocation: http://127.0.0.1:9/", 302)] {
            let (server, _line, heard) = listening(|| true);
            let (mut tcp, _) = server.accept().unwrap();
            let mut asked = [0; 2048];
            assert!(tcp.read(&mut asked).unwrap() > 0);
            write!(tcp, "HTTP/1.1 {head}\r\nContent-Length: 0\r\n\r\n").unwrap();
            assert_eq!(next(&heard), It::Refused(status));
            assert!(heard.recv_timeout(Duration::from_millis(50)).is_err());
        }
    }

    #[test]
    fn it_ends_when_the_server_does_when_it_is_let_go_and_when_the_app_goes_offline() {
        let (server, line, heard) = listening(|| true);
        let ws = accept(&server, &mut Vec::new());
        assert_eq!(next(&heard), It::Opened);
        drop(ws);
        assert_eq!(next(&heard), It::Closed);
        drop(line);

        // Let go before there was an answer.
        let (server, line, heard) = listening(|| true);
        let _tcp = server.accept().unwrap();
        drop(line);
        assert_eq!(next(&heard), It::Closed);

        // Cut: nothing more is said.
        let (server, line, heard) = listening(|| true);
        let mut ws = accept(&server, &mut Vec::new());
        assert_eq!(next(&heard), It::Opened);
        line.cut();
        assert_eq!(next(&heard), It::Closed);
        assert!(!matches!(ws.read(), Ok(Message::Text(_))));

        // Offline there is not even a connection.
        let (server, _line, heard) = listening(|| false);
        assert_eq!(next(&heard), It::Closed);
        server.set_nonblocking(true).unwrap();
        assert!(server.accept().is_err());
    }
}
