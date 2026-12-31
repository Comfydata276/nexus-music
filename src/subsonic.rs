//! A small client for the Subsonic / OpenSubsonic REST API as Aurral speaks it at `/rest`.
//!
//! Every call is blocking; callers run them on the worker pool, never on the UI thread.

use std::collections::HashSet;
use std::fmt;
use std::io::Read;
use std::sync::Arc;
use std::time::Duration;

#[cfg(test)]
use md5::Md5;
use sha2::{Digest, Sha256};
use serde::Deserialize;
use serde::de::DeserializeOwned;

const API_VERSION: &str = "1.16.1";
const CLIENT_NAME: &str = "NexusMusic";

#[derive(Debug, Clone)]
pub enum ApiError {
    /// The server could not be reached at all.
    Network(String),
    /// The server answered, but not with a Subsonic response (wrong URL, proxy page, …).
    NotSubsonic(String),
    /// A gateway reported the music server unavailable in place of a Subsonic answer.
    Gateway(u16),
    /// The request went, and whether it was done isn't known; nor may it be sent again (a play:
    /// `Client::scrobble_at`).
    Lost,
    /// The person's devices together asked for more than the server allows them (429), so this
    /// was not done: nothing goes for that many seconds, and then it does again.
    Busy(u64),
    /// A song that was to go into a playlist is no longer in the library.
    SongGone,
    /// The server is there and has no file for a song: it has gone, or gone under another ID.
    NoFile,
    /// The server understood the request and refused it.
    Server { code: i64, message: String },
}

impl ApiError {
    /// Whether the server turned the sign-in itself away (a wrong or unusable password or
    /// key), as against refusing one request or failing in some other way.
    pub fn sign_in_refused(&self) -> bool {
        matches!(self, ApiError::Server { code, .. } if refuses_sign_in(*code))
    }

    /// C86: the music server didn't accept the sign-in: its answer, or a request not sent since.
    pub fn not_accepted(&self) -> bool {
        self.sign_in_refused() || matches!(self, ApiError::Network(m) if m.contains(REFUSED))
    }
}

/// A wait as it is said: "in a minute", "in 13 minutes".
fn in_minutes(seconds: u64) -> String {
    match seconds.div_ceil(60) {
        0 | 1 => "in a minute".into(),
        minutes => format!("in {minutes} minutes"),
    }
}

/// What is said when a song stops for the server's wait.
pub fn song_waits(seconds: u64) -> String {
    format!("Your music server has been asked for too much at once. The music will carry on {}.", in_minutes(seconds))
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            _ if self.not_accepted() => f.write_str(REFUSED),
            ApiError::Network(m) => write!(f, "Can't reach the server. {m}"),
            ApiError::Lost => write!(f, "The server didn't answer."),
            ApiError::SongGone => write!(f, "One of the songs is no longer in your library."),
            ApiError::NoFile => write!(f, "The server no longer has it."),
            ApiError::Busy(seconds) => write!(f, "Your music server has been asked for too much at once. Try again {}.", in_minutes(*seconds)),
            ApiError::Gateway(status) => write!(f, "Your music server isn't answering (HTTP status {status})."),
            ApiError::NotSubsonic(m) => {
                write!(f, "That address didn't answer like a music server. {m}")
            }
            ApiError::Server { code: 50, .. } => {
                write!(f, "This account isn't allowed to do that.")
            }
            ApiError::Server { code: 70, .. } => write!(f, "The server couldn't find that item."),
            ApiError::Server { message, .. } => write!(f, "The server reported: {message}"),
        }
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

// ---------------------------------------------------------------------------------------------
// Models
// ---------------------------------------------------------------------------------------------

// What the server's answers are read into is the library's (`nexus_core::model`), so that
// whatever is worked out from a song or a playlist is worked out the same by every app.
#[cfg(test)]
pub use nexus_core::model::ReplayGain;
use nexus_core::library::Stamp;
pub use nexus_core::model::{Album, AlbumList, Artist, ArtistInfo, Credit, Found, Genre, LyricLine, Lyrics, Playlist, ScanStatus, ServerInfo, Song};
use nexus_core::model::shifted;

// ---------------------------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------------------------

struct Inner {
    base: String,
    username: String,
    salt: String,
    token: String,
    /// One agent for everything, so API calls, artwork and audio share warm connections.
    /// **Every request it sends is held to the login's gate at the moment its bytes go**
    /// (`Gated`): a refusal recorded while a request waited, a redirect's next hop, a reopened
    /// range: none goes once the login is set aside or Offline mode is on.
    agent: ureq::Agent,
    gate: Arc<Gate>,
}

/// What a login may send: shared by every agent made for it (the connection measurement's
/// included), so that a refusal anywhere stops it everywhere.
struct Gate {
    /// Offline mode: every request fails at once instead of going out.
    offline: std::sync::atomic::AtomicBool,
    /// The music server has refused this sign-in as a wrong name or password (design 6.3,
    /// R10), or the machine set it aside: nothing is sent with it again. A new pair is a new
    /// `Client`.
    refused: std::sync::atomic::AtomicBool,
    /// The login was replaced (another login, another account, signed out): **this client and
    /// every clone of it send nothing more**, checked where each send is granted (W7c item 3).
    retired: std::sync::atomic::AtomicBool,
    /// Core's last check of this login was accepted (`check_login`, C78).
    checked: std::sync::atomic::AtomicBool,
    /// The login's number and the generation it was handed under: what a refusal of it
    /// carries back to the machine (the review's MUST 5).
    handed: std::sync::Mutex<(u64, u64)>,
    /// This gate's own number, higher for each one made (C82): a fresh client for the same
    /// login (core's check accepted it again) has the same number and generation, but not this.
    identity: u64,
    proof: Proof,
    /// The pair, for the process's list of logins proven this run.
    key: [u8; 32],
    /// Until when the server said it does no more for this person (429).
    busy: std::sync::Mutex<Option<std::time::Instant>>,
    /// What this login sent lately.
    sent: std::sync::Mutex<Sent>,
}

/// Aurral does 5,000 calls for a person in 15 minutes, pictures and songs among them, and then
/// refuses everything until those are over: what plays too, on all their devices.
const COUNTED: Duration = Duration::from_secs(15 * 60);
/// At this many calls of its own the app's downloads rest. Every device has the same share, so two
/// that download everything leave 1,000 for what plays: Aurral never says how many are left.
const DOWNLOADS_REST: usize = 2_000;
/// The share after Aurral has refused (429): others use more than was thought.
const REST_ONCE_REFUSED: usize = 1_000;
/// How long that smaller share lasts.
const REFUSED_COUNTS: Duration = Duration::from_secs(2 * 60 * 60);

/// When each request of the last 15 minutes was sent, oldest first.
#[derive(Default)]
struct Sent {
    at: std::collections::VecDeque<std::time::Instant>,
    /// When Aurral last refused one.
    refused: Option<std::time::Instant>,
}

impl Sent {
    fn one(&mut self, now: std::time::Instant) {
        while self.at.front().is_some_and(|at| now.duration_since(*at) >= COUNTED) { self.at.pop_front(); }
        self.at.push_back(now);
    }

    /// How long until fewer of the last 15 minutes' calls are left than the downloads' share, if
    /// there aren't now.
    fn rest(&self, now: std::time::Instant) -> Option<Duration> {
        let refused = self.refused.is_some_and(|at| now.duration_since(at) < REFUSED_COUNTS);
        let share = if refused { REST_ONCE_REFUSED } else { DOWNLOADS_REST };
        let at = self.at.get(self.at.len().checked_sub(share)?)?;
        COUNTED.checked_sub(now.duration_since(*at)).filter(|left| !left.is_zero())
    }
}

/// Until a login has been accepted once this run, **exactly one request is in flight with
/// it**: a short authenticated `ping`, sent by whichever request needs to go first, and
/// every other request waits for what it finds, however long that takes (bounded by the
/// ping's own time-out). Navidrome refuses a name outright after five refusals in twenty
/// seconds, which would shut the person's other devices out too and refuse the renewed
/// login as well (design 6.3). Accepted (a Subsonic "ok"), every waiting request goes, and
/// from then on nothing waits for the rest of the run (`PROVEN`). Refused, they fail unsent.
/// Not answered, they fail unsent too, and the next request asks again. Offline mode or a
/// refusal wakes every waiter at once. A login proven this run never waits again.
#[derive(Default)]
struct Proof {
    state: std::sync::Mutex<ProofState>,
    changed: std::sync::Condvar,
}

#[derive(Default, Clone)]
struct ProofState {
    proven: bool,
    /// A ping is out for it now.
    probing: bool,
    /// Moved by every ping that came back without proving it: what waited for that one goes
    /// unsent, with what it found.
    round: u64,
    found: String,
}

thread_local! {
    /// Whether any byte of a request has left on this thread since this was cleared (only
    /// `scrobble_at` asks). A connection that was never made sends none.
    static LEFT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// How long the ping that proves a login may take.
const PROOF_TIMEOUT: Duration = Duration::from_secs(20);

/// Logins accepted this run: they never wait again (a client made again for one, the
/// measurement's included, starts proven).
static PROVEN: std::sync::Mutex<Vec<[u8; 32]>> = std::sync::Mutex::new(Vec::new());

/// For the tests: every refusal as it is told to the controller (the client, and the number
/// and generation taken with it).
#[cfg(test)]
static TOLD: std::sync::Mutex<Vec<(Client, (u64, u64))>> = std::sync::Mutex::new(Vec::new());

fn pair_key(base: &str, username: &str, salt: &str, token: &str) -> [u8; 32] {
    Sha256::digest(format!("{base}\n{username}\n{salt}\n{token}").as_bytes()).into()
}

/// The agent's connections, each held to its gate: a request whose bytes are about to go is
/// let go only if `allow` says so then.
mod gated {
    use std::sync::Arc;
    use ureq::unversioned::transport::{Buffers, ConnectionDetails, Connector, NextTimeout, Transport};

    pub type Allow = Arc<dyn Fn() -> bool + Send + Sync>;

    pub struct GateConnector(pub Allow);

    impl std::fmt::Debug for GateConnector {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("GateConnector")
        }
    }

    impl Connector<Box<dyn Transport>> for GateConnector {
        type Out = Gated;

        fn connect(&self, _: &ConnectionDetails, chained: Option<Box<dyn Transport>>) -> Result<Option<Gated>, ureq::Error> {
            Ok(chained.map(|inner| Gated { inner, allow: self.0.clone() }))
        }
    }

    pub struct Gated {
        inner: Box<dyn Transport>,
        allow: Allow,
    }

    impl std::fmt::Debug for Gated {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Gated")
        }
    }

    impl Transport for Gated {
        fn buffers(&mut self) -> &mut dyn Buffers {
            self.inner.buffers()
        }

        fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
            if !(self.allow)() {
                return Err(ureq::Error::Io(std::io::Error::other(super::REFUSED)));
            }
            super::LEFT.set(true);
            self.inner.transmit_output(amount, timeout)
        }

        fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
            self.inner.await_input(timeout)
        }

        fn is_open(&mut self) -> bool {
            self.inner.is_open()
        }

        fn is_tls(&self) -> bool {
            self.inner.is_tls()
        }
    }
}

/// A music login's own agent: every request held to `gate`.
fn gated_agent(gate: &Arc<Gate>) -> ureq::Agent {
    use ureq::unversioned::transport::{Connector, DefaultConnector};
    let held = gate.clone();
    let allow: gated::Allow = Arc::new(move || {
        let open = held.open();
        if open { held.sent.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).one(std::time::Instant::now()); }
        open
    });
    ureq::Agent::with_parts(config_following(10, Duration::from_secs(300)), DefaultConnector::new().chain(gated::GateConnector(allow)), dns::CachingResolver::default())
}

impl Gate {
    fn open(&self) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        !self.offline.load(SeqCst) && !self.refused.load(SeqCst) && !self.retired.load(SeqCst)
    }

    fn wake(&self) {
        let _held = self.proof.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        self.proof.changed.notify_all();
    }
}

#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

// How a typed address is tidied, which addresses are tried for it and when plain HTTP
// matters are the library's.
pub use nexus_core::address::normalize_server_url;

/// Longest an API call may take from start to finish. Audio downloads have no such limit.
const API_TIMEOUT: Duration = Duration::from_secs(45);

/// An agent held to no login's gate (the tests' stand-ins; a music login's is `gated_agent`).
#[cfg(test)]
pub(crate) fn make_agent() -> ureq::Agent {
    agent_following(10, Duration::from_secs(300))
}

/// For what is elsewhere on the web (`corehttp::picture`): one kept longer than `idle` isn't used
/// again; it follows no redirects (its caller does that by its own rules); and it never
/// connects to this machine or its network (`dns::PublicResolver`).
pub(crate) fn make_public_agent(idle: Duration) -> ureq::Agent {
    ureq::Agent::with_parts(config_following(0, idle), ureq::unversioned::transport::DefaultConnector::new(), dns::PublicResolver::default())
}

/// For callers that need to see where a redirect points instead of being taken there.
pub(crate) fn make_agent_without_redirects() -> ureq::Agent {
    agent_following(0, Duration::from_secs(300))
}

/// The public agent, through a proxy at `proxy` (as one from the environment would be).
#[cfg(test)]
pub(crate) fn make_public_agent_through(proxy: &str) -> ureq::Agent {
    let config = ureq::Agent::config_builder().proxy(Some(ureq::Proxy::new(proxy).unwrap())).http_status_as_error(false).max_redirects(0).build();
    ureq::Agent::with_parts(config, ureq::unversioned::transport::DefaultConnector::new(), dns::PublicResolver::default())
}

fn agent_following(redirects: u32, idle: Duration) -> ureq::Agent {
    use ureq::unversioned::transport::DefaultConnector;
    ureq::Agent::with_parts(config_following(redirects, idle), DefaultConnector::new(), dns::CachingResolver::default())
}

fn config_following(redirects: u32, idle: Duration) -> ureq::config::Config {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    let tls = TlsConfig::builder()
        .provider(TlsProvider::NativeTls)
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .http_status_as_error(false)
        .max_redirects(redirects)
        .max_redirects_will_error(false)
        .no_delay(true)
        .timeout_connect(Some(Duration::from_secs(8)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        // Setting up a connection is the expensive part of a request, so keep plenty of them
        // open, and for minutes, not seconds: enough for artwork to load many at a time.
        .max_idle_connections(24)
        .max_idle_connections_per_host(24)
        .max_idle_age(idle)
        .user_agent(concat!("NexusMusic/", env!("NEXUS_APP_VERSION")))
        .build()
}

/// Name lookups, remembered.
///
/// A lookup for a home-network name such as `tower` or `tower.local` can take a second or
/// more on Windows, and by default happens for every new connection. This resolver asks once,
/// works out which of the returned addresses actually answers fastest, and reuses that.
mod dns {
    use std::collections::HashMap;
    use std::net::{SocketAddr, TcpStream};
    use std::sync::Mutex;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use ureq::Error;
    use ureq::config::Config;
    use ureq::http::Uri;
    use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
    use ureq::unversioned::transport::NextTimeout;

    const TTL: Duration = Duration::from_secs(600);

    static CACHE: Mutex<Option<HashMap<String, (Instant, Vec<SocketAddr>)>>> = Mutex::new(None);

    /// Forgets remembered addresses, e.g. after a request fails because the server moved.
    pub fn forget() {
        *CACHE.lock().unwrap() = None;
    }

    #[derive(Debug, Default)]
    pub struct CachingResolver {
        inner: DefaultResolver,
    }

    impl Resolver for CachingResolver {
        fn resolve(
            &self,
            uri: &Uri,
            config: &Config,
            timeout: NextTimeout,
        ) -> Result<ResolvedSocketAddrs, Error> {
            self.resolve_keeping(uri, config, timeout, "", |_| true)
        }
    }

    impl CachingResolver {
        /// Looks `uri`'s name up, keeping only the addresses `keep` lets through: left out
        /// before any is probed, and remembered under `kind` (so that one cache never hands
        /// another what it left out).
        fn resolve_keeping(&self, uri: &Uri, config: &Config, timeout: NextTimeout, kind: &str, keep: impl Fn(&SocketAddr) -> bool) -> Result<ResolvedSocketAddrs, Error> {
            let key = match (uri.scheme(), uri.authority()) {
                (Some(scheme), Some(authority)) => DefaultResolver::host_and_port(scheme, authority).map(|key| format!("{kind}{key}")),
                _ => None,
            };
            if let Some(key) = &key {
                let cache = CACHE.lock().unwrap();
                let hit = cache.as_ref().and_then(|map| map.get(key)).filter(|(at, _)| at.elapsed() < TTL);
                if let Some((_, addrs)) = hit {
                    let mut out = self.empty();
                    for addr in addrs {
                        out.push(*addr);
                    }
                    return Ok(out);
                }
            }
            let resolved = self.inner.resolve(uri, config, timeout)?;
            let kept: Vec<SocketAddr> = resolved.iter().copied().filter(|addr| keep(addr)).collect();
            if kept.is_empty() {
                return Err(Error::HostNotFound);
            }
            let ordered = fastest_first(kept);
            let mut out = self.empty();
            for addr in &ordered {
                out.push(*addr);
            }
            if let Some(key) = key {
                CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, (Instant::now(), ordered));
            }
            Ok(out)
        }
    }

    /// The public services' resolver: the same look-ups, with every address on this machine or
    /// its network left out (`far_away`), for every connection the agent makes, redirected or
    /// not. What's judged is what's connected to: there is no second look-up to differ. A name
    /// that leads nowhere else is not found.
    ///
    /// With a proxy (ureq takes one from the environment: `ALL_PROXY`, `HTTPS_PROXY` and the
    /// like), the proxy looks the service's name up, not this; only the proxy's own address
    /// comes here, and it's the person's choice, so it's let through as it is. Then only the
    /// written-address rule (`corehttp::next`) applies to where a redirect leads.
    #[derive(Debug, Default)]
    pub struct PublicResolver {
        inner: CachingResolver,
    }

    impl Resolver for PublicResolver {
        fn resolve(&self, uri: &Uri, config: &Config, timeout: NextTimeout) -> Result<ResolvedSocketAddrs, Error> {
            let the_proxy = config.proxy().is_some_and(|proxy| uri.host() == Some(proxy.host()) && uri.port_u16().unwrap_or(0) == proxy.port());
            if the_proxy {
                return self.inner.resolve(uri, config, timeout);
            }
            // Left out before anything is probed (`fastest_first` connects to each to see which
            // answers first), and remembered apart from the other agents' look-ups.
            self.inner.resolve_keeping(uri, config, timeout, "public:", |addr| far_away(addr.ip()))
        }
    }

    /// An address on the open internet: not this machine, not its network, not one that isn't
    /// anywhere.
    pub fn far_away(ip: std::net::IpAddr) -> bool {
        use std::net::IpAddr;
        match ip {
            IpAddr::V4(v4) => {
                let [a, b, ..] = v4.octets();
                !(v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified() || v4.is_broadcast() || (a == 100 && (64..128).contains(&b)))
            }
            IpAddr::V6(v6) => {
                if let Some(v4) = v6.to_ipv4_mapped() {
                    return far_away(IpAddr::V4(v4));
                }
                let first = v6.segments()[0];
                !(v6.is_loopback() || v6.is_unspecified() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80)
            }
        }
    }

    /// Puts the address that accepts a connection soonest at the front. A name often resolves
    /// to an IPv6 address that goes nowhere ahead of the IPv4 one that works; trying them in
    /// order would wait out a timeout on every new connection.
    fn fastest_first(addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
        if addrs.len() < 2 {
            return addrs;
        }
        let (tx, rx) = mpsc::channel();
        for addr in addrs.iter().copied() {
            let tx = tx.clone();
            std::thread::spawn(move || {
                if TcpStream::connect_timeout(&addr, Duration::from_secs(3)).is_ok() {
                    let _ = tx.send(addr);
                }
            });
        }
        drop(tx);
        match rx.recv_timeout(Duration::from_secs(3)) {
            Ok(winner) => {
                let mut ordered = vec![winner];
                ordered.extend(addrs.into_iter().filter(|a| *a != winner));
                ordered
            }
            Err(_) => addrs,
        }
    }
}

/// Whether an error's code is the music server refusing the sign-in itself: core's rule
/// (Aurral answers a wrong salt and token with 41).
fn refuses_sign_in(code: i64) -> bool {
    u64::try_from(code).is_ok_and(nexus_core::nexus::music::sign_in_refused)
}

/// The code of a whole Subsonic answer that says "failed".
fn error_code(root: &serde_json::Value) -> Option<i64> {
    root.get("subsonic-response")?.get("error")?.get("code")?.as_i64()
}

/// What a request with a refused sign-in fails with, unsent, and what is said of it: the phone's
/// words. Core checks the sign-in again by itself (C78).
pub const REFUSED: &str = "The music server didn't accept the sign-in. Checking again by itself.";

/// Whether a stream's JSON answer is the music server refusing the sign-in.
fn stream_refused_sign_in(text: &str) -> bool {
    let Ok(root) = serde_json::from_str::<serde_json::Value>(text) else { return false };
    error_code(&root).is_some_and(refuses_sign_in)
}

#[cfg(test)]
fn random_salt() -> String {
    (0..16).map(|_| fastrand::alphanumeric()).collect()
}

/// C78: what core's check of a set-aside login found: accepted (`Some(true)`), refused
/// (`Some(false)`) or no answer (`None`). Only a whole Subsonic answer counts: "ok" is
/// accepted, a sign-in's own errors (40, 41, 44) refused; anything else (another error, a status that is not 2xx, a
/// proxy's page, a body cut short or with more after it) is no answer.
pub(crate) fn check_answer(status: u16, body: &[u8]) -> Option<bool> {
    let root: Option<serde_json::Value> = serde_json::from_slice(body).ok().filter(|_| (200..300).contains(&status));
    let answer = root.as_ref().and_then(|root| root.get("subsonic-response"));
    let refused = root.as_ref().and_then(error_code).is_some_and(refuses_sign_in);
    match answer.and_then(|answer| answer.get("status")).and_then(|status| status.as_str()) {
        Some("ok") => Some(true),
        Some("failed") if refused => Some(false),
        _ => None,
    }
}

pub use nexus_core::text::encode;
pub(crate) use dns::far_away;

impl Client {
    /// The music server's client, from the sign-in a device is handed (design 9.4): the
    /// server's address, the name, and a salt and token made for this device. No password
    /// is known to this app, so none is turned into a token here.
    pub fn from_pair(server: &str, username: &str, salt: &str, token: &str) -> Client {
        let base = normalize_server_url(server);
        let key = pair_key(&base, username, salt, token);
        let proof = Proof::default();
        proof.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).proven = PROVEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).contains(&key);
        static MADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let gate = Arc::new(Gate {
            offline: std::sync::atomic::AtomicBool::new(false),
            refused: std::sync::atomic::AtomicBool::new(false),
            retired: std::sync::atomic::AtomicBool::new(false),
            checked: std::sync::atomic::AtomicBool::new(false),
            handed: std::sync::Mutex::new((0, 0)),
            identity: MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            proof,
            key,
            busy: Default::default(),
            sent: Default::default(),
        });
        Client { inner: Arc::new(Inner { base, username: username.to_string(), salt: salt.to_string(), token: token.to_string(), agent: gated_agent(&gate), gate }) }
    }

    /// The number this login was handed under and its generation (`Hand::Login`).
    pub fn handed_as(&self, handed: (u64, u64)) {
        *self.inner.gate.handed.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = handed;
    }

    pub fn handed(&self) -> (u64, u64) {
        *self.inner.gate.handed.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// This login's gate's own number (C82): what a download or a stream remembers it was
    /// asked for on.
    pub fn identity(&self) -> u64 {
        self.inner.gate.identity
    }

    /// Whether what was asked for on the gate numbered `then` missed this login's install: this
    /// is another gate, and may send (W7c item 4; C82: whatever number and generation each has).
    pub fn installed_since(&self, then: u64) -> bool {
        self.identity() != then && !self.refused() && !self.retired()
    }

    /// For the tests alone: a client whose token is made from a password, as a music server's
    /// own sign-in makes one. The app itself never holds a music-server password.
    #[cfg(test)]
    pub fn new(server: &str, username: &str, password: &str) -> Client {
        let salt = random_salt();
        let digest = Md5::digest(format!("{password}{salt}").as_bytes());
        let token: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        let client = Client::from_pair(server, username, &salt, &token);
        // The tests' stand-in servers answer what each test asks, not a ping: their logins
        // are taken as proven. (The proof itself is tested with `from_pair`.)
        client.inner.gate.proof.state.lock().unwrap().proven = true;
        client
    }

    /// C78: core's check of this login, set aside or not (`Do::CheckMusic`): one ping, on a
    /// connection of its own, never tried again or redirected, let go only while not in
    /// Offline mode and not replaced, and judged by `check_answer` alone (it tells no refusal).
    pub fn check_login(&self) -> Option<bool> {
        use std::sync::atomic::Ordering::SeqCst;
        use ureq::unversioned::transport::{Connector, DefaultConnector};
        let gate = self.inner.gate.clone();
        let allow: gated::Allow = Arc::new(move || !gate.offline.load(SeqCst) && !gate.retired.load(SeqCst));
        if !allow() {
            return None;
        }
        let agent = ureq::Agent::with_parts(config_following(0, API_TIMEOUT), DefaultConnector::new().chain(gated::GateConnector(allow)), dns::CachingResolver::default());
        let outcome = agent.get(&self.url("ping", &[])).config().timeout_global(Some(API_TIMEOUT)).build().call().ok().and_then(|response| {
            let status = response.status().as_u16();
            response.into_body().with_config().limit(1 << 16).read_to_vec().ok().and_then(|body| check_answer(status, &body))
        });
        self.inner.gate.checked.store(outcome == Some(true), SeqCst);
        outcome
    }

    /// Whether a hand-over of `other` keeps this login as it is: the same pair, and not one
    /// set aside that core's check has found accepted since (C78), which is made afresh.
    pub fn kept_for(&self, other: &Client) -> bool {
        let checked = self.inner.gate.checked.swap(false, std::sync::atomic::Ordering::SeqCst);
        self.same_pair(other) && !(checked && self.refused())
    }

    /// Whether this is the same sign-in as `other`: the same address, name, salt and token.
    pub fn same_pair(&self, other: &Client) -> bool {
        let (a, b) = (&self.inner, &other.inner);
        a.base == b.base && a.username == b.username && a.salt == b.salt && a.token == b.token
    }

    /// Whether this is the same login as `other`: the same gate, made once for it, shared by
    /// every clone and by the connection measurement's own agent (W7c item 3: one identity
    /// for a refusal, whichever path saw it first).
    pub fn is(&self, other: &Client) -> bool {
        Arc::ptr_eq(&self.inner.gate, &other.inner.gate)
    }

    /// The login was replaced: this client, its clones and anything still holding one send
    /// nothing more, from this moment (W7c item 3). What waited wakes, and fails unsent.
    pub fn retire(&self) {
        self.inner.gate.retired.store(true, std::sync::atomic::Ordering::SeqCst);
        self.inner.gate.wake();
    }

    /// Whether this login was replaced (`retire`).
    pub fn retired(&self) -> bool {
        self.inner.gate.retired.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether the music server has refused this sign-in: then nothing more is sent with it.
    pub fn refused(&self) -> bool {
        self.inner.gate.refused.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Sends nothing more with this sign-in (the shared library's rule set it aside). What
    /// waited to go wakes, and fails unsent.
    pub fn set_aside(&self) {
        self.inner.gate.refused.store(true, std::sync::atomic::Ordering::SeqCst);
        self.inner.gate.wake();
    }

    /// The music server said "wrong name or password" to this sign-in. The first time, the
    /// controller is told (once, on the window's thread), so that the current sign-in can be
    /// asked for; every request after it is refused here, unsent (design 6.3).
    fn was_refused(&self) {
        if !self.inner.gate.refused.swap(true, std::sync::atomic::Ordering::SeqCst) {
            // The number and generation are taken now, on this thread, as the refusal is
            // seen: a same-pair hand-over before the window reads them is not taken for it.
            let (refused, handed) = (self.clone(), self.handed());
            #[cfg(test)]
            TOLD.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push((refused.clone(), handed));
            crate::controller::post(move |ctl| ctl.music_refused(&refused, handed));
        }
        // Whoever waited for the first answer learns it now.
        self.inner.gate.wake();
    }

    /// A request of the music server's own may begin: online, not refused, and the login
    /// accepted this run, or else proven now by one ping (`Proof`) while any other waits.
    fn begin(&self) -> ApiResult<()> {
        self.check_online()?;
        let gate = &self.inner.gate;
        let mut state = gate.proof.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.proven {
            return Ok(());
        }
        if !state.probing {
            state.probing = true;
            drop(state);
            return self.prove();
        }
        // Another request's ping is out: wait for what it finds, at most as long as it may
        // take, and go only if it proved the login.
        let round = state.round;
        let until = std::time::Instant::now() + PROOF_TIMEOUT + Duration::from_secs(2);
        loop {
            let now = std::time::Instant::now();
            if now >= until {
                return Err(ApiError::Network("The music server is slow to answer.".into()));
            }
            state = gate.proof.changed.wait_timeout(state, until - now).unwrap_or_else(|poisoned| poisoned.into_inner()).0;
            if !gate.open() {
                drop(state);
                return self.check_online();
            }
            if state.proven {
                return Ok(());
            }
            if state.round != round {
                return Err(ApiError::Network(state.found.clone()));
            }
        }
    }

    /// Whether this login has been accepted this run: a request with it waits for no proof.
    pub fn proven(&self) -> bool {
        self.inner.gate.proof.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).proven
    }

    /// The one request in flight with a login not yet accepted: a ping. What it finds is
    /// what everyone waiting is told.
    fn prove(&self) -> ApiResult<()> {
        /// Settles the proof however `prove` ends (a panic included): never left "out".
        struct Settle<'a>(&'a Gate, Option<String>);
        impl Drop for Settle<'_> {
            fn drop(&mut self) {
                let mut state = self.0.proof.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                state.probing = false;
                match self.1.take() {
                    None => {
                        state.proven = true;
                        let mut proven = PROVEN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                        if !proven.contains(&self.0.key) {
                            proven.push(self.0.key);
                        }
                    }
                    Some(found) => {
                        state.round += 1;
                        state.found = found;
                    }
                }
                drop(state);
                self.0.proof.changed.notify_all();
            }
        }
        let mut settle = Settle(&self.inner.gate, Some("The music server didn't answer.".into()));
        let answer: ApiResult<serde_json::Value> = self.call_once("ping", &[], None, PROOF_TIMEOUT);
        match &answer {
            Ok(_) => settle.1 = None,
            Err(error) => settle.1 = Some(error.to_string()),
        }
        drop(settle);
        answer.map(|_| ())
    }

    /// In offline mode nothing is sent: requests fail straight away, and what waited wakes.
    pub fn set_offline(&self, offline: bool) {
        self.inner.gate.offline.store(offline, std::sync::atomic::Ordering::SeqCst);
        self.inner.gate.wake();
    }

    pub fn is_offline(&self) -> bool {
        self.inner.gate.offline.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn check_online(&self) -> ApiResult<()> {
        if self.inner.gate.offline.load(std::sync::atomic::Ordering::SeqCst) {
            Err(ApiError::Network("Offline mode is on.".into()))
        } else if self.refused() || self.retired() {
            // Never sent again as it was (design 6.3), nor once replaced: treated as the
            // server out of reach, so that what is on this PC plays.
            Err(ApiError::Network(REFUSED.into()))
        } else {
            Ok(())
        }
    }

    pub fn server(&self) -> &str {
        &self.inner.base
    }

    pub fn username(&self) -> &str {
        &self.inner.username
    }

    fn url(&self, endpoint: &str, params: &[(&str, &str)]) -> String {
        let i = &self.inner;
        let mut url = format!(
            "{}/rest/{endpoint}?u={}&t={}&s={}&v={API_VERSION}&c={}&f=json",
            i.base,
            encode(&i.username),
            i.token,
            i.salt,
            encode(CLIENT_NAME)
        );
        for (k, v) in params {
            url.push('&');
            url.push_str(k);
            url.push('=');
            url.push_str(&encode(v));
        }
        url
    }

    /// URL the audio engine downloads a track from. `max_bitrate` of 0 asks for the original
    /// file; anything else has the server transcode to MP3 at that rate.
    pub fn stream_url(&self, id: &str, max_bitrate: u32, offset_secs: u32) -> String {
        let bitrate = max_bitrate.to_string();
        let offset = offset_secs.to_string();
        let mut params = vec![("id", id)];
        if max_bitrate > 0 {
            params.push(("format", "mp3"));
            params.push(("maxBitRate", &bitrate));
            if offset_secs > 0 {
                params.push(("timeOffset", &offset));
            }
        } else {
            params.push(("format", "raw"));
        }
        self.url("stream", &params)
    }

    pub fn cover_url(&self, id: &str, size: u32) -> String {
        self.url("getCoverArt", &[("id", id), ("size", &size.to_string())])
    }

    /// A cover's bytes, about `size` pixels a side. For an album it has no picture of, Aurral
    /// says where one is on the web (302): that is asked for with nothing of the sign-in, and
    /// not in Offline mode. **None at all is error 70**; any other is one that can't be had now.
    pub fn cover(&self, id: &str, size: u32) -> ApiResult<Vec<u8>> {
        if let Some(left) = self.busy_for() {
            return Err(ApiError::Busy(left.as_secs().max(1)));
        }
        self.begin()?;
        let url = self.cover_url(id, size);
        let mut response = self
            .inner
            .agent
            .get(&url)
            .config()
            .timeout_global(Some(API_TIMEOUT))
            .max_redirects(0)
            .build()
            .call()
            .map_err(|e| ApiError::Network(network_hint(&e)))?;
        let status = response.status().as_u16();
        if (300..400).contains(&status) {
            let places: Vec<&[u8]> = response.headers().get_all("location").iter().map(|place| place.as_bytes()).collect();
            let Some(place) = self.picture_at(&url, status, &places, size) else {
                return Err(ApiError::Network("The picture is somewhere the app doesn't go.".into()));
            };
            return if self.is_own_picture(&place) { self.own_picture(&place) } else { self.outside_picture(&place) };
        }
        if status == 404 {
            return Err(ApiError::Server { code: 70, message: "no picture".into() });
        }
        self.picture_in(&mut response, crate::covers::MOST_BYTES)
    }

    fn is_own_picture(&self, place: &str) -> bool {
        nexus_core::origin::same_origin(&self.inner.base, place)
    }

    /// Where a cover's answer sends the app, if core's rule lets it go there: HTTPS, and nothing
    /// of the sign-in in the address. The Cover Art Archive's own `front` is the scan as it was
    /// sent in, often tens of megabytes: a size it makes is asked for instead.
    fn picture_at(&self, url: &str, status: u16, places: &[&[u8]], size: u32) -> Option<String> {
        use nexus_core::redirect::{Method, Verdict, judge};
        let (_, query) = url.split_once('?')?;
        let asked = nexus_core::origin::MusicBase::typed(&self.inner.base).ok()?.request("getCoverArt", Some(query)).ok()?;
        let Verdict::Picture(place) = judge(&asked, Method::Get, status, places, &[]) else { return None };
        let whole = place.wire();
        let sized = if size <= 500 { "-500" } else { "-1200" };
        let archive = whole.starts_with("https://coverartarchive.org/") && whole.ends_with("/front");
        Some(if archive { format!("{whole}{sized}") } else { whole })
    }

    /// A picture the music server has at an open address of its own: asked for as any other of
    /// its answers, and no further than there.
    fn own_picture(&self, address: &str) -> ApiResult<Vec<u8>> {
        self.check_online()?;
        let mut response = self
            .inner
            .agent
            .get(address)
            .config()
            .timeout_global(Some(API_TIMEOUT))
            .max_redirects(0)
            .build()
            .call()
            .map_err(|e| ApiError::Network(network_hint(&e)))?;
        if response.status().as_u16() == 404 {
            return Err(ApiError::Server { code: 70, message: "no picture".into() });
        }
        self.picture_in(&mut response, crate::covers::MOST_BYTES)
    }

    /// A picture on the web (`corehttp::picture`), unless the app is in Offline mode.
    pub fn outside_picture(&self, address: &str) -> ApiResult<Vec<u8>> {
        self.check_online()?;
        crate::corehttp::picture(address, crate::covers::MOST_BYTES).map_err(|status| match status {
            Some(404) => ApiError::Server { code: 70, message: "no picture".into() },
            Some(status) => ApiError::Network(format!("HTTP status {status}.")),
            None => ApiError::Network("The picture didn't come.".into()),
        })
    }

    /// The picture in an answer of the music server's own. An error comes as a success with a
    /// small JSON body: told apart before anything is used as a picture, a refused sign-in
    /// among them (design 6.3).
    fn picture_in(&self, response: &mut ureq::http::Response<ureq::Body>, limit: u64) -> ApiResult<Vec<u8>> {
        if let Some(busy) = self.too_many(response) {
            return Err(busy);
        }
        if !response.status().is_success() {
            return Err(ApiError::Network(format!("HTTP status {}.", response.status().as_u16())));
        }
        let is_json = response.headers().get("content-type").and_then(|v| v.to_str().ok()).is_some_and(|v| v.contains("json"));
        if is_json {
            return Err(self.stream_error(response, "not a picture"));
        }
        response.body_mut().with_config().limit(limit).read_to_vec().map_err(|e| ApiError::Network(e.to_string()))
    }

    /// The server's "too many calls" (429), kept for whatever can wait its turn (`busy_for`).
    fn too_many<B>(&self, response: &ureq::http::Response<B>) -> Option<ApiError> {
        let after = response.headers().get("retry-after").and_then(|after| after.to_str().ok());
        let wait = nexus_core::nexus::music::wait_s(response.status().as_u16(), after)?;
        let now = std::time::Instant::now();
        *self.inner.gate.busy.lock().unwrap_or_else(|held| held.into_inner()) = Some(now + Duration::from_secs(wait));
        self.inner.gate.sent.lock().unwrap_or_else(|held| held.into_inner()).refused = Some(now);
        Some(ApiError::Busy(wait))
    }

    /// How much longer the server does nothing for this person, if it said so. **What plays asks
    /// all the same**; pictures and downloads wait.
    pub fn busy_for(&self) -> Option<Duration> {
        let until = (*self.inner.gate.busy.lock().unwrap_or_else(|held| held.into_inner()))?;
        until.checked_duration_since(std::time::Instant::now()).filter(|left| !left.is_zero())
    }

    /// How long downloads are to wait: as long as the server does nothing, or until there is room
    /// again for them beside what plays ([`DOWNLOADS_REST`]). Only downloads ask this: what plays, and
    /// what is fetched ahead for the queue, never does.
    pub fn downloads_wait(&self) -> Option<Duration> {
        self.busy_for().max(self.rest())
    }

    /// The same, if it is only for room beside what plays, and the server refuses nothing.
    pub fn resting(&self) -> Option<Duration> {
        self.rest().filter(|_| self.busy_for().is_none())
    }

    fn rest(&self) -> Option<Duration> {
        self.inner.gate.sent.lock().unwrap_or_else(|held| held.into_inner()).rest(std::time::Instant::now())
    }

    /// As if `calls` were sent this long ago.
    #[cfg(test)]
    pub(crate) fn as_if_sent(&self, calls: usize, ago: Duration) {
        let at = std::time::Instant::now().checked_sub(ago).expect("this machine has been on for less");
        let mut sent = self.inner.gate.sent.lock().unwrap();
        sent.at.clear();
        for _ in 0..calls { sent.at.push_back(at); }
    }

    /// As if the server had just refused, for so long.
    #[cfg(test)]
    pub(crate) fn as_if_refused(&self, wait: Duration) {
        *self.inner.gate.busy.lock().unwrap() = Some(std::time::Instant::now() + wait);
    }

    /// The error a JSON body holds where sound or a picture was asked for.
    fn stream_error(&self, response: &mut ureq::http::Response<ureq::Body>, otherwise: &str) -> ApiError {
        let text = response.body_mut().with_config().limit(16 * 1024).read_to_string().unwrap_or_default();
        if stream_refused_sign_in(&text) {
            self.was_refused();
            return ApiError::Server { code: 40, message: "wrong name or password".into() };
        }
        let code = serde_json::from_str(&text).ok().as_ref().and_then(error_code).unwrap_or(70);
        ApiError::Server { code, message: otherwise.into() }
    }

    fn call<T: DeserializeOwned + Default>(
        &self,
        endpoint: &str,
        params: &[(&str, &str)],
        field: Option<&str>,
    ) -> ApiResult<T> {
        self.call_within(endpoint, params, field, API_TIMEOUT)
    }

    /// `limit` is how long to wait for the whole answer.
    fn call_within<T: DeserializeOwned + Default>(
        &self,
        endpoint: &str,
        params: &[(&str, &str)],
        field: Option<&str>,
        limit: Duration,
    ) -> ApiResult<T> {
        self.begin()?;
        self.call_once(endpoint, params, field, limit)
    }

    /// As `call_within`, whatever the login's proof says: the proof itself is made with it.
    fn call_once<T: DeserializeOwned + Default>(
        &self,
        endpoint: &str,
        params: &[(&str, &str)],
        field: Option<&str>,
        limit: Duration,
    ) -> ApiResult<T> {
        let url = self.url(endpoint, params);
        // A long list of song ids can outgrow what servers and proxies accept in an address,
        // so those go in the body of a POST instead (the OpenSubsonic "formPost" extension).
        let response = match url.split_once('?') {
            Some((address, form)) if url.len() > 1800 => self.post_form(address, form)?,
            _ => self.get(&url, Some(limit))?,
        };
        if let Some(busy) = self.too_many(&response) {
            return Err(busy);
        }
        let status = response.status().as_u16();
        let reader = response.into_body().into_reader();
        let unexpected = || match status {
            502..=504 => ApiError::Gateway(status),
            _ => ApiError::NotSubsonic(format!("Check the address (HTTP status {status}).")),
        };
        let mut root: serde_json::Value = serde_json::from_reader(reader).map_err(|_| unexpected())?;
        let body = root.get_mut("subsonic-response").ok_or_else(unexpected)?;
        if body.get("status").and_then(|s| s.as_str()) != Some("ok") {
            let err = body.get("error");
            let code = err.and_then(|e| e.get("code")).and_then(|c| c.as_i64()).unwrap_or(0);
            if refuses_sign_in(code) {
                self.was_refused();
            }
            return Err(ApiError::Server {
                code,
                message: err
                    .and_then(|e| e.get("message"))
                    .and_then(|m| m.as_str())
                    .unwrap_or("unknown error")
                    .to_string(),
            });
        }
        let value = match field {
            Some(field) => match body.get_mut(field) {
                Some(v) => v.take(),
                // An empty library section is simply omitted from the response.
                None => return Ok(T::default()),
            },
            None => body.take(),
        };
        serde_json::from_value(value)
            .map_err(|e| ApiError::NotSubsonic(format!("Unexpected response from {endpoint}: {e}")))
    }

    fn get(
        &self,
        url: &str,
        overall: Option<Duration>,
    ) -> ApiResult<ureq::http::Response<ureq::Body>> {
        self.check_online()?;
        self.inner.agent.get(url).config().timeout_global(overall).build().call().map_err(|e| {
            // The server may have moved; look its address up afresh next time.
            dns::forget();
            ApiError::Network(network_hint(&e))
        })
    }

    fn post_form(&self, address: &str, form: &str) -> ApiResult<ureq::http::Response<ureq::Body>> {
        self.check_online()?;
        self.inner
            .agent
            .post(address)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .config()
            .timeout_global(Some(API_TIMEOUT))
            .build()
            .send(form)
            .map_err(|e| ApiError::Network(network_hint(&e)))
    }

    /// Opens connections ahead of need, so the first clicks don't pay for setting them up.
    pub fn warm_up(&self, connections: usize) {
        std::thread::scope(|scope| {
            for _ in 0..connections {
                scope.spawn(|| {
                    let _ = self.ping();
                });
            }
        });
    }

    /// Times a request on a brand-new connection and one on a reused connection, in
    /// milliseconds. The gap between them is what connection reuse saves.
    pub fn measure(&self) -> ApiResult<(u128, u128)> {
        // Nothing is measured with a login that may not send; and the measurement's own
        // agent is held to this login's gate, so its refusal is this login's.
        self.check_online()?;
        let fresh = Client {
            inner: Arc::new(Inner {
                base: self.inner.base.clone(),
                username: self.inner.username.clone(),
                salt: self.inner.salt.clone(),
                token: self.inner.token.clone(),
                agent: gated_agent(&self.inner.gate),
                gate: self.inner.gate.clone(),
            }),
        };
        dns::forget();
        let started = std::time::Instant::now();
        fresh.ping()?;
        let cold = started.elapsed().as_millis();
        let started = std::time::Instant::now();
        fresh.ping()?;
        Ok((cold, started.elapsed().as_millis()))
    }

    pub fn ping(&self) -> ApiResult<ServerInfo> {
        let v: serde_json::Value = self.call("ping", &[], None)?;
        let text = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string();
        Ok(ServerInfo { version: text("serverVersion") })
    }

    /// As `ping`, waiting no longer than `limit`: only whether it answers.
    pub fn ping_within(&self, limit: Duration) -> ApiResult<()> {
        self.call_within::<serde_json::Value>("ping", &[], None, limit).map(drop)
    }

    pub fn album_list(&self, list: &AlbumList, size: u32, offset: u32) -> ApiResult<Vec<Album>> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Wrap {
            album: Vec<Album>,
        }
        let size = size.to_string();
        let offset = offset.to_string();
        let mut params = vec![("size", size.as_str()), ("offset", offset.as_str())];
        let kind = match list {
            AlbumList::Newest => "newest",
            AlbumList::Recent => "recent",
            AlbumList::Frequent => "frequent",
            AlbumList::Random => "random",
            AlbumList::Starred => "starred",
            AlbumList::AlphabeticalByName => "alphabeticalByName",
            AlbumList::AlphabeticalByArtist => "alphabeticalByArtist",
            AlbumList::ByYearDescending => {
                params.push(("fromYear", "9999"));
                params.push(("toYear", "0"));
                "byYear"
            }
            AlbumList::ByGenre(genre) => {
                params.push(("genre", genre.as_str()));
                "byGenre"
            }
        };
        params.push(("type", kind));
        Ok(self.call::<Wrap>("getAlbumList2", &params, Some("albumList2"))?.album)
    }

    pub fn album(&self, id: &str) -> ApiResult<Album> {
        let mut album: Album = self.call("getAlbum", &[("id", id)], Some("album"))?;
        for song in &mut album.songs {
            if song.album_artists.is_empty() { song.album_artists.clone_from(&album.artists); }
            if song.album_music_brainz_id.is_empty() { song.album_music_brainz_id.clone_from(&album.music_brainz_id); }
        }
        Ok(album)
    }

    pub fn artists(&self) -> ApiResult<Vec<Artist>> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Index {
            artist: Vec<Artist>,
        }
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Wrap {
            index: Vec<Index>,
        }
        let wrap: Wrap = self.call("getArtists", &[], Some("artists"))?;
        Ok(wrap.index.into_iter().flat_map(|i| i.artist).collect())
    }

    pub fn artist(&self, id: &str) -> ApiResult<Artist> {
        self.call("getArtist", &[("id", id)], Some("artist"))
    }

    /// Artist biography and MusicBrainz id; asks for no similar artists.
    pub fn artist_info(&self, id: &str) -> ApiResult<ArtistInfo> {
        self.call("getArtistInfo2", &[("id", id), ("count", "0")], Some("artistInfo2"))
    }

    pub fn top_songs(&self, artist_name: &str, count: u32) -> ApiResult<Vec<Song>> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Wrap {
            song: Vec<Song>,
        }
        let count = count.to_string();
        Ok(self
            .call::<Wrap>(
                "getTopSongs",
                &[("artist", artist_name), ("count", &count)],
                Some("topSongs"),
            )?
            .song)
    }

    /// Songs like a song (or an album or an artist: Aurral's own radio takes any of them; its
    /// `getSimilarSongs2` answers for artists only, and with nothing for the rest). The song
    /// asked about is not among them.
    pub fn similar_songs(&self, id: &str, count: u32) -> ApiResult<Vec<Song>> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Wrap {
            song: Vec<Song>,
        }
        let count = count.to_string();
        Ok(self
            .call::<Wrap>("getSimilarSongs", &[("id", id), ("count", &count)], Some("similarSongs"))?
            .song)
    }

    /// Songs like `song`, each once and none whose recording is `queued`: like the song itself,
    /// and where next to none are, like its artist. (Aurral has nothing like a flow's own song,
    /// or one whose ID has passed on.) An error if there are none for want of an answer.
    pub fn songs_like(&self, song: &Song, count: u32, queued: &HashSet<String>) -> ApiResult<Vec<Song>> {
        let ask = |id: &str| -> ApiResult<Vec<Song>> {
            let songs = self.similar_songs(id, count)?;
            Ok(songs.into_iter().filter(|song| !queued.contains(&*crate::ids::recording(&song.id))).collect())
        };
        let (mut songs, mut unanswered) = match ask(&song.id) {
            Ok(songs) => (songs, None),
            Err(error) => (Vec::new(), Some(error)),
        };
        let artist = song.artist_link();
        if songs.len() < 5 && !artist.is_empty() {
            match ask(artist) {
                Ok(more) => songs.extend(more),
                Err(error) => unanswered = Some(error),
            }
        }
        match unanswered {
            Some(error) if songs.is_empty() => Err(error),
            _ => Ok(crate::ids::one_of_each(songs, |song| &song.id)),
        }
    }

    /// Random songs, optionally from one genre.
    pub fn random_songs(&self, count: u32, genre: Option<&str>) -> ApiResult<Vec<Song>> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Wrap {
            song: Vec<Song>,
        }
        let count = count.to_string();
        let mut params = vec![("size", count.as_str())];
        if let Some(genre) = genre.filter(|g| !g.is_empty()) {
            params.push(("genre", genre));
        }
        Ok(self.call::<Wrap>("getRandomSongs", &params, Some("randomSongs"))?.song)
    }

    pub fn genres(&self) -> ApiResult<Vec<Genre>> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Wrap {
            genre: Vec<Genre>,
        }
        Ok(self.call::<Wrap>("getGenres", &[], Some("genres"))?.genre)
    }

    pub fn playlists(&self) -> ApiResult<Vec<Playlist>> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Wrap {
            playlist: Vec<Playlist>,
        }
        Ok(self.call::<Wrap>("getPlaylists", &[], Some("playlists"))?.playlist)
    }

    pub fn playlist(&self, id: &str) -> ApiResult<Playlist> {
        self.call("getPlaylist", &[("id", id)], Some("playlist"))
    }

    pub fn create_playlist(&self, name: &str, song_ids: &[String]) -> ApiResult<Playlist> {
        let mut params = vec![("name", name)];
        params.extend(song_ids.iter().map(|id| ("songId", id.as_str())));
        self.call("createPlaylist", &params, Some("playlist"))
    }

    pub fn song(&self, id: &str) -> ApiResult<Song> {
        self.call("getSong", &[("id", id)], Some("song"))
    }

    /// As `song`, waiting no longer than `limit` for it.
    pub fn song_within(&self, id: &str, limit: Duration) -> ApiResult<Song> {
        self.call_within("getSong", &[("id", id)], Some("song"), limit)
    }

    pub fn rename_playlist(&self, id: &str, name: &str) -> ApiResult<()> {
        self.call::<serde_json::Value>("updatePlaylist", &[("playlistId", id), ("name", name)], None)
            .map(drop)
    }

    /// One call of a change to a playlist, as `crate::playlists` sends them.
    pub fn change_playlist(&self, id: &str, step: &nexus_core::playlists::Step) -> ApiResult<()> {
        let places: Vec<String> = step.remove.iter().map(|place| place.to_string()).collect();
        let mut params = vec![("playlistId", id)];
        params.extend(places.iter().map(|place| ("songIndexToRemove", place.as_str())));
        params.extend(step.add.iter().map(|song| ("songIdToAdd", song.as_str())));
        self.call::<serde_json::Value>("updatePlaylist", &params, None).map(drop)
    }

    pub fn delete_playlist(&self, id: &str) -> ApiResult<()> {
        self.call::<serde_json::Value>("deletePlaylist", &[("id", id)], None).map(drop)
    }

    pub fn starred(&self) -> ApiResult<Found> {
        let mut found: Found = self.call("getStarred2", &[], Some("starred2"))?;
        found.songs = nexus_core::ids::one_of_each(found.songs, |song| &song.id);
        Ok(found)
    }

    /// Stars or unstars a song, album or artist. `kind` is the parameter name the API expects:
    /// `id` for songs, `albumId` or `artistId` otherwise.
    pub fn set_starred(&self, kind: &str, id: &str, starred: bool) -> ApiResult<()> {
        let endpoint = if starred { "star" } else { "unstar" };
        self.call::<serde_json::Value>(endpoint, &[(kind, id)], None).map(drop)
    }

    /// Records that a song was played at an earlier time (milliseconds since 1970).
    ///
    /// The server counts the same play twice if it is sent twice. So it may be sent again only if
    /// it certainly didn't arrive: it never left, the sign-in was refused, or something in front
    /// of the server said the server wasn't there (502, 503). Anything else without an answer is
    /// `ApiError::Lost`, and the play is let go (the contract, 2.1).
    pub fn scrobble_at(&self, id: &str, at: i64) -> ApiResult<()> {
        let at = at.to_string();
        LEFT.set(false);
        let sent = self.call::<serde_json::Value>("scrobble", &[("id", id), ("submission", "true"), ("time", &at)], None);
        match sent {
            Err(ApiError::Network(_) | ApiError::NotSubsonic(_) | ApiError::Gateway(504)) if LEFT.get() => Err(ApiError::Lost),
            sent => sent.map(drop),
        }
    }

    /// Rates a song from 1 to 5 stars; 0 removes the rating.
    pub fn set_rating(&self, id: &str, rating: u8) -> ApiResult<()> {
        let rating = rating.min(5).to_string();
        self.call::<serde_json::Value>("setRating", &[("id", id), ("rating", &rating)], None).map(drop)
    }

    pub fn search(&self, query: &str, artists: u32, albums: u32, songs: u32) -> ApiResult<Found> {
        let (a, b, c) = (artists.to_string(), albums.to_string(), songs.to_string());
        self.call(
            "search3",
            &[("query", query), ("artistCount", &a), ("albumCount", &b), ("songCount", &c)],
            Some("searchResult3"),
        )
    }

    /// One page of everything in the library: up to this many artists, albums and songs,
    /// starting `offset` in to each.
    pub fn library_page(&self, artists: u32, albums: u32, songs: u32, offset: u32) -> ApiResult<Found> {
        let (a, b, c, o) = (artists.to_string(), albums.to_string(), songs.to_string(), offset.to_string());
        self.call(
            "search3",
            &[
                ("query", ""),
                ("artistCount", &a),
                ("albumCount", &b),
                ("songCount", &c),
                ("artistOffset", &o),
                ("albumOffset", &o),
                ("songOffset", &o),
            ],
            Some("searchResult3"),
        )
    }

    /// What tells whether the library changed (`nexus_core::library`), and whether the server is
    /// looking through its files now.
    pub fn library_stamp(&self) -> ApiResult<(Stamp, bool)> {
        let status = self.scan_status()?;
        let never = nexus_core::library::NEVER_SINCE_MS.to_string();
        let indexes: nexus_core::library::Indexes = self.call("getIndexes", &[("ifModifiedSince", &never)], Some("indexes"))?;
        Ok((Stamp { count: status.count, changed_ms: indexes.last_modified }, status.scanning))
    }

    /// How many songs the server has, and whether it's looking through its files.
    pub fn scan_status(&self) -> ApiResult<ScanStatus> {
        self.call("getScanStatus", &[], Some("scanStatus"))
    }

    /// The same, waiting no longer than `limit` for the answer.
    pub fn scan_status_within(&self, limit: Duration) -> ApiResult<ScanStatus> {
        self.call_within("getScanStatus", &[], Some("scanStatus"), limit)
    }

    pub fn scrobble(&self, id: &str, submission: bool) -> ApiResult<()> {
        let submission = if submission { "true" } else { "false" };
        self.call::<serde_json::Value>("scrobble", &[("id", id), ("submission", submission)], None)
            .map(drop)
    }

    pub fn lyrics(&self, song_id: &str) -> ApiResult<Option<Lyrics>> {
        #[derive(Deserialize, Default)]
        #[serde(default, rename_all = "camelCase")]
        struct Wrap {
            structured_lyrics: Vec<Offset>,
        }
        /// A set of lyrics as the server sends it, with the shift a lyrics file can ask for.
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Offset {
            synced: bool,
            line: Vec<LyricLine>,
            /// In milliseconds: positive shows every line that much sooner.
            offset: i64,
        }
        let wrap: Wrap = self.call("getLyricsBySongId", &[("id", song_id)], Some("lyricsList"))?;
        let mut all: Vec<Lyrics> = wrap.structured_lyrics.into_iter().map(|set| Lyrics { synced: set.synced, line: shifted(set.line, set.offset) }).collect();
        // Prefer a synced set when the file carries both.
        all.sort_by_key(|l| !l.synced);
        Ok(all.into_iter().find(|l| !l.line.is_empty()))
    }

    /// Fetches a small binary resource such as cover art. A refused sign-in, which comes as
    /// a success with a small JSON body, is told apart before anything is used as a picture
    /// (design 6.3).
    pub fn fetch_bytes(&self, url: &str, limit: u64) -> ApiResult<Vec<u8>> {
        if url.starts_with(&self.inner.base) {
            self.begin()?;
        }
        self.fetch_bytes_once(url, limit)
    }

    fn fetch_bytes_once(&self, url: &str, limit: u64) -> ApiResult<Vec<u8>> {
        let mut response = self.get(url, Some(API_TIMEOUT))?;
        if !response.status().is_success() {
            return Err(ApiError::Network(format!("HTTP status {}.", response.status().as_u16())));
        }
        let is_json = response.headers().get("content-type").and_then(|v| v.to_str().ok()).is_some_and(|v| v.contains("json"));
        if is_json && url.starts_with(&self.inner.base) {
            return Err(self.stream_error(&mut response, "not a picture"));
        }
        response
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_vec()
            .map_err(|e| ApiError::Network(e.to_string()))
    }

    /// Opens an audio stream, optionally starting at a byte offset (and ending at an inclusive
    /// end offset). Returns the body reader and the number of bytes the response will carry,
    /// when the server knows it. Given up by itself when the connection brings nothing for
    /// `idle` (each read: bytes arriving, however few, start it again; never a limit on the
    /// whole stream): a connection that died without closing is let go of (PD1b, PD1e).
    pub fn open_stream(&self, url: &str, range: Option<(u64, Option<u64>)>, idle: Duration) -> ApiResult<(Box<dyn Read + Send>, Option<u64>)> {
        self.open_stream_of(url, range, idle).map(|(body, length, _)| (body, length))
    }

    /// `open_stream`, with what the server says it sends: the answer's `Content-Type` as it is,
    /// empty where there is none.
    pub fn open_stream_of(&self, url: &str, range: Option<(u64, Option<u64>)>, idle: Duration) -> ApiResult<(Box<dyn Read + Send>, Option<u64>, String)> {
        self.begin()?;
        let mut request = self.inner.agent.get(url);
        if let Some((start, end)) = range {
            let value = match end {
                Some(end) => format!("bytes={start}-{end}"),
                None => format!("bytes={start}-"),
            };
            request = request.header("Range", value);
        }
        // A server that takes the connection and then says nothing is given up on sooner for
        // audio than for other calls: something is waiting to be heard.
        let response = request
            .config()
            .timeout_recv_response(Some(Duration::from_secs(15)))
            .timeout_per_read(Some(idle))
            .build()
            .call()
            .map_err(|e| ApiError::Network(network_hint(&e)))?;
        let status = response.status().as_u16();
        if let Some(busy) = self.too_many(&response) {
            return Err(busy);
        }
        // A song whose file is gone, in Aurral's way (no Subsonic error, and not JSON).
        if status == 404 {
            return Err(ApiError::NoFile);
        }
        if !response.status().is_success() {
            return Err(ApiError::Network(format!("HTTP status {status}.")));
        }
        let is_json = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains("json"));
        // A refusal comes as a JSON body with a success status, to a reopened range too: it
        // is read (bounded) before anything else is made of the answer (the review's MUST 5).
        if is_json {
            // Subsonic reports stream errors as a JSON body with HTTP 200: among them a
            // refused sign-in, which is never sent again (design 6.3).
            let mut response = response;
            return Err(self.stream_error(&mut response, "stream unavailable"));
        }
        if range.is_some_and(|(start, _)| start > 0) && status != 206 {
            return Err(ApiError::Network("The server ignored a range request.".into()));
        }
        let kind = response.headers().get("content-type").and_then(|kind| kind.to_str().ok()).unwrap_or_default().to_owned();
        let length = response.body().content_length();
        Ok((Box::new(response.into_body().into_reader()), length, kind))
    }
}

fn network_hint(err: &ureq::Error) -> String {
    let text = err.to_string();
    let lower = text.to_lowercase();
    if lower.contains("dns") || lower.contains("resolve") || lower.contains("lookup") {
        "The server name couldn't be found. Check the address.".into()
    } else if lower.contains("refused") {
        "The connection was refused. Check the port and that the music server is running.".into()
    } else if lower.contains("timeout") || lower.contains("timed out") {
        "The connection timed out. Check the address and your network.".into()
    } else if lower.contains("certificate") || lower.contains("tls") {
        format!("The secure connection failed ({text}).")
    } else {
        format!("({text})")
    }
}

/// A pretend music server for tests.
#[cfg(test)]
pub(crate) mod fake {
    use std::cell::RefCell;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, Once};
    use std::time::Duration;

    /// A stand-in's listener. It is closed when nobody has it any more: neither the thread that
    /// accepts, nor the test, nor the one that wakes that thread to end it (whose connection can
    /// so never reach a later listener on the same port).
    struct Listening {
        listener: TcpListener,
        stop: AtomicBool,
    }

    /// Ends the accept thread of a stand-in when dropped, and closes its listener.
    /// (`None` only from then on.)
    pub struct StopServer(Option<Arc<Listening>>);

    impl Drop for StopServer {
        /// Only says so, and waits for nothing: a test's thread drops these as it ends, where
        /// Windows lets a thread do little. [`wake_the_stopped`] does the rest. (What is held here is
        /// handed over, not a copy of it: the last one closes the listener, which is not for here.)
        fn drop(&mut self) {
            let Some(listening) = self.0.take() else { return };
            listening.stop.store(true, Ordering::SeqCst);
            STOPPED.0.lock().unwrap().push(listening);
            STOPPED.1.notify_one();
        }
    }

    static STOPPED: (Mutex<Vec<Arc<Listening>>>, Condvar) = (Mutex::new(Vec::new()), Condvar::new());

    thread_local! {
        /// The stand-ins this test started with [`server`]: they end as its thread does.
        static KEPT: RefCell<Vec<StopServer>> = const { RefCell::new(Vec::new()) };
    }

    /// Connects once to each stand-in that was stopped, so that its accept thread sees it.
    fn wake_the_stopped() {
        loop {
            let mut stopped = STOPPED.0.lock().unwrap();
            while stopped.is_empty() {
                stopped = STOPPED.1.wait(stopped).unwrap();
            }
            let now = std::mem::take(&mut *stopped);
            drop(stopped);
            for one in now {
                let address = one.listener.local_addr().unwrap();
                // (Not at the first go if the test program has no file to spare just then.)
                for _ in 0..250 {
                    if TcpStream::connect_timeout(&address, Duration::from_secs(1)).is_ok() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
    }

    /// Listens on a port of its own, and gives `each` every connection, until the thread that
    /// called this (the test's) ends.
    pub fn listen_for_the_test(each: impl FnMut(TcpStream) + Send + 'static) -> SocketAddr {
        let (address, guard) = listen(each);
        KEPT.with(|kept| kept.borrow_mut().push(guard));
        address
    }

    /// Listens on a port of its own, and gives `each` every connection, until the guard is dropped.
    fn listen(mut each: impl FnMut(TcpStream) + Send + 'static) -> (SocketAddr, StopServer) {
        static WAKER: Once = Once::new();
        WAKER.call_once(|| {
            std::thread::spawn(wake_the_stopped);
        });
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let listening = Arc::new(Listening { listener, stop: AtomicBool::new(false) });
        let guard = StopServer(Some(listening.clone()));
        std::thread::spawn(move || {
            loop {
                let taken = listening.listener.accept();
                if listening.stop.load(Ordering::SeqCst) {
                    break;
                }
                match taken {
                    Ok((stream, _)) => each(stream),
                    // (No file to spare, say: a moment, not at once again.)
                    Err(_) => std::thread::sleep(Duration::from_millis(10)),
                }
            }
        });
        (address, guard)
    }

    fn handle_stream(mut stream: TcpStream, answer: &(dyn Fn(&str, Option<u64>, &mut TcpStream) + Send + Sync)) {
        let mut lines = BufReader::new(stream.try_clone().unwrap());
        let mut first = String::new();
        // A connection that sends nothing isn't a request.
        if lines.read_line(&mut first).unwrap_or(0) == 0 {
            return;
        }
        let (mut from, mut form) = (None, 0);
        loop {
            let mut line = String::new();
            if lines.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                break;
            }
            if let Some(value) = line.to_lowercase().strip_prefix("range: bytes=") {
                from = value.split('-').next().and_then(|n| n.trim().parse().ok());
            }
            if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                form = value.trim().parse().unwrap_or(0);
            }
        }
        let mut target = first.split_whitespace().nth(1).unwrap_or_default().to_string();
        // A long request's parameters come in its body: given as if in the address.
        if form > 0 {
            let mut body = vec![0; form];
            if lines.read_exact(&mut body).is_err() {
                return;
            }
            target = format!("{target}?{}", String::from_utf8_lossy(&body));
        }
        answer(&target, from, &mut stream);
    }

    /// Starts a web server for one test and gives its address. `answer` is given each request:
    /// its path and query (as in "/rest/ping?u=..."), where a byte range asked for starts,
    /// and the connection to answer on. It ends with the thread that started it: the test's.
    pub fn server(answer: impl Fn(&str, Option<u64>, &mut TcpStream) + Send + Sync + 'static) -> String {
        let (address, guard) = stoppable_server(answer);
        KEPT.with(|kept| kept.borrow_mut().push(guard));
        address
    }

    /// Like [`server`], returning a guard whose drop ends the accept thread.
    pub fn stoppable_server(answer: impl Fn(&str, Option<u64>, &mut TcpStream) + Send + Sync + 'static) -> (String, StopServer) {
        let answer = Arc::new(answer);
        let (address, guard) = listen(move |stream| {
            let answer = answer.clone();
            std::thread::spawn(move || handle_stream(stream, &*answer));
        });
        (format!("http://{address}"), guard)
    }

    /// A stand-in answers for as long as its test runs, and is gone after it: its thread ended and
    /// its listener closed. (Left behind, each takes two of the 1,024 files that a program may
    /// have open on Linux: some 500 of them, and no test after those could open one.)
    #[test]
    fn a_stand_in_ends_with_its_test() {
        let listening = std::thread::spawn(|| {
            let address = server(|_, _, stream| ok(stream, ""));
            let client = crate::subsonic::Client::new(&address, "walker", "made-up");
            assert!(client.ping().is_ok());
            assert!(client.ping().is_ok(), "it goes on after one answer");
            KEPT.with(|kept| Arc::downgrade(kept.borrow()[0].0.as_ref().unwrap()))
        })
        .join()
        .unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(20);
        while listening.strong_count() > 0 {
            assert!(std::time::Instant::now() < until, "the stand-in is still there after its test");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Answers with a Subsonic response holding `fields` (a JSON object's insides).
    pub fn ok(stream: &mut TcpStream, fields: &str) {
        let comma = if fields.is_empty() { "" } else { "," };
        let body = format!(r#"{{"subsonic-response":{{"status":"ok","version":"1.16.1"{comma}{fields}}}}}"#);
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }

    /// Answers as Aurral does for the file of a song it no longer has: 404, in plain text.
    pub fn gone(stream: &mut TcpStream) {
        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: 9\r\nConnection: close\r\n\r\nNot found");
    }

    /// Answers with a picture, all of one colour.
    pub fn picture(stream: &mut TcpStream, colour: [u8; 3]) {
        let mut body = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(64, 64, image::Rgb(colour)).write_to(&mut body, image::ImageFormat::Png).unwrap();
        let body = body.into_inner();
        let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
        let _ = stream.write_all(&body);
    }

    /// Answers with a Subsonic error, as a success with a JSON body.
    pub fn failed(stream: &mut TcpStream, code: i64) {
        let body = format!(r#"{{"subsonic-response":{{"status":"failed","version":"1.16.1","error":{{"code":{code},"message":"No"}}}}}}"#);
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Of the calls of any 15 minutes, 2,000 are the most that downloads add to; they go on one by one
    /// as the oldest are over.
    #[test]
    fn downloads_wait_until_the_calls_of_the_last_quarter_of_an_hour_leave_room() {
        let start = std::time::Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let mut sent = Sent::default();
        for call in 0..DOWNLOADS_REST as u64 - 1 { sent.one(at(call / 5)); }
        assert_eq!(sent.rest(at(400)), None);
        sent.one(at(400));
        assert_eq!(sent.rest(at(400)), Some(Duration::from_secs(500)), "until the first is 15 minutes old");
        assert_eq!((sent.rest(at(899)), sent.rest(at(900))), (Some(Duration::from_secs(1)), None));
        // What plays goes on meanwhile, and counts.
        for _ in 0..10 { sent.one(at(500)); }
        assert_eq!((sent.rest(at(900)), sent.rest(at(902))), (Some(Duration::from_secs(2)), None));
        sent.one(at(2_000));
        assert_eq!((sent.at.len(), sent.rest(at(2_000))), (1, None));
    }

    /// Refused once, downloads leave more room, for two hours.
    #[test]
    fn downloads_have_half_their_share_for_two_hours_after_a_refusal() {
        let start = std::time::Instant::now();
        let at = |seconds: u64| start + Duration::from_secs(seconds);
        let mut sent = Sent::default();
        for _ in 0..1_000 { sent.one(at(10)); }
        assert_eq!(sent.rest(at(20)), None);
        sent.refused = Some(at(20));
        assert_eq!((sent.rest(at(20)), sent.rest(at(910))), (Some(Duration::from_secs(890)), None));
        for _ in 0..1_000 { sent.one(at(7_200)); }
        assert_eq!((sent.rest(at(7_219)), sent.rest(at(7_220))), (Some(Duration::from_secs(881)), None));
        for _ in 0..1_000 { sent.one(at(7_220)); }
        assert_eq!(sent.rest(at(7_220)), Some(Duration::from_secs(880)));
    }

    /// PD1b: a pause in the middle of a song ends the fetch only if it is longer than the idle
    /// limit; after a shorter one the whole song comes.
    #[test]
    fn a_stream_gives_up_on_a_pause_longer_than_its_idle_limit() {
        use std::io::{Read, Write};
        let body: Arc<Vec<u8>> = Arc::new((0..200_000u32).map(|i| (i % 211) as u8).collect());
        let theirs = body.clone();
        let address = fake::server(move |_, _, stream| {
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: audio/mpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", theirs.len());
            let _ = stream.write_all(&theirs[..50_000]);
            let _ = stream.flush();
            std::thread::sleep(Duration::from_millis(1500));
            let _ = stream.write_all(&theirs[50_000..]);
        });
        let client = Client::new(&address, "walker", "fixture");
        let url = client.stream_url("p", 0, 0);
        let (mut listened, _) = client.open_stream(&url, None, Duration::from_secs(10)).unwrap();
        let mut all = Vec::new();
        listened.read_to_end(&mut all).expect("the stream listened to carried on after the pause");
        assert_eq!(all, *body);
        let (mut fetched, _) = client.open_stream(&url, None, Duration::from_millis(400)).unwrap();
        let mut got = Vec::new();
        assert!(fetched.read_to_end(&mut got).is_err(), "the fetch with an idle limit waited out the pause");
        assert!(got.len() < body.len());
    }

    /// The contract, 2.1.1: the artist is asked about when fewer than five songs that aren't
    /// queued came of the song itself, or no answer; and the artist is the first that has an ID.
    #[test]
    fn songs_like_one_are_counted_without_what_is_queued() {
        let answers = |ids: &str| ids.split(' ').map(|id| format!(r#"{{"id":"song:recording:{id}"}}"#)).collect::<Vec<_>>().join(",");
        let address = fake::server(move |target, _, stream| match target {
            _ if target.contains("away") => fake::gone(stream),
            _ if target.contains("artist") => fake::ok(stream, &format!(r#""similarSongs":{{"song":[{}]}}"#, answers("f g"))),
            _ => fake::ok(stream, &format!(r#""similarSongs":{{"song":[{}]}}"#, answers("a b c d e"))),
        });
        let client = Client::new(&address, "walker", "made-up");
        let artist = |id: &str| Credit { id: id.into(), ..Default::default() };
        let like = |id: &str, artists: Vec<Credit>, queued: &[&str]| {
            let queued = queued.iter().map(|id| format!("song:recording:{id}")).map(|id| crate::ids::recording(&id).into_owned()).collect();
            let song = Song { id: id.into(), artists, ..Default::default() };
            client.songs_like(&song, 40, &queued).ok().map(|songs| songs.iter().map(|song| song.id.replace("song:recording:", "")).collect::<Vec<_>>().join(" "))
        };
        let known = || vec![artist(""), artist("artist:name:artist:tallow")];
        assert_eq!(like("x", known(), &[]).as_deref(), Some("a b c d e"));
        assert_eq!(like("x", known(), &["a", "b"]).as_deref(), Some("c d e f g"));
        assert_eq!(like("away", known(), &[]).as_deref(), Some("f g"));
        assert_eq!(like("away", vec![], &[]), None, "no answer isn't nothing found");
    }

    /// A compilation song whose `artist_id` is the album's owner asks for its credited performer,
    /// not "Various Artists", when the song itself has too few similar songs.
    #[test]
    fn songs_like_a_compilation_song_asks_for_its_performer_not_the_album_owner() {
        let address = fake::server(move |target, _, stream| {
            let body = if target.contains("id=acacia") {
                r#""similarSongs":{"song":[{"id":"song:recording:right"}]}"#
            } else if target.contains("id=various") {
                r#""similarSongs":{"song":[{"id":"song:recording:wrong"}]}"#
            } else {
                r#""similarSongs":{"song":[]}"#
            };
            fake::ok(stream, body);
        });
        let client = Client::new(&address, "walker", "made-up");
        let song = Song {
            id: "song:recording:one".into(),
            artist: "Acacia".into(),
            artist_id: "various".into(),
            artists: vec![Credit { id: "acacia".into(), name: "Acacia".into(), ..Default::default() }],
            album_artists: vec![Credit { id: "various".into(), name: "Various Artists".into(), ..Default::default() }],
            ..Default::default()
        };
        let got: Vec<String> = client.songs_like(&song, 40, &HashSet::new()).unwrap().into_iter().map(|s| s.id).collect();
        assert_eq!(got, ["song:recording:right"]);
    }

    #[test]
    fn c94_proxy_outages_name_the_music_server_and_an_unrecognised_address_keeps_its_hint() {
        for status in [502, 503, 504, 404] {
            let address = fake::server(move |_, _, stream| {
                use std::io::Write;
                let _ = write!(stream, "HTTP/1.1 {status} Reply\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}");
            });
            let client = Client::new(&address, "walker", &fastrand::u64(..).to_string());
            let error = client.album("a").err().unwrap().to_string();
            if status == 404 {
                assert_eq!(error, "That address didn't answer like a music server. Check the address (HTTP status 404).");
            } else {
                assert_eq!(error, format!("Your music server isn't answering (HTTP status {status})."));
            }
        }
    }

    /// Design 6.3: a login the music server refuses is sent once, not by every request a
    /// cold start begins at once (Navidrome shuts a name out after five refusals in twenty
    /// seconds). Once a login has been answered, requests go side by side.
    #[test]
    fn a_refused_login_is_sent_once_whatever_is_begun_at_once() {
        use std::io::Write;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let asked = Arc::new(AtomicUsize::new(0));
        let counted = asked.clone();
        let address = fake::server(move |_, _, stream| {
            counted.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(300));
            let body = r#"{"subsonic-response":{"status":"failed","error":{"code":40,"message":"Wrong username or password"}}}"#;
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        });
        let client = Client::from_pair(&address, "someone", "salt", "token");
        let all: Vec<_> = (0..8).map(|_| { let client = client.clone(); std::thread::spawn(move || client.ping().is_err()) }).collect();
        assert!(all.into_iter().all(|one| one.join().unwrap()));
        assert_eq!(asked.load(Ordering::SeqCst), 1, "the refused login was sent more than once");
        assert!(client.refused());
        // Answered: side by side.
        let answered = Arc::new(AtomicUsize::new(0));
        let at_once = Arc::new(AtomicUsize::new(0));
        let (seen, most) = (answered.clone(), at_once.clone());
        let address = fake::server(move |_, _, stream| {
            let now = seen.fetch_add(1, Ordering::SeqCst) + 1;
            most.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(200));
            seen.fetch_sub(1, Ordering::SeqCst);
            let body = r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#;
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        });
        let client = Client::from_pair(&address, "someone", "salt", "token");
        assert!(client.ping().is_ok());
        let all: Vec<_> = (0..4).map(|_| { let client = client.clone(); std::thread::spawn(move || client.ping().is_ok()) }).collect();
        assert!(all.into_iter().all(|one| one.join().unwrap()));
        assert!(at_once.load(Ordering::SeqCst) > 1, "answered, requests should go side by side");
    }

    /// W7c item 3: a refusal seen first by the connection measurement is the login's own:
    /// the controller is told of a client that `is` the one in use, with the number and
    /// generation taken when it was seen (a same-pair hand-over after it changes neither).
    /// And a login replaced sends nothing more, from any clone of it.
    #[test]
    fn one_identity_for_a_refusal_and_a_replaced_login_sends_nothing() {
        use std::io::Write;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let asked = Arc::new(AtomicUsize::new(0));
        let counted = asked.clone();
        let address = fake::server(move |_, _, stream| {
            counted.fetch_add(1, Ordering::SeqCst);
            let body = r#"{"subsonic-response":{"status":"failed","error":{"code":40,"message":"Wrong username or password"}}}"#;
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        });
        let client = Client::from_pair(&address, "measured", "salt", "token");
        client.handed_as((4, 9));
        assert!(client.measure().is_err());
        client.handed_as((5, 9));
        let told: Vec<_> = TOLD.lock().unwrap().iter().filter(|(told, _)| told.username() == "measured").cloned().collect();
        assert_eq!(told.len(), 1);
        assert!(told[0].0.is(&client), "the measurement's refusal is the login's own");
        assert_eq!(told[0].1, (4, 9), "taken when the refusal was seen");
        assert!(client.refused());
        // A login replaced: neither it nor a clone of it sends anything more.
        let sent = asked.load(Ordering::SeqCst);
        let other = Client::from_pair(&address, "replaced", "salt", "token");
        let clone = other.clone();
        other.retire();
        assert!(clone.ping().is_err());
        assert!(clone.open_stream(&clone.stream_url("1", 0, 0), None, Duration::from_secs(10)).is_err());
        assert_eq!(asked.load(Ordering::SeqCst), sent, "a replaced login sent a request");
        assert!(!other.is(&client));
    }

    /// The review of W7, MUST 6: the first refusal held far past the old three seconds, and
    /// requests of every kind begun meanwhile (API calls, streams, covers, the measurement):
    /// the music server still sees exactly one request with the unproven login. Offline
    /// switched on wakes a waiter at once. A login proven this run never waits again, even in
    /// a client made again for it.
    #[test]
    fn one_unproven_request_however_long_its_answer_takes() {
        use std::io::Write;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let asked = Arc::new(AtomicUsize::new(0));
        let counted = asked.clone();
        let address = fake::server(move |_, _, stream| {
            counted.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(4500));
            let body = r#"{"subsonic-response":{"status":"failed","error":{"code":40,"message":"Wrong username or password"}}}"#;
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        });
        let client = Client::from_pair(&address, "someone", "salt-held", "token");
        let mut all = Vec::new();
        for kind in 0..9 {
            let client = client.clone();
            all.push(std::thread::spawn(move || match kind % 3 {
                0 => client.ping().is_err(),
                1 => client.open_stream(&client.stream_url("s1", 0, 0), None, Duration::from_secs(10)).is_err(),
                _ => client.fetch_bytes(&client.cover_url("c1", 64), 1 << 20).is_err(),
            }));
        }
        let measure = { let client = client.clone(); std::thread::spawn(move || client.measure().is_err()) };
        assert!(all.into_iter().all(|one| one.join().unwrap()));
        assert!(measure.join().unwrap());
        assert_eq!(asked.load(Ordering::SeqCst), 1, "more than one request went with the unproven login");
        assert!(client.refused());

        // Offline wakes a waiter at once.
        let address = fake::server(move |_, _, stream| {
            std::thread::sleep(Duration::from_millis(3000));
            let body = r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#;
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        });
        let client = Client::from_pair(&address, "someone", "salt-offline", "token");
        let prover = { let client = client.clone(); std::thread::spawn(move || client.ping().is_ok()) };
        std::thread::sleep(Duration::from_millis(200));
        let waiter = { let client = client.clone(); std::thread::spawn(move || { let began = std::time::Instant::now(); (client.ping().is_err(), began.elapsed()) }) };
        std::thread::sleep(Duration::from_millis(200));
        client.set_offline(true);
        let (failed, took) = waiter.join().unwrap();
        assert!(failed && took < Duration::from_millis(1500), "{took:?}");
        let _ = prover.join();

        // Proven this run: a client made again for the same pair never waits.
        let address = fake::server(move |_, _, stream| {
            std::thread::sleep(Duration::from_millis(400));
            let body = r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#;
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        });
        assert!(Client::from_pair(&address, "someone", "salt-proven", "token").ping().is_ok());
        let again = Client::from_pair(&address, "someone", "salt-proven", "token");
        assert!(again.inner.gate.proof.state.lock().unwrap().proven);
    }

    /// C78: how the stand-in answers core's check of a login: "ok", "40", a "503" asking to be
    /// tried again at once, a "redirect" elsewhere, an ok "cut" short, or "silent" (closed).
    fn answer_check(kind: &str, stream: &mut std::net::TcpStream) {
        use std::io::Write;
        let ok = r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#;
        let wrong = r#"{"subsonic-response":{"status":"failed","version":"1.16.1","error":{"code":40,"message":"Wrong username or password"}}}"#;
        let (head, body, length) = match kind {
            "ok" => ("200 OK", ok, ok.len()),
            "40" => ("200 OK", wrong, wrong.len()),
            "503" => ("503 Service Unavailable\r\nRetry-After: 0", ok, ok.len()),
            "redirect" => ("302 Found\r\nLocation: /elsewhere/rest/ping", "", 0),
            "cut" => ("200 OK", &ok[..30], ok.len()),
            _ => return,
        };
        let _ = write!(stream, "HTTP/1.1 {head}\r\nContent-Type: application/json\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}");
    }

    /// C78 (F3): only a whole Subsonic answer counts for core's check: "ok" is accepted, error
    /// 40 refused, and anything else no answer: another error, a proxy's page (even one holding
    /// a 40's words), a status that is not 2xx, a body cut short or with more after it.
    #[test]
    fn a_check_is_judged_by_a_whole_subsonic_answer_alone() {
        let (accepted, refused, no_answer) = (Some(true), Some(false), None);
        let ok: &[u8] = br#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#;
        let wrong: &[u8] = br#"{"subsonic-response":{"status":"failed","version":"1.16.1","error":{"code":40,"message":"Wrong username or password"}}}"#;
        assert_eq!(check_answer(200, ok), accepted);
        assert_eq!(check_answer(200, wrong), refused);
        let ended = [ok, b"\r\n"].concat();
        assert_eq!(check_answer(200, &ended), accepted, "a line end after the answer leaves it whole");
        let more = [ok, b"<html>"].concat();
        for code in [41, 44] {
            let body = format!(r#"{{"subsonic-response":{{"status":"failed","error":{{"code":{code},"message":"No"}}}}}}"#);
            assert_eq!(check_answer(200, body.as_bytes()), refused, "Aurral's answer to a wrong pair");
        }
        let other: &[u8] = br#"{"subsonic-response":{"status":"failed","error":{"code":0,"message":"Something went wrong"}}}"#;
        let barred: &[u8] = br#"{"subsonic-response":{"status":"failed","error":{"code":50,"message":"Not allowed"}}}"#;
        let page: &[u8] = br#"<html><body>502 Bad Gateway {"error":{"code":40,"message":"Wrong username or password"}}</body></html>"#;
        let bare: &[u8] = br#"{"status":"ok"}"#;
        for (status, body, why) in [
            (502, wrong, "a 40 behind a 502"),
            (503, ok, "an ok behind a 503"),
            (302, ok, "a redirect"),
            (200, other, "another error"),
            (200, barred, "not allowed"),
            (200, page, "a proxy's page holding a 40's words"),
            (200, &ok[..ok.len() - 3], "an ok cut short"),
            (200, &wrong[..wrong.len() - 2], "a 40 cut short"),
            (200, &more, "more after the answer"),
            (200, bare, "no Subsonic envelope"),
            (200, b"", "nothing"),
        ] {
            assert_eq!(check_answer(status, body), no_answer, "{why}");
        }
    }

    fn whole(stream: &mut std::net::TcpStream, status: &str, more: &str, body: &[u8]) {
        use std::io::Write;
        let _ = write!(stream, "HTTP/1.1 {status}\r\n{more}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len());
        let _ = stream.write_all(body);
    }

    /// Where a cover's answer leads: over HTTPS alone, and nowhere that takes a sign-in.
    #[test]
    fn a_cover_leads_to_the_servers_own_picture_or_the_archives_in_a_size_it_makes() {
        let client = Client::new("https://music.example.org", "someone", "secret");
        let at = |place: &str, size: u32| client.picture_at(&client.cover_url("album:1", size), 302, &[place.as_bytes()], size);
        assert_eq!(at("/api/image-proxy/abc?w=500", 500).as_deref(), Some("https://music.example.org/api/image-proxy/abc?w=500"));
        let front = "https://coverartarchive.org/release-group/1/front";
        assert_eq!((at(front, 500), at(front, 700)), (Some(format!("{front}-500")), Some(format!("{front}-1200"))));
        for nowhere in ["http://music.example.org/api/image-proxy/abc", "/rest/getSong?id=1", "http://pictures.example/a.jpg"] {
            assert_eq!(at(nowhere, 500), None, "{nowhere}");
        }
    }

    #[test]
    fn own_picture_matches_origin_across_case_default_port_and_trailing_slash() {
        for base in [
            "https://Music.Example.ORG",
            "https://music.example.org:443",
            "https://music.example.org/",
            "HTTPS://Music.Example.ORG:443/",
        ] {
            let client = Client::new(base, "someone", "secret");
            let place = client
                .picture_at(&client.cover_url("album:1", 500), 302, &[b"/api/image-proxy/abc?w=500"], 500)
                .unwrap();
            assert!(client.is_own_picture(&place), "{base} -> {place}");
            assert!(!client.is_own_picture("https://coverartarchive.org/release-group/1/front-500"), "{base}");
            assert!(!client.is_own_picture("https://music.example.org:8443/api/image-proxy/abc?w=500"), "{base}");
            assert!(!client.is_own_picture("https://music.example.org.evil.example/api/image-proxy/abc?w=500"), "{base}");
        }
        let high_port = Client::new("https://Name-B.Example:8443/", "someone", "secret");
        let place = high_port
            .picture_at(&high_port.cover_url("album:1", 500), 302, &[b"/api/image-proxy/abc?w=500"], 500)
            .unwrap();
        assert!(high_port.is_own_picture(&place));
        assert!(!high_port.is_own_picture("https://name-b.example/api/image-proxy/abc?w=500"));
        assert!(!high_port.is_own_picture("https://name-b.example:8444/api/image-proxy/abc?w=500"));
    }

    /// The server's own picture is asked for with nothing of the sign-in. None is one request
    /// and code 70.
    #[test]
    fn a_cover_is_one_request_and_none_is_told_from_a_fault() {
        let asked = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = asked.clone();
        let address = fake::server(move |target, _, stream| {
            seen.lock().unwrap().push(target.to_string());
            let sent = |to: &str| format!("Location: {to}\r\n");
            if target.starts_with("/api/image-proxy/") {
                whole(stream, "200 OK", "Content-Type: image/jpeg\r\n", b"picture");
            } else if target.contains("id=again") {
                whole(stream, "302 Found", &sent("/rest/getSong?id=1"), b"");
            } else if target.contains("id=plain") {
                whole(stream, "302 Found", &sent("http://pictures.example/a.jpg"), b"");
            } else if target.contains("id=here") {
                whole(stream, "200 OK", "Content-Type: image/png\r\n", b"here");
            } else if target.contains("id=busy") {
                fake::failed(stream, 0);
            } else if target.contains("id=out") {
                fake::failed(stream, 41);
            } else {
                whole(stream, "404 Not Found", "", b"");
            }
        });
        let client = Client::new(&address, "someone", "secret");
        let count = || asked.lock().unwrap().len();
        let code = |id: &str| match client.cover(id, 500) {
            Err(ApiError::Server { code, .. }) => Some(code),
            Err(_) => None,
            Ok(_) => panic!("a picture for {id}"),
        };
        assert_eq!(client.cover("here", 500).unwrap(), b"here");
        assert_eq!(client.own_picture(&format!("{address}/api/image-proxy/abc?w=500")).unwrap(), b"picture");
        assert_eq!(asked.lock().unwrap().last().unwrap(), "/api/image-proxy/abc?w=500", "nothing of the sign-in is added");
        let before = count();
        assert_eq!(code("none"), Some(70));
        assert_eq!(code("again"), None, "not another request of the music server's");
        assert_eq!(code("plain"), None, "not a picture sent in the clear");
        assert_eq!(code("busy"), Some(0), "a fault is not \"no picture\"");
        assert_eq!(count(), before + 4, "one request each");
        assert_eq!(code("out"), Some(40));
        assert!(client.refused());
        assert!(client.cover("here", 500).is_err());
        assert_eq!(count(), before + 5, "a refused sign-in is not sent again");
    }

    /// A play is sent again only where it can't have been counted.
    #[test]
    fn a_play_that_may_have_arrived_is_never_one_to_send_again() {
        use std::io::Write;
        let address = fake::server(|target, _, stream| {
            let part = |status: &str| format!("HTTP/1.1 {status}\r\nContent-Length: 6\r\nConnection: close\r\n\r\n<html>");
            let _ = match target {
                t if t.contains("id=done") => return fake::ok(stream, ""),
                t if t.contains("id=away") => return fake::failed(stream, 70),
                // (No answer at all: the connection just closes.)
                t if t.contains("id=silent") => return,
                t if t.contains("id=502") => write!(stream, "{}", part("502 Bad Gateway")),
                t if t.contains("id=503") => write!(stream, "{}", part("503 Service Unavailable")),
                t if t.contains("id=504") => write!(stream, "{}", part("504 Gateway Timeout")),
                _ => write!(stream, "{}", part("500 Internal Server Error")),
            };
        });
        let client = Client::new(&address, "someone", "secret");
        assert!(client.scrobble_at("done", 5).is_ok());
        assert!(matches!(client.scrobble_at("away", 5), Err(ApiError::Server { code: 70, .. })));
        for id in ["silent", "504", "500"] {
            assert!(matches!(client.scrobble_at(id, 5), Err(ApiError::Lost)), "{id}: it may be there");
        }
        assert!(matches!(client.scrobble_at("502", 5), Err(ApiError::Gateway(502))));
        assert!(matches!(client.scrobble_at("503", 5), Err(ApiError::Gateway(503))));
        // Nothing listens there: it never left. Nor does it in Offline mode.
        let nobody = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let gone = Client::from_pair(&format!("http://{nobody}"), "someone", "salt", "token");
        assert!(matches!(gone.scrobble_at("a", 5), Err(ApiError::Network(_))));
        client.set_offline(true);
        assert!(matches!(client.scrobble_at("done", 5), Err(ApiError::Network(_))));
    }

    /// What a cover's answer may lead to, and the size asked of the Cover Art Archive.
    #[test]
    fn a_cover_leads_only_to_a_picture() {
        let client = Client::from_pair("https://music.example/aurral", "someone", "salty", "tokened");
        let at = |place: &str, size: u32| client.picture_at(&client.cover_url("al-1", size), 302, &[place.as_bytes()], size);
        let front = "https://coverartarchive.org/release-group/0f/front";
        assert_eq!(at(front, 160), Some(format!("{front}-500")));
        assert_eq!(at(front, 500), Some(format!("{front}-500")));
        assert_eq!(at(front, 1000), Some(format!("{front}-1200")));
        assert_eq!(at("https://pictures.example/a.jpg", 500).as_deref(), Some("https://pictures.example/a.jpg"));
        assert_eq!(at("/aurral/api/image-proxy/a", 500).as_deref(), Some("https://music.example/aurral/api/image-proxy/a"));
        for place in [
            "/aurral/rest/getSong?id=1",
            "http://music.example/aurral/rest/getCoverArt?id=al-1",
            "https://pictures.example/a.jpg?t=tokened",
            "https://pictures.example/a.jpg?by=salty",
            "/nexus/api/hello",
        ] {
            assert_eq!(at(place, 500), None, "{place}");
        }
        assert_eq!(client.picture_at(&client.cover_url("al-1", 500), 302, &[], 500), None);
        assert_eq!(client.picture_at(&client.cover_url("al-1", 500), 302, &[b"https://a.example/1", b"https://a.example/2"], 500), None);
    }

    /// C78 (F1, F2, F3): core's check of a set-aside login is one GET of /rest/ping with that
    /// login: it goes although the login is set aside, is never tried again or redirected, never
    /// goes in Offline mode or once the login is replaced, and its own 40 tells no refusal (the
    /// general handling does not judge it). Core's hand of the same pair then makes the login
    /// afresh only after an accepted check.
    #[test]
    fn a_check_is_one_ping_with_the_set_aside_login() {
        let (accepted, refused, no_answer) = (Some(true), Some(false), None);
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let check = |kind: &'static str, user: &str| {
            let asked = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
            let seen = asked.clone();
            let address = fake::server(move |target, _, stream| {
                seen.lock().unwrap().push(target.to_string());
                answer_check(kind, stream);
            });
            let client = Client::from_pair(&address, user, "salt", "token");
            client.set_aside();
            let outcome = client.check_login();
            let asked = asked.lock().unwrap().clone();
            (outcome, asked, client)
        };
        for (kind, expected) in [("ok", accepted), ("40", refused), ("503", no_answer), ("redirect", no_answer), ("cut", no_answer), ("silent", no_answer)] {
            let (outcome, asked, client) = check(kind, &format!("checked-{kind}"));
            assert_eq!(outcome, expected, "{kind}");
            assert_eq!(asked.len(), 1, "{kind}: one request on the wire, not {asked:?}");
            assert!(asked[0].starts_with(&format!("/rest/ping?u=checked-{kind}&t=token&s=salt&")), "{kind}: {asked:?}");
            assert!(client.refused(), "{kind}: the check lets nothing else go");
        }
        assert!(TOLD.lock().unwrap().iter().all(|(told, _)| !told.username().starts_with("checked-")), "a refusal was told from a check");

        // Offline mode, or a login replaced: nothing goes, and that is no answer.
        let asked = Arc::new(AtomicUsize::new(0));
        let counted = asked.clone();
        let address = fake::server(move |_, _, stream| {
            counted.fetch_add(1, SeqCst);
            answer_check("ok", stream);
        });
        let offline = Client::from_pair(&address, "checked-offline", "salt", "token");
        offline.set_aside();
        offline.set_offline(true);
        assert_eq!(offline.check_login(), no_answer);
        let replaced = Client::from_pair(&address, "checked-replaced", "salt", "token");
        replaced.set_aside();
        replaced.retire();
        assert_eq!(replaced.check_login(), no_answer);
        assert_eq!(asked.load(SeqCst), 0, "a check went in Offline mode or with a replaced login");

        // Core's hand of the same pair keeps a set-aside login aside, unless a check found it
        // accepted since: then (once) it is made afresh. A refused check changes nothing.
        let (_, _, accepted) = check("ok", "checked-renewed");
        let same = Client::from_pair(accepted.server(), "checked-renewed", "salt", "token");
        assert!(!accepted.kept_for(&same), "accepted: made afresh");
        assert!(accepted.kept_for(&same), "only once for one check");
        let (_, _, refused) = check("40", "checked-still");
        assert!(refused.kept_for(&Client::from_pair(refused.server(), "checked-still", "salt", "token")));
        assert!(!same.kept_for(&Client::from_pair(same.server(), "checked-renewed", "salt", "other")), "another pair is never kept");
    }
}
