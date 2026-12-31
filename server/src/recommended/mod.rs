//! The songs recommended under a playlist of a person's own, kept so that they stay: Aurral
//! draws other ones each time it is asked. When a new set is due, which songs are picked and how
//! a set goes on are in the shared library (`nexus_core::nexus::recommended`); here are the file,
//! the questions to Aurral and the clock.
//!
//! - **Aurral is asked as the person**, by a sign-in made for that one question. It says no to
//!   the playlist of another. One that another shares with them it gives, and it is refused here:
//!   a set is of a person's own playlist. Nothing is stored of either.
//! - **One question about a playlist at a time**, so two devices that open it at the same moment
//!   get the same set.
//! - **A question is answered within [`ANSWER_WITHIN`]**: if Aurral has not answered by then,
//!   with the last set, or that there is none yet. What was begun is still done, for the next
//!   opening.
//! - **Rows go** with the playlist (at once when Aurral says there is none such; else at its
//!   owner's next question, the first after a start and then once a day) and with the account
//!   (every [`SWEEP_EVERY`], and at the start).

mod table;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use nexus_core::model::Song;
use nexus_core::nexus::music::OwnRest;
use nexus_core::nexus::recommended::heard::{self, Heard};
use nexus_core::nexus::recommended::set::{ALIKE, Look, OF_GENRE, Set, due, genre, pick, seeds, worth_keeping};
use nexus_core::nexus::recommended::{Answer, SHOWN, Why, may_have};
use tokio::sync::{Semaphore, oneshot};
use tokio::task::JoinSet;

use crate::accounts::{rows, session::Accounts, setup::random};
use crate::lyrics::source::damaged;
use crate::music::Detailed;
use crate::store::cache;
use table::Table;

/// How long an app waits at the longest. (The listener cuts everything off at ten seconds.)
pub(crate) const ANSWER_WITHIN: Duration = Duration::from_secs(8);
/// One question to Aurral, and one for songs like another: it asks elsewhere for those, for up
/// to 2.5 seconds.
const ASK_WITHIN: Duration = Duration::from_millis(2_500);
const ALIKE_WITHIN: Duration = Duration::from_secs(5);
/// All of it, answered in time or not.
const WORK_WITHIN: Duration = Duration::from_secs(30);
/// So many playlists are looked at at once, for everybody. The others wait.
const AT_ONCE: usize = 4;
const SWEEP_EVERY: Duration = Duration::from_secs(10 * 60);
const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// A sign-in Aurral refused is not tried again for this long, or until there is another.
const TURNED_AWAY_MS: u64 = 15 * 60 * 1000;

/// The most that is read of an answer: some 10,000 songs of a playlist, 40 songs, one.
const PLAYLIST_BYTES: usize = 16 * 1024 * 1024;
const SONGS_BYTES: usize = 1024 * 1024;
const SONG_BYTES: usize = 64 * 1024;
const PLAYLISTS_BYTES: usize = 4 * 1024 * 1024;

/// Whose playlist, and which.
type Key = (u64, String);

/// Who asks.
pub(crate) struct Person {
    pub account: u64,
    /// Which music login of theirs it is.
    pub login: u64,
    /// None: it cannot be used now.
    pub rest: Option<OwnRest>,
}

/// The file could not be read or written, for now.
#[derive(Debug)]
struct NotNow;

struct Shared {
    dir: PathBuf,
    table: Mutex<Option<Table>>,
    turns: Mutex<HashMap<Key, Weak<tokio::sync::Mutex<()>>>>,
    places: Semaphore,
    /// When each person's playlists were last gone through.
    gone_through: Mutex<HashMap<u64, u64>>,
    /// Whose sign-in was refused: which, and until when it is not tried.
    away: Mutex<HashMap<u64, (u64, u64)>>,
}

#[derive(Clone)]
pub struct Recommended(Option<Arc<Shared>>);

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> { lock.lock().unwrap_or_else(PoisonError::into_inner) }

fn songs(set: &Set) -> Answer {
    if set.songs.is_empty() { Answer::None(Why::Nothing) } else { Answer::Songs(set.songs.clone()) }
}

impl Recommended {
    /// `dir`: the folder of the data. The file is made if it is not there.
    pub fn start(accounts: &Arc<Accounts>, dir: PathBuf) -> Self {
        let service = Self::at(dir);
        let (accounts, shared) = (Arc::downgrade(accounts), service.0.as_ref().map(Arc::downgrade).unwrap_or_default());
        tokio::spawn(async move {
            loop {
                {
                    let (Some(accounts), Some(shared)) = (accounts.upgrade(), shared.upgrade()) else { return };
                    shared.sweep(&accounts).await;
                }
                tokio::time::sleep(SWEEP_EVERY).await;
            }
        });
        service
    }

    pub(crate) fn disabled() -> Self { Self(None) }

    fn at(dir: PathBuf) -> Self {
        Self(Some(Arc::new(Shared {
            dir, table: Mutex::new(None), turns: Mutex::default(), places: Semaphore::new(AT_ONCE), gone_through: Mutex::default(), away: Mutex::default(),
        })))
    }

    pub fn configured(&self) -> bool { self.0.is_some() }

    pub(crate) async fn answer(&self, accounts: &Arc<Accounts>, person: Person, playlist: String, opening: bool) -> Answer {
        let Some(shared) = self.0.clone() else { return Answer::None(Why::Later) };
        if !may_have(&playlist) { return Answer::None(Why::NotYours); }
        let (tell, told) = oneshot::channel();
        let key = (person.account, playlist);
        let work = {
            let (shared, accounts, key) = (shared.clone(), accounts.clone(), key.clone());
            async move {
                let answer = shared.look(&accounts, &person, &key, opening).await;
                // (Nobody may be waiting for it any more.)
                let _ = tell.send(answer);
                shared.go_through(&accounts, &person).await;
            }
        };
        tokio::spawn(tokio::time::timeout(WORK_WITHIN, work));
        match tokio::time::timeout(ANSWER_WITHIN, told).await {
            Ok(Ok(answer)) => answer,
            _ => shared.last(&key).await,
        }
    }
}

impl Shared {
    /// Something done with the file. A damaged one is put aside, and a new one begun: nothing in
    /// it is worth more than asking again.
    async fn with<T: Send + 'static>(self: &Arc<Self>, work: impl Fn(&mut Table) -> rusqlite::Result<T> + Send + 'static) -> Result<T, NotNow> {
        let shared = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut slot = held(&shared.table);
            for _ in 0..2 {
                let done = match slot.take().map_or_else(|| Table::open(&shared.dir), Ok) {
                    Ok(mut table) => {
                        let done = work(&mut table);
                        *slot = Some(table);
                        done
                    }
                    Err(error) => Err(error),
                };
                match done {
                    Ok(done) => return Ok(done),
                    Err(error) if damaged(&error) => {
                        *slot = None;
                        if cache::set_aside(&shared.dir, table::FILE).is_err() { break; }
                    }
                    Err(_) => break,
                }
            }
            Err(NotNow)
        }).await.unwrap_or(Err(NotNow))
    }

    async fn get(self: &Arc<Self>, key: &Key) -> Result<Option<Set>, NotNow> {
        let (account, playlist) = key.clone();
        self.with(move |table| table.get(account, &playlist)).await
    }

    async fn put(self: &Arc<Self>, key: &Key, set: &Set, now_ms: u64) -> Result<(), NotNow> {
        let ((account, playlist), set) = (key.clone(), set.clone());
        self.with(move |table| table.put(account, &playlist, &set, now_ms)).await
    }

    async fn forget(self: &Arc<Self>, key: &Key) {
        let (account, playlist) = key.clone();
        let _ = self.with(move |table| table.forget(account, &playlist)).await;
    }

    /// The set as it was last, where Aurral cannot be asked.
    async fn last(self: &Arc<Self>, key: &Key) -> Answer {
        match self.get(key).await {
            Ok(Some(set)) => songs(&set),
            _ => Answer::None(Why::Later),
        }
    }

    fn turn(&self, key: &Key) -> Arc<tokio::sync::Mutex<()>> {
        let mut turns = held(&self.turns);
        turns.retain(|_, turn| turn.strong_count() > 0);
        if let Some(turn) = turns.get(key).and_then(Weak::upgrade) { return turn; }
        let turn = Arc::default();
        turns.insert(key.clone(), Arc::downgrade(&turn));
        turn
    }

    fn turned_away(&self, person: &Person, now_ms: u64) -> bool {
        held(&self.away).get(&person.account).is_some_and(|&(login, until)| login == person.login && now_ms < until)
    }

    fn turn_away(&self, person: &Person, now_ms: u64) {
        held(&self.away).insert(person.account, (person.login, now_ms.saturating_add(TURNED_AWAY_MS)));
    }

    // The stub the tests were written against.
    async fn look(self: &Arc<Self>, _: &Accounts, _: &Person, _: &Key, _: bool) -> Answer { Answer::None(Why::Later) }

    async fn go_through(self: &Arc<Self>, _: &Accounts, _: &Person) {}

    async fn sweep(self: &Arc<Self>, _: &Accounts) {}
}

#[cfg(test)]
mod tests;
