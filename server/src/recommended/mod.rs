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
/// The playlist itself: the longer it is, the longer Aurral takes, some 2.5 seconds for 10,000
/// songs. What then takes longer than an app waits is there at the next opening.
const PLAYLIST_WITHIN: Duration = Duration::from_secs(5);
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

impl Recommended {
    /// The login of the owner of each playlist that this person sees at Aurral, asked as them (for
    /// the owners' names: `accounts::playlist_owners`). A login that Aurral refused is let be here
    /// too. None: it did not say. Nothing is kept of it.
    pub(crate) async fn owners(&self, accounts: &Accounts, person: &Person) -> Option<Vec<String>> {
        let shared = self.0.as_ref()?;
        let now_ms = (accounts.clock)();
        let rest = person.rest.as_ref().filter(|_| !shared.turned_away(person, now_ms))?;
        match (Aurral { accounts, rest }).owners().await {
            Heard::There(owners) => Some(owners),
            Heard::Refused => {
                shared.turn_away(person, now_ms);
                None
            }
            Heard::Gone | Heard::Later => None,
        }
    }
}

impl Shared {
    /// Something done with the file. A damaged one is deleted, and a new one begun: nothing in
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
                        if cache::remove(&shared.dir, table::FILE).is_err() { break; }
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

    async fn look(self: &Arc<Self>, accounts: &Accounts, person: &Person, key: &Key, opening: bool) -> Answer {
        let turn = self.turn(key);
        let _turn = turn.lock().await;
        let Ok(_place) = self.places.acquire().await else { return Answer::None(Why::Later) };
        let now_ms = (accounts.clock)();
        let Some(rest) = person.rest.as_ref().filter(|_| !self.turned_away(person, now_ms)) else { return self.last(key).await };
        let aurral = Aurral { accounts, rest };
        let listed = match aurral.playlist(&key.1).await {
            Heard::There(playlist) if rest.is(&playlist.owner) => playlist.songs,
            Heard::There(_) | Heard::Gone => {
                self.forget(key).await;
                return Answer::None(Why::NotYours);
            }
            Heard::Refused => {
                self.turn_away(person, now_ms);
                return self.last(key).await;
            }
            Heard::Later => return self.last(key).await,
        };
        if listed.is_empty() {
            self.forget(key).await;
            return Answer::None(Why::Nothing);
        }
        // (Not now is not "none": a new set would take the place of one that is there.)
        let Ok(kept) = self.get(key).await else { return Answer::None(Why::Later) };
        let mut nothing = Why::Later;
        if due(kept.as_ref(), &listed, opening, now_ms) {
            let (picks, all_answered) = aurral.picks(&listed, &[]).await;
            if worth_keeping(picks.len(), all_answered) {
                let set = Set::of(picks, &listed, now_ms);
                // One that is not kept would be another at the next opening.
                if self.put(key, &set, now_ms).await.is_ok() { return songs(&set); }
            } else if all_answered {
                nothing = Why::Nothing;
            }
        }
        let Some(kept) = kept else { return Answer::None(nothing) };
        let mut look = Look::new(kept.clone(), &listed);
        aurral.check(&mut look).await;
        if look.short() {
            let (picks, all_answered) = aurral.picks(&listed, &look.staying()).await;
            look.add(picks);
            aurral.check(&mut look).await;
            // Short only because Aurral did not answer. That is shown and not kept: the next
            // question finds the same places empty, and asks for more again.
            if look.short() && !all_answered {
                let set = look.done();
                return if set.songs.is_empty() { Answer::None(Why::Later) } else { songs(&set) };
            }
        }
        let set = look.done();
        if set.songs.is_empty() {
            self.forget(key).await;
        } else if set != kept {
            // (If it cannot be kept, the next opening comes to the same.)
            let _ = self.put(key, &set, now_ms).await;
        }
        songs(&set)
    }

    /// The first time after a start, and then once a day for each person who asks: the rows of
    /// playlists they no longer have go.
    async fn go_through(self: &Arc<Self>, accounts: &Accounts, person: &Person) {
        let now_ms = (accounts.clock)();
        let account = person.account;
        if held(&self.gone_through).get(&account).is_some_and(|last| now_ms.abs_diff(*last) < DAY_MS) { return; }
        let Some(rest) = person.rest.as_ref().filter(|_| !self.turned_away(person, now_ms)) else { return };
        if let Heard::There(all) = (Aurral { accounts, rest }).playlists().await
            && self.with(move |table| table.playlists(account, &all)).await.is_ok()
        {
            held(&self.gone_through).insert(account, now_ms);
        }
    }

    async fn sweep(self: &Arc<Self>, accounts: &Accounts) {
        let now_ms = (accounts.clock)();
        if let Ok(Ok(all)) = accounts.desk.ask(|keeper| rows::account_numbers(keeper.data().connection())).await {
            let _ = self.with(move |table| table.people(&all, now_ms)).await;
        }
    }
}

/// Aurral, asked as one person.
struct Aurral<'a> { accounts: &'a Accounts, rest: &'a OwnRest }

/// A question: the call, its names and values, and how much may be read of the answer.
struct Question<'q> { path: &'static str, with: &'q [(&'q str, &'q str)], bytes: usize, within: Duration }

fn reply(answer: &Detailed) -> heard::Reply<'_> { answer.as_ref().map(|(status, body, _)| (*status, body.as_deref())) }

impl Aurral<'_> {
    /// The answer, asked for on its own task: several go at once.
    fn ask(&self, question: &Question<'_>) -> impl Future<Output = Detailed> + Send + use<> {
        let music = &self.accounts.music;
        let (client, internal, form) = (music.client.clone(), music.internal.clone(), self.rest.form(&music.internal, question.with));
        let (path, bytes, within) = (question.path, question.bytes, question.within);
        async move { client.rest(&internal, path, form?.as_bytes(), bytes, within).await }
    }

    async fn playlist(&self, id: &str) -> Heard<heard::Playlist> {
        heard::playlist(reply(&self.ask(&Question { path: "/rest/getPlaylist", with: &[("id", id)], bytes: PLAYLIST_BYTES, within: PLAYLIST_WITHIN }).await))
    }

    /// The list of every playlist this person sees.
    async fn list(&self) -> Detailed {
        self.ask(&Question { path: "/rest/getPlaylists", with: &[], bytes: PLAYLISTS_BYTES, within: ASK_WITHIN }).await
    }

    async fn playlists(&self) -> Heard<Vec<String>> {
        heard::playlists(reply(&self.list().await))
    }

    async fn owners(&self) -> Heard<Vec<String>> {
        heard::owners(reply(&self.list().await))
    }

    /// Picks for a playlist besides the rows that stay, and whether every question for them was
    /// answered.
    async fn picks(&self, listed: &[Song], staying: &[Song]) -> (Vec<String>, bool) {
        let draw = |below: usize| random::<8>().map_or(0, |bytes| (u64::from_le_bytes(*bytes) % below.max(1) as u64) as usize);
        let count = ALIKE.to_string();
        let mut asked = JoinSet::new();
        for (at, seed) in seeds(listed, draw).into_iter().enumerate() {
            let answer = self.ask(&Question { path: "/rest/getSimilarSongs", with: &[("id", seed), ("count", count.as_str())], bytes: SONGS_BYTES, within: ALIKE_WITHIN });
            asked.spawn(async move { (at, answer.await) });
        }
        let mut all_answered = true;
        let mut alike = Vec::new();
        while let Some(answer) = asked.join_next().await {
            match answer.map(|(at, answer)| (at, heard::songs(reply(&answer)))) {
                Ok((at, Heard::There(songs))) => alike.push((at, songs)),
                // (A song that went meanwhile has none like it.)
                Ok((_, Heard::Gone)) => {}
                _ => all_answered = false,
            }
        }
        alike.sort_unstable_by_key(|(at, _)| *at);
        let alike: Vec<Vec<Song>> = alike.into_iter().map(|(_, songs)| songs).collect();
        let picks = pick(listed, staying, &alike, &[]);
        let Some(genre) = genre(listed).filter(|_| picks.len() < SHOWN) else { return (picks, all_answered) };
        let size = OF_GENRE.to_string();
        let answer = self.ask(&Question { path: "/rest/getRandomSongs", with: &[("genre", genre), ("size", size.as_str())], bytes: SONGS_BYTES, within: ASK_WITHIN }).await;
        match heard::songs(reply(&answer)) {
            Heard::There(of_genre) => (pick(listed, staying, &alike, &of_genre), all_answered),
            _ => (picks, false),
        }
    }

    /// Whether the library still has what is to be shown.
    async fn check(&self, look: &mut Look) {
        loop {
            let mut asked = JoinSet::new();
            for id in look.to_check() {
                let answer = self.ask(&Question { path: "/rest/getSong", with: &[("id", id.as_str())], bytes: SONG_BYTES, within: ASK_WITHIN });
                asked.spawn(async move { (id, answer.await) });
            }
            if asked.is_empty() { return; }
            while let Some(answer) = asked.join_next().await {
                // (A question that broke off would be asked for ever.)
                let Ok((id, answer)) = answer else { return };
                look.checked(&id, heard::song(reply(&answer)));
            }
        }
    }
}

#[cfg(test)]
mod tests;
