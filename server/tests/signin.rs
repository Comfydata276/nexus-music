//! Signing in, end to end (slice S8; design 8.4 to 8.9): the program itself, as the container
//! runs it, on this machine's loopback, spoken to over HTTP as the proxy speaks to it (one
//! request to a connection, marked as having come by HTTPS). The account is made by the
//! owner's `set-up` command, with no browser; its person redeems the code with a password of
//! their own, signs in with it, is accepted, signs out, and is refused after. Made-up names.

#[path = "fixtures/loopback.rs"]
mod loopback;
#[path = "fixtures/store_lock.rs"]
mod store_lock;

use std::io::{BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use nexus_core::nexus::account::{
    self, Credential, DeviceKind, DeviceSecret, Email, ForceOut, ListDevices, MusicLoginResult, Name, NotAllowed, NotSignedIn, OneTimeCode, Password,
    Refusal, Reply, RequestHead, RequestId, SessionId, SignIn, SignOut, SignedIn,
};
use nexus_core::nexus::proto::{SPEAKS, Version};

const PROGRAM: &str = env!("CARGO_BIN_EXE_nexus-music-server");

struct Folders {
    root: PathBuf,
}

impl Folders {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("nexus-server-signin-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::create_dir_all(root.join("state")).unwrap();
        Folders { root }
    }

    fn settings(&self, at: SocketAddr) -> Vec<(&'static str, String)> {
        vec![
            ("NEXUS_MUSIC_SERVER", "http://aurral:3001".into()),
            // The proxy is this machine's loopback, so every request carries the proxy's mark.
            ("NEXUS_PROXY", "127.0.0.1".into()),
            ("NEXUS_DATA", self.root.join("data").display().to_string()),
            ("NEXUS_STATE", self.root.join("state").display().to_string()),
            ("NEXUS_LISTEN", at.to_string()),
        ]
    }
}

impl Drop for Folders {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn program(settings: &[(&'static str, String)], arguments: &[&str]) -> Command {
    let mut command = Command::new(PROGRAM);
    command.env_clear().args(arguments);
    for (name, value) in settings {
        command.env(name, value);
    }
    command
}

/// The backend serving, stopped (and what it wrote kept) when dropped.
struct Serving {
    child: Option<Child>,
    at: SocketAddr,
    written: String,
}

impl Serving {
    fn start(settings: &[(&'static str, String)], at: SocketAddr) -> Serving {
        if let Some(root) = settings.iter().find(|(name, _)| *name == "NEXUS_STATE").and_then(|(_, path)| std::path::Path::new(path).parent()) {
            store_lock::before_reopen(root);
        }
        let child = store_lock::launch(|| program(settings, &[]).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()).unwrap();
        let mut serving = Serving { child: Some(child), at, written: String::new() };
        let start = Instant::now();
        while TcpStream::connect(at).is_err() {
            assert!(start.elapsed() < Duration::from_secs(20), "it never listened");
            if serving.child.as_mut().unwrap().try_wait().unwrap().is_some() {
                panic!("it ended: {}", serving.stop());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        serving
    }

    fn stop(&mut self) -> &str {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
            let mut written = String::new();
            if let Some(mut out) = child.stdout.take() {
                let _ = out.read_to_string(&mut written);
            }
            if let Some(mut out) = child.stderr.take() {
                let _ = out.read_to_string(&mut written);
            }
            self.written = written;
        }
        &self.written
    }

    /// One POST, as the proxy sends it, and its status and body.
    fn post(&self, path: &str, session: Option<&account::Session>, body: &[u8]) -> (u16, Vec<u8>) {
        self.post_with(path, session, "", body)
    }

    /// The same, with more headers (each line ending in CRLF).
    fn post_with(&self, path: &str, session: Option<&account::Session>, more: &str, body: &[u8]) -> (u16, Vec<u8>) {
        let mut stream = TcpStream::connect(self.at).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        let authorization = session.map_or_else(String::new, |session| format!("Authorization: {}\r\n", session.authorization().as_str()));
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: nexus\r\nX-Nexus-Scheme: https\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{authorization}{more}Connection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(body).unwrap();
        let mut from = BufReader::new(stream);
        let head = nexus_music_server::probe::read_head(&mut from).unwrap().expect("an answer");
        let mut bytes = Vec::new();
        nexus_music_server::probe::body(&head, from).unwrap().read_to_end(&mut bytes).unwrap();
        (head.status, bytes)
    }
}

impl Drop for Serving {
    fn drop(&mut self) {
        self.stop();
    }
}

fn speaks(restore: u64) -> RequestHead {
    RequestHead { speaks: SPEAKS, restore }
}

fn sign_in(credential: Credential, device: u8, name: &str, kind: DeviceKind) -> Vec<u8> {
    let request = SignIn {
        credential,
        device_secret: DeviceSecret::from_bytes([device; 32]),
        device_name: Name::new(name).unwrap(),
        device_kind: kind,
        app_version: Version::parse("0.41.0").unwrap(),
        speaks: SPEAKS,
        restore: None,
    };
    account::encode(&request).unwrap().bytes().to_vec()
}

fn with_password(email: &str, password: &str) -> Credential {
    Credential::Password { email: Email::new(email).unwrap(), password: Password::presented(password).unwrap() }
}

fn signed_in(status: u16, body: &[u8]) -> SignedIn {
    match account::read_reply::<SignedIn>(status, body).unwrap() {
        Reply::Done { result, receipt } => {
            assert_eq!(receipt.stamp.account, result.person.id);
            result
        }
        other => panic!("not signed in: {other:?}"),
    }
}

fn refusal<T>(reply: Reply<T>) -> Refusal {
    match reply {
        Reply::Refused(refusal) => refusal,
        _ => panic!("not refused"),
    }
}

/// The owner's `set-up`: the first admin, and the one-time code said on its own terminal.
fn set_up(settings: &[(&'static str, String)], email: &str) -> OneTimeCode {
    let output = store_lock::launch(|| program(settings, &["set-up", email, "Robin"]).output()).unwrap();
    let said = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(output.status.success(), "{said}{}", String::from_utf8_lossy(&output.stderr));
    let at = said.find("one-time code ").expect("a code") + "one-time code ".len();
    let code: String = said[at..at + 13].chars().filter(|c| *c != '-').collect();
    OneTimeCode::new(&code).unwrap()
}

const EMAIL: &str = "robin@example.org";
const PASSWORD: &str = "a made-up password of robin's";

#[test]
fn a_person_signs_in_end_to_end_and_is_refused_once_signed_out() {
    let folders = Folders::new("milestone");
    let (_lease, listen) = loopback::child();
    let settings = folders.settings(listen);
    let code = set_up(&settings, EMAIL);
    let typed = code.expose().to_string();
    let mut backend = Serving::start(&settings, listen);

    // The first sign-in, on the PC, with the code and the password chosen with it (8.5).
    let (status, body) = backend.post(account::SIGN_IN, None, &sign_in(Credential::Code { code, new_password: Password::new(PASSWORD).unwrap() }, 1, "Robin's PC", DeviceKind::Pc));
    let first = signed_in(status, &body);
    assert!(first.person.admin);
    assert_eq!(first.person.email.as_str(), EMAIL);
    assert_eq!(first.music, MusicLoginResult::NoneSetYet);

    // The phone, with the email and password (8.6).
    let (status, body) = backend.post(account::SIGN_IN, None, &sign_in(with_password(EMAIL, PASSWORD), 2, "Robin's phone", DeviceKind::Phone));
    let phone = signed_in(status, &body);
    assert_ne!(phone.device, first.device);
    let restore = phone.restore;

    // An authenticated call is accepted: the list of devices, each with its session (8.7).
    let list = account::encode(&ListDevices { head: speaks(restore), after: None }).unwrap();
    let (status, body) = backend.post(account::LIST_DEVICES, Some(&phone.session), list.bytes());
    let Reply::Done { result: page, .. } = account::read_reply::<account::DevicePage>(status, &body).unwrap() else { panic!("{status}") };
    assert_eq!(page.devices().len(), 2);
    let own = page.devices().iter().find(|device| device.this_device).unwrap();
    assert_eq!((own.id, own.session), (phone.device, Some(phone.session_id)));
    assert_eq!(page.devices().iter().find(|device| !device.this_device).unwrap().session, Some(first.session_id));

    // Signing out on the phone, then the phone's session is refused: "this session has ended".
    let out = account::encode(&SignOut { head: speaks(restore), request_id: RequestId::new(1).unwrap(), revoke: None }).unwrap();
    let (status, body) = backend.post(account::SIGN_OUT, Some(&phone.session), out.bytes());
    assert!(matches!(account::read_reply::<account::SignedOut>(status, &body).unwrap(), Reply::Done { .. }), "{status}");
    let (status, body) = backend.post(account::LIST_DEVICES, Some(&phone.session), list.bytes());
    assert_eq!(status, 401);
    assert_eq!(refusal(account::read_reply::<account::DevicePage>(status, &body).unwrap()), Refusal::NotSignedIn(NotSignedIn::SessionEnded));
    // The PC's is untouched.
    let (status, _) = backend.post(account::LIST_DEVICES, Some(&first.session), list.bytes());
    assert_eq!(status, 200);

    // Nothing worth protecting was written to the log: no code, no session, no password, no email.
    let written = backend.stop().to_string();
    assert!(written.contains("Nexus server 0.1.0 started"), "{written}");
    for secret in [typed.clone(), format!("{}-{}", &typed[..6], &typed[6..]), PASSWORD.to_string(), EMAIL.to_string(), "Robin's PC".to_string(), "Robin's phone".to_string(), first.session.expose_hex().to_string(), phone.session.expose_hex().to_string(), first.sign_out.secret.expose_hex().to_string()] {
        assert!(!written.contains(&secret), "the log holds {secret:?}");
    }

    // Set-up happens once: asked again, the command refuses (8.4).
    let output = store_lock::launch(|| program(&settings, &["set-up", "someone-else@example.org"]).output()).unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("set up already"));
}

#[test]
fn a_wrong_password_an_unknown_email_and_a_note_all_answer_as_the_design_says() {
    let folders = Folders::new("refusals");
    let (_lease, listen) = loopback::child();
    let settings = folders.settings(listen);
    let code = set_up(&settings, EMAIL);
    let typed = code.expose().to_string();
    let backend = Serving::start(&settings, listen);
    let (status, body) = backend.post(account::SIGN_IN, None, &sign_in(Credential::Code { code, new_password: Password::new(PASSWORD).unwrap() }, 1, "Robin's PC", DeviceKind::Pc));
    let pc = signed_in(status, &body);

    // The code is spent: used again, it is the one answer for a wrong login.
    let (status, wrong_code) = backend.post(account::SIGN_IN, None, &sign_in(Credential::Code { code: OneTimeCode::new(&typed).unwrap(), new_password: Password::new(PASSWORD).unwrap() }, 3, "Another", DeviceKind::Pc));
    assert_eq!(status, 403);
    // A wrong password and an email with no account: the same status, the same bytes (8.3).
    let (wrong_status, wrong) = backend.post(account::SIGN_IN, None, &sign_in(with_password(EMAIL, "not robin's password at all"), 4, "A stranger", DeviceKind::Pc));
    let (nobody_status, nobody) = backend.post(account::SIGN_IN, None, &sign_in(with_password("nobody@example.org", "not robin's password at all"), 5, "A stranger", DeviceKind::Pc));
    assert_eq!((wrong_status, nobody_status), (403, 403));
    assert_eq!(wrong, nobody);
    assert_eq!(wrong, wrong_code);
    assert_eq!(refusal(account::read_reply::<SignedIn>(wrong_status, &wrong).unwrap()), Refusal::NotAllowed(NotAllowed::WrongLogin));

    // The phone signs in; the PC forces it out by the session it names (8.7).
    // (The other door now makes a guesser at Robin's email wait: the phone is a new device.)
    std::thread::sleep(Duration::from_millis(1100));
    let (status, body) = backend.post(account::SIGN_IN, None, &sign_in(with_password(EMAIL, PASSWORD), 2, "Robin's phone", DeviceKind::Phone));
    let phone = signed_in(status, &body);
    let force = |session: SessionId| account::encode(&ForceOut { head: speaks(pc.restore), device: phone.device, session }).unwrap();
    let (status, _) = backend.post(account::FORCE_OUT, Some(&pc.session), force(phone.session_id).bytes());
    assert_eq!(status, 200);
    let list = account::encode(&ListDevices { head: speaks(pc.restore), after: None }).unwrap();
    let (status, _) = backend.post(account::LIST_DEVICES, Some(&phone.session), list.bytes());
    assert_eq!(status, 401);

    // The phone signs in again; the same force-out sent again ends nothing (8.7).
    let (status, body) = backend.post(account::SIGN_IN, None, &sign_in(with_password(EMAIL, PASSWORD), 2, "Robin's phone", DeviceKind::Phone));
    let again = signed_in(status, &body);
    assert_eq!(again.device, phone.device);
    let (status, _) = backend.post(account::FORCE_OUT, Some(&pc.session), force(phone.session_id).bytes());
    assert_eq!(status, 200);
    let (status, _) = backend.post(account::LIST_DEVICES, Some(&again.session), list.bytes());
    assert_eq!(status, 200);

    // A note with the wrong secret for a live session: "that session has ended", with no
    // receipt, and the session is not ended (the review of S8, B1).
    let forged = account::SignOutNote { session: again.sign_out.session, secret: account::SignOutSecret::from_bytes([0x5a; 32]) };
    let out = account::encode(&SignOut { head: speaks(pc.restore), request_id: RequestId::new(2).unwrap(), revoke: Some(forged) }).unwrap();
    let (forged_status, forged_body) = backend.post(account::SIGN_OUT, None, out.bytes());
    assert_eq!(forged_status, 401);
    assert_eq!(refusal(account::read_reply::<account::SignedOut>(forged_status, &forged_body).unwrap()), Refusal::NotSignedIn(NotSignedIn::SessionEnded));
    let (status, _) = backend.post(account::LIST_DEVICES, Some(&again.session), list.bytes());
    assert_eq!(status, 200);

    // Signing out with the note alone, no session shown (section 11): it ends that session only,
    // and the answer is the very same bytes as the forged note's: nothing of the account.
    let out = account::encode(&SignOut { head: speaks(pc.restore), request_id: RequestId::new(2).unwrap(), revoke: Some(again.sign_out) }).unwrap();
    let (status, body) = backend.post(account::SIGN_OUT, None, out.bytes());
    assert_eq!((status, &body), (forged_status, &forged_body));
    let (status, _) = backend.post(account::LIST_DEVICES, Some(&again.session), list.bytes());
    assert_eq!(status, 401);
    let (status, _) = backend.post(account::LIST_DEVICES, Some(&pc.session), list.bytes());
    assert_eq!(status, 200);

    // A sign-in body over 4 KiB is refused from its head, before a byte of it is read.
    let (status, _) = backend.post(account::SIGN_IN, None, &vec![b' '; account::PASSWORD_REQUEST_MAX_BYTES + 1]);
    assert_eq!(status, 413);
    // C5 (the review of S8): on both calls that carry a password, a head saying one byte over
    // 4 KiB is answered 413 at once, with not a byte of the body sent: nothing waits for it.
    for path in [account::SIGN_IN, account::CHANGE_PASSWORD] {
        let mut stream = TcpStream::connect(backend.at).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: nexus\r\nX-Nexus-Scheme: https\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            account::PASSWORD_REQUEST_MAX_BYTES + 1
        );
        let asked = Instant::now();
        stream.write_all(head.as_bytes()).unwrap();
        let mut from = BufReader::new(stream);
        let answer = nexus_music_server::probe::read_head(&mut from).expect("answered before the read's two seconds").expect("an answer");
        assert_eq!(answer.status, 413, "{path}");
        assert!(asked.elapsed() < Duration::from_secs(1), "{path} waited {:?}", asked.elapsed());
    }
}

/// A1 (8.3), as far as S8 can take it: a wrong password for an account and an email with no
/// account, interleaved over HTTP, each answered in about the same time. Run by hand:
/// `cargo test --manifest-path server/Cargo.toml --test signin -- --ignored --nocapture`.
#[test]
#[ignore]
fn a_wrong_password_and_an_unknown_email_take_about_the_same_time() {
    const ACCOUNTS: usize = 8;
    const ROUNDS: usize = 3;
    let folders = Folders::new("a1");
    let (_lease, listen) = loopback::child();
    let settings = folders.settings(listen);
    let mut codes = Vec::new();
    for n in 0..ACCOUNTS {
        let email = format!("listener-{n}@example.org");
        let output = store_lock::launch(|| program(&settings, &["recover", &email]).output()).unwrap();
        let said = String::from_utf8_lossy(&output.stdout).to_string();
        let at = said.find("one-time code ").unwrap() + "one-time code ".len();
        codes.push((email, said[at..at + 13].replace('-', "")));
    }
    let backend = Serving::start(&settings, listen);
    for (n, (_, code)) in codes.iter().enumerate() {
        let password = format!("{PASSWORD} number {n}");
        let (status, _) = backend.post(account::SIGN_IN, None, &sign_in(Credential::Code { code: OneTimeCode::new(code).unwrap(), new_password: Password::new(&password).unwrap() }, n as u8 + 10, "A PC", DeviceKind::Pc));
        assert_eq!(status, 200);
    }
    let (mut wrong, mut unknown) = (Vec::new(), Vec::new());
    let mut stranger = 0;
    for round in 0..ROUNDS {
        for (email, _) in &codes {
            let started = Instant::now();
            let (status, _) = backend.post(account::SIGN_IN, None, &sign_in(with_password(email, "a guess that is not it"), 200, "A stranger", DeviceKind::Pc));
            assert_eq!(status, 403, "round {round}");
            wrong.push(started.elapsed().as_secs_f64() * 1000.0);
            stranger += 1;
            let started = Instant::now();
            let (status, _) = backend.post(account::SIGN_IN, None, &sign_in(with_password(&format!("stranger-{stranger}@example.org"), "a guess that is not it"), 200, "A stranger", DeviceKind::Pc));
            assert_eq!(status, 403, "round {round}");
            unknown.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        // Past every account's wait at the other door (1 s, 2 s, 4 s).
        std::thread::sleep(Duration::from_millis(1100 << round));
    }
    let summary = |name: &str, samples: &mut Vec<f64>| {
        samples.sort_by(f64::total_cmp);
        let mean = samples.iter().sum::<f64>() / samples.len() as f64;
        println!("{name}: n {} median {:.1} ms mean {mean:.1} ms min {:.1} max {:.1}", samples.len(), samples[samples.len() / 2], samples[0], samples[samples.len() - 1]);
        mean
    };
    let a = summary("wrong password", &mut wrong);
    let b = summary("unknown email", &mut unknown);
    // A loose bound: the same slow work; what is not the same is the look-up of an account.
    assert!((a - b).abs() < a.max(b) * 0.5, "{a} against {b}");
}

fn list_of(backend: &Serving, session: &account::Session, restore: u64) -> u16 {
    let list = account::encode(&ListDevices { head: speaks(restore), after: None }).unwrap();
    backend.post(account::LIST_DEVICES, Some(session), list.bytes()).0
}

#[test]
fn while_not_set_up_each_start_says_a_new_set_up_code_once_and_then_never() {
    let folders = Folders::new("log");
    let (_lease, listen) = loopback::child();
    let settings = folders.settings(listen);
    let first = Serving::start(&settings, listen).stop().to_string();
    let second = Serving::start(&settings, listen).stop().to_string();
    let code_in = |written: &str| {
        let at = written.find("Its set-up code, good for fifteen minutes from now and once, is ").expect("a set-up code") + "Its set-up code, good for fifteen minutes from now and once, is ".len();
        written[at..at + 13].to_string()
    };
    assert_ne!(code_in(&first), code_in(&second), "a restart makes a new code");
    assert_eq!(first.matches("set-up code").count(), 1);
    set_up(&settings, EMAIL);
    let third = Serving::start(&settings, listen).stop().to_string();
    assert!(!third.contains("Its set-up code"), "{third}");
}

#[test]
fn recovery_ends_every_session_kills_the_password_and_its_code_signs_in() {
    let folders = Folders::new("recover");
    let (_lease, listen) = loopback::child();
    let settings = folders.settings(listen);
    let code = set_up(&settings, EMAIL);
    let mut backend = Serving::start(&settings, listen);
    let (status, body) = backend.post(account::SIGN_IN, None, &sign_in(Credential::Code { code, new_password: Password::new(PASSWORD).unwrap() }, 1, "Robin's PC", DeviceKind::Pc));
    let pc = signed_in(status, &body);
    backend.stop();
    // A password forgotten: the owner's command, with no sign-in (8.4).
    let output = store_lock::launch(|| program(&settings, &["recover", EMAIL]).output()).unwrap();
    let said = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(output.status.success(), "{said}");
    let at = said.find("one-time code ").unwrap() + "one-time code ".len();
    let code = OneTimeCode::new(&said[at..at + 13].replace('-', "")).unwrap();
    let backend = Serving::start(&settings, listen);
    assert_eq!(list_of(&backend, &pc.session, pc.restore), 401, "a session lived through recovery");
    let (status, _) = backend.post(account::SIGN_IN, None, &sign_in(with_password(EMAIL, PASSWORD), 1, "Robin's PC", DeviceKind::Pc));
    assert_eq!(status, 403, "the old password worked after recovery");
    let chosen = "another made-up password of robin's";
    let (status, body) = backend.post(account::SIGN_IN, None, &sign_in(Credential::Code { code, new_password: Password::new(chosen).unwrap() }, 1, "Robin's PC", DeviceKind::Pc));
    let again = signed_in(status, &body);
    assert!(again.person.admin);
    assert_eq!(again.device, pc.device, "the same device, known by its secret");
    // A recovery for an email with no account makes an admin's.
    drop(backend);
    let output = store_lock::launch(|| program(&settings, &["recover", "sam@example.org"]).output()).unwrap();
    assert!(String::from_utf8_lossy(&output.stdout).contains("an admin's is made"));
}

#[test]
fn a_guess_inside_the_wait_is_told_to_come_back_and_a_changed_password_ends_the_others() {
    let folders = Folders::new("wait");
    let (_lease, listen) = loopback::child();
    let settings = folders.settings(listen);
    let code = set_up(&settings, EMAIL);
    let backend = Serving::start(&settings, listen);
    let (status, body) = backend.post(account::SIGN_IN, None, &sign_in(Credential::Code { code, new_password: Password::new(PASSWORD).unwrap() }, 1, "Robin's PC", DeviceKind::Pc));
    let pc = signed_in(status, &body);

    // 8.3: after a wrong password at the other door, the next try for that email inside the
    // wait is answered at once "come back in so many seconds", even with the right password.
    let (status, _) = backend.post(account::SIGN_IN, None, &sign_in(with_password(EMAIL, "a guess that is not it"), 9, "A stranger", DeviceKind::Pc));
    assert_eq!(status, 403);
    let (status, body) = backend.post(account::SIGN_IN, None, &sign_in(with_password(EMAIL, PASSWORD), 2, "Robin's phone", DeviceKind::Phone));
    assert_eq!(status, 429);
    assert!(matches!(refusal(account::read_reply::<SignedIn>(status, &body).unwrap()), Refusal::TooManyTries(_)));
    // The device the account knows is not slowed by it.
    let (status, body) = backend.post(account::SIGN_IN, None, &sign_in(with_password(EMAIL, PASSWORD), 1, "Robin's PC", DeviceKind::Pc));
    let pc_again = signed_in(status, &body);
    assert_eq!(pc_again.device, pc.device);
    assert_eq!(list_of(&backend, &pc.session, pc.restore), 401, "signing in again ends the session the device had");
    std::thread::sleep(Duration::from_millis(1100));
    let (status, body) = backend.post(account::SIGN_IN, None, &sign_in(with_password(EMAIL, PASSWORD), 2, "Robin's phone", DeviceKind::Phone));
    let phone = signed_in(status, &body);

    // 12.3: a request naming another restore number is told the data was put back.
    let list = account::encode(&ListDevices { head: speaks(phone.restore + 1), after: None }).unwrap();
    let (status, body) = backend.post(account::LIST_DEVICES, Some(&phone.session), list.bytes());
    assert_eq!(refusal(account::read_reply::<account::DevicePage>(status, &body).unwrap()), Refusal::NotSignedIn(NotSignedIn::DataPutBack));

    // 8.9: a password changed on the PC with the present one; the phone is signed out, the PC
    // stays; the old password no longer signs in, the new one does.
    let new_password = "a third made-up password of robin's";
    let change = account::ChangePassword {
        head: speaks(pc_again.restore),
        request_id: RequestId::new(3).unwrap(),
        current_password: Password::presented(PASSWORD).unwrap(),
        new_password: Password::new(new_password).unwrap(),
    };
    let (status, body) = backend.post(account::CHANGE_PASSWORD, Some(&pc_again.session), account::encode(&change).unwrap().bytes());
    assert!(matches!(account::read_reply::<account::PasswordChanged>(status, &body).unwrap(), Reply::Done { .. }), "{status}");
    assert_eq!(list_of(&backend, &phone.session, phone.restore), 401);
    assert_eq!(list_of(&backend, &pc_again.session, pc_again.restore), 200);
    let (status, _) = backend.post(account::SIGN_IN, None, &sign_in(with_password(EMAIL, PASSWORD), 1, "Robin's PC", DeviceKind::Pc));
    assert_eq!(status, 403);
    // The known device's own wait after its wrong password (the lead's ruling of 13:46).
    let (status, _) = backend.post(account::SIGN_IN, None, &sign_in(with_password(EMAIL, new_password), 1, "Robin's PC", DeviceKind::Pc));
    assert_eq!(status, 429);
    std::thread::sleep(Duration::from_millis(1100));
    let (status, body) = backend.post(account::SIGN_IN, None, &sign_in(with_password(EMAIL, new_password), 1, "Robin's PC", DeviceKind::Pc));
    let pc_again = signed_in(status, &body);
    // A common password is not allowed as a new one (8.2).
    let change = account::ChangePassword {
        head: speaks(pc_again.restore),
        request_id: RequestId::new(4).unwrap(),
        current_password: Password::presented(new_password).unwrap(),
        new_password: Password::new("passwordpassword").unwrap(),
    };
    let (status, body) = backend.post(account::CHANGE_PASSWORD, Some(&pc_again.session), account::encode(&change).unwrap().bytes());
    assert_eq!(refusal(account::read_reply::<account::PasswordChanged>(status, &body).unwrap()), Refusal::NotAllowed(NotAllowed::PasswordNotAllowed));
}

#[test]
fn the_admin_page_signs_in_from_its_own_origin_only_and_is_handed_no_music_login() {
    const PAGE: &str = "https://nexus.example.test";
    let folders = Folders::new("page");
    let (_lease, listen) = loopback::child();
    let mut settings = folders.settings(listen);
    settings.push(("NEXUS_PUBLIC_ORIGIN", PAGE.into()));
    let code = set_up(&settings, EMAIL);
    let backend = Serving::start(&settings, listen);
    let (status, body) = backend.post(account::SIGN_IN, None, &sign_in(Credential::Code { code, new_password: Password::new(PASSWORD).unwrap() }, 1, "Robin's PC", DeviceKind::Pc));
    signed_in(status, &body);
    // 7.3: the page's sign-in, from its own origin, marked, as JSON.
    let page = format!("Origin: {PAGE}\r\nX-Nexus-Admin: 1\r\n");
    let (status, body) = backend.post_with(account::SIGN_IN, None, &page, &sign_in(with_password(EMAIL, PASSWORD), 7, "Nexus admin browser", DeviceKind::Pc));
    let signed = signed_in(status, &body);
    assert!(signed.person.admin);
    assert_eq!(signed.music, MusicLoginResult::NoneSetYet);
    // From anywhere else, or unmarked, or doubled: refused before anything is checked.
    for other in [
        "Origin: https://other.example.test\r\nX-Nexus-Admin: 1\r\n",
        "Origin: https://nexus.example.test:8443\r\nX-Nexus-Admin: 1\r\n",
        "Origin: http://nexus.example.test\r\nX-Nexus-Admin: 1\r\n",
        "Origin: https://nexus.example.test\r\n",
        "X-Nexus-Admin: 1\r\n",
        "Origin: https://nexus.example.test\r\nX-Nexus-Admin: 1\r\nX-Nexus-Admin: 1\r\n",
    ] {
        let (status, _) = backend.post_with(account::SIGN_IN, None, other, &sign_in(with_password(EMAIL, PASSWORD), 7, "Nexus admin browser", DeviceKind::Pc));
        assert_eq!(status, 400, "{other}");
    }
    // The page's session is the page's alone: an app's call (its own devices) is refused, from
    // the page or not (the lead's ruling on the two kinds); signing out is either's.
    for more in [page.as_str(), ""] {
        let (status, body) = backend.post_with(account::LIST_DEVICES, Some(&signed.session), more, account::encode(&ListDevices { head: speaks(signed.restore), after: None }).unwrap().bytes());
        assert_eq!(refusal(account::read_reply::<account::DevicePage>(status, &body).unwrap()), Refusal::NotAllowed(NotAllowed::Denied), "{more}");
    }
    drop(backend);
    // With NEXUS_PUBLIC_ORIGIN unset, the page cannot sign in at all, and the log says so.
    let plain = folders.settings(listen);
    let mut backend = Serving::start(&plain, listen);
    let (status, _) = backend.post_with(account::SIGN_IN, None, &page, &sign_in(with_password(EMAIL, PASSWORD), 7, "Nexus admin browser", DeviceKind::Pc));
    assert_eq!(status, 400);
    assert!(backend.stop().contains("NEXUS_PUBLIC_ORIGIN is not given"));
}

/// `NEXUS_ADMIN_ORIGIN`: the admin's page at an address of its own. Its sign-in, its calls and
/// its sign-out are taken from a browser there and nowhere else, the apps' address included;
/// the apps, which send no `Origin`, notice nothing.
#[test]
fn with_an_address_of_its_own_the_admin_page_is_taken_there_alone_and_the_apps_go_on() {
    use nexus_core::nexus::admin::{self, listening};
    const APPS: &str = "https://nexus.example.test";
    const ADMIN: &str = "https://admin.example.test";
    let folders = Folders::new("admin-origin");
    let (_lease, listen) = loopback::child();
    let mut settings = folders.settings(listen);
    settings.push(("NEXUS_PUBLIC_ORIGIN", APPS.into()));
    settings.push(("NEXUS_ADMIN_ORIGIN", ADMIN.into()));
    let code = set_up(&settings, EMAIL);
    let backend = Serving::start(&settings, listen);
    // An app: a one-time code redeemed, then a sign-in with the password, as ever.
    let (status, body) = backend.post(account::SIGN_IN, None, &sign_in(Credential::Code { code, new_password: Password::new(PASSWORD).unwrap() }, 1, "Robin's PC", DeviceKind::Pc));
    signed_in(status, &body);
    let (status, body) = backend.post(account::SIGN_IN, None, &sign_in(with_password(EMAIL, PASSWORD), 2, "Robin's phone", DeviceKind::Phone));
    let app = signed_in(status, &body);

    let [there, at_the_apps] = [ADMIN, APPS].map(|origin| format!("Origin: {origin}\r\nX-Nexus-Admin: 1\r\n"));
    let page_sign_in = || sign_in(with_password(EMAIL, PASSWORD), 7, "Nexus admin browser", DeviceKind::Pc);
    let (status, body) = backend.post_with(account::SIGN_IN, None, &there, &page_sign_in());
    let page = signed_in(status, &body);
    assert!(page.person.admin);
    assert_eq!(backend.post_with(account::SIGN_IN, None, &at_the_apps, &page_sign_in()).0, 400);

    // A read of each family of the page's calls, with its session.
    let plain = || admin::encode(&admin::GetMusicServer { head: speaks(page.restore) }).unwrap().bytes().to_vec();
    let listened = listening::Request { head: speaks(page.restore), account: None, days: listening::Days::new(7).unwrap(), page: None };
    for (path, body) in [
        (admin::GET_MUSIC_SERVER, plain()),
        (admin::GET_MUSIC_ADMIN, plain()),
        ("/nexus/api/admin/lyrics", plain()),
        (admin::LIST_ACCOUNTS, admin::encode(&admin::ListAccounts { head: speaks(page.restore), after: None }).unwrap().bytes().to_vec()),
        (listening::PATH, admin::encode(&listened).unwrap().bytes().to_vec()),
    ] {
        assert_eq!(backend.post_with(path, Some(&page.session), &at_the_apps, &body).0, 400, "{path}");
        assert_eq!(backend.post_with(path, Some(&page.session), &there, &body).0, 200, "{path}");
    }

    // Setting up is over: asked at the apps' address, where it belongs, and not taken at the page's.
    let again = account::encode(&account::SetUp { code: OneTimeCode::from_random(7), email: Email::new("sam@example.org").unwrap(), name: Name::new("Sam").unwrap(), password: Password::new(PASSWORD).unwrap() }).unwrap();
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(backend.post_with(account::SET_UP, None, &at_the_apps, again.bytes()).0, 403);
    assert_eq!(backend.post_with(account::SET_UP, None, &there, again.bytes()).0, 400);

    let out = |restore| account::encode(&SignOut { head: speaks(restore), request_id: RequestId::new(9).unwrap(), revoke: None }).unwrap().bytes().to_vec();
    assert_eq!(backend.post_with(account::SIGN_OUT, Some(&page.session), &at_the_apps, &out(page.restore)).0, 400);
    assert_eq!(backend.post_with(account::SIGN_OUT, Some(&page.session), &there, &out(page.restore)).0, 200);
    assert_eq!(backend.post(account::SIGN_OUT, Some(&app.session), &out(app.restore)).0, 200);
}

/// What S8b asked of S8 (bulletin 14:10): 8.3's "one answer, the same work" over HTTP, for a
/// wrong password on an account switched on, an email with no account, and a wrong password
/// on an account switched off, interleaved, each account with its own salt. Run by hand:
/// `cargo test --manifest-path server/Cargo.toml --test signin -- --ignored --nocapture three`.
#[test]
#[ignore]
fn three_kinds_of_wrong_login_take_about_the_same_time_and_say_the_same_bytes() {
    use nexus_core::nexus::account::{GrantSecret, RequestId};
    use nexus_core::nexus::kept::{AdminAction, Bearer, Fingerprint, GrantIntent, GrantUse, LeaveFor};
    use nexus_music_server::store::keeper::Keeper;
    const ON: usize = 6;
    const OFF: usize = 6;
    const ROUNDS: usize = 3;
    let folders = Folders::new("a1-three");
    let (_lease, listen) = loopback::child();
    let settings = folders.settings(listen);
    let mut codes = Vec::new();
    for n in 0..ON + OFF + 1 {
        let email = format!("listener-{n}@example.org");
        let output = store_lock::launch(|| program(&settings, &["recover", &email]).output()).unwrap();
        let said = String::from_utf8_lossy(&output.stdout).to_string();
        let at = said.find("one-time code ").unwrap() + "one-time code ".len();
        codes.push((email, said[at..at + 13].replace('-', "")));
    }
    let mut backend = Serving::start(&settings, listen);
    let mut signed = Vec::new();
    for (n, (_, code)) in codes.iter().enumerate() {
        let password = format!("{PASSWORD} number {n}");
        // The code's door takes ten a second in all (8.3).
        std::thread::sleep(Duration::from_millis(150));
        let (status, body) = backend.post(account::SIGN_IN, None, &sign_in(Credential::Code { code: OneTimeCode::new(code).unwrap(), new_password: Password::new(&password).unwrap() }, n as u8 + 10, "A PC", DeviceKind::Pc));
        signed.push(signed_in(status, &body));
    }
    backend.stop();
    // The last account, an admin's, switches OFF of the others off, through kept's own
    // decisions (the admin's calls are not routed yet): a grant for each change, then the change.
    {
        let state = folders.root.join("state");
        let data = folders.root.join("data");
        let (mut keeper, _) = Keeper::open(&state, &data, now_ms()).unwrap();
        let admin = signed.last().unwrap();
        let number = admin.person.id.get();
        let hash = Fingerprint::of(admin.session.expose_bytes());
        for (n, target) in signed.iter().enumerate().skip(ON).take(OFF) {
            let now = now_ms();
            let request_id = RequestId::new(100 + n as u64).unwrap();
            let stored = keeper.data().password(number).unwrap().unwrap();
            let expected = Fingerprint::from_bytes(stored.hash);
            let named = keeper.load(target.person.id.get()).unwrap().state().admin_target();
            let intent = GrantIntent { request_id, change: LeaveFor::Admin { action: AdminAction::SetOn(false), target: named.clone() } };
            let mut actor = keeper.load(number).unwrap();
            let (restore, clock) = (keeper.restore(), keeper.clock(now));
            let check = actor
                .request(restore, clock, |turn| turn.check_leave(Bearer { device: admin.device, hash: &hash, grant: None }, intent, expected.clone()))
                .apply(|effects| keeper.persist(effects, &[], now))
                .unwrap()
                .unwrap();
            // The check proper is Argon2id's; here the stored output stands for it.
            let receipt = check.check(expected, keeper.clock(now)).unwrap();
            let grant = GrantSecret::from_bytes([n as u8; 32]);
            actor.request(restore, keeper.clock(now), |turn| turn.grant_leave(receipt, &grant)).apply(|effects| keeper.persist(effects, &[], now)).unwrap().unwrap();
            let mut other = keeper.load(target.person.id.get()).unwrap();
            actor
                .request(restore, keeper.clock(now), |turn| {
                    turn.administer(Bearer { device: admin.device, hash: &hash, grant: Some(GrantUse { request_id, secret: &grant }) }, AdminAction::SetOn(false), named, Some(&mut other))
                })
                .apply(|effects| keeper.persist(effects, &[], now))
                .unwrap()
                .unwrap();
        }
        keeper.close();
    }
    let backend = Serving::start(&settings, listen);
    let (mut on, mut unknown, mut off) = (Vec::new(), Vec::new(), Vec::new());
    let mut answers = std::collections::BTreeSet::new();
    let mut stranger = 0;
    let timed = |email: &str, into: &mut Vec<f64>, answers: &mut std::collections::BTreeSet<Vec<u8>>| {
        let started = Instant::now();
        let (status, body) = backend.post(account::SIGN_IN, None, &sign_in(with_password(email, "a guess that is not it"), 200, "A stranger", DeviceKind::Pc));
        into.push(started.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(status, 403);
        answers.insert(body);
    };
    for round in 0..ROUNDS {
        for n in 0..ON {
            timed(&codes[n].0, &mut on, &mut answers);
            stranger += 1;
            timed(&format!("stranger-{stranger}@example.org"), &mut unknown, &mut answers);
            timed(&codes[ON + n].0, &mut off, &mut answers);
        }
        std::thread::sleep(Duration::from_millis(1100 << round));
    }
    assert_eq!(answers.len(), 1, "the three are not one answer");
    let summary = |name: &str, samples: &mut Vec<f64>| {
        samples.sort_by(f64::total_cmp);
        let median = samples[samples.len() / 2];
        println!("{name}: n {} median {median:.1} ms mean {:.1} ms min {:.1} max {:.1}", samples.len(), samples.iter().sum::<f64>() / samples.len() as f64, samples[0], samples[samples.len() - 1]);
        median
    };
    let medians = [summary("wrong password, switched on", &mut on), summary("unknown email", &mut unknown), summary("wrong password, switched off", &mut off)];
    let (low, high) = (medians.iter().copied().fold(f64::MAX, f64::min), medians.iter().copied().fold(0.0, f64::max));
    assert!(high - low < high * 0.5, "{medians:?}");
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64
}

/// 8.4, 7.3: setting up from the admin's page, once, with the set-up code said in the log of
/// this start: only from the page's own origin; the second is refused; the admin then signs in
/// at the page with the password chosen.
#[test]
fn the_page_sets_up_once_with_the_code_in_the_log_and_from_its_own_origin_only() {
    use std::io::BufRead;
    const PAGE: &str = "https://nexus.example.test";
    let folders = Folders::new("page-set-up");
    let (_lease, listen) = loopback::child();
    let mut settings = folders.settings(listen);
    settings.push(("NEXUS_PUBLIC_ORIGIN", PAGE.into()));
    let mut child = store_lock::launch(|| program(&settings, &[]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()).unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let said = "Its set-up code, good for fifteen minutes from now and once, is ";
    let code = loop {
        let line = lines.next().expect("the log ended before a set-up code").unwrap();
        if let Some(at) = line.find(said) {
            break OneTimeCode::typed(&line[at + said.len()..at + said.len() + 13]).unwrap();
        }
    };
    let mut backend = Serving { child: Some(child), at: listen, written: String::new() };
    let start = Instant::now();
    while TcpStream::connect(listen).is_err() {
        assert!(start.elapsed() < Duration::from_secs(20), "the server never listened after logging its set-up code");
        assert!(backend.child.as_mut().unwrap().try_wait().unwrap().is_none(), "the server ended before listening after logging its set-up code");
        std::thread::sleep(Duration::from_millis(50));
    }
    let body = |code: &OneTimeCode| account::encode(&account::SetUp { code: OneTimeCode::new(code.expose()).unwrap(), email: Email::new(EMAIL).unwrap(), name: Name::new("Robin").unwrap(), password: Password::new(PASSWORD).unwrap() }).unwrap().bytes().to_vec();
    let page = format!("Origin: {PAGE}\r\nX-Nexus-Admin: 1\r\n");
    // Not from the page: malformed, and the code is not spent.
    for other in ["", "Origin: https://other.example.test\r\nX-Nexus-Admin: 1\r\n", "Origin: https://nexus.example.test\r\n"] {
        assert_eq!(backend.post_with(account::SET_UP, None, other, &body(&code)).0, 400, "{other:?}");
    }
    // A wrong code: the one answer for a wrong login.
    assert_eq!(backend.post_with(account::SET_UP, None, &page, &body(&OneTimeCode::from_random(7))).0, 403);
    std::thread::sleep(Duration::from_millis(150));
    let (status, reply) = backend.post_with(account::SET_UP, None, &page, &body(&code));
    match account::SetUpReply::read(status, &reply).unwrap() {
        account::SetUpReply::Done { result } => assert!(result.admin && result.email.as_str() == EMAIL),
        other => panic!("not set up: {other:?}"),
    }
    // Once.
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(backend.post_with(account::SET_UP, None, &page, &body(&code)).0, 403);
    // The admin signs in at the page with the password chosen.
    let (status, body) = backend.post_with(account::SIGN_IN, None, &page, &sign_in(with_password(EMAIL, PASSWORD), 7, "Nexus admin browser", DeviceKind::Pc));
    assert!(signed_in(status, &body).person.admin);
}

/// With `NEXUS_ADMIN_ORIGIN` a new server is set up at the apps' address all the same, and never
/// at the admin page's own, which may be reached from outside: there even the right code is
/// refused, and not spent. (Without the setting: the test above, as it always was.)
#[test]
fn a_new_server_is_set_up_at_the_apps_address_and_never_at_the_admin_pages_own() {
    use std::io::BufRead;
    const APPS: &str = "https://nexus.example.test";
    const ADMIN: &str = "https://admin.example.test";
    let folders = Folders::new("admin-origin-set-up");
    let (_lease, listen) = loopback::child();
    let mut settings = folders.settings(listen);
    settings.push(("NEXUS_PUBLIC_ORIGIN", APPS.into()));
    settings.push(("NEXUS_ADMIN_ORIGIN", ADMIN.into()));
    let mut child = store_lock::launch(|| program(&settings, &[]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()).unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let said = "Its set-up code, good for fifteen minutes from now and once, is ";
    let code = loop {
        let line = lines.next().expect("the log ended before a set-up code").unwrap();
        if let Some(at) = line.find(said) {
            break OneTimeCode::typed(&line[at + said.len()..at + said.len() + 13]).unwrap();
        }
    };
    let mut backend = Serving { child: Some(child), at: listen, written: String::new() };
    let start = Instant::now();
    while TcpStream::connect(listen).is_err() {
        assert!(start.elapsed() < Duration::from_secs(20), "the server never listened after logging its set-up code");
        assert!(backend.child.as_mut().unwrap().try_wait().unwrap().is_none(), "the server ended before listening after logging its set-up code");
        std::thread::sleep(Duration::from_millis(50));
    }
    let [there, at_the_apps] = [ADMIN, APPS].map(|origin| format!("Origin: {origin}\r\nX-Nexus-Admin: 1\r\n"));
    let set_up = account::encode(&account::SetUp { code, email: Email::new(EMAIL).unwrap(), name: Name::new("Robin").unwrap(), password: Password::new(PASSWORD).unwrap() }).unwrap();
    assert_eq!(backend.post_with(account::SET_UP, None, &there, set_up.bytes()).0, 400);
    let (status, reply) = backend.post_with(account::SET_UP, None, &at_the_apps, set_up.bytes());
    match account::SetUpReply::read(status, &reply).unwrap() {
        account::SetUpReply::Done { result } => assert!(result.admin && result.email.as_str() == EMAIL),
        other => panic!("not set up: {other:?}"),
    }
    // Signing in as the admin is the page's, at its own address.
    let page_sign_in = || sign_in(with_password(EMAIL, PASSWORD), 7, "Nexus admin browser", DeviceKind::Pc);
    assert_eq!(backend.post_with(account::SIGN_IN, None, &at_the_apps, &page_sign_in()).0, 400);
    let (status, body) = backend.post_with(account::SIGN_IN, None, &there, &page_sign_in());
    assert!(signed_in(status, &body).person.admin);
}

/// A stranger's request that holds a general work slot: its head in (a call that needs no
/// session, so it is no one's), its body withheld; held until the body's deadline.
fn holding_a_slot(at: SocketAddr) -> TcpStream {
    let stream = TcpStream::connect(at).unwrap();
    let head = format!("POST {} HTTP/1.1\r\nHost: nexus\r\nX-Nexus-Scheme: https\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n", account::SIGN_OUT);
    (&stream).write_all(head.as_bytes()).unwrap();
    stream
}

/// C1 (the review of S8; the lead's ruling of 28 Nov 15:38), **through the real listener**:
/// with strangers holding every general work slot and more flooding sign-in, a signed-in
/// device's call completes, a known device signs in, and a one-time code is redeemed: each
/// takes a slot of the reserve. A session that does not resolve, a device its account does not
/// know, and a request that is no one's are each turned away meanwhile.
#[test]
fn with_strangers_holding_every_general_slot_people_already_known_still_get_in() {
    use nexus_music_server::bounds::{BODY_DEADLINE, CONNECTIONS_MAX, RESERVED_SLOTS};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let folders = Folders::new("flood");
    let (_lease, listen) = loopback::child();
    let settings = folders.settings(listen);
    let code = set_up(&settings, EMAIL);
    // A second person's one-time code, by the owner's command, redeemed during the flood.
    let output = store_lock::launch(|| program(&settings, &["recover", "sam@example.org"]).output()).unwrap();
    let said = String::from_utf8_lossy(&output.stdout).to_string();
    let at = said.find("one-time code ").unwrap() + "one-time code ".len();
    let sams = OneTimeCode::new(&said[at..at + 13].replace('-', "")).unwrap();
    let backend = Serving::start(&settings, listen);
    let (status, body) = backend.post(account::SIGN_IN, None, &sign_in(Credential::Code { code, new_password: Password::new(PASSWORD).unwrap() }, 1, "Robin's PC", DeviceKind::Pc));
    let pc = signed_in(status, &body);

    // Strangers hold every general slot, kept held: each one let go at its body's deadline is
    // taken again at once.
    let general = CONNECTIONS_MAX - RESERVED_SLOTS;
    let stop = Arc::new(AtomicBool::new(false));
    let at = backend.at;
    let holders: Vec<_> = (0..general)
        .map(|_| {
            let stop = stop.clone();
            std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    let mut held = holding_a_slot(at);
                    held.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
                    let mut sink = [0u8; 256];
                    while !stop.load(Ordering::SeqCst) {
                        match held.read(&mut sink) {
                            Ok(0) => break,
                            Ok(_) => {}
                            Err(why) if matches!(why.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                            Err(_) => break,
                        }
                    }
                }
            })
        })
        .collect();
    let hello = || {
        let mut stream = TcpStream::connect(at).unwrap();
        stream.write_all(format!("GET {} HTTP/1.1\r\nHost: nexus\r\nX-Nexus-Scheme: https\r\n\r\n", nexus_core::nexus::proto::HELLO).as_bytes()).unwrap();
        let mut from = BufReader::new(stream);
        nexus_music_server::probe::read_head(&mut from).unwrap().expect("an answer").status
    };
    let full = Instant::now();
    while hello() != 400 {
        assert!(full.elapsed() < Duration::from_secs(10), "the general slots were never all held");
        std::thread::sleep(Duration::from_millis(20));
    }
    let held_since = Instant::now();
    // A flood of strangers signing in meanwhile: new devices, emails of no account.
    let turned = Arc::new(AtomicUsize::new(0));
    let flood: Vec<_> = (0..8u8)
        .map(|n| {
            let (stop, turned, at) = (stop.clone(), turned.clone(), at);
            std::thread::spawn(move || {
                let backend = Serving { child: None, at, written: String::new() };
                let mut tries = 0u32;
                while !stop.load(Ordering::SeqCst) {
                    tries += 1;
                    let email = format!("stranger-{n}-{tries}@example.org");
                    let (status, _) = backend.post(account::SIGN_IN, None, &sign_in(with_password(&email, "a guess of a stranger's"), 100 + n, "A stranger", DeviceKind::Pc));
                    if status == 400 {
                        turned.fetch_add(1, Ordering::SeqCst);
                    }
                }
            })
        })
        .collect();

    // Turned away, as no one's: a session that does not resolve, and Robin's known device signing
    // in to an account that does not know it (with that account's right email, a wrong guess).
    let nobody = account::Session::from_bytes([0x42; 32]);
    assert_eq!(list_of(&backend, &nobody, pc.restore), 400, "a session that does not resolve took a reserved slot");
    let (status, _) = backend.post(account::SIGN_IN, None, &sign_in(with_password("sam@example.org", "a guess"), 1, "Robin's PC", DeviceKind::Pc));
    assert_eq!(status, 400, "a device known to another account took a reserved slot");

    // Through the reserve: a signed-in device's call, a known device's sign-in, a code redeemed.
    assert_eq!(list_of(&backend, &pc.session, pc.restore), 200, "a signed-in device's call did not get through");
    let (status, body) = backend.post(account::SIGN_IN, None, &sign_in(with_password(EMAIL, PASSWORD), 1, "Robin's PC", DeviceKind::Pc));
    let again = signed_in(status, &body);
    assert_eq!(again.device, pc.device);
    let (status, body) = backend.post(account::SIGN_IN, None, &sign_in(Credential::Code { code: sams, new_password: Password::new("a made-up password of sam's").unwrap() }, 2, "Sam's phone", DeviceKind::Phone));
    assert_eq!(signed_in(status, &body).person.email.as_str(), "sam@example.org");
    // All of it while the strangers held the general slots (they hold each up to its deadline).
    assert!(held_since.elapsed() < BODY_DEADLINE, "{:?}: the general slots may have been let go meanwhile", held_since.elapsed());
    assert_eq!(hello(), 400, "the general slots were let go meanwhile");
    stop.store(true, Ordering::SeqCst);
    for thread in holders.into_iter().chain(flood) {
        thread.join().unwrap();
    }
    assert!(turned.load(Ordering::SeqCst) > 0, "the flood was never turned away");
}

/// C5's gap (the review of S9): over HTTP, from the page's own origin and marked as the page,
/// an account that is NOT an admin's, with its right password, is answered exactly as a wrong
/// password and the try is recorded as one (M2): the route hands the page's sign-in to the
/// accounts as the page's. From the app, the same account signs in.
#[test]
fn a_member_at_the_page_with_the_right_password_is_a_wrong_password_over_http() {
    use nexus_music_server::accounts::setup::{CodeKey, make_code};
    use nexus_music_server::store::keeper::{First, Keeper};
    const PAGE: &str = "https://nexus.example.test";
    const MEMBER: &str = "member@example.org";
    let folders = Folders::new("page-member");
    let (_lease, listen) = loopback::child();
    let mut settings = folders.settings(listen);
    settings.push(("NEXUS_PUBLIC_ORIGIN", PAGE.into()));
    set_up(&settings, EMAIL);
    // An account that is not an admin's, made in the data with a code of its own (the page's
    // call that makes one is the admin page's slice).
    let code = {
        let now = now_ms();
        let (mut keeper, _) = Keeper::open(&folders.root.join("state"), &folders.root.join("data"), now).unwrap();
        let (code, print) = make_code(&CodeKey::of(&keeper)).unwrap();
        keeper.make_account(MEMBER, "Sam", false, First::Code(&print, now + 15 * 60 * 1000), now).unwrap();
        keeper.close();
        code
    };
    let backend = Serving::start(&settings, listen);
    let (status, body) = backend.post(account::SIGN_IN, None, &sign_in(Credential::Code { code, new_password: Password::new(PASSWORD).unwrap() }, 1, "Sam's phone", DeviceKind::Phone));
    assert!(!signed_in(status, &body).person.admin);
    let page = format!("Origin: {PAGE}\r\nX-Nexus-Admin: 1\r\n");
    std::thread::sleep(Duration::from_millis(1_100));
    let (wrong_status, wrong) = backend.post_with(account::SIGN_IN, None, &page, &sign_in(with_password(EMAIL, "not robin's password, a guess"), 7, "Nexus admin browser", DeviceKind::Pc));
    let (status, body) = backend.post_with(account::SIGN_IN, None, &page, &sign_in(with_password(MEMBER, PASSWORD), 8, "Nexus admin browser", DeviceKind::Pc));
    assert_eq!(status, 403);
    assert_eq!((status, &body), (wrong_status, &wrong), "the right password of a member at the page said something a wrong one does not");
    let (status, _) = backend.post_with(account::SIGN_IN, None, &page, &sign_in(with_password(MEMBER, PASSWORD), 8, "Nexus admin browser", DeviceKind::Pc));
    assert_eq!(status, 429, "the page's refusal of a member was not recorded as a wrong try");
}

/// The audit of the admin's page, M1 (the lead's ruling: the page has its own session kind; an
/// app's session can do nothing the page does, nor the reverse), over the real listener:
/// - an admin's APP session, and a member's, is refused on EVERY admin call (every route under
///   `/nexus/api/admin/`, the grant included) with the same bytes, whatever its body names (an
///   account there or not) and with the body withheld: refused before a byte of it is read;
/// - the admin's PAGE session is refused on every app's call the same way (sending events,
///   sending Diagnostics, change-password, its own devices and force-out, the music login);
/// - each is answered where it belongs (the page reads the music server's addresses, the app
///   lists its devices), and either signs itself out.
#[test]
fn an_admin_s_app_session_does_nothing_the_page_does_and_the_page_s_nothing_an_app_does() {
    use nexus_core::nexus::admin::{self, Action, NamedChange};
    use nexus_music_server::head::{Callers, ROUTES};
    const PAGE: &str = "https://nexus.example.test";
    let folders = Folders::new("kinds");
    let (_lease, listen) = loopback::child();
    let mut settings = folders.settings(listen);
    settings.push(("NEXUS_PUBLIC_ORIGIN", PAGE.into()));
    let code = set_up(&settings, EMAIL);
    let member_email = "member@example.org";
    let output = store_lock::launch(|| program(&settings, &["recover", member_email]).output()).unwrap();
    let said = String::from_utf8_lossy(&output.stdout).to_string();
    let at = said.find("one-time code ").expect("a code") + "one-time code ".len();
    let member_code = OneTimeCode::new(&said[at..at + 13].replace('-', "")).unwrap();
    let backend = Serving::start(&settings, listen);
    let (status, body) = backend.post(account::SIGN_IN, None, &sign_in(Credential::Code { code, new_password: Password::new(PASSWORD).unwrap() }, 1, "Robin's PC", DeviceKind::Pc));
    let app = signed_in(status, &body);
    assert!(app.person.admin);
    let (status, body) = backend.post(account::SIGN_IN, None, &sign_in(Credential::Code { code: member_code, new_password: Password::new("a made-up password of the member's").unwrap() }, 2, "Sam's phone", DeviceKind::Phone));
    let member = signed_in(status, &body);
    let page_headers = format!("Origin: {PAGE}\r\nX-Nexus-Admin: 1\r\n");
    let (status, body) = backend.post_with(account::SIGN_IN, None, &page_headers, &sign_in(with_password(EMAIL, PASSWORD), 7, "Nexus admin browser", DeviceKind::Pc));
    let page = signed_in(status, &body);

    // A request whose body is withheld: the answer comes before it.
    let withheld = |path: &str, session: &account::Session, more: &str| -> (u16, Vec<u8>) {
        let mut stream = TcpStream::connect(backend.at).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: nexus\r\nX-Nexus-Scheme: https\r\nContent-Type: application/json\r\nContent-Length: 200\r\nAuthorization: {}\r\n{more}Connection: close\r\n\r\n",
            session.authorization().as_str()
        );
        stream.write_all(head.as_bytes()).unwrap();
        let mut from = BufReader::new(stream);
        let head = nexus_music_server::probe::read_head(&mut from).unwrap().expect("an answer before the body");
        let mut bytes = Vec::new();
        nexus_music_server::probe::body(&head, from).unwrap().read_to_end(&mut bytes).unwrap();
        (head.status, bytes)
    };
    let grant_for = |account: u64| {
        let change = NamedChange { request_id: RequestId::new(1).unwrap(), action: Action::SetMusicLogin(account::AccountId::new(account).unwrap()) };
        admin::encode(&account::GrantRequest { head: speaks(app.restore), change, password: Password::presented(PASSWORD).unwrap() }).unwrap().bytes().to_vec()
    };
    let (there, not_there) = (grant_for(member.person.id.get()), grant_for(9_999));
    let denied = |status: u16, body: &[u8]| {
        assert_eq!(status, 403);
        assert_eq!(refusal(account::read_reply::<account::SignedOut>(status, body).unwrap()), Refusal::NotAllowed(NotAllowed::Denied));
        assert!(matches!(admin::read_reply::<admin::Applied>(status, body).unwrap(), admin::Reply::Refused(admin::Refusal::NotAllowed(admin::Denial::Denied))));
        (status, body.to_vec())
    };
    let mut answers = std::collections::BTreeSet::new();
    let page_calls: Vec<_> = ROUTES.iter().filter(|route| route.callers == Callers::Page).map(|route| route.path).collect();
    let app_calls: Vec<_> = ROUTES.iter().filter(|route| route.callers == Callers::App).map(|route| route.path).collect();
    assert!(page_calls.contains(&admin::REQUEST_GRANT) && page_calls.len() >= 5, "{page_calls:?}");
    for path in [account::CHANGE_PASSWORD, account::LIST_DEVICES, account::FORCE_OUT, account::MUSIC_LOGIN, nexus_core::nexus::events::SEND_PATH, nexus_core::nexus::diag::SEND_PATH] {
        assert!(app_calls.contains(&path), "{path}");
    }
    // An app's session, the admin's or a member's, at every admin call.
    for session in [&app.session, &member.session] {
        for path in &page_calls {
            for body in [&there, &not_there] {
                let (status, bytes) = backend.post(path, Some(session), body);
                answers.insert(denied(status, &bytes));
            }
            let (status, bytes) = withheld(path, session, "");
            answers.insert(denied(status, &bytes));
            // The page's headers do not make an app's session the page's.
            let (status, bytes) = backend.post_with(path, Some(session), &page_headers, &there);
            answers.insert(denied(status, &bytes));
        }
    }
    // The page's session at every app's call, from the page or not.
    for path in &app_calls {
        for more in [page_headers.as_str(), ""] {
            let (status, bytes) = backend.post_with(path, Some(&page.session), more, &there);
            answers.insert(denied(status, &bytes));
            let (status, bytes) = withheld(path, &page.session, more);
            answers.insert(denied(status, &bytes));
        }
    }
    assert_eq!(answers.len(), 1, "one refusal, the same bytes everywhere");
    // Each where it belongs.
    let read = admin::encode(&admin::GetMusicServer { head: speaks(page.restore) }).unwrap();
    assert_eq!(backend.post_with(admin::GET_MUSIC_SERVER, Some(&page.session), &page_headers, read.bytes()).0, 200);
    let list = account::encode(&ListDevices { head: speaks(app.restore), after: None }).unwrap();
    assert_eq!(backend.post(account::LIST_DEVICES, Some(&app.session), list.bytes()).0, 200);
    // No session at all: "session ended", before the body, on both kinds of call.
    for path in [admin::REQUEST_GRANT, account::LIST_DEVICES] {
        let (status, body) = backend.post(path, None, &there);
        assert_eq!(refusal(account::read_reply::<account::SignedOut>(status, &body).unwrap()), Refusal::NotSignedIn(NotSignedIn::SessionEnded), "{path}");
    }
    // Either signs itself out.
    for (session, restore, more) in [(&page.session, page.restore, page_headers.as_str()), (&app.session, app.restore, "")] {
        let out = account::encode(&SignOut { head: speaks(restore), request_id: RequestId::new(9).unwrap(), revoke: None }).unwrap();
        assert_eq!(backend.post_with(account::SIGN_OUT, Some(session), more, out.bytes()).0, 200);
    }
}

/// CC1: the lock of a folder this test has just let go of is still held for a moment by a child
/// that another test was launching meanwhile: it has a copy of every open file until its own
/// program begins. Played here by a copy of both locks held for 200 ms before starting the server.
#[test]
fn a_server_is_started_once_another_tests_child_has_let_go_of_its_folders() {
    let folders = Folders::new("let-go");
    let (_lease, listen) = loopback::child();
    let settings = folders.settings(listen);
    set_up(&settings, EMAIL);
    let copies = ["state", "data"].map(|folder| {
        let file = std::fs::File::options().read(true).write(true).open(folders.root.join(folder).join("lock")).unwrap();
        file.try_lock().unwrap();
        file
    });
    let child = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        drop(copies);
    });
    let _backend = Serving::start(&settings, listen);
    child.join().unwrap();
}
