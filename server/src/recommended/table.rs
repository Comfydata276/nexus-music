//! The sets, in a file of its own beside the data (`recommended.db`): one row for a playlist of a
//! person, with the songs shown, the spare ones, which songs the playlist had when the set was
//! made, and when that was. **Nothing of what anybody played.**
//!
//! It can be thrown away: then there is no set yet for any playlist, and the next opening makes
//! one. It is not in the nightly copies. The main data does not know of it, so either may be
//! older than the other: rows of people and playlists that are not there any more are dropped
//! ([`Table::people`], [`Table::playlists`]).

use std::path::Path;

use nexus_core::nexus::recommended::set::Set;
use rusqlite::{Connection, Error, OptionalExtension, Result, Row, params};

use crate::store::cache;

pub const FILE: &str = "recommended.db";
const MARK: i64 = 0x4e58_5243; // NXRC
/// Another number and it starts anew.
const VERSION: i64 = 1;
/// No set is kept longer than this after it was made. An opening makes a new one after a week,
/// so nobody has opened that playlist since.
pub const KEPT_MS: u64 = 90 * 24 * 60 * 60 * 1000;
/// For so many playlists of one person; past it the oldest set goes.
const PLAYLISTS_MAX: i64 = 1_000;

pub struct Table(Connection);

fn sql(number: u64) -> Result<i64> { i64::try_from(number).map_err(|error| Error::ToSqlConversionFailure(error.into())) }

fn text(ids: &[String]) -> Result<String> { serde_json::to_string(ids).map_err(|error| Error::ToSqlConversionFailure(error.into())) }

fn bytes(basis: &[u64]) -> Vec<u8> { basis.iter().flat_map(|number| number.to_be_bytes()).collect() }

/// None: the row does not read as a set.
fn set(row: &Row<'_>) -> Result<Option<Set>> {
    let ids = |column: usize| Ok::<_, Error>(serde_json::from_str::<Vec<String>>(&row.get::<_, String>(column)?).ok());
    let bytes: Vec<u8> = row.get(2)?;
    let made: i64 = row.get(3)?;
    let (basis, []) = bytes.as_chunks::<8>() else { return Ok(None) };
    let (Some(songs), Some(spare), Ok(made_ms)) = (ids(0)?, ids(1)?, u64::try_from(made)) else { return Ok(None) };
    Ok(Some(Set { songs, spare, basis: basis.iter().map(|number| u64::from_be_bytes(*number)).collect(), made_ms }))
}

impl Table {
    pub fn open(dir: &Path) -> Result<Self> {
        let (mut db, ours) = cache::open(dir, FILE, MARK)?;
        // What is deleted is a person's: nothing of it stays in the file.
        db.execute_batch("PRAGMA secure_delete=ON;")?;
        let tx = db.transaction()?;
        let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if !ours || version != VERSION {
            tx.pragma_update(None, "application_id", MARK)?;
            tx.pragma_update(None, "user_version", VERSION)?;
            tx.execute_batch("DROP TABLE IF EXISTS sets;")?;
        }
        tx.execute_batch("CREATE TABLE IF NOT EXISTS sets(account INTEGER NOT NULL, playlist TEXT NOT NULL, songs TEXT NOT NULL,
            spare TEXT NOT NULL, basis BLOB NOT NULL, made INTEGER NOT NULL, PRIMARY KEY(account,playlist));")?;
        tx.commit()?;
        Ok(Self(db))
    }

    pub fn get(&self, account: u64, playlist: &str) -> Result<Option<Set>> {
        self.0.prepare_cached("SELECT songs,spare,basis,made FROM sets WHERE account=?1 AND playlist=?2")?
            .query_row(params![sql(account)?, playlist], set).optional().map(Option::flatten)
    }

    pub fn put(&mut self, account: u64, playlist: &str, set: &Set, now_ms: u64) -> Result<()> {
        let account = sql(account)?;
        let tx = self.0.transaction()?;
        tx.execute("INSERT INTO sets VALUES(?1,?2,?3,?4,?5,?6)
            ON CONFLICT DO UPDATE SET songs=excluded.songs,spare=excluded.spare,basis=excluded.basis,made=excluded.made",
            params![account, playlist, text(&set.songs)?, text(&set.spare)?, bytes(&set.basis), sql(set.made_ms)?])?;
        tx.execute("DELETE FROM sets WHERE made<?1", [sql(now_ms.saturating_sub(KEPT_MS))?])?;
        tx.execute("DELETE FROM sets WHERE account=?1 AND playlist IN
            (SELECT playlist FROM sets WHERE account=?1 ORDER BY made DESC,playlist LIMIT -1 OFFSET ?2)", [account, PLAYLISTS_MAX])?;
        tx.commit()
    }

    pub fn forget(&self, account: u64, playlist: &str) -> Result<()> {
        self.0.execute("DELETE FROM sets WHERE account=?1 AND playlist=?2", params![sql(account)?, playlist]).map(drop)
    }

    /// These are all the playlists this person has: the others' rows go.
    pub fn playlists(&self, account: u64, all: &[String]) -> Result<()> {
        self.0.execute("DELETE FROM sets WHERE account=?1 AND playlist NOT IN (SELECT value FROM json_each(?2))", params![sql(account)?, text(all)?]).map(drop)
    }

    /// These are all the people there are: the others' rows go, and whatever is too old.
    pub fn people(&self, all: &[u64], now_ms: u64) -> Result<()> {
        let all = serde_json::to_string(all).map_err(|error| Error::ToSqlConversionFailure(error.into()))?;
        self.0.execute("DELETE FROM sets WHERE account NOT IN (SELECT value FROM json_each(?1)) OR made<?2",
            params![all, sql(now_ms.saturating_sub(KEPT_MS))?]).map(drop)
    }
}

#[cfg(test)]
mod tests;
