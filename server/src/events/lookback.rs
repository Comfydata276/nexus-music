//! Look-back listening figures on a read-only WAL snapshot (S4).
//!
//! Two-pass paged read using existing `listening_events` indexes (no schema or index changes):
//! 1. Page candidate Starts in the ±14-hour UTC window via `listening_recent` (no 32,000 cap).
//! 2. Page follow-ups (`is_start = 0`) for the account from `earliest_start - 24h` onward
//!    (no upper bound on time, so midnight-crossing and late offline Stops always attach).
//! 3. Only if any play lacks a recorded local offset, resolve the account's most-recorded zone
//!    and offset across its recap Starts (else fall back to the asker's offset).

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::State as AxumState;
use axum::http::{HeaderMap, Response};
use nexus_core::nexus::account::{self, DeviceId, Refusal, Reply, RequestHead};
use nexus_core::nexus::events::lookback::{self, Lookback, Query};
use nexus_core::nexus::events::plays::{Play, PlayReader, RowOutcome, StoredRow, read_local_hint};
use nexus_core::nexus::kept::{Access, Account, Fingerprint, SessionKind};
use nexus_core::nexus::proto::BackendId;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};

use super::{Calls, authenticated, bearer, busy, denied, finish, receipt, result, unavailable};
use crate::store::{data, keeper::Keeper};

pub const READ_TIME: Duration = Duration::from_secs(5);
const PAGE_SIZE: i64 = 4_000;
/// Lower-bound margin for follow-up rows (Stops, Pauses, Resumes, Seeks) before the earliest
/// selected Start, allowing a device clock that stepped back up to one day between Start and Stop.
pub const FOLLOW_UP_BACK_MARGIN_MS: u64 = 24 * 60 * 60 * 1_000;
const CACHE_MAX_ENTRIES: usize = 64;
const SLOTS: usize = 3;
const SLOT_WAIT: Duration = Duration::from_millis(300);

#[derive(Default)]
pub(super) struct State {
    slots: Arc<Slots>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    restore: u64,
    account: u64,
    life: u64,
    changes: u64,
    query: Query,
}

#[derive(Default)]
pub(crate) struct Cache {
    entries: HashMap<CacheKey, Lookback>,
    order: VecDeque<CacheKey>,
}

impl Cache {
    fn purge_stale_life(&mut self, account: u64, life: u64) {
        self.entries.retain(|k, _| k.account != account || k.life == life);
        self.order.retain(|k| k.account != account || k.life == life);
    }

    pub(crate) fn evict_account(&mut self, account: u64) {
        self.entries.retain(|k, _| k.account != account);
        self.order.retain(|k| k.account != account);
    }

    pub(crate) fn count_for(&self, account: u64) -> usize {
        self.entries.keys().filter(|k| k.account == account).count()
    }

    fn get(&mut self, key: &CacheKey) -> Option<Lookback> {
        self.purge_stale_life(key.account, key.life);
        self.entries.get(key).cloned()
    }

    fn insert(&mut self, key: CacheKey, value: Lookback) {
        self.purge_stale_life(key.account, key.life);
        if self.entries.contains_key(&key) {
            self.entries.insert(key, value);
            return;
        }
        while self.entries.len() >= CACHE_MAX_ENTRIES {
            let Some(oldest) = self.order.pop_front() else { break };
            self.entries.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, value);
    }
}

struct Slots {
    accounts: Mutex<HashSet<u64>>,
    available: Notify,
    total: Arc<Semaphore>,
}

impl Default for Slots {
    fn default() -> Self {
        Self {
            accounts: Mutex::default(),
            available: Notify::new(),
            total: Arc::new(Semaphore::new(SLOTS)),
        }
    }
}

struct AccountSlot {
    slots: Arc<Slots>,
    account: u64,
}

impl Drop for AccountSlot {
    fn drop(&mut self) {
        self.slots
            .accounts
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(&self.account);
        self.slots.available.notify_waiters();
    }
}

impl Slots {
    async fn reserve(self: Arc<Self>, account: u64) -> Result<(AccountSlot, OwnedSemaphorePermit), Refusal> {
        tokio::time::timeout(SLOT_WAIT, async {
            let account_slot = loop {
                let waiting = self.available.notified();
                tokio::pin!(waiting);
                waiting.as_mut().enable();
                if self
                    .accounts
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .insert(account)
                {
                    break AccountSlot { slots: self.clone(), account };
                }
                waiting.await;
            };
            let permit = self.total.clone().acquire_owned().await.map_err(|_| busy())?;
            Ok((account_slot, permit))
        })
        .await
        .map_err(|_| busy())?
    }
}

struct Snapshot {
    path: PathBuf,
    backend: BackendId,
    restore: u64,
    account: u64,
    life: u64,
    changes: u64,
}

pub(super) fn owner(keeper: &mut Keeper, head: &RequestHead, hash: &Fingerprint, now: u64) -> Result<(u64, Account), Refusal> {
    let (number, _, account, kind) = authenticated(keeper, head, hash, Access::ReadHistory, now)?;
    if kind != SessionKind::App {
        return Err(denied());
    }
    Ok((number, account))
}

pub(super) async fn lookback(
    AxumState(calls): AxumState<Calls>,
    headers: HeaderMap,
    body: Bytes,
) -> Response<Body> {
    let outcome = async {
        let hash = bearer(&calls, &headers)?;
        let request = account::read::<lookback::Request>(&body).map_err(|_| Refusal::Malformed)?;
        let query = request.query;
        let clock = calls.accounts.clock.clone();
        let head = RequestHead { speaks: request.head.speaks, restore: request.head.restore };
        let lookup = hash.clone();
        let admission = calls.accounts.admission.clone();
        let first = calls
            .accounts
            .desk
            .ask(move |keeper| {
                let (number, account) = owner(keeper, &head, &lookup, clock())?;
                let changes = keeper.data().meta().map_err(unavailable)?.changes;
                let restore = keeper.restore();
                let life = account.state().life;
                let key = CacheKey { restore, account: number, life, changes, query };
                if let Some(cached) = admission
                    .lookback_cache
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .get(&key)
                {
                    return Ok::<_, Refusal>(FirstTurn::Cached(result(
                        Reply::Done { result: cached, receipt: receipt(keeper, account.state())? },
                        account::encode,
                    )?));
                }
                Ok(FirstTurn::Read(Snapshot {
                    path: keeper.data().path().into(),
                    backend: keeper.backend(),
                    restore,
                    account: number,
                    life,
                    changes,
                }))
            })
            .await??;

        let snapshot = match first {
            FirstTurn::Cached(answer) => return Ok(answer),
            FirstTurn::Read(snapshot) => snapshot,
        };

        let slot = calls.lookback_state.slots.clone().reserve(snapshot.account).await?;
        let (number, life, restore, changes) = (snapshot.account, snapshot.life, snapshot.restore, snapshot.changes);
        let (answer, _slot) = tokio::task::spawn_blocking(move || {
            snapshot.read(query).map(|answer| (answer, slot))
        })
        .await
        .map_err(unavailable)??;

        let clock = calls.accounts.clock.clone();
        let head = request.head;
        let admission = calls.accounts.admission.clone();
        calls
            .accounts
            .desk
            .ask(move |keeper| {
                let (current, account) = owner(keeper, &head, &hash, clock())?;
                if current != number || account.state().life != life {
                    return Err(busy());
                }
                let now_changes = keeper.data().meta().map_err(unavailable)?.changes;
                if now_changes == changes && keeper.restore() == restore {
                    let key = CacheKey { restore, account: number, life, changes, query };
                    admission
                        .lookback_cache
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .insert(key, answer.clone());
                }
                result(
                    Reply::Done { result: answer, receipt: receipt(keeper, account.state())? },
                    account::encode,
                )
            })
            .await?
    }
    .await;
    finish(outcome)
}

enum FirstTurn {
    Cached(crate::accounts::session::Answer),
    Read(Snapshot),
}

impl Snapshot {
    fn read(self, query: Query) -> Result<Lookback, Refusal> {
        let deadline = Instant::now() + READ_TIME;
        on_snapshot(&self.path, (self.backend, self.restore), deadline, |db| {
            read_db(db, self.account, query, deadline)
        })
    }
}

/// Reads from one read-only snapshot of the data, if it is still the data of this backend and
/// restore number. SQLite stops at `deadline`.
pub(super) fn on_snapshot<T>(
    path: &Path,
    (backend, restore): (BackendId, u64),
    deadline: Instant,
    read: impl FnOnce(&Connection) -> Result<T, Refusal>,
) -> Result<T, Refusal> {
    let mut db = data::connect(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(unavailable)?;
    db.busy_timeout(Duration::from_millis(100)).map_err(unavailable)?;
    db.progress_handler(1_000, Some(move || Instant::now() >= deadline))
        .map_err(unavailable)?;
    let snapshot = db.transaction().map_err(unavailable)?;
    let meta = data::meta_of(&snapshot).map_err(unavailable)?;
    if meta.backend != backend || meta.restore != restore {
        return Err(Refusal::NotSignedIn(account::NotSignedIn::DataPutBack));
    }
    read(&snapshot)
}

/// Read all plays for `account` and `query` from a consistent SQLite connection/snapshot.
pub fn read_db(
    db: &Connection,
    account: u64,
    query: Query,
    deadline: Instant,
) -> Result<Lookback, Refusal> {
    let account = super::sql(account).map_err(unavailable)?;
    let first_ms = db
        .query_row(
            "SELECT at_ms FROM listening_events WHERE account = ?1 AND is_start = 1
             ORDER BY at_ms ASC, row_id ASC LIMIT 1",
            [account],
            |row| row.get::<_, i64>(0),
        )
        .optional()
        .map_err(unavailable)?
        .and_then(|ms| u64::try_from(ms).ok());

    let (plays, invalid_rows) = plays_started(db, account, query.utc_bounds(), deadline)?;

    // Pass 3 (only if any play lacks a recorded offset and the query was date-bounded):
    // resolve the account's most-recorded zone/offset across its recap Starts.
    let needs_account_fallback = (query.from_date.is_some() || query.through_date.is_some())
        && plays.iter().any(|play| play.started_local.is_none());
    let account_fallback = if needs_account_fallback {
        let samples = local_hints(db, account, deadline)?;
        Some(fallback_offset(&samples, query.fallback_offset_min))
    } else {
        None
    };

    Ok(lookback::tally(
        &plays,
        query,
        first_ms,
        invalid_rows,
        account_fallback,
    ))
}

/// Every play `account` started from `from_ms` until `before_ms`, whole, and how many rows
/// could not be read.
pub(super) fn plays_started(
    db: &Connection,
    account: i64,
    (from_ms, before_ms): (u64, u64),
    deadline: Instant,
) -> Result<(Vec<Play>, u64), Refusal> {
    let from = super::sql(from_ms).map_err(unavailable)?;
    let before = super::sql(before_ms).map_err(unavailable)?;

    let mut reader = PlayReader::new();
    let mut invalid_rows = 0u64;
    let mut earliest_start_ms: Option<u64> = None;

    // Pass 1: page candidate Starts using existing `listening_recent` index (no 32,000 cap).
    let mut start_stmt = db
        .prepare(
            "SELECT at_ms, row_id, device, CASE WHEN raw_event IS NULL THEN line ELSE '' END, raw_event, received_ms
             FROM listening_events
             WHERE account = ?1 AND is_start = 1 AND at_ms >= ?2 AND at_ms < ?3
               AND (at_ms < ?4 OR (at_ms = ?4 AND row_id < ?5))
             ORDER BY at_ms DESC, row_id DESC
             LIMIT ?6",
        )
        .map_err(unavailable)?;

    let mut cursor_at = i64::MAX;
    let mut cursor_row = i64::MAX;
    loop {
        if Instant::now() >= deadline {
            return Err(busy());
        }
        let mut count = 0i64;
        {
            let mut rows = start_stmt
                .query(params![account, from, before, cursor_at, cursor_row, PAGE_SIZE])
                .map_err(unavailable)?;
            while let Some(row) = rows
                .next()
                .map_err(|error| if Instant::now() >= deadline { busy() } else { unavailable(error) })?
            {
                if Instant::now() >= deadline {
                    return Err(busy());
                }
                let at_ms: i64 = row.get(0).map_err(unavailable)?;
                let row_id: i64 = row.get(1).map_err(unavailable)?;
                cursor_at = at_ms;
                cursor_row = row_id;
                count += 1;
                if let Ok(at_u64) = u64::try_from(at_ms) {
                    earliest_start_ms = Some(earliest_start_ms.map_or(at_u64, |cur| cur.min(at_u64)));
                }
                if feed_row(&mut reader, row, 2, false)? == RowOutcome::Invalid {
                    invalid_rows = invalid_rows.saturating_add(1);
                }
            }
        }
        if count < PAGE_SIZE {
            break;
        }
    }

    // Pass 2: page follow-ups (`is_start = 0`) for the account from (earliest_start - 24h)
    // onward, with NO upper bound on time, attaching every Stop/Pause/Resume/Seek by play.
    if reader.has_starts() {
        let follow_from_ms = earliest_start_ms
            .map_or(0, |ms| ms.saturating_sub(FOLLOW_UP_BACK_MARGIN_MS));
        let follow_from = super::sql(follow_from_ms).map_err(unavailable)?;

        let mut follow_stmt = db
            .prepare(
                "SELECT event_id, device, CASE WHEN raw_event IS NULL THEN line ELSE '' END, raw_event, received_ms
                 FROM listening_events
                 WHERE account = ?1 AND event_id > ?2 AND is_start = 0 AND at_ms >= ?3
                 ORDER BY event_id ASC
                 LIMIT ?4",
            )
            .map_err(unavailable)?;
        let mut cursor_id = String::new();
        loop {
            if Instant::now() >= deadline {
                return Err(busy());
            }
            let mut count = 0i64;
            {
                let mut rows = follow_stmt
                    .query(params![account, cursor_id.as_str(), follow_from, PAGE_SIZE])
                    .map_err(unavailable)?;
                while let Some(row) = rows
                    .next()
                    .map_err(|error| if Instant::now() >= deadline { busy() } else { unavailable(error) })?
                {
                    if Instant::now() >= deadline {
                        return Err(busy());
                    }
                    cursor_id = row.get(0).map_err(unavailable)?;
                    count += 1;
                    if feed_row(&mut reader, row, 1, true)? == RowOutcome::Invalid {
                        invalid_rows = invalid_rows.saturating_add(1);
                    }
                }
            }
            if count < PAGE_SIZE {
                break;
            }
        }
    }

    Ok((reader.finish(), invalid_rows))
}

/// The zone and offset each of the account's recap Starts recorded, over its whole history.
pub(super) type LocalHints = Vec<(Option<String>, Option<i16>)>;

pub(super) fn local_hints(db: &Connection, account: i64, deadline: Instant) -> Result<LocalHints, Refusal> {
    let mut stmt = db
        .prepare(
            "SELECT at_ms, row_id, raw_event
             FROM listening_events
             WHERE account = ?1 AND is_start = 1 AND raw_event IS NOT NULL
               AND (at_ms < ?2 OR (at_ms = ?2 AND row_id < ?3))
             ORDER BY at_ms DESC, row_id DESC
             LIMIT ?4",
        )
        .map_err(unavailable)?;
    let mut cursor_at = i64::MAX;
    let mut cursor_row = i64::MAX;
    let mut samples = LocalHints::new();
    loop {
        if Instant::now() >= deadline {
            return Err(busy());
        }
        let mut count = 0i64;
        {
            let mut rows = stmt
                .query(params![account, cursor_at, cursor_row, PAGE_SIZE])
                .map_err(unavailable)?;
            while let Some(row) = rows
                .next()
                .map_err(|error| if Instant::now() >= deadline { busy() } else { unavailable(error) })?
            {
                if Instant::now() >= deadline {
                    return Err(busy());
                }
                cursor_at = row.get(0).map_err(unavailable)?;
                cursor_row = row.get(1).map_err(unavailable)?;
                count += 1;
                let raw: String = row.get(2).map_err(unavailable)?;
                if let Some(hint) = read_local_hint(&raw) {
                    samples.push(hint);
                }
            }
        }
        if count < PAGE_SIZE {
            break;
        }
    }
    Ok(samples)
}

pub(super) fn fallback_offset(samples: &LocalHints, asker_offset_min: i16) -> i16 {
    lookback::resolve_fallback_offset(
        samples.iter().map(|(z, o)| (z.as_deref(), *o)),
        asker_offset_min,
    )
}

fn feed_row(
    reader: &mut PlayReader,
    row: &rusqlite::Row<'_>,
    device_col: usize,
    follow_up: bool,
) -> Result<RowOutcome, Refusal> {
    let device_raw: i64 = row.get(device_col).map_err(unavailable)?;
    let Some(device) = u64::try_from(device_raw).ok().and_then(DeviceId::new) else {
        return Ok(RowOutcome::Invalid);
    };
    let line: String = row.get(device_col + 1).map_err(unavailable)?;
    let raw_event: Option<String> = row.get(device_col + 2).map_err(unavailable)?;
    let received_ms = row
        .get::<_, Option<i64>>(device_col + 3)
        .map_err(unavailable)?
        .and_then(|ms| u64::try_from(ms).ok());
    let stored = StoredRow {
        device,
        line: &line,
        raw_event: raw_event.as_deref(),
        received_ms,
    };
    Ok(if follow_up {
        reader.observe_for_started(stored)
    } else {
        reader.observe(stored)
    })
}
