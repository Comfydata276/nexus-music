use std::{sync::{Arc, Mutex}, time::{Duration, Instant}};

use axum::{Router, body::Bytes, extract::State, http::{HeaderMap, Method, StatusCode, Uri}, response::{IntoResponse, Response}};
use nexus_core::nexus::{
    account::{self, AccountId, Name, RequestId, Session},
    admin::{self, Action, CodeDelivery, MusicPassword, MusicChange, MusicProblem, Reply},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use super::{bench::{self, Bench}, music::MusicSide, aurral::password};
use crate::music::MusicClient;

#[derive(Default)]
struct Upstream {
    users: Vec<Remote>,
    refused: bool,
    slow: bool,
    /// When it was first asked something while it was slow.
    asked: Option<Instant>,
    incompatible: bool,
    drop_create_reply: bool,
    writes: usize,
    logins: usize,
    unavailable: bool,
    reject_verification: bool,
    next_failure: Option<(Method, &'static str, StatusCode, &'static str)>,
    slow_create: Option<Arc<tokio::sync::Notify>>,
}

/// A user as Aurral keeps one: a number, a name in small letters, a role.
struct Remote {
    id: u64,
    username: String,
    password: zeroize::Zeroizing<String>,
    permissions: Value,
    admin: bool,
}

impl Remote {
    fn identity(&self) -> Value {
        json!({"id": self.id, "username": self.username, "permissions": self.permissions,
            "role": if self.admin { "admin" } else { "user" }})
    }

    fn record(&self) -> Value {
        let mut row = self.identity();
        for (key, value) in [("status", json!("active")), ("isProtected", json!(self.admin)),
            ("roleSource", json!("local")), ("hasLocalPassword", json!(true))] { row[key] = value; }
        row
    }

    fn token(&self) -> String { format!("{:064x}", self.id) }
}

fn reply(status: StatusCode, body: Value) -> Response { (status, body.to_string()).into_response() }

async fn handle(State(upstream): State<Arc<Mutex<Upstream>>>, method: Method, uri: Uri, headers: HeaderMap, bytes: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let (slow, finish) = { let server = upstream.lock().unwrap(); (server.slow, server.slow_create.clone()) };
    if let Some(finish) = finish {
        // Only the five cold-create requests use the paused clock. Hold the last
        // reply until the page has actually returned with the job still pending.
        tokio::time::advance(Duration::from_millis(1_500)).await;
        if uri.path() == "/rest/getUser" { finish.notified().await; }
    }
    if slow {
        upstream.lock().unwrap().asked.get_or_insert_with(Instant::now);
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
    let mut server = upstream.lock().unwrap();
    let path = uri.path();
    if server.next_failure.as_ref().is_some_and(|(verb, prefix, _, _)| *verb == method && path.starts_with(prefix)) {
        let (_, _, status, body) = server.next_failure.take().unwrap();
        return (status, body).into_response();
    }
    if server.unavailable {
        return reply(StatusCode::SERVICE_UNAVAILABLE, json!({"error":"upstream offline"}));
    }
    if path == "/rest/getUser" {
        if server.reject_verification {
            return reply(StatusCode::OK, json!({"subsonic-response":{"status":"failed","error":{"code":40}}}));
        }
        let fields: std::collections::HashMap<_, _> = url::form_urlencoded::parse(&bytes).collect();
        if let Some(user) = server.users.iter().find(|user| fields["u"] == user.username) {
            let salt = account::MusicSalt::new(&fields["s"]).unwrap();
            let expected = nexus_core::nexus::music::SaltedToken::from_password(user.password.as_bytes(), salt);
            assert!(fields["t"] == expected.token().expose_hex().as_str());
            return reply(StatusCode::OK, json!({"subsonic-response":{"status":"ok","user":{"username":user.username}}}));
        }
        return reply(StatusCode::OK, json!({"subsonic-response":{"status":"failed","error":{"code":40}}}));
    }
    if path == "/api/auth/login" {
        server.logins += 1;
        if server.incompatible {
            return reply(StatusCode::OK, json!({"different": true}));
        }
        if !server.refused && let Some(user) = server.users.iter().find(|user|
            body["username"].as_str().unwrap().eq_ignore_ascii_case(&user.username) && body["password"].as_str() == Some(&user.password))
        {
            return reply(StatusCode::OK, json!({"token": user.token(), "expiresAt": 1_900_000_000_000u64, "user": user.identity()}));
        }
        return reply(StatusCode::UNAUTHORIZED, json!({"error": "Invalid username or password"}));
    }
    // Everything else is asked as somebody: signed in, or with a name and password.
    let said = headers.get("authorization").and_then(|value| value.to_str().ok()).unwrap_or_default();
    let basic = |user: &Remote| {
        use base64::Engine;
        format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", user.username, user.password.as_str())))
    };
    let Some(who) = server.users.iter().position(|user| said == format!("Bearer {}", user.token()) || said == basic(user)) else {
        return reply(StatusCode::UNAUTHORIZED, json!({"error": "Unauthorized", "message": "Authentication required", "code": "AUTH_REQUIRED"}));
    };
    if path == "/api/auth/me" {
        return reply(StatusCode::OK, json!({"user": server.users[who].identity(), "expiresAt": null}));
    }
    if path == "/api/auth/logout" {
        return reply(StatusCode::OK, json!({"success": true}));
    }
    if !server.users[who].admin {
        return reply(StatusCode::FORBIDDEN, json!({"error": "Forbidden", "message": "Admin access required"}));
    }
    if path == "/api/users" && method == Method::GET {
        return reply(StatusCode::OK, json!(server.users.iter().map(Remote::record).collect::<Vec<_>>()));
    }
    if path == "/api/users" && method == Method::POST {
        let name = body["username"].as_str().unwrap().trim().to_ascii_lowercase();
        if server.users.iter().any(|user| user.username == name) {
            return reply(StatusCode::CONFLICT, json!({"error": "Username already exists"}));
        }
        let candidate = body["password"].as_str().unwrap();
        assert_eq!(candidate.len(), 48);
        assert!(candidate.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_eq!(body["role"], "user");
        // Nothing of the person goes to Aurral but the name chosen for it.
        assert_eq!(body.as_object().unwrap().len(), 4);
        let made = Remote { id: 100 + server.writes as u64, username: name, password: zeroize::Zeroizing::new(candidate.into()),
            permissions: body["permissions"].clone(), admin: false };
        let answer = made.identity();
        server.users.push(made);
        server.writes += 1;
        if server.drop_create_reply {
            return reply(StatusCode::CREATED, json!({"unexpected": true}));
        }
        return reply(StatusCode::CREATED, answer);
    }
    if let Some(id) = path.strip_prefix("/api/users/") {
        let Some(at) = server.users.iter().position(|user| user.id.to_string() == id) else {
            return reply(StatusCode::NOT_FOUND, json!({"error":"User not found"}));
        };
        if method == Method::DELETE {
            server.users.remove(at);
            server.writes += 1;
            return reply(StatusCode::OK, json!({"success": true}));
        }
        if method == Method::PATCH {
            if !said.starts_with("Bearer ") {
                return reply(StatusCode::UNAUTHORIZED, json!({"error": "reauth_required", "methods": ["password"]}));
            }
            assert_eq!(body.as_object().unwrap().len(), 1);
            server.users[at].password = zeroize::Zeroizing::new(body["password"].as_str().unwrap().into());
            server.writes += 1;
            return reply(StatusCode::OK, server.users[at].record());
        }
    }
    reply(StatusCode::NOT_FOUND, json!({"error":"Not Found"}))
}

struct Rig {
    bench: Bench,
    staff: account::SignedIn,
    nexus_password: String,
    admin_password: zeroize::Zeroizing<String>,
    member_password: zeroize::Zeroizing<String>,
    server: Arc<Mutex<Upstream>>,
    number: u64,
    /// Keeps an unavailable rig's bound, non-listening socket reserved for the whole test so
    /// connections are refused and no sibling test can claim the same port.
    _closed: Option<tokio::net::TcpSocket>,
}

impl Rig {
    fn new(test: &str, available: bool) -> Self { Self::with_timeout(test, available, Duration::from_millis(250), None) }

    fn with_timeout(test: &str, available: bool, timeout: Duration, runtime: Option<tokio::runtime::Runtime>) -> Self {
        let (listener, closed, address) = if available {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = format!("http://{}", listener.local_addr().unwrap());
            listener.set_nonblocking(true).unwrap();
            (Some(listener), None, address)
        } else {
            let (socket, addr) = crate::music::tests::closed_port();
            (None, Some(socket), format!("http://{addr}"))
        };
        let music = MusicSide::new(MusicClient::trusting(tokio_rustls::rustls::RootCertStore::empty()).within(timeout), address);
        let (mut bench, made) = Bench::with_music(test, &[("operator@example.test", true)], music);
        if let Some(runtime) = runtime { bench.runtime = runtime; }
        let nexus_password = password().unwrap().to_string();
        let admin_password = password().unwrap();
        let member_password = password().unwrap();
        let remote = |id, username: &str, password: &str, admin| Remote {
            id, username: username.into(), password: zeroize::Zeroizing::new(password.into()), permissions: json!({}), admin,
        };
        let server = Arc::new(Mutex::new(Upstream {
            users: vec![remote(1, "operator", &admin_password, true),
                        remote(2, "already-there", &member_password, false)],
            ..Default::default()
        }));
        if let Some(listener) = listener {
            let state = server.clone();
            bench.runtime.spawn(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let app = Router::new().fallback(handle).with_state(state);
                while let Ok((socket, _)) = listener.accept().await {
                    let app = app.clone();
                    tokio::spawn(async move {
                        let service = hyper::service::service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
                            app.clone().oneshot(request.map(axum::body::Body::new))
                        });
                        let _ = hyper::server::conn::http1::Builder::new()
                            .serve_connection(hyper_util::rt::TokioIo::new(socket), service).await;
                    });
                }
            });
        }
        bench::signed_in(&bench.sign_in(bench::with_code(&made[0].code, &nexus_password), 1));
        let staff = bench::signed_in(&bench.sign_in_at_the_page(bench::with_password(made[0].email, &nexus_password), 2));
        Self { bench, staff, nexus_password, admin_password, member_password, server, number: 10, _closed: closed }
    }

    fn session(&self) -> Session { Session::from_bytes(*self.staff.session.expose_bytes()) }

    fn grant(&mut self, action: Action) -> (RequestId, account::GrantSecret) {
        self.number += 1;
        let request_id = RequestId::new(self.number).unwrap();
        let request = admin::RequestGrant {
            head: bench::head(self.staff.restore), change: admin::NamedChange { request_id, action },
            password: account::Password::presented(&self.nexus_password).unwrap(),
        };
        let answer = self.bench.runtime.block_on(self.bench.accounts.admin_grant(self.session(), request));
        let Reply::Done(account::GrantIssued { grant }) = admin::read_reply(answer.status, answer.body.bytes()).unwrap() else {
            panic!("no confirmed grant");
        };
        (request_id, grant)
    }

    fn change<T: admin::ResultBody>(&mut self, change: MusicChange) -> T {
        let encoded = zeroize::Zeroizing::new(serde_json::to_vec(&change).unwrap());
        let (request_id, grant) = self.grant(Action::Music(change));
        let change = read_change(&encoded, self.staff.restore, request_id, grant);
        let answer = self.bench.runtime.block_on(self.bench.accounts.change_aurral(self.session(), change));
        decode(answer)
    }

    fn reset(&mut self, account: AccountId) -> admin::MusicPasswordReset {
        let (request_id, grant) = self.grant(Action::ResetPassword(account));
        let request = admin::ResetPassword { request_id, grant, head: bench::head(self.staff.restore),
            change: admin::AccountTarget { account } };
        decode(self.bench.runtime.block_on(self.bench.accounts.reset_admin_password(self.session(), request)))
    }

    fn job(&self, id: AccountId) -> admin::MusicJob {
        self.setting().pending.0.into_iter().find(|job| job.account == id).unwrap()
    }

    fn retry(&self, startup: bool) {
        let accounts = &self.bench.accounts;
        self.bench.runtime.block_on(accounts.retry_aurral(startup));
        self.bench.runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(15), async {
                while Arc::strong_count(accounts) > 1 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.expect("automatic retries completed");
        });
    }

    fn due(&self, id: AccountId) -> u64 {
        self.bench.runtime.block_on(self.bench.accounts.desk.ask(move |keeper|
            keeper.aurral().jobs.get(&id.get()).unwrap().due)).unwrap()
    }

    fn save(&mut self, username: &str, pass: &str) -> Option<MusicProblem> {
        self.change::<admin::MusicApplied>(MusicChange::Save(admin::MusicAdmin {
            name: Name::new(username).unwrap(), password: MusicPassword::new(pass).unwrap(),
        })).music
    }

    fn save_admin(&mut self) { assert_eq!(self.save("operator", &self.admin_password.clone()), None); }

    fn add(&mut self, user: &str, email: &str) -> admin::MusicAdded {
        self.change(MusicChange::Add(admin::MusicNewAccount {
            email: account::Email::new(email).unwrap(),
            name: Name::new("Sample Nexus Listener").unwrap(),
            username: Name::new(user).unwrap(),
        }))
    }

    /// If `add` outlasted the page wait (`StillFinishing`) under load, waits for the spawned
    /// background task to drop its `Arc<Accounts>` and returns any recorded problem on that job.
    fn wait_added(&self, added: &admin::MusicAdded) -> Option<MusicProblem> {
        match added.music {
            None => None,
            Some(MusicProblem::StillFinishing) => {
                let accounts = &self.bench.accounts;
                self.bench.runtime.block_on(async {
                    tokio::time::timeout(Duration::from_secs(15), async {
                        while Arc::strong_count(accounts) > 1 {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                    }).await.expect("in-flight add completed");
                });
                self.setting().pending.0.into_iter().find(|job| job.account == added.account)
                    .and_then(|job| job.problem)
            }
            other => other,
        }
    }

    fn setting(&self) -> admin::MusicAdminSetting {
        decode(self.bench.runtime.block_on(self.bench.accounts.get_aurral(
            self.session(), admin::GetMusicAdmin { head: bench::head(self.staff.restore) }, false,
        )))
    }

    fn switch(&mut self, account: AccountId, enabled: bool) -> admin::MusicApplied {
        let (request_id, grant) = self.grant(Action::SetAccountEnabled(admin::AccountEnabled { account, enabled }));
        let request = admin::SetAccountEnabled { request_id, grant, head: bench::head(self.staff.restore),
            change: admin::AccountEnabled { account, enabled } };
        decode(self.bench.runtime.block_on(self.bench.accounts.set_enabled_with_aurral(self.session(), request)))
    }

    fn status(&self, id: AccountId) -> nexus_core::nexus::kept::Status {
        self.bench.runtime.block_on(self.bench.accounts.desk.ask(move |keeper|
            keeper.load(id.get()).unwrap().state().status)).unwrap()
    }

    fn pending(&self, id: AccountId) -> bool {
        self.setting().pending.0.iter().any(|job| job.account == id && job.waiting)
    }

    fn pass_mark(&self, name: &str) -> sha2::digest::Output<Sha256> {
        let server = self.server.lock().unwrap();
        Sha256::digest(server.users.iter().find(|user| user.username == name).unwrap().password.as_bytes())
    }

    fn remove(&mut self, account: AccountId) -> admin::MusicApplied {
        let (request_id, grant) = self.grant(Action::DeleteAccount(account));
        let request = admin::DeleteAccount { request_id, grant, head: bench::head(self.staff.restore),
            change: admin::DeleteTarget { account } };
        decode(self.bench.runtime.block_on(self.bench.accounts.delete_without_aurral(self.session(), request)))
    }

    fn owns(&self, id: AccountId) -> bool {
        let internal = self.bench.accounts.music.internal.clone();
        self.bench.runtime.block_on(self.bench.accounts.desk.ask(move |keeper|
            crate::store::aurral::owner(keeper, id, &internal).unwrap().is_some())).unwrap()
    }
}

fn decode<T: admin::ResultBody>(answer: super::session::Answer) -> T {
    let Reply::Done(result) = admin::read_reply(answer.status, answer.body.bytes()).unwrap() else {
        panic!("unexpected refusal (HTTP {})", answer.status);
    };
    result
}

fn read_change(encoded: &[u8], restore: u64, request_id: RequestId, grant: account::GrantSecret) -> admin::ChangeMusicAdmin {
    let envelope = zeroize::Zeroizing::new(serde_json::to_vec(&json!({
        "head": bench::head(restore), "grant": grant, "request_id": request_id,
        "change": serde_json::from_slice::<Value>(encoded).unwrap(),
    })).unwrap());
    admin::read(&envelope).unwrap()
}

#[test]
fn admin_login_checked_saved_and_forgotten_without_touching_managed_login() {
    let mut rig = Rig::new("aur-admin", true);
    assert_eq!(rig.save("operator", &password().unwrap()), Some(MusicProblem::LoginRefused));
    assert_eq!(rig.save("already-there", &rig.member_password.clone()), Some(MusicProblem::AdminRequired));
    assert!(rig.setting().name.is_none());
    rig.save_admin();
    assert_eq!(rig.setting().name.unwrap().as_str(), "operator");
    let added = rig.add("fan", "fan@example.test");
    assert!(rig.wait_added(&added).is_none() && rig.owns(added.account));
    let reply: admin::MusicApplied = rig.change(MusicChange::Forget(()));
    assert_eq!(reply.music, None);
    assert!(!rig.setting().available);
    assert!(rig.owns(added.account));
    assert_eq!(rig.add("another", "another@example.test").music, Some(MusicProblem::NeedsAdmin));
}

#[test]
fn dead_or_slow_aurral_has_a_deadline_and_keeps_no_admin_login() {
    let mut dead = Rig::new("aur-dead", false);
    assert_eq!(dead.save("operator", &dead.admin_password.clone()), Some(MusicProblem::Unreachable));
    let mut slow = Rig::new("aur-slow", true);
    slow.server.lock().unwrap().slow = true;
    assert_eq!(slow.save("operator", &slow.admin_password.clone()), Some(MusicProblem::Unreachable));
    // From its being asked: that is what has the deadline. Before it the change is written down twice, and
    // a disk that others keep busy can take seconds over that.
    let asked = slow.server.lock().unwrap().asked.expect("it was asked");
    assert!(asked.elapsed() < Duration::from_secs(3));
    assert!(slow.setting().name.is_none());
}

#[test]
fn different_api_shape_is_refused_before_any_user_write() {
    let mut rig = Rig::new("aur-shape", true);
    rig.server.lock().unwrap().incompatible = true;
    assert_eq!(rig.save("operator", &rig.admin_password.clone()), Some(MusicProblem::Incompatible));
    assert!(!rig.setting().available);
    assert_eq!(rig.server.lock().unwrap().writes, 0);
}

#[test]
fn duplicate_and_invalid_name_still_issue_nexus_code_and_allow_retry() {
    let mut rig = Rig::new("aur-duplicate", true);
    rig.save_admin();
    let duplicate = rig.add("ALREADY-THERE", "duplicate@example.test");
    assert_eq!(duplicate.music, Some(MusicProblem::NameTaken));
    assert!(matches!(duplicate.code, CodeDelivery::Issued(_)));
    assert!(!rig.owns(duplicate.account));
    assert!(!rig.pending(duplicate.account));
    let invalid = rig.add("not usable / here", "invalid@example.test");
    assert_eq!(invalid.music, Some(MusicProblem::InvalidName));
    assert!(matches!(invalid.code, CodeDelivery::Issued(_)));
    let created: admin::MusicApplied = rig.change(MusicChange::Create(admin::MusicNewUser {
        account: duplicate.account, username: Name::new("unused").unwrap(),
    }));
    assert!(created.music.is_none() && rig.owns(duplicate.account));
    assert_eq!(rig.server.lock().unwrap().writes, 1);
}

#[test]
fn an_unusable_create_reply_retains_the_password_and_resume_proves_ownership() {
    let mut rig = Rig::new("aur-uncertain", true);
    rig.save_admin();
    rig.server.lock().unwrap().drop_create_reply = true;
    let added = rig.add("interrupted", "interrupted@example.test");
    assert_eq!(added.music, Some(MusicProblem::Uncertain));
    assert!(rig.pending(added.account));
    assert!(!rig.owns(added.account));
    let resumed: admin::MusicApplied = rig.change(MusicChange::Resume(added.account));
    assert!(resumed.music.is_none() && rig.owns(added.account));
    assert_eq!(rig.server.lock().unwrap().writes, 1);
    assert!(!rig.pending(added.account));
}

#[test]
fn a_failed_install_is_retried_from_the_durable_candidate_and_exact_user_id() {
    let mut rig = Rig::new("aur-save-failed", true);
    rig.save_admin();
    rig.bench.runtime.block_on(rig.bench.accounts.desk.ask(|keeper| keeper.data().connection()
        .execute_batch("CREATE TRIGGER reject_music BEFORE INSERT ON music_logins BEGIN SELECT RAISE(ABORT, 'test cut'); END;").unwrap())).unwrap();
    let added = rig.add("recover", "recover@example.test");
    assert_eq!(rig.wait_added(&added), Some(MusicProblem::SaveFailed));
    assert!(rig.pending(added.account));
    // The job says so itself, for a page that had stopped waiting for the answer.
    let job = rig.setting().pending.0.into_iter().find(|job| job.account == added.account).unwrap();
    assert_eq!(job.problem, Some(MusicProblem::SaveFailed));
    rig.bench.runtime.block_on(rig.bench.accounts.desk.ask(|keeper| keeper.data().connection()
        .execute_batch("DROP TRIGGER reject_music").unwrap())).unwrap();
    let resumed: admin::MusicApplied = rig.change(MusicChange::Resume(added.account));
    assert_eq!(resumed.music, None);
    assert!(rig.owns(added.account));
    assert_eq!(rig.server.lock().unwrap().writes, 1);
}

#[test]
fn renew_and_switch_off_both_replace_the_password_and_switch_on_needs_no_call() {
    let mut rig = Rig::new("aur-renew", true);
    rig.save_admin();
    let added = rig.add("switchable", "switchable@example.test");
    let fingerprint = |rig: &Rig| {
        let server = rig.server.lock().unwrap();
        Sha256::digest(server.users.iter().find(|user| user.username == "switchable").unwrap().password.as_bytes())
    };
    let initial = fingerprint(&rig);
    let renewed: admin::MusicApplied = rig.change(MusicChange::Renew(added.account));
    assert_eq!(renewed.music, None);
    let second = fingerprint(&rig);
    assert_ne!(initial, second);
    assert_eq!(rig.switch(added.account, false).music, None);
    assert_ne!(second, fingerprint(&rig));
    let writes = rig.server.lock().unwrap().writes;
    assert_eq!(rig.switch(added.account, true).music, None);
    assert_eq!(rig.server.lock().unwrap().writes, writes);
    assert_eq!(rig.server.lock().unwrap().logins, 1);
}

#[test]
fn a_new_user_may_ask_for_music_and_keep_playlists_and_nothing_more() {
    let mut rig = Rig::new("aur-permissions", true);
    rig.save_admin();
    // Aurral keeps names in small letters, so this server does from the start.
    let added = rig.add("Wren.Fan", "wren@example.test");
    assert!(rig.wait_added(&added).is_none() && rig.owns(added.account));
    let server = rig.server.lock().unwrap();
    let made = server.users.iter().find(|user| user.username == "wren.fan").unwrap();
    let mut granted: Vec<_> = made.permissions.as_object().unwrap().iter()
        .filter(|(_, on)| **on == true).map(|(name, _)| name.as_str()).collect();
    granted.sort();
    assert_eq!(granted, ["accessFlows", "accessPlaylists", "addAlbum", "addArtist"]);
    assert!(!made.admin);
}

#[test]
fn an_uncertain_create_never_takes_somebody_elses_user_of_that_name() {
    let mut rig = Rig::new("aur-not-ours", true);
    rig.save_admin();
    // The create never reached Aurral, and by the next try somebody has the name.
    rig.server.lock().unwrap().next_failure = Some((Method::POST, "/api/users", StatusCode::BAD_GATEWAY, "<html>"));
    let added = rig.add("late", "late@example.test");
    assert_eq!(added.music, Some(MusicProblem::Unreachable));
    assert!(rig.pending(added.account));
    rig.server.lock().unwrap().users.push(Remote { id: 50, username: "late".into(),
        password: password().unwrap(), permissions: json!({}), admin: false });
    let resumed: admin::MusicApplied = rig.change(MusicChange::Resume(added.account));
    assert_eq!(resumed.music, Some(MusicProblem::NameTaken));
    assert!(!rig.owns(added.account) && !rig.pending(added.account));
}

#[test]
fn destructive_opt_in_removes_only_owned_users_and_plain_remove_leaves_the_remote_user() {
    let mut rig = Rig::new("aur-delete", true);
    rig.save_admin();
    let kept = rig.add("left-behind", "left@example.test").account;
    let removed = rig.add("removed", "removed@example.test").account;
    let (request_id, grant) = rig.grant(Action::DeleteAccount(kept));
    let request = admin::DeleteAccount { request_id, grant, head: bench::head(rig.staff.restore),
        change: admin::DeleteTarget { account: kept } };
    let _: admin::Applied = decode(rig.bench.runtime.block_on(rig.bench.accounts.delete_without_aurral(rig.session(), request)));
    let reply: admin::MusicApplied = rig.change(MusicChange::Remove(removed));
    assert_eq!(reply.music, None);
    let server = rig.server.lock().unwrap();
    assert!(server.users.iter().any(|user| user.username == "left-behind"));
    assert!(server.users.iter().any(|user| user.username == "already-there"));
    assert!(!server.users.iter().any(|user| user.username == "removed"));
}

#[test]
fn plain_delete_grant_cannot_be_promoted_to_remote_delete() {
    let mut rig = Rig::new("aur-grant-fence", true);
    rig.save_admin();
    let account = rig.add("fenced", "fenced@example.test").account;
    let (request_id, grant) = rig.grant(Action::DeleteAccount(account));
    let request = admin::ChangeMusicAdmin { request_id, grant, head: bench::head(rig.staff.restore),
        change: MusicChange::Remove(account) };
    let reply = rig.bench.runtime.block_on(rig.bench.accounts.change_aurral(rig.session(), request));
    assert!(matches!(admin::read_reply::<admin::MusicApplied>(reply.status, reply.body.bytes()).unwrap(),
        Reply::Refused(admin::Refusal::NotAllowed(admin::Denial::GrantRequired))));
    assert!(rig.owns(account));
    assert_eq!(rig.server.lock().unwrap().writes, 1);
}


#[test]
fn switch_off_commits_with_unrelated_pending_work_and_without_ownership() {
    use nexus_core::nexus::kept::Status;
    let mut rig = Rig::new("aur-off-always", true);
    rig.save_admin();
    let first = rig.add("first", "first@example.test").account;
    let second = rig.add("second", "second@example.test").account;
    let third = rig.add("third", "third@example.test").account;
    rig.bench.runtime.block_on(rig.bench.accounts.desk.ask(move |keeper| {
        keeper.data().connection().execute("UPDATE music_logins SET owner = NULL WHERE account = ?1",
            [third.get() as i64]).unwrap();
    })).unwrap();
    rig.server.lock().unwrap().unavailable = true;
    assert!(rig.switch(first, false).nexus_changed && rig.pending(first));
    assert!(rig.switch(second, false).nexus_changed && rig.pending(second));
    let unproved = rig.switch(third, false);
    assert!(unproved.nexus_changed);
    assert_eq!(unproved.music, Some(MusicProblem::UserChanged));
    for id in [first, second, third] { assert_eq!(rig.status(id), Status::Off); }
}

#[test]
fn abandoned_and_terminal_changes_do_not_lock_the_account_or_other_accounts() {
    use nexus_core::nexus::kept::Status;
    let mut rig = Rig::new("aur-abandon-terminal", true);
    rig.save_admin();
    let first = rig.add("first", "first@example.test").account;
    rig.server.lock().unwrap().unavailable = true;
    assert!(rig.switch(first, false).nexus_changed && rig.pending(first));
    rig.server.lock().unwrap().unavailable = false;
    let other = rig.add("other", "other@example.test");
    assert!(rig.wait_added(&other).is_none() && rig.owns(other.account));
    let abandoned: admin::MusicApplied = rig.change(MusicChange::Abandon(first));
    assert_eq!(abandoned.music, Some(MusicProblem::Abandoned));
    let setting = rig.setting();
    let outcome = setting.pending.0.iter().find(|job| job.account == first).unwrap();
    assert_eq!(outcome.name.as_ref().unwrap().as_str(), "first");
    assert!(!outcome.waiting);
    assert!(rig.switch(first, true).nexus_changed);
    assert_eq!(rig.status(first), Status::On);
    rig.server.lock().unwrap().unavailable = true;
    assert!(rig.switch(other.account, false).nexus_changed && rig.pending(other.account));
    {
        let mut server = rig.server.lock().unwrap();
        server.unavailable = false;
        server.users.retain(|user| user.username != "other");
    }
    let resumed: admin::MusicApplied = rig.change(MusicChange::Resume(other.account));
    assert_eq!(resumed.music, Some(MusicProblem::UserChanged));
    assert!(!rig.pending(other.account));
}

#[test]
fn unchecked_removal_rotates_the_remote_password_and_names_the_retained_user() {
    let mut rig = Rig::new("aur-retire", true);
    rig.save_admin();
    let id = rig.add("retained", "retained@example.test").account;
    let old = rig.pass_mark("retained");
    assert_eq!(rig.remove(id).music, None);
    assert_eq!(rig.status(id), nexus_core::nexus::kept::Status::Deleted);
    assert_ne!(rig.pass_mark("retained"), old);
    let setting = rig.setting();
    let outcome = setting.pending.0.iter().find(|job| job.account == id).unwrap();
    assert!(outcome.retained && !outcome.waiting);
    assert_eq!(outcome.name.as_ref().unwrap().as_str(), "retained");
}

#[test]
fn automatic_cutoffs_retry_at_the_deadline_and_keep_work_after_account_removal() {
    let mut rig = Rig::new("aur-scheduled", true);
    rig.save_admin();
    let off = rig.add("off", "off@example.test").account;
    let removed = rig.add("removed", "removed@example.test").account;
    let off_before = rig.pass_mark("off");
    let removed_before = rig.pass_mark("removed");
    rig.server.lock().unwrap().unavailable = true;
    assert_eq!(rig.switch(off, false).music, Some(MusicProblem::Unreachable));
    assert_eq!(rig.remove(removed).music, Some(MusicProblem::Unreachable));
    assert_eq!(rig.status(removed), nexus_core::nexus::kept::Status::Deleted);
    assert!(rig.pending(removed));
    let bench = &rig.bench;
    let due = bench.runtime.block_on(bench.accounts.desk.ask(move |keeper|
        keeper.aurral().jobs.get(&off.get()).unwrap().due)).unwrap();
    assert_eq!(due, bench::START + 60_000);
    rig.server.lock().unwrap().unavailable = false;
    bench.advance(59_999);
    bench.runtime.block_on(bench.accounts.retry_aurral(false));
    assert_eq!(rig.pass_mark("off"), off_before);
    bench.advance(1);
    bench.runtime.block_on(bench.accounts.retry_aurral(false));
    for _ in 0..100 {
        if !rig.pending(off) && !rig.pending(removed) { break; }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!rig.pending(off) && !rig.pending(removed));
    assert_ne!(rig.pass_mark("off"), off_before);
    assert_ne!(rig.pass_mark("removed"), removed_before);
}

#[test]
fn cutoff_retries_after_one_cold_login_500() {
    let mut rig = Rig::new("aur-cutoff-500", true);
    rig.save_admin();
    let added = rig.add("listener", "listener@example.test");
    assert!(rig.wait_added(&added).is_none() && rig.owns(added.account));
    let id = added.account;
    let before = rig.pass_mark("listener");
    let address = rig.bench.accounts.music.internal.clone();
    rig.bench.restart_music(address);
    rig.server.lock().unwrap().next_failure = Some((Method::POST, "/api/auth/login",
        StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error"));
    assert!(rig.switch(id, false).nexus_changed);
    assert!(rig.job(id).waiting);
    assert_eq!(rig.pass_mark("listener"), before);
    assert_eq!(rig.due(id), bench::START + 60_000);
    rig.bench.advance(60_000);
    rig.retry(false);
    assert!(!rig.job(id).waiting);
    assert_ne!(rig.pass_mark("listener"), before);
}

#[test]
fn retained_user_cutoff_retries_after_one_proxy_404() {
    let mut rig = Rig::new("aur-cutoff-html", true);
    rig.save_admin();
    let added = rig.add("listener", "listener@example.test");
    assert!(rig.wait_added(&added).is_none() && rig.owns(added.account));
    let id = added.account;
    let before = rig.pass_mark("listener");
    rig.server.lock().unwrap().next_failure = Some((Method::PATCH, "/api/users/", StatusCode::NOT_FOUND,
        "<html><title>Proxy 404</title></html>"));
    assert!(rig.remove(id).nexus_changed);
    assert_eq!(rig.status(id), nexus_core::nexus::kept::Status::Deleted);
    assert!(rig.job(id).waiting);
    assert_eq!(rig.pass_mark("listener"), before);
    rig.bench.advance(60_000);
    rig.retry(false);
    assert!(!rig.job(id).waiting);
    assert!(rig.job(id).retained);
    assert_ne!(rig.pass_mark("listener"), before);
}

#[test]
fn cutoff_stops_retrying_on_native_missing_user() {
    let mut rig = Rig::new("aur-cutoff-missing", true);
    rig.save_admin();
    let added = rig.add("listener", "listener@example.test");
    assert!(rig.wait_added(&added).is_none() && rig.owns(added.account));
    let id = added.account;
    rig.server.lock().unwrap().unavailable = true;
    assert!(rig.switch(id, false).nexus_changed && rig.pending(id));
    {
        let mut server = rig.server.lock().unwrap();
        server.unavailable = false;
        server.users.retain(|user| user.admin);
    }
    rig.bench.advance(60_000);
    rig.retry(false);
    let job = rig.job(id);
    assert!(!job.waiting);
    assert_eq!(job.problem, Some(MusicProblem::UserChanged));
}

#[test]
fn cutoff_stays_waiting_and_shows_elapsed_time_at_the_backoff_ceiling() {
    let mut rig = Rig::new("aur-cutoff-ceiling", true);
    rig.save_admin();
    let added = rig.add("listener", "listener@example.test");
    assert!(rig.wait_added(&added).is_none() && rig.owns(added.account));
    let id = added.account;
    rig.server.lock().unwrap().unavailable = true;
    assert!(rig.switch(id, false).nexus_changed);
    let mut minutes = 0;
    for next in [1, 5, 15, 60, 60, 60] {
        let job = rig.job(id);
        assert!(job.waiting && job.cutoff && job.trying_minutes == minutes);
        assert_eq!(rig.due(id), bench::START + (minutes + next) * 60_000);
        rig.bench.advance(next * 60_000);
        minutes += next;
        rig.retry(false);
        rig.staff = bench::signed_in(&rig.bench.sign_in_at_the_page(
            bench::with_password("operator@example.test", &rig.nexus_password), 2));
    }
    let abandoned: admin::MusicApplied = rig.change(MusicChange::Abandon(id));
    assert_eq!(abandoned.music, Some(MusicProblem::Abandoned));
    assert!(!rig.job(id).waiting);
}

#[test]
fn abandon_grant_cannot_cross_cutoff_staging_completion_or_restart() {
    use admin::{Denial, MusicApplied, Refusal};
    for (case, finish, restart, retain) in [
        ("aur-grant-stage", false, false, false),
        ("aur-grant-complete", true, false, false),
        ("aur-grant-restart", false, true, false),
        ("aur-grant-retain", false, false, true),
    ] {
        let mut rig = Rig::new(case, true);
        rig.save_admin();
        let added = rig.add("listener", "listener@example.test");
        assert!(rig.wait_added(&added).is_none() && rig.owns(added.account));
        let id = added.account;
        rig.server.lock().unwrap().reject_verification = true;
        let _: MusicApplied = rig.change(MusicChange::Renew(id));
        assert!(rig.pending(id) && !rig.job(id).cutoff);
        if retain { assert!(rig.switch(id, false).nexus_changed && rig.job(id).cutoff); }
        let (request_id, grant) = rig.grant(Action::Music(MusicChange::Abandon(id)));
        let other = bench::signed_in(&rig.bench.sign_in_at_the_page(
            bench::with_password("operator@example.test", &rig.nexus_password), 3));
        let approver = std::mem::replace(&mut rig.staff, other);
        rig.server.lock().unwrap().reject_verification = !finish;
        if retain { assert!(rig.remove(id).nexus_changed); }
        else { assert!(rig.switch(id, false).nexus_changed); }
        assert_eq!(rig.pending(id), !finish);
        if restart {
            let address = rig.bench.accounts.music.internal.clone();
            rig.bench.restart_music(address);
        }
        rig.staff = approver;
        let request = admin::ChangeMusicAdmin {
            head: bench::head(rig.staff.restore), request_id, grant, change: MusicChange::Abandon(id),
        };
        let answer = rig.bench.runtime.block_on(rig.bench.accounts.change_aurral(rig.session(), request));
        let denial = if finish { Denial::Conflict } else { Denial::GrantRequired };
        assert_eq!(admin::read_reply::<MusicApplied>(answer.status, answer.body.bytes()).unwrap(),
            Reply::Refused(Refusal::NotAllowed(denial)), "{case}");
        assert_eq!(rig.pending(id), !finish);
    }
}

/// Its password never left the server, so there is nobody to cut off: it waits, and is finished.
#[test]
fn switch_off_and_reset_leave_an_unfinished_create_to_be_finished() {
    let mut rig = Rig::new("aur-create-cutoff", true);
    rig.save_admin();
    rig.server.lock().unwrap().reject_verification = true;
    let off = rig.add("switch-listener", "switch-listener@example.test").account;
    let reset = rig.add("reset-listener", "reset-listener@example.test").account;
    assert!(rig.pending(off) && rig.pending(reset));
    let switched = rig.switch(off, false);
    assert!(switched.nexus_changed && switched.music.is_none());
    assert_eq!(rig.status(off), nexus_core::nexus::kept::Status::Off);
    let result = rig.reset(reset);
    assert!(matches!(result.code, CodeDelivery::Issued(_)) && result.music.is_none());
    for (id, name) in [(off, "switch-listener"), (reset, "reset-listener")] {
        let job = rig.job(id);
        assert!(job.waiting && !job.cutoff);
        assert_eq!(job.name.unwrap().as_str(), name);
    }
    assert!(rig.switch(off, true).nexus_changed, "nor does it keep the account off");
    rig.server.lock().unwrap().reject_verification = false;
    for id in [off, reset] {
        let resumed: admin::MusicApplied = rig.change(MusicChange::Resume(id));
        assert!(resumed.music.is_none() && rig.owns(id));
    }
    assert_eq!(rig.server.lock().unwrap().writes, 2, "each made once");
}

/// Made in Aurral, or perhaps made, and never anybody's: whichever way the account is removed,
/// no user is left there; and one of that name that is somebody else's is.
#[test]
fn removing_an_account_takes_its_half_made_user_with_it() {
    for (case, lost_reply, with_aurral) in [("known", false, true), ("lost", true, true), ("known-kept", false, false), ("lost-kept", true, false)] {
        let mut rig = Rig::new(&format!("aur-half-{case}"), true);
        rig.save_admin();
        if lost_reply { rig.server.lock().unwrap().drop_create_reply = true; } else { rig.server.lock().unwrap().reject_verification = true; }
        let id = rig.add("half", "half@example.test").account;
        assert!(rig.pending(id));
        let there = |rig: &Rig| rig.server.lock().unwrap().users.iter().any(|user| user.username == "half");
        assert!(there(&rig), "{case}");
        // Aurral does not answer at the time: it is done when it does.
        rig.server.lock().unwrap().unavailable = true;
        let removed: admin::MusicApplied = if with_aurral { rig.change(MusicChange::Remove(id)) } else { rig.remove(id) };
        assert!(removed.nexus_changed, "{case}");
        assert_eq!(rig.status(id), nexus_core::nexus::kept::Status::Deleted);
        rig.server.lock().unwrap().unavailable = false;
        rig.retry(true);
        assert!(!there(&rig) && !rig.pending(id), "{case}");
    }
    let mut rig = Rig::new("aur-half-never", true);
    rig.save_admin();
    rig.server.lock().unwrap().unavailable = true;
    let id = rig.add("already-there", "half@example.test").account;
    assert!(rig.pending(id));
    rig.server.lock().unwrap().unavailable = false;
    let removed: admin::MusicApplied = rig.change(MusicChange::Remove(id));
    assert!(removed.nexus_changed && removed.music.is_none() && !rig.pending(id));
    assert!(rig.server.lock().unwrap().users.iter().any(|user| user.username == "already-there"), "never made by us, and left");
}

#[test]
fn cutoff_survives_a_changed_address_and_resumes_after_it_is_restored() {
    let mut rig = Rig::new("aur-cutoff-address", true);
    rig.save_admin();
    let added = rig.add("listener", "listener@example.test");
    assert!(rig.wait_added(&added).is_none() && rig.owns(added.account));
    let id = added.account;
    let before = rig.pass_mark("listener");
    rig.server.lock().unwrap().unavailable = true;
    assert!(rig.switch(id, false).nexus_changed && rig.pending(id));
    rig.server.lock().unwrap().unavailable = false;
    let original = rig.bench.accounts.music.internal.clone();
    rig.bench.restart_music(format!("{original}/"));
    rig.retry(true);
    let row = rig.job(id);
    assert!(row.waiting && row.cutoff);
    assert_eq!(row.problem, Some(MusicProblem::AddressChanged));
    let resumed: admin::MusicApplied = rig.change(MusicChange::Resume(id));
    assert_eq!(resumed.music, Some(MusicProblem::AddressChanged));
    assert_eq!(rig.pass_mark("listener"), before);
    assert!(rig.pending(id));
    rig.bench.restart_music(original);
    rig.retry(true);
    assert!(!rig.job(id).waiting);
    assert_ne!(rig.pass_mark("listener"), before);
}

#[test]
fn manual_renewal_withholds_the_old_login_until_the_new_password_is_saved() {
    let mut rig = Rig::new("aur-withhold", true);
    rig.save_admin();
    let id = rig.add("renew", "renew@example.test").account;
    rig.server.lock().unwrap().reject_verification = true;
    let reply: admin::MusicApplied = rig.change(MusicChange::Renew(id));
    assert_eq!(reply.music, Some(MusicProblem::Uncertain));
    assert!(rig.pending(id));
    let recovery = rig.bench.runtime.block_on(rig.bench.accounts.desk.ask(move |keeper|
        keeper.load(id.get()).unwrap().state().music_recovery)).unwrap();
    assert_eq!(recovery, Some(nexus_core::nexus::kept::MusicRecovery::RotateManaged));
    rig.server.lock().unwrap().reject_verification = false;
    rig.bench.runtime.block_on(rig.bench.accounts.retry_aurral(true));
    assert!(rig.pending(id), "startup must leave manual renewal to the administrator");
    let done: admin::MusicApplied = rig.change(MusicChange::Resume(id));
    assert_eq!(done.music, None);
    assert!(!rig.pending(id));
}

/// The page offers a new password only where one can be given: while this server can prove the
/// Aurral user its own. With the store kept apart lost, or at another address, it is typed again.
#[test]
fn a_made_user_this_server_can_no_longer_prove_is_typed_again_and_not_renewed() {
    use super::music::{MusicState, music_state};
    let mut rig = Rig::new("aur-unproved", true);
    rig.save_admin();
    // No sign-in is handed to anybody before the address people use is set.
    let public = account::MusicAddress::new("https://music.example.test").unwrap();
    let (request_id, grant) = rig.grant(Action::SetMusicServer(public.clone()));
    let request = account::GrantedChange { head: bench::head(rig.staff.restore), request_id, change: admin::MusicServerAddress { public }, grant };
    assert_eq!(rig.bench.runtime.block_on(rig.bench.accounts.set_music_server(rig.session(), request)).status, 200);
    let id = rig.add("listener", "listener@example.test").account;
    let internal = rig.bench.accounts.music.internal.clone();
    let states = |rig: &Rig, damage: &'static str| {
        let internal = internal.clone();
        rig.bench.runtime.block_on(rig.bench.accounts.desk.ask(move |keeper| {
            keeper.data().connection().execute_batch(damage).unwrap();
            let state = keeper.load(id.get()).unwrap().state().clone();
            [music_state(keeper, id.get(), &state, &internal), music_state(keeper, id.get(), &state, "http://another.example.test")]
        })).unwrap()
    };
    assert_eq!(states(&rig, ""), [MusicState::Managed, MusicState::TypeAgain]);
    // Only the password can't be opened: a new one is offered, and can be given.
    assert_eq!(states(&rig, "UPDATE music_logins SET sealed = zeroblob(length(sealed))")[0], MusicState::ManagedUnavailable);
    let renewed: admin::MusicApplied = rig.change(MusicChange::Renew(id));
    assert_eq!(renewed.music, None);
    assert_eq!(states(&rig, "")[0], MusicState::Managed);
    // Neither opens, as when the key went with the store: a new one would be refused.
    assert_eq!(states(&rig, "UPDATE music_logins SET sealed = zeroblob(length(sealed)), owner = zeroblob(32)")[0], MusicState::TypeAgain);
    let refused: admin::MusicApplied = rig.change(MusicChange::Renew(id));
    assert_eq!(refused.music, Some(MusicProblem::UserChanged));
}

#[test]
fn admin_password_reset_renews_managed_aurral_and_issues_a_nexus_code() {
    let mut rig = Rig::new("aur-admin-reset", true);
    rig.save_admin();
    let id = rig.add("reset", "reset@example.test").account;
    let old = rig.pass_mark("reset");
    let (request_id, grant) = rig.grant(Action::ResetPassword(id));
    let request = admin::ResetPassword { request_id, grant, head: bench::head(rig.staff.restore),
        change: admin::AccountTarget { account: id } };
    let reply: admin::MusicPasswordReset = decode(rig.bench.runtime.block_on(
        rig.bench.accounts.reset_admin_password(rig.session(), request)));
    assert!(matches!(reply.code, CodeDelivery::Issued(_)));
    assert_eq!(reply.music, None);
    assert_ne!(rig.pass_mark("reset"), old);
}

/// Five slow calls make the user, and the page returns before the last is answered. The rig as it is
/// then, with the account; `finish` lets the last one be answered.
fn a_create_the_page_does_not_wait_for(name: &str, install: &str) -> (Rig, AccountId, Arc<tokio::sync::Notify>, impl FnOnce(Rig) + use<>) {
    // Keep the real two-second request and seven-second page deadlines. As in
    // the music login deadline test, a blocking task prevents auto-advance
    // during loopback I/O and disk writes. Only the stand-in moves this clock.
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let mut rig = Rig::with_timeout(name, true, Duration::from_secs(2), Some(runtime));
    let (release, hold) = std::sync::mpsc::channel::<()>();
    let clock = rig.bench.runtime.spawn_blocking(move || hold.recv_timeout(Duration::from_secs(30)));
    rig.bench.runtime.block_on(async { tokio::time::pause(); });
    rig.save_admin();
    let install = install.to_owned();
    rig.bench.runtime.block_on(rig.bench.accounts.desk.ask(move |keeper| keeper.data().connection().execute_batch(&install).unwrap())).unwrap();
    rig.bench.runtime.block_on(async { rig.bench.accounts.music.managed.lock().await.signed_in = None; });
    let finish = Arc::new(tokio::sync::Notify::new());
    rig.server.lock().unwrap().slow_create = Some(finish.clone());
    let started = rig.bench.runtime.block_on(async { tokio::time::Instant::now() });
    let reply = rig.add("slow", "slow@example.test");
    assert_eq!(reply.music, Some(MusicProblem::StillFinishing));
    assert!(matches!(reply.code, CodeDelivery::Issued(_)));
    assert_eq!(rig.bench.runtime.block_on(async { started.elapsed() }), Duration::from_millis(5 * 1_500));
    assert!(rig.pending(reply.account));
    assert!(!rig.owns(reply.account));
    assert_eq!(rig.job(reply.account).problem, None);
    (rig, reply.account, finish, move |rig: Rig| {
        release.send(()).unwrap();
        rig.bench.runtime.block_on(clock).unwrap().unwrap();
    })
}

#[test]
fn five_slow_cold_create_calls_finish_after_the_page_returns_still_finishing() {
    let (rig, account, finish, end) = a_create_the_page_does_not_wait_for("aur-slow-cold-add", "");
    finish.notify_one();
    let deadline = Instant::now() + Duration::from_secs(20);
    while rig.pending(account) {
        assert_eq!(rig.job(account).problem, None);
        assert!(Instant::now() < deadline, "cold create did not finish after verification");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!rig.pending(account));
    assert_eq!(rig.job(account).problem, None);
    assert!(rig.owns(account));
    assert_eq!(rig.server.lock().unwrap().writes, 1);
    end(rig);
}

/// What a person meets when it takes longer than the page waits **and then fails**: "still
/// finishing" at first, and the job says that it couldn't be saved as soon as it is so.
#[test]
fn a_slow_create_that_cannot_be_saved_says_so_after_the_page_returned_still_finishing() {
    let (rig, account, finish, end) = a_create_the_page_does_not_wait_for("aur-slow-save-failed",
        "CREATE TRIGGER reject_music BEFORE INSERT ON music_logins BEGIN SELECT RAISE(ABORT, 'test cut'); END;");
    finish.notify_one();
    let deadline = Instant::now() + Duration::from_secs(20);
    while rig.job(account).problem.is_none() {
        assert!(Instant::now() < deadline, "nobody is told that the sign-in was not saved");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(rig.job(account).problem, Some(MusicProblem::SaveFailed));
    assert!(rig.pending(account) && !rig.owns(account));
    end(rig);
}

#[test]
fn removing_an_account_with_or_without_aurral_evicts_its_lookback_cache_immediately() {
    use nexus_core::nexus::events::lookback::{self, CountRule, Query};
    let mut rig = Rig::new("aur-evict-lookback", true);
    rig.save_admin();
    let kept = rig.add("evict-kept", "evict-kept@example.test");
    let removed = rig.add("evict-removed", "evict-removed@example.test");
    let CodeDelivery::Issued(kept_code) = kept.code else { panic!("no code for kept") };
    let CodeDelivery::Issued(removed_code) = removed.code else { panic!("no code for removed") };
    let kept_user = bench::signed_in(&rig.bench.sign_in(bench::with_code(&kept_code, &rig.nexus_password), 3));
    let removed_user = bench::signed_in(&rig.bench.sign_in(bench::with_code(&removed_code, &rig.nexus_password), 4));

    let app = crate::events::router(
        Router::new(),
        rig.bench.accounts.clone(),
        None,
        crate::settings::DATA_BUDGET_DEFAULT,
        crate::settings::DATA_BUDGET_DEFAULT,
        None,
    );
    let query = Query {
        from_date: None,
        through_date: None,
        rule: CountRule::AllStarts,
        fallback_offset_min: 600,
    };
    for user in [&kept_user, &removed_user] {
        let body = lookback::write_request(bench::head(user.restore), query).unwrap();
        let auth = user.session.authorization();
        let req = axum::http::Request::builder()
            .method("POST")
            .uri(lookback::PATH)
            .header("authorization", auth.as_str())
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.bytes().to_vec()))
            .unwrap();
        let resp = rig.bench.runtime.block_on(app.clone().oneshot(req)).unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }
    assert_eq!(rig.bench.accounts.admission.lookback_cached_for(kept.account.get()), 1);
    assert_eq!(rig.bench.accounts.admission.lookback_cached_for(removed.account.get()), 1);

    // Path 3: delete_without_aurral evicts kept immediately without touching removed.
    let (request_id, grant) = rig.grant(Action::DeleteAccount(kept.account));
    let request = admin::DeleteAccount {
        request_id,
        grant,
        head: bench::head(rig.staff.restore),
        change: admin::DeleteTarget { account: kept.account },
    };
    let _: admin::Applied = decode(rig.bench.runtime.block_on(
        rig.bench.accounts.delete_without_aurral(rig.session(), request),
    ));
    assert_eq!(rig.bench.accounts.admission.lookback_cached_for(kept.account.get()), 0);
    assert_eq!(rig.bench.accounts.admission.lookback_cached_for(removed.account.get()), 1);

    // Path 4: MusicChange::Remove (remove account with its music login) must also evict immediately.
    let reply: admin::MusicApplied = rig.change(MusicChange::Remove(removed.account));
    assert_eq!(reply.music, None);
    assert_eq!(
        rig.bench.accounts.admission.lookback_cached_for(removed.account.get()),
        0,
        "MusicChange::Remove must evict the removed account's cached look-back answers at once"
    );
}

#[test]
fn held_history_erase_evicts_lookback_cache_immediately() {
    use nexus_core::nexus::account::{
        DeleteListeningData, DeleteListeningDataTarget, GrantChange, GrantIssued, GrantRequest,
        Password, Reply as AccountReply,
    };
    use nexus_core::nexus::events::{
        self, Batch, Began, EventId, Kind, PlayedFrom, Record, Sound,
        held::{self, Answer as HeldAnswer},
        lookback::{self, CountRule, Query},
    };
    let password = "a good password for held cache eviction";
    let (mut bench, made) = Bench::new("held-evict-lookback", &[("held@example.test", true)]);
    let user = bench::signed_in(&bench.sign_in(bench::with_code(&made[0].code, password), 1));
    let app = crate::events::router(
        Router::new(),
        bench.accounts.clone(),
        None,
        crate::settings::DATA_BUDGET_DEFAULT,
        crate::settings::DATA_BUDGET_DEFAULT,
        None,
    );
    fn post_events(
        rt: &tokio::runtime::Runtime,
        app: &Router,
        session: &Session,
        path: &str,
        bytes: Vec<u8>,
    ) -> (u16, Vec<u8>) {
        let auth = session.authorization();
        let req = axum::http::Request::builder()
            .method("POST")
            .uri(path)
            .header("authorization", auth.as_str())
            .header("content-type", "application/json")
            .body(axum::body::Body::from(bytes))
            .unwrap();
        rt.block_on(async {
            let resp = app.clone().oneshot(req).await.unwrap();
            let status = resp.status().as_u16();
            let body = axum::body::to_bytes(resp.into_body(), 1024 * 1024).await.unwrap().to_vec();
            (status, body)
        })
    }

    // 1. Record one play and take a nightly copy before deleting history.
    let play = Record::new(
        EventId::from_bytes([9; 16]),
        bench::START + 1_000,
        Kind::Start {
            song_id: "s-held".into(),
            title: "Held Song".into(),
            artist: "Held Artist".into(),
            album: "Held Album".into(),
            genres: Vec::new(),
            from: PlayedFrom::Queue,
            began: Began::PressedHere,
            sound: Sound::Streamed,
            position_ms: 0,
        },
    )
    .unwrap()
    .place(1)
    .unwrap();
    let batch = Batch::prefix(bench::head(user.restore), 0, &[play], events::BATCH_BYTES).unwrap();
    let (st, _) = post_events(&bench.runtime, &app, &user.session, events::SEND_PATH, batch.write().unwrap().bytes().to_vec());
    assert_eq!(st, 200);
    let copy = crate::store::copies::nightly(&bench.root().join("data"), bench::START + 5_000).unwrap();

    // 2. Delete listening history (moves apart's life forward).
    let req_id = RequestId::new(1).unwrap();
    let grant_ask = account::encode(&GrantRequest {
        head: bench::head(user.restore),
        change: GrantChange::DeleteListeningData {
            account: user.person.id,
            target_revision: user.person.revision,
            request_id: req_id,
        },
        password: Password::presented(password).unwrap(),
    })
    .unwrap();
    let (st, body) = post_events(&bench.runtime, &app, &user.session, account::GRANT, grant_ask.bytes().to_vec());
    let AccountReply::Done { result: GrantIssued { grant }, .. } =
        account::read_reply::<GrantIssued>(st, &body).unwrap()
    else {
        panic!("grant failed: status {st}");
    };
    let del_ask = account::encode(&DeleteListeningData {
        head: bench::head(user.restore),
        request_id: req_id,
        change: DeleteListeningDataTarget {
            account: user.person.id,
            target_revision: user.person.revision,
        },
        grant,
    })
    .unwrap();
    let (st, _) = post_events(&bench.runtime, &app, &user.session, account::DELETE_LISTENING_DATA, del_ask.bytes().to_vec());
    assert_eq!(st, 200);

    // 3. Populate a real look-back cache entry on this Admission before putting the copy back.
    let q = Query { from_date: None, through_date: None, rule: CountRule::AllStarts, fallback_offset_min: 600 };
    let lb_ask = lookback::write_request(bench::head(user.restore), q).unwrap();
    let (st, _) = post_events(&bench.runtime, &app, &user.session, lookback::PATH, lb_ask.bytes().to_vec());
    assert_eq!(st, 200);
    assert_eq!(bench.accounts.admission.lookback_cached_for(made[0].number), 1);

    // 4. Close Desk (releasing the NEXUS_STATE lock), put the older copy back, and reopen Desk
    //    on the SAME Admission (history is now Held, and the cached entry from step 3 is still in Admission).
    drop(app);
    bench.put_back_and_reopen(&copy.path, bench::START + 180_000);
    assert_eq!(bench.accounts.admission.lookback_cached_for(made[0].number), 1);

    // 5. Sign in and answer DeleteAgain on POST /nexus/api/events/held -> MUST evict cache immediately!
    let user2 = bench::signed_in(&bench.sign_in(bench::with_password(made[0].email, password), 1));
    let app2 = crate::events::router(
        Router::new(),
        bench.accounts.clone(),
        None,
        crate::settings::DATA_BUDGET_DEFAULT,
        crate::settings::DATA_BUDGET_DEFAULT,
        None,
    );
    let erase_ask = account::encode(&held::Request {
        head: bench::head(user2.restore),
        answer: Some(HeldAnswer::DeleteAgain {
            request_id: RequestId::new(7).unwrap(),
            password: Password::presented(password).unwrap(),
        }),
    })
    .unwrap();
    let (st, _) = post_events(&bench.runtime, &app2, &user2.session, held::PATH, erase_ask.bytes().to_vec());
    assert_eq!(st, 200);
    assert_eq!(
        bench.accounts.admission.lookback_cached_for(made[0].number),
        0,
        "held::erase must evict the account's cached look-back answers at once"
    );
}
