//! How soon Lidarr is looked at again. Once a minute, as ever, unless it is away and someone
//! is waiting for it: then sooner, a little less soon each time, and never sooner than five
//! seconds after the last look ended, or a request found it away.

use std::sync::{Arc, Weak};
use std::time::Duration;

use rusqlite::params;
use tokio::sync::Notify;
use tokio::time::Instant;

use super::{FINISHED, PARKED, Refusal, Requests, lock, sql, sql_error};

const HEALTH_INTERVAL: Duration = Duration::from_secs(60);
/// After each look that found Lidarr away while something waited in line. The last holds
/// for as long as both last: four small reads a minute. Whoever begins to wait starts it
/// again at the first, so up to twelve a minute while requests keep coming.
const SOONER: [Duration; 3] = [Duration::from_secs(5), Duration::from_secs(10), Duration::from_secs(15)];
/// A request Lidarr failed this many times although it looked well is waited with as ever. A
/// request may be put back in line three times before it fails for good, and those tries must
/// go on covering the minutes they always did: a Lidarr that is starting up can answer a look
/// and nothing else.
const PATIENT_FROM: i64 = 2;

#[derive(Default)]
struct Pace {
    looks: usize,
}

impl Pace {
    fn wait(&self, waiting: bool) -> Duration {
        if waiting { SOONER[self.looks.min(SOONER.len() - 1)] } else { HEALTH_INTERVAL }
    }

    fn looked(&mut self, waiting: bool) {
        self.looks = if waiting { self.looks + 1 } else { 0 };
    }

    /// Someone has just begun to wait.
    fn again(&mut self) {
        self.looks = 0;
    }
}

/// Looks at Lidarr for as long as the server runs. `look` says that a request was asked for,
/// answered or put back in line. The server is let go of through every wait.
pub(super) async fn watch(service: Weak<Requests>, look: Arc<Notify>) {
    let mut pace = Pace::default();
    let waits = || async { Some(service.upgrade()?.waits_for_lidarr().await) };
    loop {
        let mut looked = Instant::now();
        let Some(mut waiting) = waits().await else { return };
        loop {
            let due = looked + pace.wait(waiting);
            tokio::select! {
                () = tokio::time::sleep_until(due) => {
                    // As things are now: what waited may have been taken out of the line.
                    let Some(now) = waits().await else { return };
                    waiting = now;
                    if looked + pace.wait(waiting) <= Instant::now() {
                        break;
                    }
                }
                () = look.notified() => {
                    pace.again();
                    let Some(state) = service.upgrade() else { return };
                    looked = looked.max((*lock(&state.found_away)).unwrap_or(looked));
                    drop(state);
                    if !waiting {
                        let Some(now) = waits().await else { return };
                        waiting = now;
                    }
                }
            }
        }
        let Some(state) = service.upgrade() else { return };
        state.probe_health().await;
        pace.looked(waiting);
    }
}

impl Requests {
    /// Whether Lidarr was away at the last look and something is in line for it. An import
    /// waiting for its device's answers is not.
    pub(super) async fn waits_for_lidarr(&self) -> bool {
        if lock(&self.health).as_ref().is_none_or(|health| health.reachable) {
            return false;
        }
        let found = self.accounts.desk.ask(move |keeper| {
            let (waiting, returns): (i64, Option<i64>) = keeper.data().connection().query_row(
                "SELECT COUNT(*), MAX(json_extract(CAST(work AS TEXT), '$.returns')) FROM requests_jobs j
                 WHERE restore = ?1 AND stage < ?2 AND (stage <> ?3 OR NOT EXISTS (SELECT 1 FROM requests_lines
                    WHERE job = j.id AND json_extract(progress, '$.progress.state') = 'needs_resolution'
                      AND json_type(progress, '$.resolution') = 'null'))",
                params![sql(keeper.restore())?, FINISHED, PARKED], |row| Ok((row.get(0)?, row.get(1)?)),
            ).map_err(sql_error)?;
            Ok::<_, Refusal>(waiting > 0 && returns.unwrap_or(0) < PATIENT_FROM)
        }).await;
        matches!(found, Ok(Ok(true)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_come_sooner_only_while_someone_waits_and_never_closer_than_the_cap() {
        let seconds = |pace: &Pace, waiting| pace.wait(waiting).as_secs();
        let mut pace = Pace::default();
        let mut said = Vec::new();
        for _ in 0..6 {
            said.push(seconds(&pace, true));
            pace.looked(true);
        }
        assert_eq!(said, [5, 10, 15, 15, 15, 15]);
        // Another request: a look soon, then as before.
        pace.again();
        assert_eq!(seconds(&pace, true), 5);
        // Nobody waits: once a minute, however long Lidarr has been away.
        assert_eq!(seconds(&pace, false), 60);
        pace.looked(false);
        assert_eq!(seconds(&pace, true), 5);
    }
}
