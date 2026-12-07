//! Looks for a newer release on GitHub, and downloads and runs its installer.

use crate::diagnostics::FaultShape;
use std::fs::File;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nexus_core::update::{self, DETAILS, INSTALLER, REPO, Source};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub version: String,
    /// The release's page on GitHub, for copies that can't update themselves.
    pub page: String,
    pub installer: Option<Installer>,
    /// A GitHub pre-release, offered on the beta channel only.
    pub beta: bool,
    pub chosen: update::Version,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Installer {
    pub url: String,
    pub name: String,
    pub size: u64,
    /// Hex SHA-256 of the file, when GitHub supplies one.
    pub sha256: Option<String>,
}

#[derive(Deserialize)]
struct ApiRelease {
    tag_name: String,
    #[serde(default)]
    assets: Vec<ApiAsset>,
}

/// An entry of the releases list. One GitHub sends without its flags is passed over.
#[derive(Deserialize)]
struct ListedRelease {
    #[serde(flatten)]
    release: ApiRelease,
    prerelease: bool,
    draft: bool,
    html_url: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ListEntry {
    Release(ListedRelease),
    Other(serde::de::IgnoredAny),
}

#[derive(Deserialize)]
struct ApiAsset {
    name: String,
    browser_download_url: String,
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

/// This copy was built by `scripts/release-beta`.
pub fn built_as_beta() -> bool {
    option_env!("NEXUS_BUILD_CHANNEL") == Some("beta")
}

/// The updater always sees redirects itself. Its agent carries no account credentials.
fn agent_config(roots: RootCerts) -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    let tls = TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(roots).build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .https_only(true)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(8)))
        .user_agent(concat!("NexusMusic/", env!("CARGO_PKG_VERSION")))
}

fn agent() -> ureq::Agent {
    agent_config(RootCerts::PlatformVerifier).build().into()
}

fn listed<'a>(api: &'a ApiRelease, prerelease: bool, draft: bool, page: &'a str) -> update::Listed<'a> {
    let assets = api.assets.iter().map(|asset| update::Asset {
        name: &asset.name,
        url: &asset.browser_download_url,
        size: asset.size,
        digest: asset.digest.as_deref(),
    });
    update::Listed { tag: &api.tag_name, prerelease, draft, assets: assets.collect(), page }
}

/// The offer for the release core chose, with the installer core chose (by its place).
fn release_from(api: ApiRelease, chosen: update::Chosen) -> Release {
    let (major, minor, patch) = chosen.version;
    let version = format!("{major}.{minor}.{patch}");
    let page = format!("https://github.com/{REPO}/releases/tag/v{version}");
    let installer = chosen
        .installer
        .and_then(|index| api.assets.into_iter().nth(index))
        .map(|asset| Installer {
            sha256: asset.digest.as_deref().and_then(|d| d.strip_prefix("sha256:")).map(str::to_lowercase),
            url: asset.browser_download_url,
            name: asset.name,
            size: asset.size,
        });
    Release { version, page, installer, beta: chosen.beta, chosen: chosen.version }
}

#[derive(Debug, PartialEq)]
pub enum CheckError {
    Refused,
    TimedOut,
    Request,
    Status(u16),
    RateLimited(update::RateLimit),
    InvalidRelease,
}

impl CheckError {
    pub fn fault_shape(&self) -> FaultShape {
        match self {
            Self::Refused | Self::Status(_) | Self::RateLimited(_) => FaultShape::Refused,
            Self::TimedOut => FaultShape::Timeout,
            Self::Request => FaultShape::Connection,
            Self::InvalidRelease => FaultShape::UnexpectedAnswer,
        }
    }
}

#[derive(Debug)]
pub struct DownloadError {
    pub shape: FaultShape,
    reason: String,
}

impl DownloadError {
    fn new(shape: FaultShape, reason: impl ToString) -> Self {
        Self { shape, reason: reason.to_string() }
    }
}

impl std::fmt::Display for DownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::fmt::Display for CheckError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused => f.write_str("GitHub supplied an update address the app couldn't use."),
            Self::TimedOut => f.write_str("The request to GitHub timed out."),
            Self::Request => f.write_str("The request to GitHub failed."),
            Self::Status(status) => write!(f, "GitHub answered with status {status}."),
            Self::RateLimited(limit) => f.write_str(&local_rate_limit_message(*limit)),
            Self::InvalidRelease => f.write_str("The release details couldn't be read."),
        }
    }
}

/// A manual GET chain. Each hop and the final body share one deadline. Installers
/// also bound each blocking read so a stalled transfer releases the update button.
fn get(
    agent: &ureq::Agent,
    source: Source<'_>,
    start: &str,
    deadline: Instant,
    read_idle: Option<Duration>,
) -> Result<ureq::http::Response<ureq::Body>, CheckError> {
    let mut address = source.start(start).ok_or(CheckError::Refused)?;
    let trace = matches!(source, Source::Installer { .. }) && std::env::var_os("NEXUS_TRACE").is_some();
    let mut followed = 0;
    loop {
        let started = Instant::now();
        let uri: ureq::http::Uri = address.wire().parse().map_err(|_| CheckError::Refused)?;
        if !address.matches_request(uri.scheme_str().unwrap_or_default(), uri.host().unwrap_or_default(),
            uri.port_u16().unwrap_or(443), uri.path(), uri.query())
        {
            return Err(CheckError::Refused);
        }
        let mut request = agent.get(uri);
        if matches!(source, Source::Metadata { .. }) {
            request = request.header("Accept", "application/vnd.github+json");
        }
        let remaining = deadline.checked_duration_since(Instant::now())
            .filter(|time| !time.is_zero()).ok_or(CheckError::TimedOut)?;
        let config = request.config().timeout_global(Some(remaining)).timeout_per_read(read_idle);
        let response = config.build().call().map_err(|err| {
            let reason = match err {
                ureq::Error::Timeout(_) => CheckError::TimedOut,
                _ => CheckError::Request,
            };
            if trace {
                eprintln!("[trace] update download: hop {followed} failed after {:?}: {reason}", started.elapsed());
            }
            reason
        })?;
        if trace {
            eprintln!("[trace] update download: hop {followed} answered {} in {:?}", response.status(), started.elapsed());
        }
        if Instant::now() >= deadline {
            return Err(CheckError::TimedOut);
        }
        if !response.status().is_redirection() {
            return Ok(response);
        }
        if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            return Err(CheckError::Refused);
        }
        let mut locations = response.headers().get_all("location").iter();
        let location = locations.next().and_then(|value| value.to_str().ok()).ok_or(CheckError::Refused)?;
        if locations.next().is_some() {
            return Err(CheckError::Refused);
        }
        address = source.redirect(&address, location, followed).ok_or(CheckError::Refused)?;
        followed += 1;
    }
}

/// Where a check starts: the latest release on the stable channel (as before the channels),
/// the first page of all releases on the beta channel.
fn check_url(beta: bool) -> String {
    update::WINDOWS.check_url(beta)
}

pub fn local_rate_limit_message(limit: update::RateLimit) -> String {
    limit.message(|at| local_time(at, "%-I:%M %P"))
}

fn local_time(unix_seconds: i64, format: &str) -> String {
    chrono::DateTime::from_timestamp(unix_seconds, 0)
        .map(|at| at.with_timezone(&crate::local_time::Here).format(format).to_string())
        .unwrap_or_default()
}

pub fn trace_rate_limit(limit: update::RateLimit) {
    if std::env::var_os("NEXUS_TRACE").is_some() {
        eprintln!("[trace] GitHub limited update checks until {}", local_time(limit.until(), "%-I:%M:%S %P"));
    }
}

#[derive(Debug, PartialEq)]
pub enum CheckOutcome {
    Finished(Result<Option<Release>, CheckError>),
    Held(update::RateLimit),
    Limited(update::RecordedRateLimit),
}

/// One hold for the window and its background checks, across both update channels.
#[derive(Clone, Default)]
pub struct Checker {
    backoff: Arc<Mutex<update::CheckBackoff>>,
}

impl Checker {
    pub fn before(&self, manual: bool) -> update::CheckDecision {
        self.backoff.lock().unwrap().check(chrono::Utc::now().timestamp(), manual)
    }

    pub fn automatic_retry_delay(&self) -> Option<Duration> {
        let now = chrono::Utc::now().timestamp();
        let at = self.backoff.lock().unwrap().automatic_retry_at(now)?;
        Some(Duration::from_secs((at - now) as u64))
    }

    pub fn take_automatic_retry(&self) -> bool {
        self.backoff.lock().unwrap().take_automatic_retry(chrono::Utc::now().timestamp())
    }

    pub fn check(&self, beta: bool, manual: bool) -> CheckOutcome {
        self.check_with(manual, || check_at(&agent(), DETAILS, &check_url(beta), Duration::from_secs(20), beta))
    }

    fn check_with(&self, manual: bool, fetch: impl FnOnce() -> Result<Option<Release>, CheckError>) -> CheckOutcome {
        // A response may have arrived while this check was waiting for a worker.
        if let update::CheckDecision::Show(limit) = self.before(true) {
            return CheckOutcome::Held(limit);
        }
        match fetch() {
            Err(CheckError::RateLimited(limit)) => {
                let recorded = self.backoff.lock().unwrap().remember(limit, chrono::Utc::now().timestamp(), manual);
                CheckOutcome::Limited(recorded)
            }
            result => CheckOutcome::Finished(result),
        }
    }
}

fn check_at(agent: &ureq::Agent, source: Source<'_>, start: &str, budget: Duration, beta: bool) -> Result<Option<Release>, CheckError> {
    let deadline = Instant::now() + budget;
    let response = get(agent, source, start, deadline, None)?;
    match response.status().as_u16() {
        404 => return Ok(None), // Nothing has been published yet.
        200 => {}
        status => {
            let header = |name| response.headers().get(name).map(|value| value.to_str().unwrap_or_default());
            let headers = update::RateLimitHeaders {
                remaining: header("x-ratelimit-remaining"),
                reset: header("x-ratelimit-reset"),
                retry_after: header("retry-after"),
            };
            return Err(match update::rate_limit(status, headers, chrono::Utc::now().timestamp()) {
                Some(limit) => CheckError::RateLimited(limit),
                None => CheckError::Status(status),
            });
        }
    }
    let reader = response.into_body().into_reader();
    let installed = env!("CARGO_PKG_VERSION");
    if !beta {
        let api: Result<ApiRelease, _> = serde_json::from_reader(reader);
        if Instant::now() >= deadline {
            return Err(CheckError::TimedOut);
        }
        // GitHub's latest release is never a draft or a pre-release.
        let api = api.map_err(|_| CheckError::InvalidRelease)?;
        let chosen = update::choose(&update::WINDOWS, &[listed(&api, false, false, "")], installed, false);
        return Ok(chosen.map(|chosen| release_from(api, chosen)));
    }
    let list: Result<Vec<ListEntry>, _> = serde_json::from_reader(reader);
    if Instant::now() >= deadline {
        return Err(CheckError::TimedOut);
    }
    let mut list: Vec<ListedRelease> = list
        .map_err(|_| CheckError::InvalidRelease)?
        .into_iter()
        .filter_map(|entry| match entry { ListEntry::Release(release) => Some(release), ListEntry::Other(_) => None })
        .collect();
    let view: Vec<_> = list.iter().map(|entry| listed(&entry.release, entry.prerelease, entry.draft, &entry.html_url)).collect();
    let Some(chosen) = update::choose(&update::WINDOWS, &view, installed, true) else { return Ok(None) };
    Ok(Some(release_from(list.swap_remove(chosen.index).release, chosen)))
}

const NO_CHECKSUM: &str =
    "GitHub didn't publish a checksum for this update, so it can't be checked and wasn't installed. Download it from the release page instead.";

const INSTALLER_BUDGET: Duration = Duration::from_secs(10 * 60);
const INSTALLER_READ_IDLE: Duration = Duration::from_secs(30);

/// Downloads the installer to the temporary folder, checking it against the size and
/// checksum GitHub published. `progress` is called with the fraction done.
pub fn download(installer: &Installer, progress: impl FnMut(f32)) -> Result<PathBuf, DownloadError> {
    let agent = agent_config(RootCerts::PlatformVerifier)
        .timeout_recv_response(Some(Duration::from_secs(12))).build().into();
    let deadline = Instant::now() + INSTALLER_BUDGET;
    download_with(installer, progress, || get(&agent, INSTALLER, &installer.url, deadline, Some(INSTALLER_READ_IDLE)))
}

/// A single fetch supplies the body. Only a verified file can be handed to the install action.
fn download_with(
    installer: &Installer,
    progress: impl FnMut(f32),
    fetch: impl FnOnce() -> Result<ureq::http::Response<ureq::Body>, CheckError>,
) -> Result<PathBuf, DownloadError> {
    if installer.sha256.is_none() {
        return Err(DownloadError::new(FaultShape::Refused, NO_CHECKSUM));
    }
    let response = fetch().map_err(|e| DownloadError::new(e.fault_shape(), e))?;
    if !response.status().is_success() {
        return Err(DownloadError::new(FaultShape::Refused, format!("The download failed with status {}.", response.status().as_u16())));
    }
    let name: String =
        installer.name.chars().filter(|c| c.is_ascii_alphanumeric() || "-_.".contains(*c)).collect();
    let name = if name.is_empty() { "NexusMusic-Setup.exe" } else { &name };
    // Another attempt cannot truncate this one's verified file or delete it on failure.
    let path = std::env::temp_dir().join(format!("{:016x}-{name}", fastrand::u64(..)));
    let file = File::create_new(&path).map_err(|e| DownloadError::new(FaultShape::Write, e))?;
    let verified = write_installer(file, response.into_body(), installer.size, progress)
        .and_then(|()| verify(installer, &path));
    if verified.is_err() {
        let _ = std::fs::remove_file(&path);
    }
    verified.map(|()| path)
}

fn write_installer(mut file: File, body: ureq::Body, size: u64, mut progress: impl FnMut(f32)) -> Result<(), DownloadError> {
    let mut body = body.into_reader();
    let mut buf = vec![0u8; 64 * 1024];
    let mut done: u64 = 0;
    loop {
        let n = body.read(&mut buf).map_err(|_| DownloadError::new(FaultShape::Read, "The download was interrupted."))?;
        if n == 0 {
            return Ok(());
        }
        if n as u64 > size - done {
            return Err(DownloadError::new(FaultShape::UnexpectedAnswer, "The download is larger than the release says it should be."));
        }
        file.write_all(&buf[..n]).map_err(|e| DownloadError::new(FaultShape::Write, e))?;
        done += n as u64;
        progress(done as f32 / size as f32);
    }
}

/// Checks a downloaded file against the size and checksum the release published.
fn verify(installer: &Installer, path: &std::path::Path) -> Result<(), DownloadError> {
    let mut file = File::open(path).map_err(|e| DownloadError::new(FaultShape::Read, e))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut size: u64 = 0;
    loop {
        let n = file.read(&mut buf).map_err(|e| DownloadError::new(FaultShape::Read, e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    let digest: String = hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
    // No published checksum means nothing to check against, and that isn't a pass.
    let intact = size == installer.size && installer.sha256.as_ref().is_some_and(|expected| *expected == digest);
    if intact { Ok(()) } else { Err(DownloadError::new(FaultShape::UnexpectedAnswer, "The download didn't match the published file, so it wasn't installed.")) }
}

/// Whether this copy was put in place by the installer (and so can be replaced by one).
pub fn installed_copy() -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let named = exe.file_name().is_some_and(|name| name.eq_ignore_ascii_case("NexusMusic.exe"));
    named && exe.parent().is_some_and(|dir| dir.join("Uninstall.exe").exists())
}

/// Starts the installer quietly; it replaces the program and opens the new version.
pub fn run_installer(path: &std::path::Path) -> std::io::Result<()> {
    std::process::Command::new(path).args(["/S", "/RELAUNCH"]).spawn().map(drop)
}

/// How long after an update's quit begins its installer is started even though the app's end
/// has not reached [`hand_over`]. The end's own bounds add up to about 19 s (the leave 2, the
/// saver 5, the journal 5, diagnostics 5, the Nexus component 2); a normal end takes 2 to 4 s.
pub const HANDOVER_DEADLINE: Duration = Duration::from_secs(25);

/// An update's downloaded installer, waiting for the app's end (C57). Taken once: by
/// [`hand_over`], `main`'s last step, or by the deadline's thread if the end hangs.
struct Handover {
    installer: PathBuf,
    page: String,
}

static HANDOVER: Mutex<Option<Handover>> = Mutex::new(None);

/// Holds the installer until the app's end is done, so that its saves, its journal and its
/// leave are never cut short by the installer closing the program (until C57 the installer
/// was started first and ended the app within a second, before any of them). If the end has
/// not got there within [`HANDOVER_DEADLINE`], the installer is started anyway: a copy that
/// hangs on its way out is still replaced (the installer ends a copy still running after its
/// own wait, installer/nexus-music.nsi), and is never left on this version.
pub fn hand_over_at_end(installer: PathBuf, page: String) {
    hand_over_at_end_in(&HANDOVER, Handover { installer, page }, HANDOVER_DEADLINE, start);
}

/// `main`'s last step: starts an update's installer, if one is waiting.
pub fn hand_over() {
    take_and_start(&HANDOVER, start);
}

fn start(handover: Handover) {
    if run_installer(&handover.installer).is_err() {
        // Nothing of the app is left to say so: the same file is one click away in a browser.
        open_in_browser(&handover.page);
    }
}

fn hand_over_at_end_in(
    slot: &'static Mutex<Option<Handover>>, handover: Handover, deadline: Duration, start: fn(Handover),
) {
    *slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(handover);
    let late = std::thread::Builder::new().name("update-handover".into()).spawn(move || {
        std::thread::sleep(deadline);
        take_and_start(slot, start);
    });
    if late.is_err() {
        // No thread for the deadline: start it now, as before C57, rather than risk never.
        take_and_start(slot, start);
    }
}

fn take_and_start(slot: &Mutex<Option<Handover>>, start: fn(Handover)) {
    let taken = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take();
    if let Some(handover) = taken {
        start(handover);
    }
}

pub fn open_in_browser(url: &str) {
    if !url.starts_with("https://") {
        return;
    }
    let program = if cfg!(windows) { "explorer" } else { "xdg-open" };
    let _ = std::process::Command::new(program).arg(url).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stable_channel_asks_for_what_it_asked_before() {
        assert_eq!(check_url(false), "https://api.github.com/repos/Comfydata276/nexus-music/releases/latest");
        assert_eq!(check_url(true), "https://api.github.com/repos/Comfydata276/nexus-music/releases?per_page=10");
        for beta in [false, true] {
            assert_eq!(DETAILS.start(&check_url(beta)).unwrap().wire(), check_url(beta));
        }
    }

    #[test]
    fn picks_the_installer_from_a_release() {
        let api: ApiRelease = serde_json::from_str(
            r#"{"tag_name":"v0.4.0","html_url":"https://github.com/o/r/releases/tag/v0.4.0","assets":[
                {"name":"NexusMusic-0.4.0-portable.exe","browser_download_url":"https://x/p.exe","size":5},
                {"name":"NexusMusic-Setup-0.4.0.exe","browser_download_url":"https://x/s.exe","size":9,
                 "digest":"sha256:ABCDEF"}]}"#,
        )
        .unwrap();
        let chosen = update::choose(&update::WINDOWS, &[listed(&api, false, false, "")], "0.3.0", false).unwrap();
        let release = release_from(api, chosen);
        assert!(!release.beta);
        assert_eq!(release.version, "0.4.0");
        let installer = release.installer.unwrap();
        assert_eq!(installer.name, "NexusMusic-Setup-0.4.0.exe");
        assert_eq!(installer.size, 9);
        assert_eq!(installer.sha256.as_deref(), Some("abcdef"));
    }
}

#[cfg(test)]
mod checksum_tests {
    use super::*;

    fn installer(bytes: &[u8], sha256: Option<String>) -> Installer {
        Installer {
            url: format!("https://github.com/{REPO}/releases/download/v9.9.9/NexusMusic-Setup-9.9.9.exe"),
            name: "NexusMusic-Setup-9.9.9.exe".into(),
            size: bytes.len() as u64,
            sha256,
        }
    }

    #[test]
    fn installs_only_what_matches_a_published_checksum() {
        let bytes = b"not really an installer";
        let path = std::env::temp_dir().join(format!("nexus-update-test-{}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let digest: String = Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect();
        assert!(verify(&installer(bytes, Some(digest.clone())), &path).is_ok());
        // The right size isn't enough.
        assert!(verify(&installer(bytes, Some("0".repeat(64))), &path).is_err());
        assert!(verify(&installer(bytes, None), &path).is_err());
        // The right checksum for a different length isn't either.
        assert!(verify(&Installer { size: 5, ..installer(bytes, Some(digest)) }, &path).is_err());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn will_not_fetch_an_update_with_no_checksum() {
        let error = download(&installer(b"", None), |_| {}).unwrap_err();
        assert_eq!(error.shape, FaultShape::Refused);
        assert_eq!(error.to_string(), NO_CHECKSUM);
    }
}

#[cfg(test)]
mod handover_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn handover(name: &str) -> Handover {
        Handover { installer: PathBuf::from(name), page: String::new() }
    }

    fn until(test: impl Fn() -> bool, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            if test() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        test()
    }

    #[test]
    fn the_end_starts_the_installer_once_and_the_deadline_then_finds_nothing() {
        static SLOT: Mutex<Option<Handover>> = Mutex::new(None);
        static STARTED: AtomicUsize = AtomicUsize::new(0);
        fn start(handover: Handover) {
            assert_eq!(handover.installer, PathBuf::from("setup-a.exe"));
            STARTED.fetch_add(1, Ordering::SeqCst);
        }
        hand_over_at_end_in(&SLOT, handover("setup-a.exe"), Duration::from_millis(150), start);
        assert_eq!(STARTED.load(Ordering::SeqCst), 0, "nothing is started before the end gets there");
        take_and_start(&SLOT, start);
        assert_eq!(STARTED.load(Ordering::SeqCst), 1, "the end starts it");
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(STARTED.load(Ordering::SeqCst), 1, "the deadline does not start it again");
    }

    #[test]
    fn an_end_that_hangs_still_starts_the_installer_at_the_deadline() {
        static SLOT: Mutex<Option<Handover>> = Mutex::new(None);
        static STARTED: AtomicUsize = AtomicUsize::new(0);
        fn start(_: Handover) {
            STARTED.fetch_add(1, Ordering::SeqCst);
        }
        let armed = Instant::now();
        hand_over_at_end_in(&SLOT, handover("setup-b.exe"), Duration::from_millis(100), start);
        assert!(until(|| STARTED.load(Ordering::SeqCst) == 1, Duration::from_secs(5)), "started at the deadline");
        assert!(armed.elapsed() >= Duration::from_millis(100), "not before it");
        take_and_start(&SLOT, start);
        assert_eq!(STARTED.load(Ordering::SeqCst), 1, "an end that arrives late starts nothing more");
    }

    #[test]
    fn an_end_with_no_update_waiting_starts_nothing() {
        static SLOT: Mutex<Option<Handover>> = Mutex::new(None);
        static STARTED: AtomicUsize = AtomicUsize::new(0);
        fn start(_: Handover) {
            STARTED.fetch_add(1, Ordering::SeqCst);
        }
        take_and_start(&SLOT, start);
        assert_eq!(STARTED.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_deadline_is_past_the_ends_own_bounds() {
        // The leave, the saver's flush, the journal, diagnostics and the Nexus component.
        let bounds = Duration::from_millis(2_000 + 5_000 + 5_000 + 5_000 + 2_000);
        assert!(HANDOVER_DEADLINE > bounds);
    }
}

#[cfg(test)]
mod network_tests;
