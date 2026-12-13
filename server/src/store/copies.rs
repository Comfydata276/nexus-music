//! The backend's own copies of its data (design 13.4): **one every night, made by SQLite's
//! own way of copying a database in use, seven kept**; and one made before the data's form is
//! changed, and one of the data a put-back replaced. The nightly job retires
//! a pre-migration copy seven nights after it was made.
//!
//! - **In `NEXUS_DATA/copies`.** (The design does not say where. They are data: the store
//!   kept apart must hold nothing of the data, and the owner's own backup of the data folder
//!   then holds them too.)
//! - **Whole or not there:** each is made under a name of its own, checked by SQLite, made
//!   lasting, and only then given its name. A copy is one file, with nothing written ahead.
//! - **Made while the backend writes**, from a read of its own, in one step: SQLite gives the
//!   copy one moment of the data, with every step before it and none after.
//! - **Numbered as they are made**, and the seven with the highest numbers are kept, so that a
//!   clock set back can neither keep a copy from being made nor have the newest pruned.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::Connection;
use rusqlite::backup::{Backup, StepResult};

use crate::store::crash;
use crate::store::data::{self, why};

/// The folder's name inside `NEXUS_DATA`.
pub const FOLDER: &str = "copies";
/// How many nightly copies are kept.
pub const KEPT: usize = 7;
/// A night.
pub const EVERY_MS: u64 = 24 * 60 * 60 * 1000;
/// How often the program looks whether a copy is due.
pub const LOOK_EVERY: Duration = Duration::from_secs(10 * 60);
const MAKING: &str = ".making-";
const NIGHTLY: &str = "nightly-";
const BEFORE_FORM: &str = "before-form-";

/// A nightly copy: its number, and the time it was made at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Copy {
    pub number: u64,
    pub made_at: u64,
    pub path: PathBuf,
}

pub fn folder(data: &Path) -> PathBuf {
    data.join(FOLDER)
}

fn read_name(name: &str) -> Option<(u64, u64)> {
    let rest = name.strip_prefix(NIGHTLY)?.strip_suffix(".db")?;
    let (number, made_at) = rest.split_once('-')?;
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(number) || !digits(made_at) {
        return None;
    }
    Some((number.parse().ok()?, made_at.parse().ok()?))
}

/// The nightly copies there are, the newest (by number) last.
pub fn list(data: &Path) -> Vec<Copy> {
    let mut found: Vec<Copy> = fs::read_dir(folder(data))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let (number, made_at) = read_name(name.to_str()?)?;
            Some(Copy { number, made_at, path: entry.path() })
        })
        .collect();
    found.sort_by_key(|copy| copy.number);
    found
}

/// Whether a nightly copy is due at `now`: none yet; the newest made a night or more ago; or
/// the newest made at a time still to come (the clock was set back).
pub fn due(data: &Path, now: u64) -> bool {
    match list(data).last() {
        None => true,
        Some(newest) => now < newest.made_at || now - newest.made_at >= EVERY_MS,
    }
}

/// Why a copy was not made, and whether it was for want of room.
#[derive(Debug)]
struct Uncopied {
    why: String,
    full: bool,
}

impl Uncopied {
    fn sql(error: rusqlite::Error) -> Self {
        Self { why: why(&error), full: data::full(&error) }
    }

    fn io(error: std::io::Error) -> Self {
        use std::io::ErrorKind::{QuotaExceeded, StorageFull};
        Self { why: error.kind().to_string(), full: matches!(error.kind(), StorageFull | QuotaExceeded) }
    }

    fn other(why: &str) -> Self {
        Self { why: why.into(), full: false }
    }

    /// What is said of it before the data's form is changed: with the room there must be, if it
    /// was that.
    fn before_form(self, size: Option<i64>, copies: &Path) -> String {
        match size.filter(|_| self.full) {
            Some(size) => format!("{}; it needs {} MB free at {}", self.why, megabytes(size), copies.display()),
            None => self.why,
        }
    }
}

impl From<Uncopied> for String {
    fn from(failed: Uncopied) -> Self {
        failed.why
    }
}

/// In whole megabytes, and never less than there are.
pub fn megabytes(bytes: i64) -> i64 {
    bytes / 1_000_000 + 1
}

/// Copies the database open on `source` to `into`, whole: one step of SQLite's copy, checked,
/// written ahead in nothing, and lasting. Into a file of its own making name, then renamed.
fn copy(source: &Connection, into: &Path) -> Result<(), Uncopied> {
    let making = into.with_file_name(format!("{MAKING}{}-{}", std::process::id(), into.file_name().and_then(|name| name.to_str()).unwrap_or("copy")));
    // Its journal too: SQLite leaves it there when the disk is full.
    let clear = || {
        let mut journal = making.clone().into_os_string();
        journal.push("-journal");
        let _ = (fs::remove_file(&making), fs::remove_file(journal));
    };
    clear();
    let made = (|| -> Result<(), Uncopied> {
        // Made empty and the owner's alone before SQLite writes a byte to it.
        crate::store::private::create(&making).map_err(Uncopied::io)?;
        let mut target = super::data::connect(&making, rusqlite::OpenFlags::default()).map_err(Uncopied::sql)?;
        {
            let backup = Backup::new(source, &mut target).map_err(Uncopied::sql)?;
            // All of it in one step: one moment of the data. (Copied in parts, a write between
            // two parts would start the copy again, for as long as writes kept coming.)
            match backup.step(-1).map_err(Uncopied::sql)? {
                StepResult::Done => {}
                _ => return Err(Uncopied::other("the data was in use; it will be tried again")),
            }
        }
        let mode: String = target.query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0)).map_err(Uncopied::sql)?;
        if !mode.eq_ignore_ascii_case("delete") {
            return Err(Uncopied::other("the copy could not be made one file"));
        }
        let check: String = target.query_row("PRAGMA quick_check", [], |row| row.get(0)).map_err(Uncopied::sql)?;
        if check != "ok" {
            return Err(Uncopied::other("SQLite found the copy damaged"));
        }
        target.close().map_err(|(_, error)| Uncopied::sql(error))?;
        fs::File::open(&making).and_then(|file| file.sync_all()).map_err(Uncopied::io)?;
        crash::point("copy: made").map_err(Uncopied::io)?;
        fs::rename(&making, into).map_err(Uncopied::io)?;
        crash::point("copy: renamed").map_err(Uncopied::io)?;
        if let Some(parent) = into.parent() {
            fs::File::open(parent).and_then(|folder| folder.sync_all()).map_err(Uncopied::io)?;
        }
        Ok(())
    })();
    if made.is_err() {
        clear();
    }
    made
}

fn make_folder(data: &Path) -> Result<PathBuf, String> {
    let copies = folder(data);
    let fresh = !copies.exists();
    crate::store::private::folder(&copies).map_err(|error| format!("The folder for copies, {}, can't be made ({}).", copies.display(), error.kind()))?;
    if fresh {
        // The folder's name in the data folder is lasting before anything is kept in it.
        fs::File::open(data).and_then(|folder| folder.sync_all()).map_err(|error| format!("The data folder couldn't be made lasting ({}).", error.kind()))?;
    }
    Ok(copies)
}

/// Makes the nightly copy of the data in `data`, from a read of its own, and prunes the
/// copies to the newest [`KEPT`]. Safe while the backend writes.
pub fn nightly(data: &Path, now: u64) -> Result<Copy, String> {
    let failed = |why: String| format!("The night's copy of the data couldn't be made: {why}.");
    let copies = make_folder(data).map_err(failed)?;
    let source = data::open_to_read(&data::place(data), "The data").map_err(failed)?;
    let number = list(data).last().map_or(1, |newest| newest.number.saturating_add(1));
    let path = copies.join(format!("{NIGHTLY}{number:06}-{now}.db"));
    copy(&source, &path).map_err(|why| failed(why.into()))?;
    prune(data);
    prune_before_forms(data, now);
    Ok(Copy { number, made_at: now, path })
}

/// Keeps the newest [`KEPT`] nightly copies, by number, and removes what a cut copy left.
pub fn prune(data: &Path) {
    let all = list(data);
    for old in all.iter().take(all.len().saturating_sub(KEPT)) {
        let _ = fs::remove_file(&old.path);
    }
    unmade(data);
}

/// Removes what a cut copy left.
fn unmade(data: &Path) {
    if let Ok(entries) = fs::read_dir(folder(data)) {
        for entry in entries.flatten() {
            if entry.file_name().to_str().is_some_and(|name| name.starts_with(MAKING)) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

fn before_form_time(name: &str) -> Option<u64> {
    let rest = name.strip_prefix(BEFORE_FORM)?.strip_suffix(".db")?;
    let (to, previous) = rest.split_once('-')?;
    let (from, made) = previous.split_once('-')?;
    let from = from.parse::<u64>().ok()?;
    let to = to.parse::<u64>().ok()?;
    if from == 0 || from.checked_add(1) != Some(to) || !made.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    made.parse().ok()
}

fn prune_before_forms(data: &Path, now: u64) {
    let Ok(entries) = fs::read_dir(folder(data)) else { return };
    for entry in entries.flatten() {
        if entry.file_name().to_str().and_then(before_form_time).is_some_and(|made| now.saturating_sub(made) >= EVERY_MS * KEPT as u64)
            && entry.file_type().is_ok_and(|kind| kind.is_file())
            && fs::remove_file(entry.path()).is_ok()
        {
            println!("The nightly job removed the seven-night pre-migration copy at {}.", entry.path().display());
        }
    }
}

/// The copy made before the data's form is changed (11.2). Where it is.
pub fn before_form(data: &Path, source: &Connection, form: i64, now: u64) -> Result<PathBuf, String> {
    let failed = |why: String| format!("The data's form was not changed: the copy made first couldn't be made ({why}).");
    let copies = make_folder(data).map_err(failed)?;
    // A start before this one may have been cut in the middle of its copy: that is room this
    // one needs, and nothing else copies while the program starts.
    unmade(data);
    let path = copies.join(format!("{BEFORE_FORM}{}-{form}-{now}.db", form + 1));
    copy(source, &path).map_err(|why| failed(why.before_form(data::size(source).ok(), &copies)))?;
    Ok(path)
}

/// Stages `source` (a copy to be put back) beside the data, at [`data::incoming`]: whole,
/// checked, the owner's alone and lasting, so that the exact file checked is the one put in
/// place.
pub fn stage(source: &Connection, data: &Path) -> Result<PathBuf, String> {
    let into = data::incoming(data);
    copy(source, &into)?;
    Ok(into)
}

/// Keeps the data a put-back is about to replace (the review's finding 5): one file, made
/// by SQLite's own copy from a read of the data as it is (what is written ahead in its
/// `-wal` included), checked, and lasting with the folder that names it. Under a name of its
/// own, with the restore number it is replaced under and the time.
pub fn keep_replaced(source: &Connection, data: &Path, restore: u64, now: u64) -> Result<PathBuf, String> {
    let copies = make_folder(data)?;
    let path = copies.join(format!("replaced-{restore}-{now}.db"));
    copy(source, &path)?;
    Ok(path)
}

/// The SHA-256 of the file at `path`, read to its end: which copy it is (a put-back's plan
/// names the one it staged).
pub fn hash(path: &Path) -> std::io::Result<[u8; 32]> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = fs::File::open(path)?;
    let mut sum = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok(sum.finalize().into());
        }
        sum.update(&buffer[..read]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Room is asked for where there was none, and for nothing else that went wrong.
    #[test]
    fn room_is_asked_for_only_when_there_was_none() {
        let said = |failed: Uncopied| failed.before_form(Some(2_500_000), Path::new("/data/copies"));
        let sql = |code: i32| rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None);
        for full in [Uncopied::sql(sql(rusqlite::ffi::SQLITE_FULL)), Uncopied::io(std::io::ErrorKind::StorageFull.into())] {
            let said = said(full);
            assert!(said.ends_with("; it needs 3 MB free at /data/copies"), "{said}");
        }
        for other in [Uncopied::sql(sql(rusqlite::ffi::SQLITE_IOERR)), Uncopied::io(std::io::ErrorKind::PermissionDenied.into()), Uncopied::other("SQLite found the copy damaged")] {
            let said = said(other);
            assert!(!said.contains("MB") && !said.is_empty(), "{said}");
        }
    }
}
