//! The calls of signing in and of a session, as the door hands them on (7.4, 12.1): each a
//! POST under `/nexus/api/` with a JSON body of its stated largest size (already held to it
//! from the head), read by C7's strict reader, and answered with C7's shapes.
//!
//! The body of a call that carries a password is wiped once it is read, where the buffer is
//! this request's alone.

use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, Response, StatusCode};
use axum::routing::post;
use nexus_core::nexus::account::{self, ChangePassword, ForceOut, GetMusicLogin, ListDevices, NotSignedIn, Refusal, SignIn, SignOut};
use nexus_core::nexus::admin::{self, GetMusicServer, RequestGrant, SetMusicLogin, SetMusicServer};
use zeroize::Zeroize;

use super::session::{Accounts, Answer, refused};

/// What every call is handed: the accounts, and the admin's page's own origin.
#[derive(Clone)]
struct Calls {
    accounts: Arc<Accounts>,
    page_origin: Option<Arc<str>>,
    /// Where the first set-up is taken from ([`crate::settings::PageAt::set_up`]).
    set_up_origin: Option<Arc<str>>,
}

/// 7.3: a call from a browser (it says it is the page's, or a browser sent an `Origin`) is
/// taken only as the page's own: JSON, marked `X-Nexus-Admin: 1`, from exactly the page's
/// origin (S10a's check): `NEXUS_ADMIN_ORIGIN`, or else `NEXUS_PUBLIC_ORIGIN`. An app's call
/// carries neither.
fn from_a_browser_not_the_page(calls: &Calls, headers: &HeaderMap) -> bool {
    crate::admin::is_browser(headers) && !crate::admin::browser_origin_allowed(headers, calls.page_origin.as_deref())
}

/// The routes of S8 added to `base` (`hello`'s and the admin's document).
pub fn router(base: Router, accounts: Arc<Accounts>, page_origin: Option<Arc<str>>, set_up_origin: Option<Arc<str>>) -> Router {
    let calls: Router = Router::new()
        .route(account::SIGN_IN, post(sign_in))
        .route(account::SET_UP, post(set_up))
        .route(account::SIGN_OUT, post(sign_out))
        .route(account::LIST_DEVICES, post(devices))
        .route(account::FORCE_OUT, post(force_out))
        .route(account::CHANGE_PASSWORD, post(change_password))
        .route(account::MUSIC_LOGIN, post(music_login))
        .route(admin::REQUEST_GRANT, post(admin_grant))
        .route(admin::SET_MUSIC_LOGIN, post(set_music_login))
        .route(admin::SET_MUSIC_SERVER, post(set_music_server))
        .route(admin::GET_MUSIC_SERVER, post(get_music_server))
        .route(admin::GET_MUSIC_ADMIN, post(get_aurral))
        .route(admin::CHECK_MUSIC_SERVER, post(check_music_server))
        .route(admin::CHANGE_MUSIC_ADMIN, post(change_aurral))
        .route(admin::LIST_ACCOUNTS, post(admin_accounts))
        .route(admin::LIST_DEVICES, post(admin_devices))
        .route(admin::GET_DIAGNOSTICS_DEFAULT, post(get_diagnostics_default))
        .route(admin::CREATE_ACCOUNT, post(create_account))
        .route(admin::SET_ACCOUNT_ENABLED, post(set_account_enabled))
        .route(admin::FORCE_OUT, post(admin_force_out))
        .route(admin::SET_DIAGNOSTICS_DEFAULT, post(set_diagnostics_default))
        .route(admin::DELETE_ACCOUNT, post(delete_account))
        .route(admin::DELETE_REMOVED_HISTORY, post(delete_removed_history))
        .route(admin::SET_ADMIN, post(set_admin))
        .route(admin::RESET_PASSWORD, post(reset_admin_password))
        .with_state(Calls { accounts, page_origin, set_up_origin });
    base.merge(calls)
}

fn respond(answer: Answer) -> Response<Body> {
    let mut response = Response::new(Body::from(answer.body.bytes().to_vec()));
    *response.status_mut() = StatusCode::from_u16(answer.status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
    response.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
}

/// Reads a body of C7's shape `T`, then wipes it if it is this request's alone.
fn read<T>(body: Bytes, reader: impl FnOnce(&[u8]) -> Result<T, account::BadMessage>) -> Result<T, Answer> {
    let read = reader(&body).map_err(|_| refused(Refusal::Malformed));
    if let Ok(mut owned) = body.try_into_mut() {
        owned.as_mut().zeroize();
    }
    read
}

/// The session the caller shows, in its `Authorization` header (8.7). None if it shows none,
/// or one not written as a session is.
pub(crate) fn bearer(headers: &HeaderMap) -> Option<account::Session> {
    let mut values = headers.get_all(AUTHORIZATION).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    account::Session::from_authorization(value.to_str().ok()?)
}

fn ended() -> Response<Body> {
    respond(refused(Refusal::NotSignedIn(NotSignedIn::SessionEnded)))
}

async fn sign_in(State(calls): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    if from_a_browser_not_the_page(&calls, &headers) {
        let _ = read(body, |_| Ok(()));
        return respond(refused(Refusal::Malformed));
    }
    let page = crate::admin::is_browser(&headers);
    match read(body, account::read::<SignIn>) {
        Ok(request) => respond(calls.accounts.sign_in(request, page).await),
        Err(answer) => respond(answer),
    }
}

/// 8.4, 7.3: setting up, from the admin's page only: JSON, marked, from exactly
/// `NEXUS_PUBLIC_ORIGIN`, also where the page has an address of its own. Anything else (an
/// app, another origin, none set) is malformed.
async fn set_up(State(calls): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    if !crate::admin::browser_origin_allowed(&headers, calls.set_up_origin.as_deref()) {
        let _ = read(body, |_| Ok(()));
        return respond(refused(Refusal::Malformed));
    }
    match read(body, account::read::<account::SetUp>) {
        Ok(request) => respond(calls.accounts.set_up_from_page(request).await),
        Err(answer) => respond(answer),
    }
}

async fn sign_out(State(calls): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    if from_a_browser_not_the_page(&calls, &headers) {
        let _ = read(body, |_| Ok(()));
        return respond(refused(Refusal::Malformed));
    }
    let accounts = &calls.accounts;
    match read(body, account::read::<SignOut>) {
        Ok(request) => respond(accounts.sign_out(bearer(&headers), request).await),
        Err(answer) => respond(answer),
    }
}

async fn devices(State(calls): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    if from_a_browser_not_the_page(&calls, &headers) {
        let _ = read(body, |_| Ok(()));
        return respond(refused(Refusal::Malformed));
    }
    let accounts = &calls.accounts;
    let Some(session) = bearer(&headers) else { return ended() };
    match read(body, account::read::<ListDevices>) {
        Ok(request) => respond(accounts.devices(session, request).await),
        Err(answer) => respond(answer),
    }
}

async fn force_out(State(calls): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    if from_a_browser_not_the_page(&calls, &headers) {
        let _ = read(body, |_| Ok(()));
        return respond(refused(Refusal::Malformed));
    }
    let accounts = &calls.accounts;
    let Some(session) = bearer(&headers) else { return ended() };
    match read(body, account::read::<ForceOut>) {
        Ok(request) => respond(accounts.force_out(session, request).await),
        Err(answer) => respond(answer),
    }
}

async fn change_password(State(calls): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    if from_a_browser_not_the_page(&calls, &headers) {
        let _ = read(body, |_| Ok(()));
        return respond(refused(Refusal::Malformed));
    }
    let accounts = &calls.accounts;
    let Some(session) = bearer(&headers) else { return ended() };
    match read(body, account::read::<ChangePassword>) {
        Ok(request) => respond(accounts.change_password(session, request).await),
        Err(answer) => respond(answer),
    }
}

async fn music_login(State(calls): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    if from_a_browser_not_the_page(&calls, &headers) {
        let _ = read(body, |_| Ok(()));
        return respond(refused(Refusal::Malformed));
    }
    let accounts = &calls.accounts;
    let Some(session) = bearer(&headers) else { return ended() };
    let page = crate::admin::is_browser(&headers);
    match read(body, account::read::<GetMusicLogin>) {
        Ok(request) => respond(accounts.music_login(session, request.head, page).await),
        Err(answer) => respond(answer),
    }
}

/// The admin's calls of S9 (9.3, 8.8): a grant for one change; a person's music login set; the
/// address people use set; the two addresses read. Each with a session, from the page or not:
/// the grant is what makes a change allowed, not the page. Refusals are `nexus::admin`'s.
macro_rules! admin_call {
    ($name:ident, $shape:ty, $method:ident) => {
        async fn $name(State(calls): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
            if from_a_browser_not_the_page(&calls, &headers) {
                let _ = read(body, |_| Ok(()));
                return respond(super::music::refused(admin::Refusal::Malformed));
            }
            let Some(session) = bearer(&headers) else {
                let _ = read(body, |_| Ok(()));
                return respond(super::music::refused(admin::Refusal::NotSignedIn(NotSignedIn::SessionEnded)));
            };
            match read(body, admin::read::<$shape>) {
                Ok(request) => respond(calls.accounts.$method(session, request).await),
                Err(_) => respond(super::music::refused(admin::Refusal::Malformed)),
            }
        }
    };
}

/// A1: an admin read the page may mark passive (`X-Nexus-Passive: 1`): checked without
/// renewing the session's activity, so a background refresh never keeps a session alive.
macro_rules! admin_read_call {
    ($name:ident, $shape:ty, $method:ident) => {
        async fn $name(State(calls): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
            if from_a_browser_not_the_page(&calls, &headers) {
                let _ = read(body, |_| Ok(()));
                return respond(super::music::refused(admin::Refusal::Malformed));
            }
            let Some(session) = bearer(&headers) else {
                let _ = read(body, |_| Ok(()));
                return respond(super::music::refused(admin::Refusal::NotSignedIn(NotSignedIn::SessionEnded)));
            };
            let passive = crate::admin::is_passive(&headers);
            match read(body, admin::read::<$shape>) {
                Ok(request) => respond(calls.accounts.$method(session, request, passive).await),
                Err(_) => respond(super::music::refused(admin::Refusal::Malformed)),
            }
        }
    };
}

admin_call!(admin_grant, RequestGrant, admin_grant);
admin_call!(delete_removed_history, admin::DeleteRemovedHistory, delete_removed_history);
admin_call!(set_music_login, SetMusicLogin, set_music_login);
admin_call!(set_music_server, SetMusicServer, set_music_server);
admin_read_call!(get_music_server, GetMusicServer, get_music_server_as);
admin_read_call!(get_aurral, admin::GetMusicAdmin, get_aurral);
admin_read_call!(check_music_server, admin::CheckMusicServer, check_music_server_as);
admin_call!(change_aurral, admin::ChangeMusicAdmin, change_aurral);

admin_read_call!(admin_accounts, admin::ListAccounts, admin_accounts_as);
admin_read_call!(admin_devices, admin::ListDevices, admin_devices_as);
admin_read_call!(get_diagnostics_default, admin::GetDiagnosticsDefault, get_diagnostics_default_as);
admin_call!(create_account, admin::CreateAccount, create_account);
admin_call!(set_account_enabled, admin::SetAccountEnabled, set_enabled_with_aurral);
admin_call!(admin_force_out, admin::ForceOut, admin_apply);
admin_call!(set_diagnostics_default, admin::SetDiagnosticsDefault, set_diagnostics_default);
admin_call!(delete_account, admin::DeleteAccount, delete_without_aurral);
admin_call!(set_admin, admin::SetAdmin, admin_apply);
admin_call!(reset_admin_password, admin::ResetPassword, reset_admin_password);
