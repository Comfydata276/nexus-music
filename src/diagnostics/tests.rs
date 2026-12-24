use super::*;
use std::path::PathBuf;
use std::process::Command;

use diag::{Fault, FaultPlace, FaultShape, Line, Note};
use nexus_core::nexus::{account::{RequestHead, RequestId}, events::LossCounts, proto::SPEAKS};

const AT: i64 = 1_700_000_000;

pub(super) struct TestFolder(PathBuf);

impl TestFolder {
    pub(super) fn new() -> std::io::Result<Self> {
        let path = std::env::temp_dir().join(format!("nexus-diagnostics-{:016x}", fastrand::u64(..)));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }

    pub(super) fn paths(&self) -> config::Paths {
        let mut paths = config::Paths::new();
        paths.settings = self.0.join("settings.json");
        paths.crash_log = self.0.join("crash.log");
        paths.diagnostics = self.0.join("diagnostics.txt");
        paths
    }
}

impl Drop for TestFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn preview_save_and_c6_upload_have_the_same_clean_text() -> std::io::Result<()> {
    let song = "Paper Satellites";
    let album = "Cardboard Orbit";
    let artist = "The Folded Stars";
    let playlist = "Night Trains of Neptune";
    let folder = r"C:\Users\ExampleLocal\Downloads";
    let server = "https://private-music.example.invalid";
    let email = "melody@example.invalid";
    let key = "6f27276c3c90418fbd11b1a3fd30a84c";
    let token = "nxs_demo_xzYuD9427aVpYtUW";
    let odd = "岬🪁\u{202e}\0\t\x1b\r";
    let long = "A".repeat(61_000);
    let text = format!("{song} {album} {artist} {playlist} {folder} {server} {email} {key} {token} {odd} {long}");
    let settings = config::Settings {
        server: server.into(),
        username: email.into(),
        output_device: token.into(),
        output_device_name: text.clone(),
        downloads_dir: folder.into(),
        songs_dir: folder.into(),
        device_name: text.clone(),
        pinned_playlists: vec![playlist.into()],
        ..config::Settings::default()
    };
    let messages = [
        (AT, format!("Couldn't play “{song}”.")),
        (AT + 1, format!("Added to “{playlist}”")),
        (AT + 2, format!("Your downloads are now in {folder}")),
        (AT + 3, format!("In step: {text}\nAnother line: {token}")),
        (AT + 4, "Foreground entered after 123487 ms".into()),
        (AT + 5, format!("Couldn't play “{album}” by {artist}")),
        (i64::MAX, format!("Couldn't play {text}")),
    ];
    let mut observations = diag::Record::default();
    for (at, line) in [
        (AT, Line::Fault(Fault::new(FaultPlace::Playback, FaultShape::Decode))),
        (AT + 2, Line::Note(Note::DownloadsFolderChanged)),
        (AT + 5, Line::Fault(Fault::new(FaultPlace::Playback, FaultShape::Decode))),
    ] {
        observations.note(at as u64 * 1_000, line);
    }
    count_notices(&mut observations, messages);
    let about = Session::about(&settings, true);
    let dir = TestFolder::new()?;
    let paths = dir.paths();
    let crash = &paths.crash_log;
    fs::write(&crash, [
        b"Old bytes \xff\n".as_slice(),
        format!("2023-11-14 22:13:25 UTC version {key} thread {email} at src/audio/exclusive.rs:71: index out of bounds: {text}\n").as_bytes(),
        format!("2023-11-14 22:13:26 UTC version 0.40.13 thread {token} at src/controller.rs:1: already borrowed: {song}\n").as_bytes(),
        format!("2023-11-14 22:13:27 UTC version 0.40.13 thread main at {folder}\\{artist}.rs:222: {album}\n{odd}{playlist}\n").as_bytes(),
        b"bad date UTC version 0.40.13 thread main at src/main.rs:76: no message\n",
    ].concat())?;
    let preview = preview_text(&paths, Session { about, observations, linking: String::new() });
    export_report(&paths, Session { about, observations: diag::Record::default(), linking: String::new() })?;
    assert_eq!(fs::read(&paths.diagnostics)?, preview.as_bytes());
    let model = diag::Report::read(&preview).unwrap();
    let upload = diag::Upload::new(RequestHead { speaks: SPEAKS, restore: 0 }, RequestId::new(1).unwrap(), &model).unwrap();
    assert_eq!(upload.text(), preview);
    assert_eq!(model.about.loss, LossCounts::default());
    assert!(!preview.contains("Fault in playback: other"));
    for raw in [song, album, artist, playlist, folder, "ExampleLocal", server, email, key, token, "岬", "🪁", "AAAAAAAA", "123487"] {
        assert!(!preview.contains(raw), "included {raw:?}");
    }
    assert!(preview.bytes().all(|b| b == b'\n' || matches!(b, 32..=126)));
    for expected in [
        "HTTPS: yes",
        "2023-11-14 22:13:25  App message shown  (6 times since 2023-11-14 22:13:20)",
        "2023-11-14 22:13:22  Downloads folder changed",
        "2023-11-14 22:13:25  Fault in playback: decode  (2 times since 2023-11-14 22:13:20)",
        "2023-11-14 22:13:25  Fault in audio output: out of bounds at exclusive.rs:71",
        "2023-11-14 22:13:26  Fault in app: borrow conflict at controller.rs:1",
        "2023-11-14 22:13:27  Fault in app: panic at other:222",
    ] {
        assert!(preview.contains(expected), "missing {expected:?} in {preview:?}");
    }
    Ok(())
}

#[test]
fn the_hook_writes_no_panic_payload_even_to_the_crash_log() -> std::io::Result<()> {
    const CHILD: &str = "NEXUS_W6A_PANIC_TEST_CHILD";
    const PRIVATE: &str = "Paper Satellites C:\\Users\\ExampleLocal\t岬\nprivate@example.invalid nxs_fake_0123456789";
    if std::env::var_os(CHILD).is_some() {
        install_panic_hook();
        assert!(std::panic::catch_unwind(|| panic!("already borrowed: {PRIVATE}")).is_err());
        return Ok(());
    }

    let dir = TestFolder::new()?;
    let child = Command::new(std::env::current_exe()?)
        .args(["--exact", "diagnostics::tests::the_hook_writes_no_panic_payload_even_to_the_crash_log"])
        .env(CHILD, "1")
        .env("NEXUS_MUSIC_HOME", &dir.0)
        .output()?;
    assert!(child.status.success(), "hook child exited {}", child.status);
    assert!(!String::from_utf8_lossy(&child.stderr).contains("Paper Satellites"));
    let log = dir.0.join("data/v1/crash.log");
    let line = fs::read_to_string(&log)?;
    assert_eq!(line.lines().count(), 1);
    let (at, words) = line.trim_end_matches('\n').split_once('\t').unwrap();
    assert!(at.parse::<u64>().is_ok());
    assert!(words.starts_with("Fault in app: borrow conflict at tests.rs:"));
    append_fault(&log, AT as u64 * 1_000, Some(("src/audio/engine.rs", 82)), PRIVATE)?;
    let text = fs::read_to_string(&log)?;
    assert!(text.ends_with("1700000000000\tFault in playback: panic at engine.rs:82\n"));
    assert!(!text.contains("ExampleLocal"));
    // C54: a listed app file is recorded as it always was, with nothing beside it.
    assert!(!places_path(&log).exists());
    Ok(())
}

// C54 closing round: crash places never take more than two files of the read window's size.
// Past 64 KiB the file becomes `crash-places.old.log` (replacing an earlier one) and a new one
// starts with the newest line.
#[test]
fn crash_places_are_kept_to_two_files_of_the_read_window() -> std::io::Result<()> {
    let dir = TestFolder::new()?;
    let log = dir.0.join("crash.log");
    let dependency = Some(("/home/someone/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/i-slint-core-1.19.1/window.rs", 429));
    let line = "1\tin i-slint-core 1.19.1 window.rs:1: earlier\n";
    let full = line.repeat(CRASH_WINDOW as usize / line.len() + 1);
    assert!(full.len() as u64 > CRASH_WINDOW);
    fs::write(places_path(&log), &full)?;
    fs::write(old_places_path(&log), "an earlier old file\n")?;
    append_fault(&log, AT as u64 * 1_000, dependency, "index out of bounds: the len is 3 but the index is 5")?;
    assert_eq!(fs::read_to_string(old_places_path(&log))?, full, "the full file became the old one, replacing the earlier");
    let new = fs::read_to_string(places_path(&log))?;
    assert_eq!(new, "1700000000000\tin i-slint-core 1.19.1 window.rs:429: index out of bounds: the len is 3 but the index is 5\n");
    // Under the limit, it is added to as before.
    append_fault(&log, AT as u64 * 1_000 + 1, dependency, "explicit panic")?;
    assert_eq!(fs::read_to_string(places_path(&log))?.lines().count(), 2);
    assert_eq!(fs::read_to_string(old_places_path(&log))?, full);
    // Exactly at the limit is not past it.
    let exact = "x".repeat(CRASH_WINDOW as usize);
    fs::write(places_path(&log), &exact)?;
    append_fault(&log, AT as u64 * 1_000 + 2, dependency, "explicit panic")?;
    assert!(fs::read_to_string(places_path(&log))?.starts_with(&exact));
    assert_eq!(fs::read_to_string(old_places_path(&log))?, full);
    Ok(())
}

// C54: a panic inside Rust's standard library (here an assertion in `step_by`, raised in std's
// own file, not the caller's) is recorded as "other" in the crash log as before, and beside it
// with the crate, the compiler's version, the path inside the crate and the line, never a
// folder before the crate; a dependency's panic whose words carry the person's has them hidden.
#[test]
fn a_panic_outside_the_apps_files_is_placed_by_crate_version_path_and_line() -> std::io::Result<()> {
    const CHILD: &str = "NEXUS_C54_PANIC_PLACE_CHILD";
    if std::env::var_os(CHILD).is_some() {
        install_panic_hook();
        assert!(std::panic::catch_unwind(|| std::iter::repeat(0u8).step_by(std::hint::black_box(0)).next()).is_err());
        return Ok(());
    }
    let dir = TestFolder::new()?;
    let child = Command::new(std::env::current_exe()?)
        .args(["--exact", "diagnostics::tests::a_panic_outside_the_apps_files_is_placed_by_crate_version_path_and_line"])
        .env(CHILD, "1")
        .env("NEXUS_MUSIC_HOME", &dir.0)
        .output()?;
    assert!(child.status.success(), "hook child exited {}", child.status);
    let log = dir.0.join("data/v1/crash.log");
    let crash = fs::read_to_string(&log)?;
    let (_, fault) = crash.trim_end().split_once('\t').unwrap();
    assert!(fault.starts_with("Fault in app: assertion failed at other:"), "{fault}");
    let places = fs::read_to_string(places_path(&log))?;
    assert_eq!(places.lines().count(), 1, "{places}");
    let (at, said) = places.trim_end().split_once('\t').unwrap();
    assert_eq!(at, crash.split_once('\t').unwrap().0, "the same time as its fault line");
    let expected = format!("in core {} src/iter/adapters/step_by.rs:", env!("NEXUS_RUST_VERSION"));
    assert!(said.starts_with(&expected), "{said:?} should start {expected:?}");
    assert!(said.ends_with(": assertion failed: step != 0"), "{said}");
    let line: u32 = said[expected.len()..].split(':').next().unwrap().parse().unwrap();
    assert!(line > 0);
    assert!(!said.contains("/rustc/") && !said.contains("library/"), "{said}");

    // A dependency's file, with the person's words in its message.
    let private = "no song Paper Satellites at C:\\Users\\ExampleLocal\\Music for private@example.invalid nxs_fake_0123456789";
    append_fault(&log, AT as u64 * 1_000,
        Some(("C:\\Users\\ExampleLocal\\.cargo\\registry\\src\\index.crates.io-1949cf8c6b5b557f\\i-slint-core-1.19.1\\window.rs", 429)), private)?;
    let crash = fs::read_to_string(&log)?;
    assert!(crash.ends_with("1700000000000\tFault in app: panic at other:429\n"), "the sent line as before");
    let places = fs::read_to_string(places_path(&log))?;
    assert!(places.ends_with("1700000000000\tin i-slint-core 1.19.1 window.rs:429: no … at … for …\n"), "{places}");
    for raw in ["ExampleLocal", "Users", "Paper", "Satellites", "private@", "nxs_fake", ".cargo", "registry"] {
        assert!(!places.contains(raw), "included {raw:?}");
    }

    // On the page and in the saved file only, after "not sent"; never in the report itself.
    let page = with_linking("REPORT".into(), &with_places(String::new(), &log));
    assert!(page.starts_with("REPORT\n\nOn this PC only, not sent:\nCrash in core "), "{page}");
    assert!(page.ends_with("Crash in i-slint-core 1.19.1 window.rs:429: no … at … for … (2023-11-14 22:13:20 UTC)"), "{page}");
    assert!(with_places("Linking: one host".into(), &dir.0.join("elsewhere/crash.log")) == "Linking: one host");
    Ok(())
}

/// C68 R2: the title bar's lines are kept (the last 20) beside the crash log and shown, the
/// last five, after "not sent" on the page and in the saved file; never in the sent report.
#[test]
fn title_bar_lines_are_kept_and_shown_on_this_pc_only() -> std::io::Result<()> {
    let dir = TestFolder::new()?;
    let paths = dir.paths();
    fs::create_dir_all(paths.crash_log.parent().unwrap())?;
    for start in 1..=25 {
        title_bar(&paths, &format!("taken over at this start after {start} tries, 60 ms after the first; the window was in front; frame the app's own"));
    }
    worker_done();
    let kept = fs::read_to_string(title_bar_path(&paths.crash_log))?;
    assert_eq!(kept.lines().count(), 20, "{kept}");
    assert!(kept.lines().next().unwrap().contains("after 6 tries") && kept.ends_with("frame the app's own\n"));
    let page = with_linking("REPORT".into(), &with_places("Linking: one host".into(), &paths.crash_log));
    let shown = page.strip_prefix("REPORT\n\nOn this PC only, not sent:\nLinking: one host\n").expect(&page);
    assert_eq!(shown.lines().count(), 5, "{shown}");
    assert!(shown.lines().all(|line| line.starts_with("Title bar taken over at this start after 2") && line.ends_with(" UTC)")), "{shown}");
    assert!(shown.contains("after 21 tries") && shown.contains("after 25 tries"));
    // The file he exports carries them; the report sent to the server doesn't.
    let session = Session { about: Session::about(&config::Settings::default(), true), observations: diag::Record::default(), linking: String::new() };
    export_report(&paths, session)?;
    let exported = fs::read_to_string(&paths.diagnostics)?;
    assert!(exported.contains("\n\nOn this PC only, not sent:\nTitle bar taken over at this start after 21 tries") && exported.contains("after 25 tries"), "{exported}");
    let sent = report_text(&paths)?;
    assert!(!sent.contains("Title bar") && diag::Report::read(&sent).is_ok());
    Ok(())
}

/// Waits for what was queued on the Diagnostics worker before now.
fn worker_done() {
    let (done, wait) = mpsc::channel();
    worker().spawn(move || { let _ = done.send(()); });
    wait.recv_timeout(Duration::from_secs(10)).expect("the Diagnostics worker");
}

/// C68 F3: a title bar line is written by the Diagnostics worker, after what it has queued
/// (its clean-up, an export), never by the caller (the window's thread); and its folder is made
/// when a first start hasn't made it yet.
#[test]
fn title_bar_lines_are_written_by_the_diagnostics_worker_into_a_folder_it_makes() -> std::io::Result<()> {
    let dir = TestFolder::new()?;
    let mut paths = dir.paths();
    paths.crash_log = dir.0.join("data").join("crash.log");
    let path = title_bar_path(&paths.crash_log);
    assert!(!path.parent().unwrap().exists(), "no data folder yet");
    let (go, held) = mpsc::channel::<()>();
    worker().spawn(move || { let _ = held.recv_timeout(Duration::from_secs(10)); });
    title_bar(&paths, "taken over at this start after 1 try, 0 ms after the first; the window was in front; frame the app's own");
    assert!(!path.exists(), "not written by the caller");
    go.send(()).unwrap();
    worker_done();
    assert!(fs::read_to_string(&path)?.ends_with("\ttaken over at this start after 1 try, 0 ms after the first; the window was in front; frame the app's own\n"));
    Ok(())
}

#[test]
fn crash_tail_and_rendered_entries_are_bounded() -> std::io::Result<()> {
    let dir = TestFolder::new()?;
    let paths = dir.paths();
    let log = &paths.crash_log;
    let crash_line = "1700000000000\tFault in app: no panic payload\n";
    fs::write(&log, format!("old{}\n{}", "x".repeat(CRASH_WINDOW as usize), crash_line.repeat(250)))?;
    assert_eq!(recent_crash_text(&log)?, crash_line.repeat(250));

    let session = Session {
        about: Session::about(&config::Settings::default(), false),
        observations: diag::Record::default(),
        linking: String::new(),
    };
    checkpoint(&paths, session)?;
    let report = report_text(&paths)?;
    assert!(report.contains("Fault in app: no panic payload  (250 times since 2023-11-14 22:13:20)"));
    assert!(report.split_once("times in UTC):\n").unwrap().1.lines().count() <= diag::MAX_ENTRIES);
    assert!(report.lines().all(|line| line.len() <= diag::MAX_LINE_CHARS));
    assert!(report.len() < diag::CALL_BYTES);
    fs::remove_file(log)?;
    assert!(report_text(&paths)?.ends_with("  (nothing yet)"));
    Ok(())
}

#[test]
fn typed_window_observations_join_the_clean_record() {
    let expected = [
        Line::Note(Note::MediaButtonStarted),
        Line::Note(Note::MediaButtonNothingToResume),
        Line::Fault(Fault::new(FaultPlace::Foreground, FaultShape::Refused)),
    ];
    for line in expected {
        observe(line);
    }
    let observations = OBSERVED.take();
    assert_eq!(observations.entries().iter().map(|entry| entry.line).collect::<Vec<_>>(), expected);
}

#[test]
fn connection_fault_uses_the_error_variant_and_ignores_its_words() {
    use crate::subsonic::ApiError;
    let message = "Paper Satellites C:\\Users\\ExampleLocal".to_string();
    assert_eq!(connection_shape(&ApiError::Network(message.clone())), FaultShape::Connection);
    assert_eq!(connection_shape(&ApiError::NotSubsonic(message.clone())), FaultShape::UnexpectedAnswer);
    assert_eq!(connection_shape(&ApiError::Server { code: 40, message }), FaultShape::Refused);
}

#[test]
fn a_failed_checkpoint_still_shows_the_local_report() -> std::io::Result<()> {
    let dir = TestFolder::new()?;
    let paths = dir.paths();
    fs::create_dir(record_path(&paths))?;
    let mut observations = diag::Record::default();
    observations.note(AT as u64 * 1_000, Line::Fault(Fault::new(FaultPlace::App, FaultShape::Write)));
    let about = Session::about(&config::Settings::default(), false);
    let text = local_text(&paths, Session { about, observations, linking: String::new() })?;
    assert!(text.contains("Fault in app: write"));
    assert!(!STORE.with_borrow(|store| store.current));
    assert!(report_text(&paths).is_err());
    Ok(())
}

#[cfg(windows)]
#[test]
fn windows_record_survives_a_blocked_replace_and_killed_write() -> std::io::Result<()> {
    use std::io::{BufRead, BufReader};
    use std::os::windows::fs::OpenOptionsExt;
    use std::process::Stdio;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

    const CHILD_HOME: &str = "NEXUS_W6T_CUT_RECORD";
    const READY: &str = "partially written Diagnostics checkpoint";
    if let Some(path) = std::env::var_os(CHILD_HOME) {
        let steps = config::Steps {
            flush: |temp| {
                // Cut the temporary file between the write and its durable placement.
                temp.set_len(5)?;
                temp.sync_all()?;
                eprintln!("{READY}");
                let _ = std::io::stdin().read(&mut [0; 1]);
                Err(std::io::Error::other("the parent should have killed this process"))
            },
            ..config::REPLACING
        };
        return config::write_whole(Path::new(&path), b"incomplete fixture", config::Durable::Flushed, &steps).map(drop);
    }

    let temp = TestFolder::new()?;
    let paths = temp.paths();
    let path = record_path(&paths);
    let about = Session::about(&config::Settings::default(), false);
    let mut observations = diag::Record::default();
    observations.note(AT as u64 * 1_000, Line::Note(Note::DownloadsFolderChanged));
    let mut store = ReportStore::default();
    store.checkpoint(&path, Session { about, observations: observations.clone(), linking: String::new() })?;
    let old = fs::read(&path)?;

    // Windows denies replacement while this handle withholds delete sharing.
    let reader = fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&path)?;
    assert!(store.checkpoint(&path, Session { about, observations, linking: String::new() }).is_err());
    assert_eq!(fs::read(&path)?, old);
    drop(reader);
    store.checkpoint(&path, Session { about, observations: diag::Record::default(), linking: String::new() })?;
    let whole = fs::read(&path)?;
    assert_ne!(whole, old);
    let mut child = Command::new(std::env::current_exe()?)
        .args(["--exact", "diagnostics::tests::windows_record_survives_a_blocked_replace_and_killed_write", "--nocapture"])
        .env(CHILD_HOME, &path)
        .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn()?;
    let ready = BufReader::new(child.stderr.take().unwrap()).lines()
        .map_while(Result::ok).any(|line| line == READY);
    child.kill()?;
    assert!(!child.wait()?.success());
    assert!(ready);
    assert_eq!(fs::read(&path)?, whole);
    assert!(fs::read_dir(path.parent().unwrap())?.flatten()
        .any(|entry| entry.path().extension().is_some_and(|extension| extension == "tmp")));

    clear_report_leftovers(&paths);
    assert!(!fs::read_dir(path.parent().unwrap())?.flatten()
        .any(|entry| entry.path().extension().is_some_and(|extension| extension == "tmp")));
    assert_eq!(fs::read(&path)?, whole);
    assert!(report_text(&paths)?.contains("Downloads folder changed  (2 times since"));
    Ok(())
}

#[test]
fn the_page_and_the_saved_file_say_how_this_build_links_and_the_report_sent_does_not() -> std::io::Result<()> {
    let dir = TestFolder::new()?;
    let paths = dir.paths();
    let session = || Session {
        about: Session::about(&config::Settings::default(), true),
        observations: diag::Record::default(),
        linking: "Linking: steering (one-host not built in). Line: ready. Server judges: not asked.".into(),
    };
    let preview = preview_text(&paths, session());
    assert!(preview.ends_with("\n\nOn this PC only, not sent:\nLinking: steering (one-host not built in). Line: ready. Server judges: not asked."), "{preview}");
    export_report(&paths, session())?;
    assert_eq!(fs::read(&paths.diagnostics)?, preview.as_bytes());
    // What is sent is the report as kept, which the server reads back exactly.
    let sent = report_text(&paths)?;
    assert!(!sent.contains("Linking:"));
    assert!(diag::Report::read(&sent).is_ok());
    assert_eq!(preview.strip_suffix("\n\nOn this PC only, not sent:\nLinking: steering (one-host not built in). Line: ready. Server judges: not asked."), Some(sent.as_str()));
    Ok(())
}
