//! Single-writer server queue reader for the Requests page.
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::thread::JoinHandle;
use nexus_core::nexus::requests::{APP_UNAVAILABLE, Change, QueuedKind, JobId, QueueProjection, QueueState, QueuedItem};
use super::{Context, wire::{Completed, RequestError, RequestId, TransportError}};

/// Local presses until Change returns. They carry no claim of server acceptance.
#[derive(Default)]
pub(crate) struct Submissions(Vec<(u64, Change, String)>);

impl Submissions {
    pub(crate) fn pending(&self, number: u64, change: &Change) -> bool {
        self.0.iter().any(|(n, c, _)| *n == number && c == change)
    }

    pub(crate) fn start(&mut self, number: u64, change: &Change, words: String) -> bool {
        if self.pending(number, change) { return false; }
        self.0.push((number, change.clone(), words));
        true
    }

    // One completion for both failure to allocate an ID and the server's reply.
    // Run the request on the worker and retire its row back on the window thread.
    pub(crate) fn send(
        number: u64, change: Change, id: Result<RequestId, TransportError>,
        begin: impl FnOnce(RequestId, Change) -> Result<Completed, RequestError>,
    ) -> impl FnOnce(&mut Self) -> Result<Completed, RequestError> {
        let result = id.map_err(RequestError::from).and_then(|id| begin(id, change.clone()));
        move |jobs| {
            jobs.finish(number, &change);
            result
        }
    }

    pub(crate) fn finish(&mut self, number: u64, change: &Change) {
        self.0.retain(|(n, c, _)| *n != number || c != change);
    }

    fn visible(&self, number: u64, queue: &[QueuedItem]) -> Vec<slint::SharedString> {
        self.0.iter().filter(|(n, change, _)| *n == number && !queue.iter().any(|item| {
            if matches!(item.state, QueueState::Failed { .. }) { return false; }
            match change {
                Change::Request { offer } => item.kind == QueuedKind::Album && item.release.as_ref() == Some(&offer.0),
                Change::AddArtist { artist } => item.kind == QueuedKind::Artist && item.artist_id.as_ref() == Some(artist),
                _ => false,
            }
        })).map(|(_, _, words)| words.as_str().into()).collect()
    }
}

#[derive(Default)]
struct Cache { scope: Option<Context>, items: Vec<QueuedItem>, error: Option<String> }
#[derive(Default)]
struct State { cache: Cache, desired: Option<Context>, read_wanted: bool, stop: bool }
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
    if st.desired.is_none() { st.read_wanted = false; }
    st.desired
}
fn apply_read(lock: &Mutex<State>, ctx: Context, res: Result<Vec<QueuedItem>, String>) -> (Option<Context>, bool, bool) {
    let mut st = lock.lock().unwrap();
    if !same_scope(st.desired, Some(ctx)) { return (reset_cache(&mut st), false, false); }
    match res {
        Ok(items) => {
            let changed = live_sig(&st.cache.items) != live_sig(&items);
            let recovered = st.cache.error.take().is_some();
            st.cache.items = items;
            (Some(ctx), changed, recovered)
        }
        Err(err) => { st.cache.error = Some(err); (Some(ctx), false, false) }
    }
}

impl QueueWorker {
    pub(crate) fn new(
        reader: Arc<dyn Fn(Context) -> Result<Vec<QueuedItem>, String> + Send + Sync>,
        notify: Arc<dyn Fn(Option<Context>, bool, bool) + Send + Sync>,
    ) -> Self {
        let shared = Arc::new((Mutex::new(State::default()), Condvar::new()));
        let w = shared.clone();
        let thread = std::thread::Builder::new().name("requests-queue".into()).spawn(move || loop {
            let task = {
                let mut st = w.0.lock().unwrap();
                loop {
                    if st.stop { return; }
                    if !same_scope(st.desired, st.cache.scope) { break Err(reset_cache(&mut st)); }
                    if st.read_wanted && let Some(ctx) = st.desired { st.read_wanted = false; break Ok(ctx); }
                    st = w.1.wait(st).unwrap();
                }
            };
            let out = match task {
                Err(desired) => (desired, false, false),
                Ok(ctx) => apply_read(&w.0, ctx, reader(ctx)),
            };
            notify(out.0, out.1, out.2);
        }).expect("requests-queue worker");
        Self { shared, thread: Some(thread) }
    }
    pub(crate) fn set_scope(&self, scope: Option<Context>, wake: bool) {
        let mut st = self.shared.0.lock().unwrap();
        let changed = !same_scope(st.desired, scope);
        st.desired = scope;
        if scope.is_none() { st.read_wanted = false; } else if wake { st.read_wanted = true; }
        if changed || wake { self.shared.1.notify_one(); }
    }
    pub(crate) fn wake(&self) {
        let mut st = self.shared.0.lock().unwrap();
        if st.desired.is_some() { st.read_wanted = true; self.shared.1.notify_one(); }
    }
    pub(crate) fn messages(&self, jobs: &Submissions, on_requests: bool) -> Vec<slint::SharedString> {
        if jobs.0.is_empty() { return Vec::new(); }
        let Some(connection) = super::current() else { return Vec::new() };
        let Some((ctx, _, number)) = connection.server() else { return Vec::new() };
        let st = self.shared.0.lock().unwrap();
        let shown = on_requests && same_scope(st.cache.scope, Some(ctx));
        jobs.visible(number, if shown { &st.cache.items } else { &[] })
    }

    pub(crate) fn snapshot(&self, scope: Option<Context>) -> (QueueProjection, Option<String>) {
        // The list this PC's own batch block shows is not also a row (C79). Read before the lock.
        let shown = scope.map(super::batch::shown).unwrap_or_default();
        let st = self.shared.0.lock().unwrap();
        if scope.is_none() || !same_scope(st.cache.scope, scope) { return (QueueProjection::default(), None); }
        (super::batch::beside_block(&st.cache.items, &shown), st.cache.error.clone())
    }
    pub(crate) fn activity(&self, scope: Option<Context>) -> (bool, bool) {
        let st = self.shared.0.lock().unwrap();
        if scope.is_none() || !same_scope(st.cache.scope, scope) { return (false, false); }
        (st.cache.items.iter().any(|i| !matches!(i.state, QueueState::Failed { .. })), st.cache.error.is_some())
    }
}
impl Drop for QueueWorker {
    fn drop(&mut self) {
        { self.shared.0.lock().unwrap().stop = true; self.shared.1.notify_one(); }
        if let Some(h) = self.thread.take() { let _ = h.join(); }
    }
}
pub(crate) fn should_poll(visible: bool, has_scope: bool, has_live: bool, has_error: bool, local_busy: bool, batch_running: bool, on_requests: bool, ticks: u32) -> bool {
    let active = has_live || local_busy || batch_running;
    if !visible || !has_scope || !(active || has_error) || ticks == 0 { return false; }
    let every = if active && !has_error && on_requests { 12 } else { 40 };
    ticks.is_multiple_of(every)
}
pub(crate) static WORKER: LazyLock<QueueWorker> = LazyLock::new(|| QueueWorker::new(
    Arc::new(|ctx| super::backend(ctx).queue().map_err(|r| if r.temporarily_unreachable() { APP_UNAVAILABLE.into() } else { r.to_string() })),
    Arc::new(|scope, live_changed, recovered| crate::controller::post(move |ctl| ctl.queue_changed(scope, live_changed, recovered))),
));

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::nexus::account::{AccountId, SessionId};
    use nexus_core::nexus::proto::BackendId;
    use nexus_core::nexus::requests::MusicBrainzId;
    use std::num::NonZeroU64;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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

    #[test]
    fn c95_a_failed_send_releases_the_row_and_allows_a_second_press() {
        use super::super::wire::{OfferName, Refusal};
        let mut jobs = Submissions::default();
        let ask = Change::Request { offer: OfferName(row(3, "Bird", QueueState::Queued).release.unwrap()) };
        for id in [Err(TransportError::Unreachable), Ok(RequestId::new(7).unwrap())] {
            assert!(jobs.start(1, &ask, "Asking for Bird…".into()));
            let mut began = false;
            let finish = Submissions::send(1, ask.clone(), id, |_, _| {
                began = true;
                Err(RequestError::Refused(Refusal::LidarrRefused))
            });
            assert_eq!(jobs.visible(1, &[]).len(), 1);
            assert!(!jobs.start(1, &ask, "Again".into()));
            let error = finish(&mut jobs).unwrap_err();
            assert_eq!(began, id.is_ok());
            assert_eq!(error, if began { RequestError::Refused(Refusal::LidarrRefused) } else { RequestError::Transport(TransportError::Unreachable) });
            assert!(jobs.visible(1, &[]).is_empty());
            assert!(!jobs.pending(1, &ask));
        }
        assert!(jobs.start(1, &ask, "Again".into()));
    }

    #[test]
    fn c95_one_pending_row_until_the_server_row_takes_over_and_only_for_this_connection() {
        let mut jobs = Submissions::default();
        let album = row(3, "Bird", QueueState::Queued);
        let id = album.release.clone().unwrap();
        let ask = Change::Request { offer: super::super::wire::OfferName(id.clone()) };
        let artist = Change::AddArtist { artist: id };
        assert!(jobs.start(1, &ask, "Asking for Bird…".into()));
        assert!(jobs.pending(1, &ask));
        assert!(!jobs.start(1, &ask, "Another press".into()));
        assert_eq!(jobs.visible(1, &[]), [slint::SharedString::from("Asking for Bird…")]);
        assert!(jobs.visible(2, &[]).is_empty());
        assert_eq!(jobs.visible(1, &[row(4, "Bird", QueueState::Working)]).len(), 1);
        assert!(jobs.visible(1, std::slice::from_ref(&album)).is_empty());
        assert!(jobs.start(1, &artist, "Adding Finch…".into()));
        assert_eq!(jobs.visible(1, &[album]), [slint::SharedString::from("Adding Finch…")]);
        assert!(jobs.start(2, &ask, "Asking again…".into()));
        jobs.finish(1, &ask);
        jobs.finish(1, &artist);
        assert!(jobs.visible(1, &[]).is_empty());
        assert_eq!(jobs.visible(2, &[]).len(), 1);
        assert!(jobs.start(1, &ask, "Retry…".into()));
    }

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
            {
                let (observed, calls) = (observed.clone(), calls.clone());
                Arc::new(move |scope, live_changed, _| {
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
            Arc::new(move |scope, _, _| { if scope.is_some() { let _ = done_tx.send(()); } }),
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
            let (has_live, has_error) = worker.activity(Some(a));
            if should_poll(true, true, has_live, has_error, false, false, true, tick) {
                scheduled += 1;
                worker.wake();
                done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            }
        }
        // Tick 40 retries at 10 s while in error and recovers; ticks 48..=240 (17 reads) run at 3 s live cadence.
        assert_eq!(scheduled, 18);
        assert_eq!(calls.load(Ordering::SeqCst), 20);
        let (p2, e2) = worker.snapshot(Some(a));
        assert_eq!(p2.in_progress.len(), 1);
        assert_eq!(e2, None, "error cleared on subsequent good read");
    }

    #[test]
    fn idle_read_error_retries_every_ten_seconds_clears_on_recovery_and_stops_when_hidden() {
        let a = ctx(1);
        let down = Arc::new(AtomicBool::new(true));
        let (done_tx, done_rx) = mpsc::channel();
        let worker = QueueWorker::new(
            {
                let down = down.clone();
                Arc::new(move |_| if down.load(Ordering::SeqCst) { Err(APP_UNAVAILABLE.into()) } else { Ok(Vec::new()) })
            },
            Arc::new(move |scope, _, recovered| { if scope.is_some() { let _ = done_tx.send(recovered); } }),
        );
        // Idle one-shot read on entering Requests fails while server is down.
        worker.set_scope(Some(a), true);
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap(); // clear
        assert!(!done_rx.recv_timeout(Duration::from_secs(2)).unwrap()); // failed read 1
        assert_eq!(worker.activity(Some(a)), (false, true));
        assert_eq!(worker.snapshot(Some(a)).1.as_deref(), Some(APP_UNAVAILABLE));

        // While server stays down: 10 s cadence (6/min) on Requests AND elsewhere; 0 calls when hidden.
        let mut on_req = 0;
        let mut elsewhere = 0;
        for tick in 1..=240 {
            let (live, err) = worker.activity(Some(a));
            if should_poll(true, true, live, err, false, false, true, tick) {
                on_req += 1;
                worker.wake();
                assert!(!done_rx.recv_timeout(Duration::from_secs(2)).unwrap());
            }
            if should_poll(true, true, live, err, false, false, false, tick) { elsewhere += 1; }
        }
        assert_eq!(on_req, 6, "one failed call per 10 s on Requests while visible");
        assert_eq!(elsewhere, 6, "one failed call per 10 s on any other page while visible");
        let hidden = (1..=1_200).filter(|&t| should_poll(false, true, false, true, false, false, true, t)).count();
        assert_eq!(hidden, 0, "zero calls while hidden with read error");

        // Server returns: error clears automatically within 10 s (40 ticks) with no press, then goes quiet.
        down.store(false, Ordering::SeqCst);
        let mut recovered_at = None;
        for tick in 1..=40 {
            let (live, err) = worker.activity(Some(a));
            if should_poll(true, true, live, err, false, false, true, tick) {
                worker.wake();
                if done_rx.recv_timeout(Duration::from_secs(2)).unwrap() { recovered_at = Some(tick); }
            }
        }
        assert_eq!(recovered_at, Some(40), "idle read error must recover at 10 s cadence");
        assert_eq!(worker.snapshot(Some(a)).1, None);
        assert_eq!(worker.activity(Some(a)), (false, false));
        let after = (1..=1_200).filter(|&t| should_poll(true, true, false, false, false, false, true, t)).count();
        assert_eq!(after, 0, "zero reads after idle recovery");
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
            {
                let delivered = delivered.clone();
                Arc::new(move |scope, _, _| delivered.lock().unwrap().push(scope))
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
        assert_eq!(worker.activity(Some(a)), (false, false));
        assert_eq!(worker.activity(Some(b)), (false, false));
        assert!(delivered.lock().unwrap().iter().all(|s| !same_scope(*s, Some(a))));
    }

    #[test]
    fn idle_and_hidden_make_zero_reads_over_five_minutes_of_ticks() {
        let mut idle_reads = 0;
        let mut hidden_reads = 0;
        for tick in 1..=1_200 {
            if should_poll(true, true, false, false, false, false, true, tick)
                || should_poll(true, true, false, false, false, false, false, tick)
            { idle_reads += 1; }
            if should_poll(false, true, true, true, true, true, true, tick)
                || should_poll(false, true, true, true, true, true, false, tick)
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
        assert_eq!((1..=240).filter(|&t| should_poll(true, true, false, false, pool.busy(), false, true, t)).count(), 20);
        assert_eq!((1..=240).filter(|&t| should_poll(true, true, false, false, pool.busy(), false, false, t)).count(), 6);
        done_tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while pool.busy() { assert!(Instant::now() < deadline); std::thread::sleep(Duration::from_millis(5)); }
        assert_eq!((1..=1_200).filter(|&t| should_poll(true, true, false, false, pool.busy(), false, true, t)).count(), 0);
    }

    /// C79: with the list's own row left out, the page must still not say "You haven't asked
    /// for any music yet" beside the list's progress block (the row used to hide that line).
    #[test]
    fn c79_no_havent_asked_line_beside_a_list_in_the_batch_block() {
        use crate::ui;
        use nexus_core::nexus::requests::APP_EMPTY;
        use slint::{ComponentHandle, ModelRc, VecModel};
        struct Plain;
        impl slint::platform::Platform for Plain {
            fn create_window_adapter(&self) -> Result<std::rc::Rc<dyn slint::platform::WindowAdapter>, slint::platform::PlatformError> {
                use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
                Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
            }
        }
        slint::platform::set_platform(Box::new(Plain)).unwrap();
        let win = ui::MainWindow::new().unwrap();
        win.window().set_size(slint::LogicalSize::new(1143.0, 746.0));
        win.show().unwrap();
        let app = win.global::<ui::App>();
        app.set_signed_in(true);
        app.set_page(ui::Page::Search);
        app.set_route("requests".into());
        let view = win.global::<ui::View>();
        let shot = |empty: &str| { view.set_empty(empty.into()); win.window().take_snapshot().unwrap().as_bytes().to_vec() };
        let block = |on: bool| {
            view.set_server_batch_notice(if on { "Your Nexus server is working through this batch." } else { "" }.into());
            let lines = if on { vec![ui::BatchRequestLine { title: "Field Song 01".into(), detail: "Meadow Lark 01 · Waiting".into() }] } else { Vec::new() };
            view.set_server_batch_lines(ModelRc::new(VecModel::from(lines)));
        };
        block(false);
        assert!(shot(APP_EMPTY) != shot(""), "control: with nothing in progress the line is drawn");
        view.set_sending_requests(ModelRc::new(VecModel::from(vec![slint::SharedString::from("Asking for Bird…")])));
        assert!(shot(APP_EMPTY) == shot(""), "a first press is already in progress");
        view.set_sending_requests(ModelRc::default());
        block(true);
        assert!(shot(APP_EMPTY) == shot(""), "the line is not drawn while the block shows a list");

        // C91: the page, its queue and the import can all report the same outage.
        block(false);
        view.set_queue_error(APP_UNAVAILABLE.into());
        let queue_only = shot("");
        view.set_queue_error("".into());
        assert!(queue_only != shot(""), "queue error alone is drawn");
        view.set_server_batch_notice(APP_UNAVAILABLE.into());
        let batch_only = shot("");
        assert!(batch_only == shot(APP_UNAVAILABLE), "page repeated the batch outage");
        view.set_queue_error(APP_UNAVAILABLE.into());
        assert!(batch_only == shot(""), "queue repeated the batch outage");
        assert!(batch_only != shot("Another message"), "different page message stays");
    }
}
