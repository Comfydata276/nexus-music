//! The sidebar listening overview and the recording and deletion dialogs.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use nexus_core::nexus::account::{self, NotAllowed, Password, Reply, Stamp};
use nexus_core::nexus::events::{self, HistoryDeleteError, HistoryDeletion, StatsPage, StatsRequest, stats};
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
            Self::Transport(TransportError::Unreachable) => "Couldn't reach your Nexus server.".into(),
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
}

struct Overview {
    figures: stats::Overview,
    change: u64,
}

struct Read {
    key: ReadKey,
    overview: Option<Overview>,
    in_flight: Option<Instant>,
    again: bool,
}

thread_local! {
    static READ: RefCell<Option<Read>> = const { RefCell::new(None) };
    static DELETE_OWNER: RefCell<Option<Context>> = const { RefCell::new(None) };
    static TIMER: slint::Timer = slint::Timer::default();
}

pub(crate) fn install(window: &ui::MainWindow) {
    let pane = window.global::<ui::Listening>();
    pane.set_recording_copies(stats::RECORDING_COPIES.into());
    pane.set_delete_label(stats::DELETE_HISTORY.into());
    pane.on_show_recording(|| with(|ctl| {
        ctl.ui.global::<ui::Listening>().set_page("recording".into());
    }).unwrap_or(()));
    pane.on_show_delete(|| with(|ctl| {
        let Some(context) = online() else { return };
        DELETE_OWNER.with_borrow_mut(|owner| *owner = Some(context));
        let pane = ctl.ui.global::<ui::Listening>();
        pane.set_result("".into());
        pane.set_page("delete".into());
    }).unwrap_or(()));
    pane.on_dismiss(|| with(|ctl| dismiss(&ctl.ui)).unwrap_or(()));
    pane.on_delete(move |password| with(|ctl| {
        if let Some(password) = Password::presented(&password) {
            start_delete(&ctl.ui, password);
        } else {
            ctl.ui.global::<ui::Listening>().set_result("Enter your current Nexus password.".into());
        }
    }).unwrap_or(()));

    TIMER.with(|timer| timer.start(slint::TimerMode::Repeated, REFRESH_EVERY, || {
        with(|ctl| refresh_visible(ctl, false));
    }));
}

fn dismiss(window: &ui::MainWindow) {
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
    ReadKey { context, period, span: stats::span(period, &chrono::Local::now()) }
}

pub(crate) fn session_changed() {
    post(|ctl| {
        let current = calls::current();
        READ.with_borrow_mut(|read| {
            if read.as_ref().is_some_and(|read| !read_is_current(read.key, current)) {
                *read = None;
            }
        });
        let close = DELETE_OWNER.with_borrow(|owner| {
            owner.is_some_and(|owner| !current.is_some_and(|now| now.same_session(owner) && !now.offline))
        });
        if close {
            dismiss(&ctl.ui);
        }
        let pane = ctl.ui.global::<ui::Listening>();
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

fn refresh_visible(ctl: &Rc<Controller>, after_upload: bool) {
    let window = ctl.ui.window();
    if !window.is_visible() || window.is_minimized() {
        return;
    }
    if let Some(Route::Stats(period)) = ctl.current_route() {
        if let Some(now) = online().filter(|_| crate::nexus::stats_overview_supported())
            && READ.with_borrow(|read| read.as_ref().is_some_and(|read| read.key == key(now, period) && read.overview.is_some()))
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
        Some(now) if !now.verified => stats::UNREACHABLE,
        Some(_) if !crate::nexus::stats_overview_supported() => stats::UPDATE_SERVER,
        Some(now) => {
            let key = key(now, period);
            READ.with_borrow(|read| {
                let same_session = read.as_ref().filter(|read| read.key.context == now);
                let figures = same_session.and_then(|read| read.overview.as_ref()).map(|cached| &cached.figures);
                if let Some(figures) = figures.filter(|_| same_session.is_some_and(|read| read.key == key)) {
                    ctl.render_stats(period, scroll, figures.first_ms, "", Some(figures));
                } else {
                    ctl.render_stats(period, scroll, figures.and_then(|figures| figures.first_ms), stats::CHECKING, None);
                }
            });
            start(key, after_upload);
            return;
        }
    };
    ctl.render_stats(period, scroll, None, status, None);
}

fn start(key: ReadKey, after_upload: bool) {
    let began = Instant::now();
    let Some(cached) = READ.with_borrow_mut(|read| {
        if read.as_ref().is_none_or(|state| state.key != key) {
            *read = Some(Read { key, overview: None, in_flight: None, again: false });
        }
        let state = read.as_mut()?;
        if state.in_flight.is_some() {
            state.again |= after_upload;
            return None;
        }
        state.in_flight = Some(began);
        Some(state.overview.as_ref().map(|overview| overview.change))
    }) else { return };
    std::thread::spawn(move || {
        let result = fetch(key, cached);
        post(move |ctl| {
            if !read_is_current(key, calls::current()) {
                return;
            }
            let again = READ.with_borrow_mut(|read| {
                let Some(read) = read.as_mut().filter(|read| read.key == key && read.in_flight == Some(began)) else { return false };
                let scroll = ctl.ui.global::<ui::View>().get_scroll_y();
                let visible = ctl.current_route() == Some(Route::Stats(key.period));
                match result {
                    Ok(Some(overview)) => {
                        let figures = &overview.figures;
                        if visible {
                            ctl.render_stats(key.period, scroll, figures.first_ms, "", Some(figures));
                        }
                        read.overview = Some(overview);
                    }
                    Err(status) if visible && read.overview.is_none() => ctl.render_stats(key.period, scroll, None, status, None),
                    _ => {}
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

fn fetch(key: ReadKey, cached: Option<u64>) -> Result<Option<Overview>, &'static str> {
    let context = key.context;
    // The overview's receipt is made after the server reads its snapshot. A
    // play that lands in between can advance that receipt beyond the figures.
    let (stamp, _) = read_stats(context).map_err(|_| stats::UNREACHABLE)?;
    if stamp.life != context.life || cached.is_some_and(|cached| !stats::overview_changed(cached, stamp.change)) {
        return Ok(None);
    }
    let ask = account::encode(&stats::Request { head: context.head(), span: key.span }).map_err(|_| stats::UNAVAILABLE)?;
    for retry in [true, false] {
        let answer = calls::post(context, stats::PATH, ask.bytes()).map_err(|_| stats::UNREACHABLE)?;
        let reply = stats::read_reply(answer.status, &answer.body).map_err(|_| stats::UNAVAILABLE)?;
        let refusal = match &reply {
            Reply::Refused(reason) => Some(reason),
            Reply::RefusedWithReceipt(refused) => Some(refused.reason()),
            _ => None,
        };
        if retry && let Some(account::Refusal::Busy { retry_after_seconds }) = refusal {
            let wait = retry_after_seconds.map_or(1, |wait| wait.seconds());
            if wait <= 1 {
                std::thread::sleep(Duration::from_secs(wait));
                continue;
            }
        }
        return match reply {
            Reply::Done { result, receipt } if context.scope().accepts_receipt(&receipt) =>
                Ok(Some(Overview { figures: result, change: stamp.change })),
            _ => Err(stats::UNAVAILABLE),
        };
    }
    Err(stats::UNAVAILABLE)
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

fn start_delete(window: &ui::MainWindow, password: Password) {
    let pane = window.global::<ui::Listening>();
    if pane.get_busy() || pane.get_page() != "delete" {
        return;
    }
    let Some(context) = online().filter(|now| DELETE_OWNER.with_borrow(|owner| *owner == Some(*now))) else {
        dismiss(window);
        return;
    };
    pane.set_result("".into());
    pane.set_busy(true);
    std::thread::spawn(move || {
        let result = delete(context, password);
        post(move |ctl| {
            let now = calls::current().filter(|now| now.same_session(context));
            let confirmed = matches!((&result, now), (Ok(life), Some(now)) if now.life == *life);
            if confirmed {
                ctl.clear_listening_history();
                READ.with_borrow_mut(|read| *read = None);
                if let Some(Route::Stats(period)) = ctl.current_route() {
                    ctl.render_stats(period, 0.0, None, stats::empty(period), None);
                }
                ctl.toast(stats::DELETED);
                dismiss(&ctl.ui);
                return;
            }
            if !DELETE_OWNER.with_borrow(|owner| *owner == Some(context)) {
                return;
            }
            let pane = ctl.ui.global::<ui::Listening>();
            pane.set_busy(false);
            if let Err(error) = result {
                pane.set_result(error.words().into());
            } else {
                dismiss(&ctl.ui);
            }
        });
    });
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
    let answer = calls::post(context, account::DELETE_LISTENING_DATA, command.bytes())?;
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

    #[test]
    fn retry_after_a_lost_delete_reply_reports_the_advanced_life() {
        let started = context().life;
        assert!(check_delete_life(started, started).is_ok());
        assert!(matches!(check_delete_life(started, started - 1), Err(Error::Transport(TransportError::Stopped))));
        let error = check_delete_life(started, started + 1).unwrap_err();
        assert_eq!(error.words(), "Your listening history was already deleted.");
    }

    #[test]
    fn an_overview_is_fenced_by_account_session_backend_restore_and_life() {
        let session = context();
        let key = ReadKey { context: session, period: 0, span: stats::span(0, &chrono::Local::now()) };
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
