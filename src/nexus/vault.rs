//! Where the sign-in's secrets are kept (design 11): **Windows' Credential Manager**, and on
//! the other platforms (used only for development) files only this user can read, in the
//! same bytes, under the same limit, so that a test on either reads what Windows writes.
//!
//! **One format, written and read the same way everywhere.** Every record starts with
//! [`MARK`] and is UTF-8 after it; nothing here reads anything else as text.
//!
//! **1.x's own names** (`secret:v1:<name>` on Windows; the `v1` folder elsewhere): what 0.x
//! kept is never read, changed or deleted, and 0.x's own clean-up does not take these for its.
//!
//! **A record of any size up to [`RECORD_MAX`], put in place in one step.** One credential
//! holds at most [`BLOB_MAX`] bytes (Windows' `CRED_MAX_CREDENTIAL_BLOB_SIZE`). A record that
//! fits is that one credential. A larger one is written in parts first, each under a name
//! of its own that carries a number new to this write, and then its head, naming that
//! number, the parts' count, the length and a SHA-256 of the whole: **the head is the one
//! write that puts it in place**. A write cut short before the head leaves the record that
//! was there before, whole; parts no head names are swept away at the next start
//! ([`sweep`]). A head whose parts do not add up is not taken for anything: it is
//! [`Trouble::Garbled`].
//!
//! **What could not be read is never taken for what is not there** ([`Trouble`]): a store
//! that could not be asked is [`Trouble::Unreachable`]; bytes that are there and do not read
//! are [`Trouble::Garbled`]. Absent is `Ok(None)` alone. And what the store says is not there
//! while it lists it, or lists the parts of another write of it, is [`Trouble::Unsure`]: one
//! wrong answer is not a reason to make a new device secret or to forget a sign-in. The start
//! asks again, a few times; then it goes by what it is told ([`read_as_it_stands`]), so that a
//! store that never agrees with itself does not keep the person out.
//!
//! **What was just written is not asked for to decide what to delete** (VAULT-RED). While
//! other threads keep Credential Manager busy, a read or a listing can be behind this
//! thread's own writes and deletes for some milliseconds: "not there" of what is there, the
//! other way round, or the head that was there before. So a write deletes only the parts of
//! the record it replaced, which it read before it began. A start asks for what an earlier
//! run wrote, and is safe first of all because nothing was written in the moments before it
//! (unless the app was opened again at once). It deletes parts that no head names only if the
//! store does not list a head it says is not there, and only if a second look,
//! [`SECOND_LOOK`] later, finds the same: an older head is not taken at its word. And a
//! delete told "no such entry" of what the store lists is not done ([`forget`]).

use std::time::Duration;

use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::config::Paths;

/// The most one credential holds.
pub const BLOB_MAX: usize = 2560;
/// The most a record may be: far more than the largest valid one (a `Saved` with a
/// 2,048-byte music address and a 2,048-byte notice is under 6 KiB).
pub const RECORD_MAX: usize = 64 * 1024;
/// What every record of this module's starts with.
pub const MARK: &[u8] = b"nexus-kept-1\n";
const WHOLE: &[u8] = b"W\n";
const PARTS: &[u8] = b"P\n";
/// What separates a record's name from its parts' numbers (never in a record's own name).
const PART: char = '~';
/// Between a start's two looks for parts that no head names. (The store was seen behind by
/// milliseconds, and right again within a second every time.)
const SECOND_LOOK: Duration = Duration::from_secs(1);
/// How often, and how far apart, a delete is tried that is told "no such entry" of what is
/// listed: a second in all.
const DELETE_TRIES: usize = 11;
const DELETE_AGAIN: Duration = Duration::from_millis(100);

/// Why a record could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trouble {
    /// The store could not be asked (or answered with an error): not the same as absent.
    Unreachable,
    /// Bytes are kept under the name and do not read as a record of this module's.
    Garbled,
    /// The store says that it, or a part of it, is not there, and its own listing says
    /// otherwise: to be asked again.
    Unsure,
}

/// What a read gives: the text, `None` if it is not there, or why it could not be read.
pub type Read = Result<Option<Zeroizing<String>>, Trouble>;

/// What is kept under `name`: there (its text), not there, or why it could not be read.
pub fn read(paths: &Paths, name: &str) -> Read {
    read_by(paths, name, false)
}

/// The same, going by what the store answers even where its listing says otherwise (never
/// [`Trouble::Unsure`]): for a start that has asked often enough.
pub fn read_as_it_stands(paths: &Paths, name: &str) -> Read {
    read_by(paths, name, true)
}

fn read_by(paths: &Paths, name: &str, as_it_stands: bool) -> Read {
    let Some(head) = ask(paths, name).map_err(|()| Trouble::Unreachable)? else {
        return if !as_it_stands && lists(paths, |other| other == name) { Err(Trouble::Unsure) } else { Ok(None) };
    };
    let head = Zeroizing::new(head);
    // Every length the store hands back is checked before it is used (W7c item 13).
    if head.len() > BLOB_MAX {
        return Err(Trouble::Garbled);
    }
    let rest = head.strip_prefix(MARK).ok_or(Trouble::Garbled)?;
    if let Some(whole) = rest.strip_prefix(WHOLE) {
        return text(whole.to_vec()).map(Some);
    }
    let parts = Parts::read(rest.strip_prefix(PARTS).ok_or(Trouble::Garbled)?)?;
    let mut bytes = Zeroizing::new(Vec::with_capacity(parts.len));
    for index in 0..parts.count {
        match ask(paths, &part_name(name, &parts.generation, index)) {
            Ok(Some(part)) if part.len() <= BLOB_MAX && bytes.len() + part.len() <= parts.len => bytes.extend_from_slice(&Zeroizing::new(part)),
            Ok(Some(part)) => {
                drop(Zeroizing::new(part));
                return Err(Trouble::Garbled);
            }
            Ok(None) => {
                // The part itself is listed, or another write's are: then this head may be the
                // one from before that write.
                let (part, own) = (part_name(name, &parts.generation, index), format!("{name}{PART}{}{PART}", parts.generation));
                let prefix = format!("{name}{PART}");
                let listed = || lists(paths, |other| other == part || (other.starts_with(&prefix) && !other.starts_with(&own)));
                return Err(if !as_it_stands && listed() { Trouble::Unsure } else { Trouble::Garbled });
            }
            Err(()) => return Err(Trouble::Unreachable),
        }
        if bytes.len() > parts.len {
            return Err(Trouble::Garbled);
        }
    }
    if bytes.len() != parts.len || hex(&Sha256::digest(&*bytes)) != parts.sha {
        return Err(Trouble::Garbled);
    }
    text(std::mem::take(&mut *bytes)).map(Some)
}

/// Puts `value` in place under `name`, whole, in one step (see the module's notes); an empty
/// value forgets it. Says whether that was done: if not, what was there before is there
/// still, whole.
pub fn write(paths: &Paths, name: &str, value: &str) -> bool {
    if value.is_empty() {
        return forget(paths, name);
    }
    let bytes = value.as_bytes();
    if bytes.len() > RECORD_MAX || name.contains(PART) {
        return false;
    }
    let before = parts_of(paths, name);
    if MARK.len() + WHOLE.len() + bytes.len() <= BLOB_MAX {
        let mut head = Zeroizing::new(Vec::with_capacity(BLOB_MAX));
        head.extend_from_slice(MARK);
        head.extend_from_slice(WHOLE);
        head.extend_from_slice(bytes);
        if !raw::put(paths, name, &head) {
            return false;
        }
    } else {
        let generation = new_generation(before.as_ref().map(|parts| parts.generation.as_str()));
        let chunks: Vec<&[u8]> = bytes.chunks(BLOB_MAX).collect();
        for (index, chunk) in chunks.iter().enumerate() {
            if !raw::put(paths, &part_name(name, &generation, index), chunk) {
                remove_parts(paths, name, &generation, index + 1);
                return false;
            }
        }
        let parts = Parts { generation: generation.clone(), count: chunks.len(), len: bytes.len(), sha: hex(&Sha256::digest(bytes)) };
        let mut head = MARK.to_vec();
        head.extend_from_slice(PARTS);
        head.extend_from_slice(parts.line().as_bytes());
        if !raw::put(paths, name, &head) {
            remove_parts(paths, name, &generation, chunks.len());
            return false;
        }
    }
    // The record before is replaced: its parts are no one's now. (Those of one that could not
    // be read just now go at the next start.)
    if let Some(before) = before {
        remove_parts(paths, name, &before.generation, before.count);
    }
    true
}

/// Whether the store lists a name that is `such`. A listing that fails says nothing: it is not
/// taken against what the store answered when it was asked.
fn lists(paths: &Paths, such: impl Fn(&str) -> bool) -> bool {
    names(paths).is_ok_and(|all| all.iter().any(|name| such(name)))
}

/// Forgets what is kept under `name` (forgetting what is not there is done). Says whether
/// it was done: if not, what was there is there still.
pub fn forget(paths: &Paths, name: &str) -> bool {
    let before = parts_of(paths, name);
    tests_forgetting(paths, name);
    if !delete(paths, name) {
        return false;
    }
    // Nothing of it is to stay: its parts, listed or not, and any other under the name.
    if let Some(before) = before {
        remove_parts(paths, name, &before.generation, before.count);
    }
    if let Ok(all) = names(paths) {
        let prefix = format!("{name}{PART}");
        for part in all.iter().filter(|other| other.starts_with(&prefix)) {
            let _ = raw::delete(paths, part);
        }
    }
    true
}

/// A second look at what was forgotten under `name` a moment ago (SIGN-OUT-HOLDS): on real
/// Windows, with another program writing to the store at the same moment, a delete it had
/// called done was not, 7 times in 2,892, and 2 of those records had first been shown gone; a
/// second delete held every time. So what is there again, head or part, by its name or by the
/// store's listing, is forgotten again. **Not what reads and is not `ours`**: that was kept
/// since. Says whether there is nothing more to do; if not, it is to be looked at once more.
pub fn forget_again(paths: &Paths, name: &str, ours: impl Fn(&str) -> bool) -> bool {
    let prefix = format!("{name}{PART}");
    match read(paths, name) {
        Ok(None) if !lists(paths, |other| other.starts_with(&prefix)) => return true,
        Ok(Some(text)) if !ours(&text) => return true,
        Err(Trouble::Unreachable) => return false,
        _ => {}
    }
    let _ = forget(paths, name);
    false
}

/// At a start: the parts that no head names (a write cut short, a delete that failed) are
/// removed, for each of `names`, if two looks [`SECOND_LOOK`] apart both find them so (with
/// none to remove, as at nearly every start, there is one look and no wait). A head that
/// could not be read, or that the store lists and then says is not there, keeps every part
/// of its name.
pub fn sweep(paths: &Paths, names: &[&str]) {
    let look = || names.iter().flat_map(|name| strays(paths, name)).collect::<Vec<String>>();
    let first = look();
    if first.is_empty() {
        return;
    }
    std::thread::sleep(SECOND_LOOK);
    for part in look().iter().filter(|part| first.contains(part)) {
        let _ = raw::delete(paths, part);
    }
}

/// The parts listed under `name` that its head, as the store gives it now, does not name.
fn strays(paths: &Paths, name: &str) -> Vec<String> {
    let Ok(all) = names(paths) else { return Vec::new() };
    let current = match ask(paths, name) {
        Ok(None) if all.iter().any(|other| other == name) => return Vec::new(),
        Ok(None) => None,
        Ok(Some(head)) => {
            let head = Zeroizing::new(head);
            let Some(rest) = head.strip_prefix(MARK) else { return Vec::new() };
            match rest.strip_prefix(PARTS).map(Parts::read) {
                Some(Ok(parts)) => Some(parts.generation),
                None if rest.starts_with(WHOLE) => None,
                _ => return Vec::new(),
            }
        }
        Err(()) => return Vec::new(),
    };
    let prefix = format!("{name}{PART}");
    let stray = |other: &String| other.strip_prefix(&prefix).is_some_and(|rest| current.as_deref() != rest.split(PART).next());
    all.into_iter().filter(stray).collect()
}

/// The parts the record under `name` is in, if it is in parts and its head could be read.
fn parts_of(paths: &Paths, name: &str) -> Option<Parts> {
    let head = Zeroizing::new(ask(paths, name).ok()??);
    Parts::read(head.strip_prefix(MARK)?.strip_prefix(PARTS)?).ok()
}

/// What the store says is kept under `name` (a test may have it say something else).
fn ask(paths: &Paths, name: &str) -> Result<Option<Vec<u8>>, ()> {
    tests_bring_back(paths);
    match tests_answer(name) {
        Some(answer) => Ok(answer),
        None => raw::get(paths, name),
    }
}

/// The names the store lists (a test may have the listing fail).
fn names(paths: &Paths) -> Result<Vec<String>, ()> {
    tests_bring_back(paths);
    if tests_no_listing() { Err(()) } else { raw::names(paths) }
}

/// Deletes the one credential `name`. "No such entry" is done only if the store does not list
/// it either: else it is tried again for a second, and then not done. (A test may have the
/// store say "no such entry".)
fn delete(paths: &Paths, name: &str) -> bool {
    for again in 0..DELETE_TRIES {
        if again > 0 {
            std::thread::sleep(DELETE_AGAIN);
        }
        let told = if tests_no_entry(name) { Ok(false) } else { raw::remove(paths, name) };
        match told {
            Ok(true) => return true,
            Ok(false) if !lists(paths, |other| other == name) => return true,
            Ok(false) => {}
            Err(()) => return false,
        }
    }
    false
}

fn remove_parts(paths: &Paths, name: &str, generation: &str, count: usize) {
    for index in 0..count {
        let _ = raw::delete(paths, &part_name(name, generation, index));
    }
}

fn part_name(name: &str, generation: &str, index: usize) -> String {
    format!("{name}{PART}{generation}{PART}{index}")
}

/// A number for a write's parts that is not the one before's.
fn new_generation(before: Option<&str>) -> String {
    loop {
        let mut bytes = [0u8; 8];
        if getrandom::fill(&mut bytes).is_err() {
            bytes = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|time| time.as_nanos()).unwrap_or_default() as u64).to_le_bytes();
        }
        let generation = hex(&bytes);
        if before != Some(generation.as_str()) {
            return generation;
        }
    }
}

fn text(bytes: Vec<u8>) -> Result<Zeroizing<String>, Trouble> {
    String::from_utf8(bytes).map(Zeroizing::new).map_err(|error| {
        drop(Zeroizing::new(error.into_bytes()));
        Trouble::Garbled
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A head that names its parts.
struct Parts {
    generation: String,
    count: usize,
    len: usize,
    sha: String,
}

impl Parts {
    fn line(&self) -> String {
        format!("{}\n{}\n{}\n{}", self.generation, self.count, self.len, self.sha)
    }

    fn read(bytes: &[u8]) -> Result<Parts, Trouble> {
        let text = std::str::from_utf8(bytes).map_err(|_| Trouble::Garbled)?;
        let mut lines = text.split('\n');
        let (Some(generation), Some(count), Some(len), Some(sha), None) = (lines.next(), lines.next(), lines.next(), lines.next(), lines.next()) else {
            return Err(Trouble::Garbled);
        };
        let plain = |text: &str, size: usize| text.len() == size && text.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase());
        let (Ok(count), Ok(len)) = (count.parse::<usize>(), len.parse::<usize>()) else { return Err(Trouble::Garbled) };
        if !plain(generation, 16) || !plain(sha, 64) || len > RECORD_MAX || count != len.div_ceil(BLOB_MAX) || count == 0 {
            return Err(Trouble::Garbled);
        }
        Ok(Parts { generation: generation.to_string(), count, len, sha: sha.to_string() })
    }
}

#[cfg(windows)]
mod raw {
    //! Windows' Credential Manager: generic credentials named `secret:v1:<name>` under the
    //! app's service, written and read as bytes.
    use crate::config::Paths;

    const SERVICE: &str = "Nexus Music";
    /// What the credential store library names a generic credential: `<user>.<service>`.
    const SUFFIX: &str = ".Nexus Music";
    const OURS: &str = "secret:v1:";

    fn entry(name: &str) -> Result<keyring::Entry, ()> {
        keyring::Entry::new(SERVICE, &format!("{OURS}{name}")).map_err(drop)
    }

    pub fn get(_paths: &Paths, name: &str) -> Result<Option<Vec<u8>>, ()> {
        match entry(name)?.get_secret() {
            Ok(bytes) => Ok(Some(bytes)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(()),
        }
    }

    pub fn put(_paths: &Paths, name: &str, bytes: &[u8]) -> bool {
        bytes.len() <= super::BLOB_MAX && !bytes.is_empty() && !super::test_fails(name) && entry(name).is_ok_and(|entry| entry.set_secret(bytes).is_ok())
    }

    /// Deleted (`true`), or no such entry (`false`).
    pub fn remove(_paths: &Paths, name: &str) -> Result<bool, ()> {
        if super::test_fails(name) {
            return Err(());
        }
        match entry(name)?.delete_credential() {
            Ok(()) => Ok(true),
            Err(keyring::Error::NoEntry) => Ok(false),
            Err(_) => Err(()),
        }
    }

    pub fn delete(paths: &Paths, name: &str) -> bool {
        remove(paths, name).is_ok()
    }

    /// The names of every generic credential under the app's service, by the store's own
    /// listing: what is in them is not looked at.
    fn targets() -> Result<Vec<String>, ()> {
        use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, GetLastError};
        use windows_sys::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CREDENTIALW, CredEnumerateW, CredFree};
        let mut count: u32 = 0;
        let mut list: *mut *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: the out-pointers are valid; what the store hands back is freed below with
        // CredFree, and read only while held.
        if unsafe { CredEnumerateW(std::ptr::null(), 0, &mut count, &mut list) } == 0 {
            // SAFETY: plain call.
            return if unsafe { GetLastError() } == ERROR_NOT_FOUND { Ok(Vec::new()) } else { Err(()) };
        }
        /// The longest name a generic credential may have (`CRED_MAX_GENERIC_TARGET_NAME_LENGTH`).
        const NAME_MAX: usize = 32_767;
        let mut names = Vec::new();
        if list.is_null() {
            // Said to have listed, and handed back nothing to read: not taken for empty.
            return if count == 0 { Ok(Vec::new()) } else { Err(()) };
        }
        // SAFETY: `list` holds `count` valid pointers until CredFree.
        for index in 0..count as usize {
            // SAFETY: `list` holds `count` pointers to valid CREDENTIALWs until CredFree; only
            // each one's type and name are read. Read unaligned: Wine packs them without
            // aligning (Windows aligns them), and both are read the same way.
            // SAFETY: as above; a null entry is passed over.
            let pointer = unsafe { list.add(index).read_unaligned() };
            if pointer.is_null() {
                continue;
            }
            // SAFETY: a valid CREDENTIALW until CredFree.
            let credential: CREDENTIALW = unsafe { pointer.read_unaligned() };
            if credential.Type != CRED_TYPE_GENERIC || credential.TargetName.is_null() {
                continue;
            }
            // SAFETY: TargetName is a NUL-terminated wide string of at most NAME_MAX units,
            // read a unit at a time and never past that: one with no end within it is
            // passed over whole, never read as a shorter name (W7c item 13).
            let wide: Option<Vec<u16>> = unsafe {
                let mut units = Vec::new();
                loop {
                    if units.len() > NAME_MAX {
                        break None;
                    }
                    let unit = credential.TargetName.add(units.len()).read_unaligned();
                    if unit == 0 {
                        break Some(units);
                    }
                    units.push(unit);
                }
            };
            if let Some(name) = wide.and_then(|wide| String::from_utf16(&wide).ok())
                && name.ends_with(SUFFIX)
            {
                names.push(name);
            }
        }
        // SAFETY: what CredEnumerateW gave, once.
        unsafe { CredFree(list as *const std::ffi::c_void) };
        Ok(names)
    }

    pub fn names(_paths: &Paths) -> Result<Vec<String>, ()> {
        Ok(targets()?.into_iter().filter_map(|target| target.strip_suffix(SUFFIX)?.strip_prefix(OURS).map(str::to_string)).collect())
    }

}

#[cfg(not(windows))]
mod raw {
    //! Elsewhere (development only): a file per credential, `secret-<name>` beside the
    //! settings, only this user's, renamed into place; held to Windows' limit.
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    use crate::config::{self, Paths};

    const PREFIX: &str = "secret-";

    fn file(paths: &Paths, name: &str) -> PathBuf {
        paths.secret_file(&format!("{PREFIX}{name}"))
    }

    pub fn get(paths: &Paths, name: &str) -> Result<Option<Vec<u8>>, ()> {
        match fs::read(file(paths, name)) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(()),
        }
    }

    pub fn put(paths: &Paths, name: &str, bytes: &[u8]) -> bool {
        if bytes.len() > super::BLOB_MAX || bytes.is_empty() || super::test_fails(name) {
            return false;
        }
        let file = file(paths, name);
        let temp = config::temp_for(&file);
        let written = fs::write(&temp, bytes).is_ok() && fs::set_permissions(&temp, fs::Permissions::from_mode(0o600)).is_ok() && fs::rename(&temp, &file).is_ok();
        if !written {
            let _ = fs::remove_file(&temp);
        }
        written
    }

    /// Deleted (`true`), or no such entry (`false`).
    pub fn remove(paths: &Paths, name: &str) -> Result<bool, ()> {
        if super::test_fails(name) {
            return Err(());
        }
        match fs::remove_file(file(paths, name)) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(_) => Err(()),
        }
    }

    pub fn delete(paths: &Paths, name: &str) -> bool {
        remove(paths, name).is_ok()
    }

    pub fn names(paths: &Paths) -> Result<Vec<String>, ()> {
        let dir = file(paths, "x");
        let dir = dir.parent().ok_or(())?;
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(_) => return Err(()),
        };
        Ok(entries.filter_map(|entry| entry.ok()?.file_name().into_string().ok()?.strip_prefix(PREFIX).map(str::to_string)).filter(|name| !name.contains(".tmp")).collect())
    }

}

/// For the tests and walks: writes and deletes of names starting with this fail, as a full
/// or locked store would (`NEXUS_TEST_VAULT_FAIL=nexus-note`, a development build only).
fn test_fails(name: &str) -> bool {
    crate::nexus::test_var("NEXUS_TEST_VAULT_FAIL").is_some_and(|prefix| !prefix.is_empty() && name.starts_with(prefix.as_str())) || tests_fail(name)
}

#[cfg(test)]
thread_local! {
    static FAIL: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn tests_fail(name: &str) -> bool {
    FAIL.with(|fail| fail.borrow().as_deref().is_some_and(|prefix| name.starts_with(prefix)))
}

#[cfg(not(test))]
fn tests_fail(_: &str) -> bool {
    false
}

#[cfg(test)]
pub fn fail_writes(prefix: Option<&str>) {
    FAIL.with(|fail| *fail.borrow_mut() = prefix.map(str::to_string));
}

/// What a test has the store say of `name` in place of the truth.
#[cfg(test)]
struct Say {
    name: String,
    /// How many asks for exactly `name` are answered truly first.
    after: usize,
    /// How many are then answered with `answer`.
    times: usize,
    answer: Option<Vec<u8>>,
}

#[cfg(test)]
thread_local! {
    static SAY: std::cell::RefCell<Option<Say>> = const { std::cell::RefCell::new(None) };
    static NO_ENTRY: std::cell::RefCell<Option<(String, usize)>> = const { std::cell::RefCell::new(None) };
    static NO_LISTING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
fn tests_no_listing() -> bool {
    NO_LISTING.get()
}

#[cfg(not(test))]
fn tests_no_listing() -> bool {
    false
}

/// On this thread, whether every listing of the store fails from now.
#[cfg(test)]
pub fn no_listing(fails: bool) {
    NO_LISTING.set(fails);
}

#[cfg(test)]
fn tests_answer(name: &str) -> Option<Option<Vec<u8>>> {
    SAY.with(|say| {
        let mut say = say.borrow_mut();
        let now = say.as_mut().filter(|say| say.name == name && say.times > 0)?;
        if now.after > 0 {
            now.after -= 1;
            return None;
        }
        now.times -= 1;
        Some(now.answer.clone())
    })
}

#[cfg(not(test))]
fn tests_answer(_: &str) -> Option<Option<Vec<u8>>> {
    None
}

#[cfg(test)]
fn tests_no_entry(name: &str) -> bool {
    NO_ENTRY.with(|said| {
        let mut said = said.borrow_mut();
        let Some((_, left)) = said.as_mut().filter(|(missed, left)| missed == name && *left > 0) else { return false };
        *left -= 1;
        true
    })
}

#[cfg(not(test))]
fn tests_no_entry(_: &str) -> bool {
    false
}

/// A store that brings back what it said was deleted, as Windows' did (28 Dec 2026).
#[cfg(test)]
struct Back {
    name: String,
    after: Duration,
    /// How many forgets of `name` are still undone so.
    times: usize,
    /// What the last forget took, and when it is there again.
    taken: Option<(std::time::Instant, Vec<(String, Vec<u8>)>)>,
}

#[cfg(test)]
thread_local! {
    static BACK: std::cell::RefCell<Option<Back>> = const { std::cell::RefCell::new(None) };
}

/// On this thread, the record `name` is there again, whole, `after` each of its next `times`
/// forgets. (It is put back by this thread, the first time the store is asked anything after
/// that moment: nothing can tell it from a store that did it on the moment.)
#[cfg(test)]
pub fn comes_back(name: &str, after: Duration, times: usize) {
    BACK.with(|back| *back.borrow_mut() = Some(Back { name: name.to_string(), after, times, taken: None }));
}

#[cfg(test)]
fn tests_forgetting(paths: &Paths, name: &str) {
    BACK.with(|back| {
        let mut back = back.borrow_mut();
        let Some(back) = back.as_mut().filter(|back| back.name == name && back.times > 0) else { return };
        // The parts first, the head last, as a write has them.
        let mut names = listed(paths, name);
        names.reverse();
        let taken: Vec<_> = names.into_iter().filter_map(|name| Some((raw::get(paths, &name).ok()??, name))).map(|(bytes, name)| (name, bytes)).collect();
        if !taken.is_empty() {
            back.times -= 1;
            back.taken = Some((std::time::Instant::now() + back.after, taken));
        }
    });
}

#[cfg(not(test))]
fn tests_forgetting(_: &Paths, _: &str) {}

#[cfg(test)]
fn tests_bring_back(paths: &Paths) {
    let due = BACK.with(|back| {
        let mut back = back.borrow_mut();
        let back = back.as_mut()?;
        if back.taken.as_ref()?.0 > std::time::Instant::now() { None } else { back.taken.take() }
    });
    for (name, bytes) in due.into_iter().flat_map(|(_, taken)| taken) {
        assert!(raw::put(paths, &name, &bytes), "{name}");
    }
}

#[cfg(not(test))]
fn tests_bring_back(_: &Paths) {}

/// On this thread, the `nth` time from now (from 1) that the store is asked for exactly
/// `name`, it says "not there", once, whatever is there.
#[cfg(test)]
pub fn miss_once(name: Option<(&str, usize)>) {
    SAY.with(|say| *say.borrow_mut() = name.map(|(name, nth)| Say { name: name.to_string(), after: nth - 1, times: 1, answer: None }));
}

/// On this thread, the store says "not there" of exactly `name` every time from now.
#[cfg(test)]
pub fn miss_always(name: &str) {
    SAY.with(|say| *say.borrow_mut() = Some(Say { name: name.to_string(), after: 0, times: usize::MAX, answer: None }));
}

/// On this thread, the next time the store is asked for exactly `name`, it says `bytes`, once.
#[cfg(test)]
fn older_once(name: &str, bytes: &[u8]) {
    SAY.with(|say| *say.borrow_mut() = Some(Say { name: name.to_string(), after: 0, times: 1, answer: Some(bytes.to_vec()) }));
}

/// On this thread, the next `times` deletes of exactly `name` are told "no such entry", and
/// what is there stays.
#[cfg(test)]
fn no_entry(name: Option<(&str, usize)>) {
    NO_ENTRY.with(|said| *said.borrow_mut() = name.map(|(name, times)| (name.to_string(), times)));
}

/// For the tests: whether the store comes to show `so`, the exact final state after what was
/// just written or forgotten: at once, or on Windows within 5 s, since there it can be some
/// milliseconds behind (the module's notes). Prints a line whenever it had to wait.
///
/// **The ruling this stands on** (O10 and the lead, 28 Dec 2026): the app never acts on a read
/// made straight after its own write. What is kept is read once, at the start (`read_kept`);
/// after that the worker goes by its own memory. (The one read outside the start,
/// [`forget_again`], is made a second after a sign-out, and only to delete once more what it
/// finds: nothing else is decided by it.) So the wait stands for the time between a
/// save and the next start, and hides nothing the app does; a part wrongly deleted does not
/// come back, however long this waits. **If any other `vault::read` is ever added outside the
/// start, the ruling falls, and this wait with it.** `so` only looks: never a `sweep`, a `read_kept`
/// (it sweeps), a `write` or a `forget`, each of which is done once.
#[cfg(test)]
#[track_caller]
pub fn shown(so: impl Fn() -> bool) -> bool {
    use std::io::Write;
    use std::time::Instant;
    if so() {
        return true;
    }
    let (since, at) = (Instant::now(), std::panic::Location::caller());
    let mut came = false;
    while cfg!(windows) && !came && since.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(5));
        came = so();
    }
    // Past the harness, which keeps back what a test that passes prints.
    let thread = std::thread::current();
    let (test, waited) = (thread.name().unwrap_or("?"), since.elapsed().as_millis());
    let _ = writeln!(std::io::stderr(), "vault-wait: {test} line {}: {} after {waited} ms", at.line(), if came { "shown" } else { "NOT SHOWN" });
    came
}

/// For the tests: this test's turn with Windows' store, from here until its thread ends. The
/// store is the user's own, one for all, and when several threads write to it at once it can
/// lose what it said was done (seen on real Windows, 28 Dec 2026: 12 deletes of 5,940 made at
/// the same moment were never done; one put never came; by one thread, nothing in 13,000).
/// The app writes from one thread, so a test that writes beside another tests something else.
/// (Elsewhere each test's store is its own, and nothing waits.)
///
/// **Taken before the window's loop, never after it** ([`has_turn`] holds the tests to that):
/// a test that has the turn and waits for the loop beside one that has the loop and waits for
/// the turn would both wait for ever.
#[cfg(test)]
pub fn take_turn() {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    HELD.with(|held| {
        let mut held = held.borrow_mut();
        if held.is_none() {
            *held = Some(cfg!(windows).then(|| TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner())));
        }
    });
}

#[cfg(test)]
thread_local! {
    static HELD: std::cell::RefCell<Option<Option<std::sync::MutexGuard<'static, ()>>>> = const { std::cell::RefCell::new(None) };
}

/// Whether this thread took its turn (said the same on every system).
#[cfg(test)]
pub fn has_turn() -> bool {
    HELD.with(|held| held.borrow().is_some())
}

/// For the tests: `value` reads back whole under `name`.
#[cfg(test)]
pub fn reads_back(paths: &Paths, name: &str, value: &str) -> bool {
    read(paths, name).is_ok_and(|kept| kept.is_some_and(|text| text.as_str() == value))
}

/// For the tests: every name listed of the record `name`, its head's and its parts', in order.
#[cfg(test)]
fn listed(paths: &Paths, name: &str) -> Vec<String> {
    let prefix = format!("{name}{PART}");
    let mut names: Vec<String> = raw::names(paths).unwrap().into_iter().filter(|other| other == name || other.starts_with(&prefix)).collect();
    names.sort();
    names
}

/// For the tests: `value` reads back whole, and exactly its head and its own parts are listed.
#[cfg(test)]
pub fn alone(paths: &Paths, name: &str, value: &str) -> bool {
    let mut names = vec![name.to_string()];
    if let Some(parts) = parts_of(paths, name) {
        names.extend((0..parts.count).map(|index| part_name(name, &parts.generation, index)));
    }
    names.sort();
    reads_back(paths, name, value) && listed(paths, name) == names
}

/// For the tests: nothing is there under `name`, no head and no part.
#[cfg(test)]
pub fn gone(paths: &Paths, name: &str) -> bool {
    read(paths, name) == Ok(None) && listed(paths, name).is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> (tempdir::Dir, Paths) {
        take_turn();
        let dir = tempdir::Dir::new();
        let paths = Paths::in_dir(dir.path());
        (dir, paths)
    }

    /// The names this test kept (on Windows the store is the user's own, shared by every test:
    /// each keeps names of its own, and has the store to itself while it runs, [`take_turn`]).
    fn mine(paths: &Paths, prefix: &str) -> Vec<String> {
        raw::names(paths).unwrap().into_iter().filter(|name| name.starts_with(prefix)).collect()
    }

    /// Puts these bytes there as they are, and waits until the store shows them.
    #[track_caller]
    fn lay(paths: &Paths, name: &str, bytes: &[u8]) {
        assert!(raw::put(paths, name, bytes));
        assert!(shown(|| raw::get(paths, name).unwrap().is_some_and(|there| there == bytes)), "{name}");
    }

    mod tempdir {
        pub struct Dir(std::path::PathBuf);
        impl Dir {
            pub fn new() -> Dir {
                static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let path = std::env::temp_dir().join(format!("nexus-vault-{}-{}", std::process::id(), COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
                std::fs::create_dir_all(&path).unwrap();
                Dir(path)
            }
            pub fn path(&self) -> &std::path::Path {
                &self.0
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    /// What is written is read back as it was, small or large, in the bytes Windows keeps:
    /// the mark, then UTF-8. Nothing kept is over one credential's limit.
    #[test]
    fn a_record_of_any_valid_size_reads_back_as_written_in_windows_bytes() {
        let (_dir, paths) = paths();
        for size in [1, 100, BLOB_MAX - MARK.len() - WHOLE.len(), BLOB_MAX - MARK.len() - WHOLE.len() + 1, 6000, 3 * BLOB_MAX, RECORD_MAX] {
            // Two bytes to a character, so that a part's end falls inside one.
            let value = format!("{}{}", "é".repeat(size / 2), "x".repeat(size % 2));
            assert_eq!(value.len(), size);
            assert!(write(&paths, "t1-sign-in", &value), "{size}");
            assert!(shown(|| alone(&paths, "t1-sign-in", &value)), "{size}");
            let head = raw::get(&paths, "t1-sign-in").unwrap().unwrap();
            assert!(head.starts_with(MARK) && head.len() <= BLOB_MAX, "{size}");
            for name in mine(&paths, "t1-") {
                assert!(raw::get(&paths, &name).unwrap().unwrap().len() <= BLOB_MAX);
            }
        }
        // Each write leaves only its own parts.
        let parts = mine(&paths, "t1-").into_iter().filter(|name| name.contains(PART)).count();
        assert_eq!(parts, RECORD_MAX.div_ceil(BLOB_MAX));
        assert!(!write(&paths, "t1-sign-in", &"x".repeat(RECORD_MAX + 1)));
        assert!(forget(&paths, "t1-sign-in"));
        assert!(shown(|| gone(&paths, "t1-sign-in")));
        assert!(mine(&paths, "t1-").is_empty());
    }

    /// UTF-16 and what starts with another mark are not read as records; bytes with no mark
    /// are garbled, never absent; a head whose parts do not add up is garbled.
    #[test]
    fn what_does_not_read_is_garbled_never_absent() {
        let (_dir, paths) = paths();
        let utf16: Vec<u8> = "{\"a\":1}".encode_utf16().flat_map(u16::to_le_bytes).collect();
        lay(&paths, "t2-device", &utf16);
        assert_eq!(read(&paths, "t2-device"), Err(Trouble::Garbled));
        lay(&paths, "t2-device", b"{\"bare\":\"utf-8\"}");
        assert_eq!(read(&paths, "t2-device"), Err(Trouble::Garbled));
        lay(&paths, "t2-device", b"nexus-bound-1\nhttps://x\nt");
        assert_eq!(read(&paths, "t2-device"), Err(Trouble::Garbled));
        let big = "y".repeat(3 * BLOB_MAX);
        assert!(write(&paths, "t2-sign-in", &big));
        assert!(shown(|| alone(&paths, "t2-sign-in", &big)));
        let part = mine(&paths, "t2-").into_iter().find(|name| name.ends_with("~1")).unwrap();
        lay(&paths, &part, b"z");
        assert_eq!(read(&paths, "t2-sign-in"), Err(Trouble::Garbled));
        assert!(raw::delete(&paths, &part));
        // The listing too, not only the read: while it is behind, the store still lists what it
        // says is not there, and that is `Unsure`, rightly. (The lead's ruling, 28 Dec 2026, as
        // at `shown`: the app never reads straight after its own write or delete, so no person
        // meets this. It falls if any other `vault::read` is ever added outside the start.)
        assert!(shown(|| raw::get(&paths, &part) == Ok(None) && !listed(&paths, "t2-sign-in").contains(&part)));
        assert_eq!(read(&paths, "t2-sign-in"), Err(Trouble::Garbled));
    }

    /// The fresh start on the Windows build (run under Wine): the credentials every 0.x kept
    /// under the app's service (its sign-in, a note, parts of both, its old password, its
    /// request keys) are never read as 1.x's own, and are all there, the same bytes, after 1.x
    /// has written, swept and forgotten under the same names.
    #[cfg(windows)]
    #[test]
    fn what_0x_kept_is_neither_read_nor_changed() {
        let (_dir, paths) = paths();
        let old = [
            "secret:t8-nexus-sign-in",
            "secret:t8-nexus-sign-in~00000000000000aa~0",
            "secret:t8-nexus-sign-in~00000000000000aa~1",
            "secret:t8-nexus-device",
            "secret:t8-lidarr-key",
            "t8-ada@https://music.example.org",
        ];
        let entry = |user: &str| keyring::Entry::new("Nexus Music", user).unwrap();
        for user in old {
            entry(user).set_secret(user.as_bytes()).unwrap();
        }
        assert!(shown(|| old.iter().all(|user| entry(*user).get_secret().is_ok_and(|bytes| bytes == user.as_bytes()))));
        assert_eq!(read(&paths, "t8-nexus-sign-in"), Ok(None), "0.x's sign-in is not 1.x's");
        assert!(mine(&paths, "t8-").is_empty());
        let large = "x".repeat(2 * BLOB_MAX);
        assert!(write(&paths, "t8-nexus-sign-in", &large));
        assert!(write(&paths, "t8-nexus-device", "ours"));
        assert!(shown(|| alone(&paths, "t8-nexus-sign-in", &large) && alone(&paths, "t8-nexus-device", "ours")));
        sweep(&paths, &["t8-nexus-sign-in", "t8-nexus-device"]);
        assert!(write(&paths, "t8-nexus-sign-in", "ours, short"));
        assert!(entry("secret:v1:t8-nexus-device").get_secret().is_ok(), "under a name of 1.x's own");
        assert!(shown(|| alone(&paths, "t8-nexus-sign-in", "ours, short")));
        assert!(forget(&paths, "t8-nexus-sign-in") && forget(&paths, "t8-nexus-device"));
        assert!(shown(|| gone(&paths, "t8-nexus-sign-in") && gone(&paths, "t8-nexus-device")));
        for user in old {
            assert_eq!(entry(user).get_secret().unwrap(), user.as_bytes(), "{user}");
            let _ = entry(user).delete_credential();
        }
    }

    /// W7c item 13: a length the store hands back over one credential's limit is never used:
    /// a head or a part that long is garbled.
    #[cfg(not(windows))]
    #[test]
    fn a_length_over_the_limit_is_never_used() {
        let (_dir, paths) = paths();
        let mut head = MARK.to_vec();
        head.extend_from_slice(WHOLE);
        head.resize(BLOB_MAX + 1, b'x');
        std::fs::write(paths.secret_file("secret-t9-big"), &head).unwrap();
        assert_eq!(read(&paths, "t9-big"), Err(Trouble::Garbled));
        assert!(write(&paths, "t9-parts", &"y".repeat(2 * BLOB_MAX)));
        let part = mine(&paths, "t9-parts").into_iter().find(|name| name.ends_with("~0")).unwrap();
        std::fs::write(paths.secret_file(&format!("secret-{part}")), vec![b'y'; BLOB_MAX + 1]).unwrap();
        assert_eq!(read(&paths, "t9-parts"), Err(Trouble::Garbled));
    }

    /// A write cut short leaves the record before, whole; its stray parts go at the sweep.
    #[test]
    fn a_write_that_fails_leaves_what_was_there_and_its_parts_are_swept() {
        let (_dir, paths) = paths();
        let before = "b".repeat(2 * BLOB_MAX);
        assert!(write(&paths, "t3-sign-in", &before));
        assert!(shown(|| alone(&paths, "t3-sign-in", &before)));
        // The head's write fails (the store full): the parts written go, the record stays.
        let after = "a".repeat(5 * BLOB_MAX);
        fail_writes(Some("t3-sign-in"));
        assert!(!write(&paths, "t3-sign-in", &after));
        assert!(!forget(&paths, "t3-sign-in"));
        fail_writes(None);
        assert!(shown(|| alone(&paths, "t3-sign-in", &before)));
        // Parts of a write killed before its head: swept, the record's own kept.
        lay(&paths, "t3-sign-in~00000000000000aa~0", b"stray");
        sweep(&paths, &["t3-sign-in"]);
        assert!(shown(|| raw::get(&paths, "t3-sign-in~00000000000000aa~0") == Ok(None)));
        assert!(shown(|| alone(&paths, "t3-sign-in", &before)));
    }

    /// VAULT-RED: Windows' store said "not there" of what the same thread had just written.
    /// Whichever time a write asks for its head and is told so, what it wrote is there after
    /// it, whole, and the next start leaves nothing else.
    #[test]
    fn a_wrong_not_there_during_a_write_costs_nothing_of_what_it_wrote() {
        let (_dir, paths) = paths();
        let (before, after) = ("b".repeat(2 * BLOB_MAX), "a".repeat(3 * BLOB_MAX));
        for nth in 1..=3 {
            assert!(forget(&paths, "t4-sign-in"));
            assert!(shown(|| gone(&paths, "t4-sign-in")));
            for value in [&before, &after] {
                miss_once(Some(("t4-sign-in", nth)));
                assert!(write(&paths, "t4-sign-in", value), "asked {nth}, {} bytes", value.len());
                miss_once(None);
                assert!(shown(|| reads_back(&paths, "t4-sign-in", value)), "asked {nth}, {} bytes", value.len());
                sweep(&paths, &["t4-sign-in"]);
                assert!(shown(|| alone(&paths, "t4-sign-in", value)), "asked {nth}, {} bytes: the head and its own parts, no others", value.len());
            }
        }
        assert!(forget(&paths, "t4-sign-in"));
    }

    /// The same at a start: one wrong "not there", or a head that does not read, deletes no
    /// part. Parts with no head by both of the store's answers (its listing and the ask) go.
    #[test]
    fn a_start_told_wrongly_that_there_is_no_head_keeps_its_parts() {
        let (_dir, paths) = paths();
        let kept = "k".repeat(2 * BLOB_MAX);
        assert!(write(&paths, "t5-sign-in", &kept));
        assert!(shown(|| alone(&paths, "t5-sign-in", &kept)));
        let names = listed(&paths, "t5-sign-in");
        miss_once(Some(("t5-sign-in", 1)));
        sweep(&paths, &["t5-sign-in"]);
        miss_once(None);
        assert!(shown(|| alone(&paths, "t5-sign-in", &kept)));
        // Bytes that are no head of this module's say nothing of whose the parts are.
        lay(&paths, "t5-sign-in", b"not a head");
        sweep(&paths, &["t5-sign-in"]);
        assert!(shown(|| listed(&paths, "t5-sign-in") == names));
        // A first write cut short before its head.
        assert!(raw::delete(&paths, "t5-sign-in"));
        assert!(shown(|| read(&paths, "t5-sign-in") == Ok(None) && listed(&paths, "t5-sign-in") == names[1..]));
        sweep(&paths, &["t5-sign-in"]);
        assert!(shown(|| gone(&paths, "t5-sign-in")));
    }

    /// What is forgotten is gone with all its parts, whatever the store says of the head, and
    /// with the parts of a write cut short before.
    #[test]
    fn a_forget_leaves_no_part_whatever_the_store_says_of_the_head() {
        let (_dir, paths) = paths();
        for nth in 1..=2 {
            let value = "f".repeat(2 * BLOB_MAX);
            assert!(write(&paths, "t6-sign-in", &value));
            assert!(shown(|| alone(&paths, "t6-sign-in", &value)));
            lay(&paths, "t6-sign-in~00000000000000aa~0", b"stray");
            miss_once(Some(("t6-sign-in", nth)));
            assert!(forget(&paths, "t6-sign-in"));
            miss_once(None);
            assert!(shown(|| gone(&paths, "t6-sign-in")), "asked {nth}");
        }
    }

    /// The form 1.0.0 to 1.0.2 wrote, byte for byte: read by this build, and still the one it
    /// writes, so that either reads what the other kept.
    #[test]
    fn the_form_is_the_one_1_0_2_reads_and_writes() {
        const SHA: &str = "ec26e22c9ceaeb5823043efb0fc1aaafa5dadcff205a5f3e5666fa06a772c8f2";
        let (_dir, paths) = paths();
        let value = "b".repeat(2 * BLOB_MAX);
        for index in 0..2 {
            assert!(raw::put(&paths, &format!("t7-sign-in~00112233445566ff~{index}"), "b".repeat(2560).as_bytes()));
        }
        assert!(raw::put(&paths, "t7-sign-in", format!("nexus-kept-1\nP\n00112233445566ff\n2\n5120\n{SHA}").as_bytes()));
        assert!(shown(|| alone(&paths, "t7-sign-in", &value)));
        sweep(&paths, &["t7-sign-in"]);
        assert!(shown(|| alone(&paths, "t7-sign-in", &value)));
        // Written over: the parts before are gone, and what is there is in the same form.
        assert!(write(&paths, "t7-sign-in", &value));
        assert!(shown(|| {
            alone(&paths, "t7-sign-in", &value) && !listed(&paths, "t7-sign-in").iter().any(|name| name.contains("00112233445566ff"))
        }));
        let head = String::from_utf8(raw::get(&paths, "t7-sign-in").unwrap().unwrap()).unwrap();
        let generation = head.split('\n').nth(2).unwrap().to_string();
        assert_ne!(generation, "00112233445566ff");
        assert_eq!(head, format!("nexus-kept-1\nP\n{generation}\n2\n5120\n{SHA}"));
        let mut names = mine(&paths, "t7-");
        names.sort();
        assert_eq!(names, ["t7-sign-in".to_string(), format!("t7-sign-in~{generation}~0"), format!("t7-sign-in~{generation}~1")]);
        assert!(write(&paths, "t7-sign-in", "short"));
        assert!(shown(|| raw::get(&paths, "t7-sign-in").unwrap().is_some_and(|bytes| bytes == b"nexus-kept-1\nW\nshort")));
        assert!(forget(&paths, "t7-sign-in"));
    }

    /// VAULT-START: at a start, one "not there" of a head or a part that the store lists is
    /// not taken for "nothing is kept", nor for "it does not read": either would have the app
    /// make a new device secret over the good one, or forget a good sign-in.
    #[test]
    fn a_start_does_not_take_one_wrong_not_there_for_an_answer() {
        let (_dir, paths) = paths();
        let kept = "k".repeat(2 * BLOB_MAX);
        assert!(write(&paths, "t10-sign-in", &kept));
        assert!(shown(|| alone(&paths, "t10-sign-in", &kept)));
        for name in listed(&paths, "t10-sign-in") {
            // A start that has asked often enough goes by the answer.
            miss_once(Some((name.as_str(), 1)));
            let told = read_as_it_stands(&paths, "t10-sign-in");
            assert_eq!(told, if name == "t10-sign-in" { Ok(None) } else { Err(Trouble::Garbled) }, "{name}");
            miss_once(Some((name.as_str(), 1)));
            let told = read(&paths, "t10-sign-in");
            miss_once(None);
            assert!(!matches!(told, Ok(None) | Err(Trouble::Garbled)), "not there once: {name}");
            assert!(shown(|| alone(&paths, "t10-sign-in", &kept)), "{name}");
        }
        assert!(forget(&paths, "t10-sign-in"));
    }

    /// VAULT-START: a start in the moments after a write may be told the head that was there
    /// before it. Its parts are gone; that is neither "it does not read", nor a reason to
    /// delete the parts of the record that is there.
    #[test]
    fn a_start_told_the_head_before_keeps_the_record_that_is_there() {
        let (_dir, paths) = paths();
        let (before, after) = ("b".repeat(2 * BLOB_MAX), "a".repeat(3 * BLOB_MAX));
        for before in [before.as_str(), "short"] {
            assert!(write(&paths, "t11-sign-in", before));
            assert!(shown(|| alone(&paths, "t11-sign-in", before)));
            let older = raw::get(&paths, "t11-sign-in").unwrap().unwrap();
            assert!(write(&paths, "t11-sign-in", &after));
            assert!(shown(|| alone(&paths, "t11-sign-in", &after)));
            if before != "short" {
                older_once("t11-sign-in", &older);
                let told = read(&paths, "t11-sign-in");
                assert!(!matches!(told, Ok(None) | Err(Trouble::Garbled)));
            }
            older_once("t11-sign-in", &older);
            sweep(&paths, &["t11-sign-in"]);
            miss_once(None);
            assert!(shown(|| alone(&paths, "t11-sign-in", &after)), "over {} bytes", before.len());
        }
        assert!(forget(&paths, "t11-sign-in"));
    }

    /// VAULT-START: "no such entry" of what the store lists is not a delete that was done: a
    /// sign-out would say so and leave the sign-in for the next start.
    #[test]
    fn a_forget_told_no_such_entry_of_what_is_there_does_not_say_done() {
        let (_dir, paths) = paths();
        assert!(write(&paths, "t12-sign-in", "kept"));
        assert!(shown(|| alone(&paths, "t12-sign-in", "kept")));
        no_entry(Some(("t12-sign-in", 1)));
        assert!(forget(&paths, "t12-sign-in"), "once: asked again");
        no_entry(None);
        assert!(shown(|| gone(&paths, "t12-sign-in")));
        assert!(forget(&paths, "t12-sign-in"), "what is not there is forgotten");
        assert!(write(&paths, "t12-sign-in", "kept"));
        assert!(shown(|| alone(&paths, "t12-sign-in", "kept")));
        no_entry(Some(("t12-sign-in", usize::MAX)));
        let said = forget(&paths, "t12-sign-in");
        no_entry(None);
        assert!(!said, "told so every time: not done");
        assert!(shown(|| alone(&paths, "t12-sign-in", "kept")));
        assert!(forget(&paths, "t12-sign-in"));
    }

    /// SIGN-OUT-HOLDS: the second look forgets what is there again, whole or in part, whether the
    /// store gives it or only lists it; it says done only once it finds nothing. What was kept
    /// since is left.
    #[test]
    fn a_second_look_forgets_what_came_back_and_nothing_kept_since() {
        let (_dir, paths) = paths();
        let name = "t13-sign-in";
        let old = "o".repeat(2 * BLOB_MAX);
        let ours = |text: &str| text == old;
        assert!(forget_again(&paths, name, ours), "nothing there");
        assert!(write(&paths, name, &old));
        assert!(shown(|| alone(&paths, name, &old)));
        assert!(!forget_again(&paths, name, ours), "it was there");
        assert!(shown(|| gone(&paths, name)));
        assert!(forget_again(&paths, name, ours));
        // One of its parts alone, and its head alone.
        for left in [part_name(name, "00000000000000aa", 1), name.to_string()] {
            let head = [MARK, PARTS, Parts { generation: "00000000000000aa".into(), count: 1, len: 1, sha: "0".repeat(64) }.line().as_bytes()].concat();
            lay(&paths, &left, &head);
            assert!(shown(|| listed(&paths, name) == [left.clone()]));
            assert!(!forget_again(&paths, name, ours), "{left}");
            assert!(shown(|| gone(&paths, name)), "{left}");
        }
        // Another record is there since.
        let new = "n".repeat(2 * BLOB_MAX);
        assert!(write(&paths, name, &new));
        assert!(shown(|| alone(&paths, name, &new)));
        assert!(forget_again(&paths, name, ours));
        assert!(shown(|| alone(&paths, name, &new)));
        assert!(forget(&paths, name));
    }
}
