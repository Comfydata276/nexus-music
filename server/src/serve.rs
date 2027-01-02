//! The listener, and everything a request meets before it is answered (design 6.2, 13.5;
//! slice S1). Each connection carries **one request**. A successful live opening hands
//! its upgraded stream to a separately bounded line. For every request, in order:
//!
//! 1. **Who opened the connection.** Anyone but the proxy (`NEXUS_PROXY`) is closed as soon as
//!    it is accepted, without a byte read or written; except that this machine's own loopback
//!    address may ask `GET /nexus/api/hello`, and nothing else, for the container's health
//!    check.
//! 2. **How many are open:** at most [`CONNECTIONS_MAX`] + [`TURNED_AWAY_MAX`] connections are
//!    taken at once (having their heads read, served, or given the gate's answer); past that,
//!    none is taken until there is room, and it waits in the kernel's backlog
//!    ([`LISTEN_BACKLOG`]).
//!
//!    Every connection's head deadline counts from when it is taken.
//! 3. **Its head**, read here and not by hyper ([`crate::head`]): all of it within the short
//!    [`HEAD_DEADLINE`], in at most [`HEAD_MAX_BYTES`] and [`HEAD_MAX_HEADERS`] headers, **before
//!    it takes a work slot** (the review of S8, C1).
//! 4. **The gate:** a request from the proxy must carry exactly one `X-Nexus-Scheme: https`.
//!
//!    Whatever fails before or at the gate is answered by **one fixed bare refusal when the
//!    connection is the proxy's** ([`GATE`]: the same bytes whatever the cause, so that the
//!    proxy hands the caller a plain answer and writes nothing to its error log; a connection
//!    closed under it would be written there with the caller's address and the request line,
//!    as measured), and **with nothing at all when it is not**.
//! 5. **The target exactly as it came**, the method, and the body's framing and declared size,
//!    each refused with a bare answer before a byte of the body is read.
//! 6. **A work slot** (C1; the lead's ruling of 28 Nov 15:38): one of [`CONNECTIONS_MAX`],
//!    of which [`RESERVED_SLOTS`] are kept for a request that is someone's ([`Admitted`], asked
//!    of the accounts' cheap read path, [`crate::accounts::admit`]): its session resolves, or it
//!    is a known device signing in, or a live one-time code (a sign-in's body is read for this
//!    before the slot, by the head's deadline). Every other request takes one of the rest; none
//!    left, the proxy is given the gate's answer. So a flood of strangers cannot take every
//!    slot from people already signed in.
//! 7. **The body**, read by hyper within [`BODY_DEADLINE`] into one buffer of the size it
//!    declared.
//! 8. **What answers it**, in a task of its own, within [`ANSWER_DEADLINE`] or 503; a fault
//!    there is that request's 500 and nothing else's. The work it hands the thread that writes
//!    knows the request's admission ([`ADMITTED`]): a session that did not resolve never waits
//!    in the protected lane.
//!
//! After a bare answer, whatever more the caller sends is discarded, for a moment and up to a
//! bound ([`LINGER_DEADLINE`], [`LINGER_MAX_BYTES`]), so that closing does not reset the
//! connection under the answer before the proxy has read it.
//!
//! Every answer has `Cache-Control: no-store` and no cookie. Nothing about a request is
//! written to the log: not its address, a header, its target or its body. Only how many of
//! each kind were refused, now and then.

use std::convert::Infallible;
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::task::{Context, Poll};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, SET_COOKIE};
use axum::http::{HeaderValue, Request, Response, StatusCode};
use axum::routing::get;
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use nexus_core::nexus::{account, admin, asks};
use nexus_core::nexus::kept::Fingerprint;
use nexus_core::nexus::line;
use nexus_core::nexus::proto::{self, Hello};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use tokio::time::Sleep;
use tower::ServiceExt;

use crate::accounts::admit::{Admission, Shown};
use crate::accounts::desk::{ADMITTED, Admitted};
use crate::bounds::*;
use crate::head::{self, Callers, NoHead, Route, Verdict};
use crate::jam::door;
use crate::live::{Config as LiveConfig, socket::Live};
use crate::proxy::Proxy;

/// Who opened a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Peer {
    /// The proxy: answered, if it marks the request as having come by HTTPS.
    Proxy,
    /// This machine's own loopback address, when that is not the proxy's: may ask `hello`
    /// alone, for the health check.
    Health,
    /// Anyone else: answered nothing.
    Stranger,
}

/// Who `from` is, for a proxy at `proxy`. Both are compared as plain addresses, so an IPv4
/// address written as IPv6 (`::ffff:a.b.c.d`) is the same address.
pub fn peer(from: IpAddr, proxy: IpAddr) -> Peer {
    peer_is(from, from.to_canonical() == proxy.to_canonical())
}

/// Who `from` is, once it is known whether it is the proxy ([`Proxy`]: an address or a name).
pub fn peer_is(from: IpAddr, proxy: bool) -> Peer {
    let from = from.to_canonical();
    if proxy {
        Peer::Proxy
    } else if from == IpAddr::V4(Ipv4Addr::LOCALHOST) || from == IpAddr::V6(Ipv6Addr::LOCALHOST) {
        Peer::Health
    } else {
        Peer::Stranger
    }
}

/// Each kind of refusal, counted for the log and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Stranger,
    Full,
    SlowHead,
    BadHead,
    NotMarked,
    NotHealth,
    NotPlain,
    NoSuchPath,
    NotAllowed,
    Framing,
    TooLarge,
    SlowBody,
    BadBody,
    Slow,
    Fault,
    Stalled,
    Guests,
}

/// Requests calls answered at once, every account together (S13b): a slow Aurral then
/// holds at most these, never the slots kept for sign-in and the rest. Sign-in, the live
/// line, statistics and the admin page's other calls do not take one.
pub(crate) const REQUEST_ANSWERS: usize = 8;

const REFUSALS: [(Refusal, &str); 17] = [
    (Refusal::Stranger, "from an address other than the proxy's"),
    (Refusal::Full, "with every connection taken"),
    (Refusal::SlowHead, "with a head too slow"),
    (Refusal::BadHead, "with a head too large or not read"),
    (Refusal::NotMarked, "not marked by the proxy as HTTPS"),
    (Refusal::NotHealth, "from this machine, for anything but hello"),
    (Refusal::NotPlain, "for an address not in plain form"),
    (Refusal::NoSuchPath, "for a path there is not"),
    (Refusal::NotAllowed, "with a method not allowed"),
    (Refusal::Framing, "with a body framed otherwise than by its length"),
    (Refusal::TooLarge, "with a body too large"),
    (Refusal::SlowBody, "with a body too slow"),
    (Refusal::BadBody, "with a body that could not be read"),
    (Refusal::Slow, "answered too slowly"),
    (Refusal::Fault, "with a fault in what answered"),
    (Refusal::Stalled, "whose caller stopped taking the answer"),
    (Refusal::Guests, "for a Jam, with as many guests coming in as are let in at once"),
];

/// The listener's own state: whom it answers, what answers, and its counts.
pub struct Shell {
    proxy: Proxy,
    router: Router,
    routes: Vec<Route>,
    response_backend: Option<HeaderValue>,
    /// Who may take a reserved slot (the backend's own; none in a shell without accounts).
    admit: Option<Arc<Admission>>,
    writer_alive: Option<Arc<AtomicBool>>,
    asks: Option<Arc<crate::asks::Asks>>,
    live: Option<Arc<Live>>,
    request_answers: Semaphore,
    queue_saves: crate::queue::SaveSlots,
    open: AtomicUsize,
    serving: AtomicUsize,
    refused: [AtomicU64; REFUSALS.len()],
}

impl Shell {
    /// `hello`, the admin's document and the sign-in stub (S1, S10a): [`router`].
    pub fn new(proxy: IpAddr, hello: &Hello) -> Arc<Self> {
        Self::new_with_public_origin(proxy, hello, None)
    }

    /// As [`Shell::new`], with the admin's page's own origin (S10a's tests).
    pub fn new_with_public_origin(proxy: IpAddr, hello: &Hello, public_origin: Option<&str>) -> Arc<Self> {
        let stub = [proto::HELLO, crate::admin::PAGE, crate::admin::SIGN_IN, crate::admin::ROOT_REDIRECT];
        let routes = head::ROUTES.iter().copied().filter(|route| stub.contains(&route.path)).collect();
        let shell = Self::with_routes(proxy, router_with_public_origin(hello, public_origin), routes);
        Arc::new(Shell { response_backend: Some(backend_header(hello)), ..Arc::into_inner(shell).expect("made just now") })
    }

    /// The backend's own: `hello`, the admin's document, and signing in and everything a
    /// session does (S8), at [`head::ROUTES`]. The page's calls with no session are taken
    /// only from `public_origin` (`NEXUS_PUBLIC_ORIGIN`; [`Self::with_reader`] can give the page
    /// an address of its own instead). The validated data budget caps event intake.
    pub fn backend(proxy: impl Into<Proxy>, hello: &Hello, accounts: Arc<crate::accounts::session::Accounts>, public_origin: Option<&str>, data_budget: u64) -> Arc<Self> {
        Self::make_backend(proxy, hello, accounts, public_origin, data_budget, data_budget.min(nexus_core::nexus::events::recap::ALLOWANCE_DEFAULT), None)
    }

    pub fn backend_with_live(proxy: impl Into<Proxy>, hello: &Hello, accounts: Arc<crate::accounts::session::Accounts>, public_origin: Option<&str>, data_budget: u64, live: LiveConfig) -> Arc<Self> {
        Self::make_backend(proxy, hello, accounts, public_origin, data_budget, data_budget.min(nexus_core::nexus::events::recap::ALLOWANCE_DEFAULT), Some(live))
    }

    pub fn make_backend(proxy: impl Into<Proxy>, hello: &Hello, accounts: Arc<crate::accounts::session::Accounts>, public_origin: Option<&str>, data_budget: u64, recap_allowance: u64, live: Option<LiveConfig>) -> Arc<Self> {
        Self::with_reader(proxy, hello, accounts, public_origin.into(), data_budget, recap_allowance, live, (crate::lyrics::Lyrics::disabled(), crate::quality::Quality::disabled(), crate::recommended::Recommended::disabled()))
    }

    /// `read`: what this server reads of the library, with a login of its own or, for the
    /// recommended songs, with that of the person who asks. `page`: where the admin's page works,
    /// which is all the calls below ask of an origin (a Jam's door has the apps' in `live`).
    #[allow(clippy::too_many_arguments)]
    pub fn with_reader(proxy: impl Into<Proxy>, hello: &Hello, accounts: Arc<crate::accounts::session::Accounts>, page: crate::settings::PageAt<'_>, data_budget: u64, recap_allowance: u64, live: Option<LiveConfig>, read: (crate::lyrics::Lyrics, crate::quality::Quality, crate::recommended::Recommended)) -> Arc<Self> {
        let mut routes = head::ROUTES.to_vec();
        routes.extend(crate::accounts::lyrics::ROUTES);
        routes.push(crate::accounts::quality::ROUTE);
        routes.push(crate::accounts::recommended::ROUTE);
        routes.push(crate::accounts::playlist_owners::ROUTE);
        let live = live.map(|config| {
            assert!(accounts.admission.live_registry.set(config.registry.clone()).is_ok(), "one live registry per backend");
            routes.push(head::LIVE_ROUTE);
            routes.extend(crate::record::ROUTES);
            routes.extend(crate::queue::ROUTES);
            if let Some(jams) = &config.jams {
                jams.keep_at(&accounts, data_budget);
                routes.extend(crate::jam::history::ROUTES);
            }
            Arc::new(Live { accounts: accounts.clone(), config })
        });
        let origin = page.origin.map(Arc::<str>::from);
        let router = crate::accounts::routes::router(base_router(hello, accounts.desk.diagnostics.clone(), page.apps), accounts.clone(), origin.clone(), page.set_up().map(Arc::<str>::from));
        let admit = accounts.admission.clone();
        let writer_alive = Some(accounts.desk.alive_flag());
        let _ = admit.recap_allowance.set(recap_allowance);
        let asks = crate::asks::Asks::new(accounts.clone(), origin.clone());
        let (lyrics, quality, recommended) = read;
        let router = crate::accounts::playlist_owners::router(router, accounts.clone(), recommended.clone());
        let router = crate::accounts::recommended::router(router, accounts.clone(), recommended);
        let router = crate::accounts::quality::router(router, accounts.clone(), quality.clone());
        let router = crate::accounts::lyrics::router(router, accounts.clone(), origin.clone(), lyrics, quality);
        let router = crate::accounts::listening::router(router, accounts.clone(), origin.clone());
        let router = if live.is_some() {
            crate::queue::router(router, accounts.clone(), origin.clone(), data_budget)
        } else {
            router
        };
        let router = crate::events::router(router, accounts, origin, data_budget, recap_allowance, live.as_ref().map(|live| &live.config));
        let router = asks.router(router);
        let shell = Self::with_proxy(proxy, router, routes);
        Arc::new(Shell { response_backend: Some(backend_header(hello)), admit: Some(admit), writer_alive, asks: Some(asks), live, ..Arc::into_inner(shell).expect("made just now") })
    }

    /// With other routes (the tests add some): `routes` names each path `router` answers, and
    /// the one method it answers there.
    pub fn with_routes(proxy: IpAddr, router: Router, routes: Vec<Route>) -> Arc<Self> {
        Self::with_proxy(proxy, router, routes)
    }

    /// As [`Shell::with_routes`], with the proxy at an address or by a name ([`Proxy`]).
    pub fn with_proxy(proxy: impl Into<Proxy>, router: Router, routes: Vec<Route>) -> Arc<Self> {
        Arc::new(Shell { proxy: proxy.into(), router, routes, response_backend: None, admit: None, writer_alive: None, asks: None, live: None, request_answers: Semaphore::new(REQUEST_ANSWERS), queue_saves: Default::default(), open: AtomicUsize::new(0), serving: AtomicUsize::new(0), refused: Default::default() })
    }

    /// How many HTTP connections are open now, turned-away ones included.
    pub fn open(&self) -> usize {
        self.open.load(Ordering::SeqCst)
    }

    /// How many requests hold a work slot now.
    pub fn serving(&self) -> usize {
        self.serving.load(Ordering::SeqCst)
    }

    /// How many of `kind` have been refused since the counts were last written.
    pub fn refused(&self, kind: Refusal) -> u64 {
        self.refused[kind as usize].load(Ordering::SeqCst)
    }

    pub(crate) fn count(&self, kind: Refusal) {
        self.refused[kind as usize].fetch_add(1, Ordering::SeqCst);
    }

    /// The counts since they were last taken, as a line for the log, and back to nothing.
    fn take_counts(&self) -> Option<String> {
        let parts: Vec<String> = REFUSALS
            .iter()
            .filter_map(|(kind, words)| {
                let count = self.refused[*kind as usize].swap(0, Ordering::SeqCst);
                (count > 0).then(|| format!("{count} {words}"))
            })
            .collect();
        (!parts.is_empty()).then(|| format!("Refused since the last count: {}.", parts.join("; ")))
    }
}

/// What answers, once a request is through every bound. Every other path and
/// method was refused before this ([`head::ROUTES`]).
pub fn router(hello: &Hello) -> Router {
    router_with_public_origin(hello, None)
}

fn router_with_public_origin(hello: &Hello, public_origin: Option<&str>) -> Router {
    let public_origin = public_origin.map(Arc::<str>::from);
    let body = Bytes::from(hello.to_json());
    Router::new()
        .route(
            proto::HELLO,
            get(move || {
                let body = body.clone();
                async move { ([(CONTENT_TYPE, "application/json")], body) }
            }),
        )
        .route(crate::admin::ROOT_REDIRECT, get(crate::admin::redirect))
        .route(crate::admin::PAGE, get(|| crate::admin::page(crate::admin::document(None))))
        .route(crate::admin::SIGN_IN, axum::routing::post(move |headers| {
            let public_origin = public_origin.clone();
            async move { crate::admin::signin(headers, public_origin.as_deref()) }
        }))
        .fallback(|| async { StatusCode::NOT_FOUND })
}

/// `hello` and the admin's document, with no sign-in: what S8's calls are added to. `apps`: the
/// apps' address, for a page that is not at it.
fn base_router(hello: &Hello, diagnostics: Arc<crate::accounts::desk::DiagnosticsSetting>, apps: Option<&str>) -> Router {
    let document = crate::admin::document(apps);
    let on = Bytes::from(hello.clone().with_diagnostics_default(true).to_json());
    let off = Bytes::from(hello.clone().with_diagnostics_default(false).to_json());
    let body = Bytes::from(hello.to_json());
    Router::new()
        .route(
            proto::HELLO,
            get(move || {
                let body = match diagnostics.get() {
                    Some(true) => on.clone(),
                    Some(false) => off.clone(),
                    None => body.clone(),
                };
                async move { ([(CONTENT_TYPE, "application/json")], body) }
            }),
        )
        .route(crate::admin::ROOT_REDIRECT, get(crate::admin::redirect))
        .route(crate::admin::PAGE, get(move || crate::admin::page(document.clone())))
        .fallback(|| async { StatusCode::NOT_FOUND })
}

/// A bare answer: a status, nothing else said, no body, and the connection closed.
pub fn bare(status: StatusCode) -> Vec<u8> {
    bare_response(status, false)
}

pub(crate) fn bare_response(status: StatusCode, admin_path: bool) -> Vec<u8> {
    let mut response = format!(
        "HTTP/1.1 {} {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Length: 0\r\nConnection: close\r\n",
        status.as_str(),
        status.canonical_reason().unwrap_or("")
    );
    if admin_path {
        for (name, value) in crate::admin::PAGE_HEADERS {
            response.push_str(name);
            response.push_str(": ");
            response.push_str(value);
            response.push_str("\r\n");
        }
    }
    response.push_str("\r\n");
    response.into_bytes()
}

/// What the proxy is answered for everything that fails before or at the gate: a bad, large
/// or slow head, no mark, every connection taken. One status for every cause, so that it says
/// nothing of which. A 400, because the proxy hands any status of the backend's to the caller
/// as it is (it intercepts none), and a 400, unlike a reset or a timeout, is never a reason
/// for it to try elsewhere or to note the backend as failing.
pub const GATE: StatusCode = StatusCode::BAD_REQUEST;

/// A listener on `address` whose backlog, the connections the kernel holds before they are
/// taken, is [`LISTEN_BACKLOG`].
pub fn listen(address: std::net::SocketAddr) -> io::Result<TcpListener> {
    let socket = if address.is_ipv4() { tokio::net::TcpSocket::new_v4()? } else { tokio::net::TcpSocket::new_v6()? };
    socket.set_reuseaddr(true)?;
    socket.bind(address)?;
    socket.listen(LISTEN_BACKLOG)
}

/// Accepts and serves connections on `listener` for as long as the program runs. With `log`,
/// it writes the counts of refusals every [`COUNTS_EVERY`] that there were any.
pub async fn serve(listener: TcpListener, shell: Arc<Shell>, log: bool) {
    if let Some(asks) = &shell.asks { asks.start(); }
    if log {
        let shell = shell.clone();
        tokio::spawn(async move {
            let mut every = tokio::time::interval(COUNTS_EVERY);
            every.tick().await;
            loop {
                every.tick().await;
                if let Some(line) = shell.take_counts() {
                    println!("{line}");
                }
            }
        });
    }
    // Room for every connection taken: those having their heads read, those served, and those
    // only given the gate's answer. A connection is taken only when there is room at least to
    // answer it, so that one from the proxy is never taken and then closed with nothing (which
    // the proxy would log, and answer with a 502). Past that, it waits in the kernel's backlog
    // ([`LISTEN_BACKLOG`]) until there is room. The work slots are taken only once a head is
    // read: the general ones, and the reserve (C1).
    let room = Arc::new(Semaphore::new(CONNECTIONS_MAX + TURNED_AWAY_MAX));
    let slots = Slots { general: Arc::new(Semaphore::new(CONNECTIONS_MAX - RESERVED_SLOTS)), reserve: Arc::new(Semaphore::new(RESERVED_SLOTS)) };
    loop {
        let Ok(roomed) = room.clone().acquire_owned().await else { return };
        let (stream, from) = match listener.accept().await {
            Ok(accepted) => accepted,
            // Out of file handles, or a connection gone before it was taken: wait a moment
            // rather than spin. Nothing of it is written out.
            Err(_) => {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                continue;
            }
        };
        // The head's deadline counts from here, not from when its task first runs.
        let deadline = tokio::time::Instant::now() + HEAD_DEADLINE;
        // Who it is: at once for a fixed address, and for a name whose answer is fresh;
        // otherwise on the connection's own task, so that a lookup never holds up the others.
        let known = shell.proxy.now(from.ip()).map(|is| peer_is(from.ip(), is));
        if known == Some(Peer::Stranger) {
            shell.count(Refusal::Stranger);
            drop(stream);
            continue;
        }
        let canonical = from.ip().to_canonical();
        let local = canonical == IpAddr::V4(Ipv4Addr::LOCALHOST) || canonical == IpAddr::V6(Ipv6Addr::LOCALHOST);
        let (shell, slots) = (shell.clone(), slots.clone());
        tokio::spawn(async move {
            let peer = match known {
                Some(peer) => peer,
                None => peer_is(from.ip(), shell.proxy.is(from.ip()).await),
            };
            if peer == Peer::Stranger {
                shell.count(Refusal::Stranger);
                return;
            }
            let _ = stream.set_nodelay(true);
            let open = Open::new(&shell);
            connection(Guarded::new(stream, shell.clone()), peer, local, deadline, shell, slots, (roomed, open)).await;
        });
    }
}

/// The work slots: the general ones, and the reserve only a request that is someone's may take.
#[derive(Clone)]
struct Slots {
    general: Arc<Semaphore>,
    reserve: Arc<Semaphore>,
}

impl Slots {
    fn take(&self, admitted: Admitted) -> Option<tokio::sync::OwnedSemaphorePermit> {
        self.general.clone().try_acquire_owned().ok().or_else(|| (admitted == Admitted::Reserved).then(|| self.reserve.clone().try_acquire_owned().ok()).flatten())
    }
}

/// One connection: its head read and judged, then refused or served.
async fn connection(
    mut stream: Guarded,
    peer: Peer,
    local: bool,
    deadline: tokio::time::Instant,
    shell: Arc<Shell>,
    slots: Slots,
    room: (OwnedSemaphorePermit, Open),
) {
    let refused = |kind| {
        shell.count(kind);
        peer == Peer::Proxy
    };
    let mut head = match head::read_by(deadline, &mut stream).await {
        Ok(head) => head,
        // Opened and closed with nothing said: there is no one to answer.
        Err(NoHead::Closed) => return,
        Err(why) => {
            if refused(if why == NoHead::Late { Refusal::SlowHead } else { Refusal::BadHead }) {
                answer_bare(stream, GATE, false).await;
            }
            return;
        }
    };
    let jams = shell.live.as_ref().and_then(|live| live.config.jams.clone());
    match head::judge_with(peer, &head, &shell.routes, jams.is_some()) {
        Verdict::Unanswered(kind) => {
            if refused(kind) {
                answer_bare(stream, GATE, false).await;
            }
        }
        Verdict::Refused(status, kind) => {
            shell.count(kind);
            match jams.filter(|_| head::is_a_jams(&head)) {
                Some(jams) => door::refuse(&jams, stream, status).await,
                None => answer_bare(stream, status, head.target.starts_with(crate::admin::PAGE)).await,
            }
        }
        Verdict::Guest(target) => {
            if let Some(jams) = jams {
                door::serve(jams, target, head, stream, &shell, room).await;
            }
        }
        Verdict::Serve(length) => {
            // Local health check only: fail fast without taking a slot or waiting on the writer
            // if the writing thread has stopped after a fault.
            if local && head.target == proto::HELLO && shell.writer_alive.as_ref().is_some_and(|alive| !alive.load(Ordering::Acquire)) {
                answer_bare(stream, StatusCode::SERVICE_UNAVAILABLE, false).await;
                return;
            }
            let opening = if let Some(live) = &shell.live && head.target == line::LIVE {
                let Some(opening) = head::live_head(&head, live.config.jams.is_some()) else {
                    shell.count(Refusal::BadHead);
                    answer_bare(stream, StatusCode::BAD_REQUEST, false).await;
                    return;
                };
                Some((live.clone(), opening))
            } else {
                None
            };
            // C1: who it is, before a work slot. A sign-in's body is read first, by the head's
            // deadline (the proxy sends it with the head), as only it can say whether this is
            // a known device or a live code.
            let (admitted, shown) = match &shell.admit {
                None => (Admitted::Plain, None),
                Some(admit) => {
                    if head.target == nexus_core::nexus::account::SIGN_IN && length > 0 {
                        match head::read_body_by(deadline, &mut stream, &mut head, length).await {
                            Ok(()) => {}
                            Err(why) => {
                                let late = why == NoHead::Late;
                                shell.count(if late { Refusal::SlowBody } else { Refusal::BadBody });
                                answer_bare(stream, if late { StatusCode::REQUEST_TIMEOUT } else { StatusCode::BAD_REQUEST }, false).await;
                                return;
                            }
                        }
                    }
                    let authorization: Vec<&[u8]> = head.all("authorization").collect();
                    let (admitted, shown) = admit.listener(&head.target, &authorization, head.body());
                    (admitted, Some(shown))
                }
            };
            // Whose session the route takes, for the check before its body ([`answer`]).
            let check = shown.and_then(|shown| shell.routes.iter().find(|route| route.path == head.target).map(|route| (route.callers, shown)));
            let Some(slot) = slots.take(admitted) else {
                // The proxy is told so, by the gate's one answer; no one else is told anything.
                if refused(Refusal::Full) {
                    answer_bare(stream, GATE, false).await;
                }
                return;
            };
            let serving = Holding::new(&shell);
            if let Some((live, opening)) = opening {
                let hash = {
                    let mut authorization = head.all("authorization");
                    match (authorization.next(), authorization.next()) {
                        (Some(value), None) => std::str::from_utf8(value).ok()
                            .and_then(account::Session::from_authorization)
                            .map(|bearer| Fingerprint::of(bearer.expose_bytes())),
                        _ => None,
                    }
                };
                let shown = check.map_or(Shown::NoOne, |(_, shown)| shown);
                let released = Arc::new(Notify::new());
                let given_up = stream.given_up();
                let service = {
                    let released = released.clone();
                    let admit = shell.admit.clone();
                    let backend = shell.response_backend.clone();
                    hyper::service::service_fn(move |request| {
                        let (live, hash, released, admit) = (live.clone(), hash.clone(), released.clone(), admit.clone());
                        let (backend, given_up) = (backend.clone(), given_up.clone());
                        let (opening, asks) = (account::RequestHead { speaks: opening.0.speaks, restore: opening.0.restore }, opening.1);
                        async move {
                            let mut response = match hash {
                                Some(hash) => ADMITTED.scope(admitted, live.upgrade(request, opening, hash, shown, (released, given_up), asks)).await,
                                None => session_response(crate::accounts::session::refused(
                                    account::Refusal::NotSignedIn(account::NotSignedIn::SessionEnded),
                                )),
                            };
                            finish(&mut response);
                            stamp_backend(&mut response, backend.as_ref());
                            if matches!(shown, Shown::Caller(_)) || response.status() == StatusCode::SWITCHING_PROTOCOLS {
                                stamp_time(&mut response, admit.as_deref());
                            }
                            Ok::<_, Infallible>(response)
                        }
                    })
                };
                let replay = Replay::new(head.read, stream);
                let _ = http1().serve_connection(TokioIo::new(replay), service).with_upgrades().await;
                drop((serving, slot, room));
                released.notify_one();
                return;
            }
            let service = {
                let shell = shell.clone();
                let admin_path = head.target.starts_with(crate::admin::PAGE) || head.target == crate::admin::ROOT_REDIRECT;
                let sign_in = head.target == account::SIGN_IN;
                hyper::service::service_fn(move |request| {
                    let shell = shell.clone();
                    async move {
                        let mut response = answer(request, length, admitted, check, shell.clone()).await?;
                        stamp_backend(&mut response, shell.response_backend.as_ref());
                        if admin_path {
                            for (name, value) in crate::admin::PAGE_HEADERS {
                                response.headers_mut().insert(name, HeaderValue::from_static(value));
                            }
                        }
                        if matches!(shown, Some(Shown::Caller(_))) || sign_in && response.status().is_success() {
                            stamp_time(&mut response, shell.admit.as_deref());
                        }
                        Ok::<_, Infallible>(response)
                    }
                })
            };
            // hyper reads the same head again, from what was read already: a head that passed
            // every check above, so that hyper has nothing of its own to answer. However the
            // connection ends, nothing of it is written out.
            let replay = Replay::new(head.read, stream);
            let _ = http1().serve_connection(TokioIo::new(replay), service).await;
        }
    }
}

pub(crate) fn http1() -> http1::Builder {
    let mut http = http1::Builder::new();
    http.timer(TokioTimer::new())
        .keep_alive(false)
        .header_read_timeout(HEAD_DEADLINE)
        .max_buf_size(HEAD_MAX_BYTES)
        .max_header_size(HEAD_MAX_BYTES)
        .max_headers(HEAD_MAX_HEADERS);
    http
}

/// Writes a bare answer, and then discards whatever more comes, for a moment and up to a
/// bound, so that closing does not reset the connection under the answer.
async fn answer_bare(stream: Guarded, status: StatusCode, admin_path: bool) {
    answer_bytes(stream, &bare_response(status, admin_path), true).await;
}

/// The same with any whole answer. With nothing more to come (`more` false: a request without
/// a body, read to its end) there is nothing to wait for.
pub(crate) async fn answer_bytes(mut stream: Guarded, answer: &[u8], more: bool) {
    if stream.write_all(answer).await.is_err() || stream.shutdown().await.is_err() || !more {
        return;
    }
    let _ = tokio::time::timeout(LINGER_DEADLINE, async {
        let mut left = LINGER_MAX_BYTES;
        let mut sink = [0u8; 8192];
        while left > 0 {
            match stream.read(&mut sink[..left.min(8192)]).await {
                Ok(0) | Err(_) => break,
                Ok(got) => left -= got,
            }
        }
    })
    .await;
}

/// Counts a work slot as held for as long as it lives.
struct Holding(Arc<Shell>);

impl Holding {
    fn new(shell: &Arc<Shell>) -> Self {
        shell.serving.fetch_add(1, Ordering::SeqCst);
        Holding(shell.clone())
    }
}

impl Drop for Holding {
    fn drop(&mut self) {
        self.0.serving.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Counts a connection as open for as long as it lives.
struct Open(Arc<Shell>);

impl Open {
    fn new(shell: &Arc<Shell>) -> Self {
        shell.open.fetch_add(1, Ordering::SeqCst);
        Open(shell.clone())
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        self.0.open.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What every answer carries, and what none does.
fn finish(response: &mut Response<Body>) {
    let headers = response.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    headers.remove(SET_COOKIE);
}

fn backend_header(hello: &Hello) -> HeaderValue {
    HeaderValue::from_str(&hello.id.to_hex()).expect("backend IDs are lowercase hex")
}

fn stamp_backend(response: &mut Response<Body>, backend: Option<&HeaderValue>) {
    if let Some(backend) = backend {
        response.headers_mut().insert(proto::BACKEND_HEADER, backend.clone());
    }
}

/// Stamp just before handing the reply head to Hyper to write.
fn stamp_time(response: &mut Response<Body>, admit: Option<&Admission>) {
    if let Some(admit) = admit {
        response.headers_mut().insert("x-nexus-time", HeaderValue::from(admit.sharing_now()));
    }
}

pub(crate) fn refusal(status: StatusCode) -> Response<Body> {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    finish(&mut response);
    response
}

pub(crate) fn session_response(answer: crate::accounts::session::Answer) -> Response<Body> {
    let mut response = Response::new(Body::from(answer.body.bytes().to_vec()));
    *response.status_mut() = StatusCode::from_u16(answer.status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
    response.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    finish(&mut response);
    response
}

/// Reads a body that declared `length` bytes into one buffer of that size, each piece as it
/// comes and then let go, so that what it costs is its length however it is cut up.
pub async fn take_body<B>(mut body: B, length: usize) -> Result<Vec<u8>, Refusal>
where
    B: hyper::body::Body<Data = Bytes> + Unpin,
{
    let mut bytes = Vec::with_capacity(length);
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|_| Refusal::BadBody)?;
        if let Ok(data) = frame.into_data() {
            if data.len() > length - bytes.len() {
                return Err(Refusal::TooLarge);
            }
            bytes.extend_from_slice(&data);
        }
    }
    if bytes.len() != length {
        return Err(Refusal::BadBody);
    }
    Ok(bytes)
}

async fn answer(request: Request<Incoming>, length: usize, admitted: Admitted, check: Option<(Callers, Shown)>, shell: Arc<Shell>) -> Result<Response<Body>, Infallible> {
    let (mut parts, body) = request.into_parts();
    // The session, before a byte of the body is read (one check for every route, the
    // backend's): a route that needs one is refused at once without it, or with one of the
    // other kind; one that has it is handed who is calling.
    let queue_save = parts.uri.path() == crate::queue::SAVE_PATH;
    let mut save_slot = None;
    if let Some((callers, shown)) = check {
        match crate::accounts::admit::before_body(callers, shown) {
            Ok(Some(caller)) => {
                if queue_save {
                    match shell.queue_saves.take(caller.session) {
                        Ok(slot) => {
                            parts.extensions.insert(slot.clone());
                            save_slot = Some(slot);
                        }
                        Err(reason) => return Ok(session_response(crate::accounts::session::refused(reason))),
                    }
                }
                parts.extensions.insert(caller);
            }
            Ok(None) => {}
            Err(refused) => return Ok(session_response(refused)),
        }
    }
    let bytes = match tokio::time::timeout(BODY_DEADLINE, take_body(body, length)).await {
        Err(_) => {
            shell.count(Refusal::SlowBody);
            return Ok(refusal(StatusCode::REQUEST_TIMEOUT));
        }
        Ok(Err(kind)) => {
            shell.count(kind);
            return Ok(refusal(if kind == Refusal::TooLarge { StatusCode::PAYLOAD_TOO_LARGE } else { StatusCode::BAD_REQUEST }));
        }
        Ok(Ok(bytes)) => Bytes::from(bytes),
    };
    if queue_save && let Some(admit) = &shell.admit {
        parts.extensions.insert(crate::queue::ReceivedAt(admit.sharing_now()));
    }
    // A search waits for the catalogue behind Aurral, longer than the rest: those answers have
    // their own places, so that they never fill the ones kept for signing in.
    let requests = shell.asks.is_some() && [asks::PATH, admin::asks::PATH].contains(&parts.uri.path());
    let _place = match requests.then(|| shell.request_answers.try_acquire()).transpose() {
        Ok(place) => place,
        Err(_) => return Ok(session_response(crate::accounts::session::refused(crate::events::busy()))),
    };
    let deadline = if requests { crate::asks::ANSWER_WITHIN } else { ANSWER_DEADLINE };
    let request = Request::from_parts(parts, Body::from(bytes));
    let mut task = tokio::spawn(ADMITTED.scope(admitted, shell.router.clone().oneshot(request)));
    let mut response = match tokio::time::timeout(deadline, &mut task).await {
        Err(_) => {
            task.abort();
            shell.count(Refusal::Slow);
            refusal(StatusCode::SERVICE_UNAVAILABLE)
        }
        Ok(Err(_)) => {
            shell.count(Refusal::Fault);
            refusal(StatusCode::INTERNAL_SERVER_ERROR)
        }
        Ok(Ok(Ok(response))) => response,
        Ok(Ok(Err(never))) => match never {},
    };
    finish(&mut response);
    drop(save_slot);
    Ok(response)
}

/// The bytes read with the head, given again ahead of the rest of the connection.
pub(crate) struct Replay {
    ahead: Vec<u8>,
    at: usize,
    stream: Guarded,
}

impl Replay {
    pub(crate) fn new(ahead: Vec<u8>, stream: Guarded) -> Self {
        Replay { ahead, at: 0, stream }
    }
}

impl AsyncRead for Replay {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, into: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.at < this.ahead.len() {
            let given = into.remaining().min(this.ahead.len() - this.at);
            into.put_slice(&this.ahead[this.at..this.at + given]);
            this.at += given;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut this.stream).poll_read(cx, into)
    }
}

impl AsyncWrite for Replay {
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

/// A connection whose writes may make no progress for no longer than [`WRITE_DEADLINE`]:
/// past it, the write fails, the connection is closed, and it is counted.
pub(crate) struct Guarded {
    stream: TcpStream,
    stalled: Option<Pin<Box<Sleep>>>,
    given_up: GivenUp,
    shell: Arc<Shell>,
}

/// For whoever writes to a [`Guarded`] and stops waiting for one write without giving up the
/// connection: the next write is then given the whole of its time, and not what that one left.
#[derive(Clone, Default)]
pub(crate) struct GivenUp(Arc<AtomicBool>);

impl GivenUp {
    pub(crate) fn say(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl Guarded {
    fn new(stream: TcpStream, shell: Arc<Shell>) -> Self {
        Guarded { stream, stalled: None, given_up: GivenUp::default(), shell }
    }

    /// Bound what the system holds of what is written here and not yet taken. The bound is the
    /// connection's own, so it is set by a second handle, which tokio has the means for.
    pub(crate) fn hold_at_most(&self, bytes: u32) {
        #[cfg(unix)]
        if let Ok(same) = std::os::fd::AsFd::as_fd(&self.stream).try_clone_to_owned() {
            let _ = tokio::net::TcpSocket::from_std_stream(same.into()).set_send_buffer_size(bytes);
        }
        #[cfg(not(unix))]
        let _ = bytes;
    }

    fn given_up(&self) -> GivenUp {
        self.given_up.clone()
    }

    fn watch<T>(&mut self, done: Poll<io::Result<T>>, cx: &mut Context<'_>) -> Poll<io::Result<T>> {
        match done {
            Poll::Ready(done) => {
                self.stalled = None;
                Poll::Ready(done)
            }
            Poll::Pending => {
                if self.given_up.0.swap(false, Ordering::Relaxed) {
                    self.stalled = None;
                }
                let stalled = self.stalled.get_or_insert_with(|| Box::pin(tokio::time::sleep(WRITE_DEADLINE)));
                match stalled.as_mut().poll(cx) {
                    Poll::Ready(()) => {
                        self.shell.count(Refusal::Stalled);
                        Poll::Ready(Err(io::Error::new(io::ErrorKind::TimedOut, "a write made no progress")))
                    }
                    Poll::Pending => Poll::Pending,
                }
            }
        }
    }
}

impl AsyncRead for Guarded {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, into: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_read(cx, into)
    }
}

impl AsyncWrite for Guarded {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let done = Pin::new(&mut this.stream).poll_write(cx, bytes);
        this.watch(done, cx)
    }

    fn poll_write_vectored(self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[io::IoSlice<'_>]) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let done = Pin::new(&mut this.stream).poll_write_vectored(cx, bytes);
        this.watch(done, cx)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let done = Pin::new(&mut this.stream).poll_flush(cx);
        this.watch(done, cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_is_answered() {
        let proxy: IpAddr = "172.18.0.2".parse().unwrap();
        assert_eq!(peer("172.18.0.2".parse().unwrap(), proxy), Peer::Proxy);
        assert_eq!(peer("::ffff:172.18.0.2".parse().unwrap(), proxy), Peer::Proxy);
        assert_eq!(peer("127.0.0.1".parse().unwrap(), proxy), Peer::Health);
        assert_eq!(peer("::1".parse().unwrap(), proxy), Peer::Health);
        assert_eq!(peer("::ffff:127.0.0.1".parse().unwrap(), proxy), Peer::Health);
        for stranger in ["172.18.0.3", "127.0.0.2", "10.0.0.1", "::ffff:10.0.0.1", "fd00::2", "0.0.0.0"] {
            assert_eq!(peer(stranger.parse().unwrap(), proxy), Peer::Stranger, "{stranger}");
        }
        // A proxy on this machine's loopback is the proxy there, and needs its mark.
        let local: IpAddr = "127.0.0.1".parse().unwrap();
        assert_eq!(peer(local, local), Peer::Proxy);
    }

    /// The lead's ruling of 28 Nov: a proxy named, over the real listener on loopback. Its
    /// name's answer is a test's (no real lookup): the peer there is answered, another is
    /// answered nothing, a new address is followed, and a name not found answers no one.
    #[test]
    fn a_proxy_named_is_answered_where_its_name_says_and_nowhere_else() {
        use std::io::{Read, Write};
        use std::sync::Mutex;
        use std::time::Duration;

        let at: Arc<Mutex<Option<IpAddr>>> = Arc::new(Mutex::new(Some("127.0.0.2".parse().unwrap())));
        let lookups = Arc::new(AtomicUsize::new(0));
        let resolve: crate::proxy::Resolver = {
            let (at, lookups) = (at.clone(), lookups.clone());
            Arc::new(move |name: &str| {
                assert_eq!(name, "npm");
                lookups.fetch_add(1, Ordering::SeqCst);
                let found = *at.lock().unwrap();
                Box::pin(async move { found.map(|found| vec![found]).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no")) })
            })
        };
        let fresh = Duration::from_millis(300);
        let proxy = Proxy::named_with("npm".into(), resolve, false, fresh, fresh, Duration::from_secs(2));
        let hello = Hello::for_accounts(crate::version(), proto::BackendId::from_bytes([7; 16]), proto::SPEAKS);
        let shell = Shell::with_proxy(proxy, router(&hello), head::ROUTES.iter().copied().filter(|route| route.path == proto::HELLO).collect());
        let (bound, listening) = std::sync::mpsc::channel();
        let serving = shell.clone();
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap().block_on(async move {
                let listener = listen("127.0.0.1:0".parse().unwrap()).unwrap();
                bound.send(listener.local_addr().unwrap()).unwrap();
                serve(listener, serving, false).await;
            });
        });
        let to = listening.recv().unwrap();
        let ask = |from: &str| -> Vec<u8> {
            let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
            socket.bind(&std::net::SocketAddr::new(from.parse().unwrap(), 0).into()).unwrap();
            socket.connect(&to.into()).unwrap();
            let mut stream: std::net::TcpStream = socket.into();
            stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
            let _ = stream.write_all(format!("GET {} HTTP/1.1\r\nHost: nexus.example.org\r\nX-Nexus-Scheme: https\r\n\r\n", proto::HELLO).as_bytes());
            let mut written = Vec::new();
            let _ = stream.read_to_end(&mut written);
            written
        };
        let answered = |written: &[u8]| written.starts_with(b"HTTP/1.1 200 ");
        assert!(answered(&ask("127.0.0.2")), "the peer at the name");
        assert_eq!(ask("127.0.0.3"), b"", "another on the network: nothing");
        assert_eq!(shell.refused(Refusal::Stranger), 1);
        // The proxy started again elsewhere: followed once the answer is old.
        *at.lock().unwrap() = Some("127.0.0.3".parse().unwrap());
        std::thread::sleep(fresh + Duration::from_millis(100));
        assert!(answered(&ask("127.0.0.3")));
        assert_eq!(ask("127.0.0.2"), b"");
        // The name not found: no one is the proxy; back when it is found again.
        *at.lock().unwrap() = None;
        std::thread::sleep(fresh + Duration::from_millis(100));
        assert_eq!(ask("127.0.0.3"), b"");
        assert_eq!(ask("127.0.0.2"), b"");
        *at.lock().unwrap() = Some("127.0.0.2".parse().unwrap());
        std::thread::sleep(fresh + Duration::from_millis(100));
        assert!(answered(&ask("127.0.0.2")));
        // A burst within one answer's life: one lookup more at most.
        let before = lookups.load(Ordering::SeqCst);
        for _ in 0..20 {
            assert!(answered(&ask("127.0.0.2")));
        }
        assert!(lookups.load(Ordering::SeqCst) - before <= 1);
        // The health check from this machine is unchanged.
        assert!(answered(&ask("127.0.0.1")));
    }

    #[test]
    fn the_gates_answer_is_one_and_bare() {
        let gate = String::from_utf8(bare(GATE)).unwrap();
        assert_eq!(
            gate,
            "HTTP/1.1 400 Bad Request\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
    }

    #[test]
    fn the_counts_are_taken_once() {
        let shell = Shell::with_routes("172.18.0.2".parse().unwrap(), Router::new(), Vec::new());
        assert_eq!(shell.take_counts(), None);
        shell.count(Refusal::Stranger);
        shell.count(Refusal::Stranger);
        shell.count(Refusal::NotPlain);
        assert_eq!(
            shell.take_counts().as_deref(),
            Some("Refused since the last count: 2 from an address other than the proxy's; 1 for an address not in plain form.")
        );
        assert_eq!(shell.take_counts(), None);
        for (index, (kind, _)) in REFUSALS.iter().enumerate() {
            assert_eq!(*kind as usize, index);
        }
    }

    /// A body in as many one-byte pieces as it has bytes.
    struct Crumbs(usize);

    impl hyper::body::Body for Crumbs {
        type Data = Bytes;
        type Error = Infallible;

        fn poll_frame(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Result<hyper::body::Frame<Bytes>, Infallible>>> {
            let this = self.get_mut();
            if this.0 == 0 {
                return Poll::Ready(None);
            }
            this.0 -= 1;
            Poll::Ready(Some(Ok(hyper::body::Frame::data(Bytes::from_static(b"a")))))
        }
    }

    #[test]
    fn a_body_in_crumbs_costs_its_length_and_no_more() {
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        runtime.block_on(async {
            let bytes = take_body(Crumbs(BODY_MAX_BYTES), BODY_MAX_BYTES).await.unwrap();
            assert_eq!(bytes.len(), BODY_MAX_BYTES);
            // One buffer, of exactly the length declared: the pieces were each let go.
            assert_eq!(bytes.capacity(), BODY_MAX_BYTES);
            assert_eq!(take_body(Crumbs(11), 10).await, Err(Refusal::TooLarge));
            assert_eq!(take_body(Crumbs(9), 10).await, Err(Refusal::BadBody));
        });
    }
}
