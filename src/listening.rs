//! The sidebar listening overview and the recording and deletion dialogs.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

pub(crate) mod reads;

use nexus_core::nexus::account::{self, NotAllowed, Password, Reply, Stamp};
use nexus_core::nexus::events::{self, HistoryDeleteError, HistoryDeletion, StatsPage, StatsRequest, lookback, stats};
use nexus_core::nexus::transport::{TransportError, TransportReply};
use nexus_core::nexus::events::december::{self, EntryDecision};
use nexus_core::nexus::events::read_queue::{Data, Page, Want};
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

/// History compares visits without interpreting the account or recording choice.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DecemberVisit {
    scope: nexus_core::nexus::client::AppScope,
    epoch: u64,
}

pub(crate) fn december_route(live: reads::Live) -> Route {
    Route::December { visit: DecemberVisit { scope: live.access.session.scope, epoch: live.december_epoch } }
}

pub(crate) fn checking_stats(page: &crate::pages::PageData) -> bool {
    page.empty == stats::CHECKING
}

pub(crate) fn december_closed() {
    crate::nexus::december_wanted(false);
}

const REFRESH_EVERY: Duration = Duration::from_secs(20);

// The accepted projection owns its answer for local month paging. A newer
// partial, final or candidate paint may already be waiting on the event loop.
struct Displayed {
    key: Want,
    today: Option<lookback::LocalDate>,
    data: Option<lookback::StatsData>,
    month: Option<String>,
}

impl Displayed {
    fn new(key: Want, day: chrono::NaiveDate, data: Option<Data>) -> Self {
        let data = match data { Some(Data::Stats(data)) => Some(data), _ => None };
        Self { key, today: lookback::LocalDate::new(day), data, month: None }
    }

    fn input(&self) -> Option<crate::pages::StatsInput<'_>> {
        let Page::Stats { query, .. } = self.key.page() else { return None };
        let calendar = query.zip(self.today).map(|(query, today)| {
            events::habits::Calendar { query, today, month: self.month.as_deref() }
        });
        Some(crate::pages::StatsInput { data: self.data.as_ref()?, calendar })
    }

    fn browse_month(&mut self, token: String) -> Vec<events::habits::HabitChart> {
        self.month = Some(token);
        let Page::Stats { period, .. } = self.key.page() else { return Vec::new() };
        let Some(input) = self.input() else { return Vec::new() };
        events::habits::project(period, input.data, input.calendar).0
    }

    // Resolve the month at acceptance so paging also wins over a queued paint.
    fn install(slot: &mut Option<Self>, mut next: Option<Self>, page: &mut crate::pages::PageData) {
        if let Some(read) = &mut next
            && let Some(old) = slot.as_mut().filter(|old| old.key == read.key)
            && let Some(token) = old.month.take() {
            page.stats_habits = read.browse_month(token);
        }
        *slot = next;
    }
}

thread_local! {
    static READS: RefCell<reads::Window> = RefCell::default();
    static DISPLAYED: RefCell<Option<Displayed>> = const { RefCell::new(None) };
    static HIDDEN: Cell<bool> = const { Cell::new(false) };
    static MIDNIGHT: slint::Timer = slint::Timer::default();
    static DELETE_OWNER: RefCell<Option<Context>> = const { RefCell::new(None) };
    /// H1: the server holds the signed-in account's history until its person says what becomes
    /// of it, so there is nothing of it to read or delete here.
    static HELD: Cell<bool> = const { Cell::new(false) };
    static TIMER: slint::Timer = slint::Timer::default();
}

type Now = chrono::DateTime<crate::local_time::Here>;

fn sample() -> (Option<reads::Live>, Now) {
    #[cfg(test)]
    if let Some((live, now)) = TEST_DECEMBER.get() { return (Some(live), now); }
    (crate::nexus::with_stats_access(|live| live), crate::local_time::now())
}

pub(crate) fn next_wake(live: reads::Live, now: Now) -> u64 {
    let midnight = stats::span(0, &now).before_ms;
    let boundary = match live.entry(&now) {
        EntryDecision::Shown(entry) => entry.next_boundary_ms,
        EntryDecision::Hidden { next_boundary_ms } => next_boundary_ms,
    };
    boundary.map_or(midnight, |at| at.min(midnight))
}

pub(crate) fn recap_wanted(settings: bool, december: bool, focused: bool) -> bool {
    focused && (settings || december)
}

fn entry(live: Option<reads::Live>, now: &Now) -> Option<(Route, String)> {
    let live = live?;
    let EntryDecision::Shown(entry) = live.entry(now) else { return None };
    let december::Destination::December2026 = entry.destination;
    Some((december_route(live), entry.label))
}

pub(crate) fn open_december(ctl: &Rc<Controller>) {
    let (live, now) = sample();
    if matches!(ctl.current_route(), Some(Route::Stats(_))) && ctl.requests_window_visible()
        && let Some((route, _)) = entry(live, &now) && ctl.offers_december(&route) {
        ctl.navigate(route);
    }
}

pub(crate) fn recap_changed(ctl: &Rc<Controller>) {
    let (live, now) = sample();
    december_changed(ctl, live, now);
    arm_midnight();
}

// Recheck even when no page reply will arrive. Drop both the rendered
// content and the selection on this same UI turn, before returning to Stats.
pub(crate) fn december_changed(ctl: &Rc<Controller>, live: Option<reads::Live>, now: Now) {
    let (route, label) = entry(live, &now).unzip();
    if ctl.retire_december(route.as_ref()) {
        leave();
        if let Some(parent) = ctl.current_route() { ctl.show(parent, 0., false, None); }
        return;
    }
    if matches!(ctl.current_route(), Some(Route::Stats(_))) {
        ctl.set_december_entry(route, label.unwrap_or_default());
    } else if let Some(live) = live && matches!(ctl.current_route(), Some(Route::December { .. })) {
        let fresh = live.access.december(december::query((now.offset().local_minus_utc() / 60) as i16), &now);
        if DISPLAYED.with_borrow(|d| d.as_ref().is_some_and(|d| Some(d.key) != fresh)) {
            READS.with_borrow(reads::Window::blanked);
            DISPLAYED.set(None);
            loading(ctl);
            READS.with_borrow(|w| w.check(None));
        }
    }
}

pub(crate) fn december_current(ctl: &Rc<Controller>) -> bool {
    let (live, now) = sample();
    december_changed(ctl, live, now);
    matches!(ctl.current_route(), Some(Route::December { .. })) && ctl.requests_window_visible()
        && DISPLAYED.with_borrow(|slot| slot.as_ref().is_some_and(|d| matches!(d.key.page(), Page::December(_))))
}

fn december_clock() -> Arc<dyn Fn() -> Now + Send + Sync> {
    #[cfg(test)]
    if let Some((_, now)) = TEST_DECEMBER.get() { return Arc::new(move || now); }
    Arc::new(crate::local_time::now)
}

fn loading(ctl: &Rc<Controller>) {
    ctl.apply_page(crate::pages::december::project(None, december::ViewState::loading(), None, &[]), 0.);
}

pub(crate) fn show_december(ctl: &Rc<Controller>, force: bool) {
    let (live, now) = sample();
    december_changed(ctl, live, now);
    if !matches!(ctl.current_route(), Some(Route::December { .. })) { return; }
    if !ctl.requests_window_visible() { return hide(ctl); }
    HIDDEN.set(false);
    if force && READS.with_borrow(reads::Window::subscribed) {
        READS.with_borrow(|w| w.check(Some(true)));
        return;
    }
    let Some(live) = live else { return };
    DISPLAYED.set(None);
    loading(ctl);
    READS.with_borrow_mut(|w| w.open_december(live, ctl.playlists.borrow().clone(),
        december_clock(), |paint| post(move |ctl| {
            if !matches!(ctl.current_route(), Some(Route::December { .. }))
                || !ctl.requests_window_visible() || !paint.accept() { return; }
            let say = paint.to_say();
            DISPLAYED.set(paint.displayed);
            ctl.apply_page(paint.page, ctl.ui.global::<ui::View>().get_scroll_y());
            if let Some(words) = say { ctl.toast(words); }
        })));
    arm_midnight();
    crate::nexus::december_wanted(true);
}

pub(crate) fn install(window: &ui::MainWindow) {
    window.global::<ui::View>().on_stats_month(|token| {
        with(|ctl| {
            let Some(Route::Stats(period)) = ctl.current_route() else { return };
            if HELD.get() { return; }
            let Some(current) = online() else { return };
            let charts = DISPLAYED.with_borrow_mut(|slot| {
                let read = slot.as_mut().filter(|r| r.key.scope() == current.scope()
                    && matches!(r.key.page(), Page::Stats { period: p, .. } if p == period))?;
                Some(read.browse_month(token.to_string()))
            });
            if let Some(charts) = charts {
                ctl.replace_stats_charts(charts);
            }
        });
    });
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
        with(refresh_visible);
    }));
}

/// The window's thread ends (C55): the refresh timer and what it holds go now, not with the
/// thread's values after `main`.
pub(crate) fn end_window_thread() {
    TIMER.with(slint::Timer::stop);
    DELETE_OWNER.with_borrow_mut(|owner| *owner = None);
    leave();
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

pub(crate) fn session_changed() {
    post(|ctl| {
        let current = calls::current();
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
        recap_changed(ctl);
        if let Some(Route::Stats(period)) = ctl.current_route() {
            show(ctl, period, ctl.ui.global::<ui::View>().get_scroll_y(), false);
        }
    });
}

pub(crate) fn journal_taken(ctl: &Rc<Controller>, account: calls::JournalAccount, life: u64) {
    if online().is_some_and(|now| now.account == account.account && now.backend == account.backend_id && now.life == life) {
        refresh_visible(ctl);
    }
}

/// H1: what core says of it. The page of figures says so, or reads them again.
pub(crate) fn held_is(ctl: &Rc<Controller>, held: bool) {
    if HELD.replace(held) == held { return; }
    let previous = ctl.current_route();
    recap_changed(ctl);
    if let Some(Route::Stats(period)) = previous {
        show(ctl, period, ctl.ui.global::<ui::View>().get_scroll_y(), false);
    }
}

/// "Answer now", on the page of figures.
pub(crate) fn answer_held() {
    crate::nexus::open_held_question();
}

/// The person pressed Refresh, F5 or Ctrl+R: should it fail, the page's words of that are also
/// said at the foot of the window, as the page itself may be scrolled past them.
pub(crate) fn refresh_pressed() { READS.with_borrow(reads::Window::pressed); }

pub(crate) fn refresh_visible(ctl: &Rc<Controller>) {
    if !ctl.requests_window_visible() { return; }
    if matches!(ctl.current_route(), Some(Route::December { .. })) {
        recap_changed(ctl);
        READS.with_borrow(|w| w.check(Some(false)));
    } else if let Some(Route::Stats(period)) = ctl.current_route() {
        update(ctl, period, ctl.ui.global::<ui::View>().get_scroll_y(), Some(false));
    }
}

pub(crate) fn show(ctl: &Rc<Controller>, period: usize, scroll: f32, force: bool) {
    if !ctl.requests_window_visible() {
        hide(ctl);
        return;
    }
    HIDDEN.set(false);
    update(ctl, period, scroll, force.then_some(true));
}

fn update(ctl: &Rc<Controller>, period: usize, scroll: f32, refresh: Option<bool>) {
    let view = ctl.ui.global::<ui::View>();
    view.set_error("".into());
    view.set_loading(false);
    let (live, now) = sample();
    december_changed(ctl, live, now);
    let access = live.map(|l| l.access);
    let status = match access {
        None if ctl.ui.global::<ui::App>().get_nexus_signed_in() => stats::UNREACHABLE,
        None => stats::SIGN_IN,
        Some(a) if a.session.offline => stats::OFFLINE,
        Some(a) if !a.session.verified && a.session.checking => stats::CHECKING,
        Some(a) if !a.session.verified => stats::UNREACHABLE,
        Some(a) if a.held => nexus_core::nexus::client::words::HELD_STATS,
        Some(a) if !a.overview => stats::UPDATE_SERVER,
        Some(a) => {
            if refresh.is_some() && READS.with_borrow(|window| window.matches(period, a)) {
                READS.with_borrow(|window| window.check(refresh));
                return;
            }
            let first = READS.with_borrow_mut(|window| {
                window.open(period, a, ctl.playlists.borrow().clone(), Arc::new(crate::local_time::now), move |mut paint| {
                    post(move |ctl| {
                        if ctl.current_route() != Some(Route::Stats(period))
                            || !ctl.requests_window_visible() || !paint.accept() { return; }
                        let scroll = ctl.ui.global::<ui::View>().get_scroll_y();
                        READS.with_borrow_mut(|window| window.remember(&paint));
                        let say = paint.to_say();
                        DISPLAYED.with_borrow_mut(|slot| Displayed::install(slot, paint.displayed, &mut paint.page));
                        ctl.apply_page(paint.page, scroll);
                        if let Some(words) = say { ctl.toast(words); }
                    });
                })
            });
            DISPLAYED.set(None);
            ctl.render_stats(period, scroll, first, stats::CHECKING, None);
            arm_midnight();
            return;
        }
    };
    leave();
    ctl.render_stats(period, scroll, None, status, None);
}

fn arm_midnight() {
    if !READS.with_borrow(reads::Window::subscribed) {
        MIDNIGHT.with(slint::Timer::stop);
        return;
    }
    let (live, now) = sample();
    let Some(live) = live else { return MIDNIGHT.with(slint::Timer::stop) };
    let tomorrow = next_wake(live, now);
    let delay = tomorrow.saturating_sub(now.timestamp_millis().max(0) as u64).max(1);
    MIDNIGHT.with(|timer| timer.start(slint::TimerMode::SingleShot, Duration::from_millis(delay), || {
        with(calendar_changed);
    }));
}

pub(crate) fn calendar_changed(ctl: &Rc<Controller>) {
    if !ctl.requests_window_visible() { return; }
    if HIDDEN.get() { return restore(ctl); }
    recap_changed(ctl);
    if matches!(ctl.current_route(), Some(Route::December { .. })) {
        READS.with_borrow(|w| w.check(None));
    }
    if let Some(Route::Stats(period)) = ctl.current_route() {
        // Invalidate already painted figures synchronously. A visible idle
        // page need not receive a reply (or a tick) at this boundary.
        if let Some(key) = DISPLAYED.with_borrow(|slot| slot.as_ref().map(|read| read.key)) {
            let now = crate::local_time::now();
            let span = stats::span(period, &now);
            let fresh = crate::nexus::with_stats_access(|access| access?.access.stats(period, &now, span));
            if fresh != Some(key) {
                READS.with_borrow(reads::Window::blanked);
                DISPLAYED.set(None);
                ctl.render_stats(period, ctl.ui.global::<ui::View>().get_scroll_y(), None, stats::CHECKING, None);
            }
        }
        READS.with_borrow(|window| window.check(None));
        arm_midnight();
    }
}

pub(crate) fn candidates_changed(ctl: &Controller) {
    if matches!(ctl.current_route(), Some(Route::Stats(_) | Route::December { .. })) {
        READS.with_borrow(|window| window.candidates(ctl.playlists.borrow().clone()));
    }
}

pub(crate) fn hide(ctl: &Rc<Controller>) {
    if HIDDEN.replace(true) { return; }
    DISPLAYED.set(None);
    MIDNIGHT.with(slint::Timer::stop);
    READS.with_borrow_mut(|window| window.close(true));
    ctl.clear_december();
    ctl.set_december_entry(None, String::new());
    if let Some(Route::Stats(period)) = ctl.current_route() {
        let scroll = ctl.ui.global::<ui::View>().get_scroll_y();
        ctl.render_stats(period, scroll, None, stats::CHECKING, None);
    }
}

pub(crate) fn restore(ctl: &Rc<Controller>) {
    HIDDEN.set(false);
    if matches!(ctl.current_route(), Some(Route::December { .. })) { return show_december(ctl, false); }
    if let Some(Route::Stats(period)) = ctl.current_route() {
        update(ctl, period, ctl.ui.global::<ui::View>().get_scroll_y(), None);
    }
}

pub(crate) fn visibility_changed(ctl: &Rc<Controller>) {
    if !ctl.requests_window_visible() {
        hide(ctl);
    } else if HIDDEN.get() {
        restore(ctl);
    }
}

/// A navigation can call person_waits (and take MACHINE) before showing
/// the new page. Withdraw the old route at the press, ahead of that work.
pub(crate) fn changing_route() {
    READS.with_borrow(reads::Window::invalidate);
    MIDNIGHT.with(slint::Timer::stop);
}

pub(crate) fn leave() {
    DISPLAYED.set(None);
    MIDNIGHT.with(slint::Timer::stop);
    READS.with_borrow_mut(|window| window.close(false));
}

const LOOKBACK_LOG_MAX_BYTES: usize = 32 * 1024;

fn write_lookback_log_line(
    path: &std::path::Path,
    gate: &mut lookback::LookbackLogGate,
    rule: lookback::CountRule,
    reason: &str,
) {
    if !gate.should_log(rule, reason) {
        return;
    }
    let kind = match rule {
        lookback::CountRule::AllStarts => "all_starts",
        lookback::CountRule::Heard30s => "heard_30s",
    };
    let line = format!(
        "{} stats lookback ({kind}) failed: {reason}\n",
        chrono::Utc::now().to_rfc3339()
    );
    eprint!("{line}");
    if path.parent().is_some_and(|dir| std::fs::create_dir_all(dir).is_ok()) {
        let existing = std::fs::read_to_string(path).unwrap_or_default();
        let trimmed = lookback::trim_log_to_newest(&existing, &line, LOOKBACK_LOG_MAX_BYTES);
        let _ = std::fs::write(path, trimmed.as_bytes());
    }
}

fn log_lookback_failure(rule: lookback::CountRule, reason: &str) {
    // All failure effects arrive on the same ordered worker.
    thread_local! { static GATE: RefCell<lookback::LookbackLogGate> = RefCell::default(); }
    let path = crate::config::Paths::new().crash_log.with_file_name("stats-lookback.log");
    GATE.with_borrow_mut(|gate| write_lookback_log_line(&path, gate, rule, reason));
}

fn read_stats(context: Context) -> Result<(Stamp, StatsPage), Error> {
    read_stats_with(context, &mut |ctx, path, body| calls::post(ctx, path, body))
}

fn read_stats_with(
    context: Context,
    post_call: &mut impl FnMut(Context, &str, &[u8]) -> Result<TransportReply, TransportError>,
) -> Result<(Stamp, StatsPage), Error> {
    let ask = account::encode(&StatsRequest::summary(context.head())).map_err(|_| Error::Invalid)?;
    let answer = post_call(context, events::STATS_PATH, ask.bytes())?;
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
                    recap_changed(ctl);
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
mod habits_tests;

#[cfg(test)]
pub(crate) fn december_fixture() -> reads::Live {
    reads::Live {
        access: events::read_queue::Access {
            session: nexus_core::nexus::client::AppSession {
                scope: tests::context().scope(), verified: true, offline: false, checking: false,
            },
            overview: true, lookback: true, held: false,
        },
        recording: events::december::RecordingState::On, december_epoch: 1,
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_DECEMBER: Cell<Option<(reads::Live, chrono::DateTime<crate::local_time::Here>)>> = const { Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn fixture_paint(key: Want, day: chrono::NaiveDate) {
    DISPLAYED.set(Some(Displayed::new(key, day, None)));
}

#[cfg(test)]
pub(crate) fn fixture_has_december() -> bool {
    DISPLAYED.with_borrow(|slot| slot.as_ref().is_some_and(|read| matches!(read.key.page(), Page::December(_))))
}

/// Everything the reads have begun so far is projected and handed to the window's loop.
#[cfg(test)]
pub(crate) fn fixture_reads_settled() { READS.with_borrow(reads::Window::counts); }

#[cfg(test)]
pub(crate) fn fixture_selected() -> bool {
    READS.with_borrow(reads::Window::subscribed) || DISPLAYED.with_borrow(|slot| slot.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::nexus::proto::BackendId;

    use nexus_core::nexus::events::read_queue::{Access, Call, Data, Effects, Page, ReadQueue, Status, Want};

    #[test]
    fn a_clock_notification_cannot_rearm_midnight_without_a_subscription() {
        let _event_loop = crate::controller::test_loop::take();
        leave(); // held, signed out and offline all leave before showing their message
        arm_midnight();
        assert!(!MIDNIGHT.with(slint::Timer::running));
    }

    fn want(who: Context, period: usize, lookback: bool) -> Option<Want> {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-09T09:00:00+10:00").unwrap();
        Access {
            session: nexus_core::nexus::client::AppSession {
                scope: who.scope(), verified: who.verified, offline: who.offline, checking: who.checking,
            },
            overview: true, lookback, held: false,
        }.stats(period, &now, stats::span(period, &now))
    }

    pub(super) fn checked(queue: &mut ReadQueue, call: Call, reply: Result<TransportReply, TransportError>) -> Effects {
        let key = queue.selected();
        assert!(queue.admit(call, key, 0).allowed);
        assert!(queue.claim(call, key).allowed);
        let result = call.decode(reply.as_ref().map(|r| (r.status, r.body.as_slice())).map_err(|e| *e));
        assert!(queue.transport_ended(call, key, 0).prepare.is_none());
        queue.driver_done(result, key, 0)
    }

    fn done<T: serde::Serialize>(who: Context, change: u64, result: T) -> TransportReply {
        let receipt = account::Receipt {
            stamp: Stamp { backend: who.backend, account: who.account, restore: who.restore,
                life: who.life, change, tag: account::StampTag::from_bytes([1; 32]) },
            music_login_count: 1,
        };
        let body = serde_json::to_vec(&Reply::Done { result, receipt }).unwrap();
        TransportReply { status: 200, body }
    }

    fn summary(who: Context, change: u64) -> TransportReply {
        done(who, change, StatsPage { starts: 1, recent: vec![], next: None, account_revision: None })
    }

    pub(super) fn context() -> Context {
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
        let mut queue = ReadQueue::default();
        let old = queue.select(1, want(prior, 0, false));
        let next = queue.boundary(1, want(now, 0, false));
        assert!(queue.view(old.show.unwrap()).is_none());
        assert!(matches!(queue.view(next.show.unwrap()), Some((Status::Loading, None))));
        let stale = old.prepare.unwrap().decode(Err(TransportError::Stopped));
        let start = queue.driver_done(stale, want(now, 0, false), 0).prepare.unwrap();
        assert_eq!(start.scope().life, now.life);
        let ask = checked(&mut queue, start, Ok(summary(now, 5))).prepare.unwrap();
        let loaded = checked(&mut queue, ask, Ok(done(now, 5, stats::Overview::default())));
        let Some((Status::Ready, Some(Data::Stats(data)))) = queue.view(loaded.show.unwrap()) else { panic!("expected empty") };
        assert_eq!(crate::pages::stats_page(0, None, "", Some(crate::pages::StatsInput { data, calendar: None }), &[]).empty, stats::empty(0));
    }

    #[test]
    fn failed_stats_refresh_keeps_the_figures_and_displays_the_error() {
        let mut queue = ReadQueue::default();
        let first = queue.select(1, want(context(), 0, false)).prepare.unwrap();
        let cold = checked(&mut queue, first, Err(TransportError::Unreachable));
        assert!(matches!(queue.view(cold.show.unwrap()), Some((Status::Error(stats::UNREACHABLE), None))));
        let start = queue.refresh(1, false).prepare.unwrap();
        let ask = checked(&mut queue, start, Ok(summary(context(), 5))).prepare.unwrap();
        let figures = stats::Overview { starts: 3, unique_songs: 2, ..Default::default() };
        let expected = figures.figures();
        let _ = checked(&mut queue, ask, Ok(done(context(), 5, figures)));
        let start = queue.refresh(1, false).prepare.unwrap();
        let failed = checked(&mut queue, start, Ok(TransportReply { status: 503, body: vec![] }));
        let Some((Status::Error(words), Some(Data::Stats(data)))) = queue.view(failed.show.unwrap()) else { panic!("cache lost") };
        let page = crate::pages::stats_page(0, None, words, Some(crate::pages::StatsInput { data, calendar: None }), &[]);
        assert_eq!(page.notice, stats::UNAVAILABLE);
        assert_eq!(page.stats, expected);
    }

    #[test]
    fn a_visible_page_retries_failed_overview_but_skips_completed_revisions() {
        let mut queue = ReadQueue::default();
        let start = queue.select(1, want(context(), 0, false)).prepare.unwrap();
        let ask = checked(&mut queue, start, Ok(summary(context(), 9))).prepare.unwrap();
        let _ = checked(&mut queue, ask, Err(TransportError::Unreachable));
        let start = queue.refresh(1, false).prepare.unwrap();
        let retry = checked(&mut queue, start, Ok(summary(context(), 9))).prepare.unwrap();
        let _ = checked(&mut queue, retry, Ok(done(context(), 9, stats::Overview::default())));
        for mark in [8, 9, 10] {
            let start = queue.refresh(1, false).prepare.unwrap();
            assert_eq!(checked(&mut queue, start, Ok(summary(context(), mark))).prepare.is_some(), mark > 9);
        }
    }

    #[test]
    fn an_overview_is_fenced_by_account_session_backend_restore_and_life() {
        let session = context();
        let key = want(session, 0, false);
        let accepts = |now| want(now, 0, false) == key;
        assert!(accepts(session));
        assert!(!accepts(Context { offline: true, ..session }));
        assert!(!accepts(Context { verified: false, ..session }));
        assert!(!accepts(Context { life: session.life + 1, ..session }));
        assert!(!accepts(Context { restore: session.restore + 1, ..session }));
        assert!(!accepts(Context { generation: session.generation + 1, ..session }));
        assert!(!accepts(Context { account: account::AccountId::new(3).unwrap(), ..session }));
        assert!(!accepts(Context { session: account::SessionId::new(3).unwrap(), ..session }));
        assert!(!accepts(Context { backend: BackendId::from_bytes([8; 16]), ..session }));
        assert_ne!(key, None);
    }

    #[test]
    fn stats_lookback_log_dedups_per_kind_and_drops_oldest_lines_when_full() {
        let dir = std::env::temp_dir().join(format!("nexus-lb-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("stats-lookback.log");
        let mut gate = lookback::LookbackLogGate::default();

        // Same kind twice in one run writes at most ONE line.
        write_lookback_log_line(&path, &mut gate, lookback::CountRule::AllStarts, "transport Unreachable");
        write_lookback_log_line(&path, &mut gate, lookback::CountRule::AllStarts, "transport Unreachable");
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 1, "same failure kind must be logged at most once per run");

        // When the file fills past 32 KiB, the OLDEST lines are dropped so the newest survive.
        for i in 0..700 {
            let mut fresh_gate = lookback::LookbackLogGate::default();
            write_lookback_log_line(&path, &mut fresh_gate, lookback::CountRule::AllStarts, &format!("refused (status {i:04})"));
        }
        let final_text = std::fs::read_to_string(&path).unwrap();
        assert!(final_text.len() <= LOOKBACK_LOG_MAX_BYTES, "log must stay within 32 KiB cap");
        assert!(final_text.contains("refused (status 0699)"), "newest failure must be kept when rolling over");
        assert!(!final_text.contains("refused (status 0000)"), "oldest failure must be dropped when rolling over");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_fetch_really_asks_lookback_supersedes_during_wait_and_retries_busy() {
        use nexus_core::nexus::account::{Refusal, Session, Wait};
        use nexus_core::nexus::proto::{self, Hello, SPEAKS, Version};
        let ctx = context();
        let auth = Session::from_bytes([7; 32]).authorization();
        let check_allowed = |path: &str| {
            let url = format!("https://nexus.example.org{path}");
            assert!(
                crate::nexus::post_call_allowed(&url, Some(auth.as_str())),
                "app driver allow-list must accept {path}"
            );
        };
        // Fixed UTC plays and a fixed viewer date keep the test independent of midnight.
        let t0 = 1_796_074_920_000u64; // 2026-12-01 07:42 +10:00
        let make_plays = |heard_ms: u32| {
            let mut facts = events::recap::StartFacts::default();
            facts.local = events::recap::LocalTime { offset_min: Some(600), zone: Some("Australia/Brisbane".into()) };
            let start_row = events::recap::Row::start(
                &events::Record::new(
                    events::EventId::from_bytes([1; 16]),
                    t0,
                    events::Kind::Start {
                        song_id: "s-1".into(),
                        title: "Lantern".into(),
                        artist: "Pine".into(),
                        album: "Coast".into(),
                        genres: vec!["Folk".into()],
                        from: events::PlayedFrom::Queue,
                        began: events::Began::PressedHere,
                        sound: events::Sound::Streamed,
                        position_ms: 0,
                    },
                )
                .unwrap()
                .place(1)
                .unwrap(),
                facts,
            )
            .unwrap();
            let stop_row = events::recap::Row::read(
                &events::Record::new(
                    events::EventId::from_bytes([2; 16]),
                    t0 + u64::from(heard_ms),
                    events::Kind::Stop {
                        start: events::EventId::from_bytes([1; 16]),
                        position_ms: Some(heard_ms),
                        duration_ms: Some(180_000),
                        heard_ms: Some(heard_ms),
                        why: events::Stopped::Finished,
                    },
                )
                .unwrap()
                .place(2)
                .unwrap()
                .line()
                .unwrap(),
            )
            .unwrap();
            let mut reader = events::plays::PlayReader::new();
            let device = account::DeviceId::new(1).unwrap();
            reader.observe(events::plays::StoredRow::recap(device, start_row.original(), Some(t0)));
            reader.observe(events::plays::StoredRow::recap(device, stop_row.original(), Some(t0 + u64::from(heard_ms))));
            reader.finish()
        };
        let real_plays = make_plays(90_000);
        let short_only_plays = make_plays(10_000);

        let busy_reply = |wait: Option<Wait>| {
            let reply = Reply::<lookback::Lookback>::Refused(Refusal::Busy {
                retry_after_seconds: wait,
            });
            TransportReply {
                status: reply.status(),
                body: account::encode(&reply).unwrap().bytes().to_vec(),
            }
        };
        let legacy_hello = Hello::new(
            Version { major: 0, minor: 2, patch: 0 },
            ctx.backend,
            SPEAKS,
            &[proto::HAS_ACCOUNTS, stats::CAPABILITY],
        )
        .unwrap();
        let legacy = want(ctx, stats::ALL, legacy_hello.does(lookback::CAPABILITY)).unwrap();
        assert!(matches!(legacy.page(), Page::Stats { query: None, .. }));

        let modern_hello = Hello::new(
            Version { major: 0, minor: 2, patch: 0 },
            ctx.backend,
            SPEAKS,
            &[proto::HAS_ACCOUNTS, stats::CAPABILITY, lookback::CAPABILITY],
        )
        .unwrap();
        let modern = modern_hello.does(lookback::CAPABILITY);
        let today = want(ctx, 0, modern);
        let key = want(ctx, stats::ALL, modern);
        let Page::Stats { query: Some(q), .. } = today.unwrap().page() else { panic!("Today") };
        assert!(q.from_date.is_some() && q.from_date == q.through_date);
        let Page::Stats { query: Some(q), .. } = key.unwrap().page() else { panic!("All time") };
        assert_eq!((q.from_date, q.through_date), (None, None));

        let ask = |queue: &mut ReadQueue, start: Call, mark| {
            let (path, _, _) = start.post().unwrap();
            assert_eq!(path, events::STATS_PATH);
            check_allowed(path);
            checked(queue, start, Ok(summary(ctx, mark)))
        };
        let read = |queue: &mut ReadQueue, call: Call, rule, plays: &[events::plays::Play], mark| {
            let (path, body, _) = call.post().unwrap();
            assert_eq!(path, lookback::PATH);
            check_allowed(path);
            let query = account::read::<lookback::Request>(body.bytes()).unwrap().query;
            assert_eq!(query.rule, rule);
            let answer = lookback::tally(plays, query, Some(t0), 0, None);
            checked(queue, call, Ok(done(ctx, mark, answer)))
        };
        let line = |queue: &ReadQueue, out: &Effects, expected| {
            let Some((status, Some(Data::Stats(data)))) = queue.view(out.show.unwrap()) else { panic!("missing figures") };
            assert_eq!(status, expected);
            let page = crate::pages::stats_page(stats::ALL, None, "", Some(crate::pages::StatsInput { data, calendar: None }), &[]);
            assert_eq!(page.stats.len(), 6);
            page.stats_first_title
        };
        use lookback::CountRule::{AllStarts, Heard30s};
        let mut queue = ReadQueue::default();
        let start = queue.select(1, key).prepare.unwrap();
        let all = ask(&mut queue, start, 5).prepare.unwrap();
        let busy = checked(&mut queue, all, Ok(busy_reply(Wait::new(1))));
        assert!(busy.failure.is_none());
        let wait = busy.wait.unwrap();
        assert_eq!(wait.due_ms, 1_000);
        let retry = queue.timer(wait.token, key, wait.due_ms).prepare.unwrap();
        let partial = read(&mut queue, retry, AllStarts, &real_plays, 5);
        assert!(line(&queue, &partial, Status::Partial).is_empty());
        let ready = read(&mut queue, partial.prepare.unwrap(), Heard30s, &real_plays, 5);
        assert_eq!(line(&queue, &ready, Status::Ready), "Lantern");

        // A chip supersedes a real armed core wait. A late wake cannot ask.
        let start = queue.select(2, key).prepare.unwrap();
        let all = ask(&mut queue, start, 5).prepare.unwrap();
        let wait = checked(&mut queue, all, Ok(busy_reply(None))).wait.unwrap();
        let new = queue.select(3, key);
        assert_eq!(new.cancel_timer, Some(wait.token));
        assert!(queue.timer(wait.token, key, wait.due_ms).prepare.is_none());

        // Two busy results on all_starts log once and fall back. At the same
        // mark both fallback and a subsequently failed first song must retry.
        let all = ask(&mut queue, new.prepare.unwrap(), 5).prepare.unwrap();
        let wait = checked(&mut queue, all, Ok(busy_reply(None))).wait.unwrap();
        let retry = queue.timer(wait.token, key, wait.due_ms).prepare.unwrap();
        let failed = checked(&mut queue, retry, Ok(busy_reply(None)));
        assert_eq!(failed.failure, Some((AllStarts, "busy (status 429)".to_owned())));
        let overview = failed.prepare.unwrap();
        assert_eq!(overview.post().unwrap().0, stats::PATH);
        check_allowed(stats::PATH);
        let fallback = checked(&mut queue, overview, Ok(done(ctx, 5, stats::Overview { starts: 1, ..Default::default() })));
        assert!(matches!(queue.view(fallback.show.unwrap()), Some((Status::RetryNextTick, Some(Data::Stats(lookback::StatsData::Overview(_)))))));
        for (mark, fails, before, after) in [(5, true, "", ""), (5, false, "", "Lantern"),
                (6, true, "Lantern", "Lantern"), (7, false, "Lantern", "")] {
            let start = queue.refresh(3, false).prepare.unwrap();
            let all = ask(&mut queue, start, mark).prepare.unwrap();
            let plays = if mark == 7 { &short_only_plays } else { &real_plays };
            let partial = read(&mut queue, all, AllStarts, plays, mark);
            assert_eq!(line(&queue, &partial, Status::Partial), before);
            let heard = partial.prepare.unwrap();
            let result = if fails && mark == 5 {
                let wait = checked(&mut queue, heard, Ok(busy_reply(None))).wait.unwrap();
                let retry = queue.timer(wait.token, key, wait.due_ms).prepare.unwrap();
                checked(&mut queue, retry, Ok(busy_reply(None)))
            } else if fails {
                checked(&mut queue, heard, Err(TransportError::Unreachable))
            } else {
                read(&mut queue, heard, Heard30s, plays, mark)
            };
            assert_eq!(line(&queue, &result, if fails { Status::RetryNextTick } else { Status::Ready }), after);
            if !fails {
                let start = queue.refresh(3, false).prepare.unwrap();
                assert!(ask(&mut queue, start, mark).prepare.is_none(), "successful presence or absence at the same mark");
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod queue_probe;
