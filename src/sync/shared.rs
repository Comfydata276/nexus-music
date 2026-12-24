//! Account adoption on the ordered disk worker. A local draft has no sharing
//! authority until the app has verified the host and drained the old jobs.

use std::cell::{Cell, RefCell};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use std::time::Duration;

use slint::ComponentHandle as _;

mod player;
mod recent;
pub(crate) use recent::{cache_path as recent_cache_path, expire_cache as expire_recent_cache};

use nexus_core::nexus::{
    client::{AppScope, LinePage},
    line::Kind,
    record::{CatchUp, Disposition},
    write::Scope,
};

use crate::config::{self, Legacy, MusicLogin};
use crate::controller::{Controller, post, with};

use super::network::Session;
use super::profile::{self, Mode, Profile, Projection, Store, Writer};

struct SharingWorkers {
    reads: crate::pool::Pool,
    recent: crate::pool::Pool,
    writes: crate::pool::Pool,
}

impl SharingWorkers {
    fn new() -> Self {
        Self {
            reads: crate::pool::Pool::new("nexus-share-read", 1, false),
            recent: crate::pool::Pool::new("nexus-recent-read", 2, false),
            writes: crate::pool::Pool::new("nexus-share-write", 1, false),
        }
    }
}

// Serial record/queue reads and one write use two feature slots. Two Recent
// readers let the new session proceed while an outgoing read drains. The
// separate account-call reserve stays untouched.
static HTTP: std::sync::LazyLock<SharingWorkers> = std::sync::LazyLock::new(SharingWorkers::new);

pub(crate) type Opened = Option<(Entry, io::Result<Projection>, Option<(String, bool)>)>;

/// Whether the queue, its place and the rest may be shared through the music server itself (its
/// saved play queue, and a playlist of the app's): **never in 1.x** (the contract, 2.1), where only
/// the Nexus server is asked. The tests of that code run it until it is deleted (M2).
pub(super) fn legacy_service_allowed() -> bool {
    cfg!(test)
        && (!crate::nexus::shared_state_enabled()
            || crate::nexus::link_account().is_some_and(|(_, capability)| capability == Some(true)))
}

fn sharing_capability_note(capability: Option<bool>) -> &'static str {
    match capability {
        Some(false) => "Sharing is unavailable. This server doesn't offer device linking.",
        None => "Sharing is waiting to check what your Nexus server offers.",
        Some(true) => "",
    }
}

pub(crate) fn mark_queue_scrub(settings: &Path, owner: crate::app_nexus_calls::JournalAccount) -> io::Result<()> {
    let path = profile::account_path(settings, owner.backend_id, owner.account);
    config::write_surely(&Store::queue_scrub_marker(&path), b"")
}

pub(crate) fn retry_queue_scrubs(settings: &Path) {
    let Some(folder) = settings.parent() else { return };
    let Ok(files) = std::fs::read_dir(folder) else { return };
    for file in files.flatten() {
        if file.file_name().to_str().is_some_and(|name| name.starts_with("sharing-nexus-") && name.ends_with(".queue-scrub")) {
            let _ = Store::finish_queue_scrub(&file.path().with_extension("json"));
        }
    }
}


/// Snapshot of the released files, kept before any opted-in handover can
/// replace their login fields. Only the account owning the carried folder can
/// import these bytes.
#[derive(PartialEq, serde::Serialize, serde::Deserialize)]
struct Released {
    #[serde(default)]
    revision: u64,
    server: String,
    username: String,
    choices: nexus_core::step::Choices,
    added: nexus_core::notes::Kept,
}

impl Released {
    fn take(settings: &config::Settings, added: &Path) -> io::Result<Self> {
        Ok(Self {
            revision: 0, server: settings.server.clone(), username: settings.username.clone(),
            choices: settings.choices.clone(), added: crate::added::Added::read_released(added)?,
        })
    }

    fn matches(&self, legacy: &Legacy) -> bool {
        (self.server.as_str(), self.username.as_str()) == (legacy.server.as_str(), legacy.username.as_str())
    }
}

#[derive(Clone)]
pub(crate) struct Entry {
    scope: Scope,
    life: u64,
    path: PathBuf,
    legacy: Option<Legacy>,
    kept: bool,
}

impl Entry {
    /// Probe on the sign-in worker, including when the development switch is
    /// off. An inaccessible checkpoint is treated like an existing one.
    pub(crate) fn inspect(settings: &Path, scope: Scope, life: u64, legacy: Option<Legacy>) -> Option<Self> {
        let path = profile::path(settings, scope);
        let kept = Store::queue_scrub_owed(&path) || !matches!(std::fs::symlink_metadata(&path), Err(error) if error.kind() == io::ErrorKind::NotFound);
        let draft = || std::fs::symlink_metadata(path.with_extension("local.json")).is_ok();
        (kept || crate::nexus::shared_state_enabled() || draft()).then_some(Self { scope, life, path, legacy, kept })
    }

    fn adopted(&self, folder: &str, settings: &config::Settings, notes: &Path, replace: bool) -> io::Result<Profile> {
        let source = self.released_source(settings, notes)?.filter(|source| {
            self.legacy.as_ref().is_some_and(|legacy| {
                source.matches(legacy) && legacy.stem() == folder
                    && legacy.carried_to.as_deref() == Some(config::Legacy::who(&self.scope.backend.to_hex(), self.scope.account.get()).as_str())
            })
        });
        let revision = source.as_ref().map(|source| source.revision);
        if !replace {
            match Profile::read(&self.draft()) {
                Ok(profile) if profile.source_revision == revision => return Ok(profile),
                Ok(_) => {},
                Err(error) if error.kind() == io::ErrorKind::NotFound => {},
                Err(error) => return Err(error),
            }
        }
        let mut profile = match source {
            Some(source) => {
                let released = config::Settings {
                    server: source.server, username: source.username, choices: source.choices,
                    ..Default::default()
                };
                Profile::adopt(self.scope, folder, self.legacy.as_ref(), &released, source.added)
            }
            None => Profile::adopt(self.scope, folder, None, settings, Default::default()),
        };
        profile.source_revision = revision;
        profile.keep(&self.draft())?;
        Ok(profile)
    }

    fn released_source(&self, settings: &config::Settings, notes: &Path) -> io::Result<Option<Released>> {
        let Some(legacy) = self.legacy.as_ref() else { return Ok(None) };
        let archive = self.path.with_file_name("sharing-released-source.json");
        let exact = legacy.server == settings.server && legacy.username == settings.username;
        let old = match std::fs::read(&archive) {
            Ok(bytes) => Some(serde_json::from_slice::<Released>(&bytes)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        if !exact {
            return Ok(old.transpose()?);
        }
        let old = old.and_then(Result::ok);
        let mut current = Released::take(settings, notes)?;
        current.revision = old.as_ref().map_or(0, |source| source.revision);
        if old.as_ref() != Some(&current) {
            current.revision = fastrand::u64(1..);
            config::write_surely(&archive, &serde_json::to_vec(&current)?)?;
        }
        Ok(Some(current))
    }

    fn draft(&self) -> PathBuf {
        self.path.with_extension("local.json")
    }

    fn refusal_path(&self) -> PathBuf {
        self.path.with_extension("refused.json")
    }

    fn read_refusal(&self) -> Option<SeedRefusal> {
        serde_json::from_slice(&std::fs::read(self.refusal_path()).ok()?).ok()
    }

    fn commit_cutover(&self, now: i64) -> io::Result<Cutover> {
        let mut profile = Profile::read(&self.draft())?;
        if profile.writer.stream.scope() != self.scope {
            profile.carry(self.scope).map_err(|error| io::Error::other(format!("{error:?}")))?;
        }
        profile.enabled = true;
        if let Err(reason) = profile.plan(now) {
            let words = reason.words().to_owned();
            let refusal = SeedRefusal { source: profile.source_revision, words: words.clone() };
            let _ = config::write_surely(&self.refusal_path(), &serde_json::to_vec(&refusal)?);
            return Ok(Cutover::Refused(words));
        }
        let projection = profile.projection();
        Store::initialize(&self.path, profile)?;
        let _ = std::fs::remove_file(self.refusal_path());
        Ok(Cutover::Kept(projection))
    }

    fn enable_kept(&self, now: i64) -> io::Result<Cutover> {
        if Store::queue_scrub_owed(&self.path) {
            return Err(io::Error::other("The signed-out queue still needs to be removed"));
        }
        Store::with(&self.path, |store| {
            if store.profile.writer.stream.scope() != self.scope {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "Shared profile identity changed"));
            }
            if !store.profile.enabled {
                let mut enabled = store.profile.clone();
                enabled.enabled = true;
                if let Err(reason) = enabled.plan(now) {
                    return Ok(Cutover::Refused(reason.words().into()));
                }
                store.profile = enabled;
                // Commit the seed and its writer reference together before any send.
                store.keep()?;
            }
            Ok(Cutover::Kept(store.profile.projection()))
        })
    }

    fn local_path(&self) -> PathBuf {
        if self.kept || !matches!(std::fs::symlink_metadata(&self.path), Err(error) if error.kind() == io::ErrorKind::NotFound) {
            self.path.clone()
        } else {
            self.draft()
        }
    }

    fn matches(&self, scope: AppScope) -> bool {
        (self.scope.backend, self.scope.account, self.scope.restore) == (scope.backend, scope.account, scope.restore)
    }
}

#[derive(Default)]
pub(crate) struct Sharing {
    entry: RefCell<Option<Entry>>,
    serial: Cell<u64>,
    phase: Cell<Phase>,
    enabled: Cell<bool>,
    settle: slint::Timer,
    released_active: Cell<bool>,
    network: RefCell<Option<Session>>,
    network_serial: Cell<u64>,
    record_writing: Cell<bool>,
    record_waiting: Cell<bool>,
    released_theme: RefCell<Option<String>>,
    carrying: Cell<bool>,
    source_healthy: RefCell<Arc<AtomicBool>>,
    seed_refusal: RefCell<Option<String>>,
    blocked_notice: BlockedNotice,
    player: player::PlayerSharing,
    recent: recent::Recent,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Released,
    Opening,
    Local,
    Cutting,
    Kept,
    Refused,
    Blocked,
}

enum Cutover {
    Kept(Projection),
    Refused(String),
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SeedRefusal {
    source: Option<u64>,
    words: String,
}

#[derive(Default)]
struct BlockedNotice(Cell<bool>);

impl BlockedNotice {
    fn should_show(&self, explicit: bool) -> bool {
        explicit && !self.0.replace(true)
    }
}

impl Controller {
    /// Put the account's sources on the ordered worker before the handover can
    /// replace the released music identity. When neither rollout nor a marker
    /// applies, the released handover runs synchronously as before.
    pub(crate) fn hand_profile(
        self: &Rc<Self>,
        entry: Option<Entry>,
        music: MusicLogin,
        handed: (u64, u64),
        folder: String,
        legacy: bool,
        nexus: String,
        email: String,
        fresh_sign_in: bool,
    ) {
        self.end_shared_profile();
        let serial = self.sharing.serial.get();
        let entry = entry.filter(|entry| {
            if entry.kept || crate::nexus::shared_state_enabled() {
                return true;
            }
            let draft = entry.draft();
            self.saver.transaction(move || { let _ = std::fs::remove_file(draft); });
            false
        });
        let Some(entry) = entry else {
            self.legacy_sharing.open();
            return self.signed_in_with_profile(&music, handed, &folder, legacy, &nexus, &email, None, fresh_sign_in);
        };
        self.fence_legacy_sharing();
        self.sharing.phase.set(Phase::Opening);
        *self.sharing.entry.borrow_mut() = Some(entry.clone());
        *self.sharing.source_healthy.borrow_mut() = Arc::new(AtomicBool::new(true));
        // Capture this before signed_in_with replaces either field. Reading the
        // original dates here would be a second disk operation on the window.
        let released = self.settings.borrow().clone();
        *self.sharing.released_theme.borrow_mut() = Some(released.theme.clone());
        let old_added = self.paths.added.clone();
        let next_folder = folder.clone();
        self.saver.transaction(move || {
            let refusal = if entry.kept { None } else { entry.read_refusal() };
            let mut same_refusal = false;
            let opened = if Store::queue_scrub_owed(&entry.path) {
                Err(io::Error::other("The signed-out queue still needs to be removed"))
            } else if entry.kept {
                Store::with(&entry.path, |store| Ok(store.profile.projection()))
            } else {
                entry.adopted(&next_folder, &released, &old_added, false)
                    .map(|profile| {
                        same_refusal = refusal.as_ref().is_some_and(|refusal| refusal.source == profile.source_revision);
                        profile.projection()
                    })
            }.and_then(|projection| {
                let held = projection.scope;
                if (held.backend, held.account, held.device) != (entry.scope.backend, entry.scope.account, entry.scope.device)
                    || held.restore > entry.scope.restore
                {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "Shared profile identity changed"));
                }
                Ok(projection)
            });
            let refusal = refusal.map(|refusal| (refusal.words, same_refusal));
            post(move |ctl| {
                if ctl.sharing.serial.get() != serial {
                    return;
                }
                // signed_in_with may leave the previous player and clears its
                // schedules. Publish the new projection in enter, before it draws.
                if crate::nexus::music_hand_is_current(handed) {
                    ctl.signed_in_with_profile(&music, handed, &folder, legacy, &nexus, &email, Some((entry, opened, refusal)), fresh_sign_in);
                }
            });
        });
    }

    pub(super) fn fence_legacy_sharing(&self) {
        self.legacy_sharing.fence();
        self.let_go();
        self.sync_look_timer.stop();
        self.sync_timer.stop();
        self.queue_timer.stop();
        self.withdraw_offer();
    }

    pub(crate) fn forget_shared_queue(
        &self, owner: crate::app_nexus_calls::JournalAccount,
    ) -> std::sync::mpsc::Receiver<bool> {
        // Fence the outgoing profile before scheduling the scrub behind
        // any queue writes the Saver has already accepted.
        self.end_shared_profile();
        let path = profile::account_path(&self.paths.settings, owner.backend_id, owner.account);
        let (done, receipt) = std::sync::mpsc::channel();
        self.saver.transaction(move || {
            let _ = done.send(Store::finish_queue_scrub(&path).is_ok());
        });
        receipt
    }

    pub(crate) fn end_shared_profile(&self) {
        self.sharing.serial.set(self.sharing.serial.get().wrapping_add(1));
        self.suspend_shared_network();
        self.sharing.settle.stop();
        self.end_shared_queue();
        self.sharing.recent.clear();
        self.sharing.record_waiting.set(false);
        self.sharing.seed_refusal.borrow_mut().take();
        self.sharing.carrying.set(false);
        if let Some(theme) = self.sharing.released_theme.borrow_mut().take() {
            self.settings.borrow_mut().theme = theme;
            self.settings.borrow_mut().show();
            self.apply_theme();
        }
        self.sharing.released_active.set(false);
        self.sharing.phase.set(Phase::Released);
        self.sharing.entry.borrow_mut().take();
    }

    pub(crate) fn install_shared_profile(&self, profile: Opened) {
        let Some((mut entry, opened, refusal)) = profile else {
            if self.added.borrow().is_detached() {
                *self.added.borrow_mut() = crate::added::Added::load(self.paths.added.clone());
            }
            return;
        };
        let (refusal, same_refusal) = refusal.map_or((None, false), |(words, same)| (Some(words), same));
        *self.sharing.seed_refusal.borrow_mut() = refusal;
        if self.sharing.seed_refusal.borrow().is_some() {
            self.sync_says("");
        }
        if self.sharing.released_theme.borrow().is_none() {
            *self.sharing.released_theme.borrow_mut() = Some(self.settings.borrow().theme.clone());
        }
        self.sharing.phase.set(match &opened {
            Ok(_) if entry.kept => Phase::Kept,
            Ok(_) if same_refusal => Phase::Refused,
            Ok(_) => Phase::Local,
            Err(_) => Phase::Blocked,
        });
        if let Ok(profile) = opened {
            if entry.kept {
                entry.scope = profile.scope;
            }
            self.draw_shared_profile(profile);
        }
        *self.sharing.entry.borrow_mut() = Some(entry);
    }

    pub(super) fn manage_shared_start(self: &Rc<Self>) -> bool {
        if self.sharing.entry.borrow().is_none() || self.legacy_sharing.allowed() {
            return false;
        }
        self.shared_session_changed();
        true
    }

    pub(crate) fn shared_session_changed(self: &Rc<Self>) {
        let Some(entry) = self.sharing.entry.borrow().clone() else { return };
        let current = crate::app_nexus_calls::current().filter(|now| {
            now.backend == entry.scope.backend && now.account == entry.scope.account
        });
        if let Some(context) = current
            && context.verified && context.restore > entry.scope.restore && entry.kept
            && !matches!(self.sharing.phase.get(), Phase::Blocked | Phase::Cutting)
        {
            return self.carry_shared_profile(entry, context.scope());
        }
        let current = current.filter(|now| entry.matches(now.scope()));
        self.update_sharing_waiting();
        self.shared_recent_life(&entry, current.map(|now| now.life).unwrap_or(entry.life));
        let cap = current.filter(|now| now.verified).map(|now| crate::nexus::sharing_supported(now.scope()));
        let phase = self.sharing.phase.get();
        let mode = profile::mode(entry.kept, crate::nexus::shared_state_enabled(), cap);
        // An account notice can arrive while the profile is still opening. Wait
        // for its music login before a Recent page can be resolved into songs.
        if mode == Mode::Shared && !matches!(phase, Phase::Opening | Phase::Refused | Phase::Blocked)
            && self.shared_enabled() == Some(true)
            && let Some(context) = current.filter(|context| context.verified && !context.offline)
        {
            self.start_shared_recent(context.scope());
        }
        match phase {
            Phase::Blocked => self.sync_says("This account's shared choices couldn't be opened on this PC."),
            Phase::Refused => {
                if !self.legacy_sharing.allowed() {
                    self.reopen_released(&entry, Phase::Refused);
                }
            }
            Phase::Opening | Phase::Cutting => {}
            _ => match mode {
                Mode::Released => {
                    if phase != Phase::Released {
                        self.reopen_released(&entry, Phase::Released);
                    }
                    self.sync_says(sharing_capability_note(cap));
                }
                Mode::AwaitHello => {
                    if !self.sharing.released_active.get() {
                        self.fence_legacy_sharing();
                    }
                    self.sync_says(sharing_capability_note(cap));
                }
                Mode::Paused => {
                    self.suspend_shared_network();
                    self.fence_legacy_sharing();
                    use nexus_core::nexus::client::LineStatus;
                    self.sync_says(match cap {
                        Some(true) => LineStatus::Disabled.sharing_words(),
                        _ => sharing_capability_note(cap),
                    });
                }
                Mode::Shared => {
                    if let Some(context) = current.filter(|context| context.verified && !context.offline) {
                        if phase != Phase::Kept {
                            self.begin_shared_cutover(entry);
                        } else if self.sharing.enabled.get() {
                            self.start_shared_network(context.scope());
                        } else {
                            self.enable_kept_sharing(entry, context.scope());
                        }
                    } else {
                        self.suspend_shared_network();
                        self.sync_says(nexus_core::nexus::client::LineStatus::Offline.sharing_words());
                    }
                }
            }
        }
    }

    fn reopen_released(self: &Rc<Self>, entry: &Entry, phase: Phase) {
        self.suspend_shared_network();
        self.sharing.phase.set(phase);
        self.sharing.released_active.set(true);
        let draft = entry.draft();
        self.saver.transaction(move || { let _ = std::fs::remove_file(draft); });
        let before = super::shown(&self.settings.borrow());
        self.settings.borrow_mut().show();
        let after = super::shown(&self.settings.borrow());
        self.tell(&super::Told { pins: before.0 != after.0, theme: before.1 != after.1, lists: before.2 != after.2, save: false });
        *self.added.borrow_mut() = crate::added::Added::load(self.paths.added.clone());
        self.legacy_sharing.open();
        self.start_sync();
        self.sync_says("");
    }

    pub(super) fn shared_seed_refusal(&self) -> Option<String> {
        self.sharing.seed_refusal.borrow().clone()
    }

    fn begin_shared_cutover(self: &Rc<Self>, entry: Entry) {
        if self.legacy_sharing.allowed() {
            self.fence_legacy_sharing();
            if self.sharing.released_active.replace(false) {
                // Old work can return but cannot now change these sources.
                // Queue the refresh before any subsequently arriving local edit.
                let released = self.settings.borrow().clone();
                let released_added = self.paths.added.clone();
                let folder = self.account();
                let serial = self.sharing.serial.get();
                let source = entry.clone();
                let healthy = self.sharing.source_healthy.borrow().clone();
                self.saver.transaction(move || {
                    let result = source.adopted(&folder, &released, &released_added, true);
                    if result.is_err() {
                        healthy.store(false, Ordering::Release);
                        post(move |ctl| {
                            if ctl.sharing.serial.get() == serial {
                                ctl.sharing.phase.set(Phase::Blocked);
                                ctl.sync_says("This account's shared choices couldn't be kept on this PC.");
                            }
                        });
                    }
                });
            }
        }
        if self.exchange.busy() || self.queue_save.busy() || self.legacy_sharing.queue_reads.get() != 0 {
            self.sharing.settle.start(slint::TimerMode::SingleShot, Duration::from_millis(30), || {
                with(|ctl| ctl.shared_session_changed());
            });
            return;
        }
        self.sharing.phase.set(Phase::Cutting);
        let Some(scope) = crate::app_nexus_calls::current().map(|context| context.scope()) else {
            self.sharing.phase.set(Phase::Local);
            return;
        };
        let serial = self.sharing.serial.get();
        let healthy = self.sharing.source_healthy.borrow().clone();
        self.saver.transaction(move || {
            let verified = crate::app_nexus_calls::current().is_some_and(|context| context.scope() == scope && context.verified && !context.offline)
                && crate::nexus::sharing_supported(scope);
            if !verified {
                post(move |ctl| {
                    if ctl.sharing.serial.get() == serial {
                        ctl.sharing.phase.set(Phase::Local);
                        ctl.shared_session_changed();
                    }
                });
                return;
            }
            let committed = if healthy.load(Ordering::Acquire) {
                entry.commit_cutover(chrono::Utc::now().timestamp())
            } else {
                Err(io::Error::other("The released source couldn't be refreshed."))
            };
            post(move |ctl| {
                if ctl.sharing.serial.get() != serial {
                    return;
                }
                let profile = match committed {
                    Ok(Cutover::Kept(profile)) => profile,
                    Ok(Cutover::Refused(words)) => {
                        *ctl.sharing.seed_refusal.borrow_mut() = Some(words);
                        ctl.reopen_released(&entry, Phase::Refused);
                        return;
                    }
                    Err(_) => {
                        ctl.sharing.phase.set(Phase::Blocked);
                        ctl.sync_says("This account's shared choices couldn't be kept on this PC.");
                        return;
                    }
                };
                ctl.sharing.seed_refusal.borrow_mut().take();
                let mut kept = entry;
                kept.kept = true;
                *ctl.sharing.entry.borrow_mut() = Some(kept);
                ctl.sharing.phase.set(Phase::Kept);
                ctl.draw_shared_profile(profile);
                ctl.shared_session_changed();
            });
        });
    }

    fn enable_kept_sharing(self: &Rc<Self>, entry: Entry, scope: AppScope) {
        self.sharing.phase.set(Phase::Cutting);
        let serial = self.sharing.serial.get();
        self.saver.transaction(move || {
            let allowed = crate::app_nexus_calls::current()
                .is_some_and(|now| now.scope() == scope && now.verified && !now.offline)
                && crate::nexus::sharing_supported(scope);
            let result = allowed.then(|| entry.enable_kept(chrono::Utc::now().timestamp()));
            post(move |ctl| {
                if ctl.sharing.serial.get() != serial {
                    return;
                }
                ctl.sharing.phase.set(Phase::Kept);
                match result {
                    Some(Ok(Cutover::Kept(profile))) => ctl.draw_shared_profile(profile),
                    Some(Ok(Cutover::Refused(words))) => {
                        *ctl.sharing.seed_refusal.borrow_mut() = Some(words);
                        ctl.sharing.phase.set(Phase::Blocked);
                    }
                    Some(Err(_)) => ctl.sharing.phase.set(Phase::Blocked),
                    None => {}
                }
                ctl.shared_session_changed();
            });
        });
    }

    fn carry_shared_profile(self: &Rc<Self>, mut entry: Entry, scope: AppScope) {
        self.suspend_shared_network();
        if self.sharing.carrying.replace(true) {
            return;
        }
        self.end_shared_queue();
        let serial = self.sharing.serial.get();
        entry.scope.restore = scope.restore;
        self.saver.transaction(move || {
            let result = Store::with(&entry.path, |store| {
                store.profile.carry(entry.scope).map_err(|error| io::Error::other(format!("{error:?}")))?;
                store.keep()?;
                Ok(store.profile.projection())
            });
            post(move |ctl| {
                if ctl.sharing.serial.get() != serial {
                    return;
                }
                ctl.sharing.carrying.set(false);
                match result {
                    Ok(profile) => {
                        *ctl.sharing.entry.borrow_mut() = Some(entry);
                        ctl.draw_shared_profile(profile);
                        ctl.shared_session_changed();
                    }
                    Err(_) => {
                        ctl.sharing.phase.set(Phase::Blocked);
                        ctl.sync_says("This account's shared choices couldn't be kept on this PC.");
                    }
                }
            });
        });
    }

    pub(crate) fn shared_enabled(&self) -> Option<bool> {
        self.local_profile().then(|| self.sharing.enabled.get())
    }

    pub(crate) fn with_released_settings(&self, save: impl FnOnce(&config::Settings)) {
        let current = self.settings.borrow();
        if let Some(theme) = self.sharing.released_theme.borrow().as_ref().filter(|_| self.local_profile()) {
            let mut released = current.clone();
            released.theme.clone_from(theme);
            released.show();
            save(&released);
        } else {
            save(&current);
        }
    }

    fn local_profile(&self) -> bool {
        self.sharing.entry.borrow().is_some() && !self.legacy_sharing.allowed()
    }

    /// A shared click is queued to the disk worker. The released callers draw
    /// on true. For a scoped profile, the worker's acknowledgement draws.
    pub(super) fn choose_shared(&self, change: &nexus_core::step::Change) -> bool {
        self.choose_shared_then(change, |_| {})
    }

    pub(crate) fn choose_shared_then(
        &self,
        change: &nexus_core::step::Change,
        applied: impl FnOnce(&Rc<Self>) + Send + 'static,
    ) -> bool {
        if !self.local_profile() {
            return false;
        }
        let change = change.clone();
        self.change_profile_then(move |profile| {
            profile.choose(change, chrono::Utc::now().timestamp()).map(|()| true)
                .map_err(|error| io::Error::other(format!("{error:?}")))
        }, applied, true);
        true
    }

    pub(crate) fn notice_added(&self, playlist: &str, songs: &[crate::subsonic::Song]) {
        let at = chrono::Utc::now().timestamp();
        if !self.local_profile() {
            self.added.borrow_mut().notice(playlist, songs, at);
            return;
        }
        let playlist = playlist.to_owned();
        let ids = songs.iter().map(|song| song.id.clone()).collect::<Vec<_>>();
        self.change_profile_then(move |profile| {
            profile.edit_added(|added| {
                added.notice_ids(&playlist, &ids.iter().map(String::as_str).collect::<Vec<_>>(), at);
            }).map_err(|error| io::Error::other(format!("{error:?}")))
        }, |_| {}, false);
    }

    /// Use the per-profile dates for this account. The released default
    /// retains its file and the original scheduling for user playlist edits.
    pub(crate) fn change_added(
        &self,
        change: impl FnOnce(&mut crate::added::Added) -> bool + Send + 'static,
    ) {
        if self.local_profile() {
            self.change_profile(move |profile| profile.edit_added(|added| { change(added); }).map_err(|error| io::Error::other(format!("{error:?}"))));
        } else {
            if change(&mut self.added.borrow_mut()) {
                self.share_soon();
            }
        }
    }

    fn change_profile(&self, change: impl FnOnce(&mut Profile) -> io::Result<bool> + Send + 'static) {
        self.change_profile_then(change, |_| {}, true);
    }

    fn change_profile_then(
        &self,
        change: impl FnOnce(&mut Profile) -> io::Result<bool> + Send + 'static,
        applied: impl FnOnce(&Rc<Self>) + Send + 'static,
        report_failure: bool,
    ) {
        let phase = self.sharing.phase.get();
        if matches!(phase, Phase::Blocked | Phase::Opening) {
            if self.sharing.blocked_notice.should_show(report_failure) {
                self.toast("This account's choices couldn't be saved.");
            }
            return;
        }
        let Some(entry) = self.sharing.entry.borrow().clone() else { return };
        let serial = self.sharing.serial.get();
        self.saver.transaction(move || {
            let path = entry.local_path();
            let result = if path == entry.path {
                Store::with(&path, |store| {
                    let prior = store.profile.outbox.pending().len();
                    if !change(&mut store.profile)? {
                        return Ok(None);
                    }
                    store.keep_local(prior)?;
                    Ok(Some(store.profile.projection()))
                })
            } else {
                Profile::read(&path).and_then(|mut profile| {
                    if !change(&mut profile)? {
                        return Ok(None);
                    }
                    profile.keep(&path)?;
                    Ok(Some(profile.projection()))
                })
            };
            post(move |ctl| {
                if ctl.sharing.serial.get() != serial {
                    return;
                }
                match result {
                    Ok(Some(profile)) => {
                        ctl.draw_shared_profile(profile);
                        applied(ctl);
                        ctl.shared_session_changed();
                        ctl.write_shared_record();
                    }
                    Ok(None) => {}
                    Err(_) => {
                        ctl.shared_session_changed();
                        if report_failure {
                            ctl.toast("This account's choices couldn't be saved.");
                        }
                    }
                }
            });
        });
    }

    fn suspend_shared_network(&self) {
        // Taken first: no borrow of the cell is held while the rest is cleared.
        let network = self.sharing.network.borrow_mut().take();
        if let Some(network) = network {
            network.stop();
            crate::nexus::set_sharing(network.scope(), false);
            self.sharing.network_serial.set(self.sharing.network_serial.get().wrapping_add(1));
            self.clear_shared_queue_network();
        }
        self.sharing.record_writing.set(false);
    }

    fn start_shared_network(self: &Rc<Self>, scope: AppScope) {
        if self.sharing.network.borrow().as_ref().is_some_and(|session| session.scope() == scope) {
            return;
        }
        self.suspend_shared_network();
        let Some(session) = Session::new(scope) else { return };
        *self.sharing.network.borrow_mut() = Some(session);
        self.sync_says("");
        // The live driver may have configured steering already. Record catch-up
        // starts from the saved replica, and returns the final revision to core.
        crate::nexus::set_sharing(scope, true);
        self.write_shared_record();
        self.resume_shared_queue();
    }

    pub(crate) fn refresh_shared(self: &Rc<Self>) {
        let scope = self.sharing.network.borrow().as_ref().map(Session::scope);
        if let Some(scope) = scope {
            crate::nexus::refresh_sharing(scope);
            self.write_shared_record();
        }
    }

    pub(crate) fn fetch_shared(self: &Rc<Self>, scope: AppScope, fetch: u64, kind: Kind, _cursor: Option<u64>) {
        let request = Fetch { scope, fetch };
        let network = self.sharing.network.borrow().as_ref().filter(|session| session.scope() == scope).cloned();
        let path = self.sharing.entry.borrow().as_ref().map(|entry| entry.path.clone());
        let (Some(network), Some(path)) = (network, path) else {
            return request.done(None);
        };
        match kind {
            Kind::Record => self.fetch_record(network, request, path),
            Kind::Queue => self.fetch_queue(network, request),
            Kind::Recent => self.fetch_recent(network, request),
        }
    }

    fn fetch_record(self: &Rc<Self>, network: Session, fetch: Fetch, path: PathBuf) {
        let serial = self.sharing.network_serial.get();
        self.saver.transaction(move || {
            let start = Store::with(&path, |store| {
                let initial = &store.profile.replica;
                let mut scratch = nexus_core::nexus::record::Replica::new(initial.scope());
                scratch.revision = initial.revision;
                scratch.observed = initial.observed;
                Ok((CatchUp::new(initial), scratch))
            });
            let Ok((mut catch_up, mut scratch)) = start else { return fetch.done(None) };
            HTTP.reads.spawn(move || {
                let last = loop {
                    let Some(page) = network.record_page(catch_up.cursor()) else { return fetch.done(None) };
                    if !page.more {
                        break page;
                    }
                    if !matches!(catch_up.take(page, &mut scratch), Ok(false)) {
                        return fetch.done(None);
                    }
                };
                post(move |ctl| {
                    if ctl.sharing.network_serial.get() != serial || !network.active() {
                        return fetch.done(None);
                    }
                    ctl.saver.transaction(move || {
                        let applied = Store::with(&path, |store| {
                            if !network.active() {
                                return Ok(None);
                            }
                            store.apply_page(catch_up, last)
                        }).ok().flatten();
                        post(move |ctl| {
                            let current = ctl.sharing.network_serial.get() == serial && network.active();
                            let cursor = if let Some((revision, projection)) = applied.filter(|_| current) {
                                if let Some(profile) = projection {
                                    ctl.draw_shared_profile(profile);
                                }
                                ctl.write_shared_record();
                                revision
                            } else {
                                None
                            };
                            fetch.done(cursor);
                        });
                    });
                });
            });
        });
    }

    fn write_shared_record(self: &Rc<Self>) {
        let Some(network) = self.sharing.network.borrow().clone() else { return };
        let Some(path) = self.sharing.entry.borrow().as_ref().map(|entry| entry.path.clone()) else { return };
        if self.sharing.record_writing.replace(true) {
            return;
        }
        let serial = self.sharing.network_serial.get();
        self.saver.transaction(move || {
            let reserved = (|| {
                if !network.active() {
                    return None;
                }
                Store::with(&path, Store::reserve_record).ok().flatten()
            })();
            let Some(write) = reserved else { return record_idle(serial) };
            HTTP.writes.spawn(move || {
                let Some(answer) = network.write_record(write) else { return record_idle(serial) };
                post(move |ctl| {
                    if ctl.sharing.network_serial.get() != serial || !network.active() {
                        return record_idle(serial);
                    }
                    ctl.saver.transaction(move || {
                        let result = (|| {
                            if !network.active() {
                                return None;
                            }
                            Store::with(&path, |store| {
                                let seeding = store.profile.import.seeding();
                                let result = store.finish_record(answer)?;
                                let still_seeding = store.profile.import.seeding();
                                let projection = (!still_seeding).then(|| store.profile.projection());
                                Ok((projection, result, !store.profile.outbox.pending().is_empty(), seeding && !still_seeding))
                            }).ok()
                        })();
                        post(move |ctl| {
                            if ctl.sharing.network_serial.get() != serial {
                                return;
                            }
                            ctl.sharing.record_writing.set(false);
                            let Some((profile, result, more, seed_finished)) = result.filter(|_| network.active()) else { return };
                            if let Some(profile) = profile {
                                ctl.draw_shared_profile(profile);
                            }
                            match result {
                                Disposition::Confirmed if more && !seed_finished => ctl.write_shared_record(),
                                Disposition::Confirmed => ctl.refresh_shared(),
                                Disposition::ReserveAgain => ctl.write_shared_record(),
                                Disposition::WaitForClock => ctl.sync_says("Sharing will resume when the clocks agree."),
                                Disposition::Hold { .. } => {
                                    ctl.sync_says("A choice couldn't be shared and was kept on this PC.");
                                    if more && !seed_finished { ctl.write_shared_record(); } else { ctl.refresh_shared(); }
                                }
                            }
                        });
                    });
                });
            });
        });
    }

    fn draw_shared_profile(&self, profile: Projection) {
        self.sharing.record_waiting.set(profile.record_waiting);
        self.sharing.player.keep_choice(profile.queue_choice);
        let before = super::shown(&self.settings.borrow());
        let shown = profile.choices;
        {
            let mut settings = self.settings.borrow_mut();
            settings.pinned_playlists = shown.pins;
            settings.theme = if config::THEMES.iter().any(|theme| theme.name == shown.theme) {
                shown.theme
            } else {
                config::THEMES[0].name.to_string()
            };
            settings.lists = shown.lists;
            self.sharing.enabled.set(profile.enabled);
        }
        let added = profile.added;
        let dates = self.added.borrow().kept() != &added;
        *self.added.borrow_mut() = crate::added::Added::detached(added);
        let after = super::shown(&self.settings.borrow());
        self.tell(&super::Told {
            pins: before.0 != after.0,
            theme: before.1 != after.1,
            lists: before.2 != after.2,
            save: false,
        });
        if dates && matches!(self.current_route(), Some(crate::controller::Route::Playlist(_))) {
            // (The view and the selection kept: B5.)
            self.redraw_keeping_view();
        }
        self.update_sharing_waiting();
    }

    pub(crate) fn update_sharing_waiting(&self) {
        let Some(current) = crate::app_nexus_calls::current() else { return };
        let scope = current.scope();
        let waiting = self.sharing.phase.get() == Phase::Kept
            && self.sharing.enabled.get()
            && self.sharing.entry.borrow().as_ref().is_some_and(|entry| entry.matches(scope))
            && (self.sharing.record_waiting.get() || self.shared_queue_waiting());
        crate::nexus::sharing_waiting(scope, waiting);
    }
}


#[derive(Clone, Copy)]
struct Fetch {
    scope: AppScope,
    fetch: u64,
}

impl Fetch {
    fn done(self, cursor: Option<u64>) {
        let page = cursor.map(|cursor| LinePage { cursor, more: false });
        crate::nexus::sharing_fetched(self.scope, self.fetch, page);
    }
}

fn record_idle(serial: u64) {
    post(move |ctl| {
        if ctl.sharing.network_serial.get() == serial {
            ctl.sharing.record_writing.set(false);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::nexus::{account::{AccountId, DeviceId}, proto::BackendId};

    #[test]
    fn account_explains_missing_sharing_capability_for_new_and_kept_profiles() {
        assert_eq!(profile::mode(false, true, Some(false)), Mode::Paused);
        assert_eq!(profile::mode(true, true, Some(false)), Mode::Paused);
        assert_eq!(sharing_capability_note(Some(false)), "Sharing is unavailable. This server doesn't offer device linking.");
        assert!(sharing_capability_note(None).contains("waiting"));
        assert!(sharing_capability_note(Some(true)).is_empty());
    }

    #[test]
    fn recent_can_start_while_other_reads_and_a_previous_recent_are_pending() {
        use std::sync::mpsc;
        let workers = SharingWorkers::new();
        let (started, observed) = mpsc::channel();
        let (release_read, wait_read) = mpsc::channel();
        let (release_write, wait_write) = mpsc::channel();
        let (release_recent, wait_recent) = mpsc::channel();
        let read = started.clone();
        workers.reads.spawn(move || { read.send("read").unwrap(); let _ = wait_read.recv(); });
        let write = started.clone();
        workers.writes.spawn(move || { write.send("write").unwrap(); let _ = wait_write.recv(); });
        let previous_recent = started.clone();
        workers.recent.spawn(move || { previous_recent.send("previous recent").unwrap(); let _ = wait_recent.recv(); });
        let recent = started.clone();
        workers.recent.spawn(move || { recent.send("recent").unwrap(); });
        let read = started.clone();
        workers.reads.spawn(move || { let _ = read.send("second read"); });
        workers.reads.spawn(move || { let _ = started.send("third read"); });
        let mut occupied = std::array::from_fn(|_| observed.recv_timeout(Duration::from_secs(2)).unwrap());
        occupied.sort();
        assert_eq!(occupied, ["previous recent", "read", "recent", "write"]);
        assert!(observed.recv_timeout(Duration::from_millis(35)).is_err());
        release_read.send(()).unwrap();
        assert_eq!(observed.recv_timeout(Duration::from_secs(2)).unwrap(), "second read");
        assert_eq!(observed.recv_timeout(Duration::from_secs(2)).unwrap(), "third read");
        release_write.send(()).unwrap();
        release_recent.send(()).unwrap();
    }

    #[test]
    fn opening_many_playlists_in_a_blocked_profile_never_repeats_the_notice() {
        let notices = BlockedNotice::default();
        for _ in 0..5 {
            assert!(!notices.should_show(false));
        }
        assert!(notices.should_show(true));
        assert!(!notices.should_show(true));
    }

    #[test]
    fn a_refused_seed_keeps_the_released_schedule_and_the_reason_for_restart() {
        use nexus_core::nexus::record::{MAX_ITEMS, SeedError};
        let root = std::env::temp_dir().join(format!("w12-refused-{}-{}", std::process::id(), fastrand::u64(..)));
        std::fs::create_dir_all(&root).unwrap();
        let scope = Scope { backend: BackendId::from_bytes([8; 16]), account: AccountId::new(1).unwrap(),
            device: DeviceId::new(1).unwrap(), restore: 0 };
        let cases = [
            ((0..=MAX_ITEMS).map(|index| format!("p{index}")).collect(), SeedError::TooMany),
            (vec![], SeedError::Invalid(nexus_core::nexus::wire::BadMessage::TooLarge)),
            (vec!["same".into(), "same".into()], SeedError::DuplicateKey),
        ];
        for (index, (pins, reason)) in cases.into_iter().enumerate() {
            let mut settings = config::Settings { server: "https://music.example.org".into(), username: "wren".into(), ..Default::default() };
            settings.choices.agreed.pins = pins;
            settings.choices.agreed.pins_at = 10;
            let mut legacy = Legacy::of(&settings);
            legacy.carried_to = Some(Legacy::who(&scope.backend.to_hex(), scope.account.get()));
            let folder = legacy.stem();
            let entry = Entry { scope, life: 0, path: root.join(format!("case{index}")), legacy: Some(legacy), kept: false };
            let mut draft = entry.adopted(&folder, &settings, &root.join("notes"), true).unwrap();
            if index == 1 {
                draft.added.lists.entry("p".into()).or_default().insert("s".into(), nexus_core::notes::Note {
                    times: vec![1234567890; 150], at: 10,
                });
                draft.keep(&entry.draft()).unwrap();
            }
            assert!(draft.enabled);
            assert!(matches!(entry.commit_cutover(20).unwrap(), Cutover::Refused(ref words) if words == reason.words()));
            assert!(!entry.path.exists());
            let kept = entry.read_refusal().unwrap();
            assert_eq!((kept.words.as_str(), kept.source), (reason.words(), draft.source_revision));
            assert!(Profile::read(&entry.draft()).unwrap().enabled);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_kept_off_profile_enables_once_and_keeps_its_writer_scope() {
        let root = std::env::temp_dir().join(format!("w19-enable-{}-{}", std::process::id(), fastrand::u64(..)));
        std::fs::create_dir_all(&root).unwrap();
        let scope = Scope { backend: BackendId::from_bytes([8; 16]), account: AccountId::new(1).unwrap(),
            device: DeviceId::new(1).unwrap(), restore: 0 };
        let entry = Entry { scope, life: 1, path: root.join("owner.json"), legacy: None, kept: true };
        let mut profile = Profile::adopt(scope, "owner", None, &config::Settings::default(), Default::default());
        profile.enabled = false;
        let writer = profile.writer.clone();
        profile.choices.agreed.pins = vec!["fixture-pin".into()];
        profile.choices.agreed.pins_at = 20;
        Store::initialize(&entry.path, profile).unwrap();
        let wrong = Entry { scope: Scope { account: AccountId::new(2).unwrap(), ..scope }, ..entry.clone() };
        assert!(wrong.enable_kept(30).is_err());
        let scrub = Store::queue_scrub_marker(&entry.path);
        std::fs::write(&scrub, b"").unwrap();
        assert!(entry.enable_kept(30).is_err());
        std::fs::remove_file(scrub).unwrap();

        for now in [30, 40] {
            let Cutover::Kept(projected) = entry.enable_kept(now).unwrap() else { panic!("seed refused") };
            assert!(projected.enabled);
            assert_eq!(projected.choices.pins, ["fixture-pin"]);
            Store::with(&entry.path, |store| {
                assert!(store.profile.writer == writer);
                assert_eq!(store.profile.outbox.pending().iter().filter(|edit| matches!(
                    edit.item(), nexus_core::nexus::record::Item::Pin { key, .. } if key == "fixture-pin"
                )).count(), 1);
                Ok(())
            }).unwrap();
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_new_account_keeps_edits_in_its_draft_until_the_server_offers_sharing() {
        let root = std::env::temp_dir().join(format!("w19-paused-draft-{}-{}", std::process::id(), fastrand::u64(..)));
        std::fs::create_dir_all(&root).unwrap();
        let notes = root.join("playlist-added.json");
        let settings = config::Settings::default();
        let scope = Scope { backend: BackendId::from_bytes([8; 16]), account: AccountId::new(1).unwrap(),
            device: DeviceId::new(1).unwrap(), restore: 0 };
        let entry = Entry { scope, life: 0, path: root.join("owner"), legacy: None, kept: false };
        let folder = config::person_folder(&scope.backend.to_hex(), scope.account.get());
        assert_eq!(profile::mode(entry.kept, true, Some(false)), Mode::Paused);

        let mut draft = entry.adopted(&folder, &settings, &notes, false).unwrap();
        draft.choose(nexus_core::step::Change::Theme("Rose".into()), 20).unwrap();
        draft.keep(&entry.draft()).unwrap();
        assert!(!entry.path.exists());
        let reopened = entry.adopted(&folder, &settings, &notes, false).unwrap();
        assert_eq!(reopened.shown().theme, "Rose");

        assert_eq!(profile::mode(entry.kept, true, Some(true)), Mode::Shared);
        let Cutover::Kept(profile) = entry.commit_cutover(25).unwrap() else { panic!("seed refused") };
        assert_eq!(profile.choices.theme, "Rose");
        Store::with(&entry.path, |store| {
            assert!(store.profile.outbox.pending().iter().any(|edit| matches!(
                edit.item(), nexus_core::nexus::record::Item::Theme { name } if name == "Rose"
            )));
            Ok(())
        }).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_draft_cannot_seed_choices_older_than_the_released_writer() {
        let root = std::env::temp_dir().join(format!("w12-fresh-{}-{}", std::process::id(), fastrand::u64(..)));
        std::fs::create_dir_all(&root).unwrap();
        let added = root.join("playlist-added.json");
        let mut settings = config::Settings {
            server: "https://music.example.org".into(), username: "wren".into(),
            ..Default::default()
        };
        let scope = Scope { backend: BackendId::from_bytes([8; 16]), account: AccountId::new(1).unwrap(),
            device: DeviceId::new(1).unwrap(), restore: 0 };
        let mut legacy = Legacy::of(&settings);
        legacy.carried_to = Some(Legacy::who(&scope.backend.to_hex(), scope.account.get()));
        let folder = legacy.stem();
        let entry = Entry { scope, life: 0, path: root.join("owner"), legacy: Some(legacy), kept: false };
        settings.choices.agreed.pins = vec!["old".into()];
        settings.choices.agreed.pins_at = 20;
        entry.adopted(&folder, &settings, &added, false).unwrap();

        settings.choices.agreed.pins = vec!["new".into()];
        settings.choices.agreed.pins_at = 30;
        settings.choices.agreed.theme = "Ocean".into();
        settings.choices.agreed.theme_at = 30;
        let mut cutover = entry.adopted(&folder, &settings, &added, false).unwrap();
        cutover.plan(40).unwrap();
        assert_eq!(cutover.shown().pins, ["new"]);
        assert_eq!(cutover.shown().theme, "Ocean");
        assert!(cutover.outbox.pending().iter().any(|edit| matches!(edit.item(), nexus_core::nexus::record::Item::Pin { key, .. } if key == "new")));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_released_sources_survive_an_unrelated_first_handover() {
        let root = std::env::temp_dir().join(format!("w12-released-{}-{}", std::process::id(), fastrand::u64(..)));
        std::fs::create_dir_all(&root).unwrap();
        let added = root.join("playlist-added.json");
        std::fs::write(&added, br#"{"lists":{"p":{"s":{"at":30,"times":[10,20]}}},"seen":["p"]}"#).unwrap();
        let owner = Scope { backend: BackendId::from_bytes([8; 16]), account: AccountId::new(1).unwrap(),
            device: DeviceId::new(1).unwrap(), restore: 0 };
        let other = Scope { account: AccountId::new(2).unwrap(), ..owner };
        let mut settings: config::Settings = serde_json::from_str(
            r#"{"server":"https://music.example.org","username":"wren","sync":false}"#,
        ).unwrap();
        settings.choices.agreed.pins = vec!["p".into()];
        settings.choices.agreed.pins_at = 20;
        let mut legacy = Legacy::of(&settings);
        let first = Entry { scope: other, life: 0, path: root.join("other"), legacy: Some(legacy.clone()), kept: false };
        let other_profile = first.adopted("other", &settings, &added, false).unwrap();
        assert!(other_profile.shown().pins.is_empty());
        assert!(other_profile.added.lists.is_empty());
        settings.username = "gannet".into();
        settings.choices.agreed.pins = vec!["unrelated".into()];
        legacy.carried_to = Some(Legacy::who(&owner.backend.to_hex(), owner.account.get()));
        let folder = legacy.stem();
        let first = Entry { scope: owner, life: 0, path: root.join("owner"), legacy: Some(legacy), kept: false };
        let owner_profile = first.adopted(&folder, &settings, &added, false).unwrap();
        assert_eq!(owner_profile.shown().pins, ["p"]);
        assert_eq!(owner_profile.added.lists["p"]["s"].times, [10, 20]);
        assert!(owner_profile.enabled);
        assert!(serde_json::to_value(&settings).unwrap().get("sync").is_none());
        // A checkpoint written by an older app can also contain the old preference.
        let archive = root.join("sharing-released-source.json");
        let mut released: serde_json::Value = serde_json::from_slice(&std::fs::read(&archive).unwrap()).unwrap();
        released["enabled"] = false.into();
        std::fs::write(&archive, serde_json::to_vec(&released).unwrap()).unwrap();
        let reopened = first.adopted(&folder, &settings, &added, true).unwrap();
        assert!(reopened.enabled);
        assert_eq!(reopened.shown().pins, ["p"]);
        std::fs::remove_dir_all(root).unwrap();
    }
}
