//! The app's version, from ONE source (I1): the number given when the app was built
//! (`NEXUS_RELEASE_VERSION`, by `scripts/release-beta <version>` through
//! `scripts/package-windows`), or else `Cargo.toml`'s. About, the updater, Diagnostics, the
//! journal, the shared record, the crash place and every user agent read it here; so do the
//! installer and the exe's version resource (`scripts/package-windows`, `build.rs`).

/// The version, as "0.41.31". (`build.rs` sets `NEXUS_APP_VERSION`, and `NEXUS_APP_VERSION_MAJOR`,
/// `_MINOR` and `_PATCH` from the same number; a user agent, which needs the words at compile
/// time, writes `concat!("NexusMusic/", env!("NEXUS_APP_VERSION"))`.)
pub const VERSION: &str = env!("NEXUS_APP_VERSION");

/// The version as the Nexus protocol carries it (sign-in, the journal, Diagnostics).
pub fn proto() -> nexus_core::nexus::proto::Version {
    nexus_core::nexus::proto::Version {
        major: env!("NEXUS_APP_VERSION_MAJOR").parse().expect("build.rs checked the version"),
        minor: env!("NEXUS_APP_VERSION_MINOR").parse().expect("build.rs checked the version"),
        patch: env!("NEXUS_APP_VERSION_PATCH").parse().expect("build.rs checked the version"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A version given at build time is the app's version, else `Cargo.toml`'s (a developer's
    /// plain build, the tests and the gate). The choice `build.rs` makes is checked in every run,
    /// whatever this build was given (I1b: before, the given half checked nothing unless the tests
    /// were built with a version); and this build is the choice made from what it was given.
    #[test]
    fn a_version_given_at_build_time_is_chosen_over_cargo_tomls() {
        use crate::version_form::chosen;
        assert_eq!(chosen(Some("0.41.99"), "0.41.30"), "0.41.99");
        assert_eq!(chosen(Some("0.41.30"), "0.42.0"), "0.41.30", "a given version may be below Cargo.toml's");
        assert_eq!(chosen(None, "0.41.30"), "0.41.30");
        assert_eq!(chosen(Some(""), "0.41.30"), "0.41.30", "given empty is not given");
        assert_eq!(VERSION, chosen(option_env!("NEXUS_RELEASE_VERSION"), env!("CARGO_PKG_VERSION")));
    }

    /// Nothing in the app reads the crate's version itself: every place reads [VERSION] (or the
    /// numbers `build.rs` makes from the same source), so a given version is the version
    /// everywhere. (`build.rs` is the one place `Cargo.toml`'s version is read.)
    #[test]
    fn every_part_of_the_app_reads_the_one_source() {
        fn files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() { files(&path, out) } else if path.extension().is_some_and(|e| e == "rs") { out.push(path) }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut all = Vec::new();
        files(&root.join("src"), &mut all);
        let own = root.join("src/version.rs");
        let reading: Vec<String> = all.iter()
            .filter(|path| **path != own)
            .filter(|path| std::fs::read_to_string(path).unwrap().contains(concat!("CARGO_PKG_", "VERSION")))
            .map(|path| path.strip_prefix(root).unwrap().display().to_string())
            .collect();
        assert!(reading.is_empty(), "these read the crate's version, not the one source: {reading:?}");
    }

    #[test]
    fn the_form_is_three_plain_numbers() {
        use crate::version_form::plain;
        assert_eq!(plain("0.41.31"), Some([0, 41, 31]));
        assert_eq!(plain("1.0.0"), Some([1, 0, 0]));
        assert_eq!(plain("0.41.65535"), Some([0, 41, 65535]));
        for wrong in ["", "0.41", "0.41.31.1", "v0.41.31", "0.41.031", "00.41.31", "0.41.31-beta", " 0.41.31", "0.41.31 ",
                      "0..31", "0.41.", "+1.2.3", "0.41.65536", "0.41.99999999999", "٣.1.2", "0x1.2.3", "1,2,3"] {
            assert_eq!(plain(wrong), None, "{wrong:?}");
        }
    }

    /// The version the app runs as is in the form (else the build stops: `build.rs`).
    #[test]
    fn the_apps_version_is_in_the_form() {
        let [major, minor, patch] = crate::version_form::plain(VERSION).unwrap_or_else(|| panic!("{VERSION}"));
        let proto = proto();
        assert_eq!((proto.major, proto.minor, proto.patch), (major.into(), minor.into(), patch.into()));
    }
}
