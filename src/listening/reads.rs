//! Windows owns route lifetimes, clocks and delivery. Core owns the single
//! slot, all retries and the publication sequence. The window only invalidates
//! an atomic ticket and sends work. It never takes the reducer lock.
use std::cell::Cell;
use std::sync::{Arc, Mutex, OnceLock, Weak, mpsc};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::time::{Duration, Instant};
use nexus_core::nexus::client::AppScope;
use nexus_core::nexus::events::{STATS_PATH, december, stats, read_queue::{Access, Call, Data, Effects, ReadQueue, Status, Version, Want}};
use nexus_core::nexus::transport::TransportError;
use crate::app_nexus_calls::{self as calls, JournalAccount, StatsResult};
use crate::local_time::Here;
use crate::subsonic::Playlist;

type Job = Box<dyn FnOnce() + Send>;
type Clock = Arc<dyn Fn() -> chrono::DateTime<Here> + Send + Sync>;

fn enqueue(job: impl FnOnce() + Send + 'static) {
    static JOBS: OnceLock<mpsc::Sender<Job>> = OnceLock::new();
    let jobs = JOBS.get_or_init(|| {
        let (send, jobs) = mpsc::channel::<Job>();
        std::thread::spawn(move || { for job in jobs { job(); } });
        send
    });
    let _ = jobs.send(Box::new(job));
}

fn elapsed() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn account(access: Access) -> JournalAccount {
    let scope = access.session.scope;
    JournalAccount { backend_id: scope.backend, account: scope.account }
}

// One sample under the session lock, also used at the actual write.
#[derive(Clone, Copy)]
pub(crate) struct Live {
    pub access: Access,
    pub recording: december::RecordingState,
    pub december_epoch: u64,
    pub december: december::Policy,
}

/// The December entry as this build offers it: not at all, as core says for 1.x. The tests of the
/// page read it all the same.
pub(crate) fn december_policy() -> december::Policy {
    december::Policy { offered: cfg!(test), ..Default::default() }
}

impl Live {
    pub(super) fn entry(self, now: &chrono::DateTime<Here>) -> december::EntryDecision {
        let a = self.access;
        december::entry(now, december::EntrySession {
            signed_in: true, verified: a.session.verified, offline: a.session.offline,
            stats_lookback: a.overview && a.lookback,
        }, if a.held { december::HistoryState::Held } else { december::HistoryState::Open },
        self.recording, self.december)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Destination {
    Stats(usize),
    December { scope: AppScope, epoch: u64 },
}

struct Screen {
    destination: Destination,
    first: Option<(AppScope, u64)>,
    account: JournalAccount,
    active: AtomicBool,
    paint: AtomicU64,
    // Last accepted revision, or zero after a synchronous blank.
    accepted: AtomicU64,
    #[cfg(test)]
    projections: AtomicU64,
    candidates: AtomicU64,
    // The refresh a person pressed for has failed, and the window has not said so yet.
    unsaid: AtomicBool,
    clock: Clock,
    deliver: Arc<dyn Fn(Paint) + Send + Sync>,
}

impl Screen {
    fn showing_latest(&self) -> bool {
        let accepted = self.accepted.load(SeqCst);
        accepted != 0 && accepted == self.paint.load(SeqCst)
    }

    fn fresh(&self, access: Option<Live>) -> Option<Want> {
        self.fresh_at(access, (self.clock)())
    }

    fn fresh_at(&self, access: Option<Live>, now: chrono::DateTime<Here>) -> Option<Want> {
        let live = access.filter(|l| account(l.access) == self.account)?;
        let a = live.access;
        let fresh = match self.destination {
            Destination::Stats(period) => a.stats(period, &now, stats::span(period, &now)),
            Destination::December { scope, epoch } => {
                if a.session.scope != scope || live.december_epoch != epoch
                    || !matches!(live.entry(&now), december::EntryDecision::Shown(_)) { return None; }
                let offset = (now.offset().local_minus_utc() / 60) as i16;
                a.december(december::query(offset), &now)
            }
        };
        // The acquire against leave is the route half of the grant. A tap
        // cannot wait behind a slow transport or a busy reducer.
        self.active.load(SeqCst).then_some(fresh).flatten()
    }
}

#[derive(Default)]
struct State {
    queue: ReadQueue,
    #[cfg(test)]
    prepared: usize,
    screen: Option<Arc<Screen>>,
    version: Version,
    candidates: u64,
    playlists: Arc<Vec<Playlist>>,
    timer: Option<(u64, mpsc::Sender<()>)>,
    // A person pressed Refresh, and that read has not ended yet.
    pressed: bool,
}

impl State {
    fn fresh(&self, access: Option<Live>) -> Option<Want> {
        self.screen.as_ref()?.fresh(access)
    }
}

struct Owner {
    account: JournalAccount,
    state: Mutex<State>,
}

#[derive(Default)]
pub(super) struct Window {
    owners: Vec<Weak<Owner>>,
    // Only the year hint from an accepted paint survives a chip change.
    first: Option<(AppScope, u64)>,
    current: Option<(Arc<Owner>, Arc<Screen>)>,
    pressed: Cell<bool>,
}

impl Window {
    /// The refresh about to be asked for is one a person pressed for.
    pub fn pressed(&self) { self.pressed.set(self.subscribed()); }

    pub fn subscribed(&self) -> bool {
        self.current.as_ref().is_some_and(|(_, screen)| screen.active.load(SeqCst))
    }

    pub fn remember(&mut self, paint: &Paint) {
        if matches!(paint.screen.destination, Destination::December { .. }) { return; }
        self.first = paint.displayed.as_ref().map(|read| read.key.scope()).zip(paint.first_ms);
    }

    pub fn blanked(&self) {
        if let Some((_, screen)) = &self.current { screen.accepted.store(0, SeqCst); }
    }

    pub fn invalidate(&self) {
        if let Some((_, screen)) = &self.current { screen.active.store(false, SeqCst); }
    }

    pub fn open(&mut self, period: usize, access: Access, playlists: Vec<Playlist>, clock: Clock,
        deliver: impl Fn(Paint) + Send + Sync + 'static) -> Option<u64> {
        self.select(Destination::Stats(period), access, playlists, clock, deliver);
        self.first.map(|(_, ms)| ms)
    }

    pub fn open_december(&mut self, live: Live, playlists: Vec<Playlist>, clock: Clock,
        deliver: impl Fn(Paint) + Send + Sync + 'static) {
        let destination = Destination::December { scope: live.access.session.scope, epoch: live.december_epoch };
        self.select(destination, live.access, playlists, clock, deliver);
    }

    fn select(&mut self, destination: Destination, access: Access, playlists: Vec<Playlist>, clock: Clock,
        deliver: impl Fn(Paint) + Send + Sync + 'static) {
        let key = account(access);
        let takeover = self.current.as_ref().is_none_or(|(owner, _)| owner.account != key);
        if takeover {
            self.close(false);
        } else {
            self.invalidate();
        }
        self.owners.retain(|entry| entry.strong_count() != 0);
        let previous = self.owners.iter().filter_map(Weak::upgrade).find(|owner| owner.account == key);
        let owner = previous.unwrap_or_else(|| {
            let owner = Arc::new(Owner { account: key, state: Mutex::default() });
            self.owners.push(Arc::downgrade(&owner));
            owner
        });
        self.first = self.first.filter(|(scope, _)| *scope == access.session.scope);
        self.pressed.set(false);
        let screen = Arc::new(Screen {
            first: self.first, accepted: AtomicU64::new(0),
            account: key, destination, active: AtomicBool::new(true), paint: AtomicU64::new(0),
            #[cfg(test)]
            projections: AtomicU64::new(0),
            candidates: AtomicU64::new(0), unsaid: AtomicBool::new(false), clock, deliver: Arc::new(deliver),
        });
        self.current = Some((owner.clone(), screen.clone()));
        enqueue(move || owner.step(|state, access| {
            if !screen.active.load(SeqCst) { return Effects::default(); }
            state.screen = Some(screen);
            state.pressed = false;
            state.candidates = 0;
            state.playlists = Arc::new(playlists);
            let fresh = state.fresh(access);
            let next = state.queue.generation() + 1;
            if takeover { state.queue.restore(next, fresh) } else { state.queue.select(next, fresh) }
        }));
    }

    pub fn close(&mut self, hide: bool) {
        self.first = None;
        let Some((owner, screen)) = self.current.take() else { return };
        screen.active.store(false, SeqCst);
        enqueue(move || owner.step(|state, _| {
            if state.screen.as_ref().is_some_and(|s| !Arc::ptr_eq(s, &screen) && s.active.load(SeqCst)) {
                return Effects::default();
            }
            state.screen = None;
            state.playlists = Arc::default();
            let next = state.queue.generation() + 1;
            if hide { state.queue.hide(next) } else { state.queue.select(next, None) }
        }));
    }

    pub fn matches(&self, period: usize, access: Access) -> bool {
        self.current.as_ref().is_some_and(|(_, screen)| {
            screen.active.load(SeqCst) && screen.destination == Destination::Stats(period) && screen.account == account(access)
        })
    }

    pub fn check(&self, refresh: Option<bool>) {
        let Some((owner, screen)) = self.current.clone() else { return };
        let pressed = self.pressed.take();
        enqueue(move || owner.step(|state, access| {
            if !screen.active.load(SeqCst) { return Effects::default(); }
            state.pressed |= pressed;
            let generation = state.queue.generation();
            let fresh = state.fresh(access);
            if state.queue.selected().is_none() && fresh.is_some() {
                return state.queue.select(generation + 1, fresh);
            }
            if state.queue.selected() != fresh {
                return state.queue.boundary(generation, fresh);
            }
            refresh.map_or_else(Effects::default, |force| state.queue.refresh(generation, force))
        }));
    }

    pub fn candidates(&self, playlists: Vec<Playlist>) {
        let Some((owner, screen)) = self.current.clone() else { return };
        let revision = screen.candidates.fetch_add(1, SeqCst) + 1;
        enqueue(move || owner.step(|state, access| {
            if !screen.active.load(SeqCst) || screen.candidates.load(SeqCst) != revision { return Effects::default(); }
            state.playlists = Arc::new(playlists);
            state.candidates = revision;
            let fresh = state.fresh(access);
            if fresh != state.queue.selected() {
                return state.queue.boundary(state.queue.generation(), fresh);
            }
            Effects { show: Some(state.version), ..Default::default() }
        }));
    }
}

pub(super) struct Paint {
    screen: Arc<Screen>,
    revision: u64,
    candidates: u64,
    pub displayed: Option<super::Displayed>,
    first_ms: Option<u64>,
    pub page: crate::pages::PageData,
    library: Option<u64>,
    // What the page says of a read that failed.
    failure: Option<&'static str>,
}

impl Paint {
    /// The page's own words, once, where the refresh a person pressed for is what failed.
    pub fn to_say(&self) -> Option<&'static str> {
        self.failure.filter(|_| self.screen.unsaid.swap(false, SeqCst))
    }

    // Only the window can acknowledge a paint, after its final freshness check.
    pub fn accept(&self) -> bool {
        if !self.current() { return false; }
        self.screen.accepted.store(self.revision, SeqCst);
        true
    }

    pub fn current(&self) -> bool {
        // Sampling the machine may wait for another step that also advances
        // the publication. Read the ticket again *after* that step.
        crate::nexus::with_stats_access(|access| self.screen.fresh(access)) == self.displayed.as_ref().map(|read| read.key)
            && crate::search::numbered().map(|(number, _)| number) == self.library
            && self.screen.active.load(SeqCst)
            && self.screen.candidates.load(SeqCst) == self.candidates
            && self.screen.paint.load(SeqCst) == self.revision
    }
}

impl Owner {
    fn step(self: &Arc<Self>, update: impl FnOnce(&mut State, Option<Live>) -> Effects) {
        crate::nexus::with_stats_access(|access| {
            let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
            let effects = update(&mut state, access);
            self.effects(&mut state, effects);
        });
    }

    // Record publications and timer ownership in reducer order. Only enqueue
    // work here. The caller can still hold MACHINE and PENDING.
    fn effects(self: &Arc<Self>, state: &mut State, effects: Effects) {
        if let Some(token) = effects.cancel_timer
            && state.timer.as_ref().is_some_and(|(old, _)| *old == token) {
            state.timer = None; // disconnects just this wait
        }
        if let Some(id) = effects.revoke {
            let owner = self.clone();
            enqueue(move || crate::nexus::revoke_stats(|attempt| attempt.call.id() == id && Arc::ptr_eq(&attempt.owner, &owner)));
        }
        if let Some(wake) = effects.wait.filter(|wake| state.queue.installable(*wake)) {
            let (cancel, wait) = mpsc::channel();
            state.timer = Some((wake.token, cancel));
            let owner = self.clone();
            enqueue(move || {
                std::thread::spawn(move || {
                    let delay = Duration::from_millis(wake.due_ms.saturating_sub(elapsed()));
                    if let Err(mpsc::RecvTimeoutError::Timeout) = wait.recv_timeout(delay) {
                        owner.step(|state, access| {
                            if !state.queue.installable(wake) { return Effects::default(); }
                            state.timer = None;
                            let fresh = state.fresh(access);
                            state.queue.timer(wake.token, fresh, elapsed())
                        });
                    }
                });
            });
        }
        if let Some(version) = effects.show {
            // (Shown again for new library matches, it is the same publication: nothing ended.)
            let ended = version != state.version && effects.prepare.is_none();
            state.version = version;
            if let Some(screen) = state.screen.clone()
                && let Some((status, data)) = state.queue.view(version) {
                if ended && matches!(status, Status::Ready | Status::RetryNextTick | Status::Error(_)) {
                    let failed = matches!(status, Status::Error(_));
                    if std::mem::take(&mut state.pressed) || !failed { screen.unsaid.store(failed, SeqCst); }
                }
                let revision = screen.paint.fetch_add(1, SeqCst) + 1;
                let candidates = state.candidates;
                let playlists = state.playlists.clone();
                let key = state.queue.selected();
                let data = data.cloned();
                enqueue(move || {
                    if !screen.active.load(SeqCst) || screen.paint.load(SeqCst) != revision
                        || screen.candidates.load(SeqCst) != candidates { return; }
                    // Use the same local date that validated the complete selection.
                    let now = (screen.clock)();
                    let live = crate::nexus::with_stats_access(|live| live);
                    if screen.fresh_at(live, now) != key { return; }
                    let index = crate::search::numbered();
                    let library = index.as_ref().map(|(number, _)| *number);
                    let (displayed, first_ms, page) = match screen.destination {
                        Destination::December { .. } => {
                            let (Some(key), Some(live)) = (key, live) else { return };
                            // Only the queue can retain a successful answer for this selection.
                            // A refresh error belongs above those figures, like on the phone.
                            let (phase, answer, refresh_error) = match (status, &data) {
                                (Status::Loading, _) => (december::ViewPhase::Loading, None, false),
                                (Status::Ready, Some(Data::December(answer))) =>
                                    (december::ViewPhase::Ready, Some(answer.as_ref()), false),
                                (Status::Error(_), Some(Data::December(answer))) =>
                                    (december::ViewPhase::Ready, Some(answer.as_ref()), true),
                                _ => (december::ViewPhase::Failed, None, false),
                            };
                            let state = december::ViewState { phase, recording: live.recording, policy: Default::default() };
                            let mut page = crate::pages::december::project(answer, state,
                                index.as_ref().map(|(_, index)| &index.library), &playlists);
                            if refresh_error && let Some(content) = &mut page.december {
                                content.view.notices.insert(0, december::ERROR_MESSAGE.to_owned());
                            }
                            (Some(super::Displayed::new(key, now.date_naive(), None)), None, page)
                        }
                        Destination::Stats(period) => {
                            let words = match status {
                                Status::Cleared | Status::Loading => stats::CHECKING,
                                Status::Error(words) => words,
                                _ => "",
                            };
                            let displayed = key.map(|key| super::Displayed::new(key, now.date_naive(), data));
                            let input = displayed.as_ref().and_then(super::Displayed::input);
                            let first_ms = match &input {
                                Some(input) => input.data.first_ms(),
                                None => screen.first.filter(|(scope, _)| Some(*scope) == key.map(Want::scope)).map(|(_, ms)| ms),
                            };
                            let page = crate::pages::stats_page(period, first_ms, words, input, &playlists);
                            (displayed, first_ms, page)
                        }
                    };
                    let failure = match (status, screen.destination) {
                        (Status::Error(_), Destination::December { .. }) => Some(december::ERROR_MESSAGE),
                        (Status::Error(words), Destination::Stats(_)) => Some(words),
                        _ => None,
                    };
                    #[cfg(test)]
                    screen.projections.fetch_add(1, SeqCst);
                    let paint = Paint { screen: screen.clone(), revision, candidates, displayed, first_ms, page, library, failure };
                    if paint.current() { (screen.deliver)(paint); }
                });
            }
        }
        if let Some(call) = effects.prepare {
            #[cfg(test)]
            { state.prepared += 1; }
            let attempt = Attempt {
                #[cfg(test)]
                finished: Arc::default(),
                owner: self.clone(), call, summary: false, granted_ask: Arc::default(), withdrawn: Arc::default(),
            };
            enqueue(move || { std::thread::spawn(move || attempt.run()); });
        }
        if let Some((rule, reason)) = effects.failure {
            enqueue(move || super::log_lookback_failure(rule, &reason));
        }
    }
}

/// The queue's original call follows this request through the driver. A
/// re-held request can have several asks, only one of which can own the wire.
#[derive(Clone)]
pub(crate) struct Attempt {
    owner: Arc<Owner>,
    call: Call,
    summary: bool,
    granted_ask: Arc<OnceLock<u64>>,
    #[cfg(test)]
    finished: Arc<OnceLock<mpsc::Sender<()>>>,
    withdrawn: Arc<AtomicBool>,
}

impl Attempt {
    pub fn withdrawn(&self) -> bool { self.withdrawn.load(SeqCst) }
    pub fn withdraw(&self) { self.withdrawn.store(true, SeqCst); }

    pub fn permit(&self, access: Option<Live>, claim: Option<u64>) -> bool {
        if self.withdrawn() { return false; }
        if self.granted_ask.get().is_some() { return claim.is_none(); }
        let mut state = self.owner.state.lock().unwrap_or_else(|err| err.into_inner());
        let fresh = state.fresh(access);
        let permission = match claim {
            None => state.queue.admit(self.call, fresh, elapsed()),
            Some(_) => state.queue.claim(self.call, fresh),
        };
        if !permission.allowed {
            self.withdraw();
        } else if let Some(ask) = claim {
            let _ = self.granted_ask.set(ask);
        }
        self.owner.effects(&mut state, permission.effects);
        permission.allowed
    }

    // Either terminal can settle the call. Only a summary that goes
    // Ready → Ready has validated the previous data without changing it.
    // Skip only if that exact projection is still on the window.
    // Candidate changes issue their own Show independently of settlement.
    fn finish(&self, settle: impl FnOnce(&mut ReadQueue, Option<Want>) -> Effects) {
        self.owner.step(|state, access| {
            let ready = self.summary && matches!(state.queue.view(state.version), Some((Status::Ready, _)));
            let fresh = state.fresh(access);
            let mut effects = settle(&mut state.queue, fresh);
            if ready && let Some(version) = effects.show
                && version.generation == state.version.generation
                && matches!(state.queue.view(version), Some((Status::Ready, _)))
                && state.screen.as_ref().is_some_and(|screen| screen.showing_latest()) {
                state.version = version;
                effects.show = None;
            }
            effects
        });
    }

    pub fn ended(&self, ask: u64) {
        if self.granted_ask.get() != Some(&ask) { return; }
        self.finish(|queue, fresh| queue.transport_ended(self.call, fresh, elapsed()));
    }

    fn run(mut self) {
        let result = match self.call.post() {
            Ok((path, body, _)) => {
                self.summary = path == STATS_PATH;
                calls::post_stats(self.call.scope(), path, body.bytes(), self.clone())
            }
            Err(_) => StatsResult::Reply(Err(TransportError::Stopped)),
        };
        let completed = match result {
            StatsResult::NoRoom => None,
            StatsResult::Reply(reply) => Some(self.call.decode(reply.as_ref()
                .map(|reply| (reply.status, reply.body.as_slice())).map_err(|err| *err))),
        };
        self.finish(|queue, fresh| match completed {
            Some(result) => queue.driver_done(result, fresh, elapsed()),
            None => queue.no_room(self.call, fresh, elapsed()),
        });

        #[cfg(test)]
        if let Some(sender) = self.finished.get() { let _ = sender.send(()); }
    }

    #[cfg(test)]
    pub(crate) fn watch_retirement(&self) -> mpsc::Receiver<()> {
        let (sender, done) = mpsc::channel();
        self.finished.set(sender).unwrap();
        done
    }
}

#[cfg(test)]
impl Window {
    // Await the actual selection and all projection jobs submitted before
    // this fence. Count Prepare at its source, even before a caller starts.
    pub(crate) fn counts(&self) -> (usize, u64) {
        let (sender, done) = mpsc::channel();
        enqueue(move || { let _ = sender.send(()); });
        done.recv_timeout(Duration::from_secs(10)).expect("ordered stats worker");
        let (owner, current) = self.current.as_ref().unwrap();
        let state = owner.state.lock().unwrap();
        assert!(Arc::ptr_eq(state.screen.as_ref().unwrap(), current), "newest chip selected");
        (state.prepared, current.projections.load(SeqCst))
    }
}
