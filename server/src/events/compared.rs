//! Comparing the people here over one named period (`NEXUS_COMPARISONS`): who asks, who is
//! compared, what is read of them, and the answer. Which periods there are, who may be compared,
//! what counts and every card are the shared library's ([`rules`]).
//!
//! As in [`super::lookback`]: a turn on the thread that writes, the read away from it, and a
//! second turn there, in which the answer is written. Nothing of it is kept, stored or written to
//! the log: no name, no title, no count.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Response};
use axum::routing::post;
use nexus_core::nexus::account::{self, AccountId, Name, NotSignedIn, Refusal, Reply};
use nexus_core::nexus::events::compared::{self as rules, Answer, Period, Person, Standing};
use nexus_core::nexus::events::plays::Play;
use nexus_core::nexus::kept::{Account, Fingerprint};
use nexus_core::nexus::proto::BackendId;
use rusqlite::{Connection, OptionalExtension};
use tokio::sync::Semaphore;

use super::lookback::{READ_TIME, fallback_offset, local_hints, on_snapshot, owner, plays_started};
use super::recap::Recap;
use super::{busy, finish, receipt, result, unavailable};
use crate::accounts::{routes::bearer, session::{self, Accounts}};
use crate::head::Route;
use crate::store::keeper::Keeper;

pub(crate) const ROUTE: Route = Route::new(rules::PATH, "POST", account::SMALL_REQUEST_MAX_BYTES);

/// How long a call waits for the one before it to be done.
const WAIT: Duration = Duration::from_secs(5);
/// How long a whole call may take, so that it is this that says "busy" and not the door, which
/// gives up on every answer at its own time.
const WHOLE: Duration = Duration::from_secs(9);
const _: () = assert!(WHOLE.as_millis() < crate::bounds::ANSWER_DEADLINE.as_millis());

/// Compares the people here, one call at a time. Made only where the setting says so.
pub struct Comparisons {
    /// The one place there is. It goes with the read and comes back when that has really ended,
    /// also when nobody waits for its answer any more.
    place: Arc<Semaphore>,
    wait: Duration,
    whole: Duration,
    /// Run after each read, before its answer is looked at.
    #[cfg(test)]
    after_read: Option<Arc<dyn Fn() + Send + Sync>>,
}

type Calls = (Arc<Accounts>, Arc<Comparisons>);

pub(crate) fn router(base: Router, accounts: Arc<Accounts>, comparisons: Arc<Comparisons>) -> Router {
    base.merge(Router::new().route(rules::PATH, post(compared)).with_state((accounts, comparisons)))
}

async fn compared(State((accounts, here)): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    let end = Instant::now() + here.whole;
    let answer = tokio::time::timeout_at(end.into(), here.answer(&accounts, &headers, &body, end));
    finish(answer.await.unwrap_or_else(|_| Err(busy())))
}

/// What to read, and for whom.
#[derive(Clone)]
struct Source {
    path: PathBuf,
    data: (BackendId, u64),
    viewer: AccountId,
    period: Period,
}

enum First {
    /// The answer is known without reading anything.
    Known(session::Answer),
    Read(Source),
}

impl Comparisons {
    #[allow(clippy::new_without_default)] // It is switched on, never had by default.
    pub fn new() -> Arc<Self> {
        Arc::new(Comparisons {
            place: Arc::new(Semaphore::new(1)),
            wait: WAIT,
            whole: WHOLE,
            #[cfg(test)]
            after_read: None,
        })
    }

    async fn answer(&self, accounts: &Accounts, headers: &HeaderMap, body: &[u8], end: Instant) -> Result<session::Answer, Refusal> {
        if crate::admin::is_browser(headers) {
            return Err(Refusal::Malformed);
        }
        let session = bearer(headers).ok_or(Refusal::NotSignedIn(NotSignedIn::SessionEnded))?;
        let hash = Fingerprint::of(session.expose_bytes());
        let rules::Request { head, period } = account::read(body).map_err(|_| Refusal::Malformed)?;
        let asker = {
            let (head, clock) = (Arc::new(head), accounts.clock.clone());
            move |keeper: &mut Keeper| owner(keeper, &head, &hash, clock())
        };

        let (ask, clock) = (asker.clone(), accounts.clock.clone());
        let first = accounts.desk.ask(move |keeper| {
            let (number, account) = ask(keeper)?;
            if !rules::may_be_answered(period, clock()) {
                return say(keeper, &account, Answer::None).map(First::Known);
            }
            let viewer = AccountId::new(number).ok_or_else(|| unavailable(()))?;
            Ok(First::Read(Source { path: keeper.data().path().into(), data: (keeper.backend(), keeper.restore()), viewer, period }))
        });
        let source = match first.await?? {
            First::Known(answer) => return Ok(answer),
            First::Read(source) => source,
        };

        let place = tokio::time::timeout(self.wait, self.place.clone().acquire_owned());
        let mut place = place.await.map_err(|_| busy())?.map_err(unavailable)?;
        for _ in 0..2 {
            let (from, deadline) = (source.clone(), end.min(Instant::now() + READ_TIME));
            #[cfg(test)]
            let after_read = self.after_read.clone();
            let read;
            (read, place) = tokio::task::spawn_blocking(move || {
                let read = from.read(deadline);
                #[cfg(test)]
                if let Some(after_read) = after_read {
                    after_read();
                }
                (read, place)
            }).await.map_err(unavailable)?;
            let Read { answer, used } = read?;

            let ask = asker.clone();
            let said = accounts.desk.ask(move |keeper| {
                // (This also says that no copy was put back: the asker's session would be of
                // another restore number.)
                let (_, account) = ask(keeper)?;
                for (number, _) in used {
                    let now = Facts::of(keeper.data().connection(), number).map_err(unavailable)?;
                    if !now.is_some_and(|now| rules::may_be_compared(now.standing)) {
                        return Ok(None);
                    }
                }
                // In the same turn, so nothing changes between the look and the answer.
                say(keeper, &account, answer).map(Some)
            });
            if let Some(answer) = said.await?? {
                return Ok(answer);
            }
        }
        Err(busy())
    }
}

/// What decides whether somebody's plays may be used, and whether they are still the plays that
/// were read: a deleted history moves the account's life on.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Facts {
    life: i64,
    standing: Standing,
}

impl Facts {
    /// `None` for an account that isn't there.
    fn of(db: &Connection, account: i64) -> rusqlite::Result<Option<Self>> {
        let row = db.query_row("SELECT life, status = 'on', history_held FROM accounts WHERE number = ?1", [account], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        });
        let Some((life, switched_on, held)) = row.optional()? else { return Ok(None) };
        let recap = Recap::read(db, account)?.state(false);
        let standing = Standing { switched_on, held, recording: recap.recording, in_comparisons: recap.in_comparisons };
        Ok(Some(Facts { life, standing }))
    }
}

struct Read {
    answer: Answer,
    /// Everybody whose plays were read, also those with too few to be compared: they had a say in
    /// the offset that stands in where nobody knows it.
    used: Vec<(i64, Facts)>,
}

struct Citizen {
    account: AccountId,
    number: i64,
    facts: Facts,
    shown: Name,
}

impl Source {
    /// Works the answer out from one snapshot of the data.
    fn read(&self, deadline: Instant) -> Result<Read, Refusal> {
        let read = on_snapshot(&self.path, self.data, deadline, |db| {
            let citizens = may_be_compared(db).map_err(unavailable)?;
            // Nobody's plays are read for somebody who may not see them, or who is alone.
            if citizens.len() < 2 || !citizens.iter().any(|citizen| citizen.account == self.viewer) {
                return Ok(Read { answer: Answer::None, used: Vec::new() });
            }
            let mut plays = Vec::new();
            for citizen in &citizens {
                let (theirs, _) = plays_started(db, citizen.number, self.period.utc_bounds(), deadline)?;
                plays.push((usual_offset(db, citizen.number, &theirs, deadline)?, theirs));
            }
            let people: Vec<Person<'_>> = citizens.iter().zip(&plays).filter_map(|(citizen, (usual_offset_min, plays))| {
                Person::new(citizen.facts.standing, citizen.account, &citizen.shown, *usual_offset_min, plays)
            }).collect();
            Ok(Read {
                answer: rules::compared(&people, self.period).answer(self.viewer),
                used: citizens.iter().map(|citizen| (citizen.number, citizen.facts)).collect(),
            })
        });
        // A read that was stopped for its time says so as a fault of SQLite's.
        read.map_err(|refusal| if Instant::now() >= deadline { busy() } else { refusal })
    }
}

/// Everybody who may be compared, the oldest account first. Nobody's plays are read here.
fn may_be_compared(db: &Connection) -> rusqlite::Result<Vec<Citizen>> {
    let mut all = db.prepare("SELECT number, shown FROM accounts ORDER BY number")?;
    let mut rows = all.query([])?;
    let mut citizens = Vec::new();
    while let Some(row) = rows.next()? {
        let number: i64 = row.get(0)?;
        let Some(facts) = Facts::of(db, number)?.filter(|facts| rules::may_be_compared(facts.standing)) else { continue };
        // A name the shared library refuses can't be written today. Whoever has one is passed over,
        // as a play that can't be read is, and the others are still answered.
        let account = u64::try_from(number).ok().and_then(AccountId::new);
        let (Some(account), Some(shown)) = (account, Name::new(&row.get::<_, String>(1)?)) else { continue };
        citizens.push(Citizen { account, number, facts, shown });
    }
    Ok(citizens)
}

/// The offset the person's own page takes for a play without one; `None` if no play of theirs
/// says one. Their whole history is looked through for it, so only if a play here needs it.
fn usual_offset(db: &Connection, account: i64, plays: &[Play], deadline: Instant) -> Result<Option<i16>, Refusal> {
    if plays.iter().all(|play| play.started_local.is_some()) {
        return Ok(None);
    }
    // With nothing recorded it is the asker's, and that must never decide: so ask as two askers.
    let hints = local_hints(db, account, deadline)?;
    let offset = fallback_offset(&hints, 0);
    Ok((offset == fallback_offset(&hints, 1)).then_some(offset))
}

fn say(keeper: &Keeper, account: &Account, answer: Answer) -> Result<session::Answer, Refusal> {
    result(Reply::Done { result: answer, receipt: receipt(keeper, account.state())? }, account::encode)
}

#[cfg(test)]
mod tests;
