//! Requests use the released Lidarr operations over a line owned by the server.
//! No request data can select the line's origin, credentials, or redirect target.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::http::header::{CONNECTION, CONTENT_TYPE, HOST};
use axum::http::{HeaderValue, Method, Request};
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::rt::TokioIo;
use nexus_core::{bulk, http};
use nexus_core::bulk::PreparedBatch;
use nexus_core::lidarr::{self, AlbumPlacement, Lidarr, PlacementRecovery};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::runtime::Handle;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::{ClientConfig, RootCertStore, crypto, pki_types::ServerName};
use url::Url;

use std::collections::{HashMap, HashSet, VecDeque};
use std::num::NonZeroU64;
use std::sync::{Mutex, MutexGuard};

use axum::{Extension, Router};
use axum::body::Body;
use axum::extract::State;
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, Response, Uri};
use axum::routing::post;
use nexus_core::nexus::account::{
    self, AccountId, DeviceId, NotSignedIn, Receipt, RequestHead, SessionId,
};
use nexus_core::nexus::admin;
use nexus_core::nexus::events::clean_display_text;
use nexus_core::nexus::kept::{
    Access, Account, Bearer, Denied, Fingerprint, GrantUse, SessionKind, Status,
};
use nexus_core::nexus::requests::{
    self as wire, AlbumView, Answer, ArtistView, AskedRelease, AttributionPage, AttributionRow,
    Availability, BatchAlbum, BatchLine,
    BatchLineProgress, BatchLineView, Call, Change, Completed, JobId, LidarrNumber,
    ListedView, MusicBrainzId, PageCursor, QueueState, QueuedItem, QueuedKind, Refusal, Search,
    SessionOffers, lidarr_items,
};
use nexus_core::offer::Offer;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Notify;

use crate::accounts::{admit::Caller, rows, session::Accounts, setup::random};
use crate::events;
use crate::store::keeper::Keeper;

const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(8);
// The released Windows Lidarr line allows 30 seconds for response headers.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const ANSWER_TIMEOUT: Duration = Duration::from_secs(33);
const UPSTREAM_HEAD_BYTES: usize = 16 * 1024;

#[derive(Clone)]
pub struct Endpoint {
    address: admin::InternalAddress,
    url: Url,
    api: String,
    tls: Option<TlsConnector>,
}

impl Endpoint {
    fn new(address: admin::InternalAddress) -> Option<Self> {
        let url = Url::parse(address.as_str()).ok()?;
        let origin = lidarr::origin(address.as_str()).ok()?;
        if !matches!(url.scheme(), "http" | "https") || url.port_or_known_default()? != origin.port
            || !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some()
        {
            return None;
        }
        let api = format!("{}/api/v1/", url.path().trim_end_matches('/'));
        let tls = (url.scheme() == "https").then(|| {
            let mut roots = RootCertStore::empty();
            roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
            let mut config = ClientConfig::builder_with_provider(Arc::new(crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .expect("ring supports the default TLS versions")
                .with_root_certificates(roots)
                .with_no_client_auth();
            config.alpn_protocols = vec![b"http/1.1".to_vec()];
            TlsConnector::from(Arc::new(config))
        });
        Some(Self { address, url, api, tls })
    }

    fn lidarr(&self, runtime: Handle, key: &str, deadline: Option<Instant>) -> Lidarr {
        self.lidarr_with(runtime, key, deadline, None, None, None, Aside::default())
    }

    fn lidarr_with(
        &self, runtime: Handle, key: &str, deadline: Option<Instant>,
        before_write: Option<Arc<dyn Fn() -> bool + Send + Sync>>, batch_outage: Option<Arc<AtomicBool>>,
        refusing: Option<Arc<Refusing>>, aside: Aside,
    ) -> Lidarr {
        let within = deadline.map_or(UPSTREAM_TIMEOUT, |deadline| deadline.saturating_duration_since(Instant::now()));
        Lidarr::new(self.url.as_str(), key, None, Arc::new(Line {
            endpoint: self.clone(), runtime, deadline, within, before_write, batch_outage, ran_out: None, refusing, aside,
        }))
    }

    /// A read's line, which says when an exchange's time ran out.
    fn lidarr_timed(
        &self, runtime: Handle, key: &str, deadline: Instant, ran_out: Arc<AtomicBool>, aside: Aside,
    ) -> Lidarr {
        let within = deadline.saturating_duration_since(Instant::now());
        Lidarr::new(self.url.as_str(), key, None, Arc::new(Line {
            endpoint: self.clone(), runtime, deadline: Some(deadline), within, before_write: None,
            batch_outage: None, ran_out: Some(ran_out), refusing: None, aside,
        }))
    }

    fn request(&self, sent: &http::Request<'_>) -> Option<Request<Full<Bytes>>> {
        let url = Url::parse(sent.url).ok()?;
        if url.origin() != self.url.origin()
            || !url.username().is_empty() || url.password().is_some()
            || url.fragment().is_some() || !url.path().starts_with(&self.api)
        {
            return None;
        }
        let (method, data) = match sent.method {
            http::Method::Get => (Method::GET, ""),
            http::Method::Post(body) => (Method::POST, body),
            http::Method::Put(body) => (Method::PUT, body),
        };
        let authority = &self.url[url::Position::BeforeHost..url::Position::AfterPort];
        let target = &url[url::Position::BeforePath..url::Position::AfterQuery];
        let mut builder = Request::builder().method(method).uri(target)
            .header(HOST, authority).header(CONNECTION, "close");
        for &(name, value) in sent.headers {
            if name.eq_ignore_ascii_case("x-api-key") {
                let mut value = HeaderValue::from_str(value).ok()?;
                value.set_sensitive(true);
                builder = builder.header("x-api-key", value);
            } else if name.eq_ignore_ascii_case(CONTENT_TYPE.as_str()) {
                builder = builder.header(CONTENT_TYPE, value);
            }
        }
        builder.body(Full::new(Bytes::copy_from_slice(data.as_bytes()))).ok()
    }

    async fn ask(&self, request: Request<Full<Bytes>>) -> Option<(u16, String)> {
        let host = match self.url.host()? {
            url::Host::Domain(host) => host.to_owned(),
            url::Host::Ipv4(host) => host.to_string(),
            url::Host::Ipv6(host) => host.to_string(),
        };
        let key = request.headers().get("x-api-key")?.clone();
        let tcp = TcpStream::connect((host.as_str(), self.url.port_or_known_default()?)).await.ok()?;
        let (status, body) = match &self.tls {
            None => exchange(tcp, request).await,
            Some(tls) => {
                let name = ServerName::try_from(host).ok()?;
                exchange(tls.connect(name, tcp).await.ok()?, request).await
            }
        }?;
        // A service may reflect its own address or request headers. Refuse
        // the reflected result before the core sees any of that text.
        let key = key.to_str().ok()?;
        let address = self.url.as_str().trim_end_matches('/');
        let body = if contains_secret(&body, key, address) { "Invalid upstream JSON".into() } else { body };
        Some((status, body))
    }
}

fn contains_secret(body: &str, key: &str, address: &str) -> bool {
    let matches = |text: &str| text.contains(key) || text.contains(address);
    if matches(body) {
        return true;
    }
    if !body.contains('\\') {
        return false;
    }
    // JSON escaping can hide either value from comparison with the received
    // bytes. Inspect decoded string values only when escapes occur.
    fn includes(value: &serde_json::Value, matches: &impl Fn(&str) -> bool) -> bool {
        match value {
            serde_json::Value::String(text) => matches(text),
            serde_json::Value::Array(items) => items.iter().any(|item| includes(item, matches)),
            serde_json::Value::Object(items) => items.values().any(|item| includes(item, matches)),
            _ => false,
        }
    }
    serde_json::from_str::<serde_json::Value>(body).is_ok_and(|value| includes(&value, &matches))
}

/// What Lidarr goes on answering with an error, each time it is asked: such a thing is asked
/// once at a time until it has been answered.
#[derive(Default)]
struct Refusing {
    /// The last read of all.
    last: AtomicBool,
    /// Each of these, whatever else is answered meanwhile.
    at: Mutex<HashSet<String>>,
}

struct Line {
    endpoint: Endpoint,
    runtime: Handle,
    deadline: Option<Instant>,
    within: Duration,
    before_write: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    batch_outage: Option<Arc<AtomicBool>>,
    /// Set when an exchange ended because its time ran out.
    ran_out: Option<Arc<AtomicBool>>,
    /// For a request or an import: what it reads is read again after an error.
    refusing: Option<Arc<Refusing>>,
    aside: Aside,
}

/// How long after an error a request or an import reads the same of Lidarr again, each time.
const READ_AGAIN: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(4)];

/// What a line may do besides sending: the account whose reads may go out in pairs, and
/// where its calls are timed. Neither changes what is sent.
#[derive(Clone, Default)]
struct Aside {
    pairs: Option<(Arc<Mutex<Rooms>>, u64)>,
    steps: Option<Arc<Steps>>,
}

impl Line {
    fn ran_out(&self) {
        if let Some(ran_out) = &self.ran_out {
            ran_out.store(true, Ordering::Relaxed);
        }
    }

    /// One exchange with Lidarr.
    fn once(&self, question: &http::Request<'_>) -> Result<http::Response, http::Failure> {
        let unreachable = || http::Failure::Reach("No usable response.".into());
        if self.batch_outage.as_ref().is_some_and(|outage| outage.load(Ordering::Relaxed)) {
            return Err(unreachable());
        }
        let request = self.endpoint.request(question).ok_or_else(unreachable)?;
        let since = Instant::now();
        let timed = self.aside.steps.as_ref().map(|steps| {
            let path = request.uri().path();
            (steps, request.method().clone(), path.strip_prefix(&self.endpoint.api).unwrap_or_default().to_owned())
        });
        let said = |went| {
            if let Some((steps, method, path)) = &timed {
                steps.call(method, path, since, went);
            }
        };
        if request.method() != Method::GET && self.before_write.as_ref().is_some_and(|keep| !keep()) {
            said(Went::NotSent);
            return Err(unreachable());
        }
        let within = question.patience.unwrap_or(self.within).min(self.within);
        let within = self.deadline.map_or(within, |deadline| within.min(deadline.saturating_duration_since(Instant::now())));
        if within.is_zero() {
            if let Some(outage) = &self.batch_outage {
                outage.store(true, Ordering::Relaxed);
            }
            self.ran_out();
            said(Went::OutOfTime);
            return Err(unreachable());
        }
        let answer = self.runtime.block_on(async {
            tokio::time::timeout(within, self.endpoint.ask(request)).await
        });
        said(match &answer {
            Err(_) => Went::OutOfTime,
            Ok(None) => Went::NoAnswer,
            Ok(Some((200..=299, _))) => Went::Ok,
            Ok(Some((status, _))) => Went::Answered(*status),
        });
        let answer = answer.unwrap_or_else(|_| {
            self.ran_out();
            None
        });
        if let Some(outage) = &self.batch_outage
            && answer.as_ref().is_none_or(|(status, _)| matches!(status, 502..=504))
        {
            outage.store(true, Ordering::Relaxed);
            return Err(unreachable());
        }
        let (status, body) = answer.ok_or_else(unreachable)?;
        Ok(http::Response::new(status, Vec::new(), move || Ok(body)))
    }
}

impl http::Http for Line {
    /// What a request or an import reads is read again if Lidarr, which is there, answers with
    /// an error of its own: one that passes is no reason to give up the whole of it. A change
    /// is sent once, whatever the answer: it may have been made. A Lidarr that goes on like
    /// that costs this wait once, not at every read after it.
    fn send(&self, question: &http::Request<'_>) -> Result<http::Response, http::Failure> {
        let mut answer = self.once(question);
        let Some(refusing) = self.refusing.as_ref().filter(|_| question.method == http::Method::Get) else { return answer };
        let refused = |answer: &Result<http::Response, http::Failure>|
            answer.as_ref().is_ok_and(|answer| matches!(answer.status, 500..=599) && !matches!(answer.status, 502..=504));
        if !refusing.last.load(Ordering::Relaxed) && !lock(&refusing.at).contains(question.url) {
            for wait in READ_AGAIN {
                if !refused(&answer) || self.deadline.is_some_and(|deadline| deadline <= Instant::now() + wait) {
                    break;
                }
                http::Http::pause(self, wait)?;
                answer = self.once(question);
            }
        }
        let refused = refused(&answer);
        refusing.last.store(refused, Ordering::Relaxed);
        let mut at = lock(&refusing.at);
        if refused { at.insert(question.url.to_owned()); } else { at.remove(question.url); }
        answer
    }

    fn pause(&self, wait: Duration) -> Result<(), http::Failure> {
        let since = Instant::now();
        std::thread::sleep(wait);
        if let Some(steps) = &self.aside.steps {
            steps.paused(since);
        }
        Ok(())
    }

    fn beside(&self) -> Option<Box<dyn Send>> {
        let (rooms, account) = self.aside.pairs.as_ref()?;
        Some(Box::new(Place::beside(rooms.clone(), *account)?))
    }
}

async fn exchange(io: impl AsyncRead + AsyncWrite + Unpin + Send + 'static, request: Request<Full<Bytes>>) -> Option<(u16, String)> {
    let (mut sender, connection) = hyper::client::conn::http1::Builder::new()
        .max_buf_size(UPSTREAM_HEAD_BYTES).handshake(TokioIo::new(io)).await.ok()?;
    let answer = async {
        let response = sender.send_request(request).await.ok()?;
        let status = response.status();
        if !status.is_success() {
            return Some((status.as_u16(), String::new()));
        }
        let body = Limited::new(response.into_body(), http::BODY_LIMIT as usize).collect().await.ok()?.to_bytes();
        Some((status.as_u16(), String::from_utf8(body.to_vec()).ok()?))
    };
    let _driver = ConnectionDriver(tokio::spawn(connection).abort_handle());
    answer.await
}

struct ConnectionDriver(tokio::task::AbortHandle);

impl Drop for ConnectionDriver {
    fn drop(&mut self) {
        self.0.abort();
    }
}

mod pace;
mod pages;
mod reading;
mod searches;
mod steps;
mod taken_up;
mod way_back;
#[cfg(test)]
mod tests;

use pages::{PageRead, Pages};
use searches::SearchFor;
use steps::{Ended, Say, Steps, Went};

const MAX_BOOKS: usize = 64;
const BOOKS_PER_ACCOUNT: usize = 4;
const MAX_SNAPSHOTS: usize = 16;
const ACCOUNT_SLOT_MAX: usize = 24;

struct Health {
    restore: u64,
    revision: u64,
    stamp: [u8; 32],
    reachable: bool,
}

#[derive(Clone, Copy)]
struct InLineSince {
    number: u64,
    asked: Instant,
    /// Since it was asked for, or last put back.
    since: Instant,
}

pub(crate) struct Requests {
    accounts: Arc<Accounts>,
    origin: Option<Arc<str>>,
    endpoint: Option<Endpoint>,
    rooms: Arc<Mutex<Rooms>>,
    books: Mutex<Books>,
    wake: Arc<Notify>,
    mutation: Arc<tokio::sync::Mutex<()>>,
    health: Arc<Mutex<Option<Health>>>,
    /// Told when someone begins to wait for Lidarr (see `pace`).
    look: Arc<Notify>,
    /// Told when a request begins to wait for Lidarr to read artists in (see `reading`).
    reading: Arc<Notify>,
    /// The "new releases" settings no job at work has in hand (see `way_back`).
    left: Mutex<way_back::Left>,
    /// When a worker last found Lidarr away: as good as a look.
    found_away: Mutex<Option<tokio::time::Instant>>,
    /// For the log's lines alone (see `steps`): where they go, how many requests there have
    /// been since the start, and when each still in line was asked for.
    say: Mutex<Say>,
    counted: std::sync::atomic::AtomicU64,
    in_line: Mutex<HashMap<i64, InLineSince>>,
    pages: Pages,
    /// [`READ_WAIT`] and [`READ_ANSWER_WITHIN`], shorter in tests that see a read told
    /// "busy" after them.
    read_wait_ms: std::sync::atomic::AtomicU64,
    read_answer_within_ms: std::sync::atomic::AtomicU64,
}

impl Requests {
    pub(crate) fn new(accounts: Arc<Accounts>, origin: Option<Arc<str>>) -> Arc<Self> {
        let endpoint = accounts.lidarr.clone().and_then(Endpoint::new);
        Arc::new(Self {
            accounts,
            origin,
            endpoint,
            rooms: Arc::default(),
            books: Mutex::default(),
            wake: Arc::new(Notify::new()),
            mutation: Arc::default(),
            health: Arc::default(),
            look: Arc::new(Notify::new()),
            reading: Arc::new(Notify::new()),
            left: Mutex::default(),
            found_away: Mutex::default(),
            say: Mutex::new(steps::log()),
            counted: Default::default(),
            in_line: Mutex::default(),
            pages: Pages::default(),
            read_wait_ms: std::sync::atomic::AtomicU64::new(READ_WAIT.as_millis() as u64),
            read_answer_within_ms: std::sync::atomic::AtomicU64::new(READ_ANSWER_WITHIN.as_millis() as u64),
        })
    }

    fn read_wait(&self) -> Duration {
        Duration::from_millis(self.read_wait_ms.load(Ordering::Relaxed))
    }

    fn read_answer_within(&self) -> Duration {
        Duration::from_millis(self.read_answer_within_ms.load(Ordering::Relaxed))
    }

    #[cfg(test)]
    pub(crate) fn set_read_wait(&self, wait: Duration) {
        self.read_wait_ms.store(wait.as_millis() as u64, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn set_read_answer_within(&self, within: Duration) {
        self.read_answer_within_ms.store(within.as_millis() as u64, Ordering::Relaxed);
    }

    /// Reads waiting for a place at Lidarr, and reads there now.
    #[cfg(test)]
    pub(crate) fn reads(&self) -> (usize, usize) {
        let held = lock(&self.rooms);
        (held.line.iter().filter(|waiter| waiter.wants == Wants::Read).count(), held.reading.values().sum())
    }

    pub(crate) fn router(self: &Arc<Self>, base: Router) -> Router {
        base.merge(Router::new()
            .route(wire::REQUESTS, post(call))
            .route(wire::ADMIN_REQUESTS, post(call))
            .route(admin::SET_REQUESTS_ENABLED, post(set_requests_enabled))
            .route(admin::GET_LIDARR_SETTING, post(get_lidarr))
            .route(admin::SET_LIDARR, post(set_lidarr))
            .route(wire::ADMIN_ATTRIBUTION, post(attribution))
            .with_state(self.clone()))
    }

    fn admitted(
        &self, headers: &HeaderMap, caller: Option<Extension<Caller>>, head: &RequestHead,
    ) -> Result<Ingress, account::Refusal> {
        let hash = Fingerprint::of(bearer(headers)?.expose_bytes());
        // The shared listener can withhold Caller for an unproven bearer after a
        // put-back. Use the body's restore number to issue the expected refusal.
        self.accounts.live(head, &hash)?;
        let Extension(caller) = caller.ok_or_else(ended)?;
        Ok(Ingress { hash, caller })
    }

    async fn shown<T: Send + 'static>(
        &self,
        ingress: Ingress,
        head: RequestHead,
        step: impl FnOnce(&mut Keeper, Actor) -> Result<T, account::Refusal> + Send + 'static,
    ) -> Result<(T, Receipt), account::Refusal> {
        self.accounts.live(&head, &ingress.hash)?;
        let clock = self.accounts.clock.clone();
        events::answer(self.accounts.desk.ask(move |keeper| {
            let now = clock();
            let (_, device, account, kind) = events::authenticated(keeper, &head, &ingress.hash, Access::Read, now)?;
            ingress.check(&account, device, kind)?;
            let actor = Actor { account: account.state().id, session: ingress.caller.session, admin_page: kind == SessionKind::AdminPage && account.state().admin,
                restore: head.restore, now: keeper.clock(now).effective() };
            let done = step(keeper, actor)?;
            Ok((done, events::receipt(keeper, account.state())?))
        }).await)
    }
}

fn bearer(headers: &HeaderMap) -> Result<account::Session, account::Refusal> {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let value = values.next().and_then(|value| value.to_str().ok()).ok_or_else(ended)?;
    if values.next().is_some() {
        return Err(ended());
    }
    account::Session::from_authorization(value).ok_or_else(ended)
}

fn ended() -> account::Refusal {
    account::Refusal::NotSignedIn(NotSignedIn::SessionEnded)
}

fn session_id(account: &Account, device: DeviceId) -> Result<SessionId, account::Refusal> {
    account.rows().devices.get(&device).and_then(|row| row.session.as_ref()).map(|session| session.id).ok_or_else(ended)
}

#[derive(Clone)]
struct Ingress {
    hash: Fingerprint,
    caller: Caller,
}

impl Ingress {
    fn check(&self, account: &Account, device: DeviceId, kind: SessionKind) -> Result<(), account::Refusal> {
        if account.state().id != self.caller.account || device != self.caller.device
            || session_id(account, device)? != self.caller.session || kind != self.caller.kind
        {
            return Err(ended());
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct Actor {
    account: AccountId,
    session: SessionId,
    admin_page: bool,
    restore: u64,
    now: u64,
}

fn access(keeper: &Keeper, account: AccountId) -> Result<wire::RequestsAccess, Refusal> {
    let on = keeper.requests_switch(account.get()).map_err(|_| Refusal::NotDealtWith)?.enabled;
    Ok(if on { wire::RequestsAccess::On } else { wire::RequestsAccess::Off })
}

fn lock<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|poison| poison.into_inner())
}

// Admission (S27). The design's "one at a time for an account; four at a time in all;
// sixteen waiting" (16.1) is about changes, and holds for them as it did: one job's
// reservation per account and four in all, and a job's place at Lidarr is the account's
// alone. Reads are not changes. They wait in a line of stated length (19.3) for one of
// the same four places at Lidarr, so what protected Lidarr and the server still holds
// across every account.

/// Calls of one account being answered at once (every requests call). The four reads
/// in the line below, and two more that do not go to Lidarr (a Request, a job's poll, a
/// list), so one account never holds every one of the listener's eight answer places.
const CALLS_PER_ACCOUNT: usize = 6;
/// Reads of one account at Lidarr at once. A search asks two lookups together (albums
/// and artists, or albums and singles): two lets them run side by side.
const READS_AT_LIDARR: usize = 2;
/// Reads of one account in the line, at Lidarr or waiting: two lookups of a search on
/// each of two devices.
const READS_PER_ACCOUNT: usize = 4;
/// Reads of every account in the line. Two of the listener's eight answer places
/// ([`crate::serve::REQUEST_ANSWERS`]) are always left for calls that do not go to Lidarr.
const READS_IN_LINE: usize = 6;
/// How long a read waits for its place before it is told "busy": a read that waited this
/// long still has 15 s at Lidarr ([`READ_ANSWER_WITHIN`] less this), half a search's 30.
pub(crate) const READ_WAIT: Duration = Duration::from_secs(12);
/// A read's answer leaves within this of its arrival, waiting and Lidarr together, so that
/// it reaches the slowest-to-wait app still listening: the phone stops listening after
/// [`PHONE_SILENCE_LIMIT`] without a byte, and the proxy and the network take their share.
const READ_ANSWER_WITHIN: Duration = Duration::from_secs(27);
/// The phone's transport gives up after 30 s with nothing read (the Android repository's
/// `CoreHttp.kt`, `ANSWER_SECONDS = 30`, its `readTimeout` on every call but linking). The
/// server sends nothing before the answer, so this bounds a whole requests call.
const PHONE_SILENCE_LIMIT: Duration = Duration::from_secs(30);
/// What the answer's way back to the phone may take: the writer's last step, the proxy,
/// the network.
const ANSWER_MARGIN: Duration = Duration::from_secs(3);

// The bounds a requests read lives by, checked as the program is built.
const _: () = {
    let (wait, within) = (READ_WAIT.as_millis(), READ_ANSWER_WITHIN.as_millis());
    // A read that waited its whole time still has half a search's time at Lidarr.
    assert!(within - wait >= SEARCH_TIMEOUT.as_millis() / 2);
    // Its answer is out before the phone stops listening, with room for the way back ...
    assert!(within + ANSWER_MARGIN.as_millis() <= PHONE_SILENCE_LIMIT.as_millis());
    // ... and so before core's own limit for a requests call (Windows: the same, less
    // 250 ms for its call process, `src/nexus/call.rs`) ...
    assert!(PHONE_SILENCE_LIMIT.as_millis() <= nexus_core::nexus::client::REQUESTS_WITHIN_MS as u128);
    // ... and before the listener gives up on the answer and says 503.
    assert!(within + 2_000 <= ANSWER_TIMEOUT.as_millis());
    // Two of the listener's answer places are always free for calls that do not go to
    // Lidarr, and one account never holds them all.
    assert!(READS_IN_LINE + 2 <= crate::serve::REQUEST_ANSWERS);
    assert!(CALLS_PER_ACCOUNT < crate::serve::REQUEST_ANSWERS);
    assert!(READS_AT_LIDARR <= READS_PER_ACCOUNT && READS_PER_ACCOUNT + 2 <= CALLS_PER_ACCOUNT);
    // Nor every place at Lidarr, with the second of two reads made side by side.
    assert!(READS_AT_LIDARR + 1 < wire::RUNNING_MAX);
};

#[derive(Default)]
struct Rooms {
    /// Requests calls being answered, by account.
    ingress: HashMap<u64, usize>,
    /// Places at Lidarr that are one account's alone: a change job's, the start-up
    /// restore's (account 0), the page's.
    upstream: HashSet<u64>,
    /// Places at Lidarr taken by reads, by account.
    reading: HashMap<u64, usize>,
    /// Places at Lidarr taken by the second of two reads made side by side, by account.
    beside: HashMap<u64, usize>,
    /// Who waits for a place at Lidarr, in the order they came.
    line: VecDeque<Waiter>,
    tickets: u64,
    jobs: HashMap<i64, ClaimedJob>,
    working_jobs: HashSet<i64>,
    /// The artists whose "new releases" setting a job at work has turned off, with that job.
    recovery_jobs: HashMap<([u8; 32], i64), i64>,
    /// Requests that wait for Lidarr to have read in the artists of the imports at work, until
    /// a look finds it has (see `reading`). None once no import is at work.
    held: HashMap<i64, reading::Why>,
    /// Last account whose queued job was claimed, for round-robin across accounts.
    last_account: u64,
    available: Arc<Notify>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Wants {
    Read,
    Job(i64),
}

#[derive(Clone, Copy)]
struct Waiter {
    ticket: u64,
    account: u64,
    wants: Wants,
}

impl Rooms {
    fn import_asking(&self) -> bool {
        self.jobs.values().any(|job| job.batch && job.between)
    }

    fn places(&self) -> usize {
        self.upstream.len() + self.reading.values().sum::<usize>() + self.beside.values().sum::<usize>()
    }

    fn reading(&self, account: u64) -> usize {
        self.reading.get(&account).copied().unwrap_or(0)
    }

    fn reads_of(&self, account: u64) -> usize {
        self.reading(account) + self.line.iter().filter(|waiter| waiter.account == account && waiter.wants == Wants::Read).count()
    }

    fn reads_in_line(&self) -> usize {
        self.reading.values().sum::<usize>() + self.line.iter().filter(|waiter| waiter.wants == Wants::Read).count()
    }

    /// Whether the waiter at `index` could take its place now, ignoring who is ahead of it
    /// of other accounts. A job's place is its account's alone, as before; a job waits
    /// behind its account's reads that came first, and reads that came after it wait for
    /// it.
    fn may_start(&self, index: usize) -> bool {
        let waiter = self.line[index];
        let account = waiter.account;
        if self.places() >= wire::RUNNING_MAX || self.upstream.contains(&account) {
            return false;
        }
        let mut ahead = self.line.iter().take(index).filter(|earlier| earlier.account == account);
        match waiter.wants {
            Wants::Read => self.reading(account) < READS_AT_LIDARR && !ahead.any(|earlier| earlier.wants != Wants::Read),
            Wants::Job(_) => self.reading(account) == 0 && ahead.next().is_none(),
        }
    }

    /// The first in the line who could start now: every place goes in the order asked.
    fn first_ready(&self) -> Option<u64> {
        (0..self.line.len()).find(|&index| self.may_start(index)).map(|index| self.line[index].ticket)
    }
}

/// One place in the line for a place at Lidarr. Leaving the line, by starting, by
/// giving up or by being dropped (the caller hung up), wakes the rest to look again.
struct InLine {
    rooms: Arc<Mutex<Rooms>>,
    ticket: u64,
}

impl InLine {
    fn join(rooms: Arc<Mutex<Rooms>>, held: &mut Rooms, account: u64, wants: Wants) -> Self {
        held.tickets += 1;
        let ticket = held.tickets;
        held.line.push_back(Waiter { ticket, account, wants });
        Self { rooms, ticket }
    }

    fn try_start(&self) -> Option<Place> {
        let mut held = lock(&self.rooms);
        if held.first_ready() != Some(self.ticket) {
            return None;
        }
        let at = held.line.iter().position(|waiter| waiter.ticket == self.ticket).expect("a waiter is in the line until it leaves");
        let waiter = held.line.remove(at).expect("found just now");
        let place = match waiter.wants {
            Wants::Read => {
                *held.reading.entry(waiter.account).or_default() += 1;
                Place { rooms: self.rooms.clone(), account: waiter.account, held: Held::Read, job: None }
            }
            Wants::Job(row) => {
                held.upstream.insert(waiter.account);
                held.working_jobs.insert(row);
                Place { rooms: self.rooms.clone(), account: waiter.account, held: Held::Alone, job: Some(row) }
            }
        };
        // Someone behind may be able to start too (a second place was free).
        held.available.notify_waiters();
        Some(place)
    }
}

impl Drop for InLine {
    fn drop(&mut self) {
        let mut held = lock(&self.rooms);
        if let Some(at) = held.line.iter().position(|waiter| waiter.ticket == self.ticket) {
            held.line.remove(at);
            held.available.notify_waiters();
        }
    }
}

/// Said by the listener for each requests call: it ends when the caller hangs up (or the
/// answer has gone).
#[derive(Clone)]
pub(crate) struct Hangup(tokio::sync::watch::Receiver<()>);

/// What the listener keeps while it answers a call, and the call's [`Hangup`].
pub(crate) fn hangup() -> (tokio::sync::watch::Sender<()>, Hangup) {
    let (present, gone) = tokio::sync::watch::channel(());
    (present, Hangup(gone))
}

async fn hung_up(hangup: &mut Option<Hangup>) {
    match hangup {
        Some(Hangup(gone)) => while gone.changed().await.is_ok() {},
        None => std::future::pending().await,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum NoPlace {
    /// The line is full for this account or for everyone: "busy" at once.
    Full,
    /// Waited [`READ_WAIT`]: "busy".
    Late,
    /// The caller hung up while it waited.
    Gone,
}

/// Whether a read had its place at once or waited for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Turn {
    AtOnce,
    Waited,
}

/// A read's place at Lidarr: at once if one is free and nobody waits ahead of it, else in
/// its turn, until `until` or until its caller hangs up.
async fn read_place(
    rooms: &Arc<Mutex<Rooms>>, account: u64, until: tokio::time::Instant, hangup: &mut Option<Hangup>,
) -> Result<(Place, Turn), NoPlace> {
    let (available, waiting) = {
        let mut held = lock(rooms);
        if held.reads_of(account) >= READS_PER_ACCOUNT || held.reads_in_line() >= READS_IN_LINE {
            return Err(NoPlace::Full);
        }
        let available = held.available.clone();
        (available, InLine::join(rooms.clone(), &mut held, account, Wants::Read))
    };
    let mut turn = Turn::AtOnce;
    loop {
        let notified = available.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if let Some(place) = waiting.try_start() {
            return Ok((place, turn));
        }
        turn = Turn::Waited;
        tokio::select! {
            () = &mut notified => {}
            () = tokio::time::sleep_until(until) => return Err(NoPlace::Late),
            () = hung_up(hangup) => return Err(NoPlace::Gone),
        }
    }
}

/// A change job's place at Lidarr, its account's alone, in its turn; it waits as long as
/// it takes, as it always has.
async fn job_place(rooms: &Arc<Mutex<Rooms>>, account: u64, row: i64) -> Place {
    let (available, waiting) = {
        let mut held = lock(rooms);
        let available = held.available.clone();
        (available, InLine::join(rooms.clone(), &mut held, account, Wants::Job(row)))
    };
    loop {
        let notified = available.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if let Some(place) = waiting.try_start() {
            return place;
        }
        notified.await;
    }
}

// A claimed durable job stays unique while it waits or yields. The separate
// Place is acquired only for actual upstream work.
struct JobReservation {
    rooms: Arc<Mutex<Rooms>>,
    row: i64,
}

struct ClaimedJob {
    account: u64,
    batch: bool,
    /// An import that has looked everything up and gives its turn back after every artist:
    /// one request of the same account may be at work beside it.
    between: bool,
}

impl JobReservation {
    fn take(rooms: Arc<Mutex<Rooms>>, row: i64, account: u64, batch: bool) -> Option<Self> {
        let mut held = lock(&rooms);
        // One job an account, or an import and one request beside it.
        let mut own = held.jobs.iter().filter(|(_, job)| job.account == account);
        if let Some((&known, job)) = own.next() && (batch || known == row || !job.between || own.next().is_some()) {
            return None;
        }
        // Batches keep their reservation across artist-group gaps. Leave a worker
        // for another account's single change while three batches are active.
        if batch && held.jobs.values().filter(|job| job.batch).count() >= wire::RUNNING_MAX - 1 {
            return None;
        }
        if held.jobs.len() >= wire::RUNNING_MAX {
            return None;
        }
        held.jobs.insert(row, ClaimedJob { account, batch, between: false });
        drop(held);
        Some(Self { rooms, row })
    }
}

impl Drop for JobReservation {
    fn drop(&mut self) {
        let mut rooms = lock(&self.rooms);
        rooms.jobs.remove(&self.row);
        rooms.recovery_jobs.retain(|_, job| *job != self.row);
        // With the last import, whatever Lidarr is still at.
        if !rooms.jobs.values().any(|job| job.batch) {
            rooms.held.clear();
        }
    }
}

/// The artists a request has to wait for, as imports are still at them.
#[derive(Default)]
struct AtImports {
    /// Whether the account has an import at work itself.
    own: bool,
    /// On a line of the account's own import that has not ended, or with a setting that one
    /// still has to put back. None: a line whose artist isn't known.
    unfinished: HashSet<Option<String>>,
    /// Those "everything from this artist" waits for besides. Asked for by anyone's import,
    /// which is seeing Lidarr through them: it takes off the list what Lidarr adds by
    /// itself, and puts the "new releases" setting back as it was. And every artist of the
    /// account's own import, until that has ended.
    not_everything: HashSet<String>,
    /// Those anyone's import has asked for and not yet seen Lidarr through.
    asked: HashSet<String>,
    /// Anyone's import is asking or settling, so Lidarr may have artists of it to read in.
    at_lidarr: bool,
}

impl AtImports {
    /// A request of the same account waits until the import has written its artist down.
    /// Another account's may go at any time, as it always could, but for "everything from
    /// this artist", which the import would undo.
    fn hold(&self, about: &About) -> bool {
        let Some(artist) = &about.artist else { return self.own };
        (about.everything && self.not_everything.contains(artist))
            || self.unfinished.iter().any(|known| known.as_ref().is_none_or(|known| known == artist))
    }
}

/// The artist a request is about, if that is known, and whether it asks for all of theirs.
struct About {
    artist: Option<String>,
    everything: bool,
}

impl About {
    fn of(change: &Change, plan: &Plan) -> Self {
        let artist = match change {
            Change::Request { .. } => plan.offers.first().and_then(|offer| offer.artist_id.as_ref()),
            Change::AddArtist { artist } | Change::AddWanting { artist, .. } => Some(artist),
            Change::Want { artist, .. } | Change::ListSingles { artist, .. } => Some(&artist.artist),
            Change::Cancel { .. } | Change::Batch { .. } => None,
        };
        Self { artist: artist.map(|artist| artist.as_str().to_owned()), everything: matches!(change, Change::AddArtist { .. }) }
    }
}

struct MutationTurn {
    _upstream: Place,
    _turn: tokio::sync::OwnedMutexGuard<()>,
}

enum Held {
    Call,
    Alone,
    Read,
    Beside,
}

struct Place {
    rooms: Arc<Mutex<Rooms>>,
    account: u64,
    held: Held,
    job: Option<i64>,
}

impl Place {
    fn ingress(rooms: Arc<Mutex<Rooms>>, account: u64) -> Option<Self> {
        let mut held = lock(&rooms);
        let calls = held.ingress.get(&account).copied().unwrap_or(0);
        if calls == CALLS_PER_ACCOUNT || (calls == 0 && held.ingress.len() == ACCOUNT_SLOT_MAX) {
            return None;
        }
        held.ingress.insert(account, calls + 1);
        drop(held);
        Some(Self { rooms, account, held: Held::Call, job: None })
    }

    /// The account's place at Lidarr, its alone, if it is free now; it does not wait.
    fn upstream(rooms: Arc<Mutex<Rooms>>, account: u64) -> Option<Self> {
        Self::take_upstream(rooms, account, None)
    }

    fn take_upstream(rooms: Arc<Mutex<Rooms>>, account: u64, job: Option<i64>) -> Option<Self> {
        let mut held = lock(&rooms);
        if held.places() >= wire::RUNNING_MAX || held.upstream.contains(&account) || held.reading(account) != 0 {
            return None;
        }
        held.upstream.insert(account);
        if let Some(job) = job {
            held.working_jobs.insert(job);
        }
        drop(held);
        Some(Self { rooms, account, held: Held::Alone, job })
    }

    /// One of the four places for the second of two reads made side by side, only if it is
    /// free now and nobody in line could have it. It is never waited for, so nothing that
    /// holds a place waits for another: without it the reads are made in turn.
    fn beside(rooms: Arc<Mutex<Rooms>>, account: u64) -> Option<Self> {
        let mut held = lock(&rooms);
        let beside = held.beside.get(&account).copied().unwrap_or(0);
        if held.places() >= wire::RUNNING_MAX || held.first_ready().is_some() || held.reading(account) + beside >= READS_AT_LIDARR {
            return None;
        }
        held.beside.insert(account, beside + 1);
        drop(held);
        Some(Self { rooms, account, held: Held::Beside, job: None })
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut held = lock(&self.rooms);
        match self.held {
            Held::Call => {
                if let Some(calls) = held.ingress.get_mut(&self.account) {
                    *calls -= 1;
                    if *calls == 0 {
                        held.ingress.remove(&self.account);
                    }
                }
            }
            Held::Alone => {
                held.upstream.remove(&self.account);
            }
            Held::Read => {
                if let Some(reads) = held.reading.get_mut(&self.account) {
                    *reads -= 1;
                    if *reads == 0 {
                        held.reading.remove(&self.account);
                    }
                }
            }
            Held::Beside => {
                if let Some(reads) = held.beside.get_mut(&self.account) {
                    *reads -= 1;
                    if *reads == 0 {
                        held.beside.remove(&self.account);
                    }
                }
            }
        }
        if let Some(job) = self.job {
            held.working_jobs.remove(&job);
        }
        if !matches!(self.held, Held::Call) {
            held.available.notify_waiters();
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
enum Read {
    FindReleases(Search),
    FindAny(Search),
    FindArtists(Search),
    Tracked,
    ArtistNumbers,
    KnownArtist(MusicBrainzId),
    Albums(LidarrNumber),
    Releases(LidarrNumber),
    Listed(LidarrNumber),
    Busy(Vec<LidarrNumber>),
    Pending,
    AskedHistory,
    Queue,
    Batch(JobId),
}

impl Read {
    fn from_call(call: Call) -> Option<(Self, Option<PageCursor>)> {
        Some(match call {
            Call::FindReleases { search, after } => (Self::FindReleases(search), after),
            Call::FindAny { search, after } => (Self::FindAny(search), after),
            Call::FindArtists { search, after } => (Self::FindArtists(search), after),
            Call::Tracked { after } => (Self::Tracked, after),
            Call::ArtistNumbers { after } => (Self::ArtistNumbers, after),
            Call::KnownArtist { artist } => (Self::KnownArtist(artist), None),
            Call::AlbumsOf { artist, after } => (Self::Albums(artist), after),
            Call::ReleasesOf { artist, after } => (Self::Releases(artist), after),
            Call::Listed { artist, after } => (Self::Listed(artist), after),
            Call::Busy { artists } => (Self::Busy(artists), None),
            Call::Pending { after } => (Self::Pending, after),
            _ => return None,
        })
    }

    fn timeout(&self) -> Duration {
        match self {
            Self::FindReleases(_) | Self::FindAny(_) | Self::FindArtists(_) => SEARCH_TIMEOUT,
            _ => UPSTREAM_TIMEOUT,
        }
    }

    fn ask(&self, lidarr: &Lidarr) -> Result<Answer, String> {
        let next = None;
        Ok(match self {
            Self::FindReleases(search) => {
                let (albums, singles) = lidarr.find_releases(search.as_str())?;
                Answer::FoundReleases { albums: lidarr_items(albums), singles: lidarr_items(singles), next }
            }
            Self::FindAny(search) => Answer::FoundAny { albums: lidarr_items(lidarr.find_any(search.as_str())?), next },
            Self::FindArtists(search) => Answer::FoundArtists { artists: lidarr_items(lidarr.find_artists(search.as_str())?), next },
            Self::Tracked => {
                let mut artists: Vec<_> = lidarr.tracked()?.into_iter().filter_map(|id| MusicBrainzId::try_from(id).ok()).collect();
                artists.sort_unstable();
                Answer::Tracked { artists, next }
            }
            Self::ArtistNumbers => {
                let mut artists: Vec<_> = lidarr.artist_numbers()?.into_iter().filter_map(|(id, number)| {
                    Some((MusicBrainzId::try_from(id).ok()?, LidarrNumber::new(number)?))
                }).collect();
                artists.sort_unstable();
                Answer::ArtistNumbers { artists, next }
            }
            Self::KnownArtist(artist) => {
                let artist = lidarr.known_artist(artist.as_str())?.and_then(|(number, name)| {
                    let name = clean_display_text(&name);
                    (name.len() <= wire::NAME_MAX_BYTES).then_some((LidarrNumber::new(number)?, name))
                });
                Answer::KnownArtist { artist }
            }
            Self::Albums(artist) | Self::Releases(artist) => {
                let number = i64::from(*artist);
                let mut releases = if matches!(self, Self::Albums(_)) {
                    lidarr.albums_of(number, "")?
                } else {
                    lidarr.releases_of(number, "")?
                };
                // Offer booking needs the trusted artist ID even when the album
                // endpoint returns no embedded artist.
                if releases.iter().any(|(album, _)| album.artist_id.is_empty()) {
                    if let Some((id, _)) = lidarr.artist_numbers()?.into_iter().find(|(_, known)| *known == number) {
                        for (album, _) in &mut releases {
                            if album.artist_id.is_empty() {
                                album.artist_id.clone_from(&id);
                            }
                        }
                    }
                }
                let releases = lidarr_items(releases);
                if matches!(self, Self::Albums(_)) {
                    Answer::AlbumsOf { albums: releases, next }
                } else {
                    Answer::ReleasesOf { releases, next }
                }
            }
            Self::Listed(artist) => Answer::Listed { releases: lidarr_items(lidarr.listed((*artist).into())?), next },
            Self::Busy(artists) => {
                let numbers = artists.iter().map(|number| i64::from(*number)).collect();
                let (busy, stamp) = lidarr.busy(&numbers)?;
                let positions = artists.iter().enumerate().filter(|(_, number)| busy.contains(&i64::from(**number)))
                    .map(|(index, _)| index as u16).collect();
                Answer::Busy { positions, stamp }
            }
            Self::Pending => Answer::Pending { albums: lidarr_items(lidarr.pending()?), next },
            Self::AskedHistory | Self::Queue | Self::Batch(_) => unreachable!("this page is loaded from the data"),
        })
    }
}

#[derive(Default)]
struct Books {
    sessions: VecDeque<(AccountId, SessionId, SessionBook)>,
    snapshots: VecDeque<Snapshot>,
    last_snapshot: u64,
}

struct Snapshot {
    id: NonZeroU64,
    account: AccountId,
    session: SessionId,
    last_seen: Instant,
    content: SnapshotContent,
}

enum SnapshotContent {
    App { read: Read, found: Answer },
    Attribution(Vec<AttributionRow>),
}

impl Books {
    fn expire(&mut self) {
        self.snapshots.retain(|snapshot| snapshot.last_seen.elapsed() < Duration::from_secs(wire::SNAPSHOT_IDLE_SECONDS));
    }

    fn take(
        &mut self,
        session: SessionId,
        after: PageCursor,
        matches: impl Fn(&SnapshotContent) -> bool,
    ) -> Result<Snapshot, Refusal> {
        self.expire();
        let index = self.snapshots.iter().position(|known| {
            known.id == after.snapshot() && known.session == session && matches(&known.content)
        }).ok_or(Refusal::SearchAgain)?;
        let mut snapshot = self.snapshots.remove(index).ok_or(Refusal::SearchAgain)?;
        snapshot.last_seen = Instant::now();
        Ok(snapshot)
    }

    fn next_id(&mut self) -> Result<NonZeroU64, Refusal> {
        self.last_snapshot = self.last_snapshot.checked_add(1).ok_or(Refusal::NotDealtWith)?;
        NonZeroU64::new(self.last_snapshot).ok_or(Refusal::NotDealtWith)
    }

    fn keep_snapshot(&mut self, id: NonZeroU64, account: AccountId, session: SessionId, content: SnapshotContent) {
        self.expire();
        let matching = self.snapshots.iter().enumerate().filter(|(_, known)| known.account == account);
        if let Some((index, _)) = matching.clone().next().filter(|_| matching.count() >= wire::SNAPSHOTS_PER_SESSION) {
            self.snapshots.remove(index);
        }
        if self.snapshots.len() == MAX_SNAPSHOTS {
            self.snapshots.pop_front();
        }
        self.snapshots.push_back(Snapshot { id, account, session, last_seen: Instant::now(), content });
    }

    fn peek(&mut self, session: SessionId, read: &Read, after: PageCursor) -> Result<Answer, Refusal> {
        let snapshot = self.take(session, after, |content| {
            matches!(content, SnapshotContent::App { read: known, .. } if known == read)
        })?;
        let SnapshotContent::App { found, .. } = &snapshot.content else { return Err(Refusal::SearchAgain) };
        let answer = page(found, snapshot.id, after.offset() as usize)?;
        self.snapshots.push_back(snapshot);
        Ok(answer)
    }

    fn first(&mut self, account: AccountId, session: SessionId, read: &Read, found: Answer) -> Result<Answer, Refusal> {
        let Some((count, limit)) = page_size(&found) else { return Ok(found) };
        let id = self.next_id()?;
        let answer = page(&found, id, 0)?;
        if count > limit {
            self.keep_snapshot(id, account, session, SnapshotContent::App { read: read.clone(), found });
        }
        Ok(answer)
    }

    fn attribution_first(&mut self, account: AccountId, session: SessionId, rows: Vec<AttributionRow>) -> Result<AttributionPage, Refusal> {
        let id = self.next_id()?;
        let answer = attribution_page(&rows, id, 0)?;
        if answer.next.is_some() {
            self.keep_snapshot(id, account, session, SnapshotContent::Attribution(rows));
        }
        Ok(answer)
    }

    fn attribution_next(&mut self, session: SessionId, after: PageCursor) -> Result<AttributionPage, Refusal> {
        let snapshot = self.take(session, after, |content| matches!(content, SnapshotContent::Attribution(_)))?;
        let SnapshotContent::Attribution(rows) = &snapshot.content else { return Err(Refusal::SearchAgain) };
        let answer = attribution_page(rows, snapshot.id, after.offset() as usize)?;
        self.snapshots.push_back(snapshot);
        Ok(answer)
    }

    fn remember(&mut self, account: AccountId, session: SessionId, now: i64, read: &Read, page: &Answer) {
        let (mut book, artists) = match page {
            Answer::FoundAny { albums, .. } | Answer::FoundReleases { albums, .. } => (albums.clone(), &[][..]),
            Answer::FoundArtists { artists, .. } => (Vec::new(), artists.as_slice()),
            Answer::AlbumsOf { albums, .. } | Answer::ReleasesOf { releases: albums, .. } =>
                (albums.iter().map(|release| release.album.clone()).collect(), &[][..]),
            Answer::Listed { .. } => (Vec::new(), &[][..]),
            _ => return,
        };
        let existing = self.sessions.iter().position(|(owner, known, _)| *owner == account && *known == session)
            .and_then(|index| self.sessions.remove(index)).map(|(_, _, offers)| offers);
        let mut offers = existing.unwrap_or_default();
        for album in book.drain(..) {
            let _ = offers.offers.remember_album(album, now);
        }
        for artist in artists {
            let _ = offers.offers.remember_artist(artist.clone(), now);
        }
        if let (Read::Listed(artist), Answer::Listed { releases, .. }) = (read, page) {
            offers.listed.retain(|(_, _, seen)| recent(*seen, now));
            for row in releases {
                offers.listed.retain(|(known_artist, known, _)| known_artist != artist || known.id != row.id);
                if offers.listed.len() == wire::KEPT_ALBUMS {
                    offers.listed.pop_front();
                }
                offers.listed.push_back((*artist, row.clone(), now));
            }
        }
        let own = self.sessions.iter().enumerate().filter(|(_, (owner, _, _))| *owner == account);
        if let Some((index, _)) = own.clone().next().filter(|_| own.count() >= BOOKS_PER_ACCOUNT) {
            self.sessions.remove(index);
        }
        if self.sessions.len() == MAX_BOOKS {
            self.sessions.pop_front();
        }
        self.sessions.push_back((account, session, offers));
    }
}

fn page_size(found: &Answer) -> Option<(usize, usize)> {
    Some((match found {
        Answer::FoundReleases { albums, singles, .. } => albums.len() + singles.len(),
        Answer::FoundAny { albums, .. } => albums.len(),
        Answer::FoundArtists { artists, .. } => artists.len(),
        Answer::Tracked { artists, .. } => artists.len(),
        Answer::ArtistNumbers { artists, .. } => return Some((artists.len(), wire::NUMBER_PAGE_MAX_ITEMS)),
        Answer::AlbumsOf { albums, .. } => albums.len(),
        Answer::ReleasesOf { releases, .. } => releases.len(),
        Answer::Listed { releases, .. } => releases.len(),
        Answer::Pending { albums, .. } => albums.len(),
        Answer::AskedHistory { rows, .. } => rows.len(),
        Answer::Queue { items, .. } => items.len(),
        Answer::BatchLines { lines, .. } => lines.len(),
        _ => return None,
    }, wire::PAGE_MAX_ITEMS))
}

fn page(found: &Answer, id: NonZeroU64, from: usize) -> Result<Answer, Refusal> {
    let (len, limit) = page_size(found).ok_or(Refusal::SearchAgain)?;
    let (to, next) = page_end(len, limit, id, from)?;
    Ok(match found {
        Answer::FoundReleases { albums, singles, .. } => {
            let last_album = albums.len();
            Answer::FoundReleases {
                albums: albums[from.min(last_album)..to.min(last_album)].to_vec(),
                singles: singles[from.saturating_sub(last_album)..to.saturating_sub(last_album)].to_vec(),
                next,
            }
        }
        Answer::FoundAny { albums, .. } => Answer::FoundAny { albums: albums[from..to].to_vec(), next },
        Answer::FoundArtists { artists, .. } => Answer::FoundArtists { artists: artists[from..to].to_vec(), next },
        Answer::Tracked { artists, .. } => Answer::Tracked { artists: artists[from..to].to_vec(), next },
        Answer::ArtistNumbers { artists, .. } => Answer::ArtistNumbers { artists: artists[from..to].to_vec(), next },
        Answer::AlbumsOf { albums, .. } => Answer::AlbumsOf { albums: albums[from..to].to_vec(), next },
        Answer::ReleasesOf { releases, .. } => Answer::ReleasesOf { releases: releases[from..to].to_vec(), next },
        Answer::Listed { releases, .. } => Answer::Listed { releases: releases[from..to].to_vec(), next },
        Answer::Pending { albums, .. } => Answer::Pending { albums: albums[from..to].to_vec(), next },
        Answer::AskedHistory { rows, .. } => Answer::AskedHistory { rows: rows[from..to].to_vec(), next },
        Answer::Queue { items, .. } => Answer::Queue { items: items[from..to].to_vec(), next },
        Answer::BatchLines { lines, .. } => Answer::BatchLines { lines: lines[from..to].to_vec(), next },
        _ => return Err(Refusal::SearchAgain),
    })
}

fn page_end(len: usize, limit: usize, id: NonZeroU64, from: usize) -> Result<(usize, Option<PageCursor>), Refusal> {
    if len > wire::LIST_MAX_ITEMS {
        return Err(Refusal::TooLarge);
    }
    if from >= len && from != 0 {
        return Err(Refusal::SearchAgain);
    }
    let to = (from + limit).min(len);
    let next = if to < len { PageCursor::new(id, to as u32) } else { None };
    Ok((to, next))
}

fn attribution_page(rows: &[AttributionRow], id: NonZeroU64, from: usize) -> Result<AttributionPage, Refusal> {
    let (to, next) = page_end(rows.len(), wire::PAGE_MAX_ITEMS, id, from)?;
    let rows = rows[from..to].iter().map(|row| AttributionRow {
        account: row.account,
        name: row.name.clone(),
        asked: row.asked.clone(),
        arrived: row.arrived,
    }).collect();
    Ok(AttributionPage { rows, next })
}

fn send(answer: Result<Answer, Refusal>, receipt: Receipt) -> Response<Body> {
    let result = answer.unwrap_or_else(|reason| Answer::Refused { reason });
    let reply = wire::Reply::Done { result, receipt };
    match events::result(reply, wire::write_reply) {
        Ok(answer) => events::respond(answer),
        Err(why) => events::respond(crate::accounts::session::refused(why)),
    }
}

#[derive(Default)]
struct SessionBook {
    offers: SessionOffers,
    listed: VecDeque<(LidarrNumber, ListedView, i64)>,
}

fn recent(seen: i64, now: i64) -> bool {
    (0..wire::OFFER_LIFETIME_SECONDS).contains(&now.saturating_sub(seen))
}

fn seconds(ms: u64) -> i64 {
    i64::try_from(ms / 1_000).unwrap_or(i64::MAX)
}

#[derive(Serialize, Deserialize)]
struct Plan {
    binding: [u8; 32],
    revision: u64,
    artist: Option<ArtistView>,
    offers: Vec<AlbumView>,
    listed: Vec<ListedView>,
    #[serde(default)]
    added_artist: Option<lidarr::AddedArtist>,
    #[serde(default)]
    placements: Vec<AlbumPlacement>,
    #[serde(default)]
    prepared_batch: Option<Vec<u8>>,
    #[serde(default)]
    returns: u8,
}

impl Plan {
    fn resolve(
        change: &Change,
        books: &Books,
        actor: Actor,
        binding: [u8; 32],
        revision: u64,
    ) -> Result<Self, Refusal> {
        let book = || books.sessions.iter().find(|(owner, id, _)| *owner == actor.account && *id == actor.session)
            .map(|(_, _, book)| book).ok_or(Refusal::SearchAgain);
        let now = seconds(actor.now);
        let mut plan = Self {
            binding, revision, artist: None, offers: Vec::new(), listed: Vec::new(), added_artist: None,
            placements: Vec::new(), prepared_batch: None, returns: 0,
        };
        match change {
            Change::Request { offer } | Change::ListSingles { offer, .. } => {
                plan.offers.push(book()?.offers.album(offer, now)?.clone());
            }
            Change::AddArtist { artist } => {
                plan.artist = Some(book()?.offers.artist(artist, now)?.clone());
            }
            Change::AddWanting { artist, offers } => {
                let book = book()?;
                for offer in offers {
                    plan.offers.push(book.offers.album(offer, now)?.clone());
                }
                wire::check_add_wanting(artist, offers, &plan.offers)?;
            }
            Change::Want { artist, albums } => {
                let book = book()?;
                let shown: Vec<_> = book.listed.iter()
                    .filter(|(known, _, seen)| *known == artist.id && recent(*seen, now))
                    .map(|(_, row, _)| row.clone()).collect();
                for album in albums {
                    album.check_current(&shown)?;
                    let row = shown.iter().find(|row| row.id == album.id).ok_or(Refusal::SearchAgain)?;
                    plan.listed.push(row.clone());
                }
            }
            Change::Cancel { .. } | Change::Batch { .. } => {}
        }
        Ok(plan)
    }
}

const PARKED: i64 = -1;
const QUEUED: i64 = 0;
const STARTED: i64 = 1;
const MAY_HAVE_CHANGED: i64 = 2;
const FINISHED: i64 = 3;
const LIDARR_OUTAGE_RETURNS_MAX: u8 = 3;
const BATCH_OUTAGE_RETURNS_MAX: u8 = 30;

#[derive(Clone, Serialize, Deserialize)]
enum JobResult {
    Done(Completed),
    Failed(Refusal),
}

#[derive(Serialize, Deserialize)]
struct FinishedJob {
    finished_ms: u64,
    result: JobResult,
}

fn read_job_result(text: &str) -> Result<JobResult, Refusal> {
    match serde_json::from_str::<FinishedJob>(text) {
        Ok(finished) => Ok(finished.result),
        Err(_) => decode(text.as_bytes()),
    }
}

impl JobResult {
    fn answer(self) -> Answer {
        match self {
            Self::Done(result) => Answer::Done { result },
            Self::Failed(reason) => Answer::Failed { reason },
        }
    }
}

fn encode(value: &impl Serialize) -> Result<Vec<u8>, Refusal> {
    serde_json::to_vec(value).map_err(|_| Refusal::NotDealtWith)
}

fn decode<T: serde::de::DeserializeOwned>(value: &[u8]) -> Result<T, Refusal> {
    serde_json::from_slice(value).map_err(|_| Refusal::NotDealtWith)
}

fn sql_error(_: rusqlite::Error) -> Refusal {
    Refusal::NotDealtWith
}

fn job_id(row: i64) -> Result<JobId, Refusal> {
    u64::try_from(row).ok().and_then(NonZeroU64::new).map(JobId).ok_or(Refusal::NotDealtWith)
}

fn row_id(job: JobId) -> Result<i64, Refusal> {
    i64::try_from(job.0.get()).map_err(|_| Refusal::JobNotFound)
}

fn unsigned(number: i64) -> Result<u64, Refusal> {
    u64::try_from(number).map_err(|_| Refusal::NotDealtWith)
}

fn sql(number: u64) -> Result<i64, Refusal> {
    events::sql(number).map_err(sql_error)
}

struct Job {
    row: i64,
    account: AccountId,
    session: i64,
    restore: u64,
    admin_page: bool,
    change: Change,
    plan: Plan,
    recovering: bool,
    steps: Arc<Steps>,
}

fn existing_job(db: &Connection, actor: Actor, request: wire::RequestId, change: &[u8]) -> Result<Option<JobId>, Refusal> {
    let existing: Option<(i64, Vec<u8>)> = db.query_row(
        "SELECT id, change FROM requests_jobs WHERE restore = ?1 AND account = ?2 AND session = ?3 AND request = ?4",
        params![sql(actor.restore)?, sql(actor.account.get())?, sql(actor.session.get())?, request.get().to_be_bytes().as_slice()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional().map_err(sql_error)?;
    match existing {
        Some((row, saved)) if saved == change => job_id(row).map(Some),
        Some(_) => Err(Refusal::Malformed),
        None => Ok(None),
    }
}

fn enqueue(
    keeper: &mut Keeper,
    actor: Actor,
    request: wire::RequestId,
    change: &Change,
    change_bytes: &[u8],
    plan: &Plan,
) -> Result<JobId, Refusal> {
    let plan = encode(plan)?;
    let (restore, account, session) = (sql(actor.restore)?, sql(actor.account.get())?, sql(actor.session.get())?);
    let (batch, per_account, server_max) = if matches!(change, Change::Batch { .. }) {
        (true, wire::BATCH_QUEUE_PER_ACCOUNT, wire::BATCH_QUEUE_MAX)
    } else {
        (false, wire::QUEUE_PER_ACCOUNT, wire::QUEUE_MAX)
    };
    let (mine, total): (i64, i64) = keeper.data().connection().query_row(
        "SELECT COALESCE(SUM(account = ?2), 0), COUNT(*) FROM requests_jobs
         WHERE restore = ?1 AND stage < ?3 AND (json_extract(CAST(change AS TEXT), '$.change') = 'batch') = ?4",
        params![restore, account, FINISHED, batch], |row| Ok((row.get(0)?, row.get(1)?)),
    ).map_err(sql_error)?;
    if mine as usize >= per_account || total as usize >= server_max {
        return Err(Refusal::Busy);
    }
    let row = keeper.write_data(actor.now, |tx| {
        tx.execute(
            "INSERT INTO requests_jobs (restore, account, session, request, change, work) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![restore, account, session, request.get().to_be_bytes().as_slice(), change_bytes, plan],
        )?;
        Ok((tx.last_insert_rowid(), true))
    }).map_err(|_| Refusal::NotDealtWith)?;
    job_id(row)
}

fn after_job(db: &Connection, actor: Actor, job: JobId, rooms: &Mutex<Rooms>) -> Result<Answer, Refusal> {
    let row = row_id(job)?;
    let (session, change, stage, result): (i64, Vec<u8>, i64, Option<String>) = db.query_row(
        "SELECT session, change, stage, result FROM requests_jobs WHERE id = ?1 AND restore = ?2 AND account = ?3",
        params![row, sql(actor.restore)?, sql(actor.account.get())?],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).optional().map_err(sql_error)?.ok_or(Refusal::JobNotFound)?;
    if session != sql(actor.session.get())? && matches!(decode::<Change>(&change)?, Change::Batch { .. }) {
        return Err(Refusal::JobNotFound);
    }
    // Once the app sees completion, its next upstream read can use this place.
    if stage != FINISHED || lock(rooms).jobs.contains_key(&row) {
        return Ok(Answer::Working);
    }
    result.as_deref().ok_or(Refusal::NotDealtWith).and_then(read_job_result).map(JobResult::answer)
}

fn cancel_queued(keeper: &mut Keeper, actor: Actor, job: JobId, rooms: &Mutex<Rooms>) -> Result<(), Refusal> {
    // Finish with JobNotFound so any published app still polling this receipt sees a plain
    // refusal ("The Nexus server no longer has that request.") rather than a mismatched Done.
    let text = serde_json::to_string(&FinishedJob {
        finished_ms: keeper.clock(actor.now).effective(),
        result: JobResult::Failed(Refusal::JobNotFound),
    }).map_err(|_| Refusal::NotDealtWith)?;
    let (row, restore, account) = (row_id(job)?, sql(actor.restore)?, sql(actor.account.get())?);
    let cut_short = keeper.data().connection().query_row(
        "SELECT change, work FROM requests_jobs WHERE id = ?1 AND stage = ?2", [row, MAY_HAVE_CHANGED],
        |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?)),
    ).optional().map_err(sql_error)?;
    let stage = match cut_short {
        Some((change, work)) if !lock(rooms).jobs.contains_key(&row) && way_back::unnamed(&decode(&change)?, &decode(&work)?) => MAY_HAVE_CHANGED,
        _ => QUEUED,
    };
    let changed = keeper.write_data(actor.now, |tx| {
        tx.execute(
            "UPDATE requests_jobs SET stage = ?1, result = ?2
             WHERE id = ?3 AND restore = ?4 AND account = ?5 AND stage = ?6",
            params![FINISHED, text, row, restore, account, stage],
        ).map(|count| (count != 0, count != 0))
    }).map_err(|_| Refusal::NotDealtWith)?;
    if changed { Ok(()) } else { Err(Refusal::NoLongerListed) }
}

fn queued_item(job: JobId, change: &Change, plan: &Plan, state: QueueState) -> QueuedItem {
    let offer = |view: Option<&AlbumView>| (
        view.and_then(|v| v.artist_id.clone()),
        view.map(|v| clean_display_text(&v.title)).unwrap_or_default(),
        view.map(|v| clean_display_text(&v.artist)).unwrap_or_default(),
        view.map(|v| v.cover.clone()).unwrap_or_default(),
    );
    let (kind, release, (artist_id, title, artist, cover)) = match change {
        Change::Request { offer: id } | Change::ListSingles { offer: id, .. } => (QueuedKind::Album, Some(id.0.clone()), offer(plan.offers.first())),
        Change::AddArtist { artist } => (QueuedKind::Artist, None, (
            Some(artist.clone()), String::new(),
            plan.artist.as_ref().map(|v| clean_display_text(&v.name)).unwrap_or_default(),
            plan.artist.as_ref().map(|v| v.cover.clone()).unwrap_or_default(),
        )),
        Change::Cancel { release, .. } => (QueuedKind::Cancel, Some(release.clone()), (None, String::new(), String::new(), String::new())),
        Change::AddWanting { artist, offers } => {
            let (_, title, name, cover) = offer(plan.offers.first());
            (QueuedKind::Releases, offers.first().map(|o| o.0.clone()), (Some(artist.clone()), title, name, cover))
        }
        Change::Want { albums, .. } => (
            QueuedKind::Releases, albums.first().map(|a| a.release.clone()), (None, String::new(), String::new(), String::new()),
        ),
        Change::Batch { .. } => (QueuedKind::Batch, None, (None, String::new(), String::new(), String::new())),
    };
    QueuedItem { job, kind, release, artist_id, title, artist, cover, state }
}

fn batch_counts(db: &Connection, row: i64) -> Result<(u16, u16), Refusal> {
    let (added, pending): (i64, i64) = db.query_row(
        "SELECT COALESCE(SUM(json_extract(progress, '$.progress.state') = 'done'), 0),
                COALESCE(SUM(json_extract(progress, '$.progress.state') = 'needs_resolution'
                             AND json_type(progress, '$.resolution') = 'null'), 0)
         FROM requests_lines WHERE job = ?1",
        [row], |r| Ok((r.get(0)?, r.get(1)?)),
    ).map_err(sql_error)?;
    Ok((added.min(u16::MAX as i64) as u16, pending.min(u16::MAX as i64) as u16))
}

fn failed_key(item: &QueuedItem) -> Option<(QueuedKind, MusicBrainzId)> {
    match item.kind {
        QueuedKind::Artist => item.artist_id.clone().map(|id| (QueuedKind::Artist, id)),
        QueuedKind::Batch => None,
        kind => item.release.clone().map(|id| (kind, id)),
    }
}

fn fit_queued_item(mut item: QueuedItem) -> QueuedItem {
    let fits = |it: &QueuedItem| serde_json::to_vec(it).is_ok_and(|b| b.len() <= wire::ITEM_MAX_BYTES);
    if fits(&item) { return item; }
    item.cover.clear();
    while !fits(&item) && (!item.title.is_empty() || !item.artist.is_empty()) {
        let field = if item.title.len() >= item.artist.len() { &mut item.title } else { &mut item.artist };
        let mut cut = field.len() / 2;
        while !field.is_char_boundary(cut) { cut -= 1; }
        field.truncate(cut);
    }
    item
}

fn queue_items(db: &Connection, actor: Actor, now_ms: u64, rooms: &Mutex<Rooms>) -> Result<Vec<QueuedItem>, Refusal> {
    let cutoff = sql(now_ms.saturating_sub(wire::QUEUE_FAILED_RETENTION_MS))?;
    let actor_session = sql(actor.session.get())?;
    let claimed: HashSet<i64> = lock(rooms).jobs.keys().copied().collect();
    let mut query = db.prepare(
        "SELECT id, session, change, work, stage, result FROM requests_jobs
         WHERE restore = ?1 AND account = ?2
           AND (stage < ?3 OR (stage = ?3 AND json_extract(result, '$.finished_ms') >= ?4)) ORDER BY id",
    ).map_err(sql_error)?;
    let rows = query.query_map(params![sql(actor.restore)?, sql(actor.account.get())?, FINISHED, cutoff], |r| Ok((
        r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, Vec<u8>>(2)?, r.get::<_, Vec<u8>>(3)?, r.get::<_, i64>(4)?, r.get::<_, Option<String>>(5)?,
    ))).map_err(sql_error)?;
    let (mut waiting, mut working, mut queued, mut failed) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut newest = HashMap::new();
    for row in rows {
        let (id, session, change_bytes, work_bytes, stage, result) = row.map_err(sql_error)?;
        let (change, plan): (Change, Plan) = (decode(&change_bytes)?, decode(&work_bytes)?);
        let state = if stage != FINISHED || claimed.contains(&id) {
            // One cut short that has named nothing to Lidarr waits in line like any other.
            let in_line = stage == QUEUED || stage == MAY_HAVE_CHANGED && way_back::unnamed(&change, &plan);
            Some(match (&change, in_line && !claimed.contains(&id)) {
                (Change::Batch { lines, .. }, true) => QueueState::BatchQueued { total: lines.len().min(wire::BATCH_MAX_LINES) as u16 },
                (Change::Batch { lines, .. }, false) => {
                    let total = lines.len().min(wire::BATCH_MAX_LINES) as u16;
                    let (added, pending) = batch_counts(db, id)?;
                    if stage == PARKED && !claimed.contains(&id) && pending > 0 {
                        QueueState::WaitingForYou { pending: pending.min(total), total, can_resolve: session == actor_session }
                    } else {
                        QueueState::BatchWorking { added: added.min(total), total }
                    }
                }
                (_, true) => QueueState::Queued,
                (_, false) => QueueState::Working,
            })
        } else if let Some(JobResult::Failed(reason)) = result.as_deref()
            .and_then(|t| read_job_result(t).ok())
            .filter(|r| !matches!(r, JobResult::Failed(Refusal::JobNotFound)))
        {
            Some(QueueState::Failed { reason })
        } else {
            None
        };
        let item = queued_item(job_id(id)?, &change, &plan, state.unwrap_or(QueueState::Queued));
        if let Some(key) = failed_key(&item) { newest.insert(key, id); }
        let Some(state) = state else { continue };
        let item = fit_queued_item(item);
        match state {
            QueueState::WaitingForYou { .. } => waiting.push(item),
            QueueState::Working | QueueState::BatchWorking { .. } => working.push(item),
            QueueState::Queued | QueueState::BatchQueued { .. } => queued.push(item),
            QueueState::Failed { .. } => failed.push((id, item)),
        }
    }
    let failed = failed.into_iter().rev()
        .filter(|(id, item)| failed_key(item).is_none_or(|key| newest.get(&key) == Some(id)))
        .take(wire::QUEUE_FAILED_MAX).map(|(_, item)| item);
    waiting.extend(working);
    waiting.extend(queued);
    waiting.extend(failed);
    Ok(waiting)
}

#[derive(Serialize, Deserialize, Default)]
struct SavedLine {
    #[serde(default)]
    progress: Option<BatchLineProgress>,
    #[serde(default)]
    offer: Option<AlbumView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    confirmed_placement: Option<bool>,
    #[serde(default)]
    resolution: Option<Resolution>,
    /// When this line began waiting for the app, moved to each later accepted answer on its
    /// list while the line is still within its limit (S19k, `batch_resolution_restarted`); a
    /// server without S19k reads the same value as the start of the wait.
    #[serde(default)]
    awaiting_ms: Option<u64>,
}

#[derive(Serialize, Deserialize)]
struct Resolution {
    release: Option<MusicBrainzId>,
    #[serde(default)]
    lookup_started: bool,
}

fn owned_batch(db: &Connection, actor: Actor, job: JobId) -> Result<(Vec<BatchLine>, Plan, i64), Refusal> {
    let (change, work, stage): (Vec<u8>, Vec<u8>, i64) = db.query_row(
        "SELECT change, work, stage FROM requests_jobs WHERE id = ?1 AND restore = ?2 AND account = ?3 AND session = ?4",
        params![row_id(job)?, sql(actor.restore)?, sql(actor.account.get())?, sql(actor.session.get())?],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).optional().map_err(sql_error)?.ok_or(Refusal::JobNotFound)?;
    let Change::Batch { lines, .. } = decode(&change)? else { return Err(Refusal::JobNotFound) };
    Ok((lines, decode(&work)?, stage))
}

fn batch_lines(db: &Connection, actor: Actor, job: JobId) -> Result<Answer, Refusal> {
    let (input, plan, _) = owned_batch(db, actor, job)?;
    let mut stored = HashMap::new();
    let mut query = db.prepare("SELECT line, progress FROM requests_lines WHERE job = ?1").map_err(sql_error)?;
    let rows = query.query_map([row_id(job)?], |row| Ok((row.get::<_, u16>(0)?, row.get::<_, String>(1)?)))
        .map_err(sql_error)?;
    for row in rows {
        let (index, encoded) = row.map_err(sql_error)?;
        let line: SavedLine = decode(encoded.as_bytes())?;
        if let Some(progress) = line.progress {
            stored.insert(index, (progress, line.confirmed_placement));
        }
    }
    let saved = if let Some(payload) = plan.prepared_batch {
        let batch = loaded_bulk(&payload, ReadOnlyBatch)?;
        let indexed = batch.indexed_lines().ok_or(Refusal::NotDealtWith)?;
        let mut rows = Vec::with_capacity(indexed.len());
        for line in &indexed {
            let mut projected = BatchLineView::from_indexed(line).map_err(|_| Refusal::NotDealtWith)?;
            if let Some((progress, placed)) = stored.remove(&projected.index) {
                if placed.is_some() || matches!(progress, BatchLineProgress::Failed { .. }) {
                    projected.progress = progress;
                    projected.placed = placed.unwrap_or_default();
                }
            }
            rows.push(projected);
        }
        rows
    } else {
        (0..input.len() as u16).map(|index| BatchLineView {
            index,
            placed: false,
            progress: stored.remove(&index).map(|(progress, _)| progress).unwrap_or(BatchLineProgress::Waiting),
        }).collect()
    };
    Ok(Answer::BatchLines { lines: saved, next: None })
}

fn saved_line(db: &Connection, row: i64, index: u16) -> Result<SavedLine, Refusal> {
    let text: Option<String> = db.query_row(
        "SELECT progress FROM requests_lines WHERE job = ?1 AND line = ?2",
        params![row, index], |row| row.get(0),
    ).optional().map_err(sql_error)?;
    text.map(|text| decode(text.as_bytes())).transpose().map(Option::unwrap_or_default)
}

fn line_ended(p: Option<&BatchLineProgress>) -> bool {
    matches!(p, Some(BatchLineProgress::Done { .. } | BatchLineProgress::NotFound | BatchLineProgress::Failed { .. }))
}

fn save_line(keeper: &mut Keeper, now: u64, row: i64, index: u16, line: &SavedLine) -> Result<(), Refusal> {
    let text = serde_json::to_string(line).map_err(|_| Refusal::NotDealtWith)?;
    let work = if line_ended(line.progress.as_ref()) {
        let mut plan = read_work(keeper.data().connection(), row)?;
        (plan.returns != 0).then(|| { plan.returns = 0; encode(&plan) }).transpose()?
    } else { None };
    keeper.write_data(now, |tx| {
        let changed = keep_line(tx, row, index, &text)? != 0;
        if let Some(work) = &work { tx.execute("UPDATE requests_jobs SET work = ?1 WHERE id = ?2", params![work, row])?; }
        Ok(((), changed))
    }).map_err(|_| Refusal::NotDealtWith)
}

fn keep_line(db: &Connection, row: i64, index: u16, text: &str) -> rusqlite::Result<usize> {
    db.execute(
        "INSERT INTO requests_lines (job, line, progress) VALUES (?1, ?2, ?3)
         ON CONFLICT(job, line) DO UPDATE SET progress = excluded.progress",
        params![row, index, text],
    )
}

fn submitting_session_kind(
    keeper: &Keeper, actor: &mut Account, session: i64, now: u64,
) -> Result<Option<SessionKind>, Refusal> {
    let session = SessionId::new(unsigned(session)?).ok_or(Refusal::NotDealtWith)?;
    let live = rows::session_by_id(keeper.data().connection(), session).map_err(sql_error)?;
    Ok(live.filter(|(number, ..)| *number == actor.state().id.get())
        .and_then(|(_, device, hash, _)| {
            events::inspect_session(keeper, actor, device, &Fingerprint::from_bytes(hash), now).ok()
        }))
}

fn close_parked_lines(keeper: &mut Keeper, now: u64) -> Result<(), Refusal> {
    let restore = sql(keeper.restore())?;
    let effective = keeper.clock(now).effective();
    let cutoff = sql(effective.saturating_sub(wire::RESOLUTION_WAIT_SECONDS * 1000))?;
    let parked: Vec<(i64, i64, i64)> = {
        let mut read = keeper.data().connection().prepare(
            "SELECT id, account, session FROM requests_jobs WHERE restore = ?1 AND stage = ?2",
        ).map_err(sql_error)?;
        let rows = read.query_map(params![restore, PARKED], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .map_err(sql_error)?;
        rows.collect::<Result<_, _>>().map_err(sql_error)?
    };
    let mut expired = Vec::new();
    for (row, account, session) in parked {
        let account = unsigned(account)?;
        let session_live = if rows::account_exists(keeper.data().connection(), account).map_err(sql_error)? {
            let mut actor = keeper.load(account).map_err(|_| Refusal::NotDealtWith)?;
            submitting_session_kind(keeper, &mut actor, session, now)?.is_some()
        } else {
            false
        };
        let mut read = keeper.data().connection().prepare(
            "SELECT line, progress FROM requests_lines
             WHERE job = ?1 AND json_extract(progress, '$.progress.state') = 'needs_resolution'
               AND json_type(progress, '$.resolution') = 'null'
               AND (NOT ?2 OR COALESCE(json_extract(progress, '$.awaiting_ms'), 0) <= ?3)",
        ).map_err(sql_error)?;
        let lines = read.query_map(params![row, session_live, cutoff], |record| {
            Ok((record.get::<_, u16>(0)?, record.get::<_, String>(1)?))
        }).map_err(sql_error)?;
        for line in lines {
            let (index, text) = line.map_err(sql_error)?;
            let mut saved: SavedLine = decode(text.as_bytes())?;
            let live = session_live && saved.awaiting_ms.is_some();
            let progress = wire::batch_resolution_progress(saved.awaiting_ms.unwrap_or(0), effective, live);
            if progress == BatchLineProgress::NotFound {
                saved.progress = Some(progress);
                let contents = serde_json::to_string(&saved).map_err(|_| Refusal::NotDealtWith)?;
                expired.push((row, index, contents));
            }
        }
    }
    if !expired.is_empty() {
        keeper.write_data(now, |tx| {
            for (row, index, text) in &expired {
                keep_line(tx, *row, *index, text)?;
            }
            Ok(((), true))
        }).map_err(|_| Refusal::NotDealtWith)?;
    }
    Ok(())
}

fn resolve_batch_line(
    keeper: &mut Keeper, actor: Actor, job: JobId, index: u16, release: Option<MusicBrainzId>,
) -> Result<(), Refusal> {
    let db = keeper.data().connection();
    let (input, _, stage) = owned_batch(db, actor, job)?;
    if usize::from(index) >= input.len() {
        return Err(Refusal::NotAllowed);
    }
    let row = row_id(job)?;
    let mut line = saved_line(db, row, index)?;
    let state = match &line.resolution {
        Some(resolution) => wire::BatchResolutionState::Saved(resolution.release.as_ref()),
        None if stage != FINISHED && matches!(line.progress, Some(BatchLineProgress::NeedsResolution)) =>
            line.awaiting_ms.map_or(wire::BatchResolutionState::Closed, |since_ms| {
                wire::BatchResolutionState::Awaiting { since_ms }
            }),
        None => wire::BatchResolutionState::Closed,
    };
    if wire::check_batch_resolution(state, release.as_ref(), actor.now, true)? == wire::BatchResolutionWrite::Save {
        line.resolution = Some(Resolution { release, lookup_started: false });
        // S19k: the app answers its lines one after another; this answer restarts the clock of
        // the list's lines still waiting for it (each only within its limit), in the same write.
        let mut restarted = Vec::new();
        {
            let mut read = db.prepare(
                "SELECT line, progress FROM requests_lines WHERE job = ?1 AND line <> ?2
                 AND json_extract(progress, '$.progress.state') = 'needs_resolution' AND json_type(progress, '$.resolution') = 'null'",
            ).map_err(sql_error)?;
            let waiting = read.query_map(params![row, index], |record| Ok((record.get::<_, u16>(0)?, record.get::<_, String>(1)?)))
                .map_err(sql_error)?;
            for waiting in waiting {
                let (other, text) = waiting.map_err(sql_error)?;
                let mut saved: SavedLine = decode(text.as_bytes())?;
                let Some(since_ms) = saved.awaiting_ms else { continue };
                if let Some(now_ms) = wire::batch_resolution_restarted(since_ms, actor.now, true) && now_ms != since_ms {
                    saved.awaiting_ms = Some(now_ms);
                    restarted.push((other, serde_json::to_string(&saved).map_err(|_| Refusal::NotDealtWith)?));
                }
            }
        }
        let text = serde_json::to_string(&line).map_err(|_| Refusal::NotDealtWith)?;
        keeper.write_data(actor.now, |tx| {
            let mut changed = keep_line(tx, row, index, &text)? != 0;
            for (other, text) in &restarted {
                changed |= keep_line(tx, row, *other, text)? != 0;
            }
            Ok(((), changed))
        }).map_err(|_| Refusal::NotDealtWith)?;
    }
    Ok(())
}

struct ReadOnlyBatch;

impl bulk::Desk for ReadOnlyBatch {
    fn keep(&self, _: Option<Vec<u8>>, _: bool) {}
    fn keep_checked(&self, _: Vec<u8>) -> bool { false }
    fn now(&self) -> i64 { 0 }
    fn singles(&self) -> bool { false }
}

fn loaded_bulk(payload: &[u8], desk: impl bulk::Desk + 'static) -> Result<bulk::Job, Refusal> {
    let batch = bulk::Job::new(desk);
    if !batch.load(payload) {
        return Err(Refusal::NotDealtWith);
    }
    Ok(batch)
}

fn asked_history(db: &Connection, binding: &[u8; 32], account: AccountId) -> Result<Vec<AskedRelease>, Refusal> {
    let mut query = db.prepare(
        "SELECT metadata FROM requests_owners WHERE binding = ?1 AND account = ?2 AND length(metadata) > 0
         ORDER BY asked_ms DESC, release LIMIT ?3",
    ).map_err(sql_error)?;
    let rows = query.query_map(params![binding.as_slice(), sql(account.get())?, wire::LIST_MAX_ITEMS as i64],
        |row| row.get::<_, Vec<u8>>(0)).map_err(sql_error)?;
    rows.map(|row| decode(&row.map_err(sql_error)?).map(clean_asked)).collect()
}

fn attributed_requests(db: &Connection, binding: &[u8; 32]) -> Result<Vec<AttributionRow>, Refusal> {
    let mut query = db.prepare(
        "SELECT owners.account, accounts.shown, owners.metadata FROM requests_owners AS owners
         JOIN accounts ON accounts.number = owners.account
         WHERE owners.binding = ?1 AND length(owners.metadata) > 0
         ORDER BY owners.asked_ms DESC, owners.account, owners.release LIMIT ?2",
    ).map_err(sql_error)?;
    let rows = query.query_map(params![binding.as_slice(), wire::LIST_MAX_ITEMS as i64], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, Vec<u8>>(2)?))
    }).map_err(sql_error)?;
    let mut found = Vec::new();
    for row in rows {
        let (id, name, payload) = row.map_err(sql_error)?;
        let account = AccountId::new(unsigned(id)?).ok_or(Refusal::NotDealtWith)?;
        let name = account::Name::new(&name).ok_or(Refusal::NotDealtWith)?;
        found.push(AttributionRow { account, name, asked: clean_asked(decode(&payload)?), arrived: None });
    }
    Ok(lidarr_items(found))
}

fn owners(
    db: &Connection,
    binding: &[u8; 32],
    account: AccountId,
    releases: &[&str],
) -> Result<HashMap<String, Vec<(AccountId, bool)>>, Refusal> {
    if releases.is_empty() {
        return Ok(HashMap::new());
    }
    let releases = serde_json::to_string(releases).map_err(|_| Refusal::NotDealtWith)?;
    let mut select = db.prepare(
        "SELECT DISTINCT value,
            (SELECT placed FROM requests_owners WHERE binding = ?2 AND release = value AND account = ?3),
            (SELECT account FROM requests_owners WHERE binding = ?2 AND release = value AND account <> ?3 LIMIT 1)
         FROM json_each(?1)",
    ).map_err(sql_error)?;
    let rows = select.query_map(params![releases, binding.as_slice(), sql(account.get())?], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Option<bool>>(1)?, row.get::<_, Option<i64>>(2)?))
    }).map_err(sql_error)?;
    let mut found = HashMap::new();
    for row in rows {
        let (release, mine, other) = row.map_err(sql_error)?;
        // The shared rule needs our placement and whether any other account asked.
        let other = other.and_then(|number| u64::try_from(number).ok().and_then(AccountId::new));
        let requesters: Vec<_> = mine.map(|placed| (account, placed)).into_iter()
            .chain(other.map(|id| (id, false))).collect();
        if !requesters.is_empty() {
            found.insert(release, requesters);
        }
    }
    Ok(found)
}

fn owner_view(
    db: &Connection,
    binding: &[u8; 32],
    actor: Actor,
    found: &mut Answer,
) -> Result<(), Refusal> {
    let mine = |known: &HashMap<String, Vec<(AccountId, bool)>>, release: &MusicBrainzId| {
        known.get(release.as_str()).is_some_and(|requesters| requesters.iter().any(|&(id, _)| id == actor.account))
    };
    match found {
        Answer::Pending { albums, .. } => {
            let known = owners(db, binding, actor.account, &albums.iter().map(|album| album.album.as_str()).collect::<Vec<_>>())?;
            albums.retain_mut(|album| {
                let requesters = known.get(album.album.as_str()).map(Vec::as_slice).unwrap_or_default();
                album.removable = wire::may_cancel(wire::RequestsAccess::On, actor.account, actor.admin_page, requesters).is_ok();
                actor.admin_page || requesters.iter().any(|&(id, _)| id == actor.account)
            });
        }
        Answer::FoundReleases { albums, .. } | Answer::FoundAny { albums, .. } if !actor.admin_page => {
            let known = owners(db, binding, actor.account, &albums.iter().map(|album| album.album.0.as_str()).collect::<Vec<_>>())?;
            for album in albums {
                album.requested &= mine(&known, &album.album.0);
            }
        }
        Answer::AlbumsOf { albums, .. } | Answer::ReleasesOf { releases: albums, .. } if !actor.admin_page => {
            let known = owners(db, binding, actor.account, &albums.iter().map(|release| release.album.album.0.as_str()).collect::<Vec<_>>())?;
            for release in albums {
                release.album.requested &= mine(&known, &release.album.album.0);
            }
        }
        Answer::Listed { releases, .. } if !actor.admin_page => {
            let known = owners(db, binding, actor.account, &releases.iter().map(|release| release.album.as_str()).collect::<Vec<_>>())?;
            for release in releases {
                release.wanted &= mine(&known, &release.album);
            }
        }
        _ => {}
    }
    Ok(())
}

fn binding(endpoint: &Endpoint) -> [u8; 32] {
    endpoint_binding(endpoint.url.as_str())
}

struct Credential {
    restore: u64,
    revision: u64,
    key: admin::LidarrKey,
    check_stamp: [u8; 32],
}

enum Dispatch {
    Done(Answer),
    Read { ask: Read, actor: Actor, credential: Credential },
}

async fn call(
    State(service): State<Arc<Requests>>,
    uri: Uri,
    caller: Option<Extension<Caller>>,
    hangup: Option<Extension<Hangup>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response<Body> {
    let arrived = tokio::time::Instant::now();
    let answer_by = Instant::now() + service.read_answer_within();
    let page = uri.path() == wire::ADMIN_REQUESTS;
    if (page || crate::admin::is_browser(&headers))
        && !crate::admin::browser_origin_allowed(&headers, service.origin.as_deref())
    {
        return events::respond(crate::accounts::session::refused(account::Refusal::Malformed));
    }
    let message = match wire::read_call(&body) {
        Ok(message) => message,
        Err(_) => return events::respond(crate::accounts::session::refused(account::Refusal::Malformed)),
    };
    let head = message.head;
    let ingress = match service.admitted(&headers, caller, &head) {
        Ok(ingress) => ingress,
        Err(why) => return events::respond(crate::accounts::session::refused(why)),
    };
    let Some(_place) = Place::ingress(service.rooms.clone(), ingress.caller.account.get()) else {
        return events::respond(crate::accounts::session::refused(events::busy()));
    };
    let mut timed_read = PageRead::of(&service, &message.call, arrived.into_std());
    let steps = timed_read.as_ref().map(PageRead::steps);
    let mut reply = |answer: Result<Answer, Refusal>, receipt| {
        if let Some(read) = &mut timed_read {
            read.answered(&answer);
        }
        send(answer, receipt)
    };
    let for_finish = RequestHead { speaks: head.speaks, restore: head.restore };
    let state = service.clone();
    let result = service.shown(ingress.clone(), head, move |keeper, actor| {
        if page && (!actor.admin_page || !matches!(message.call,
            Call::Pending { .. } | Call::After { .. } | Call::Begin { change: Change::Cancel { .. }, .. }))
        {
            return Err(events::denied());
        }
        Ok(state.dispatch(keeper, actor, message.call))
    }).await;
    match result {
        Ok((Ok(Dispatch::Done(answer)), receipt)) => reply(Ok(answer), receipt),
        Ok((Err(reason), receipt)) => reply(Err(reason), receipt),
        Ok((Ok(Dispatch::Read { ask, actor, credential }), receipt)) => {
            let mut hangup = hangup.map(|Extension(hangup)| hangup);
            let until = arrived + service.read_wait();
            let endpoint = service.endpoint.clone().expect("a credential has an endpoint");
            let binding = binding(&endpoint);
            let since = Instant::now();
            let found = match read_place(&service.rooms, actor.account.get(), until, &mut hangup).await {
                Ok((place, turn)) => {
                    if let Some(steps) = &steps {
                        steps.waited("wait for place", since);
                    }
                    let for_read = ask.clone();
                    let runtime = Handle::current();
                    let own = Instant::now() + for_read.timeout();
                    let deadline = own.min(answer_by);
                    // A read that waited for its place has less of its own time at Lidarr.
                    // If that shortened time runs out, the read is told "busy", worth asking
                    // again, not that Lidarr could not be reached; any other failure stays.
                    let shortened = turn == Turn::Waited && deadline < own;
                    let ran_out = Arc::new(AtomicBool::new(false));
                    let timed = ran_out.clone();
                    let aside = Aside { pairs: Some((service.rooms.clone(), actor.account.get())), steps };
                    let found = tokio::task::spawn_blocking(move || {
                        let _place = place;
                        let lidarr = endpoint.lidarr_timed(runtime, credential.key.expose(), deadline, timed, aside);
                        for_read.ask(&lidarr).map_err(|error| wire::refusal_for(&error, None))
                    }).await.unwrap_or(Err(Refusal::NotDealtWith));
                    match found {
                        Err(_) if shortened && ran_out.load(Ordering::Relaxed) => Err(Refusal::Busy),
                        found => found,
                    }
                }
                // Waited its time: "busy", with a receipt of now (the step below).
                Err(NoPlace::Late) => Err(Refusal::Busy),
                // Nobody reads the answer to a call whose caller has gone.
                Err(NoPlace::Gone) => return send(Err(Refusal::Busy), receipt),
                Err(NoPlace::Full) => return reply(Err(Refusal::Busy), receipt),
            };
            let state = service.clone();
            match service.shown(ingress, for_finish, move |keeper, actor| {
                Ok((|| {
                    access(keeper, actor.account)?.check()?;
                    let db = keeper.data().connection();
                    let mut found = found?;
                    owner_view(db, &binding, actor, &mut found)?;
                    let mut books = lock(&state.books);
                    let answer = books.first(actor.account, actor.session, &ask, found)?;
                    books.remember(actor.account, actor.session, seconds(actor.now), &ask, &answer);
                    Ok(answer)
                })())
            }).await {
                Ok((answer, receipt)) => reply(answer, receipt),
                Err(why) => events::respond(crate::accounts::session::refused(why)),
            }
        }
        Err(why) => events::respond(crate::accounts::session::refused(why)),
    }
}

impl Requests {
    fn cached_health(&self, keeper: &Keeper, credential: &Credential) -> Result<bool, Refusal> {
        if let Some(health) = lock(&self.health).as_ref().filter(|health| health.restore == credential.restore && health.stamp == credential.check_stamp) {
            return Ok(health.reachable);
        }
        keeper.data().lidarr_checked(&credential.check_stamp).map_err(sql_error)
    }

    async fn probe_health(&self) {
        let Some(endpoint) = self.endpoint.clone() else { return };
        let lookup = endpoint.clone();
        let result = self.accounts.desk.ask(move |keeper| credential(keeper, &lookup)).await;
        let Ok(Ok(Some(credential))) = result else { return };
        let runtime = Handle::current();
        let health = self.health.clone();
        let limit = Instant::now() + UPSTREAM_TIMEOUT;
        let _ = tokio::task::spawn_blocking(move || {
            let lidarr = endpoint.lidarr(runtime, credential.key.expose(), Some(limit));
            let reachable = lidarr.version().is_ok();
            remember_health(&health, &credential, reachable);
        }).await;
        self.wake.notify_one();
    }

    fn dispatch(&self, keeper: &mut Keeper, actor: Actor, call: Call) -> Result<Dispatch, Refusal> {
        access(keeper, actor.account)?.check()?;
        let endpoint = self.endpoint.as_ref().ok_or(Refusal::LidarrNotSetUp)?;
        let credential = credential(keeper, endpoint)?.ok_or(Refusal::LidarrNotSetUp)?;
        let binding = binding(endpoint);
        let db = keeper.data().connection();
        let answer = match call {
            Call::Status => Answer::Status { lidarr: if self.cached_health(keeper, &credential)? {
                Availability::Ready
            } else {
                Availability::Unavailable
            } },
            Call::Begin { request_id, change } => {
                let change_bytes = encode(&change)?;
                if let Some(job) = existing_job(db, actor, request_id, &change_bytes)? {
                    return Ok(Dispatch::Done(Answer::Begun { job }));
                }
                if let Change::Cancel { release, .. } = &change {
                    let known = if actor.admin_page {
                        HashMap::new()
                    } else {
                        owners(db, &binding, actor.account, &[release.as_str()])?
                    };
                    wire::may_cancel(wire::RequestsAccess::On, actor.account, actor.admin_page,
                        known.get(release.as_str()).map(Vec::as_slice).unwrap_or_default())?;
                }
                let work = Plan::resolve(&change, &lock(&self.books), actor, binding, credential.revision)?;
                let job = enqueue(keeper, actor, request_id, &change, &change_bytes, &work)?;
                let now = Instant::now();
                let number = self.counted.fetch_add(1, Ordering::Relaxed) + 1;
                lock(&self.in_line).insert(row_id(job)?, InLineSince { number, asked: now, since: now });
                self.wake.notify_one();
                self.look.notify_one();
                Answer::Begun { job }
            }
            Call::After { job } => after_job(db, actor, job, &self.rooms)?,
            Call::Queue { after } => {
                if let Some(after) = after {
                    lock(&self.books).peek(actor.session, &Read::Queue, after)?
                } else {
                    let found = Answer::Queue {
                        items: queue_items(db, actor, keeper.clock(actor.now).effective(), &self.rooms)?,
                        next: None,
                    };
                    lock(&self.books).first(actor.account, actor.session, &Read::Queue, found)?
                }
            }
            Call::CancelQueued { job } => {
                cancel_queued(keeper, actor, job, &self.rooms)?;
                lock(&self.in_line).remove(&row_id(job)?);
                lock(&self.rooms).held.remove(&row_id(job)?);
                lock(&self.left).forget(row_id(job)?);
                Answer::QueueCancelled
            }
            Call::ResolveBatchLine { job, index, release } => {
                resolve_batch_line(keeper, actor, job, index, release)?;
                self.wake.notify_one();
                self.look.notify_one();
                Answer::BatchResolutionAccepted
            }
            Call::AskedHistory { after } => {
                if let Some(after) = after {
                    lock(&self.books).peek(actor.session, &Read::AskedHistory, after)?
                } else {
                    let found = Answer::AskedHistory { rows: asked_history(db, &binding, actor.account)?, next: None };
                    lock(&self.books).first(actor.account, actor.session, &Read::AskedHistory, found)?
                }
            }
            Call::BatchLines { job, after } => {
                let key = Read::Batch(job);
                if let Some(after) = after {
                    lock(&self.books).peek(actor.session, &key, after)?
                } else {
                    let found = batch_lines(db, actor, job)?;
                    lock(&self.books).first(actor.account, actor.session, &key, found)?
                }
            }
            call => {
                let (ask, cursor) = Read::from_call(call).ok_or(Refusal::Malformed)?;
                if let Some(cursor) = cursor {
                    let mut books = lock(&self.books);
                    let answer = books.peek(actor.session, &ask, cursor)?;
                    books.remember(actor.account, actor.session, seconds(actor.now), &ask, &answer);
                    return Ok(Dispatch::Done(answer));
                }
                return Ok(Dispatch::Read { ask, actor, credential });
            }
        };
        Ok(Dispatch::Done(answer))
    }

    pub(crate) async fn start(self: &Arc<Self>) {
        let address = self.accounts.lidarr.clone();
        let observed = self.accounts.desk.ask(move |keeper| keeper.lidarr(address.as_ref()).map(drop)).await;
        if !matches!(observed, Ok(Ok(()))) || self.endpoint.is_none() {
            return;
        }
        self.probe_health().await;
        let service = Arc::downgrade(self);
        tokio::spawn(pace::watch(service.clone(), self.look.clone()));
        tokio::spawn(reading::watch(service.clone(), self.reading.clone()));
        tokio::spawn(way_back::watch(service.clone()));
        let wake = self.wake.clone();
        tokio::spawn(async move {
            loop {
                let Some(state) = service.upgrade() else { return };
                loop {
                    let dispatching = state.clone();
                    let clock = state.accounts.clock.clone();
                    let selected = state.accounts.desk.ask(move |keeper| {
                        dispatching.claim(keeper, clock())
                    }).await;
                    let Ok(Ok(Some((job, reservation, credential)))) = selected else { break };
                    let state = state.clone();
                    let runtime = Handle::current();
                    tokio::task::spawn_blocking(move || {
                        state.run(job, credential, runtime);
                        drop(reservation);
                        state.wake.notify_one();
                    });
                }
                drop(state);
                let _ = tokio::time::timeout(Duration::from_secs(2), wake.notified()).await;
            }
        });
    }

    fn claim(&self, keeper: &mut Keeper, now: u64) -> Result<Option<(Job, JobReservation, Credential)>, Refusal> {
        let Some(endpoint) = &self.endpoint else { return Ok(None) };
        close_parked_lines(keeper, now)?;
        let candidates = {
            let db = keeper.data().connection();
            // A device still answering a batch must not start a second five-minute
            // clock on its serial lookup loop. Other sessions can answer independently.
            // Active recovery still goes first, with one reservation per account.
            // Only when the oldest job is parked (older than every eligible job)
            // keep the old preference for the oldest single over another device’s batch.
            let mut query = db.prepare(
                "WITH active AS (SELECT account, MIN(id) AS id FROM requests_jobs WHERE restore = ?1 AND stage IN (?4, ?5) GROUP BY account),
                 parked AS (SELECT j.account, j.session, j.id FROM requests_jobs j
                    WHERE j.restore = ?1 AND j.stage = ?3 AND EXISTS (SELECT 1 FROM requests_lines WHERE job = j.id
                      AND json_extract(progress, '$.progress.state') = 'needs_resolution' AND json_type(progress, '$.resolution') = 'null'))
                 SELECT id, account, session, change, work, stage FROM requests_jobs WHERE id IN (
                    SELECT id FROM active
                    UNION ALL
                    SELECT CASE WHEN MIN(j.id) > (SELECT MIN(p.id) FROM parked p WHERE p.account = j.account)
                        THEN COALESCE(MIN(j.id) FILTER (WHERE json_extract(CAST(j.change AS TEXT), '$.change') <> 'batch'), MIN(j.id))
                        ELSE MIN(j.id) END
                    FROM requests_jobs j WHERE j.restore = ?1 AND j.stage < ?2
                      AND j.account NOT IN (SELECT account FROM active)
                      AND (json_extract(CAST(j.change AS TEXT), '$.change') <> 'batch'
                        OR NOT EXISTS (SELECT 1 FROM parked p WHERE p.account = j.account
                           AND p.session = j.session AND p.id <= j.id))
                    GROUP BY j.account
                 ) ORDER BY account",
            ).map_err(sql_error)?;
            let rows = query.query_map(params![sql(keeper.restore())?, FINISHED, PARKED, STARTED, MAY_HAVE_CHANGED], candidate)
                .map_err(sql_error)?;
            rows.map(|row| read_candidate(row.map_err(sql_error)?)).collect::<Result<Vec<_>, Refusal>>()?
        };
        let last = lock(&self.rooms).last_account;
        let split = candidates.iter().position(|(_, account, ..)| *account > last).unwrap_or(0);
        let (before, after) = candidates.split_at(split);
        // An import with artists still at Lidarr, not at work after a restart or an outage,
        // goes before anyone's request: one that has to wait for those must find it at work.
        let mut at_lidarr = HashSet::new();
        for (row, _, _, change, ..) in &candidates {
            if matches!(change, Change::Batch { .. }) && !lock(&self.rooms).jobs.contains_key(row)
                && !asked_for(keeper, &[*row])?.is_empty()
            {
                at_lidarr.insert(*row);
            }
        }
        let mut order: Vec<_> = after.iter().chain(before).collect();
        order.sort_by_key(|candidate| !at_lidarr.contains(&candidate.0));
        let mut beside = Vec::new();
        for candidate in order {
            let &(row, account, _, ref change, ref plan, stage) = candidate;
            let at_work = lock(&self.rooms).jobs.get(&row).map(|job| job.between);
            if let Some(between) = at_work {
                if between { beside.push(account); }
                continue;
            }
            if lock(&self.left).waits(row) || lock(&self.rooms).held.contains_key(&row)
                || stage != MAY_HAVE_CHANGED && matches!(change, Change::AddArtist { .. })
                && self.at_imports(keeper, endpoint, account)?.hold(&About::of(change, &decode(plan)?))
            {
                beside.push(account);
                continue;
            }
            let Some(claimed) = self.claim_one(keeper, now, endpoint, candidate)? else { continue };
            if claimed.is_some() {
                lock(&self.rooms).last_account = account;
            }
            return Ok(claimed);
        }
        // A request beside its account's own import, or past one that waits for an import.
        // Only now, when no account is left that waits with nothing at work: such a request
        // never takes the last worker from one.
        for account in beside {
            let Some(candidate) = self.next_beside(keeper, endpoint, account)? else { continue };
            let Some(claimed) = self.claim_one(keeper, now, endpoint, &candidate)? else { continue };
            return Ok(claimed);
        }
        Ok(None)
    }

    /// The first request of an account that may go while its first job in line is at work or
    /// waits. An import waits for the one before it, and nothing goes past a removal.
    fn next_beside(&self, keeper: &Keeper, endpoint: &Endpoint, account: u64) -> Result<Option<Candidate>, Refusal> {
        // Read only if something is in line.
        let mut at_imports = None;
        let mut query = keeper.data().connection().prepare(
            "SELECT id, account, session, change, work, stage FROM requests_jobs
             WHERE restore = ?1 AND account = ?2 AND stage IN (?3, ?4, ?5)
               AND json_extract(CAST(change AS TEXT), '$.change') <> 'batch' ORDER BY id",
        ).map_err(sql_error)?;
        let rows = query.query_map(params![sql(keeper.restore())?, sql(account)?, QUEUED, STARTED, MAY_HAVE_CHANGED], candidate)
            .map_err(sql_error)?;
        for row in rows {
            let candidate = read_candidate(row.map_err(sql_error)?)?;
            let (row, _, _, change, plan, stage) = &candidate;
            if lock(&self.rooms).jobs.contains_key(row) || matches!(change, Change::Cancel { .. }) {
                return Ok(None);
            }
            if lock(&self.left).waits(*row) || lock(&self.rooms).held.contains_key(row) {
                continue;
            }
            let plan = decode(plan)?;
            // One cut short is only looked at, and that waits for nobody. If it had not named
            // its album to Lidarr it goes on from there, so it waits as a new one does.
            if *stage == MAY_HAVE_CHANGED && !way_back::unnamed(change, &plan) {
                return Ok(Some(candidate));
            }
            let at_imports = match &at_imports {
                Some(known) => known,
                None => at_imports.insert(self.at_imports(keeper, endpoint, account)?),
            };
            if !at_imports.hold(&About::of(change, &plan)) {
                return Ok(Some(candidate));
            }
        }
        Ok(None)
    }

    /// What the imports at work still have to do, as it is written down now. An import opens
    /// nothing new but in its turn for changes, so it holds for whoever has that turn.
    fn at_imports(&self, keeper: &Keeper, endpoint: &Endpoint, account: u64) -> Result<AtImports, Refusal> {
        let binding = binding(endpoint);
        let (imports, own, open) = {
            let held = lock(&self.rooms);
            let imports: Vec<i64> = held.jobs.iter().filter(|(_, job)| job.batch).map(|(row, _)| *row).collect();
            let own = held.jobs.iter().find(|(_, job)| job.batch && job.account == account).map(|(row, _)| *row);
            let open: Vec<(i64, i64)> = held.recovery_jobs.iter().filter(|((known, _), row)| *known == binding && imports.contains(row))
                .map(|((_, artist), row)| (*artist, *row)).collect();
            (imports, own, open)
        };
        let mut at = AtImports { own: own.is_some(), ..AtImports::default() };
        if imports.is_empty() {
            return Ok(at);
        }
        at.asked = asked_for(keeper, &imports)?;
        // After a restart an import may have to ask for the rest before it has any as asked.
        at.at_lidarr = !at.asked.is_empty() || lock(&self.rooms).import_asking();
        let db = keeper.data().connection();
        let mut lines = db.prepare(
            "WITH lines AS (SELECT job, json_extract(progress, '$.offer.artist_id') AS artist,
                    COALESCE(json_extract(progress, '$.progress.state'), '') AS state
                FROM requests_lines WHERE job IN (SELECT value FROM json_each(?1)))
             SELECT DISTINCT job = ?2, artist, state = 'asked', state IN ('done', 'failed', 'not_found') FROM lines",
        ).map_err(sql_error)?;
        let imports = serde_json::to_string(&imports).map_err(|_| Refusal::NotDealtWith)?;
        let lines = lines.query_map(params![imports, own.unwrap_or(-1)], |row| Ok((
            row.get::<_, bool>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, bool>(2)?, row.get::<_, bool>(3)?,
        ))).map_err(sql_error)?;
        for line in lines {
            let (own, artist, asked, ended) = line.map_err(sql_error)?;
            if own || asked {
                at.not_everything.extend(artist.clone());
            }
            if own && !ended {
                at.unfinished.insert(artist);
            }
        }
        for (number, row) in open {
            let artist: Option<String> = db.query_row(
                "SELECT artist_key FROM requests_way_back WHERE binding = ?1 AND artist = ?2",
                params![binding.as_slice(), number], |record| record.get(0),
            ).optional().map_err(sql_error)?;
            at.not_everything.extend(artist.clone());
            if let Some(artist) = artist && Some(row) == own {
                at.unfinished.insert(Some(artist));
            }
        }
        Ok(at)
    }

    /// The import has looked everything up: from here a request may go between two artists.
    fn between_artists(&self, row: i64) {
        if let Some(job) = lock(&self.rooms).jobs.get_mut(&row) {
            job.between = true;
        }
        self.wake.notify_one();
    }

    /// Whether the request has to wait for an import after all, now that it has its turn: an
    /// import has got to its artist meanwhile, or Lidarr, which it needs for an artist of its
    /// own, still has an import's to read in. If so it is in line again, as if it had not been
    /// taken up; one cut short stays written down as that.
    fn waits_for_import(&self, job: &Job, journal: &Journal, endpoint: &Endpoint, lidarr: &Lidarr) -> Result<bool, Refusal> {
        let looked_at = job.recovering && !way_back::unnamed(&job.change, &job.plan);
        if looked_at || !lock(&self.rooms).jobs.values().any(|job| job.batch) {
            return Ok(false);
        }
        let (service, endpoint, account) = (journal.service.clone(), endpoint.clone(), job.account.get());
        let at_imports = journal.ask(move |keeper, _, _| service.at_imports(keeper, &endpoint, account))?;
        if !at_imports.hold(&About::of(&job.change, &job.plan)) {
            if !at_imports.at_lidarr {
                return Ok(false);
            }
            let why = match reading::must_wait(&job.change, &job.plan, lidarr, &at_imports.asked) {
                Ok(false) => return Ok(false),
                Ok(true) => reading::Why::ReadingIn,
                Err(_) => reading::Why::NotAnswered,
            };
            let mut rooms = lock(&self.rooms);
            // (The last import may have ended while Lidarr was asked.)
            if rooms.jobs.values().any(|job| job.batch) {
                rooms.held.insert(job.row, why);
                self.reading.notify_one();
            }
        }
        let cut_short = job.recovering;
        journal.ask(move |keeper, now, row| {
            if cut_short { return Ok(true); }
            keeper.write_data(now, |tx| {
                tx.execute("UPDATE requests_jobs SET stage = ?1 WHERE id = ?2 AND stage = ?3", params![QUEUED, row, STARTED])
                    .map(|count| (count != 0, count != 0))
            }).map_err(|_| Refusal::NotDealtWith)
        })
    }

    fn claim_one(
        &self,
        keeper: &mut Keeper,
        now: u64,
        endpoint: &Endpoint,
        &(row, account, session, ref change, ref plan, stage): &Candidate,
    ) -> Result<Option<Option<(Job, JobReservation, Credential)>>, Refusal> {
        let batch = matches!(change, Change::Batch { .. });
        let Some(reservation) = JobReservation::take(self.rooms.clone(), row, account, batch) else {
            return Ok(None);
        };
        let plan: Plan = decode(plan)?;
        let restore = keeper.restore();
        let allowed = (|| {
            if !rows::account_exists(keeper.data().connection(), account).map_err(sql_error)? {
                return Err(Refusal::NotSignedIn);
            }
            let account_id = AccountId::new(account).ok_or(Refusal::NotDealtWith)?;
            // MAY_HAVE_CHANGED recovers applied ownership before access/session checks.
            let admin_page = if stage == MAY_HAVE_CHANGED {
                false
            } else {
                check_job_actor(keeper, account, session, batch, now)?
            };
            let key = credential(keeper, endpoint)?.ok_or(Refusal::LidarrNotSetUp)?;
            if plan.binding != binding(endpoint) || plan.revision != key.revision {
                return Err(Refusal::LidarrNotSetUp);
            }
            Ok((account_id, key, admin_page))
        })();
        let (account_id, key, admin_page) = match allowed {
            Ok(allowed) => allowed,
            Err(reason) => {
                finish_job(keeper, now, row, &JobResult::Failed(reason), &[], None)?;
                self.steps(row, change).ended(Ended::Failed(reason));
                self.wake.notify_one();
                return Ok(Some(None));
            }
        };
        if !self.cached_health(keeper, &key)? {
            return Ok(None);
        }
        if matches!(stage, QUEUED | PARKED) {
            let claimed = keeper.write_data(now, |tx| {
                tx.execute("UPDATE requests_jobs SET stage = ?1 WHERE id = ?2 AND stage = ?3", params![STARTED, row, stage])
                    .map(|count| (count != 0, count != 0))
            }).map_err(|_| Refusal::NotDealtWith)?;
            if !claimed {
                return Ok(None);
            }
        }
        lock(&self.rooms).held.remove(&row);
        Ok(Some(Some((Job {
            row,
            account: account_id,
            session,
            restore,
            admin_page,
            change: change.clone(),
            plan,
            recovering: stage == MAY_HAVE_CHANGED,
            steps: Arc::new(self.steps(row, change)),
        }, reservation, key))))
    }

    /// The timing of a request as a worker takes it out of the line. One asked for before
    /// the server last started is counted now, without how long ago that was.
    fn steps(&self, row: i64, change: &Change) -> Steps {
        let known = lock(&self.in_line).remove(&row);
        let number = known.map_or_else(|| self.counted.fetch_add(1, Ordering::Relaxed) + 1, |known| known.number);
        Steps::new(steps::kind(change), number, known.map(|known| (known.asked, known.since)), lock(&self.say).clone())
    }

    /// Lidarr was away: the request waits in line again, and Lidarr is looked for sooner.
    fn back_in_line(&self, job: &Job) {
        job.steps.ended(Ended::BackInLine);
        self.keep_number(job);
        *lock(&self.found_away) = Some(tokio::time::Instant::now());
        self.look.notify_one();
    }

    fn keep_number(&self, job: &Job) {
        if let Some((number, asked)) = job.steps.asked() {
            lock(&self.in_line).insert(job.row, InLineSince { number, asked, since: Instant::now() });
        }
    }

    async fn upstream_for_job(&self, job: &Job) -> Place {
        job_place(&self.rooms, job.account.get(), job.row).await
    }

    fn mutation_turn(&self, job: &Job, runtime: &Handle) -> MutationTurn {
        runtime.block_on(async {
            let waiting = self.mutation.clone().lock_owned();
            #[cfg(test)]
            let waiting = tests::observe_mutation_wait(waiting, self.accounts.backend, job.row);
            let since = Instant::now();
            let turn = waiting.await;
            job.steps.waited("wait for turn", since);
            let since = Instant::now();
            let upstream = self.upstream_for_job(job).await;
            job.steps.waited("wait for place", since);
            MutationTurn { _upstream: upstream, _turn: turn }
        })
    }

    fn run(self: &Arc<Self>, mut job: Job, credential: Credential, runtime: Handle) {
        let Some(endpoint) = &self.endpoint else { return };
        job.steps.in_line();
        let aside = Aside { pairs: Some((self.rooms.clone(), job.account.get())), steps: Some(job.steps.clone()) };
        let journal = Journal {
            service: self.clone(), runtime: runtime.clone(), binding: job.plan.binding,
            restore: job.restore, row: job.row,
            artist: job.plan.offers.first().and_then(|offer| offer.artist_id.clone()),
            steps: Some(job.steps.clone()),
        };
        let ready = Arc::new(AtomicBool::new(job.recovering));
        let denied = Arc::new(Mutex::new(None));
        let batch = matches!(&job.change, Change::Batch { .. });
        let (account, session) = (job.account, job.session);
        let pre_write = {
            let journal = journal.clone();
            let ready = ready.clone();
            let denied = denied.clone();
            Arc::new(move || {
                if lock(&denied).is_some() {
                    return false;
                }
                let marked = ready.load(Ordering::Relaxed);
                if marked && !batch {
                    return true;
                }
                let accepted = journal.ask(move |keeper, now, row| {
                    check_job_actor(keeper, account.get(), session, batch, now)?;
                    if marked {
                        return Ok(true);
                    }
                    keeper.write_data(now, |tx| tx.execute(
                        "UPDATE requests_jobs SET stage = ?1 WHERE id = ?2 AND stage = ?3",
                        params![MAY_HAVE_CHANGED, row, STARTED],
                    ).map(|count| (count != 0, count != 0))).map_err(|_| Refusal::NotDealtWith)
                });
                match accepted {
                    Ok(true) => {
                        ready.store(true, Ordering::Relaxed);
                        true
                    }
                    Ok(false) => false,
                    Err(reason) => {
                        *lock(&denied) = Some(reason);
                        false
                    }
                }
            })
        };
        let outage = batch.then(|| Arc::new(AtomicBool::new(false)));
        let lidarr = endpoint.lidarr_with(runtime.clone(), credential.key.expose(), None, Some(pre_write), outage.clone(), Some(Arc::default()), aside.clone());
        if let Change::Batch { singles, lines } = &job.change {
            let outage = outage.expect("batch has an outage guard");
            let result = self.run_batch(&job, &journal, &lidarr, credential.key.expose(), *singles, lines, &denied, &outage);
            if outage.load(Ordering::Relaxed) {
                let wrote = ready.load(Ordering::Relaxed);
                let count = lines.len().min(wire::BATCH_MAX_LINES) as u16;
                let returned = journal.ask(move |keeper, now, row| {
                    if read_work(keeper.data().connection(), row)?.returns < BATCH_OUTAGE_RETURNS_MAX {
                        return return_job(keeper, now, row, wrote);
                    }
                    fail_unworked_batch_lines(keeper, now, row, count, Refusal::NotDealtWith)?;
                    finish_job(keeper, now, row, &JobResult::Failed(Refusal::NotDealtWith), &[], None)?;
                    Ok(false)
                });
                if matches!(returned, Ok(true)) {
                    remember_health(&self.health, &credential, false);
                    self.back_in_line(&job);
                } else {
                    job.steps.ended(Ended::Failed(Refusal::NotDealtWith));
                }
            } else {
                if let Err(reason) = result {
                    let _ = journal.ask(move |keeper, now, row| {
                        finish_job(keeper, now, row, &JobResult::Failed(reason), &[], None)
                    });
                }
                if matches!(result, Ok(Left::ForItsDevice)) {
                    self.keep_number(&job);
                }
                job.steps.ended(match result {
                    Ok(Left::Finished(None)) => Ended::Done,
                    Ok(Left::Finished(Some(reason))) | Err(reason) => Ended::Failed(reason),
                    Ok(Left::ForItsDevice) => Ended::ForItsDevice,
                });
            }
            return;
        }
        let _turn = self.mutation_turn(&job, &runtime);
        if matches!(self.waits_for_import(&job, &journal, endpoint, &lidarr), Ok(true)) {
            job.steps.ended(Ended::ForAnImport);
            self.keep_number(&job);
            return;
        }
        let waits = self.waits_for_setting(&job, &journal);
        if matches!(waits, Ok(true)) {
            job.steps.ended(Ended::ForItsSetting);
            self.keep_number(&job);
            return;
        }
        // Set if what it changed is there, and whether it is searched for can't be told.
        let mut unsure = false;
        let mut recover = |job: &Job| {
            let (changed, search) = job.recover(&lidarr)?;
            unsure = search.is_some_and(|search| !endpoint.see_searched(runtime.clone(), credential.key.expose(), aside.clone(), search));
            if unsure { Err(Refusal::LidarrUnavailable) } else { Ok(changed) }
        };
        let mut result = waits.and_then(|_| {
            if job.recovering {
                let found = recover(&job);
                if !matches!(found, Err(Refusal::NotDealtWith)) || !job.album_not_named(&lidarr) {
                    return found;
                }
                // What is left of it was never sent, so it goes on, if its account still may.
                journal.ask(move |keeper, now, _| check_job_actor(keeper, account.get(), session, false, now))?;
            }
            let result = job.run(&journal, &lidarr);
            if result.is_err() && ready.load(Ordering::Relaxed) {
                // The write may have reached Lidarr before its response was lost.
                // Recover from the album-level evidence just kept by the writer.
                if let Ok(plan) = journal.read_plan() {
                    job.plan = plan;
                    if let Ok(confirmed) = recover(&job) {
                        return Ok(confirmed);
                    }
                }
            }
            result
        });
        if let Some(reason) = *lock(&denied) {
            result = Err(reason);
        }
        // One that is unsure is only looked at the next time, as after a restart.
        if unsure { result = Err(Refusal::LidarrUnavailable); }
        if matches!(result, Err(Refusal::LidarrUnavailable))
            && (unsure || !ready.load(Ordering::Relaxed))
            && job.plan.returns < LIDARR_OUTAGE_RETURNS_MAX
        {
            remember_health(&self.health, &credential, false);
            if matches!(journal.ask(move |keeper, now, row| return_job(keeper, now, row, unsure)), Ok(true)) {
                self.back_in_line(&job);
                return;
            }
        }
        let account = job.account;
        let session = job.session;
        let binding = job.plan.binding;
        let fresh_only = !ready.load(Ordering::Relaxed);
        let (result, adds, removed) = match result {
            Ok((done, releases, removed)) => (JobResult::Done(done), releases, removed),
            Err(reason) => (JobResult::Failed(reason), Vec::new(), None),
        };
        let ended = journal.ask(move |keeper, now, row| {
            if fresh_only && matches!(result, JobResult::Done(_)) {
                if let Err(reason) = check_job_actor(keeper, account.get(), session, false, now) {
                    finish_job(keeper, now, row, &JobResult::Failed(reason), &[], None)?;
                    return Ok(Ended::Failed(reason));
                }
            }
            finish_job(keeper, now, row, &result, &adds, Some((binding, account, removed)))?;
            Ok(match result {
                JobResult::Done(_) => Ended::Done,
                JobResult::Failed(reason) => Ended::Failed(reason),
            })
        });
        job.steps.ended(ended.unwrap_or_else(Ended::Failed));
    }
}

/// The artists these imports have asked for and not yet seen Lidarr through.
fn asked_for(keeper: &Keeper, imports: &[i64]) -> Result<HashSet<String>, Refusal> {
    let imports = serde_json::to_string(imports).map_err(|_| Refusal::NotDealtWith)?;
    let mut lines = keeper.data().connection().prepare(
        "SELECT DISTINCT json_extract(progress, '$.offer.artist_id') FROM requests_lines
         WHERE job IN (SELECT value FROM json_each(?1)) AND json_extract(progress, '$.progress.state') = 'asked'",
    ).map_err(sql_error)?;
    let found = lines.query_map([imports], |row| row.get::<_, Option<String>>(0)).map_err(sql_error)?;
    found.filter_map(Result::transpose).collect::<Result<_, _>>().map_err(sql_error)
}

/// A job that could be taken up: its row, account, session, change, plan and stage.
type Candidate = (i64, u64, i64, Change, Vec<u8>, i64);

type CandidateRow = (i64, i64, i64, Vec<u8>, Vec<u8>, i64);

fn candidate(row: &rusqlite::Row<'_>) -> rusqlite::Result<CandidateRow> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?))
}

fn read_candidate((id, account, session, change, work, stage): CandidateRow) -> Result<Candidate, Refusal> {
    Ok((id, unsigned(account)?, session, decode::<Change>(&change)?, work, stage))
}

fn check_job_actor(keeper: &mut Keeper, account: u64, session: i64, batch: bool, now: u64) -> Result<bool, Refusal> {
    if !rows::account_exists(keeper.data().connection(), account).map_err(sql_error)? { return Err(Refusal::NotSignedIn); }
    let mut actor = keeper.load(account).map_err(|_| Refusal::NotDealtWith)?;
    access(keeper, actor.state().id)?.check()?;
    if actor.state().status != Status::On { return Err(Refusal::NotSignedIn); }
    let kind = (!batch).then(|| submitting_session_kind(keeper, &mut actor, session, now)).transpose()?.flatten();
    if !batch && kind.is_none() { return Err(Refusal::NotSignedIn); }
    Ok(kind == Some(SessionKind::AdminPage) && actor.state().admin)
}

fn return_job(keeper: &mut Keeper, now: u64, row: i64, keep_stage: bool) -> Result<bool, Refusal> {
    let mut plan = read_work(keeper.data().connection(), row)?;
    plan.returns = plan.returns.saturating_add(1);
    let encoded = encode(&plan)?;
    keeper.write_data(now, |tx| {
        let count = if keep_stage {
            tx.execute("UPDATE requests_jobs SET work = ?1 WHERE id = ?2 AND stage = ?3", params![encoded, row, MAY_HAVE_CHANGED])?
        } else {
            tx.execute("UPDATE requests_jobs SET stage = ?1, work = ?2 WHERE id = ?3 AND stage = ?4", params![QUEUED, encoded, row, STARTED])?
        };
        Ok((count != 0, count != 0))
    }).map_err(|_| Refusal::NotDealtWith)
}

fn fail_unworked_batch_lines(keeper: &mut Keeper, now: u64, row: i64, total: u16, reason: Refusal) -> Result<(), Refusal> {
    let mut updates = Vec::new();
    for index in 0..total {
        let mut line = saved_line(keeper.data().connection(), row, index)?;
        if !line_ended(line.progress.as_ref()) {
            line.progress = Some(BatchLineProgress::Failed { reason, album: line.offer.as_ref().map(batch_album) });
            updates.push((index, serde_json::to_string(&line).map_err(|_| Refusal::NotDealtWith)?));
        }
    }
    if updates.is_empty() { return Ok(()); }
    keeper.write_data(now, |tx| {
        for (index, text) in &updates { keep_line(tx, row, *index, text)?; }
        Ok(((), true))
    }).map_err(|_| Refusal::NotDealtWith)
}

fn finish_job(
    keeper: &mut Keeper,
    now: u64,
    row: i64,
    result: &JobResult,
    adds: &[RecordedAsk],
    ownership: Option<([u8; 32], AccountId, Option<MusicBrainzId>)>,
) -> Result<(), Refusal> {
    let at = keeper.clock(now).effective();
    let text = serde_json::to_string(&FinishedJob { finished_ms: at, result: result.clone() })
        .map_err(|_| Refusal::NotDealtWith)?;
    let restore = sql(keeper.restore())?;
    keeper.write_data(now, |tx| {
        let changed = tx.execute(
            "UPDATE requests_jobs SET stage = ?1, result = ?2 WHERE id = ?3 AND stage < ?1",
            params![FINISHED, text, row],
        )? != 0;
        if let Some((binding, account, removed)) = ownership.filter(|_| changed) {
            for release in adds {
                keep_owner(tx, &binding, account, release, at)?;
            }
            if let Some(release) = removed {
                tx.execute("DELETE FROM requests_owners WHERE binding = ?1 AND release = ?2",
                    params![binding.as_slice(), release.as_str()])?;
            }
        }
        // Drop previous terminal job receipts and their lines. Ownership
        // lives independently. Bound each cleanup to one small transaction.
        let expired = tx.execute(
            "DELETE FROM requests_jobs WHERE id IN (
                SELECT id FROM requests_jobs WHERE restore <= ?1 AND stage = ?2
                  AND json_extract(result, '$.finished_ms') < ?3
                ORDER BY id LIMIT 32
            )",
            params![restore, FINISHED, events::sql(at.saturating_sub(24 * 60 * 60 * 1000))?],
        )?;
        Ok(((), changed || expired != 0))
    }).map_err(|_| Refusal::NotDealtWith)
}

#[derive(Clone)]
struct RecordedAsk {
    asked: AskedRelease,
    placed: bool,
}

fn clean_asked(mut asked: AskedRelease) -> AskedRelease {
    asked.title = clean_display_text(&asked.title);
    asked.artist = clean_display_text(&asked.artist);
    asked
}

fn keep_owner(db: &Connection, binding: &[u8; 32], account: AccountId, ask: &RecordedAsk, now: u64) -> rusqlite::Result<()> {
    let mut asked = clean_asked(ask.asked.clone());
    asked.asked_ms = now;
    let metadata = serde_json::to_vec(&asked)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
    db.execute(
        "INSERT INTO requests_owners (binding, account, release, asked_ms, metadata, placed)
         SELECT ?1, number, ?2, ?3, ?4, ?6 FROM accounts WHERE number = ?5
         ON CONFLICT(binding, account, release) DO UPDATE SET
            placed = MAX(requests_owners.placed, excluded.placed),
            metadata = CASE WHEN length(requests_owners.metadata) = 0 THEN excluded.metadata ELSE requests_owners.metadata END,
            asked_ms = CASE WHEN length(requests_owners.metadata) = 0 THEN excluded.asked_ms ELSE requests_owners.asked_ms END
         WHERE length(requests_owners.metadata) = 0 OR excluded.placed > requests_owners.placed",
        params![binding.as_slice(), asked.release.as_str(), events::sql(now)?, metadata,
            events::sql(account.get())?, ask.placed],
    ).map(drop)
}

fn record_asks(asked: Vec<AskedRelease>, placements: &[AlbumPlacement]) -> Vec<RecordedAsk> {
    asked.into_iter().map(|asked| {
        let placed = placements.iter().any(|known| {
            known.release == asked.release.as_str() && known.artist == asked.artist_id.as_str() && known.newly_placed()
        });
        RecordedAsk { asked, placed }
    }).collect()
}

fn asked_release(view: &AlbumView) -> Result<AskedRelease, Refusal> {
    Ok(AskedRelease {
        release: view.album.0.clone(),
        artist_id: view.artist_id.clone().ok_or(Refusal::LidarrUnrecognized)?,
        title: view.title.clone(),
        artist: view.artist.clone(),
        cover: view.cover.clone(),
        asked_ms: 0,
    })
}

#[derive(Clone)]
struct Journal {
    service: Arc<Requests>,
    runtime: Handle,
    binding: [u8; 32],
    restore: u64,
    row: i64,
    artist: Option<MusicBrainzId>,
    steps: Option<Arc<Steps>>,
}

impl Journal {
    fn ask<T: Send + 'static>(
        &self,
        step: impl FnOnce(&mut Keeper, u64, i64) -> Result<T, Refusal> + Send + 'static,
    ) -> Result<T, Refusal> {
        let clock = self.service.accounts.clock.clone();
        let row = self.row;
        let restore = self.restore;
        let since = Instant::now();
        let answer = self.runtime.block_on(self.service.accounts.desk.ask(move |keeper| {
            if keeper.restore() != restore {
                return Err(Refusal::StartAgain);
            }
            step(keeper, clock(), row)
        }));
        if let Some(steps) = &self.steps {
            steps.records(since);
        }
        answer.map_err(|_| Refusal::Busy)?
    }

    fn read_plan(&self) -> Result<Plan, Refusal> {
        self.ask(|keeper, _, row| {
            read_work(keeper.data().connection(), row)
        })
    }

    fn keep_placements(&self, observed: &[AlbumPlacement]) -> Result<(), String> {
        let observed = observed.to_vec();
        self.ask(move |keeper, now, row| {
            update_work(keeper, now, row, |plan| {
                if plan.placements.is_empty() {
                    plan.placements = observed;
                }
            })
        }).map_err(|_| "Couldn't keep the selected releases before placing them.".to_owned())
    }

    fn restore_artist(&self, lidarr: &Lidarr, artist: i64, artist_key: &str, setting: String, outage: Option<Arc<AtomicBool>>) -> Result<(), Refusal> {
        let known = lidarr_result(lidarr.known_artist(artist_key), None)?;
        if known.is_some_and(|(number, _)| number == artist) {
            self.set_back(lidarr, artist, &setting, outage)?;
        } else {
            eprintln!("An obsolete Lidarr setting recovery entry was discarded.");
        }
        self.cross_off(artist, setting)
    }

    fn restore_saved_artist(&self, lidarr: &Lidarr, artist: i64, setting: &str, outage: Option<Arc<AtomicBool>>) -> Result<(), Refusal> {
        let binding = self.binding;
        if lock(&self.service.rooms).recovery_jobs.get(&(binding, artist)).is_some_and(|job| *job != self.row) {
            return Err(Refusal::Busy);
        }
        let setting = setting.to_owned();
        let lookup = setting.clone();
        let artist_key: Option<String> = self.ask(move |keeper, _, _| {
            keeper.data().connection().query_row(
                "SELECT artist_key FROM requests_way_back WHERE binding = ?1 AND artist = ?2 AND setting = ?3",
                params![binding.as_slice(), artist, lookup], |record| record.get(0),
            ).optional().map_err(sql_error)
        })?;
        if let Some(artist_key) = artist_key {
            self.restore_artist(lidarr, artist, &artist_key, setting, outage)?;
        }
        Ok(())
    }

    fn cross_off(&self, artist: i64, setting: String) -> Result<(), Refusal> {
        let binding = self.binding;
        self.ask(move |keeper, now, _| {
            keeper.write_data(now, |tx| tx.execute(
                "DELETE FROM requests_way_back WHERE binding = ?1 AND artist = ?2 AND setting = ?3",
                params![binding.as_slice(), artist, setting],
            ).map(|count| ((), count != 0))).map_err(|_| Refusal::NotDealtWith)
        })?;
        lock(&self.service.left).crossed_off(artist);
        let mut rooms = lock(&self.service.rooms);
        if rooms.recovery_jobs.get(&(binding, artist)) == Some(&self.row) {
            rooms.recovery_jobs.remove(&(binding, artist));
        }
        Ok(())
    }
}

// A job's outer mutation turn serializes the check, effect and ownership
// commit with every other job. Core's nested WayBack turn uses the same scope.
impl lidarr::WayBack for Journal {
    fn turn(&self) -> Box<dyn lidarr::Turn + '_> {
        Box::new(())
    }

    fn keep(&self, address: &str, artist: i64, before: &str) -> Result<bool, String> {
        let fail = || "Couldn't keep the way back.".to_owned();
        let binding = self.binding;
        if binding != endpoint_binding(address) || !matches!(before, "all" | "new" | "none") {
            return Err(fail());
        }
        let before = before.to_owned();
        let artist_key = self.artist.clone().ok_or_else(fail)?;
        let kept = self.ask(move |keeper, now, _| {
            keeper.write_data(now, |tx| tx.execute(
                "INSERT OR IGNORE INTO requests_way_back (binding, artist, artist_key, setting) VALUES (?1, ?2, ?3, ?4)",
                params![binding.as_slice(), artist, artist_key.as_str(), before],
            ).map(|count| (count != 0, count != 0))).map_err(|_| Refusal::NotDealtWith)
        }).map_err(|_| fail())?;
        if !kept {
            // This job wrote it down itself a moment ago: there is nothing more to keep.
            let own = lock(&self.service.rooms).recovery_jobs.get(&(binding, artist)) == Some(&self.row);
            return if own { Ok(false) } else { Err(fail()) };
        }
        self.in_hand(artist);
        Ok(true)
    }

    fn before_request_album(&self, placement: &AlbumPlacement) -> Result<(), String> {
        self.keep_placements(std::slice::from_ref(placement))
    }

    fn before_artist_albums(&self, added: &lidarr::AddedArtist) -> Result<(), String> {
        let added = added.clone();
        self.ask(move |keeper, now, row| {
            update_work(keeper, now, row, |plan| plan.added_artist = Some(added))
        }).map_err(|_| "Couldn't keep the artist's selected releases.".to_owned())
    }

    fn put_back(&self, address: &str, artist: i64, before: &str) {
        if self.binding == endpoint_binding(address) {
            let _ = self.cross_off(artist, before.to_owned());
        }
    }
}

fn endpoint_binding(address: &str) -> [u8; 32] {
    Sha256::digest(address.trim_end_matches('/')).into()
}

type Changed = (Completed, Vec<RecordedAsk>, Option<MusicBrainzId>);

fn lidarr_result<T>(value: Result<T, String>, wanted: Option<&Offer>) -> Result<T, Refusal> {
    value.map_err(|why| wire::refusal_for(&why, wanted))
}

impl Job {
    fn run(&self, journal: &Journal, lidarr: &Lidarr) -> Result<Changed, Refusal> {
        let done = |result| Ok((result, Vec::new(), None));
        match &self.change {
            Change::Request { .. } => {
                let view = self.plan.offers.first().ok_or(Refusal::SearchAgain)?;
                let asked = asked_release(view)?;
                let wanted: Offer = view.clone().into();
                // A different request number may name an album already asked for.
                // Reuse that observation only when core confirms the same live release.
                let binding = self.plan.binding;
                let release = wanted.album.clone();
                let known = journal.ask(move |keeper, _, _| {
                    keeper.data().connection().query_row(
                        "SELECT EXISTS(SELECT 1 FROM requests_owners WHERE binding = ?1 AND release = ?2)",
                        params![binding.as_slice(), release], |row| row.get::<_, bool>(0),
                    ).map_err(sql_error)
                })?;
                let placed = if known && matches!(confirmed_placement(lidarr, &wanted, None)?, PlacementRecovery::Listed { .. }) {
                    false
                } else {
                    let turned_off = journal.list_singles(lidarr, &wanted)?;
                    let placed = lidarr_result(lidarr.request_placement(&wanted, journal), Some(&wanted));
                    // After one that went wrong, Lidarr may not have read the artist in at all.
                    if let Some((artist, before)) = turned_off && placed.is_ok() {
                        journal.put_back_if_done(lidarr, artist, before);
                    }
                    placed?
                };
                Ok((Completed::Requested { placed }, vec![RecordedAsk { asked, placed }], None))
            }
            Change::AddArtist { artist } => {
                let name = &self.plan.artist.as_ref().ok_or(Refusal::SearchAgain)?.name;
                let added = lidarr_result(lidarr.add_artist_exact(artist.as_str(), name, journal), None)?;
                added_artist(&added)
            }
            Change::AddWanting { artist, offers: selected } => {
                wire::check_add_wanting(artist, selected, &self.plan.offers)?;
                let offers: Vec<Offer> = self.plan.offers.iter().cloned().map(Offer::from).collect();
                let asked = self.plan.offers.iter().map(asked_release).collect::<Result<_, _>>()?;
                if lidarr_result(lidarr.known_artist(artist.as_str()), None)?.is_some() {
                    return Err(Refusal::SearchAgain);
                }
                let placements: Vec<_> = offers.iter().map(|offer| AlbumPlacement {
                    artist: offer.artist_id.clone(), release: offer.album.clone(),
                    artist_number: None, album_number: None, previously_wanted: false, previously_held: false,
                }).collect();
                let mut setup = lidarr_result(lidarr.setup(), None)?;
                let artist = lidarr_result(lidarr.add_wanting_before(&mut setup, &offers, || journal.keep_placements(&placements)), None)?;
                let artist = LidarrNumber::new(artist).ok_or(Refusal::LidarrUnrecognized)?;
                Ok((Completed::AddedWanting { artist }, record_asks(asked, &placements), None))
            }
            Change::Want { artist, albums } => {
                let current = artist_listed(lidarr, artist)?;
                for album in albums {
                    album.check_current(&self.plan.listed)?;
                }
                let placements = wire::placements_for_want(artist, albums, Some(artist.id.into()), &current)?;
                let asked = listed_metadata(lidarr, artist, albums)?;
                let numbers: Vec<_> = placements.iter().filter_map(|placement| placement.album_number).collect();
                lidarr_result(lidarr.want_by_hand(artist.id.into(), &numbers, || journal.keep_placements(&placements)), None)?;
                Ok((Completed::Wanted, record_asks(asked, &placements), None))
            }
            Change::ListSingles { artist, offer } => {
                let view = self.plan.offers.first().ok_or(Refusal::SearchAgain)?;
                let wanted: Offer = view.clone().into();
                let current = lidarr_result(lidarr.known_artist(artist.artist.as_str()), Some(&wanted))?;
                wire::check_list_singles(artist, offer, view, current.map(|(number, _)| number))?;
                let started = lidarr_result(lidarr.start_listing_singles_kept(artist.id.into(), &wanted, journal), Some(&wanted))?;
                if let Some((before, wrote)) = started {
                    let artist = i64::from(artist.id);
                    let started = Instant::now();
                    let watched = HashSet::from([artist]);
                    // Without an answer, or at its end, the setting stays written down.
                    (|| {
                        lidarr_result(lidarr.pause(Duration::from_secs(3)), Some(&wanted))?;
                        while lidarr_result(lidarr.busy_with(&watched), Some(&wanted))?.contains(&artist) {
                            if started.elapsed() >= Duration::from_secs(90) {
                                return Err(Refusal::LidarrUnavailable);
                            }
                            lidarr_result(lidarr.pause(Duration::from_secs(2)), Some(&wanted))?;
                        }
                        Ok(())
                    })()?;
                    let restored = journal.set_back(lidarr, artist, &before, None).map_err(|_| Refusal::LidarrCouldNotRestore);
                    if restored.is_ok() && wrote {
                        journal.cross_off(artist, before)?;
                    }
                    restored?;
                }
                done(Completed::ListedSingles)
            }
            Change::Cancel { album, release } => {
                check_pending_target(lidarr, *album, release)?;
                let binding = self.plan.binding;
                let account = self.account;
                let admin_page = self.admin_page;
                let target = release.clone();
                journal.ask(move |keeper, _, _| {
                    let current = keeper.load(account.get()).map_err(|_| Refusal::NotAllowed)?;
                    let db = keeper.data().connection();
                    let access = access(keeper, account)?;
                    let owners = owners(db, &binding, account, &[target.as_str()])?;
                    wire::may_cancel(access, account, admin_page && current.state().admin, owners.get(target.as_str()).map(Vec::as_slice).unwrap_or_default())
                })?;
                lidarr_result(lidarr.cancel((*album).into()), None)?;
                Ok((Completed::Cancelled, Vec::new(), Some(release.clone())))
            }
            Change::Batch { .. } => Err(Refusal::NotDealtWith),
        }
    }

    /// A restart can run a job which made no writes, or verify a remote effect
    /// that may already have happened. An uncertain mutation must never replay.
    /// With it, the search Lidarr is to have for it: one that was never started is.
    fn recover(&self, lidarr: &Lidarr) -> Result<(Changed, Option<SearchFor>), Refusal> {
        match &self.change {
            Change::Request { .. } => {
                let view = self.plan.offers.first().ok_or(Refusal::SearchAgain)?;
                let wanted = view.clone().into();
                let before = self.plan.placements.first();
                match listed_placement(lidarr, &wanted, before)? {
                    (PlacementRecovery::Listed { placed }, Some(now)) => {
                        let asked = asked_release(view)?;
                        let search = searches::due(&now, before)?.then(|| SearchFor::Albums(vec![now.id]));
                        Ok(((Completed::Requested { placed }, vec![RecordedAsk { asked, placed }], None), search))
                    }
                    _ => Err(Refusal::NotDealtWith),
                }
            }
            Change::Want { artist, albums } => {
                let current = artist_listed(lidarr, artist)?;
                for album in albums {
                    album.check_current(&self.plan.listed)?;
                    already_marked(album, &current)?;
                }
                let asked = listed_metadata(lidarr, artist, albums)?;
                let records = recovered_asks(asked, artist, &current, &self.plan.placements)?;
                let mut search = Vec::new();
                for now in current.iter().filter(|now| albums.iter().any(|album| i64::from(album.id) == now.id)) {
                    // One that was wanted or there when the request had its turn isn't among
                    // these: it was neither marked nor searched for.
                    let Some(before) = self.plan.placements.iter().find(|before| before.release == now.album) else { continue };
                    if searches::due(now, Some(before))? { search.push(now.id); }
                }
                Ok(((Completed::Wanted, records, None), (!search.is_empty()).then_some(SearchFor::Albums(search))))
            }
            Change::AddArtist { artist } => {
                let added = self.plan.added_artist.as_ref().ok_or(Refusal::NotDealtWith)?;
                let id = LidarrNumber::new(added.number).ok_or(Refusal::NotDealtWith)?;
                let current = artist_listed(lidarr, &wire::ArtistTarget { id, artist: artist.clone() })?;
                for marked in &added.newly_marked {
                    let id = LidarrNumber::new(marked.number).ok_or(Refusal::NotDealtWith)?;
                    let release = MusicBrainzId::new(&marked.offer.album).ok_or(Refusal::NotDealtWith)?;
                    already_marked(&wire::AlbumTarget { id, release }, &current)?;
                }
                // All of them were neither wanted nor there before.
                let missing = |now: &&lidarr::Listed| now.wanted && !now.have;
                let search = current.iter().filter(missing).any(|now| added.newly_marked.iter().any(|marked| marked.number == now.id))
                    .then_some(SearchFor::Artist(added.number));
                Ok((added_artist(added)?, search))
            }
            Change::AddWanting { artist, offers: selected } => {
                wire::check_add_wanting(artist, selected, &self.plan.offers)?;
                let wanted: Offer = self.plan.offers.first().ok_or(Refusal::SearchAgain)?.clone().into();
                let Some((number, _)) = lidarr_result(lidarr.known_artist(&wanted.artist_id), Some(&wanted))? else {
                    return Err(Refusal::NotDealtWith);
                };
                let current = lidarr_result(lidarr.listed(number), Some(&wanted))?;
                if !self.plan.offers.iter().all(|offer| current.iter().any(|row|
                    row.album == offer.album.0.as_str() && (row.wanted || row.have)))
                {
                    return Err(Refusal::NotDealtWith);
                }
                let artist = LidarrNumber::new(number).ok_or(Refusal::LidarrUnrecognized)?;
                let asked = self.plan.offers.iter().map(asked_release).collect::<Result<_, _>>()?;
                let id = MusicBrainzId::new(&wanted.artist_id).ok_or(Refusal::LidarrUnrecognized)?;
                let records = recovered_asks(asked, &wire::ArtistTarget { id: artist, artist: id }, &current, &self.plan.placements)?;
                // Added, marked and searched for in one call.
                Ok(((Completed::AddedWanting { artist }, records, None), None))
            }
            Change::Cancel { album, release } => {
                let pending = lidarr_result(lidarr.pending(), None)?;
                if pending.iter().any(|row| row.id == album.get() && row.album == release.as_str()) {
                    Err(Refusal::NotDealtWith)
                } else {
                    Ok(((Completed::Cancelled, Vec::new(), Some(release.clone())), None))
                }
            }
            _ => Err(Refusal::NotDealtWith),
        }
    }
}

fn artist_listed(lidarr: &Lidarr, artist: &wire::ArtistTarget) -> Result<Vec<lidarr::Listed>, Refusal> {
    let current = lidarr_result(lidarr.known_artist(artist.artist.as_str()), None)?;
    artist.check_current(current.map(|(number, _)| number))?;
    lidarr_result(lidarr.listed(artist.id.into()), None)
}

fn listed_metadata(lidarr: &Lidarr, artist: &wire::ArtistTarget, albums: &[wire::AlbumTarget]) -> Result<Vec<AskedRelease>, Refusal> {
    let current = lidarr_result(lidarr.known_artist(artist.artist.as_str()), None)?;
    artist.check_current(current.as_ref().map(|(number, _)| *number))?;
    let (_, name) = current.ok_or(Refusal::SearchAgain)?;
    let releases = lidarr_result(lidarr.releases_of(artist.id.into(), &name), None)?;
    let views: Vec<AlbumView> = lidarr_items(releases.into_iter().map(|(mut offer, _)| {
        if offer.artist_id.is_empty() {
            offer.artist_id = artist.artist.as_str().to_owned();
        }
        offer
    }));
    albums.iter().map(|album| {
        let view = views.iter().find(|view| view.album.0 == album.release
            && view.artist_id.as_ref() == Some(&artist.artist)).ok_or(Refusal::NoLongerListed)?;
        asked_release(view)
    }).collect()
}

fn already_marked(album: &wire::AlbumTarget, current: &[lidarr::Listed]) -> Result<(), Refusal> {
    album.check_current(current)?;
    if current.iter().any(|row| row.id == i64::from(album.id) && (row.wanted || row.have)) {
        Ok(())
    } else {
        Err(Refusal::NotDealtWith)
    }
}

fn added_artist(added: &lidarr::AddedArtist) -> Result<Changed, Refusal> {
    let count = u32::try_from(added.newly_marked.len()).map_err(|_| Refusal::TooLarge)?;
    let views: Vec<AlbumView> = lidarr_items(added.newly_marked.iter().map(|marked| marked.offer.clone()));
    let asked = views.iter().map(|view| Ok(RecordedAsk { asked: asked_release(view)?, placed: true }))
        .collect::<Result<_, _>>()?;
    Ok((Completed::ArtistAdded { count }, asked, None))
}

fn recovered_asks(
    asks: Vec<AskedRelease>, artist: &wire::ArtistTarget, current: &[lidarr::Listed], placements: &[AlbumPlacement],
) -> Result<Vec<RecordedAsk>, Refusal> {
    asks.into_iter().map(|asked| {
        let offer = Offer { album: asked.release.as_str().into(), artist_id: asked.artist_id.as_str().into(), ..Default::default() };
        let placement = placements.iter().find(|known| known.release == offer.album && known.artist == offer.artist_id);
        match wire::batch_effect_confirmed(&offer, artist, Some(artist.id.into()), current, placement) {
            PlacementRecovery::Listed { placed } => Ok(RecordedAsk { asked, placed }),
            PlacementRecovery::Unconfirmed => Err(Refusal::NotDealtWith),
        }
    }).collect()
}

fn check_pending_target(lidarr: &Lidarr, album: LidarrNumber, release: &MusicBrainzId) -> Result<(), Refusal> {
    let rows: Vec<_> = lidarr_result(lidarr.pending(), None)?.into_iter()
        .filter(|row| row.id == album.get())
        .map(|row| lidarr::Listed { id: row.id, album: row.album, wanted: true, have: false })
        .collect();
    wire::AlbumTarget { id: album, release: release.clone() }.check_current(&rows)
}

impl Requests {
    fn run_batch(
        &self, job: &Job, journal: &Journal, lidarr: &Lidarr, lidarr_key: &str, singles: bool, lines: &[BatchLine], denied: &Mutex<Option<Refusal>>, outage: &Arc<AtomicBool>,
    ) -> Result<Left, Refusal> {
        let aside = || Aside { pairs: None, steps: Some(job.steps.clone()) };
        let desk = || BatchDesk { journal: journal.clone(), singles, outage: outage.clone() };
        // One for all its lines: a Lidarr that goes on refusing is waited for once.
        let refusing = Arc::<Refusing>::default();
        let mut batch = if let Some(payload) = &job.plan.prepared_batch {
            loaded_bulk(payload, desk())?
        } else {
            let mut wants = Vec::with_capacity(lines.len());
            let mut waiting = Vec::new();
            job.steps.looking_up();
            for (index, line) in lines.iter().enumerate() {
                let index = index as u16;
                let _place = journal.runtime.block_on(self.upstream_for_job(job));
                let deadline = Instant::now() + SEARCH_TIMEOUT;
                let endpoint = self.endpoint.as_ref().ok_or(Refusal::LidarrNotSetUp)?;
                let lookup = endpoint.lidarr_with(journal.runtime.clone(), lidarr_key, Some(deadline), None, Some(outage.clone()), Some(refusing.clone()), aside());
                match prepare_line(journal, &lookup, index, line, singles, outage)? {
                    Some(want) => wants.push(want),
                    None => waiting.push(BatchLineView { index, placed: false, progress: BatchLineProgress::NeedsResolution }),
                }
            }
            if wire::batch_parked_on_app(&waiting) {
                return journal.ask(move |keeper, now, row| {
                    keeper.write_data(now, |tx| {
                        tx.execute("UPDATE requests_jobs SET stage = ?1 WHERE id = ?2 AND stage = ?3",
                            params![PARKED, row, STARTED]).map(|count| ((), count != 0))
                    }).map_err(|_| Refusal::NotDealtWith)?;
                    Ok(Left::ForItsDevice)
                });
            }
            let batch = bulk::Job::new(desk());
            lidarr_result(batch.start_indexed(wants), None)?;
            batch
        };
        self.between_artists(job.row);

        let search = |search| {
            let found = self.endpoint.as_ref()
                .is_some_and(|endpoint| endpoint.see_searched(journal.runtime.clone(), lidarr_key, aside(), search));
            // As if Lidarr hadn't answered at all: the import goes back in line.
            if !found { outage.store(true, Ordering::Relaxed); }
            found
        };
        let control = BatchControl { job, journal, lidarr, denied, outage, search: &search, checked: Default::default() };
        if job.recovering {
            let account = job.account.get();
            if let Some(reason) = journal.ask(move |keeper, now, _| Ok(check_job_actor(keeper, account, 0, true, now).err()))? {
                *lock(denied) = Some(reason);
                if job.plan.prepared_batch.is_some() {
                    let indexed = batch.indexed_lines().ok_or(Refusal::NotDealtWith)?;
                    if indexed.iter().any(|line| line.before_effect && line.placement.is_some()) {
                        let _turn = control.turn()?;
                        control.publish(None, indexed, Some(reason), false)?;
                    }
                }
                journal.ask(move |keeper, now, row| finish_job(keeper, now, row, &JobResult::Failed(reason), &[], None))?;
                return Ok(Left::Finished(Some(reason)));
            }
        }
        let mut open = taken_up::Open::default();
        let mut in_hand = Vec::new();
        {
            let _turn = control.turn()?;
            let endpoint = self.endpoint.as_ref().ok_or(Refusal::LidarrNotSetUp)?;
            let recovery = endpoint.lidarr_with(journal.runtime.clone(), lidarr_key, None, None, Some(outage.clone()), Some(refusing.clone()), aside());
            if job.plan.prepared_batch.is_some() {
                // What is still to be put back is put back by core, when it has seen Lidarr
                // through the artist. The rest has been since this import was last at work.
                if let Ok(saved) = batch.saved_way_backs() && !saved.is_empty() {
                    let numbers = lidarr_result(recovery.artist_numbers(), None)?;
                    for entry in saved {
                        if endpoint_binding(&entry.address) != journal.binding {
                            return Err(Refusal::LidarrCouldNotRestore);
                        }
                        if !journal.still_to_put_back(&entry, &numbers)? {
                            batch.clear_saved_way_back(&entry)?;
                        } else {
                            in_hand.push(entry);
                        }
                    }
                }
                let indexed = batch.indexed_lines().ok_or(Refusal::NotDealtWith)?;
                open = taken_up::Open::of(&indexed);
                let mut reconciled = HashSet::new();
                for line in indexed.iter().filter(|line| open.is_marked(line)) {
                    if reconciled.insert(line.slot) {
                        let confirmed = control.confirm(line)?.unwrap_or(PlacementRecovery::Unconfirmed);
                        lidarr_result(batch.reconcile_indexed(line.slot, confirmed), line.offer.as_ref())?;
                    }
                }
                let indexed = batch.indexed_lines().ok_or(Refusal::NotDealtWith)?;
                let with_lidarr = open.with_lidarr(indexed.clone());
                control.publish(None, indexed, None, false)?;
                control.publish(None, with_lidarr, None, false)?;
                let saved = journal.read_plan()?.prepared_batch.ok_or(Refusal::NotDealtWith)?;
                if let Some(rest) = open.set_aside(&saved) {
                    batch = loaded_bulk(&rest?, desk())?;
                }
            }
        }
        if !in_hand.is_empty() && let Some(endpoint) = &self.endpoint {
            // Without the import's `outage`: no answer here isn't one it has to go back in line for.
            let looking = endpoint.lidarr_with(journal.runtime.clone(), lidarr_key, None, None, None, None, aside());
            journal.read_dropped(&looking, in_hand, || self.mutation_turn(job, &journal.runtime));
        }

        let upstream = BatchUpstream { lidarr, journal, batch: &batch, denied, outage, search: &search };
        let worked = batch.work_prepared_in_turns(&upstream, &|_| {}, &control);
        require_batch_connection(outage)?;
        let mut refusal = (*lock(denied)).or_else(|| match worked {
            Ok(()) => None,
            Err(bulk::PreparedError::Refused(reason)) => Some(reason),
            Err(bulk::PreparedError::Lidarr(reason)) => Some(wire::refusal_for(&reason, None)),
        });
        if open.waits() {
            let saved = journal.read_plan()?.prepared_batch.ok_or(Refusal::NotDealtWith)?;
            batch = loaded_bulk(&saved, desk())?;
            if refusal.is_none() {
                refusal = control.see_through(&batch).err();
                require_batch_connection(outage)?;
            }
        }
        let result = refusal.map_or(JobResult::Done(Completed::Batch), JobResult::Failed);
        // Only an unresolved effect may need a final observation. Earlier group
        // ownership was already published and may have been cancelled meanwhile.
        let _turn = control.turn()?;
        let indexed = batch.indexed_lines().ok_or(Refusal::NotDealtWith)?;
        control.publish(None, indexed, refusal, true)?;
        journal.ask(move |keeper, now, row| finish_job(keeper, now, row, &result, &[], None))?;
        Ok(Left::Finished(refusal))
    }
}

/// How an import's worker left it.
enum Left {
    Finished(Option<Refusal>),
    ForItsDevice,
}

struct BatchControl<'a> {
    job: &'a Job,
    journal: &'a Journal,
    lidarr: &'a Lidarr,
    denied: &'a Mutex<Option<Refusal>>,
    outage: &'a AtomicBool,
    /// Sees to it that Lidarr has a search. False if that can't be told.
    search: &'a (dyn Fn(SearchFor) -> bool + Sync),
    checked: std::cell::RefCell<HashMap<usize, Option<PlacementRecovery>>>,
}

impl BatchControl<'_> {
    fn confirm(&self, line: &bulk::IndexedLine) -> Result<Option<PlacementRecovery>, Refusal> {
        let Some(offer) = &line.offer else { return Ok(None) };
        let Some((number, _)) = lidarr_result(self.lidarr.known_artist(&offer.artist_id), Some(offer))? else {
            return Ok(Some(PlacementRecovery::Unconfirmed));
        };
        self.judge(line, number, &lidarr_result(self.lidarr.listed(number), Some(offer))?)
    }

    fn publish(&self, saved: Option<Vec<u8>>, lines: Vec<bulk::IndexedLine>, close: Option<Refusal>, gate_fresh: bool) -> Result<(), Refusal> {
        require_batch_connection(self.outage)?;
        let account = self.job.account;
        let binding = self.journal.binding;
        let mut changes = Vec::new();
        for line in lines {
            let projected = BatchLineView::from_indexed(&line).map_err(|_| Refusal::NotDealtWith)?;
            let observed = match line.state {
                bulk::State::Done => Some(line.placed),
                bulk::State::Found | bulk::State::Asked | bulk::State::Failed
                    if line.placement.is_some() && (close.is_some() || line.state == bulk::State::Failed
                        || (line.state == bulk::State::Found && !line.reason.is_empty())) =>
                {
                    let mut checked = self.checked.borrow_mut();
                    match checked.entry(line.slot).or_insert_with(|| self.confirm(&line).ok().flatten()) {
                        Some(PlacementRecovery::Listed { placed }) => Some(*placed),
                        _ => None,
                    }
                }
                _ => None,
            };
            let ending = if let Some(placed) = observed {
                let Some(view) = lidarr_items::<AlbumView, _>(line.offer).pop() else { continue };
                LineEnding::Confirmed { album: batch_album(&view), ask: RecordedAsk { asked: asked_release(&view)?, placed } }
            } else if let Some(reason) = close.filter(|_| matches!(line.state, bulk::State::Found | bulk::State::Asked | bulk::State::Failed)) {
                LineEnding::Failed(reason)
            } else if matches!(projected.progress, BatchLineProgress::Asked { .. } | BatchLineProgress::Failed { .. }) {
                LineEnding::Progress(projected.progress)
            } else {
                continue;
            };
            changes.push((projected.index, ending));
        }
        require_batch_connection(self.outage)?;
        self.journal.ask(move |keeper, now, row| {
            checkpoint_batch(keeper, now, row, binding, account, saved, changes, gate_fresh, close)
        })
    }
}

impl PreparedBatch for BatchControl<'_> {
    fn turn(&self) -> Result<Box<dyn lidarr::Turn + '_>, Refusal> {
        Ok(Box::new(self.journal.service.mutation_turn(self.job, &self.journal.runtime)))
    }

    fn stage(&self, stage: bulk::PreparedStage) {
        self.job.steps.stage(Some(stage));
    }

    fn check_access(&self) -> Result<(), Refusal> {
        require_batch_connection(self.outage)?;
        if let Some(reason) = *lock(self.denied) {
            return Err(reason);
        }
        let account = self.job.account;
        self.journal.ask(move |keeper, _, _| access(keeper, account)?.check())
    }

    fn checkpoint(&self, checkpoint: bulk::PreparedCheckpoint) -> Result<(), Refusal> {
        let close = *lock(self.denied);
        self.publish(Some(taken_up::as_kept(checkpoint.saved)?), checkpoint.lines, close, true)?;
        // A request that waited for just these releases' artist can go next.
        self.journal.service.wake.notify_one();
        Ok(())
    }

    fn protected_releases(&self, artist: &str) -> Result<HashSet<String>, Refusal> {
        let binding = self.journal.binding;
        let artist = artist.to_owned();
        self.journal.ask(move |keeper, _, row| {
            let db = keeper.data().connection();
            let saved_binding = serde_json::to_string(&binding).map_err(|_| Refusal::NotDealtWith)?;
            let restore = sql(keeper.restore())?;
            let mut read = db.prepare(
                "SELECT release FROM requests_owners
                 WHERE binding = ?1 AND CASE WHEN length(metadata) > 0
                   THEN json_extract(CAST(metadata AS TEXT), '$.artist_id') = ?2 ELSE 0 END
                 UNION
                 SELECT json_extract(lines.progress, '$.progress.album.offer')
                 FROM requests_jobs jobs JOIN requests_lines lines ON jobs.id = lines.job
                 WHERE jobs.restore = ?3 AND jobs.stage < ?4 AND jobs.id <> ?5
                   AND json_extract(CAST(jobs.work AS TEXT), '$.binding') = ?6
                   AND json_extract(lines.progress, '$.progress.state') = 'asked'
                   AND json_extract(lines.progress, '$.offer.artist_id') = ?2",
            ).map_err(sql_error)?;
            let releases = read.query_map(params![binding.as_slice(), artist, restore, FINISHED, row, saved_binding],
                |record| record.get::<_, String>(0)).map_err(sql_error)?;
            releases.collect::<Result<_, _>>().map_err(sql_error)
        })
    }
}

enum LineEnding {
    Confirmed { album: BatchAlbum, ask: RecordedAsk },
    Progress(BatchLineProgress),
    Failed(Refusal),
}

fn checkpoint_batch(
    keeper: &mut Keeper, now: u64, row: i64, binding: [u8; 32], account: AccountId,
    saved: Option<Vec<u8>>, changes: Vec<(u16, LineEnding)>, gate_fresh: bool, close: Option<Refusal>,
) -> Result<(), Refusal> {
    let fresh_denied = if gate_fresh && changes.iter().any(|(_, e)| matches!(e, LineEnding::Confirmed { ask, .. } if !ask.placed)) {
        close.or_else(|| check_job_actor(keeper, account.get(), 0, true, now).err())
    } else {
        None
    };
    let checkpointing = saved.is_some();
    let mut updates = Vec::new();
    let mut asked = HashMap::new();
    let mut further = false;
    for (index, ending) in changes {
        let mut line = saved_line(keeper.data().connection(), row, index)?;
        // A confirmed line and its ownership were committed together. Never
        // recreate that ask after another job has removed the release.
        if line.confirmed_placement.is_some() {
            continue;
        }
        match ending {
            LineEnding::Confirmed { ask, .. } if !ask.placed && fresh_denied.is_some() => {
                line.progress = Some(BatchLineProgress::Failed { reason: fresh_denied.unwrap(), album: line.offer.as_ref().map(batch_album) });
            }
            LineEnding::Confirmed { album, ask } => {
                line.progress = Some(BatchLineProgress::Done { album });
                line.confirmed_placement = Some(ask.placed);
                asked.entry(ask.asked.release.clone()).or_insert(ask);
            }
            LineEnding::Progress(_) if matches!(line.progress, Some(BatchLineProgress::Failed { .. })) => continue,
            LineEnding::Progress(progress) => {
                // The import got further, as when a line ends: each takes this step once.
                further |= matches!(progress, BatchLineProgress::Asked { .. }) && !matches!(line.progress, Some(BatchLineProgress::Asked { .. }));
                line.progress = Some(progress);
            }
            LineEnding::Failed(_) if matches!(line.progress, Some(BatchLineProgress::NotFound | BatchLineProgress::Failed { .. })) => continue,
            LineEnding::Failed(reason) => {
                line.progress = Some(BatchLineProgress::Failed { reason, album: line.offer.as_ref().map(batch_album) });
            }
        }
        further |= line_ended(line.progress.as_ref());
        updates.push((index, serde_json::to_string(&line).map_err(|_| Refusal::NotDealtWith)?));
    }
    let work = if saved.is_some() || further {
        let mut plan = read_work(keeper.data().connection(), row)?;
        if let Some(saved) = saved { plan.prepared_batch = Some(saved); }
        if further { plan.returns = 0; }
        Some(encode(&plan)?)
    } else { None };
    if work.is_some() || !updates.is_empty() {
        let at = keeper.clock(now).effective();
        keeper.write_data(now, |tx| {
            if let Some(work) = &work {
                tx.execute("UPDATE requests_jobs SET work = ?1 WHERE id = ?2", params![work, row])?;
            }
            for (index, text) in &updates {
                keep_line(tx, row, *index, text)?;
            }
            for ask in asked.values() {
                keep_owner(tx, &binding, account, ask, at)?;
            }
            Ok(((), true))
        }).map_err(|_| Refusal::NotDealtWith)?;
    }
    fresh_denied.filter(|_| checkpointing).map_or(Ok(()), Err)
}

fn confirmed_placement(
    lidarr: &Lidarr, offer: &Offer, placement: Option<&AlbumPlacement>,
) -> Result<PlacementRecovery, Refusal> {
    listed_placement(lidarr, offer, placement).map(|(placement, _)| placement)
}

/// The same, with the album as Lidarr lists it.
fn listed_placement(
    lidarr: &Lidarr, offer: &Offer, placement: Option<&AlbumPlacement>,
) -> Result<(PlacementRecovery, Option<lidarr::Listed>), Refusal> {
    let Some((number, _)) = lidarr_result(lidarr.known_artist(&offer.artist_id), Some(offer))? else {
        return Ok((PlacementRecovery::Unconfirmed, None));
    };
    let listed = lidarr_result(lidarr.listed(number), Some(offer))?;
    let placement = placement_in(offer, number, &listed, placement)?;
    Ok((placement, listed.into_iter().find(|row| row.album == offer.album)))
}

fn placement_in(
    offer: &Offer, number: i64, listed: &[lidarr::Listed], placement: Option<&AlbumPlacement>,
) -> Result<PlacementRecovery, Refusal> {
    let artist = MusicBrainzId::new(&offer.artist_id).ok_or(Refusal::LidarrUnrecognized)?;
    let Some(id) = LidarrNumber::new(number) else { return Ok(PlacementRecovery::Unconfirmed) };
    Ok(wire::batch_effect_confirmed(offer, &wire::ArtistTarget { id, artist }, Some(number), listed, placement))
}

fn require_batch_connection(outage: &AtomicBool) -> Result<(), Refusal> {
    if outage.load(Ordering::Relaxed) { Err(Refusal::LidarrUnavailable) } else { Ok(()) }
}

fn prepare_line(
    journal: &Journal, lidarr: &Lidarr, index: u16, line: &BatchLine, singles: bool, outage: &AtomicBool,
) -> Result<Option<bulk::Want>, Refusal> {
    let mut saved = journal.ask(move |keeper, _, row| saved_line(keeper.data().connection(), row, index))?;
    let mut updated = false;
    if saved.progress.is_none() {
        updated = true;
        saved.progress = Some(match find_line(lidarr, line, singles) {
            Ok(Some(view)) => {
                let album = batch_album(&view);
                saved.offer = Some(view);
                BatchLineProgress::Found { album }
            }
            Ok(None) => BatchLineProgress::NeedsResolution,
            Err(reason) => BatchLineProgress::Failed { reason, album: None },
        });
    }
    require_batch_connection(outage)?;
    if matches!(saved.progress, Some(BatchLineProgress::NeedsResolution)) {
        if let Some(resolution) = &mut saved.resolution {
            let selected = if resolution.lookup_started {
                Err(Refusal::NotDealtWith)
            } else if let Some(release) = resolution.release.clone() {
                resolution.lookup_started = true;
                let started = encode(&saved)?;
                journal.ask(move |keeper, now, row| save_line(keeper, now, row, index, &decode(&started)?))?;
                let search = format!("lidarr:{}", release.as_str());
                lidarr_result(lidarr.find_any(&search), None)
                    .map(|found| wire::batch_fallback_offer(&release, singles, &found).cloned())
            } else {
                Ok(None)
            };
            if outage.load(Ordering::Relaxed) {
                // This is a read of the recorded device answer. It can be retried
                // after an outage without redoing the device's resolution.
                if let Some(resolution) = &mut saved.resolution {
                    resolution.lookup_started = false;
                }
                journal.ask(move |keeper, now, row| save_line(keeper, now, row, index, &saved))?;
                return Err(Refusal::LidarrUnavailable);
            }
            saved.progress = Some(match selected {
                Ok(found) => {
                    saved.offer = lidarr_items::<AlbumView, _>(found).pop().filter(|view| view.artist_id.is_some());
                    match &saved.offer {
                        Some(view) => BatchLineProgress::Found { album: batch_album(view) },
                        None => BatchLineProgress::NotFound,
                    }
                }
                Err(reason) => BatchLineProgress::Failed { reason, album: None },
            });
            updated = true;
        }
    }
    let want = match &saved.progress {
        Some(BatchLineProgress::Found { .. }) => Some(bulk::Want {
            artist: line.artist.clone(), album: line.album.clone(), songs: vec![line.song.clone()],
            state: bulk::State::Found, offer: saved.offer.clone().map(Offer::from), ..Default::default()
        }),
        Some(BatchLineProgress::NotFound) => Some(bulk::Want { state: bulk::State::Unknown, ..Default::default() }),
        Some(BatchLineProgress::Failed { reason, .. }) => Some(bulk::Want {
            state: bulk::State::Failed, reason: reason.sentence(None).to_string(), ..Default::default()
        }),
        _ => None,
    };
    if updated {
        journal.ask(move |keeper, now, row| {
            if matches!(saved.progress, Some(BatchLineProgress::NeedsResolution)) && saved.awaiting_ms.is_none() {
                saved.awaiting_ms = Some(keeper.clock(now).effective());
            }
            save_line(keeper, now, row, index, &saved)
        })?;
    }
    Ok(want)
}

fn batch_album(view: &AlbumView) -> BatchAlbum {
    BatchAlbum { offer: view.album.clone(), title: view.title.clone(), artist: view.artist.clone() }
}

// Name-based lookup ends at Lidarr. An unresolved line asks the original
// device for its MusicBrainz lookup and stores that answer before using it.
fn find_line(lidarr: &Lidarr, line: &BatchLine, singles: bool) -> Result<Option<AlbumView>, Refusal> {
    if line.album.is_empty() {
        return Ok(None);
    }
    let find = |name: &str| {
        lidarr_result(lidarr.find_any(&format!("{name} {}", line.artist)), None)
            .map(|found| bulk::choose(&found, &line.artist, &line.album, singles))
    };
    let mut found = find(&line.album)?;
    let bare = nexus_core::text::undecorated(&line.album);
    if found.is_none() && bare != line.album.trim() {
        found = find(&bare)?;
    }
    Ok(lidarr_items::<AlbumView, _>(found).pop().filter(|view| view.artist_id.is_some()))
}

// Preserve the core batch's own work checkpoints and mirror every temporary
// artist setting to the same recovery journal used by single jobs.
struct BatchUpstream<'a> {
    lidarr: &'a Lidarr,
    journal: &'a Journal,
    batch: &'a bulk::Job,
    denied: &'a Mutex<Option<Refusal>>,
    outage: &'a Arc<AtomicBool>,
    search: &'a (dyn Fn(SearchFor) -> bool + Sync),
}

impl BatchUpstream<'_> {
    fn after_write<T>(&self, result: T) -> T {
        if lock(self.denied).is_some() {
            self.batch.stop();
        }
        result
    }

    fn recovery<'a>(&self, offer: &Offer, batch: &'a dyn lidarr::WayBack) -> BatchWayBack<'a> {
        BatchWayBack {
            batch,
            journal: Journal {
                artist: MusicBrainzId::new(&offer.artist_id),
                ..self.journal.clone()
            },
        }
    }
}

struct BatchWayBack<'a> {
    batch: &'a dyn lidarr::WayBack,
    journal: Journal,
}

impl lidarr::WayBack for BatchWayBack<'_> {
    fn turn(&self) -> Box<dyn lidarr::Turn + '_> {
        self.batch.turn()
    }

    fn keep(&self, address: &str, artist: i64, before: &str) -> Result<bool, String> {
        let artist_id = self.journal.artist.as_ref().ok_or("Couldn't keep the way back.")?;
        self.keep_for_artist(address, artist, before, artist_id.as_str())
    }

    fn keep_for_artist(&self, address: &str, artist: i64, before: &str, artist_id: &str) -> Result<bool, String> {
        if self.journal.artist.as_ref().is_none_or(|known| known.as_str() != artist_id) {
            return Err("Couldn't keep the way back.".into());
        }
        let mut left = self.journal.left_for(artist, artist_id).map_err(|_| "Couldn't keep the way back.")?;
        // It isn't off any more: someone has chosen another since, and theirs is put back.
        if let Some(old) = left.take_if(|old| before != "none" && before != old) {
            self.journal.cross_off(artist, old).map_err(|_| "Couldn't keep the way back.")?;
        }
        if !self.batch.keep_for_artist(address, artist, left.as_deref().unwrap_or(before), artist_id)? {
            return Ok(false);
        }
        if left.is_some() {
            self.journal.in_hand(artist);
            return Ok(true);
        }
        if let Err(reason) = self.journal.keep(address, artist, before) {
            self.batch.put_back(address, artist, before);
            return Err(reason);
        }
        Ok(true)
    }

    fn before_request_album(&self, placement: &AlbumPlacement) -> Result<(), String> {
        self.batch.before_request_album(placement)
    }

    fn put_back(&self, address: &str, artist: i64, before: &str) {
        self.journal.put_back(address, artist, before);
        self.batch.put_back(address, artist, before);
    }
}

impl lidarr::RequestLidarr for BatchUpstream<'_> {
    fn find_releases(&self, term: &str) -> Result<(Vec<Offer>, Vec<lidarr::Single>), String> {
        self.lidarr.find_releases(term)
    }

    fn find_any(&self, term: &str) -> Result<Vec<Offer>, String> {
        self.lidarr.find_any(term)
    }

    fn find_artists(&self, term: &str) -> Result<Vec<lidarr::ArtistOffer>, String> {
        self.lidarr.find_artists(term)
    }

    fn tracked(&self) -> Result<HashSet<String>, String> {
        self.lidarr.tracked()
    }

    fn known_artist(&self, artist: &str) -> Result<Option<(i64, String)>, String> {
        self.lidarr.known_artist(artist)
    }

    fn albums_of(&self, artist: i64, name: &str) -> Result<Vec<(Offer, bool)>, String> {
        self.lidarr.albums_of(artist, name)
    }

    fn releases_of(&self, artist: i64, name: &str) -> Result<Vec<(Offer, bool)>, String> {
        self.lidarr.releases_of(artist, name)
    }

    fn add_artist(&self, artist: &str, name: &str, way_back: &dyn lidarr::WayBack) -> Result<usize, String> {
        self.after_write(lidarr::RequestLidarr::add_artist(self.lidarr, artist, name, way_back))
    }

    fn request(&self, wanted: &Offer, way_back: &dyn lidarr::WayBack) -> Result<(), String> {
        self.request_placement(wanted, way_back).map(drop)
    }

    fn request_placement(&self, wanted: &Offer, way_back: &dyn lidarr::WayBack) -> Result<bool, String> {
        self.after_write(self.lidarr.request_placement(wanted, &self.recovery(wanted, way_back)))
    }

    fn pending(&self) -> Result<Vec<lidarr::Pending>, String> {
        self.lidarr.pending()
    }

    fn cancel(&self, id: i64) -> Result<(), String> {
        self.after_write(self.lidarr.cancel(id))
    }
}

impl lidarr::BulkLidarr for BatchUpstream<'_> {
    fn pause(&self, wait: Duration) -> Result<(), String> {
        if let Some(reason) = *lock(self.denied) {
            return Err(reason.sentence(None).to_string());
        }
        self.lidarr.pause(wait)
    }

    fn address(&self) -> &str {
        self.lidarr.address()
    }

    fn way_back_address(&self) -> String {
        self.lidarr.way_back_address()
    }

    fn artist_numbers(&self) -> Result<HashMap<String, i64>, String> {
        self.lidarr.artist_numbers()
    }

    fn artists_watched(&self) -> Result<(HashMap<String, i64>, HashSet<i64>), String> {
        self.lidarr.artists_watched()
    }

    fn listed(&self, artist: i64) -> Result<Vec<lidarr::Listed>, String> {
        self.lidarr.listed(artist)
    }

    fn busy(&self, artists: &HashSet<i64>) -> Result<(HashSet<i64>, u64), String> {
        self.lidarr.busy(artists)
    }

    fn busy_with(&self, artists: &HashSet<i64>) -> Result<HashSet<i64>, String> {
        self.lidarr.busy_with(artists)
    }

    /// If that can't be told, the import goes back in line, as if Lidarr hadn't answered at
    /// all: its albums are neither marked blindly nor have they failed.
    fn mark_at_risk(&self, artist: i64) -> Result<bool, String> {
        self.lidarr.mark_at_risk(artist).inspect_err(|_| self.outage.store(true, Ordering::Relaxed))
    }

    fn start_listing_singles_kept(
        &self, artist: i64, wanted: &Offer, way_back: &dyn lidarr::WayBack,
    ) -> Result<Option<(String, bool)>, String> {
        self.after_write(self.lidarr.start_listing_singles_kept(artist, wanted, &self.recovery(wanted, way_back)))
    }

    fn want(&self, artist: i64, albums: &[i64]) -> Result<(), String> {
        self.after_write(self.lidarr.want(artist, albums))
    }

    fn want_before(&self, artist: i64, albums: &[i64], watched: bool, before: &dyn Fn() -> Result<(), String>) -> Result<(), String> {
        let marking = std::cell::Cell::new(false);
        let mut result = self.lidarr.want_before(artist, albums, watched, || {
            before()?;
            marking.set(true);
            Ok(())
        });
        // Marked, and the search refused: it is started now, or Lidarr is asked again later.
        // Core would find the album marked the next time, and leave it at that.
        if result.is_err() && marking.get() && lock(self.denied).is_none()
            && self.lidarr.listed(artist).is_ok_and(|listed| albums.iter().all(|&album| listed.iter().any(|now| now.id == album && now.wanted)))
            && (self.search)(SearchFor::Albums(albums.to_vec()))
        {
            result = Ok(());
        }
        self.after_write(result)
    }

    fn setup(&self) -> Result<lidarr::Setup, String> {
        self.lidarr.setup()
    }

    fn add_wanting(&self, setup: &mut lidarr::Setup, wanted: &[Offer]) -> Result<i64, String> {
        self.after_write(self.lidarr.add_wanting(setup, wanted))
    }

    fn add_wanting_before(
        &self, setup: &mut lidarr::Setup, wanted: &[Offer], before: &dyn Fn() -> Result<(), String>,
    ) -> Result<i64, String> {
        self.after_write(self.lidarr.add_wanting_before(setup, wanted, before))
    }

    fn unwant(&self, albums: &[i64]) -> Result<(), String> {
        self.after_write(self.lidarr.unwant(albums))
    }

    fn set_new_releases(&self, artist: i64, setting: &str) -> Result<(), String> {
        self.after_write(self.journal.restore_saved_artist(self.lidarr, artist, setting, Some(self.outage.clone())))
            .map_err(|reason| reason.sentence(None).to_string())
    }
}

struct BatchDesk {
    journal: Journal,
    singles: bool,
    outage: Arc<AtomicBool>,
}

impl bulk::Desk for BatchDesk {
    fn keep(&self, batch: Option<Vec<u8>>, _: bool) {
        if let Some(batch) = batch {
            let _ = self.keep_checked(batch);
        }
    }

    fn keep_checked(&self, batch: Vec<u8>) -> bool {
        if self.outage.load(Ordering::Relaxed) { return false; }
        let Ok(batch) = taken_up::as_kept(batch) else { return false };
        self.journal.ask(move |keeper, now, row| {
            update_work(keeper, now, row, |plan| plan.prepared_batch = Some(batch))
        }).is_ok()
    }

    fn now(&self) -> i64 {
        seconds((self.journal.service.accounts.clock)())
    }

    fn singles(&self) -> bool {
        self.singles
    }
}

fn read_work(db: &Connection, row: i64) -> Result<Plan, Refusal> {
    let saved: Vec<u8> = db.query_row("SELECT work FROM requests_jobs WHERE id = ?1", [row], |record| record.get(0))
        .map_err(sql_error)?;
    decode(&saved)
}

fn update_work(
    keeper: &mut Keeper, now: u64, row: i64, change: impl FnOnce(&mut Plan),
) -> Result<(), Refusal> {
    let mut plan = read_work(keeper.data().connection(), row)?;
    change(&mut plan);
    let work = encode(&plan)?;
    keeper.write_data(now, |tx| {
        tx.execute("UPDATE requests_jobs SET work = ?1 WHERE id = ?2", params![work, row])
            .map(|count| ((), count != 0))
    }).map_err(|_| Refusal::NotDealtWith)
}

fn remember_health(cache: &Mutex<Option<Health>>, credential: &Credential, reachable: bool) {
    let mut current = lock(cache);
    if current.as_ref().is_none_or(|previous| (previous.restore, previous.revision) <= (credential.restore, credential.revision)) {
        *current = Some(Health { restore: credential.restore, revision: credential.revision, stamp: credential.check_stamp, reachable });
    }
}

fn credential(keeper: &mut Keeper, endpoint: &Endpoint) -> Result<Option<Credential>, Refusal> {
    let saved = keeper.lidarr(Some(&endpoint.address)).map_err(|_| Refusal::NotDealtWith)?;
    if !saved.has_saved_key {
        return Ok(None);
    }
    let (Some(binding), Some(sealed)) = (saved.binding, saved.sealed) else {
        return Err(Refusal::LidarrNotSetUp);
    };
    let sealing = admin::LidarrSealingKey::new(keeper.seal_key());
    let key = sealing.open(&binding, &sealed).ok_or(Refusal::LidarrNotSetUp)?;
    Ok(Some(Credential { restore: keeper.restore(), revision: binding.revision, key, check_stamp: sealed.check_stamp() }))
}

fn admin_reply<T: admin::ResultBody>(answer: Result<T, admin::Refusal>) -> Response<Body> {
    let reply = match answer {
        Ok(result) => admin::Reply::Done(result),
        Err(why) => admin::Reply::Refused(why),
    };
    match admin::encode(&reply) {
        Ok(body) => events::respond(crate::accounts::session::Answer { status: reply.status(), body }),
        Err(_) => events::respond(crate::accounts::music::refused(admin::Refusal::NotDealtWith)),
    }
}

fn admin_denied() -> admin::Refusal {
    admin::Refusal::NotAllowed(admin::Denial::Denied)
}

fn admin_input<T, E>(
    service: &Requests, caller: Option<Extension<Caller>>, headers: &HeaderMap, body: Bytes,
    read: impl FnOnce(&[u8]) -> Result<T, E>, head: impl FnOnce(&T) -> &RequestHead,
) -> Result<(T, Ingress), admin::Refusal> {
    use zeroize::Zeroize;
    let request = crate::admin::browser_origin_allowed(headers, service.origin.as_deref())
        .then(|| read(&body));
    if let Ok(mut unique) = body.try_into_mut() {
        unique.as_mut().zeroize();
    }
    let request = request.ok_or_else(admin_denied)?.map_err(|_| admin::Refusal::Malformed)?;
    let ingress = service.admitted(headers, caller, head(&request)).map_err(admin_from_account)?;
    Ok((request, ingress))
}

fn admin_target(keeper: &mut Keeper, actor: &Account, target: AccountId) -> Result<Option<Account>, admin::Refusal> {
    if actor.state().id == target {
        return Ok(None);
    }
    if !rows::account_exists(keeper.data().connection(), target.get()).map_err(|_| admin::Refusal::NotDealtWith)? {
        return Err(admin::Refusal::NotAllowed(admin::Denial::NoSuchAccount));
    }
    keeper.load(target.get()).map(Some).map_err(|_| admin::Refusal::NotDealtWith)
}

fn current_lidarr(
    keeper: &mut Keeper, address: Option<&admin::InternalAddress>,
) -> Result<admin::LidarrBinding, admin::Refusal> {
    keeper.lidarr(address).map_err(|_| admin::Refusal::NotDealtWith)?.binding
        .ok_or(admin::Refusal::NotAllowed(admin::Denial::Conflict))
}

async fn set_requests_enabled(
    State(service): State<Arc<Requests>>,
    caller: Option<Extension<Caller>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response<Body> {
    let (request, ingress) = match admin_input(&service, caller, &headers, body, admin::read::<admin::SetRequestsEnabled>, |ask| &ask.head) {
        Ok(input) => input,
        Err(why) => return admin_reply::<admin::Applied>(Err(why)),
    };
    let clock = service.accounts.clock.clone();
    let finished = service.accounts.desk.ask(move |keeper| {
        let now = clock();
        let (device, mut actor) = admin_actor(keeper, &request.head, &ingress, now)?;
        let account = request.change.account;
        let mut target = admin_target(keeper, &actor, account)?;
        let current = keeper.requests_switch(account.get()).map_err(|_| admin::Refusal::NotDealtWith)?;
        let grant = GrantUse { request_id: request.request_id, secret: &request.grant };
        let bearer = Bearer { device, hash: &ingress.hash, grant: Some(grant) };
        actor.request(request.head.restore, keeper.clock(now), |turn| {
            turn.set_requests_enabled(bearer, account, request.change.enabled, current.revision, target.as_mut())
        }).apply(|effects| keeper.persist(effects, &[], now))
            .map_err(|_| admin::Refusal::NotDealtWith)?
            .map_err(admin_said)?;
        Ok(admin::Applied {})
    }).await.unwrap_or(Err(admin::Refusal::Busy { retry_after_seconds: account::Wait::new(1) }));
    admin_reply(finished)
}

fn admin_actor(keeper: &mut Keeper, head: &RequestHead, ingress: &Ingress, now: u64) -> Result<(DeviceId, Account), admin::Refusal> {
    admin_actor_as(keeper, head, ingress, now, false)
}

fn admin_actor_as(
    keeper: &mut Keeper, head: &RequestHead, ingress: &Ingress, now: u64, passive: bool,
) -> Result<(DeviceId, Account), admin::Refusal> {
    let (_, device, mut actor, kind) = if passive {
        // Access::Read in authenticated would already renew the session.
        let (number, device, actor) = events::signed_in(keeper, head, &ingress.hash).map_err(admin_from_account)?;
        (number, device, actor, SessionKind::AdminPage)
    } else {
        events::authenticated(keeper, head, &ingress.hash, Access::Read, now).map_err(admin_from_account)?
    };
    ingress.check(&actor, device, kind).map_err(admin_from_account)?;
    actor.request(head.restore, keeper.clock(now), |turn| {
        let bearer = Bearer { device, hash: &ingress.hash, grant: None };
        if passive { turn.admin_peek(bearer) } else { turn.admin_read(bearer) }
    }).apply(|effects| keeper.persist(effects, &[], now))
        .map_err(|_| admin::Refusal::NotDealtWith)?
        .map_err(admin_said)?;
    Ok((device, actor))
}

fn admin_from_account(why: account::Refusal) -> admin::Refusal {
    match why {
        account::Refusal::Malformed => admin::Refusal::Malformed,
        account::Refusal::NotSignedIn(reason) => admin::Refusal::NotSignedIn(reason),
        account::Refusal::NotAllowed(_) => admin_denied(),
        account::Refusal::Busy { retry_after_seconds } => admin::Refusal::Busy { retry_after_seconds },
        account::Refusal::TooManyTries(wait) => admin::Refusal::TooManyTries(wait),
        account::Refusal::NotDealtWith => admin::Refusal::NotDealtWith,
    }
}

fn admin_said(why: Denied) -> admin::Refusal {
    match why {
        Denied::NotSignedIn => admin::Refusal::NotSignedIn(NotSignedIn::SessionEnded),
        Denied::StartAgain => admin::Refusal::NotSignedIn(NotSignedIn::DataPutBack),
        Denied::WrongPurpose => admin::Refusal::NotAllowed(admin::Denial::Conflict),
        Denied::LeaveRequired => admin::Refusal::NotAllowed(admin::Denial::GrantRequired),
        Denied::WrongPassword => admin::Refusal::NotAllowed(admin::Denial::WrongPassword),
        Denied::Time => admin::Refusal::Busy { retry_after_seconds: account::Wait::new(1) },
        Denied::Exhausted | Denied::ReusedSession | Denied::DeviceInUse => admin::Refusal::NotDealtWith,
        Denied::AdminRequired | Denied::AccountOff | Denied::HistoryHeld => admin_denied(),
    }
}

async fn get_lidarr(
    State(service): State<Arc<Requests>>,
    caller: Option<Extension<Caller>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response<Body> {
    let (request, ingress) = match admin_input(&service, caller, &headers, body, admin::read::<admin::GetLidarrSetting>, |ask| &ask.head) {
        Ok(input) => input,
        Err(why) => return admin_reply::<admin::LidarrSetting>(Err(why)),
    };
    let passive = crate::admin::is_passive(&headers);
    let clock = service.accounts.clock.clone();
    let endpoint = service.endpoint.clone();
    let address = service.accounts.lidarr.clone();
    let configured = service.accounts.desk.ask(move |keeper| {
        admin_actor_as(keeper, &request.head, &ingress, clock(), passive)?;
        let (configured, checked) = match endpoint.as_ref().map(|endpoint| credential(keeper, endpoint)) {
            Some(Ok(Some(key))) => {
                let checked = keeper.data().lidarr_checked(&key.check_stamp).map_err(|_| admin::Refusal::NotDealtWith)?;
                (true, checked)
            }
            // Use the existing unchecked setting so the page asks for the key again.
            Some(Err(Refusal::LidarrNotSetUp)) => (true, false),
            Some(Err(_)) => return Err(admin::Refusal::NotDealtWith),
            None | Some(Ok(None)) => (false, false),
        };
        Ok(admin::LidarrSetting { address, configured, checked })
    }).await.unwrap_or(Err(admin::Refusal::Busy { retry_after_seconds: account::Wait::new(1) }));
    admin_reply(configured)
}

async fn set_lidarr(
    State(service): State<Arc<Requests>>,
    caller: Option<Extension<Caller>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response<Body> {
    let finished = async {
        let (request, ingress) = admin_input(&service, caller, &headers, body, admin::read::<admin::SetLidarr>, |ask| &ask.head)?;
        save_lidarr_key(&service, request, ingress).await
    }.await;
    if finished.is_ok() {
        service.wake.notify_one();
    }
    admin_reply(finished)
}

async fn save_lidarr_key(
    service: &Requests, request: admin::SetLidarr, ingress: Ingress,
) -> Result<admin::LidarrKeySaved, admin::Refusal> {
    let endpoint = service.endpoint.as_ref().ok_or(admin::Refusal::NotAllowed(admin::Denial::Conflict))?;
    let place = Place::upstream(service.rooms.clone(), ingress.caller.account.get()).ok_or_else(admin_busy)?;
    let address = endpoint.address.clone();
    let clock = service.accounts.clock.clone();
    let (authorized, request, ingress) = service.accounts.desk.ask(move |keeper| {
        let now = clock();
        let (device, mut actor) = admin_actor(keeper, &request.head, &ingress, now)?;
        let binding = current_lidarr(keeper, Some(&address))?;
        let grant = GrantUse { request_id: request.request_id, secret: &request.grant };
        let bearer = Bearer { device, hash: &ingress.hash, grant: Some(grant) };
        let authorized = actor.request(request.head.restore, keeper.clock(now), |mut turn| {
            turn.authorize_lidarr(bearer, &binding, &request.change.key)
        }).apply(|effects| keeper.persist(effects, &[], now))
            .map_err(|_| admin::Refusal::NotDealtWith)?
            .map_err(admin_said)?;
        Ok((authorized, request, ingress))
    }).await.map_err(|_| admin_busy())??;

    let lidarr = endpoint.lidarr(Handle::current(), request.change.key.expose(), None);
    let checked = tokio::task::spawn_blocking(move || {
        let _place = place;
        lidarr_result(lidarr.version(), None)
    }).await.map_err(|_| admin::Refusal::NotDealtWith)?;
    let check = match checked {
        Ok(_) => admin::LidarrKeyCheck::Works,
        Err(Refusal::LidarrKeyRefused) => return Err(admin::Refusal::NotAllowed(admin::Denial::LidarrLoginRefused)),
        Err(_) => admin::LidarrKeyCheck::Unreachable,
    };

    let clock = service.accounts.clock.clone();
    let endpoint = endpoint.clone();
    let health = service.health.clone();
    service.accounts.desk.ask(move |keeper| {
        let now = clock();
        let (device, mut actor) = admin_actor(keeper, &request.head, &ingress, now)?;
        let binding = current_lidarr(keeper, Some(&endpoint.address))?;
        let sealing = admin::LidarrSealingKey::new(keeper.seal_key());
        let nonce = random::<{ admin::LIDARR_NONCE_BYTES }>().ok_or(admin::Refusal::NotDealtWith)?;
        let grant = GrantUse { request_id: request.request_id, secret: &request.grant };
        let bearer = Bearer { device, hash: &ingress.hash, grant: Some(grant) };
        actor.request(request.head.restore, keeper.clock(now), |turn| {
            turn.install_lidarr(bearer, authorized, &binding, &request.change.key, check, &sealing, *nonce)
        }).apply(|effects| keeper.persist(effects, &[], now))
            .map_err(|_| admin::Refusal::NotDealtWith)?
            .map_err(admin_said)?;
        if let Ok(Some(key)) = credential(keeper, &endpoint) {
            remember_health(&health, &key, check == admin::LidarrKeyCheck::Works);
        }
        Ok(admin::LidarrKeySaved { check })
    }).await.map_err(|_| admin_busy())?
}

fn admin_busy() -> admin::Refusal {
    admin::Refusal::Busy { retry_after_seconds: account::Wait::new(1) }
}

async fn attribution(
    State(service): State<Arc<Requests>>,
    caller: Option<Extension<Caller>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response<Body> {
    let finished = async {
        let (request, ingress) = admin_input(&service, caller, &headers, body, wire::read_attribution, |ask| &ask.head)?;
        read_attributed(&service, request, ingress, crate::admin::is_passive(&headers)).await
    }.await;
    let reply = match finished {
        Ok(page) => admin::Reply::Done(page),
        Err(why) => admin::Reply::Refused(why),
    };
    match wire::write_attribution_reply(&reply) {
        Ok(body) => events::respond(crate::accounts::session::Answer { status: reply.status(), body }),
        Err(_) => admin_reply::<AttributionPage>(Err(admin::Refusal::NotDealtWith)),
    }
}

async fn read_attributed(
    service: &Arc<Requests>, request: wire::AttributionRead, ingress: Ingress, passive: bool,
) -> Result<AttributionPage, admin::Refusal> {
    let account = ingress.caller.account;
    let session = ingress.caller.session;
    let clock = service.accounts.clock.clone();
    let state = service.clone();
    if let Some(after) = request.after {
        return service.accounts.desk.ask(move |keeper| {
            admin_actor_as(keeper, &request.head, &ingress, clock(), passive)?;
            lock(&state.books).attribution_next(session, after).map_err(|why| match why {
                Refusal::SearchAgain => admin::Refusal::NotAllowed(admin::Denial::Conflict),
                _ => admin::Refusal::NotDealtWith,
            })
        }).await.map_err(|_| admin_busy())?;
    }

    let (mut rows, key, request, ingress) = service.accounts.desk.ask(move |keeper| {
        admin_actor_as(keeper, &request.head, &ingress, clock(), passive)?;
        let (rows, key) = if let Some(endpoint) = &state.endpoint {
            let rows = attributed_requests(keeper.data().connection(), &binding(endpoint))
                .map_err(|_| admin::Refusal::NotDealtWith)?;
            let key = match credential(keeper, endpoint) {
                Ok(key) => key,
                Err(Refusal::LidarrNotSetUp) => None,
                Err(_) => return Err(admin::Refusal::NotDealtWith),
            };
            (rows, key)
        } else {
            (Vec::new(), None)
        };
        Ok((rows, key, request, ingress))
    }).await.map_err(|_| admin_busy())??;

    if !rows.is_empty()
        && let (Some(endpoint), Some(key)) = (&service.endpoint, key)
        && let Some(place) = Place::upstream(service.rooms.clone(), account.get())
    {
        let lidarr = endpoint.lidarr(Handle::current(), key.key.expose(), Some(Instant::now() + UPSTREAM_TIMEOUT));
        rows = tokio::task::spawn_blocking(move || {
            let _place = place;
            mark_arrived(&lidarr, &mut rows);
            rows
        }).await.map_err(|_| admin::Refusal::NotDealtWith)?;
    }

    let clock = service.accounts.clock.clone();
    let state = service.clone();
    service.accounts.desk.ask(move |keeper| {
        admin_actor_as(keeper, &request.head, &ingress, clock(), passive)?;
        lock(&state.books).attribution_first(account, session, rows).map_err(|_| admin::Refusal::NotDealtWith)
    }).await.map_err(|_| admin_busy())?
}

fn mark_arrived(lidarr: &Lidarr, rows: &mut [AttributionRow]) {
    let Ok(arrived) = lidarr.arrived_releases() else { return };
    for row in rows {
        if arrived.get(row.asked.artist_id.as_str()).is_some_and(|releases| releases.contains(row.asked.release.as_str())) {
            row.arrived = Some(true);
        }
    }
}
