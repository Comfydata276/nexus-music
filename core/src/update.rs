//! The updater's decisions, for both apps (C35): which origins it may contact, which release
//! to offer and which file to install. What differs between the apps is a [`Project`]: its
//! repository, its origins and the one name its release's file may have. The URL checked is
//! the one the app sends.
use crate::origin::Address;

/// The one name a release's file may have: `{prefix}{major}.{minor}.{patch}{suffix}`. A file
/// "looks like one" (the doubled-file rule) when its name, in any case, ends with `suffix` and
/// contains `marker`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssetName<'a> {
    pub prefix: &'a str,
    pub suffix: &'a str,
    pub marker: &'a str,
}

/// One app's releases: its GitHub repository (`owner/name`), the origin of its release pages
/// and download links (`site`), the API's origin, the asset stores a download may be sent on
/// to, the name of its file, and whether its Stable channel holds a release to the same rules
/// as Beta (`strict_stable`: a canonical tag, its own page, exactly one sound file; a release
/// without one is never offered), and whether a release needs a [`version_code`].
///
/// The fields are public so that an app can point a debug build at a stand-in for GitHub. Core
/// cannot tell a debug build from a release: **an app's binding builds a `Project` other than
/// [`WINDOWS`] or [`ANDROID`] only in its debug builds**, and must show that it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Project<'a> {
    pub repository: &'a str,
    pub site: &'a str,
    pub api: &'a str,
    pub assets: &'a [&'a str],
    pub asset: AssetName<'a>,
    pub strict_stable: bool,
    /// Releases need a [`version_code`] (the phone's installs are ordered by it).
    pub version_codes: bool,
}

// GitHub's release-asset origin observed for 0.40.13 and its previous asset origin.
const GITHUB_ASSETS: &[&str] = &["https://release-assets.githubusercontent.com", "https://objects.githubusercontent.com"];

/// The Windows app: its rules as before the projects, byte for byte.
pub const WINDOWS: Project<'static> = Project {
    repository: "Comfydata276/nexus-music",
    site: "https://github.com",
    api: "https://api.github.com",
    assets: GITHUB_ASSETS,
    asset: AssetName { prefix: "NexusMusic-Setup-", suffix: ".exe", marker: "setup" },
    strict_stable: false,
    version_codes: false,
};

/// The phone: its own repository, the same GitHub origins, an APK, and Stable as strict as Beta.
pub const ANDROID: Project<'static> = Project {
    repository: "Comfydata276/nexus-music-android",
    site: "https://github.com",
    api: "https://api.github.com",
    assets: GITHUB_ASSETS,
    asset: AssetName { prefix: "NexusMusic-Android-", suffix: ".apk", marker: "" },
    strict_stable: true,
    version_codes: true,
};

/// Windows' repository, origins and installer rule, as named before the projects.
pub const REPO: &str = WINDOWS.repository;
pub const DETAILS: Source<'static> = WINDOWS.details();
pub const INSTALLER: Source<'static> = Source::Installer { repository: WINDOWS.site, assets: WINDOWS.assets };

impl<'a> Project<'a> {
    /// Where release metadata may come from: the API's origin.
    pub const fn details(&self) -> Source<'a> {
        Source::Metadata { origin: self.api }
    }

    /// Where a download may start (this repository's download links) and go on to.
    pub const fn download(&self) -> Source<'a> {
        Source::Download { site: self.site, repository: self.repository, assets: self.assets }
    }

    /// Where a check starts: the latest release on the stable channel, the first page of all
    /// releases on the beta channel.
    pub fn check_url(&self, beta: bool) -> String {
        if beta {
            format!("{}/repos/{}/releases?per_page={LIST_PAGE}", self.api, self.repository)
        } else {
            format!("{}/repos/{}/releases/latest", self.api, self.repository)
        }
    }

    /// Whether a file of a release looks like this app's (the doubled-file rule).
    pub fn looks_like_file(&self, name: &str) -> bool {
        let name = name.to_lowercase();
        name.ends_with(&self.asset.suffix.to_lowercase()) && name.contains(&self.asset.marker.to_lowercase())
    }

    /// The one name a release's file may have.
    pub fn file_name(&self, (major, minor, patch): Version) -> String {
        format!("{}{major}.{minor}.{patch}{}", self.asset.prefix, self.asset.suffix)
    }

    /// A release's own page.
    pub fn release_page(&self, tag: &str) -> String {
        format!("{}/{}/releases/tag/{tag}", self.site, self.repository)
    }

    fn download_url(&self, (major, minor, patch): Version, name: &str) -> String {
        format!("{}/{}/releases/download/v{major}.{minor}.{patch}/{name}", self.site, self.repository)
    }
}

#[derive(Clone, Copy)]
pub enum Source<'a> {
    Metadata { origin: &'a str },
    /// Windows' installer, as before the projects: `repository` is the origin of
    /// `Comfydata276/nexus-music`'s download links ([`REPO`]).
    Installer { repository: &'a str, assets: &'a [&'a str] },
    /// A project's download (C35): `site` is the origin of its download links and
    /// `repository` its `owner/name`.
    Download { site: &'a str, repository: &'a str, assets: &'a [&'a str] },
}

impl Source<'_> {
    /// Metadata starts on the API. An installer must start at this project's download link,
    /// even though a later hop may go to the asset store.
    pub fn start(self, address: &str) -> Option<Address> {
        // Address discards fragments. The updater refuses them even on its initial URL.
        if address.contains('#') {
            return None;
        }
        let url = Address::parse(address).ok()?;
        let start = match self {
            Self::Installer { repository: site, .. } => Some((site, REPO)),
            Self::Download { site, repository, .. } => Some((site, repository)),
            Self::Metadata { .. } => None,
        };
        if let Some((site, repository)) = start {
            let path = format!("/{repository}/releases/download/");
            if !address.starts_with(&format!("{site}{path}")) || !url.path().starts_with(&path)
            {
                return None;
            }
        }
        self.checked(url)
    }

    /// Resolve against the actual address that answered, including for a scheme-relative hop.
    pub fn redirect(self, current: &Address, location: &str, followed: usize) -> Option<Address> {
        if followed >= 5 || location.is_empty() || location.contains('#') {
            return None;
        }
        self.checked(current.resolve(location).ok()?)
    }

    fn checked(self, address: Address) -> Option<Address> {
        let origin = address.origin().to_string();
        let allowed = match self {
            Self::Metadata { origin: api } => origin == api,
            Self::Installer { repository: site, assets } | Self::Download { site, assets, .. } => {
                origin == site || assets.contains(&origin.as_str())
            }
        };
        allowed.then_some(address)
    }
}

/// How many releases a check with betas on reads: GitHub's first page, newest first.
/// Each release is published with a version above the last, so the newest are the highest;
/// ten leaves room for a run of drafts, broken tags or betas without an installer. GitHub's
/// own default is 30; each entry is about 6 KB.
pub const LIST_PAGE: u32 = 10;

/// Major, minor and patch, compared as numbers.
pub type Version = (u32, u32, u32);

/// Splits "v1.2.3" into its numbers. Anything else ("1.2", "1.2.3-rc1", "nightly") is not a version.
pub fn version(text: &str) -> Option<Version> {
    let mut parts = text.trim().trim_start_matches('v').splitn(3, '.');
    let mut next = || parts.next()?.trim().parse::<u32>().ok();
    Some((next()?, next()?, next()?))
}

/// A tag as the release scripts make it: "v" and three plain numbers, without leading zeros
/// or anything after. The beta channel takes no other ("v0.41.006", "vv0.41.6", "v+0.41.6").
pub fn canonical(tag: &str) -> Option<Version> {
    let mut parts = tag.strip_prefix('v')?.split('.');
    let mut next = || {
        let part = parts.next()?;
        let plain = !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()) && (part == "0" || !part.starts_with('0'));
        plain.then(|| part.parse::<u32>().ok()).flatten()
    };
    let found = (next()?, next()?, next()?);
    parts.next().is_none().then_some(found)
}

/// The asset an installed copy of the Windows app can update itself with.
pub fn is_installer(name: &str) -> bool {
    WINDOWS.looks_like_file(name)
}

/// The largest version code Android accepts.
pub const ANDROID_MAX_VERSION_CODE: u32 = 2_100_000_000;

/// The phone's version code for a version: major x 1,000,000 + minor x 1,000 + patch. None
/// when the minor or patch is 1,000 or more (it would collide), or the code is above Android's
/// limit (`ANDROID_MAX_VERSION_CODE`: such a release could never be installed, and offering it
/// would hide the real ones). The phone's build computes the same number, and checks a
/// downloaded APK's code is this one. Windows never asks for one.
pub fn version_code((major, minor, patch): Version) -> Option<u32> {
    if minor >= 1_000 || patch >= 1_000 {
        return None;
    }
    major.checked_mul(1_000_000)?.checked_add(minor * 1_000 + patch).filter(|code| *code <= ANDROID_MAX_VERSION_CODE)
}

/// One asset of a release as GitHub lists it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Asset<'a> {
    pub name: &'a str,
    /// Its `browser_download_url`.
    pub url: &'a str,
    pub size: u64,
    /// "sha256:<hex>", when GitHub gives one.
    pub digest: Option<&'a str>,
}

/// One release as GitHub lists it: its tag, its two flags and its assets.
#[derive(Debug, Clone, Default)]
pub struct Listed<'a> {
    pub tag: &'a str,
    pub prerelease: bool,
    pub draft: bool,
    pub assets: Vec<Asset<'a>>,
    /// Its `html_url`; on the beta channel it must be this release's own page.
    pub page: &'a str,
}

/// The release to offer: its place in the list, its version, whether it is a beta, and
/// the asset to install (its place in `assets`), if there is one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chosen {
    pub index: usize,
    pub version: Version,
    pub beta: bool,
    pub installer: Option<usize>,
}

/// The installer a release offers on Windows' stable channel, as before the channels: the
/// first asset that looks like one. Its checksum is required later, by the download.
fn first_installer(project: &Project<'_>, entry: &Listed<'_>) -> Option<usize> {
    entry.assets.iter().position(|asset| project.looks_like_file(asset.name))
}

/// On the beta channel (and, with `strict_stable`, on Stable) a release counts only with
/// exactly one file that looks like the project's, and that one named for its version, with a
/// size, a SHA-256 and this repository's download address.
pub fn beta_installer(project: &Project<'_>, entry: &Listed<'_>, version: Version) -> Option<usize> {
    let mut installers = entry.assets.iter().enumerate().filter(|(_, asset)| project.looks_like_file(asset.name));
    let (index, asset) = installers.next()?;
    if installers.next().is_some() {
        return None;
    }
    let name = project.file_name(version);
    let url = project.download_url(version, &name);
    let digest = asset.digest.and_then(|digest| digest.strip_prefix("sha256:"));
    let hex = digest.is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()));
    (asset.name == name && asset.url == url && asset.size > 0 && hex).then_some(index)
}

/// The highest version above `installed` among `listed`, for `project`. Drafts and
/// unreadable tags never count.
/// - With `beta` off (the stable channel's one latest release) and a project without
///   `strict_stable` (Windows), the rules are those from before the channels: a release is
///   offered even without an installer (its page opens).
/// - With `beta` on (the first page of all releases), or `strict_stable` (the phone), a
///   candidate needs a canonical tag, its own page, and exactly one sound file
///   (`beta_installer`); betas (GitHub's pre-releases) count only with `beta` on.
/// - A project with `version_codes` (the phone) also passes over a version that has none.
///
/// On a tie the release wins, then the earlier entry.
pub fn choose(project: &Project<'_>, listed: &[Listed<'_>], installed: &str, beta: bool) -> Option<Chosen> {
    let installed = version(installed)?;
    let strict = beta || project.strict_stable;
    let mut best: Option<Chosen> = None;
    for (index, entry) in listed.iter().enumerate() {
        if entry.draft || (entry.prerelease && !beta) {
            continue;
        }
        let found = if strict {
            canonical(entry.tag).filter(|_| entry.page == project.release_page(entry.tag))
        } else {
            version(entry.tag)
        };
        let Some(found) = found else { continue };
        if found <= installed || (project.version_codes && version_code(found).is_none()) {
            continue;
        }
        let installer = if strict {
            match beta_installer(project, entry, found) {
                Some(installer) => Some(installer),
                None => continue,
            }
        } else {
            first_installer(project, entry)
        };
        let better = match best {
            None => true,
            Some(best) => found > best.version || (found == best.version && best.beta && !entry.prerelease),
        };
        if better {
            best = Some(Chosen { index, version: found, beta: entry.prerelease, installer });
        }
    }
    best
}

/// The three rate-limit headers read from a release metadata response.
#[derive(Debug, Clone, Copy, Default)]
pub struct RateLimitHeaders<'a> {
    pub remaining: Option<&'a str>,
    pub reset: Option<&'a str>,
    pub retry_after: Option<&'a str>,
}

const MAX_RATE_LIMIT_SECONDS: i64 = 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimit {
    until: i64,
}

impl RateLimit {
    /// The first instant a check may be sent again, in Unix seconds.
    pub fn until(self) -> i64 {
        self.until
    }

    /// Formats the deadline in the device's local time. Round up to a whole minute
    /// so the time shown cannot ask the listener to try too soon.
    pub fn message(self, local_time: impl FnOnce(i64) -> String) -> String {
        let minute = self.until.saturating_add((60 - self.until.rem_euclid(60)) % 60);
        format!(
            "GitHub is limiting requests from your network just now. Try again after {}.",
            local_time(minute),
        )
    }
}

fn header_seconds(value: Option<&str>) -> Option<i64> {
    let value = value?.trim();
    if !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

/// Interpret a release metadata response at `now` (Unix seconds). A 403 or 429
/// needs an exhausted quota or a Retry-After header. Use the longer hint when
/// both apply, capped at one hour. Reset is relevant only for an exhausted quota.
/// When neither hint gives a future time, wait one minute before asking again.
pub fn rate_limit(status: u16, headers: RateLimitHeaders<'_>, now: i64) -> Option<RateLimit> {
    let exhausted = header_seconds(headers.remaining) == Some(0);
    if !matches!(status, 403 | 429) || (!exhausted && headers.retry_after.is_none()) {
        return None;
    }
    let retry = header_seconds(headers.retry_after).map(|seconds| now.saturating_add(seconds));
    let reset = exhausted.then(|| header_seconds(headers.reset)).flatten();
    let until = retry.max(reset).filter(|until| *until > now)
        .unwrap_or_else(|| now.saturating_add(60))
        .min(now.saturating_add(MAX_RATE_LIMIT_SECONDS));
    Some(RateLimit { until })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckDecision {
    Request,
    Skip,
    Show(RateLimit),
}

/// The effective hold after a real HTTP reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordedRateLimit {
    pub limit: RateLimit,
    /// The reply established or extended the hold.
    pub changed: bool,
}

/// How long after a check another may be made out of turn ([`CheckBackoff::again_at`]), and how
/// long after one that got no answer (the PC's network was not up yet, say).
const AGAIN_SECONDS: i64 = 600;
const AGAIN_AFTER_NO_ANSWER_SECONDS: i64 = 60;

/// The last check sent: when, and whether a list of releases came back.
#[derive(Debug, Clone, Copy)]
struct LastCheck {
    at: i64,
    answered: bool,
}

/// In-memory hold shared by all update channels and triggers for this run of the app.
#[derive(Debug, Default)]
pub struct CheckBackoff {
    limit: Option<RateLimit>,
    retry_automatic: bool,
    last: Option<LastCheck>,
}

impl CheckBackoff {
    fn active_limit(&self, now: i64) -> Option<RateLimit> {
        // A clock set back beyond the bound expires the hold too.
        self.limit.filter(|limit| limit.until() > now && limit.until() <= now.saturating_add(MAX_RATE_LIMIT_SECONDS))
    }

    pub fn check(&mut self, now: i64, manual: bool) -> CheckDecision {
        self.limit = self.active_limit(now);
        match self.limit {
            Some(limit) if manual => CheckDecision::Show(limit),
            Some(_) => CheckDecision::Skip,
            None => CheckDecision::Request,
        }
    }

    /// Record a real limited reply. An overlapping response can extend the hold.
    /// Only an automatic reply can create a retry, and it follows the effective deadline.
    pub fn remember(&mut self, limit: RateLimit, now: i64, manual: bool) -> RecordedRateLimit {
        let previous = self.active_limit(now);
        let limit = previous.filter(|previous| previous.until() > limit.until()).unwrap_or(limit);
        self.limit = Some(limit);
        self.retry_automatic |= !manual;
        RecordedRateLimit { limit, changed: previous != Some(limit) }
    }

    /// A check is being sent.
    pub fn sent(&mut self, now: i64) {
        self.last = Some(LastCheck { at: now, answered: false });
    }

    /// The check last sent was answered with what is published.
    pub fn answered(&mut self) {
        if let Some(last) = &mut self.last {
            last.answered = true;
        }
    }

    /// The Unix time from which a check out of turn may be made: now, or later. The ordinary ones
    /// are hours apart. One out of turn is for somebody who can't sign in, or whose Offline mode
    /// has just ended: what repairs signing in may have been published since, or the last check
    /// may never have got out. However often it is asked for, checks stay their distance apart, and
    /// GitHub's hold is kept.
    pub fn again_at(&self, now: i64) -> i64 {
        let held = self.active_limit(now).map_or(now, RateLimit::until);
        // (A last check in the future: the clock was set back.)
        let spaced = self.last.filter(|last| last.at <= now).map_or(now, |last| {
            last.at.saturating_add(if last.answered { AGAIN_SECONDS } else { AGAIN_AFTER_NO_ANSWER_SECONDS })
        });
        now.max(held).max(spaced)
    }

    /// The pending automatic retry's Unix time. If the hold expired, it is due now.
    pub fn automatic_retry_at(&self, now: i64) -> Option<i64> {
        self.retry_automatic.then(|| self.active_limit(now).map_or(now, RateLimit::until))
    }

    /// Consume the due retry once, whether the timer fires or another automatic check starts.
    pub fn take_automatic_retry(&mut self, now: i64) -> bool {
        let due = self.automatic_retry_at(now) == Some(now);
        if due {
            self.retry_automatic = false;
        }
        due
    }
}

#[cfg(test)]
mod rate_limit_tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    #[test]
    fn exhausted_quota_uses_the_reset_time() {
        let headers = RateLimitHeaders { remaining: Some("0"), reset: Some("1800000120"), retry_after: None };
        assert_eq!(rate_limit(403, headers, NOW).unwrap().until(), NOW + 120);
        assert_eq!(rate_limit(200, headers, NOW), None);
    }

    #[test]
    fn retry_after_can_signal_a_limit_with_quota_remaining() {
        let headers = RateLimitHeaders { remaining: Some("3"), reset: Some("1800000900"), retry_after: Some("30") };
        for status in [403, 429] {
            assert_eq!(rate_limit(status, headers, NOW).unwrap().until(), NOW + 30);
        }
        let exhausted = RateLimitHeaders { remaining: Some("0"), ..headers };
        assert_eq!(rate_limit(429, exhausted, NOW).unwrap().until(), NOW + 900);
    }

    #[test]
    fn a_status_without_a_rate_limit_signal_is_unchanged() {
        for remaining in [None, Some("5"), Some("unknown")] {
            let headers = RateLimitHeaders { remaining, reset: Some("1800000060"), retry_after: None };
            assert_eq!(rate_limit(403, headers, NOW), None);
            assert_eq!(rate_limit(429, headers, NOW), None);
        }
    }

    #[test]
    fn a_past_reset_uses_the_fallback_and_distant_hints_are_capped() {
        let headers = RateLimitHeaders { remaining: Some("0"), reset: Some("1799999999"), retry_after: None };
        assert_eq!(rate_limit(403, headers, NOW).unwrap().until(), NOW + 60);
        let headers = RateLimitHeaders { reset: Some("1800086400"), ..headers };
        assert_eq!(rate_limit(403, headers, NOW).unwrap().until(), NOW + 3600);
        let headers = RateLimitHeaders { retry_after: Some("9223372036854775807"), ..Default::default() };
        assert_eq!(rate_limit(429, headers, NOW).unwrap().until(), NOW + 3600);
    }

    #[test]
    fn confirmed_limits_with_unusable_timing_wait_one_minute() {
        for hint in [None, Some("bad"), Some("-62"), Some(""), Some("999999999999999999999")] {
            let headers = RateLimitHeaders { remaining: Some("0"), reset: hint, retry_after: hint };
            assert_eq!(rate_limit(403, headers, NOW).unwrap().until(), NOW + 60);
        }
        let headers = RateLimitHeaders { retry_after: Some("bad"), ..Default::default() };
        assert_eq!(rate_limit(429, headers, NOW).unwrap().until(), NOW + 60);
    }

    #[test]
    fn both_triggers_wait_until_the_deadline_and_a_restart_forgets() {
        let mut backoff = CheckBackoff::default();
        let headers = RateLimitHeaders { retry_after: Some("119"), ..Default::default() };
        let limit = rate_limit(429, headers, NOW).unwrap();
        backoff.remember(limit, NOW, true);
        let earlier = rate_limit(429, headers, NOW - 1).unwrap();
        assert_eq!(backoff.remember(earlier, NOW, true).limit, limit);
        let until = limit.until();
        assert_eq!(backoff.check(until - 1, false), CheckDecision::Skip);
        assert_eq!(backoff.check(until - 1, true), CheckDecision::Show(limit));
        for manual in [false, true] {
            assert_eq!(backoff.check(until, manual), CheckDecision::Request);
            assert_eq!(backoff.check(until + 1, manual), CheckDecision::Request);
            assert_eq!(CheckBackoff::default().check(until - 1, manual), CheckDecision::Request);
        }
        assert_eq!(limit.message(|at| {
            assert_eq!(at, NOW + 120);
            "10:28 pm".to_string()
        }), "GitHub is limiting requests from your network just now. Try again after 10:28 pm.");
    }

    #[test]
    fn only_a_limited_automatic_check_owes_one_retry_at_the_effective_deadline() {
        let mut backoff = CheckBackoff::default();
        let limited = |seconds| rate_limit(429, RateLimitHeaders { retry_after: Some(seconds), ..Default::default() }, NOW).unwrap();
        let first = limited("120");
        assert!(backoff.remember(first, NOW, true).changed);
        assert_eq!(backoff.automatic_retry_at(NOW), None);
        assert!(!backoff.remember(first, NOW, false).changed);
        assert_eq!(backoff.automatic_retry_at(NOW), Some(first.until()));
        assert!(!backoff.take_automatic_retry(first.until() - 1));

        let later = limited("180");
        assert!(backoff.remember(later, NOW, true).changed);
        assert!(!backoff.remember(first, NOW, false).changed);
        assert_eq!(backoff.automatic_retry_at(first.until()), Some(later.until()));
        assert!(backoff.take_automatic_retry(later.until()));
        assert!(!backoff.take_automatic_retry(later.until()));
        assert_eq!(backoff.automatic_retry_at(later.until()), None);

        let next = rate_limit(429, RateLimitHeaders { retry_after: Some("120"), ..Default::default() }, later.until()).unwrap();
        assert!(backoff.remember(next, later.until(), false).changed);
        assert_eq!(backoff.automatic_retry_at(later.until()), Some(next.until()));
    }

    #[test]
    fn a_check_out_of_turn_keeps_its_distance_from_the_last_one() {
        let mut backoff = CheckBackoff::default();
        assert_eq!(backoff.again_at(NOW), NOW, "none was made in this run (Offline mode)");
        backoff.sent(NOW);
        assert_eq!(backoff.again_at(NOW + 5), NOW + 60, "no answer yet, or none that came");
        assert_eq!(backoff.again_at(NOW + 60), NOW + 60);
        assert_eq!(backoff.again_at(NOW + 90), NOW + 90, "long enough ago: at once");
        backoff.answered();
        assert_eq!(backoff.again_at(NOW + 90), NOW + 600, "it said what is published");
        assert_eq!(backoff.again_at(NOW + 7000), NOW + 7000);
        // Each one sent counts from its own time, whatever the one before it brought.
        backoff.sent(NOW + 7000);
        assert_eq!(backoff.again_at(NOW + 7001), NOW + 7060);
        // GitHub's hold is kept when it is the longer.
        let limit = |seconds| rate_limit(429, RateLimitHeaders { retry_after: Some(seconds), ..Default::default() }, NOW + 7000).unwrap();
        backoff.remember(limit("30"), NOW + 7000, true);
        assert_eq!(backoff.again_at(NOW + 7001), NOW + 7060);
        backoff.remember(limit("900"), NOW + 7000, true);
        assert_eq!(backoff.again_at(NOW + 7001), NOW + 7900);
        assert_eq!(backoff.again_at(NOW - 86400), NOW - 86400, "the clock was set back");
    }

    #[test]
    fn a_clock_rollback_past_the_bound_expires_the_hold() {
        let mut backoff = CheckBackoff::default();
        let limit = rate_limit(429, RateLimitHeaders { retry_after: Some("3600"), ..Default::default() }, NOW).unwrap();
        backoff.remember(limit, NOW, false);
        assert_eq!(backoff.check(NOW, true), CheckDecision::Show(limit));
        let rolled_back = NOW - 86400;
        assert_eq!(backoff.automatic_retry_at(rolled_back), Some(rolled_back));
        assert_eq!(backoff.check(rolled_back, true), CheckDecision::Request);
        assert_eq!(backoff.check(rolled_back, false), CheckDecision::Request);
        assert_eq!(backoff.check(NOW, true), CheckDecision::Request);
        assert!(backoff.take_automatic_retry(rolled_back));
        let fresh = rate_limit(429, RateLimitHeaders { retry_after: Some("120"), ..Default::default() }, rolled_back).unwrap();
        assert_eq!(backoff.remember(fresh, rolled_back, true), RecordedRateLimit { limit: fresh, changed: true });
    }
}

/// An offer on screen: its version, whether it is a beta, and a number of its own, so a
/// download for an offer that was withdrawn and made again is still a stale one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Offer {
    pub version: Version,
    pub beta: bool,
    serial: u64,
}

/// What a check's answer did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answered {
    /// The channel changed after the check began: the answer is dropped.
    Stale,
    /// This is on offer now; `new` when it wasn't already.
    Offered { offer: Offer, new: bool },
    /// Nothing newer: no offer.
    Latest,
}

/// What became of a finished download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Downloaded {
    /// Still the offer, and allowed on the chosen channel: run it.
    Install,
    /// Withdrawn, replaced or no longer allowed: delete the file; run nothing and open no
    /// page. `held_busy` when this download was still the one marked as running.
    Superseded { held_busy: bool },
}

/// The offer, the checks and the download, as one: what may be installed is decided here.
#[derive(Debug, Default)]
pub struct Offers {
    offer: Option<Offer>,
    serials: u64,
    /// Bumped by every change of channel; a check carries the value it began with.
    generation: u64,
    downloading: Option<u64>,
}

impl Offers {
    pub fn offer(&self) -> Option<Offer> {
        self.offer
    }

    /// A download is running for the offer.
    pub fn busy(&self) -> bool {
        self.downloading.is_some()
    }

    /// What a check starting now carries back with its answer.
    pub fn ticket(&self) -> u64 {
        self.generation
    }

    pub fn answered(&mut self, ticket: u64, found: Option<(Version, bool)>) -> Answered {
        if ticket != self.generation {
            return Answered::Stale;
        }
        let Some((version, beta)) = found else {
            self.offer = None;
            return Answered::Latest;
        };
        if let Some(offer) = self.offer.filter(|offer| offer.version == version && offer.beta == beta) {
            return Answered::Offered { offer, new: false };
        }
        self.serials += 1;
        let offer = Offer { version, beta, serial: self.serials };
        self.offer = Some(offer);
        Answered::Offered { offer, new: true }
    }

    /// Either channel chosen: checks under way are dropped when they answer, and choosing
    /// Stable takes back a beta on offer, even one being downloaded. True when it did.
    pub fn channel_changed(&mut self, beta: bool) -> bool {
        self.generation += 1;
        let withdraw = !beta && self.offer.is_some_and(|offer| offer.beta);
        if withdraw {
            self.offer = None;
            self.downloading = None;
        }
        withdraw
    }

    /// Whether `offer` may be installed or its page opened while `beta_channel` is chosen.
    pub fn allowed(&self, offer: Offer, beta_channel: bool) -> bool {
        self.offer == Some(offer) && (!offer.beta || beta_channel)
    }

    /// The offer to download, unless one is running or it isn't allowed.
    pub fn start_download(&mut self, beta_channel: bool) -> Option<Offer> {
        let offer = self.offer.filter(|offer| self.downloading.is_none() && self.allowed(*offer, beta_channel))?;
        self.downloading = Some(offer.serial);
        Some(offer)
    }

    /// A download for `fetched` ended (verified or not); checked on the window's thread
    /// immediately before anything is run or shown for it.
    pub fn download_done(&mut self, fetched: Offer, beta_channel: bool) -> Downloaded {
        let held_busy = self.downloading == Some(fetched.serial);
        if held_busy {
            self.downloading = None;
        }
        if held_busy && self.allowed(fetched, beta_channel) {
            Downloaded::Install
        } else {
            Downloaded::Superseded { held_busy }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offered(offers: &mut Offers, version: Version, beta: bool) -> Offer {
        match offers.answered(offers.ticket(), Some((version, beta))) {
            Answered::Offered { offer, .. } => offer,
            other => panic!("{other:?}"),
        }
    }

    /// The review's case: fetched under Beta, Stable chosen during the download, nothing runs
    /// and no page opens for it.
    #[test]
    fn a_beta_fetched_before_stable_was_chosen_is_never_installed() {
        let mut offers = Offers::default();
        let beta = offered(&mut offers, (0, 41, 7), true);
        assert_eq!(offers.start_download(true), Some(beta));
        assert!(offers.busy());
        assert!(offers.channel_changed(false));
        assert!(!offers.busy() && offers.offer().is_none());
        assert_eq!(offers.download_done(beta, false), Downloaded::Superseded { held_busy: false });
        assert!(!offers.allowed(beta, false) && !offers.allowed(beta, true));
        // Beta chosen again and the same beta offered again: the old download is still stale.
        offers.channel_changed(true);
        let again = offered(&mut offers, (0, 41, 7), true);
        assert_ne!(again, beta);
        assert_eq!(offers.download_done(beta, true), Downloaded::Superseded { held_busy: false });
        // Stable chosen after the download finished, before the window's turn: still nothing.
        assert_eq!(offers.start_download(true), Some(again));
        offers.channel_changed(false);
        assert_eq!(offers.download_done(again, false), Downloaded::Superseded { held_busy: false });
    }

    #[test]
    fn a_beta_on_offer_is_not_started_on_stable_and_a_release_carries_on() {
        let mut offers = Offers::default();
        let beta = offered(&mut offers, (0, 41, 7), true);
        // However Stable came to be chosen, the install action refuses a beta.
        assert_eq!(offers.start_download(false), None);
        assert!(!offers.allowed(beta, false));
        // A release on offer is not withdrawn by either choice and installs.
        let mut offers = Offers::default();
        let release = offered(&mut offers, (0, 41, 6), false);
        assert_eq!(offers.start_download(false), Some(release));
        assert!(!offers.channel_changed(true));
        assert!(!offers.channel_changed(false));
        assert_eq!(offers.download_done(release, false), Downloaded::Install);
        assert!(!offers.busy());
    }

    #[test]
    fn a_check_that_began_before_a_change_of_channel_is_dropped() {
        let mut offers = Offers::default();
        let stable_check = offers.ticket();
        offers.channel_changed(true);
        let beta = offered(&mut offers, (0, 41, 7), true);
        // The late Stable answer neither replaces nor withdraws the beta.
        assert_eq!(offers.answered(stable_check, None), Answered::Stale);
        assert_eq!(offers.answered(stable_check, Some(((0, 41, 6), false))), Answered::Stale);
        assert_eq!(offers.offer(), Some(beta));
        // A late Beta answer after Stable is chosen offers nothing.
        let beta_check = offers.ticket();
        offers.channel_changed(false);
        assert_eq!(offers.answered(beta_check, Some(((0, 41, 7), true))), Answered::Stale);
        assert_eq!(offers.offer(), None);
    }

    #[test]
    fn a_new_offer_during_a_download_makes_it_stale_and_the_same_one_does_not() {
        let mut offers = Offers::default();
        let first = offered(&mut offers, (0, 41, 6), false);
        assert_eq!(offers.start_download(false), Some(first));
        assert_eq!(offers.start_download(false), None, "one download at a time");
        assert_eq!(offers.answered(offers.ticket(), Some(((0, 41, 6), false))), Answered::Offered { offer: first, new: false });
        assert_eq!(offers.download_done(first, false), Downloaded::Install);
        assert_eq!(offers.start_download(false), Some(first));
        offered(&mut offers, (0, 41, 7), false);
        assert_eq!(offers.download_done(first, false), Downloaded::Superseded { held_busy: true });
        assert!(!offers.busy());
        assert_eq!(offers.answered(offers.ticket(), None), Answered::Latest);
        assert_eq!(offers.offer(), None);
    }

    fn leak(text: String) -> &'static str {
        Box::leak(text.into_boxed_str())
    }

    /// A release or beta as the release scripts publish it: a portable copy and an installer.
    fn good(tag: &'static str, prerelease: bool) -> Listed<'static> {
        let v = tag.trim_start_matches('v');
        let name = leak(format!("NexusMusic-Setup-{v}.exe"));
        let installer = Asset {
            name,
            url: leak(format!("https://github.com/{REPO}/releases/download/{tag}/{name}")),
            size: 9,
            digest: Some(leak(format!("sha256:{}", "ab".repeat(32)))),
        };
        let portable = Asset { name: leak(format!("NexusMusic-{v}-portable.exe")), url: "https://github.com/x", size: 9, digest: None };
        let page = leak(format!("https://github.com/{REPO}/releases/tag/{tag}"));
        Listed { tag, prerelease, draft: false, assets: vec![portable, installer], page }
    }

    fn bare(tag: &'static str, prerelease: bool) -> Listed<'static> {
        Listed { assets: vec![], ..good(tag, prerelease) }
    }

    fn picked(list: &[Listed<'_>], installed: &str, beta: bool) -> Option<(usize, Version, bool)> {
        choose(&WINDOWS, list, installed, beta).map(|c| (c.index, c.version, c.beta))
    }

    #[test]
    fn only_releases_offer_the_highest_above_the_installed_one() {
        let list = [good("v0.41.5", false), good("v0.41.4", false)];
        for on in [false, true] {
            assert_eq!(choose(&WINDOWS, &list, "0.41.4", on), Some(Chosen { index: 0, version: (0, 41, 5), beta: false, installer: Some(1) }));
            assert_eq!(choose(&WINDOWS, &list, "0.41.5", on), None);
            // Never down: an installed beta above every release is left alone.
            assert_eq!(choose(&WINDOWS, &list, "0.41.6", on), None);
        }
        // On stable, as before: a release without an installer is still offered (its page opens).
        assert_eq!(choose(&WINDOWS, &[bare("v0.41.6", false)], "0.41.5", false).map(|c| (c.index, c.installer)), Some((0, None)));
        // On beta every candidate needs its installer.
        assert_eq!(choose(&WINDOWS, &[bare("v0.41.6", false)], "0.41.5", true), None);
    }

    /// The move from 0.x to 1.x is an ordinary update; nothing of 0.x is ever offered to 1.x, and
    /// the same number twice is no update.
    #[test]
    fn the_1x_series_is_above_all_of_0x_and_nothing_goes_back() {
        for (tag, beta) in [("v1.0.0", true), ("v1.0.0", false), ("v1.0.1", false)] {
            assert_eq!(picked(&[good("v0.41.40", false), good(tag, beta)], "0.41.40", true), Some((1, version(tag).unwrap(), beta)), "{tag}");
        }
        assert_eq!(picked(&[good("v1.0.0", true), good("v0.41.40", false)], "0.41.40", false), None, "a beta is for the Beta channel");
        for channel in [false, true] {
            assert_eq!(picked(&[good("v0.41.41", false), good("v0.99.99", false), good("v1.0.0", false)], "1.0.0", channel), None);
            // Gone back to 0.41.40 by hand: 1.x is on offer once more.
            assert_eq!(picked(&[good("v1.0.0", false), good("v0.41.40", false)], "0.41.40", channel), Some((0, (1, 0, 0), false)));
        }
    }

    #[test]
    fn a_newer_beta_is_offered_only_on_the_beta_channel() {
        let list = [good("v0.41.6", true), good("v0.41.5", false)];
        assert_eq!(picked(&list, "0.41.4", true), Some((0, (0, 41, 6), true)));
        assert_eq!(picked(&list, "0.41.5", true), Some((0, (0, 41, 6), true)));
        assert_eq!(picked(&list, "0.41.4", false), Some((1, (0, 41, 5), false)));
        assert_eq!(picked(&list, "0.41.5", false), None);
    }

    #[test]
    fn a_beta_older_than_the_latest_release_loses_to_it() {
        let list = [good("v0.41.7", false), good("v0.41.6", true)];
        assert_eq!(picked(&list, "0.41.5", true), Some((0, (0, 41, 7), false)));
        // In whatever order GitHub lists them.
        let list = [good("v0.41.6", true), good("v0.41.7", false)];
        assert_eq!(picked(&list, "0.41.5", true), Some((1, (0, 41, 7), false)));
        // The same version as both: the release.
        let list = [good("v0.41.7", true), good("v0.41.7", false)];
        assert_eq!(picked(&list, "0.41.5", true).map(|c| (c.0, c.2)), Some((1, false)));
    }

    #[test]
    fn drafts_never_count() {
        let mut draft = good("v0.42.0", false);
        draft.draft = true;
        let mut beta_draft = good("v0.42.1", true);
        beta_draft.draft = true;
        let list = [beta_draft, draft, good("v0.41.5", false)];
        for on in [false, true] {
            assert_eq!(choose(&WINDOWS, &list, "0.41.4", on).map(|c| c.version), Some((0, 41, 5)));
        }
    }

    #[test]
    fn a_beta_without_an_installer_is_passed_over() {
        let mut portable_only = good("v0.41.8", true);
        portable_only.assets.truncate(1);
        let list = [bare("v0.41.9", true), portable_only, good("v0.41.6", true)];
        assert_eq!(picked(&list, "0.41.5", true), Some((2, (0, 41, 6), true)));
    }

    /// The review's cases: a wrong, doubled or unverifiable installer must not win, and must
    /// not hide an older beta that is sound.
    #[test]
    fn only_one_sound_installer_named_for_its_version_makes_a_candidate() {
        let sound = good("v0.41.6", true);
        assert_eq!(choose(&WINDOWS, &[sound.clone()], "0.41.5", true).map(|c| c.installer), Some(Some(1)));
        let spoilt: Vec<(&str, Box<dyn Fn(&mut Listed<'static>)>)> = vec![
            ("another version's name", Box::new(|l| l.assets[1].name = "NexusMusic-Setup-0.41.6.exe")),
            ("a name merely containing setup", Box::new(|l| l.assets[1].name = "setup.exe")),
            ("a lower-case name", Box::new(|l| l.assets[1].name = "nexusmusic-setup-0.41.7.exe")),
            ("two installers", Box::new(|l| { let twin = l.assets[1]; l.assets.push(twin) })),
            ("a second, differently named installer", Box::new(|l| l.assets.push(Asset { name: "Other-Setup.exe", ..l.assets[1] }))),
            ("no digest", Box::new(|l| l.assets[1].digest = None)),
            ("a digest of another kind", Box::new(|l| l.assets[1].digest = Some("sha512:abcd"))),
            ("a short digest", Box::new(|l| l.assets[1].digest = Some("sha256:abcd"))),
            ("a digest that isn't hex", Box::new(|l| l.assets[1].digest = Some(leak(format!("sha256:{}", "zz".repeat(32)))))),
            ("size zero", Box::new(|l| l.assets[1].size = 0)),
            ("another tag's download", Box::new(|l| l.assets[1].url = leak(format!(
                "https://github.com/{REPO}/releases/download/v0.41.6/NexusMusic-Setup-0.41.7.exe")))),
            ("another repository", Box::new(|l| l.assets[1].url = "https://github.com/someone/else/releases/download/v0.41.7/NexusMusic-Setup-0.41.7.exe")),
            ("another host", Box::new(|l| l.assets[1].url = leak(format!(
                "https://objects.githubusercontent.com/{REPO}/releases/download/v0.41.7/NexusMusic-Setup-0.41.7.exe")))),
        ];
        for (what, spoil) in spoilt {
            let mut newer = good("v0.41.7", true);
            spoil(&mut newer);
            let list = [newer, sound.clone()];
            assert_eq!(picked(&list, "0.41.5", true), Some((1, (0, 41, 6), true)), "{what}");
            // The stable channel's rules are those from before the channels.
            assert_eq!(picked(&list, "0.41.5", false), None, "{what}");
        }
    }

    /// The review's cases: a tag that only reads as a version, or an entry whose own page is
    /// another release's, would offer one release under another's name.
    #[test]
    fn on_beta_only_canonical_tags_with_their_own_page_count() {
        let sound = good("v0.41.6", true);
        for tag in ["v0.41.007", "v00.41.7", "v0.041.7", "vv0.41.7", "v+0.41.7", "v0.+41.7", "v0.41.+7", "0.41.7",
            "V0.41.7", " v0.41.7", "v0.41.7 ", "v0.41.7\n", "v0. 41.7", "v0.41.7.", "v0..41.7", "v٠.41.7"] {
            let mut odd = good("v0.41.7", true);
            odd.tag = tag;
            let page = leak(format!("https://github.com/{REPO}/releases/tag/{tag}"));
            odd.page = page;
            assert_eq!(picked(&[odd, sound.clone()], "0.41.5", true), Some((1, (0, 41, 6), true)), "{tag:?}");
        }
        for page in ["", "https://github.com/Comfydata276/nexus-music/releases/tag/v0.41.6",
            "https://github.com/someone/else/releases/tag/v0.41.7", "https://github.com/Comfydata276/nexus-music/releases/tag/v0.41.7/",
            "http://github.com/Comfydata276/nexus-music/releases/tag/v0.41.7"] {
            let mut odd = good("v0.41.7", false);
            odd.page = page;
            assert_eq!(picked(&[odd, sound.clone()], "0.41.5", true), Some((1, (0, 41, 6), true)), "{page:?}");
        }
        assert_eq!(canonical("v0.41.10"), Some((0, 41, 10)));
        assert_eq!(canonical("v10.0.0"), Some((10, 0, 0)));
        assert_eq!(canonical("v0.41.06"), None);
        // The stable channel reads its one release as before the channels.
        let mut padded = good("v0.41.007", false);
        padded.page = "";
        assert_eq!(picked(&[padded], "0.41.5", false), Some((0, (0, 41, 7), false)));
    }

    #[test]
    fn malformed_tags_are_passed_over() {
        let list = [
            good("nightly", true), good("v0.42", true), good("v0.42.0-rc1", true),
            good("v0.42.0.1", false), good("", false), good("v-1.0.0", false),
            good("v99999999999.0.0", false), good("v0.41.6", true),
        ];
        assert_eq!(choose(&WINDOWS, &list, "0.41.5", true).map(|c| c.index), Some(7));
        assert_eq!(choose(&WINDOWS, &list, "0.41.5", false), None);
        // An installed version that cannot be read offers nothing.
        assert_eq!(choose(&WINDOWS, &list, "dev", true), None);
    }

    #[test]
    fn versions_compare_as_numbers() {
        let list = [good("v0.41.9", true), good("v0.41.10", true), good("v0.9.99", false)];
        assert_eq!(choose(&WINDOWS, &list, "0.41.8", true).map(|c| c.version), Some((0, 41, 10)));
        assert_eq!(choose(&WINDOWS, &list, "0.41.9", true).map(|c| c.index), Some(1));
        assert_eq!(choose(&WINDOWS, &[good("v1.0.0", false)], "0.99.99", false).map(|c| c.version), Some((1, 0, 0)));
        assert_eq!(choose(&WINDOWS, &[good("v0.41.9", false)], "0.41.10", true), None);
    }

    #[test]
    fn a_first_page_full_of_betas_still_finds_the_highest() {
        // More than a page of betas since the last release: the page holds the newest,
        // which are the highest, and the release beyond it is lower anyway.
        let list: Vec<Listed> = (0..LIST_PAGE).map(|n| good(leak(format!("v0.42.{}", 20 - n)), true)).collect();
        assert_eq!(picked(&list, "0.41.5", true), Some((0, (0, 42, 20), true)));
        assert_eq!(choose(&WINDOWS, &list, "0.41.5", false), None);
        assert_eq!(choose(&WINDOWS, &[], "0.41.5", true), None);
    }

    #[test]
    fn versions_read_as_today() {
        assert_eq!(version("v0.4.0"), Some((0, 4, 0)));
        assert_eq!(version(" 0.10.0 "), Some((0, 10, 0)));
        assert_eq!(version("nightly"), None);
        // As the app compared them before this module chose.
        let newer = |a: &str, b: &str| matches!((version(a), version(b)), (Some(a), Some(b)) if a > b);
        assert!(newer("v0.4.0", "0.3.0") && newer("0.10.0", "0.9.5") && newer("1.0.0", "0.99.99"));
        assert!(!newer("0.3.0", "0.3.0") && !newer("0.2.9", "0.3.0") && !newer("nightly", "0.3.0"));
        assert!(is_installer("NexusMusic-Setup-0.4.0.exe") && is_installer("nexusmusic-SETUP-0.41.6.EXE"));
        assert!(!is_installer("NexusMusic-0.4.0-portable.exe"));
    }

    #[test]
    fn metadata_stays_on_the_api_origin() {
        let api = DETAILS.start("https://api.github.com/repos/example/player/releases/latest").unwrap();
        let next = DETAILS.redirect(&api, "published?after=1", 4).unwrap();
        assert_eq!(next.wire(), "https://api.github.com/repos/example/player/releases/published?after=1");
        for address in [
            "http://api.github.com/", "https://api.github.com.example/",
            "https://api.github.com:8443/", "//example.org/", "https://user@api.github.com/",
            "https://api.github.com@other.example/", "https://github.com/", "#fragment",
            "https://@api.github.com/", "https://%61pi.github.com/", "https://api.github.com:/",
            "https:////api.github.com/", "https://api.github.com/a b",
        ] {
            assert!(DETAILS.redirect(&api, address, 0).is_none(), "{address}");
        }
        assert!(DETAILS.redirect(&api, "/sixth", 5).is_none());
    }

    #[test]
    fn installer_starts_in_this_repository_then_follows_only_the_listed_origins() {
        let url = format!("https://github.com/{REPO}/releases/download/v2/setup.exe");
        let first = INSTALLER.start(&url).unwrap();
        let asset = "https://release-assets.githubusercontent.com/file?signature=example";
        assert_eq!(INSTALLER.redirect(&first, asset, 0).unwrap().wire(), asset);
        for address in [
            "https://github.com/another/project/releases/download/v2/setup.exe",
            &url.replace("/v2/setup.exe", "/../../elsewhere"),
            &url.replace("/download/", "/downloads/"), asset,
        ] {
            assert!(INSTALLER.start(address).is_none(), "{address}");
        }
        for address in ["http://github.com/file", "https://api.github.com/file",
            "//different.githubusercontent.com/file", "https://github.com:444/file"] {
            assert!(INSTALLER.redirect(&first, address, 0).is_none(), "{address}");
        }
    }

    #[test]
    fn both_asset_origins_accept_a_signed_query_byte_for_byte() {
        let first = INSTALLER.start(&format!("https://github.com/{REPO}/releases/download/v2/setup.exe")).unwrap();
        let query = format!("sig=a%2Fb%2Bc%3D&jwt={}&response-content-disposition=attachment%3B%20filename%3Dsetup.exe",
            "a".repeat(4096));
        for host in ["release-assets.githubusercontent.com", "objects.githubusercontent.com"] {
            let asset = format!("https://{host}/github-production-release-asset/1234/ab-cd?{query}");
            assert_eq!(INSTALLER.redirect(&first, &asset, 0).unwrap().wire(), asset);
            assert!(INSTALLER.start(&asset).is_none());
        }
        for host in ["objects.githubusercontent.com.evil", "githubusercontent.com", "objects.githubusercontent.com."] {
            assert!(INSTALLER.redirect(&first, &format!("https://{host}/file"), 0).is_none());
        }
    }

}

/// C35: the phone's project ([`ANDROID`]), and Windows' addresses unchanged.
#[cfg(test)]
mod project_tests {
    use super::*;

    fn leak(text: String) -> &'static str {
        Box::leak(text.into_boxed_str())
    }

    /// A phone release as its release script publishes it: one APK named for its version.
    fn apk(tag: &'static str, prerelease: bool) -> Listed<'static> {
        let version = canonical(tag).expect("a canonical tag");
        let name = leak(ANDROID.file_name(version));
        let file = Asset {
            name,
            url: leak(format!("https://github.com/{}/releases/download/{tag}/{name}", ANDROID.repository)),
            size: 9,
            digest: Some(leak(format!("sha256:{}", "ab".repeat(32)))),
        };
        Listed { tag, prerelease, draft: false, assets: vec![file], page: leak(ANDROID.release_page(tag)) }
    }

    fn picked(list: &[Listed<'_>], installed: &str, beta: bool) -> Option<(usize, Version, bool)> {
        choose(&ANDROID, list, installed, beta).map(|chosen| (chosen.index, chosen.version, chosen.beta))
    }

    #[test]
    fn an_apk_named_for_its_version_is_chosen_on_both_channels() {
        let list = [apk("v0.9.2", false)];
        for beta in [false, true] {
            assert_eq!(choose(&ANDROID, &list, "0.9.1", beta), Some(Chosen { index: 0, version: (0, 9, 2), beta: false, installer: Some(0) }));
            assert_eq!(choose(&ANDROID, &list, "0.9.2", beta), None);
        }
        // A beta only on Beta.
        let list = [apk("v0.9.3", true), apk("v0.9.2", false)];
        assert_eq!(picked(&list, "0.9.1", true), Some((0, (0, 9, 3), true)));
        assert_eq!(picked(&list, "0.9.1", false), Some((1, (0, 9, 2), false)));
    }

    #[test]
    fn a_setup_exe_or_a_second_apk_makes_no_candidate() {
        let spoilt: Vec<(&str, Box<dyn Fn(&mut Listed<'static>)>)> = vec![
            ("Windows' installer instead", Box::new(|l| {
                l.assets[0].name = "NexusMusic-Setup-0.9.2.exe";
                l.assets[0].url = leak(format!("https://github.com/{}/releases/download/v0.9.2/NexusMusic-Setup-0.9.2.exe", ANDROID.repository));
            })),
            ("a second APK", Box::new(|l| { let twin = Asset { name: "other.apk", ..l.assets[0] }; l.assets.push(twin) })),
            ("a second APK in capitals", Box::new(|l| { let twin = Asset { name: "OTHER.APK", ..l.assets[0] }; l.assets.push(twin) })),
            ("the same APK twice", Box::new(|l| { let twin = l.assets[0]; l.assets.push(twin) })),
            ("another version's name", Box::new(|l| l.assets[0].name = "NexusMusic-Android-0.9.1.apk")),
            ("no digest", Box::new(|l| l.assets[0].digest = None)),
            ("size zero", Box::new(|l| l.assets[0].size = 0)),
            ("no file at all", Box::new(|l| l.assets.clear())),
        ];
        for (what, spoil) in spoilt {
            let mut release = apk("v0.9.2", false);
            spoil(&mut release);
            for beta in [false, true] {
                assert_eq!(picked(&[release.clone()], "0.9.1", beta), None, "{what} (beta {beta})");
            }
        }
        // A Setup.exe beside the APK does not count against it (it does not look like an APK).
        let mut both = apk("v0.9.2", false);
        both.assets.insert(0, Asset { name: "NexusMusic-Setup-0.9.2.exe", ..both.assets[0] });
        assert_eq!(choose(&ANDROID, &[both], "0.9.1", false).map(|chosen| chosen.installer), Some(Some(1)));
    }

    /// The old pre-release on the phone's repository is never offered to an installed 0.9.0,
    /// on either channel; and a pre-release is never offered on Stable whatever its number.
    #[test]
    fn the_old_pre_release_is_never_offered() {
        let list = [apk("v0.4.0", true)];
        for beta in [false, true] {
            assert_eq!(picked(&list, "0.9.0", beta), None, "beta {beta}");
        }
        assert_eq!(picked(&[apk("v1.0.0", true)], "0.9.0", false), None);
    }

    /// Stable is strict for the phone: a release without a sound APK is never offered (there is
    /// no page to open instead), nor one whose tag only reads as a version or whose page is
    /// another's. Windows' Stable keeps its rules from before the channels.
    #[test]
    fn stable_never_offers_a_release_without_a_sound_apk() {
        let mut bare = apk("v0.9.2", false);
        bare.assets.clear();
        assert_eq!(picked(&[bare.clone()], "0.9.1", false), None);
        let mut padded = apk("v0.9.2", false);
        padded.tag = "v0.9.02";
        padded.page = leak(ANDROID.release_page("v0.9.02"));
        assert_eq!(picked(&[padded], "0.9.1", false), None);
        let mut elsewhere = apk("v0.9.2", false);
        elsewhere.page = leak(WINDOWS.release_page("v0.9.2"));
        assert_eq!(picked(&[elsewhere], "0.9.1", false), None);
        // The same bare release on Windows' Stable is offered, its page to open.
        let windows_bare = Listed { tag: "v0.9.2", page: "", ..Listed::default() };
        assert_eq!(choose(&WINDOWS, &[windows_bare], "0.9.1", false).map(|chosen| chosen.installer), Some(None));
    }

    /// Each project downloads only from its own repository's links.
    #[test]
    fn neither_project_accepts_the_other_s_download_address() {
        let windows = format!("https://github.com/{}/releases/download/v0.41.6/NexusMusic-Setup-0.41.6.exe", WINDOWS.repository);
        let android = format!("https://github.com/{}/releases/download/v0.9.2/NexusMusic-Android-0.9.2.apk", ANDROID.repository);
        assert!(WINDOWS.download().start(&windows).is_some());
        assert!(ANDROID.download().start(&android).is_some());
        assert!(ANDROID.download().start(&windows).is_none(), "the phone never starts at Windows' repository");
        assert!(WINDOWS.download().start(&android).is_none(), "Windows never starts at the phone's repository");
        // Nor in a release's listing: an APK whose link is under Windows' repository.
        let mut misplaced = apk("v0.9.2", false);
        misplaced.assets[0].url = leak(format!("https://github.com/{}/releases/download/v0.9.2/NexusMusic-Android-0.9.2.apk", WINDOWS.repository));
        assert_eq!(picked(&[misplaced], "0.9.1", true), None);
        // Both then go on only to GitHub's asset stores.
        let first = ANDROID.download().start(&android).unwrap();
        assert!(ANDROID.download().redirect(&first, "https://objects.githubusercontent.com/x", 0).is_some());
        assert!(ANDROID.download().redirect(&first, "https://example.org/x", 0).is_none());
    }

    #[test]
    fn version_codes_and_a_tag_without_one_is_passed_over() {
        assert_eq!(version_code((0, 9, 2)), Some(9_002));
        assert_eq!(version_code((1, 2, 3)), Some(1_002_003));
        // Android's largest version code is 2,100,000,000: a tag above it (v2200.0.0) would be
        // offered and refused for ever, hiding real releases (the updater's review).
        assert_eq!(version_code((2100, 0, 0)), Some(ANDROID_MAX_VERSION_CODE));
        assert_eq!(version_code((2100, 0, 1)), None, "above Android's limit");
        assert_eq!(version_code((2200, 0, 0)), None);
        assert_eq!(version_code((4294, 967, 295)), None);
        assert_eq!(version_code((0, 1000, 0)), None);
        assert_eq!(version_code((0, 1, 1000)), None);
        assert_eq!(version_code((4295, 0, 0)), None, "does not fit");
        // The phone passes over a version with no code; Windows does not ask for one.
        let list = [apk("v0.1000.0", false), apk("v0.9.2", false)];
        assert_eq!(picked(&list, "0.9.1", true), Some((1, (0, 9, 2), false)));
        let windows = Listed { tag: "v0.1000.0", ..Listed::default() };
        assert_eq!(choose(&WINDOWS, &[windows], "0.9.1", false).map(|chosen| chosen.version), Some((0, 1000, 0)));
    }

    /// What Windows asks and accepts is what it asked before the projects, to the byte.
    #[test]
    fn windows_asks_and_accepts_what_it_did_before() {
        assert_eq!(WINDOWS.check_url(false), "https://api.github.com/repos/Comfydata276/nexus-music/releases/latest");
        assert_eq!(WINDOWS.check_url(true), "https://api.github.com/repos/Comfydata276/nexus-music/releases?per_page=10");
        assert_eq!(REPO, "Comfydata276/nexus-music");
        assert!(matches!(DETAILS, Source::Metadata { origin: "https://api.github.com" }));
        assert!(matches!(INSTALLER, Source::Installer { repository: "https://github.com",
            assets: ["https://release-assets.githubusercontent.com", "https://objects.githubusercontent.com"] }));
        // WINDOWS.download() starts and goes on exactly where INSTALLER does.
        let windows = format!("https://github.com/{REPO}/releases/download/v0.41.6/NexusMusic-Setup-0.41.6.exe");
        assert_eq!(WINDOWS.download().start(&windows).map(|a| a.wire()), INSTALLER.start(&windows).map(|a| a.wire()));
        for elsewhere in ["https://github.com/someone/else/releases/download/v1/x.exe", "https://objects.githubusercontent.com/x"] {
            assert!(WINDOWS.download().start(elsewhere).is_none() && INSTALLER.start(elsewhere).is_none());
        }
        assert_eq!(WINDOWS.file_name((0, 41, 6)), "NexusMusic-Setup-0.41.6.exe");
        assert_eq!(WINDOWS.release_page("v0.41.6"), "https://github.com/Comfydata276/nexus-music/releases/tag/v0.41.6");
        assert_eq!(ANDROID.check_url(false), "https://api.github.com/repos/Comfydata276/nexus-music-android/releases/latest");
        assert_eq!(ANDROID.check_url(true), "https://api.github.com/repos/Comfydata276/nexus-music-android/releases?per_page=10");
        assert!(ANDROID.details().start(&ANDROID.check_url(true)).is_some());
    }
}
