//! Experiment X2 (design 21), slice S3's tests: the data and the store kept apart, put back,
//! lost, cut off and filled up. Real files in temporary folders, real SQLite, and real
//! processes: each kill is a child process stopped (`abort`: nothing is flushed and nothing
//! unwinds) at one of the points between two durable steps, found by counting them in a run
//! that is not stopped. Sign-ins are C3r's own: a receipt from a checked fingerprint (here a
//! made-up one standing for Argon2id's output). Made-up names only.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use nexus_core::nexus::account::{AccountId, CODE_LIFETIME_MS, DeviceId, DeviceSecret, GrantSecret, RequestId, SECRET_BYTES, SESSION_IDLE_MS as SESSION_MS};
use nexus_core::nexus::kept::{SessionKind, Access, Account, AdminAction, AdminTarget, Bearer, Denied, FreshSession, Fingerprint, GrantIntent, GrantUse, LeaveFor, SessionTarget, Status, Turn};
use nexus_core::nexus::proto::BackendId;
use nexus_music_server::identity;
use nexus_music_server::store::data::{self, Change, Data, Migration};
use nexus_music_server::store::keeper::{self, Failed, Keeper, Started};
use nexus_core::nexus::compare;
use nexus_music_server::store::{apart, copies, crash};

#[path = "x2/sharing.rs"]
mod sharing;

/// A made-up time, in milliseconds.
const T0: u64 = 1_800_000_000_000;
const MINUTE: u64 = 60_000;

/// The admin, and two people.
const ROOT: u64 = 1;
const ALICE: u64 = 2;
const BOB: u64 = 3;

struct Root {
    path: PathBuf,
}

impl Root {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("nexus-x2-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("data")).unwrap();
        fs::create_dir_all(path.join("state")).unwrap();
        Root { path }
    }

    fn at(path: PathBuf) -> Self {
        Root { path }
    }

    fn data(&self) -> PathBuf {
        self.path.join("data")
    }

    fn state(&self) -> PathBuf {
        self.path.join("state")
    }

    /// A copy of both folders, as files, under another name.
    fn copied(&self, name: &str) -> Root {
        let other = Root::new(name);
        copy_folder(&self.data(), &other.data());
        copy_folder(&self.state(), &other.state());
        if let Ok(ids) = fs::read(self.path.join("ids")) {
            fs::write(other.path.join("ids"), ids).unwrap();
        }
        other
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        if std::env::var_os("X2_CHILD").is_none() {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn copy_folder(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            copy_folder(&entry.path(), &to.join(entry.file_name()));
        } else {
            fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
        }
    }
}

fn fp(n: u8) -> Fingerprint {
    Fingerprint::of(&[n; SECRET_BYTES])
}

fn email(account: u64) -> &'static str {
    match account {
        ROOT => "root@example.org",
        ALICE => "alice@example.org",
        _ => "bob@example.org",
    }
}

/// A password as the data keeps it: its "Argon2id output" is `fp(n)`'s bytes.
fn password(n: u8) -> data::Password {
    data::Password { hash: *fp(n).as_bytes(), salt: [n; 16], memory: 19 * 1024, passes: 2, lanes: 1 }
}

/// `run`, again while it is refused only because a folder is in use. (In this test program,
/// a child forked by another test holds the lock file of a folder this thread has just let
/// go of until that child's program begins; the backend itself starts no child.)
fn unlocked<T>(mut run: impl FnMut() -> Result<T, keeper::Refused>) -> Result<T, keeper::Refused> {
    for _ in 0..100 {
        match run() {
            Err(why) if why.0.contains("is in use") => std::thread::sleep(std::time::Duration::from_millis(20)),
            other => return other,
        }
    }
    run()
}

fn open(root: &Root, now: u64) -> (Keeper, Started) {
    match unlocked(|| Keeper::open(&root.state(), &root.data(), now)) {
        Ok(opened) => opened,
        Err(why) => panic!("refused: {why}"),
    }
}

fn opened(root: &Root, now: u64) -> Keeper {
    open(root, now).0
}

/// One decision on an account, kept (whatever it answered) before its answer.
fn decide<T>(keeper: &mut Keeper, account: u64, now: u64, extra: &[Change<'_>], action: impl FnOnce(Turn<'_>) -> Result<T, Denied>) -> Result<Result<T, Denied>, Failed> {
    let mut loaded = keeper.load(account)?;
    let (restore, clock) = (keeper.restore(), keeper.clock(now));
    loaded.request(restore, clock, action).apply(|effects| keeper.persist(effects, extra, now))
}

/// The one grant secret these tests hand out (8.8): only its fingerprint is kept.
static GRANT: std::sync::LazyLock<GrantSecret> = std::sync::LazyLock::new(|| GrantSecret::from_bytes([77; SECRET_BYTES]));

fn dev(device: u64) -> DeviceId {
    DeviceId::new(device).unwrap_or(DeviceId::new(u64::MAX).unwrap())
}

/// The one request number these tests' grants are asked and used under (8.8, 12.2).
fn request() -> RequestId {
    RequestId::new(9).unwrap()
}

fn bearer(device: u64, session: &Fingerprint) -> Bearer<'_> {
    Bearer { device: dev(device), hash: session, grant: Some(GrantUse { request_id: request(), secret: &GRANT }) }
}

fn secret(n: u8) -> DeviceSecret {
    DeviceSecret::from_bytes([n; SECRET_BYTES])
}

fn fresh(keeper: &mut Keeper, session: u8) -> FreshSession {
    FreshSession { id: keeper.fresh_session().unwrap(), hash: fp(session), sign_out: fp(session.wrapping_add(100)) }
}

/// The session `device` of `account` has now, as the data and the store have it.
fn session_of(keeper: &mut Keeper, account: u64, device: u64) -> SessionTarget {
    let rows = keeper.load(account).unwrap().rows();
    let session = rows.devices.get(&dev(device)).and_then(|row| row.session.as_ref()).map(|session| session.id);
    SessionTarget { device: dev(device), session: session.unwrap_or(nexus_core::nexus::account::SessionId::new(u64::MAX).unwrap()) }
}

/// The account as the admin names it: its number and its revision now.
fn target(keeper: &mut Keeper, account: u64) -> AdminTarget {
    keeper.load(account).map(|loaded| loaded.state().admin_target()).unwrap_or(AdminTarget::Account { id: AccountId::new(account).unwrap(), revision: 0 })
}

fn failed(why: Denied) -> Failed {
    Failed(format!("{why:?}"))
}

/// The admin signs in from the admin's page (core-fu3: what an admin does needs the page's
/// session); everyone else from an app.
fn kind_of(account: u64) -> SessionKind {
    if account == ROOT { SessionKind::AdminPage } else { SessionKind::App }
}

/// A device signs in with a password: C3r's check, its receipt, and the sign-in. Its id.
fn sign_in(keeper: &mut Keeper, account: u64, secret: u8, pass: u8, session: u8, now: u64) -> Result<u64, Failed> {
    let vacant = keeper.vacant_device();
    // The verifier the data keeps, as S8 reads it: none, and nothing can sign in.
    let kept = keeper.data().password(account).map_err(|_| Failed("unreadable".into()))?.ok_or_else(|| Failed("no password".into()))?;
    let expected = Fingerprint::from_bytes(kept.hash);
    let check = decide(keeper, account, now, &[], |turn| turn.check_sign_in(&self::secret(secret), dev(vacant), expected))?.map_err(failed)?;
    let receipt = check.check(fp(pass), keeper.clock(now)).map_err(failed)?;
    let fresh = fresh(keeper, session);
    let signed = decide(keeper, account, now, &[], |turn| turn.sign_in_as(kind_of(account), receipt, fresh, None))?.map_err(failed)?;
    Ok(signed.device.get())
}

/// The fingerprint of a one-time code as the data keeps it, found as S8 finds it: by the
/// code typed, among the account's codes. None if the data has no such code (finding 11).
fn stored_code(keeper: &Keeper, account: u64, code: u8) -> Option<Fingerprint> {
    let typed = [code; SECRET_BYTES];
    let found: Option<Vec<u8>> = keeper
        .data()
        .connection()
        .query_row("SELECT code FROM codes WHERE account = ?1 AND code = ?2", rusqlite::params![account as i64, typed.as_slice()], |row| row.get(0))
        .ok();
    found.map(|bytes| Fingerprint::from_bytes(bytes.try_into().unwrap()))
}

/// A new account's person redeems the code they were given with the password they choose,
/// in one step (8.5), and is signed in by it.
fn first_password(keeper: &mut Keeper, account: u64, secret: u8, code: u8, pass: u8, session: u8, now: u64) -> Result<u64, Failed> {
    let vacant = keeper.vacant_device();
    let code_fp = stored_code(keeper, account, code).ok_or_else(|| Failed("no such code in the data".into()))?;
    let live = keeper.load(account)?.state().code.map_or(0, |code| code.number);
    let check = decide(keeper, account, now, &[], |turn| turn.check_code(&self::secret(secret), dev(vacant), live, code_fp.clone()))?.map_err(failed)?;
    let receipt = check.check(code_fp, keeper.clock(now)).map_err(failed)?;
    let chosen = password(pass);
    let fresh = fresh(keeper, session);
    let signed = decide(keeper, account, now, &[Change::Password { account, password: Some(&chosen) }], |turn| turn.redeem_code_as(kind_of(account), receipt, fp(pass), fresh, None))?.map_err(failed)?;
    Ok(signed.device.get())
}

/// Leave for one thing (8.8), on a session, by its password typed again.
fn leave(keeper: &mut Keeper, account: u64, device: u64, session: u8, pass: u8, purpose: LeaveFor, now: u64) -> Result<(), Failed> {
    let held = fp(session);
    let check = decide(keeper, account, now, &[], |turn| turn.check_leave(bearer(device, &held), GrantIntent { request_id: request(), change: purpose }, fp(pass)))?.map_err(failed)?;
    let receipt = check.check(fp(pass), keeper.clock(now)).map_err(failed)?;
    decide(keeper, account, now, &[], |turn| turn.grant_leave(receipt, &GRANT))?.map_err(failed)
}

fn admin_leave(keeper: &mut Keeper, action: AdminAction, account: u64) -> LeaveFor {
    LeaveFor::Admin { action, target: target(keeper, account) }
}

/// The admin does `action` to `target`, under leave already granted for it.
fn administer(keeper: &mut Keeper, ids: &Ids, action: AdminAction, target_number: u64, extra: &[Change<'_>], now: u64) -> Result<(), Failed> {
    let named = target(keeper, target_number);
    let mut other = keeper.load(target_number)?;
    let held = fp(30);
    let (restore, clock) = (keeper.restore(), keeper.clock(now));
    let mut root = keeper.load(ROOT)?;
    root.request(restore, clock, |turn| turn.administer(bearer(ids.root, &held), action, named, Some(&mut other)))
        .apply(|effects| keeper.persist(effects, extra, now))?
        .map_err(failed)
}

/// The devices the world made, written beside it for the child processes.
#[derive(Debug, Clone, Copy)]
struct Ids {
    root: u64,
    a1: u64,
    a2: u64,
    b1: u64,
}

impl Ids {
    fn of(root: &Root) -> Ids {
        let text = fs::read_to_string(root.path.join("ids")).unwrap_or_default();
        let n: Vec<u64> = text.split(' ').filter_map(|word| word.trim().parse().ok()).collect();
        match n.as_slice() {
            [root, a1, a2, b1] => Ids { root: *root, a1: *a1, a2: *a2, b1: *b1 },
            _ => Ids { root: 0, a1: 0, a2: 0, b1: 0 },
        }
    }

    /// Every (account, device, session) of the world, and the ones scenarios add.
    fn sessions(&self) -> [(u64, u64, u8); 6] {
        [(ROOT, self.root, 30), (ALICE, self.a1, 1), (ALICE, self.a2, 3), (ALICE, self.a2, 7), (BOB, self.b1, 5), (BOB, self.b1, 9)]
    }
}

/// The admin (its device, session 30); Alice's PC (1) and phone (3); Bob's PC (5). Each
/// account made by the admin's command with a code, its password chosen with it.
fn world(root: &Root) -> Ids {
    let mut keeper = opened(root, T0);
    keeper.mark_set_up(T0).unwrap();
    let until = T0 + 7 * 24 * 60 * MINUTE;
    for (number, admin, code) in [(ROOT, true, 41u8), (ALICE, false, 42), (BOB, false, 43)] {
        assert_eq!(keeper.make_account(email(number), "A made-up name", admin, Some((&[code; 32], until)), T0).unwrap(), number);
    }
    let r = first_password(&mut keeper, ROOT, 31, 41, 32, 30, T0).unwrap();
    let a1 = first_password(&mut keeper, ALICE, 11, 42, 12, 1, T0).unwrap();
    let a2 = sign_in(&mut keeper, ALICE, 13, 12, 3, T0).unwrap();
    let b1 = first_password(&mut keeper, BOB, 21, 43, 22, 5, T0).unwrap();
    fs::write(root.path.join("ids"), format!("{r} {a1} {a2} {b1}")).unwrap();
    let ids = Ids { root: r, a1, a2, b1 };
    assert_eq!(readers(&mut keeper, &ids, T0 + 1), [30, 1, 3, 5]);
    keeper.close();
    ids
}

/// Whether `session` may read on `device` of `account`, as C3r decides from both stores.
fn reads(keeper: &mut Keeper, account: u64, device: u64, session: u8, now: u64) -> bool {
    let Ok(mut loaded) = keeper.load(account) else { return false };
    let held = fp(session);
    let (restore, clock) = (keeper.restore(), keeper.clock(now));
    matches!(loaded.request(restore, clock, |turn| turn.arrive(bearer(device, &held), Access::Read).map(|_| ())).apply(|_| Ok::<_, ()>(())), Ok(Ok(())))
}

/// Whether a grant is still kept on `device`'s session: in the data, and in the store kept
/// apart (the re-review's 11: a spent grant is removed from both).
fn grant_kept(keeper: &Keeper, root: &Root, account: u64, device: u64) -> (bool, bool) {
    let in_data: i64 = keeper.data().connection().query_row("SELECT count(*) FROM sessions WHERE device = ?1 AND leave_for IS NOT NULL", [device as i64], |row| row.get(0)).unwrap();
    let in_store = store_of(root).accounts[&account].apart.devices.get(&dev(device)).and_then(|record| record.permit.as_ref()).is_some_and(|permit| permit.leave.is_some());
    (in_data > 0, in_store)
}

/// When the data says a device was last heard from.
fn last_heard(keeper: &Keeper, device: u64) -> Option<u64> {
    keeper.data().connection().query_row("SELECT last_heard FROM devices WHERE id = ?1", [device as i64], |row| row.get::<_, Option<i64>>(0)).unwrap().map(|at| at as u64)
}

fn readers(keeper: &mut Keeper, ids: &Ids, now: u64) -> Vec<u8> {
    ids.sessions().into_iter().filter(|&(account, device, session)| reads(keeper, account, device, session, now)).map(|(_, _, session)| session).collect()
}

fn state(keeper: &mut Keeper, account: u64) -> Option<nexus_core::nexus::kept::AccountState> {
    keeper.load(account).ok().map(|loaded: Account| loaded.state().clone())
}

/// Opens, and then opens again: the second start must find the two the same age.
fn settled(root: &Root, now: u64) -> (Keeper, Started) {
    let (keeper, started) = open(root, now);
    keeper.close();
    if std::env::var_os("X2_DEBUG").is_some() {
        let keeper = opened(root, now);
        let names = keeper.data().names().unwrap();
        let view = keeper.data().view().unwrap();
        let store = match apart::read(&root.state()) { apart::Reading::Found(store) => store, _ => panic!() };
        let sv = store.view(&names);
        eprintln!("mark {} changes {} restore {} {}", sv.mark, view.changes, sv.restore, view.restore);
        for (n, a) in &sv.accounts {
            match view.accounts.get(n) {
                None => eprintln!("{n}: store only, {:?}", a.account.status),
                Some(r) => {
                    // By number, and which of its parts differ: never the states themselves,
                    // which hold the account's email (finding 12).
                    if r.account != a.account {
                        let (s, d) = (&a.account, &r.account);
                        let differ: Vec<&str> = [
                            ("life", s.life != d.life),
                            ("status", s.status != d.status),
                            ("passwords", s.password_changes != d.password_changes),
                            ("reset", s.password_reset_required != d.password_reset_required),
                            ("code", s.code != d.code),
                            ("admin", s.admin != d.admin),
                            ("music", s.music_login != d.music_login || s.music_recovery != d.music_recovery),
                            ("revision", s.revision != d.revision),
                        ]
                        .into_iter()
                        .filter_map(|(name, differs)| differs.then_some(name))
                        .collect();
                        eprintln!("{n}: state differs in {differ:?}");
                    }
                    eprintln!("{n}: devices store {:?} data {:?}", a.devices.keys().collect::<Vec<_>>(), r.devices.keys().collect::<Vec<_>>());
                }
            }
        }
        keeper.close();
    }
    let (keeper, again) = open(root, now);
    assert_eq!(again, Started::Ready, "the stores were not brought together by the first start ({started:?})");
    (keeper, started)
}

// ---- The child: one scenario, stopped or failed at the n-th point ----

static POINTS: AtomicUsize = AtomicUsize::new(0);
/// Points are counted only while this is set: a scenario may make its world first, uncut.
static ARMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Runs in a child process only (`X2_CHILD` names the scenario).
#[test]
fn x2_child() {
    let Ok(scenario) = std::env::var("X2_CHILD") else { return };
    let root = Root::at(PathBuf::from(std::env::var("X2_ROOT").unwrap()));
    let number = |name: &str| std::env::var(name).ok().and_then(|value| value.parse::<usize>().ok()).unwrap_or(0);
    let (kill_at, fail_at) = (number("X2_KILL_AT"), number("X2_FAIL_AT"));
    if std::env::var_os("X2_NO_TEMP").is_some() {
        no_temp::install();
    }
    let log = PathBuf::from(std::env::var("X2_POINTS").unwrap());
    crash::set(Box::new(move |name| {
        if !ARMED.load(Ordering::SeqCst) {
            return false;
        }
        let n = POINTS.fetch_add(1, Ordering::SeqCst) + 1;
        use std::io::Write;
        let mut file = fs::OpenOptions::new().create(true).append(true).open(&log).unwrap();
        writeln!(file, "{name}").unwrap();
        drop(file);
        if n == kill_at {
            std::process::abort();
        }
        n == fail_at
    }));
    let outcome = run(&scenario, &root);
    fs::write(root.path.join("outcome"), format!("{outcome:?}")).unwrap();
}

fn run(scenario: &str, root: &Root) -> Result<(), String> {
    let failed = |failed: Failed| failed.0;
    let now = T0 + 5 * MINUTE;
    let ids = Ids::of(root);
    let keeper = || opened(root, now);
    match scenario {
        "first start" => Keeper::open(&root.state(), &root.data(), now).map(|(keeper, _)| keeper.close()).map_err(|why| why.0),
        "an account made" => keeper().make_account("carol@example.org", "Carol", false, Some((&[44; 32], now + MINUTE)), now).map(|_| ()).map_err(failed),
        "signing in" => sign_in(&mut keeper(), ALICE, 13, 12, 7, now).map(|_| ()).map_err(failed),
        "signing out" => {
            let held = fp(1);
            decide(&mut keeper(), ALICE, now, &[], |turn| turn.sign_out(bearer(ids.a1, &held))).map_err(failed)?.map_err(|why| format!("{why:?}"))
        }
        "forcing out" => {
            let held = fp(1);
            let mut keeper = keeper();
            let other = session_of(&mut keeper, ALICE, ids.a2);
            decide(&mut keeper, ALICE, now, &[], |turn| turn.force_out(bearer(ids.a1, &held), other)).map_err(failed)?.map_err(|why| format!("{why:?}"))
        }
        "a password changed" => {
            let (held, chosen) = (fp(1), password(14));
            decide(&mut keeper(), ALICE, now, &[Change::Password { account: ALICE, password: Some(&chosen) }], |turn| turn.change_password(bearer(ids.a1, &held)))
                .map_err(failed)?
                .map_err(|why| format!("{why:?}"))
        }
        "listening data deleted" => {
            let held = fp(1);
            decide(&mut keeper(), ALICE, now, &[], |turn| turn.delete_history(bearer(ids.a1, &held))).map_err(failed)?.map_err(|why| format!("{why:?}"))
        }
        // S22: the same, then what the same running backend says of the account at once
        // (in the outcome, after a failure too): whether held, its life, its events.
        "listening data deleted and looked at" => {
            let held = fp(1);
            let mut keeper = keeper();
            if std::env::var_os("X2_ONE_BATCH").is_some() {
                keeper.set_purge_turn(std::time::Duration::ZERO);
            }
            let done = decide(&mut keeper, ALICE, now, &[], |turn| turn.delete_history(bearer(ids.a1, &held)));
            // Its purge, as the thread that writes does it between other work.
            let _ = keeper.purge_all(now);
            let seen = looked_at(&mut keeper, &ids, now);
            match done {
                Ok(Ok(())) => Err(format!("done; {seen}")),
                other => Err(format!("failed ({}); {seen}", if matches!(other, Ok(Err(_))) { "denied" } else { "not kept" })),
            }
        }
        // S22: a change of form that builds an index over every event (as form 3 did): its
        // sort is SQLite's largest use of temporary storage.
        "an index made by a change of form" => {
            const INDEXED: Migration = Migration { form: data::FORM + 1, sql: "CREATE INDEX s22_by_line ON listening_events (line, at_ms);" };
            let known: Vec<Migration> = data::MIGRATIONS.iter().copied().chain([INDEXED]).collect();
            Data::open_with(&root.data(), now, &known).map(|_| ())
        }
        // S22, ruling 2: a start that takes up a history an earlier build left held.
        "a held history taken up at a start" => {
            let (mut keeper, _) = Keeper::open(&root.state(), &root.data(), now).map_err(|why| why.0)?;
            keeper.purge_all(now).map_err(failed)?;
            keeper.close();
            Ok(())
        }
        // S22: SQLite held to a few MiB (it only ever lowers): a change of form whose index
        // needs more is refused, and nothing of it is kept.
        "an index made by a change of form, in little memory" => {
            let probe = rusqlite::Connection::open_in_memory().map_err(|why| why.to_string())?;
            let _: i64 = probe.query_row("PRAGMA hard_heap_limit = 4194304", [], |row| row.get(0)).map_err(|why| why.to_string())?;
            drop(probe);
            const INDEXED: Migration = Migration { form: data::FORM + 1, sql: "CREATE INDEX s22_by_line ON listening_events (line, at_ms);" };
            let known: Vec<Migration> = data::MIGRATIONS.iter().copied().chain([INDEXED]).collect();
            Data::open_with(&root.data(), now, &known).map(|_| ())
        }
        // S22's control: the statement that failed before S22, on a connection as every one
        // was opened before it (temporary storage in files): Alice's life moved on in one
        // step of several, the form 3 trigger taking her events. Its statement's journal
        // passes 64 KiB, and in a child without temporary storage it gets no file for it.
        "temporary storage asked for" => {
            let mut connection = rusqlite::Connection::open(data::place(&root.data())).map_err(|why| why.to_string())?;
            connection.execute_batch("PRAGMA temp_store = FILE; PRAGMA secure_delete = ON;").map_err(|why| why.to_string())?;
            let step = connection.transaction().map_err(|why| why.to_string())?;
            step.execute("UPDATE meta SET changes = changes WHERE one = 1", []).map_err(|why| why.to_string())?;
            step.execute("UPDATE accounts SET life = life + 1 WHERE number = ?1", [ALICE as i64]).map_err(|why| why.to_string())?;
            step.commit().map_err(|why| why.to_string())
        }
        "an account switched off" => administer(&mut keeper(), &ids, AdminAction::SetOn(false), BOB, &[], now).map_err(failed),
        "an account deleted" => administer(&mut keeper(), &ids, AdminAction::DeleteAccount, BOB, &[], now).map_err(failed),
        "a password reset" => administer(&mut keeper(), &ids, AdminAction::ResetPassword, BOB, &[Change::Code { account: BOB, number: 2, code: &[45; 32], made_at: now, until: now + CODE_LIFETIME_MS }], now).map_err(failed),
        "a device heard from" => keeper().heard(ids.b1, now + 2 * MINUTE).map_err(failed),
        "requests switched off" => switch_requests(&mut keeper(), &ids, BOB, false, now).map_err(failed),
        "a Lidarr key set" => set_lidarr_key(&mut keeper(), &ids, LIDARR_KEY, now).map_err(failed),
        "an event kept" => an_event(&mut keeper(), BOB, ids.b1, 3, now).map(|_| ()).map_err(failed),
        "a large account made" => keeper().make_account("large@example.org", &"L".repeat(40 * 1024), false, None, now).map(|_| ()).map_err(failed),
        "an older copy found at a start" => Keeper::open(&root.state(), &root.data(), now).map(|(keeper, _)| keeper.close()).map_err(|why| why.0),
        "put-back" => keeper::put_back(&root.state(), &root.data(), &the_copy(root), now).map(|_| ()).map_err(|why| why.0),
        "put-back with a reader" => {
            // Erin made while another reader holds an older moment of the data: her step
            // stays in the file SQLite writes ahead in, and the program stops with it there.
            ARMED.store(false, Ordering::SeqCst);
            let reader = rusqlite::Connection::open(data::place(&root.data())).unwrap();
            reader.execute_batch("BEGIN").unwrap();
            let _: i64 = reader.query_row("SELECT count(*) FROM accounts", [], |row| row.get(0)).unwrap();
            let mut writer = keeper();
            writer.make_account("erin@example.org", "Erin", false, None, now).unwrap();
            drop(writer);
            ARMED.store(true, Ordering::SeqCst);
            let done = keeper::put_back(&root.state(), &root.data(), &the_copy(root), now).map(|_| ()).map_err(|why| why.0);
            drop(reader);
            done
        }
        "take-as-is" => keeper::take_as_is(&root.state(), &root.data(), now).map(|_| ()).map_err(|why| why.0),
        "the nightly copy" => copies::nightly(&root.data(), now).map(|_| ()),
        "a record edit" | "a queue save" => sharing::fault_write(&mut keeper(), &ids, scenario, now),
        "a change of form" => {
            let known: Vec<Migration> = data::MIGRATIONS.iter().copied().chain([NEXT_FORM]).collect();
            Data::open_with(&root.data(), now, &known).map(|_| ())
        }
        "the form brought forward" | "the form 4 upgrade" => Keeper::open(&root.state(), &root.data(), now).map(|(keeper, _)| keeper.close()).map_err(|why| why.0),
        other => Err(format!("no scenario {other}")),
    }
}

/// The first nightly copy there is: the one a put-back scenario puts back.
fn the_copy(root: &Root) -> PathBuf {
    copies::list(&root.data()).first().map(|copy| copy.path.clone()).unwrap_or_default()
}

/// A form after this program's, for the tests alone.
const NEXT_FORM: Migration = Migration { form: data::FORM + 1, sql: "ALTER TABLE devices ADD COLUMN a_test_note TEXT;" };

/// Runs `scenario` in a child on `root`, stopped at the `kill`-th point or failing at the
/// `fail`-th (0: neither). The points it passed, and whether it ended by itself.
fn child(scenario: &str, root: &Root, kill: usize, fail: usize, limit_blocks: Option<u32>) -> (Vec<String>, bool) {
    let log = root.path.join(format!("points-{kill}-{fail}"));
    let _ = fs::remove_file(&log);
    let program = std::env::current_exe().unwrap();
    let mut command = match limit_blocks {
        // A full disk, by the kernel's own limit on how large this process may make a file:
        // every write past it fails (EFBIG), as on a disk with no room left.
        Some(blocks) => {
            let mut command = Command::new("sh");
            command.args(["-c", &format!("trap '' XFSZ; ulimit -f {blocks}; exec \"$0\" \"$@\""), program.to_str().unwrap()]);
            command
        }
        None => Command::new(program),
    };
    command
        .args(["--exact", "x2_child", "--nocapture", "--test-threads=1"])
        .env("X2_CHILD", scenario)
        .env("X2_ROOT", &root.path)
        .env("X2_KILL_AT", kill.to_string())
        .env("X2_FAIL_AT", fail.to_string())
        .env("X2_POINTS", &log);
    if let Some(name) = CHILD_ENV.with(|env| env.borrow().clone()) {
        command.env(name, "1");
    }
    let output = command.output().unwrap();
    let points = fs::read_to_string(&log).unwrap_or_default().lines().map(str::to_string).collect();
    (points, output.status.success())
}

/// Where a cut fell, in the points a whole run passes.
struct Cut {
    at: usize,
    points: Vec<String>,
}

impl Cut {
    fn renames(&self) -> Vec<usize> {
        self.points.iter().enumerate().filter(|(_, name)| *name == "store: renamed").map(|(at, _)| at + 1).collect()
    }

    /// Whether the store's first write of the last decision was on the disk: what it took
    /// away has been taken.
    fn took(&self) -> bool {
        self.renames().first().is_some_and(|&at| self.at >= at)
    }

    /// Whether the store's last write was on the disk: what the change gives is given.
    fn gave(&self) -> bool {
        self.renames().last().is_some_and(|&at| self.at >= at)
    }

    fn whole(&self) -> bool {
        self.at == 0
    }
}

/// For every point `scenario` passes on a copy of `setup`: a child stopped there, then a start;
/// `check` is given the start and where the cut fell. Then the run that is not cut.
fn at_every_point(scenario: &str, setup: &Root, check: impl Fn(&Root, &Cut)) -> usize {
    // Named for the setup too: two tests may cut the same scenario at once.
    let name = format!("{}-{}", setup.path.file_name().unwrap().to_string_lossy(), scenario.replace(' ', "-"));
    let dry = setup.copied(&format!("{name}-dry"));
    let (points, ended) = child(scenario, &dry, 0, 0, None);
    assert!(ended, "{scenario}: the run that is not cut did not end by itself");
    assert!(!points.is_empty(), "{scenario}: passed no point");
    for at in 1..=points.len() {
        let root = setup.copied(&format!("{name}-{at}"));
        let (_, ended) = child(scenario, &root, at, 0, None);
        assert!(!ended, "{scenario}: not stopped at point {at} ({})", points[at - 1]);
        check(&root, &Cut { at, points: points.clone() });
    }
    check(&dry, &Cut { at: 0, points: points.clone() });
    points.len()
}

// ---- Kills at every point ----

#[test]
fn a_first_start_cut_at_any_point_starts_whole() {
    let setup = Root::new("first");
    let points = at_every_point("first start", &setup, |root, _| {
        let (keeper, started) = settled(root, T0 + 20 * MINUTE);
        assert!(matches!(started, Started::Made | Started::Ready), "{started:?}");
        assert_eq!(identity::read(&root.state()).unwrap(), Some(keeper.backend()));
        keeper.close();
    });
    assert!(points >= 8, "{points}");
}

#[test]
fn an_account_made_cut_at_any_point_is_made_or_not_and_its_number_is_never_given_twice() {
    let setup = Root::new("make");
    let ids = world(&setup);
    at_every_point("an account made", &setup, |root, cut| {
        let (mut keeper, _) = settled(root, T0 + 20 * MINUTE);
        let carol = keeper.account_named("carol@example.org").unwrap();
        if cut.whole() {
            assert_eq!(carol, Some(4));
        }
        // Made once at most: asked again, an email the data has is refused.
        let again = match carol {
            Some(number) => {
                assert!(keeper.make_account("carol@example.org", "Carol", false, None, T0 + 21 * MINUTE).is_err());
                number
            }
            None => keeper.make_account("carol@example.org", "Carol", false, None, T0 + 21 * MINUTE).unwrap(),
        };
        assert_eq!(again, carol.unwrap_or(if cut.took() { 5 } else { 4 }), "at {}", cut.at);
        assert_eq!(readers(&mut keeper, &ids, T0 + 21 * MINUTE), [30, 1, 3, 5]);
    });
}

#[test]
fn a_sign_in_cut_at_any_point_works_only_once_the_store_has_it_and_ends_the_one_before() {
    let setup = Root::new("sign-in");
    let ids = world(&setup);
    at_every_point("signing in", &setup, |root, cut| {
        let (mut keeper, _) = settled(root, T0 + 20 * MINUTE);
        let read = readers(&mut keeper, &ids, T0 + 21 * MINUTE);
        assert_eq!(read.contains(&7), cut.whole() || cut.gave(), "{read:?} at {}", cut.at);
        assert!(!(read.contains(&3) && read.contains(&7)), "{read:?}");
        assert!(read.contains(&1) && read.contains(&5), "{read:?}");
    });
}

#[test]
fn every_ending_cut_at_any_point_holds_once_the_store_has_it() {
    let setup = Root::new("endings");
    let ids = world(&setup);
    for (scenario, ended) in [("signing out", 1u8), ("forcing out", 3)] {
        at_every_point(scenario, &setup, |root, cut| {
            let (mut keeper, _) = settled(root, T0 + 20 * MINUTE);
            let read = readers(&mut keeper, &ids, T0 + 21 * MINUTE);
            assert_eq!(read.contains(&ended), !(cut.took() || cut.whole()), "{scenario}: {read:?} at {}", cut.at);
            assert!(read.contains(&5) && read.contains(&30), "{scenario}: {read:?}");
        });
    }
}

#[test]
fn a_change_under_leave_cut_at_any_point_holds_once_the_store_has_it() {
    let setup = Root::new("leave");
    let ids = world(&setup);
    let with_leave = |name: &str, purpose: LeaveFor| {
        let copy = setup.copied(name);
        let mut keeper = opened(&copy, T0 + 4 * MINUTE);
        leave(&mut keeper, ALICE, ids.a1, 1, 12, purpose, T0 + 4 * MINUTE).unwrap();
        keeper.close();
        copy
    };
    let changing = with_leave("leave-password", LeaveFor::ChangePassword);
    at_every_point("a password changed", &changing, |root, cut| {
        // Within the grant's life (granted at T0 + 4 minutes, for LEAVE_MS).
        let (mut keeper, _) = settled(root, T0 + 6 * MINUTE);
        let read = readers(&mut keeper, &ids, T0 + 6 * MINUTE);
        let alice = state(&mut keeper, ALICE).unwrap();
        if cut.took() || cut.whole() {
            // Her other device is signed out, and the old password never works again.
            assert!(!read.contains(&3), "{read:?} at {}", cut.at);
            assert_eq!(alice.password_changes, 2, "at {}", cut.at);
            assert!(sign_in(&mut keeper, ALICE, 13, 12, 8, T0 + 6 * MINUTE).is_err(), "the old password signed in at {}", cut.at);
            // The grant was spent: tried again while it would still be live, it is refused.
            let (held, chosen) = (fp(1), password(15));
            let again = decide(&mut keeper, ALICE, T0 + 6 * MINUTE, &[Change::Password { account: ALICE, password: Some(&chosen) }], |turn| turn.change_password(bearer(ids.a1, &held)));
            assert!(!matches!(again, Ok(Ok(()))), "at {}: a spent grant changed the password again", cut.at);
            assert_eq!(grant_kept(&keeper, root, ALICE, ids.a1), (false, false), "at {}: the spent grant is still kept", cut.at);
        } else {
            assert_eq!((alice.password_changes, read.contains(&3)), (1, true), "at {}", cut.at);
        }
        if cut.whole() {
            assert!(read.contains(&1));
            sign_in(&mut keeper, ALICE, 13, 14, 8, T0 + 6 * MINUTE).unwrap();
        }
    });
    let deleting = with_leave("leave-history", LeaveFor::DeleteHistory);
    at_every_point("listening data deleted", &deleting, |root, cut| {
        let (mut keeper, _) = settled(root, T0 + 20 * MINUTE);
        let life = state(&mut keeper, ALICE).unwrap().life;
        assert_eq!(life, u64::from(cut.took() || cut.whole()), "at {}", cut.at);
    });
}

#[test]
fn what_the_admin_takes_away_cut_at_any_point_holds_once_the_store_has_it() {
    let setup = Root::new("admin");
    let ids = world(&setup);
    for (scenario, action) in [("an account switched off", AdminAction::SetOn(false)), ("an account deleted", AdminAction::DeleteAccount), ("a password reset", AdminAction::ResetPassword)] {
        let prepared = setup.copied(&format!("admin-{}", scenario.replace(' ', "-")));
        {
            let mut keeper = opened(&prepared, T0 + 4 * MINUTE);
            let purpose = admin_leave(&mut keeper, action.clone(), BOB);
            leave(&mut keeper, ROOT, ids.root, 30, 32, purpose, T0 + 4 * MINUTE).unwrap();
            keeper.close();
        }
        at_every_point(scenario, &prepared, |root, cut| {
            let (mut keeper, _) = settled(root, T0 + 6 * MINUTE);
            let read = readers(&mut keeper, &ids, T0 + 6 * MINUTE);
            let bob = state(&mut keeper, BOB);
            let done = cut.took() || cut.whole();
            assert_eq!(read.contains(&5), !done, "{scenario}: {read:?} at {}", cut.at);
            assert!(read.contains(&1) && read.contains(&3), "{scenario}: {read:?}");
            if done {
                // The grant was spent: the same action again, while it would still be live,
                // is refused (finding 11).
                assert_eq!(grant_kept(&keeper, root, ROOT, ids.root), (false, false), "{scenario} at {}: the spent grant is still kept", cut.at);
                let again = administer(&mut keeper, &ids, action.clone(), BOB, &[], T0 + 6 * MINUTE);
                assert!(again.is_err(), "{scenario} at {}: a spent grant was used again", cut.at);
                match scenario {
                    "an account switched off" => assert_eq!(bob.map(|bob| bob.status), Some(Status::Off)),
                    "an account deleted" => assert_eq!(keeper.account_named(email(BOB)).unwrap(), None, "at {}", cut.at),
                    _ => {
                        assert!(bob.unwrap().password_reset_required);
                        assert!(sign_in(&mut keeper, BOB, 21, 22, 9, T0 + 6 * MINUTE).is_err());
                    }
                }
            }
        });
    }
}

#[test]
fn a_change_the_data_alone_has_cut_at_any_point_leaves_both_agreeing() {
    let setup = Root::new("heard");
    let ids = world(&setup);
    at_every_point("a device heard from", &setup, |root, cut| {
        let (mut keeper, _) = settled(root, T0 + 20 * MINUTE);
        assert_eq!(readers(&mut keeper, &ids, T0 + 21 * MINUTE), [30, 1, 3, 5]);
        // The step itself, in the data: all of it or none (finding 11).
        let heard = last_heard(&keeper, ids.b1);
        assert!(heard.is_none() || heard == Some(T0 + 7 * MINUTE), "at {}: {heard:?}", cut.at);
        if cut.whole() || cut.points[..cut.at].iter().any(|point| point == "data: committed") {
            assert_eq!(heard, Some(T0 + 7 * MINUTE), "at {}", cut.at);
        }
    });
}

#[test]
fn an_older_copy_found_at_a_start_cut_at_any_point_is_restored_once_under_one_number() {
    let setup = Root::new("older");
    let ids = world(&setup);
    let copy = snapshot(&setup, &["nexus.db"]);
    {
        let mut keeper = opened(&setup, T0 + 2 * MINUTE);
        let held = fp(1);
        decide(&mut keeper, ALICE, T0 + 2 * MINUTE, &[], |turn| turn.sign_out(bearer(ids.a1, &held))).unwrap().unwrap();
        keeper.close();
    }
    put_by_hand(&setup, &copy);
    at_every_point("an older copy found at a start", &setup, |root, cut| {
        let (mut keeper, _) = settled(root, T0 + 20 * MINUTE);
        assert_eq!(keeper.restore(), 1, "at {}: one new restore number, however often it was begun", cut.at);
        assert_eq!(readers(&mut keeper, &ids, T0 + 21 * MINUTE), Vec::<u8>::new(), "at {}", cut.at);
    });
}

#[test]
fn a_put_back_cut_at_any_point_is_finished_by_the_next_start_or_begun_again_and_done_once() {
    let setup = Root::new("putback");
    let ids = world(&setup);
    copies::nightly(&setup.data(), T0 + 2 * MINUTE).unwrap();
    {
        let mut keeper = opened(&setup, T0 + 3 * MINUTE);
        let held = fp(1);
        decide(&mut keeper, ALICE, T0 + 3 * MINUTE, &[], |turn| turn.sign_out(bearer(ids.a1, &held))).unwrap().unwrap();
        keeper.close();
    }
    at_every_point("put-back", &setup, |root, cut| {
        let now = T0 + 20 * MINUTE;
        // 12.4: the next start finishes a put-back whose plan reached the store; one cut
        // before that changed nothing, and the owner runs it again.
        match unlocked(|| Keeper::open(&root.state(), &root.data(), now)) {
            Ok((keeper, _)) if keeper.restore() == 0 => {
                keeper.close();
                unlocked(|| keeper::put_back(&root.state(), &root.data(), &the_copy(root), now)).unwrap();
            }
            Ok((keeper, _)) => keeper.close(),
            Err(why) => panic!("at {}: {why}", cut.at),
        }
        let (mut keeper, _) = settled(root, now);
        assert_eq!(keeper.restore(), 1, "at {}", cut.at);
        assert_eq!(readers(&mut keeper, &ids, now), Vec::<u8>::new(), "at {}", cut.at);
    });
}

#[test]
fn taking_the_data_as_it_is_cut_at_any_point_ends_up_taken_once() {
    let setup = Root::new("take");
    let ids = world(&setup);
    fs::remove_file(apart::place(&setup.state())).unwrap();
    at_every_point("take-as-is", &setup, |root, cut| {
        let now = T0 + 20 * MINUTE;
        if let Err(why) = unlocked(|| Keeper::open(&root.state(), &root.data(), now)) {
            assert!(why.0.contains("take-as-is"), "at {}: {why}", cut.at);
            unlocked(|| keeper::take_as_is(&root.state(), &root.data(), now)).unwrap();
        }
        let (mut keeper, _) = settled(root, now);
        assert_eq!(keeper.restore(), 1, "at {}", cut.at);
        assert_eq!(readers(&mut keeper, &ids, now), Vec::<u8>::new(), "at {}", cut.at);
        // With the store lost nothing says which passwords changed since: every account
        // waits for a new one-time code (12.4), and no verifier of the data's is left.
        assert!(sign_in(&mut keeper, ALICE, 11, 12, 8, now).is_err(), "at {}: the old password signed in", cut.at);
        assert_eq!(count(&keeper, "SELECT count(*) FROM accounts WHERE number >= ?1 AND password IS NOT NULL", 1), 0, "at {}", cut.at);
        assert!(state(&mut keeper, ALICE).unwrap().password_reset_required, "at {}", cut.at);
    });
}

#[test]
fn the_nightly_copy_cut_at_any_point_leaves_whole_copies_or_none() {
    let setup = Root::new("nightly");
    world(&setup);
    at_every_point("the nightly copy", &setup, |root, cut| {
        copies::prune(&root.data());
        let found = copies::list(&root.data());
        assert!(found.len() <= 1);
        if cut.whole() {
            assert_eq!(found.len(), 1);
        }
        for copy in found {
            data::open_to_read(&copy.path, "the copy").unwrap();
        }
        let names: Vec<String> = fs::read_dir(copies::folder(&root.data())).map(|entries| entries.flatten().map(|entry| entry.file_name().into_string().unwrap()).collect()).unwrap_or_default();
        assert!(names.iter().all(|name| name.starts_with("nightly-")), "{names:?}");
        settled(root, T0 + 20 * MINUTE).0.close();
    });
}

#[test]
fn a_change_of_form_cut_at_any_point_leaves_the_old_form_or_the_new_with_a_copy_made_first() {
    let setup = Root::new("form");
    world(&setup);
    at_every_point("a change of form", &setup, |root, cut| {
        let connection = rusqlite::Connection::open(data::place(&root.data())).unwrap();
        let form: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
        drop(connection);
        let before: usize = fs::read_dir(copies::folder(&root.data())).map(|entries| entries.flatten().filter(|entry| entry.file_name().to_string_lossy().starts_with("before-form-")).count()).unwrap_or(0);
        let (old, new) = (data::FORM, data::FORM + 1);
        assert!(form == old || form == new, "{form}");
        if form == new {
            assert_eq!(before, 1, "at {}: changed with no copy made first", cut.at);
            let why = unlocked(|| Keeper::open(&root.state(), &root.data(), T0 + 20 * MINUTE)).err().unwrap();
            assert!(why.0.contains("made by a newer Nexus server"), "{why}");
        } else {
            settled(root, T0 + 20 * MINUTE).0.close();
        }
        if cut.whole() {
            assert_eq!(form, new);
        }
    });
}

// ---- The data put back by hand, and from a copy ----

/// The data folder's files as they are now, by hand, while the program may be running.
fn snapshot(root: &Root, files: &[&str]) -> PathBuf {
    let into = root.path.join(format!("snapshot-{}", files.join("+")));
    fs::create_dir_all(&into).unwrap();
    for file in files {
        let from = root.data().join(file);
        if from.exists() {
            fs::copy(&from, into.join(file)).unwrap();
        }
    }
    into
}

fn put_by_hand(root: &Root, snapshot: &Path) {
    for file in [data::FILE, "nexus.db-wal", "nexus.db-shm"] {
        let _ = fs::remove_file(root.data().join(file));
    }
    for entry in fs::read_dir(snapshot).unwrap() {
        let entry = entry.unwrap();
        fs::copy(entry.path(), root.data().join(entry.file_name())).unwrap();
    }
}

#[test]
fn the_data_put_back_by_hand_with_and_without_its_wal_is_found_older_and_nothing_ended_comes_back() {
    for files in [&["nexus.db", "nexus.db-wal", "nexus.db-shm"][..], &["nexus.db", "nexus.db-wal"], &["nexus.db"]] {
        let root = Root::new(&format!("by-hand-{}", files.len()));
        let ids = world(&root);
        // Copied by hand while the backend is open: its last steps are in the -wal.
        let mut keeper = opened(&root, T0 + 2 * MINUTE);
        sign_in(&mut keeper, ALICE, 13, 12, 7, T0 + 2 * MINUTE).unwrap();
        let copy = snapshot(&root, files);
        // Then a device forced out, and nothing else changed (X2).
        let held = fp(1);
        let other = session_of(&mut keeper, ALICE, ids.a2);
        decide(&mut keeper, ALICE, T0 + 3 * MINUTE, &[], |turn| turn.force_out(bearer(ids.a1, &held), other)).unwrap().unwrap();
        keeper.close();
        put_by_hand(&root, &copy);
        let (mut keeper, started) = settled(&root, T0 + 4 * MINUTE);
        assert!(matches!(started, Started::Restored { restore: 1, .. }), "{files:?}: {started:?}");
        assert_eq!(readers(&mut keeper, &ids, T0 + 5 * MINUTE), Vec::<u8>::new(), "{files:?}");
        keeper.close();
    }
}

#[test]
fn what_was_taken_away_since_a_copy_is_taken_away_again_when_it_is_put_back() {
    for change in ["deleted", "switched off", "password changed", "password reset", "code used", "listening data deleted"] {
        let root = Root::new(&format!("since-{}", change.replace(' ', "-")));
        let ids = world(&root);
        let mut keeper = opened(&root, T0 + 2 * MINUTE);
        // Carol has a code waiting, not yet used.
        let carol = keeper.make_account("carol@example.org", "Carol", false, Some((&[44; 32], T0 + 60 * MINUTE)), T0 + 2 * MINUTE).unwrap();
        let kind = match change {
            "deleted" => Some(AdminAction::DeleteAccount),
            "switched off" => Some(AdminAction::SetOn(false)),
            "password reset" => Some(AdminAction::ResetPassword),
            _ => None,
        };
        if let Some(action) = kind.clone() {
            let purpose = admin_leave(&mut keeper, action.clone(), BOB);
            leave(&mut keeper, ROOT, ids.root, 30, 32, purpose, T0 + 2 * MINUTE).unwrap();
        } else if change == "password changed" {
            leave(&mut keeper, BOB, ids.b1, 5, 22, LeaveFor::ChangePassword, T0 + 2 * MINUTE).unwrap();
        } else if change == "listening data deleted" {
            leave(&mut keeper, BOB, ids.b1, 5, 22, LeaveFor::DeleteHistory, T0 + 2 * MINUTE).unwrap();
        }
        keeper.close();
        let copy = snapshot(&root, &["nexus.db"]);
        let mut keeper = opened(&root, T0 + 3 * MINUTE);
        let now = T0 + 3 * MINUTE;
        let held = fp(5);
        match change {
            "code used" => {
                first_password(&mut keeper, carol, 51, 44, 52, 53, now).unwrap();
            }
            "password changed" => {
                let chosen = password(23);
                decide(&mut keeper, BOB, now, &[Change::Password { account: BOB, password: Some(&chosen) }], |turn| turn.change_password(bearer(ids.b1, &held))).unwrap().unwrap();
            }
            "listening data deleted" => decide(&mut keeper, BOB, now, &[], |turn| turn.delete_history(bearer(ids.b1, &held))).unwrap().unwrap(),
            _ => administer(&mut keeper, &ids, kind.unwrap(), BOB, &[], now).unwrap(),
        }
        keeper.close();
        put_by_hand(&root, &copy);
        let (mut keeper, started) = settled(&root, T0 + 4 * MINUTE);
        assert!(matches!(started, Started::Restored { .. }), "{change}: {started:?}");
        let now = T0 + 5 * MINUTE;
        assert_eq!(readers(&mut keeper, &ids, now), Vec::<u8>::new(), "{change}");
        let bob = state(&mut keeper, BOB);
        match change {
            "deleted" => assert_eq!(keeper.account_named(email(BOB)).unwrap(), None, "{change}"),
            "switched off" => assert_eq!(bob.unwrap().status, Status::Off),
            "password changed" | "password reset" => {
                // The copy's password is the old one: it must not work (12.4 step 3).
                assert!(sign_in(&mut keeper, BOB, 21, 22, 9, now).is_err(), "{change}: the old password signed in");
            }
            "code used" => {
                // The code the copy holds again stays used (the review's item 5).
                let vacant = keeper.vacant_device();
                let code = Fingerprint::from_bytes([44; SECRET_BYTES]);
                let answer = decide(&mut keeper, carol, now, &[], |turn| turn.check_code(&secret(51), dev(vacant), 0, code.clone())).unwrap();
                assert!(answer.is_err(), "a used code was taken again");
                // And the copy's code itself is gone from the data (finding 11).
                assert!(stored_code(&keeper, carol, 44).is_none(), "the used code's fingerprint is back in the data");
                assert!(first_password(&mut keeper, carol, 51, 44, 52, 53, now).is_err());
            }
            // S22: deleted again, and Bob records from the start.
            _ => {
                assert!(!bob.unwrap().history_held, "listening data deleted since is held");
                assert_eq!(events(&keeper, BOB), 0, "listening data deleted since came back");
            }
        }
        // Alice is untouched but signs in again, as everyone does (12.4 step 2).
        sign_in(&mut keeper, ALICE, 11, 12, 8, now).unwrap();
    }
}

#[test]
fn a_change_the_data_alone_has_is_seen_once_the_store_has_its_mark() {
    // The gap S3 reported, closed by the design's mark (12.3): a copy from before a device was
    // last heard from is found older, once the store has heard (at most a minute later).
    let root = Root::new("mark");
    let ids = world(&root);
    let copy = snapshot(&root, &["nexus.db"]);
    let mut keeper = opened(&root, T0 + 2 * MINUTE);
    keeper.heard(ids.b1, T0 + 2 * MINUTE).unwrap();
    assert_eq!(last_heard(&keeper, ids.b1), Some(T0 + 2 * MINUTE), "the step was not written");
    keeper.close();
    put_by_hand(&root, &copy);
    let (keeper, started) = settled(&root, T0 + 3 * MINUTE);
    assert!(matches!(started, Started::Restored { .. }), "{started:?}");
    assert_eq!(last_heard(&keeper, ids.b1), None, "the copy is from before it");
    keeper.close();
    // Within the minute, the store has not heard: the same age to the comparison. The design
    // gives that case to a device's stamp (12.4).
    let root = Root::new("mark-within");
    let ids = world(&root);
    let mut keeper = opened(&root, T0 + 2 * MINUTE);
    keeper.heard(ids.b1, T0 + 2 * MINUTE).unwrap();
    keeper.close();
    let copy = snapshot(&root, &["nexus.db"]);
    let mut keeper = opened(&root, T0 + 2 * MINUTE + 10_000);
    keeper.heard(ids.b1, T0 + 2 * MINUTE + 10_000).unwrap();
    // Stopped as a kill would, before the minute was out: the store has not heard.
    drop(keeper);
    put_by_hand(&root, &copy);
    assert_eq!(settled(&root, T0 + 3 * MINUTE).1, Started::Ready);
}

/// Finding 6: in idle time the one thread that writes gives the store the mark once its
/// minute is out, though nothing else is asked; a kill after that cannot hide the change.
#[test]
fn the_last_change_the_data_alone_has_is_marked_in_idle_time() {
    let root = Root::new("mark-idle");
    let ids = world(&root);
    let mut keeper = opened(&root, T0 + 2 * MINUTE);
    keeper.heard(ids.b1, T0 + 2 * MINUTE).unwrap();
    keeper.close();
    let copy = snapshot(&root, &["nexus.db"]);
    let mut keeper = opened(&root, T0 + 2 * MINUTE + 10_000);
    keeper.heard(ids.b1, T0 + 2 * MINUTE + 10_000).unwrap();
    let due = keeper.mark_due().expect("a mark is due");
    keeper.idle(due - 1).unwrap();
    assert_eq!(keeper.mark_due(), Some(due), "written before its minute was out");
    keeper.idle(due).unwrap();
    assert_eq!(keeper.mark_due(), None);
    drop(keeper);
    put_by_hand(&root, &copy);
    let (_, started) = settled(&root, T0 + 7 * 24 * 60 * MINUTE);
    assert!(matches!(started, Started::Restored { .. }), "{started:?}");
}

#[test]
fn the_store_lost_while_the_data_is_kept_stops_until_the_data_is_taken_as_it_is() {
    let root = Root::new("store-lost");
    let ids = world(&root);
    let id = identity::read(&root.state()).unwrap().unwrap();
    fs::remove_file(apart::place(&root.state())).unwrap();
    let why = unlocked(|| Keeper::open(&root.state(), &root.data(), T0 + 5 * MINUTE)).err().unwrap();
    assert!(why.0.contains("is missing, and there is data") && why.0.contains("take-as-is"), "{why}");
    fs::remove_file(root.state().join(identity::FILE)).unwrap();
    unlocked(|| keeper::take_as_is(&root.state(), &root.data(), T0 + 5 * MINUTE)).unwrap();
    let (mut keeper, _) = settled(&root, T0 + 6 * MINUTE);
    assert_eq!(keeper.backend(), id);
    assert!(keeper.set_up());
    assert_eq!(readers(&mut keeper, &ids, T0 + 7 * MINUTE), Vec::<u8>::new());
    keeper.close();
    let why = unlocked(|| keeper::take_as_is(&root.state(), &root.data(), T0 + 8 * MINUTE)).err().unwrap();
    assert!(why.0.contains("nothing to take"), "{why}");
}

#[test]
fn an_unreadable_store_is_left_as_it_is_and_nothing_is_served() {
    let root = Root::new("store-damaged");
    world(&root);
    let mut bytes = fs::read(apart::place(&root.state())).unwrap();
    let last = bytes.len() - 2;
    bytes[last] ^= 1;
    fs::write(apart::place(&root.state()), &bytes).unwrap();
    let why = unlocked(|| Keeper::open(&root.state(), &root.data(), T0 + 5 * MINUTE)).err().unwrap();
    assert!(why.0.contains("can't be read") && why.0.contains("left as it is"), "{why}");
    assert_eq!(fs::read(apart::place(&root.state())).unwrap(), bytes);
    let said = unlocked(|| keeper::take_as_is(&root.state(), &root.data(), T0 + 5 * MINUTE)).unwrap();
    assert!(said.iter().any(|line| line.contains("set-aside")), "{said:?}");
    settled(&root, T0 + 6 * MINUTE).0.close();
}

#[test]
fn the_data_lost_while_the_store_is_kept_is_recovery_never_a_first_start() {
    let root = Root::new("data-lost");
    world(&root);
    for file in fs::read_dir(root.data()).unwrap() {
        let file = file.unwrap();
        if file.file_type().unwrap().is_file() && file.file_name() != "lock" {
            fs::remove_file(file.path()).unwrap();
        }
    }
    let why = unlocked(|| Keeper::open(&root.state(), &root.data(), T0 + 7 * MINUTE)).err().unwrap();
    assert!(why.0.contains("There is no data") && why.0.contains("put-back"), "{why}");
    unlocked(|| keeper::take_as_is(&root.state(), &root.data(), T0 + 7 * MINUTE)).unwrap();
    let (mut keeper, _) = settled(&root, T0 + 8 * MINUTE);
    assert_eq!(keeper.restore(), 1);
    assert!(keeper.set_up(), "still set up: the first admin's code is not offered again");
    // Each account is made again by the admin, under a new number.
    assert!(keeper.make_account(email(ALICE), "Alice", false, None, T0 + 9 * MINUTE).unwrap() > BOB);
}

#[test]
fn both_folders_lost_is_a_new_backend_with_a_new_id() {
    let root = Root::new("both-lost");
    world(&root);
    let before = identity::read(&root.state()).unwrap().unwrap();
    fs::remove_dir_all(root.data()).unwrap();
    fs::remove_dir_all(root.state()).unwrap();
    fs::create_dir_all(root.data()).unwrap();
    fs::create_dir_all(root.state()).unwrap();
    let (keeper, started) = settled(&root, T0 + 5 * MINUTE);
    assert_eq!(started, Started::Made);
    assert_ne!(keeper.backend(), before);
    assert!(!keeper.set_up());
}

#[test]
fn the_data_of_another_backend_is_refused_and_left() {
    let one = Root::new("one");
    let other = Root::new("other");
    world(&one);
    world(&other);
    let copy = copies::nightly(&other.data(), T0 + 5 * MINUTE).unwrap();
    let why = unlocked(|| keeper::put_back(&one.state(), &one.data(), &copy.path, T0 + 5 * MINUTE)).err().unwrap();
    assert!(why.0.contains("another backend's"), "{why}");
    copy_folder(&other.data(), &one.data());
    let why = unlocked(|| Keeper::open(&one.state(), &one.data(), T0 + 5 * MINUTE)).err().unwrap();
    assert!(why.0.contains("another backend's"), "{why}");
}

#[test]
fn a_put_back_by_the_command_ends_every_session_and_is_refused_while_serving() {
    let root = Root::new("put-back-command");
    let ids = world(&root);
    let copy = copies::nightly(&root.data(), T0 + 2 * MINUTE).unwrap();
    {
        let keeper = opened(&root, T0 + 3 * MINUTE);
        let why = keeper::put_back(&root.state(), &root.data(), &copy.path, T0 + 3 * MINUTE).err().unwrap();
        assert!(why.0.contains("is in use"), "{why}");
        let why = keeper::take_as_is(&root.state(), &root.data(), T0 + 3 * MINUTE).err().unwrap();
        assert!(why.0.contains("is in use"), "{why}");
        keeper.close();
    }
    let said = unlocked(|| keeper::put_back(&root.state(), &root.data(), &copy.path, T0 + 4 * MINUTE)).unwrap();
    assert!(said.iter().any(|line| line.contains("restore number 1")), "{said:?}");
    let (mut keeper, started) = settled(&root, T0 + 5 * MINUTE);
    assert_eq!(started, Started::Ready);
    assert_eq!(readers(&mut keeper, &ids, T0 + 5 * MINUTE), Vec::<u8>::new());
    let replaced = fs::read_dir(copies::folder(&root.data())).unwrap().flatten().filter(|entry| entry.file_name().to_string_lossy().starts_with("replaced-")).count();
    assert!(replaced >= 1);
}

#[test]
fn the_nightly_copy_taken_while_writes_go_on_is_whole_when_put_back() {
    let root = Root::new("copy-under-writes");
    world(&root);
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writing = {
        let (stop, state, data) = (stop.clone(), root.state(), root.data());
        std::thread::spawn(move || {
            let mut keeper = unlocked(|| Keeper::open(&state, &data, T0 + 5 * MINUTE)).unwrap().0;
            let mut made = 0u64;
            while !stop.load(Ordering::SeqCst) && made < 300 {
                keeper.make_account(&format!("listener-{made}@example.org"), "A made-up listener", false, Some((&[(made % 200) as u8 + 50; 32], T0 + 60 * MINUTE)), T0 + 5 * MINUTE + made).unwrap();
                made += 1;
            }
            keeper.close();
            made
        })
    };
    let mut made_copies = Vec::new();
    for at in 0..5 {
        std::thread::sleep(std::time::Duration::from_millis(30));
        made_copies.push(copies::nightly(&root.data(), T0 + 6 * MINUTE + at).unwrap());
    }
    stop.store(true, Ordering::SeqCst);
    assert!(writing.join().unwrap() > 0);
    for copy in made_copies {
        // Each is one moment: every account made has its code, all or nothing.
        let connection = data::open_to_read(&copy.path, "the copy").unwrap();
        let lonely: i64 = connection.query_row("SELECT count(*) FROM accounts WHERE NOT EXISTS (SELECT 1 FROM codes WHERE codes.account = accounts.number)", [], |row| row.get(0)).unwrap();
        drop(connection);
        assert!(lonely <= 3, "accounts without the code made in their own step: {lonely}");
        let restored = root.copied(&format!("copy-under-writes-{}", copy.number));
        unlocked(|| keeper::put_back(&restored.state(), &restored.data(), &copy.path, T0 + 10 * MINUTE)).unwrap();
        settled(&restored, T0 + 11 * MINUTE).0.close();
    }
}

#[test]
fn two_on_one_data_folder_are_refused_whichever_folder_they_share() {
    let root = Root::new("two");
    world(&root);
    let keeper = opened(&root, T0 + 5 * MINUTE);
    let why = Keeper::open(&root.state(), &root.data(), T0 + 5 * MINUTE).err().unwrap();
    assert!(why.0.contains("NEXUS_STATE is in use"), "{why}");
    let other_state = root.path.join("other-state");
    fs::create_dir_all(&other_state).unwrap();
    let why = Keeper::open(&other_state, &root.data(), T0 + 5 * MINUTE).err().unwrap();
    assert!(why.0.contains("NEXUS_DATA is in use"), "{why}");
    keeper.close();
    opened(&root, T0 + 6 * MINUTE).close();
}

#[test]
fn a_database_from_a_newer_version_is_refused_before_anything_else_is_read() {
    let root = Root::new("newer");
    world(&root);
    {
        let connection = rusqlite::Connection::open(data::place(&root.data())).unwrap();
        connection.execute_batch("PRAGMA user_version = 99; PRAGMA journal_mode = DELETE;").unwrap();
    }
    let before = fs::read(data::place(&root.data())).unwrap();
    let store_before = fs::read(apart::place(&root.state())).unwrap();
    let why = unlocked(|| Keeper::open(&root.state(), &root.data(), T0 + 5 * MINUTE)).err().unwrap();
    assert!(why.0.contains("form 99, made by a newer Nexus server") && why.0.contains("Nothing was read from it or changed"), "{why}");
    assert_eq!(fs::read(data::place(&root.data())).unwrap(), before);
    assert_eq!(fs::read(apart::place(&root.state())).unwrap(), store_before);
    let why = unlocked(|| keeper::put_back(&root.state(), &root.data(), &data::place(&root.data()), T0 + 5 * MINUTE)).err().unwrap();
    assert!(why.0.contains("newer Nexus server"), "{why}");
    fs::write(data::place(&root.data()), b"not a database, made up").unwrap();
    let why = unlocked(|| Keeper::open(&root.state(), &root.data(), T0 + 5 * MINUTE)).err().unwrap();
    assert!(why.0.contains("can't be read") || why.0.contains("not the Nexus server's data") || why.0.contains("damaged"), "{why}");
}

#[test]
fn a_clock_set_back_between_runs_reopens_nothing_and_stops_no_copy() {
    let root = Root::new("clock");
    let ids = world(&root);
    // Bob's session, last used at T0, is ended 90 days on (8.7); a start can make it look up to
    // an hour younger than it is (when it was last used is written at most once an hour).
    // (The world was made by a backend just started, whose clock is the store's plus a
    // minute: Bob signed in at T0 and a minute.)
    let late = T0 + MINUTE + SESSION_MS + 60 * MINUTE;
    {
        // Asked at that time, and what the decision did kept (the ending, and the time).
        let mut keeper = opened(&root, late);
        let held = fp(5);
        let answer = decide(&mut keeper, BOB, late, &[], |turn| turn.arrive(bearer(ids.b1, &held), Access::Read).map(|_| ())).unwrap();
        assert!(answer.is_err());
        keeper.close();
    }
    // The clock set back a day, and the program started again: it is not reopened.
    let back = late - 24 * 60 * MINUTE;
    let mut keeper = opened(&root, back);
    // The store's time, plus the minute it may lag by (the ruling of 13:59): never less.
    let effective = keeper.clock(back).effective();
    assert!((late..=late + MINUTE).contains(&effective), "{effective}");
    assert!(!reads(&mut keeper, BOB, ids.b1, 5, back), "a time that had passed came back");
    keeper.close();
    copies::nightly(&root.data(), late).unwrap();
    assert!(copies::due(&root.data(), back));
    for night in 0..9 {
        copies::nightly(&root.data(), back + night).unwrap();
    }
    let kept = copies::list(&root.data());
    assert_eq!(kept.len(), copies::KEPT);
    assert_eq!(kept.last().unwrap().made_at, back + 8);
}

// ---- Full disks ----

const WRITING: &[&str] = &["an account made", "signing in", "signing out", "forcing out", "a device heard from", "the nightly copy"];

#[test]
fn a_full_store_folder_at_each_write_fails_that_step_and_leaves_both_agreeing() {
    let setup = Root::new("full-store");
    let ids = world(&setup);
    for scenario in WRITING {
        let dry = setup.copied("full-store-dry");
        let (points, _) = child(scenario, &dry, 0, 0, None);
        for at in 1..=points.len() {
            let root = setup.copied(&format!("full-store-{at}"));
            let (_, ended) = child(scenario, &root, 0, at, None);
            assert!(ended, "{scenario}: failing at {at} ({}) stopped the program", points[at - 1]);
            let outcome = fs::read_to_string(root.path.join("outcome")).unwrap();
            eprintln!("X2 full store folder, {scenario}, failing at {at} ({}): {}", points[at - 1], if outcome.starts_with("Err") { "Err" } else { "Ok" });
            assert!(outcome.starts_with("Err"), "{scenario}: failing at {} gave {outcome}", points[at - 1]);
            let (mut keeper, _) = settled(&root, T0 + 20 * MINUTE);
            let read = readers(&mut keeper, &ids, T0 + 21 * MINUTE);
            assert!(read.contains(&5) && read.contains(&30), "{scenario} at {at}: {read:?}");
            // What the step was for (finding 11): a failed step never gives; what it takes
            // away is taken once the store's first write of it was in place.
            let cut = Cut { at, points: points.clone() };
            match *scenario {
                // Given only once the store's last write of it is in place (its answer, not
                // given, never reaches the device).
                "signing in" => assert_eq!(read.contains(&7), cut.gave(), "{scenario} failing at {at}: {read:?}"),
                "signing out" => assert_eq!(read.contains(&1), !cut.took(), "{scenario} failing at {at}: {read:?}"),
                "forcing out" => assert_eq!(read.contains(&3), !cut.took(), "{scenario} failing at {at}: {read:?}"),
                _ => {}
            }
        }
    }
}

#[test]
fn a_full_data_disk_fails_a_real_transaction_and_leaves_nothing_half_done() {
    // Room for the file SQLite shares between connections (32 KiB) and no more: the step that
    // makes an account with a 40 KiB name to show cannot be written ahead, and fails as on a
    // full disk; the backend says so, and nothing of it is kept (finding 11).
    let setup = Root::new("full-data-real");
    let ids = world(&setup);
    let (_, _) = child("a large account made", &setup, 0, 0, Some(64));
    let outcome = fs::read_to_string(setup.path.join("outcome")).unwrap_or_else(|_| "(no outcome)".into());
    assert!(outcome.starts_with("Err") && outcome.contains("The data couldn't be written"), "{outcome}");
    let (mut keeper, _) = settled(&setup, T0 + 20 * MINUTE);
    assert_eq!(keeper.account_named("large@example.org").unwrap(), None);
    assert_eq!(readers(&mut keeper, &ids, T0 + 21 * MINUTE), [30, 1, 3, 5]);
    keeper.close();
}

#[test]
fn a_full_data_disk_fails_writes_and_leaves_nothing_half_done() {
    let setup = Root::new("full-data");
    let ids = world(&setup);
    let size = fs::metadata(data::place(&setup.data())).unwrap().len();
    for blocks in [16u32, 64, 160, (size / 512) as u32 + 8] {
        for scenario in WRITING {
            let root = setup.copied(&format!("full-data-{blocks}"));
            let (_, _) = child(scenario, &root, 0, 0, Some(blocks));
            let outcome = fs::read_to_string(root.path.join("outcome")).unwrap_or_else(|_| "(no outcome)".into());
            eprintln!("X2 full data disk, {blocks} blocks, {scenario}: {}", if outcome.starts_with("Err") { "Err" } else if outcome.starts_with("Ok") { "Ok" } else { "no outcome" });
            let (mut keeper, _) = settled(&root, T0 + 20 * MINUTE);
            let read = readers(&mut keeper, &ids, T0 + 21 * MINUTE);
            assert!(read.contains(&5) && read.contains(&30), "{scenario} with {blocks} blocks: {read:?} ({outcome})");
            keeper.close();
        }
    }
}

#[test]
fn opening_and_reading_writes_neither_store() {
    let root = Root::new("reading");
    let ids = world(&root);
    // The baseline first; then a start, every session read, and a stop, inside it.
    let store = fs::read(apart::place(&root.state())).unwrap();
    let data_bytes = fs::read(data::place(&root.data())).unwrap();
    let mut keeper = opened(&root, T0 + 5 * MINUTE);
    assert_eq!(readers(&mut keeper, &ids, T0 + 5 * MINUTE), [30, 1, 3, 5]);
    keeper.close();
    assert_eq!(fs::read(apart::place(&root.state())).unwrap(), store);
    assert_eq!(fs::read(data::place(&root.data())).unwrap(), data_bytes);
}

// ---- The review of S3 (S3b): each finding as a case that fails without its fix ----

fn store_of(root: &Root) -> apart::Store {
    match apart::read(&root.state()) {
        apart::Reading::Found(store) => store,
        other => panic!("the store can't be read: {other:?}"),
    }
}

fn count(keeper: &Keeper, sql: &str, account: u64) -> i64 {
    keeper.data().connection().query_row(sql, [account as i64], |row| row.get(0)).unwrap()
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap_or_else(|why| panic!("{}: {why}", path.display())).permissions().mode() & 0o777
}

/// Finding 8: the data, its copies and the files SQLite writes beside it are the owner's
/// alone from the moment they are made, whatever the umask; files made wider before are
/// tightened at the start.
#[cfg(unix)]
#[test]
fn the_data_and_its_copies_are_the_owners_alone_from_creation() {
    use std::os::unix::fs::PermissionsExt;
    let root = Root::new("private");
    let ids = world(&root);
    let keeper = opened(&root, T0 + MINUTE);
    for file in [data::FILE, "nexus.db-wal", "nexus.db-shm", "lock"] {
        assert_eq!(mode(&root.data().join(file)), 0o600, "{file} while serving");
    }
    for file in [apart::FILE, "lock"] {
        assert_eq!(mode(&root.state().join(file)), 0o600, "{file}");
    }
    keeper.close();
    let copy = copies::nightly(&root.data(), T0 + 2 * MINUTE).unwrap();
    assert_eq!(mode(&copy.path), 0o600, "the nightly copy");
    assert_eq!(mode(&copies::folder(&root.data())), 0o700, "the copies' folder");
    // Made wider by an older program, or by hand: tightened before anything is served.
    fs::set_permissions(data::place(&root.data()), fs::Permissions::from_mode(0o644)).unwrap();
    fs::set_permissions(&copy.path, fs::Permissions::from_mode(0o644)).unwrap();
    fs::set_permissions(copies::folder(&root.data()), fs::Permissions::from_mode(0o755)).unwrap();
    let mut keeper = opened(&root, T0 + 3 * MINUTE);
    assert_eq!(mode(&data::place(&root.data())), 0o600);
    assert_eq!(mode(&copy.path), 0o600);
    assert_eq!(mode(&copies::folder(&root.data())), 0o700);
    assert_eq!(readers(&mut keeper, &ids, T0 + 3 * MINUTE), [30, 1, 3, 5]);
    keeper.close();
    // A put-back's copy of the data it replaced, too.
    unlocked(|| keeper::put_back(&root.state(), &root.data(), &copy.path, T0 + 4 * MINUTE)).unwrap();
    for entry in fs::read_dir(copies::folder(&root.data())).unwrap().flatten() {
        assert_eq!(mode(&entry.path()), 0o600, "{:?}", entry.file_name());
    }
    assert_eq!(mode(&data::place(&root.data())), 0o600, "the data put back");
}

/// Finding 12: what the design keeps out of logs is not in a change's `Debug`.
#[test]
fn a_changes_debug_holds_no_code_name_or_email() {
    let root = Root::new("debug");
    world(&root);
    let mut keeper = opened(&root, T0 + MINUTE);
    let account = keeper.load(ALICE).unwrap();
    let rows = account.rows();
    let apart = account.apart();
    let state = rows.account.clone();
    let code = [0xab; 32];
    let pass = password(0xcd);
    let changes = [
        Change::Account { number: ALICE, shown: "Alice Made-Up", state: &state },
        Change::Install { number: ALICE, rows: &rows, apart: &apart, at: T0 },
        Change::Describe { device: 7, name: "Alice's made-up phone", kind: "phone", version: "9.9" },
        Change::Code { account: ALICE, number: 0, code: &code, made_at: T0, until: T0 + 1 },
        Change::Password { account: ALICE, password: Some(&pass) },
    ];
    let shown = format!("{changes:?}");
    for secret in ["alice", "Alice", "171", "ab, ab", "abab", "205", "cdcd"] {
        assert!(!shown.contains(secret), "{secret} in {shown}");
    }
    keeper.close();
}

/// Finding 7: one clock. A step the data alone keeps, at a time far on, does not leave the
/// running backend at one time and a restarted one at another.
#[test]
fn a_data_only_step_far_on_gives_the_same_clock_before_and_after_a_restart() {
    let root = Root::new("one-clock");
    let ids = world(&root);
    let far = T0 + SESSION_MS + MINUTE;
    let back = T0 + 2 * MINUTE;
    let mut keeper = opened(&root, T0 + MINUTE);
    keeper.heard(ids.a1, far).unwrap();
    // The clock put right without a restart: Bob's session last used at T0.
    let (clock, before) = (keeper.clock(back).effective(), reads(&mut keeper, BOB, ids.b1, 5, back));
    assert!(clock < far, "a step the data alone keeps moved the clock");
    keeper.close();
    let mut keeper = opened(&root, back);
    let (again, after) = (keeper.clock(back).effective(), reads(&mut keeper, BOB, ids.b1, 5, back));
    assert_eq!(before, after, "the answer before a restart and after it");
    // After a restart the clock is the store's plus the minute it may lag by: never behind
    // the running backend's, never the data's far time.
    assert!(again >= clock && again <= clock + MINUTE && again < far, "{clock} then {again}");
    keeper.close();
}

/// Finding 6: the data-change mark reaches the store in idle time, and when the backend
/// stops, not only when something else is written a minute later.
#[test]
fn the_last_change_the_data_alone_has_is_marked_when_the_backend_stops() {
    let root = Root::new("mark-stop");
    let ids = world(&root);
    let mut keeper = opened(&root, T0 + 2 * MINUTE);
    keeper.heard(ids.b1, T0 + 2 * MINUTE).unwrap();
    keeper.close();
    let copy = snapshot(&root, &["nexus.db"]);
    let mut keeper = opened(&root, T0 + 2 * MINUTE + 10_000);
    keeper.heard(ids.b1, T0 + 2 * MINUTE + 10_000).unwrap();
    // Nothing more is asked; a week later the backend is stopped.
    keeper.close();
    put_by_hand(&root, &copy);
    let (_, started) = settled(&root, T0 + 7 * 24 * 60 * MINUTE);
    assert!(matches!(started, Started::Restored { .. }), "{started:?}");
}

/// Finding 10: the store is never published at a size its reader refuses.
#[test]
fn the_store_is_never_written_larger_than_it_can_be_read() {
    let root = Root::new("store-bound");
    world(&root);
    let mut big = store_of(&root);
    let template = big.accounts[&ALICE].clone();
    let before = fs::read(apart::place(&root.state())).unwrap();
    for number in 10..80_000 {
        let mut tombstone = template.clone();
        tombstone.apart.account.status = Status::Deleted;
        big.accounts.insert(number, tombstone);
    }
    big.next_account = 80_000;
    assert!(apart::write(&root.state(), &big).is_err(), "a store too large to read back was written");
    assert_eq!(fs::read(apart::place(&root.state())).unwrap(), before);
    assert!(matches!(apart::read(&root.state()), apart::Reading::Found(_)));
}

/// Finding 1, 12.4: with the store lost, taking the data as it is leaves every account
/// waiting for a new one-time code: no password and no code the data held still works.
#[test]
fn with_the_store_lost_no_old_password_or_code_works_after_taking_the_data() {
    let root = Root::new("recovery-fence");
    let ids = world(&root);
    let mut keeper = opened(&root, T0 + MINUTE);
    let carol = keeper.make_account("carol@example.org", "Carol", false, Some((&[44; 32], T0 + 60 * MINUTE)), T0 + MINUTE).unwrap();
    keeper.close();
    fs::remove_file(apart::place(&root.state())).unwrap();
    unlocked(|| keeper::take_as_is(&root.state(), &root.data(), T0 + 2 * MINUTE)).unwrap();
    let (mut keeper, _) = settled(&root, T0 + 3 * MINUTE);
    let now = T0 + 3 * MINUTE;
    assert!(sign_in(&mut keeper, ALICE, 11, 12, 8, now).is_err(), "the old password signed in");
    assert!(sign_in(&mut keeper, ROOT, 31, 32, 8, now).is_err(), "the admin's old password signed in");
    let vacant = keeper.vacant_device();
    let code = Fingerprint::from_bytes([44; SECRET_BYTES]);
    assert!(decide(&mut keeper, carol, now, &[], |turn| turn.check_code(&secret(51), dev(vacant), 0, code.clone())).unwrap().is_err(), "the old code was taken");
    for account in [ROOT, ALICE, BOB, carol] {
        assert_eq!(count(&keeper, "SELECT count(*) FROM codes WHERE account = ?1", account), 0, "{account}'s codes");
        assert_eq!(count(&keeper, "SELECT count(*) FROM accounts WHERE number = ?1 AND password IS NOT NULL", account), 0, "{account}'s verifier");
        assert!(state(&mut keeper, account).unwrap().password_reset_required);
    }
    assert_eq!(readers(&mut keeper, &ids, now), Vec::<u8>::new());
}

/// Finding 1: when a readable store of this backend remains, what it says was taken away is
/// kept when the data is taken as it is (here: the id file lost, and a copy from before an
/// account was deleted put back by hand).
#[test]
fn a_readable_store_of_this_backend_keeps_what_it_took_away_when_the_data_is_taken() {
    let root = Root::new("recovery-keeps");
    let ids = world(&root);
    let copy = snapshot(&root, &["nexus.db"]);
    let seal = store_of(&root).seal_key();
    {
        let mut keeper = opened(&root, T0 + 4 * MINUTE);
        let purpose = admin_leave(&mut keeper, AdminAction::DeleteAccount, BOB);
        leave(&mut keeper, ROOT, ids.root, 30, 32, purpose, T0 + 4 * MINUTE).unwrap();
        administer(&mut keeper, &ids, AdminAction::DeleteAccount, BOB, &[], T0 + 4 * MINUTE).unwrap();
        keeper.close();
    }
    fs::remove_file(root.state().join(identity::FILE)).unwrap();
    put_by_hand(&root, &copy);
    unlocked(|| keeper::take_as_is(&root.state(), &root.data(), T0 + 5 * MINUTE)).unwrap();
    let (mut keeper, _) = settled(&root, T0 + 6 * MINUTE);
    assert_eq!(keeper.account_named(email(BOB)).unwrap(), None, "the deleted account came back");
    assert_eq!(keeper.seal_key(), seal);
    // And the final kept's adoption makes every account wait for a new one-time code even
    // so (the stricter reading: a readable store does not say the data's verifiers are its).
    assert!(sign_in(&mut keeper, ALICE, 11, 12, 8, T0 + 6 * MINUTE).is_err());
    assert!(state(&mut keeper, ALICE).unwrap().password_reset_required);
}

/// Finding 2: taking the data as it is, cut at any point, never loses a readable store's
/// authority (its sealing key, its tombstones).
#[test]
fn taking_the_data_with_a_readable_store_cut_at_any_point_keeps_that_store() {
    let setup = Root::new("take-readable");
    let ids = world(&setup);
    let seal = store_of(&setup).seal_key();
    {
        let mut keeper = opened(&setup, T0 + 4 * MINUTE);
        let purpose = admin_leave(&mut keeper, AdminAction::DeleteAccount, BOB);
        leave(&mut keeper, ROOT, ids.root, 30, 32, purpose, T0 + 4 * MINUTE).unwrap();
        administer(&mut keeper, &ids, AdminAction::DeleteAccount, BOB, &[], T0 + 4 * MINUTE).unwrap();
        keeper.close();
    }
    fs::remove_file(setup.state().join(identity::FILE)).unwrap();
    at_every_point("take-as-is", &setup, |root, cut| {
        let now = T0 + 20 * MINUTE;
        if unlocked(|| Keeper::open(&root.state(), &root.data(), now)).map(|(keeper, _)| keeper.close()).is_err() {
            unlocked(|| keeper::take_as_is(&root.state(), &root.data(), now)).unwrap_or_else(|why| panic!("at {}: {why}", cut.at));
        }
        let (keeper, _) = settled(root, now);
        assert_eq!(keeper.seal_key(), seal, "at {}: the readable store's key was lost", cut.at);
        assert_eq!(keeper.account_named(email(BOB)).unwrap(), None, "at {}", cut.at);
        keeper.close();
    });
}

/// Finding 3: a copy put back is checked, and its restore planned, before anything is
/// changed: one the store cannot take is refused with nothing changed.
#[test]
fn a_copy_that_cannot_be_put_back_is_refused_before_anything_is_changed() {
    let root = Root::new("put-back-checked");
    world(&root);
    // A copy at a restore number this store never gave.
    let ahead = root.copied("put-back-checked-ahead");
    let nightly = copies::nightly(&ahead.data(), T0 + MINUTE).unwrap();
    unlocked(|| keeper::put_back(&ahead.state(), &ahead.data(), &nightly.path, T0 + 2 * MINUTE)).unwrap();
    let ahead_copy = copies::nightly(&ahead.data(), T0 + 3 * MINUTE).unwrap();
    // A copy with an account this store never made.
    let other = root.copied("put-back-checked-unknown");
    opened(&other, T0 + MINUTE).make_account("dave@example.org", "Dave", false, None, T0 + MINUTE).unwrap();
    let unknown_copy = copies::nightly(&other.data(), T0 + 2 * MINUTE).unwrap();
    for copy in [&ahead_copy.path, &unknown_copy.path] {
        let store = fs::read(apart::place(&root.state())).unwrap();
        let live = fs::read(data::place(&root.data())).unwrap();
        let why = unlocked(|| keeper::put_back(&root.state(), &root.data(), copy, T0 + 4 * MINUTE)).err().expect("put back");
        assert!(why.0.contains("Nothing was changed"), "{why}");
        assert_eq!(fs::read(apart::place(&root.state())).unwrap(), store);
        assert_eq!(fs::read(data::place(&root.data())).unwrap(), live);
        assert_eq!(settled(&root, T0 + 5 * MINUTE).1, Started::Ready);
    }
}

/// Finding 4: a put-back cut at any point and run again moves the restore number and each
/// device's number once.
#[test]
fn a_put_back_cut_and_run_again_moves_the_numbers_once() {
    let setup = Root::new("putback-again");
    let ids = world(&setup);
    copies::nightly(&setup.data(), T0 + 2 * MINUTE).unwrap();
    let device = store_of(&setup).accounts[&ALICE].apart.devices[&dev(ids.a1)].number;
    at_every_point("put-back", &setup, |root, cut| {
        let now = T0 + 20 * MINUTE;
        // Done, killed only before it said so: run again, it is a second put-back (the
        // re-review: only a restore still under way is resumed).
        let done = store_of(root).pending.is_none() && store_of(root).restore == 1;
        if !cut.whole() {
            unlocked(|| keeper::put_back(&root.state(), &root.data(), &the_copy(root), now)).unwrap_or_else(|why| panic!("at {}: {why}", cut.at));
        }
        let (keeper, _) = settled(root, now);
        let times = if done && !cut.whole() { 2 } else { 1 };
        assert_eq!(keeper.restore(), times, "at {}", cut.at);
        keeper.close();
        assert_eq!(store_of(root).accounts[&ALICE].apart.devices[&dev(ids.a1)].number, device + times, "at {}", cut.at);
    });
}

/// Finding 5: the data a put-back replaces is kept whole, as one checked file, even with
/// committed steps SQLite could not fold back (another reader held them) and a cut anywhere.
#[test]
fn the_data_a_put_back_replaces_is_kept_whole_at_any_cut() {
    let setup = Root::new("putback-keeps");
    world(&setup);
    copies::nightly(&setup.data(), T0 + 2 * MINUTE).unwrap();
    at_every_point("put-back with a reader", &setup, |root, cut| {
        let now = T0 + 20 * MINUTE;
        // Done and killed only before it said so: running it again would be a second put-back.
        let done = store_of(root).pending.is_none() && store_of(root).restore == 1;
        if !cut.whole() && !done {
            unlocked(|| keeper::put_back(&root.state(), &root.data(), &the_copy(root), now)).unwrap_or_else(|why| panic!("at {}: {why}", cut.at));
        }
        settled(root, now).0.close();
        let kept: Vec<PathBuf> = fs::read_dir(copies::folder(&root.data()))
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.file_name().unwrap().to_string_lossy().starts_with("replaced-") && path.extension().is_some_and(|e| e == "db"))
            .collect();
        assert!(!kept.is_empty(), "at {}: nothing kept", cut.at);
        for path in kept {
            let connection = data::open_to_read(&path, "the data replaced").unwrap_or_else(|why| panic!("at {}: {why}", cut.at));
            let erin: i64 = connection.query_row("SELECT count(*) FROM accounts WHERE email = 'erin@example.org'", [], |row| row.get(0)).unwrap();
            assert_eq!(erin, 1, "at {}: {} lacks the last step", cut.at, path.display());
        }
    });
}

/// Finding 9: a start refuses another backend's data before changing a byte of it.
#[test]
fn another_backends_copy_at_the_datas_place_is_refused_with_nothing_changed() {
    let one = Root::new("foreign-one");
    let other = Root::new("foreign-other");
    world(&one);
    world(&other);
    let copy = copies::nightly(&other.data(), T0 + 5 * MINUTE).unwrap();
    for file in [data::FILE, "nexus.db-wal", "nexus.db-shm"] {
        let _ = fs::remove_file(one.data().join(file));
    }
    fs::copy(&copy.path, data::place(&one.data())).unwrap();
    let names = |root: &Root| {
        let mut names: Vec<String> = fs::read_dir(root.data()).unwrap().flatten().map(|entry| entry.file_name().into_string().unwrap()).collect();
        names.sort();
        names
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(data::place(&one.data()), fs::Permissions::from_mode(0o644)).unwrap();
    }
    let (bytes, before) = (fs::read(data::place(&one.data())).unwrap(), names(&one));
    for attempt in ["start", "put-back", "take-as-is"] {
        let why = match attempt {
            "start" => unlocked(|| Keeper::open(&one.state(), &one.data(), T0 + 6 * MINUTE)).err().unwrap(),
            "put-back" => unlocked(|| keeper::put_back(&one.state(), &one.data(), &copy.path, T0 + 6 * MINUTE)).err().unwrap(),
            _ => unlocked(|| keeper::take_as_is(&one.state(), &one.data(), T0 + 6 * MINUTE)).err().unwrap(),
        };
        assert!(why.0.contains("another backend's"), "{attempt}: {why}");
        assert_eq!(fs::read(data::place(&one.data())).unwrap(), bytes, "{attempt}: the foreign file was changed");
        assert_eq!(names(&one), before, "{attempt}");
        #[cfg(unix)]
        assert_eq!(mode(&data::place(&one.data())), 0o644, "{attempt}: the foreign file was narrowed");
    }
}

// ---- Other slices' rows through the one writer (S12/S7, S9) ----

/// A listening event for `account` on `device`, as S12 keeps one, through the one writer.
fn an_event(keeper: &mut Keeper, account: u64, device: u64, n: u8, now: u64) -> Result<bool, Failed> {
    keeper.write_data(now, |tx| {
        let id = format!("{n:032x}");
        let added = tx.execute(
            "INSERT OR IGNORE INTO listening_events (account, device, event_id, at_ms, is_start, line) VALUES (?1, ?2, ?3, ?4, 1, 'a made-up track')",
            rusqlite::params![account as i64, device as i64, id, now as i64],
        )?;
        Ok((added > 0, added > 0))
    })
}

fn events(keeper: &Keeper, account: u64) -> i64 {
    count(keeper, "SELECT count(*) FROM listening_events WHERE account = ?1", account)
}

// ---- S22: deleting a large history, with no temporary storage on the machine ----

/// SQLite's own files for the program, and none of the temporary files it would make for a
/// statement's journal, a sort or a temporary table: every one of those is refused, as on a
/// machine with no temporary folder (the image's `scratch`), whatever this machine has. The
/// default VFS of the process it is installed in (a child of these tests only).
mod no_temp {
    use rusqlite::ffi;
    use std::ffi::c_int;
    use std::sync::OnceLock;

    static REAL: OnceLock<usize> = OnceLock::new();
    const TEMPORARY: c_int = ffi::SQLITE_OPEN_TEMP_DB | ffi::SQLITE_OPEN_TEMP_JOURNAL | ffi::SQLITE_OPEN_TRANSIENT_DB | ffi::SQLITE_OPEN_SUBJOURNAL | ffi::SQLITE_OPEN_SUPER_JOURNAL;

    unsafe extern "C" fn open(_: *mut ffi::sqlite3_vfs, name: ffi::sqlite3_filename, file: *mut ffi::sqlite3_file, flags: c_int, out: *mut c_int) -> c_int {
        if name.is_null() || flags & TEMPORARY != 0 {
            return ffi::SQLITE_IOERR_GETTEMPPATH;
        }
        let real = *REAL.get().unwrap() as *mut ffi::sqlite3_vfs;
        // SAFETY: the VFS SQLite found as its default, alive for the program's life.
        unsafe { ((*real).xOpen.unwrap())(real, name, file, flags, out) }
    }

    pub fn install() {
        // SAFETY: SQLite's own default VFS, copied whole but for its name and its open; the
        // copy is leaked, as SQLite keeps it for the program's life.
        unsafe {
            let real = ffi::sqlite3_vfs_find(std::ptr::null());
            assert!(!real.is_null());
            REAL.set(real as usize).unwrap();
            let mut shim: ffi::sqlite3_vfs = *real;
            shim.zName = c"x2-no-temporary-storage".as_ptr();
            shim.xOpen = Some(open);
            assert_eq!(ffi::sqlite3_vfs_register(Box::leak(Box::new(shim)), 1), ffi::SQLITE_OK);
        }
    }
}

/// `scenario` run once in a child whose SQLite has no temporary storage. Its outcome.
fn without_temp(scenario: &str, root: &Root) -> String {
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "x2_child", "--nocapture", "--test-threads=1"])
        .env("X2_CHILD", scenario)
        .env("X2_ROOT", &root.path)
        .env("X2_POINTS", root.path.join("points-no-temp"))
        .env("X2_NO_TEMP", "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "{scenario}: the child did not end by itself");
    fs::read_to_string(root.path.join("outcome")).unwrap_or_else(|_| "(no outcome)".into())
}

/// `n` plays of `account` on `device` in one step, each a line about as long as a real
/// start's (about 400 bytes).
fn many_events(keeper: &mut Keeper, account: u64, device: u64, n: u32, now: u64) {
    keeper
        .write_data(now, |tx| {
            let mut insert = tx.prepare("INSERT INTO listening_events (account, device, event_id, at_ms, is_start, line) VALUES (?1, ?2, ?3, ?4, 1, ?5)")?;
            for i in 0..n {
                let line = format!(r#"{{"kind":"start","song_id":"made-up-{i}","title":"A made-up song title {i}","artist":"A made-up artist {}","album":"A made-up album {}","from":{{"kind":"queue"}},"began":"pressed_here","sound":"streamed","position_ms":0,"note":"{}"}}"#, i % 97, i % 400, "x".repeat(if n > 100_000 { 10 } else { 180 }));
                insert.execute(rusqlite::params![account as i64, device as i64, format!("{account:04x}{now:016x}{i:012x}"), (now - u64::from(n) + u64::from(i)) as i64, line])?;
            }
            Ok(((), true))
        })
        .unwrap();
}

/// Whether `account` may read and record its listening on `device` (its history not held).
fn history_open(keeper: &mut Keeper, account: u64, device: u64, session: u8, now: u64) -> bool {
    let held = fp(session);
    [Access::ReadHistory, Access::WriteHistory].into_iter().all(|access| {
        let Ok(mut loaded) = keeper.load(account) else { return false };
        let (restore, clock) = (keeper.restore(), keeper.clock(now));
        matches!(loaded.request(restore, clock, |turn| turn.arrive(bearer(device, &held), access).map(|_| ())).apply(|_| Ok::<_, ()>(())), Ok(Ok(())))
    })
}

/// What the running backend says of Alice: held, life, a deletion's note, her events (all
/// rows, hidden or not), and whether she may read and record.
fn looked_at(keeper: &mut Keeper, ids: &Ids, now: u64) -> String {
    let alice = state(keeper, ALICE);
    let records = alice.as_ref().is_some_and(|_| history_open(keeper, ALICE, ids.a1, 1, now));
    format!(
        "held={:?} life={:?} note={} events={} records={records}",
        alice.as_ref().map(|a| a.history_held),
        alice.as_ref().map(|a| a.life),
        keeper.erasing_floor(ALICE).is_some(),
        events(keeper, ALICE)
    )
}

/// A world where Alice has leave to delete her history and `n` plays, and Bob 3.
fn world_with_plays(name: &str, n: u32) -> (Root, Ids) {
    let root = Root::new(name);
    let ids = world(&root);
    let mut keeper = opened(&root, T0 + 4 * MINUTE);
    leave(&mut keeper, ALICE, ids.a1, 1, 12, LeaveFor::DeleteHistory, T0 + 4 * MINUTE).unwrap();
    many_events(&mut keeper, ALICE, ids.a1, n, T0 + 4 * MINUTE);
    many_events(&mut keeper, BOB, ids.b1, 3, T0 + 4 * MINUTE);
    keeper.close();
    (root, ids)
}

#[test]
fn every_connection_the_server_opens_keeps_sqlites_temporary_storage_in_memory() {
    // The one way in (S22): nothing else in the program opens a connection of its own.
    fn walk(dir: &Path, found: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            if path.is_dir() {
                walk(&path, found);
            } else if name.ends_with(".rs") && name != "tests.rs" && !name.ends_with("_tests.rs") {
                let text = fs::read_to_string(&path).unwrap();
                // A file's own tests, after `#[cfg(test)]`, are not the program.
                let program = text.split("#[cfg(test)]").next().unwrap();
                for (n, line) in program.lines().enumerate() {
                    if (line.contains("Connection::open") || line.contains("open_in_memory")) && !line.contains("Connection::open_with_flags(path, flags)?;") {
                        found.push(format!("{}:{}", path.display(), n + 1));
                    }
                }
            }
        }
    }
    let mut found = Vec::new();
    walk(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut found);
    assert!(found.is_empty(), "opened other than by store::data::connect: {found:?}");
    // And what it gives, on the data in use, a copy read and a copy made.
    let root = Root::new("temp-store");
    world(&root);
    let keeper = opened(&root, T0 + MINUTE);
    let temp_store = |connection: &rusqlite::Connection| connection.query_row("PRAGMA temp_store", [], |row| row.get::<_, i64>(0)).unwrap();
    assert_eq!(temp_store(keeper.data().connection()), 2, "MEMORY");
    let read = data::open_to_read(&data::place(&root.data()), "The data").unwrap();
    assert_eq!(temp_store(&read), 2);
    drop(read);
    keeper.close();
    let copied = copies::nightly(&root.data(), T0 + 2 * MINUTE).unwrap();
    let copy = data::open_to_read(&copied.path, "The copy").unwrap();
    assert_eq!(temp_store(&copy), 2);
}

#[test]
fn a_history_of_1000_or_20000_plays_is_deleted_with_no_temporary_storage_anywhere() {
    // The control first: in such a child, SQLite asked for a temporary file gets none.
    let (root, _) = world_with_plays("no-temp-control", 1000);
    let refused = without_temp("temporary storage asked for", &root);
    assert!(refused.starts_with("Err") && refused.contains("disk I/O error"), "the child had temporary storage: {refused}");
    for n in [1000u32, 20_000] {
        let (root, ids) = world_with_plays(&format!("no-temp-{n}"), n);
        let outcome = without_temp("listening data deleted and looked at", &root);
        assert!(outcome.contains("done; held=Some(false) life=Some(1) note=false events=0 records=true"), "{n} plays: {outcome}");
        let (mut keeper, _) = settled(&root, T0 + 20 * MINUTE);
        assert_eq!((events(&keeper, ALICE), events(&keeper, BOB)), (0, 3), "{n} plays");
        assert_eq!(count(&keeper, "SELECT count(*) FROM listening_totals WHERE account = ?1", ALICE), 0);
        assert!(history_open(&mut keeper, ALICE, ids.a1, 1, T0 + 20 * MINUTE), "{n} plays: Alice can't record");
        assert!(an_event(&mut keeper, ALICE, ids.a1, 1, T0 + 20 * MINUTE).unwrap());
        assert_eq!(events(&keeper, ALICE), 1);
        keeper.close();
        // The admin deleting a whole account of that size needs none either.
        let (root, ids) = world_with_plays(&format!("no-temp-account-{n}"), 3);
        let mut keeper = opened(&root, T0 + 5 * MINUTE);
        many_events(&mut keeper, BOB, ids.b1, n, T0 + 5 * MINUTE);
        let purpose = admin_leave(&mut keeper, AdminAction::DeleteAccount, BOB);
        leave(&mut keeper, ROOT, ids.root, 30, 32, purpose, T0 + 4 * MINUTE).unwrap();
        keeper.close();
        let outcome = without_temp("an account deleted", &root);
        assert!(outcome.starts_with("Ok"), "{n} plays, the account deleted: {outcome}");
        let (keeper, _) = settled(&root, T0 + 20 * MINUTE);
        assert_eq!((keeper.account_named(email(BOB)).unwrap(), events(&keeper, BOB), events(&keeper, ALICE)), (None, 0, 3));
        keeper.close();
        // And a change of form that sorts every event to index them.
        let (root, _) = world_with_plays(&format!("no-temp-index-{n}"), n);
        let outcome = without_temp("an index made by a change of form", &root);
        assert!(outcome.starts_with("Ok"), "{n} plays, an index made: {outcome}");
    }
}

#[test]
fn a_history_deletion_failing_at_any_point_is_done_whole_or_not_at_all_and_never_left_held() {
    // The state table's failures (the S22 report, "Second round"): every point the deletion and
    // its purge pass, failing there while the backend runs. Before the data's step is kept: the
    // note taken back, nothing else changed. After: finished forward.
    let (setup, ids) = world_with_plays("delete-fail", 300);
    let scenario = "listening data deleted and looked at";
    let dry = setup.copied("delete-fail-dry");
    let (points, _) = child(scenario, &dry, 0, 0, None);
    assert!(fs::read_to_string(dry.path.join("outcome")).unwrap().contains("done; held=Some(false) life=Some(1) note=false events=0 records=true"));
    let (mut undone, mut whole) = (0, 0);
    for at in 1..=points.len() {
        let root = setup.copied(&format!("delete-fail-{at}"));
        let (_, ended) = child(scenario, &root, 0, at, None);
        assert!(ended, "failing at {at} ({}) stopped the program", points[at - 1]);
        // In the running backend at once: begun (it records, never held), or as it was.
        let outcome = fs::read_to_string(root.path.join("outcome")).unwrap();
        let seen_none = outcome.contains("held=Some(false) life=Some(0) note=false events=300 records=true");
        let seen_begun = outcome.contains("held=Some(false) life=Some(1) note=") && outcome.ends_with("records=true\")");
        assert!(seen_begun || seen_none, "failing at {at} ({}): {outcome}", points[at - 1]);
        if seen_none { undone += 1 } else { whole += 1 }
        // Nothing went back: the store's life is never below what the data has.
        let (mut keeper, _) = settled(&root, T0 + 20 * MINUTE);
        keeper.purge_all(T0 + 20 * MINUTE).unwrap();
        let alice = state(&mut keeper, ALICE).unwrap();
        assert!(!alice.history_held && keeper.erasing_floor(ALICE).is_none(), "failing at {at}: held or unfinished after a start");
        assert_eq!((alice.life, events(&keeper, ALICE)), if seen_begun { (1, 0) } else { (0, 300) }, "failing at {at}: a start changed it");
        assert!(history_open(&mut keeper, ALICE, ids.a1, 1, T0 + 20 * MINUTE), "failing at {at}: Alice can't record");
        assert_eq!(events(&keeper, BOB), 3);
        if seen_none {
            // The grant was not spent (in both stores), and pressing again works.
            assert_eq!(grant_kept(&keeper, &root, ALICE, ids.a1), (true, true), "failing at {at}: the grant was spent");
            leave(&mut keeper, ALICE, ids.a1, 1, 12, LeaveFor::DeleteHistory, T0 + 20 * MINUTE).unwrap();
            let held = fp(1);
            decide(&mut keeper, ALICE, T0 + 20 * MINUTE, &[], |turn| turn.delete_history(bearer(ids.a1, &held))).unwrap().unwrap();
            keeper.purge_all(T0 + 20 * MINUTE).unwrap();
            assert_eq!((state(&mut keeper, ALICE).unwrap().life, events(&keeper, ALICE)), (1, 0), "failing at {at}: the retry");
        }
        keeper.close();
    }
    eprintln!("S22 deletion failing at each of {} points: taken back {undone}, finished forward {whole}", points.len());
    assert!(undone > 0 && whole > 0, "undone {undone}, whole {whole}");
}

#[test]
fn a_history_deletion_cut_at_any_point_is_finished_or_not_begun_by_the_next_start() {
    // The state table's cuts: a kill at every point, in both stores' write order, then two
    // starts. Once the note is in the store (its first write), the deletion is finished; before,
    // nothing of it was done. Nobody is signed out, nothing is restored, writes work.
    let (setup, ids) = world_with_plays("delete-cut", 300);
    at_every_point("listening data deleted and looked at", &setup, |root, cut| {
        let (mut keeper, started) = open(root, T0 + 20 * MINUTE);
        assert_eq!(started, Started::Ready, "at {}: a cut taken for a put-back copy", cut.at);
        assert_eq!(readers(&mut keeper, &ids, T0 + 20 * MINUTE), [30, 1, 3, 5], "at {}: someone was signed out", cut.at);
        let alice = state(&mut keeper, ALICE).unwrap();
        assert!(!alice.history_held, "at {}: held after a start", cut.at);
        let done = cut.took() || cut.whole();
        assert_eq!(alice.life, u64::from(done), "at {}", cut.at);
        assert!(history_open(&mut keeper, ALICE, ids.a1, 1, T0 + 20 * MINUTE), "at {}: Alice can't record", cut.at);
        // A play kept now, during what is left of the purge, is the new life's and stays.
        assert!(an_event(&mut keeper, ALICE, ids.a1, 200, T0 + 20 * MINUTE).unwrap());
        keeper.purge_all(T0 + 20 * MINUTE).unwrap();
        assert_eq!(events(&keeper, ALICE), if done { 1 } else { 301 }, "at {}", cut.at);
        assert_eq!(events(&keeper, BOB), 3);
        keeper.close();
        let (keeper, again) = open(root, T0 + 21 * MINUTE);
        assert_eq!((again, keeper.finished_said(), keeper.erasing_floor(ALICE)), (Started::Ready, None, None), "at {}", cut.at);
        keeper.close();
    });
}

#[test]
fn a_purge_cut_between_any_two_batches_resumes_at_the_next_start() {
    // One batch a turn (250 events): 5,000 events take 20 turns, each a point to cut at.
    let (setup, ids) = world_with_plays("purge-cut", 5000);
    let points = with_env("X2_ONE_BATCH", || at_every_point("listening data deleted and looked at", &setup, |root, cut| {
        let (mut keeper, started) = open(root, T0 + 20 * MINUTE);
        assert_eq!(started, Started::Ready, "at {}", cut.at);
        let done = cut.took() || cut.whole();
        let left = events(&keeper, ALICE);
        assert!(!done || keeper.erasing_floor(ALICE).is_some() || left == 0, "at {}: events left with no note", cut.at);
        assert!(an_event(&mut keeper, ALICE, ids.a1, 201, T0 + 20 * MINUTE).unwrap());
        keeper.purge_all(T0 + 20 * MINUTE).unwrap();
        assert_eq!((events(&keeper, ALICE), events(&keeper, BOB)), (if done { 1 } else { 5001 }, 3), "at {}", cut.at);
        assert!(!state(&mut keeper, ALICE).unwrap().history_held);
        keeper.close();
    }));
    assert!(points > 40, "{points} points: not one batch a turn");
}

thread_local! {
    /// An environment variable this test thread's children are started with (`with_env`).
    static CHILD_ENV: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// `run`, with `name` set for the children this thread starts, and for no other.
fn with_env<T>(name: &str, run: impl FnOnce() -> T) -> T {
    CHILD_ENV.with(|env| *env.borrow_mut() = Some(name.to_string()));
    let value = run();
    CHILD_ENV.with(|env| *env.borrow_mut() = None);
    value
}

/// A store made as build 52185be left one after a deletion failed in the data: the store moved
/// Alice's life and held her history; the data took the life and the hold, and kept every event.
fn held_by_52185be(name: &str, plays: u32) -> (Root, Ids) {
    let (root, ids) = world_with_plays(name, plays);
    let mut store = store_of(&root);
    let alice = &mut store.accounts.get_mut(&ALICE).unwrap().apart.account;
    alice.life += 1;
    alice.history_held = true;
    apart::write(&root.state(), &store).unwrap();
    let data = rusqlite::Connection::open(data::place(&root.data())).unwrap();
    data.execute("UPDATE accounts SET life = life + 1, history_held = 1 WHERE number = ?1", [ALICE as i64]).unwrap();
    drop(data);
    (root, ids)
}

#[test]
fn an_account_an_earlier_build_left_held_is_put_right_at_the_next_start() {
    let (root, ids) = held_by_52185be("held-by-old", 150);
    let (mut keeper, started) = open(&root, T0 + 20 * MINUTE);
    assert_eq!(started, Started::Ready);
    assert_eq!(keeper.finished_said().as_deref(), Some("1 accounts' deletion of their listening history, left unfinished or held, was taken up again: they record again now, and their earlier events are being removed."));
    let alice = state(&mut keeper, ALICE).unwrap();
    assert_eq!((alice.history_held, alice.life), (false, 1));
    assert_eq!(count(&keeper, "SELECT history_held FROM accounts WHERE number = ?1", ALICE), 0);
    assert!(history_open(&mut keeper, ALICE, ids.a1, 1, T0 + 20 * MINUTE));
    assert!(an_event(&mut keeper, ALICE, ids.a1, 9, T0 + 20 * MINUTE).unwrap());
    keeper.purge_all(T0 + 20 * MINUTE).unwrap();
    assert_eq!((events(&keeper, ALICE), events(&keeper, BOB)), (1, 3));
    keeper.close();
    let (keeper, again) = open(&root, T0 + 21 * MINUTE);
    assert_eq!((again, keeper.finished_said()), (Started::Ready, None));
    assert_eq!(events(&keeper, ALICE), 1);
    keeper.close();
}

#[test]
fn taking_up_a_held_history_cut_at_any_point_signs_nobody_out_and_restores_nothing() {
    // Ruling 2: the start-up repair cut at every point (its note, the data, the store, the
    // purge), then two further starts.
    let (setup, ids) = held_by_52185be("repair-cut", 300);
    let restore = store_of(&setup).restore;
    at_every_point("a held history taken up at a start", &setup, |root, cut| {
        for again in 0..2 {
            let (mut keeper, started) = open(root, T0 + (20 + again) * MINUTE);
            assert_eq!(started, Started::Ready, "at {} (start {again}): taken for a put-back copy", cut.at);
            assert_eq!(keeper.restore(), restore, "at {}: restored", cut.at);
            assert_eq!(readers(&mut keeper, &ids, T0 + 22 * MINUTE), [30, 1, 3, 5], "at {} (start {again}): someone was signed out", cut.at);
            let alice = state(&mut keeper, ALICE).unwrap();
            assert_eq!((alice.history_held, alice.life), (false, 1), "at {} (start {again})", cut.at);
            assert!(history_open(&mut keeper, ALICE, ids.a1, 1, T0 + 22 * MINUTE), "at {}", cut.at);
            if again == 0 {
                assert!(an_event(&mut keeper, ALICE, ids.a1, 202, T0 + 20 * MINUTE).unwrap(), "at {}: writes refused", cut.at);
            }
            keeper.purge_all(T0 + 22 * MINUTE).unwrap();
            assert_eq!((events(&keeper, ALICE), events(&keeper, BOB)), (1, 3), "at {} (start {again})", cut.at);
            keeper.close();
        }
    });
}

#[test]
fn a_put_back_after_a_deletion_cut_at_any_point_is_restored_once_and_deleted_again() {
    // A copy from before Bob deleted his history, found at a start cut at every point: one
    // restore number, Bob's earlier life deleted again, never held.
    let root = Root::new("put-back-erase");
    let ids = world(&root);
    let mut keeper = opened(&root, T0 + 2 * MINUTE);
    many_events(&mut keeper, BOB, ids.b1, 300, T0 + 2 * MINUTE);
    keeper.close();
    let copy = snapshot(&root, &["nexus.db"]);
    let mut keeper = opened(&root, T0 + 3 * MINUTE);
    leave(&mut keeper, BOB, ids.b1, 5, 22, LeaveFor::DeleteHistory, T0 + 3 * MINUTE).unwrap();
    let held = fp(5);
    decide(&mut keeper, BOB, T0 + 3 * MINUTE, &[], |turn| turn.delete_history(bearer(ids.b1, &held))).unwrap().unwrap();
    keeper.purge_all(T0 + 3 * MINUTE).unwrap();
    keeper.close();
    put_by_hand(&root, &copy);
    let restore = store_of(&root).restore;
    at_every_point("an older copy found at a start", &root, |cut_root, cut| {
        let (mut keeper, _) = open(cut_root, T0 + 20 * MINUTE);
        assert_eq!(keeper.restore(), restore + 1, "at {}: restored other than once", cut.at);
        let bob = state(&mut keeper, BOB).unwrap();
        assert_eq!((bob.history_held, bob.life), (false, 1), "at {}", cut.at);
        keeper.purge_all(T0 + 20 * MINUTE).unwrap();
        assert_eq!(events(&keeper, BOB), 0, "at {}: deleted since, back again", cut.at);
        keeper.close();
        let (keeper, again) = open(cut_root, T0 + 21 * MINUTE);
        assert_eq!((again, keeper.restore()), (Started::Ready, restore + 1), "at {}", cut.at);
        keeper.close();
    });
}

#[test]
fn one_damaged_account_is_set_aside_and_every_other_is_served() {
    for (kind, damage) in [
        ("a negative life", "UPDATE accounts SET life = -1 WHERE number = 3"),
        ("a negative revision", "UPDATE accounts SET revision = -5 WHERE number = 3"),
        ("an email not as kept", "UPDATE accounts SET email = 'NOT AN EMAIL' WHERE number = 3"),
        ("a session's negative time", "UPDATE sessions SET last_used = -1 WHERE device IN (SELECT id FROM devices WHERE account = 3)"),
        ("an unknown grant", "UPDATE sessions SET leave_for = 'nonsense', leave_hash = zeroblob(32) WHERE device IN (SELECT id FROM devices WHERE account = 3)"),
    ] {
        let root = Root::new(&format!("damaged-{}", kind.replace(' ', "-").replace('\'', "")));
        let ids = world(&root);
        let data = rusqlite::Connection::open(data::place(&root.data())).unwrap();
        assert_eq!(data.execute(damage, []).unwrap(), 1, "{kind}");
        drop(data);
        for start in 0..2 {
            let (mut keeper, started) = open(&root, T0 + (5 + start) * MINUTE);
            assert_eq!(started, Started::Ready, "{kind}");
            assert_eq!(keeper.set_aside().iter().copied().collect::<Vec<_>>(), [BOB], "{kind}");
            assert!(keeper.set_aside_said().unwrap().starts_with("1 accounts' rows in the data are damaged"), "{kind}");
            let refused = keeper.load(BOB).err().expect("a damaged account was loaded");
            assert!(refused.0.contains("damaged"), "{kind}: {}", refused.0);
            // Everyone else is served, and can be written for.
            assert_eq!(readers(&mut keeper, &ids, T0 + 6 * MINUTE), [30, 1, 3], "{kind}");
            sign_in(&mut keeper, ALICE, 60 + start as u8, 12, 70 + start as u8, T0 + 6 * MINUTE).unwrap();
            assert!(an_event(&mut keeper, ALICE, ids.a1, 40 + start as u8, T0 + 6 * MINUTE).unwrap(), "{kind}");
            keeper.close();
            // The store still has Bob as he was: nothing took the damage for a deletion.
            assert_eq!(store_of(&root).accounts[&BOB].apart.account.status, Status::On, "{kind}");
        }
    }
}

#[test]
fn a_statement_past_sqlites_memory_is_refused_and_nothing_of_it_is_kept() {
    let (root, _) = world_with_plays("heap-limit", 20_000);
    let outcome = without_temp("an index made by a change of form, in little memory", &root);
    assert!(outcome.starts_with("Err"), "{outcome}");
    let (keeper, _) = settled(&root, T0 + 20 * MINUTE);
    assert_eq!(keeper.data().form().unwrap(), data::FORM);
    assert_eq!((events(&keeper, ALICE), events(&keeper, BOB)), (20_000, 3));
    let check: String = keeper.data().connection().query_row("PRAGMA quick_check", [], |row| row.get(0)).unwrap();
    assert_eq!(check, "ok");
    keeper.close();
}

#[test]
fn a_million_event_deletion_lets_other_writes_through_and_keeps_the_new_life() {
    use nexus_music_server::accounts::desk::Desk;
    let (root, ids) = world_with_plays("million", 3);
    let mut keeper = opened(&root, T0 + 4 * MINUTE + 1);
    many_events(&mut keeper, ALICE, ids.a1, 1_000_000, T0 + 4 * MINUTE + 1);
    keeper.close();
    let keeper = opened(&root, T0 + 5 * MINUTE);
    let now = T0 + 5 * MINUTE;
    let desk = Desk::open(keeper, std::sync::Arc::new(move || now)).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let (waits, new_plays, took) = runtime.block_on(async {
        let a1 = ids.a1;
        desk.ask(move |keeper| {
            let held = fp(1);
            decide(keeper, ALICE, now, &[], |turn| turn.delete_history(bearer(a1, &held))).unwrap().unwrap();
        }).await.unwrap();
        let started = std::time::Instant::now();
        let (mut waits, mut new_plays, mut n) = (Vec::new(), 0u32, 0u32);
        loop {
            n += 1;
            let asked = std::time::Instant::now();
            let (b1, a1) = (ids.b1, ids.a1);
            let under_way = desk.ask(move |keeper| {
                keeper.write_data(now, |tx| {
                    tx.execute("INSERT INTO listening_events (account, device, event_id, at_ms, is_start, line) VALUES (?1, ?2, ?3, ?4, 1, 'another account plays')",
                        rusqlite::params![BOB as i64, b1 as i64, format!("{:032x}", 0xb0b0_0000_0000u64 + u64::from(n)), now as i64])?;
                    if n % 10 == 0 {
                        tx.execute("INSERT INTO listening_events (account, device, event_id, at_ms, is_start, line) VALUES (?1, ?2, ?3, ?4, 1, 'a new life play')",
                            rusqlite::params![ALICE as i64, a1 as i64, format!("{:032x}", 0xa11c_0000_0000u64 + u64::from(n)), now as i64])?;
                    }
                    Ok(((), true))
                }).unwrap();
                keeper.erasing_floor(ALICE).is_some()
            }).await.unwrap();
            waits.push(asked.elapsed());
            if n % 10 == 0 {
                new_plays += 1;
            }
            if !under_way {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        (waits, new_plays, started.elapsed())
    });
    let keeper = desk.close().unwrap();
    let turn = keeper.purge_longest();
    let mut sorted = waits.clone();
    sorted.sort();
    let (median, p99, longest) = (sorted[sorted.len() / 2], sorted[sorted.len() * 99 / 100], *sorted.last().unwrap());
    eprintln!("S22 1,000,000-event deletion: purged in {took:?}, longest turn {turn:?}; {} other writes: median {median:?}, 99th {p99:?}, longest {longest:?}; {new_plays} new-life plays kept", waits.len());
    assert_eq!(events(&keeper, ALICE), i64::from(new_plays), "the new life's plays");
    assert_eq!(events(&keeper, BOB), 3 + waits.len() as i64, "another account's plays");
    // A debug build's SQLite, unoptimised, on a shared machine: the bound here is generous; the
    // production image's is measured by the rehearsal (the S22 report).
    assert!(longest < std::time::Duration::from_secs(1), "another write waited {longest:?}");
    assert!(turn < std::time::Duration::from_millis(500), "a purge turn took {turn:?}");
    keeper.close();
}

#[test]
fn another_slices_step_through_the_one_writer_is_counted_or_kept_not_at_all() {
    let root = Root::new("write-data");
    let ids = world(&root);
    let mut keeper = opened(&root, T0 + 2 * MINUTE);
    let before = keeper.data().meta().unwrap();
    // Changed: counted, written at the store's time (a far clock moves nothing), all of it.
    let far = T0 + 400 * 24 * 60 * MINUTE;
    assert!(an_event(&mut keeper, BOB, ids.b1, 1, far).unwrap());
    let after = keeper.data().meta().unwrap();
    assert_eq!(after.changes, before.changes + 1);
    assert!(after.written_at < far, "a data-only step moved the data's time");
    assert!(keeper.clock(T0 + 2 * MINUTE).effective() < far, "a data-only step moved the clock");
    // Not changed: nothing kept, nothing counted.
    assert!(!an_event(&mut keeper, BOB, ids.b1, 1, T0 + 3 * MINUTE).unwrap());
    assert_eq!(keeper.data().meta().unwrap().changes, after.changes);
    // A step that fails part-way keeps none of it.
    let failed = keeper.write_data(T0 + 3 * MINUTE, |tx| {
        tx.execute("INSERT INTO listening_events (account, device, event_id, at_ms, is_start, line) VALUES (?1, 1, ?2, 1, 1, 'x')", rusqlite::params![BOB as i64, format!("{:032x}", 2)])?;
        tx.execute("INSERT INTO listening_events (account, device, event_id, at_ms, is_start, line) VALUES (999, 1, 'too short', 1, 1, 'x')", [])?;
        Ok(((), true))
    });
    assert!(failed.is_err());
    assert_eq!(events(&keeper, BOB), 1);
    assert_eq!(count(&keeper, "SELECT starts FROM listening_totals WHERE account = ?1", BOB), 1);
    keeper.close();
}

#[test]
fn an_event_kept_after_a_copy_shows_the_copy_older_once_idle_time_gives_the_mark() {
    // Findings 6 and 7, for another slice's rows.
    let root = Root::new("write-data-mark");
    let ids = world(&root);
    let mut keeper = opened(&root, T0 + 2 * MINUTE);
    keeper.heard(ids.b1, T0 + 2 * MINUTE).unwrap();
    keeper.close();
    let copy = snapshot(&root, &["nexus.db"]);
    let mut keeper = opened(&root, T0 + 2 * MINUTE + 10_000);
    an_event(&mut keeper, BOB, ids.b1, 7, T0 + 2 * MINUTE + 10_000).unwrap();
    let due = keeper.mark_due().expect("the step is not yet marked");
    keeper.idle(due).unwrap();
    drop(keeper);
    put_by_hand(&root, &copy);
    let (keeper, started) = settled(&root, T0 + 9 * MINUTE);
    assert!(matches!(started, Started::Restored { .. }), "{started:?}");
    assert_eq!(events(&keeper, BOB), 0);
}

#[test]
fn an_events_step_cut_at_any_point_is_kept_whole_or_not_at_all() {
    let setup = Root::new("event-cut");
    let ids = world(&setup);
    at_every_point("an event kept", &setup, |root, cut| {
        let (keeper, _) = settled(root, T0 + 20 * MINUTE);
        let (kept, totals) = (events(&keeper, BOB), count(&keeper, "SELECT coalesce(sum(starts), 0) FROM listening_totals WHERE account = ?1", BOB));
        assert_eq!(kept, totals, "at {}: the count and the events disagree", cut.at);
        if cut.whole() || cut.points[..cut.at].iter().any(|point| point == "data: committed") {
            assert_eq!(kept, 1, "at {}", cut.at);
        }
        let _ = ids;
    });
}

#[test]
fn deleting_listening_data_takes_the_events_in_its_own_step_and_a_put_back_deletes_them_again() {
    let root = Root::new("events-life");
    let ids = world(&root);
    let mut keeper = opened(&root, T0 + 2 * MINUTE);
    for n in 0..3 {
        an_event(&mut keeper, BOB, ids.b1, n, T0 + 2 * MINUTE).unwrap();
    }
    an_event(&mut keeper, ALICE, ids.a1, 9, T0 + 2 * MINUTE).unwrap();
    keeper.close();
    let copy = snapshot(&root, &["nexus.db"]);
    let mut keeper = opened(&root, T0 + 3 * MINUTE);
    leave(&mut keeper, BOB, ids.b1, 5, 22, LeaveFor::DeleteHistory, T0 + 3 * MINUTE).unwrap();
    let held = fp(5);
    decide(&mut keeper, BOB, T0 + 3 * MINUTE, &[], |turn| turn.delete_history(bearer(ids.b1, &held))).unwrap().unwrap();
    // S22: the life moved in one step; the events go by the purge, in bounded turns after it.
    keeper.purge_all(T0 + 3 * MINUTE).unwrap();
    assert_eq!((events(&keeper, BOB), events(&keeper, ALICE)), (0, 1), "the events are gone after the purge");
    assert_eq!(count(&keeper, "SELECT count(*) FROM listening_totals WHERE account = ?1", BOB), 0);
    keeper.close();
    // The copy from before has them again: deleted again at the start that finds it (12.4
    // step 5; S22: no longer held until Bob deletes them himself, unable to record meanwhile).
    put_by_hand(&root, &copy);
    let (mut keeper, started) = settled(&root, T0 + 4 * MINUTE);
    assert!(matches!(started, Started::Restored { held: 1, .. }), "{started:?}");
    keeper.purge_all(T0 + 4 * MINUTE).unwrap();
    assert!(!state(&mut keeper, BOB).unwrap().history_held);
    assert_eq!((events(&keeper, BOB), events(&keeper, ALICE)), (0, 1), "deleted again by the restore, and only Bob's");
    assert_eq!(count(&keeper, "SELECT count(*) FROM listening_totals WHERE account = ?1", BOB), 0);
}

#[test]
fn diagnostics_past_their_age_go_in_idle_time_a_bounded_number_at_a_time() {
    let root = Root::new("diag-age");
    let ids = world(&root);
    let mut keeper = opened(&root, T0 + 2 * MINUTE);
    let now = T0 + 2 * MINUTE;
    keeper
        .write_data(now, |tx| {
            for n in 0..(keeper::EXPIRED_PER_IDLE + 3) {
                tx.execute(
                    "INSERT INTO diagnostic_reports (account, device, restore, request_id, received_ms, text) VALUES (?1, ?2, 0, ?3, ?4, 'a made-up report')",
                    rusqlite::params![BOB as i64, ids.b1 as i64, n.to_be_bytes().as_slice(), n],
                )?;
            }
            tx.execute(
                "INSERT INTO diagnostic_reports (account, device, restore, request_id, received_ms, text) VALUES (?1, ?2, 0, ?3, ?4, 'a recent one')",
                rusqlite::params![BOB as i64, ids.b1 as i64, (-1i64).to_be_bytes().as_slice(), now as i64],
            )?;
            Ok(((), true))
        })
        .unwrap();
    let reports = |keeper: &Keeper| count(keeper, "SELECT count(*) FROM diagnostic_reports WHERE account = ?1", BOB);
    keeper.idle(now).unwrap();
    assert_eq!(reports(&keeper), 4, "at most EXPIRED_PER_IDLE go at once");
    keeper.idle(now).unwrap();
    assert_eq!(reports(&keeper), 1, "the recent one stays");
    keeper.close();
}

#[test]
fn a_music_login_is_kept_only_with_its_own_account_and_count_and_its_internal_address() {
    use nexus_core::nexus::account::Name;
    use nexus_core::nexus::kept::{DataChange, Effects, Update};
    use nexus_core::nexus::music::{CredentialBinding, MusicInstallation, SealedCredential};
    let root = Root::new("music-login");
    world(&root);
    let mut keeper = opened(&root, T0 + 2 * MINUTE);
    let loaded = keeper.load(ALICE).unwrap();
    let (mut rows, mut apart) = (loaded.rows(), loaded.apart());
    rows.account.music_login = 1;
    apart.account.music_login = 1;
    let install = |account: u64, count: u64| MusicInstallation {
        binding: CredentialBinding {
            backend: keeper.backend(),
            account: AccountId::new(account).unwrap(),
            internal: "http://navidrome:4533".into(),
            name: Name::new("alice").unwrap(),
            count,
        },
        sealed: SealedCredential::from_bytes(&[7; 64]).unwrap(),
    };
    let effects = |install: MusicInstallation| Effects {
        high_water: keeper.clock(T0 + 2 * MINUTE).effective(),
        updates: vec![Update { apart_first: apart.clone(), data: rows.clone(), change: DataChange::InstallMusicLogin(install), music: None, apart_last: apart.clone() }],
    };
    let logins = |keeper: &Keeper| count(keeper, "SELECT count(*) FROM music_logins WHERE account = ?1", ALICE);
    let (wrong_account, wrong_count, right) = (effects(install(BOB, 1)), effects(install(ALICE, 2)), effects(install(ALICE, 1)));
    assert!(keeper.persist(&wrong_account, &[], T0 + 2 * MINUTE).is_err(), "sealed for another account");
    assert!(keeper.persist(&wrong_count, &[], T0 + 2 * MINUTE).is_err(), "sealed under another count");
    assert_eq!(logins(&keeper), 0, "nothing was kept by a refused one");
    assert_eq!(state(&mut keeper, ALICE).unwrap().music_login, 0);
    keeper.persist(&right, &[], T0 + 2 * MINUTE).unwrap();
    assert_eq!(logins(&keeper), 1);
    let (count_kept, internal): (i64, String) =
        keeper.data().connection().query_row("SELECT count, internal FROM music_logins WHERE account = ?1", [ALICE as i64], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
    assert_eq!((count_kept, internal.as_str()), (1, "http://navidrome:4533"));
    assert_eq!(state(&mut keeper, ALICE).unwrap().music_login, 1);
    keeper.close();
}

// ---- The write filter (the review of S3b, B) ----

fn description(keeper: &Keeper, device: u64) -> String {
    keeper.data().connection().query_row("SELECT name FROM devices WHERE id = ?1", [device as i64], |row| row.get(0)).unwrap()
}

fn verifier(keeper: &Keeper, account: u64) -> Option<[u8; 32]> {
    keeper.data().password(account).unwrap().map(|password| password.hash)
}

#[test]
fn a_refused_decision_that_still_touches_a_session_keeps_no_verifier_code_or_description_given_with_it() {
    let root = Root::new("filter-touch");
    let ids = world(&root);
    // Two hours on, past the hourly write of "last used": the refused change still writes.
    let now = T0 + 120 * MINUTE;
    let mut keeper = opened(&root, now);
    let (old, name, codes) = (verifier(&keeper, ALICE), description(&keeper, ids.a2), count(&keeper, "SELECT count(*) FROM codes WHERE account = ?1", BOB));
    let (held, chosen) = (fp(1), password(66));
    let removals = [Change::Password { account: BOB, password: None }, Change::Codes { account: BOB, keep: None }];
    for removal in &removals {
        let extra = [Change::Password { account: ALICE, password: Some(&chosen) }, removal.clone()];
        let answer = decide(&mut keeper, ALICE, now, &extra, |turn| turn.change_password(bearer(ids.a1, &held)));
        assert!(answer.is_err(), "a removal given by the caller was taken: {answer:?}");
    }
    let changes = keeper.data().meta().unwrap().changes;
    let extra = [
        Change::Password { account: ALICE, password: Some(&chosen) },
        Change::Describe { device: ids.a2, name: "renamed by a refused call", kind: "pc", version: "0" },
    ];
    let answer = decide(&mut keeper, ALICE, now, &extra, |turn| turn.change_password(bearer(ids.a1, &held))).unwrap();
    assert!(answer.is_err(), "the change had no grant");
    assert!(keeper.data().meta().unwrap().changes > changes, "the refused decision wrote nothing: the case does not hold");
    assert_eq!(verifier(&keeper, ALICE), old);
    assert_eq!(description(&keeper, ids.a2), name);
    assert_eq!(count(&keeper, "SELECT count(*) FROM codes WHERE account = ?1", BOB), codes);
    assert!(verifier(&keeper, BOB).is_some());
    keeper.close();
}

#[test]
fn exactly_one_verifier_for_a_change_and_only_the_live_code_for_a_reset() {
    let root = Root::new("filter-one");
    let ids = world(&root);
    let now = T0 + 4 * MINUTE;
    let mut keeper = opened(&root, now);
    leave(&mut keeper, ALICE, ids.a1, 1, 12, LeaveFor::ChangePassword, now).unwrap();
    let (held, first, second) = (fp(1), password(66), password(67));
    let old = verifier(&keeper, ALICE);
    let two = [Change::Password { account: ALICE, password: Some(&first) }, Change::Password { account: ALICE, password: Some(&second) }];
    assert!(decide(&mut keeper, ALICE, now, &two, |turn| turn.change_password(bearer(ids.a1, &held))).is_err(), "two verifiers were taken");
    assert_eq!(verifier(&keeper, ALICE), old);
    let other = [Change::Password { account: ALICE, password: Some(&first) }, Change::Password { account: BOB, password: Some(&second) }];
    assert!(decide(&mut keeper, ALICE, now, &other, |turn| turn.change_password(bearer(ids.a1, &held))).is_err(), "a verifier for another account was taken");
    let bob = verifier(&keeper, BOB);
    assert!(decide(&mut keeper, ALICE, now, &[], |turn| turn.change_password(bearer(ids.a1, &held))).is_err(), "a change with no verifier was kept");
    decide(&mut keeper, ALICE, now, &two[..1], |turn| turn.change_password(bearer(ids.a1, &held))).unwrap().unwrap();
    assert_eq!(verifier(&keeper, ALICE), Some(first.hash));
    assert_eq!(verifier(&keeper, BOB), bob);
    // A reset: only the live code the decision made, by its number and deadline.
    let purpose = admin_leave(&mut keeper, AdminAction::ResetPassword, BOB);
    leave(&mut keeper, ROOT, ids.root, 30, 32, purpose, now).unwrap();
    let live = |number| [Change::Code { account: BOB, number, code: &[46; 32], made_at: now, until: now + CODE_LIFETIME_MS }];
    assert!(administer(&mut keeper, &ids, AdminAction::ResetPassword, BOB, &live(99), now).is_err(), "a code under another number was taken");
    let late = [Change::Code { account: BOB, number: 2, code: &[46; 32], made_at: now, until: now + CODE_LIFETIME_MS + 1 }];
    assert!(administer(&mut keeper, &ids, AdminAction::ResetPassword, BOB, &late, now).is_err(), "a code with another deadline was taken");
    assert!(stored_code(&keeper, BOB, 46).is_none());
    administer(&mut keeper, &ids, AdminAction::ResetPassword, BOB, &live(2), now).unwrap();
    assert!(stored_code(&keeper, BOB, 46).is_some());
    keeper.close();
}

/// The review of S3b, 7: a step that changes a row carries the clock to the store first,
/// though a decision that changed none moved the running clock by less than a minute.
#[test]
fn a_row_written_carries_the_running_clock_to_the_store_first() {
    let root = Root::new("row-clock");
    let ids = world(&root);
    let mut keeper = opened(&root, T0 + 2 * MINUTE);
    keeper.heard(ids.a1, T0 + 2 * MINUTE).unwrap();
    let stored = store_of(&root).high_water;
    // A decision with no row to change, half a minute on from the store's clock: not written
    // (the minute's allowance a start adds is kept's, in this process alone, never written).
    let at = stored + MINUTE / 2;
    let held = fp(5);
    let _ = decide(&mut keeper, BOB, at, &[], |turn| turn.arrive(bearer(ids.b1, &held), Access::Read).map(|_| ())).unwrap();
    assert_eq!(store_of(&root).high_water, stored, "a decision with no row wrote the clock before its minute");
    // A device heard from at a time of its own: the running clock reaches the store first.
    keeper.heard(ids.b1, T0 + 3 * MINUTE).unwrap();
    assert_eq!(store_of(&root).high_water, at);
    let written = keeper.data().meta().unwrap().written_at;
    assert!(written <= at, "{written} > {at}");
    assert_eq!(last_heard(&keeper, ids.b1), Some(T0 + 3 * MINUTE), "the observation's own time is kept");
    keeper.close();
    // Ten starts in a row do not move the stored clock (core-fu's M1).
    for _ in 0..10 {
        opened(&root, T0).close();
    }
    assert_eq!(store_of(&root).high_water, at);
}

/// The re-review's 8: a link at the data's place is refused, never followed, and what it
/// points at is left as it is.
#[cfg(unix)]
#[test]
fn a_link_at_the_datas_place_is_refused_and_its_target_left_as_it_is() {
    use std::os::unix::fs::PermissionsExt;
    let root = Root::new("link");
    world(&root);
    let elsewhere = root.path.join("elsewhere.db");
    fs::rename(data::place(&root.data()), &elsewhere).unwrap();
    fs::set_permissions(&elsewhere, fs::Permissions::from_mode(0o644)).unwrap();
    std::os::unix::fs::symlink(&elsewhere, data::place(&root.data())).unwrap();
    let bytes = fs::read(&elsewhere).unwrap();
    let why = unlocked(|| Keeper::open(&root.state(), &root.data(), T0 + 5 * MINUTE)).err().unwrap();
    assert!(why.0.contains("is a link"), "{why}");
    assert_eq!(mode(&elsewhere), 0o644);
    assert_eq!(fs::read(&elsewhere).unwrap(), bytes);
    // A copy that is a link is refused too.
    fs::remove_file(data::place(&root.data())).unwrap();
    fs::rename(&elsewhere, data::place(&root.data())).unwrap();
    let nightly = copies::nightly(&root.data(), T0 + 6 * MINUTE).unwrap();
    let moved = root.path.join("copy-elsewhere.db");
    fs::rename(&nightly.path, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &nightly.path).unwrap();
    let why = unlocked(|| Keeper::open(&root.state(), &root.data(), T0 + 7 * MINUTE)).err().unwrap();
    assert!(why.0.contains("is a link"), "{why}");
}

/// The re-review's C, 3 and 4: a put-back cut after its plan is in the store goes on only
/// with the very copy it planned: never with another file waiting, other data in place, or
/// another backend's data at the wrong folder.
#[test]
fn a_put_back_under_way_goes_on_only_with_the_copy_it_planned() {
    let setup = Root::new("putback-which");
    let ids = world(&setup);
    let other = Root::new("putback-which-other");
    world(&other);
    copies::nightly(&setup.data(), T0 + 2 * MINUTE).unwrap();
    // The data goes on after the copy: it is not the copy.
    let mut keeper = opened(&setup, T0 + 3 * MINUTE);
    keeper.heard(ids.b1, T0 + 3 * MINUTE).unwrap();
    keeper.close();
    let dry = setup.copied("putback-which-dry");
    let (points, _) = child("put-back", &dry, 0, 0, None);
    let begun = points.iter().position(|point| point == "put-back: begun").expect("no point before the copy is put in place") + 1;
    let cut = |name: &str| {
        let root = setup.copied(name);
        let (_, ended) = child("put-back", &root, begun, 0, None);
        assert!(!ended);
        assert!(matches!(store_of(&root).pending, Some(compare::Pending::PutBack { .. })));
        root
    };
    let refused = |root: &Root, what: &str| {
        let live = fs::read(data::place(&root.data())).unwrap_or_default();
        let store = fs::read(apart::place(&root.state())).unwrap();
        let why = unlocked(|| Keeper::open(&root.state(), &root.data(), T0 + 20 * MINUTE)).err().unwrap_or_else(|| panic!("{what}: served"));
        let again = unlocked(|| keeper::put_back(&root.state(), &root.data(), &the_copy(root), T0 + 20 * MINUTE)).err().unwrap_or_else(|| panic!("{what}: the command went on"));
        assert_eq!(fs::read(data::place(&root.data())).unwrap_or_default(), live, "{what}: the data was changed");
        assert_eq!(fs::read(apart::place(&root.state())).unwrap(), store, "{what}: the store was changed");
        (why.0, again.0)
    };
    // Another file waiting in the copy's place.
    let root = cut("putback-which-swapped");
    fs::write(data::incoming(&root.data()), b"made up").unwrap();
    let (why, again) = refused(&root, "another file waiting");
    assert!(why.contains("not the copy it planned") && again.contains("not the copy it planned"), "{why} / {again}");
    // The copy gone, and the data it was to replace still in place.
    let root = cut("putback-which-incumbent");
    fs::remove_file(data::incoming(&root.data())).unwrap();
    let (why, _) = refused(&root, "the incumbent");
    assert!(why.contains("not the copy it planned"), "{why}");
    // The wrong folder at NEXUS_DATA: another backend's data, no copy waiting.
    let root = cut("putback-which-foreign");
    fs::remove_file(data::incoming(&root.data())).unwrap();
    for file in [data::FILE, "nexus.db-wal", "nexus.db-shm"] {
        let _ = fs::remove_file(root.data().join(file));
    }
    fs::copy(copies::nightly(&other.data(), T0 + 3 * MINUTE).unwrap().path, data::place(&root.data())).unwrap();
    let (why, again) = refused(&root, "another backend's data");
    assert!(why.contains("another backend's") && again.contains("another backend's"), "{why} / {again}");
    // And the copy planned, untouched: the start finishes it.
    let root = cut("putback-which-right");
    let (keeper, started) = settled(&root, T0 + 20 * MINUTE);
    assert_eq!(keeper.restore(), 1, "{started:?}");
}

/// The re-review's 10: at the edge of the store's room, what takes leave away is still
/// written, and what gives leave (a session) is refused.
#[test]
fn at_the_stores_edge_a_reset_is_written_and_a_sign_in_is_refused() {
    let root = Root::new("edge");
    let ids = world(&root);
    {
        let mut keeper = opened(&root, T0 + 2 * MINUTE);
        let purpose = admin_leave(&mut keeper, AdminAction::ResetPassword, BOB);
        leave(&mut keeper, ROOT, ids.root, 30, 32, purpose, T0 + 2 * MINUTE).unwrap();
        keeper.close();
    }
    // Tombstones of accounts long gone, to just past the room kept for growth.
    let mut big = store_of(&root);
    let mut tombstone = big.accounts[&BOB].clone();
    tombstone.apart.account.status = Status::Deleted;
    tombstone.apart.devices.clear();
    let mut number = 100;
    while apart::write_within(&root.state(), &big, apart::GROWTH_MAX_BYTES).is_ok() {
        let line = 300;
        for _ in 0..((apart::GROWTH_MAX_BYTES as usize - fs::metadata(apart::place(&root.state())).unwrap().len() as usize) / line / 2).max(50) {
            big.accounts.insert(number, tombstone.clone());
            number += 1;
        }
        big.next_account = number;
    }
    apart::write(&root.state(), &big).unwrap();
    let now = T0 + 3 * MINUTE;
    let mut keeper = opened(&root, now);
    assert!(sign_in(&mut keeper, ALICE, 15, 12, 9, now).is_err(), "a session was given past the room for growth");
    assert!(leave(&mut keeper, ALICE, ids.a1, 1, 12, LeaveFor::ChangePassword, now).is_err(), "a grant was given past the room for growth");
    let until = keeper.clock(now).effective() + CODE_LIFETIME_MS;
    administer(&mut keeper, &ids, AdminAction::ResetPassword, BOB, &[Change::Code { account: BOB, number: 2, code: &[47; 32], made_at: now, until }], now).unwrap();
    assert!(!reads(&mut keeper, BOB, ids.b1, 5, now), "the reset did not take Bob's session away");
    assert!(state(&mut keeper, BOB).unwrap().password_reset_required);
    keeper.close();
}

/// The audit of core-fu, M3: a session's kind is kept in its own column; a row without one
/// (written before the column) is an ended session, never an app's by default.
#[test]
fn a_session_row_without_its_kind_is_ended() {
    let root = Root::new("kind");
    let ids = world(&root);
    {
        let keeper = opened(&root, T0 + MINUTE);
        let kind: String = keeper.data().connection().query_row("SELECT kind FROM sessions WHERE device = ?1", [ids.a1 as i64], |row| row.get(0)).unwrap();
        assert_eq!(kind, "app");
        keeper.close();
    }
    let connection = rusqlite::Connection::open(data::place(&root.data())).unwrap();
    connection.execute("UPDATE sessions SET kind = NULL WHERE device = ?1", [ids.a1 as i64]).unwrap();
    drop(connection);
    let (mut keeper, _) = settled(&root, T0 + 2 * MINUTE);
    assert!(!reads(&mut keeper, ALICE, ids.a1, 1, T0 + 2 * MINUTE), "a session with no kind was taken for an app's");
}

/// The audit of core-fu, M3: the owner's recovery is an arm of its own: the old verifier and
/// every old code really go, and the new code's verifier is really kept, under kept's number.
#[test]
fn the_owners_recovery_keeps_only_the_new_code_and_no_password() {
    let root = Root::new("owner-recovery");
    let ids = world(&root);
    let now = T0 + 2 * MINUTE;
    let mut keeper = opened(&root, now);
    let mut account = keeper.load(ALICE).unwrap();
    let verifier = Fingerprint::from_bytes([48; SECRET_BYTES]);
    let code = account.owner_recover(keeper.clock(now), verifier).apply(|effects| keeper.persist(effects, &[], now)).unwrap().unwrap();
    assert_eq!(keeper.data().password(ALICE).unwrap(), None, "the old verifier is still kept");
    let kept: Vec<(i64, Vec<u8>)> = {
        let mut statement = keeper.data().connection().prepare("SELECT number, code FROM codes WHERE account = ?1").unwrap();
        statement.query_map([ALICE as i64], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(kept, vec![(code.number as i64, vec![48; 32])]);
    assert_eq!(readers(&mut keeper, &ids, now).iter().filter(|&&session| session == 1 || session == 3).count(), 0, "her sessions are still kept");
    keeper.close();
}

// ---- Requests through the server (S13): the authority the store keeps apart ----

const LIDARR: &str = "http://lidarr.example.test:8686";
const LIDARR_KEY: &str = "a-made-up-lidarr-key";

fn lidarr_address(text: &str) -> nexus_core::nexus::admin::InternalAddress {
    nexus_core::nexus::admin::InternalAddress::new(text).unwrap()
}

/// The admin's grant for a change to the backend or an account, then the change; the grant
/// was given before (`grant_for`).
fn grant_for(keeper: &mut Keeper, ids: &Ids, action: AdminAction, target: AdminTarget, now: u64) -> Result<(), Failed> {
    leave(keeper, ROOT, ids.root, 30, 32, LeaveFor::Admin { action, target }, now)
}

/// The admin switches `account`'s requests to `enabled`, under the switch's revision now.
fn switch_requests(keeper: &mut Keeper, ids: &Ids, account: u64, enabled: bool, now: u64) -> Result<(), Failed> {
    let revision = keeper.requests_switch(account)?.revision;
    let mut other = keeper.load(account)?;
    let held = fp(30);
    let (restore, clock) = (keeper.restore(), keeper.clock(now));
    let mut root = keeper.load(ROOT)?;
    root.request(restore, clock, |turn| turn.set_requests_enabled(bearer(ids.root, &held), AccountId::new(account).unwrap(), enabled, revision, Some(&mut other)))
        .apply(|effects| keeper.persist(effects, &[], now))?
        .map_err(failed)
}

/// The admin sets the Lidarr key (`NEXUS_LIDARR` is `LIDARR`), under the binding now.
fn set_lidarr_key(keeper: &mut Keeper, ids: &Ids, key: &str, now: u64) -> Result<(), Failed> {
    use nexus_core::nexus::admin::{LidarrKey, LidarrSealingKey};
    let binding = keeper.lidarr(Some(&lidarr_address(LIDARR)))?.binding.unwrap();
    let key = LidarrKey::new(key).unwrap();
    let sealing = LidarrSealingKey::new(keeper.seal_key());
    let held = fp(30);
    let (restore, clock) = (keeper.restore(), keeper.clock(now));
    let mut root = keeper.load(ROOT)?;
    root.request(restore, clock, |turn| turn.set_lidarr(bearer(ids.root, &held), &binding, &key, &sealing, [9; 24]))
        .apply(|effects| keeper.persist(effects, &[], now))?
        .map_err(failed)
}

/// The key the store opens for `LIDARR` now, if any.
fn lidarr_key(keeper: &mut Keeper) -> Option<String> {
    use nexus_core::nexus::admin::LidarrSealingKey;
    let found = keeper.lidarr(Some(&lidarr_address(LIDARR))).unwrap();
    let (binding, sealed) = (found.binding?, found.sealed?);
    LidarrSealingKey::new(keeper.seal_key()).open(&binding, &sealed).map(|key| key.expose().to_string())
}

#[test]
fn a_switch_for_requests_cut_at_any_point_holds_once_the_store_has_it_and_a_put_back_never_reverts_it() {
    let setup = Root::new("requests-switch");
    let ids = world(&setup);
    let copy = snapshot(&setup, &["nexus.db"]);
    {
        let mut keeper = opened(&setup, T0 + 4 * MINUTE);
        assert_eq!(keeper.requests_switch(BOB).unwrap(), keeper::RequestsSwitch { enabled: true, revision: 0 });
        let target = keeper.load(BOB).unwrap().state().admin_target();
        grant_for(&mut keeper, &ids, AdminAction::SetRequests { enabled: false, revision: 0 }, target, T0 + 4 * MINUTE).unwrap();
        keeper.close();
    }
    at_every_point("requests switched off", &setup, |root, cut| {
        let (keeper, _) = settled(root, T0 + 6 * MINUTE);
        let switch = keeper.requests_switch(BOB).unwrap();
        let done = cut.took() || cut.whole();
        assert_eq!(switch, keeper::RequestsSwitch { enabled: !done, revision: u64::from(done) }, "at {}", cut.at);
        assert_eq!(keeper.requests_switch(ALICE).unwrap().enabled, true, "at {}", cut.at);
        keeper.close();
        if cut.whole() {
            // A copy of the data from before it, put back: the switch stays as the store has it.
            put_by_hand(root, &copy);
            let (keeper, started) = settled(root, T0 + 7 * MINUTE);
            assert!(matches!(started, Started::Restored { .. }), "{started:?}");
            assert_eq!(keeper.requests_switch(BOB).unwrap(), keeper::RequestsSwitch { enabled: false, revision: 1 });
        }
    });
    // A grant under a revision no longer the switch's is spent on nothing.
    let mut keeper = opened(&setup, T0 + 8 * MINUTE);
    switch_requests(&mut keeper, &ids, BOB, false, T0 + 8 * MINUTE).unwrap();
    assert_eq!(keeper.requests_switch(BOB).unwrap().revision, 1);
    let target = keeper.load(BOB).unwrap().state().admin_target();
    grant_for(&mut keeper, &ids, AdminAction::SetRequests { enabled: true, revision: 0 }, target, T0 + 8 * MINUTE).unwrap();
    assert!(switch_requests(&mut keeper, &ids, BOB, true, T0 + 8 * MINUTE).is_err(), "a grant for an old revision switched requests");
    keeper.close();
}

#[test]
fn the_lidarr_key_cut_at_any_point_is_kept_once_the_store_has_it_survives_a_put_back_and_dies_with_its_address() {
    use nexus_core::nexus::admin::LidarrKey;
    let setup = Root::new("lidarr-key");
    let ids = world(&setup);
    let copy = snapshot(&setup, &["nexus.db"]);
    {
        let mut keeper = opened(&setup, T0 + 4 * MINUTE);
        let binding = keeper.lidarr(Some(&lidarr_address(LIDARR))).unwrap().binding.unwrap();
        assert_eq!(binding.revision, 1, "the address first seen moves the revision on");
        let key = LidarrKey::new(LIDARR_KEY).unwrap();
        let action = AdminAction::SetLidarr { fingerprint: key.fingerprint().clone(), address: binding.address.clone(), revision: binding.revision };
        grant_for(&mut keeper, &ids, action, AdminTarget::Backend, T0 + 4 * MINUTE).unwrap();
        keeper.close();
    }
    at_every_point("a Lidarr key set", &setup, |root, cut| {
        let (mut keeper, _) = settled(root, T0 + 6 * MINUTE);
        let done = cut.took() || cut.whole();
        assert_eq!(lidarr_key(&mut keeper).is_some(), done, "at {}", cut.at);
        if done {
            assert_eq!(lidarr_key(&mut keeper).as_deref(), Some(LIDARR_KEY));
        }
        keeper.close();
        if cut.whole() {
            put_by_hand(root, &copy);
            let (mut keeper, started) = settled(root, T0 + 7 * MINUTE);
            assert!(matches!(started, Started::Restored { .. }), "{started:?}");
            assert_eq!(lidarr_key(&mut keeper).as_deref(), Some(LIDARR_KEY), "a put-back lost the key");
            // The address changed, then set back: the key it had is not revived.
            assert!(keeper.lidarr(Some(&lidarr_address("http://other.example.test:8686"))).unwrap().sealed.is_none());
            assert_eq!(lidarr_key(&mut keeper), None, "an old key came back with its address");
            assert!(keeper.lidarr(None).unwrap().binding.is_none());
            keeper.close();
        }
    });
}

#[test]
fn the_requests_tables_take_s13s_rows_through_the_one_writer() {
    let root = Root::new("requests-tables");
    world(&root);
    let mut keeper = opened(&root, T0 + 2 * MINUTE);
    keeper
        .write_data(T0 + 2 * MINUTE, |tx| {
            tx.execute("INSERT INTO requests_jobs (id, restore, account, session, request, change, work) VALUES (1, 0, ?1, 5, x'01', x'02', x'03')", [BOB as i64])?;
            tx.execute("INSERT INTO requests_lines (job, line, progress) VALUES (1, 0, 'asked')", [])?;
            tx.execute("INSERT INTO requests_owners (binding, account, release, asked_ms, metadata, placed) VALUES (x'aa', ?1, 'release-1', 1, x'01', 1)", [BOB as i64])?;
            tx.execute("INSERT INTO requests_owners (binding, account, release, asked_ms, metadata) VALUES (x'bb', ?1, 'release-1', 1, x'01')", [BOB as i64])?;
            tx.execute("INSERT INTO requests_way_back (binding, artist, artist_key, setting) VALUES (x'aa', 7, 'a-musicbrainz-id', 'monitored')", [])?;
            Ok(((), true))
        })
        .unwrap();
    let count_all = |keeper: &Keeper, table: &str| -> i64 { keeper.data().connection().query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row.get(0)).unwrap() };
    assert_eq!((count_all(&keeper, "requests_jobs"), count_all(&keeper, "requests_lines"), count_all(&keeper, "requests_owners"), count_all(&keeper, "requests_way_back")), (1, 1, 2, 1));
    // The same artist at the same Lidarr twice is refused, all of the step with it.
    let twice = keeper.write_data(T0 + 2 * MINUTE, |tx| {
        tx.execute("INSERT INTO requests_lines (job, line, progress) VALUES (1, 1, 'asked')", [])?;
        tx.execute("INSERT INTO requests_way_back (binding, artist, artist_key, setting) VALUES (x'aa', 7, 'another', 'x')", [])?;
        Ok(((), true))
    });
    assert!(twice.is_err());
    assert_eq!(count_all(&keeper, "requests_lines"), 1);
    // A placement once recorded is ORed, never cleared: a later ask that only joined the
    // history cannot take the right to remove away, and an attempt to clear it fails whole.
    let placed = |keeper: &Keeper, binding: &str| -> i64 {
        keeper.data().connection().query_row(&format!("SELECT placed FROM requests_owners WHERE binding = x'{binding}' AND account = ?1"), [BOB as i64], |row| row.get(0)).unwrap()
    };
    keeper
        .write_data(T0 + 3 * MINUTE, |tx| {
            tx.execute(
                "INSERT INTO requests_owners (binding, account, release, asked_ms, metadata, placed) VALUES (x'aa', ?1, 'release-1', 2, x'02', 0)
                 ON CONFLICT (binding, account, release) DO UPDATE SET placed = max(placed, excluded.placed), metadata = excluded.metadata, asked_ms = excluded.asked_ms",
                [BOB as i64],
            )?;
            Ok(((), true))
        })
        .unwrap();
    assert_eq!((placed(&keeper, "aa"), placed(&keeper, "bb")), (1, 0));
    let cleared = keeper.write_data(T0 + 3 * MINUTE, |tx| {
        tx.execute("UPDATE requests_owners SET placed = 0 WHERE binding = x'aa'", [])?;
        Ok(((), true))
    });
    assert!(cleared.is_err(), "a recorded placement was cleared");
    assert_eq!(placed(&keeper, "aa"), 1);

    keeper.close();
}

// ---- The data's forms carried forward (the backend is live since `4097756`) ----

/// Form 1 is exactly what the deployed `4097756` creates: its text, kept as a fixture.
#[test]
fn form_1_is_exactly_what_the_deployed_build_creates() {
    let deployed = include_str!("fixtures/form-1-4097756.sql");
    assert_eq!(data::MIGRATIONS[0].form, 1);
    assert_eq!(format!("{}\n", data::MIGRATIONS[0].sql.trim_start_matches('\n').trim_end_matches('\n')), deployed, "form 1 was edited: add a step instead");
}

/// The form's table columns and its named objects, with index and trigger definitions.
fn shape(connection: &rusqlite::Connection) -> Vec<String> {
    let objects: Vec<(String, String, Option<String>)> = {
        let mut statement = connection.prepare(
            "SELECT type, name, CASE WHEN type IN ('index', 'trigger') THEN sql END
             FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name",
        ).unwrap();
        statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap().map(Result::unwrap).collect()
    };
    let mut out = Vec::new();
    for (kind, name, definition) in objects {
        out.push(format!("{kind} {name}"));
        if let Some(definition) = definition {
            out.push(definition);
        }
        if kind == "table" {
            let mut statement = connection.prepare(&format!("PRAGMA table_xinfo({name})")).unwrap();
            let columns: Vec<String> = statement
                .query_map([], |row| Ok(format!("  {} {} notnull={} default={:?} pk={}", row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, i64>(3)?, row.get::<_, Option<String>>(4)?, row.get::<_, i64>(5)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            out.extend(columns);
        }
    }
    out
}

#[test]
fn schema_shape_detects_redefined_indexes_and_triggers() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection.execute_batch(
        "CREATE TABLE rows (number INTEGER);
         CREATE INDEX by_number ON rows(number);
         CREATE TRIGGER keep_row AFTER INSERT ON rows BEGIN SELECT 1; END;",
    ).unwrap();
    let original = shape(&connection);
    connection.execute_batch("DROP INDEX by_number; CREATE INDEX by_number ON rows(number) WHERE number > 0;").unwrap();
    let new_index = shape(&connection);
    assert_ne!(new_index, original);
    connection.execute_batch("DROP TRIGGER keep_row; CREATE TRIGGER keep_row AFTER INSERT ON rows BEGIN SELECT 2; END;").unwrap();
    assert_ne!(shape(&connection), new_index);
}

fn form_of(root: &Root) -> i64 {
    let connection = rusqlite::Connection::open(data::place(&root.data())).unwrap();
    connection.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap()
}

/// A world as the deployed build would hold it: made, with an account's music login, events,
/// a Diagnostics report and an asked release; then its data taken back to form 1 exactly (the
/// shape a fresh form-1 database has, which is `4097756`'s).
fn a_deployed_world(root: &Root) -> Ids {
    use nexus_core::nexus::account::Name;
    use nexus_core::nexus::kept::{DataChange, Effects, Update};
    use nexus_core::nexus::music::{CredentialBinding, MusicInstallation, SealedCredential};
    let ids = world(root);
    let mut keeper = opened(root, T0 + 2 * MINUTE);
    let loaded = keeper.load(ALICE).unwrap();
    let (mut rows, mut apart) = (loaded.rows(), loaded.apart());
    rows.account.music_login = 1;
    apart.account.music_login = 1;
    let install = MusicInstallation {
        binding: CredentialBinding { backend: keeper.backend(), account: AccountId::new(ALICE).unwrap(), internal: "http://navidrome:4533".into(), name: Name::new("alice").unwrap(), count: 1 },
        sealed: SealedCredential::from_bytes(&[7; 64]).unwrap(),
    };
    let effects = Effects { high_water: keeper.clock(T0 + 2 * MINUTE).effective(), updates: vec![Update { apart_first: apart.clone(), data: rows, change: DataChange::InstallMusicLogin(install), music: None, apart_last: apart }] };
    keeper.persist(&effects, &[], T0 + 2 * MINUTE).unwrap();
    for n in 0..3 {
        an_event(&mut keeper, ALICE, ids.a1, n, T0 + 2 * MINUTE).unwrap();
    }
    keeper
        .write_data(T0 + 2 * MINUTE, |tx| {
            tx.execute("INSERT INTO diagnostic_reports (account, device, restore, request_id, received_ms, text) VALUES (?1, ?2, 0, x'0102030405060708', ?3, 'a made-up report')", rusqlite::params![ALICE as i64, ids.a1 as i64, (T0 + 2 * MINUTE) as i64])?;
            tx.execute("INSERT INTO requests_owners (binding, account, release, asked_ms, metadata) VALUES (x'aa', ?1, 'release-1', 1, x'01')", [BOB as i64])?;
            Ok(((), true))
        })
        .unwrap();
    keeper.close();
    let connection = rusqlite::Connection::open(data::place(&root.data())).unwrap();
    let fresh = Root::new(&format!("{}-fresh", root.path.file_name().unwrap().to_string_lossy()));
    Data::create_with(&fresh.data(), &BackendId::from_bytes([1; 16]), T0, &data::MIGRATIONS[..1]).unwrap().close();
    let deployed = data::place(&fresh.data());
    connection.execute("ATTACH DATABASE ?1 AS deployed", [deployed.to_str().unwrap()]).unwrap();

    // Undo additions by comparing the seeded database with form 1, rather
    // than maintaining a second list of the changes made by each migration.
    connection.execute_batch("PRAGMA foreign_keys = OFF").unwrap();
    let additions: Vec<(String, String)> = {
        let mut query = connection.prepare(
            "SELECT actual.type, actual.name FROM main.sqlite_schema AS actual
             WHERE actual.name NOT LIKE 'sqlite_%'
               AND actual.type IN ('trigger', 'view', 'index', 'table')
               AND NOT EXISTS (SELECT 1 FROM deployed.sqlite_schema AS original
                               WHERE original.type = actual.type AND original.name = actual.name)
             ORDER BY CASE actual.type WHEN 'trigger' THEN 0 WHEN 'view' THEN 1 WHEN 'index' THEN 2 ELSE 3 END",
        ).unwrap();
        query.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap().map(Result::unwrap).collect()
    };
    let quote = |name: &str| format!(r#""{}""#, name.replace('"', r#""""#));
    let undo = |sql: &str| connection.execute_batch(sql)
        .unwrap_or_else(|error| panic!("the deployed fixture cannot undo a later form: {sql}: {error}"));
    for (kind, name) in additions {
        undo(&format!("DROP {kind} main.{}", quote(&name)));
    }

    let columns: Vec<(String, String)> = {
        let mut query = connection.prepare(
            "SELECT original.name, added.name FROM deployed.sqlite_schema AS original
             JOIN pragma_table_xinfo(original.name, 'main') AS added
             WHERE original.type = 'table' AND original.name NOT LIKE 'sqlite_%'
               AND NOT EXISTS (SELECT 1 FROM pragma_table_xinfo(original.name, 'deployed') AS prior
                               WHERE prior.name = added.name)
             ORDER BY original.name, added.cid DESC",
        ).unwrap();
        query.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap().map(Result::unwrap).collect()
    };
    for (table, column) in columns {
        undo(&format!("ALTER TABLE main.{} DROP COLUMN {}", quote(&table), quote(&column)));
    }
    connection.execute_batch("DETACH DATABASE deployed; PRAGMA user_version = 1; PRAGMA journal_mode = DELETE;").unwrap();
    let made = rusqlite::Connection::open(deployed).unwrap();
    assert_eq!(shape(&connection), shape(&made), "the fixture is not form 1's shape");
    ids
}

fn before_form_copies(root: &Root) -> usize {
    fs::read_dir(copies::folder(&root.data())).map(|entries| entries.flatten().filter(|entry| entry.file_name().to_string_lossy().starts_with("before-form-")).count()).unwrap_or(0)
}

#[test]
fn a_database_of_the_deployed_form_is_brought_forward_whole_and_works() {
    let root = Root::new("deployed");
    let ids = a_deployed_world(&root);
    assert_eq!(form_of(&root), 1);
    let (mut keeper, started) = settled(&root, T0 + 3 * MINUTE);
    assert_eq!(started, Started::Ready, "the data was taken for older than the store");
    assert_eq!(form_of(&root), data::FORM);
    assert_eq!(before_form_copies(&root), 1, "no copy was made before the change of form");
    // Everything is there and works.
    assert_eq!(readers(&mut keeper, &ids, T0 + 3 * MINUTE), [30, 1, 3, 5]);
    sign_in(&mut keeper, ALICE, 15, 12, 8, T0 + 3 * MINUTE).unwrap();
    assert_eq!(events(&keeper, ALICE), 3);
    assert_eq!(count(&keeper, "SELECT starts FROM listening_totals WHERE account = ?1", ALICE), 3);
    assert_eq!(count(&keeper, "SELECT count(*) FROM diagnostic_reports WHERE account = ?1", ALICE), 1);
    let (login, sealed): (i64, Vec<u8>) = keeper.data().connection().query_row("SELECT count, sealed FROM music_logins WHERE account = ?1", [ALICE as i64], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
    assert_eq!((login, sealed), (1, vec![7; 64]), "the sealed music login is not as it was");
    assert_eq!(state(&mut keeper, ALICE).unwrap().music_login, 1);
    let (metadata, placed): (Vec<u8>, i64) = keeper.data().connection().query_row("SELECT metadata, placed FROM requests_owners WHERE account = ?1", [BOB as i64], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
    assert_eq!((metadata, placed), (Vec::new(), 0), "a release asked before form 2 gives no right to take it off");
    keeper.close();
    // A second start changes nothing more.
    let (_, again) = settled(&root, T0 + 4 * MINUTE);
    assert_eq!((again, form_of(&root), before_form_copies(&root)), (Started::Ready, data::FORM, 1));
}

#[test]
fn bringing_the_form_forward_cut_at_any_point_leaves_the_old_form_whole_or_the_new() {
    let setup = Root::new("forward");
    a_deployed_world(&setup);
    let expected: Vec<_> = data::MIGRATIONS.iter().enumerate().map(|(index, step)| {
        let model = Root::new(&format!("forward-form-{}", step.form));
        Data::create_with(&model.data(), &BackendId::from_bytes([1; 16]), T0, &data::MIGRATIONS[..=index])
            .unwrap().close();
        let connection = rusqlite::Connection::open(data::place(&model.data())).unwrap();
        (step.form, shape(&connection))
    }).collect();
    at_every_point("the form brought forward", &setup, |root, cut| {
        let found = {
            let connection = rusqlite::Connection::open(data::place(&root.data())).unwrap();
            (connection.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0)).unwrap(), shape(&connection))
        };
        let (_, schema) = expected.iter().find(|(form, _)| *form == found.0)
            .unwrap_or_else(|| panic!("at {}: unknown form {}", cut.at, found.0));
        assert_eq!(&found.1, schema, "at {}: form {}, not whole", cut.at, found.0);
        let (keeper, _) = settled(root, T0 + 20 * MINUTE);
        assert_eq!(form_of(root), data::FORM, "at {}", cut.at);
        assert_eq!(count(&keeper, "SELECT count(*) FROM requests_owners WHERE account = ?1", BOB), 1, "at {}", cut.at);
        keeper.close();
    });
}

#[test]
fn a_copy_of_the_deployed_form_put_back_is_brought_forward_and_a_newer_one_refused() {
    let root = Root::new("put-back-form");
    let ids = a_deployed_world(&root);
    let old_copy = root.path.join("deployed-copy.db");
    fs::copy(data::place(&root.data()), &old_copy).unwrap();
    settled(&root, T0 + 3 * MINUTE).0.close();
    unlocked(|| keeper::put_back(&root.state(), &root.data(), &old_copy, T0 + 4 * MINUTE)).unwrap();
    let (mut keeper, _) = settled(&root, T0 + 5 * MINUTE);
    assert_eq!(form_of(&root), data::FORM);
    assert_eq!(events(&keeper, ALICE), 3);
    sign_in(&mut keeper, ALICE, 15, 12, 8, T0 + 5 * MINUTE).unwrap();
    keeper.close();
    // A copy of a form this program does not know: refused, nothing changed.
    let newer = root.path.join("newer-copy.db");
    fs::copy(&old_copy, &newer).unwrap();
    rusqlite::Connection::open(&newer).unwrap().execute_batch(&format!("PRAGMA user_version = {};", data::FORM + 1)).unwrap();
    let (live, store) = (fs::read(data::place(&root.data())).unwrap(), fs::read(apart::place(&root.state())).unwrap());
    let why = unlocked(|| keeper::put_back(&root.state(), &root.data(), &newer, T0 + 6 * MINUTE)).err().unwrap();
    assert!(why.0.contains("newer Nexus server") && why.0.contains("Nothing was changed"), "{why}");
    assert_eq!((fs::read(data::place(&root.data())).unwrap(), fs::read(apart::place(&root.state())).unwrap()), (live, store));
    let _ = ids;
}

#[test]
fn form_5_music_login_survives_form_6_and_form_5_cannot_open_the_new_store() {
    let root = Root::new("navidrome-form");
    let backend = BackendId::from_bytes([12; 16]);
    let old = &data::MIGRATIONS[..5];
    Data::create_with(&root.data(), &backend, T0, old).unwrap().close();
    let path = data::place(&root.data());
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection.execute_batch(
        "INSERT INTO accounts (number, email, shown, life, status, password_changes, reset_required,
            code_used, admin, music_login, music_managed, history_held, revision)
         VALUES (1, 'listener@example.test', 'Listener', 0, 'on', 0, 0, 0, 0, 1, 0, 0, 0);
         INSERT INTO music_logins (account, count, name, sealed, internal)
         VALUES (1, 1, 'listener', x'012345', 'http://music.example.test');",
    ).unwrap();
    drop(connection);
    let current = &data::MIGRATIONS[..6];
    let data::Opened::Open(upgraded) = Data::open_with(&root.data(), T0 + MINUTE, current).unwrap() else { panic!("missing data"); };
    assert_eq!(upgraded.form().unwrap(), 6);
    let retained: (String, Vec<u8>, Option<String>, Option<Vec<u8>>) = upgraded.connection().query_row(
        "SELECT name, sealed, navidrome_id, navidrome_owner FROM music_logins WHERE account = 1",
        [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).unwrap();
    assert_eq!(retained, ("listener".into(), vec![1, 35, 69], None, None));
    upgraded.close();
    assert_eq!(before_form_copies(&root), 1);
    let bytes = fs::read(&path).unwrap();
    assert!(Data::open_with(&root.data(), T0 + 2 * MINUTE, old).is_err());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    let data::Opened::Open(again) = Data::open_with(&root.data(), T0 + 3 * MINUTE, current).unwrap() else { panic!("missing data"); };
    again.close();
    assert_eq!(before_form_copies(&root), 1);
    let compact = |sql: &str| sql.split_ascii_whitespace().collect::<Vec<_>>().join(" ");
    assert_eq!(compact(data::MIGRATIONS[5].sql), compact(include_str!("fixtures/form-6-navidrome.sql")));
}


#[test]
fn form_6_events_survive_form_7_and_form_6_refuses_the_new_store() {
    let root = Root::new("start-genre-form");
    let backend = BackendId::from_bytes([12; 16]);
    let prior = &data::MIGRATIONS[..6];
    Data::create_with(&root.data(), &backend, T0, prior).unwrap().close();
    let path = data::place(&root.data());
    let row = |db: &rusqlite::Connection| db.query_row(
        "SELECT line FROM listening_events WHERE row_id = 1", [], |row| row.get::<_, String>(0),
    ).unwrap();
    let original = rusqlite::Connection::open(&path).unwrap();
    original.execute_batch(include_str!("fixtures/form-6-listening.sql")).unwrap();
    let line = row(&original);
    drop(original);

    let data::Opened::Open(upgraded) = Data::open(&root.data(), T0 + MINUTE).unwrap() else { panic!("missing data"); };
    assert_eq!(upgraded.form().unwrap(), 7);
    assert_eq!(row(upgraded.connection()), line);
    let event = nexus_core::nexus::events::Placed::read(line.as_bytes()).unwrap();
    assert!(matches!(event.record().kind(), nexus_core::nexus::events::Kind::Start { genres, .. } if genres.is_empty()));
    upgraded.close();
    assert_eq!(before_form_copies(&root), 1);
    let bytes = fs::read(&path).unwrap();
    let error = Data::open_with(&root.data(), T0 + 2 * MINUTE, prior).err().unwrap();
    assert!(error.contains("in form 7") && error.contains("knows form 6"));
    assert_eq!(fs::read(&path).unwrap(), bytes);
    let data::Opened::Open(again) = Data::open(&root.data(), T0 + 3 * MINUTE).unwrap() else { panic!("missing data"); };
    assert_eq!(row(again.connection()), line);
    again.close();
    assert_eq!(before_form_copies(&root), 1);
}


#[test]
fn the_nightly_job_expires_migration_copies_at_seven_nights_on_the_test_clock() {
    let root = Root::new("start-genre-copy-age");
    let old = &data::MIGRATIONS[..6];
    let data_dir = root.data();
    Data::create_with(&data_dir, &BackendId::from_bytes([12; 16]), T0, old).unwrap().close();
    let connection = rusqlite::Connection::open(data::place(&data_dir)).unwrap();
    connection.execute_batch(include_str!("fixtures/form-6-listening.sql")).unwrap();
    drop(connection);
    let migrated_at = T0 + MINUTE;
    let data::Opened::Open(upgraded) = Data::open(&data_dir, migrated_at).unwrap() else { panic!("missing store") };
    assert_eq!(upgraded.form().unwrap(), 7);
    upgraded.close();

    let copy_dir = copies::folder(&data_dir);
    let rollback = copy_dir.join(format!("before-form-7-6-{migrated_at}.db"));
    let former = copy_dir.join(format!("before-form-6-5-{T0}.db"));
    let other = copy_dir.join(format!("replaced-1-{T0}.db"));
    let unknown = copy_dir.join(format!("before-form-7-5-{T0}.db"));
    for path in [&former, &other, &unknown] {
        fs::copy(&rollback, path).unwrap();
    }

    let expires = migrated_at + 7 * copies::EVERY_MS;
    copies::nightly(&data_dir, T0).unwrap();
    assert!(rollback.exists(), "a clock moving backwards must keep the rollback copy");
    copies::nightly(&data_dir, expires - 1).unwrap();
    assert!(rollback.exists(), "the only rollback copy remains until seven full nights");
    assert!(!former.exists(), "older pre-migration copies are retired too");
    copies::nightly(&data_dir, expires).unwrap();
    assert!(!rollback.exists(), "exactly seven nights is enough to retire the pre-migration copy");
    assert!(other.exists() && unknown.exists());
}
