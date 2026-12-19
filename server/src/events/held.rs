//! A held listening history (12.5): what it is now, and its person's answer. The shared library
//! decides who may answer and when there is anything to answer (`kept`).

use super::*;
use nexus_core::nexus::events::held::{Answer as Answered, History, Now, Request};

const KEPT: &str = "A listening history held since the data was put back was kept: its person said so.";
const ERASED: &str = "A listening history held since the data was put back was deleted again: its person said so.";

pub(super) async fn held(State(calls): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    let parsed = secret_body(body, account::read::<Request>);
    let outcome = async {
        let hash = bearer(&calls, &headers)?;
        let Request { head, answer } = parsed.map_err(|_| Refusal::Malformed)?;
        match answer {
            None => now(&calls, hash, head, false).await,
            Some(Answered::Keep {}) => now(&calls, hash, head, true).await,
            Some(Answered::DeleteAgain { request_id, password }) => erase(&calls, hash, head, request_id, password).await,
        }
    }.await;
    finish(outcome)
}

/// The session's own account and nobody else's: the call names none. An admin's page has its
/// own kind of session, which is nobody's app.
fn of_an_app(keeper: &mut Keeper, head: &RequestHead, hash: &Fingerprint, now: u64) -> Result<(u64, DeviceId, Account), Refusal> {
    let (number, device, account, kind) = authenticated(keeper, head, hash, Access::Read, now)?;
    if kind == SessionKind::App { Ok((number, device, account)) } else { Err(denied()) }
}

/// `answered`: it is just answered for, so the account's other devices are told that what they
/// show of it has changed.
fn said_now(accounts: &Accounts, keeper: &Keeper, account: &Account, answered: bool) -> Result<Answer, Refusal> {
    let history = if account.state().history_held { History::Held } else { History::Open };
    let receipt = receipt(keeper, account.state())?;
    if answered { publish_recent(accounts, &receipt); }
    result(Reply::Done { result: Now { history }, receipt }, account::encode)
}

async fn now(calls: &Calls, hash: Fingerprint, head: RequestHead, keep: bool) -> Result<Answer, Refusal> {
    let accounts = calls.accounts.clone();
    answer(calls.accounts.desk.ask(move |keeper| {
        let at = (accounts.clock)();
        let (_, device, mut account) = of_an_app(keeper, &head, &hash, at)?;
        if keep {
            account.request(head.restore, keeper.clock(at), |turn| turn.keep_history(Bearer { device, hash: &hash, grant: None }))
                .apply(|effects| keeper.persist(effects, &[], at)).map_err(unavailable)?.map_err(said)?;
            println!("{KEPT}");
        }
        said_now(&accounts, keeper, &account, keep)
    }).await)
}

/// The password is proved and spent in this one call, as a password's change does it (8.9).
async fn erase(
    calls: &Calls, hash: Fingerprint, head: RequestHead, request_id: account::RequestId, password: account::Password,
) -> Result<Answer, Refusal> {
    let accounts = calls.accounts.clone();
    let restore = head.restore;
    let look = hash.clone();
    let (number, device, email, check, stored) = answer(calls.accounts.desk.ask(move |keeper| {
        let at = (accounts.clock)();
        let (number, device, mut account) = of_an_app(keeper, &head, &look, at)?;
        // Nothing to answer: said before a password is tried.
        if !account.state().history_held { return Err(denied()); }
        let stored = keeper.data().password(number).map_err(unavailable)?;
        let expected = stored.as_ref().map_or_else(|| Fingerprint::from_bytes([0; 32]), |stored| Fingerprint::from_bytes(stored.hash));
        let email = account.state().email.clone();
        let check = account.request(restore, keeper.clock(at), |turn| {
            turn.check_leave(Bearer { device, hash: &look, grant: None }, GrantIntent { request_id, change: LeaveFor::DeleteHistory }, expected)
        }).apply(|effects| keeper.persist(effects, &[], at)).map_err(unavailable)?.map_err(said)?;
        Ok((number, device, email, check, stored))
    }).await)?;
    let Checked::Match { derived, .. } = calls.accounts.workers.check(&email, PasswordDoor::KnownDevice, Some(device), password, stored).await?
        else { return Err(Refusal::NotAllowed(NotAllowed::WrongLogin)) };
    let accounts = calls.accounts.clone();
    let jams = calls.jams.clone();
    answer(calls.accounts.desk.ask(move |keeper| {
        let at = (accounts.clock)();
        let checked = check.check(derived, keeper.clock(at)).map_err(said)?;
        let mut account = keeper.load(number).map_err(unavailable)?;
        let grant = GrantSecret::from_bytes(*setup::random::<32>().ok_or(Refusal::NotDealtWith)?);
        account.request(restore, keeper.clock(at), |turn| turn.grant_leave(checked, &grant))
            .apply(|effects| keeper.persist(effects, &[], at)).map_err(unavailable)?.map_err(said)?;
        let spent = Some(GrantUse { request_id, secret: &grant });
        account.request(restore, keeper.clock(at), |turn| turn.erase_held_history(Bearer { device, hash: &hash, grant: spent }))
            .apply(|effects| keeper.persist(effects, &[], at)).map_err(unavailable)?.map_err(said)?;
        println!("{ERASED}");
        // "Your history is full" was of the rows that went; the life it names has not moved.
        accounts.admission.recap_blocked.lock().unwrap_or_else(|error| error.into_inner()).remove(&number);
        accounts.admission.evict_lookback(number);
        if let Some(jams) = &jams { jams.erased(account.state().id); }
        said_now(&accounts, keeper, &account, true)
    }).await)
}
