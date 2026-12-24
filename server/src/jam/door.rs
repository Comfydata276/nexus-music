//! The part of Jams a stranger can reach (`docs/JAMS.md`, "The guest wire"): one page and one
//! WebSocket for each link, and nothing else. A request comes here only once [`crate::head`]
//! has found its target to be exactly one of the two, asked for by `GET` with no body; it has
//! no account, and nothing here looks for one.
//!
//! It has a lane of its own at the request gate: what is answered here takes none of the work
//! slots the accounts use, and a guest's socket, once open, none of the connections either.
//! Nothing a caller sends is written to a log: a refusal is counted by its kind.

use std::borrow::Cow;
use std::convert::Infallible;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::FromRequestParts;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderValue, Request, Response, StatusCode};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use nexus_core::nexus::jam::guest::{self, Closing, FromGuest, ToGuest, Why};
use nexus_core::nexus::jam::ids::Target;
use nexus_core::nexus::jam::limits::{
    BEAT_MS, FROM_GUEST_MAX, GUESTS, GUEST_FRAMES_PER_SECOND, GUEST_SILENT_MS, GUEST_VIEW_MAX, OPENINGS, Window,
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{Notify, Semaphore};
use tokio::time::{Instant, MissedTickBehavior, interval_at, sleep_until, timeout};

use super::{GuestLine, Jams, outbox};
use crate::head::{self, Head};
use crate::serve::{Guarded, Refusal, Replay, Shell, answer_bytes, http1};

const PAGE: &str = include_str!("page.html");
/// The page's one script and one style, as the policy names them; a test holds them to the page.
const SCRIPT: &str = "sha256-fPCFCkDsHp7Hr/l897EOKtKtOU/V5teot0m5FDpjF7w=";
const STYLE: &str = "sha256-xTKTH+qUvmi7Vq7Yt19owhg7HXMyC+SeUQAdqZ2n2r8=";

/// "Open in Nexus Music", for a phone that has the app: in the page only where the owner has
/// switched it on (`NEXUS_JAMS_APP`), with a script and a style of its own.
const OPEN: &str = include_str!("open.html");
const OPEN_SCRIPT: &str = "sha256-XH6dYPKjHXUSchQbEMjqna6XKRTsKTt9FtqXVEUrOuI=";
const OPEN_STYLE: &str = "sha256-sFcxEhvumElFNmgtuKvxgNW9CDzKv7Ia4ognW8f7wyM=";
/// What it stands before, whether that line is shown or not.
const AFTER_JOIN: &str = "<p id=\"kept\"";

/// The line beside Join about a Jam that is recorded, as the page has it: there, and not shown.
const KEPT: &str = "<p id=\"kept\" class=\"soft\" hidden>";

/// The page: the same for every Jam, but that one that keeps a history says so before anybody
/// joins; and, everywhere or nowhere, that it offers to open the app.
fn page(recorded: bool, opens_app: bool) -> Cow<'static, str> {
    let page: Cow<'static, str> = if recorded { PAGE.replacen(KEPT, "<p id=\"kept\" class=\"soft\">", 1).into() } else { PAGE.into() };
    if opens_app { page.replacen(AFTER_JOIN, &format!("{OPEN}{AFTER_JOIN}"), 1).into() } else { page }
}

/// What every answer under `/jam/` carries, the policy aside: a refusal too.
const HEADERS: [(&str, &str); 9] = [
    ("cache-control", "no-store"),
    ("x-content-type-options", "nosniff"),
    ("referrer-policy", "no-referrer"),
    ("x-robots-tag", "noindex, nofollow, noarchive"),
    ("x-frame-options", "DENY"),
    ("cross-origin-resource-policy", "same-origin"),
    ("cross-origin-opener-policy", "same-origin"),
    // Nothing here has any use for them, so that the page can not even ask: a person who trusts
    // a friend's link would be tempted to say yes.
    ("permissions-policy", "camera=(), microphone=(), geolocation=(), display-capture=(), payment=(), usb=()"),
    ("strict-transport-security", "max-age=31536000"),
];

/// Pages and openings answered at once.
const LANE: usize = 8;
/// Guest sockets open at once: every place, every opening, and as many again being closed.
const SOCKETS: usize = GUESTS + 2 * OPENINGS;
const BEAT: Duration = Duration::from_millis(BEAT_MS);
const SILENT: Duration = Duration::from_millis(GUEST_SILENT_MS);
/// What the system may hold for a guest of what is written and not yet taken. Without a bound
/// it is megabytes, and one that does not read is found out only once they are full.
const HELD: u32 = 128 * 1024;
/// What one frame to a guest may take, and what its last word may.
const WRITE: Duration = Duration::from_secs(5);
const LAST: Duration = Duration::from_secs(2);
/// What a guest may send altogether, in bytes: its four frames a second, and as much at once
/// as a slow network may have held back. A message in endless pieces is never a message, so
/// nothing else would count it.
const BYTES_AT_ONCE: usize = 16 * 1024;
const BYTES_PER_SECOND: usize = GUEST_FRAMES_PER_SECOND * (FROM_GUEST_MAX + 14);

pub(super) struct Door {
    origin: String,
    policy: String,
    opens_app: bool,
    lane: Arc<Semaphore>,
    sockets: Arc<Semaphore>,
}

impl Door {
    /// `origin` is the server's public origin, `https://` and all, that links are made of.
    /// `opens_app`: whether the page offers to open the phone's app.
    pub fn new(origin: &str, opens_app: bool) -> Self {
        let socket = origin.replacen("https:", "wss:", 1);
        let (script, style) = if opens_app { (format!("'{SCRIPT}' '{OPEN_SCRIPT}'"), format!("'{STYLE}' '{OPEN_STYLE}'")) } else { (format!("'{SCRIPT}'"), format!("'{STYLE}'")) };
        let policy = format!(
            "default-src 'none'; script-src {script}; style-src {style}; connect-src {socket}; \
             base-uri 'none'; form-action 'none'; frame-ancestors 'none'; require-trusted-types-for 'script'; trusted-types 'none'"
        );
        Self { origin: origin.to_owned(), policy, opens_app, lane: Arc::new(Semaphore::new(LANE)), sockets: Arc::new(Semaphore::new(SOCKETS)) }
    }

    fn headers(&self) -> impl Iterator<Item = (&'static str, &str)> {
        HEADERS.into_iter().chain([("content-security-policy", self.policy.as_str())])
    }

    /// A whole answer, written as it is: hyper would add what it thinks fit.
    fn answer(&self, status: StatusCode, html: &str) -> Vec<u8> {
        let mut text = format!("HTTP/1.1 {} {}\r\n", status.as_str(), status.canonical_reason().unwrap_or(""));
        let length = html.len().to_string();
        let own = [("content-length", length.as_str()), ("connection", "close"), ("content-type", "text/html; charset=utf-8")];
        for (name, value) in own.into_iter().take(if html.is_empty() { 2 } else { 3 }).chain(self.headers()) {
            text.extend([name, ": ", value, "\r\n"]);
        }
        text.push_str("\r\n");
        text.push_str(html);
        text.into_bytes()
    }

    /// What a person sees who has no Jam to see. No script: there is nothing to do here.
    fn words(&self, status: StatusCode) -> Vec<u8> {
        let words = match status {
            StatusCode::NOT_FOUND => "This link no longer works. Ask the host for a new one.",
            _ => "Too many people are joining. Try again in a minute.",
        };
        self.answer(status, &format!(
            "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>Jam</title><p>{words}</p></html>\n"
        ))
    }

    /// Every place in the lane, held.
    pub fn fill(&self) -> tokio::sync::OwnedSemaphorePermit {
        let all = self.lane.available_permits().try_into().unwrap_or(u32::MAX);
        self.lane.clone().try_acquire_many_owned(all).expect("as many as there are")
    }
}

/// Whether the rest of the head is what a browser sends for this, and what it is told if not.
fn wrong(head: &Head, target: &Target, origin: &str) -> Option<StatusCode> {
    let line = format!("GET {} HTTP/1.1\r\n", head.target);
    let any = |names: &[&str]| names.iter().any(|name| head.all(name).next().is_some());
    if !head.read.starts_with(line.as_bytes()) || !head.body().is_empty() || any(&["authorization", "cookie"]) || head::one(head, "host").is_none_or(str::is_empty) {
        return Some(StatusCode::BAD_REQUEST);
    }
    match target {
        Target::Page(_) => any(&["upgrade"]).then_some(StatusCode::BAD_REQUEST),
        // A browser says where the page that opens a socket came from, and lets no page say
        // otherwise: one anywhere else opens none here.
        Target::Live(_) if head::one(head, "origin") != Some(origin) => Some(StatusCode::FORBIDDEN),
        // An extension is an offer, and is not taken up.
        Target::Live(_) => (any(&["sec-websocket-protocol"]) || !head::asks_for_websocket(head)).then_some(StatusCode::BAD_REQUEST),
    }
}

/// Refuse what [`crate::head::judge`] would not have under `/jam/`.
pub(crate) async fn refuse(jams: &Jams, stream: Guarded, status: StatusCode) {
    answer_bytes(stream, &jams.door.answer(status, ""), true).await;
}

pub(crate) async fn serve<R: Send>(jams: Arc<Jams>, target: Target, head: Head, stream: Guarded, shell: &Shell, room: R) {
    if let Some(status) = wrong(&head, &target, &jams.door.origin) {
        shell.count(Refusal::BadHead);
        return refuse(&jams, stream, status).await;
    }
    // Counted before anything is held or made for it, those by a link that is nobody's apart.
    let door = &jams.door;
    let (Target::Page(invitation) | Target::Live(invitation)) = &target;
    let status = if !jams.knock(invitation) {
        StatusCode::TOO_MANY_REQUESTS
    } else if let Ok(lane) = door.lane.clone().try_acquire_owned() {
        match target {
            Target::Page(invitation) => {
                if let Some(recorded) = jams.recorded(&invitation) {
                    return answer_bytes(stream, &door.answer(StatusCode::OK, &page(recorded, door.opens_app)), false).await;
                }
                shell.count(Refusal::NoSuchPath);
                return answer_bytes(stream, &door.words(StatusCode::NOT_FOUND), false).await;
            }
            Target::Live(invitation) => match door.sockets.clone().try_acquire_owned() {
                Ok(place) => {
                    let line = jams.open(&invitation);
                    return socket(jams, line, head, stream, (lane, room), place).await;
                }
                Err(_) => StatusCode::SERVICE_UNAVAILABLE,
            },
        }
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    shell.count(Refusal::Guests);
    answer_bytes(stream, &door.words(status), false).await;
}

/// Open the socket, and give back all that the opening held but the guest's own place.
async fn socket(
    jams: Arc<Jams>, line: Result<GuestLine, Why>, head: Head, stream: Guarded, held: impl Send, place: tokio::sync::OwnedSemaphorePermit,
) {
    stream.hold_at_most(HELD);
    let opened = Arc::new(Notify::new());
    let guest = Mutex::new(Some((line, place, opened.clone())));
    let service = hyper::service::service_fn(move |request: Request<Incoming>| {
        let guest = guest.lock().unwrap_or_else(PoisonError::into_inner).take();
        let jams = jams.clone();
        async move {
            let (mut parts, _) = request.into_parts();
            let upgrade = WebSocketUpgrade::from_request_parts(&mut parts, &()).await;
            let mut response = match (upgrade, guest) {
                (Ok(upgrade), Some((line, place, opened))) => upgrade
                    .read_buffer_size(4 * 1024)
                    .write_buffer_size(0)
                    .max_write_buffer_size(GUEST_VIEW_MAX + 4 * 1024)
                    .max_frame_size(FROM_GUEST_MAX)
                    .max_message_size(FROM_GUEST_MAX)
                    .on_upgrade(move |socket| async move {
                        // The 101 goes first, and with it what the opening held.
                        opened.notified().await;
                        talk(socket, line, place).await;
                    }),
                _ => {
                    let mut response = Response::new(Body::empty());
                    *response.status_mut() = StatusCode::BAD_REQUEST;
                    response
                }
            };
            for (name, value) in jams.door.headers() {
                if let Ok(value) = HeaderValue::from_str(value) {
                    response.headers_mut().insert(name, value);
                }
            }
            Ok::<_, Infallible>(response)
        }
    });
    let metered = Metered { free: head.read.len(), left: BYTES_AT_ONCE, at: Instant::now(), stream: Replay::new(head.read, stream) };
    let _ = http1().serve_connection(TokioIo::new(metered), service).with_upgrades().await;
    drop(held);
    opened.notify_one();
}

/// How a guest's socket ends.
enum End {
    /// With this said, if it can be.
    Over(Closing),
    /// The last thing to say has been said.
    Said,
    /// There is nobody to say it to.
    Gone,
}

async fn talk(mut socket: WebSocket, line: Result<GuestLine, Why>, place: tokio::sync::OwnedSemaphorePermit) {
    let end = match &line {
        Ok(line) => run(&mut socket, line).await,
        // Nothing to put right: the same for a link there never was as for one that has ended.
        Err(why) => match outbox::encode(&ToGuest::No(guest::No { why: *why, n: None })) {
            Some(text) => if write(&mut socket, text).await { End::Said } else { End::Gone },
            None => End::Gone,
        },
    };
    // One that never came in gives up its socket's place before it is told so, and is not waited
    // for: it may keep its end open for as long as it likes, and that holds nothing here.
    let place = line.as_ref().is_ok_and(GuestLine::came_in).then_some(place);
    // Its place in the Jam is given up, or held for its way back, before it is told goodbye.
    drop(line);
    let last = match end {
        End::Over(why) => outbox::encode(&ToGuest::Over(guest::Over { why })),
        End::Said => None,
        End::Gone => return,
    };
    let _ = timeout(LAST, async {
        if let Some(text) = last.and_then(frame) {
            socket.send(text).await?;
        }
        socket.send(Message::Close(None)).await?;
        // What it sent meanwhile is read and let go, so that closing does not take back the
        // last word with it.
        while place.is_some() && let Some(Ok(_)) = socket.recv().await {}
        Ok::<_, axum::Error>(())
    }).await;
}

fn frame(text: Bytes) -> Option<Message> {
    text.try_into().ok().map(Message::Text)
}

async fn write(socket: &mut WebSocket, text: Bytes) -> bool {
    match frame(text) {
        Some(text) => matches!(timeout(WRITE, socket.send(text)).await, Ok(Ok(()))),
        None => false,
    }
}

async fn run(socket: &mut WebSocket, line: &GuestLine) -> End {
    let opened = Instant::now();
    let mut heard = opened;
    let mut said = Window::new(GUEST_FRAMES_PER_SECOND, 1_000);
    let mut beat = interval_at(opened + BEAT, BEAT);
    beat.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            told = line.outbox.next() => match told {
                Ok(told) => {
                    if !write(socket, told.text).await {
                        return End::Gone;
                    }
                    if told.last {
                        return End::Said;
                    }
                }
                Err(why) => return End::Over(why),
            },
            () = sleep_until(heard + SILENT) => return End::Over(Closing::Silent),
            _ = beat.tick() => {
                let beat = outbox::encode(&ToGuest::Beat(Default::default()));
                if let Some(beat) = beat && !write(socket, beat).await {
                    return End::Gone;
                }
            }
            message = socket.recv() => {
                heard = Instant::now();
                let Some(message) = message else { return End::Gone };
                // Its pings count too. What is too much is looked at no further.
                if !said.take(heard.duration_since(opened).as_millis().try_into().unwrap_or(u64::MAX)) {
                    return End::Over(Closing::TooMany);
                }
                match message {
                    Ok(Message::Text(text)) => match FromGuest::read(text.as_bytes()) {
                        Ok(said) => line.say(said),
                        Err(_) => return End::Over(Closing::Unreadable),
                    },
                    Ok(Message::Binary(_)) => return End::Over(Closing::Unreadable),
                    // Answered by the library as the next thing is written.
                    Ok(Message::Ping(_) | Message::Pong(_)) => {}
                    Ok(Message::Close(_)) => return End::Gone,
                    Err(error) if crate::live::socket::was_unreadable(&error) => return End::Over(Closing::Unreadable),
                    Err(_) => return End::Gone,
                }
            }
        }
    }
}

/// A guest's connection, whose bytes are counted as they are read: past what its frames could
/// need, reading fails and it is closed.
struct Metered {
    stream: Replay,
    /// Of the opening, which the gate has counted.
    free: usize,
    left: usize,
    at: Instant,
}

impl Metered {
    fn take(&mut self, bytes: usize) -> bool {
        let counted = bytes.saturating_sub(self.free);
        self.free = self.free.saturating_sub(bytes);
        let now = Instant::now();
        let more = now.duration_since(self.at).as_millis().saturating_mul(BYTES_PER_SECOND as u128) / 1_000;
        // Less than a byte's worth of time is left to add up.
        if more > 0 {
            self.left = BYTES_AT_ONCE.min(self.left.saturating_add(usize::try_from(more).unwrap_or(usize::MAX)));
            self.at = now;
        }
        let enough = self.left >= counted;
        self.left = self.left.saturating_sub(counted);
        enough
    }
}

impl AsyncRead for Metered {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, into: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = into.filled().len();
        ready!(Pin::new(&mut this.stream).poll_read(cx, into))?;
        let enough = this.take(into.filled().len() - before);
        Poll::Ready(if enough { Ok(()) } else { Err(io::Error::other("more than a guest may send")) })
    }
}

impl AsyncWrite for Metered {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().stream).poll_write(cx, bytes)
    }

    fn poll_write_vectored(self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[io::IoSlice<'_>]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().stream).poll_write_vectored(cx, bytes)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nobody is told that a Jam is recorded which is not, and all that a recorded one changes
    /// is that the line is seen.
    #[test]
    fn the_line_about_a_record_is_shown_only_for_one() {
        let (plain, recorded) = (page(false, false), page(true, false));
        let line = "Names and picks are kept in a history.</p>";
        assert!(plain.contains(&format!("{KEPT}{line}")));
        assert!(!recorded.contains(KEPT) && recorded.contains(&format!("<p id=\"kept\" class=\"soft\">{line}")));
        assert_eq!(plain.len() - recorded.len(), " hidden".len());
    }

    /// Not switched on, the page and its policy are what they were before there was such a thing.
    /// Switched on, that one piece is put in after Join, once, and the policy names what is in it.
    #[test]
    fn the_app_is_offered_only_where_it_is_switched_on() {
        let origin = "https://jams.example.org:8443";
        let policy = |script: &str, style: &str| format!(
            "default-src 'none'; script-src {script}; style-src {style}; connect-src wss://jams.example.org:8443; \
             base-uri 'none'; form-action 'none'; frame-ancestors 'none'; require-trusted-types-for 'script'; trusted-types 'none'"
        );
        assert_eq!(page(false, false), PAGE);
        assert_eq!(Door::new(origin, false).policy, policy(&format!("'{SCRIPT}'"), &format!("'{STYLE}'")));
        for word in ["intent:", "nexusmusic", "Nexus Music", "Android"] {
            assert!(!PAGE.contains(word) && !page(true, false).contains(word) && OPEN.contains(word), "{word}");
        }
        for recorded in [false, true] {
            let (without, with) = (page(recorded, false), page(recorded, true));
            assert_eq!(with.matches(OPEN).count(), 1);
            assert_eq!(with.replacen(OPEN, "", 1), without);
            let [join, open, kept] = ["id=\"join\"", "id=\"app\"", "id=\"kept\""].map(|id| with.find(id).unwrap());
            assert!(join < open && open < kept);
        }
        assert_eq!(Door::new(origin, true).policy, policy(&format!("'{SCRIPT}' '{OPEN_SCRIPT}'"), &format!("'{STYLE}' '{OPEN_STYLE}'")));
    }
}
