//! Account adoption on the ordered disk worker. A local draft has no sharing
//! authority until the app has verified the host and drained the old jobs.

use std::cell::{Cell, RefCell};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use nexus_core::nexus::{client::AppScope, write::Scope};

use crate::config::{self, Legacy, MusicLogin};
use crate::controller::{Controller, post, with};

use super::profile::{self, Mode, Profile};

// The final wire-up enables first cutover once both schedules are in place.
const CUTOVER_READY: bool = false;

pub(crate) type Opened = Option<(Entry, io::Result<Profile>)>;

#[derive(Clone)]
pub(crate) struct Entry {
    scope: Scope,
    path: PathBuf,
    legacy: Option<Legacy>,
    kept: bool,
}

impl Entry {
    /// Probe on the sign-in worker, including when the development switch is
    /// off. An inaccessible checkpoint is treated like an existing one.
    pub(crate) fn inspect(settings: &Path, scope: Scope, legacy: Option<Legacy>) -> Option<Self> {
        let path = profile::path(settings, scope);
        let kept = !matches!(std::fs::symlink_metadata(&path), Err(error) if error.kind() == io::ErrorKind::NotFound);
        (kept || CUTOVER_READY && crate::nexus::shared_state_test()).then_some(Self { scope, path, legacy, kept })
    }

    fn adopt(&self, folder: &str, released: &config::Settings, added: &Path) -> io::Result<Profile> {
        let dates = if Profile::inherits(self.scope, folder, self.legacy.as_ref(), released) {
            crate::added::Added::read_released(added)?
        } else {
            Default::default()
        };
        Ok(Profile::adopt(self.scope, folder, self.legacy.as_ref(), released, dates))
    }

    fn draft(&self) -> PathBuf {
        self.path.with_extension("local.json")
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
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Released,
    Opening,
    Local,
    Cutting,
    Kept,
    Blocked,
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
    ) {
        self.end_shared_profile();
        let serial = self.sharing.serial.get();
        let Some(entry) = entry else {
            self.legacy_sharing.open();
            return self.signed_in_with_profile(&music, handed, &folder, legacy, &nexus, &email, None);
        };
        self.fence_legacy_sharing();
        self.sharing.phase.set(Phase::Opening);
        *self.sharing.entry.borrow_mut() = Some(entry.clone());
        // Capture this before signed_in_with replaces either field. Reading the
        // original dates here would be a second disk operation on the window.
        let released = self.settings.borrow().clone();
        let old_added = self.paths.added.clone();
        let next_folder = folder.clone();
        self.saver.transaction(move || {
            let opened = if entry.kept {
                Profile::read(&entry.path)
            } else {
                let draft = entry.draft();
                match Profile::read(&draft) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        entry.adopt(&next_folder, &released, &old_added)
                            .and_then(|profile| profile.keep(&draft).map(|()| profile))
                    }
                    result => result,
                }
            }.and_then(|profile| {
                let held = profile.stream.scope();
                if (held.backend, held.account, held.device) != (entry.scope.backend, entry.scope.account, entry.scope.device)
                    || held.restore > entry.scope.restore
                {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "Shared profile identity changed"));
                }
                Ok(profile)
            });
            post(move |ctl| {
                if ctl.sharing.serial.get() != serial {
                    return;
                }
                // signed_in_with may leave the previous player and clears its
                // schedules. Publish the new projection in enter, before it draws.
                ctl.signed_in_with_profile(&music, handed, &folder, legacy, &nexus, &email, Some((entry, opened)));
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

    pub(crate) fn end_shared_profile(&self) {
        self.sharing.serial.set(self.sharing.serial.get().wrapping_add(1));
        self.sharing.settle.stop();
        self.sharing.released_active.set(false);
        self.sharing.phase.set(Phase::Released);
        self.sharing.entry.borrow_mut().take();
        self.ui.global::<crate::ui::Settings>().set_nexus_shared(false);
    }

    pub(crate) fn install_shared_profile(&self, profile: Opened) {
        let Some((entry, opened)) = profile else { return };
        self.sharing.phase.set(match &opened {
            Ok(_) if entry.kept => Phase::Kept,
            Ok(_) => Phase::Local,
            Err(_) => Phase::Blocked,
        });
        *self.sharing.entry.borrow_mut() = Some(entry);
        if let Ok(profile) = opened {
            self.draw_shared_profile(&profile);
        }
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
        let current = crate::app_nexus_calls::current().filter(|now| entry.matches(now.scope()));
        let cap = current.filter(|now| now.verified).map(|now| crate::nexus::sharing_supported(now.scope()));
        let phase = self.sharing.phase.get();
        let mode = profile::mode(entry.kept, crate::nexus::shared_state_test(), cap);
        self.ui.global::<crate::ui::Settings>().set_nexus_shared(!matches!(mode, Mode::Released));
        match phase {
            Phase::Blocked => self.sync_says("This account's shared choices couldn't be opened on this PC."),
            Phase::Opening | Phase::Cutting => {}
            _ => match mode {
                Mode::Released => {
                    if phase != Phase::Released {
                        self.sharing.phase.set(Phase::Released);
                        self.sharing.released_active.set(true);
                        self.settings.borrow_mut().show();
                        *self.added.borrow_mut() = crate::added::Added::load(self.paths.added.clone());
                        self.legacy_sharing.open();
                        self.start_sync();
                    }
                }
                Mode::AwaitHello => {
                    self.fence_legacy_sharing();
                    self.sync_says("Waiting to check what your Nexus server offers.");
                }
                Mode::Paused => {
                    self.fence_legacy_sharing();
                    use nexus_core::nexus::client::LineStatus;
                    self.sync_says(match cap {
                        Some(false) => LineStatus::Unsupported.words(),
                        Some(true) => LineStatus::Disabled.words(),
                        None => LineStatus::Unavailable.words(),
                    });
                }
                Mode::Shared if phase != Phase::Kept => self.begin_shared_cutover(entry),
                Mode::Shared => self.sync_says(""),
            }
        }
    }

    fn begin_shared_cutover(self: &Rc<Self>, entry: Entry) {
        if self.legacy_sharing.allowed() {
            self.fence_legacy_sharing();
        }
        if self.exchange.busy() || self.queue_save.busy() || self.legacy_sharing.queue_reads.get() != 0 {
            self.sharing.settle.start(slint::TimerMode::SingleShot, Duration::from_millis(30), || {
                with(|ctl| ctl.shared_session_changed());
            });
            return;
        }
        self.sharing.phase.set(Phase::Cutting);
        let serial = self.sharing.serial.get();
        let latest_released = self.sharing.released_active.replace(false).then(|| self.settings.borrow().clone());
        let released_added = self.paths.added.clone();
        let folder = self.account();
        self.saver.transaction(move || {
            let committed = Profile::read(&entry.draft()).and_then(|mut profile| {
                if let Some(released) = latest_released {
                    profile = entry.adopt(&folder, &released, &released_added)?;
                }
                let _ = profile.plan(chrono::Utc::now().timestamp());
                profile.keep(&entry.path)?;
                Ok(profile)
            });
            post(move |ctl| {
                if ctl.sharing.serial.get() != serial {
                    return;
                }
                let Ok(profile) = committed else {
                    ctl.sharing.phase.set(Phase::Blocked);
                    ctl.sync_says("This account's shared choices couldn't be kept on this PC.");
                    return;
                };
                let mut kept = entry;
                kept.kept = true;
                *ctl.sharing.entry.borrow_mut() = Some(kept);
                ctl.sharing.phase.set(Phase::Kept);
                ctl.draw_shared_profile(&profile);
                ctl.shared_session_changed();
            });
        });
    }

    pub(crate) fn shared_enabled(&self) -> Option<bool> {
        self.local_profile().then(|| self.sharing.enabled.get())
    }

    fn local_profile(&self) -> bool {
        self.sharing.entry.borrow().is_some() && !self.legacy_sharing.allowed()
    }

    /// A shared click is queued to the disk worker. The released callers draw
    /// on true. For a scoped profile, the worker's acknowledgement draws.
    pub(super) fn choose_shared(&self, change: &nexus_core::step::Change) -> bool {
        if !self.local_profile() {
            return false;
        }
        let change = change.clone();
        self.change_profile(move |profile| {
            profile.choose(change, chrono::Utc::now().timestamp()).map(|()| true).map_err(io::Error::other)
        });
        true
    }

    pub(crate) fn switch_shared(self: &Rc<Self>, on: bool) -> bool {
        if !self.local_profile() {
            return false;
        }
        self.ui.global::<crate::ui::Settings>().set_sync(self.sharing.enabled.get());
        self.change_profile(move |profile| {
            profile.enabled = on;
            if on && let Err(error) = profile.plan(chrono::Utc::now().timestamp()) {
                return Err(io::Error::other(format!("Invalid shared seed: {error:?}")));
            }
            Ok(true)
        });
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
        self.change_added(move |added| {
            added.notice_ids(&playlist, &ids.iter().map(String::as_str).collect::<Vec<_>>(), at);
            false
        });
    }

    /// Use the per-profile dates for this account. The released default
    /// retains its file and the original scheduling for user playlist edits.
    pub(crate) fn change_added(
        &self,
        change: impl FnOnce(&mut crate::added::Added) -> bool + Send + 'static,
    ) {
        if self.local_profile() {
            self.change_profile(move |profile| profile.edit_added(|added| { change(added); }).map_err(io::Error::other));
        } else {
            if change(&mut self.added.borrow_mut()) {
                self.share_soon();
            }
        }
    }

    fn change_profile(&self, change: impl FnOnce(&mut Profile) -> io::Result<bool> + Send + 'static) {
        let phase = self.sharing.phase.get();
        if phase == Phase::Blocked || phase == Phase::Opening {
            self.toast("This account's choices couldn't be saved.");
            return;
        }
        let Some(entry) = self.sharing.entry.borrow().clone() else { return };
        let serial = self.sharing.serial.get();
        self.saver.transaction(move || {
            let path = if entry.kept || entry.path.exists() { entry.path } else { entry.draft() };
            let result = Profile::read(&path).and_then(|mut profile| {
                if !change(&mut profile)? {
                    return Ok(None);
                }
                profile.keep(&path)?;
                Ok(Some(profile))
            });
            post(move |ctl| {
                if ctl.sharing.serial.get() != serial {
                    return;
                }
                match result {
                    Ok(Some(profile)) => {
                        ctl.draw_shared_profile(&profile);
                        ctl.shared_session_changed();
                    }
                    Ok(None) => {}
                    Err(_) => ctl.toast("This account's choices couldn't be saved."),
                }
            });
        });
    }

    fn draw_shared_profile(&self, profile: &Profile) {
        let before = super::shown(&self.settings.borrow());
        let shown = profile.shown();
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
        let added = profile.visible_added();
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
            self.rebuild_tracks();
        }
        self.ui.global::<crate::ui::Settings>().set_sync(profile.enabled);
    }
}
