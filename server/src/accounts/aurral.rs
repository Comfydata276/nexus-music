//! Admin-only Aurral account management. Any remote write starts with a
//! durable intention, and the writer never waits for an Aurral request.

use std::{collections::HashSet, sync::{Arc, Mutex}, time::Duration};

use hmac::{Hmac, KeyInit, Mac};
use nexus_core::nexus::{
    account::{self, AccountId, Email, GrantSecret, Name, RequestId},
    admin::{self, Action, ChangeMusicAdmin, CodeDelivery, Denial, NamedChange, MusicChange,
        MusicProblem::{self, *}, Refusal, Reply},
    kept::{Account, GrantIntent, Status},
};
use sha2::Sha256;
use zeroize::Zeroizing;

use super::{
    admin::{check_removal, make_account, spend},
    music::{answer, busy, caller, live_admin, not_dealt_with, refused, target},
    session::{Accounts, Answer},
    setup::random,
};
use crate::{
    music::aurral::{self as native, Login, Native},
    store::{keeper::Keeper, aurral::{self, Admin, Work, WorkKind}},
};

const PAGE_WAIT: Duration = Duration::from_secs(7);
const WORK_WITHIN: Duration = Duration::from_secs(16);
const REMOVAL_FIRST_ATTEMPT: Duration = Duration::from_secs(5);
const RETRY_SECONDS: [u64; 4] = [60, 300, 900, 3600];

#[derive(Default)]
pub(super) struct Running(Arc<Mutex<HashSet<u64>>>);

struct Operation(Arc<Mutex<HashSet<u64>>>, u64);

impl Running {
    fn claim(&self, account: u64) -> Option<Operation> {
        self.0.lock().unwrap().insert(account).then(|| Operation(self.0.clone(), account))
    }

    fn includes(&self, account: u64) -> bool {
        self.0.lock().unwrap().contains(&account)
    }
}

impl Drop for Operation {
    fn drop(&mut self) { self.0.lock().unwrap().remove(&self.1); }
}

fn scope_email() -> Email {
    Email::new("aurral-operation@kept-apart.invalid").expect("a static grant scope")
}

// The existing grant machine still checks the caller, request ID, and base
// action (including the account revision for deletion). The stored grant
// secret is derived from the browser's secret and the exact Aurral action,
// so it cannot be spent on the base action or with a different choice.
pub(super) fn intent(
    keeper: &mut Keeper, actor: &Account, change: &MusicChange, request_id: RequestId,
) -> Result<GrantIntent, Refusal> {
    let action = match change {
        MusicChange::Add(add) => Action::CreateAccount(add.email.clone()),
        MusicChange::Remove(account) => Action::DeleteAccount(*account),
        _ => Action::CreateAccount(scope_email()),
    };
    let selected = action.target_account().map(|id| target(keeper, actor.state().id.get(), id))
        .transpose()?.flatten();
    let state = action.target_account().map(|_| selected.as_ref().unwrap_or(actor).state());
    NamedChange { request_id, action }.grant_intent(state).ok_or(Refusal::Malformed)
}

pub(super) fn binding(
    keeper: &mut Keeper, actor: &Account, address: &str, change: &MusicChange,
) -> Result<Zeroizing<[u8; 32]>, Refusal> {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(Zeroizing::new(keeper.seal_key()).as_slice()).expect("HMAC key");
    mac.update(b"Nexus Aurral grant binding v1\0");
    mac.update(&keeper.restore().to_be_bytes());
    mac.update(&keeper.aurral().revision.to_be_bytes());
    if let Some(id) = change.account() {
        // A pending removal belongs to a tombstone and can still be resumed.
        if matches!(change, MusicChange::Resume(_) | MusicChange::Abandon(_)) {
            let current = keeper.aurral().jobs.get(&id.get()).ok_or(Refusal::NotAllowed(Denial::Conflict))?;
            // Scheduling counters may move while a confirmation is open.
            let operation = serde_json::to_vec(&(&current.kind, &current.username, current.cutoff, current.retain_user))
                .map_err(not_dealt_with)?;
            mac.update(&operation);
        } else {
            let selected = target(keeper, actor.state().id.get(), id)?;
            let state = selected.as_ref().unwrap_or(actor).state();
            mac.update(&state.revision.to_be_bytes());
        }
    }
    mac.update(&(address.len() as u64).to_be_bytes());
    mac.update(address.as_bytes());
    let change = Zeroizing::new(serde_json::to_vec(change).map_err(not_dealt_with)?);
    mac.update(&change);
    Ok(Zeroizing::new(mac.finalize().into_bytes().into()))
}

pub(super) fn bound_secret(binding: &[u8; 32], secret: &GrantSecret) -> GrantSecret {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(binding).expect("HMAC key");
    mac.update(b"Nexus Aurral grant secret v1\0");
    mac.update(secret.expose_bytes());
    GrantSecret::from_bytes(mac.finalize().into_bytes().into())
}

pub(super) fn pending_for(keeper: &Keeper, id: AccountId) -> bool {
    keeper.aurral().jobs.contains_key(&id.get())
}

type KnownAdmin = (u64, String, Zeroizing<String>);

fn saved_admin(keeper: &Keeper, internal: &str) -> Result<KnownAdmin, MusicProblem> {
    let settings = keeper.aurral();
    let admin = Admin::saved(keeper).map_err(|_| SaveFailed)?.filter(|admin| admin.internal == internal).ok_or(NeedsAdmin)?;
    let password = admin.open(keeper, settings.revision).ok_or(NeedsAdmin)?;
    Ok((settings.revision, admin.name.clone(), password))
}

/// Whether an admin sign-in is saved that can be used at this address.
pub(crate) fn has_admin(keeper: &Keeper, internal: &str) -> bool {
    saved_admin(keeper, internal).is_ok()
}

pub(super) fn password() -> Result<Zeroizing<String>, MusicProblem> {
    // 192 random bits encoded as 48 lower-case hexadecimal characters.
    let bytes = random::<24>().ok_or(SaveFailed)?;
    let mut text = Zeroizing::new(String::with_capacity(bytes.len() * 2));
    for byte in bytes.iter() {
        use std::fmt::Write;
        write!(&mut *text, "{byte:02x}").expect("writing to a string");
    }
    Ok(text)
}

fn start_work(
    keeper: &mut Keeper, account: AccountId, internal: &str, username: String,
    kind: WorkKind,
) -> Result<Work, MusicProblem> {
    let kept = keeper.load(account.get()).map_err(|_| SaveFailed)?;
    let mut work = Work {
        account: account.get(), restore: keeper.restore(), count: kept.state().music_login,
        internal: internal.to_owned(), username, kind, cutoff: false, retain_user: false, failures: 0, due: 0, cutoff_since: None, last_problem: None,
    };
    if matches!(work.kind, WorkKind::Create { .. } | WorkKind::Renew { .. }) {
        let sealed = work.seal(keeper, &password()?).ok_or(SaveFailed)?;
        match &mut work.kind {
            WorkKind::Create { candidate, .. } | WorkKind::Renew { candidate, .. } => *candidate = sealed,
            WorkKind::Remove { .. } => unreachable!(),
        }
    }
    Ok(work)
}

fn create_work(keeper: &mut Keeper, account: AccountId, internal: &str, username: Name) -> Result<Work, MusicProblem> {
    if pending_for(keeper, account) { return Err(Pending); }
    if !native::valid_username(username.as_str()) { return Err(InvalidName); }
    saved_admin(keeper, internal)?;
    let kept = keeper.load(account.get()).map_err(|_| SaveFailed)?;
    if kept.state().music_login != 0 || kept.state().status == Status::Deleted { return Err(UserChanged); }
    let kind = WorkKind::Create { candidate: Vec::new(), user_id: None };
    // Aurral keeps every name in small letters.
    start_work(keeper, account, internal, username.as_str().to_ascii_lowercase(), kind)
}

fn remember(keeper: &mut Keeper, work: Work) -> Result<Work, MusicProblem> {
    let mut settings = keeper.aurral().clone();
    settings.queue(work.clone());
    keeper.keep_aurral(settings).map_err(|_| SaveFailed)?;
    Ok(work)
}

pub(super) struct Cutoff {
    pub settings: Option<(AccountId, aurral::Settings)>,
    pub result: Result<Option<Work>, MusicProblem>,
}

pub(super) fn prepare_cutoff(
    keeper: &mut Keeper, id: AccountId, internal: &str, deleting: bool, retain_user: bool, now: u64,
) -> Cutoff {
    let Ok(kept) = keeper.load(id.get()) else {
        return Cutoff { settings: None, result: Err(SaveFailed) };
    };
    let prior = keeper.aurral().jobs.get(&id.get());
    // One being made has a password that never left this server: nobody can use it, so there is
    // nothing to take from a person who is switched off. It goes on waiting to be finished.
    if !deleting && !kept.state().music_managed { return Cutoff { settings: None, result: Ok(None) }; }
    if let Some(work) = prior.filter(|work| matches!(work.kind, WorkKind::Create { .. })) {
        let (mut work, mut settings) = (work.clone(), keeper.aurral().clone());
        // Made at another address, or before a copy was put back: not to be found again.
        if work.internal != internal || work.restore != keeper.restore() {
            settings.settle(&work, Some(Unrecoverable), now);
            return Cutoff { settings: Some((id, settings)), result: Ok(None) };
        }
        // It never was anybody's: what there is of it goes, also where the user would be kept.
        work.cutoff = true;
        work.cutoff_since.get_or_insert(now);
        work.due = 0;
        settings.queue(work.clone());
        return Cutoff { settings: Some((id, settings)), result: Ok(Some(work)) };
    }
    if let Some(work) = prior.filter(|work| work.closing() && work.internal != internal) {
        // A changed address is not evidence about the user at the old one.
        if deleting && retain_user && matches!(work.kind, WorkKind::Renew { .. }) {
            let mut work = work.clone();
            work.retain_user = true;
            let mut settings = keeper.aurral().clone();
            settings.queue(work);
            return Cutoff { settings: Some((id, settings)), result: Err(AddressChanged) };
        }
        return Cutoff { settings: None, result: Err(if deleting { Pending } else { AddressChanged }) };
    }
    let mut settings = keeper.aurral().clone();
    if !kept.state().music_managed && retain_user {
        if settings.jobs.contains_key(&id.get()) {
            return Cutoff { settings: None, result: Err(Pending) };
        }
        return Cutoff { settings: None, result: Ok(None) };
    }
    let result = aurral::owner(keeper, id, internal).map_err(|_| SaveFailed)
        .and_then(|owner| owner.ok_or(UserChanged))
        .and_then(|(user_id, name)| {
            let deleting_remote = deleting && !retain_user;
            let prior = settings.jobs.get(&id.get()).filter(|work| {
                !deleting_remote && work.internal == internal && work.restore == keeper.restore()
                    && matches!(&work.kind, WorkKind::Renew { user_id: prior, .. } if *prior == user_id)
            });
            let mut work = match prior {
                Some(work) => work.clone(),
                None => start_work(keeper, id, internal, name,
                    if deleting_remote { WorkKind::Remove { user_id } }
                    else { WorkKind::Renew { user_id, candidate: Vec::new(), switching_off: false } }
                )?,
            };
            work.cutoff = true;
            work.cutoff_since.get_or_insert(now);
            work.retain_user = retain_user;
            work.due = 0;
            Ok(work)
        });
    match &result {
        Ok(work) => settings.queue(work.clone()),
        Err(problem) => {
            settings.jobs.remove(&id.get());
            settings.note(id.get(), aurral::last_username(keeper, id), true, false, Some(*problem), now);
        }
    }
    Cutoff { settings: Some((id, settings)), result: result.map(Some) }
}

enum Plan {
    Save { change: admin::MusicAdmin, revision: u64 },
    Done,
    Work(Result<Option<Work>, MusicProblem>, bool),
    Added(AccountId, account::OneTimeCode, Result<Option<Work>, MusicProblem>),
}

impl Accounts {
    /// The admin, signed in at Aurral: the sign-in there is, while it lasts.
    pub(crate) async fn aurral_admin(&self) -> Result<Login, MusicProblem> {
        let internal = self.music.internal.clone();
        let (revision, name, password) = self.desk.ask(move |keeper| saved_admin(keeper, &internal)).await.map_err(|_| Busy)??;
        let api = Native { client: &self.music.client, address: &self.music.internal };
        self.music.managed.lock().await.admin(&api, revision, &name, &password).await.cloned()
    }

    /// Aurral did not take this sign-in: the next one signs in anew.
    pub(crate) async fn aurral_admin_ended(&self, login: &Login) {
        self.music.managed.lock().await.ended(login);
    }

    pub async fn get_aurral(&self, session: account::Session, request: admin::GetMusicAdmin, passive: bool) -> Answer {
        let internal = self.music.internal.clone();
        let now = (self.clock)();
        self.read_admin_as(session, request.head, passive, move |keeper| {
            let saved = keeper.aurral();
            let name = Admin::saved(keeper).map_err(not_dealt_with)?.and_then(|admin| Name::new(&admin.name));
            let available = saved_admin(keeper, &internal).is_ok();
            let jobs = saved.jobs.iter().filter_map(|(&id, work)| Some(admin::MusicJob {
                account: AccountId::new(id)?, name: Name::new(&work.username), waiting: true,
                cutoff: work.closing(), retained: false,
                trying_minutes: work.cutoff_since.map_or(0, |since| now.saturating_sub(since) / 60_000),
                problem: if work.internal != internal { Some(AddressChanged) } else { work.last_problem },
            })).chain(saved.outcomes.iter().filter_map(|(&id, outcome)| Some(admin::MusicJob {
                account: AccountId::new(id)?, name: outcome.username.as_deref().and_then(Name::new),
                waiting: false, cutoff: outcome.cutoff, retained: outcome.retained, trying_minutes: 0, problem: outcome.problem,
            }))).collect();
            Ok(admin::MusicAdminSetting { name, available, pending: admin::MusicJobs(jobs) })
        }).await
    }

    pub async fn change_aurral(self: &Arc<Self>, session: account::Session, request: ChangeMusicAdmin) -> Answer {
        match self.changing_aurral(session, request).await {
            Ok(result) => result,
            Err(reason) => refused(reason),
        }
    }

    async fn changing_aurral(self: &Arc<Self>, session: account::Session, request: ChangeMusicAdmin) -> Result<Answer, Refusal> {
        let hash = self.admin_hash(&session, &request.head)?;
        let internal = self.music.internal.clone();
        let head = account::RequestHead { speaks: request.head.speaks, restore: request.head.restore };
        let again = hash.clone();
        let clock = self.clock.clone();
        let admission = self.admission.clone();
        let running = self.clone();
        let resuming = matches!(&request.change, MusicChange::Resume(_));
        let plan = self.desk.ask(move |keeper| {
            let now = clock();
            let (_, device, mut actor) = caller(keeper, &request.head, &hash)?;
            live_admin(keeper, &mut actor, request.head.restore, device, &hash, now)?;
            let binding = binding(keeper, &actor, &internal, &request.change)?;
            let account::GrantedChange { head, request_id, change, grant } = request;
            let grant = bound_secret(&binding, &grant);
            match change {
                MusicChange::Add(add) => {
                    let request = admin::Granted { head, request_id, grant, change: admin::NewAccount { email: add.email, name: add.name } };
                    spend(keeper, &request, &hash, now, None, &admission.seen, None)?;
                    let (account, code) = make_account(keeper, &request.change, now)?;
                    let result = create_work(keeper, account, &internal, add.username)
                        .and_then(|work| remember(keeper, work)).map(Some);
                    Ok(Plan::Added(account, code, result))
                }
                MusicChange::Remove(account) => {
                    let request = admin::Granted { head, request_id, grant, change: admin::DeleteTarget { account } };
                    let cutoff = prepare_cutoff(keeper, account, &internal, true, false, now);
                    if cutoff.result.is_err() {
                        return Ok(Plan::Work(cutoff.result, false));
                    }
                    if running.music.running.includes(account.get()) {
                        return Err(busy());
                    }
                    spend(keeper, &request, &hash, now, None, &admission.seen, cutoff.settings)?;
                    admission.evict_lookback(account.get());
                    Ok(Plan::Work(cutoff.result, true))
                }
                change => {
                    let request = admin::Granted { head, request_id, grant,
                        change: admin::NewAccount { email: scope_email(), name: Name::new("Aurral").unwrap() } };
                    spend(keeper, &request, &hash, now, None, &admission.seen, None)?;
                    let result = match change {
                        MusicChange::Save(change) => return Ok(Plan::Save { change, revision: keeper.aurral().revision }),
                        MusicChange::Forget(_) => {
                            Admin::forget(keeper, now).map_err(not_dealt_with)?;
                            return Ok(Plan::Done);
                        }
                        MusicChange::Create(create) => create_work(keeper, create.account, &internal, create.username)
                            .and_then(|work| remember(keeper, work)).map(Some),
                        MusicChange::Renew(account) => {
                            if pending_for(keeper, account) { Err(Pending) }
                            else {
                                renewal(keeper, account, &internal)
                                    .and_then(|work| stage_renewal(keeper, work, now)).map(Some)
                            }
                        }
                        MusicChange::Resume(account) => Ok(keeper.aurral().jobs.get(&account.get()).cloned()),
                        MusicChange::Abandon(account) => {
                            if running.music.running.includes(account.get()) {
                                return Ok(Plan::Work(Err(StillFinishing), false));
                            }
                            if let Some(work) = keeper.aurral().jobs.get(&account.get()).cloned() {
                                settle(keeper, &work, Some(Abandoned), now).map_err(not_dealt_with)?;
                            }
                            return Ok(Plan::Work(Err(Abandoned), false));
                        }
                        MusicChange::Add(_) | MusicChange::Remove(_) => unreachable!(),
                    };
                    Ok(Plan::Work(result, false))
                }
            }
        }).await.map_err(|_| busy())??;
        let result = match plan {
            Plan::Done => {
                let old = self.music.managed.lock().await.signed_in.take();
                // Its token would live 30 days in Aurral.
                if let Some((_, _, old)) = old {
                    let api = Native { client: &self.music.client, address: &self.music.internal };
                    let _ = tokio::time::timeout(PAGE_WAIT, api.sign_out(&old)).await;
                }
                applied(None, false)
            }
            Plan::Save { change, revision } => {
                let api = Native { client: &self.music.client, address: &self.music.internal };
                let check = async {
                    let mut cache = self.music.managed.lock().await;
                    let login = cache.login(&api, change.name.as_str(), change.password.expose()).await?;
                    if let Err(reason) = api.check_admin(&login).await { api.sign_out(&login).await; return Err(reason); }
                    Ok(login)
                };
                match tokio::time::timeout(PAGE_WAIT, check).await.unwrap_or(Err(Unreachable)) {
                    Err(reason) => applied(Some(reason), false),
                    Ok(login) => {
                        let clock = self.clock.clone();
                        let internal = self.music.internal.clone();
                        let revision = self.desk.ask(move |keeper| {
                            let (_, device, mut actor) = caller(keeper, &head, &again)?;
                            live_admin(keeper, &mut actor, head.restore, device, &again, clock())?;
                            if revision != keeper.aurral().revision {
                                return Err(Refusal::NotAllowed(Denial::Conflict));
                            }
                            let revision = revision.checked_add(1).ok_or(Refusal::NotDealtWith)?;
                            Admin::save(keeper, revision, &internal, change.name.as_str(), change.password.expose(), clock())
                                .map_err(not_dealt_with)?;
                            Ok(revision)
                        }).await.map_err(|_| busy())??;
                        self.music.managed.lock().await.signed_in = Some((revision, std::time::Instant::now(), login));
                        applied(None, false)
                    }
                }
            }
            Plan::Work(work, changed) => applied(self.finish_for_page(work, resuming).await.err(), changed),
            Plan::Added(account, code, work) => answer(Reply::Done(admin::MusicAdded {
                account, code: CodeDelivery::Issued(code),
                music: self.finish_for_page(work, false).await.err(),
            })),
        };
        Ok(result)
    }

    pub async fn set_enabled_with_aurral(self: &Arc<Self>, session: account::Session, request: admin::SetAccountEnabled) -> Answer {
        let hash = match self.admin_hash(&session, &request.head) {
            Ok(hash) => hash,
            Err(reason) => return refused(reason),
        };
        let clock = self.clock.clone();
        let internal = self.music.internal.clone();
        let admission = self.admission.clone();
        let staged = self.desk.ask(move |keeper| {
            let id = request.change.account;
            let now = clock();
            let (number, device, mut actor) = caller(keeper, &request.head, &hash)?;
            live_admin(keeper, &mut actor, request.head.restore, device, &hash, now)?;
            let selected = target(keeper, number, id)?;
            let state = selected.as_ref().unwrap_or(&actor).state();
            if request.change.enabled && keeper.aurral().jobs.get(&id.get()).is_some_and(|work| !matches!(work.kind, WorkKind::Create { .. })) {
                return Ok((Err(Pending), false));
            }
            let cutoff = if !request.change.enabled && state.status == Status::On {
                prepare_cutoff(keeper, id, &internal, false, false, now)
            } else {
                Cutoff { settings: None, result: Ok(None) }
            };
            spend(keeper, &request, &hash, now, None, &admission.seen, cutoff.settings)?;
            Ok((cutoff.result, true))
        }).await;
        match staged {
            Ok(Ok((work, changed))) => applied(self.finish_for_page(work, true).await.err(), changed),
            Ok(Err(reason)) => refused(reason),
            Err(_) => refused(busy()),
        }
    }

    pub async fn delete_without_aurral(self: &Arc<Self>, session: account::Session, request: admin::DeleteAccount) -> Answer {
        let hash = match self.admin_hash(&session, &request.head) {
            Ok(hash) => hash,
            Err(reason) => return refused(reason),
        };
        // Even if the browser disconnects, a started removal finishes its local step.
        let accounts = self.clone();
        let mut task = tokio::spawn(async move { accounts.remove_and_keep_user(hash, request).await });
        match tokio::time::timeout(PAGE_WAIT, &mut task).await {
            Ok(Ok(Ok(reply))) => reply,
            Ok(Ok(Err(reason))) => refused(reason),
            Ok(Err(_)) => refused(Refusal::NotDealtWith),
            Err(_) => applied(Some(StillFinishing), false),
        }
    }

    async fn remove_and_keep_user(
        self: &Arc<Self>, hash: nexus_core::nexus::kept::Fingerprint, request: admin::DeleteAccount,
    ) -> Result<Answer, Refusal> {
        let id = request.change.account;
        let active = self.music.running.claim(id.get());
        let clock = self.clock.clone();
        let internal = self.music.internal.clone();
        let admission = self.admission.clone();
        let exclusive = active.is_some();
        let (request, hash, staged) = self.desk.ask(move |keeper| {
            let now = clock();
            check_removal(keeper, &request, &hash, now, &admission.seen)?;
            let cutoff = prepare_cutoff(keeper, id, &internal, true, true, now);
            if cutoff.result == Err(Pending) {
                return Ok((request, hash, Some(Err(Pending))));
            }
            if exclusive && let Ok(Some(mut work)) = cutoff.result.clone() && !matches!(work.kind, WorkKind::Create { .. }) {
                // Durable candidate first. A crash before Nexus removal leaves a
                // live account whose new password the retry can install.
                work.retain_user = false;
                let work = stage_renewal(keeper, work, now).map_err(not_dealt_with)?;
                return Ok((request, hash, Some(Ok(work))));
            }
            spend(keeper, &request, &hash, now, None, &admission.seen, cutoff.settings)?;
            admission.evict_lookback(id.get());
            Ok((request, hash, match cutoff.result { Ok(None) => None, Ok(Some(_)) => Some(Err(StillFinishing)), Err(err) => Some(Err(err)) }))
        }).await.map_err(|_| busy())??;
        let Some(staged) = staged else { return Ok(applied(None, true)); };
        let work = match staged {
            Ok(work) if exclusive => work,
            Ok(_) => return Ok(applied(Some(StillFinishing), true)),
            Err(Pending) => return Ok(applied(Some(Pending), false)),
            Err(reason) => return Ok(applied(Some(reason), true)),
        };
        let remote = tokio::time::timeout(REMOVAL_FIRST_ATTEMPT, self.remote(&work, true))
            .await.unwrap_or(Err(StillFinishing));
        let clock = self.clock.clone();
        let admission = self.admission.clone();
        let result = self.desk.ask(move |keeper| {
            let now = clock();
            let mut settings = keeper.aurral().clone();
            let mut finished = settings.jobs.get(&id.get()).cloned().ok_or(Refusal::NotDealtWith)?;
            finished.retain_user = true;
            let reason = remote.err();
            match reason {
                Some(reason) if !terminal(&finished, reason) => {
                    retry(&mut finished, now, reason);
                    settings.queue(finished);
                }
                _ => settings.settle(&finished, reason, now),
            }
            spend(keeper, &request, &hash, now, None, &admission.seen, Some((id, settings)))?;
            admission.evict_lookback(id.get());
            Ok(reason)
        }).await.map_err(|_| busy())??;
        drop(active);
        Ok(applied(result, true))
    }

    pub(super) async fn finish_for_page(
        self: &Arc<Self>, work: Result<Option<Work>, MusicProblem>, resuming: bool,
    ) -> Result<(), MusicProblem> {
        let Some(work) = work? else { return Ok(()); };
        let Some(active) = self.music.running.claim(work.account) else { return Err(StillFinishing); };
        let accounts = self.clone();
        let mut task = tokio::spawn(async move { accounts.complete(work, resuming, active).await });
        match tokio::time::timeout(PAGE_WAIT, &mut task).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(SaveFailed),
            Err(_) => Err(StillFinishing),
        }
    }

    /// The retry loop holds only a weak reference between passes so it cannot
    /// keep the server or the writer alive after shutdown.
    pub fn start_aurral_retries(self: &Arc<Self>) {
        let accounts = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut startup = true;
            loop {
                let Some(server) = accounts.upgrade() else { break; };
                server.retry_aurral(startup).await;
                startup = false;
                drop(server);
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
    }

    pub(super) async fn retry_aurral(self: &Arc<Self>, startup: bool) {
        let now = (self.clock)();
        let internal = self.music.internal.clone();
        let Ok(jobs) = self.desk.ask(move |keeper| {
            let mut settings = keeper.aurral().clone();
            let stale: Vec<_> = settings.jobs.values().filter(|work|
                work.restore != keeper.restore() || (!work.closing() && work.internal != internal)
            ).cloned().collect();
            let mut changed = !stale.is_empty();
            for work in stale { settings.settle(&work, Some(Unrecoverable), now); }
            if startup {
                for work in settings.jobs.values_mut().filter(|work| work.closing()) {
                    if work.internal == internal && work.due > now {
                        work.due = now;
                        changed = true;
                    }
                }
            }
            if changed && keeper.keep_aurral(settings).is_err() {
                return Vec::new();
            }
            keeper.aurral().jobs.values().filter(|work| work.closing() && work.internal == internal && work.due <= now)
                .cloned().collect::<Vec<_>>()
        }).await else { return; };
        let mut remaining = self.music.native_slots.available_permits();
        for work in jobs {
            if remaining == 0 { break; }
            if let Some(active) = self.music.running.claim(work.account) {
                remaining -= 1;
                let server = self.clone();
                tokio::spawn(async move { let _ = server.complete(work, true, active).await; });
            }
        }
    }

    async fn complete(&self, work: Work, resuming: bool, _active: Operation) -> Result<(), MusicProblem> {
        let observed = self.remote(&work, resuming).await;
        let failure = observed.as_ref().err().copied();
        let clock = self.clock.clone();
        self.desk.ask(move |keeper| {
            let now = clock();
            let Some(mut current) = keeper.aurral().jobs.get(&work.account).cloned() else {
                return Err(UserChanged);
            };
            if !same_job(&current, &work) { return Err(UserChanged); }
            if current.cutoff && !work.cutoff && let WorkKind::Create { user_id, .. } = &mut current.kind {
                // Removed while it was being made: the next pass undoes it.
                if let Ok(Some((id, _))) = &observed { *user_id = Some(id.clone()); }
                replace(keeper, current)?;
                return Err(StillFinishing);
            }
            match observed {
                Ok(Some((id, password))) => {
                    let account = keeper.load(work.account).map_err(|_| SaveFailed)?;
                    if account.state().status != Status::Deleted
                        && !aurral::installed(keeper, &current, &id)
                        && aurral::install(keeper, &current, &id, &password, now).is_err()
                    {
                        // Kept with the job as well: the page may have stopped waiting for the answer.
                        if current.closing() { retry(&mut current, now, SaveFailed); }
                        else { current.last_problem = Some(SaveFailed); }
                        let _ = replace(keeper, current);
                        return Err(SaveFailed);
                    }
                    settle(keeper, &current, None, now)?;
                }
                Ok(None) => settle(keeper, &current, None, now)?,
                Err(reason) if terminal(&current, reason) => settle(keeper, &current, Some(reason), now)?,
                Err(reason) => {
                    if current.closing() { retry(&mut current, now, reason); }
                    else { current.last_problem = Some(reason); }
                    replace(keeper, current)?;
                }
            }
            failure.map_or(Ok(()), Err)
        }).await.map_err(|_| SaveFailed)?
    }

    async fn remote(
        &self, work: &Work, resuming: bool,
    ) -> Result<Option<(String, Zeroizing<String>)>, MusicProblem> {
        let Ok(_slot) = self.music.native_slots.try_acquire() else { return Err(Busy); };
        tokio::time::timeout(WORK_WITHIN, self.remote_within(work, resuming)).await.unwrap_or(Err(Unreachable))
    }

    async fn remote_within(
        &self, work: &Work, resuming: bool,
    ) -> Result<Option<(String, Zeroizing<String>)>, MusicProblem> {
        let snapshot = work.clone();
        let internal = self.music.internal.clone();
        let prepared = self.desk.ask(move |keeper| {
            let Some(current) = keeper.aurral().jobs.get(&snapshot.account).filter(|work| same_job(work, &snapshot)).cloned()
                else { return Err(UserChanged); };
            if current.restore != keeper.restore() { return Err(Unrecoverable); }
            if current.internal != internal { return Err(AddressChanged); }
            let account = keeper.load(current.account).map_err(|_| SaveFailed)?;
            let deleted = account.state().status == Status::Deleted;
            if (matches!(current.kind, WorkKind::Create { .. }) && deleted != current.cutoff)
                || (matches!(current.kind, WorkKind::Remove { .. }) && !deleted)
                || matches!(current.kind, WorkKind::Renew { switching_off: true, .. }) && account.state().status != Status::Off {
                return Err(UserChanged);
            }
            if let WorkKind::Create { user_id: Some(id), .. } | WorkKind::Renew { user_id: id, .. } = &current.kind
                && aurral::installed(keeper, &current, id) { return Ok(None); }
            let password = if matches!(current.kind, WorkKind::Remove { .. }) { None }
                else { Some(current.open(keeper).ok_or(Unrecoverable)?) };
            Ok(Some((current, saved_admin(keeper, &internal)?, password)))
        }).await.map_err(|_| SaveFailed)??;
        let Some((mut current, (revision, admin, admin_password), password)) = prepared else { return Ok(None); };
        let api = Native { client: &self.music.client, address: &self.music.internal };
        let login = {
            let mut cache = self.music.managed.lock().await;
            cache.admin(&api, revision, &admin, &admin_password).await?.clone()
        };
        let remote = async {
            let id = match &mut current.kind {
                WorkKind::Create { user_id, .. } if current.cutoff => {
                    let candidate = password.as_deref().ok_or(SaveFailed)?;
                    // Its answer may have been lost: only the one this server made has this password.
                    let made = match user_id.take() { Some(id) => Some(id), None => api.whose(&current.username, candidate).await? };
                    if let Some(id) = made { api.remove(&login, &id, &current.username).await?; }
                    return Ok(None);
                }
                WorkKind::Create { user_id, .. } => {
                    let candidate = password.as_deref().ok_or(SaveFailed)?;
                    let id = match user_id.take() {
                        Some(id) => id,
                        None => match api.create(&login, &current.username, candidate).await {
                            Ok(id) => id,
                            // Made by an earlier try whose answer was lost: only it has this password.
                            Err(NameTaken) if resuming => api.whose(&current.username, candidate).await?.ok_or(NameTaken)?,
                            Err(reason) => return Err(reason),
                        },
                    };
                    *user_id = Some(id.clone());
                    let known = current.clone();
                    self.desk.ask(move |keeper| {
                        let mut job = keeper.aurral().jobs.get(&known.account).filter(|job| same_job(job, &known))
                            .cloned().ok_or(UserChanged)?;
                        job.kind = known.kind;
                        replace(keeper, job)
                    }).await.map_err(|_| SaveFailed)??;
                    api.confirm_created(&login, &id, &current.username).await?;
                    id
                }
                WorkKind::Renew { user_id, .. } => {
                    api.renew(&login, user_id, &current.username, password.as_deref().ok_or(SaveFailed)?).await?;
                    user_id.clone()
                }
                WorkKind::Remove { user_id } => {
                    api.remove(&login, user_id, &current.username).await?;
                    return Ok(None);
                }
            };
            let password = password.ok_or(SaveFailed)?;
            api.verify_password(&current.username, &password).await?;
            Ok(Some((id, password)))
        }.await;
        if matches!(remote, Err(LoginRefused)) {
            let mut cache = self.music.managed.lock().await;
            if cache.signed_in.as_ref().is_some_and(|(saved, _, _)| *saved == revision) { cache.signed_in = None; }
        }
        remote
    }
}

fn same_job(current: &Work, previous: &Work) -> bool {
    if current.same_operation(previous) { return true; }
    matches!((&current.kind, &previous.kind), (
        WorkKind::Create { candidate: a, .. }, WorkKind::Create { candidate: b, .. }
    ) if a == b && current.account == previous.account && current.restore == previous.restore)
}

fn terminal(work: &Work, reason: MusicProblem) -> bool {
    match reason {
        UserChanged | Unrecoverable => true,
        NameTaken | InvalidName | Rejected | Incompatible => !work.closing(),
        _ => false,
    }
}

fn retry(work: &mut Work, now: u64, reason: MusicProblem) {
    work.last_problem = Some(reason);
    let index = usize::from(work.failures).min(RETRY_SECONDS.len() - 1);
    work.failures = work.failures.saturating_add(1);
    work.due = now.saturating_add(RETRY_SECONDS[index] * 1000);
}

fn settle(keeper: &mut Keeper, work: &Work, reason: Option<MusicProblem>, now: u64) -> Result<(), MusicProblem> {
    let mut settings = keeper.aurral().clone();
    settings.settle(work, reason, now);
    keeper.keep_aurral(settings).map_err(|_| SaveFailed)
}

fn replace(keeper: &mut Keeper, work: Work) -> Result<(), MusicProblem> {
    let mut settings = keeper.aurral().clone();
    settings.jobs.insert(work.account, work);
    keeper.keep_aurral(settings).map_err(|_| SaveFailed)
}

fn renewal(keeper: &mut Keeper, id: AccountId, internal: &str) -> Result<Work, MusicProblem> {
    saved_admin(keeper, internal)?;
    let (user_id, name) = aurral::owner(keeper, id, internal).map_err(|_| SaveFailed)?.ok_or(UserChanged)?;
    start_work(keeper, id, internal, name, WorkKind::Renew { user_id, candidate: Vec::new(), switching_off: false })
}

fn stage_renewal(keeper: &mut Keeper, work: Work, now: u64) -> Result<Work, MusicProblem> {
    use nexus_core::nexus::kept::{DataChange, Effects, MusicRecovery, Update};
    let account = keeper.load(work.account).map_err(|_| SaveFailed)?;
    let mut apart = account.apart();
    let mut data = account.rows();
    apart.account.music_recovery = Some(MusicRecovery::RotateManaged);
    data.account.music_recovery = apart.account.music_recovery;
    let effects = Effects { high_water: now, updates: vec![Update {
        apart_first: apart.clone(), apart_last: apart, data,
        change: DataChange::Keep, music: Some(MusicRecovery::RotateManaged),
    }] };
    let mut settings = keeper.aurral().clone();
    settings.queue(work.clone());
    keeper.persist_with_aurral(&effects, &[], now, Some(settings)).map_err(|_| SaveFailed)?;
    Ok(work)
}

fn applied(reason: Option<MusicProblem>, nexus_changed: bool) -> Answer {
    answer(Reply::Done(admin::MusicApplied { music: reason, nexus_changed }))
}
