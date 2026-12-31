//! The music server, as the backend itself asks it (design 9.3; slice S9): the two questions
//! of a typed-in login's check (`ping`, then `getUser`), each a request **built whole by the
//! shared library** (`nexus_core::nexus::music::Post`) and only carried here.
//!
//! What this carries, and nothing more: one connection to the address the request names, which
//! is only ever the container's `NEXUS_MUSIC_SERVER` (plain HTTP, or HTTPS checked against this
//! machine's trusted certificates). The address people use is never asked a login's questions;
//! since A1 it is only ever *looked at* by [`MusicClient::look`] (the lead's ruling for the
//! redesigned page, replacing that of 28 Nov 15:38): one unsigned GET of the Subsonic ping, for
//! an admin's "Check now", nothing of its answer kept or logged. One POST of the request's own
//! form with no header but the four any request needs (`Host`, `Content-Type`,
//! `Content-Length`, `Connection: close`), and the answer's status and body. **No redirect is
//! followed**: a redirect is an answer like any other, which the library does not take as a
//! yes. **The answer is held to a ceiling** ([`music::ANSWER_MAX_BYTES`], its head to 16 KiB)
//! and the whole exchange to [`ASK_WITHIN`]; past either, or on any failure to connect, there
//! is no answer, which the library reads as "could not ask", never as "wrong name or password".
//!
//! Nothing of a request or an answer is written to the log or put in an error. The form, which
//! carries a token made from the password, is wiped once sent where its buffer is this
//! request's alone.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::Bytes;
use axum::http::header::{AUTHORIZATION, CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, HOST, RANGE};
use axum::http::{HeaderMap, Method, Request};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Frame, Incoming, SizeHint};
use hyper::client::conn::http1::SendRequest;
use hyper_util::rt::TokioIo;
use nexus_core::nexus::music::{self, Post};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::OwnedSemaphorePermit;
use tokio::time::Sleep;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::{self, ClientConfig, RootCertStore, pki_types::ServerName};
use zeroize::Zeroize;

/// How long one question may take, from connecting to the last byte of the answer.
pub const ASK_WITHIN: Duration = Duration::from_secs(10);
/// The largest head of an answer read (hyper's least).
const ANSWER_HEAD_MAX_BYTES: usize = 16 * 1024;

/// What the backend asks the music server with: the certificates it trusts, for a
/// `NEXUS_MUSIC_SERVER` given as HTTPS.
#[derive(Clone)]
pub struct MusicClient {
    tls: Arc<ClientConfig>,
    within: Duration,
}

/// The answer to one question: its status and its whole body, or nothing.
pub type Answered = Option<(u16, Vec<u8>)>;

/// A missing body here means the server exceeded the response limit. The
/// indexer can skip one oversized item without treating it as an outage.
pub(crate) type Detailed = Option<(u16, Option<Vec<u8>>, Option<String>)>;

fn ordinary(reply: Detailed) -> Answered {
    reply.and_then(|(status, body, _)| Some((status, body?)))
}

impl MusicClient {
    /// Trusting this machine's certificates (and `SSL_CERT_FILE`, where it is set). Also says
    /// how many were found, for the start's log.
    pub fn from_this_machine() -> (MusicClient, usize) {
        let mut roots = RootCertStore::empty();
        let found = rustls_native_certs::load_native_certs();
        let (added, _) = roots.add_parsable_certificates(found.certs);
        (MusicClient::trusting(roots), added)
    }

    pub fn trusting(roots: RootCertStore) -> MusicClient {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("ring's default protocol versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        MusicClient { tls: Arc::new(config), within: ASK_WITHIN }
    }

    /// The same, with its own time for a question (the tests').
    pub fn within(mut self, within: Duration) -> MusicClient {
        self.within = within;
        self
    }

    /// Asks the one question `post` is, and gives its answer, or nothing.
    pub async fn ask(&self, post: &Post<'_>) -> Answered {
        self.ask_at(post.address(), post.path(), post.form()).await
    }

    /// The same, from its parts (the tests' way in: only the library makes a [`Post`]).
    pub(crate) async fn ask_at(&self, address: &str, path: &str, form: &str) -> Answered {
        ordinary(self.request(address, path, Method::POST, None, "application/x-www-form-urlencoded",
            form.as_bytes(), music::ANSWER_MAX_BYTES, self.within).await)
    }

    pub(crate) async fn native(
        &self, address: &str, path: &str, method: Method, authorization: Option<&str>, body: &[u8],
    ) -> Answered {
        ordinary(self.request(address, path, method, authorization, "application/json", body, 256 * 1024,
            self.within.min(Duration::from_secs(2))).await)
    }

    /// A question about requests: its own ceiling and time, since a search waits on the
    /// catalogue behind Aurral. With what a "too many" said of when to come back.
    pub(crate) async fn catalogue(
        &self, address: &str, path: &str, method: Method, authorization: &str, body: &[u8], ceiling: usize, within: Duration,
    ) -> Detailed {
        self.request(address, path, method, Some(authorization), "application/json", body, ceiling, within).await
    }

    pub(crate) async fn lyric_read(&self, address: &str, path: &str, form: &[u8], ceiling: usize) -> Detailed {
        self.request(address, path, Method::POST, None, "application/x-www-form-urlencoded",
            form, ceiling, self.within).await
    }

    /// A question of the app's own kind (`/rest`), as whoever the form says, within its own time.
    pub(crate) async fn rest(&self, address: &str, path: &str, form: &[u8], ceiling: usize, within: Duration) -> Detailed {
        self.request(address, path, Method::POST, None, "application/x-www-form-urlencoded", form, ceiling, within).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn request(
        &self, address: &str, path: &str, method: Method, authorization: Option<&str>,
        content_type: &'static str, body: &[u8], ceiling: usize, within: Duration,
    ) -> Detailed {
        let place = Place::of(address)?;
        let mut form = Bytes::from(body.to_vec());
        let mut request = Request::builder()
            .method(method)
            .uri(format!("{}{path}", place.base))
            .header(HOST, &place.authority)
            .header(CONTENT_TYPE, content_type)
            .header(CONTENT_LENGTH, form.len())
            .header(CONNECTION, "close");
        if let Some(authorization) = authorization {
            request = request.header(AUTHORIZATION, authorization);
        }
        let request = request.body(Full::new(form.clone())).ok()?;
        let answered = tokio::time::timeout(within, async {
            let tcp = TcpStream::connect((place.connect.as_str(), place.port)).await.ok()?;
            if place.https {
                let tls = TlsConnector::from(self.tls.clone()).connect(place.name, tcp).await.ok()?;
                exchange(tls, request, ceiling).await
            } else {
                exchange(tcp, request, ceiling).await
            }
        })
        .await
        .ok()
        .flatten();
        // Wiped, where nothing else holds it any more.
        if let Ok(mut owned) = std::mem::take(&mut form).try_into_mut() {
            owned.as_mut().zeroize();
        }
        answered
    }
}

/// An address taken apart: where to connect, and what to say there.
struct Place { connect: String, port: u16, name: ServerName<'static>, https: bool, authority: String, base: String }

impl Place {
    fn of(address: &str) -> Option<Place> {
        let url = url::Url::parse(address).ok()?;
        let https = match url.scheme() { "http" => false, "https" => true, _ => return None };
        let (connect, name) = match url.host()? {
            url::Host::Domain(domain) => (domain.to_string(), ServerName::try_from(domain.to_string()).ok()?),
            url::Host::Ipv4(ip) => (ip.to_string(), ServerName::IpAddress(std::net::IpAddr::V4(ip).into())),
            url::Host::Ipv6(ip) => (ip.to_string(), ServerName::IpAddress(std::net::IpAddr::V6(ip).into())),
        };
        Some(Place {
            connect, port: url.port_or_known_default()?, name, https,
            authority: url[url::Position::BeforeHost..url::Position::AfterPort].to_string(),
            base: url.path().trim_end_matches('/').to_owned(),
        })
    }
}

/// How long a body that is passed on may say nothing.
const SILENT_WITHIN: Duration = Duration::from_secs(10);

/// An answer of which only the head was read: its body is passed on as it comes, and is never
/// here as a whole. The connection ends with it.
pub(crate) struct Opened { pub status: u16, pub headers: HeaderMap, pub body: Flowing }

pub(crate) struct Flowing {
    body: Incoming,
    silent: Option<Pin<Box<Sleep>>>,
    /// Given back when the last of it is sent, or nobody wants it any more.
    place: Option<OwnedSemaphorePermit>,
    _sender: SendRequest<Full<Bytes>>,
    _driving: Driving,
}

impl Flowing {
    pub(crate) fn with(self, place: OwnedSemaphorePermit) -> Self { Self { place: Some(place), ..self } }
}

impl hyper::body::Body for Flowing {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let this = self.get_mut();
        if let Poll::Ready(frame) = Pin::new(&mut this.body).poll_frame(cx) {
            this.silent = None;
            if frame.is_none() { this.place = None; }
            return Poll::Ready(frame.map(|frame| frame.map_err(std::io::Error::other)));
        }
        let silent = this.silent.get_or_insert_with(|| Box::pin(tokio::time::sleep(SILENT_WITHIN)));
        silent.as_mut().poll(cx).map(|()| Some(Err(std::io::ErrorKind::TimedOut.into())))
    }

    fn is_end_stream(&self) -> bool { self.body.is_end_stream() }

    fn size_hint(&self) -> SizeHint { self.body.size_hint() }
}

impl MusicClient {
    /// One `GET`, of which the answer's head is read: no redirect is followed, and the body is
    /// for whoever asked to read or to drop.
    pub(crate) async fn open(&self, address: &str, path: &str, authorization: Option<&str>, range: Option<&str>, within: Duration) -> Option<Opened> {
        let place = Place::of(address)?;
        let mut request = Request::builder().method(Method::GET).uri(format!("{}{path}", place.base))
            .header(HOST, &place.authority).header(CONNECTION, "close");
        if let Some(authorization) = authorization { request = request.header(AUTHORIZATION, authorization); }
        if let Some(range) = range { request = request.header(RANGE, range); }
        let request = request.body(Full::new(Bytes::new())).ok()?;
        tokio::time::timeout(within, async {
            let tcp = TcpStream::connect((place.connect.as_str(), place.port)).await.ok()?;
            if place.https {
                begin(TlsConnector::from(self.tls.clone()).connect(place.name, tcp).await.ok()?, request).await
            } else {
                begin(tcp, request).await
            }
        }).await.ok().flatten()
    }
}

async fn begin(io: impl AsyncRead + AsyncWrite + Unpin + Send + 'static, request: Request<Full<Bytes>>) -> Option<Opened> {
    let (mut sender, connection) = hyper::client::conn::http1::Builder::new().max_buf_size(ANSWER_HEAD_MAX_BYTES).handshake(TokioIo::new(io)).await.ok()?;
    let driving = Driving(tokio::spawn(async move { let _ = connection.await; }));
    let (head, body) = sender.send_request(request).await.ok()?.into_parts();
    let body = Flowing { body, silent: None, place: None, _sender: sender, _driving: driving };
    Some(Opened { status: head.status.as_u16(), headers: head.headers, body })
}

/// What one look at an address found (A1): no answer; an answer whose body was more than the
/// ceiling; or an answer, with its status and body.
#[derive(Debug, PartialEq, Eq)]
pub enum Looked {
    NoAnswer,
    TooLarge,
    Answer(u16, Vec<u8>),
}

impl MusicClient {
    /// A1: one GET of `path` (with its query) at `address`, an `http` or `https` address and
    /// nothing else; no redirect followed (a redirect is an answer like any other); no
    /// credential or cookie, and no header but `Host`, `Accept` and `Connection: close`; the
    /// body held to `ceiling` and the whole exchange to `within`. HTTPS is checked against this
    /// machine's certificates, as a login's questions are.
    pub async fn look(&self, address: &str, path: &str, ceiling: usize, within: Duration) -> Looked {
        let Ok(url) = url::Url::parse(address) else { return Looked::NoAnswer };
        if !matches!(url.scheme(), "http" | "https") || !url.username().is_empty() || url.password().is_some() {
            return Looked::NoAnswer;
        }
        let Some(port) = url.port_or_known_default() else { return Looked::NoAnswer };
        let (connect, name) = match url.host() {
            Some(url::Host::Domain(domain)) => match ServerName::try_from(domain.to_string()) {
                Ok(name) => (domain.to_string(), name),
                Err(_) => return Looked::NoAnswer,
            },
            Some(url::Host::Ipv4(ip)) => (ip.to_string(), ServerName::IpAddress(std::net::IpAddr::V4(ip).into())),
            Some(url::Host::Ipv6(ip)) => (ip.to_string(), ServerName::IpAddress(std::net::IpAddr::V6(ip).into())),
            None => return Looked::NoAnswer,
        };
        let authority = url[url::Position::BeforeHost..url::Position::AfterPort].to_string();
        let target = format!("{}{}", url.path().trim_end_matches('/'), path);
        let Ok(request) = Request::builder()
            .method(Method::GET)
            .uri(target)
            .header(HOST, authority)
            .header(axum::http::header::ACCEPT, "application/json")
            .header(CONNECTION, "close")
            .body(Full::new(Bytes::new()))
        else {
            return Looked::NoAnswer;
        };
        let tls = self.tls.clone();
        tokio::time::timeout(within, async move {
            let Ok(tcp) = TcpStream::connect((connect.as_str(), port)).await else { return Looked::NoAnswer };
            match url.scheme() {
                "http" => look_once(tcp, request, ceiling).await,
                _ => match TlsConnector::from(tls).connect(name, tcp).await {
                    Ok(tls) => look_once(tls, request, ceiling).await,
                    Err(_) => Looked::NoAnswer,
                },
            }
        })
        .await
        .unwrap_or(Looked::NoAnswer)
    }
}

/// One GET on its own connection: its answer, told apart from one too large.
async fn look_once(
    io: impl AsyncRead + AsyncWrite + Unpin + Send + 'static, request: Request<Full<Bytes>>, ceiling: usize,
) -> Looked {
    let Ok((mut sender, connection)) = hyper::client::conn::http1::Builder::new().max_buf_size(ANSWER_HEAD_MAX_BYTES).handshake(TokioIo::new(io)).await else {
        return Looked::NoAnswer;
    };
    let driving = Driving(tokio::spawn(async move {
        let _ = connection.await;
    }));
    let looked = async {
        let Ok(response) = sender.send_request(request).await else { return Looked::NoAnswer };
        let status = response.status().as_u16();
        match Limited::new(response.into_body(), ceiling).collect().await {
            Ok(body) => Looked::Answer(status, body.to_bytes().to_vec()),
            Err(error) if error.is::<http_body_util::LengthLimitError>() => Looked::TooLarge,
            Err(_) => Looked::NoAnswer,
        }
    }
    .await;
    drop(sender);
    drop(driving);
    looked
}

/// One request on its own connection, and its answer.
async fn exchange(
    io: impl AsyncRead + AsyncWrite + Unpin + Send + 'static, request: Request<Full<Bytes>>, ceiling: usize,
) -> Detailed {
    let (mut sender, connection) = hyper::client::conn::http1::Builder::new().max_buf_size(ANSWER_HEAD_MAX_BYTES).handshake(TokioIo::new(io)).await.ok()?;
    // The connection's driver ends with this exchange however it ends: answered, failed, or
    // dropped part-way by a deadline (the review of S9, S9-3), so no socket outlives it.
    let driving = Driving(tokio::spawn(async move {
        let _ = connection.await;
    }));
    let answered = async {
        let response = sender.send_request(request).await.ok()?;
        let status = response.status().as_u16();
        let retry = response.headers().get("retry-after").and_then(|v| v.to_str().ok()).map(str::to_owned);
        let body = match Limited::new(response.into_body(), ceiling).collect().await {
            Ok(body) => Some(body.to_bytes().to_vec()),
            Err(error) if error.is::<http_body_util::LengthLimitError>() => None,
            Err(_) => return None,
        };
        Some((status, body, retry))
    }
    .await;
    drop(sender);
    drop(driving);
    answered
}

/// A connection's driver, stopped when this is dropped.
struct Driving(tokio::task::JoinHandle<()>);

impl Drop for Driving {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(crate) mod aurral;

#[cfg(test)]
pub(crate) mod tests;
