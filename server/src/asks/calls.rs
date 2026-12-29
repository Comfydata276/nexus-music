//! The calls of requests: an app's (`/nexus/api/asks`), and the admin page's list of what
//! everybody asked for.

use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::Duration;

use axum::Extension;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Response};
use nexus_core::nexus::account::{self, AccountId, DeviceId, Name, Receipt};
use nexus_core::nexus::admin::{self, asks as listed};
use nexus_core::nexus::asks::{self, Answer, Call, FOUND_MAX, Kinds, LISTED_MAX, OPEN_MAX, OPEN_PER_PERSON, ROWS_MAX, Refusal, RowId, Sound, What, fitted};
use nexus_core::nexus::kept::{Access, SessionKind};
use nexus_core::nexus::music::OwnLogin;

use super::aurral::{Trouble, Who};
use super::page::{admin_actor_as, admin_busy, admin_input, admin_reply};
use super::rows::{self, Kept};
use super::work::{By, login_of, refused};
use super::Asks;
use crate::accounts::{admit::Caller, rows as account_rows};
use crate::events;

/// How long a whole answer may take: a search waits on the catalogue behind Aurral.
pub(crate) const ANSWER_WITHIN: Duration = Duration::from_secs(25);
/// What is left of it to say that it took too long.
const DEAL_WITHIN: Duration = Duration::from_secs(22);
const ALIVE_WITHIN: Duration = Duration::from_secs(3);

/// Who calls, and what they may do now.
struct Person {
    account: u64,
    device: DeviceId,
    /// Which login of theirs this is about.
    login_count: u64,
    /// The admin lets them ask for music.
    on: bool,
    /// The server can ask Aurral as the admin, and as them.
    set_up: bool,
    login: Option<OwnLogin>,
    receipt: Receipt,
}

pub(super) async fn call(
    State(service): State<Arc<Asks>>, caller: Option<Extension<Caller>>, headers: HeaderMap, body: Bytes,
) -> Response<Body> {
    events::finish(async {
        // Apps only: the page has its own.
        if crate::admin::is_browser(&headers) { return Err(account::Refusal::Malformed); }
        let message = asks::read_call(&body).map_err(|_| account::Refusal::Malformed)?;
        let ingress = service.admitted(&headers, caller, &message.head)?;
        let (clock, internal, head) = (service.accounts.clock.clone(), service.accounts.music.internal.clone(), message.head);
        let shared = service.shared.clone();
        let mut person = events::answer(service.accounts.desk.ask(move |keeper| {
            let now = clock();
            let (number, device, account, kind) = events::authenticated(keeper, &head, &ingress.hash, Access::Read, now)?;
            ingress.check(&account, device, kind)?;
            if kind != SessionKind::App { return Err(events::denied()); }
            let login = login_of(keeper, &account, &internal);
            Ok(Person {
                account: number, device, login_count: account.state().music_login,
                on: keeper.requests_switch(number).map_err(events::unavailable)?.enabled,
                set_up: login.is_some() && crate::accounts::aurral::has_admin(keeper, &internal),
                // One that Aurral has just refused is not tried again with every search.
                login: login.filter(|_| !shared.turned_away(number, account.state().music_login, now)),
                receipt: events::receipt(keeper, account.state())?,
            })
        }).await)?;
        // For looking something up as the person, and for that alone.
        let login = person.login.take().filter(|_| matches!(message.call, Call::Find { .. } | Call::Artist { .. } | Call::Album { .. } | Call::Suggest | Call::Clip { .. }));
        let dealt = tokio::time::timeout(DEAL_WITHIN, service.deal(&person, login, message.call)).await.unwrap_or(Err(Refusal::Unreachable));
        let result = dealt.unwrap_or_else(|reason| Answer::Refused { reason });
        events::result(asks::Reply::Done { result, receipt: person.receipt }, asks::write_reply)
    }.await)
}

impl Asks {
    async fn deal(self: &Arc<Self>, person: &Person, login: Option<OwnLogin>, call: Call) -> Result<Answer, Refusal> {
        if !person.on && !matches!(call, Call::Status | Call::Mine { .. } | Call::TakeBack { .. }) { return Err(Refusal::SwitchedOff); }
        // Aurral may never have been told of a row that is taken back.
        if !person.set_up && !matches!(call, Call::Status | Call::Mine { .. } | Call::TakeBack { .. }) { return Err(Refusal::NotSetUp); }
        match call {
            Call::Status => Ok(Answer::Status { on: person.on, reachable: person.set_up && self.alive().await }),
            Call::Find { words, kinds } => {
                let address = asks::link(words.as_str()).transpose()?;
                let link = address.is_some();
                let found = self.looked_up(person, login, async |own| match &address {
                    Some(address) => self.aurral().link(own, address.as_str()).await,
                    None => self.aurral().find(own, words.as_str()).await,
                }).await?;
                // A link is of one thing, whichever kind it is.
                let of = |kind| link || kinds == Kinds::All || kinds == kind;
                Ok(Answer::Found {
                    looked: found.looked,
                    songs: if of(Kinds::Songs) { fitted(found.songs, FOUND_MAX) } else { Vec::new() },
                    albums: if of(Kinds::Albums) { fitted(found.albums, FOUND_MAX) } else { Vec::new() },
                    artists: if of(Kinds::Artists) { fitted(found.artists, FOUND_MAX) } else { Vec::new() },
                })
            }
            Call::Artist { artist_id } => {
                let (artist, albums, beside) = self.looked_up(person, login, async |own| self.aurral().artist(own, &artist_id).await).await?;
                Ok(asks::artist_answer(artist, albums, beside))
            }
            Call::Album { album_id } => {
                let (album, songs) = self.looked_up(person, login, async |own| self.aurral().album_page(own, &album_id).await).await?;
                Ok(Answer::Album { album, songs: fitted(songs, LISTED_MAX) })
            }
            Call::Ask { request_id, what } => {
                let row = self.written(person, request_id, vec![what]).await?.1.ok_or(Refusal::Busy)?;
                self.shown(row).await
            }
            Call::AskMany { request_id, what } => {
                let count = self.written(person, request_id, what).await?.0;
                Ok(Answer::Taken { count: count as u32 })
            }
            Call::Mine { before, which } => {
                self.shared.watch();
                let account = person.account;
                let kept = self.read(move |db, _| rows::mine(db, account, before, which, ROWS_MAX)).await?;
                let there = kept.len();
                let rows = fitted(self.with_held(kept).await?.iter().map(Kept::shown).collect(), ROWS_MAX);
                Ok(Answer::Mine { more: rows.len() < there, rows })
            }
            Call::TakeBack { row } => {
                let kept = self.one_of(Some(person.account), row).await?;
                self.shown(self.take_back(kept, By::Person(person.account)).await?).await
            }
            Call::Again { row } => {
                let kept = self.one_of(Some(person.account), row).await?;
                self.shown(self.again(kept).await?).await
            }
            Call::Suggest => {
                let artists = self.looked_up(person, login, async |own| self.aurral().suggested(own).await).await?;
                Ok(Answer::Suggested { artists: fitted(artists, FOUND_MAX) })
            }
            Call::Clip { song } => {
                let address = self.looked_up(person, login, async |own| self.aurral().clip(own, &song).await).await?;
                Ok(Answer::Sound { sound: Sound::Clip(address) })
            }
            Call::Listen { this } => Ok(Answer::Sound { sound: self.listen(person.account, this).await? }),
            Call::Keep { this } => self.shown(self.decide(this, true, By::Person(person.account)).await?).await,
            Call::Another { this } => self.shown(self.decide(this, false, By::Person(person.account)).await?).await,
        }
    }

    async fn shown(&self, row: Kept) -> Result<Answer, Refusal> {
        let row = self.with_held(vec![row]).await?.pop().ok_or(Refusal::NoSuchRow)?;
        Ok(Answer::Row { row: row.shown() })
    }

    async fn looked_up<T>(&self, person: &Person, login: Option<OwnLogin>, ask: impl AsyncFnOnce(Who<'_>) -> Result<T, Trouble>) -> Result<T, Refusal> {
        let login = login.ok_or(Refusal::NotSetUp)?;
        let answer = ask(Who::Own(&login)).await;
        if matches!(answer, Err(Trouble::Login)) { self.shared.turn_away(person.account, person.login_count, (self.accounts.clock)()); }
        answer.map_err(refused)
    }

    async fn alive(&self) -> bool {
        use crate::music::Looked;
        let music = &self.accounts.music;
        matches!(music.client.look(&music.internal, "/api/health/live", 4096, ALIVE_WITHIN).await, Looked::Answer(200, _))
    }

    /// Writes down what somebody asked for, before Aurral is told of any of it.
    async fn written(&self, person: &Person, ask: account::RequestId, what: Vec<What>) -> Result<(usize, Option<Kept>), Refusal> {
        let (account, device) = (person.account, person.device);
        let (count, first, new, too_many, all_skipped) = self.write(move |tx, now| {
            let written = rows::write(tx, account, device, ask, &what, now)?;
            let first = written.first.map(|row| rows::one(tx, row)).transpose()?.flatten();
            let all_skipped = written.skipped > 0 && written.skipped == what.len();
            Ok(((written.count, first, written.new, written.too_many, all_skipped), written.new))
        }).await?;
        if new { self.shared.wake(); }
        if count == 0 {
            return Err(if too_many {
                Refusal::TooManyOpen
            } else if all_skipped {
                Refusal::NotNow
            } else {
                Refusal::Busy
            });
        }
        Ok((count, first))
    }

    /// A row, of `account` alone if one is named.
    pub(super) async fn one_of(&self, account: Option<u64>, row: RowId) -> Result<Kept, Refusal> {
        self.read(move |db, _| rows::one(db, row)).await?
            .filter(|kept| account.is_none_or(|account| kept.account == account)).ok_or(Refusal::NoSuchRow)
    }

    /// Asks for it again: the same row, told to Aurral once more.
    async fn again(&self, row: Kept) -> Result<Kept, Refusal> {
        if !row.may_try_again() { return Err(Refusal::NotNow); }
        self.shared.start_anew(row.row);
        let again = self.write(move |tx, now| {
            let (own, all) = rows::open_count(tx, row.account)?;
            if own >= OPEN_PER_PERSON { return Ok((Err(Refusal::TooManyOpen), false)); }
            if all >= OPEN_MAX { return Ok((Err(Refusal::Busy), false)); }
            let done = rows::again(tx, row.row, row.state, now)?;
            Ok((rows::one(tx, row.row)?.filter(|_| done).ok_or(Refusal::NotNow), done))
        }).await??;
        self.shared.wake();
        Ok(again)
    }
}

pub(super) async fn everybodys(
    State(service): State<Arc<Asks>>, caller: Option<Extension<Caller>>, headers: HeaderMap, body: Bytes,
) -> Response<Body> {
    admin_reply(async {
        let (request, ingress) = admin_input(&service, caller, &headers, body, admin::read::<listed::Asks>, |ask| &ask.head)?;
        let passive = crate::admin::is_passive(&headers);
        // A page left open by itself changes nothing.
        if passive && !request.call.read_only() { return Err(admin::Refusal::Malformed); }
        let (clock, head) = (service.accounts.clock.clone(), request.head);
        service.accounts.desk.ask(move |keeper| admin_actor_as(keeper, &head, &ingress, clock(), passive).map(|_| ()))
            .await.map_err(|_| admin_busy())??;
        let dealt = tokio::time::timeout(DEAL_WITHIN, service.deal_for_admin(request.call)).await.unwrap_or(Err(Refusal::Unreachable));
        Ok(dealt.unwrap_or_else(listed::Answer::Not))
    }.await)
}

impl Asks {
    async fn deal_for_admin(self: &Arc<Self>, call: listed::Call) -> Result<listed::Answer, Refusal> {
        match call {
            listed::Call::List { before, which } => {
                self.shared.watch();
                let (mut kept, names) = self.read(move |db, _| {
                    let kept = rows::everybodys(db, before, which, listed::PAGE_ROWS)?;
                    let names = kept.iter().map(|row| account_rows::shown(db, row.account)).collect::<rusqlite::Result<Vec<_>>>()?;
                    Ok((kept, names))
                }).await?;
                let more = kept.len() > listed::PAGE_ROWS;
                kept.truncate(listed::PAGE_ROWS);
                let mut kept = self.with_held(kept).await?;
                let mut room = listed::PAGE_HELD;
                for row in &mut kept {
                    row.held.truncate(room);
                    room -= row.held.len();
                }
                let now = (self.accounts.clock)();
                let rows = kept.iter().zip(names).filter_map(|(row, name)| asked(row, name, self.shared.retry_of(row, now))).collect();
                Ok(listed::Answer::List { rows, more })
            }
            listed::Call::TakeBack(row) => {
                let kept = self.one_of(None, row).await?;
                self.shown_to_admin(self.take_back(kept, By::Admin).await?).await
            }
            listed::Call::Again(row) => {
                let kept = self.one_of(None, row).await?;
                self.shown_to_admin(self.again(kept).await?).await
            }
            listed::Call::Keep(this) => self.shown_to_admin(self.decide(this, true, By::Admin).await?).await,
            listed::Call::Another(this) => self.shown_to_admin(self.decide(this, false, By::Admin).await?).await,
            listed::Call::Sources {} => self.sources().await.map(listed::Answer::Sources),
        }
    }

    /// What Aurral takes music from, read now and kept nowhere.
    async fn sources(&self) -> Result<listed::Sources, Refusal> {
        let login = self.admin().await.map_err(refused)?;
        match self.aurral().sources(Who::Admin(&login)).await {
            Ok(sources) => Ok(sources),
            Err(trouble) => {
                if trouble == Trouble::Login { self.accounts.aurral_admin_ended(&login).await; }
                Err(refused(trouble))
            }
        }
    }

    async fn shown_to_admin(&self, row: Kept) -> Result<listed::Answer, Refusal> {
        let row = self.with_held(vec![row]).await?.pop().ok_or(Refusal::NoSuchRow)?;
        let account = row.account;
        let name = self.read(move |db, _| account_rows::shown(db, account)).await?;
        asked(&row, name, self.shared.retry_of(&row, (self.accounts.clock)())).map(Box::new).map(listed::Answer::Row).ok_or(Refusal::NoSuchRow)
    }
}

fn asked(row: &Kept, name: Option<String>, retry: Option<listed::Retry>) -> Option<listed::Asked> {
    let account = NonZeroU64::new(row.account).and_then(|account| AccountId::new(account.get()))?;
    let name = name.as_deref().and_then(Name::new).or_else(|| Name::new("Somebody"))?;
    Some(listed::Asked { account, name, row: row.shown(), retry })
}
