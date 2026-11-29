//! Secrets and the one in-progress native operation, kept in the apart store.
//! The local ownership ID commits in the same SQLite transaction as the music login.

use std::collections::BTreeMap;

use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce, aead::{Aead, Payload}};
use nexus_core::nexus::{
    account::{AccountId, Name},
    admin::NavidromeProblem,
    kept::{DataChange, Effects, MusicRecovery, Status, Update},
    music::{CredentialBinding, MusicInstallation, NONCE_BYTES, SealingKey},
};
use hmac::{Hmac, KeyInit as MacKeyInit, Mac};
use rusqlite::OptionalExtension;
use sha2::Sha256;
use subtle::ConstantTimeEq;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::{data::Change, keeper::Keeper};

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    pub revision: u64,
    // Read the original single in-flight entry on an upgrade from S20's first cut.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work: Option<Work>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub jobs: BTreeMap<u64, Work>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub outcomes: BTreeMap<u64, Outcome>,
}

impl Settings {
    pub fn queue(&mut self, work: Work) {
        self.outcomes.remove(&work.account);
        self.jobs.insert(work.account, work);
    }

    pub fn settle(&mut self, work: &Work, problem: Option<NavidromeProblem>, now: u64) {
        self.jobs.remove(&work.account);
        self.note(work.account, Some(work.username.clone()), work.closing(), work.retain_user && problem.is_none(), problem, now);
    }

    pub fn note(&mut self, account: u64, username: Option<String>, cutoff: bool, retained: bool, problem: Option<NavidromeProblem>, now: u64) {
        if self.outcomes.len() >= 100 && !self.outcomes.contains_key(&account)
            && let Some((&oldest, _)) = self.outcomes.iter().min_by_key(|(_, outcome)| outcome.at) {
            self.outcomes.remove(&oldest);
        }
        self.outcomes.insert(account, Outcome { username, cutoff, retained, problem, at: now });
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Outcome {
    pub username: Option<String>,
    pub cutoff: bool,
    pub retained: bool,
    pub problem: Option<NavidromeProblem>,
    at: u64,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Admin {
    pub internal: String,
    pub name: String,
    pub sealed: Vec<u8>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Work {
    pub account: u64,
    pub restore: u64,
    pub count: u64,
    pub internal: String,
    pub username: String,
    pub kind: WorkKind,
    #[serde(default)]
    pub cutoff: bool,
    #[serde(default)]
    pub retain_user: bool,
    #[serde(default)]
    pub failures: u8,
    #[serde(default)]
    pub due: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cutoff_since: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_problem: Option<NavidromeProblem>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum WorkKind {
    Create { name: String, email: String, candidate: Vec<u8>, user_id: Option<String> },
    Renew { user_id: String, candidate: Vec<u8>, switching_off: bool },
    Remove { user_id: String },
}

const ADMIN_SECRET: &str = "administrator password";
const WORK_SECRET: &str = "pending user password";

impl Admin {
    pub fn saved(keeper: &Keeper) -> Result<Option<Self>, ()> {
        let revision = i64::try_from(keeper.navidrome().revision).map_err(|_| ())?;
        keeper.data().connection().query_row(
            "SELECT internal, name, sealed FROM navidrome_admin WHERE revision = ?1", [revision],
            |row| Ok(Self { internal: row.get(0)?, name: row.get(1)?, sealed: row.get(2)? }),
        ).optional().map_err(|_| ())
    }

    pub fn save(keeper: &mut Keeper, revision: u64, internal: &str, name: &str, password: &str, now: u64) -> Result<(), ()> {
        let binding = binding(keeper, ADMIN_SECRET, revision, 0, internal, name);
        let sealed = seal(&Zeroizing::new(keeper.seal_key()), &binding, password).ok_or(())?;
        let old = i64::try_from(keeper.navidrome().revision).map_err(|_| ())?;
        let version = i64::try_from(revision).map_err(|_| ())?;
        // Leave the current seal in place until the new seal is committed and
        // the apart store has published its revision.
        keeper.write_data(now, |tx| {
            tx.execute("DELETE FROM navidrome_admin WHERE revision != ?1", [old])?;
            tx.execute("INSERT INTO navidrome_admin VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![version, internal, name, sealed])?;
            Ok(((), true))
        }).map_err(|_| ())?;
        let mut settings = keeper.navidrome().clone();
        settings.revision = revision;
        keeper.keep_navidrome(settings).map_err(|_| ())?;
        Self::remove_retired(keeper, version, now)
    }

    pub fn forget(keeper: &mut Keeper, now: u64) -> Result<(), ()> {
        let mut settings = keeper.navidrome().clone();
        settings.revision = settings.revision.checked_add(1).ok_or(())?;
        // Revoke first. A cut before the deletion cannot bring back the password.
        keeper.keep_navidrome(settings).map_err(|_| ())?;
        Self::remove_retired(keeper, 0, now)
    }

    fn remove_retired(keeper: &mut Keeper, current: i64, now: u64) -> Result<(), ()> {
        keeper.write_data(now, |tx| {
            let removed = tx.execute("DELETE FROM navidrome_admin WHERE revision != ?1", [current])?;
            Ok(((), removed > 0))
        }).map_err(|_| ())
    }

    // The current revision and key come from the apart store.
    pub fn open(&self, keeper: &Keeper, revision: u64) -> Option<Zeroizing<String>> {
        let binding = binding(keeper, ADMIN_SECRET, revision, 0, &self.internal, &self.name);
        open(&Zeroizing::new(keeper.seal_key()), &binding, &self.sealed)
    }
}

impl Work {
    pub fn closing(&self) -> bool {
        self.cutoff || matches!(self.kind, WorkKind::Renew { switching_off: true, .. } | WorkKind::Remove { .. })
    }

    pub fn same_operation(&self, other: &Self) -> bool {
        self.account == other.account && self.restore == other.restore && self.count == other.count
            && self.internal == other.internal && self.username == other.username && self.kind == other.kind
    }

    pub fn seal(&self, keeper: &Keeper, password: &str) -> Option<Vec<u8>> {
        seal(&*work_key(keeper)?, &self.binding(keeper), password)
    }

    pub fn open(&self, keeper: &Keeper) -> Option<Zeroizing<String>> {
        let candidate = match &self.kind {
            WorkKind::Create { candidate, .. } | WorkKind::Renew { candidate, .. } => candidate,
            WorkKind::Remove { .. } => return None,
        };
        open(&*work_key(keeper)?, &self.binding(keeper), candidate)
    }

    fn binding(&self, keeper: &Keeper) -> Vec<u8> {
        let label = match self.kind {
            WorkKind::Create { .. } => "create",
            WorkKind::Renew { .. } => "renew",
            WorkKind::Remove { .. } => "remove",
        };
        binding(keeper, WORK_SECRET, self.restore, self.account, &self.internal, &self.username)
            .into_iter().chain(self.count.to_be_bytes()).chain(label.bytes()).collect()
    }
}

fn binding(keeper: &Keeper, purpose: &str, revision: u64, account: u64, internal: &str, name: &str) -> Vec<u8> {
    let mut bytes = b"Nexus native Navidrome v1\0".to_vec();
    bytes.extend_from_slice(keeper.backend().as_bytes());
    bytes.extend_from_slice(&revision.to_be_bytes());
    bytes.extend_from_slice(&account.to_be_bytes());
    for part in [purpose, internal, name] {
        bytes.extend_from_slice(&(part.len() as u64).to_be_bytes());
        bytes.extend_from_slice(part.as_bytes());
    }
    bytes
}

// Both stores are needed to recover a pending password. The work record and
// seal key are in the apart store. The other key input is in SQLite.
fn work_key(keeper: &Keeper) -> Option<Zeroizing<[u8; 32]>> {
    let part = Zeroizing::new(keeper.data().connection().query_row(
        "SELECT part FROM navidrome_work_key WHERE one = 1", [], |row| row.get::<_, [u8; 32]>(0),
    ).ok()?);
    let mut mac = <Hmac<Sha256> as MacKeyInit>::new_from_slice(Zeroizing::new(keeper.seal_key()).as_slice()).expect("HMAC key");
    mac.update(b"Nexus Navidrome recovery key v1\0");
    mac.update(part.as_slice());
    Some(Zeroizing::new(mac.finalize().into_bytes().into()))
}

fn seal(key: &[u8; 32], binding: &[u8], secret: &str) -> Option<Vec<u8>> {
    let nonce = super::keeper::random_bytes::<NONCE_BYTES>().ok()?;
    let cipher = XChaCha20Poly1305::new(key.into());
    let sealed = cipher.encrypt(XNonce::from_slice(&nonce), Payload { msg: secret.as_bytes(), aad: binding }).ok()?;
    Some(nonce.into_iter().chain(sealed).collect())
}

fn open(key: &[u8; 32], binding: &[u8], sealed: &[u8]) -> Option<Zeroizing<String>> {
    let (nonce, sealed) = sealed.split_first_chunk::<NONCE_BYTES>()?;
    let cipher = XChaCha20Poly1305::new(key.into());
    let plain = cipher.decrypt(XNonce::from_slice(nonce), Payload { msg: sealed, aad: binding }).ok()?;
    String::from_utf8(plain).map(Zeroizing::new).map_err(|error| drop(Zeroizing::new(error.into_bytes()))).ok()
}

pub(crate) fn last_username(keeper: &Keeper, account: AccountId) -> Option<String> {
    keeper.data().connection().query_row(
        "SELECT name FROM music_logins WHERE account = ?1",
        [i64::try_from(account.get()).ok()?], |row| row.get(0),
    ).ok()
}

pub(crate) fn owner(keeper: &mut Keeper, account: AccountId, internal: &str) -> Result<Option<(String, String)>, ()> {
    let authority = keeper.load(account.get()).map_err(|_| ())?;
    let state = authority.state();
    if state.status == Status::Deleted || !state.music_managed {
        return Ok(None);
    }
    let account = i64::try_from(account.get()).map_err(|_| ())?;
    let count = i64::try_from(state.music_login).map_err(|_| ())?;
    let saved: Option<(String, String, [u8; 32])> = keeper.data().connection().query_row(
        "SELECT navidrome_id, name, navidrome_owner FROM music_logins WHERE account = ?1 AND count = ?2 AND internal = ?3 AND navidrome_id IS NOT NULL AND navidrome_owner IS NOT NULL",
        rusqlite::params![account, count, internal], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).optional().map_err(|_| ())?;
    let Some((id, name, proof)) = saved else { return Ok(None); };
    let actual = ownership(keeper, state.music_login, state.id, internal, &name, &id);
    Ok(bool::from(actual.ct_eq(&proof)).then_some((id, name)))
}

fn ownership(keeper: &Keeper, count: u64, account: AccountId, internal: &str, name: &str, user_id: &str) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as MacKeyInit>::new_from_slice(Zeroizing::new(keeper.seal_key()).as_slice())
        .expect("HMAC key");
    mac.update(&binding(keeper, "ownership", count, account.get(), internal, name));
    mac.update(user_id.as_bytes());
    mac.finalize().into_bytes().into()
}

pub(crate) fn installed(keeper: &mut Keeper, work: &Work, id: &str) -> bool {
    let Some(account) = AccountId::new(work.account) else { return false; };
    owner(keeper, account, &work.internal).ok().flatten().is_some_and(|(saved, _)| saved == id)
        && keeper.load(work.account).is_ok_and(|account|
            account.state().music_login > work.count && account.state().music_recovery.is_none())
}

pub(crate) fn install(
    keeper: &mut Keeper, work: &Work, id: &str, password: &str, now: u64,
) -> Result<(), ()> {
    if work.restore != keeper.restore() {
        return Err(());
    }
    let account = keeper.load(work.account).map_err(|_| ())?;
    let state = account.state();
    if state.status == Status::Deleted || state.music_login < work.count
        || state.music_login > work.count && state.music_recovery != Some(MusicRecovery::RotateManaged) {
        return Err(());
    }
    let binding = CredentialBinding {
        backend: keeper.backend(), account: state.id, count: state.music_login.checked_add(1).ok_or(())?,
        internal: work.internal.clone(), name: Name::new(&work.username).ok_or(())?,
    };
    let nonce = super::keeper::random_bytes::<NONCE_BYTES>().map_err(|_| ())?;
    let sealed = SealingKey::new(keeper.seal_key()).seal(&binding, password.as_bytes(), nonce).ok_or(())?;
    let proof = ownership(keeper, binding.count, state.id, &work.internal, &work.username, id);
    let mut apart = account.apart();
    let mut data = account.rows();
    let mut next = state.clone();
    next.music_login = binding.count;
    next.music_managed = true;
    next.music_recovery = None;
    next.revision = state.revision.checked_add(1).ok_or(())?;
    apart.account = next.clone();
    data.account = next;
    let effects = Effects {
        high_water: now, updates: vec![Update {
            apart_first: apart.clone(), apart_last: apart, data,
            change: DataChange::InstallMusicLogin(MusicInstallation { binding, sealed }), music: None,
        }],
    };
    keeper.persist(&effects, &[Change::ManagedMusicOwner { account: work.account, id, proof }], now).map_err(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::{Path, PathBuf}};

    const NOW: u64 = 1_800_000_000_000;
    const INTERNAL: &str = "http://navidrome.example.test:4533";

    struct Folders(PathBuf);

    impl Folders {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("nexus-s20-{name}-{}", std::process::id()));
            fs::create_dir_all(root.join("state")).unwrap();
            fs::create_dir_all(root.join("data")).unwrap();
            Self(root)
        }
        fn state(&self) -> PathBuf { self.0.join("state") }
        fn data(&self) -> PathBuf { self.0.join("data") }
        fn keeper(&self) -> Keeper { Keeper::open(&self.state(), &self.data(), NOW).unwrap().0 }
    }

    impl Drop for Folders {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }

    fn fixture(name: &str) -> (Folders, Keeper, AccountId, Zeroizing<String>) {
        let root = Folders::new(name);
        let mut keeper = root.keeper();
        let account = keeper.make_account("member@example.test", "Member", false,
            super::super::keeper::First::Code(&[17; 32], NOW + 900_000), NOW).unwrap();
        let candidate = Zeroizing::new(
            super::super::keeper::random_bytes::<32>().unwrap().iter().map(|byte| format!("{byte:02x}")).collect(),
        );
        (root, keeper, AccountId::new(account).unwrap(), candidate)
    }

    fn intent(keeper: &mut Keeper, account: AccountId, candidate: &str, user_id: Option<&str>) -> Work {
        let mut work = Work {
            account: account.get(), restore: keeper.restore(), count: 0,
            internal: INTERNAL.into(), username: "member".into(),
            cutoff: false, retain_user: false, failures: 0, due: 0, cutoff_since: None, last_problem: None,
            kind: WorkKind::Create { name: "Member".into(), email: "member@example.test".into(),
                candidate: Vec::new(), user_id: user_id.map(str::to_owned) },
        };
        let sealed = work.seal(keeper, candidate).unwrap();
        let WorkKind::Create { candidate, .. } = &mut work.kind else { unreachable!() };
        *candidate = sealed;
        keeper.keep_navidrome(Settings { jobs: [(work.account, work.clone())].into(), ..Settings::default() }).unwrap();
        work
    }

    fn contains(path: &Path, candidate: &str) -> bool {
        fs::read(path).unwrap().windows(candidate.len()).any(|bytes| bytes == candidate.as_bytes())
    }

    #[test]
    fn restart_after_nexus_add_leaves_a_nexus_account_with_no_navidrome_write() {
        let (root, keeper, account, _) = fixture("cut-after-account");
        keeper.close();
        let mut keeper = root.keeper();
        assert!(keeper.navidrome().jobs.is_empty());
        assert!(owner(&mut keeper, account, INTERNAL).unwrap().is_none());
        assert_eq!(keeper.load(account.get()).unwrap().state().music_login, 0);
    }

    #[test]
    fn restart_after_staging_keeps_the_candidate_before_any_remote_write() {
        let (root, mut keeper, account, candidate) = fixture("cut-after-stage");
        intent(&mut keeper, account, &candidate, None);
        keeper.close();
        let mut keeper = root.keeper();
        let work = keeper.navidrome().jobs.get(&account.get()).unwrap();
        assert!(matches!(work.kind, WorkKind::Create { user_id: None, .. }));
        assert!(work.open(&keeper).is_some_and(|password| *password == *candidate));
        assert!(!contains(&super::super::apart::place(&root.state()), &candidate));
        assert!(!contains(&super::super::data::place(&root.data()), &candidate));
        assert!(owner(&mut keeper, account, INTERNAL).unwrap().is_none());
    }

    #[test]
    fn restart_after_remote_id_is_saved_has_the_id_and_candidate_to_finish_locally() {
        let (root, mut keeper, account, candidate) = fixture("cut-after-id");
        intent(&mut keeper, account, &candidate, Some("remote-1"));
        keeper.close();
        let mut keeper = root.keeper();
        let work = keeper.navidrome().jobs.get(&account.get()).unwrap().clone();
        assert!(!installed(&mut keeper, &work, "remote-1"));
        assert!(work.open(&keeper).is_some_and(|password| *password == *candidate));
        install(&mut keeper, &work, "remote-1", &candidate, NOW).unwrap();
        assert!(installed(&mut keeper, &work, "remote-1"));
    }

    #[test]
    fn restart_after_local_install_recognizes_completion_without_a_second_user_write() {
        let (root, mut keeper, account, candidate) = fixture("cut-after-commit");
        let work = intent(&mut keeper, account, &candidate, Some("remote-1"));
        install(&mut keeper, &work, "remote-1", &candidate, NOW).unwrap();
        keeper.close();
        let mut keeper = root.keeper();
        let saved = keeper.navidrome().jobs.get(&account.get()).unwrap().clone();
        assert!(installed(&mut keeper, &saved, "remote-1"));
        assert_eq!(keeper.load(account.get()).unwrap().state().music_login, 1);
        assert_eq!(owner(&mut keeper, account, INTERNAL).unwrap().unwrap().0, "remote-1");
        keeper.keep_navidrome(Settings::default()).unwrap();
        keeper.close();
        let mut keeper = root.keeper();
        assert!(keeper.navidrome().jobs.is_empty());
        assert!(owner(&mut keeper, account, INTERNAL).unwrap().is_some());
    }

    #[test]
    fn changing_only_the_data_cannot_make_another_user_owned() {
        let (_root, mut keeper, account, candidate) = fixture("owner-authentication");
        let work = intent(&mut keeper, account, &candidate, Some("remote-1"));
        install(&mut keeper, &work, "remote-1", &candidate, NOW).unwrap();
        keeper.data().connection().execute(
            "UPDATE music_logins SET name = 'other', navidrome_id = 'other-1'", [],
        ).unwrap();
        assert!(owner(&mut keeper, account, INTERNAL).unwrap().is_none());
    }
}
