//! A request that must see Lidarr through an artist, while Lidarr still has an import's
//! artists to read in. Lidarr reads in a few at a time and in the order it was given them, so
//! such a request would stand behind all of them, with the one turn for changes, and core
//! gives up on it after a minute and a half. It waits in line instead, with nothing sent,
//! until Lidarr has none left or no import is at work.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};
use std::time::Duration;

use nexus_core::lidarr::{self, Lidarr};
use nexus_core::offer::{Offer, VARIOUS};
use tokio::runtime::Handle;
use tokio::sync::Notify;

use super::{Change, Plan, Refusal, Requests, credential, lock, read_place};

/// How often Lidarr is looked at while requests wait for it: one look for all of them, not
/// in the turn for changes.
const LOOK_EVERY: Duration = Duration::from_secs(15);

/// Why a request waits.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Why {
    /// Lidarr still had artists to read in: until it has none.
    ReadingIn,
    /// Lidarr could not be asked whether the request has to wait: until it answers again. The
    /// request then asks once more in its turn.
    NotAnswered,
}

/// Whether the request has to wait. Asked in its turn for changes, just before its first
/// write. `asked`: the artists an import at work has asked for and not yet seen Lidarr through.
pub(super) fn must_wait(change: &Change, plan: &Plan, lidarr: &Lidarr, asked: &HashSet<String>) -> Result<bool, String> {
    match change {
        Change::Request { .. } => {
            let Some(wanted) = plan.offers.first().map(|view| Offer::from(view.clone())) else { return Ok(false) };
            // Lidarr reads nothing in for these: each is put there by itself.
            if wanted.artist_id == VARIOUS {
                return Ok(false);
            }
            let artists = lidarr.artist_numbers()?;
            let Some(&artist) = artists.get(&wanted.artist_id) else { return any_left(lidarr, artists) };
            if (wanted.kind() != "Album" || wanted.soundtrack) && changes_profile(lidarr, artist, &wanted)? {
                return any_left(lidarr, artists);
            }
            if !lidarr.listed(artist)?.iter().any(|known| known.album == wanted.album) {
                return any_left(lidarr, artists);
            }
            being_read_in(lidarr, artist, &wanted.artist_id, asked)
        }
        Change::AddArtist { artist } => {
            let artists = lidarr.artist_numbers()?;
            Ok(!artists.contains_key(artist.as_str()) && any_left(lidarr, artists)?)
        }
        Change::ListSingles { artist, .. } => {
            let Some(wanted) = plan.offers.first().map(|view| Offer::from(view.clone())) else { return Ok(false) };
            Ok(changes_profile(lidarr, artist.id.into(), &wanted)? && any_left(lidarr, lidarr.artist_numbers()?)?)
        }
        Change::Want { artist, .. } => being_read_in(lidarr, artist.id.into(), artist.artist.as_str(), asked),
        // Given to Lidarr in one call, which is waited for no further.
        Change::AddWanting { .. } | Change::Cancel { .. } | Change::Batch { .. } => Ok(false),
    }
}

/// Whether Lidarr has anything queued or under way for any of its artists, the searches that
/// follow the reading in among it, as the import itself judges it.
fn any_left(lidarr: &Lidarr, artists: HashMap<String, i64>) -> Result<bool, String> {
    Ok(!lidarr.busy_with(&artists.into_values().collect())?.is_empty())
}

/// An artist another account's import has just added: Lidarr ends by marking everything of
/// theirs unwanted but what that import named.
fn being_read_in(lidarr: &Lidarr, artist: i64, id: &str, asked: &HashSet<String>) -> Result<bool, String> {
    Ok(asked.contains(id) && lidarr.busy_with(&HashSet::from([artist]))?.contains(&artist))
}

/// Whether this release can only be asked for once the artist is on another profile, and so
/// read in again. Core decides that itself; it is stopped where it would write the way back
/// down, which is before anything is changed.
fn changes_profile(lidarr: &Lidarr, artist: i64, wanted: &Offer) -> Result<bool, String> {
    #[derive(Default)]
    struct Asked(std::cell::Cell<bool>);
    impl lidarr::WayBack for Asked {
        fn turn(&self) -> Box<dyn lidarr::Turn + '_> {
            Box::new(())
        }
        fn keep(&self, _: &str, _: i64, _: &str) -> Result<bool, String> {
            self.0.set(true);
            Err(String::new())
        }
        fn put_back(&self, _: &str, _: i64, _: &str) {}
    }
    let asked = Asked::default();
    match lidarr.start_listing_singles_kept(artist, wanted, &asked) {
        Err(_) if asked.0.get() => Ok(true),
        Err(reason) => Err(reason),
        Ok(_) => Ok(false),
    }
}

/// Looks at Lidarr for as long as requests wait for it. `held` says that one began to.
pub(super) async fn watch(service: Weak<Requests>, held: Arc<Notify>) {
    loop {
        held.notified().await;
        loop {
            tokio::time::sleep(LOOK_EVERY).await;
            let Some(state) = service.upgrade() else { return };
            if lock(&state.rooms).held.is_empty() {
                break;
            }
            match state.imports_left().await {
                // Not answered: they all wait on.
                None => continue,
                Some(true) => lock(&state.rooms).held.retain(|_, why| *why == Why::ReadingIn),
                Some(false) => lock(&state.rooms).held.clear(),
            }
            state.wake.notify_one();
        }
    }
}

impl Requests {
    /// Whether an import at work may still have artists with Lidarr. None: Lidarr can't be
    /// asked.
    async fn imports_left(&self) -> Option<bool> {
        let Some(endpoint) = self.endpoint.clone() else { return Some(false) };
        let lookup = endpoint.clone();
        let (imports, asking) = {
            let held = lock(&self.rooms);
            let imports: Vec<i64> = held.jobs.iter().filter(|(_, job)| job.batch).map(|(row, _)| *row).collect();
            (imports, held.import_asking())
        };
        if imports.is_empty() {
            return Some(false);
        }
        let key = self.accounts.desk.ask(move |keeper| {
            if !asking && super::asked_for(keeper, &imports)?.is_empty() {
                return Ok(None);
            }
            credential(keeper, &lookup)
        }).await;
        let key = match key {
            Ok(Ok::<_, Refusal>(Some(key))) => key,
            Ok(Ok(None)) => return Some(false),
            _ => return None,
        };
        // Nobody's in particular: account 0, as at the start.
        let until = tokio::time::Instant::now() + LOOK_EVERY;
        let Ok((place, _)) = read_place(&self.rooms, 0, until, &mut None).await else { return None };
        let runtime = Handle::current();
        tokio::task::spawn_blocking(move || {
            let _place = place;
            let lidarr = endpoint.lidarr(runtime, key.key.expose(), None);
            lidarr.artist_numbers().and_then(|artists| any_left(&lidarr, artists)).ok()
        }).await.ok()?
    }
}
