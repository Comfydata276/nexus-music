//! The fresh start: whatever 0.x left on this PC is there after 1.x has run, the same bytes and
//! the same time, and 1.x has taken nothing of it for its own.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::{INSIDE, OWN, Paths, first_over_an_older, inside};
use crate::controller::Controller;
#[cfg(not(windows))]
use crate::nexus::vault;

/// The folder the test's window is signed in under (`Controller::test_window`): 0.x's things
/// here have the same name, as they would for the same person.
const PERSON: &str = "recap-fixture";

/// Everything under `dir` that is not in a folder of 1.x's own.
fn old_files(dir: &Path, found: &mut BTreeMap<PathBuf, (Vec<u8>, SystemTime)>) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            if entry.file_name() != OWN && entry.file_name() != INSIDE {
                old_files(&path, found);
            }
        } else {
            found.insert(path.clone(), (fs::read(&path).unwrap(), entry.metadata().unwrap().modified().unwrap()));
        }
    }
}

/// What 0.41 has in a profile, and names 1.x would clear, claim or write if they were its own.
fn seed(home: &Path, chosen: &Path) {
    let index = r#"[{"song":{"id":"old","title":"Paper Boats","suffix":"flac"},"file":"old.flac"}]"#;
    let settings = serde_json::json!({
        "server": "https://music.example.org", "username": "ada", "volume": 0.3, "theme": "Ocean",
        "downloads_dir": chosen, "pinned_playlists": ["p1"], "sign_in_email": "ada@example.org",
    })
    .to_string();
    let files: &[(&str, &str)] = &[
        ("config/settings.json", &settings),
        ("config/settings.backup.json", &settings),
        ("config/settings.tmp", "{"),
        ("config/settings.json.12.3.tmp", "{"),
        ("config/queue.json", "{}"),
        ("config/queue-place.json", "{}"),
        ("config/queue-recap-fixture.json", "{}"),
        ("config/history-recap-fixture.json", "[]"),
        ("config/plays.json", "[]"),
        ("config/plays.log", "line\n"),
        ("config/pending.json", "[]"),
        ("config/pending-recap-fixture.json", "[]"),
        ("config/pending-recap-fixture.tmp", "["),
        ("config/asked.json", "{}"),
        ("config/asking.json", r#"{"wants":[{"album":"Glass Orchard","state":"Waiting"}]}"#),
        ("config/asking.json.part", "{"),
        ("config/nexus-legacy.json", r#"{"server":"https://music.example.org","username":"ada"}"#),
        ("config/requests-upgrade.json", r#"{"complete":false,"notice":null}"#),
        ("config/credential", "Nexus Music\nada@https://music.example.org\nan old password"),
        ("config/secret-nexus-sign-in", "nexus-kept-1\nW\n{\"folder\":\"recap-fixture\"}"),
        ("config/secret-nexus-sign-in~00000000000000aa~0", "a part no head names"),
        ("config/secret-lidarr-key", "a key"),
        ("cache/discover.json", "{}"),
        ("cache/covers/al-1_300", "a picture"),
        ("cache/pages/ada/search_boats.json", "{}"),
        ("cache/pages/ada/library.json", "{}"),
        ("cache/buffers/1-old.part", "streaming"),
        ("cache/songs/old.flac", "a song"),
        ("data/crash.log", "1700000000000\tFault in app: panic at main.rs:1\n"),
        ("data/lyrics/old.json", "{}"),
        ("data/exports/A list.csv", "a,b\n"),
        ("data/listening-journal/state.json", "{}"),
        ("data/downloads/index.json", index),
        ("data/downloads/index-recap-fixture.json", index),
        ("data/downloads/index-recap-fixture.tmp", "["),
        ("data/downloads/old.flac", "a song"),
        ("data/downloads/old.flac.1.part", "a pi"),
        ("chosen/index.json", index),
        ("chosen/index-recap-fixture.json", index),
        ("chosen/old.flac", "a song"),
        ("chosen/old.flac.1.part", "a pi"),
        ("chosen/recap-fixture/index-recap-fixture.json", index),
        ("chosen/recap-fixture/old.flac", "a song"),
        ("chosen/recap-fixture/old.flac.1.part", "a pi"),
    ];
    for (name, text) in files {
        let path = home.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

/// The app's start, a sign-in, a song folder and a downloads folder chosen where 0.x had its
/// own, a sign-out, and all of it again. (Windows' credentials: `vault.rs`' own test. The real
/// app's start on a seeded profile is walked at each milestone.)
#[test]
fn what_0x_left_is_there_after_1x_has_run_and_none_of_it_is_taken() {
    let _loop = crate::controller::test_loop::take();
    let home = std::env::temp_dir().join(super::temp_for(Path::new("nexus-fresh-start")));
    let chosen = home.join("chosen");
    seed(&home, &chosen);
    let mut before = BTreeMap::new();
    old_files(&home, &mut before);
    assert!(before.len() > 40, "{}", before.len());

    for start in 1..=2 {
        let paths = Paths::in_dir(&home);
        // Its own secrets, under the names 0.x used too.
        #[cfg(not(windows))]
        let names = ["nexus-sign-in", "nexus-device"];
        #[cfg(not(windows))]
        {
            vault::sweep(&paths, &names);
            for name in names {
                assert_eq!(vault::read(&paths, name), Ok(None), "start {start}: 0.x's {name} is not taken");
                assert!(vault::write(&paths, name, &"x".repeat(3 * vault::BLOB_MAX)));
            }
        }
        let ctl = Controller::test_window(paths.clone());
        {
            let mut settings = ctl.settings.borrow_mut();
            assert_eq!((settings.server.as_str(), settings.sign_in_email.as_str()), ("", ""), "start {start}");
            if start == 1 {
                assert_eq!((settings.volume, settings.theme.as_str(), settings.pinned_playlists.len()), (0.8, "Violet", 0));
                assert!(settings.downloads_dir.is_empty() && settings.downloads_dirs.is_empty());
            }
            // Chosen by the person as Settings does it: the folder 0.x used.
            let own = ctl.place_in(chosen.clone());
            assert_eq!(own, chosen.join(INSIDE));
            settings.songs_dir = own.join("songs").display().to_string();
            if start == 2 {
                settings.downloads_dirs.insert(PERSON.into(), own.display().to_string());
            }
        }
        // (Nothing listens there.)
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "ada", "secret"));
        assert_eq!(ctl.account(), PERSON);
        ctl.load_account();
        assert!(!ctl.downloads.borrow().has("old"), "start {start}: 0.x's downloads are not listed");
        assert!(ctl.downloads_dir_for(&ctl.account()).starts_with(if start == 1 { home.join("data").join(OWN) } else { inside(&chosen) }));
        ctl.save_settings();
        ctl.save_queue();
        ctl.sign_out("", None);
        assert!(ctl.saver.flush());
        #[cfg(not(windows))]
        for name in names {
            assert!(vault::forget(&paths, name));
        }
        ctl.release_test_window();
        drop(ctl);

        let mut after = BTreeMap::new();
        old_files(&home, &mut after);
        let gone: Vec<_> = before.keys().filter(|path| !after.contains_key(*path)).collect();
        let new: Vec<_> = after.keys().filter(|path| !before.contains_key(*path)).collect();
        let changed: Vec<_> = after.iter().filter(|(path, now)| before.get(*path).is_some_and(|was| was != *now)).map(|(path, _)| path).collect();
        assert!(gone.is_empty() && new.is_empty() && changed.is_empty(), "start {start}: gone {gone:?}, new {new:?}, changed {changed:?}");
    }
    let _ = fs::remove_dir_all(&home);
}

/// 1.x's first run on a PC that had 0.x is known for one: not on a new PC, and not again, an update
/// of 1.x or a time back on 0.x in between or not. (How long it is said:
/// `controller::update_offer_tests`.)
#[test]
fn the_first_run_over_0x_is_known_and_no_other_is_taken_for_it() {
    let home = std::env::temp_dir().join(super::temp_for(Path::new("nexus-says-fresh")));
    let config = home.join("config");
    assert!(!first_over_an_older(&config), "a new PC");
    Paths::in_dir(&home);
    assert!(!first_over_an_older(&config), "its second run");
    fs::remove_dir_all(&home).unwrap();

    seed(&home, &home.join("chosen"));
    assert!(first_over_an_older(&config), "the first run over 0.x");
    Paths::in_dir(&home);
    assert!(!first_over_an_older(&config), "the next run");
    fs::write(config.join("settings.json"), "{}").unwrap();
    assert!(!first_over_an_older(&config), "after a time back on 0.x");
    let _ = fs::remove_dir_all(&home);
}
