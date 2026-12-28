//! An account's shared choices, opened on the ordered disk worker. A local draft has no
//! sharing authority until the app has verified the Nexus server.

use std::cell::{Cell, RefCell};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use slint::ComponentHandle as _;

mod player;
mod recent;

use nexus_core::nexus::{
    client::{AppScope, LinePage},
    line::Kind,
    record::{CatchUp, Disposition},
    write::Scope,
};

use crate::config::{self, MusicLogin};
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

pub(crate) type Opened = Option<(Entry, io::Result<Projection>)>;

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

#[derive(Clone)]
pub(crate) struct Entry {
    scope: Scope,
    life: u64,
    path: PathBuf,
    kept: bool,
}

impl Entry {
    /// Probe on the sign-in worker. An inaccessible checkpoint is treated like an existing one.
    pub(crate) fn inspect(settings: &Path, scope: Scope, life: u64) -> Self {
        let path = profile::path(settings, scope);
        let kept = Store::queue_scrub_owed(&path) || !matches!(std::fs::symlink_metadata(&path), Err(error) if error.kind() == io::ErrorKind::NotFound);
        Self { scope, life, path, kept }
    }

    /// What this PC holds for an account that has not been shared yet: its draft, or a new one.
    fn drafted(&self) -> io::Result<Profile> {
        match Profile::read(&self.draft()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            read => return read,
        }
        let profile = Profile::new(self.scope, Default::default(), Default::default(), true);
        profile.keep(&self.draft())?;
        Ok(profile)
    }

    /// The account's choices as this PC holds them: the shared copy, or the draft. Where the
    /// server knows this PC by a new number they go on under that one, and are kept so first.
    fn open(&self) -> io::Result<Projection> {
        if Store::queue_scrub_owed(&self.path) {
            return Err(io::Error::other("The signed-out queue still needs to be removed"));
        }
        if self.kept {
            return Store::with(&self.path, |store| {
                if self.renumber(&mut store.profile)? {
                    store.keep()?;
                }
                Ok(store.profile.projection())
            });
        }
        let mut profile = self.drafted()?;
        if self.renumber(&mut profile)? {
            profile.keep(&self.draft())?;
        }
        Ok(profile.projection())
    }

    /// Puts `profile` under this PC's number now, if that is another. Returns whether it was.
    /// Another account's, or one of a newer history of the server, is refused. (A newer history
    /// under the same number: `carry_shared_profile`, once the server is verified.)
    fn renumber(&self, profile: &mut Profile) -> io::Result<bool> {
        let held = profile.writer.stream.scope();
        if (held.backend, held.account) != (self.scope.backend, self.scope.account) || held.restore > self.scope.restore {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Shared profile identity changed"));
        }
        let another = held.device != self.scope.device;
        if another {
            profile.carry(self.scope).map_err(|error| io::Error::other(format!("{error:?}")))?;
        }
        Ok(another)
    }

    fn draft(&self) -> PathBuf {
        self.path.with_extension("local.json")
    }

    fn commit_cutover(&self, now: i64) -> io::Result<Cutover> {
        let mut profile = Profile::read(&self.draft())?;
        if profile.writer.stream.scope() != self.scope {
            profile.carry(self.scope).map_err(|error| io::Error::other(format!("{error:?}")))?;
        }
        profile.enabled = true;
        if let Err(reason) = profile.plan(now) {
            return Ok(Cutover::Refused(reason.words().into()));
        }
        let projection = profile.projection();
        Store::initialize(&self.path, profile)?;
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
    network: RefCell<Option<Session>>,
    network_serial: Cell<u64>,
    record_writing: Cell<bool>,
    record_waiting: Cell<bool>,
    /// The theme of this PC with nobody signed in, while an account's own is shown.
    own_theme: RefCell<Option<String>>,
    carrying: Cell<bool>,
    seed_refusal: RefCell<Option<String>>,
    blocked_notice: BlockedNotice,
    player: player::PlayerSharing,
    recent: recent::Recent,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    /// Nobody's is open.
    #[default]
    Closed,
    Opening,
    Local,
    Cutting,
    Kept,
    /// Too much, or something that can't be shared: kept on this PC, and not tried again in
    /// this run.
    Refused,
    Blocked,
}

enum Cutover {
    Kept(Projection),
    Refused(String),
}

#[derive(Default)]
struct BlockedNotice(Cell<bool>);

impl BlockedNotice {
    fn should_show(&self, explicit: bool) -> bool {
        explicit && !self.0.replace(true)
    }
}

impl Controller {
    /// Opens the account's choices on the ordered worker, and enters the app with them.
    pub(crate) fn hand_profile(
        self: &Rc<Self>,
        entry: Option<Entry>,
        music: MusicLogin,
        handed: (u64, u64),
        folder: String,
        nexus: String,
        email: String,
        fresh_sign_in: bool,
    ) {
        self.end_shared_profile();
        let serial = self.sharing.serial.get();
        let Some(entry) = entry else {
            return self.signed_in_with_profile(&music, handed, &folder, &nexus, &email, None, fresh_sign_in);
        };
        self.sharing.phase.set(Phase::Opening);
        *self.sharing.entry.borrow_mut() = Some(entry.clone());
        *self.sharing.own_theme.borrow_mut() = Some(self.settings.borrow().theme.clone());
        self.saver.transaction(move || {
            let opened = entry.open();
            post(move |ctl| {
                if ctl.sharing.serial.get() != serial {
                    return;
                }
                // signed_in_with may leave the previous player and clears its
                // schedules. Publish the new projection in enter, before it draws.
                if crate::nexus::music_hand_is_current(handed) {
                    ctl.signed_in_with_profile(&music, handed, &folder, &nexus, &email, Some((entry, opened)), fresh_sign_in);
                }
            });
        });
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
        self.end_shared_queue();
        self.sharing.recent.clear();
        self.sharing.record_waiting.set(false);
        self.sharing.seed_refusal.borrow_mut().take();
        self.sharing.carrying.set(false);
        if let Some(theme) = self.sharing.own_theme.borrow_mut().take() {
            self.settings.borrow_mut().theme = theme;
            self.settings.borrow_mut().show();
            self.apply_theme();
        }
        self.sharing.phase.set(Phase::Closed);
        self.sharing.entry.borrow_mut().take();
    }

    pub(crate) fn install_shared_profile(&self, profile: Opened) {
        let Some((mut entry, opened)) = profile else {
            *self.added.borrow_mut() = Default::default();
            return;
        };
        self.sharing.seed_refusal.borrow_mut().take();
        if self.sharing.own_theme.borrow().is_none() {
            *self.sharing.own_theme.borrow_mut() = Some(self.settings.borrow().theme.clone());
        }
        self.sharing.phase.set(match &opened {
            Ok(_) if entry.kept => Phase::Kept,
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
        let mode = profile::mode(entry.kept, cap);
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
            // (The reason is what `sync_says` says, whatever it is given.)
            Phase::Refused => self.sync_says(""),
            Phase::Closed | Phase::Opening | Phase::Cutting => {}
            _ => match mode {
                Mode::AwaitHello => self.sync_says(sharing_capability_note(cap)),
                Mode::Paused => {
                    self.suspend_shared_network();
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

    pub(super) fn shared_seed_refusal(&self) -> Option<String> {
        self.sharing.seed_refusal.borrow().clone()
    }

    fn begin_shared_cutover(self: &Rc<Self>, entry: Entry) {
        self.sharing.phase.set(Phase::Cutting);
        let Some(scope) = crate::app_nexus_calls::current().map(|context| context.scope()) else {
            self.sharing.phase.set(Phase::Local);
            return;
        };
        let serial = self.sharing.serial.get();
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
            let committed = entry.commit_cutover(chrono::Utc::now().timestamp());
            post(move |ctl| {
                if ctl.sharing.serial.get() != serial {
                    return;
                }
                let profile = match committed {
                    Ok(Cutover::Kept(profile)) => profile,
                    Ok(Cutover::Refused(words)) => {
                        *ctl.sharing.seed_refusal.borrow_mut() = Some(words);
                        ctl.sharing.phase.set(Phase::Refused);
                        return ctl.shared_session_changed();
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

    /// The settings as they are kept: the account's own pins, lists and theme are kept with
    /// its other choices (`profile`), and these are this PC's with nobody signed in.
    pub(crate) fn with_own_settings(&self, save: impl FnOnce(&config::Settings)) {
        let current = self.settings.borrow();
        if let Some(theme) = self.sharing.own_theme.borrow().as_ref() {
            let mut own = current.clone();
            own.theme.clone_from(theme);
            own.show();
            save(&own);
        } else {
            save(&current);
        }
    }

    fn local_profile(&self) -> bool {
        self.sharing.entry.borrow().is_some()
    }

    /// A shared click is queued to the disk worker, whose acknowledgement draws it. False
    /// with nobody's choices open: the caller keeps it.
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

    /// When songs were added, changed by an edit the person made and the server has taken.
    pub(crate) fn change_added(&self, change: impl FnOnce(&mut crate::added::Added) + Send + 'static) {
        if self.local_profile() {
            self.change_profile(move |profile| profile.edit_added(change).map_err(|error| io::Error::other(format!("{error:?}"))));
        } else {
            change(&mut self.added.borrow_mut());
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
        *self.added.borrow_mut() = crate::added::Added::of(added);
        let after = super::shown(&self.settings.borrow());
        self.tell(&super::Told {
            pins: before.0 != after.0,
            theme: before.1 != after.1,
            lists: before.2 != after.2,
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
        assert_eq!(profile::mode(false, Some(false)), Mode::Paused);
        assert_eq!(profile::mode(true, Some(false)), Mode::Paused);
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
    fn a_refused_seed_keeps_the_choices_on_this_pc_and_is_tried_again_at_a_restart() {
        use nexus_core::nexus::record::{MAX_ITEMS, SeedError};
        let root = std::env::temp_dir().join(format!("w12-refused-{}-{}", std::process::id(), fastrand::u64(..)));
        std::fs::create_dir_all(&root).unwrap();
        let scope = Scope { backend: BackendId::from_bytes([8; 16]), account: AccountId::new(1).unwrap(),
            device: DeviceId::new(1).unwrap(), restore: 0 };
        let cases = [
            ((0..=MAX_ITEMS).map(|index| format!("p{index}")).collect::<Vec<_>>(), SeedError::TooMany),
            (vec![], SeedError::Invalid(nexus_core::nexus::wire::BadMessage::TooLarge)),
            (vec!["same".into(), "same".into()], SeedError::DuplicateKey),
        ];
        for (index, (pins, reason)) in cases.into_iter().enumerate() {
            let entry = Entry { scope, life: 0, path: root.join(format!("case{index}")), kept: false };
            let mut draft = entry.drafted().unwrap();
            draft.choices.agreed.pins = pins.clone();
            draft.choices.agreed.pins_at = 10;
            if index == 1 {
                draft.added.lists.entry("p".into()).or_default().insert("s".into(), nexus_core::notes::Note {
                    times: vec![1234567890; 450], at: 10,
                });
            }
            draft.keep(&entry.draft()).unwrap();
            for _start in 0..2 {
                assert!(matches!(entry.commit_cutover(20).unwrap(), Cutover::Refused(ref words) if words == reason.words()));
                assert!(!entry.path.exists());
                assert_eq!(entry.drafted().unwrap().choices.agreed.pins, pins);
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_kept_off_profile_enables_once_and_keeps_its_writer_scope() {
        let root = std::env::temp_dir().join(format!("w19-enable-{}-{}", std::process::id(), fastrand::u64(..)));
        std::fs::create_dir_all(&root).unwrap();
        let scope = Scope { backend: BackendId::from_bytes([8; 16]), account: AccountId::new(1).unwrap(),
            device: DeviceId::new(1).unwrap(), restore: 0 };
        let entry = Entry { scope, life: 1, path: root.join("owner.json"), kept: true };
        let mut profile = Profile::new(scope, Default::default(), Default::default(), true);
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

    /// This PC as the server knows it: by this device number.
    fn numbered(device: u64) -> Scope {
        Scope { backend: BackendId::from_bytes([8; 16]), account: AccountId::new(1).unwrap(),
            device: DeviceId::new(device).unwrap(), restore: 1 }
    }

    /// The server gives a PC a new number when the PC's device secret is lost, or when it signed
    /// in to another server meanwhile. Nothing the person chose is lost by that.
    #[test]
    fn a_shared_copy_goes_on_under_a_new_device_number_with_every_choice() {
        use nexus_core::{nexus::record::{Edit, Item, Key, Outcome, Refused, Version, WriteAnswer}, step::Change};
        let root = std::env::temp_dir().join(format!("nexus-new-number-{}-{}", std::process::id(), fastrand::u64(..)));
        std::fs::create_dir_all(&root).unwrap();
        let entry = |scope| Entry { scope, life: 1, path: root.join("owner.json"), kept: true };
        let mut profile = Profile::new(numbered(1), Default::default(), Default::default(), true);
        // Half way through the first sharing: one choice was refused, the other has no answer yet.
        profile.choose(Change::Theme("Rose".into()), 10).unwrap();
        profile.choose(Change::Pin("fern".into()), 10).unwrap();
        profile.plan(10).unwrap();
        // The server's own, as last read.
        profile.replica.items.insert(Key::List("playlist:p".into()), Version {
            edit: Edit::new(5, Item::List { key: "playlist:p".into(), shuffle: false, sort: 3, descending: true, sort_chosen: true }).unwrap(),
            device: DeviceId::new(1).unwrap(), restore: 1, number: std::num::NonZeroU64::MIN,
        });
        (profile.replica.revision, profile.replica.observed) = (Some(60), 60);
        Store::initialize(&entry(numbered(1)).path, profile).unwrap();
        Store::with(&entry(numbered(1)).path, |store| {
            let write = store.reserve_record()?.unwrap();
            store.finish_record(WriteAnswer { identity: write.identity().unwrap(), floor: write.number.get(), revision: 60,
                outcome: Outcome::Refused(Refused::AccountFull) })?;
            assert!(store.reserve_record()?.is_some());
            let prior = store.profile.outbox.pending().len();
            store.profile.choose(Change::Pin("ivy".into()), 30).unwrap();
            store.keep_local(prior)
        }).unwrap();

        // At the sign-in, and at the next start.
        for _ in 0..2 {
            Store::forget();
            let opened = entry(numbered(2)).open().unwrap();
            assert!(opened.scope == numbered(2) && opened.record_waiting);
            assert_eq!((opened.choices.theme.as_str(), &opened.choices.pins[..]), ("Rose", &["fern".to_string(), "ivy".into()][..]));
            assert_eq!(opened.choices.lists["playlist:p"].sort, 3);
        }
        Store::with(&entry(numbered(2)).path, |store| {
            assert!(store.profile.import.seeding() && store.profile.holds.len() == 1);
            assert_eq!(store.profile.replica.revision, Some(60), "read on from there");
            assert_eq!(store.profile.outbox.pending().iter().map(Edit::changed_at).collect::<Vec<_>>(), [10, 30]);
            let write = store.reserve_record()?.unwrap();
            assert!(write.scope == numbered(2) && write.number.get() == 1 && write.payload.changed_at() == 10);
            Ok(())
        }).unwrap();

        // A new number and a server put back: what was read of it is read afresh.
        let opened = entry(Scope { restore: 2, ..numbered(3) }).open().unwrap();
        assert_eq!((opened.choices.theme.as_str(), opened.choices.pins.len(), opened.choices.lists.len()), ("Rose", 2, 0));
        Store::forget();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_draft_goes_on_under_a_new_device_number() {
        let root = std::env::temp_dir().join(format!("nexus-new-number-draft-{}-{}", std::process::id(), fastrand::u64(..)));
        std::fs::create_dir_all(&root).unwrap();
        let entry = |scope| Entry { scope, life: 1, path: root.join("owner.json"), kept: false };
        let mut draft = entry(numbered(1)).drafted().unwrap();
        draft.choose(nexus_core::step::Change::Theme("Rose".into()), 20).unwrap();
        draft.keep(&entry(numbered(1)).draft()).unwrap();
        for _ in 0..2 {
            let opened = entry(numbered(2)).open().unwrap();
            assert!(opened.scope == numbered(2) && opened.choices.theme == "Rose");
            assert!(Profile::read(&entry(numbered(2)).draft()).unwrap().writer.stream.scope() == numbered(2), "kept so");
        }
        let Cutover::Kept(shared) = entry(numbered(2)).commit_cutover(25).unwrap() else { panic!("seed refused") };
        assert!(shared.scope == numbered(2) && shared.choices.theme == "Rose" && shared.record_waiting);
        Store::forget();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_choices_of_another_account_or_of_a_newer_history_are_refused_and_left_as_they_are() {
        let root = std::env::temp_dir().join(format!("nexus-new-number-refused-{}-{}", std::process::id(), fastrand::u64(..)));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("owner.json");
        let entry = |scope, kept| Entry { scope, life: 1, path: path.clone(), kept };
        entry(numbered(1), false).drafted().unwrap();
        Store::initialize(&path, Profile::new(numbered(1), Default::default(), Default::default(), true)).unwrap();
        for (kept, file) in [(true, root.join("owner.store/queue.json")), (false, entry(numbered(1), false).draft())] {
            let before = std::fs::read(&file).unwrap();
            for other in [
                Scope { account: AccountId::new(2).unwrap(), ..numbered(2) },
                Scope { backend: BackendId::from_bytes([9; 16]), ..numbered(2) },
                Scope { restore: 0, ..numbered(2) },
            ] {
                assert!(entry(other, kept).open().is_err());
                assert!(std::fs::read(&file).unwrap() == before);
            }
        }
        // Nor while the queue of who signed out is still to be removed.
        std::fs::write(Store::queue_scrub_marker(&path), b"").unwrap();
        assert!(entry(numbered(2), true).open().is_err());
        std::fs::remove_file(Store::queue_scrub_marker(&path)).unwrap();
        assert!(entry(numbered(1), true).open().unwrap().scope == numbered(1));
        Store::forget();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_new_account_keeps_edits_in_its_draft_until_the_server_offers_sharing() {
        let root = std::env::temp_dir().join(format!("w19-paused-draft-{}-{}", std::process::id(), fastrand::u64(..)));
        std::fs::create_dir_all(&root).unwrap();
        let scope = Scope { backend: BackendId::from_bytes([8; 16]), account: AccountId::new(1).unwrap(),
            device: DeviceId::new(1).unwrap(), restore: 0 };
        let entry = Entry { scope, life: 0, path: root.join("owner"), kept: false };
        assert_eq!(profile::mode(entry.kept, Some(false)), Mode::Paused);

        let mut draft = entry.drafted().unwrap();
        draft.choose(nexus_core::step::Change::Theme("Rose".into()), 20).unwrap();
        draft.keep(&entry.draft()).unwrap();
        assert!(!entry.path.exists());
        let reopened = entry.drafted().unwrap();
        assert_eq!(reopened.shown().theme, "Rose");

        assert_eq!(profile::mode(entry.kept, Some(true)), Mode::Shared);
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

    /// AT9 check (not reproduced on e3433692; already cured by 8f53c7db): when this PC signs in
    /// again under a new device number (same restore, or a server put-back advancing restore),
    /// the controller opens the kept profile cleanly without entering `Phase::Blocked`, shows no
    /// error toast, and saves subsequent theme and pin choices under the new device number.
    #[test]
    fn choices_and_pins_still_save_through_controller_after_a_new_device_number() {
        use nexus_core::step::Change;
        let events = crate::controller::test_loop::take();
        let drain = |ctl: &Rc<Controller>| {
            for _ in 0..4 {
                assert!(ctl.saver.flush());
                while let Ok(job) = events.jobs.try_recv() {
                    job();
                }
            }
        };

        for (label, next_scope) in [
            ("same-restore", numbered(2)),
            ("after-put-back", Scope { restore: 2, ..numbered(2) }),
        ] {
            let root = std::env::temp_dir().join(format!("nexus-at9-{label}-{}-{}", std::process::id(), fastrand::u64(..)));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            let paths = config::Paths::in_dir(&root);

            // Previous sign-in under device 1 kept a shared profile with theme "Green" and pin "fern".
            let old_scope = numbered(1);
            let path = profile::path(&paths.settings, old_scope);
            let mut initial = Profile::new(old_scope, Default::default(), Default::default(), true);
            initial.choose(Change::Theme("Green".into()), 10).unwrap();
            initial.choose(Change::Pin("fern".into()), 10).unwrap();
            initial.plan(10).unwrap();
            Store::initialize(&path, initial).unwrap();
            Store::forget();

            // Next sign-in arrives with device 2 (same restore or newer restore after put-back).
            let ctl = Controller::test_window(paths.clone());
            let entry = Entry::inspect(&ctl.paths.settings, next_scope, 2);
            assert!(entry.kept);
            let opened = entry.open();
            assert!(opened.is_ok(), "{label}: entry.open failed: {:?}", opened.as_ref().err());
            ctl.install_shared_profile(Some((entry, opened)));
            assert!(ctl.sharing.phase.get() == Phase::Kept, "{label}: must not enter Phase::Blocked");
            assert_eq!(ctl.settings.borrow().theme, "Green", "{label}");
            assert_eq!(ctl.settings.borrow().pinned_playlists, ["fern"], "{label}");

            // Changing a choice and a pin saves without any failure toast.
            let toast = ctl.ui.global::<crate::ui::Toast>();
            toast.set_visible(false);
            toast.set_text("".into());
            assert!(ctl.choose_shared(&Change::Theme("Ember".into())));
            assert!(ctl.choose_shared(&Change::Pin("moss".into())));
            drain(&ctl);

            assert!(!toast.get_visible(), "{label}: unexpected toast {:?}", toast.get_text());
            assert!(ctl.sharing.phase.get() == Phase::Kept, "{label}");
            assert_eq!(ctl.settings.borrow().theme, "Ember", "{label}");
            assert_eq!(ctl.settings.borrow().pinned_playlists, ["fern", "moss"], "{label}");

            ctl.release_test_window();
            drop(ctl);
            Store::forget();

            // Persisted on disk under the new device number, ready to send from write number 1.
            Store::with(&path, |store| {
                assert_eq!(store.profile.writer.stream.scope(), next_scope, "{label}");
                let shown = store.profile.shown();
                assert_eq!(shown.theme, "Ember", "{label}");
                assert_eq!(shown.pins, ["fern", "moss"], "{label}");
                let write = store.reserve_record()?.expect("pending write under new device number");
                assert_eq!(write.scope, next_scope, "{label}");
                assert_eq!(write.number.get(), 1, "{label}");
                Ok(())
            }).unwrap();
            Store::forget();
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    /// AT9 check for a kept-off profile (`enabled: false`): renumbering on open lets
    /// `enable_kept` succeed under the new device number without entering `Phase::Blocked`.
    #[test]
    fn a_kept_off_profile_still_enables_and_saves_after_a_new_device_number() {
        use nexus_core::step::Change;
        let root = std::env::temp_dir().join(format!("nexus-at9-off-{}-{}", std::process::id(), fastrand::u64(..)));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("owner.json");
        let mut initial = Profile::new(numbered(1), Default::default(), Default::default(), false);
        initial.choose(Change::Pin("fern".into()), 10).unwrap();
        Store::initialize(&path, initial).unwrap();
        Store::forget();

        let entry = Entry { scope: numbered(2), life: 2, path: path.clone(), kept: true };
        let opened = entry.open().unwrap();
        assert_eq!(opened.scope, numbered(2));
        assert!(!opened.enabled);
        let Cutover::Kept(enabled) = entry.enable_kept(20).unwrap() else { panic!("seed refused") };
        assert!(enabled.enabled);
        assert_eq!(enabled.scope, numbered(2));
        assert_eq!(enabled.choices.pins, ["fern"]);
        Store::forget();
        let _ = std::fs::remove_dir_all(&root);
    }
}
