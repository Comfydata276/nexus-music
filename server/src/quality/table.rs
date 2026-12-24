//! What is known of the sound in each file, in a file of its own beside the data
//! (`song-quality.db`): it can be thrown away and is then made again. Only the worker writes.
//!
//! Every change gets the next number, so that an app that has everything up to one number asks
//! only for what came after it. What went from the library is not said: an app looks up the
//! songs of its own copy, and there they are gone too.

use std::{collections::HashMap, path::Path};

use nexus_core::{library::Stamp, nexus::quality::{Answer, MAX_KINDS, MAX_SONGS, Quality, Song}};
use rusqlite::{Connection, Error, OpenFlags, OptionalExtension, Result, Row, Transaction, params};

use super::{facts::Fact, list::File};
use crate::{accounts::setup::random, store::cache};

pub const FILE: &str = "song-quality.db";
const MARK: i64 = 0x4e58_5351; // NXSQ
/// Of the table, and of the rules by which facts are made: another number and it starts anew.
const VERSION: i64 = 1;
/// Room for the ids in one answer; the rest of it is for the kinds and the numbers.
const IDS_BYTES: usize = 128 * 1024;

pub struct Table(Connection);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Listed {
    pub stamp: Stamp,
    /// When something was last listed, and when all of it was, in seconds.
    pub at: u64,
    pub whole_at: u64,
}

/// A file whose own header is to be read.
#[derive(Debug, PartialEq, Eq)]
pub struct Due { pub recording: String, pub size: u64, pub album: u64, pub tries: u32 }

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Counts { pub files: u64, pub known: u64, pub waiting: u64 }

fn sql(number: u64) -> Result<i64> { i64::try_from(number).map_err(|error| Error::ToSqlConversionFailure(error.into())) }

fn number(row: &Row<'_>, column: usize) -> Result<u64> {
    let value: i64 = row.get(column)?;
    u64::try_from(value).map_err(|_| Error::IntegralValueOutOfRange(column, value))
}

fn quality(row: &Row<'_>, from: usize) -> Result<Quality> {
    Ok(Quality {
        format: row.get::<_, Option<String>>(from)?.map(Into::into), hz: row.get(from + 1)?, bits: row.get(from + 2)?, lossless: row.get(from + 3)?,
    })
}

fn ready(db: &Connection) -> Result<bool> { db.query_row("PRAGMA user_version", [], |row| Ok(row.get::<_, i64>(0)? == VERSION)) }

/// Puts down what is known of a file, under a new number if that is something else than before.
fn say(tx: &Transaction<'_>, recording: &str, size: i64, now: &Quality) -> Result<()> {
    let before = tx.prepare("SELECT format,hz,bits,lossless FROM files WHERE recording=?1 AND size=?2")?
        .query_row(params![recording, size], |row| quality(row, 0))?;
    if before == *now { return Ok(()); }
    let next: i64 = tx.prepare("UPDATE list SET last=last+1 RETURNING last")?.query_row([], |row| row.get(0))?;
    tx.prepare("UPDATE files SET format=?3,hz=?4,bits=?5,lossless=?6,told=?7 WHERE recording=?1 AND size=?2")?
        .execute(params![recording, size, now.format.as_deref(), now.hz, now.bits, now.lossless, next]).map(drop)
}

impl Table {
    /// `source`: whose library it is about. The list of another is thrown away.
    pub fn open(dir: &Path, source: &str) -> Result<Self> {
        let (mut db, ours) = cache::open(dir, FILE, MARK)?;
        let tx = db.transaction()?;
        let same = ours && ready(&tx)? && tx.query_row("SELECT source=?1 FROM list", [source], |row| row.get(0))?;
        if !same {
            tx.pragma_update(None, "application_id", MARK)?;
            tx.pragma_update(None, "user_version", VERSION)?;
            tx.execute_batch("
                DROP TABLE IF EXISTS files; DROP TABLE IF EXISTS list;
                CREATE TABLE list(name TEXT NOT NULL, source TEXT NOT NULL, last INTEGER NOT NULL, pass INTEGER NOT NULL,
                    counted INTEGER NOT NULL, changed INTEGER NOT NULL, at INTEGER NOT NULL, whole_at INTEGER NOT NULL);
                CREATE TABLE files(recording TEXT NOT NULL, size INTEGER NOT NULL, album INTEGER NOT NULL, mark TEXT NOT NULL,
                    format TEXT, hz INTEGER, bits INTEGER, lossless INTEGER, told INTEGER NOT NULL DEFAULT 0,
                    seen INTEGER NOT NULL, due INTEGER, tries INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(recording,size)) WITHOUT ROWID;
                CREATE INDEX by_told ON files(told) WHERE told>0;
                CREATE INDEX by_due ON files(due) WHERE due IS NOT NULL;")?;
            let name = random::<8>().ok_or(Error::InvalidQuery)?.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
            tx.execute("INSERT INTO list VALUES(?1,?2,0,0,0,0,0,0)", [&name, source])?;
        }
        tx.commit()?;
        Ok(Self(db))
    }

    pub fn listed(&self) -> Result<Listed> {
        self.0.query_row("SELECT counted,changed,at,whole_at FROM list", [], |row| {
            Ok(Listed { stamp: Stamp { count: number(row, 0)?, changed_ms: number(row, 1)? }, at: number(row, 2)?, whole_at: number(row, 3)? })
        })
    }

    /// All of the list is about to be read.
    pub fn begin_whole(&self) -> Result<()> { self.0.execute("UPDATE list SET pass=pass+1", []).map(drop) }

    /// Takes in a page. How many files on it are new or other than they were.
    pub fn take(&mut self, files: &[File]) -> Result<usize> {
        let tx = self.0.transaction()?;
        let pass: i64 = tx.query_row("SELECT pass FROM list", [], |row| row.get(0))?;
        let mut changed = 0;
        for file in files {
            let size = sql(file.size)?;
            let same = tx.prepare("UPDATE files SET seen=?3 WHERE recording=?1 AND size=?2 AND mark=?4")?
                .execute(params![file.recording, size, pass, file.mark])? == 1;
            if same { continue; }
            changed += 1;
            // What was known stays until the file has been read again: often only a tag was changed.
            let due = matches!(file.fact, Fact::Header).then_some(0);
            tx.prepare("INSERT INTO files(recording,size,album,mark,seen,due) VALUES(?1,?2,?3,?4,?5,?6)
                ON CONFLICT DO UPDATE SET album=excluded.album,mark=excluded.mark,seen=excluded.seen,due=excluded.due,tries=0")?
                .execute(params![file.recording, size, sql(file.album)?, file.mark, pass, due])?;
            match &file.fact {
                Fact::Known(known) => say(&tx, &file.recording, size, known)?,
                Fact::Nothing => say(&tx, &file.recording, size, &Quality::default())?,
                Fact::Header => {}
            }
        }
        tx.commit()?;
        Ok(changed)
    }

    /// The list was read, as far as it had to be. After the whole of it, what was not met twice
    /// running is gone: once may be a page that moved as it was read.
    pub fn done(&mut self, stamp: Stamp, now: u64, whole: bool) -> Result<()> {
        let tx = self.0.transaction()?;
        tx.execute("UPDATE list SET counted=?1,changed=?2,at=?3", params![sql(stamp.count)?, sql(stamp.changed_ms)?, sql(now)?])?;
        if whole {
            tx.execute("UPDATE list SET whole_at=?1", [sql(now)?])?;
            tx.execute("DELETE FROM files WHERE seen<(SELECT pass FROM list)-1", [])?;
        }
        tx.commit()
    }

    pub fn next(&self, now: u64) -> Result<Option<Due>> {
        self.0.prepare("SELECT recording,size,album,tries FROM files WHERE due<=?1 ORDER BY due,recording LIMIT 1")?
            .query_row([sql(now)?], |row| Ok(Due { recording: row.get(0)?, size: number(row, 1)?, album: number(row, 2)?, tries: row.get(3)? })).optional()
    }

    pub fn next_due(&self) -> Result<Option<u64>> {
        self.0.query_row("SELECT min(due) FROM files WHERE due IS NOT NULL", [], |row| row.get::<_, Option<i64>>(0)).map(|due| due.map(|due| due.max(0) as u64))
    }

    /// Its header was read. None: it does not say, and is not asked again until it changes.
    pub fn read(&mut self, due: &Due, found: Option<&Quality>) -> Result<()> {
        let size = sql(due.size)?;
        let tx = self.0.transaction()?;
        say(&tx, &due.recording, size, found.unwrap_or(&Quality::default()))?;
        tx.execute("UPDATE files SET due=NULL,tries=0 WHERE recording=?1 AND size=?2", params![due.recording, size])?;
        tx.commit()
    }

    /// It could not be had now.
    pub fn later(&self, due: &Due, at: u64) -> Result<()> {
        self.0.execute("UPDATE files SET due=?3,tries=tries+1 WHERE recording=?1 AND size=?2", params![due.recording, sql(due.size)?, sql(at)?]).map(drop)
    }

    pub fn counts(&self) -> Result<Counts> {
        self.0.query_row("SELECT count(*),count(format),count(due) FROM files", [], |row| Ok(Counts { files: number(row, 0)?, known: number(row, 1)?, waiting: number(row, 2)? }))
    }
}

/// What an app is told that has everything of `list` up to `after`.
pub fn after(dir: &Path, source: &str, list: Option<&str>, after: u64) -> Result<Answer> {
    let db = cache::connection(dir, FILE, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    // One look at it, whatever the worker writes meanwhile.
    db.execute_batch("BEGIN")?;
    if !ready(&db)? { return Err(Error::InvalidQuery); }
    let name: String = db.query_row("SELECT name FROM list WHERE source=?1", [source], |row| row.get(0))?;
    let from = if list == Some(&name) { after.min(i64::MAX as u64) } else { 0 };
    let mut answer = Answer { list: name, upto: from, more: false, kinds: Vec::new(), songs: Vec::new() };
    let mut places: HashMap<Quality, u32> = HashMap::new();
    let mut ids = 0;
    let mut select = db.prepare("SELECT recording,size,told,format,hz,bits,lossless FROM files WHERE told>?1 ORDER BY told LIMIT ?2")?;
    let mut rows = select.query(params![sql(from)?, MAX_SONGS as i64 + 1])?;
    while let Some(row) = rows.next()? {
        let (recording, kind) = (row.get::<_, String>(0)?, quality(row, 3)?);
        ids += recording.len();
        let known = places.get(&kind).copied();
        if answer.songs.len() == MAX_SONGS || ids > IDS_BYTES || known.is_none() && places.len() == MAX_KINDS {
            answer.more = true;
            break;
        }
        let place = known.unwrap_or_else(|| {
            let place = answer.kinds.len() as u32;
            answer.kinds.push(kind.clone());
            places.insert(kind, place);
            place
        });
        answer.upto = number(row, 2)?;
        answer.songs.push(Song(recording, number(row, 1)?, place));
    }
    Ok(answer)
}

#[cfg(test)]
pub(super) mod tests;
