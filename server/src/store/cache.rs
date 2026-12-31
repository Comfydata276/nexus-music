//! Files beside the data that can be made again: the lyric index and the list of what sound each
//! file holds. Never attached to the account database, private like everything else, and with a
//! mark of their own, so that a file that is something else is never written over.

use std::{fs, path::{Path, PathBuf}, time::Duration};

use rusqlite::{Connection, Error, OpenFlags, Result};

use super::{data, private};

const COMPANIONS: [&str; 4] = ["", "-wal", "-shm", "-journal"];

fn all(dir: &Path, name: &str) -> [PathBuf; 4] { COMPANIONS.map(|end| dir.join(format!("{name}{end}"))) }

pub fn bytes(dir: &Path, name: &str) -> u64 {
    all(dir, name)[..3].iter().filter_map(|file| fs::symlink_metadata(file).ok())
        .filter(|meta| meta.is_file()).map(|meta| meta.len()).fold(0, u64::saturating_add)
}

pub fn connection(dir: &Path, name: &str, flags: OpenFlags) -> Result<Connection> {
    let db = data::connect(&dir.join(name), flags)?;
    db.busy_timeout(Duration::from_millis(20))?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA cache_size=-8192;")?;
    Ok(db)
}

/// To write in, made if it is not there. Whether it has the mark already: if not, it is empty.
pub fn open(dir: &Path, name: &str, mark: i64) -> Result<(Connection, bool)> {
    let path = dir.join(name);
    for file in all(dir, name) {
        match fs::symlink_metadata(&file) {
            Ok(meta) if meta.is_file() => private::file(&file).map_err(|_| Error::InvalidPath(file))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err(Error::InvalidPath(file)),
        }
    }
    if !path.exists() { private::create(&path).map_err(|_| Error::InvalidPath(path.clone()))?; }
    let db = connection(dir, name, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let found: i64 = db.query_row("PRAGMA application_id", [], |r| r.get(0))?;
    if found != mark && (found != 0 || db.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get::<_, i64>(0))? != 0) {
        return Err(Error::InvalidQuery);
    }
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
        PRAGMA max_page_count=32768; PRAGMA journal_size_limit=8388608;")?;
    Ok((db, found == mark))
}

/// A damaged one is deleted, and the next `open` makes a new one: for a file with rows of people,
/// which nothing would clear any more from one that is only out of the way.
pub fn remove(dir: &Path, name: &str) -> std::io::Result<()> {
    for end in ["-wal", "-shm", "-journal", ""] {
        match fs::remove_file(dir.join(format!("{name}{end}"))) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

/// A damaged one goes out of the way, in the place of the last that did, and the next `open`
/// makes a new one.
pub fn set_aside(dir: &Path, name: &str) -> std::io::Result<()> {
    for end in ["-wal", "-shm", "-journal", ""] {
        match fs::rename(dir.join(format!("{name}{end}")), dir.join(format!("{name}.damaged{end}"))) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}
