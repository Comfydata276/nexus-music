//! Worker calls for the account features. W7 owns sign-in, the bearer, dispatch
//! and stamp processing. An operation only carries the context it began under.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};

pub(crate) use nexus_core::nexus::{account::{AccountId, SessionId}, client::JournalAccount, proto::BackendId};

use nexus_core::nexus::{
    account::{RequestHead, RequestId},
    client::{AppScope, AppSession},
    proto::SPEAKS,
    transport::{TransportError, TransportReply},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Context {
    pub generation: u64,
    pub backend: BackendId,
    pub account: AccountId,
    pub session: SessionId,
    pub restore: u64,
    pub life: u64,
    pub offline: bool,
    pub verified: bool,
    /// Not verified, and core's check of the session is out or due within 15 s: a screen
    /// waiting for the session says it is checking (C34).
    pub checking: bool,
}

impl Context {
    pub fn head(self) -> RequestHead {
        RequestHead { speaks: SPEAKS, restore: self.restore }
    }

    pub fn scope(self) -> AppScope {
        AppScope { generation: self.generation, backend: self.backend, account: self.account, session: self.session,
            restore: self.restore, life: self.life }
    }

    pub fn same_session(self, other: Self) -> bool {
        self.scope().same_session(other.scope())
    }
}

impl From<AppSession> for Context {
    fn from(AppSession { scope, offline, verified, checking }: AppSession) -> Self {
        Self { generation: scope.generation, backend: scope.backend, account: scope.account, session: scope.session,
            restore: scope.restore, life: scope.life, offline, verified, checking }
    }
}

pub(crate) struct TimedReply {
    pub reply: TransportReply,
    #[allow(dead_code)] // Used when the dev-only sharing driver is installed.
    pub clock: Option<crate::nexus::clock::Observation>,
}

pub(crate) struct Driver {
    pub context: fn() -> Option<Context>,
    pub post_stats: fn(Context, &str, &[u8], crate::listening::reads::Attempt) -> StatsResult,
    pub post: fn(Context, &str, &[u8], Option<Arc<AtomicBool>>) -> Result<TimedReply, TransportError>,
    /// C61 (K7, L2): the session core has signed in now, read from core itself: never "signed
    /// out" while a life just moved is still being kept and the published session lags.
    pub session: fn() -> Option<Context>,
}

static DRIVER: OnceLock<Driver> = OnceLock::new();
// C87: whether this thread's call goes on waiting while core has no room for it (unset: yes).
thread_local!(pub(crate) static WAITS: std::cell::RefCell<Option<Box<dyn Fn() -> bool>>> = const { std::cell::RefCell::new(None) });
// C90: this thread's last call never left the PC: it waited out core's limit for a place (told as "not reached").
thread_local!(pub(crate) static UNSENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });

pub(crate) fn attach(driver: Driver) {
    let _ = DRIVER.set(driver);
}

// A test window can have a verified session without attaching a process-wide driver.
#[cfg(test)]
thread_local! {
    pub(crate) static TEST_LYRICS: std::cell::Cell<Option<(Context, bool)>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn current() -> Option<Context> {
    #[cfg(test)]
    if let Some((who, _)) = TEST_LYRICS.get() { return Some(who); }
    (DRIVER.get()?.context)()
}

pub(crate) fn active(context: Context) -> bool {
    current().is_some_and(|now| !now.offline && now.verified && now.same_session(context))
}

/// C61 (K7, L2): the session core has signed in now (Offline or not, checked or not, its life
/// perhaps just moved): what a screen reads to say who a result is for.
pub(crate) fn core_session() -> Option<Context> {
    (DRIVER.get()?.session)()
}

/// C61 (K7): the session that made a call is still the one core has signed in (Offline or not,
/// checked or not).
pub(crate) fn owns(context: Context) -> bool {
    #[cfg(test)]
    if let Some(owns) = crate::asks::scene::owns(context) { return owns; }
    core_session().is_some_and(|now| now.same_session(context))
}

pub(crate) fn post(
    context: Context,
    path: &str,
    body: &[u8],
) -> Result<TransportReply, TransportError> {
    post_timed(context, path, body, None).map(|answer| answer.reply)
}

pub(crate) fn post_timed(
    context: Context,
    path: &str,
    body: &[u8],
    sharing: Option<Arc<AtomicBool>>,
) -> Result<TimedReply, TransportError> {
    UNSENT.set(false);
    let driver = DRIVER.get().ok_or(TransportError::Stopped)?;
    if !active(context) {
        return Err(TransportError::Stopped);
    }
    (driver.post)(context, path, body, sharing)
}

/// Stats owns its local-room budget. Keep NoRoom distinct until the
/// queue has seen it, using the exact scope that prepared this attempt.
pub(crate) enum StatsResult {
    NoRoom,
    Reply(Result<TransportReply, TransportError>),
}

pub(crate) fn post_stats(
    scope: AppScope, path: &str, body: &[u8], attempt: crate::listening::reads::Attempt,
) -> StatsResult {
    let context = Context::from(AppSession { scope, verified: true, offline: false, checking: false });
    // CallsRig starts the real machine without replacing a process-wide
    // driver that belongs to another window test.
    #[cfg(test)]
    if DRIVER.get().is_none() { return crate::nexus::post_stats(context, path, body, attempt); }
    let Some(driver) = DRIVER.get() else { return StatsResult::Reply(Err(TransportError::Stopped)) };
    (driver.post_stats)(context, path, body, attempt)
}

pub(crate) fn new_id() -> Result<RequestId, TransportError> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|_| TransportError::Unreachable)?;
    RequestId::new(u64::from_ne_bytes(bytes)).ok_or(TransportError::Unreachable)
}
