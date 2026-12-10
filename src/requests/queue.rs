//! Single-writer server queue reader and take-off runner for the Requests page.
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::thread::JoinHandle;
use nexus_core::nexus::requests::{APP_UNAVAILABLE, JobId, QueueProjection, QueueState, QueuedItem, Refusal, RequestError, project_queue};
use super::Context;

#[derive(Default)]
struct Cache { scope: Option<Context>, items: Vec<QueuedItem>, error: Option<String> }
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum QueueNotice { AlreadyBeingAdded, Error(RequestError) }
#[derive(Default)]
struct State { cache: Cache, desired: Option<Context>, read_wanted: bool, cancels: VecDeque<(Context, JobId)>, stop: bool }
pub(crate) struct QueueWorker { shared: Arc<(Mutex<State>, Condvar)>, thread: Option<JoinHandle<()>> }

pub(crate) fn same_scope(a: Option<Context>, b: Option<Context>) -> bool {
    match (a, b) { (Some(x), Some(y)) => x.same_session(y), (None, None) => true, _ => false }
}
pub(crate) fn current_scope() -> Option<Context> { super::current().and_then(|c| c.server().map(|(x, _, _)| x)) }
fn live_sig(items: &[QueuedItem]) -> Vec<(JobId, QueueState)> {
    items.iter().filter(|i| !matches!(i.state, QueueState::Failed { .. })).map(|i| (i.job, i.state)).collect()
}
fn reset_cache(st: &mut State) -> Option<Context> {
    (st.cache.scope, st.cache.error) = (st.desired, None);
    st.cache.items.clear();
    st.cancels.retain(|(ctx, _)| same_scope(st.desired, Some(*ctx)));
    if st.desired.is_none() { st.read_wanted = false; }
    st.desired
}
fn apply_read(lock: &Mutex<State>, ctx: Context, res: Result<Vec<QueuedItem>, String>, check: Option<JobId>) -> (Option<Context>, bool, bool, Option<QueueNotice>) {
    let mut st = lock.lock().unwrap();
    if !same_scope(st.desired, Some(ctx)) { return (reset_cache(&mut st), false, false, None); }
    match res {
        Ok(items) => {
            let notice = check.and_then(|job| items.iter().any(|i| i.job == job && matches!(i.state, QueueState::Working | QueueState::BatchWorking { .. })).then_some(QueueNotice::AlreadyBeingAdded));
            let changed = live_sig(&st.cache.items) != live_sig(&items);
            let recovered = st.cache.error.take().is_some();
            st.cache.items = items;
            (Some(ctx), changed, recovered, notice)
        }
        Err(err) => { st.cache.error = Some(err); (Some(ctx), false, false, None) }
    }
}

impl QueueWorker {
    pub(crate) fn new(
        reader: Arc<dyn Fn(Context) -> Result<Vec<QueuedItem>, String> + Send + Sync>,
        canceller: Arc<dyn Fn(Context, JobId) -> Result<(), RequestError> + Send + Sync>,
        notify: Arc<dyn Fn(Option<Context>, bool, bool, Option<QueueNotice>) + Send + Sync>,
    ) -> Self {
        let shared = Arc::new((Mutex::new(State::default()), Condvar::new()));
        let w = shared.clone();
        let thread = std::thread::Builder::new().name("requests-queue".into()).spawn(move || loop {
            let task = {
                let mut st = w.0.lock().unwrap();
                loop {
                    if st.stop { return; }
                    if !same_scope(st.desired, st.cache.scope) { break Err(reset_cache(&mut st)); }
                    if let Some((ctx, job)) = st.cancels.pop_front() {
                        if same_scope(st.desired, Some(ctx)) { break Ok((ctx, Some(job))); }
                        continue;
                    }
                    if st.read_wanted && let Some(ctx) = st.desired { st.read_wanted = false; break Ok((ctx, None)); }
                    st = w.1.wait(st).unwrap();
                }
            };
            let out = match task {
                Err(desired) => (desired, false, false, None),
                Ok((ctx, None)) => apply_read(&w.0, ctx, reader(ctx), None),
                Ok((ctx, Some(job))) => match canceller(ctx, job) {
                    Ok(()) => apply_read(&w.0, ctx, reader(ctx), None),
                    Err(RequestError::Refused(Refusal::NoLongerListed)) => apply_read(&w.0, ctx, reader(ctx), Some(job)),
                    Err(reason) => {
                        let mut st = w.0.lock().unwrap();
                        if !same_scope(st.desired, Some(ctx)) { (reset_cache(&mut st), false, false, None) }
                        else { (Some(ctx), false, false, Some(QueueNotice::Error(reason))) }
                    }
                },
            };
            notify(out.0, out.1, out.2, out.3);
        }).expect("requests-queue worker");
        Self { shared, thread: Some(thread) }
    }
    pub(crate) fn set_scope(&self, scope: Option<Context>, wake: bool) {
        let mut st = self.shared.0.lock().unwrap();
        let changed = !same_scope(st.desired, scope);
        st.desired = scope;
        if scope.is_none() { st.read_wanted = false; st.cancels.clear(); } else if wake { st.read_wanted = true; }
        if changed || wake { self.shared.1.notify_one(); }
    }
    pub(crate) fn wake(&self) {
        let mut st = self.shared.0.lock().unwrap();
        if st.desired.is_some() { st.read_wanted = true; self.shared.1.notify_one(); }
    }
    pub(crate) fn cancel(&self, scope: Context, job: JobId) {
        let mut st = self.shared.0.lock().unwrap();
        if same_scope(st.desired, Some(scope)) { st.cancels.push_back((scope, job)); self.shared.1.notify_one(); }
    }
    pub(crate) fn snapshot(&self, scope: Option<Context>) -> (QueueProjection, Option<String>) {
        let st = self.shared.0.lock().unwrap();
        if scope.is_none() || !same_scope(st.cache.scope, scope) { return (QueueProjection::default(), None); }
        (project_queue(&st.cache.items), st.cache.error.clone())
    }
    pub(crate) fn has_live(&self, scope: Option<Context>) -> bool {
        let st = self.shared.0.lock().unwrap();
        scope.is_some() && same_scope(st.cache.scope, scope) && st.cache.items.iter().any(|i| !matches!(i.state, QueueState::Failed { .. }))
    }
}
impl Drop for QueueWorker {
    fn drop(&mut self) {
        { self.shared.0.lock().unwrap().stop = true; self.shared.1.notify_one(); }
        if let Some(h) = self.thread.take() { let _ = h.join(); }
    }
}
pub(crate) fn should_poll(visible: bool, has_scope: bool, has_live: bool, local_busy: bool, batch_running: bool, on_requests: bool, ticks: u32) -> bool {
    visible && has_scope && (has_live || local_busy || batch_running) && ticks > 0 && ticks.is_multiple_of(if on_requests { 12 } else { 40 })
}
pub(crate) static WORKER: LazyLock<QueueWorker> = LazyLock::new(|| QueueWorker::new(
    Arc::new(|ctx| super::backend(ctx).queue().map_err(|r| if r.temporarily_unreachable() { APP_UNAVAILABLE.into() } else { r.to_string() })),
    Arc::new(|ctx, job| super::backend(ctx).cancel_queued(job)),
    Arc::new(|scope, live_changed, recovered, notice| crate::controller::post(move |ctl| ctl.queue_changed(scope, live_changed, recovered, notice))),
));

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::nexus::account::{AccountId, SessionId};
    use nexus_core::nexus::proto::BackendId;
    use nexus_core::nexus::requests::{MusicBrainzId, QueuedKind};
    use std::num::NonZeroU64;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn ctx(account: u64) -> Context {
        Context {
            backend: BackendId::from_bytes([1; 16]),
            generation: 1,
            account: AccountId::new(account).unwrap(),
            session: SessionId::new(account).unwrap(),
            restore: 0,
            life: 1,
            offline: false,
            verified: true,
            checking: false,
        }
    }

    fn row(n: u64, title: &str, state: QueueState) -> QueuedItem {
        QueuedItem {
            job: JobId(NonZeroU64::new(n).unwrap()),
            kind: QueuedKind::Album,
            release: Some(MusicBrainzId::new(&format!("5e1f0000-0000-4000-8000-{n:012}")).unwrap()),
            artist_id: None,
            title: title.into(),
            artist: "Quillon Vane".into(),
            cover: String::new(),
            state,
        }
    }

    fn job(n: u64) -> JobId { JobId(NonZeroU64::new(n).unwrap()) }

    fn noop_cancel() -> Arc<dyn Fn(Context, JobId) -> Result<(), RequestError> + Send + Sync> { Arc::new(|_, _| Ok(())) }

    #[test]
    fn answers_applied_strictly_in_order_asked_when_first_is_slow() {
        let a = ctx(1);
        let calls = Arc::new(AtomicUsize::new(0));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let overlap = Arc::new(AtomicUsize::new(0));
        let (first_tx, first_rx) = mpsc::channel();
        let (rel_tx, rel_rx) = mpsc::channel();
        let rel_rx = Arc::new(Mutex::new(rel_rx));
        let observed = Arc::new(Mutex::new(Vec::<String>::new()));

        let worker = QueueWorker::new(
            {
                let (calls, in_flight, overlap, rel_rx) = (calls.clone(), in_flight.clone(), overlap.clone(), rel_rx.clone());
                Arc::new(move |_| {
                    if in_flight.fetch_add(1, Ordering::SeqCst) > 0 { overlap.fetch_add(1, Ordering::SeqCst); }
                    let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                    if n == 1 {
                        let _ = first_tx.send(());
                        let _ = rel_rx.lock().unwrap().recv_timeout(Duration::from_secs(2));
                    }
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                    Ok(vec![row(n as u64, if n == 1 { "First" } else { "Second" }, QueueState::Queued)])
                })
            },
            noop_cancel(),
            {
                let (observed, calls) = (observed.clone(), calls.clone());
                Arc::new(move |scope, live_changed, _, _| {
                    if scope.is_some() && live_changed { observed.lock().unwrap().push(format!("call-{}", calls.load(Ordering::SeqCst))); }
                })
            },
        );
        worker.set_scope(Some(a), true);
        first_rx.recv_timeout(Duration::from_secs(2)).expect("first read entered");
        worker.wake();
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(calls.load(Ordering::SeqCst), 1, "second read must wait for slow first read");
        rel_tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while worker.snapshot(Some(a)).0.in_progress.first().map(|r| r.title.as_str()) != Some("Second") {
            assert!(Instant::now() < deadline, "second answer never applied");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(overlap.load(Ordering::SeqCst), 0);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(*observed.lock().unwrap(), vec!["call-1", "call-2"]);
    }

    #[test]
    fn failed_read_shows_error_beside_kept_rows_recovers_and_polls_at_cadence_only() {
        let a = ctx(1);
        let calls = Arc::new(AtomicUsize::new(0));
        let (done_tx, done_rx) = mpsc::channel();
        let worker = QueueWorker::new(
            {
                let calls = calls.clone();
                Arc::new(move |_| match calls.fetch_add(1, Ordering::SeqCst) {
                    0 => Ok(vec![row(1, "Glass Orchard", QueueState::Working)]),
                    1 => Err(APP_UNAVAILABLE.into()),
                    _ => Ok(vec![row(1, "Glass Orchard", QueueState::Working)]),
                })
            },
            noop_cancel(),
            Arc::new(move |scope, _, _, _| { if scope.is_some() { let _ = done_tx.send(()); } }),
        );
        worker.set_scope(Some(a), true);
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap(); // clear
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap(); // good read 1
        assert_eq!(worker.snapshot(Some(a)).1, None);

        worker.wake();
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap(); // failed read 2
        let (p1, e1) = worker.snapshot(Some(a));
        assert_eq!(p1.in_progress.len(), 1);
        assert_eq!(e1.as_deref(), Some(APP_UNAVAILABLE));

        let mut scheduled = 0;
        for tick in 1..=240 {
            if should_poll(true, true, worker.has_live(Some(a)), false, false, true, tick) {
                scheduled += 1;
                worker.wake();
                done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            }
        }
        assert_eq!(scheduled, 20, "1 minute on Requests at 3 s cadence = exactly 20 reads");
        assert_eq!(calls.load(Ordering::SeqCst), 22);
        let (p2, e2) = worker.snapshot(Some(a));
        assert_eq!(p2.in_progress.len(), 1);
        assert_eq!(e2, None, "error cleared on subsequent good read");
    }

    #[test]
    fn scope_change_while_read_is_out_discards_reply_delivers_nothing_and_empties_cache() {
        let (a, b) = (ctx(1), ctx(2));
        let (entered_tx, entered_rx) = mpsc::channel();
        let (rel_tx, rel_rx) = mpsc::channel();
        let rel_rx = Arc::new(Mutex::new(rel_rx));
        let delivered = Arc::new(Mutex::new(Vec::<Option<Context>>::new()));

        let worker = QueueWorker::new(
            {
                let rel_rx = rel_rx.clone();
                Arc::new(move |scope| {
                    if scope.same_session(a) {
                        let _ = entered_tx.send(());
                        let _ = rel_rx.lock().unwrap().recv_timeout(Duration::from_secs(2));
                        return Ok(vec![row(1, "Account A Album", QueueState::Working)]);
                    }
                    Ok(Vec::new())
                })
            },
            noop_cancel(),
            {
                let delivered = delivered.clone();
                Arc::new(move |scope, _, _, _| delivered.lock().unwrap().push(scope))
            },
        );
        worker.set_scope(Some(a), true);
        entered_rx.recv_timeout(Duration::from_secs(2)).expect("A read started");
        delivered.lock().unwrap().clear();
        worker.set_scope(Some(b), false);
        rel_tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(80));
        assert!(worker.snapshot(Some(a)).0.in_progress.is_empty());
        assert!(worker.snapshot(Some(b)).0.in_progress.is_empty());
        assert!(!worker.has_live(Some(a)) && !worker.has_live(Some(b)));
        assert!(delivered.lock().unwrap().iter().all(|s| !same_scope(*s, Some(a))));
    }

    #[test]
    fn idle_and_hidden_make_zero_reads_over_five_minutes_of_ticks() {
        let mut idle_reads = 0;
        let mut hidden_reads = 0;
        for tick in 1..=1_200 {
            if should_poll(true, true, false, false, false, true, tick)
                || should_poll(true, true, false, false, false, false, tick)
            { idle_reads += 1; }
            if should_poll(false, true, true, true, true, true, tick)
                || should_poll(false, true, true, true, true, false, tick)
            { hidden_reads += 1; }
        }
        assert_eq!(idle_reads, 0);
        assert_eq!(hidden_reads, 0);
    }

    #[test]
    fn local_task_in_flight_with_empty_queue_reads_at_cadence_until_it_ends() {
        let pool = crate::pool::Pool::new("test-busy", 2, false);
        assert!(!pool.busy());
        let (started_tx, started_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        pool.spawn(move || { let _ = started_tx.send(()); let _ = done_rx.recv_timeout(Duration::from_secs(2)); });
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(pool.busy());
        assert_eq!((1..=240).filter(|&t| should_poll(true, true, false, pool.busy(), false, true, t)).count(), 20);
        assert_eq!((1..=240).filter(|&t| should_poll(true, true, false, pool.busy(), false, false, t)).count(), 6);
        done_tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while pool.busy() { assert!(Instant::now() < deadline); std::thread::sleep(Duration::from_millis(5)); }
        assert_eq!((1..=1_200).filter(|&t| should_poll(true, true, false, pool.busy(), false, true, t)).count(), 0);
    }

    #[test]
    fn take_off_handles_cancelled_working_race_and_already_gone_silently() {
        let a = ctx(1);
        let state = Arc::new(Mutex::new(vec![row(1, "Glass Orchard", QueueState::Queued)]));
        let cancel_res = Arc::new(Mutex::new(Ok::<(), RequestError>(())));
        let (tx, rx) = mpsc::channel();
        let worker = QueueWorker::new(
            { let state = state.clone(); Arc::new(move |_| Ok(state.lock().unwrap().clone())) },
            { let cancel_res = cancel_res.clone(); Arc::new(move |_, _| cancel_res.lock().unwrap().clone()) },
            Arc::new(move |_, _, _, notice| { let _ = tx.send(notice); }),
        );
        worker.set_scope(Some(a), false);
        rx.recv_timeout(Duration::from_secs(2)).unwrap(); // clear

        // 1. Clean cancellation -> silent, row gone.
        state.lock().unwrap().clear();
        worker.cancel(a, job(1));
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), None);
        assert!(worker.snapshot(Some(a)).0.in_progress.is_empty());

        // 2. NoLongerListed + refreshed answer shows job Working -> AlreadyBeingAdded.
        *cancel_res.lock().unwrap() = Err(RequestError::Refused(Refusal::NoLongerListed));
        *state.lock().unwrap() = vec![row(2, "Paper Tides", QueueState::Working)];
        worker.cancel(a, job(2));
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), Some(QueueNotice::AlreadyBeingAdded));

        // 3. NoLongerListed + refreshed answer shows job gone -> silent (None).
        state.lock().unwrap().clear();
        worker.cancel(a, job(2));
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), None);
    }

    #[test]
    fn take_off_completes_at_once_while_both_requests_pool_workers_are_held() {
        let pool = crate::pool::Pool::new("held-req-pool", 2, false);
        let (s1, r1) = mpsc::channel();
        let (s2, r2) = mpsc::channel();
        let (rel1, w1) = mpsc::channel();
        let (rel2, w2) = mpsc::channel();
        pool.spawn(move || { let _ = s1.send(()); let _ = w1.recv_timeout(Duration::from_secs(5)); });
        pool.spawn(move || { let _ = s2.send(()); let _ = w2.recv_timeout(Duration::from_secs(5)); });
        r1.recv_timeout(Duration::from_secs(2)).unwrap();
        r2.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(pool.busy());

        let a = ctx(1);
        let cancelled = Arc::new(AtomicUsize::new(0));
        let (done_tx, done_rx) = mpsc::channel();
        let worker = QueueWorker::new(
            Arc::new(|_| Ok(Vec::new())),
            {
                let cancelled = cancelled.clone();
                Arc::new(move |_, _| { cancelled.fetch_add(1, Ordering::SeqCst); Ok(()) })
            },
            Arc::new(move |_, _, _, notice| { let _ = done_tx.send(notice); }),
        );
        worker.set_scope(Some(a), false);
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap(); // clear
        let t0 = Instant::now();
        worker.cancel(a, job(7));
        assert_eq!(done_rx.recv_timeout(Duration::from_millis(500)).unwrap(), None);
        assert!(t0.elapsed() < Duration::from_millis(500), "take-off must not wait for held requests_pool");
        assert_eq!(cancelled.load(Ordering::SeqCst), 1);
        let _ = rel1.send(());
        let _ = rel2.send(());
    }

    #[test]
    fn take_off_whose_scope_changed_before_worker_reaches_it_sends_nothing() {
        let (a, b) = (ctx(1), ctx(2));
        let (entered_tx, entered_rx) = mpsc::channel();
        let (rel_tx, rel_rx) = mpsc::channel();
        let rel_rx = Arc::new(Mutex::new(rel_rx));
        let cancel_calls = Arc::new(AtomicUsize::new(0));
        let worker = QueueWorker::new(
            {
                let rel_rx = rel_rx.clone();
                Arc::new(move |scope| {
                    if scope.same_session(a) {
                        let _ = entered_tx.send(());
                        let _ = rel_rx.lock().unwrap().recv_timeout(Duration::from_secs(2));
                    }
                    Ok(Vec::new())
                })
            },
            {
                let cancel_calls = cancel_calls.clone();
                Arc::new(move |_, _| { cancel_calls.fetch_add(1, Ordering::SeqCst); Ok(()) })
            },
            Arc::new(|_, _, _, _| {}),
        );
        worker.set_scope(Some(a), true);
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        // Queue a cancel for A while worker is busy in read(A), then switch scope to B before worker reaches it.
        worker.cancel(a, job(9));
        worker.set_scope(Some(b), false);
        rel_tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(cancel_calls.load(Ordering::SeqCst), 0, "stale-scope cancel must never be sent");
    }

    #[test]
    fn take_off_whose_cancel_fails_delivers_error_and_leaves_row() {
        let a = ctx(1);
        let (tx, rx) = mpsc::channel();
        let worker = QueueWorker::new(
            Arc::new(move |_| Ok(vec![row(3, "Cinder Pier", QueueState::Queued)])),
            Arc::new(|_, _| Err(RequestError::Refused(Refusal::LidarrUnavailable))),
            Arc::new(move |_, _, _, notice| { let _ = tx.send(notice); }),
        );
        worker.set_scope(Some(a), true);
        rx.recv_timeout(Duration::from_secs(2)).unwrap(); // clear
        rx.recv_timeout(Duration::from_secs(2)).unwrap(); // initial read
        worker.cancel(a, job(3));
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            Some(QueueNotice::Error(RequestError::Refused(Refusal::LidarrUnavailable))),
        );
        let (proj, _) = worker.snapshot(Some(a));
        assert_eq!(proj.in_progress.len(), 1);
        assert_eq!(proj.in_progress[0].title, "Cinder Pier");
    }

    #[test]
    fn take_off_waits_for_slow_follow_up_read_before_deciding_words() {
        let a = ctx(1);
        let (read_entered_tx, read_entered_rx) = mpsc::channel();
        let (rel_tx, rel_rx) = mpsc::channel();
        let rel_rx = Arc::new(Mutex::new(rel_rx));
        let (notice_tx, notice_rx) = mpsc::channel();
        let worker = QueueWorker::new(
            {
                let rel_rx = rel_rx.clone();
                Arc::new(move |_| {
                    let _ = read_entered_tx.send(());
                    let _ = rel_rx.lock().unwrap().recv_timeout(Duration::from_secs(2));
                    Ok(vec![row(4, "Tide Bell", QueueState::Working)])
                })
            },
            Arc::new(|_, _| Err(RequestError::Refused(Refusal::NoLongerListed))),
            Arc::new(move |_, _, _, notice| { let _ = notice_tx.send(notice); }),
        );
        worker.set_scope(Some(a), false);
        notice_rx.recv_timeout(Duration::from_secs(2)).unwrap(); // clear
        worker.cancel(a, job(4));
        read_entered_rx.recv_timeout(Duration::from_secs(2)).expect("follow-up read started");
        // While the follow-up read is still slow/in flight, NO words may be delivered yet!
        assert!(notice_rx.recv_timeout(Duration::from_millis(60)).is_err(), "must not deliver words before follow-up read lands");
        rel_tx.send(()).unwrap();
        assert_eq!(notice_rx.recv_timeout(Duration::from_secs(2)).unwrap(), Some(QueueNotice::AlreadyBeingAdded));
    }
}
