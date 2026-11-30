//! App-only record and Recently played HTTP calls. The desk serializes authentication,
//! durable changes, and publication to the account's live lines.

use axum::{Router, body::{Body, Bytes}, extract::State, http::{HeaderMap, Response}, routing::post};
use nexus_core::nexus::{
    account::{self, AccountId, Refusal, Reply},
    kept::{Access, SessionKind},
    line::{Kind, Notice, Revisions, SharingPost},
    record::{ReadRequest, RecentRequest, WriteRequest, WRITE_BYTES},
};
use serde_json::Value;

use crate::{
    accounts::session::Accounts,
    events::{self, Calls, answer, bearer, finish, result},
    head::Route,
    store::{keeper::Keeper, sharing::{self, Sharing}},
};

const READ: &str = SharingPost::Read(Kind::Record).path();
const WRITE: &str = SharingPost::RecordWrite.path();
const RECENT: &str = SharingPost::Read(Kind::Recent).path();

pub(crate) const ROUTES: [Route; 3] = [
    Route::new(READ, "POST", account::SMALL_REQUEST_MAX_BYTES),
    Route::new(WRITE, "POST", WRITE_BYTES),
    Route::new(RECENT, "POST", account::SMALL_REQUEST_MAX_BYTES),
];

pub(crate) fn routes(router: Router<Calls>) -> Router<Calls> {
    router.route(READ, post(read))
        .route(WRITE, post(write))
        .route(RECENT, post(recent))
}

/// Supply this to the live configuration for Ready's three committed watermarks.
pub fn revisions(keeper: &Keeper, account: AccountId) -> Result<Revisions, Refusal> {
    let (record, queue) = sharing::revisions(keeper, account)?;
    // Recent uses the existing signed change watermark. It advances across a
    // listening deletion, when the account no longer has any start row to name.
    let recent = keeper.data().meta().map_err(events::unavailable)?.changes;
    Ok(Revisions { record, queue, recent })
}

pub(crate) fn publish(accounts: &Accounts, account: AccountId, notice: Notice) {
    if let Some(registry) = accounts.live_registry() {
        registry.notice(account, notice.kind, notice.revision);
    }
}

fn members(value: &Value, required: usize) -> Result<(), Refusal> {
    if value.as_object().is_some_and(|fields| fields.len() == required) {
        Ok(())
    } else {
        Err(Refusal::Malformed)
    }
}

// The core reader checks duplicates, depth, all required keys and the nested domain
// shapes. Its common envelope readers allow extension fields. These routes take
// exact envelopes, so check the member count after the required keys are known.
fn envelope(body: &[u8], fields: usize) -> Result<Value, Refusal> {
    let json: Value = serde_json::from_slice(body).map_err(|_| Refusal::Malformed)?;
    members(&json, fields)?;
    members(&json["head"], 2)?;
    Ok(json)
}

async fn read(State(calls): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    let outcome = async {
        let hash = bearer(&calls, &headers)?;
        let request = account::read::<ReadRequest>(&body).map_err(|_| Refusal::Malformed)?;
        envelope(&body, 2)?;
        let accounts = calls.accounts.clone();
        answer(calls.accounts.desk.ask(move |keeper| {
            let mut sharing = Sharing::open(keeper, &request.head, &hash, (accounts.clock)())?;
            if let Some(notice) = sharing.purge_record()? {
                publish(&accounts, sharing.scope().account, notice);
            }
            let page = sharing.record_page(request.cursor)?;
            result(Reply::Done { result: page, receipt: sharing.receipt()? }, account::encode)
        }).await)
    }.await;
    finish(outcome)
}

async fn write(State(calls): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    let outcome = async {
        let hash = bearer(&calls, &headers)?;
        let request = account::read::<WriteRequest>(&body).map_err(|_| Refusal::Malformed)?;
        let json = envelope(&body, 3)?;
        members(&json["write"], 3)?;
        members(&json["write"]["scope"], 4)?;
        let budget = calls.budget;
        let accounts = calls.accounts.clone();
        answer(calls.accounts.desk.ask(move |keeper| {
            let mut sharing = Sharing::open(keeper, &request.head, &hash, (accounts.clock)())?;
            let written = sharing.write_record(&request, budget)?;
            if let Some(notice) = written.notice {
                publish(&accounts, sharing.scope().account, notice);
            }
            result(Reply::Done { result: written.answer, receipt: sharing.receipt()? }, account::encode)
        }).await)
    }.await;
    finish(outcome)
}

async fn recent(State(calls): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    let outcome = async {
        let hash = bearer(&calls, &headers)?;
        let request = account::read::<RecentRequest>(&body).map_err(|_| Refusal::Malformed)?;
        envelope(&body, 2)?;
        let clock = calls.accounts.clock.clone();
        answer(calls.accounts.desk.ask(move |keeper| {
            let (number, device, mut account) = events::signed_in(keeper, &request.head, &hash)?;
            let kind = events::inspect_access(keeper, &mut account, device, &hash, Access::ReadHistory, clock())?;
            if kind != SessionKind::App {
                return Err(events::denied());
            }
            let receipt = events::receipt(keeper, account.state())?;
            let floor = keeper.erasing_floor(number).unwrap_or(0);
            let page = events::recent_page(keeper.data().connection(), number, receipt.stamp.change, floor)
                .map_err(events::unavailable)?;
            result(Reply::Done { result: page, receipt }, account::encode)
        }).await)
    }.await;
    finish(outcome)
}
