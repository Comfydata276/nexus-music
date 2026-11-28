use std::num::NonZeroU64;

use nexus_core::{
    nexus::{
        account::{AccountId, DeviceId, read},
        line,
        record::{self, Cursor, Edit, Horizon, Key, Outcome, Page, Refused, Row, Version, WriteAnswer, WriteRequest},
        write::{Decision, Scope},
    },
    notes::KEEP_REMOVED,
};
use rusqlite::{OptionalExtension, Result, Transaction, params};
use serde::Deserialize;
use serde_json::value::RawValue;

use super::{Written, check_write_budget, invalid, receipts, sql, unsigned};
use crate::store::keeper::EXPIRED_PER_IDLE;

const PURGE_INTERVAL: i64 = 24 * 60 * 60;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptVersion {
    edit: Box<RawValue>,
    device: u64,
    restore: u64,
    number: NonZeroU64,
}

impl KeptVersion {
    fn version(self) -> Result<Version> {
        Ok(Version {
            edit: invalid(read(self.edit.get().as_bytes()))?,
            device: DeviceId::new(self.device).ok_or(rusqlite::Error::InvalidQuery)?,
            restore: self.restore,
            number: self.number,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum KeptOutcome {
    Winner(KeptVersion),
    Refused(Refused),
}

fn key(edit: &Edit) -> Result<Vec<u8>> {
    // A JSON tuple gives the parts independent boundaries, including for arbitrary
    // playlist and song ids. The key is always smaller than its validated edit.
    invalid(match edit.item().key() {
        Key::Pin(key) => serde_json::to_vec(&(0, key)),
        Key::Theme => serde_json::to_vec(&(1,)),
        Key::List(key) => serde_json::to_vec(&(2, key)),
        Key::Dates(list, song) => serde_json::to_vec(&(3, list, song)),
    })
}

pub fn state(tx: &Transaction<'_>, account: AccountId) -> Result<(u64, Horizon)> {
    tx.query_row(
        "SELECT revision, purged_revision, purged_changed_at FROM record_state WHERE account = ?1",
        [sql(account.get())?],
        |row| Ok((unsigned(row, 0)?, Horizon { revision: unsigned(row, 1)?, changed_at: row.get(2)? })),
    ).optional().map(Option::unwrap_or_default)
}

pub fn write(
    tx: &Transaction<'_>, scope: Scope, request: &WriteRequest, now: i64, kept_at: u64, budget: u64,
) -> Result<(Written<WriteAnswer>, bool)> {
    let identity = invalid(request.write.identity())?;
    let book = receipts::Book::load(tx, identity)?;
    let decision = book.decide(&identity, scope, kept_at);
    if let Decision::Previous(saved) = decision {
        let outcome = match invalid(serde_json::from_slice(&saved.outcome))? {
            KeptOutcome::Winner(version) => Outcome::Winner(version.version()?),
            KeptOutcome::Refused(reason) => Outcome::Refused(reason),
        };
        let answer = WriteAnswer { identity, floor: identity.number.get(), revision: saved.revision, outcome };
        return Ok((Written::new(answer, None), false));
    }

    let (mut revision, horizon) = state(tx, scope.account)?;
    let refused = match decision {
        Decision::ConflictingReuse => Some(Refused::ConflictingReuse),
        Decision::TooOld => Some(Refused::TooOld),
        Decision::New | Decision::Previous(_) => None,
    };
    if let Some(reason) = refused {
        let answer = WriteAnswer { identity, floor: book.floor, revision, outcome: Outcome::Refused(reason) };
        return Ok((Written::new(answer, None), false));
    }

    check_write_budget(tx, budget)?;
    let account = sql(scope.account.get())?;
    let key = key(&request.write.payload)?;
    let current = tx.query_row(
        "SELECT version FROM record_items WHERE account = ?1 AND key = ?2",
        params![account, key],
        |row| version(row.get_ref(0)?.as_blob()?),
    ).optional()?;
    let count = if current.is_none() {
        let count = tx.query_row("SELECT count(*) FROM record_items WHERE account = ?1", [account], |row| unsigned(row, 0))?;
        invalid(usize::try_from(count))?
    } else {
        0
    };
    let change = invalid(record::change(request, now, current.as_ref(), count, horizon))?;
    let mut notice = None;
    if change.store_winner {
        let Outcome::Winner(winner) = &change.outcome else { return Err(rusqlite::Error::InvalidQuery) };
        revision = revision.checked_add(1).ok_or(rusqlite::Error::InvalidQuery)?;
        let tombstone_at = winner.edit.item().gone().then_some(sql(kept_at)?);
        tx.execute(
            "INSERT INTO record_state (account, revision) VALUES (?1, ?2)
             ON CONFLICT (account) DO UPDATE SET revision = excluded.revision",
            params![account, sql(revision)?],
        )?;
        tx.execute(
            "INSERT INTO record_items (account, key, revision, version, changed_at, tombstone_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (account, key) DO UPDATE SET revision = excluded.revision,
                version = excluded.version, changed_at = excluded.changed_at, tombstone_at = excluded.tombstone_at",
            params![account, key, sql(revision)?, invalid(serde_json::to_vec(winner))?, winner.edit.changed_at(), tombstone_at],
        )?;
        notice = Some((line::Kind::Record, revision));
    }
    let outcome = change.outcome;
    receipts::remember(tx, identity, kept_at, revision, &invalid(serde_json::to_vec(&outcome))?)?;
    let answer = WriteAnswer { identity, floor: identity.number.get(), revision, outcome };
    Ok((Written::new(answer, notice), true))
}

fn version(bytes: &[u8]) -> Result<Version> {
    invalid(serde_json::from_slice::<KeptVersion>(bytes))?.version()
}

pub fn page(tx: &Transaction<'_>, account: AccountId, cursor: Cursor) -> Result<Page> {
    let (revision, horizon) = state(tx, account)?;
    let window = invalid(record::window(cursor, revision, horizon))?;
    let mut query = tx.prepare(
        "SELECT revision, version FROM record_items WHERE account = ?1 AND revision > ?2 AND revision <= ?3
         ORDER BY revision LIMIT ?4",
    )?;
    let rows = query.query_map(
        params![sql(account.get())?, sql(window.after)?, sql(window.through)?, record::PAGE_ROWS as i64 + 1],
        |row| Ok(Row {
            revision: NonZeroU64::new(unsigned(row, 0)?).ok_or(rusqlite::Error::InvalidQuery)?,
            version: version(row.get_ref(1)?.as_blob()?)?,
        }),
    )?.collect::<Result<Vec<_>>>()?;
    invalid(Page::from_rows(window, rows))
}

pub fn purge(tx: &Transaction<'_>, account: AccountId, now: i64) -> Result<Option<u64>> {
    let id = sql(account.get())?;
    let cutoff = now - KEEP_REMOVED;
    let due: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM record_items WHERE account = ?1 AND tombstone_at <= ?2)",
        params![id, cutoff - PURGE_INTERVAL], |row| row.get(0),
    )?;
    if !due {
        return Ok(None);
    }

    let max_changed_at: i64 = tx.query_row(
        "SELECT max(changed_at) FROM record_items WHERE account = ?1 AND tombstone_at <= ?2",
        params![id, cutoff], |row| row.get(0),
    )?;
    let mut delete = tx.prepare(
        "DELETE FROM record_items WHERE account = ?1 AND revision IN (
            SELECT revision FROM record_items WHERE account = ?1 AND tombstone_at <= ?2
            ORDER BY tombstone_at, revision LIMIT ?3
        )",
    )?;
    // One horizon for the day's cohort, even when it takes several SQL batches.
    // The account's item cap bounds the total work in this transaction.
    while delete.execute(params![id, cutoff, EXPIRED_PER_IDLE])? == EXPIRED_PER_IDLE as usize {}
    let revision = tx.query_row(
        "UPDATE record_state SET revision = revision + 1, purged_revision = revision + 1,
             purged_changed_at = max(purged_changed_at, ?2) WHERE account = ?1 RETURNING revision",
        params![id, max_changed_at], |row| unsigned(row, 0),
    )?;
    Ok(Some(revision))
}

pub fn expire(tx: &Transaction<'_>, now: i64) -> Result<bool> {
    let account = tx.query_row(
        "SELECT account FROM record_items WHERE tombstone_at <= ?1 ORDER BY tombstone_at, account LIMIT 1",
        [now - KEEP_REMOVED - PURGE_INTERVAL], |row| unsigned(row, 0),
    ).optional()?;
    let Some(account) = account else { return Ok(false) };
    let id = AccountId::new(account).ok_or(rusqlite::Error::InvalidQuery)?;
    Ok(purge(tx, id, now)?.is_some())
}
