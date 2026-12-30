//! The program itself, as the container runs it: its settings, its id, its health check, and
//! what it writes to its log. Loopback only; the folders are made for each test and removed.

#[path = "fixtures/loopback.rs"]
mod loopback;

use nexus_core::nexus::{line::{self, Kind, SharingPost}, proto};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const PROGRAM: &str = env!("CARGO_BIN_EXE_nexus-music-server");

struct Folders {
    root: PathBuf,
}

impl Folders {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("nexus-server-program-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::create_dir_all(root.join("state")).unwrap();
        Folders { root }
    }

    fn data(&self) -> PathBuf {
        self.root.join("data")
    }

    fn state(&self) -> PathBuf {
        self.root.join("state")
    }
}

impl Drop for Folders {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn command(settings: &[(&str, &str)], arguments: &[&str]) -> Command {
    let mut command = Command::new(PROGRAM);
    command.env_clear().args(arguments);
    for (name, value) in settings {
        command.env(name, value);
    }
    command
}

fn settings_for(folders: &Folders, at: SocketAddr) -> Vec<(&'static str, String)> {
    // A made-up address of a documentation range: nothing on loopback is the proxy.
    settings_with_proxy(folders, at, "192.0.2.10")
}

fn settings_with_proxy(folders: &Folders, at: SocketAddr, proxy: &str) -> Vec<(&'static str, String)> {
    vec![
        ("NEXUS_MUSIC_SERVER", "http://aurral:3001".into()),
        ("NEXUS_PROXY", proxy.into()),
        ("NEXUS_DATA", folders.data().display().to_string()),
        ("NEXUS_STATE", folders.state().display().to_string()),
        ("NEXUS_LISTEN", at.to_string()),
    ]
}

fn borrowed<'a>(settings: &'a [(&'static str, String)]) -> Vec<(&'static str, &'a str)> {
    settings.iter().map(|(name, value)| (*name, value.as_str())).collect()
}

fn health(settings: &[(&'static str, String)]) -> Output {
    command(&borrowed(settings), &["health"]).output().unwrap()
}

fn serve(settings: &[(&'static str, String)]) -> Child {
    command(&borrowed(settings), &[]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
}

/// Waits until the health check passes, and says so.
fn healthy(settings: &[(&'static str, String)]) {
    let start = Instant::now();
    loop {
        let output = health(settings);
        if output.status.success() {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "never healthy: {}", String::from_utf8_lossy(&output.stderr));
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Stops it, and gives back all it wrote.
fn stop(mut child: Child) -> String {
    child.kill().unwrap();
    child.wait().unwrap();
    let mut written = String::new();
    child.stdout.take().unwrap().read_to_string(&mut written).unwrap();
    child.stderr.take().unwrap().read_to_string(&mut written).unwrap();
    written
}

fn kept_id(state: &Path) -> String {
    std::fs::read_to_string(state.join("backend-id")).unwrap().trim_end().to_string()
}

/// A switch whose value is not text at all is no "not given": it stops, as any other wrong word does.
#[test]
#[cfg(unix)]
fn a_switch_that_is_not_text_is_named_and_it_stops() {
    use std::os::unix::ffi::OsStrExt;
    let folders = Folders::new("not-text");
    let settings = settings_for(&folders, "127.0.0.1:9".parse().unwrap());
    for name in ["NEXUS_LINKING", "NEXUS_JAMS", "NEXUS_JAMS_APP"] {
        let output = command(&borrowed(&settings), &["health"]).env(name, std::ffi::OsStr::from_bytes(b"on\xff")).output().unwrap();
        let said = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.code() == Some(2) && said.starts_with(&format!("{name} is wrong")), "{name}: {:?}, {said}", output.status);
    }
}

/// A 1.x program started, by mistake or in a hurry, on the folders of the 0.x server: whatever
/// it is told to do it says so, and writes nothing there: no lock, no journal, no copy.
#[test]
fn a_0x_servers_folders_are_refused_by_every_command_and_nothing_is_written_there() {
    let folders = Folders::new("older");
    let (data, state) = (folders.data(), folders.state());
    let mut head = b"SQLite format 3\0".to_vec();
    head.resize(4096, 0);
    head[60..64].copy_from_slice(&11u32.to_be_bytes());
    head[68..72].copy_from_slice(&0x4e58_4d53u32.to_be_bytes());
    std::fs::write(data.join("nexus.db"), &head).unwrap();
    std::fs::write(data.join("nexus.db-wal"), b"written ahead, made up").unwrap();
    std::fs::create_dir(data.join("copies")).unwrap();
    // What a start would take away at once: a copy that was only half made.
    std::fs::write(data.join("copies/.making-1.db"), b"half made").unwrap();
    std::fs::write(state.join("kept"), b"nexus-music-server store kept apart 6\n").unwrap();
    let everything = || {
        let mut found = Vec::new();
        for folder in [data.clone(), data.join("copies"), state.clone()] {
            found.push((folder.clone(), folder.metadata().unwrap().modified().unwrap(), None));
            for entry in std::fs::read_dir(folder).unwrap() {
                let (place, bytes) = entry.map(|entry| (entry.path(), std::fs::read(entry.path()).ok())).unwrap();
                found.push((place.clone(), place.metadata().unwrap().modified().unwrap(), bytes));
            }
        }
        found.sort();
        found
    };
    let before = everything();
    let copy = data.join("nexus.db").display().to_string();
    let settings = settings_for(&folders, "127.0.0.1:9".parse().unwrap());
    for told in [&[][..], &["put-back", &copy], &["take-as-is"], &["set-up", "someone@example.test"], &["recover", "someone@example.test"]] {
        let output = command(&borrowed(&settings), told).output().unwrap();
        let said = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(!output.status.success() && said.contains("older than 1.0") && said.contains("two new, empty folders"), "{told:?}: {said}");
        assert!(everything() == before, "{told:?} wrote something");
    }
}

#[test]
fn a_missing_or_wrong_setting_is_named_and_it_stops() {
    let folders = Folders::new("settings");
    let data = folders.data().display().to_string();
    let state = folders.state().display().to_string();
    let inside = folders.data().join("state");
    std::fs::create_dir_all(&inside).unwrap();
    let inside = inside.display().to_string();
    let missing = folders.root.join("nowhere").display().to_string();
    let base = [("NEXUS_MUSIC_SERVER", "http://aurral:3001"), ("NEXUS_PROXY", "172.18.0.2"), ("NEXUS_DATA", data.as_str()), ("NEXUS_STATE", state.as_str()), ("NEXUS_LISTEN", "127.0.0.1:9")];
    let cases: &[(&str, Option<&str>, &str)] = &[
        ("NEXUS_MUSIC_SERVER", None, "NEXUS_MUSIC_SERVER is missing"),
        ("NEXUS_PROXY", None, "NEXUS_PROXY is missing"),
        ("NEXUS_MUSIC_SERVER", Some("aurral:3001"), "NEXUS_MUSIC_SERVER is wrong"),
        ("NEXUS_PROXY", Some("npm:81"), "NEXUS_PROXY is wrong"),
        ("NEXUS_LISTEN", Some("everywhere"), "NEXUS_LISTEN is wrong"),
        ("NEXUS_LINKING", Some("false"), "NEXUS_LINKING is wrong"),
        ("NEXUS_JAMS", Some("true"), "NEXUS_JAMS is wrong"),
        ("NEXUS_JAMS_APP", Some("true"), "NEXUS_JAMS_APP is wrong"),
        ("NEXUS_JAMS", Some("on"), "NEXUS_JAMS is on and NEXUS_PUBLIC_ORIGIN is missing"),
        ("NEXUS_STATE", Some(inside.as_str()), "NEXUS_STATE is wrong"),
        ("NEXUS_DATA", Some(missing.as_str()), "NEXUS_DATA is wrong: there is no folder"),
        ("NEXUS_STATE", Some(missing.as_str()), "NEXUS_STATE is wrong: there is no folder"),
    ];
    for &(name, value, said) in cases {
        let mut settings: Vec<(&str, &str)> = base.iter().copied().filter(|(other, _)| *other != name).collect();
        if let Some(value) = value {
            settings.push((name, value));
        }
        let output = command(&settings, &[]).output().unwrap();
        let written = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{name}: {written}");
        assert!(written.starts_with(said), "{name}: {written}");
        assert!(std::fs::read_dir(folders.state()).unwrap().next().is_none(), "{name}: nothing is made in the store");
    }
}

fn proxy_call(at: SocketAddr, method: &str, path: &str) -> (u16, Vec<u8>) {
    let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
    socket.bind(&"127.0.0.2:0".parse::<SocketAddr>().unwrap().into()).unwrap();
    socket.connect(&at.into()).unwrap();
    let mut stream: TcpStream = socket.into();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    write!(stream, "{method} {path} HTTP/1.1\r\nHost: nexus.example.org\r\nX-Nexus-Scheme: https\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).unwrap();
    let end = answer.windows(4).position(|bytes| bytes == b"\r\n\r\n").unwrap();
    let head = std::str::from_utf8(&answer[..end]).unwrap();
    let status = head.split_ascii_whitespace().nth(1).unwrap().parse().unwrap();
    (status, answer.split_off(end + 4))
}

#[test]
fn the_program_advertises_and_serves_linking_together() {
    let folders = Folders::new("linking");
    let (_lease, at) = loopback::child();
    let mut settings = settings_with_proxy(&folders, at, "127.0.0.2");
    settings.push(("NEXUS_LIVE_LINES", "16".into()));
    for value in [None, Some("off"), Some("on")] {
        if let Some(value) = value {
            settings.push(("NEXUS_LINKING", value.into()));
        }
        let child = serve(&settings);
        healthy(&settings);
        let on = value != Some("off");
        let (status, body) = proxy_call(at, "GET", proto::HELLO);
        let live_status = proxy_call(at, "GET", line::LIVE).0;
        let post_statuses = [SharingPost::Read(Kind::Record), SharingPost::RecordWrite,
            SharingPost::Read(Kind::Recent), SharingPost::Read(Kind::Queue), SharingPost::QueueSave]
            .map(|route| proxy_call(at, "POST", route.path()).0);
        let written = stop(child);
        assert_eq!(status, 200);
        let proto::Found::Backend(hello) = proto::classify(status, body.as_slice()) else { panic!("invalid hello") };
        assert!(hello.does(proto::HAS_ACCOUNTS));
        assert_eq!(hello.does(proto::HAS_LIVE), on);
        // The incomplete opening reaches live's upgrade checks only when installed.
        assert_eq!(live_status, if on { 400 } else { 404 });
        assert_eq!(post_statuses, [if on { 401 } else { 405 }; 5]);
        assert!(written.contains(if on { "linking on (16 live lines)" } else { "linking off (0 live lines)" }));
        if value.is_some() {
            settings.pop();
        }
    }
}

/// Jams are off unless the setting says on, and then `hello` is the same to the byte whether
/// the setting was given or not. On, it is the same with one word more, at its end.
#[test]
fn hello_says_jams_only_where_they_are_switched_on() {
    let folders = Folders::new("jams");
    let (_lease, at) = loopback::child();
    let mut settings = settings_with_proxy(&folders, at, "127.0.0.2");
    settings.push(("NEXUS_PUBLIC_ORIGIN", "https://nexus.example.org".into()));
    let mut said = Vec::new();
    for value in [None, Some("off"), Some("on")] {
        settings.extend(value.map(|value| ("NEXUS_JAMS", value.into())));
        let child = serve(&settings);
        healthy(&settings);
        let (status, body) = proxy_call(at, "GET", proto::HELLO);
        let page = proxy_call(at, "GET", &format!("/jam/{}", "0".repeat(48)));
        let unknown = proxy_call(at, "GET", &format!("/pam/{}", "0".repeat(48)));
        stop(child);
        assert_eq!(status, 200);
        if value == Some("on") {
            assert_eq!(page.0, 404, "a Jam's path, and no such Jam");
        } else {
            assert_eq!(page, unknown);
        }
        said.push(String::from_utf8(body).unwrap());
        if value.is_some() {
            settings.pop();
        }
    }
    assert!(!said[0].contains("jam"));
    assert_eq!(said[0], said[1]);
    assert_eq!(said[2], said[0].replace("\"live\"]", "\"live\",\"jams3\"]"));
    assert_ne!(said[2], said[0]);
}

/// Everything the proxy is answered, head and body, but the lines of the head that say the time.
fn whole_answer(at: SocketAddr, method: &str, path: &str, headers: &str, body: &[u8]) -> String {
    let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
    socket.bind(&"127.0.0.2:0".parse::<SocketAddr>().unwrap().into()).unwrap();
    socket.connect(&at.into()).unwrap();
    let mut stream: TcpStream = socket.into();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    write!(stream, "{method} {path} HTTP/1.1\r\nHost: nexus.example.org\r\nX-Nexus-Scheme: https\r\nConnection: close\r\n{headers}\r\n").unwrap();
    stream.write_all(body).unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).unwrap();
    let answer = String::from_utf8(answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 "), "{answer}");
    answer.split_inclusive("\r\n")
        .filter(|line| !["date:", "x-nexus-time:"].iter().any(|name| line.to_ascii_lowercase().starts_with(name)))
        .collect()
}

/// S-10, S-11, S-14: comparisons are off unless the setting says on, whether linking and Jams
/// are on or not. Off, or not given, `hello` is the same to the byte and their path is as any
/// path there is not. On, `hello` has one word more and the path is there.
#[test]
fn s10_s11_s14_comparisons_are_there_only_where_they_are_switched_on() {
    const PATH: &str = "/nexus/api/events/compared";
    let folders = Folders::new("comparisons");
    let (_lease, at) = loopback::child();
    let mut base = settings_with_proxy(&folders, at, "127.0.0.2");
    base.push(("NEXUS_PUBLIC_ORIGIN", "https://nexus.example.org".into()));
    for (linking, jams) in [("on", "off"), ("on", "on"), ("off", "off")] {
        let mut said = Vec::new();
        for value in [None, Some("off"), Some("on")] {
            let with = format!("linking {linking}, Jams {jams}, comparisons {value:?}");
            let mut settings = base.clone();
            settings.extend([("NEXUS_LINKING", linking.into()), ("NEXUS_JAMS", jams.into())]);
            settings.extend(value.map(|value| ("NEXUS_COMPARISONS", value.into())));
            let child = serve(&settings);
            healthy(&settings);
            let (status, hello) = proxy_call(at, "GET", proto::HELLO);
            let ask = |path: &str| [
                ("GET", "", &b""[..]),
                ("POST", "Content-Type: application/json\r\nContent-Length: 2\r\n", &b"{}"[..]),
                ("POST", "Content-Type: application/json\r\nContent-Length: 99999999\r\n", &b""[..]),
                ("PUT", "Content-Length: 0\r\n", &b""[..]),
            ].map(|(method, headers, body)| whole_answer(at, method, path, headers, body));
            // As long as the path itself, so that not even a length differs.
            let (here, nowhere) = (ask(PATH), ask("/nexus/api/events/compered"));
            stop(child);
            assert_eq!(status, 200, "{with}");
            let status = |answer: &String| answer[9..12].parse::<u16>().unwrap();
            assert_eq!(nowhere.each_ref().map(status), [404, 405, 405, 405], "{with}");
            if value == Some("on") {
                assert_eq!(here.each_ref().map(status), [405, 401, 413, 405], "{with}");
            } else {
                assert_eq!(here, nowhere, "{with}");
            }
            said.push(String::from_utf8(hello).unwrap());
        }
        assert!(!said[0].contains("compar"));
        assert_eq!(said[0], said[1]);
        assert_eq!(said[2].matches(",\"comparisons_1\"").count(), 1, "{}", said[2]);
        assert_eq!(said[2].replace(",\"comparisons_1\"", ""), said[0]);
    }
}

/// S-12: any other word, or one that is no text at all, is named, and it stops.
#[test]
fn s12_any_other_word_for_comparisons_stops_the_start() {
    let folders = Folders::new("comparisons-wrong");
    let settings = settings_for(&folders, "127.0.0.1:9".parse().unwrap());
    let mut words: Vec<std::ffi::OsString> = ["yes", "true", "ON", "", " "].map(Into::into).into();
    #[cfg(unix)]
    words.push(std::os::unix::ffi::OsStringExt::from_vec(b"on\xff".to_vec()));
    for word in words {
        let output = command(&borrowed(&settings), &[]).env("NEXUS_COMPARISONS", &word).output().unwrap();
        let said = String::from_utf8_lossy(&output.stderr).into_owned();
        assert_eq!(output.status.code(), Some(2), "{word:?}: {said}");
        assert_eq!(said.trim_end(), "NEXUS_COMPARISONS is wrong: give on or off", "{word:?}");
        assert!(std::fs::read_dir(folders.state()).unwrap().next().is_none(), "{word:?}: nothing is made in the store");
    }
}

#[test]
fn it_serves_its_id_kept_across_starts_and_says_it_is_healthy() {
    let folders = Folders::new("serves");
    let (_lease, at) = loopback::child();
    let settings = settings_for(&folders, at);
    // Not yet started: not healthy.
    assert!(!health(&settings).status.success());
    let child = serve(&settings);
    healthy(&settings);
    let id = kept_id(&folders.state());
    let written = stop(child);
    assert!(written.contains(&format!("with id {id} (made now)")), "{written}");
    assert!(!health(&settings).status.success());
    // Started again: the same id, kept.
    let child = serve(&settings);
    healthy(&settings);
    assert_eq!(kept_id(&folders.state()), id);
    let written = stop(child);
    assert!(written.contains(&format!("with id {id} (kept)")), "{written}");
    // An id that the check does not find kept is not healthy.
    let child = serve(&settings);
    healthy(&settings);
    std::fs::write(folders.state().join("backend-id"), "ffffffffffffffffffffffffffffffff\n").unwrap();
    let output = health(&settings);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("an id other than the one kept"));
    stop(child);
}

#[test]
fn the_health_check_opens_the_store_kept_apart_and_the_data() {
    // 19.4: the container's own check opens both; hello answering is not enough.
    let folders = Folders::new("stores");
    let (_lease, at) = loopback::child();
    let settings = settings_with_proxy(&folders, at, "127.0.0.1");
    let child = serve(&settings);
    healthy(&settings);
    let kept = std::fs::read(folders.state().join("kept")).unwrap();
    let mut damaged = kept.clone();
    damaged[10] ^= 1;
    std::fs::write(folders.state().join("kept"), &damaged).unwrap();
    let output = health(&settings);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("store kept apart can't be read"), "{}", String::from_utf8_lossy(&output.stderr));
    std::fs::write(folders.state().join("kept"), &kept).unwrap();
    healthy(&settings);
    std::fs::rename(folders.data().join("nexus.db"), folders.data().join("elsewhere.db")).unwrap();
    let output = health(&settings);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("data"), "{}", String::from_utf8_lossy(&output.stderr));
    std::fs::rename(folders.data().join("elsewhere.db"), folders.data().join("nexus.db")).unwrap();
    stop(child);
}

#[test]
fn two_started_at_once_on_one_backends_folders_one_serves_and_the_other_says_so_and_stops() {
    // Design 13.4: one thread writes. A second program on the same folders (from the first
    // slice on, two served one id; from S3, the data must have one writer) is refused before
    // it reads anything, whichever of the two folders it shares.
    for round in 0..5 {
        let folders = Folders::new(&format!("twice-{round}"));
        let (_first_lease, a) = loopback::child();
        let (_second_lease, b) = loopback::child();
        let first = settings_for(&folders, a);
        let second = settings_for(&folders, b);
        let children = [serve(&first), serve(&second)];
        let start = Instant::now();
        let (mut serving, mut stopped) = (Vec::new(), Vec::new());
        for (child, settings) in children.into_iter().zip([&first, &second]) {
            let mut child = child;
            loop {
                if let Some(status) = child.try_wait().unwrap() {
                    let mut written = String::new();
                    child.stderr.take().unwrap().read_to_string(&mut written).unwrap();
                    stopped.push((status.code(), written));
                    break;
                }
                if health(settings).status.success() {
                    serving.push(child);
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(10), "round {round}: neither served nor stopped");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        assert_eq!((serving.len(), stopped.len()), (1, 1), "round {round}: {stopped:?}");
        let (code, written) = &stopped[0];
        assert_eq!(*code, Some(1), "round {round}: {written}");
        assert!(written.contains("is in use by another Nexus server"), "round {round}: {written}");
        let mut names: Vec<_> = std::fs::read_dir(folders.state()).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        assert_eq!(names, ["backend-id", "kept", "lock"], "round {round}");
        let id = kept_id(&folders.state());
        let written = stop(serving.pop().unwrap());
        assert!(written.contains(&format!("with id {id} (made now)")), "round {round}: {written}");
    }
}

#[test]
fn a_kept_id_that_is_not_an_id_stops_it_and_is_left() {
    let folders = Folders::new("wrong-id");
    std::fs::write(folders.state().join("backend-id"), "not an id\n").unwrap();
    let (_lease, at) = loopback::child();
    let settings = settings_for(&folders, at);
    let output = command(&borrowed(&settings), &[]).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("is not a backend id"));
    assert_eq!(std::fs::read_to_string(folders.state().join("backend-id")).unwrap(), "not an id\n");
}

#[test]
fn its_log_holds_no_address_header_target_or_body() {
    let folders = Folders::new("log");
    let (_lease, at) = loopback::child();
    // The proxy played from 127.0.0.2.
    let settings = settings_with_proxy(&folders, at, "127.0.0.2");
    let child = serve(&settings);
    healthy(&settings);
    let request = "POST /nexus/x/../marker-target HTTP/1.1\r\nHost: marker-host\r\nX-Nexus-Scheme: https\r\nX-Marker: marker-header\r\nContent-Length: 11\r\n\r\nmarker-body";
    // From the proxy (refused for its target), from this machine (asking more than hello),
    // and as a stranger.
    for (from, answered) in [("127.0.0.2", true), ("127.0.0.1", false), ("127.0.0.3", false)] {
        let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
        socket.bind(&SocketAddr::new(from.parse().unwrap(), 0).into()).unwrap();
        socket.connect(&at.into()).unwrap();
        let mut stream: TcpStream = socket.into();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let _ = stream.write_all(request.as_bytes());
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer);
        assert_eq!(!answer.is_empty(), answered, "{from}: {}", String::from_utf8_lossy(&answer));
    }
    // A ticket for a held file, which this server never gave.
    let ticket = "feedface".repeat(8);
    let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
    socket.bind(&"127.0.0.2:0".parse::<SocketAddr>().unwrap().into()).unwrap();
    socket.connect(&at.into()).unwrap();
    let mut stream: TcpStream = socket.into();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    write!(stream, "GET {} HTTP/1.1\r\nHost: nexus.example.org\r\nX-Nexus-Scheme: https\r\n{}: {ticket}\r\nConnection: close\r\n\r\n",
        nexus_core::nexus::asks::SOUND_PATH, nexus_core::nexus::asks::SOUND_HEADER).unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).unwrap();
    let answer = String::from_utf8_lossy(&answer);
    assert!(answer.starts_with("HTTP/1.1 404 ") && !answer.contains(&ticket), "{answer}");
    let written = stop(child);
    for secret in ["127.0.0.3", "127.0.0.2:", "marker", &ticket, nexus_core::nexus::asks::SOUND_PATH] {
        assert!(!written.contains(secret), "the log holds {secret:?}: {written}");
    }
    // What it does say: that it started, and with which settings.
    assert!(written.contains("Nexus server 0.1.0 started"), "{written}");
    assert!(written.contains("127.0.0.2") && written.contains("http://aurral:3001"), "{written}");
}

/// Everything a guest's browser sends, or a stranger in its place, marked: none of it is in
/// what the program writes, its log or its folders. (With a Jam and its people in it, the walk
/// looks: `walks/jam`.)
#[test]
fn nothing_a_jams_guest_sends_is_written_anywhere() {
    let folders = Folders::new("jam-log");
    let (_lease, at) = loopback::child();
    let mut settings = settings_with_proxy(&folders, at, "127.0.0.2");
    settings.push(("NEXUS_PUBLIC_ORIGIN", "https://nexus.example.org".into()));
    settings.push(("NEXUS_JAMS", "on".into()));
    let child = serve(&settings);
    healthy(&settings);
    let link = "feedfacecafe".repeat(4);
    let send = |request: &[u8], then: &[u8]| {
        let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
        socket.bind(&"127.0.0.2:0".parse::<SocketAddr>().unwrap().into()).unwrap();
        socket.connect(&at.into()).unwrap();
        let mut stream: TcpStream = socket.into();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let _ = stream.write_all(request);
        let mut answer = Vec::new();
        // What follows an opening is sent once it is open, as browsers do.
        while !then.is_empty() && !answer.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte).unwrap();
            answer.extend(byte);
        }
        let _ = stream.write_all(then);
        let _ = stream.read_to_end(&mut answer);
        answer
    };
    let upgrade = "Origin: https://nexus.example.org\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n";
    let head = |target: &str, extra: &str| format!("GET {target} HTTP/1.1\r\nHost: nexus.example.org\r\nX-Nexus-Scheme: https\r\n{extra}\r\n").into_bytes();
    let live = format!("/jam/{link}/live");
    let mut said = Vec::new();
    for text in [r#"{"join":{"name":"marker-name","terms":1}}"#, r#"{"search":{"n":1,"text":"marker-search"}}"#, "{marker-nonsense"] {
        said.extend([0x81, 0x80 | u8::try_from(text.len()).unwrap(), 0, 0, 0, 0]);
        said.extend(text.as_bytes());
    }
    let answer = send(&head(&live, upgrade), &said);
    assert!(answer.starts_with(b"HTTP/1.1 101 ") && String::from_utf8_lossy(&answer).contains("unavailable"), "{}", String::from_utf8_lossy(&answer));
    for (request, status) in [
        (head(&format!("/jam/{link}"), ""), "404"),
        (head(&format!("/jam/{link}?marker-query"), ""), "400"),
        (head(&format!("/jam/{link}/marker-path"), ""), "400"),
        (head(&format!("/jam/{link}"), "Cookie: marker-cookie\r\n"), "400"),
        (head(&live, &upgrade.replace("nexus.example.org", "marker-origin.example.org")), "403"),
        (head(&format!("/jam/{link}"), "Content-Length: 11\r\n"), "413"),
    ] {
        let answer = String::from_utf8_lossy(&send(&request, b"")).into_owned();
        assert!(answer.starts_with(&format!("HTTP/1.1 {status} ")), "{status}: {answer}");
        assert!(!answer.contains("marker") && !answer.contains(&link), "nor said back: {answer}");
    }
    let mut written = stop(child).into_bytes();
    let mut open = vec![folders.root.clone()];
    while let Some(folder) = open.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                open.push(path);
            } else {
                written.extend(std::fs::read(&path).unwrap());
            }
        }
    }
    assert!(written.len() > 1_000, "its log and its folders were read");
    for secret in ["marker", link.as_str(), &link[..24], "example.org:"] {
        assert!(!written.windows(secret.len()).any(|bytes| bytes == secret.as_bytes()), "{secret:?} is written");
    }
}
