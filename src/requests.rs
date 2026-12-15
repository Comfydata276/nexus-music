//! Requests are available through the current verified Nexus session.

use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};

use nexus_core::lidarr::{Offers, RequestLidarr};
pub(crate) use nexus_core::nexus::requests as wire;
use wire::{AppRoute, BackendLidarr, LidarrNumber, MusicBrainzId, PendingView, Refusal, RequestError, TransportError};

use crate::app_nexus_calls::{self as calls, Context};

pub(crate) mod batch;
pub(crate) mod fill;
pub(crate) mod queue;
pub(crate) mod upgrade;

static SINGLES: AtomicBool = AtomicBool::new(true);

pub(crate) fn set_singles(on: bool) {
    SINGLES.store(on, Ordering::Relaxed);
}

pub(crate) fn singles() -> bool {
    SINGLES.load(Ordering::Relaxed)
}

#[derive(Clone)]
struct Selection {
    session: Context,
    route: Option<AppRoute>,
    unreachable: bool,
    number: u64,
    offers: Arc<Offers>,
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

#[derive(Clone)]
pub(crate) enum Connection {
    Server { context: Context, client: Arc<BackendLidarr<'static>>, number: u64, offers: Arc<Offers> },
    // The legacy wire-order fixtures exercise the shared page projection.
    #[cfg(test)]
    Fixture(crate::lidarr::Lidarr),
}

impl Connection {
    pub(crate) fn lidarr(&self) -> &dyn RequestLidarr {
        match self {
            Self::Server { client, .. } => client.as_ref(),
            #[cfg(test)]
            Self::Fixture(lidarr) => lidarr,
        }
    }

    /// The same connection with a client of its own for one search, whose waits for the
    /// server's turn end once nobody wants the search.
    pub(crate) fn for_search(&self, wanted: Wanted) -> Connection {
        match self {
            Self::Server { context, number, offers, .. } => Self::Server {
                context: *context, client: Arc::new(backend_pausing(*context, Some(wanted.clone()), search_pause(wanted))), number: *number, offers: offers.clone(),
            },
            #[cfg(test)]
            Self::Fixture(_) => self.clone(),
        }
    }

    /// The last refusal its client was given, other than busy.
    pub(crate) fn last_refusal(&self) -> Option<Refusal> {
        match self {
            Self::Server { client, .. } => client.last_refusal(),
            #[cfg(test)]
            Self::Fixture(_) => None,
        }
    }

    pub(crate) fn offers(&self) -> &Offers {
        match self {
            Self::Server { offers, .. } => offers,
            #[cfg(test)]
            Self::Fixture(_) => crate::lidarr::offers(),
        }
    }

    pub(crate) fn server(&self) -> Option<(Context, &Arc<BackendLidarr<'static>>, u64)> {
        match self {
            Self::Server { context, client, number, .. } => Some((*context, client, *number)),
            #[cfg(test)]
            Self::Fixture(_) => None,
        }
    }

    /// The library identifies arrivals by matching the account's request history.
    pub(crate) fn asked(&self) -> Vec<crate::asked::Asked> {
        match self {
            Self::Server { client, .. } => client.asked_history().map(project_history).unwrap_or_default(),
            #[cfg(test)]
            Self::Fixture(_) => crate::asked::shared(),
        }
    }

    /// The same, for a search's "requested" marks: one try, so the search ends with its own
    /// lookups even while the account's line at the server is full (W26).
    pub(crate) fn asked_once(&self) -> Option<Vec<crate::asked::Asked>> {
        match self {
            Self::Server { client, .. } => client.asked_history_once().map(project_history).ok(),
            #[cfg(test)]
            Self::Fixture(_) => Some(crate::asked::shared()),
        }
    }

    /// Ignore old worker results after the selected session or its access changes.
    pub(crate) fn still_selected(&self) -> bool {
        #[cfg(test)]
        if matches!(self, Self::Fixture(_)) {
            return crate::lidarr::current().is_some();
        }
        self.server().is_some_and(|(context, _, number)| selected()
            .is_some_and(|choice| choice.number == number && choice.session.same_session(context) && choice.route == Some(AppRoute::Server)))
    }
}

/// Whether a search is still wanted (`pages::search_wanted`), asked from its own threads.
pub(crate) type Wanted = Arc<dyn Fn() -> bool + Send + Sync>;

/// Always wanted: for what is not a search.
pub(crate) fn always_wanted() -> Wanted {
    Arc::new(|| true)
}

/// The pause of a search's own client: a wait for the server's turn ends, as stopped, once
/// nobody wants the search (it is neither on screen nor the newest fetch of the words on
/// screen). An accepted change's polling is never stopped by this.
pub(crate) fn search_pause(wanted: Wanted) -> impl Fn(std::time::Duration, wire::CallMode) -> Result<(), TransportError> + Send + Sync {
    move |wait, mode| {
        if mode == wire::CallMode::Interruptible && !wanted() {
            return Err(TransportError::Stopped);
        }
        std::thread::sleep(wait);
        if mode == wire::CallMode::Interruptible && !wanted() {
            return Err(TransportError::Stopped);
        }
        Ok(())
    }
}

/// A search's call waits for room (C87) while the search is wanted; its marks and pictures never do.
fn search_waits(body: &[u8], wanted: Wanted) -> Box<dyn Fn() -> bool> {
    let optional = wire::read_call(body).is_ok_and(|asked| matches!(&asked.call, wire::Call::AskedHistory { .. })
        || matches!(&asked.call, wire::Call::FindArtists { search, .. } if search.as_str().starts_with("lidarr:")));
    Box::new(move || !optional && wanted())
}

pub(crate) fn removal_id(row: &PendingView) -> i64 {
    if row.removable { row.id.get() } else { 0 }
}

pub(crate) fn cancel(client: &BackendLidarr<'_>, id: i64, album: &str) -> Result<(), RequestError> {
    let (Some(id), Some(release)) = (LidarrNumber::new(id), MusicBrainzId::new(album)) else {
        return Err(RequestError::Refused(Refusal::NoLongerListed));
    };
    client.cancel_release(id, release)
}

pub(crate) fn backend(context: Context) -> BackendLidarr<'static> {
    backend_pausing(context, None, |wait, _| {
        std::thread::sleep(wait);
        Ok(())
    })
}

fn backend_pausing(
    context: Context,
    search: Option<Wanted>,
    pause: impl Fn(std::time::Duration, wire::CallMode) -> Result<(), TransportError> + Send + Sync + 'static,
) -> BackendLidarr<'static> {
    BackendLidarr::new(
        context.head(),
        move |path, body, _| {
            if search.as_ref().is_some_and(|wanted| !wanted()) { return Err(TransportError::Stopped); }
            calls::WAITS.set(search.clone().map(|wanted| search_waits(body, wanted)));
            (calls::post(context, path, body), calls::WAITS.set(None)).0
        },
        move |receipt| {
            // The driver has already processed the typed receipt. Keep the
            // operation's account fence even between successful pages.
            if receipt.stamp.backend != context.backend || receipt.stamp.account != context.account {
                return Err(RequestError::UnexpectedAnswer);
            }
            calls::active(context).then_some(()).ok_or(TransportError::Stopped.into())
        },
        pause,
        calls::new_id,
    )
}

/// S19j: the history as last read for the Requests page (the connection's number, the read's
/// turn, the rows), kept to be matched again against each new copy of the library. A name of
/// its own so that the controller need not name the Nexus server's component.
pub(crate) type HistoryRead = (u64, u64, Vec<nexus_core::nexus::requests::AskedRelease>);

pub(crate) fn project_history(rows: Vec<nexus_core::nexus::requests::AskedRelease>) -> Vec<crate::asked::Asked> {
    project_history_in(rows, crate::search::current().as_deref())
}

/// The history, each album matched against this copy of the library (none: nothing arrived).
pub(crate) fn project_history_in(rows: Vec<nexus_core::nexus::requests::AskedRelease>, index: Option<&crate::search::Index>) -> Vec<crate::asked::Asked> {
    project_history_with(rows, |title, artist| {
        index.and_then(|index| nexus_core::requests::Library::same_album(index, title, artist))
    })
}

fn project_history_with(
    rows: Vec<nexus_core::nexus::requests::AskedRelease>,
    album: impl Fn(&str, &str) -> Option<(String, String)>,
) -> Vec<crate::asked::Asked> {
    rows.into_iter().map(|row| {
        let arrived = album(&row.title, &row.artist);
        let at = i64::try_from(row.asked_ms / 1_000).unwrap_or(i64::MAX);
        let (arrived, library_album, cover) = arrived.map_or((0, String::new(), row.cover), |(id, cover)| (at.max(1), id, cover));
        crate::asked::Asked { album: row.release.into(), title: row.title, artist: row.artist, at, arrived, library_album, cover, ..Default::default() }
    }).collect()
}

fn selected() -> Option<Selection> {
    let session = calls::current();
    let state = SELECTED.lock().ok()?;
    state.0.as_ref().filter(|choice| usable(choice, session)).cloned()
}

fn usable(choice: &Selection, session: Option<Context>) -> bool {
    session.is_some_and(|session| !session.offline && session.verified && choice.session.same_session(session))
}

pub(crate) fn current() -> Option<Connection> {
    #[cfg(test)]
    if crate::pins::entered() {
        return crate::lidarr::current().map(Connection::Fixture);
    }

    let selected = selected().filter(|choice| choice.route == Some(AppRoute::Server))?;
    let context = selected.session;
    Some(Connection::Server { context, client: Arc::new(backend(context)), number: selected.number, offers: selected.offers })
}

pub(crate) fn account_status() -> &'static str {
    match selected() {
        Some(choice) if choice.route == Some(AppRoute::Disabled) => wire::APP_DISABLED,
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
    state.0 = Some(Selection { session: context, route: Some(AppRoute::Disabled), unreachable: false, number: state.1, offers: Arc::new(Offers::new()) });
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
            state.0 = Some(Selection { session, route: None, unreachable: false, number: state.1, offers: Arc::new(Offers::new()) });
            crate::controller::post(|controller| controller.requests_source_changed(true));
        }
        state.1
    };
    std::thread::spawn(move || {
        let route = wire::app_route(&backend(session).status());
        if let Ok(mut out) = PROBE_OUT.lock()
            && out.is_some_and(|(owner, began)| owner.same_session(session) && began == now)
        {
            *out = None;
        }
        if !calls::active(session) { return; }
        let Ok(mut state) = SELECTED.lock() else { return };
        if state.1 != probe { return; }
        let Some(choice) = state.0.as_mut() else { return };
        let unreachable = route == AppRoute::Unavailable;
        let route = route.checked(choice.route);
        let changed = choice.route != Some(route);
        choice.unreachable = unreachable;
        if changed {
            choice.route = Some(route);
            choice.number = probe;
            choice.offers = Arc::new(Offers::new());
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
        .is_none_or(|choice| matches!(choice.route, None | Some(AppRoute::Unavailable)))
}

pub(crate) fn unreachable(context: Context) -> bool {
    selected().is_some_and(|choice| choice.session.same_session(context) && choice.unreachable)
}

/// The number of the connection the Requests page reads under, if it can be reached.
pub(crate) fn reachable() -> Option<u64> {
    let connection = current()?;
    connection.server().filter(|(context, ..)| !unreachable(*context)).map(|(_, _, number)| number)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_checks_do_not_restore_or_revoke_access() {
        for route in [AppRoute::Server, AppRoute::Disabled] {
            assert_eq!(AppRoute::Unavailable.checked(Some(route)), route);
        }
        assert_eq!(AppRoute::Unavailable.checked(None), AppRoute::Unavailable);
        assert_eq!(AppRoute::Disabled.checked(Some(AppRoute::Server)), AppRoute::Disabled);
        assert_eq!(AppRoute::Server.checked(Some(AppRoute::Disabled)), AppRoute::Server);
    }

    fn session(verified: bool) -> Context {
        use nexus_core::nexus::{account::{AccountId, SessionId}, proto::BackendId};
        Context {
            generation: 3, backend: BackendId::from_bytes([1; 16]), account: AccountId::new(7).unwrap(),
            session: SessionId::new(8).unwrap(), restore: 0, life: 8, offline: false, verified, checking: !verified,
        }
    }

    fn selection(session: Context, route: Option<AppRoute>) -> Selection {
        Selection { session, route, unreachable: route == Some(AppRoute::Unavailable), number: 1, offers: Arc::new(Offers::new()) }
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
        assert!(still_asking(Some(now), Some(&selection(now, Some(AppRoute::Unavailable)))), "can't be reached");
        let other = Context { session: nexus_core::nexus::account::SessionId::new(9).unwrap(), ..now };
        assert!(still_asking(Some(now), Some(&selection(other, Some(AppRoute::Server)))), "another session's answer");
        assert!(!still_asking(Some(now), Some(&selection(now, Some(AppRoute::Server)))), "available: the connection decides");
        assert!(!still_asking(Some(now), Some(&selection(now, Some(AppRoute::Disabled)))), "switched off");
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
        let answered = selection(verified, Some(AppRoute::Server));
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
        let choice = Selection { session, route: Some(AppRoute::Server), unreachable: false, number: 5, offers: Arc::new(Offers::new()) };
        assert!(usable(&choice, Some(session)));
        assert!(!usable(&choice, None));
        assert!(!usable(&choice, Some(Context { offline: true, ..session })));
        assert!(!usable(&choice, Some(Context { restore: 1, ..session })));
        assert!(!usable(&choice, Some(Context { session: SessionId::new(9).unwrap(), ..session })));
    }

    #[test]
    fn every_server_refusal_uses_the_shared_sentence() {
        use Refusal::*;
        let reasons = [
            SwitchedOff, SearchAgain, Busy, NotAllowed, AskedByOthers, NotSignedIn, StartAgain, Malformed, Incompatible, TooLarge,
            LidarrUnavailable, LidarrRefused, NotAmongReleases, WouldNotKeep, NoLongerListed, LidarrNotSetUp, LidarrNoProfiles,
            LidarrSinglesProfileNoNumber, LidarrSoundtracksProfileNoNumber, LidarrBehindSignIn, LidarrSignInRejected,
            LidarrKeyRefused, LidarrUnrecognized, LidarrCouldNotRestore, JobNotFound, NotDealtWith,
        ];
        for reason in reasons {
            assert_eq!(RequestError::Refused(reason).to_string(), reason.app_sentence());
            assert!(!reason.app_sentence().to_lowercase().contains("lidarr"));
        }
    }


    #[test]
    fn removal_action_depends_on_the_server_row() {
        let mut row = PendingView {
            id: LidarrNumber::new(14).unwrap(),
            album: MusicBrainzId::new("cea5d1a3-baac-4978-9ff7-c9ce27576cd5").unwrap(),
            title: "Title".into(), artist: "Artist".into(), removable: false, progress: None,
        };
        assert_eq!(removal_id(&row), 0);
        row.removable = true;
        assert_eq!(removal_id(&row), 14);
    }


    #[test]
    fn server_history_includes_library_arrivals_and_other_asked_releases() {
        use nexus_core::nexus::requests::AskedRelease;
        let first = MusicBrainzId::new("cea5d1a3-baac-4978-9ff7-c9ce27576cd5").unwrap();
        let second = MusicBrainzId::new("627fca7b-af0e-4471-9932-ee520b5e0f98").unwrap();
        let history = project_history_with(vec![
            AskedRelease { release: first.clone(), artist_id: second.clone(), title: "Arrived album".into(), artist: "Artist".into(), cover: "".into(), asked_ms: 5000 },
            AskedRelease { release: second.clone(), artist_id: first, title: "Still on the way".into(), artist: "Artist".into(), cover: "".into(), asked_ms: 12000 },
        ], |title, artist| {
            (title == "Arrived album" && artist == "Artist").then(|| ("my-library-album".into(), "my-cover".into()))
        });
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].library_album, "my-library-album");
        assert_ne!(history[0].arrived, 0);
        assert_eq!(history[1].album, second.as_str());
        assert_eq!(history[1].arrived, 0);
    }

}

#[cfg(test)]
mod search_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn a_search_nobody_wants_gives_up_its_wait_at_once() {
        let wanted = Arc::new(AtomicBool::new(true));
        let still = wanted.clone();
        let pause = search_pause(Arc::new(move || still.load(Ordering::Relaxed)));
        assert_eq!(pause(Duration::from_millis(5), wire::CallMode::Interruptible), Ok(()));
        wanted.store(false, Ordering::Relaxed);
        let began = Instant::now();
        assert_eq!(pause(Duration::from_secs(1), wire::CallMode::Interruptible), Err(TransportError::Stopped));
        assert!(began.elapsed() < Duration::from_millis(200), "waited {:?}", began.elapsed());
        // An accepted change's polling is never stopped by this.
        assert_eq!(pause(Duration::from_millis(5), wire::CallMode::FinishChange), Ok(()));
    }

    /// C87: which of a search's calls wait for room in core: the search's own, while it is wanted;
    /// never its "requested" marks, nor the pictures of the artists it found.
    #[test]
    fn a_searchs_marks_and_pictures_never_wait_for_room_and_the_rest_only_while_it_is_wanted() {
        let wanted = Arc::new(AtomicBool::new(true));
        let still = wanted.clone();
        let still: Wanted = Arc::new(move || still.load(Ordering::Relaxed));
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let seen = bodies.clone();
        // What core's own search asks, as it words it.
        let client = BackendLidarr::new(
            wire::RequestHead { speaks: nexus_core::nexus::proto::Speaks::new(1, 1).unwrap(), restore: 0 },
            move |_, body, _| { seen.lock().unwrap().push(body.to_vec()); Err(TransportError::Unreachable) },
            |_| Ok(()), |_, _| Ok(()), || Err(TransportError::Unreachable),
        );
        assert!(client.find_artists("the brass finches").is_err() && client.find_any("the brass finches").is_err());
        assert!(client.find_artists_once("lidarr:5e1f0000-0000-4000-8000-000000000001").is_err() && client.asked_history_once().is_err());
        let waits = || bodies.lock().unwrap().iter().map(|body| search_waits(body, still.clone())()).collect::<Vec<_>>();
        assert_eq!(waits(), [true, true, false, false]);
        wanted.store(false, Ordering::Relaxed);
        assert_eq!(waits(), [false; 4]);
    }
}
