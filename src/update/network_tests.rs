//! Real TLS and HTTP on loopback. The test-only CA signs a localhost/127.0.0.1
//! server identity. Production uses the platform trust store and fixed GitHub origins.
use super::*;
use native_tls::{Identity, TlsAcceptor};
use std::io::{BufRead, BufReader};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex, OnceLock};
use std::thread::{self, JoinHandle};

const RELEASE: &str = r#"{"tag_name":"v99.0.0","html_url":"https://anything.example/"}"#;
const BYTES: &str = "example installer";
static IDENTITY_IMPORTS: AtomicUsize = AtomicUsize::new(0);

/// Imports `loopback.p12` once per test binary and clones the shared `TlsAcceptor`.
/// On Windows, parallel `Identity::from_pkcs12` calls invoke `PFXImportCertStore` concurrently
/// for the same key (`friendlyName: loopback`), racing on the CryptoAPI key container so
/// `tls.accept` intermittently fails with `SEC_E_UNKNOWN_CREDENTIALS`.
fn acceptor() -> TlsAcceptor {
    static ACCEPTOR: OnceLock<TlsAcceptor> = OnceLock::new();
    ACCEPTOR
        .get_or_init(|| {
            IDENTITY_IMPORTS.fetch_add(1, Ordering::Relaxed);
            let identity = Identity::from_pkcs12(include_bytes!("../../tests/fixtures/update/loopback.p12"), "fixture").unwrap();
            TlsAcceptor::new(identity).unwrap()
        })
        .clone()
}

fn client(header_timeout: Duration) -> ureq::Agent {
    let ca = ureq::tls::Certificate::from_der(include_bytes!("../../tests/fixtures/update/ca.der"));
    agent_config(RootCerts::new_with_certs(&[ca])).proxy(None)
        .timeout_recv_response(Some(header_timeout)).build().into()
}

fn answer(status: &str, headers: &str, body: &str) -> String {
    format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n{headers}\r\n{body}", body.len())
}

fn redirect(location: &str) -> String {
    answer("302 Found", &format!("Location: {location}\r\n"), "")
}

struct Server {
    address: SocketAddr,
    origin: String,
    requests: Arc<Mutex<Vec<String>>>,
    errors: Arc<Mutex<Vec<String>>>,
    connections: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Server {
    fn new(reply: impl Fn(usize) -> String + Send + 'static) -> Self {
        Self::serve(move |index, stream| stream.write_all(reply(index).as_bytes()))
    }

    fn serve(reply: impl Fn(usize, &mut native_tls::TlsStream<TcpStream>) -> std::io::Result<()> + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let tls = acceptor();
        let requests: Arc<Mutex<Vec<String>>> = Arc::default();
        let errors: Arc<Mutex<Vec<String>>> = Arc::default();
        let connections = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let worker = thread::spawn({
            let requests = requests.clone();
            let errors = errors.clone();
            let connections = connections.clone();
            let stop = stop.clone();
            move || {
                for stream in listener.incoming() {
                    let stream = match stream {
                        Ok(stream) => stream,
                        Err(err) => {
                            if stop.load(Ordering::Acquire) { break }
                            // (Said once, however long it lasts; and a moment before the next go.)
                            let said = format!("tcp-accept: {err} ({err:?})");
                            let mut errors = errors.lock().unwrap();
                            if errors.last() != Some(&said) { errors.push(said) }
                            drop(errors);
                            thread::sleep(Duration::from_millis(10));
                            continue;
                        }
                    };
                    if stop.load(Ordering::Acquire) { break }
                    let conn = connections.fetch_add(1, Ordering::Relaxed) + 1;
                    if let Err(err) = stream.set_read_timeout(Some(Duration::from_secs(4))) {
                        errors.lock().unwrap().push(format!("conn {conn} set_read_timeout: {err} ({err:?})"));
                        continue;
                    }
                    // Even a plaintext request or failed TLS handshake counts as contact.
                    let mut tls = match tls.accept(stream) {
                        Ok(tls) => tls,
                        Err(err) => {
                            errors.lock().unwrap().push(format!("conn {conn} tls-accept: {err} ({err:?})"));
                            continue;
                        }
                    };
                    let mut reader = BufReader::new(&mut tls);
                    let mut request = String::new();
                    while !request.ends_with("\r\n\r\n") {
                        match reader.read_line(&mut request) {
                            Ok(0) => {
                                if !request.is_empty() && !request.ends_with("\r\n\r\n") {
                                    errors.lock().unwrap().push(format!("conn {conn} read: unexpected EOF after {} bytes", request.len()));
                                }
                                break;
                            }
                            Ok(_) => {}
                            Err(err) => {
                                errors.lock().unwrap().push(format!("conn {conn} read: {err} ({err:?})"));
                                break;
                            }
                        }
                    }
                    let index = {
                        let mut log = requests.lock().unwrap();
                        log.push(request);
                        log.len() - 1
                    };
                    if let Err(err) = reply(index, &mut tls) {
                        errors.lock().unwrap().push(format!("conn {conn} write: {err} ({err:?})"));
                    }
                }
            }
        });
        Self { address, origin: format!("https://{address}"), requests, errors, connections, stop, worker: Some(worker) }
    }

    fn summary(&self) -> String {
        thread::sleep(Duration::from_millis(200));
        let requests = self.requests.lock().unwrap().len();
        let errors = self.errors.lock().unwrap().clone();
        format!("connections={}, requests={requests}, server_errors={errors:?}", self.count())
    }

    fn assert_check(&self, label: &str, budget: Duration, expected: Result<Option<Release>, CheckError>) {
        let actual = self.check(budget);
        assert_eq!(actual, expected, "{label} ({})", self.summary());
    }

    fn check(&self, budget: Duration) -> Result<Option<Release>, CheckError> {
        check_at(&client(Duration::from_secs(4)), Source::Metadata { origin: &self.origin },
            &format!("{}/latest", self.origin), budget, false)
    }

    fn check_beta(&self) -> Result<Option<Release>, CheckError> {
        check_at(&client(Duration::from_secs(4)), Source::Metadata { origin: &self.origin },
            &format!("{}/releases?per_page=10", self.origin), Duration::from_secs(4), true)
    }

    fn installer(&self) -> Installer {
        Installer {
            url: format!("{}/{REPO}/releases/download/v99/setup.exe", self.origin),
            name: format!("example-setup-{}.exe", self.address.port()),
            size: BYTES.len() as u64,
            sha256: Some("a7983d4724b9fe87d417868083d1c6a770b8f76328dccbebc8270dce37f1beaa".into()),
        }
    }

    fn download(&self, assets: &Server, installer: &Installer, timeout: Duration) -> Result<PathBuf, String> {
        let source = Source::Installer { repository: &self.origin, assets: &[&assets.origin] };
        let agent = client(timeout);
        let mut calls = 0;
        let result = download_with(installer, |_| {}, || {
            calls += 1;
            get(&agent, source, &installer.url, Instant::now() + INSTALLER_BUDGET, Some(INSTALLER_READ_IDLE))
        });
        // The fetch function is the only downloader and consumes its single call.
        assert_eq!(calls, 1);
        result.map_err(|error| error.to_string())
    }

    fn count(&self) -> usize {
        self.connections.load(Ordering::Relaxed)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let worker = self.worker.take().unwrap();
        // Wake accept so the worker can finish. With no file to spare for the connection it is tried
        // again, for 5 s: a worker that couldn't be woken is left, not waited for without end.
        for _ in 0..250 {
            if worker.is_finished() || TcpStream::connect(self.address).is_ok() {
                return worker.join().unwrap();
            }
            thread::sleep(Duration::from_millis(20));
        }
        // (Not `eprintln`, which the test program shows only for a test that failed.)
        let _ = writeln!(std::io::stderr(), "update stand-in at {}: its thread couldn't be woken in 5 s and is left", self.address);
    }
}

/// A release as `scripts/release-beta` publishes it, as the list gives it.
fn entry(tag: &str, prerelease: bool) -> serde_json::Value {
    let v = tag.trim_start_matches('v');
    serde_json::json!({
        "tag_name": tag, "prerelease": prerelease, "draft": false,
        "html_url": format!("https://github.com/{REPO}/releases/tag/{tag}"),
        "assets": [
            {"name": format!("NexusMusic-{v}-portable.exe"), "size": 1,
             "browser_download_url": format!("https://github.com/{REPO}/releases/download/{tag}/NexusMusic-{v}-portable.exe")},
            {"name": format!("NexusMusic-Setup-{v}.exe"), "size": 9, "digest": format!("sha256:{}", "AB".repeat(32)),
             "browser_download_url": format!("https://github.com/{REPO}/releases/download/{tag}/NexusMusic-Setup-{v}.exe")}]})
}

fn list() -> String {
    let mut draft = entry("v99.2.0", true);
    draft["draft"] = true.into();
    let mut portable_only = entry("v99.1.5", true);
    portable_only["assets"].as_array_mut().unwrap().pop();
    serde_json::json!([draft, portable_only, 7, {"tag_name": "v99.1.9"},
        {"tag_name": "v99.1.8", "prerelease": "yes", "draft": false}, entry("v99.1.0", true), entry("v99.0.0", false)])
        .to_string()
}

#[test]
fn the_beta_channel_reads_the_list_and_offers_the_highest_with_an_installer() {
    let api = Server::new(|_| answer("200 OK", "", &list()));
    let release = api.check_beta().unwrap_or_else(|e| panic!("beta list check failed: {e:?} ({})", api.summary())).unwrap();
    assert_eq!(release.version, "99.1.0");
    assert!(release.beta);
    assert_eq!(release.page, format!("https://github.com/{REPO}/releases/tag/v99.1.0"));
    let installer = release.installer.unwrap();
    assert_eq!(installer.url, format!("https://github.com/{REPO}/releases/download/v99.1.0/NexusMusic-Setup-99.1.0.exe"));
    assert_eq!((installer.name.as_str(), installer.size), ("NexusMusic-Setup-99.1.0.exe", 9));
    assert_eq!(installer.sha256, Some("ab".repeat(32)));
    let log = api.requests.lock().unwrap();
    assert_eq!(log.len(), 1);
    assert!(log[0].starts_with("GET /releases?per_page=10 HTTP/1.1\r\n"));
    assert!(log[0].to_ascii_lowercase().contains("accept: application/vnd.github+json"));
}

#[test]
fn the_beta_channel_passes_over_unsound_entries_for_a_sound_older_one() {
    let mut doubled = entry("v99.0.3", true);
    let twin = doubled["assets"][1].clone();
    doubled["assets"].as_array_mut().unwrap().push(twin);
    let mut elsewhere = entry("v99.0.2", true);
    elsewhere["assets"][1]["browser_download_url"] = format!("https://github.com/{REPO}/releases/download/v99.0.1/NexusMusic-Setup-99.0.2.exe").into();
    let mut padded = entry("v99.0.04", true);
    padded["html_url"] = format!("https://github.com/{REPO}/releases/tag/v99.0.4").into();
    let mut foreign = entry("v99.0.5", true);
    foreign["html_url"] = format!("https://github.com/{REPO}/releases/tag/v99.0.1").into();
    let body = serde_json::json!([foreign, padded, doubled, elsewhere, entry("v99.0.1", true)]).to_string();
    let api = Server::new(move |i| match i {
        0 => answer("200 OK", "", &body),
        1 => answer("200 OK", "", "[]"),
        _ => answer("200 OK", "", RELEASE),
    });
    let release = api.check_beta().unwrap_or_else(|e| panic!("beta passes over unsound failed: {e:?} ({})", api.summary())).unwrap();
    assert_eq!((release.version.as_str(), release.beta), ("99.0.1", true));
    assert_eq!(api.check_beta(), Ok(None), "empty beta list ({})", api.summary());
    assert_eq!(api.check_beta(), Err(CheckError::InvalidRelease), "non-array beta list ({})", api.summary());
}

#[test]
fn the_stable_channel_reads_one_release_as_before_whatever_its_flags_say() {
    // What it accepts is what it accepted before the channels: the answer's flags are not read.
    let api = Server::new(|_| answer("200 OK", "", r#"{"tag_name":"v99.0.0","prerelease":null,"draft":"x"}"#));
    let release = api.check(Duration::from_secs(4)).unwrap_or_else(|e| panic!("stable check failed: {e:?} ({})", api.summary())).unwrap();
    assert_eq!((release.version.as_str(), release.beta), ("99.0.0", false));
}

#[test]
fn release_checks_share_a_rate_limit_across_workers() {
    let before = chrono::Utc::now().timestamp();
    let reset = before + 600;
    let api = Server::new(move |_| answer("403 Forbidden",
        &format!("X-RateLimit-Remaining: 0\r\nX-RateLimit-Reset: {reset}\r\n"), ""));
    let checker = Checker::default();
    assert!(checker.again_delay().is_zero());
    let check = || api.check(Duration::from_secs(4));
    let CheckOutcome::Limited(recorded) = checker.check_with(true, check) else {
        panic!("expected a rate limit ({})", api.summary());
    };
    let limit = recorded.limit;
    assert!(recorded.changed);
    assert_eq!(checker.automatic_retry_delay(), None);
    assert!(checker.again_delay() > Duration::from_secs(500), "a check out of turn keeps the hold too");
    assert_eq!(limit.until(), reset);
    assert_eq!(checker.before(false), update::CheckDecision::Skip);
    assert_eq!(checker.before(true), update::CheckDecision::Show(limit));
    // An already queued worker also holds back, even if it would ask the other channel.
    assert_eq!(checker.clone().check_with(false, || api.check_beta()), CheckOutcome::Held(limit));
    assert_eq!(checker.automatic_retry_delay(), None);
    assert_eq!(api.count(), 1);
    let restarted = Checker::default();
    assert_eq!(restarted.check_with(false, check), CheckOutcome::Limited(recorded));
    let retry = restarted.automatic_retry_delay().unwrap();
    assert!(!retry.is_zero() && retry <= Duration::from_secs(600));
    assert!(!restarted.take_automatic_retry());
    assert_eq!(api.count(), 2);
}

#[test]
fn retry_after_reaches_core_and_an_ordinary_forbidden_keeps_its_words() {
    let api = Server::new(|i| match i {
        0 => answer("429 Too Many Requests", "Retry-After: 120\r\n", ""),
        _ => answer("403 Forbidden", "", ""),
    });
    let before = chrono::Utc::now().timestamp();
    let Err(CheckError::RateLimited(limit)) = api.check(Duration::from_secs(4)) else {
        panic!("expected a rate limit ({})", api.summary());
    };
    assert!((before + 120..=chrono::Utc::now().timestamp() + 120).contains(&limit.until()));
    let error = api.check(Duration::from_secs(4)).unwrap_err();
    assert_eq!(error, CheckError::Status(403), "ordinary forbidden ({})", api.summary());
    assert_eq!(error.to_string(), "GitHub answered with status 403.");
}

#[test]
fn api_same_origin_redirect_returns_the_release() {
    let api = Server::new(|i| match i {
        0 => redirect("/published"),
        _ => answer("200 OK", "", RELEASE),
    });
    let release = api.check(Duration::from_secs(4)).unwrap_or_else(|e| panic!("same-origin redirect failed: {e:?} ({})", api.summary())).unwrap();
    assert_eq!(release.version, "99.0.0");
    // This is the destination used by all three browser actions, even with a foreign html_url.
    assert_eq!(release.page, format!("https://github.com/{REPO}/releases/tag/v99.0.0"));
    let log = api.requests.lock().unwrap();
    assert_eq!(log.len(), 2);
    for (request, path) in log.iter().zip(["/latest", "/published"]) {
        assert!(request.starts_with(&format!("GET {path} HTTP/1.1\r\n")));
        assert!(request.to_ascii_lowercase().contains("accept: application/vnd.github+json"));
    }
}

#[test]
fn api_refuses_downgrade_and_other_origins_before_connecting() {
    let other = Server::new(|_| answer("200 OK", "", RELEASE));
    for (label, target) in [
        ("http downgrade", other.origin.replace("https://", "http://")),
        ("other host", other.origin.replace("127.0.0.1", "localhost")),
        ("other port", other.origin.clone()), // Same host name, different port.
    ] {
        let api = Server::new(move |_| redirect(&target));
        api.assert_check(label, Duration::from_secs(4), Err(CheckError::Refused));
        assert_eq!((api.count(), other.count()), (1, 0), "{label} ({})", api.summary());
    }
}

#[test]
fn api_rejects_missing_and_ambiguous_redirect_destinations() {
    for (case, headers) in [
        ("no Location", ""),
        ("two Locations", "Location: /one\r\nLocation: /two\r\n"),
    ] {
        let api = Server::new(move |_| answer("302 Found", headers, RELEASE));
        api.assert_check(case, Duration::from_secs(4), Err(CheckError::Refused));
        assert_eq!(api.count(), 1, "{case} ({})", api.summary());
    }
}

#[test]
fn metadata_redirects_share_the_deadline_with_the_final_response() {
    // Both waits would fit separately. Together they exhaust one budget before a third GET.
    let api = Server::new(|i| {
        thread::sleep(Duration::from_millis(if i == 0 { 400 } else { 900 }));
        redirect("/next")
    });
    api.assert_check("shared metadata redirect deadline", Duration::from_millis(1100), Err(CheckError::TimedOut));
    assert_eq!(api.count(), 2, "shared deadline ({})", api.summary());
}

#[test]
fn final_metadata_body_only_has_the_remaining_time() {
    let api = Server::serve(|i, stream| {
        if i == 0 {
            thread::sleep(Duration::from_millis(400));
            stream.write_all(redirect("/published").as_bytes())
        } else {
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", RELEASE.len())?;
            stream.flush()?;
            thread::sleep(Duration::from_millis(900));
            stream.write_all(RELEASE.as_bytes())
        }
    });
    api.assert_check("final metadata body deadline", Duration::from_millis(1100), Err(CheckError::TimedOut));
    assert_eq!(api.count(), 2, "final body ({})", api.summary());
}

#[test]
fn installer_follows_one_or_five_redirects_and_refuses_the_sixth() {
    for hops in [1, 5, 6] {
        let store = Server::new(move |i| {
            if i + 1 < hops { redirect(&format!("/asset-{}", i + 2)) }
            else { answer("200 OK", "", BYTES) }
        });
        let target = format!("{}/asset-1?sig=example%2Bvalue%2F%3D&name=setup.exe", store.origin);
        let repo = Server::new(move |_| redirect(&target));
        let result = repo.download(&store, &repo.installer(), Duration::from_secs(4));
        if hops == 6 {
            assert_eq!(result.unwrap_err(), CheckError::Refused.to_string(), "hops={hops} repo=({}) store=({})", repo.summary(), store.summary());
        } else {
            let file = result.unwrap_or_else(|e| panic!("hops={hops} failed: {e} repo=({}) store=({})", repo.summary(), store.summary()));
            assert_eq!(std::fs::read(&file).unwrap(), BYTES.as_bytes());
            std::fs::remove_file(file).unwrap();
        }
        assert_eq!(repo.count(), 1);
        let requests = store.requests.lock().unwrap();
        assert_eq!(requests.len(), hops.min(5));
        assert!(requests[0].starts_with("GET /asset-1?sig=example%2Bvalue%2F%3D&name=setup.exe HTTP/1.1\r\n"));
        for (i, request) in requests.iter().enumerate().skip(1) {
            assert!(request.starts_with(&format!("GET /asset-{} HTTP/1.1\r\n", i + 1)));
        }
    }
}

#[test]
fn installer_policy_refusal_never_contacts_the_destination_or_retries() {
    let other = Server::new(|_| answer("200 OK", "", BYTES));
    for target in [other.origin.replace("https://", "http://"), other.origin.replace("127.0.0.1", "localhost")] {
        let destination = target.clone();
        let assets = Server::new(move |_| redirect(&destination));
        let store_url = assets.origin.clone();
        let repo = Server::new(move |_| redirect(&store_url));
        assert_eq!(
            repo.download(&assets, &repo.installer(), Duration::from_secs(4)).unwrap_err(),
            CheckError::Refused.to_string(),
            "target={target} repo=({}) assets=({})",
            repo.summary(),
            assets.summary()
        );
        assert_eq!((repo.count(), assets.count(), other.count()), (1, 1, 0));
    }
}

#[test]
fn installer_timeout_ends_after_the_single_fetch() {
    let repo = Server::new(|_| {
        thread::sleep(Duration::from_millis(800));
        answer("200 OK", "", BYTES)
    });
    let store = Server::new(|_| answer("200 OK", "", BYTES));
    assert_eq!(
        repo.download(&store, &repo.installer(), Duration::from_millis(350)).unwrap_err(),
        CheckError::TimedOut.to_string(),
        "repo=({}) store=({})",
        repo.summary(),
        store.summary()
    );
    assert_eq!((repo.count(), store.count()), (1, 0));
}

#[test]
fn stalled_installer_body_is_cancelled_by_either_limit() {
    // In each case only one deadline can expire before the server finishes its safety wait.
    let short = Duration::from_millis(800);
    let long = Duration::from_secs(30);
    for (budget, idle) in [(long, short), (short, long)] {
        let (resume, wait) = std::sync::mpsc::channel::<()>();
        let repo = Server::serve(move |_, stream| {
            let (first, rest) = BYTES.split_at(BYTES.len() / 2);
            let header = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{first}", BYTES.len());
            stream.write_all(header.as_bytes())?;
            stream.flush()?;
            let _ = wait.recv_timeout(Duration::from_secs(10));
            stream.write_all(rest.as_bytes())
        });
        let source = Source::Installer { repository: &repo.origin, assets: &[] };
        let installer = repo.installer();
        let agent = client(long);
        let mut progress = 0.0;
        let result = download_with(&installer, |fraction| progress = fraction, || {
            get(&agent, source, &installer.url, Instant::now() + budget, Some(idle))
        });
        let _ = resume.send(());
        assert!(progress > 0.0 && progress < 1.0, "the installer must have stalled mid-body ({})", repo.summary());
        assert_eq!(result.unwrap_err().to_string(), "The download was interrupted.", "({})", repo.summary());
        assert_eq!(repo.count(), 1);
        assert!(!std::env::temp_dir().read_dir().unwrap().flatten()
            .any(|entry| entry.file_name().to_string_lossy().ends_with(&installer.name)));
    }
}

#[test]
fn wrong_size_or_digest_leaves_no_installer_to_launch() {
    let repo = Server::new(|_| answer("200 OK", "", BYTES));
    let store = Server::new(|_| answer("200 OK", "", BYTES));
    for installer in [
        Installer { size: BYTES.len() as u64 + 1, ..repo.installer() },
        Installer { size: BYTES.len() as u64 - 1, ..repo.installer() },
        Installer { sha256: Some("0".repeat(64)), ..repo.installer() },
    ] {
        assert!(repo.download(&store, &installer, Duration::from_secs(4)).is_err());
        assert!(!std::env::temp_dir().read_dir().unwrap().flatten()
            .any(|entry| entry.file_name().to_string_lossy().ends_with(&installer.name)));
    }
    assert_eq!((repo.count(), store.count()), (3, 0));
}

/// UPDATE-TEST-TLS: starting many loopback stand-ins at the exact same moment must share a
/// single imported `TlsAcceptor` and never fail TLS accept (on Windows, concurrent
/// `Identity::from_pkcs12` imports of `loopback.p12` race on the CryptoAPI key container and
/// fail `tls.accept` with `SEC_E_UNKNOWN_CREDENTIALS`).
#[test]
fn concurrent_stand_ins_share_the_loopback_acceptor_without_tls_failures() {
    const WORKERS: usize = 8;
    const ROUNDS: usize = 4;
    let mut failures = Vec::new();
    for round in 0..ROUNDS {
        let start = Arc::new(Barrier::new(WORKERS));
        let handles: Vec<_> = (0..WORKERS)
            .map(|worker| {
                let start = start.clone();
                thread::spawn(move || -> Option<String> {
                    start.wait();
                    let api = Server::new(|_| answer("200 OK", "", RELEASE));
                    match api.check(Duration::from_secs(4)) {
                        Ok(Some(release)) if release.version == "99.0.0" => {
                            let errors = api.errors.lock().unwrap().clone();
                            if errors.is_empty() {
                                None
                            } else {
                                Some(format!("round {round} worker {worker} server_errors: {errors:?}"))
                            }
                        }
                        other => Some(format!(
                            "round {round} worker {worker}: got {other:?} ({})",
                            api.summary()
                        )),
                    }
                })
            })
            .collect();
        for handle in handles {
            if let Some(failure) = handle.join().unwrap() {
                failures.push(failure);
            }
        }
    }
    assert!(failures.is_empty(), "concurrent loopback TLS failures:\n{}", failures.join("\n"));
    assert_eq!(
        IDENTITY_IMPORTS.load(Ordering::Relaxed),
        1,
        "loopback.p12 must be imported once per test binary, not per Server::serve"
    );
}
