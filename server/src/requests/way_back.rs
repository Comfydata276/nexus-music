//! An artist's "new releases" setting. It is turned off before Lidarr is made to list their
//! singles, or Lidarr takes every one of them for a new release and fetches the lot; and it
//! must stay off until Lidarr has read the artist in. The job that turned it off puts it back
//! if it sees Lidarr that far. What a job leaves behind, cut short by a restart, a call without
//! an answer or a wait that was too short, is put back here: it stays written down until
//! Lidarr has had nothing to do for the artist for a while.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use nexus_core::bulk::SavedWayBack;
use nexus_core::http;
use nexus_core::lidarr::Lidarr;
use nexus_core::offer::{Offer, VARIOUS};
use rusqlite::params;
use tokio::runtime::Handle;

use super::{Aside, Change, Job, Journal, Keeper, Place, Plan, QUEUED, Refusal, Requests, STARTED, binding, credential, lidarr_result, lock, sql_error, wire};

// As core has them, for an import that was not interrupted (`bulk.rs`).
const LOOK_EVERY: Duration = Duration::from_secs(5);
const QUIET: Duration = Duration::from_secs(10);
/// So many refusals in a row, and those who wait for the setting are told. Until then one may
/// be Lidarr's passing trouble: the next try is [`LOOK_EVERY`] away.
const REFUSALS: u8 = 3;
/// So many rounds in a row, a minute at least, Lidarr says what it is doing and not what it
/// lists of an artist: then their setting goes back without that.
const UNTOLD: u8 = 12;
/// How long a request waits for its artist's setting, all in all, as an import for Lidarr. The
/// setting itself waits without end. Kept in memory only: a restart starts it again.
const LONGEST_WAIT: Duration = Duration::from_secs(30 * 60);
/// How long a setting that was never off is kept in mind: the call that turns it off may have
/// had no answer, and Lidarr may yet do it.
const MAY_BE_LATE: Duration = Duration::from_secs(60);

/// The watcher's own journal is for no job.
const NO_JOB: i64 = 0;
/// What the setting is while Lidarr lists an artist's singles.
const OFF: &str = "none";

/// What no job at work has in hand.
#[derive(Default)]
pub(super) struct Left {
    /// Since when Lidarr has had nothing to do for an artist, by Lidarr's number.
    quiet: HashMap<i64, Instant>,
    /// Since when a setting left behind was found not to be off.
    not_off: HashMap<i64, Instant>,
    /// How often in a row, up to [`REFUSALS`], Lidarr would not take an artist's setting.
    refused: HashMap<i64, u8>,
    /// Those whose singles are listed, or that Lidarr has been asked to read in again: once for a
    /// note, for as long as the server runs.
    read_in: HashSet<i64>,
    /// How often in a row, up to [`UNTOLD`], it couldn't be told whether one has to be read in
    /// again.
    untold: HashMap<i64, u8>,
    /// The requests that have had to wait for their artist's setting.
    waiting: HashMap<i64, Wait>,
}

struct Wait {
    /// How long, without the time that Lidarr was held to be away.
    waited: Duration,
    /// Up to when that is counted.
    counted: Instant,
    /// Still in line for it. Not once there is something new: it then asks again in its turn.
    in_line: bool,
}

impl Wait {
    fn over(&self) -> bool {
        self.waited >= LONGEST_WAIT
    }
}

impl Default for Wait {
    fn default() -> Self {
        Self { waited: Duration::ZERO, counted: Instant::now(), in_line: true }
    }
}

impl Left {
    pub(super) fn waits(&self, row: i64) -> bool {
        self.waiting.get(&row).is_some_and(|wait| wait.in_line && !wait.over())
    }

    /// No request is taken up while Lidarr is away, so that isn't held against one that waits.
    fn count(&mut self, away: bool) {
        for wait in self.waiting.values_mut() {
            let now = Instant::now();
            if !away { wait.waited += now - wait.counted; }
            wait.counted = now;
        }
    }

    /// The artist's setting is put back.
    pub(super) fn crossed_off(&mut self, artist: i64) {
        self.read_in.remove(&artist);
    }

    pub(super) fn let_go(&mut self) {
        self.waiting.values_mut().for_each(|wait| wait.in_line = false);
    }

    pub(super) fn forget(&mut self, row: i64) {
        self.waiting.remove(&row);
    }

    #[cfg(test)]
    pub(super) fn has_waited(&mut self, row: i64, wait: Duration) {
        self.waiting.get_mut(&row).unwrap().waited += wait;
    }
}

struct Entry {
    artist: i64,
    key: String,
    setting: String,
}

/// Looks for as long as the server runs: at Lidarr only while something is left.
pub(super) async fn watch(service: Weak<Requests>) {
    loop {
        let Some(state) = service.upgrade() else { return };
        state.put_back_left().await;
        drop(state);
        tokio::time::sleep(LOOK_EVERY).await;
    }
}

impl Requests {
    async fn put_back_left(self: &Arc<Self>) {
        let Some(endpoint) = self.endpoint.clone() else { return };
        let away = lock(&self.health).as_ref().is_some_and(|health| !health.reachable);
        {
            let mut left = lock(&self.left);
            left.count(away);
            // Whatever comes of the look below. (While Lidarr is held to be away none is taken up.)
            if left.waiting.values().any(|wait| wait.in_line && wait.over()) { self.wake.notify_one(); }
        }
        let identity = binding(&endpoint);
        let (state, lookup) = (self.clone(), endpoint.clone());
        let found = self.accounts.desk.ask(move |keeper| {
            let left = state.left_behind(keeper, &identity)?;
            if left.is_empty() { return Ok(None); }
            Ok(credential(keeper, &lookup)?.map(|key| (left, keeper.restore(), key)))
        }).await;
        let Ok(Ok::<_, Refusal>(found)) = found else { return };
        let Some((left, restore, key)) = found else {
            let mut left = lock(&self.left);
            // (An import at work may have one in hand.)
            let read_in = std::mem::take(&mut left.read_in);
            let before = std::mem::replace(&mut *left, Left { read_in, ..Left::default() });
            if !before.waiting.is_empty() { self.wake.notify_one(); }
            return;
        };
        let Some(place) = Place::upstream(self.rooms.clone(), 0) else { return };
        let runtime = Handle::current();
        let journal = Journal {
            service: self.clone(), runtime: runtime.clone(), binding: identity, restore, row: NO_JOB, artist: None, steps: None,
        };
        let _ = tokio::task::spawn_blocking(move || {
            let lidarr = endpoint.lidarr(runtime, key.key.expose(), None);
            journal.put_back_idle(&lidarr, left, place)
        }).await;
    }

    /// What is written down to be put back and no job at work has in hand.
    fn left_behind(&self, keeper: &Keeper, binding: &[u8; 32]) -> Result<Vec<Entry>, Refusal> {
        let mut query = keeper.data().connection().prepare(
            "SELECT artist, artist_key, setting FROM requests_way_back WHERE binding = ?1 ORDER BY id",
        ).map_err(sql_error)?;
        let rows = query.query_map([binding.as_slice()], |row| Ok(Entry { artist: row.get(0)?, key: row.get(1)?, setting: row.get(2)? }))
            .map_err(sql_error)?;
        let mut left = rows.collect::<Result<Vec<_>, _>>().map_err(sql_error)?;
        let rooms = lock(&self.rooms);
        left.retain(|entry| !rooms.recovery_jobs.contains_key(&(*binding, entry.artist)));
        Ok(left)
    }
}

/// The releases of an artist that were asked for and that Lidarr doesn't list for everyone:
/// singles, EPs and soundtracks, by hand or on an import's list, as far as it is still known.
fn releases_asked_for(keeper: &Keeper, binding: &[u8; 32], artist: &str) -> Result<HashSet<String>, Refusal> {
    let db = keeper.data().connection();
    let mut query = db.prepare(
        "SELECT json_extract(CAST(work AS TEXT), '$.offers[0]') FROM requests_jobs
         WHERE restore = ?1 AND json_extract(CAST(work AS TEXT), '$.offers[0].artist_id') = ?2
           AND json_extract(CAST(work AS TEXT), '$.binding') = json(?3)
         UNION ALL
         SELECT json_extract(progress, '$.offer') FROM requests_lines JOIN requests_jobs ON requests_jobs.id = job
         WHERE restore = ?1 AND stage < ?4 AND json_extract(progress, '$.offer.artist_id') = ?2",
    ).map_err(sql_error)?;
    let binding = serde_json::to_string(binding).map_err(|_| Refusal::NotDealtWith)?;
    let found = query.query_map(params![super::sql(keeper.restore())?, artist, binding, super::FINISHED], |row| row.get::<_, String>(0)).map_err(sql_error)?;
    let mut asked = HashSet::new();
    for offer in found {
        let offer = Offer::from(super::decode::<super::AlbumView>(offer.map_err(sql_error)?.as_bytes())?);
        if offer.kind() != "Album" || offer.soundtrack { asked.insert(offer.album); }
    }
    Ok(asked)
}

/// The artist whose setting a request reads, changes or relies on, if it does.
fn artist_of(change: &Change, plan: &Plan) -> Option<String> {
    match change {
        Change::Request { .. } => {
            let wanted = Offer::from(plan.offers.first()?.clone());
            (wanted.artist_id != VARIOUS && (wanted.kind() != "Album" || wanted.soundtrack)).then_some(wanted.artist_id)
        }
        Change::AddArtist { artist } => Some(artist.as_str().to_owned()),
        Change::ListSingles { artist, .. } => Some(artist.artist.as_str().to_owned()),
        Change::Want { .. } | Change::AddWanting { .. } | Change::Cancel { .. } | Change::Batch { .. } => None,
    }
}

/// Whether a request by hand has not named its album to Lidarr, which is written down first.
/// One cut short like that may still go on, or be taken off the list.
pub(super) fn unnamed(change: &Change, plan: &Plan) -> bool {
    matches!(change, Change::Request { .. }) && plan.placements.is_empty()
}

impl Requests {
    /// Whether a request has to wait, now that it has its turn, until its artist's setting has
    /// been put back. If so it is in line again; one cut short stays written down as that.
    pub(super) fn waits_for_setting(&self, job: &Job, journal: &Journal) -> Result<bool, Refusal> {
        let Some(artist) = artist_of(&job.change, &job.plan) else { return Ok(false) };
        let (service, binding) = (journal.service.clone(), journal.binding);
        let left = journal.ask(move |keeper, _, _| service.left_behind(keeper, &binding))?;
        let mut mine = lock(&self.left);
        let waited = mine.waiting.remove(&job.row);
        let Some(entry) = left.into_iter().find(|entry| entry.key == artist) else { return Ok(false) };
        if mine.refused.get(&entry.artist) == Some(&REFUSALS) {
            // Only of one that had named its album can it be said that it was asked for.
            let asked_for = job.recovering && !job.plan.placements.is_empty();
            return Err(if asked_for { Refusal::LidarrCouldNotRestore } else { Refusal::LidarrRefused });
        }
        if waited.as_ref().is_some_and(Wait::over) {
            // One that had got further is only looked at, and that needs no setting.
            return if job.recovering && !unnamed(&job.change, &job.plan) { Ok(false) } else { Err(Refusal::Busy) };
        }
        drop(mine);
        journal.ask(|keeper, now, row| {
            keeper.write_data(now, |tx| {
                tx.execute("UPDATE requests_jobs SET stage = ?1 WHERE id = ?2 AND stage = ?3", params![QUEUED, row, STARTED])
                    .map(|count| ((), count != 0))
            }).map_err(|_| Refusal::NotDealtWith)
        })?;
        lock(&self.left).waiting.insert(job.row, Wait { in_line: true, ..waited.unwrap_or_default() });
        Ok(true)
    }
}

impl Journal {
    /// Puts back the settings of those Lidarr has had nothing to do for, for a while.
    fn put_back_idle(&self, lidarr: &Lidarr, entries: Vec<Entry>, place: Place) {
        let artists: HashSet<i64> = entries.iter().map(|entry| entry.artist).collect();
        let busy = lidarr.busy_with(&artists);
        drop(place);
        let due: Vec<Entry> = {
            let mut left = lock(&self.service.left);
            // A look without an answer says nothing of what Lidarr does.
            let Ok(busy) = busy else { return left.quiet.clear() };
            left.quiet.retain(|artist, _| artists.contains(artist) && !busy.contains(artist));
            left.refused.retain(|artist, _| artists.contains(artist));
            left.not_off.retain(|artist, _| artists.contains(artist));
            left.untold.retain(|artist, _| artists.contains(artist));
            entries.into_iter().filter(|entry| !busy.contains(&entry.artist)
                && left.quiet.entry(entry.artist).or_insert_with(Instant::now).elapsed() >= QUIET).collect()
        };
        if due.is_empty() { return; }
        let turn = async { tokio::time::timeout(LOOK_EVERY, self.service.mutation.clone().lock_owned()).await };
        let Ok(_turn) = self.runtime.block_on(turn) else { return };
        let Some(_place) = Place::upstream(self.service.rooms.clone(), 0) else { return };
        // Again, now that nothing else here changes them.
        let Ok(busy) = lidarr.busy_with(&due.iter().map(|entry| entry.artist).collect()) else { return };
        for entry in due.iter().filter(|entry| !busy.contains(&entry.artist)) {
            if lock(&self.service.left).untold.get(&entry.artist) != Some(&UNTOLD) {
                let again = self.read_in_again(lidarr, entry.artist, &entry.key);
                let mut left = lock(&self.service.left);
                match again {
                    Ok(true) => { left.quiet.remove(&entry.artist); continue; }
                    Ok(false) => { left.untold.remove(&entry.artist); }
                    Err(_) => { *left.untold.entry(entry.artist).or_default() += 1; continue; }
                }
            }
            let put = self.restore_saved_artist(lidarr, entry.artist, &entry.setting, None);
            let mut left = lock(&self.service.left);
            match put {
                Ok(()) => { left.refused.remove(&entry.artist); }
                Err(Refusal::LidarrCouldNotRestore) => {
                    let refused = left.refused.entry(entry.artist).or_default();
                    if *refused == REFUSALS { continue; }
                    *refused += 1;
                    if *refused < REFUSALS { continue; }
                }
                // An import has taken it over, Lidarr doesn't answer, or it may be late: next time.
                Err(_) => continue,
            }
            left.let_go();
            self.service.wake.notify_one();
        }
    }

    /// An artist's setting as Lidarr has it now. `outage` as an import's other calls have it.
    fn new_releases(&self, artist: i64, outage: Option<Arc<AtomicBool>>) -> Result<String, Refusal> {
        let endpoint = self.service.endpoint.clone().ok_or(Refusal::LidarrNotSetUp)?;
        let lookup = endpoint.clone();
        let key = self.ask(move |keeper, _, _| credential(keeper, &lookup))?.ok_or(Refusal::LidarrNotSetUp)?;
        let aside = Aside { pairs: None, steps: self.steps.clone() };
        // Without a job it is looked at again in a few seconds anyway, and others have the turn until then.
        let again = self.row != NO_JOB;
        let (status, record) = endpoint.call(self.runtime.clone(), key.key.expose(), aside, outage, again, http::Method::Get, &format!("artist/{artist}"))
            .ok_or(Refusal::LidarrUnavailable)?;
        // Answered, and not with the artist: as if it had refused the setting.
        if !(200..300).contains(&status) { return Err(Refusal::LidarrCouldNotRestore); }
        let record: serde_json::Value = serde_json::from_str(&record).map_err(|_| Refusal::LidarrCouldNotRestore)?;
        // (What core takes it for if Lidarr doesn't say.)
        Ok(record["monitorNewItems"].as_str().unwrap_or("all").to_owned())
    }

    /// Lidarr drops what it is reading when it is itself stopped, and doesn't take it up again.
    /// The artist's singles would then be listed by some later reading, and all of them taken,
    /// with the setting long back. So if it has nothing to do for the artist and what was asked
    /// for isn't listed, it is asked to read them in again, with the setting still off. True if
    /// it has been, and an error if it couldn't be told whether it has to be.
    fn read_in_again(&self, lidarr: &Lidarr, artist: i64, key: &str) -> Result<bool, Refusal> {
        if lock(&self.service.left).read_in.contains(&artist) { return Ok(false); }
        let (binding, key) = (self.binding, key.to_owned());
        let asked = self.ask(move |keeper, _, _| releases_asked_for(keeper, &binding, &key))?;
        if asked.is_empty() { return Ok(false); }
        let listed = lidarr_result(lidarr.listed(artist), None)?;
        if asked.iter().all(|release| listed.iter().any(|album| album.album == *release)) {
            lock(&self.service.left).read_in.insert(artist);
            return Ok(false);
        }
        if self.new_releases(artist, None)? != OFF { return Ok(false); }
        let endpoint = self.service.endpoint.clone().ok_or(Refusal::LidarrNotSetUp)?;
        let lookup = endpoint.clone();
        let credential = self.ask(move |keeper, _, _| credential(keeper, &lookup))?.ok_or(Refusal::LidarrNotSetUp)?;
        lock(&self.service.left).read_in.insert(artist);
        let say = lock(&self.service.say).clone();
        say("Requests: Lidarr is asked to read an artist in again");
        let body = serde_json::json!({ "name": "RefreshArtist", "artistId": artist }).to_string();
        let _ = endpoint.call(self.runtime.clone(), credential.key.expose(), Aside::default(), None, false, http::Method::Post(&body), "command");
        // Without an answer too: Lidarr may have it, and is looked at again either way.
        Ok(true)
    }

    /// `read_in_again` for what an import that is taken up again has in hand. One look at what
    /// Lidarr does is for all of them, and then each has a turn of its own, so that others'
    /// requests go between. It is an extra: the first thing that can't be told ends it, and
    /// the import goes on as if there had been nothing to ask for.
    pub(super) fn read_dropped<T>(&self, lidarr: &Lidarr, in_hand: Vec<SavedWayBack>, turn: impl Fn() -> T) {
        let first = turn();
        let Ok(busy) = lidarr.busy_with(&in_hand.iter().map(|entry| entry.artist).collect()) else { return };
        drop(first);
        for entry in in_hand.iter().filter(|entry| !busy.contains(&entry.artist)) {
            let _turn = turn();
            if self.read_in_again(lidarr, entry.artist, entry.artist_id.as_str()).is_err() { return; }
        }
    }

    /// Puts a setting back if it is still off, as it was set for the singles. If it isn't,
    /// someone has chosen another in Lidarr since, and that one stays.
    pub(super) fn set_back(&self, lidarr: &Lidarr, artist: i64, setting: &str, outage: Option<Arc<AtomicBool>>) -> Result<(), Refusal> {
        let now = self.new_releases(artist, outage)?;
        {
            let mut left = lock(&self.service.left);
            // One that no job has in hand is let go only when it has been as it was for a while.
            if now == setting && setting != OFF && self.row == NO_JOB
                && left.not_off.entry(artist).or_insert_with(Instant::now).elapsed() < MAY_BE_LATE { return Err(Refusal::Busy); }
            left.not_off.remove(&artist);
        }
        if now == setting { return Ok(()); }
        if now != OFF {
            let say = lock(&self.service.say).clone();
            say("Requests: an artist's setting was changed in Lidarr meanwhile and stays as it is");
            return Ok(());
        }
        lidarr.set_new_releases(artist, setting).map_err(|why| match wire::refusal_for(&why, None) {
            Refusal::LidarrUnavailable => Refusal::LidarrUnavailable,
            _ => Refusal::LidarrCouldNotRestore,
        })
    }

    /// Notes that this job has the artist's setting in hand from now on.
    pub(super) fn in_hand(&self, artist: i64) {
        lock(&self.service.rooms).recovery_jobs.insert((self.binding, artist), self.row);
        lock(&self.service.left).quiet.remove(&artist);
    }

    /// The setting another job left behind for this artist, which is what they are to go back
    /// to, and not what Lidarr has now.
    pub(super) fn left_for(&self, artist: i64, key: &str) -> Result<Option<String>, Refusal> {
        let (service, binding) = (self.service.clone(), self.binding);
        let left = self.ask(move |keeper, _, _| service.left_behind(keeper, &binding))?;
        Ok(left.into_iter().find(|entry| entry.artist == artist && entry.key == key).map(|entry| entry.setting))
    }

    /// Whether an import taken up again still has this setting to put back: it has it in hand
    /// again then, and core puts it back when it has seen Lidarr through the artist.
    pub(super) fn still_to_put_back(&self, saved: &SavedWayBack, numbers: &HashMap<String, i64>) -> Result<bool, Refusal> {
        let key = saved.artist_id.as_str();
        if numbers.get(key) != Some(&saved.artist) || self.left_for(saved.artist, key)?.as_ref() != Some(&saved.before) {
            return Ok(false);
        }
        self.in_hand(saved.artist);
        Ok(true)
    }

    /// Has Lidarr list an artist's singles for a request by hand, if it doesn't. Core would do
    /// it within the request, and then puts the setting back after a minute and a half
    /// whatever Lidarr is at. Returns what is to be put back once the request is through.
    pub(super) fn list_singles(&self, lidarr: &Lidarr, wanted: &Offer) -> Result<Option<(i64, String)>, Refusal> {
        if wanted.artist_id == VARIOUS || wanted.kind() == "Album" && !wanted.soundtrack { return Ok(None); }
        let Some((artist, _)) = lidarr_result(lidarr.known_artist(&wanted.artist_id), Some(wanted))? else { return Ok(None) };
        let begun = lidarr_result(lidarr.start_listing_singles_kept(artist, wanted, self), Some(wanted))?;
        let Some((before, _)) = begun else { return Ok(None) };
        // Lidarr takes a moment to begin.
        lidarr_result(lidarr.pause(Duration::from_secs(3)), Some(wanted))?;
        Ok(Some((artist, before)))
    }

    /// Puts the setting back if Lidarr is done with the artist. If not, or if that can't be
    /// told, it stays written down, and is put back later.
    pub(super) fn put_back_if_done(&self, lidarr: &Lidarr, artist: i64, before: String) {
        if matches!(lidarr.busy_with(&HashSet::from([artist])), Ok(busy) if busy.is_empty())
            && self.set_back(lidarr, artist, &before, None).is_ok()
        {
            let _ = self.cross_off(artist, before);
        }
    }
}

impl Job {
    /// Whether a request cut short had not got as far as naming the album to Lidarr, which is
    /// written down before it is done. What it had done, such as adding the artist, is there.
    pub(super) fn album_not_named(&self, lidarr: &Lidarr) -> bool {
        unnamed(&self.change, &self.plan) && self.plan.offers.first().and_then(|offer| offer.artist_id.as_ref())
                .is_some_and(|artist| artist.as_str() != VARIOUS && matches!(lidarr.known_artist(artist.as_str()), Ok(Some(_))))
    }
}
