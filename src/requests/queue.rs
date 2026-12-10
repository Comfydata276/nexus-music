//! Account request queue cache and poll worker (C75 step 2b).
//! One writer (`apply_answer`) applies `Call::Queue` replies in request order.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};

use nexus_core::nexus::requests::{CardRequestState, JobId, QueueProjection, QueueState, QueuedItem, project_queue};

use super::{Connection, Context, calls};

#[derive(Default)]
struct QueueCache { session: Option<Context>, items: Vec<QueuedItem>, seen_live: HashSet<JobId>, next_seq: u64, applied_seq: u64 }

static CACHE: LazyLock<Mutex<QueueCache>> = LazyLock::new(Default::default);

impl QueueCache {
    fn reset_for(&mut self, context: Context) {
        if !self.session.is_some_and(|s| s.same_session(context)) {
            *self = Self { session: Some(context), ..Default::default() };
        }
    }

    fn take_ticket(&mut self, context: Context) -> u64 {
        self.reset_for(context);
        self.next_seq = self.next_seq.wrapping_add(1).max(1);
        self.next_seq
    }

    fn apply_answer(&mut self, context: Context, seq: u64, just_begun: Option<JobId>, items: Vec<QueuedItem>) -> Option<(QueueProjection, bool)> {
        self.reset_for(context);
        if seq < self.applied_seq { return None; }
        self.applied_seq = seq;
        if let Some(job) = just_begun { self.seen_live.insert(job); }
        let projection = project_queue(&items, &self.seen_live);
        let live_now: HashSet<JobId> = items.iter().filter(|i| !matches!(i.state, QueueState::Failed { .. })).map(|i| i.job).collect();
        let failed_now: HashSet<JobId> = items.iter().filter(|i| matches!(i.state, QueueState::Failed { .. })).map(|i| i.job).collect();
        let left_live = self.seen_live.iter().any(|j| !live_now.contains(j) && !failed_now.contains(j));
        self.seen_live = live_now;
        self.items = items;
        Some((projection, left_live))
    }
}

pub(crate) fn clear() { if let Ok(mut cache) = CACHE.lock() { *cache = QueueCache::default(); } }

pub(crate) fn projection() -> QueueProjection {
    let Some(session) = calls::current() else { return project_queue(&[], &HashSet::new()) };
    CACHE.lock().ok()
        .filter(|c| c.session.is_some_and(|s| s.same_session(session)))
        .map_or_else(|| project_queue(&[], &HashSet::new()), |c| project_queue(&c.items, &HashSet::new()))
}

pub(crate) fn has_live() -> bool { !projection().in_progress.is_empty() }

pub(crate) fn card_state(release: &str) -> Option<CardRequestState> {
    projection().card_states.iter().find(|(id, _)| id.as_str() == release).map(|(_, &s)| s)
}

pub(crate) fn artist_state(artist_id: &str) -> Option<CardRequestState> {
    projection().artist_states.iter().find(|(id, _)| id.as_str() == artist_id).map(|(_, &s)| s)
}

pub(crate) fn poll_now(connection: &Connection, just_begun: Option<JobId>) {
    let Some((context, client, _)) = connection.server() else { return };
    let Ok(seq) = CACHE.lock().map(|mut c| c.take_ticket(context)) else { return };
    let Ok(items) = client.queue() else { return };
    if !calls::active(context) { return; }
    let Some((proj, left_live)) = CACHE.lock().ok().and_then(|mut c| c.apply_answer(context, seq, just_begun, items)) else { return };
    if left_live && let Ok(history) = client.asked_history() {
        for row in history { connection.offers().mark(row.release.as_str(), true); }
    }
    let toasts = proj.failure_toasts;
    crate::controller::post(move |ctl| ctl.queue_changed(toasts, left_live));
}

pub(crate) fn poll_async(force: bool) {
    let Some(connection) = super::current() else { return };
    let Some((context, ..)) = connection.server() else { return };
    if !force && CACHE.lock().ok().is_some_and(|c| c.session.is_some_and(|s| s.same_session(context)) && c.next_seq > c.applied_seq) { return; }
    std::thread::spawn(move || poll_now(&connection, None));
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::nexus::{account::{AccountId, SessionId}, proto::BackendId, requests::{MusicBrainzId, QueuedKind, Refusal}};
    use std::num::NonZeroU64;
    use std::sync::{Arc, Barrier};

    fn ctx(session: u64) -> Context {
        Context {
            generation: 1, backend: BackendId::from_bytes([2; 16]), account: AccountId::new(1).unwrap(),
            session: SessionId::new(session).unwrap(), restore: 0, life: 1, offline: false, verified: true, checking: false,
        }
    }

    fn album_item(n: u64, state: QueueState) -> QueuedItem {
        QueuedItem {
            job: JobId(NonZeroU64::new(n).unwrap()),
            kind: QueuedKind::Album,
            release: Some(MusicBrainzId::new(&format!("5e1f0000-0000-4000-8000-{n:012}")).unwrap()),
            artist_id: None,
            title: format!("Album {n}"),
            artist: "Quillon Vane".into(),
            cover: String::new(),
            state,
        }
    }

    #[test]
    fn press_ticket_never_writes_cache_and_slow_answer_after_fast_answer_is_dropped() {
        let mut cache = QueueCache::default();
        let c = ctx(1);
        // Taking a ticket for a press NEVER writes any items into the cache (C1).
        let slow = cache.take_ticket(c);
        assert!(cache.items.is_empty(), "press/ticket must never write cache");
        let fast = cache.take_ticket(c);
        assert!(fast > slow);
        assert!(cache.items.is_empty());

        // Fast answer (seq=2) returns FIRST with [job 1, job 2].
        let newer = vec![album_item(1, QueueState::Working), album_item(2, QueueState::Queued)];
        let applied_fast = cache.apply_answer(c, fast, Some(JobId(NonZeroU64::new(2).unwrap())), newer);
        assert!(applied_fast.is_some());
        assert_eq!(cache.items.len(), 2);

        // Slow answer (seq=1) returns LATE with stale [job 1] -> MUST be dropped!
        let stale = vec![album_item(1, QueueState::Working)];
        assert!(cache.apply_answer(c, slow, None, stale).is_none());
        assert_eq!(cache.items.len(), 2, "stale slow reply must not overwrite newer answer");

        // Next poll sees job 1 gone (settled -> left_live=true) and job 2 failed (toasts ONCE!).
        let seq3 = cache.take_ticket(c);
        let (proj3, left_live) = cache.apply_answer(c, seq3, None, vec![album_item(2, QueueState::Failed { reason: Refusal::NotDealtWith })]).unwrap();
        assert!(left_live, "job 1 left live rows -> must trigger C5 AskedHistory read");
        assert_eq!(proj3.failure_toasts.len(), 1, "job 2 was seen live -> toasts once");

        // Next poll sees same failed job 2 -> MUST NOT toast a second time!
        let seq4 = cache.take_ticket(c);
        let (proj4, left_live4) = cache.apply_answer(c, seq4, None, vec![album_item(2, QueueState::Failed { reason: Refusal::NotDealtWith })]).unwrap();
        assert!(!left_live4);
        assert!(proj4.failure_toasts.is_empty(), "failed job must not toast twice");
    }

    #[test]
    fn three_singles_pressed_together_all_reach_begin_concurrently_on_requests_pool() {
        let pool = crate::pool::Pool::new("requests-oracle", crate::requests::REQUESTS_POOL_WORKERS, false);
        let barrier = Arc::new(Barrier::new(3));
        let entered = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (tx, rx) = std::sync::mpsc::channel();
        for _ in 0..3 {
            let b = barrier.clone();
            let e = entered.clone();
            let tx = tx.clone();
            pool.spawn(move || {
                e.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                // All 3 threads MUST reach this barrier simultaneously; a 2-thread pool deadlocks!
                b.wait();
                tx.send(()).unwrap();
            });
        }
        for _ in 0..3 {
            rx.recv_timeout(std::time::Duration::from_secs(2)).expect("all 3 singles must reach Begin concurrently");
        }
        assert_eq!(entered.load(std::sync::atomic::Ordering::SeqCst), 3);
    }
}
