//! Five read-only Subsonic forms, as Aurral answers them. The server, never the caller,
//! supplies the base address. No user session or administrator credential is used here.
//!
//! **What Aurral does that shapes this:**
//! - Its scan status has a count and no time. The time comes from `getIndexes`: asked with a
//!   far future `ifModifiedSince` it answers with `lastModified` alone, the moment anything in
//!   the library last changed.
//! - The empty search lists a recording once for each album it is on: `song:<key>` for its
//!   first album, `album-song:<row>:<key>` for each other. The count is of recordings. Their
//!   words are the same, so one of them is read and indexed.
use std::{collections::{BTreeMap, BTreeSet}, fs, io::Read, path::Path, time::Duration};

use nexus_core::{nexus::{account::MusicSalt, lyrics, music::SaltedToken}, text::encode};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::time::Instant;
use zeroize::Zeroizing;

use crate::{accounts::{session::{Accounts, Clock}, setup::random}, music::MusicClient};
use super::index::{MAX_BODY, MAX_SONGS};

const PAGE: usize = 200;
/// Later than any library's last change, so that `getIndexes` leaves the artists out
/// (9999-12-31, in milliseconds).
const FAR_FUTURE: u64 = 253_402_300_799_000;

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Denied,
    Later(u64),
    BadItem,
    Scanning,
    Mismatch,
    Oversized,
    Maintenance,
    Cache,
    Damaged,
}

pub fn damaged(error: &rusqlite::Error) -> bool {
    use rusqlite::ErrorCode::{DatabaseCorrupt, NotADatabase};
    matches!(error.sqlite_error_code(), Some(DatabaseCorrupt | NotADatabase))
}

impl From<rusqlite::Error> for Failure {
    fn from(error: rusqlite::Error) -> Self {
        if damaged(&error) { Self::Damaged } else { Self::Cache }
    }
}

/// The library as it stood: how many recordings, and when anything in it last changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shelf {
    pub count: usize,
    pub changed: u64,
}

impl Shelf {
    /// What the index keeps of the time, to be compared for being the same and nothing else.
    pub fn stamp(&self) -> String { self.changed.to_string() }
}

/// What a listing has met so far.
#[derive(Default)]
struct Listed {
    /// Every row's ID: a page with none that is new means the paging went nowhere.
    seen: BTreeSet<String>,
    /// One ID for each recording, its first album's where there is one; `None` where no ID
    /// of it can be used here.
    recordings: BTreeMap<String, Option<String>>,
}

pub struct Reader {
    #[cfg(test)]
    fake: Option<tests::Transport>,
    client: MusicClient,
    internal: String,
    name: String,
    password: Zeroizing<String>,
    next: Instant,
    clock: Clock,
    pub identity: String,
}

async fn pace(next: &mut Instant) {
    tokio::time::sleep_until(*next).await;
    *next = Instant::now() + Duration::from_millis(250);
}

fn read_reply(status: u16, raw: Option<&[u8]>, retry: Option<&str>, now: u64) -> Result<Value, Failure> {
    if matches!(status, 401 | 403) { return Err(Failure::Denied); }
    if status != 200 {
        let wait = retry.and_then(|s| s.trim().parse::<u64>().ok().or_else(|| {
            nexus_core::time::http_date(s).map(|at| (at.max(0) as u64).saturating_sub(now))
        })).unwrap_or(0);
        return Err(Failure::Later(wait));
    }
    let mut root: Value = serde_json::from_slice(raw.ok_or(Failure::BadItem)?).map_err(|_| Failure::BadItem)?;
    let reply = root.get_mut("subsonic-response").ok_or(Failure::BadItem)?.take();
    match reply["status"].as_str() {
        Some("ok") => Ok(reply),
        Some("failed") => match reply["error"]["code"].as_u64() {
            Some(40 | 41 | 50) => Err(Failure::Denied),
            Some(70) => Err(Failure::BadItem),
            _ => Err(Failure::Later(0)),
        },
        _ => Err(Failure::BadItem),
    }
}

fn verify_reply(reply: Result<Value, Failure>, name: &str) -> Result<(), Failure> {
    match reply {
        Ok(r) if r["user"]["username"].as_str() == Some(name)
            && r["user"]["adminRole"].as_bool() == Some(false) => Ok(()),
        // An unreadable identity must close access even on an hourly recheck.
        Ok(_) | Err(Failure::BadItem) => Err(Failure::Denied),
        Err(other) => Err(other),
    }
}

/// The recording a row is of, and whether the row is its first album's.
fn recording(id: &str) -> (&str, bool) {
    if let Some(key) = id.strip_prefix("song:") { return (key, true); }
    let copy = id.strip_prefix("album-song:").and_then(|rest| rest.split_once(':'))
        .filter(|(row, key)| !key.is_empty() && !row.is_empty() && row.bytes().all(|b| b.is_ascii_digit()));
    copy.map_or((id, false), |(_, key)| (key, false))
}

impl Listed {
    /// How many rows the page had. An ID that cannot be used here still counts as a recording,
    /// so that one song with an odd name does not keep every other song out of the index.
    fn page(&mut self, page: &Value) -> Result<usize, Failure> {
        let result = page["searchResult3"].as_object().ok_or(Failure::BadItem)?;
        let Some(songs) = result.get("song") else { return Ok(0); };
        let songs = songs.as_array().ok_or(Failure::BadItem)?;
        if songs.len() > PAGE { return Err(Failure::BadItem); }
        let before = self.seen.len();
        for song in songs {
            let id = song["id"].as_str().filter(|id| !id.is_empty()).ok_or(Failure::BadItem)?;
            if !self.seen.insert(id.to_owned()) { continue; }
            let (key, first) = recording(id);
            let usable = lyrics::valid_id(id).then(|| id.to_owned());
            let kept = self.recordings.entry(key.to_owned()).or_default();
            if usable.is_some() && (first || kept.is_none()) { *kept = usable; }
        }
        if self.recordings.len() > MAX_SONGS || !songs.is_empty() && self.seen.len() == before {
            return Err(Failure::BadItem);
        }
        Ok(songs.len())
    }

    fn ids(self) -> BTreeSet<String> { self.recordings.into_values().flatten().collect() }
}

fn text(reply: &Value) -> Result<Option<String>, Failure> {
    let list = reply["lyricsList"].as_object().ok_or(Failure::BadItem)?;
    let Some(sets) = list.get("structuredLyrics") else { return Ok(None); };
    let mut plain = None;
    for set in sets.as_array().ok_or(Failure::BadItem)? {
        let synced = set["synced"].as_bool().ok_or(Failure::BadItem)?;
        let mut body = String::new();
        for line in set["line"].as_array().ok_or(Failure::BadItem)? {
            let value = line["value"].as_str().ok_or(Failure::BadItem)?.trim();
            if value.is_empty() { continue; }
            if !body.is_empty() { body.push('\n'); }
            body.push_str(value);
            if body.len() > MAX_BODY { return Err(Failure::BadItem); }
        }
        if body.is_empty() { continue; }
        if synced { return Ok(Some(body)); }
        plain.get_or_insert(body);
    }
    Ok(plain)
}

fn private_reader(meta: &fs::Metadata) -> bool {
    if !meta.is_file() || meta.len() > 4096 { return false; }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o777 == 0o400
    }
    #[cfg(not(unix))]
    meta.permissions().readonly()
}

impl Reader {
    pub fn load(path: &Path, accounts: &Accounts) -> Result<Option<Self>, ()> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct File { internal: String, name: String, password: String }

        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(()),
        };
        if !private_reader(&meta) { return Err(()); }
        let file = fs::File::open(path).map_err(|_| ())?;
        if !private_reader(&file.metadata().map_err(|_| ())?) { return Err(()); }
        let mut raw = Zeroizing::new(Vec::with_capacity(4097));
        file.take(4097).read_to_end(&mut raw).map_err(|_| ())?;
        if raw.len() > 4096 { return Err(()); }
        let File { internal, name, password } = serde_json::from_slice(&raw).map_err(|_| ())?;
        let password = Zeroizing::new(password);
        if internal != accounts.music.internal || !crate::music::aurral::valid_username(&name)
            || password.is_empty() || password.len() > 1024 { return Err(()); }
        let mut digest = Sha256::new();
        digest.update(accounts.backend.as_bytes());
        digest.update(internal.as_bytes());
        digest.update([0]);
        digest.update(name.as_bytes());
        let identity = digest.finalize().iter().map(|b| format!("{b:02x}")).collect();
        Ok(Some(Self {
            #[cfg(test)]
            fake: None,
            client: accounts.music.client.clone(), internal, name, password, identity,
            next: Instant::now(), clock: accounts.clock.clone(),
        }))
    }

    async fn ask(&mut self, path: &str, extra: &str, ceiling: usize) -> Result<Value, Failure> {
        let salt = MusicSalt::from_random(*random().ok_or(Failure::Later(0))?);
        let pair = SaltedToken::from_password(self.password.as_bytes(), salt);
        let form = Zeroizing::new(format!("v=1.16.1&c=nexus-music&f=json&u={}&s={}&t={}{}",
            encode(&self.name), pair.salt().as_str(), pair.token().expose_hex().as_str(), extra));
        pace(&mut self.next).await;
        if super::worker::pause((self.clock)() / 1000) > 0 { return Err(Failure::Maintenance); }
        let request = self.client.lyric_read(&self.internal, path, form.as_bytes(), ceiling);
        #[cfg(test)]
        let request = async {
            if let Some(fake) = &mut self.fake { fake(path, extra) } else { request.await }
        };
        let (status, body, retry) = request.await.ok_or(Failure::Later(0))?;
        if path == "/rest/search3" && status == 200 && body.is_none() {
            return Err(Failure::Oversized);
        }
        read_reply(status, body.as_deref(), retry.as_deref(), (self.clock)() / 1000)
    }

    pub async fn verify(&mut self) -> Result<(), Failure> {
        let extra = format!("&username={}", encode(&self.name));
        let reply = self.ask("/rest/getUser", &extra, 16 * 1024).await;
        verify_reply(reply, &self.name)
    }

    pub async fn shelf(&mut self) -> Result<Shelf, Failure> {
        let scan = self.ask("/rest/getScanStatus", "", 16 * 1024).await?;
        let scan = &scan["scanStatus"];
        if scan["scanning"].as_bool().ok_or(Failure::BadItem)? { return Err(Failure::Scanning); }
        let count = scan["count"].as_u64().and_then(|n| usize::try_from(n).ok())
            .filter(|&n| n <= MAX_SONGS).ok_or(Failure::BadItem)?;
        let indexes = self.ask("/rest/getIndexes", &format!("&ifModifiedSince={FAR_FUTURE}"), 16 * 1024).await?;
        let changed = indexes["indexes"]["lastModified"].as_u64().ok_or(Failure::BadItem)?;
        Ok(Shelf { count, changed })
    }

    /// One ID for every recording. The rows are asked for by place, to the first empty page: a
    /// page may be short in the middle, where a row went as it was read.
    pub async fn list(&mut self, before: &Shelf) -> Result<BTreeSet<String>, Failure> {
        let mut listed = Listed::default();
        let (mut size, mut place) = (PAGE, 0);
        loop {
            let extra = format!("&query=&artistCount=0&albumCount=0&songCount={size}&songOffset={place}");
            let page = match self.ask("/rest/search3", &extra, 2 * 1024 * 1024).await {
                Err(Failure::Oversized) if size > 1 => {
                    size /= 2;
                    continue;
                }
                result => result?,
            };
            let received = listed.page(&page)?;
            if received > size { return Err(Failure::BadItem); }
            if received == 0 { break; }
            place += size;
        }
        // Every recording counted before and after was met, so nothing slipped between two
        // pages, whatever else about the library changed meanwhile (the next look sees that).
        let after = self.shelf().await?;
        if after.count == before.count && listed.recordings.len() == before.count { return Ok(listed.ids()); }
        Err(if &after == before { Failure::Mismatch } else { Failure::Scanning })
    }

    pub async fn lyrics(&mut self, id: &str) -> Result<Option<String>, Failure> {
        text(&self.ask("/rest/getLyricsBySongId", &format!("&id={}", encode(id)), 512 * 1024).await?)
    }
}

#[cfg(test)]
mod tests;
