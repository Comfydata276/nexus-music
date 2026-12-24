//! Files Aurral found and is not sure of. Whose they are, what a person may do about them, and
//! the one way to hear one: a ticket, made for a person who may, that is good for that very
//! file and for a quarter of an hour. The file goes through this server and is not kept here.
//!
//! Aurral lets only the one it has a job for hear its file, and a job may be shared. So who may
//! is decided here, by whose request it is, and the file is then fetched as the admin. What
//! *changes* something is done as the person, as everything else of theirs is.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::State as Of;
use axum::http::header::{ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE};
use axum::http::{HeaderMap, HeaderValue, Response, StatusCode};
use nexus_core::nexus::asks::{Held, Mbid, Refusal, SOUND_HEADER, Sound, State, TICKET_MS, This, Ticket, WHO_DECIDES, What};
use tokio::sync::Semaphore;

use super::Asks;
use super::aurral::{Doing, Trouble, Who};
use super::rows::{self, Kept};
use super::work::{By, Step, refused};
use crate::serve::refusal;

/// So many are listened to at once, everybody together.
const SOUNDS: usize = 8;
/// Of one person's tickets the newest so many are good: a player uses one, over and over.
const TICKETS: usize = 4;

/// One song that waits for somebody to say whether it is the right one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Blocked {
    pub held: Held,
    /// The album it was looked for on, unless it was for a playlist of Aurral's own.
    pub album: Option<Mbid>,
}

/// Who may hear which file, until when.
#[derive(Clone)]
struct Hearing { account: u64, this: This, until: u64 }

pub(super) struct Shared {
    /// As the last look found them, the longest held first.
    now: Mutex<Arc<Vec<Blocked>>>,
    /// Never written down: a restart ends them all.
    tickets: Mutex<HashMap<String, Hearing>>,
    sounds: Arc<Semaphore>,
}

impl Default for Shared {
    fn default() -> Self { Self { now: Mutex::default(), tickets: Mutex::default(), sounds: Arc::new(Semaphore::new(SOUNDS)) } }
}

impl Shared {
    pub(super) fn found(&self, blocked: Vec<Blocked>) { *self.now.lock().unwrap() = Arc::new(blocked); }

    fn ticket(&self, account: u64, this: This, now: u64) -> Option<Ticket> {
        let bytes = crate::accounts::setup::random::<32>()?;
        let text: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        let ticket = Ticket::new(&text)?;
        let mut tickets = self.tickets.lock().unwrap();
        tickets.retain(|_, hearing| hearing.until > now);
        let mut own: Vec<(u64, String)> = tickets.iter().filter(|(_, hearing)| hearing.account == account).map(|(ticket, hearing)| (hearing.until, ticket.clone())).collect();
        own.sort();
        for (_, old) in own.iter().rev().skip(TICKETS - 1) { tickets.remove(old); }
        tickets.insert(text, Hearing { account, this, until: now + TICKET_MS });
        Some(ticket)
    }

    fn hearing(&self, headers: &HeaderMap, now: u64) -> Option<Hearing> {
        let mut values = headers.get_all(SOUND_HEADER).iter();
        let ticket = values.next().and_then(|value| value.to_str().ok()).and_then(Ticket::new)?;
        if values.next().is_some() { return None; }
        self.tickets.lock().unwrap().get(ticket.as_str()).filter(|hearing| hearing.until > now).cloned()
    }
}

/// `GET` of a held file, with a ticket in place of a sign-in. Whatever is wrong with the ticket
/// or the file, there is nothing here.
pub(super) async fn sound(Of(service): Of<Arc<Asks>>, headers: HeaderMap) -> Response<Body> {
    service.heard(&headers).await.unwrap_or_else(refusal)
}

/// One plain range of bytes, or nothing: any other form gets the whole file.
fn range(headers: &HeaderMap) -> Option<&str> {
    let text = headers.get(RANGE)?.to_str().ok()?;
    let (from, to) = text.strip_prefix("bytes=")?.split_once('-')?;
    let number = |text: &str| text.len() <= 15 && text.bytes().all(|byte| byte.is_ascii_digit());
    (number(from) && number(to) && !(from.is_empty() && to.is_empty())).then_some(text)
}

impl Asks {
    /// Rows with the files that are held for them, as the last look found them.
    pub(super) async fn with_held(&self, kept: Vec<Kept>) -> Result<Vec<Kept>, Refusal> {
        let blocked = self.shared.held.now.lock().unwrap().clone();
        if blocked.is_empty() || !kept.iter().any(Kept::may_wait) { return Ok(kept); }
        self.read(move |db, _| kept.into_iter().map(|row| rows::with_held(db, row, &blocked)).collect()).await
    }

    /// The row, if it is that person's and the very file is still held for it: Aurral is asked
    /// now, as it may have found another since.
    async fn still_held(&self, account: Option<u64>, this: &This) -> Result<Kept, Refusal> {
        let row = self.one_of(account, this.row).await?;
        if !row.may_wait() { return Err(Refusal::NotNow); }
        let login = self.admin().await.map_err(refused)?;
        let blocked = match self.aurral().blocked(Who::Admin(&login)).await {
            Ok(blocked) => blocked,
            Err(trouble) => {
                if trouble == Trouble::Login { self.accounts.aurral_admin_ended(&login).await; }
                return Err(refused(trouble));
            }
        };
        self.shared.held.found(blocked);
        let row = self.with_held(vec![row]).await?.pop().ok_or(Refusal::NoSuchRow)?;
        if row.held.iter().any(|held| held.this(row.row) == *this) { Ok(row) } else { Err(Refusal::NotNow) }
    }

    /// Lets a person hear a file that is held for a request of theirs.
    pub(super) async fn listen(&self, account: u64, this: This) -> Result<Sound, Refusal> {
        if !WHO_DECIDES.asker_may() { return Err(Refusal::NotNow); }
        self.still_held(Some(account), &this).await?;
        self.shared.held.ticket(account, this, (self.accounts.clock)()).map(Sound::Held).ok_or(Refusal::NotDealtWith)
    }

    /// `keep`: it is the right one, and goes into the library. Otherwise it is thrown away, and
    /// Aurral looks for another.
    pub(super) async fn decide(&self, this: This, keep: bool, by: By) -> Result<Kept, Refusal> {
        let account = match by { By::Person(account) => Some(account), By::Admin => None };
        if account.is_some() && !WHO_DECIDES.asker_may() { return Err(Refusal::NotNow); }
        let _turn = self.shared.turn.lock().await;
        let row = self.still_held(account, &this).await?;
        let job = this.held.as_str();
        let step = if keep { Step::Keep(job) } else { Step::Another(job) };
        let done = match account {
            Some(account) => self.as_person(&self.own(account).await.map_err(refused)?, step).await,
            None => self.as_admin(step).await,
        };
        match done {
            Ok(_) => {}
            // Somebody else has said so meanwhile, or its three days are over.
            Err(Trouble::Missing | Trouble::TooLate) => {
                self.shared.look.notify_one();
                return Err(Refusal::NotNow);
            }
            Err(trouble) => return Err(refused(trouble)),
        }
        {
            let mut now = self.shared.held.now.lock().unwrap();
            *now = Arc::new(now.iter().filter(|blocked| blocked.held.held != this.held).cloned().collect());
        }
        let id = this.row;
        // It is not held any more, whatever the look that follows finds.
        let followed = self.write(move |tx, now| {
            if matches!(row.what, What::Song(_)) {
                let state = if keep { State::Coming } else { State::Waiting };
                rows::doing(tx, &row, &Doing { state, why: None, here: 0, of: 1 }, now)?;
            }
            let jobs = rows::jobs(tx, id)?;
            Ok((rows::one(tx, id)?.map(|row| (row, jobs)), true))
        }).await?.ok_or(Refusal::NoSuchRow)?;
        let _ = self.look_at(vec![followed]).await;
        self.shared.look.notify_one();
        self.one_of(account, id).await
    }

    async fn heard(&self, headers: &HeaderMap) -> Result<Response<Body>, StatusCode> {
        let gone = |reason| if matches!(reason, Refusal::Unreachable | Refusal::Busy) { StatusCode::SERVICE_UNAVAILABLE } else { StatusCode::NOT_FOUND };
        let Hearing { account, this, .. } = self.shared.held.hearing(headers, (self.accounts.clock)()).ok_or(StatusCode::NOT_FOUND)?;
        let place = self.shared.held.sounds.clone().try_acquire_owned().map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        // Not one whose account was closed since, nor of a request taken back.
        self.own(account).await.map_err(|trouble| gone(refused(trouble)))?;
        self.still_held(Some(account), &this).await.map_err(gone)?;
        let login = self.admin().await.map_err(|trouble| gone(refused(trouble)))?;
        let opened = self.aurral().held_file(Who::Admin(&login), this.held.as_str(), range(headers)).await.map_err(|trouble| gone(refused(trouble)))?;
        let status = StatusCode::from_u16(opened.status).ok()
            .filter(|status| matches!(*status, StatusCode::OK | StatusCode::PARTIAL_CONTENT | StatusCode::RANGE_NOT_SATISFIABLE)).ok_or(StatusCode::NOT_FOUND)?;
        let (from, body) = (opened.headers, opened.body);
        let mut response = Response::new(if status == StatusCode::RANGE_NOT_SATISFIABLE { Body::empty() } else { Body::new(body.with(place)) });
        *response.status_mut() = status;
        let to = response.headers_mut();
        for name in [CONTENT_RANGE, ACCEPT_RANGES] {
            if let Some(value) = from.get(&name) { to.insert(name, value.clone()); }
        }
        if status != StatusCode::RANGE_NOT_SATISFIABLE && let Some(length) = from.get(CONTENT_LENGTH) { to.insert(CONTENT_LENGTH, length.clone()); }
        // Sound and nothing else, whatever Aurral calls it.
        let kind = from.get(CONTENT_TYPE).filter(|kind| kind.as_bytes().starts_with(b"audio/")).cloned();
        to.insert(CONTENT_TYPE, kind.unwrap_or(HeaderValue::from_static("application/octet-stream")));
        Ok(response)
    }
}
