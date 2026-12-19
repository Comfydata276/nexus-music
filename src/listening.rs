//! The sidebar listening overview and the recording and deletion dialogs.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use nexus_core::nexus::account::{self, NotAllowed, Password, Reply, Stamp};
use nexus_core::nexus::events::{self, HistoryDeleteError, HistoryDeletion, StatsPage, StatsRequest, lookback, stats};
use nexus_core::nexus::requests::TransportError;
use slint::ComponentHandle;

use crate::app_nexus_calls::{self as calls, Context};
use crate::controller::{Controller, Route, post, with};
use crate::ui;

#[derive(Debug)]
enum Error {
    Transport(TransportError),
    Refused(account::Refusal),
    MissingRevision,
    AlreadyDeleted,
    Invalid,
    /// C61 (R5, K6): the delete went out, its answer was lost, and core's reads of the server
    /// up to its limit still show the history: said as what was seen.
    NotYet,
    /// C61 (R5, K6): the delete went out, its answer was lost, and nothing core could read
    /// established whether it was done.
    Unconfirmed,
}

impl From<TransportError> for Error {
    fn from(error: TransportError) -> Self {
        Self::Transport(error)
    }
}

impl From<HistoryDeleteError> for Error {
    fn from(error: HistoryDeleteError) -> Self {
        match error {
            HistoryDeleteError::MissingRevision => Self::MissingRevision,
            HistoryDeleteError::Invalid => Self::Invalid,
            HistoryDeleteError::Refused(reason) => Self::Refused(reason),
        }
    }
}

impl Error {
    fn words(&self) -> String {
        match self {
            Self::Refused(account::Refusal::NotAllowed(NotAllowed::WrongLogin)) => "That password didn't match. Try again.".into(),
            Self::Refused(account::Refusal::TooManyTries(wait)) => nexus_core::nexus::client::words::too_many_tries(wait.seconds()),
            Self::Refused(account::Refusal::Busy { retry_after_seconds: Some(seconds) }) => {
                format!("Try again in {} seconds.", seconds.seconds())
            }
            Self::Refused(account::Refusal::NotSignedIn(_)) | Self::Transport(TransportError::Stopped) => {
                "Sign in again or turn off Offline mode to continue.".into()
            }
            Self::Transport(TransportError::Unreachable) => stats::NOT_DELETED_UNREACHABLE.into(),
            Self::NotYet | Self::Transport(TransportError::NotYet) => stats::NOT_DELETED_YET.into(),
            Self::Transport(TransportError::Unconfirmed | TransportError::Done { .. }) | Self::Unconfirmed => stats::DELETE_UNCONFIRMED.into(),
            Self::MissingRevision => "This Nexus server didn't provide the account revision needed to delete history.".into(),
            Self::AlreadyDeleted => "Your listening history was already deleted.".into(),
            Self::Invalid | Self::Refused(_) => "Your Nexus server couldn't complete this action. Try again.".into(),
        }
    }
}

const REFRESH_EVERY: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, PartialEq, Eq)]
struct ReadKey {
    context: Context,
    period: usize,
    span: stats::Span,
    lookback_query: Option<lookback::Query>,
}

struct Read {
    key: ReadKey,
    data: Option<lookback::StatsData>,
    attempted_change: Option<u64>,
    status: &'static str,
    in_flight: Option<Instant>,
    again: bool,
}

impl Read {
    fn new(key: ReadKey) -> Self {
        Self { key, data: None, attempted_change: None, status: stats::CHECKING, in_flight: None, again: false }
    }

    fn received(&mut self, result: Result<Option<lookback::StatsData>, &'static str>) -> bool {
        match result {
            Ok(Some(data)) => {
                self.data = Some(data);
                self.status = "";
            }
            Err(status) => self.status = status,
            Ok(None) => return false,
        }
        true
    }

    fn render(&self, ctl: &Rc<Controller>, scroll: f32) {
        let figures = self.data.as_ref();
        ctl.render_stats(self.key.period, scroll, figures.and_then(lookback::StatsData::first_ms), self.status, figures);
    }
}

thread_local! {
    static READ: RefCell<Option<Read>> = const { RefCell::new(None) };
    static DELETE_OWNER: RefCell<Option<Context>> = const { RefCell::new(None) };
    /// H1: the server holds the signed-in account's history until its person says what becomes
    /// of it, so there is nothing of it to read or delete here.
    static HELD: Cell<bool> = const { Cell::new(false) };
    static TIMER: slint::Timer = slint::Timer::default();
}

pub(crate) fn install(window: &ui::MainWindow) {
    let pane = window.global::<ui::Listening>();
    pane.set_delete_label(stats::DELETE_HISTORY.into());
    pane.on_show_recording(|| with(|ctl| {
        ctl.ui.global::<ui::Listening>().set_page("recording".into());
    }).unwrap_or(()));
    pane.on_show_delete(|| with(|ctl| {
        let Some(context) = online() else { return };
        if HELD.get() { return crate::nexus::open_held_question(); }
        ctl.confirm_action(
            "Delete your listening history?",
            &what_goes(&ctl.ui),
            "Delete history",
            move |ctl| {
                if online() != Some(context) {
                    return;
                }
                DELETE_OWNER.with_borrow_mut(|owner| *owner = Some(context));
                let pane = ctl.ui.global::<ui::Listening>();
                pane.set_result("".into());
                pane.set_page("delete".into());
            },
        );
    }).unwrap_or(()));
    pane.on_dismiss(|| with(|ctl| dismiss(&ctl.ui)).unwrap_or(()));
    pane.on_delete(move |password| with(|ctl| {
        if let Some(password) = Password::presented(&password) {
            start_delete(&ctl.ui, password, ctl.legacy_folder());
        } else {
            ctl.ui.global::<ui::Listening>().set_result("Enter your current Nexus password.".into());
        }
    }).unwrap_or(()));

    TIMER.with(|timer| timer.start(slint::TimerMode::Repeated, REFRESH_EVERY, || {
        with(|ctl| refresh_visible(ctl, false));
    }));
}

/// The window's thread ends (C55): the refresh timer and what it holds go now, not with the
/// thread's values after `main`.
pub(crate) fn end_window_thread() {
    TIMER.with(slint::Timer::stop);
    DELETE_OWNER.with_borrow_mut(|owner| *owner = None);
    READ.with_borrow_mut(|read| *read = None);
}

/// What goes with it, as far as this server has it.
pub(crate) fn what_goes(window: &ui::MainWindow) -> String {
    crate::confirmation::Message::DeleteHistory { jams: window.global::<ui::Jam>().get_offered() }.text()
}

pub(crate) fn dismiss(window: &ui::MainWindow) {
    DELETE_OWNER.with_borrow_mut(|owner| *owner = None);
    let pane = window.global::<ui::Listening>();
    pane.set_page("".into());
    pane.set_busy(false);
    pane.set_result("".into());
}

fn online() -> Option<Context> {
    calls::current().filter(|now| now.verified && !now.offline)
}

fn read_is_current(key: ReadKey, current: Option<Context>) -> bool {
    current == Some(key.context) && key.context.verified && !key.context.offline
}

fn key(context: Context, period: usize) -> ReadKey {
    let now = crate::local_time::now();
    let lookback_query = crate::nexus::stats_lookback_supported()
        .then(|| lookback::query_for_period(period, &now, lookback::CountRule::AllStarts));
    ReadKey { context, period, span: stats::span(period, &now), lookback_query }
}

pub(crate) fn session_changed() {
    post(|ctl| {
        let current = calls::current();
        READ.with_borrow_mut(|read| {
            if read.as_ref().is_some_and(|read| !read_is_current(read.key, current)) {
                *read = None;
            }
        });
        // C61 (K7): a delete out is never closed under the person: its result speaks, for the
        // account it was made for. With nothing out, the sheet goes with its account, and says
        // why it cannot go on while Offline.
        let pane = ctl.ui.global::<ui::Listening>();
        let owner = DELETE_OWNER.with_borrow(|owner| *owner);
        if let Some(owner) = owner.filter(|_| !pane.get_busy()) {
            match current.filter(|now| now.same_session(owner)) {
                None => dismiss(&ctl.ui),
                Some(now) if now.offline => pane.set_result(Error::Transport(TransportError::Stopped).words().into()),
                Some(_) => {}
            }
        }
        pane.set_can_delete(online().is_some());
        if let Some(Route::Stats(period)) = ctl.current_route() {
            show(ctl, period, ctl.ui.global::<ui::View>().get_scroll_y(), false);
        }
    });
}

pub(crate) fn journal_taken(ctl: &Rc<Controller>, account: calls::JournalAccount, life: u64) {
    if online().is_some_and(|now| now.account == account.account && now.backend == account.backend_id && now.life == life) {
        refresh_visible(ctl, true);
    }
}

/// H1: what core says of it. The page of figures says so, or reads them again.
pub(crate) fn held_is(ctl: &Rc<Controller>, held: bool) {
    if HELD.replace(held) != held && let Some(Route::Stats(period)) = ctl.current_route() {
        show(ctl, period, ctl.ui.global::<ui::View>().get_scroll_y(), true);
    }
}

/// "Answer now", on the page of figures.
pub(crate) fn answer_held() {
    crate::nexus::open_held_question();
}

fn refresh_visible(ctl: &Rc<Controller>, after_upload: bool) {
    let window = ctl.ui.window();
    if !window.is_visible() || window.is_minimized() {
        return;
    }
    if let Some(Route::Stats(period)) = ctl.current_route() {
        if let Some(now) = online().filter(|_| crate::nexus::stats_overview_supported() && !HELD.get())
            && READ.with_borrow(|read| read.as_ref().is_some_and(|read| read.key == key(now, period) && read.data.is_some()))
        {
            start(key(now, period), after_upload);
        } else {
            show(ctl, period, ctl.ui.global::<ui::View>().get_scroll_y(), after_upload);
        }
    }
}

pub(crate) fn show(ctl: &Rc<Controller>, period: usize, scroll: f32, after_upload: bool) {
    let view = ctl.ui.global::<ui::View>();
    view.set_error("".into());
    view.set_loading(false);
    let status = match calls::current() {
        None if ctl.ui.global::<ui::App>().get_nexus_signed_in() => stats::UNREACHABLE,
        None => stats::SIGN_IN,
        Some(now) if now.offline => stats::OFFLINE,
        // The person opened or refreshed it a moment ago and core is checking the session
        // (C32): it says so, and looks again when that check has had its time; the session
        // verified, `session_changed` shows the figures.
        // Core says whether its check of the session is out or near (C34): checking while it
        // is, can't reach once none is; `session_changed` shows the figures when it verifies.
        Some(now) if !now.verified && now.checking => stats::CHECKING,
        Some(now) if !now.verified => stats::UNREACHABLE,
        Some(_) if HELD.get() => nexus_core::nexus::client::words::HELD_STATS,
        Some(_) if !crate::nexus::stats_overview_supported() => stats::UPDATE_SERVER,
        Some(now) => {
            let key = key(now, period);
            READ.with_borrow(|read| {
                let previous = read.as_ref().filter(|read| read.key.context == now);
                if let Some(read) = previous.filter(|read| read.key == key) {
                    read.render(ctl, scroll);
                } else {
                    let first = previous.and_then(|read| read.data.as_ref()).and_then(lookback::StatsData::first_ms);
                    ctl.render_stats(period, scroll, first, stats::CHECKING, None);
                }
            });
            start(key, after_upload);
            return;
        }
    };
    ctl.render_stats(period, scroll, None, status, None);
}

pub(crate) fn leave() {
    READ.with_borrow_mut(|read| {
        if let Some(read) = read.as_mut() {
            read.attempted_change = None;
            read.in_flight = None;
            read.again = false;
        }
    });
}

fn start(key: ReadKey, after_upload: bool) {
    let began = Instant::now();
    let Some(mut attempted_change) = READ.with_borrow_mut(|read| {
        if read.as_ref().is_none_or(|state| state.key != key) {
            *read = Some(Read::new(key));
        }
        let state = read.as_mut()?;
        if state.in_flight.is_some() {
            state.again |= after_upload;
            return None;
        }
        state.in_flight = Some(began);
        Some(state.attempted_change)
    }) else { return };
    std::thread::spawn(move || {
        let result = fetch(key, &mut attempted_change);
        post(move |ctl| {
            let current = calls::current();
            let visible = ctl.current_route() == Some(Route::Stats(key.period));
            let scroll = ctl.ui.global::<ui::View>().get_scroll_y();
            if !read_is_current(key, current) {
                // The checked reply may have moved the account life before
                // this completion reaches the window. Never apply old figures.
                let old_read = READ.with_borrow_mut(|read| {
                    read.take_if(|state| state.key == key && state.in_flight == Some(began)).is_some()
                });
                if visible && old_read {
                    show(ctl, key.period, scroll, false);
                }
                return;
            }
            let again = READ.with_borrow_mut(|read| {
                let Some(read) = read.as_mut().filter(|read| read.key == key && read.in_flight == Some(began)) else { return false };
                read.attempted_change = attempted_change;
                if read.received(result) && visible {
                    read.render(ctl, scroll);
                }
                read.in_flight = None;
                std::mem::take(&mut read.again)
            });
            if again {
                refresh_visible(ctl, false);
            }
        });
    });
}

fn take_change(attempted: &mut Option<u64>, observed: u64) -> bool {
    if attempted.is_some_and(|prior| !stats::overview_changed(prior, observed)) {
        return false;
    }
    *attempted = Some(observed);
    true
}

fn fetch(key: ReadKey, attempted_change: &mut Option<u64>) -> Result<Option<lookback::StatsData>, &'static str> {
    let context = key.context;
    let (stamp, _) = read_stats(context).map_err(|_| stats::UNREACHABLE)?;
    check_stats_life(context, stamp.life)?;
    // The overview/lookback receipt can be newer than its snapshot. Fence attempts at
    // the revision seen before the read, including when the call fails.
    if !take_change(attempted_change, stamp.change) {
        return Ok(None);
    }
    let (mut machine, mut step) = match key.lookback_query {
        Some(base) => lookback::FetchMachine::start(true, base),
        None => lookback::FetchMachine::start(
            false,
            lookback::Query {
                from_date: None,
                through_date: None,
                rule: lookback::CountRule::AllStarts,
                fallback_offset_min: 0,
            },
        ),
    };
    loop {
        let reply = match step {
            lookback::FetchStep::AskOverview => fetch_overview(context, key.span),
            lookback::FetchStep::AskLookback(query) => fetch_lookback(context, query),
        };
        match machine.advance(reply) {
            lookback::FetchDecision::Next(next) => step = next,
            lookback::FetchDecision::Done(Ok(data)) => return Ok(Some(data)),
            lookback::FetchDecision::Done(Err(status)) => return Err(status),
        }
    }
}

fn fetch_overview(context: Context, span: stats::Span) -> lookback::FetchReply {
    let Ok(ask) = account::encode(&stats::Request { head: context.head(), span }) else {
        return lookback::FetchReply::Unavailable;
    };
    let Ok(answer) = calls::post(context, stats::PATH, ask.bytes()) else {
        return lookback::FetchReply::Unreachable;
    };
    let Ok(reply) = stats::read_reply(answer.status, &answer.body) else {
        return lookback::FetchReply::Unavailable;
    };
    match reply {
        Reply::Done { result, receipt } if context.scope().accepts_receipt(&receipt) => {
            lookback::FetchReply::Overview(result)
        }
        _ => lookback::FetchReply::Unavailable,
    }
}

fn log_lookback_failure(rule: lookback::CountRule, reason: &str) {
    let kind = match rule {
        lookback::CountRule::AllStarts => "all_starts",
        lookback::CountRule::Heard30s => "heard_30s",
    };
    let line = format!(
        "{} stats lookback ({kind}) failed: {reason}\n",
        chrono::Utc::now().to_rfc3339()
    );
    eprint!("{line}");
    let path = crate::config::Paths::new().crash_log.with_file_name("stats-lookback.log");
    if path.metadata().is_ok_and(|meta| meta.len() >= 32 * 1024) {
        return;
    }
    if path.parent().is_some_and(|dir| std::fs::create_dir_all(dir).is_ok()) {
        if let Ok(mut file) = std::fs::OpenOptions::new().append(true).create(true).open(path) {
            let _ = std::io::Write::write_all(&mut file, line.as_bytes());
        }
    }
}

fn fetch_lookback(context: Context, query: lookback::Query) -> lookback::FetchReply {
    let Ok(ask) = lookback::write_request(context.head(), query) else {
        log_lookback_failure(query.rule, "request encode");
        return lookback::FetchReply::Unavailable;
    };
    let answer = match calls::post(context, lookback::PATH, ask.bytes()) {
        Ok(answer) => answer,
        Err(error) => {
            log_lookback_failure(query.rule, &format!("transport {error:?}"));
            return lookback::FetchReply::Unreachable;
        }
    };
    let Ok(reply) = lookback::read_reply(answer.status, &answer.body) else {
        log_lookback_failure(query.rule, &format!("unreadable reply (status {})", answer.status));
        return lookback::FetchReply::Unavailable;
    };
    match reply {
        Reply::Done { result, receipt } if context.scope().accepts_receipt(&receipt) => {
            lookback::FetchReply::Lookback(Box::new(result))
        }
        Reply::Done { .. } => {
            log_lookback_failure(query.rule, "receipt scope mismatch");
            lookback::FetchReply::Unavailable
        }
        _ => {
            log_lookback_failure(query.rule, &format!("refused (status {})", answer.status));
            lookback::FetchReply::Unavailable
        }
    }
}

fn check_stats_life(context: Context, life: u64) -> Result<(), &'static str> {
    if life != context.life {
        return Err(stats::UNAVAILABLE);
    }
    Ok(())
}

fn read_stats(context: Context) -> Result<(Stamp, StatsPage), Error> {
    let ask = account::encode(&StatsRequest::summary(context.head())).map_err(|_| Error::Invalid)?;
    let answer = calls::post(context, events::STATS_PATH, ask.bytes())?;
    match events::read_stats_reply(answer.status, &answer.body).map_err(|_| Error::Invalid)? {
        Reply::Done { result, receipt } if receipt.stamp.account == context.account
            && receipt.stamp.backend == context.backend && receipt.stamp.restore == context.restore => {
            Ok((receipt.stamp, result))
        }
        Reply::Refused(why) => Err(Error::Refused(why)),
        _ => Err(Error::Invalid),
    }
}

fn start_delete(window: &ui::MainWindow, password: Password, carried: bool) {
    let pane = window.global::<ui::Listening>();
    if pane.get_busy() || pane.get_page() != "delete" {
        return;
    }
    let owned = DELETE_OWNER.with_borrow(|owner| *owner);
    let Some(context) = online().filter(|now| owned == Some(*now)) else {
        // C61 (K7, L2): never closed without a word while core still has the session signed
        // in (read from core: right after a life moves the published session lags). Its life
        // moved past the sheet's: the history was deleted meanwhile. Else Offline on, or the
        // check under way, says so.
        let signed_in = owned.and_then(|owner| calls::core_session().filter(|now| now.same_session(owner)).map(|now| (owner, now)));
        match signed_in {
            Some((owner, now)) if now.life > owner.life => pane.set_result(Error::AlreadyDeleted.words().into()),
            Some(_) => pane.set_result(Error::Transport(TransportError::Stopped).words().into()),
            None => dismiss(window),
        }
        return;
    };
    pane.set_result("".into());
    pane.set_busy(true);
    std::thread::spawn(move || {
        let result = delete(context, password);
        post(move |ctl| {
            // Signed in to the account it was made for (core's own session, so a life just
            // moved is never read as a sign-out).
            let now = calls::owns(context).then_some(context);
            let owner = calls::JournalAccount { backend_id: context.backend, account: context.account };
            let sheet = DELETE_OWNER.with_borrow(|owner| *owner == Some(context));
            match shown(&result, now) {
                Shown::Deleted => {
                    // Done for the session still signed in (Offline or not): its local history
                    // goes, and it is said, as on the good path.
                    ctl.clear_listening_history_of(owner, carried);
                    if let Some(Route::Stats(period)) = ctl.current_route() {
                        show(ctl, period, 0.0, false);
                    }
                    ctl.toast(stats::DELETED);
                    if sheet {
                        dismiss(&ctl.ui);
                    }
                }
                Shown::SignedOut { words, clear } => {
                    // Signed out since: said for that account, never as the next one's work;
                    // that account's own plays on disk go only if it was done.
                    if clear {
                        ctl.clear_listening_history_of(owner, carried);
                    }
                    ctl.toast(words);
                    if sheet {
                        dismiss(&ctl.ui);
                    }
                }
                Shown::Words(words) if sheet => {
                    let pane = ctl.ui.global::<ui::Listening>();
                    pane.set_busy(false);
                    pane.set_result(words.into());
                }
                // The sheet was closed meanwhile: never without a word.
                Shown::Words(words) => ctl.toast(&words),
            }
        });
    });
}

/// C61 (K7): what the window shows of a delete's result.
#[derive(Debug, PartialEq, Eq)]
enum Shown {
    /// Done, for the session still signed in (Offline switched on since or not).
    Deleted,
    /// The account it was made for was signed out of since (or another is in): said as a toast
    /// for that account; `clear`: it was done, and that account's own plays on disk go.
    SignedOut { words: &'static str, clear: bool },
    /// Not done, or not known: said on the sheet (as a toast if the sheet was closed).
    Words(String),
}

/// `now`: the session signed in now, if it is the one the delete was made under.
fn shown(result: &Result<u64, Error>, now: Option<Context>) -> Shown {
    match (result, now) {
        (Ok(_), Some(_)) => Shown::Deleted,
        (Ok(_), None) => Shown::SignedOut { words: stats::DELETED_SIGNED_OUT, clear: true },
        (Err(Error::Unconfirmed | Error::NotYet | Error::Transport(TransportError::Unconfirmed | TransportError::NotYet)), None) => {
            Shown::SignedOut { words: stats::DELETE_SIGNED_OUT_UNCONFIRMED, clear: false }
        }
        (Err(_), None) => Shown::SignedOut { words: stats::NOT_DELETED_SIGNED_OUT, clear: false },
        (Err(error), Some(_)) => Shown::Words(error.words()),
    }
}

fn check_delete_life(started: u64, current: u64) -> Result<(), Error> {
    match current.cmp(&started) {
        std::cmp::Ordering::Greater => Err(Error::AlreadyDeleted),
        std::cmp::Ordering::Less => Err(Error::Transport(TransportError::Stopped)),
        std::cmp::Ordering::Equal => Ok(()),
    }
}

fn delete(context: Context, password: Password) -> Result<u64, Error> {
    let (stamp, latest) = read_stats(context)?;
    check_delete_life(context.life, stamp.life)?;
    let deletion = HistoryDeletion::new(context.head(), &stamp, &latest, calls::new_id()?)?;
    let grant_request = deletion.grant(password)?;
    let grant = calls::post(context, account::GRANT, grant_request.bytes())?;
    drop(grant_request);
    let body = zeroize::Zeroizing::new(grant.body);
    let command = deletion.spend(grant.status, &body)?;
    drop(body);
    let answer = match calls::post(context, account::DELETE_LISTENING_DATA, command.bytes()) {
        // C61 (R5, K6): written, and its answer lost: core reconciled it by reading the server,
        // and this is what it found. The app only says it.
        Err(TransportError::Done { life }) => return Ok(life),
        Err(TransportError::NotYet) => return Err(Error::NotYet),
        Err(TransportError::Unconfirmed) => return Err(Error::Unconfirmed),
        answer => answer?,
    };
    Ok(deletion.confirmed_life(answer.status, &answer.body)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::nexus::proto::BackendId;

    fn context() -> Context {
        Context {
            generation: 1,
            account: account::AccountId::new(1).unwrap(),
            session: account::SessionId::new(2).unwrap(),
            backend: BackendId::from_bytes([7; 16]),
            restore: 0,
            life: 5,
            offline: false,
            verified: true,
            checking: false,
        }
    }

    #[test]
    fn password_grant_keeps_the_wait_and_distinguishes_server_load() {
        use account::{Refusal, Wait};
        assert_eq!(Error::Refused(Refusal::TooManyTries(Wait::new(1).unwrap())).words(),
            "Too many password attempts. Try again in 1 second.");
        assert_eq!(Error::Refused(Refusal::TooManyTries(Wait::new(12).unwrap())).words(),
            "Too many password attempts. Try again in 12 seconds.");
        assert_eq!(Error::Refused(Refusal::Busy { retry_after_seconds: Wait::new(12) }).words(),
            "Try again in 12 seconds.");
    }

    /// C61 (K7): a delete's result is said for the account it was made for. Done with the session
    /// still in (Offline switched on since or not): deleted, and its local history cleared.
    /// Signed out since: a toast for that account, never the next one's sheet; its plays on
    /// disk go only if it was done. Not known is never said as done or not done.
    #[test]
    fn a_delete_result_is_said_for_the_account_it_was_made_for() {
        let made = context();
        let offline = Context { offline: true, verified: false, ..made };
        assert_eq!(shown(&Ok(6), Some(made)), Shown::Deleted);
        assert_eq!(shown(&Ok(6), Some(offline)), Shown::Deleted, "Offline since: still done, and cleared");
        assert_eq!(shown(&Ok(6), None), Shown::SignedOut { words: stats::DELETED_SIGNED_OUT, clear: true });
        for unknown in [Error::Unconfirmed, Error::NotYet, Error::Transport(TransportError::Unconfirmed)] {
            assert_eq!(shown(&Err(unknown), None), Shown::SignedOut { words: stats::DELETE_SIGNED_OUT_UNCONFIRMED, clear: false });
        }
        assert_eq!(shown(&Err(Error::Transport(TransportError::Stopped)), None), Shown::SignedOut { words: stats::NOT_DELETED_SIGNED_OUT, clear: false });
        assert_eq!(shown(&Err(Error::NotYet), Some(offline)), Shown::Words(stats::NOT_DELETED_YET.into()));
        assert_eq!(shown(&Err(Error::Unconfirmed), Some(made)), Shown::Words(stats::DELETE_UNCONFIRMED.into()));
        assert!(!stats::DELETE_SIGNED_OUT_UNCONFIRMED.contains("Your listening history"), "never said as the next account's");
    }

    #[test]
    fn retry_after_a_lost_delete_reply_reports_the_advanced_life() {
        let started = context().life;
        assert!(check_delete_life(started, started).is_ok());
        assert!(matches!(check_delete_life(started, started - 1), Err(Error::Transport(TransportError::Stopped))));
        let error = check_delete_life(started, started + 1).unwrap_err();
        assert_eq!(error.words(), "Your listening history was already deleted.");
    }

    #[test]
    fn changed_history_life_requires_a_new_read_and_can_show_empty() {
        let prior = context();
        let now = Context { life: prior.life + 1, ..prior };
        let old_key = key(prior, 0);
        assert!(!read_is_current(old_key, Some(now)));
        assert_eq!(check_stats_life(prior, now.life), Err(stats::UNAVAILABLE));

        let mut fresh = Read::new(key(now, 0));
        assert_eq!(fresh.status, stats::CHECKING);
        assert_eq!(check_stats_life(now, now.life), Ok(()));
        fresh.received(Ok(Some(lookback::StatsData::Overview(stats::Overview::default()))));
        assert_eq!(fresh.status, "");
        let page = crate::pages::stats_page(0, None, fresh.status, fresh.data.as_ref(), &[]);
        assert_eq!(page.empty, stats::empty(0));
    }

    #[test]
    fn failed_stats_refresh_keeps_the_figures_and_displays_the_error() {
        let mut read = Read::new(key(context(), 0));
        assert!(read.received(Err(stats::UNREACHABLE)));
        assert_eq!(read.status, stats::UNREACHABLE);
        assert!(read.data.is_none());

        let figures = stats::Overview { starts: 3, unique_songs: 2, ..Default::default() };
        let expected = figures.figures();
        assert!(read.received(Ok(Some(lookback::StatsData::Overview(figures)))));
        assert!(read.received(Err(stats::UNAVAILABLE)));
        let page = crate::pages::stats_page(0, None, read.status, read.data.as_ref(), &[]);
        assert_eq!(page.notice, stats::UNAVAILABLE);
        assert_eq!(page.stats, expected);
    }

    #[test]
    fn a_visible_page_attempts_each_overview_revision_at_most_once() {
        let mut read = Read::new(key(context(), 0));
        assert!(take_change(&mut read.attempted_change, 9));
        read.received(Err(stats::UNAVAILABLE));
        assert!(!take_change(&mut read.attempted_change, 8));
        assert!(!take_change(&mut read.attempted_change, 9));
        assert!(take_change(&mut read.attempted_change, 10));
        read.received(Ok(Some(lookback::StatsData::Overview(stats::Overview::default()))));
        assert!(!take_change(&mut read.attempted_change, 10));
        assert!(take_change(&mut read.attempted_change, 42));
    }

    #[test]
    fn an_overview_is_fenced_by_account_session_backend_restore_and_life() {
        let session = context();
        let key = ReadKey {
            context: session,
            period: 0,
            span: stats::span(0, &crate::local_time::now()),
            lookback_query: None,
        };
        let accepts = |now| read_is_current(key, Some(now));
        assert!(accepts(session));
        assert!(!accepts(Context { offline: true, ..session }));
        assert!(!accepts(Context { verified: false, ..session }));
        assert!(!accepts(Context { life: session.life + 1, ..session }));
        assert!(!accepts(Context { restore: session.restore + 1, ..session }));
        assert!(!accepts(Context { generation: session.generation + 1, ..session }));
        assert!(!accepts(Context { account: account::AccountId::new(3).unwrap(), ..session }));
        assert!(!accepts(Context { session: account::SessionId::new(3).unwrap(), ..session }));
        assert!(!accepts(Context { backend: BackendId::from_bytes([8; 16]), ..session }));
        assert!(!read_is_current(key, None));
    }
}
