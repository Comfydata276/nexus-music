//! The histories of the Jams an account has hosted, as the server keeps and gives them
//! (`docs/JAMS.md`, "The history"). What is written is decided in
//! [`nexus_core::nexus::jam::history`]; here are the lines on their way to the one thread that
//! writes, what that thread does with them, and the host's own three calls.
//!
//! Nothing of a Jam waits for any of it. What can not be written is not tried again: that Jam
//! keeps no more history, and its host is told once. Nothing here is written to the log.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, Response};
use axum::routing::post;
use axum::Router;
use nexus_core::nexus::account::{self, AccountId, Refusal, Reply, RequestHead};
use nexus_core::nexus::jam::Upto;
use nexus_core::nexus::jam::app::Ending;
use nexus_core::nexus::jam::history::past::{self, After, Deleted, Done, EVENTS_PAGE, JAMS_PAGE, PEOPLE_PAGE, Past, Pasts, Person, Told};
use nexus_core::nexus::jam::history::{Did, Entry, Event, Gone};
use nexus_core::nexus::jam::ids::JamId;
use nexus_core::nexus::jam::text::{Label, Shown};
use nexus_core::nexus::kept::{Access, Account, Fingerprint, SessionKind};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};
use tokio::sync::Notify;

use super::Jams;
use crate::accounts::session::Accounts;
use crate::events::{self, Calls, answer, bearer, data_bytes, denied, finish, result, sql, unavailable};
use crate::head::Route;
use crate::store::keeper::Keeper;

/// Lines waiting to be written, over all Jams: far more than all of them make in the time one
/// step of the thread that writes takes.
const WAITING: usize = 1_024;

struct Line {
    account: AccountId,
    jam: JamId,
    at_ms: u64,
    entry: Entry,
}

struct Desk {
    accounts: Weak<Accounts>,
    /// Past so many bytes of data, as for what is listened to, nothing more is kept.
    budget: u64,
}

/// What waits for the thread that writes.
#[derive(Default)]
struct Lines {
    waiting: VecDeque<Line>,
    /// Jams a line of which was not taken. None after it is: a later one, and its end above all,
    /// would make the history look as if nothing were missing from it.
    refused: HashSet<(AccountId, JamId)>,
}

impl Lines {
    fn put(&mut self, line: Line) -> bool {
        let jam = (line.account, line.jam);
        let last = matches!(line.entry, Entry::Over { .. });
        let taken = self.waiting.len() < WAITING && !self.refused.contains(&jam);
        if taken {
            self.waiting.push_back(line);
        } else if last {
            self.refused.remove(&jam);
        } else {
            self.refused.insert(jam);
        }
        taken
    }

    fn forget(&mut self, of: impl Fn(AccountId, JamId) -> bool) {
        self.waiting.retain(|line| !of(line.account, line.jam));
        self.refused.retain(|(account, jam)| !of(*account, *jam));
    }
}

#[derive(Default)]
pub(super) struct Book {
    lines: Mutex<Lines>,
    ready: Notify,
    desk: OnceLock<Desk>,
}

impl Book {
    fn lines(&self) -> MutexGuard<'_, Lines> {
        self.lines.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Have this written as having happened now. False: it can not be.
    pub fn put(&self, account: AccountId, jam: JamId, entry: Entry) -> bool {
        let Some(accounts) = self.desk.get().and_then(|desk| desk.accounts.upgrade()) else { return false };
        let at_ms = (accounts.clock)();
        let taken = self.lines().put(Line { account, jam, at_ms, entry });
        if taken {
            self.ready.notify_one();
        }
        taken
    }
}

/// What became of the lines of one Jam.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wrote {
    Kept,
    /// The Jam is no longer there, or the history it belonged to: there is nothing to add to.
    Nothing,
    Failed,
}

impl Jams {
    /// Where the histories go.
    pub(crate) fn keep_at(&self, accounts: &Arc<Accounts>, budget: u64) {
        let _ = self.book.desk.set(Desk { accounts: Arc::downgrade(accounts), budget });
    }

    /// The Jam of this account that is on and keeps a history.
    fn kept_now(&self, account: AccountId) -> Option<JamId> {
        self.inner().hall.jam_kept(account)
    }

    /// The account's listening data has just been deleted, on the thread that writes: what was
    /// on its way is of that history too.
    pub(crate) fn erased(&self, account: AccountId) {
        self.turn(|inner, now| {
            let effects = inner.run(|hall, reach| hall.erased(account, now, reach));
            inner.carry(effects, now, None);
            self.book.lines().forget(|of, _| of == account);
        });
    }

    /// Nothing more of this Jam is written, and what waits is let go.
    fn unwritten(&self, account: AccountId, jam: JamId, lost: bool) {
        self.turn(|inner, now| {
            let effects = inner.run(|hall, reach| hall.unwritten(account, jam, lost, now, reach));
            inner.carry(effects, now, None);
            self.book.lines().forget(|_, of| of == jam);
        });
    }

    /// Write all that waits, in as few steps as there are Jams in it. There is one of these at a
    /// time, and what is taken is taken on the thread that writes, so that a deletion comes
    /// before all of it or after.
    async fn write(&self) {
        let Some(desk) = self.book.desk.get() else { return };
        let Some(accounts) = desk.accounts.upgrade() else { return };
        let (book, budget) = (self.book.clone(), desk.budget);
        let clock = accounts.clock.clone();
        let wrote = accounts.desk.ask(move |keeper| {
            let lines = std::mem::take(&mut book.lines().waiting);
            by_jam(lines).into_iter().map(|(account, jam, lines)| (account, jam, write(keeper, account, jam, &lines, budget, clock()))).collect::<Vec<_>>()
        }).await;
        // Too much waits for the thread: all that was to be written was not.
        let wrote = wrote.unwrap_or_else(|_| {
            let lines = std::mem::take(&mut self.book.lines().waiting);
            by_jam(lines).into_iter().map(|(account, jam, _)| (account, jam, Wrote::Failed)).collect()
        });
        for (account, jam, wrote) in wrote {
            if wrote != Wrote::Kept {
                self.unwritten(account, jam, wrote == Wrote::Failed);
            }
        }
    }
}

pub(super) async fn run(jams: Weak<Jams>, book: Arc<Book>) {
    loop {
        book.ready.notified().await;
        let Some(jams) = jams.upgrade() else { return };
        jams.write().await;
    }
}

fn by_jam(lines: VecDeque<Line>) -> Vec<(AccountId, JamId, Vec<Line>)> {
    let mut jams: Vec<(AccountId, JamId, Vec<Line>)> = Vec::new();
    for line in lines {
        match jams.iter_mut().find(|(account, jam, _)| (*account, *jam) == (line.account, line.jam)) {
            Some((.., of)) => of.push(line),
            None => jams.push((line.account, line.jam, vec![line])),
        }
    }
    jams
}

/// All of these or none.
fn write(keeper: &mut Keeper, account: AccountId, jam: JamId, lines: &[Line], budget: u64, now: u64) -> Wrote {
    keeper.write_data(now, |tx| {
        let wrote = add(tx, account, jam, lines, budget)?;
        Ok((wrote, wrote == Wrote::Kept))
    }).unwrap_or(Wrote::Failed)
}

/// The Jam is there, and is of the account's history as it is now.
const THERE: &str = "SELECT 1 FROM jams JOIN accounts ON accounts.number = jams.account
    WHERE jams.account = ?1 AND jams.jam = ?2 AND jams.life = accounts.life AND accounts.history_held = 0";

fn add(tx: &Transaction<'_>, account: AccountId, jam: JamId, lines: &[Line], budget: u64) -> rusqlite::Result<Wrote> {
    let (account, jam) = (sql(account.get())?, jam.as_bytes().as_slice());
    for (n, line) in lines.iter().enumerate() {
        let at = sql(line.at_ms)?;
        if let Entry::Began { notice } = &line.entry {
            let made = tx.execute(
                "INSERT INTO jams (account, jam, life, notice, started_ms)
                 SELECT number, ?2, life, ?3, ?4 FROM accounts WHERE number = ?1 AND history_held = 0",
                params![account, jam, sql(*notice)?, at],
            )?;
            if made == 0 {
                return Ok(Wrote::Failed);
            }
            continue;
        }
        if n == 0 && tx.query_row(THERE, params![account, jam], |_| Ok(())).optional()?.is_none() {
            return Ok(Wrote::Nothing);
        }
        match &line.entry {
            Entry::Began { .. } => {}
            Entry::Joined { participant, name } => {
                tx.execute("INSERT INTO jam_people (account, jam, participant, name, joined_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![account, jam, sql(*participant)?, name.as_str(), at])?;
            }
            Entry::Gone { participant, why } => {
                tx.execute("UPDATE jam_people SET gone_ms = ?4, gone = ?5 WHERE account = ?1 AND jam = ?2 AND participant = ?3 AND gone IS NULL",
                    params![account, jam, sql(*participant)?, at, why.word()])?;
            }
            Entry::Event(event) => insert(tx, account, jam, at, event)?,
            Entry::Number { pick, song } => {
                tx.execute("UPDATE jam_events SET song = ?4 WHERE account = ?1 AND jam = ?2 AND pick = ?3 AND song IS NULL",
                    params![account, jam, pick.as_bytes().as_slice(), song.as_str()])?;
            }
            Entry::Over { why, whole } => {
                tx.execute("UPDATE jams SET ended_ms = ?3, ended = ?4, complete = ?5 WHERE account = ?1 AND jam = ?2",
                    params![account, jam, at, why.word(), whole])?;
                tx.execute("UPDATE jam_people SET gone_ms = ?3, gone = ?4 WHERE account = ?1 AND jam = ?2 AND gone IS NULL",
                    params![account, jam, at, Gone::Ended.word()])?;
            }
        }
    }
    Ok(if data_bytes(tx)? <= budget { Wrote::Kept } else { Wrote::Failed })
}

fn insert(tx: &Transaction<'_>, account: i64, jam: &[u8], at: i64, event: &Event) -> rusqlite::Result<()> {
    let number = |number: Option<u64>| number.map(sql).transpose();
    tx.execute(
        "INSERT INTO jam_events (account, jam, n, at_ms, what, actor, participant, pick, song, title, artist, place_before, place_after)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            account, jam, sql(event.n)?, at, event.what.word(), number(event.actor)?, number(event.participant)?,
            event.pick.as_ref().map(|pick| pick.as_bytes().as_slice()), event.song.as_ref().map(|song| song.as_str()),
            event.title.as_ref().map(Shown::as_str), event.artist.as_ref().map(Shown::as_str), number(event.before)?, number(event.after)?,
        ],
    ).map(|_| ())
}

// ----- The host's own calls ----------------------------------------------------------------

/// There only where Jams are on.
pub(crate) const ROUTES: [Route; 3] = [
    Route::new(past::LIST_PATH, "POST", account::SMALL_REQUEST_MAX_BYTES),
    Route::new(past::ONE_PATH, "POST", account::SMALL_REQUEST_MAX_BYTES),
    Route::new(past::DELETE_PATH, "POST", account::SMALL_REQUEST_MAX_BYTES),
];

pub(crate) fn routes(router: Router<Calls>) -> Router<Calls> {
    router.route(past::LIST_PATH, post(list)).route(past::ONE_PATH, post(one)).route(past::DELETE_PATH, post(delete))
}

/// The account whose app is asking, and may read (or delete) its history.
fn host(keeper: &mut Keeper, head: &RequestHead, hash: &Fingerprint, access: Access, now: u64) -> Result<(u64, Account), Refusal> {
    let (number, _, account, kind) = events::authenticated(keeper, head, hash, access, now)?;
    if kind == SessionKind::App { Ok((number, account)) } else { Err(denied()) }
}

async fn list(State(calls): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    let outcome = async {
        let hash = bearer(&calls, &headers)?;
        let request = account::read::<past::List>(&body).map_err(|_| Refusal::Malformed)?;
        let clock = calls.accounts.clock.clone();
        let accounts = calls.accounts.clone();
        answer(accounts.desk.ask(move |keeper| {
            let (number, account) = host(keeper, &request.head, &hash, Access::ReadHistory, clock())?;
            let mut page = pasts(keeper.data().connection(), number, request.after).map_err(unavailable)?;
            let on = calls.jams.as_ref().and_then(|jams| jams.kept_now(account.state().id));
            page.jams.each().for_each(|past| past.on = Some(past.jam) == on);
            result(Reply::Done { result: page, receipt: events::receipt(keeper, account.state())? }, account::encode)
        }).await)
    }.await;
    finish(outcome)
}

async fn one(State(calls): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    let outcome = async {
        let hash = bearer(&calls, &headers)?;
        let request = account::read::<past::One>(&body).map_err(|_| Refusal::Malformed)?;
        let clock = calls.accounts.clock.clone();
        let accounts = calls.accounts.clone();
        answer(accounts.desk.ask(move |keeper| {
            let (number, account) = host(keeper, &request.head, &hash, Access::ReadHistory, clock())?;
            let mut told = told(keeper.data().connection(), number, &request).map_err(unavailable)?;
            if let Some(past) = &mut told.past {
                past.on = calls.jams.as_ref().and_then(|jams| jams.kept_now(account.state().id)) == Some(past.jam);
            }
            result(Reply::Done { result: told, receipt: events::receipt(keeper, account.state())? }, account::encode)
        }).await)
    }.await;
    finish(outcome)
}

async fn delete(State(calls): State<Calls>, headers: HeaderMap, body: Bytes) -> Response<Body> {
    let outcome = async {
        let hash = bearer(&calls, &headers)?;
        let request = account::read::<past::Delete>(&body).map_err(|_| Refusal::Malformed)?;
        let clock = calls.accounts.clock.clone();
        answer(calls.accounts.desk.ask(move |keeper| {
            let now = clock();
            let (number, account) = host(keeper, &request.head, &hash, Access::WriteHistory, now)?;
            let jam = request.jam.as_bytes().as_slice();
            keeper.write_data(now, |tx| {
                // As the account's own history goes: table by table, so that none of it is a
                // cascade whose undoing would need room of its own.
                let mut gone = 0;
                for table in ["jam_events", "jam_people", "jams"] {
                    gone += tx.execute(&format!("DELETE FROM {table} WHERE account = ?1 AND jam = ?2"), params![sql(number)?, jam])?;
                }
                Ok(((), gone > 0))
            }).map_err(unavailable)?;
            result(Reply::Done { result: Deleted {}, receipt: events::receipt(keeper, account.state())? }, account::encode)
        }).await)
    }.await;
    finish(outcome)
}

/// What the list says of each. One that never said it was over (the server stopped) was so when
/// the last was heard of it.
const PAST: &str = "SELECT jam, started_ms, ended_ms, complete,
        (SELECT count(*) FROM jam_people WHERE account = jams.account AND jam = jams.jam),
        (SELECT count(*) FROM jam_events WHERE account = jams.account AND jam = jams.jam AND what = 'added'),
        (SELECT max(at_ms) FROM jam_events WHERE account = jams.account AND jam = jams.jam),
        (SELECT max(max(joined_ms, coalesce(gone_ms, 0))) FROM jam_people WHERE account = jams.account AND jam = jams.jam),
        ended
    FROM jams WHERE account = ?1";

fn unsigned(row: &Row<'_>, at: usize) -> rusqlite::Result<u64> {
    let number: i64 = row.get(at)?;
    u64::try_from(number).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(at, number))
}

fn maybe(row: &Row<'_>, at: usize) -> rusqlite::Result<Option<u64>> {
    if row.get_ref(at)? == rusqlite::types::ValueRef::Null { Ok(None) } else { unsigned(row, at).map(Some) }
}

/// A text as the shared library has it. One it once allowed and no longer does is shown as it
/// would be now.
fn word<T>(row: &Row<'_>, at: usize, read: impl FnOnce(&str) -> Option<T>) -> rusqlite::Result<Option<T>> {
    let text: Option<String> = row.get(at)?;
    text.map(|text| read(&text).ok_or(rusqlite::Error::InvalidQuery)).transpose()
}

fn past(row: &Row<'_>) -> rusqlite::Result<Past> {
    let started_ms = unsigned(row, 1)?;
    let ended = maybe(row, 2)?;
    let last = ended.or(maybe(row, 6)?.max(maybe(row, 7)?)).unwrap_or(started_ms);
    Ok(Past {
        jam: JamId::from_bytes(row.get(0)?),
        started_ms,
        until_ms: last.max(started_ms),
        on: false,
        whole: row.get(3)?,
        people: unsigned(row, 4)?,
        songs: unsigned(row, 5)?,
        // (A word a later server wrote is as none: the app says what it may.)
        ended: row.get::<_, Option<String>>(8)?.as_deref().and_then(Ending::of),
    })
}

fn pasts(db: &Connection, account: u64, after: Option<After>) -> rusqlite::Result<Pasts> {
    let (before, jam) = after.map_or((i64::MAX, [0xff; 16]), |after| (i64::try_from(after.started_ms).unwrap_or(i64::MAX), *after.jam.as_bytes()));
    let mut query = db.prepare(&format!("{PAST} AND (started_ms, jam) < (?2, ?3) ORDER BY started_ms DESC, jam DESC LIMIT ?4"))?;
    let mut jams = query.query_map(params![sql(account)?, before, jam.as_slice(), JAMS_PAGE as i64 + 1], past)?.collect::<Result<Vec<_>, _>>()?;
    let more = jams.len() > JAMS_PAGE;
    jams.truncate(JAMS_PAGE);
    let next = jams.last().filter(|_| more).map(|last| After { started_ms: last.started_ms, jam: last.jam });
    Ok(Pasts { jams: Upto::new(jams).ok_or(rusqlite::Error::InvalidQuery)?, next })
}

fn told(db: &Connection, account: u64, asked: &past::One) -> rusqlite::Result<Told> {
    let account = sql(account)?;
    let jam = asked.jam.as_bytes().as_slice();
    let after = |number: u64| i64::try_from(number).unwrap_or(i64::MAX);
    let past = db.query_row(&format!("{PAST} AND jam = ?2"), params![account, jam], past).optional()?;
    let mut people = db.prepare(
        "SELECT participant, name, joined_ms, gone_ms, gone FROM jam_people
         WHERE account = ?1 AND jam = ?2 AND participant > ?3 ORDER BY participant LIMIT ?4",
    )?;
    let mut people = people.query_map(params![account, jam, after(asked.people), PEOPLE_PAGE as i64 + 1], |row| {
        Ok(Person {
            participant: unsigned(row, 0)?,
            name: word(row, 1, Label::kept)?.ok_or(rusqlite::Error::InvalidQuery)?,
            joined_ms: unsigned(row, 2)?,
            gone_ms: maybe(row, 3)?,
            gone: word(row, 4, Gone::of)?,
        })
    })?.collect::<Result<Vec<_>, _>>()?;
    let mut events = db.prepare(
        "SELECT n, at_ms, what, actor, participant,
            (SELECT name FROM jam_people AS one WHERE one.account = done.account AND one.jam = done.jam AND one.participant = done.participant),
            title, artist, place_before, place_after
         FROM jam_events AS done WHERE account = ?1 AND jam = ?2 AND n > ?3 ORDER BY n LIMIT ?4",
    )?;
    let mut events = events.query_map(params![account, jam, after(asked.events), EVENTS_PAGE as i64 + 1], |row| {
        Ok(Done {
            n: unsigned(row, 0)?,
            at_ms: unsigned(row, 1)?,
            what: word(row, 2, Did::of)?.ok_or(rusqlite::Error::InvalidQuery)?,
            actor: maybe(row, 3)?,
            participant: maybe(row, 4)?,
            name: word(row, 5, Label::kept)?,
            title: word(row, 6, |text| Some(Shown::new(text)))?,
            artist: word(row, 7, |text| Some(Shown::new(text)))?,
            before: maybe(row, 8)?,
            after: maybe(row, 9)?,
        })
    })?.collect::<Result<Vec<_>, _>>()?;
    let more = people.len() > PEOPLE_PAGE || events.len() > EVENTS_PAGE;
    people.truncate(PEOPLE_PAGE);
    events.truncate(EVENTS_PAGE);
    let bad = rusqlite::Error::InvalidQuery;
    let (Some(people), Some(events)) = (Upto::new(people), Upto::new(events)) else { return Err(bad) };
    Ok(Told { past, people, events, more })
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::nexus::jam::app::Ending;

    /// A line that was not taken leaves a hole, which an end that was taken after it would hide.
    #[test]
    fn after_a_line_that_was_refused_comes_no_other_of_that_jam() {
        let account = AccountId::new(1).unwrap();
        let line = |jam: u8, entry| Line { account, jam: JamId::from_bytes([jam; 16]), at_ms: 1, entry };
        let joined = |participant| Entry::Joined { participant, name: Label::typed("Sam").unwrap() };
        let over = || Entry::Over { why: Ending::Ended, whole: true };
        let mut lines = Lines::default();
        assert!(lines.put(line(1, Entry::Began { notice: 1 })) && lines.put(line(2, Entry::Began { notice: 1 })));
        while lines.waiting.len() < WAITING {
            assert!(lines.put(line(3, joined(1))));
        }
        assert!(!lines.put(line(1, joined(1))), "there is no room");
        lines.waiting.clear();
        assert!(!lines.put(line(1, joined(2))), "there is, and not for this Jam");
        assert!(lines.put(line(2, joined(1))) && lines.put(line(2, over())), "another loses nothing by it");
        assert!(!lines.put(line(1, over())));
        assert!(lines.refused.is_empty(), "nothing is kept of a Jam that is over");

        // Deleted while it was on, it has no end to come.
        lines.refused.insert((account, JamId::from_bytes([4; 16])));
        lines.forget(|of, _| of == account);
        assert!(lines.refused.is_empty() && lines.waiting.is_empty());
    }
}
