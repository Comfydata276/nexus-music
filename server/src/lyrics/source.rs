//! Five read-only Subsonic forms, as Aurral answers them. The server, never the caller,
//! supplies the base address. No user session or administrator credential is used here.
//!
//! **What Aurral does that shapes this:**
//! - Its scan status has a count and no time. The time comes from `getIndexes`: asked with a
//!   far future `ifModifiedSince` it answers with `lastModified` alone, the moment anything in
//!   the library last changed.
//! - The empty search lists a recording once for each album it is on: `song:<key>` for its
//!   first album, `album-song:<row>:<key>` for each other. The count is of recordings. One of
//!   them is read and indexed; the others only if it has no words, as Aurral looks for the
//!   words beside the file of the album it is asked for.
use std::{collections::{BTreeMap, BTreeSet}, fs, io::Read, path::Path, time::Duration};

use axum::http::{Method, header::{CONTENT_RANGE, RETRY_AFTER}};
use http_body_util::{BodyExt, Limited};
use nexus_core::{ids, library::{NEVER_SINCE_MS, Stamp}, nexus::{account::MusicSalt, music::{SaltedToken, sign_in_refused}}, text::encode};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::time::Instant;
use zeroize::Zeroizing;

use crate::{accounts::{session::{Accounts, Clock}, setup::random}, music::{MusicClient, aurral::As}};
use super::index::{MAX_BODY, MAX_SONGS, Songs};

const PAGE: usize = 200;
/// On how many more albums a recording's words are looked for.
const MORE_ALBUMS: usize = 4;
/// The least time from one question to the next, for the lyrics.
pub(crate) const APART: Duration = Duration::from_millis(250);
/// What Aurral lets one login ask in a quarter of an hour (3.5.2, `rateLimit.ts`); after that it
/// refuses everything until the quarter is over.
pub(crate) const ASKED_AT_MOST: u128 = 5_000;
pub(crate) const COUNTED_OVER: Duration = Duration::from_secs(15 * 60);
const LIBRARY_WITHIN: Duration = Duration::from_secs(20);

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

/// What a listing has met so far.
#[derive(Default)]
struct Listed {
    /// Every row's ID: a page with none that is new means the paging went nowhere.
    seen: BTreeSet<String>,
    /// The IDs of each recording, its first album's in front if it was met; none where none
    /// of them can be used here.
    recordings: BTreeMap<String, Vec<String>>,
}

pub struct Reader {
    #[cfg(test)]
    fake: Option<tests::Transport>,
    client: MusicClient,
    internal: String,
    name: String,
    password: Zeroizing<String>,
    next: Instant,
    apart: Duration,
    clock: Clock,
    pub identity: String,
    /// The last listing that did not have as many recordings as were counted, if the library
    /// was the same before and after it.
    uneven: Option<(Stamp, usize)>,
}

async fn pace(next: &mut Instant, apart: Duration) {
    tokio::time::sleep_until(*next).await;
    *next = Instant::now() + apart;
}

/// How long a busy server asked to be left alone, in seconds.
fn wait(retry: Option<&str>, now: u64) -> u64 {
    retry.and_then(|s| s.trim().parse::<u64>().ok().or_else(|| {
        nexus_core::time::http_date(s).map(|at| (at.max(0) as u64).saturating_sub(now))
    })).unwrap_or(0)
}

fn read_reply(status: u16, raw: Option<&[u8]>, retry: Option<&str>, now: u64) -> Result<Value, Failure> {
    if matches!(status, 401 | 403) { return Err(Failure::Denied); }
    if status != 200 {
        return Err(Failure::Later(wait(retry, now)));
    }
    let mut root: Value = serde_json::from_slice(raw.ok_or(Failure::BadItem)?).map_err(|_| Failure::BadItem)?;
    let reply = root.get_mut("subsonic-response").ok_or(Failure::BadItem)?.take();
    match reply["status"].as_str() {
        Some("ok") => Ok(reply),
        Some("failed") => match reply["error"]["code"].as_u64() {
            Some(code) if code == 50 || sign_in_refused(code) => Err(Failure::Denied),
            Some(70) => Err(Failure::BadItem),
            _ => Err(Failure::Later(0)),
        },
        _ => Err(Failure::BadItem),
    }
}

fn verify_reply(reply: Result<Value, Failure>, name: &str) -> Result<(), Failure> {
    match reply {
        // Aurral keeps every name in small letters and takes any spelling of it at sign-in.
        Ok(r) if r["user"]["username"].as_str().is_some_and(|user| user.eq_ignore_ascii_case(name))
            && r["user"]["adminRole"].as_bool() == Some(false) => Ok(()),
        // An unreadable identity must close access even on an hourly recheck.
        Ok(_) | Err(Failure::BadItem) => Err(Failure::Denied),
        Err(other) => Err(other),
    }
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
            let recording = ids::recording(id);
            let first = recording == id;
            let kept = self.recordings.entry(recording.into_owned()).or_default();
            if ids::ok(id) { kept.insert(if first { 0 } else { kept.len() }, id.to_owned()); }
        }
        if self.recordings.len() > MAX_SONGS || !songs.is_empty() && self.seen.len() == before {
            return Err(Failure::BadItem);
        }
        Ok(songs.len())
    }

    fn songs(self) -> Songs {
        self.recordings.into_values().filter_map(|ids| {
            let mut ids = ids.into_iter();
            Some((ids.next()?, ids.take(MORE_ALBUMS).collect()))
        }).collect()
    }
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
    /// The reader whose sign-in the file at `path` holds; none if there is no file. What is wrong
    /// with a file is said in words of this program's own: **nothing of what is in it**.
    pub fn load(path: &Path, accounts: &Accounts) -> Result<Option<Self>, &'static str> {
        const UNREADABLE: &str = "it can't be read by this server: it must belong to user 65532, mode 0400";
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct File { internal: String, name: String, password: String }

        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(UNREADABLE),
        };
        if meta.is_dir() { return Err("a folder is there in its place. Docker makes one when the file is not there yet: remove the folder, write the file, and make the container again"); }
        if !meta.is_file() { return Err("it is a link or something else than a file: mount the file itself"); }
        if meta.len() > 4096 { return Err("it is longer than 4 KB"); }
        if !private_reader(&meta) { return Err("others may read it or it may be written to: its mode must be 0400, and its owner user 65532"); }
        let file = fs::File::open(path).map_err(|_| UNREADABLE)?;
        if !private_reader(&file.metadata().map_err(|_| UNREADABLE)?) { return Err("it was changed while it was being read: start again"); }
        let mut raw = Zeroizing::new(Vec::with_capacity(4097));
        file.take(4097).read_to_end(&mut raw).map_err(|_| UNREADABLE)?;
        if raw.len() > 4096 { return Err("it is longer than 4 KB"); }
        let File { internal, name, password } = serde_json::from_slice(&raw)
            .map_err(|_| "it is not JSON with three texts, `internal`, `name` and `password`, and nothing else")?;
        let password = Zeroizing::new(password);
        if internal != accounts.music.internal { return Err("its `internal` is not letter for letter what NEXUS_MUSIC_SERVER is, or ends in a slash"); }
        if !crate::music::aurral::valid_username(&name) { return Err("its `name` is not a user name Aurral has: only letters, numbers, dots, underscores, plus signs and dashes, 64 at most, and no email address"); }
        if password.is_empty() { return Err("its `password` is empty"); }
        if password.len() > 1024 { return Err("its `password` is longer than 1,024 characters"); }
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
            next: Instant::now(), apart: APART, clock: accounts.clock.clone(), uneven: None,
        }))
    }

    /// One that asks less often than the lyrics do.
    pub(crate) fn slowed(self, apart: Duration) -> Self { Self { apart, ..self } }

    async fn turn(&mut self) -> Result<(), Failure> {
        pace(&mut self.next, self.apart).await;
        if super::worker::pause((self.clock)() / 1000) > 0 { Err(Failure::Maintenance) } else { Ok(()) }
    }

    /// One of Aurral's own answers about its library.
    pub(crate) async fn library(&mut self, path: &str, ceiling: usize) -> Result<Vec<u8>, Failure> {
        let header = As::Person { name: &self.name, password: &self.password }.header();
        self.turn().await?;
        let request = self.client.catalogue(&self.internal, path, Method::GET, &header, &[], ceiling, LIBRARY_WITHIN);
        #[cfg(test)]
        let request = async {
            if let Some(fake) = &mut self.fake { fake(path, "") } else { request.await }
        };
        match request.await.ok_or(Failure::Later(0))? {
            (200, Some(body), _) => Ok(body),
            (200, None, _) => Err(Failure::Oversized),
            (401 | 403, ..) => Err(Failure::Denied),
            (_, _, retry) => Err(Failure::Later(wait(retry.as_deref(), (self.clock)() / 1000))),
        }
    }

    /// A piece of a song's file as it is on the disk, if the whole of it has that size.
    pub(crate) async fn piece(&mut self, id: &str, size: u64, from: u64, count: usize) -> Result<Vec<u8>, Failure> {
        let last = from.saturating_add(count as u64).saturating_sub(1);
        self.turn().await?;
        let salt = MusicSalt::from_random(*random().ok_or(Failure::Later(0))?);
        let pair = SaltedToken::from_password(self.password.as_bytes(), salt);
        let path = Zeroizing::new(format!("/rest/stream?v=1.16.1&c=nexus-music&format=raw&u={}&s={}&t={}&id={}",
            encode(&self.name), pair.salt().as_str(), pair.token().expose_hex().as_str(), encode(id)));
        let request = async {
            let opened = self.client.open(&self.internal, &path, None, Some(&format!("bytes={from}-{last}")), LIBRARY_WITHIN).await?;
            let said = |name| opened.headers.get(name).and_then(|value| value.to_str().ok()).map(str::to_owned);
            // Of a whole file nothing is read: it was a piece that was asked for.
            if opened.status != 206 { return Some((opened.status, None, said(RETRY_AFTER))); }
            let range = said(CONTENT_RANGE);
            let body = tokio::time::timeout(LIBRARY_WITHIN, Limited::new(opened.body, count).collect()).await.ok()?.ok()?;
            Some((206, Some(body.to_bytes().to_vec()), range))
        };
        #[cfg(test)]
        let request = async {
            if let Some(fake) = &mut self.fake { fake("/rest/stream", &format!("{id} {from}-{last}")) } else { request.await }
        };
        match request.await.ok_or(Failure::Later(0))? {
            (206, Some(body), Some(range)) if range == format!("bytes {from}-{last}/{size}") && body.len() == count => Ok(body),
            // The file is not the one that was listed any more, or is not there at all.
            (200 | 206 | 404 | 416, ..) => Err(Failure::BadItem),
            (401 | 403, ..) => Err(Failure::Denied),
            (_, _, retry) => Err(Failure::Later(wait(retry.as_deref(), (self.clock)() / 1000))),
        }
    }

    async fn ask(&mut self, path: &str, extra: &str, ceiling: usize) -> Result<Value, Failure> {
        let salt = MusicSalt::from_random(*random().ok_or(Failure::Later(0))?);
        let pair = SaltedToken::from_password(self.password.as_bytes(), salt);
        let form = Zeroizing::new(format!("v=1.16.1&c=nexus-music&f=json&u={}&s={}&t={}{}",
            encode(&self.name), pair.salt().as_str(), pair.token().expose_hex().as_str(), extra));
        self.turn().await?;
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

    pub async fn shelf(&mut self) -> Result<Stamp, Failure> {
        let scan = self.ask("/rest/getScanStatus", "", 16 * 1024).await?;
        let scan = &scan["scanStatus"];
        if scan["scanning"].as_bool().ok_or(Failure::BadItem)? { return Err(Failure::Scanning); }
        let count = scan["count"].as_u64().filter(|&n| n <= MAX_SONGS as u64).ok_or(Failure::BadItem)?;
        let indexes = self.ask("/rest/getIndexes", &format!("&ifModifiedSince={NEVER_SINCE_MS}"), 16 * 1024).await?;
        let changed_ms = indexes["indexes"]["lastModified"].as_u64().ok_or(Failure::BadItem)?;
        Ok(Stamp { count, changed_ms })
    }

    /// One ID for every recording. The rows are asked for by place, to the first empty page: a
    /// page may be short in the middle, where a row went as it was read.
    pub async fn list(&mut self, before: Stamp) -> Result<Songs, Failure> {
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
        let met = listed.recordings.len();
        if after.count == before.count && met as u64 == before.count { return Ok(listed.songs()); }
        if after != before { return Err(Failure::Scanning); }
        // The same difference twice, of a library that did not change: Aurral counts otherwise
        // than it lists, and will go on doing so.
        if self.uneven.replace((before, met)) == Some((before, met)) { return Ok(listed.songs()); }
        Err(Failure::Mismatch)
    }

    async fn lyrics(&mut self, id: &str) -> Result<Option<String>, Failure> {
        text(&self.ask("/rest/getLyricsBySongId", &format!("&id={}", encode(id)), 512 * 1024).await?)
    }

    /// The words of a recording: beside its first album's file, else beside another's. Only the
    /// first answer may call the song unreadable.
    pub async fn words(&mut self, id: &str, more: &[String]) -> Result<Option<String>, Failure> {
        let mut found = self.lyrics(id).await?;
        for id in more {
            if found.is_some() { break; }
            found = match self.lyrics(id).await { Err(Failure::BadItem) => None, answer => answer? };
        }
        Ok(found)
    }
}

#[cfg(test)]
pub(crate) mod tests;
