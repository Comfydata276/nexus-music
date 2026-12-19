//! The sidebar listening overview and the recording and deletion dialogs.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use nexus_core::nexus::account::{self, NotAllowed, Password, Reply, Stamp};
use nexus_core::nexus::events::{self, HistoryDeleteError, HistoryDeletion, StatsPage, StatsRequest, lookback, stats};
use nexus_core::nexus::requests::{TransportError, TransportReply};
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

/// Shared atomic generation for the active stats read: bumped whenever a newer chip/period
/// supersedes an older read or the person leaves the page, so abandoned workers stop before
/// their next call or busy-retry sleep and never paint stale figures.
static ACTIVE_READ_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, PartialEq, Eq)]
struct ReadKey {
    context: Context,
    period: usize,
    span: stats::Span,
    lookback_query: Option<lookback::Query>,
    today: Option<lookback::LocalDate>,
}

struct Read {
    key: ReadKey,
    month: Option<String>,
    data: Option<lookback::StatsData>,
    tracker: lookback::StatsReadTracker,
    status: &'static str,
    in_flight: Option<u64>,
    again: bool,
}

impl Read {
    fn new(key: ReadKey) -> Self {
        Self {
            key,
            month: None,
            data: None,
            tracker: lookback::StatsReadTracker::default(),
            status: stats::CHECKING,
            in_flight: None,
            again: false,
        }
    }

    #[cfg(test)]
    fn received(&mut self, result: Result<Option<lookback::StatsData>, &'static str>) -> bool {
        self.received_with(result, false)
    }

    fn received_with(
        &mut self,
        result: Result<Option<lookback::StatsData>, &'static str>,
        preserve_first_heard: bool,
    ) -> bool {
        match result {
            Ok(Some(data)) => {
                self.data = Some(lookback::StatsData::merge_refresh(
                    self.data.as_ref(),
                    data,
                    preserve_first_heard,
                ));
                self.status = "";
            }
            Err(status) => self.status = status,
            Ok(None) => return false,
        }
        true
    }

    fn input(&self) -> Option<crate::pages::StatsInput<'_>> {
        let data = self.data.as_ref()?;
        let calendar = self.key.lookback_query.zip(self.key.today).map(|(query, today)| {
            events::habits::Calendar { query, today, month: self.month.as_deref() }
        });
        Some(crate::pages::StatsInput { data, calendar })
    }

    // A presentation choice on the cached answer, independent of the worker and change mark.
    fn browse_month(&mut self, token: String) -> Vec<events::habits::HabitChart> {
        self.month = Some(token);
        let Some(input) = self.input() else { return Vec::new() };
        events::habits::project(self.key.period, input.data, input.calendar).0
    }

    fn render(&self, ctl: &Rc<Controller>, scroll: f32) {
        let figures = self.data.as_ref();
        ctl.render_stats(self.key.period, scroll, figures.and_then(lookback::StatsData::first_ms), self.status, self.input());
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
    window.global::<ui::View>().on_stats_month(|token| {
        with(|ctl| {
            let Some(Route::Stats(period)) = ctl.current_route() else { return };
            if HELD.get() { return; }
            let current = calls::current();
            let charts = READ.with_borrow_mut(|read| {
                let read = read.as_mut().filter(|r| r.key.period == period && read_is_current(r.key, current))?;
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

// A worker may have already posted a paint before a different chip or day won.
#[derive(Debug, PartialEq, Eq)]
enum ReplyTarget {
    Apply,
    Superseded,
    Restart,
}

fn reply_target(
    slot: &mut Option<Read>,
    key: ReadKey,
    id: u64,
    current: Option<Context>,
    today: Option<lookback::LocalDate>,
) -> ReplyTarget {
    if !slot.as_ref().is_some_and(|read| read.key == key && read.in_flight == Some(id)) {
        return ReplyTarget::Superseded;
    }
    if !read_is_current(key, current) || key.today != today {
        *slot = None;
        return ReplyTarget::Restart;
    }
    ReplyTarget::Apply
}

// Called on the window thread for both the early figures and the completion.
// A request can span midnight even if the 20-second timer has not fired yet.
fn may_apply_reply(ctl: &Rc<Controller>, key: ReadKey, id: u64) -> bool {
    let current = calls::current();
    let today = key.today.and_then(|_| lookback::LocalDate::new(crate::local_time::now().date_naive()));
    match READ.with_borrow_mut(|slot| reply_target(slot, key, id, current, today)) {
        ReplyTarget::Apply => true,
        ReplyTarget::Superseded => false,
        ReplyTarget::Restart => {
            if ctl.current_route() == Some(Route::Stats(key.period)) {
                show(ctl, key.period, ctl.ui.global::<ui::View>().get_scroll_y(), false);
            }
            false
        }
    }
}

fn lookback_supported() -> bool {
    #[cfg(test)]
    if let Some(supported) = tests::TEST_LOOKBACK_SUPPORTED.get() {
        return supported;
    }
    crate::nexus::stats_lookback_supported()
}

fn key(context: Context, period: usize) -> ReadKey {
    key_at(context, period, crate::local_time::now())
}

fn key_at<T: chrono::TimeZone>(context: Context, period: usize, now: chrono::DateTime<T>) -> ReadKey {
    let lookback_query = lookback_supported()
        .then(|| lookback::query_for_period(period, &now, lookback::CountRule::AllStarts));
    let today = lookback_query.and_then(|_| lookback::LocalDate::new(now.date_naive()));
    ReadKey { context, period, span: stats::span(period, &now), lookback_query, today }
}

pub(crate) fn session_changed() {
    post(|ctl| {
        let current = calls::current();
        READ.with_borrow_mut(|read| {
            if read.as_ref().is_some_and(|read| !read_is_current(read.key, current)) {
                ACTIVE_READ_ID.fetch_add(1, Ordering::SeqCst);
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
        let candidate = online().filter(|_| crate::nexus::stats_overview_supported() && !HELD.get())
            .map(|now| key(now, period));
        if let Some(key) = candidate
            && READ.with_borrow(|read| read.as_ref().is_some_and(|read| read.key == key && read.data.is_some()))
        {
            start(key, after_upload);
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
    ACTIVE_READ_ID.fetch_add(1, Ordering::SeqCst);
    READ.with_borrow_mut(|read| {
        if let Some(read) = read.as_mut() {
            read.tracker.reset_for_new_key();
            read.in_flight = None;
            read.again = false;
        }
    });
}

fn start(key: ReadKey, after_upload: bool) {
    let Some((read_id, mut tracker)) = READ.with_borrow_mut(|read| {
        if read.as_ref().is_none_or(|state| state.key != key) {
            // Supersede any older chip/period read immediately so its worker stops.
            ACTIVE_READ_ID.fetch_add(1, Ordering::SeqCst);
            *read = Some(Read::new(key));
        }
        let state = read.as_mut()?;
        if state.in_flight.is_some() {
            state.again |= after_upload;
            return None;
        }
        let id = ACTIVE_READ_ID.fetch_add(1, Ordering::SeqCst) + 1;
        state.tracker.begin();
        state.in_flight = Some(id);
        Some((id, state.tracker.clone()))
    }) else { return };
    std::thread::spawn(move || {
        let is_current = || ACTIVE_READ_ID.load(Ordering::SeqCst) == read_id;
        let result = fetch_with(
            key,
            &mut tracker,
            is_current,
            |ctx, path, body| calls::post(ctx, path, body),
            |partial_data| {
                if ACTIVE_READ_ID.load(Ordering::SeqCst) != read_id {
                    return;
                }
                post(move |ctl| {
                    if ACTIVE_READ_ID.load(Ordering::SeqCst) != read_id {
                        return;
                    }
                    if !may_apply_reply(ctl, key, read_id) {
                        return;
                    }
                    let visible = ctl.current_route() == Some(Route::Stats(key.period));
                    let scroll = ctl.ui.global::<ui::View>().get_scroll_y();
                    READ.with_borrow_mut(|read| {
                        let Some(read) = read.as_mut() else { return };
                        if read.received_with(Ok(Some(partial_data)), true) && visible {
                            read.render(ctl, scroll);
                        }
                    });
                });
            },
            |wait_ms| {
                let deadline = Instant::now() + Duration::from_millis(wait_ms);
                while Instant::now() < deadline {
                    if ACTIVE_READ_ID.load(Ordering::SeqCst) != read_id {
                        return false;
                    }
                    let rem = deadline.saturating_duration_since(Instant::now());
                    std::thread::sleep(rem.min(Duration::from_millis(50)));
                }
                ACTIVE_READ_ID.load(Ordering::SeqCst) == read_id
            },
            log_lookback_failure,
        );
        post(move |ctl| {
            if !may_apply_reply(ctl, key, read_id) {
                return;
            }
            let visible = ctl.current_route() == Some(Route::Stats(key.period));
            let scroll = ctl.ui.global::<ui::View>().get_scroll_y();
            let again = READ.with_borrow_mut(|read| {
                let Some(read) = read.as_mut() else { return false };
                read.tracker = tracker;
                let (data, preserve_first_heard) = match result {
                    Ok(Some((data, first_heard_failed))) => (Ok(Some(data)), first_heard_failed),
                    Ok(None) => (Ok(None), false),
                    Err(status) => (Err(status), false),
                };
                if read.received_with(data, preserve_first_heard) && visible {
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

fn fetch_with<P, Pub, Wait, Log>(
    key: ReadKey,
    tracker: &mut lookback::StatsReadTracker,
    is_current: impl Fn() -> bool,
    mut post_call: P,
    mut on_intermediate: Pub,
    mut wait_ms: Wait,
    mut on_failure: Log,
) -> Result<Option<(lookback::StatsData, bool)>, &'static str>
where
    P: FnMut(Context, &str, &[u8]) -> Result<TransportReply, TransportError>,
    Pub: FnMut(lookback::StatsData),
    Wait: FnMut(u64) -> bool,
    Log: FnMut(lookback::CountRule, &str),
{
    if !is_current() {
        return Ok(None);
    }
    let context = key.context;
    let (stamp, _) = read_stats_with(context, &mut post_call).map_err(|_| stats::UNREACHABLE)?;
    check_stats_life(context, stamp.life)?;
    // Fence attempts at the revision seen before the read, including when the call fails;
    // core's tracker retries on the next tick after a fallback or failed first-song call
    // even if `stamp.change` did not move.
    if !tracker.should_fetch(stamp.change) {
        return Ok(None);
    }
    let (mut machine, mut step) = lookback::FetchMachine::start(key.lookback_query);
    loop {
        if !is_current() {
            return Ok(None);
        }
        let (reply, failure_log) = match step {
            lookback::FetchStep::AskOverview => (fetch_overview_with(context, key.span, &mut post_call), None),
            lookback::FetchStep::AskLookback(query) => {
                let (reply, reason) = fetch_lookback_with(context, query, &mut post_call);
                (reply, reason.map(|why| (query.rule, why)))
            }
            lookback::FetchStep::WaitThenAskLookback { wait_ms: delay, query } => {
                if !wait_ms(delay) || !is_current() {
                    return Ok(None);
                }
                let (reply, reason) = fetch_lookback_with(context, query, &mut post_call);
                (reply, reason.map(|why| (query.rule, why)))
            }
        };
        if !is_current() {
            return Ok(None);
        }
        let decision = machine.advance(reply);
        if !matches!(decision, lookback::FetchDecision::Next(lookback::FetchStep::WaitThenAskLookback { .. })) {
            if let Some((rule, reason)) = failure_log {
                on_failure(rule, &reason);
            }
        }
        match decision {
            lookback::FetchDecision::Next(next) => step = next,
            lookback::FetchDecision::PublishAndNext { data, next } => {
                on_intermediate(data);
                step = next;
            }
            lookback::FetchDecision::Done { result, first_heard_failed } => {
                tracker.note_finished(key.lookback_query.is_some(), &result, first_heard_failed);
                return result.map(|data| Some((data, first_heard_failed)));
            }
        }
    }
}

fn fetch_overview_with(
    context: Context,
    span: stats::Span,
    post_call: &mut impl FnMut(Context, &str, &[u8]) -> Result<TransportReply, TransportError>,
) -> lookback::FetchReply {
    let Ok(ask) = account::encode(&stats::Request { head: context.head(), span }) else {
        return lookback::FetchReply::Unavailable;
    };
    let reply = post_call(context, stats::PATH, ask.bytes());
    let raw = reply.as_ref().map(|answer| (answer.status, answer.body.as_slice())).map_err(|error| *error);
    lookback::classify_overview_reply(raw, |receipt| context.scope().accepts_receipt(receipt))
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
    static GATE: std::sync::LazyLock<std::sync::Mutex<lookback::LookbackLogGate>> =
        std::sync::LazyLock::new(|| std::sync::Mutex::new(lookback::LookbackLogGate::default()));
    let path = crate::config::Paths::new().crash_log.with_file_name("stats-lookback.log");
    let mut gate = GATE.lock().unwrap_or_else(|e| e.into_inner());
    write_lookback_log_line(&path, &mut gate, rule, reason);
}

fn fetch_lookback_with(
    context: Context,
    query: lookback::Query,
    post_call: &mut impl FnMut(Context, &str, &[u8]) -> Result<TransportReply, TransportError>,
) -> (lookback::FetchReply, Option<String>) {
    let Ok(ask) = lookback::write_request(context.head(), query) else {
        return (lookback::FetchReply::Unavailable, Some("request encode".to_owned()));
    };
    let reply = post_call(context, lookback::PATH, ask.bytes());
    let raw = reply.as_ref().map(|answer| (answer.status, answer.body.as_slice())).map_err(|error| *error);
    lookback::classify_lookback_reply(raw, |receipt| context.scope().accepts_receipt(receipt))
}

fn check_stats_life(context: Context, life: u64) -> Result<(), &'static str> {
    if life != context.life {
        return Err(stats::UNAVAILABLE);
    }
    Ok(())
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
mod tests {
    use super::*;
    use nexus_core::nexus::proto::BackendId;

    thread_local! {
        pub(super) static TEST_LOOKBACK_SUPPORTED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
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
        let old_key = key(prior, 0);
        assert!(!read_is_current(old_key, Some(now)));
        assert_eq!(check_stats_life(prior, now.life), Err(stats::UNAVAILABLE));

        let mut fresh = Read::new(key(now, 0));
        assert_eq!(fresh.status, stats::CHECKING);
        assert_eq!(check_stats_life(now, now.life), Ok(()));
        fresh.received(Ok(Some(lookback::StatsData::Overview(stats::Overview::default()))));
        assert_eq!(fresh.status, "");
        let page = crate::pages::stats_page(0, None, fresh.status, fresh.input(), &[]);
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
        let page = crate::pages::stats_page(0, None, read.status, read.input(), &[]);
        assert_eq!(page.notice, stats::UNAVAILABLE);
        assert_eq!(page.stats, expected);
    }

    #[test]
    fn a_visible_page_attempts_each_overview_revision_at_most_once() {
        let mut read = Read::new(key(context(), 0));
        assert!(read.tracker.should_fetch(9));
        read.received(Err(stats::UNAVAILABLE));
        assert!(!read.tracker.should_fetch(8));
        assert!(!read.tracker.should_fetch(9));
        assert!(read.tracker.should_fetch(10));
        read.received(Ok(Some(lookback::StatsData::Overview(stats::Overview::default()))));
        assert!(!read.tracker.should_fetch(10));
        assert!(read.tracker.should_fetch(42));
    }

    #[test]
    fn an_overview_is_fenced_by_account_session_backend_restore_and_life() {
        let session = context();
        let key = ReadKey {
            context: session,
            period: 0,
            span: stats::span(0, &crate::local_time::now()),
            lookback_query: None,
            today: None,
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
        use nexus_core::nexus::account::{Receipt, Refusal, Session, StampTag, Wait};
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
        let make_receipt = |change| Receipt {
            stamp: Stamp {
                backend: ctx.backend,
                account: ctx.account,
                restore: ctx.restore,
                life: ctx.life,
                change,
                tag: StampTag::from_bytes([1; 32]),
            },
            music_login_count: 1,
        };
        let stats_body = |change| {
            let page = StatsPage {
                starts: 4,
                recent: Vec::new(),
                next: None,
                account_revision: None,
            };
            account::encode(&Reply::Done { result: page, receipt: make_receipt(change) })
                .unwrap()
                .bytes()
                .to_vec()
        };

        // Build real plays at a fixed UTC instant and query All time via the real `key(ctx, stats::ALL)`
        // so the test can never straddle midnight at any local time of day (e.g. 00:00–00:02).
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

        let lb_body_from_request = |plays: &[events::plays::Play], req_bytes: &[u8], change: u64| {
            let decoded: lookback::Request = account::read(req_bytes).expect("valid lookback request");
            let answer = lookback::tally(plays, decoded.query, Some(t0), 0, None);
            (
                decoded.query,
                account::encode(&Reply::Done { result: answer, receipt: make_receipt(change) })
                    .unwrap()
                    .bytes()
                    .to_vec(),
            )
        };
        let busy_reply = |wait: Option<Wait>| {
            let reply = Reply::<lookback::Lookback>::Refused(Refusal::Busy {
                retry_after_seconds: wait,
            });
            TransportReply {
                status: reply.status(),
                body: account::encode(&reply).unwrap().bytes().to_vec(),
            }
        };
        let ov_body = |change| {
            account::encode(&Reply::Done {
                result: stats::Overview { starts: 1, ..Default::default() },
                receipt: make_receipt(change),
            })
            .unwrap()
            .bytes()
            .to_vec()
        };

        // 0. Capability selection from real Hello drives real `key(ctx, ...)`.
        let legacy_hello = Hello::new(
            Version { major: 0, minor: 2, patch: 0 },
            ctx.backend,
            SPEAKS,
            &[proto::HAS_ACCOUNTS, stats::CAPABILITY],
        )
        .unwrap();
        TEST_LOOKBACK_SUPPORTED.set(Some(legacy_hello.does(lookback::CAPABILITY)));
        let legacy_key = key(ctx, stats::ALL);
        assert_eq!(legacy_key.today, None);
        assert!(legacy_key.lookback_query.is_none(), "legacy Hello must leave lookback_query None");

        let modern_hello = Hello::new(
            Version { major: 0, minor: 2, patch: 0 },
            ctx.backend,
            SPEAKS,
            &[proto::HAS_ACCOUNTS, stats::CAPABILITY, lookback::CAPABILITY],
        )
        .unwrap();
        TEST_LOOKBACK_SUPPORTED.set(Some(modern_hello.does(lookback::CAPABILITY)));
        let today_key = key(ctx, 0);
        let live_key = key(ctx, stats::ALL);
        TEST_LOOKBACK_SUPPORTED.set(None);
        let today_q = today_key.lookback_query.expect("modern Hello must populate Today lookback_query via key()");
        assert_eq!(today_key.today, today_q.through_date);
        assert!(live_key.today.is_some());
        assert_eq!(today_q.from_date, today_q.through_date);
        assert!(today_q.from_date.is_some());
        let all_q = live_key.lookback_query.expect("modern Hello must populate All time lookback_query via key()");
        assert_eq!((all_q.from_date, all_q.through_date), (None, None));

        // 1. Busy once on all_starts -> waits once, retries, publishes 6 figures immediately,
        //    fetches heard_30s (decoding every outgoing request and checking allow-list),
        //    and does NOT log the retried busy as a failure.
        let mut tracker = lookback::StatsReadTracker::default();
        let mut paths = Vec::new();
        let mut rules = Vec::new();
        let mut waits = Vec::new();
        let mut intermediates = Vec::new();
        let mut failures = Vec::new();
        let mut lb_calls = 0usize;
        let out = fetch_with(
            live_key,
            &mut tracker,
            || true,
            |_, path, body| {
                check_allowed(path);
                paths.push(path.to_owned());
                if path == events::STATS_PATH {
                    Ok(TransportReply { status: 200, body: stats_body(5) })
                } else if path == lookback::PATH {
                    let decoded: lookback::Request = account::read(body).expect("valid lookback request");
                    rules.push(decoded.query.rule);
                    lb_calls += 1;
                    match lb_calls {
                        1 => Ok(busy_reply(Wait::new(1))),
                        _ => {
                            let (_, bytes) = lb_body_from_request(&real_plays, body, 5);
                            Ok(TransportReply { status: 200, body: bytes })
                        }
                    }
                } else {
                    panic!("unexpected path {path}");
                }
            },
            |data| intermediates.push(data),
            |ms| {
                waits.push(ms);
                true
            },
            |rule, reason| failures.push((rule, reason.to_owned())),
        );
        assert_eq!(paths, vec![events::STATS_PATH, lookback::PATH, lookback::PATH, lookback::PATH]);
        assert_eq!(
            rules,
            vec![lookback::CountRule::AllStarts, lookback::CountRule::AllStarts, lookback::CountRule::Heard30s]
        );
        assert_eq!(waits, vec![1_000]);
        assert_eq!(intermediates.len(), 1, "6 figures published before heard_30s finishes");
        assert!(failures.is_empty(), "a retried busy that succeeds must not be logged as a failure");
        assert!(matches!(
            out,
            Ok(Some((lookback::StatsData::Lookback { first_heard: Some(ref f), .. }, false))) if f.title == "Lantern"
        ));

        // 2. Real generation superseding during busy wait (gen1 superseded by gen2) -> NO retry call leaves.
        let active_gen = std::cell::Cell::new(0u64);
        let mut gen_tracker = lookback::StatsReadTracker::default();
        let gen1 = gen_tracker.begin();
        active_gen.set(gen1);
        let mut paths2 = Vec::new();
        let mut failures2 = Vec::new();
        let out2 = fetch_with(
            live_key,
            &mut gen_tracker,
            || active_gen.get() == gen1,
            |_, path, _| {
                check_allowed(path);
                paths2.push(path.to_owned());
                if path == events::STATS_PATH {
                    Ok(TransportReply { status: 200, body: stats_body(5) })
                } else {
                    Ok(busy_reply(None))
                }
            },
            |_| {},
            |_| {
                // Newer chip supersedes gen1 mid-wait!
                active_gen.set(gen1 + 1);
                active_gen.get() == gen1
            },
            |rule, reason| failures2.push((rule, reason.to_owned())),
        );
        assert_eq!(paths2, vec![events::STATS_PATH, lookback::PATH]);
        assert!(failures2.is_empty());
        assert!(matches!(out2, Ok(None)));

        // 3. Busy twice on all_starts -> logs once, falls back to overview, retries next tick at same change=5.
        let mut tracker3 = lookback::StatsReadTracker::default();
        let mut paths3 = Vec::new();
        let mut failures3 = Vec::new();
        let out3 = fetch_with(
            live_key,
            &mut tracker3,
            || true,
            |_, path, _| {
                check_allowed(path);
                paths3.push(path.to_owned());
                if path == events::STATS_PATH {
                    Ok(TransportReply { status: 200, body: stats_body(5) })
                } else if path == lookback::PATH {
                    Ok(busy_reply(None))
                } else {
                    Ok(TransportReply { status: 200, body: ov_body(5) })
                }
            },
            |_| {},
            |_| true,
            |rule, reason| failures3.push((rule, reason.to_owned())),
        );
        assert_eq!(paths3, vec![events::STATS_PATH, lookback::PATH, lookback::PATH, stats::PATH]);
        assert_eq!(failures3, vec![(lookback::CountRule::AllStarts, "busy (status 429)".to_owned())]);
        assert!(matches!(out3, Ok(Some((lookback::StatsData::Overview(_), false)))));
        assert!(tracker3.should_fetch(5), "after fallback, next 20 s tick must retry even without change advancing");

        // 4. Fix A: heard_30s fails at fixed change=5 -> keeps 6 figures, retries on next tick at SAME change=5,
        //    recovers "Lantern", preserves "Lantern" across a later failed refresh, and does NOT retry true empty.
        let mut read = Read::new(live_key);
        let mut call_num = 0usize;
        let mut t_a = read.tracker.clone();
        let first_pass = fetch_with(
            live_key,
            &mut t_a,
            || true,
            |_, path, body| {
                if path == events::STATS_PATH {
                    Ok(TransportReply { status: 200, body: stats_body(5) })
                } else {
                    call_num += 1;
                    if call_num == 1 {
                        let (_, bytes) = lb_body_from_request(&real_plays, body, 5);
                        Ok(TransportReply { status: 200, body: bytes })
                    } else {
                        Ok(busy_reply(None)) // heard_30s fails twice
                    }
                }
            },
            |partial| { read.received_with(Ok(Some(partial)), true); },
            |_| true,
            |_, _| {},
        );
        read.tracker = t_a;
        let Ok(Some((data, failed))) = first_pass else { panic!("expected 6-figure lookback with failed heard_30s") };
        assert!(failed, "failed heard_30s must be marked incomplete");
        read.received_with(Ok(Some(data)), failed);
        assert!(matches!(read.data, Some(lookback::StatsData::Lookback { first_heard: None, .. })));

        // Next 20 s tick at the SAME change=5 MUST re-fetch and recover "Lantern"!
        let mut t_b = read.tracker.clone();
        let second_pass = fetch_with(
            live_key,
            &mut t_b,
            || true,
            |_, path, body| {
                if path == events::STATS_PATH {
                    Ok(TransportReply { status: 200, body: stats_body(5) })
                } else {
                    let (_, bytes) = lb_body_from_request(&real_plays, body, 5);
                    Ok(TransportReply { status: 200, body: bytes })
                }
            },
            |partial| { read.received_with(Ok(Some(partial)), true); },
            |_| true,
            |_, _| {},
        );
        read.tracker = t_b;
        let Ok(Some((data, failed))) = second_pass else { panic!("expected recovery at fixed change=5") };
        assert!(!failed);
        read.received_with(Ok(Some(data)), failed);
        assert!(matches!(
            read.data,
            Some(lookback::StatsData::Lookback { first_heard: Some(ref f), .. }) if f.title == "Lantern"
        ));
        assert!(!read.tracker.should_fetch(5), "recovered lookback must not re-fetch at same change=5");

        // Later refresh at change=6 where heard_30s fails: MUST NOT wipe the already-shown "Lantern"!
        let mut c6 = 0usize;
        let mut t_c = read.tracker.clone();
        let refresh_fail = fetch_with(
            live_key,
            &mut t_c,
            || true,
            |_, path, body| {
                if path == events::STATS_PATH {
                    Ok(TransportReply { status: 200, body: stats_body(6) })
                } else {
                    c6 += 1;
                    if c6 == 1 {
                        let (_, bytes) = lb_body_from_request(&real_plays, body, 6);
                        Ok(TransportReply { status: 200, body: bytes })
                    } else {
                        Err(TransportError::Unreachable)
                    }
                }
            },
            |partial| {
                read.received_with(Ok(Some(partial)), true);
                assert!(
                    matches!(read.data, Some(lookback::StatsData::Lookback { first_heard: Some(ref f), .. }) if f.title == "Lantern"),
                    "intermediate 6-figure paint must preserve already-shown first-song line"
                );
            },
            |_| true,
            |_, _| {},
        );
        read.tracker = t_c;
        let Ok(Some((data, failed))) = refresh_fail else { panic!("expected partial lookback on change=6") };
        assert!(failed);
        read.received_with(Ok(Some(data)), failed);
        assert!(
            matches!(read.data, Some(lookback::StatsData::Lookback { first_heard: Some(ref f), .. }) if f.title == "Lantern"),
            "failed heard_30s refresh must keep already-shown first-song line"
        );

        // True empty heard_30s at change=7 (all starts < 30s): clears first_heard and does NOT retry at change=7.
        let mut t_d = read.tracker.clone();
        let true_empty = fetch_with(
            live_key,
            &mut t_d,
            || true,
            |_, path, body| {
                if path == events::STATS_PATH {
                    Ok(TransportReply { status: 200, body: stats_body(7) })
                } else {
                    let (_, bytes) = lb_body_from_request(&short_only_plays, body, 7);
                    Ok(TransportReply { status: 200, body: bytes })
                }
            },
            |partial| { read.received_with(Ok(Some(partial)), true); },
            |_| true,
            |_, _| {},
        );
        read.tracker = t_d;
        let Ok(Some((data, failed))) = true_empty else { panic!("expected true empty lookback at change=7") };
        assert!(!failed, "successful empty heard_30s is not a failure");
        read.received_with(Ok(Some(data)), failed);
        assert!(matches!(read.data, Some(lookback::StatsData::Lookback { first_heard: None, .. })));
        assert!(!read.tracker.should_fetch(7), "true empty heard_30s must not retry at fixed change=7");
    }
}

#[cfg(test)]
pub(crate) mod queue_probe;
