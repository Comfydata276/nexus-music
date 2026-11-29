//! Bounded account-wide stats on a read-only WAL snapshot. The writer checks
//! authority on both sides, so a deletion or sign-out can fence a slow read.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Response};
use nexus_core::nexus::account::{self, Refusal, Reply, RequestHead};
use nexus_core::nexus::events::{self, stats};
use nexus_core::nexus::kept::{Access, Account, Fingerprint, SessionKind};
use nexus_core::nexus::proto::BackendId;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};

use super::{Calls, authenticated, bearer, busy, denied, finish, receipt, result, unavailable};
use crate::store::{data, keeper::Keeper};

const READ_TIME: Duration = Duration::from_secs(2);

struct Snapshot {
    path: PathBuf,
    backend: BackendId,
    restore: u64,
    account: u64,
    life: u64,
}

fn owner(keeper: &mut Keeper, head: &RequestHead, hash: &Fingerprint, now: u64) -> Result<(u64, Account), Refusal> {
    let (number, _, account, kind) = authenticated(keeper, head, hash, Access::ReadHistory, now)?;
    if kind != SessionKind::App {
        return Err(denied());
    }
    Ok((number, account))
}

pub(super) async fn overview(State(calls): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    let outcome = async {
        let hash = bearer(&calls, &headers)?;
        let request = account::read::<stats::Request>(&body).map_err(|_| Refusal::Malformed)?;
        let clock = calls.accounts.clock.clone();
        let head = RequestHead { speaks: request.head.speaks, restore: request.head.restore };
        let lookup = hash.clone();
        let snapshot = calls.accounts.desk.ask(move |keeper| {
            let (number, account) = owner(keeper, &head, &lookup, clock())?;
            Ok::<_, Refusal>(Snapshot {
                path: keeper.data().path().into(),
                backend: keeper.backend(),
                restore: keeper.restore(),
                account: number,
                life: account.state().life,
            })
        }).await??;

        let slot = calls.overview_slots.try_acquire_owned().map_err(|_| busy())?;
        let (number, life) = (snapshot.account, snapshot.life);
        let span = request.span;
        let overview = tokio::task::spawn_blocking(move || {
            let _slot = slot;
            snapshot.read(span)
        }).await.map_err(unavailable)??;

        let clock = calls.accounts.clock.clone();
        let head = request.head;
        calls.accounts.desk.ask(move |keeper| {
            let (current, account) = owner(keeper, &head, &hash, clock())?;
            if current != number || account.state().life != life {
                return Err(busy());
            }
            result(Reply::Done { result: overview, receipt: receipt(keeper, account.state())? }, account::encode)
        }).await?
    }.await;
    finish(outcome)
}

impl Snapshot {
    fn read(self, span: stats::Span) -> Result<stats::Overview, Refusal> {
        let deadline = Instant::now() + READ_TIME;
        let mut db = Connection::open_with_flags(&self.path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
            .map_err(unavailable)?;
        db.busy_timeout(Duration::from_millis(100)).map_err(unavailable)?;
        db.progress_handler(1_000, Some(move || Instant::now() >= deadline)).map_err(unavailable)?;
        let snapshot = db.transaction().map_err(unavailable)?;
        let meta = data::meta_of(&snapshot).map_err(unavailable)?;
        if meta.backend != self.backend || meta.restore != self.restore {
            return Err(Refusal::NotSignedIn(account::NotSignedIn::DataPutBack));
        }
        read(&snapshot, self.account, span, deadline)
    }
}

fn read(db: &Connection, account: u64, span: stats::Span, deadline: Instant) -> Result<stats::Overview, Refusal> {
    let account = super::sql(account).map_err(unavailable)?;
    let first = db.query_row(
        "SELECT at_ms FROM listening_events WHERE account = ?1 AND is_start = 1
         ORDER BY at_ms ASC, row_id ASC LIMIT 1",
        [account], |row| row.get::<_, i64>(0),
    ).optional().map_err(unavailable)?.map(|first| first as u64);

    // Select the period by the start time. Stops can arrive later or outside
    // the period. Join them by account, device and start ID. If a device sent
    // more than one known stop, use its largest heard time once.
    let mut statement = db.prepare(
        "WITH starts AS MATERIALIZED (
            SELECT event_id, device, at_ms, row_id, line FROM listening_events
            WHERE account = ?1 AND is_start = 1 AND at_ms >= ?2 AND at_ms < ?3
            ORDER BY at_ms DESC, row_id DESC LIMIT ?4
         ), heard AS MATERIALIZED (
            SELECT starts.event_id, MAX(json_extract(stop.line, '$.event.heard_ms')) AS ms
            FROM listening_events AS stop CROSS JOIN starts
            WHERE stop.account = ?1 AND stop.is_start = 0
              AND json_extract(stop.line, '$.event.kind') = 'stop'
              AND starts.event_id = json_extract(stop.line, '$.event.start')
              AND starts.device = stop.device
            GROUP BY starts.event_id
         )
         SELECT starts.line, heard.ms FROM starts LEFT JOIN heard USING(event_id)
         ORDER BY starts.at_ms DESC, starts.row_id DESC",
    ).map_err(unavailable)?;
    let from = super::sql(span.from_ms).map_err(unavailable)?;
    let before = super::sql(span.before_ms).map_err(unavailable)?;
    let mut rows = statement.query(params![account, from, before, stats::START_LIMIT as i64 + 1]).map_err(unavailable)?;
    let mut tally = stats::Tally::default();
    loop {
        let Some(row) = rows.next().map_err(|error| {
            if Instant::now() >= deadline { busy() } else { unavailable(error) }
        })? else { break };
        if Instant::now() >= deadline {
            return Err(busy());
        }
        let line: String = row.get(0).map_err(unavailable)?;
        let event = events::Placed::read(line.as_bytes()).map_err(unavailable)?;
        let heard_ms = row.get::<_, Option<u32>>(1).map_err(unavailable)?;
        tally.observe(event.record(), heard_ms);
    }
    Ok(tally.finish(first))
}
