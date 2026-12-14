//! An import taken up again, after a restart or a call to Lidarr that had no answer. Core
//! goes on only with a batch in which nothing is left open, and has no way to wait for what
//! an earlier run asked for. So what is open is told apart here, by what was written down
//! before each change was sent:
//!
//! - marked: an album Lidarr listed, and its marking may have been sent. Looked at at once;
//! - given: an artist Lidarr didn't have, named with the albums wanted, in one call. Lidarr
//!   lists them when it has read the artist in: waited for, after core has done the rest;
//! - unasked: no change that names the album was sent. Asked for as if for the first time.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::{Duration, Instant};

use nexus_core::bulk::{self, IndexedLine, PreparedBatch as _, PreparedStage, State};
use nexus_core::lidarr::{Listed, PlacementRecovery};
use serde_json::{Value, json};

use super::{BatchControl, Refusal, lidarr_result, lock, require_batch_connection};

// As core has them, for an import that was not interrupted (`bulk.rs`).
const LOOK_EVERY: Duration = Duration::from_secs(5);
const QUIET: Duration = Duration::from_secs(10);
const STALLED: Duration = Duration::from_secs(30 * 60);
const NOTHING_LISTED: Duration = Duration::from_secs(10 * 60);
const GIVE_UP: usize = 5;
/// How long an artist can be missing at Lidarr whose adding had no answer. It isn't sent again.
const NOT_THERE: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(super) struct Open {
    marked: BTreeSet<usize>,
    given: BTreeSet<usize>,
    unasked: BTreeSet<usize>,
}

fn open(line: &IndexedLine) -> bool {
    line.before_effect && matches!(line.state, State::Found | State::Asked)
}

impl Open {
    pub(super) fn of(lines: &[IndexedLine]) -> Self {
        let mut found = Self::default();
        for line in lines.iter().filter(|line| open(line)) {
            match &line.placement {
                None => found.unasked.insert(line.slot),
                Some(before) if before.album_number.is_some() => found.marked.insert(line.slot),
                Some(_) => found.given.insert(line.slot),
            };
        }
        found
    }

    pub(super) fn is_marked(&self, line: &IndexedLine) -> bool {
        self.marked.contains(&line.slot)
    }

    pub(super) fn waits(&self) -> bool {
        !self.given.is_empty()
    }

    /// The lines of what is with Lidarr, as the apps are to have them.
    pub(super) fn with_lidarr(&self, mut lines: Vec<IndexedLine>) -> Vec<IndexedLine> {
        lines.retain(|line| self.given.contains(&line.slot));
        for line in &mut lines { line.state = State::Asked; }
        lines
    }

    /// The batch for core to go on with: what is unasked as it was before, and what is given
    /// as something it leaves alone. (An indexed batch has nothing `Waiting` of its own.)
    /// None: there is nothing to change.
    pub(super) fn set_aside(&self, saved: &[u8]) -> Option<Result<Vec<u8>, Refusal>> {
        if self.given.is_empty() && self.unasked.is_empty() { return None; }
        Some(rewrite(saved, |batch| {
            let begun = batch.get_mut("indexed")?.get_mut("before_effect")?.as_array_mut()?;
            begun.retain(|slot| !slot.as_u64().is_some_and(|slot| self.unasked.contains(&(slot as usize))));
            for (slots, state) in [(&self.given, State::Waiting), (&self.unasked, State::Found)] {
                for &slot in slots {
                    let want = batch.get_mut("wants")?.get_mut(slot)?;
                    want["state"] = json!(state);
                    want["reason"] = json!("");
                }
            }
            Some(())
        }))
    }
}

/// What core would have written down, with what was set aside as it is: with Lidarr.
/// Only this is ever kept.
pub(super) fn as_kept(saved: Vec<u8>) -> Result<Vec<u8>, Refusal> {
    // Nothing else in it can read like that: quotes within a name are written as \".
    let aside = json!({ "state": State::Waiting }).to_string();
    let aside = aside.trim_matches(['{', '}']).as_bytes();
    if !saved.windows(aside.len()).any(|part| part == aside) { return Ok(saved); }
    rewrite(&saved, |batch| {
        for want in batch.get_mut("wants")?.as_array_mut()? {
            if want["state"] == json!(State::Waiting) { want["state"] = json!(State::Asked); }
        }
        Some(())
    })
}

fn rewrite(saved: &[u8], change: impl FnOnce(&mut Value) -> Option<()>) -> Result<Vec<u8>, Refusal> {
    let mut batch = serde_json::from_slice(saved).map_err(|_| Refusal::NotDealtWith)?;
    change(&mut batch).ok_or(Refusal::NotDealtWith)?;
    serde_json::to_vec(&batch).map_err(|_| Refusal::NotDealtWith)
}

impl BatchControl<'_> {
    /// Sees Lidarr through the artists an earlier run gave it, as core does its own: an album
    /// not listed has failed only when Lidarr has nothing queued or under way for its artist
    /// and lists others of theirs. The turn is held for a look, not between two.
    pub(super) fn see_through(&self, batch: &bulk::Job) -> Result<(), Refusal> {
        let mut numbers = HashMap::<String, i64>::new();
        let mut quiet = HashMap::<String, Instant>::new();
        let mut empty = HashMap::<String, Instant>::new();
        let (mut moved, mut jobs, mut errors) = (Instant::now(), 0, 0);
        self.stage(PreparedStage::Settling);
        loop {
            let mut waiting = BTreeMap::<String, Vec<IndexedLine>>::new();
            for line in batch.indexed_lines().ok_or(Refusal::NotDealtWith)?.into_iter().filter(open) {
                let artist = line.offer.as_ref().ok_or(Refusal::NotDealtWith)?.artist_id.clone();
                waiting.entry(artist).or_default().push(line);
            }
            if waiting.is_empty() { return Ok(()); }
            let looked = (|| {
                let _turn = self.turn()?;
                if waiting.keys().any(|artist| !numbers.contains_key(artist)) {
                    numbers = lidarr_result(self.lidarr.artist_numbers(), None)?;
                }
                let known = waiting.keys().filter_map(|artist| numbers.get(artist).copied()).collect();
                lidarr_result(self.lidarr.busy(&known), None)
            })();
            let mut went = looked.map(|(busy, stamp)| {
                if stamp != jobs {
                    jobs = stamp;
                    moved = Instant::now();
                }
                quiet.retain(|artist, _| !numbers.get(artist).is_some_and(|number| busy.contains(number)));
                busy
            });
            if let Ok(busy) = &went {
                for (artist, lines) in &waiting {
                    let number = numbers.get(artist).copied();
                    if number.is_some_and(|number| busy.contains(&number)) { continue; }
                    let since = quiet.entry(artist.clone()).or_insert_with(Instant::now).elapsed();
                    if since < if number.is_some() { QUIET } else { NOT_THERE } { continue; }
                    match self.look_at(batch, artist, number, lines, &mut quiet, &mut empty) {
                        Ok(true) => moved = Instant::now(),
                        Ok(false) => {}
                        Err(reason) => {
                            went = Err(reason);
                            break;
                        }
                    }
                }
            }
            require_batch_connection(self.outage)?;
            self.check_access()?;
            match went {
                Ok(_) => errors = 0,
                Err(reason) => {
                    errors += 1;
                    if errors >= GIVE_UP { return Err(reason); }
                }
            }
            if moved.elapsed() > STALLED { return Err(Refusal::LidarrRefused); }
            lidarr_result(self.lidarr.pause(LOOK_EVERY), None)?;
        }
    }

    /// Looks at one artist Lidarr has had nothing to do for, for a while, and writes down how
    /// the albums are. False: it isn't known yet.
    fn look_at(
        &self, batch: &bulk::Job, artist: &str, number: Option<i64>, lines: &[IndexedLine],
        quiet: &mut HashMap<String, Instant>, empty: &mut HashMap<String, Instant>,
    ) -> Result<bool, Refusal> {
        let _turn = self.turn()?;
        let current = lidarr_result(self.lidarr.known_artist(artist), None)?.map(|(number, _)| number);
        // Lidarr has come to have the artist meanwhile: read in first, as any other.
        if number.is_none() && current.is_some() {
            quiet.remove(artist);
            return Ok(false);
        }
        let listed: Vec<Listed> = match current {
            Some(current) => lidarr_result(self.lidarr.listed(current), None)?,
            None => Vec::new(),
        };
        if current.is_some() && listed.is_empty()
            && empty.entry(artist.to_owned()).or_insert_with(Instant::now).elapsed() <= NOTHING_LISTED
        {
            return Ok(false);
        }
        let mut found = BTreeMap::new();
        for line in lines {
            if found.contains_key(&line.slot) { continue; }
            found.insert(line.slot, match current {
                Some(current) => self.judge(line, current, &listed)?.unwrap_or(PlacementRecovery::Unconfirmed),
                None => PlacementRecovery::Unconfirmed,
            });
        }
        // Before any is said to have failed: Lidarr may have begun with the artist again.
        if let Some(current) = current
            && found.values().any(|found| matches!(found, PlacementRecovery::Unconfirmed))
            && !lidarr_result(self.lidarr.busy_with(&HashSet::from([current])), None)?.is_empty()
        {
            return Ok(false);
        }
        for (slot, found) in found {
            lidarr_result(batch.reconcile_indexed(slot, found), None)?;
            self.checked.borrow_mut().insert(slot, Some(found));
        }
        let mut lines = batch.indexed_lines().ok_or(Refusal::NotDealtWith)?;
        lines.retain(|line| line.offer.as_ref().is_some_and(|offer| offer.artist_id == artist));
        self.publish(None, lines, None, false)?;
        self.journal.service.wake.notify_one();
        Ok(true)
    }

    /// An album as Lidarr lists it now. One this import had marked is done only with its
    /// search; if it can't be told whether Lidarr has that, the import goes back in line.
    pub(super) fn judge(&self, line: &IndexedLine, number: i64, listed: &[Listed]) -> Result<Option<PlacementRecovery>, Refusal> {
        let Some(offer) = &line.offer else { return Ok(None) };
        let before = line.placement.as_ref();
        let found = super::placement_in(offer, number, listed, before)?;
        if !matches!(found, PlacementRecovery::Listed { .. }) { return Ok(Some(found)); }
        // An account that may no longer ask has nothing more sent for it.
        if lock(self.denied).is_none() && let Some(now) = listed.iter().find(|now| now.album == offer.album) {
            match super::searches::due(now, before) {
                Ok(true) if !(self.search)(super::SearchFor::Albums(vec![now.id])) => return Err(Refusal::LidarrUnavailable),
                Ok(_) => {}
                Err(_) => return Ok(Some(PlacementRecovery::Unconfirmed)),
            }
        }
        let protected = matches!(found, PlacementRecovery::Listed { placed: true })
            && self.protected_releases(&offer.artist_id)?.contains(&offer.album);
        Ok(Some(if protected { PlacementRecovery::Listed { placed: false } } else { found }))
    }
}
