//! Admin-only Navidrome account management. Any remote write starts with a
//! durable intention, and the writer never waits for a Navidrome request.

use std::time::Duration;

use hmac::{Hmac, KeyInit, Mac};
use nexus_core::nexus::{
    account::{self, AccountId, Email, GrantSecret, Name, RequestId},
    admin::{self, Action, ChangeNavidrome, CodeDelivery, Denial, NamedChange, NavidromeChange,
        NavidromeProblem::{self, *}, Refusal, Reply},
    kept::{Account, GrantIntent, Status},
};
use sha2::Sha256;
use zeroize::Zeroizing;

use super::{
    admin::{make_account, spend},
    music::{answer, busy, caller, live_admin, not_dealt_with, refused, target},
    session::{Accounts, Answer},
    setup::random,
};
use crate::{
    music::navidrome::{self as native, Native, SessionCache},
    store::{keeper::Keeper, navidrome::{self, Admin, Work, WorkKind}},
};

const WITHIN: Duration = Duration::from_secs(7);

fn scope_email() -> Email {
    Email::new("navidrome-operation@kept-apart.invalid").expect("a static grant scope")
}

// The existing grant machine still checks the caller, request ID, and base
// action (including the account revision for deletion). The stored grant
// secret is derived from the browser's secret and the exact Navidrome action,
// so it cannot be spent on the base action or with a different choice.
pub(super) fn intent(
    keeper: &mut Keeper, actor: &Account, change: &NavidromeChange, request_id: RequestId,
) -> Result<GrantIntent, Refusal> {
    let action = match change {
        NavidromeChange::Add(add) => Action::CreateAccount(add.email.clone()),
        NavidromeChange::Remove(account) => Action::DeleteAccount(*account),
        _ => Action::CreateAccount(scope_email()),
    };
    let selected = action.target_account().map(|id| target(keeper, actor.state().id.get(), id))
        .transpose()?.flatten();
    let state = action.target_account().map(|_| selected.as_ref().unwrap_or(actor).state());
    NamedChange { request_id, action }.grant_intent(state).ok_or(Refusal::Malformed)
}

pub(super) fn binding(
    keeper: &mut Keeper, actor: &Account, address: &str, change: &NavidromeChange,
) -> Result<Zeroizing<[u8; 32]>, Refusal> {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(Zeroizing::new(keeper.seal_key()).as_slice()).expect("HMAC key");
    mac.update(b"Nexus Navidrome grant binding v1\0");
    mac.update(&keeper.restore().to_be_bytes());
    mac.update(&keeper.navidrome().revision.to_be_bytes());
    if let Some(id) = change.account() {
        // A pending removal belongs to a tombstone and can still be resumed.
        if matches!(change, NavidromeChange::Resume(_)) && pending_for(keeper, id) {
            let pending = serde_json::to_vec(&keeper.navidrome().work).map_err(not_dealt_with)?;
            mac.update(&pending);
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
    mac.update(b"Nexus Navidrome grant secret v1\0");
    mac.update(secret.expose_bytes());
    GrantSecret::from_bytes(mac.finalize().into_bytes().into())
}

pub(super) fn pending_for(keeper: &Keeper, id: AccountId) -> bool {
    keeper.navidrome().work.as_ref().is_some_and(|work| work.account == id.get())
}

type KnownAdmin = (u64, String, Zeroizing<String>);

fn saved_admin(keeper: &Keeper, internal: &str) -> Result<KnownAdmin, NavidromeProblem> {
    let settings = keeper.navidrome();
    let admin = Admin::saved(keeper).map_err(|_| SaveFailed)?.filter(|admin| admin.internal == internal).ok_or(NeedsAdmin)?;
    let password = admin.open(keeper, settings.revision).ok_or(NeedsAdmin)?;
    Ok((settings.revision, admin.name.clone(), password))
}

pub(super) fn password() -> Result<Zeroizing<String>, NavidromeProblem> {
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
) -> Result<Work, NavidromeProblem> {
    if keeper.navidrome().work.is_some() { return Err(Pending); }
    let kept = keeper.load(account.get()).map_err(|_| SaveFailed)?;
    let mut work = Work {
        account: account.get(), restore: keeper.restore(), count: kept.state().music_login,
        internal: internal.to_owned(), username, kind,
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

fn create_work(keeper: &mut Keeper, account: AccountId, internal: &str, username: Name) -> Result<Work, NavidromeProblem> {
    if !native::valid_username(username.as_str()) { return Err(InvalidName); }
    saved_admin(keeper, internal)?;
    let kept = keeper.load(account.get()).map_err(|_| SaveFailed)?;
    if kept.state().music_login != 0 || kept.state().status == Status::Deleted { return Err(UserChanged); }
    let number = i64::try_from(account.get()).map_err(|_| SaveFailed)?;
    let name = keeper.data().connection().query_row(
        "SELECT shown FROM accounts WHERE number = ?1", [number], |row| row.get(0),
    ).map_err(|_| SaveFailed)?;
    let kind = WorkKind::Create {
        name, email: kept.state().email.as_str().to_owned(), candidate: Vec::new(), user_id: None,
    };
    start_work(keeper, account, internal, username.as_str().to_owned(), kind)
}

fn remember(keeper: &mut Keeper, work: Option<Work>) -> Result<(), NavidromeProblem> {
    let mut settings = keeper.navidrome().clone();
    settings.work = work;
    keeper.keep_navidrome(settings).map_err(|_| SaveFailed)
}

enum Plan {
    Save { change: admin::NavidromeAdmin, revision: u64 },
    Done,
    Work(Result<Work, NavidromeProblem>, bool),
    Added(AccountId, account::OneTimeCode, Result<Work, NavidromeProblem>),
}

impl Accounts {
    pub async fn get_navidrome(&self, session: account::Session, request: admin::GetNavidrome) -> Answer {
        let internal = self.music.internal.clone();
        self.read_admin(session, request.head, move |keeper| {
            let saved = keeper.navidrome();
            let name = Admin::saved(keeper).map_err(not_dealt_with)?.and_then(|admin| Name::new(&admin.name));
            let available = saved_admin(keeper, &internal).is_ok();
            Ok(admin::NavidromeSetting {
                name, available, pending: saved.work.as_ref().and_then(|work| AccountId::new(work.account)),
            })
        }).await
    }

    pub async fn change_navidrome(&self, session: account::Session, request: ChangeNavidrome) -> Answer {
        match self.changing_navidrome(session, request).await {
            Ok(result) => result,
            Err(reason) => refused(reason),
        }
    }

    async fn changing_navidrome(&self, session: account::Session, request: ChangeNavidrome) -> Result<Answer, Refusal> {
        let hash = self.admin_hash(&session, &request.head)?;
        let _write = self.music.mutations.try_write().map_err(|_| busy())?;
        let mut cache = self.music.managed.lock().await;
        let internal = self.music.internal.clone();
        let head = account::RequestHead { speaks: request.head.speaks, restore: request.head.restore };
        let again = hash.clone();
        let clock = self.clock.clone();
        let admission = self.admission.clone();
        let resuming = matches!(&request.change, NavidromeChange::Resume(_));
        let plan = self.desk.ask(move |keeper| {
            let now = clock();
            let (_, device, mut actor) = caller(keeper, &request.head, &hash)?;
            live_admin(keeper, &mut actor, request.head.restore, device, &hash, now)?;
            let binding = binding(keeper, &actor, &internal, &request.change)?;
            let account::GrantedChange { head, request_id, change, grant } = request;
            let grant = bound_secret(&binding, &grant);
            match change {
                NavidromeChange::Add(add) => {
                    let request = admin::Granted { head, request_id, grant, change: admin::NewAccount { email: add.email, name: add.name } };
                    spend(keeper, &request, &hash, now, None, &admission.seen, None)?;
                    let (account, code) = make_account(keeper, &request.change, now)?;
                    let result = create_work(keeper, account, &internal, add.username).and_then(|work| {
                        remember(keeper, Some(work.clone()))?;
                        Ok(work)
                    });
                    Ok(Plan::Added(account, code, result))
                }
                NavidromeChange::Remove(account) => {
                    let request = admin::Granted { head, request_id, grant, change: admin::DeleteTarget { account } };
                    let work = removal(keeper, account, &internal);
                    let work = match work {
                        Ok(work) => work,
                        Err(reason) => return Ok(Plan::Work(Err(reason), false)),
                    };
                    spend(keeper, &request, &hash, now, None, &admission.seen, Some(work.clone()))?;
                    Ok(Plan::Work(Ok(work), true))
                }
                change => {
                    let request = admin::Granted { head, request_id, grant,
                        change: admin::NewAccount { email: scope_email(), name: Name::new("Navidrome").unwrap() } };
                    spend(keeper, &request, &hash, now, None, &admission.seen, None)?;
                    let result = match change {
                        NavidromeChange::Save(change) => return Ok(Plan::Save { change, revision: keeper.navidrome().revision }),
                        NavidromeChange::Forget(_) => {
                            Admin::forget(keeper, now).map_err(not_dealt_with)?;
                            return Ok(Plan::Done);
                        }
                        NavidromeChange::Create(create) => create_work(keeper, create.account, &internal, create.username),
                        NavidromeChange::Renew(account) => renewal(keeper, account, &internal, false),
                        NavidromeChange::Resume(account) => return Ok(Plan::Work(
                            keeper.navidrome().work.clone().filter(|work| work.account == account.get()).ok_or(UserChanged), false,
                        )),
                        NavidromeChange::Add(_) | NavidromeChange::Remove(_) => unreachable!(),
                    };
                    Ok(Plan::Work(result.and_then(|work| {
                        remember(keeper, Some(work.clone()))?;
                        Ok(work)
                    }), false))
                }
            }
        }).await.map_err(|_| busy())??;
        let api = Native { client: &self.music.client, address: &self.music.internal };
        let result = match plan {
            Plan::Done => {
                cache.signed_in = None;
                applied(None, false)
            }
            Plan::Save { change, revision } => {
                let check = async {
                    let login = cache.login(&api, change.name.as_str(), change.password.expose()).await?;
                    api.check_admin(&login).await?;
                    Ok(login)
                };
                match tokio::time::timeout(WITHIN, check).await.unwrap_or(Err(Unreachable)) {
                    Err(reason) => applied(Some(reason), false),
                    Ok(login) => {
                        let clock = self.clock.clone();
                        let internal = self.music.internal.clone();
                        let revision = self.desk.ask(move |keeper| {
                            let (_, device, mut actor) = caller(keeper, &head, &again)?;
                            live_admin(keeper, &mut actor, head.restore, device, &again, clock())?;
                            if revision != keeper.navidrome().revision {
                                return Err(Refusal::NotAllowed(Denial::Conflict));
                            }
                            let revision = revision.checked_add(1).ok_or(Refusal::NotDealtWith)?;
                            Admin::save(keeper, revision, &internal, change.name.as_str(), change.password.expose(), clock())
                                .map_err(not_dealt_with)?;
                            Ok(revision)
                        }).await.map_err(|_| busy())??;
                        cache.signed_in = Some((revision, std::time::Instant::now(), login));
                        applied(None, false)
                    }
                }
            }
            Plan::Work(work, changed) => applied(self.finish_plan(work, &api, &mut cache, resuming).await.err(), changed),
            Plan::Added(account, code, work) => answer(Reply::Done(admin::NavidromeAdded {
                account, code: CodeDelivery::Issued(code),
                navidrome: self.finish_plan(work, &api, &mut cache, false).await.err(),
            })),
        };
        Ok(result)
    }

    pub async fn set_enabled_with_navidrome(&self, session: account::Session, request: admin::SetAccountEnabled) -> Answer {
        match self.switching(session, request).await {
            Ok(reply) => reply,
            Err(reason) => refused(reason),
        }
    }

    async fn switching(&self, session: account::Session, request: admin::SetAccountEnabled) -> Result<Answer, Refusal> {
        let hash = self.admin_hash(&session, &request.head)?;
        let _write = self.music.mutations.try_write().map_err(|_| busy())?;
        let mut cache = self.music.managed.lock().await;
        let clock = self.clock.clone();
        let internal = self.music.internal.clone();
        let admission = self.admission.clone();
        let work = self.desk.ask(move |keeper| {
            let id = request.change.account;
            let now = clock();
            let (number, device, mut actor) = caller(keeper, &request.head, &hash)?;
            live_admin(keeper, &mut actor, request.head.restore, device, &hash, now)?;
            let selected = target(keeper, number, id)?;
            let state = selected.as_ref().unwrap_or(&actor).state();
            if pending_for(keeper, id) {
                return Ok(Err(Pending));
            }
            let work = if state.music_managed && !request.change.enabled && state.status == Status::On {
                match renewal(keeper, id, &internal, true) {
                    Ok(work) => Some(work),
                    Err(reason) => return Ok(Err(reason)),
                }
            } else {
                None
            };
            spend(keeper, &request, &hash, now, None, &admission.seen, work.clone())?;
            Ok(Ok(work))
        }).await.map_err(|_| busy())??;
        match work {
            Err(reason) => Ok(applied(Some(reason), false)),
            Ok(None) => Ok(applied(None, true)),
            Ok(Some(work)) => {
                let api = Native { client: &self.music.client, address: &self.music.internal };
                Ok(applied(self.finish_plan(Ok(work), &api, &mut cache, false).await.err(), true))
            }
        }
    }

    pub async fn delete_without_navidrome(&self, session: account::Session, request: admin::DeleteAccount) -> Answer {
        let hash = match self.admin_hash(&session, &request.head) {
            Ok(hash) => hash,
            Err(reason) => return refused(reason),
        };
        let Ok(_guard) = self.music.mutations.try_write() else { return refused(busy()); };
        let clock = self.clock.clone();
        let admission = self.admission.clone();
        super::music::flatten(self.desk.ask(move |keeper| {
            let now = clock();
            let (_, device, mut actor) = caller(keeper, &request.head, &hash)?;
            live_admin(keeper, &mut actor, request.head.restore, device, &hash, now)?;
            if pending_for(keeper, request.change.account) {
                return Err(Refusal::NotAllowed(Denial::Conflict));
            }
            spend(keeper, &request, &hash, clock(), None, &admission.seen, None)?;
            Ok(answer(Reply::Done(admin::Applied {})))
        }).await)
    }

    async fn finish_plan(
        &self, work: Result<Work, NavidromeProblem>, api: &Native<'_>, cache: &mut SessionCache, resuming: bool,
    ) -> Result<(), NavidromeProblem> {
        let work = work?;
        let result = tokio::time::timeout(WITHIN, self.run_work(work, api, cache, resuming)).await.unwrap_or(Err(Unreachable));
        if result == Err(LoginRefused) {
            cache.signed_in = None;
        }
        result
    }

    async fn run_work(
        &self, mut work: Work, api: &Native<'_>, cache: &mut SessionCache, resuming: bool,
    ) -> Result<(), NavidromeProblem> {
        let snapshot = work.clone();
        let internal = api.address.to_owned();
        let prepared = self.desk.ask(move |keeper| {
            if keeper.navidrome().work.as_ref() != Some(&snapshot) || snapshot.internal != internal
                || snapshot.restore != keeper.restore() {
                return Err(Pending);
            }
            let current = keeper.load(snapshot.account).map_err(|_| SaveFailed)?;
            let status = current.state().status;
            let ready = match &snapshot.kind {
                WorkKind::Remove { .. } => status == Status::Deleted,
                WorkKind::Renew { switching_off: true, .. } => status == Status::Off,
                _ => status != Status::Deleted,
            };
            if !ready {
                // The process stopped between staging a switch/removal and committing
                // the Nexus change. No upstream call was made for that intention.
                remember(keeper, None)?;
                return Err(UserChanged);
            }
            if let WorkKind::Create { user_id: Some(id), .. } | WorkKind::Renew { user_id: id, .. } = &snapshot.kind
                && navidrome::installed(keeper, &snapshot, id)
            {
                remember(keeper, None)?;
                return Ok(None);
            }
            let secret = match snapshot.kind {
                WorkKind::Remove { .. } => None,
                _ => Some(snapshot.open(keeper).ok_or(SaveFailed)?),
            };
            Ok(Some((saved_admin(keeper, &internal)?, secret)))
        }).await.map_err(|_| SaveFailed)??;
        let Some(((revision, admin, admin_password), secret)) = prepared else { return Ok(()); };
        let login = match cache.admin(api, revision, &admin, &admin_password).await {
            Ok(login) => login,
            Err(reason) => {
                if !resuming && matches!(&work.kind, WorkKind::Create { user_id: None, .. }) {
                    self.clear_work().await?;
                }
                return Err(reason);
            }
        };
        let owner = match &mut work.kind {
            WorkKind::Create { name, email, user_id, .. } => {
                let secret = secret.as_deref().ok_or(SaveFailed)?;
                let id = match user_id.take() {
                    Some(id) => id,
                    None => match api.create(login, &work.username, name, email, secret).await {
                        Ok(id) => id,
                        Err(NameTaken) if resuming => match api.login(&work.username, secret, false).await {
                            Ok(created) => created.id,
                            Err(LoginRefused) => {
                                self.clear_work().await?;
                                return Err(NameTaken);
                            }
                            Err(reason) => return Err(reason),
                        },
                        Err(reason @ (NameTaken | LoginRefused | Busy)) => {
                            self.clear_work().await?;
                            return Err(reason);
                        }
                        Err(reason) => return Err(reason),
                    },
                };
                *user_id = Some(id.clone());
                let durable = work.clone();
                self.desk.ask(move |keeper| remember(keeper, Some(durable))).await.map_err(|_| SaveFailed)??;
                api.confirm_created(login, &id, &work.username).await?;
                Some(id)
            }
            WorkKind::Renew { user_id, .. } => {
                api.renew(login, user_id, &work.username, secret.as_deref().ok_or(SaveFailed)?).await?;
                Some(user_id.clone())
            }
            WorkKind::Remove { user_id } => {
                api.remove(login, user_id, &work.username).await?;
                None
            }
        };
        if owner.is_some() {
            api.verify_password(&work.username, secret.as_deref().ok_or(SaveFailed)?).await?;
        }
        let clock = self.clock.clone();
        self.desk.ask(move |keeper| {
            if let Some(id) = owner {
                navidrome::install(keeper, &work, &id, secret.as_deref().ok_or(SaveFailed)?, clock()).map_err(|_| SaveFailed)?;
            }
            remember(keeper, None)
        }).await.map_err(|_| SaveFailed)?
    }

    async fn clear_work(&self) -> Result<(), NavidromeProblem> {
        self.desk.ask(|keeper| remember(keeper, None)).await.map_err(|_| SaveFailed)?
    }
}

fn renewal(keeper: &mut Keeper, id: AccountId, internal: &str, switching_off: bool) -> Result<Work, NavidromeProblem> {
    if !switching_off { saved_admin(keeper, internal)?; }
    let (user_id, name) = navidrome::owner(keeper, id, internal).map_err(|_| SaveFailed)?.ok_or(UserChanged)?;
    start_work(keeper, id, internal, name, WorkKind::Renew { user_id, candidate: Vec::new(), switching_off })
}

fn removal(keeper: &mut Keeper, id: AccountId, internal: &str) -> Result<Work, NavidromeProblem> {
    saved_admin(keeper, internal)?;
    let (user_id, name) = navidrome::owner(keeper, id, internal).map_err(|_| SaveFailed)?.ok_or(UserChanged)?;
    start_work(keeper, id, internal, name, WorkKind::Remove { user_id })
}

fn applied(reason: Option<NavidromeProblem>, nexus_changed: bool) -> Answer {
    answer(Reply::Done(admin::NavidromeApplied { navidrome: reason, nexus_changed }))
}
