//! What people asked for, as the data keeps it. SQL only: nothing here asks Aurral, and every
//! change says the state it changes from, so that a late answer never overwrites a newer step.

use std::collections::HashMap;
use std::num::NonZeroU64;

use nexus_core::nexus::account::{DeviceId, RequestId};
use nexus_core::nexus::asks::{FINISHED_KEPT_MS, HELD_MAX, Held, MISSING_PER_PERSON, Mbid, OPEN_MAX, OPEN_PER_PERSON, Picture, Row, RowId, Song, State, What, Which, Why};
use rusqlite::{Connection, OptionalExtension, Result, Transaction, params, types::Type};
use serde::{Serialize, de::DeserializeOwned};

use super::aurral::Doing;
use super::held::Blocked;
use crate::events::sql;

/// A row, with what only the server knows of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Kept {
    pub row: RowId,
    pub account: u64,
    pub what: What,
    pub asked_ms: u64,
    pub state: State,
    pub why: Option<Why>,
    /// The album's number in Aurral.
    pub album: Option<String>,
    pub here: u32,
    pub of: u32,
    pub tries: u32,
    pub next_ms: u64,
    /// When it came to the state it is in.
    pub changed_ms: u64,
    /// The files that wait for a check. Not in the data: see [`with_held`].
    pub held: Vec<Held>,
}

/// Failed, or partly here, and still looked for: Aurral tries again by itself about once a day,
/// so a song may come days later. One that Aurral never took up, or no longer knows, is not. A
/// song it took and gave no job for has neither number, and is known by its why.
const STILL: &str = "(open = 0 AND state IN ('failed', 'part') AND why IS NOT 'gone'
    AND (album IS NOT NULL OR why = 'not_found' OR EXISTS (SELECT 1 FROM request_jobs WHERE request_jobs.request = requests.id)))";
/// Rows that something in Aurral is still kept for: see [`STILL`].
const WANTED: &str = "(open = 1 OR (state IN ('failed', 'part') AND why IS NOT 'gone'
    AND (album IS NOT NULL OR why = 'not_found' OR EXISTS (SELECT 1 FROM request_jobs WHERE request_jobs.request = requests.id))))";
/// How long until one of them is looked at again.
pub(super) const STILL_EVERY: u64 = 55 * 60_000;
/// So many of them at one look, the rest at the next.
const STILL_AT_ONCE: usize = 20;

const FIELDS: &str = "id, account, what, asked_ms, state, why, album, here, total, tries, next_ms, changed_ms";

/// The one word serde has for it: the wire's and the table's are the same.
fn word<T: Serialize>(value: T) -> String {
    serde_json::to_value(value).ok().and_then(|value| value.as_str().map(str::to_owned)).unwrap_or_default()
}

fn of_word<T: DeserializeOwned>(text: String) -> Option<T> {
    serde_json::from_value(text.into()).ok()
}

fn unsigned(row: &rusqlite::Row<'_>, at: usize) -> Result<u64> {
    let value: i64 = row.get(at)?;
    u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(at, value))
}

fn kept(row: &rusqlite::Row<'_>) -> Result<Kept> {
    let wrong = |at| rusqlite::Error::InvalidColumnType(at, String::new(), Type::Text);
    let small = |at| unsigned(row, at).map(|n| u32::try_from(n).unwrap_or(u32::MAX));
    Ok(Kept {
        row: NonZeroU64::new(unsigned(row, 0)?).map(RowId).ok_or_else(|| wrong(0))?,
        account: unsigned(row, 1)?,
        what: serde_json::from_str(&row.get::<_, String>(2)?).map_err(|_| wrong(2))?,
        asked_ms: unsigned(row, 3)?,
        state: of_word(row.get(4)?).ok_or_else(|| wrong(4))?,
        why: row.get::<_, Option<String>>(5)?.and_then(of_word),
        album: row.get(6)?,
        here: small(7)?,
        of: small(8)?,
        tries: small(9)?,
        next_ms: unsigned(row, 10)?,
        changed_ms: unsigned(row, 11)?,
        held: Vec::new(),
    })
}

fn many(db: &Connection, rest: &str, given: impl rusqlite::Params) -> Result<Vec<Kept>> {
    db.prepare(&format!("SELECT {FIELDS} FROM requests {rest}"))?.query_map(given, kept)?.collect()
}

impl Kept {
    /// Aurral has been told of it, and has not ended with it.
    pub(super) fn under_way(&self) -> bool { self.state.open() && self.state != State::Asked }

    /// What it is once nobody tries it any more: what came of an album stays.
    pub(super) fn left(&self) -> State {
        if self.album.is_some() && self.here > 0 { State::Part } else { State::Failed }
    }

    /// Whether a file may be held for it.
    pub(super) fn may_wait(&self) -> bool { self.under_way() || self.state.missing() }

    /// Whether this row may be asked for again (`Call::Again`, `Ask`, `AskMany`): core's single
    /// [`Row::retryable`] rule.
    pub(super) fn may_try_again(&self) -> bool { self.shown().retryable() }

    /// As its owner is shown it.
    pub(super) fn shown(&self) -> Row {
        let (song, album) = match &self.what {
            What::Song(song) => (true, song.album_id.as_ref()),
            What::Album(album) => (false, Some(&album.album_id)),
        };
        Row {
            row: self.row, what: self.what.clone(), picture: album.and_then(cover), asked_ms: self.asked_ms, arrived_ms: (self.state == State::Here).then_some(self.changed_ms),
            state: self.state, why: self.why,
            here: if song { u32::from(self.state == State::Here) } else { self.here },
            of: if song { 1 } else { self.of },
            // Aurral gives none for a download that is running.
            percent: None,
            held: self.held.clone(), may_decide: false, may_take_back: false, may_try_again: false,
        }.with_buttons()
    }
}

/// Where the web keeps an album's cover, by its ID: the place Aurral itself sends people to.
fn cover(album: &Mbid) -> Option<Picture> {
    Picture::new(&format!("https://coverartarchive.org/release-group/{}/front-250", album.as_str()))
}

pub(super) fn one(db: &Connection, row: RowId) -> Result<Option<Kept>> {
    Ok(many(db, "WHERE id = ?1", [sql(row.0.get())?])?.pop())
}

/// A person's rows, newest first, and one more than `most` where there are more.
pub(super) fn mine(db: &Connection, account: u64, before: Option<RowId>, which: Which, most: usize) -> Result<Vec<Kept>> {
    let before = before.map_or(Ok(i64::MAX), |row| sql(row.0.get()))?;
    many(db, "WHERE account = ?1 AND id < ?2 AND (?3 OR open = 1) ORDER BY id DESC LIMIT ?4",
        params![sql(account)?, before, which == Which::All, most as i64 + 1])
}

/// Everybody's, the same way, for the admin's list.
pub(super) fn everybodys(db: &Connection, before: Option<RowId>, which: Which, most: usize) -> Result<Vec<Kept>> {
    let before = before.map_or(Ok(i64::MAX), |row| sql(row.0.get()))?;
    many(db, "WHERE id < ?1 AND (?2 OR open = 1) ORDER BY id DESC LIMIT ?3", params![before, which == Which::All, most as i64 + 1])
}

pub(super) struct Written {
    /// Written down, by this press or already.
    pub count: usize,
    /// The first one's row.
    pub first: Option<RowId>,
    /// There is something new to tell Aurral.
    pub new: bool,
    /// Something was left out, as so many of this person's are on their way already.
    pub too_many: bool,
    /// Left out because its existing failed row cannot be tried again.
    pub skipped: usize,
}

/// Writes down what a person asked for, as far as there is room. The same press again gives the
/// same rows, and what the person has open already is that row and not a second one. What failed
/// for a retryable reason is asked for again; what cannot be tried again ([`Kept::may_try_again`])
/// is left untouched and counted in `skipped`.
pub(super) fn write(tx: &Transaction<'_>, account: u64, device: DeviceId, ask: RequestId, what: &[What], now: u64) -> Result<Written> {
    let there = many(tx, "WHERE account = ?1 AND (open = 1 OR state IN ('failed', 'part')) ORDER BY open DESC, id", [sql(account)?])?;
    let open = there.iter().filter(|row| row.state.open()).count();
    let total: i64 = tx.query_row("SELECT count(*) FROM requests WHERE open = 1", [], |row| row.get(0))?;
    let mut own = OPEN_PER_PERSON.saturating_sub(open);
    let mut room = own.min(OPEN_MAX.saturating_sub(total as usize));
    let mut known = Known::default();
    for row in there {
        let retryable = row.may_try_again();
        known.add(row.row, row.what, row.state, retryable);
    }
    let (device, ask, millis, now) = (sql(device.get())?, ask.get().to_be_bytes(), now, sql(now)?);
    let mut find = tx.prepare("SELECT id FROM requests WHERE account = ?1 AND device = ?2 AND ask = ?3 AND item = ?4")?;
    let mut add = tx.prepare(
        "INSERT INTO requests (account, device, ask, item, what, asked_ms, state, open, total, changed_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, ?6)")?;
    let mut written = Written { count: 0, first: None, new: false, too_many: false, skipped: 0 };
    for (item, what) in what.iter().enumerate() {
        let before = find.query_row(params![sql(account)?, device, ask, item as i64], |row| unsigned(row, 0)).optional()?
            .and_then(NonZeroU64::new).map(|row| (RowId(row), State::Asked, true)).or_else(|| known.row(what));
        let row = match before {
            Some((row, state, _)) if state.open() => row,
            Some((_, _, false)) => { written.skipped += 1; continue; }
            // The rest may still be there from before.
            Some(_) if room == 0 => { written.too_many |= own == 0; continue; }
            Some((row, state, true)) => {
                if again(tx, row, state, millis)? {
                    (room, own) = (room - 1, own - 1);
                    written.new = true;
                }
                row
            }
            None if room == 0 => { written.too_many |= own == 0; continue; }
            None => {
                let text = serde_json::to_string(what).map_err(|error| rusqlite::Error::ToSqlConversionFailure(error.into()))?;
                let songs = i64::from(matches!(what, What::Song(_)));
                add.execute(params![sql(account)?, device, ask, item as i64, text, now, word(State::Asked), songs])?;
                (room, own) = (room - 1, own - 1);
                written.new = true;
                let row = NonZeroU64::new(tx.last_insert_rowid() as u64).map(RowId).ok_or(rusqlite::Error::QueryReturnedNoRows)?;
                known.add(row, what.clone(), State::Asked, false);
                row
            }
        };
        written.count += 1;
        written.first.get_or_insert(row);
    }
    Ok(written)
}

/// What a person has open or still waits for, to be found by what is asked for ([`What::same`]) without comparing
/// each with each.
#[derive(Default)]
struct Known {
    rows: Vec<(RowId, What, State, bool)>,
    ids: HashMap<Mbid, Vec<usize>>,
    names: HashMap<(String, String), Vec<usize>>,
}

impl Known {
    fn id(what: &What) -> Option<&Mbid> {
        match what { What::Song(song) => song.recording_id.as_ref(), What::Album(album) => Some(&album.album_id) }
    }

    fn names(what: &What) -> (String, String) { (what.title().to_lowercase(), what.artist().to_lowercase()) }

    fn add(&mut self, row: RowId, what: What, state: State, retryable: bool) {
        let at = self.rows.len();
        if let Some(id) = Self::id(&what) { self.ids.entry(id.clone()).or_default().push(at); }
        self.names.entry(Self::names(&what)).or_default().push(at);
        self.rows.push((row, what, state, retryable));
    }

    fn row(&self, what: &What) -> Option<(RowId, State, bool)> {
        let by_id = Self::id(what).and_then(|id| self.ids.get(id));
        let by_name = self.names.get(&Self::names(what));
        by_id.into_iter().chain(by_name).flatten().map(|at| &self.rows[*at])
            .find(|(_, known, _, _)| known.same(what))
            .map(|(row, _, state, retryable)| (*row, *state, *retryable))
    }
}

/// The next row Aurral is to be told of: people take turns, whoever asked for the most.
pub(super) fn next_unsent(db: &Connection, after: u64, now: u64) -> Result<Option<Kept>> {
    Ok(many(db, "WHERE open = 1 AND state = 'asked' AND next_ms <= ?1 ORDER BY account <= ?2, account, id LIMIT 1",
        params![sql(now)?, sql(after)?])?.pop())
}

/// When there is a row to tell Aurral of, if there is any.
pub(super) fn unsent_at(db: &Connection) -> Result<Option<u64>> {
    db.query_row("SELECT min(next_ms) FROM requests WHERE open = 1 AND state = 'asked'", [], |row| {
        Ok(row.get::<_, Option<i64>>(0)?.and_then(|at| u64::try_from(at).ok()))
    })
}

pub(super) fn jobs(db: &Connection, row: RowId) -> Result<Vec<String>> {
    db.prepare("SELECT job FROM request_jobs WHERE request = ?1 ORDER BY job")?.query_map([sql(row.0.get())?], |row| row.get(0))?.collect()
}

/// The row with the files that are held for it: by its own jobs, and for an album also those that
/// came later or that somebody else asked for by the song.
pub(super) fn with_held(db: &Connection, row: Kept, blocked: &[Blocked]) -> Result<Kept> {
    if !row.may_wait() { return Ok(row); }
    let jobs = jobs(db, row.row)?;
    let album = match &row.what { What::Album(album) => Some(&album.album_id), What::Song(_) => None };
    let held = blocked.iter()
        .filter(|blocked| jobs.iter().any(|job| job == blocked.held.held.as_str()) || album.is_some() && blocked.album.as_ref() == album)
        .take(HELD_MAX).map(|blocked| blocked.held.clone()).collect();
    Ok(Kept { held, ..row })
}

/// Aurral was told: what it said, and its numbers in place of any from before.
pub(super) fn told(
    tx: &Transaction<'_>, row: RowId, state: State, jobs: &[String], album: Option<&str>, group: Option<&str>, next_ms: u64, now: u64,
) -> Result<bool> {
    let id = sql(row.0.get())?;
    let changed = tx.execute(
        "UPDATE requests SET state = ?2, open = ?3, why = NULL, album = coalesce(?4, album), group_id = coalesce(?5, group_id),
             here = CASE WHEN ?2 = 'here' THEN total ELSE here END, tries = 0, next_ms = ?6, changed_ms = ?7
         WHERE id = ?1 AND state = 'asked'",
        params![id, word(state), state.open(), album, group, sql(next_ms)?, sql(now)?],
    )? == 1;
    if changed {
        tx.execute("DELETE FROM request_jobs WHERE request = ?1", [id])?;
        let mut add = tx.prepare("INSERT OR IGNORE INTO request_jobs (request, job) VALUES (?1, ?2)")?;
        for job in jobs { add.execute(params![id, job])?; }
    }
    Ok(changed)
}

/// What was asked for by its names alone is found by its ID from now on: how an app finds the
/// song in its own copy of the library.
pub(super) fn learned(tx: &Transaction<'_>, row: &Kept, recording: Option<Mbid>) -> Result<()> {
    let What::Song(song) = &row.what else { return Ok(()); };
    if song.recording_id.is_some() || recording.is_none() { return Ok(()); }
    let known = What::Song(Song { recording_id: recording, ..song.clone() });
    let text = serde_json::to_string(&known).map_err(|error| rusqlite::Error::ToSqlConversionFailure(error.into()))?;
    tx.execute("UPDATE requests SET what = ?2 WHERE id = ?1", params![sql(row.row.0.get())?, text]).map(drop)
}

/// When a row in this state is looked at again, where that is not at every look.
fn next_look(state: State, now: u64) -> u64 {
    if matches!(state, State::Failed | State::Part) { now + STILL_EVERY } else { 0 }
}

/// These were looked at, and are again in an hour.
pub(super) fn looked_at(tx: &Transaction<'_>, rows: &[RowId], now: u64) -> Result<()> {
    let mut set = tx.prepare("UPDATE requests SET next_ms = ?2 WHERE id = ?1 AND open = 0")?;
    for row in rows { set.execute(params![sql(row.0.get())?, sql(now + STILL_EVERY)?])?; }
    Ok(())
}

/// From one state to another. `false`: it is not in the first any more, and nothing is done.
pub(super) fn step(tx: &Transaction<'_>, row: RowId, from: State, to: State, why: Option<Why>, now: u64) -> Result<bool> {
    tx.execute(
        "UPDATE requests SET state = ?3, open = ?4, why = ?5, tries = 0, next_ms = ?7, changed_ms = ?6 WHERE id = ?1 AND state = ?2",
        params![sql(row.0.get())?, word(from), word(to), to.open(), why.map(word), sql(now)?, sql(next_look(to, now))?],
    ).map(|changed| changed == 1)
}

/// To be asked for once more. Aurral looks by itself for what failed, but not for what was
/// taken off or lost: its numbers there are let go, and it is asked for as if it were new.
pub(super) fn again(tx: &Transaction<'_>, row: RowId, from: State, now: u64) -> Result<bool> {
    let id = sql(row.0.get())?;
    let over = "id = ?1 AND state = ?2 AND (state = 'taken_back' OR why = 'gone')";
    tx.execute(&format!("DELETE FROM request_jobs WHERE request IN (SELECT id FROM requests WHERE {over})"), params![id, word(from)])?;
    tx.execute(&format!("UPDATE requests SET album = NULL, group_id = NULL WHERE {over}"), params![id, word(from)])?;
    step(tx, row, from, State::Asked, None, now)
}

/// How a row is doing, from a look. `false`: it was so already, or has moved on meanwhile.
pub(super) fn doing(tx: &Transaction<'_>, row: &Kept, now_doing: &Doing, now: u64) -> Result<bool> {
    let Doing { state, why, here, of } = *now_doing;
    if (state, why, here, of) == (row.state, row.why, row.here, row.of) { return Ok(false); }
    tx.execute(
        "UPDATE requests SET state = ?3, open = ?4, why = ?5, here = ?6, total = ?7,
             changed_ms = CASE WHEN state = ?3 THEN changed_ms ELSE ?8 END, next_ms = ?9
         WHERE id = ?1 AND state = ?2",
        params![sql(row.row.0.get())?, word(row.state), word(state), state.open(), why.map(word), here, of, sql(now)?, sql(next_look(state, now))?],
    ).map(|changed| changed == 1)
}

/// The download broke off: Aurral is told of it again at `next_ms`, of the same job or album.
pub(super) fn broke_off(tx: &Transaction<'_>, row: &Kept, how: &Doing, next_ms: u64, now: u64) -> Result<bool> {
    tx.execute(
        "UPDATE requests SET state = ?3, open = 1, why = ?4, here = ?5, total = ?6, tries = 0, next_ms = ?7, changed_ms = ?8 WHERE id = ?1 AND state = ?2",
        params![sql(row.row.0.get())?, word(row.state), word(State::Asked), word(Why::Interrupted), how.here, how.of, sql(next_ms)?, sql(now)?],
    ).map(|changed| changed == 1)
}

/// Not told yet, and to be tried again at `next_ms`.
pub(super) fn later(tx: &Transaction<'_>, row: RowId, why: Option<Why>, tries: u32, next_ms: u64) -> Result<bool> {
    tx.execute("UPDATE requests SET why = ?2, tries = ?3, next_ms = ?4 WHERE id = ?1 AND open = 1",
        params![sql(row.0.get())?, why.map(word), tries, sql(next_ms)?]).map(|changed| changed == 1)
}

/// Aurral has had enough of one person's calls: theirs wait, and nobody else's.
pub(super) fn hold(tx: &Transaction<'_>, account: u64, until: u64) -> Result<bool> {
    tx.execute("UPDATE requests SET next_ms = max(next_ms, ?2) WHERE account = ?1 AND open = 1 AND state = 'asked'",
        params![sql(account)?, sql(until)?]).map(|changed| changed != 0)
}

/// Aurral does not answer: whoever waits is told why.
pub(super) fn unreachable(tx: &Transaction<'_>) -> Result<bool> {
    tx.execute("UPDATE requests SET why = ?1 WHERE open = 1 AND state = 'asked' AND why IS NOT ?1", [word(Why::Unreachable)])
        .map(|changed| changed != 0)
}

/// The rows a look at Aurral is about, with their jobs: those it has been told of and that are
/// not finished; and those of the failed ones whose hour has come, some at a time.
pub(super) fn followed(db: &Connection, now: u64) -> Result<Vec<(Kept, Vec<String>)>> {
    let mut rows = many(db, "WHERE open = 1 AND state <> 'asked' ORDER BY id", [])?;
    rows.extend(many(db, &format!("WHERE {STILL} AND next_ms <= ?1 ORDER BY next_ms, id LIMIT ?2"), params![sql(now)?, STILL_AT_ONCE as i64])?);
    rows.into_iter().map(|row| jobs(db, row.row).map(|jobs| (row, jobs))).collect()
}

/// How soon a look is worth having.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pace {
    /// Something is on its way.
    Often,
    /// Only some that failed, whose hour has come: at no faster a pace, whoever is watching.
    Steady,
    /// Only what is not out yet, or has failed.
    Seldom,
    Never,
}

pub(super) fn pace(db: &Connection, now: u64) -> Result<Pace> {
    let any = |rest: &str, given: &[i64]| db.query_row(&format!("SELECT EXISTS (SELECT 1 FROM requests WHERE {rest})"),
        rusqlite::params_from_iter(given), |row| row.get::<_, bool>(0));
    Ok(if any("open = 1 AND state NOT IN ('asked', 'not_out')", &[])? { Pace::Often }
        else if any(&format!("{STILL} AND next_ms <= ?1"), &[sql(now)?])? { Pace::Steady }
        else if any("open = 1 AND state = 'not_out'", &[])? || any(STILL, &[])? { Pace::Seldom }
        else { Pace::Never })
}

/// When the first of those that failed is to be looked at again, if there is any.
pub(super) fn still_at(db: &Connection) -> Result<Option<u64>> {
    db.query_row(&format!("SELECT min(next_ms) FROM requests WHERE {STILL}"), [], |row| {
        Ok(row.get::<_, Option<i64>>(0)?.and_then(|at| u64::try_from(at).ok()))
    })
}

/// What taking a row back means in Aurral, where others may want the same.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Cancel {
    /// Nothing: Aurral was not told, or somebody else still wants all of it.
    Nothing,
    /// The whole album, with those of its jobs that this row follows.
    Album { album: String, jobs: Vec<Job> },
    /// An album nothing is being fetched of: it is no longer to be looked for.
    Unwatch(String),
    Jobs(Vec<Job>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Job {
    pub id: String,
    /// Another person has asked for it too, so that it may be in their name.
    pub shared: bool,
}

/// `jobs` and `album` are what Aurral has for the row.
///
/// Stopping an album in Aurral, or no longer watching it, stops every song of it, whoever asked
/// for the song. So it is done only where no other row is about that album or a song of it; also
/// not one that Aurral has yet to be told of.
pub(super) fn cancel_of(db: &Connection, row: &Kept, jobs: Vec<String>, album: Option<String>) -> Result<Cancel> {
    if jobs.is_empty() && album.is_none() { return Ok(Cancel::Nothing); }
    let others = many(db, &format!("WHERE id <> ?1 AND {WANTED}"), [sql(row.row.0.get())?])?;
    let mut on_the_album = false;
    for other in &others {
        // Told already, it follows a job, and that says better than a name what it is.
        let untold = other.state == State::Asked || self::jobs(db, other.row)?.is_empty();
        match (&row.what, &other.what) {
            (What::Album(_), What::Album(_)) if other.what.same(&row.what) => return Ok(Cancel::Nothing),
            (What::Song(_), What::Song(_)) if untold && other.what.same(&row.what) => return Ok(Cancel::Nothing),
            (What::Song(song), What::Album(album)) if song.album_id.as_ref() == Some(&album.album_id) => return Ok(Cancel::Nothing),
            // One asked for without its album is not Aurral's to stop with it, but by its job.
            (What::Album(album), What::Song(song)) => on_the_album |= song.album_id.as_ref() == Some(&album.album_id),
            _ => {}
        }
    }
    let mut wanted = db.prepare(&format!(
        "SELECT EXISTS (SELECT 1 FROM request_jobs JOIN requests ON requests.id = request_jobs.request WHERE job = ?1 AND requests.id <> ?2 AND {WANTED})"))?;
    let mut shared = db.prepare(
        "SELECT EXISTS (SELECT 1 FROM request_jobs JOIN requests ON requests.id = request_jobs.request WHERE job = ?1 AND requests.account <> ?2)")?;
    let (id, account) = (sql(row.row.0.get())?, sql(row.account)?);
    let mut own = Vec::new();
    for job in jobs {
        if wanted.query_row(params![job, id], |row| row.get(0))? { on_the_album = true; continue; }
        let shared = shared.query_row(params![job, account], |row| row.get(0))?;
        own.push(Job { id: job, shared });
    }
    Ok(match album {
        // One that is not out has nothing to stop and would be fetched on its day; one that is
        // about to be asked for again had failed.
        Some(album) if !on_the_album && (!row.state.open() || matches!(row.state, State::NotOut | State::Asked)) => Cancel::Unwatch(album),
        Some(album) if !on_the_album => Cancel::Album { album, jobs: own },
        _ if own.is_empty() => Cancel::Nothing,
        _ => Cancel::Jobs(own),
    })
}

/// Finished ones go after 30 days. One that is still looked for does not, unless its owner has
/// very many of them: then the oldest go.
pub(super) fn forget(tx: &Transaction<'_>, now: u64) -> Result<bool> {
    let finished = tx.execute(&format!("DELETE FROM requests WHERE NOT {WANTED} AND changed_ms < ?1"), [sql(now.saturating_sub(FINISHED_KEPT_MS))?])?;
    let many = tx.execute(&format!(
        "DELETE FROM requests WHERE id IN (SELECT id FROM (SELECT id, row_number() OVER (PARTITION BY account ORDER BY id DESC) AS place FROM requests WHERE {STILL})
         WHERE place > ?1)"), [MISSING_PER_PERSON as i64])?;
    Ok(finished + many != 0)
}

/// How many are not finished: one person's, and everybody's.
pub(super) fn open_count(db: &Connection, account: u64) -> Result<(usize, usize)> {
    db.query_row("SELECT coalesce(sum(account = ?1), 0), count(*) FROM requests WHERE open = 1", [sql(account)?],
        |row| Ok((row.get::<_, i64>(0)? as usize, row.get::<_, i64>(1)? as usize)))
}
