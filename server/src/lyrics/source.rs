//! Four read-only Subsonic forms. The server, never the caller, supplies the
//! base address. No user session or administrator credential is used here.
use std::{collections::BTreeSet, fs, io::Read, path::Path, time::Duration};

use nexus_core::{nexus::{account::MusicSalt, lyrics, music::SaltedToken}, text::encode};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::time::Instant;
use zeroize::Zeroizing;

use crate::{accounts::{session::{Accounts, Clock}, setup::random}, music::MusicClient};
use super::index::{MAX_BODY, MAX_SONGS};

const PAGE: usize = 200;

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

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Scan {
    pub count: usize,
    pub last_scan: String,
    scanning: bool,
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

fn append(ids: &mut BTreeSet<String>, page: &Value, count: usize) -> Result<usize, Failure> {
    let result = page["searchResult3"].as_object().ok_or(Failure::BadItem)?;
    let Some(songs) = result.get("song") else { return Ok(0); };
    let songs = songs.as_array().ok_or(Failure::BadItem)?;
    if songs.len() > PAGE { return Err(Failure::BadItem); }
    if ids.len() + songs.len() > count { return Err(Failure::Mismatch); }
    for song in songs {
        let id = song["id"].as_str().filter(|s| lyrics::valid_id(s)).ok_or(Failure::BadItem)?;
        if !ids.insert(id.to_owned()) { return Err(Failure::BadItem); }
    }
    Ok(songs.len())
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
        if internal != accounts.music.internal || !crate::music::navidrome::valid_username(&name)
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

    pub async fn scan(&mut self) -> Result<Scan, Failure> {
        let mut reply = self.ask("/rest/getScanStatus", "", 16 * 1024).await?;
        let scan: Scan = serde_json::from_value(reply["scanStatus"].take()).map_err(|_| Failure::BadItem)?;
        if scan.scanning { return Err(Failure::Scanning); }
        if scan.count > MAX_SONGS || scan.last_scan.is_empty() || scan.last_scan.len() > 128 {
            return Err(Failure::BadItem);
        }
        Ok(scan)
    }

    pub async fn list(&mut self, before: &Scan) -> Result<BTreeSet<String>, Failure> {
        let mut ids = BTreeSet::new();
        let mut size = PAGE;
        loop {
            let extra = format!("&query=&artistCount=0&albumCount=0&songCount={size}&songOffset={}", ids.len());
            let page = match self.ask("/rest/search3", &extra, 2 * 1024 * 1024).await {
                Err(Failure::Oversized) if size > 1 => {
                    size /= 2;
                    continue;
                }
                result => result?,
            };
            let received = match append(&mut ids, &page, before.count) {
                Err(Failure::Mismatch) if &self.scan().await? != before => return Err(Failure::Scanning),
                result => result?,
            };
            if received > size { return Err(Failure::BadItem); }
            if received < size { break; }
        }
        if &self.scan().await? != before { return Err(Failure::Scanning); }
        if ids.len() != before.count { return Err(Failure::Mismatch); }
        Ok(ids)
    }

    pub async fn lyrics(&mut self, id: &str) -> Result<Option<String>, Failure> {
        text(&self.ask("/rest/getLyricsBySongId", &format!("&id={}", encode(id)), 512 * 1024).await?)
    }
}

#[cfg(test)]
mod tests;
