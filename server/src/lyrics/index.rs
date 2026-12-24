//! A disposable, private SQLite file. Never attach it to the account database.
//! Only the worker writes. Each read sees one complete snapshot of text and postings.
use std::{collections::BTreeSet, fs, path::Path, time::Duration};

use nexus_core::nexus::lyrics;
use rusqlite::{Connection, Error, OpenFlags, OptionalExtension, Result, params};

use crate::store::{data, private};
use nexus_core::library::Stamp;

/// (0.x called its own `lyrics-index.db`.)
const FILE: &str = "lyric-search.db";
const MARK: i64 = 0x4e584c59; // NXLY
// High half is the cache schema and SQLite tokeniser, low half the shared folding.
const VERSION: i64 = (2 << 16) | lyrics::WORD_VERSION as i64;
pub const MAX_BODY: usize = 128 * 1024;
pub const MAX_SONGS: usize = 100_000;

pub struct Index(Connection);

pub fn bytes(dir: &Path) -> u64 {
    ["", "-wal", "-shm"].iter()
        .filter_map(|suffix| fs::symlink_metadata(dir.join(format!("{FILE}{suffix}"))).ok())
        .filter(|m| m.is_file()).map(|m| m.len()).fold(0, u64::saturating_add)
}

#[derive(Default, Clone, serde::Serialize)]
pub struct Counts {
    pub total: u64,
    pub indexed: u64,
    pub pending: u64,
    pub missing: u64,
    pub skipped: u64,
}

pub struct Due {
    pub id: String,
    pub added: u64,
}

// SQLite integers are signed. Reject an out-of-range deadline or a
// negative value from a damaged cache instead of wrapping either one.
fn sql_time(seconds: u64) -> Result<i64> {
    i64::try_from(seconds).map_err(|err| Error::ToSqlConversionFailure(Box::new(err)))
}

fn number(row: &rusqlite::Row<'_>, column: usize) -> Result<u64> {
    let value: i64 = row.get(column)?;
    u64::try_from(value).map_err(|_| Error::IntegralValueOutOfRange(column, value))
}

fn connection(dir: &Path, flags: OpenFlags) -> Result<Connection> {
    let db = data::connect(&dir.join(FILE), flags)?;
    db.busy_timeout(Duration::from_millis(20))?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA cache_size=-8192;")?;
    Ok(db)
}

fn compatible(db: &Connection) -> Result<bool> {
    db.query_row("PRAGMA user_version", [], |r| Ok(r.get::<_, i64>(0)? == VERSION))
}

pub fn reader(dir: &Path, source: &str) -> Result<Connection> {
    let db = connection(dir, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.execute_batch("BEGIN")?;
    if !compatible(&db)? || !db.query_row("SELECT source=?1 FROM library", [source], |r| r.get::<_, bool>(0))? {
        return Err(Error::InvalidQuery);
    }
    Ok(db)
}

impl Index {
    pub fn open(dir: &Path, source: &str) -> Result<Self> {
        let path = dir.join(FILE);
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let file = dir.join(format!("{FILE}{suffix}"));
            match fs::symlink_metadata(&file) {
                Ok(meta) if meta.is_file() => private::file(&file).map_err(|_| Error::InvalidPath(file))?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                _ => return Err(Error::InvalidPath(file)),
            }
        }
        if !path.exists() { private::create(&path).map_err(|_| Error::InvalidPath(path.clone()))?; }
        let mut db = connection(dir, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        let mark: i64 = db.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        if mark != MARK && (mark != 0 || db.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get::<_, i64>(0))? != 0) {
            return Err(Error::InvalidQuery);
        }
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
            PRAGMA max_page_count=32768; PRAGMA journal_size_limit=8388608;")?;
        let tx = db.transaction()?;
        if mark == 0 || !compatible(&tx)? {
            if mark == MARK {
                // Only our own cache. If any step fails, keep the previous file intact.
                tx.execute_batch("DROP TABLE matches; DROP TABLE songs; DROP TABLE library;")?;
            }
            tx.pragma_update(None, "application_id", MARK)?;
            tx.pragma_update(None, "user_version", VERSION)?;
            tx.execute_batch("
                CREATE TABLE library(source TEXT NOT NULL, stamp TEXT NOT NULL, counted INTEGER NOT NULL,
                    checked INTEGER NOT NULL);
                CREATE TABLE songs(id TEXT NOT NULL UNIQUE, body TEXT, added INTEGER NOT NULL,
                    due INTEGER NOT NULL, state TEXT NOT NULL);
                CREATE INDEX by_due ON songs(due);
                CREATE VIRTUAL TABLE matches USING fts5(body,content='',contentless_delete=1,
                    tokenize='unicode61 remove_diacritics 2');")?;
            tx.execute("INSERT INTO library VALUES(?1,'',0,0)", [source])?;
        } else if !tx.query_row("SELECT source=?1 FROM library", [source], |r| r.get::<_, bool>(0))? {
            tx.execute("DELETE FROM matches", [])?;
            tx.execute("DELETE FROM songs", [])?;
            tx.execute("UPDATE library SET source=?1,stamp='',counted=0,checked=0", [source])?;
        }
        tx.commit()?;
        Ok(Self(db))
    }

    /// The library as it was last listed, and when that was. It may count more recordings than
    /// there are songs here, where one's ID could not be used.
    pub fn stamp(&self) -> Result<(Stamp, u64)> {
        self.0.query_row("SELECT counted,stamp,checked FROM library", [], |r| {
            let changed_ms = r.get::<_, String>(1)?.parse().unwrap_or(0);
            Ok((Stamp { count: number(r, 0)?, changed_ms }, number(r, 2)?))
        })
    }

    /// The caller has met every recording `shelf` counts before this point.
    pub fn reconcile(&mut self, ids: &BTreeSet<String>, shelf: Stamp, now: u64) -> Result<()> {
        let now = sql_time(now)?;
        let tx = self.0.transaction()?;
        let known = tx.prepare("SELECT id FROM songs")?
            .query_map([], |r| r.get::<_, String>(0))?.collect::<Result<BTreeSet<_>>>()?;
        {
            let mut drop_words = tx.prepare("DELETE FROM matches WHERE rowid=(SELECT rowid FROM songs WHERE id=?1 AND body IS NOT NULL)")?;
            let mut remove = tx.prepare("DELETE FROM songs WHERE id=?1")?;
            for id in known.difference(ids) {
                drop_words.execute([id])?;
                remove.execute([id])?;
            }
            let mut add = tx.prepare("INSERT INTO songs VALUES(?1,NULL,?2,0,'pending')")?;
            for id in ids.difference(&known) { add.execute(params![id, now])?; }
        }
        tx.execute("UPDATE library SET stamp=?1,counted=?2,checked=?3", params![shelf.changed_ms.to_string(), shelf.count as i64, now])?;
        tx.commit()
    }

    pub fn next(&self, now: u64) -> Result<Option<Due>> {
        self.0.query_row("SELECT id,added FROM songs WHERE due<=?1 ORDER BY due,rowid LIMIT 1",
            [sql_time(now)?], |r| Ok(Due { id: r.get(0)?, added: number(r, 1)? })).optional()
    }

    /// A failed read is never interpreted as a lyric disappearing.
    pub fn skip(&self, id: &str, due: u64) -> Result<()> {
        self.0.execute("UPDATE songs SET due=?1,state='skipped' WHERE id=?2", params![sql_time(due)?, id])?;
        Ok(())
    }

    pub fn put(&mut self, id: &str, text: Option<&str>, now: u64, due: u64) -> Result<()> {
        if text.is_some_and(|s| s.len() > MAX_BODY) || due <= now { return Err(Error::InvalidQuery); }
        let tx = self.0.transaction()?;
        let (row, had): (i64, bool) = tx.query_row(
            "SELECT rowid,body IS NOT NULL FROM songs WHERE id=?1", [id],
            |r| Ok((r.get(0)?, r.get(1)?)))?;
        // A rebuild must restore missing or stale postings even if the lyrics are identical.
        if had { tx.execute("DELETE FROM matches WHERE rowid=?1", [row])?; }
        if let Some(text) = text {
            tx.execute("INSERT INTO matches(rowid,body) VALUES(?1,?2)", params![row, lyrics::words(text).join(" ")])?;
        }
        let state = if text.is_some() { "indexed" } else { "missing" };
        tx.execute("UPDATE songs SET body=?1,due=?2,state=?3 WHERE rowid=?4", params![text, sql_time(due)?, state, row])?;
        tx.commit()
    }

    pub fn rebuild(&mut self) -> Result<()> {
        let tx = self.0.transaction()?;
        tx.execute("UPDATE songs SET due=1,state='pending'", [])?;
        tx.execute("UPDATE library SET checked=0", [])?;
        tx.commit()
    }

    pub fn counts(&self) -> Result<Counts> {
        self.0.query_row("SELECT count(*),count(*) FILTER(WHERE state='indexed'),
            count(*) FILTER(WHERE state='pending'),count(*) FILTER(WHERE state='missing'),
            count(*) FILTER(WHERE state='skipped') FROM songs", [],
            |r| Ok(Counts {
                total: number(r, 0)?, indexed: number(r, 1)?, pending: number(r, 2)?,
                missing: number(r, 3)?, skipped: number(r, 4)?,
            }))
    }
}
