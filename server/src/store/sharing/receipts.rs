//! Scope and immutable reply metadata in SQLite. The backend is implicit in the
//! data file. A new receipt's original floor is its number, even across gaps.

use nexus_core::nexus::write::{self, Decision, Identity, Operation, Scope, StoredReceipt};
use rusqlite::{OptionalExtension, Result, Transaction, params};

use super::{sql, unsigned};

pub struct Book {
    pub floor: u64,
    saved: Option<StoredReceipt<Reply>>,
}

pub struct Reply {
    pub revision: u64,
    pub outcome: Vec<u8>,
}

fn operation(operation: Operation) -> i64 {
    match operation {
        Operation::Record => 0,
        Operation::Queue => 1,
    }
}

impl Book {
    pub fn load(tx: &Transaction<'_>, identity: Identity) -> Result<Self> {
        let account = sql(identity.scope.account.get())?;
        let device = sql(identity.scope.device.get())?;
        let restore = sql(identity.scope.restore)?;
        let floor = tx.query_row(
            "SELECT floor FROM sharing_floors WHERE account = ?1 AND device = ?2 AND restore = ?3",
            params![account, device, restore],
            |row| row.get::<_, [u8; 8]>(0).map(u64::from_be_bytes),
        ).optional()?.unwrap_or(0);
        let saved = tx.query_row(
            "SELECT operation, digest, committed_at, revision, outcome FROM sharing_receipts
             WHERE account = ?1 AND device = ?2 AND restore = ?3 AND number = ?4",
            params![account, device, restore, identity.number.get().to_be_bytes()],
            |row| {
                let operation = match row.get::<_, i64>(0)? {
                    0 => Operation::Record,
                    1 => Operation::Queue,
                    _ => return Err(rusqlite::Error::InvalidQuery),
                };
                Ok(StoredReceipt {
                    identity: Identity { operation, digest: row.get(1)?, ..identity },
                    committed_at: unsigned(row, 2)?,
                    outcome: Reply { revision: unsigned(row, 3)?, outcome: row.get(4)? },
                })
            },
        ).optional()?;
        Ok(Self { floor, saved })
    }

    pub fn decide(&self, identity: &Identity, scope: Scope, now: u64) -> Decision<'_, Reply> {
        write::decide(identity, scope, self.floor, self.saved.as_ref(), now)
    }
}

pub fn remember(tx: &Transaction<'_>, identity: Identity, now: u64, revision: u64, outcome: &[u8]) -> Result<()> {
    let scope = identity.scope;
    let account = sql(scope.account.get())?;
    let device = sql(scope.device.get())?;
    let restore = sql(scope.restore)?;
    let number = identity.number.get().to_be_bytes();
    let advanced = tx.execute(
        "INSERT INTO sharing_floors (account, device, restore, floor) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (account, device, restore) DO UPDATE SET floor = excluded.floor WHERE excluded.floor > floor",
        params![account, device, restore, number],
    )?;
    if advanced != 1 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    tx.execute(
        "INSERT INTO sharing_receipts (account, device, restore, number, operation, digest, committed_at, revision, outcome)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![account, device, restore, number, operation(identity.operation), identity.digest, sql(now)?, sql(revision)?, outcome],
    )?;
    Ok(())
}

pub fn expire(tx: &Transaction<'_>, now: i64) -> Result<bool> {
    let cutoff = now - write::RECEIPT_SECONDS as i64;
    let removed = tx.execute(
        "DELETE FROM sharing_receipts WHERE (account, device, restore, number) IN (
            SELECT account, device, restore, number FROM sharing_receipts
            WHERE committed_at <= ?1 ORDER BY committed_at LIMIT ?2
         )",
        params![cutoff, crate::store::keeper::EXPIRED_PER_IDLE],
    )?;
    Ok(removed > 0)
}
