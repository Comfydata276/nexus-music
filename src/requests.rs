//! Who may ask for music, and whether it can be asked for now: Requests are there through the
//! current verified session of a Nexus server that has them on for this account. The calls are
//! in `crate::asks`.

use std::sync::{Arc, Mutex};

use nexus_core::nexus::asks::Refusal;
use nexus_core::nexus::requests as wire;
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

static SELECTED: Mutex<(Option<Selection>, u64)> = Mutex::new((None, 0));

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

/// An account that may ask for music, on a server that has said so. A new number each time
/// that is decided afresh: nothing found or asked for under one number is used under another.
#[derive(Debug, Clone, Copy)]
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
    state.0.filter(|choice| usable(choice, session))
}

fn usable(choice: &Selection, session: Option<Context>) -> bool {
    session.is_some_and(|session| !session.offline && session.verified && choice.session.same_session(session))
}

pub(crate) fn current() -> Option<Connection> {
    #[cfg(test)]
    if let Some(connection) = crate::asks::scene::connection() { return Some(connection); }
    selected().filter(|choice| choice.route == Some(Route::On)).map(|choice| Connection { context: choice.session, number: choice.number })
}

/// The connection to look a pasted link up by, and the words to look with. None: these words
/// are no link, or nobody here can ask.
pub(crate) fn link(query: &str) -> Option<(Connection, Result<nexus_core::nexus::asks::Words, nexus_core::nexus::asks::Refusal>)> {
    current().zip(nexus_core::nexus::asks::link(query))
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
    if !state.0.as_ref().is_some_and(|choice| choice.session.same_session(context)) { return; }
    state.1 = state.1.wrapping_add(1);
    state.0 = Some(Selection { session: context, route: Some(Route::Off), unreachable: false, number: state.1 });
    drop(state);
    crate::controller::post(|controller| controller.requests_source_changed(true));
}

/// Check at account changes, when opening Requests, and at the ordinary refresh interval.
/// A newer probe or a definitive refusal fences an older answer.
pub(crate) fn refresh() {
    let Some(session) = calls::current().filter(|session| !session.offline && session.verified) else {
        if let Ok(mut state) = SELECTED.lock() {
            state.1 = state.1.wrapping_add(1);
            if state.0.take().is_some() {
                crate::controller::post(|controller| controller.requests_source_changed(true));
            }
        }
        return;
    };
    if !crate::controller::with(|controller| controller.requests_window_visible()).unwrap_or(false) { return; }
    let now = std::time::Instant::now();
    let Ok(mut out) = PROBE_OUT.lock() else { return };
    let has_selection = SELECTED.lock().ok().is_some_and(|state| state.0.as_ref().is_some_and(|choice| choice.session.same_session(session)));
    if has_selection && !may_probe(*out, session, now) {
        // A probe of this session is still out: its answer (or its time limit) is awaited (M2).
        return;
    }
    *out = Some((session, now));
    drop(out);
    let probe = {
        let Ok(mut state) = SELECTED.lock() else { return };
        state.1 = state.1.wrapping_add(1);
        if !state.0.as_ref().is_some_and(|choice| choice.session.same_session(session)) {
            state.0 = Some(Selection { session, route: None, unreachable: false, number: state.1 });
            crate::controller::post(|controller| controller.requests_source_changed(true));
        }
        state.1
    };
    std::thread::spawn(move || {
        let route = Route::of(Client::new(session).status());
        if let Ok(mut out) = PROBE_OUT.lock()
            && out.is_some_and(|(owner, began)| owner.same_session(session) && began == now)
        {
            *out = None;
        }
        if !calls::active(session) { return; }
        let Ok(mut state) = SELECTED.lock() else { return };
        if state.1 != probe { return; }
        let Some(choice) = state.0.as_mut() else { return };
        let unreachable = route == Route::Unavailable;
        let route = route.checked(choice.route);
        let changed = choice.route != Some(route);
        choice.unreachable = unreachable;
        if changed {
            choice.route = Some(route);
            choice.number = probe;
        }
        drop(state);
        crate::controller::post(move |controller| controller.requests_source_changed(changed));
    });
}

/// A verified session's Requests status is not yet answered as available or switched off: no
/// selection for it at all (a hidden window makes none until it is shown), one still being
/// asked, or one whose last answer was "can't be reached". The page and its entry stay while it
/// is, for an account that had Requests (C34, the review's MUST 1 and the lead's M2).
pub(crate) fn probing() -> bool {
    let session = calls::current();
    let state = SELECTED.lock().ok();
    still_asking(session, state.as_ref().and_then(|state| state.0.as_ref()))
}

fn still_asking(session: Option<Context>, selection: Option<&Selection>) -> bool {
    let Some(session) = session.filter(|session| session.verified && !session.offline) else { return false };
    selection.filter(|choice| choice.session.same_session(session))
        .is_none_or(|choice| matches!(choice.route, None | Some(Route::Unavailable)))
}

pub(crate) fn unreachable(context: Context) -> bool {
    selected().is_some_and(|choice| choice.session.same_session(context) && choice.unreachable)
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
}
