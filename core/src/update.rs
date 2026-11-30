//! The origins the desktop updater may contact. The URL we check is the one the app sends.
use crate::origin::Address;

pub const REPO: &str = "Comfydata276/nexus-music";
pub const DETAILS: Source<'static> = Source::Metadata { origin: "https://api.github.com" };
// GitHub's release-asset origin observed for 0.40.13 and its previous asset origin.
pub const INSTALLER: Source<'static> = Source::Installer {
    repository: "https://github.com",
    assets: &["https://release-assets.githubusercontent.com", "https://objects.githubusercontent.com"],
};

#[derive(Clone, Copy)]
pub enum Source<'a> {
    Metadata { origin: &'a str },
    Installer { repository: &'a str, assets: &'a [&'a str] },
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
        if let Self::Installer { repository, .. } = self {
            let path = format!("/{REPO}/releases/download/");
            if !address.starts_with(&format!("{repository}{path}")) || !url.path().starts_with(&path)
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
            Self::Installer { repository, assets } => origin == repository || assets.contains(&origin.as_str()),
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

/// The asset an installed copy can update itself with.
pub fn is_installer(name: &str) -> bool {
    let name = name.to_lowercase();
    name.contains("setup") && name.ends_with(".exe")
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

/// The installer a release offers on the stable channel, as before the channels: the first
/// asset that looks like one. Its checksum is required later, by the download.
fn first_installer(entry: &Listed<'_>) -> Option<usize> {
    entry.assets.iter().position(|asset| is_installer(asset.name))
}

/// On the beta channel a release counts only with exactly one installer, and that one
/// named for its version, with a size, a SHA-256 and this repository's download address.
pub fn beta_installer(entry: &Listed<'_>, version: Version) -> Option<usize> {
    let mut installers = entry.assets.iter().enumerate().filter(|(_, asset)| is_installer(asset.name));
    let (index, asset) = installers.next()?;
    if installers.next().is_some() {
        return None;
    }
    let (major, minor, patch) = version;
    let name = format!("NexusMusic-Setup-{major}.{minor}.{patch}.exe");
    let url = format!("https://github.com/{REPO}/releases/download/v{major}.{minor}.{patch}/{name}");
    let digest = asset.digest.and_then(|digest| digest.strip_prefix("sha256:"));
    let hex = digest.is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()));
    (asset.name == name && asset.url == url && asset.size > 0 && hex).then_some(index)
}

/// The highest version above `installed` among `listed`. Drafts and unreadable tags never
/// count. With `beta` off (the stable channel's one latest release) the rules are those from
/// before the channels: a release is offered even without an installer (its page opens).
/// With `beta` on (the first page of all releases) releases and betas (GitHub's
/// pre-releases) both count, but only with a canonical tag, their own page, and a valid
/// installer (`beta_installer`).
/// On a tie the release wins, then the earlier entry.
pub fn choose(listed: &[Listed<'_>], installed: &str, beta: bool) -> Option<Chosen> {
    let installed = version(installed)?;
    let mut best: Option<Chosen> = None;
    for (index, entry) in listed.iter().enumerate() {
        if entry.draft || (entry.prerelease && !beta) {
            continue;
        }
        let found = if beta {
            let own_page = format!("https://github.com/{REPO}/releases/tag/{}", entry.tag);
            canonical(entry.tag).filter(|_| entry.page == own_page)
        } else {
            version(entry.tag)
        };
        let Some(found) = found else { continue };
        if found <= installed {
            continue;
        }
        let installer = if beta {
            match beta_installer(entry, found) {
                Some(installer) => Some(installer),
                None => continue,
            }
        } else {
            first_installer(entry)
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
        choose(list, installed, beta).map(|c| (c.index, c.version, c.beta))
    }

    #[test]
    fn only_releases_offer_the_highest_above_the_installed_one() {
        let list = [good("v0.41.5", false), good("v0.41.4", false)];
        for on in [false, true] {
            assert_eq!(choose(&list, "0.41.4", on), Some(Chosen { index: 0, version: (0, 41, 5), beta: false, installer: Some(1) }));
            assert_eq!(choose(&list, "0.41.5", on), None);
            // Never down: an installed beta above every release is left alone.
            assert_eq!(choose(&list, "0.41.6", on), None);
        }
        // On stable, as before: a release without an installer is still offered (its page opens).
        assert_eq!(choose(&[bare("v0.41.6", false)], "0.41.5", false).map(|c| (c.index, c.installer)), Some((0, None)));
        // On beta every candidate needs its installer.
        assert_eq!(choose(&[bare("v0.41.6", false)], "0.41.5", true), None);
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
            assert_eq!(choose(&list, "0.41.4", on).map(|c| c.version), Some((0, 41, 5)));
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
        assert_eq!(choose(&[sound.clone()], "0.41.5", true).map(|c| c.installer), Some(Some(1)));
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
        assert_eq!(choose(&list, "0.41.5", true).map(|c| c.index), Some(7));
        assert_eq!(choose(&list, "0.41.5", false), None);
        // An installed version that cannot be read offers nothing.
        assert_eq!(choose(&list, "dev", true), None);
    }

    #[test]
    fn versions_compare_as_numbers() {
        let list = [good("v0.41.9", true), good("v0.41.10", true), good("v0.9.99", false)];
        assert_eq!(choose(&list, "0.41.8", true).map(|c| c.version), Some((0, 41, 10)));
        assert_eq!(choose(&list, "0.41.9", true).map(|c| c.index), Some(1));
        assert_eq!(choose(&[good("v1.0.0", false)], "0.99.99", false).map(|c| c.version), Some((1, 0, 0)));
        assert_eq!(choose(&[good("v0.41.9", false)], "0.41.10", true), None);
    }

    #[test]
    fn a_first_page_full_of_betas_still_finds_the_highest() {
        // More than a page of betas since the last release: the page holds the newest,
        // which are the highest, and the release beyond it is lower anyway.
        let list: Vec<Listed> = (0..LIST_PAGE).map(|n| good(leak(format!("v0.42.{}", 20 - n)), true)).collect();
        assert_eq!(picked(&list, "0.41.5", true), Some((0, (0, 42, 20), true)));
        assert_eq!(choose(&list, "0.41.5", false), None);
        assert_eq!(choose(&[], "0.41.5", true), None);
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
