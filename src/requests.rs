//! Who may ask for music, and whether it can be asked for now: Requests are there through the
//! current verified session of a Nexus server that has them on for this account. The calls are
//! in `crate::asks`.

use std::sync::{Arc, Mutex};

use nexus_core::nexus::asks::{Refusal, look_again_ms};
use nexus_core::nexus::asks::access as wire;
pub(crate) use wire::{APP_DISABLED, APP_REVOKED};

use crate::app_nexus_calls::{self as calls, Context};
use nexus_core::nexus::asks::Trouble;

use crate::asks::Client;

/// What the server says of this account's right to ask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    On,
    Off,
    /// No answer: nothing is known of it.
    Unavailable,
}

impl Route {
    /// (A server that can't reach Aurral just now still takes requests, and passes them on.)
    fn of(status: Result<(bool, bool), Trouble>) -> Self {
        match status {
            Ok((true, _)) => Self::On,
            Ok((false, _)) | Err(Trouble::Refused { reason: Refusal::SwitchedOff | Refusal::NotSetUp }) => Self::Off,
            Err(_) => Self::Unavailable,
        }
    }

    /// A temporary outage leaves the last decision about the account in force.
    fn checked(self, previous: Option<Self>) -> Self {
        if self == Self::Unavailable { previous.unwrap_or(self) } else { self }
    }
}

#[derive(Clone, Copy)]
struct Selection {
    session: Context,
    route: Option<Route>,
    unreachable: bool,
    number: u64,
}

/// The last settled Requests decision (on or off) for an account on a server, kept in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Settled {
    pub backend: nexus_core::nexus::proto::BackendId,
    pub account: nexus_core::nexus::account::AccountId,
    pub on: bool,
}

impl Settled {
    fn of(session: Context, route: Route) -> Option<Self> {
        let on = match route {
            Route::On => true,
            Route::Off => false,
            Route::Unavailable => return None,
        };
        Some(Self { backend: session.backend, account: session.account, on })
    }

    /// Whether this settled decision matches what `settings.requests_account` remembered from the
    /// previous run (no new stored form). When another account previously had Requests on, this
    /// conservatively returns false so nothing from that account can linger.
    pub(crate) fn matches_remembered(self, remembered_account: &str) -> bool {
        let folder = crate::config::person_folder(&self.backend.to_hex(), self.account.get());
        if self.on {
            remembered_account == folder
        } else {
            remembered_account.is_empty()
        }
    }
}

/// What a Requests state change asks the controller to do with cached pages and active state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Change {
    /// No connection or settled decision changed: refresh labels/status only.
    None,
    /// The active connection changed (offline, probing, or returned with the same settled
    /// decision): update `asking` and buttons, keep cached artist pages.
    Redraw,
    /// The settled decision changed (on/off flipped, or another account/server): wipe cached
    /// artist/search/outside/requests pages and reload.
    Wipe,
    /// First settled decision of this run (no prior in-memory `Settled`): wipe only if it differs
    /// from what `settings.requests_account` remembered from the previous run.
    FirstSettled(Settled),
}

fn settle(previous: &mut Option<Settled>, now: Settled) -> Change {
    let change = match *previous {
        Some(prev) if prev == now => Change::Redraw,
        Some(_) => Change::Wipe,
        None => Change::FirstSettled(now),
    };
    *previous = Some(now);
    change
}

struct State {
    choice: Option<Selection>,
    settled: Option<Settled>,
    next: u64,
}

impl State {
    const fn new() -> Self {
        Self { choice: None, settled: None, next: 0 }
    }

    fn offline_or_unverified(&mut self) -> Option<Change> {
        self.next = self.next.wrapping_add(1);
        self.choice.take().map(|_| Change::Redraw)
    }

    fn begin_probe(&mut self, session: Context) -> (u64, Option<Change>) {
        self.next = self.next.wrapping_add(1);
        let notify = if !self.choice.as_ref().is_some_and(|choice| choice.session.same_session(session)) {
            self.choice = Some(Selection { session, route: None, unreachable: false, number: self.next });
            Some(Change::Redraw)
        } else {
            None
        };
        (self.next, notify)
    }

    fn finish_probe(&mut self, session: Context, probe: u64, route: Route) -> Option<Change> {
        if self.next != probe { return None; }
        let choice = self.choice.as_mut()?;
        let unreachable = route == Route::Unavailable;
        let route = route.checked(choice.route);
        let route_changed = choice.route != Some(route);
        choice.unreachable = unreachable;
        if route_changed {
            choice.route = Some(route);
            choice.number = probe;
        }
        let change = match Settled::of(session, route) {
            Some(now) => {
                let settled_change = settle(&mut self.settled, now);
                if route_changed || settled_change != Change::Redraw {
                    settled_change
                } else {
                    Change::None
                }
            }
            None => if route_changed { Change::Redraw } else { Change::None },
        };
        Some(change)
    }

    fn switched_off(&mut self, context: Context) -> bool {
        if !self.choice.as_ref().is_some_and(|choice| choice.session.same_session(context)) { return false; }
        self.next = self.next.wrapping_add(1);
        self.choice = Some(Selection { session: context, route: Some(Route::Off), unreachable: false, number: self.next });
        self.settled = Some(Settled { backend: context.backend, account: context.account, on: false });
        true
    }
}

static SELECTED: Mutex<State> = Mutex::new(State::new());

/// The status probe out now: its session and when it began (C34, M2). A refresh does not start
/// another, and so void it, while it is out; the status call's own time limit (35 s) ends it,
/// and one out longer than [`PROBE_OUT_MAX`] is taken as lost.
static PROBE_OUT: Mutex<Option<(Context, std::time::Instant)>> = Mutex::new(None);
const PROBE_OUT_MAX: std::time::Duration = std::time::Duration::from_secs(60);

/// Whether a refresh may start a status probe for `session` now: none out for it, or the one
/// out has been out longer than [`PROBE_OUT_MAX`].
fn may_probe(out: Option<(Context, std::time::Instant)>, session: Context, now: std::time::Instant) -> bool {
    out.is_none_or(|(owner, began)| !owner.same_session(session) || now.duration_since(began) >= PROBE_OUT_MAX)
}

/// A status check that got no answer is made again by core's rule for a look that came to
/// nothing (`look_again_ms`), not only at the next ordinary interval: a server that is back
/// after a minute was not asked for five.
#[derive(Clone, Copy)]
struct Retry {
    session: Context,
    /// In a row, for this session.
    failures: u32,
    due: Option<std::time::Instant>,
}

thread_local! {
    /// The window's: written and taken on its thread only.
    static RETRY: std::cell::Cell<Option<Retry>> = const { std::cell::Cell::new(None) };
}

impl Retry {
    /// After a check for `session` that ended so. None: it was answered.
    fn after(before: Option<&Self>, session: Context, status: Result<(bool, bool), Trouble>, now: std::time::Instant) -> Option<Self> {
        if Route::of(status) != Route::Unavailable { return None; }
        let failures = before.filter(|before| before.session.same_session(session)).map_or(0, |before| before.failures).saturating_add(1);
        // (Let go of on this side, as the session was being checked: nothing the server said.)
        let why = status.err().filter(|trouble| *trouble != Trouble::Stopped);
        let due = look_again_ms(why, failures).map(|wait| now + std::time::Duration::from_millis(wait));
        Some(Self { session, failures, due })
    }

    /// Whether to check again now, once for each time that is due.
    fn take(&mut self, session: Option<Context>, now: std::time::Instant) -> bool {
        session.is_some_and(|session| session.verified && !session.offline && session.same_session(self.session))
            && self.due.take_if(|due| *due <= now).is_some()
    }
}

/// Called four times a second while the window can be seen.
pub(crate) fn refresh_when_due() {
    let Some(mut retry) = RETRY.get().filter(|retry| retry.due.is_some()) else { return };
    let due = retry.take(calls::current(), std::time::Instant::now());
    RETRY.set(Some(retry));
    if due { refresh(); }
}

/// An account that may ask for music, on a server that has said so. A new number each time
/// that is decided afresh: nothing found or asked for under one number is used under another.
#[derive(Clone, Copy)]
pub(crate) struct Connection {
    pub context: Context,
    pub number: u64,
}

impl Connection {
    /// Whether it is still the one: the answer of a call made under it may be used.
    pub fn still_selected(self) -> bool {
        current().is_some_and(|now| now.number == self.number && now.context.same_session(self.context))
    }
}

/// Whether a search is still wanted (`pages::search_wanted`), asked from its own threads.
pub(crate) type Wanted = Arc<dyn Fn() -> bool + Send + Sync>;

/// Always wanted: for what is not a search.
pub(crate) fn always_wanted() -> Wanted {
    Arc::new(|| true)
}

fn selected() -> Option<Selection> {
    let session = calls::current();
    let state = SELECTED.lock().ok()?;
    state.choice.filter(|choice| usable(choice, session))
}

fn usable(choice: &Selection, session: Option<Context>) -> bool {
    session.is_some_and(|session| !session.offline && session.verified && choice.session.same_session(session))
}

pub(crate) fn current() -> Option<Connection> {
    #[cfg(test)]
    if let Some(connection) = crate::asks::scene::connection() { return Some(connection); }
    selected().filter(|choice| choice.route == Some(Route::On)).map(|choice| Connection { context: choice.session, number: choice.number })
}

pub(crate) fn account_status() -> &'static str {
    match selected() {
        Some(choice) if choice.route == Some(Route::Off) => wire::APP_DISABLED,
        Some(choice) if choice.unreachable => wire::APP_UNAVAILABLE,
        _ => "",
    }
}

pub(crate) fn status_text() -> &'static str {
    status_for(calls::current(), account_status())
}

/// The Requests page's words when it has no connection, from the session and the account's
/// note.
fn status_for(session: Option<Context>, note: &'static str) -> &'static str {
    match (session, note) {
        (Some(session), _) if session.offline => wire::APP_OFFLINE,
        (_, note) if !note.is_empty() => note,
        // Unverified: checking while core's check is out or near, else can't be reached (C34).
        (Some(session), _) if !session.verified && !session.checking => wire::APP_UNAVAILABLE,
        (Some(_), _) => wire::APP_CHECKING,
        (None, _) => wire::APP_SIGN_IN,
    }
}

pub(crate) fn switched_off(context: Context) {
    if !calls::active(context) { return; }
    let Ok(mut state) = SELECTED.lock() else { return };
    if !state.switched_off(context) { return; }
    drop(state);
    crate::controller::post(|controller| controller.requests_changed(Change::Wipe));
}

/// Check at account changes, when opening Requests, and at the ordinary refresh interval.
/// A newer probe or a definitive refusal fences an older answer.
pub(crate) fn refresh() {
    let Some(session) = calls::current().filter(|session| !session.offline && session.verified) else {
        let notify = SELECTED.lock().ok().and_then(|mut state| state.offline_or_unverified());
        if let Some(change) = notify {
            crate::controller::post(move |controller| controller.requests_changed(change));
        }
        return;
    };
    if !crate::controller::with(|controller| controller.requests_window_visible()).unwrap_or(false) { return; }
    let now = std::time::Instant::now();
    let Ok(mut out) = PROBE_OUT.lock() else { return };
    let has_selection = SELECTED.lock().ok().is_some_and(|state| state.choice.as_ref().is_some_and(|choice| choice.session.same_session(session)));
    if has_selection && !may_probe(*out, session, now) {
        // A probe of this session is still out: its answer (or its time limit) is awaited (M2).
        return;
    }
    *out = Some((session, now));
    drop(out);
    let (probe, notify) = {
        let Ok(mut state) = SELECTED.lock() else { return };
        state.begin_probe(session)
    };
    if let Some(change) = notify {
        crate::controller::post(move |controller| controller.requests_changed(change));
    }
    std::thread::spawn(move || {
        let status = Client::new(session).status();
        let route = Route::of(status);
        crate::controller::post(move |_| {
            // (An answer about somebody no longer signed in says nothing of who is.)
            if calls::current().is_some_and(|now| now.same_session(session)) {
                RETRY.set(Retry::after(RETRY.get().as_ref(), session, status, std::time::Instant::now()));
            }
        });
        if let Ok(mut out) = PROBE_OUT.lock()
            && out.is_some_and(|(owner, began)| owner.same_session(session) && began == now)
        {
            *out = None;
        }
        if !calls::active(session) { return; }
        let change = SELECTED.lock().ok().and_then(|mut state| state.finish_probe(session, probe, route));
        if let Some(change) = change {
            crate::controller::post(move |controller| controller.requests_changed(change));
        }
    });
}

/// A verified session's Requests status is not yet answered as available or switched off: no
/// selection for it at all (a hidden window makes none until it is shown), one still being
/// asked, or one whose last answer was "can't be reached". The page and its entry stay while it
/// is, for an account that had Requests (C34, the review's MUST 1 and the lead's M2).
pub(crate) fn probing() -> bool {
    let session = calls::current();
    let state = SELECTED.lock().ok();
    still_asking(session, state.as_ref().and_then(|state| state.choice.as_ref()))
}

fn still_asking(session: Option<Context>, selection: Option<&Selection>) -> bool {
    let Some(session) = session.filter(|session| session.verified && !session.offline) else { return false };
    selection.filter(|choice| choice.session.same_session(session))
        .is_none_or(|choice| matches!(choice.route, None | Some(Route::Unavailable)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_checks_do_not_restore_or_revoke_access() {
        for route in [Route::On, Route::Off] {
            assert_eq!(Route::Unavailable.checked(Some(route)), route);
        }
        assert_eq!(Route::Unavailable.checked(None), Route::Unavailable);
        assert_eq!(Route::Off.checked(Some(Route::On)), Route::Off);
        assert_eq!(Route::On.checked(Some(Route::Off)), Route::On);
    }

    fn session(verified: bool) -> Context {
        use nexus_core::nexus::{account::{AccountId, SessionId}, proto::BackendId};
        Context {
            generation: 3, backend: BackendId::from_bytes([1; 16]), account: AccountId::new(7).unwrap(),
            session: SessionId::new(8).unwrap(), restore: 0, life: 8, offline: false, verified, checking: !verified,
        }
    }

    fn selection(session: Context, route: Option<Route>) -> Selection {
        Selection { session, route, unreachable: route == Some(Route::Unavailable), number: 1 }
    }

    /// C34 (the review's MUST 1, the lead's M1): a verified session's Requests status is not yet
    /// answered while there is no selection for it at all (a hidden window makes none), one is
    /// out, or its answer was "can't be reached"; it is answered by "available" or "switched
    /// off". (Before: only a selection with no route counted, so a minimised window left the
    /// page the moment the session verified.)
    #[test]
    fn a_verified_session_with_no_status_yet_is_still_asking() {
        let now = session(true);
        assert!(still_asking(Some(now), None), "no selection at all: the window was hidden");
        assert!(still_asking(Some(now), Some(&selection(now, None))), "asked, no answer yet");
        assert!(still_asking(Some(now), Some(&selection(now, Some(Route::Unavailable)))), "can't be reached");
        let other = Context { session: nexus_core::nexus::account::SessionId::new(9).unwrap(), ..now };
        assert!(still_asking(Some(now), Some(&selection(other, Some(Route::On)))), "another session's answer");
        assert!(!still_asking(Some(now), Some(&selection(now, Some(Route::On)))), "available: the connection decides");
        assert!(!still_asking(Some(now), Some(&selection(now, Some(Route::Off)))), "switched off");
        assert!(!still_asking(Some(session(false)), None), "unverified: the other half of the rule");
        assert!(!still_asking(Some(Context { offline: true, ..now }), None), "Offline");
        assert!(!still_asking(None, None), "signed out");
    }

    /// C34 (M1), the minimised sequence as far as the app's own rules go: Requests open with the
    /// server down (kept, unverified); the window minimised; the session verifies; `refresh`
    /// returns for the hidden window before making a selection. The page is still kept, so the
    /// person is on Requests when the window is restored and its status is asked.
    #[test]
    fn requests_is_kept_through_verification_while_the_window_is_hidden() {
        let unverified = session(false);
        let mine = crate::config::person_folder(&unverified.backend.to_hex(), 7);
        assert!(crate::controller::requests_kept_for(Some(unverified), still_asking(Some(unverified), None), &mine), "open, unverified");
        let verified = session(true);
        assert!(crate::controller::requests_kept_for(Some(verified), still_asking(Some(verified), None), &mine),
            "verified, hidden: no selection made, still kept");
        let answered = selection(verified, Some(Route::On));
        assert!(!crate::controller::requests_kept_for(Some(verified), still_asking(Some(verified), Some(&answered)), &mine),
            "restored and answered: the connection takes over");
    }

    /// C34 (the lead's M2): a refresh does not start another status probe, and so void the one
    /// out, while it is out; the status call's own limit ends it. One out over a minute is lost.
    #[test]
    fn a_refresh_does_not_void_a_status_probe_still_out() {
        let now = std::time::Instant::now();
        let mine = session(true);
        assert!(may_probe(None, mine, now), "none out");
        assert!(!may_probe(Some((mine, now - std::time::Duration::from_secs(30))), mine, now), "out 30 s: the 30 s refresh waits");
        assert!(may_probe(Some((mine, now - std::time::Duration::from_secs(61))), mine, now), "out over a minute: lost");
        let other = Context { session: nexus_core::nexus::account::SessionId::new(9).unwrap(), ..mine };
        assert!(may_probe(Some((other, now)), mine, now), "another session's");
    }

    /// C34: while the session is unverified the page says it is checking exactly while core's
    /// check is out or near, and that Requests can't be reached once none is.
    #[test]
    fn unverified_the_page_says_checking_only_while_core_checks() {
        use nexus_core::nexus::{account::{AccountId, SessionId}, proto::BackendId};
        let session = Context {
            generation: 3, backend: BackendId::from_bytes([1; 16]), account: AccountId::new(1).unwrap(),
            session: SessionId::new(8).unwrap(), restore: 0, life: 8, offline: false, verified: false, checking: true,
        };
        assert_eq!(status_for(Some(session), ""), wire::APP_CHECKING);
        assert_eq!(status_for(Some(Context { checking: false, ..session }), ""), wire::APP_UNAVAILABLE);
        assert_eq!(status_for(Some(Context { offline: true, ..session }), ""), wire::APP_OFFLINE);
        assert_eq!(status_for(None, ""), wire::APP_SIGN_IN);
    }

    #[test]
    fn signed_out_offline_and_a_replaced_session_cannot_reuse_a_route() {
        use nexus_core::nexus::{account::{AccountId, SessionId}, proto::BackendId};
        let session = Context {
            generation: 3, backend: BackendId::from_bytes([1; 16]), account: AccountId::new(1).unwrap(),
            session: SessionId::new(8).unwrap(),
            restore: 0, life: 8, offline: false, verified: true, checking: false,
        };
        let choice = Selection { session, route: Some(Route::On), unreachable: false, number: 5 };
        assert!(usable(&choice, Some(session)));
        assert!(!usable(&choice, None));
        assert!(!usable(&choice, Some(Context { offline: true, ..session })));
        assert!(!usable(&choice, Some(Context { restore: 1, ..session })));
        assert!(!usable(&choice, Some(Context { session: SessionId::new(9).unwrap(), ..session })));
    }

    /// A1's V17: Offline mode off while the server was away, and the server back 20 s later:
    /// nothing was asked for minutes.
    #[test]
    fn a_status_check_without_an_answer_is_made_again_soon() {
        let secs = std::time::Duration::from_secs;
        let (mine, began) = (session(true), std::time::Instant::now());
        let other = Context { session: nexus_core::nexus::account::SessionId::new(9).unwrap(), ..mine };
        let mut now = began;
        let mut retry: Option<Retry> = None;
        // The first is let go of while the session is checked, and counts like the rest.
        for (trouble, wait) in [(Trouble::Stopped, 5), (Trouble::NoAnswer, 10), (Trouble::Refused { reason: Refusal::Unreachable }, 20), (Trouble::NoAnswer, 40), (Trouble::NoAnswer, 60), (Trouble::NoAnswer, 60)] {
            let mut next = Retry::after(retry.as_ref(), mine, Err(trouble), now).unwrap();
            assert!(!next.take(Some(mine), now + secs(wait - 1)), "{trouble:?}: not before {wait} s");
            now += secs(wait);
            for not in [None, Some(other), Some(Context { offline: true, ..mine }), Some(Context { verified: false, ..mine })] {
                assert!(!next.take(not, now), "nobody to ask for, and it stays due");
            }
            assert!(next.take(Some(mine), now) && !next.take(Some(mine), now + secs(300)), "{trouble:?}: once");
            retry = Some(next);
        }
        assert_eq!(Retry::after(retry.as_ref(), other, Err(Trouble::NoAnswer), now).unwrap().failures, 1, "another session begins at one");
        for answer in [Ok((true, true)), Ok((false, true)), Err(Trouble::Refused { reason: Refusal::SwitchedOff })] {
            assert!(Retry::after(retry.as_ref(), mine, answer, now).is_none(), "answered");
        }
        // A server that doesn't know the question would say the same again.
        assert!(Retry::after(None, mine, Err(Trouble::Refused { reason: Refusal::NotDealtWith }), now).unwrap().due.is_none());
    }

    #[test]
    fn only_an_answer_about_the_account_switches_requests_off() {
        for (on, reachable) in [(true, true), (true, false)] {
            assert_eq!(Route::of(Ok((on, reachable))), Route::On, "written down, and passed on once Aurral answers");
        }
        assert_eq!(Route::of(Ok((false, true))), Route::Off);
        for reason in [Refusal::SwitchedOff, Refusal::NotSetUp] {
            assert_eq!(Route::of(Err(Trouble::Refused { reason })), Route::Off);
        }
        for trouble in [Trouble::Stopped, Trouble::NoAnswer, Trouble::Busy { wait_ms: 1_000 }, Trouble::Refused { reason: Refusal::Unreachable }, Trouble::Refused { reason: Refusal::NotDealtWith }] {
            assert_eq!(Route::of(Err(trouble)), Route::Unavailable);
        }
    }

    /// OL2: going offline (no verified online session) is not a settled Requests change and must
    /// not wipe kept artist pages from disk.
    #[test]
    fn going_offline_does_not_wipe_kept_artist_pages_from_disk() {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                calls::TEST_LYRICS.set(None);
                if let Ok(mut state) = SELECTED.lock() {
                    *state = State::new();
                }
            }
        }
        let _reset = Reset;
        let events = crate::controller::test_loop::take();
        let folder = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("kept-artist-offline-disk")));
        let ctl = crate::controller::Controller::test_window(crate::config::Paths::in_dir(&folder));
        ctl.set_test_client(crate::subsonic::Client::new("http://127.0.0.1:9", "fixture", "fixture"));
        let dir = ctl.pages_dir().unwrap();
        let file = dir.join("artist_acacia_test.json");
        let kept = crate::pages::PageData { label: "Artist".into(), title: "Acacia".into(), about: "From the coast.".into(), ..Default::default() };
        assert!(crate::controller::store_page_within(&file, &kept, None) && file.exists());
        let acc = session(true);
        {
            let mut state = SELECTED.lock().unwrap();
            state.choice = Some(Selection { session: acc, route: Some(Route::On), unreachable: false, number: 1 });
            state.settled = Some(Settled { backend: acc.backend, account: acc.account, on: true });
        }
        calls::TEST_LYRICS.set(Some((Context { offline: true, ..acc }, false)));
        refresh();
        while let Ok(job) = events.jobs.try_recv() { job(); }
        assert!(file.exists(), "going offline must not delete kept artist pages from disk");
        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// OL2: only a change in the settled Requests decision (on/off flipped, or a different account
    /// or server) requests a wipe; offline/unverified spells, probing, and returning with the same
    /// decision redraw buttons without wiping kept artist pages.
    #[test]
    fn settled_decision_wipes_only_when_account_server_or_availability_changes() {
        use nexus_core::nexus::{account::{AccountId, SessionId}, proto::BackendId};
        let acc_a = session(true);
        let acc_a_reconnected = Context { restore: 5, session: SessionId::new(9).unwrap(), ..acc_a };
        let acc_b = Context { account: AccountId::new(99).unwrap(), ..acc_a };
        let other_server = Context { backend: BackendId::from_bytes([2; 16]), ..acc_a };

        // Start of run: probing is Redraw (no wipe), first settled delegates to remembered setting.
        let mut state = State::new();
        let (p1, begin) = state.begin_probe(acc_a);
        assert_eq!(begin, Some(Change::Redraw));
        let expected_on = Settled { backend: acc_a.backend, account: acc_a.account, on: true };
        assert_eq!(state.finish_probe(acc_a, p1, Route::On), Some(Change::FirstSettled(expected_on)));
        let folder_a = crate::config::person_folder(&acc_a.backend.to_hex(), acc_a.account.get());
        assert!(expected_on.matches_remembered(&folder_a));
        assert!(!expected_on.matches_remembered(""));
        let expected_off = Settled { on: false, ..expected_on };
        assert!(expected_off.matches_remembered(""));
        assert!(!expected_off.matches_remembered(&folder_a));

        // Temporary outage while still on the same session: no wipe.
        let (p2, begin) = state.begin_probe(acc_a);
        assert_eq!(begin, None);
        assert_eq!(state.finish_probe(acc_a, p2, Route::Unavailable), Some(Change::None));

        // Offline mode on, then back online under a new session/restore for the same account: no wipe.
        assert_eq!(state.offline_or_unverified(), Some(Change::Redraw));
        let (p3, begin) = state.begin_probe(acc_a_reconnected);
        assert_eq!(begin, Some(Change::Redraw));
        assert_eq!(state.finish_probe(acc_a_reconnected, p3, Route::On), Some(Change::Redraw));

        // Admin switches Requests off: Wipe.
        let (p4, _) = state.begin_probe(acc_a_reconnected);
        assert_eq!(state.finish_probe(acc_a_reconnected, p4, Route::Off), Some(Change::Wipe));

        // Admin switches Requests back on: Wipe.
        let (p5, _) = state.begin_probe(acc_a_reconnected);
        assert_eq!(state.finish_probe(acc_a_reconnected, p5, Route::On), Some(Change::Wipe));

        // Different account settles (even with the same On state): Wipe.
        assert_eq!(state.offline_or_unverified(), Some(Change::Redraw));
        let (p6, begin) = state.begin_probe(acc_b);
        assert_eq!(begin, Some(Change::Redraw));
        assert_eq!(state.finish_probe(acc_b, p6, Route::On), Some(Change::Wipe));

        // Different Nexus server settles: Wipe.
        assert_eq!(state.offline_or_unverified(), Some(Change::Redraw));
        let (p7, _) = state.begin_probe(other_server);
        assert_eq!(state.finish_probe(other_server, p7, Route::On), Some(Change::Wipe));

        // Explicit switched_off refusal updates settled and wipes.
        assert!(state.switched_off(other_server));
        assert_eq!(state.settled, Some(Settled { backend: other_server.backend, account: other_server.account, on: false }));
    }
}
