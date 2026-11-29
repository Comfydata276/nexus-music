//! Retire the old direct request profile. Keep the notice before deleting the batch.

use std::fs;
use std::io;
use std::path::Path;

use nexus_core::nexus::requests as words;
use serde::{Deserialize, Serialize};

use crate::config::{self, Paths};

const MARKER: &str = "requests-upgrade.json";
const SETTINGS_KEYS: &[&str] = &[
    "requests", "lidarr_address", "lidarr_gate", "lidarr_gate_client",
    "lidarr_signed_in", "lidarr_token_spent",
];
const CREDENTIALS: [&str; 3] = ["lidarr-key", "lidarr-token", "lidarr-password"];

#[derive(Serialize, Deserialize)]
struct Upgrade {
    complete: bool,
    notice: Option<String>,
}

fn read_if_present(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn batch_notice(path: &Path) -> io::Result<Option<String>> {
    let Some(written) = read_if_present(path)? else { return Ok(None) };
    if written.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    Ok(match words::app_dropped_batch(&written) {
        Ok(Some(items)) if items.is_empty() => Some(words::APP_DROPPED_BATCH_NO_ITEMS.into()),
        Ok(Some(items)) => Some(format!("{}\n\n{}", words::APP_DROPPED_BATCH_RETRY, items.join("\n"))),
        Ok(None) => None,
        Err(_) => Some(words::APP_DROPPED_BATCH_UNREADABLE.into()),
    })
}

fn upgrade_notice(paths: &Paths) -> io::Result<Option<String>> {
    let batch = batch_notice(&paths.asking)?;
    let history = read_if_present(&paths.settings.with_file_name("asked.json"))?
        .as_deref().map(words::app_retired_requests).filter(|text| !text.is_empty());
    let batch = batch.map(|text| format!("{}\n\n{text}", words::APP_DROPPED_BATCH_TITLE));
    let sections = [batch, history].into_iter().flatten().collect::<Vec<_>>();
    Ok((!sections.is_empty()).then(|| sections.join("\n\n")))
}

/// Scrub valid settings in place so unrelated preferences and unrecognized keys survive.
fn scrub_settings(path: &Path, written: &[u8]) -> io::Result<()> {
    let Ok(mut settings) = serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(written) else {
        // Broken copies containing retired fields can't be edited safely. The ordinary
        // settings loader can still recover from a valid backup.
        if SETTINGS_KEYS.iter().skip(1).any(|key| {
            let key = format!("\"{key}\"");
            written.windows(key.len()).any(|part| part == key.as_bytes())
        }) {
            remove(path)?;
        }
        return Ok(());
    };
    let mut changed = false;
    for key in SETTINGS_KEYS {
        changed |= settings.remove(*key).is_some();
    }
    if changed {
        config::write_surely(path, &serde_json::to_vec_pretty(&settings)?)?;
    }
    Ok(())
}

fn temporary(name: &str, file: &str) -> bool {
    name.strip_prefix(file)
        .and_then(|suffix| suffix.strip_prefix('.'))
        .and_then(|suffix| suffix.strip_suffix(".tmp"))
        .and_then(|suffix| suffix.split_once('.'))
        .is_some_and(|(pid, count)| [pid, count].into_iter()
            .all(|number| !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())))
}

fn cleanup_cached_requests(pages: &Path) -> io::Result<()> {
    let accounts = match fs::read_dir(pages) {
        Ok(accounts) => accounts,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in accounts {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        for page in fs::read_dir(entry.path())? {
            let page = page?;
            let name = page.file_name();
            if name.to_str().is_some_and(|name| {
                name.ends_with(".json") && ["requests.", "search_", "outside-album_", "outside-artist_"]
                    .iter().any(|stem| name.starts_with(stem))
            }) && page.file_type()?.is_file() {
                remove(&page.path())?;
            }
        }
    }
    Ok(())
}

fn cleanup(paths: &Paths) -> io::Result<()> {
    let folder = paths.settings.parent().expect("settings have a profile folder");
    let files = ["asked.json", "asking.json", "settings.json", "settings.backup.json"];
    let credential_files = CREDENTIALS.map(|name| format!("secret-{name}"));
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let path = entry.path();
        if matches!(name, "settings.json" | "settings.backup.json") || name.starts_with("settings.damaged-") {
            if let Some(written) = read_if_present(&path)? {
                scrub_settings(&path, &written)?;
            }
        } else if matches!(name, "asked.json" | "asking.json" | "asking.json.part" | "settings.tmp" | "settings.json.tmp" | "asked.tmp" | "asking.tmp")
            || name.starts_with("asked.damaged-") || name.starts_with("asking.damaged-")
            || files.iter().any(|file| temporary(name, file))
            || credential_files.iter().any(|file| name == file || temporary(name, file))
        {
            remove(&path)?;
        }
    }
    #[cfg(windows)]
    for name in CREDENTIALS {
        config::forget_request_credential(name)?;
    }
    cleanup_cached_requests(&paths.pages)
}

pub(crate) fn run(paths: &Paths) -> io::Result<Option<String>> {
    let marker = paths.settings.with_file_name(MARKER);
    let mut upgrade = match read_if_present(&marker)? {
        Some(written) => serde_json::from_slice::<Upgrade>(&written)?,
        None => {
            let upgrade = Upgrade { complete: false, notice: upgrade_notice(paths)? };
            if upgrade.notice.is_some() {
                config::write_surely(&marker, &serde_json::to_vec(&upgrade)?)?;
            }
            upgrade
        }
    };
    if !upgrade.complete {
        // If the process stops during cleanup, the saved notice and remaining work
        // survive. Credential targets are only deleted, never opened for reading.
        let backup = paths.settings.with_extension("backup.json");
        let primary = paths.settings.try_exists()?;
        cleanup(paths)?;
        if primary && !paths.settings.exists()
            && let Some(written) = read_if_present(&backup)?
        {
            config::write_surely(&paths.settings, &written)?;
        }
        upgrade.complete = true;
        config::write_surely(&marker, &serde_json::to_vec(&upgrade)?)?;
    }
    Ok(upgrade.notice)
}

pub(crate) fn acknowledge(paths: &Paths) -> io::Result<()> {
    let marker = paths.settings.with_file_name(MARKER);
    config::write_surely(&marker, &serde_json::to_vec(&Upgrade { complete: true, notice: None })?)
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    struct Profile(std::path::PathBuf);

    impl Profile {
        fn new() -> Self {
            let id = crate::app_nexus_calls::new_id().unwrap();
            let folder = std::env::temp_dir().join(format!("nexus-request-upgrade-{}", id.get()));
            fs::create_dir(&folder).unwrap();
            Self(folder)
        }
    }

    impl Drop for Profile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn upgrade_erases_legacy_settings_and_credentials_only_once() {
        let profile = Profile::new();
        let paths = Paths::in_dir(&profile.0);
        let folder = paths.settings.parent().unwrap();
        let settings = br#"{"requests":true,"lidarr_address":"https://requests.example.test","lidarr_gate":"https://login.example.test","request_singles":false}"#;
        for name in ["settings.json", "settings.backup.json", "settings.damaged-fixture.json"] {
            fs::write(folder.join(name), settings).unwrap();
        }
        let old = ["secret-lidarr-key", "secret-lidarr-token", "secret-lidarr-password", "secret-lidarr-token.4.5.tmp",
            "settings.tmp", "settings.json.1.2.tmp", "asking.json.part", "asking.damaged-fixture.json", "asked.json"];
        for name in old {
            fs::write(folder.join(name), b"[]").unwrap();
        }
        let server_batch = folder.join("requests-fixture.json");
        fs::write(&server_batch, b"server batch").unwrap();
        fs::write(&paths.asking, br#"{"wants":[{"state":"Found","album":"Glass Orchard","artist":"Kite Harbour"},{"state":"Done","album":"Already Placed"}]}"#).unwrap();

        let cache = paths.pages.join("fixture");
        fs::create_dir_all(&cache).unwrap();
        let retired = ["requests.123.json", "search_glass.123.json", "outside-album_glass.123.json"];
        for name in retired {
            fs::write(cache.join(name), b"retired fixture page").unwrap();
        }
        fs::write(cache.join("library.json"), b"offline library").unwrap();

        let notice = run(&paths).unwrap().unwrap();
        assert!(notice.contains("Glass Orchard · Kite Harbour"));
        assert!(!notice.contains("Already Placed"));
        assert!(!paths.asking.exists());
        assert!(retired.iter().all(|name| !cache.join(name).exists()));
        assert!(cache.join("library.json").exists());
        assert_eq!(fs::read(&server_batch).unwrap(), b"server batch");
        for name in old {
            assert!(!folder.join(name).exists(), "{name}");
        }
        for name in ["settings.json", "settings.backup.json", "settings.damaged-fixture.json"] {
            let clean = fs::read(folder.join(name)).unwrap();
            let clean: serde_json::Value = serde_json::from_slice(&clean).unwrap();
            assert_eq!(clean, serde_json::json!({ "request_singles": false }));
        }
        assert_eq!(run(&paths).unwrap().as_deref(), Some(notice.as_str()));
        acknowledge(&paths).unwrap();
        let after = folder.join("secret-lidarr-key");
        fs::write(&after, b"fixture").unwrap();
        assert!(run(&paths).unwrap().is_none());
        assert!(after.exists(), "a completed upgrade never revisits the retired slots");
    }

    #[test]
    fn the_same_notice_keeps_batch_items_albums_and_pending_playlist_details() {
        let profile = Profile::new();
        let paths = Paths::in_dir(&profile.0);
        let asked = paths.settings.with_file_name("asked.json");
        fs::write(&asked, br#"[
            {"title":"Tide Pool","artist":"Kite Harbour","fills":[{"playlist_name":"Field Notes","title":"Coast Road"}]},
            {"title":"Already here","arrived":42,"unfilled":true,"fills":[{"playlist_name":"Walk Home","title":"Last Light"}]},
            {"title":"Complete","arrived":42,"fills":[{"playlist_name":"Done","title":"In place"}]}
        ]"#).unwrap();
        fs::write(&paths.asking, br#"{"wants":[{"album":"Not started","state":"Waiting"}]}"#).unwrap();
        let notice = run(&paths).unwrap().unwrap();
        for words in ["Not started", "Tide Pool · Kite Harbour", "Field Notes · Coast Road", "Walk Home · Last Light"] {
            assert!(notice.contains(words));
        }
        assert!(!notice.contains("Complete") && !notice.contains("In place"));
        assert!(!asked.exists() && !paths.asking.exists());
        assert_eq!(run(&paths).unwrap().as_deref(), Some(notice.as_str()));
        acknowledge(&paths).unwrap();
        assert!(run(&paths).unwrap().is_none());
    }

    #[test]
    fn a_cleanup_retry_keeps_the_list_after_the_old_batch_is_gone() {
        let profile = Profile::new();
        let paths = Paths::in_dir(&profile.0);
        let blocked = paths.settings.with_file_name("secret-lidarr-key");
        fs::create_dir(&blocked).unwrap();
        fs::write(&paths.asking, br#"{"wants":[{"album":"Glass Orchard"}]}"#).unwrap();
        assert!(run(&paths).is_err());
        fs::remove_dir(blocked).unwrap();
        fs::remove_file(&paths.asking).ok();
        assert!(run(&paths).unwrap().unwrap().contains("Glass Orchard"));
    }
}
