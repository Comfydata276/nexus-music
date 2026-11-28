//! Durable device sharing. Route admission checks the bearer before taking a
//! place on the writer's desk. A Sharing turn authenticates it again there.
//! Keep a turn on that desk through the write and its after-commit notice.

mod queues;
mod receipts;
mod record;

pub(super) use queues::retire_devices;

use nexus_core::nexus::{
    account::{AccountId, DeviceId, NotSignedIn, Receipt, Refusal, RequestHead},
    kept::{Access, AccountState, Fingerprint, SessionKind},
    line, queue,
    record::{Cursor, Page, WriteAnswer, WriteRequest},
    write::Scope,
};
use rusqlite::{Connection, Result as SqlResult, Row, Transaction};

use crate::events::{self, sql};
use crate::store::keeper::Keeper;

pub struct Sharing<'a> {
    keeper: &'a mut Keeper,
    scope: Scope,
    state: AccountState,
    now_ms: u64,
    kept_at: u64,
}

#[derive(Debug)]
pub struct Written<T> {
    pub answer: T,
    /// Publish in the same desk turn, once this call has returned successfully.
    /// Replays and terminal refusals have no notice.
    pub notice: Option<line::Notice>,
}

pub(super) type AccountNotice = (AccountId, Written<()>);

impl<T> Written<T> {
    fn new(answer: T, change: Option<(line::Kind, u64)>) -> Self {
        Self { answer, notice: change.map(|(kind, revision)| line::Notice { kind, revision }) }
    }
}

impl<'a> Sharing<'a> {
    /// The route has already checked cheap admission. Recheck the restore, live
    /// session and its App kind in the serialized turn before reading any sharing
    /// rows. The mutable borrow keeps this check bound to the operations below.
    pub fn open(keeper: &'a mut Keeper, head: &RequestHead, hash: &Fingerprint, now_ms: u64) -> Result<Self, Refusal> {
        let (_, device, mut account) = events::signed_in(keeper, head, hash)?;
        // Inspect the kind without touching the account. The arrival below
        // persists the normal app-session activity and checks expiry and scope.
        if account.rows().devices.get(&device).and_then(|row| row.session.as_ref())
            .is_some_and(|session| session.kind != SessionKind::App)
        {
            return Err(events::denied());
        }
        if events::arrive(keeper, head, hash, device, &mut account, Access::Read, now_ms)? != SessionKind::App {
            return Err(events::denied());
        }
        let state = account.state().clone();
        let scope = Scope { backend: keeper.backend(), account: state.id, device, restore: keeper.restore() };
        let kept_at = keeper.sharing_time(now_ms) / 1000;
        Ok(Self { keeper, scope, state, now_ms, kept_at })
    }

    pub fn scope(&self) -> Scope {
        self.scope
    }

    pub fn account(&self) -> &AccountState {
        &self.state
    }

    pub fn receipt(&self) -> Result<Receipt, Refusal> {
        events::receipt(self.keeper, &self.state)
    }

    fn check_scope(&self, requested: Scope, restore: u64) -> Result<(), Refusal> {
        if restore != self.scope.restore || requested.restore != self.scope.restore {
            return Err(Refusal::NotSignedIn(NotSignedIn::DataPutBack));
        }
        if requested != self.scope {
            return Err(events::denied());
        }
        Ok(())
    }

    pub fn write_record(&mut self, request: &WriteRequest, budget: u64) -> Result<Written<WriteAnswer>, Refusal> {
        self.check_scope(request.write.scope, request.head.restore)?;
        let scope = self.scope;
        let now = seconds(self.now_ms)?;
        let kept_at = self.kept_at;
        self.keeper.write_data(self.now_ms, |tx| record::write(tx, scope, request, now, kept_at, budget))
            .map_err(events::unavailable)
    }

    /// A page's horizon, watermark and rows come from one short snapshot.
    /// Start(None) requests a full snapshot with the same continuation rules.
    pub fn record_page(&self, cursor: Cursor) -> Result<Page, Refusal> {
        snapshot(self.keeper.data().connection(), |tx| record::page(tx, self.scope.account, cursor))
            .map_err(events::unavailable)
    }

    /// Purge the account's due daily cohort and return its committed notice.
    pub fn purge_record(&mut self) -> Result<Option<line::Notice>, Refusal> {
        let account = self.scope.account;
        let now = sql(self.kept_at).map_err(events::unavailable)?;
        self.keeper.write_data(self.now_ms, |tx| {
            let revision = record::purge(tx, account, now)?;
            Ok((revision.map(|revision| line::Notice { kind: line::Kind::Record, revision }), revision.is_some()))
        }).map_err(events::unavailable)
    }

    /// The clock and current-place lookup are used only for a new save.
    /// `received_at_ms` is the sharing clock when the complete request arrived.
    pub fn save_queue(
        &mut self, request: &queue::SaveRequest, received_at_ms: u64, budget: u64,
        current_place: impl Fn(DeviceId) -> Option<line::PlaceId>,
    ) -> Result<Written<queue::SaveAnswer>, Refusal> {
        self.check_scope(request.write.scope, request.head.restore)?;
        let scope = self.scope;
        let kept_at = self.kept_at;
        let now = sql(kept_at).map_err(events::unavailable)?;
        let received_at = seconds(received_at_ms)?;
        self.keeper.write_data(self.now_ms, |tx| queues::save(tx, scope, request, now, received_at, kept_at, budget, &current_place))
            .map_err(events::unavailable)
    }

    pub fn queue(
        &self, current_place: impl FnOnce(DeviceId) -> Option<line::PlaceId>,
    ) -> Result<queue::ReadAnswer, Refusal> {
        let now = sql(self.kept_at).map_err(events::unavailable)?;
        snapshot(self.keeper.data().connection(), |tx| queues::read(tx, self.scope, now, current_place))
            .map_err(events::unavailable)
    }
}

/// The live opening's caller supplies the authenticated account and obtains its
/// two committed cursors in the keeper turn. S17 supplies the recent cursor.
pub fn revisions(keeper: &Keeper, account: AccountId) -> Result<(u64, u64), Refusal> {
    snapshot(keeper.data().connection(), |tx| Ok((record::state(tx, account)?.0, queues::state(tx, account)?.0)))
        .map_err(events::unavailable)
}

/// Bounded background maintenance in the existing keeper idle transaction.
pub(super) fn expire(tx: &Transaction<'_>, now: u64) -> SqlResult<bool> {
    let now = sql(now / 1000)?;
    let receipts = receipts::expire(tx, now)?;
    let tombstones = record::expire(tx, now)?;
    Ok(receipts || tombstones)
}

/// Check inside the write transaction after deciding the number is new.
pub(super) fn check_write_budget(db: &Connection, budget: u64) -> SqlResult<()> {
    if events::data_bytes(db)? >= budget {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL), None,
        ));
    }
    Ok(())
}

fn snapshot<T>(db: &Connection, read: impl FnOnce(&Transaction<'_>) -> SqlResult<T>) -> SqlResult<T> {
    let tx = db.unchecked_transaction()?;
    let value = read(&tx)?;
    tx.commit()?;
    Ok(value)
}

fn seconds(ms: u64) -> Result<i64, Refusal> {
    sql(ms / 1000).map_err(events::unavailable)
}

fn unsigned(row: &Row<'_>, column: usize) -> SqlResult<u64> {
    let value = row.get::<_, i64>(column)?;
    u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(column, value))
}

fn invalid<T, E>(result: Result<T, E>) -> SqlResult<T> {
    result.map_err(|_| rusqlite::Error::InvalidQuery)
}
