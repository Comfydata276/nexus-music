//! Windows owns route lifetimes, clocks and delivery. Core owns the single
//! slot, all retries and the publication sequence. The window only invalidates
//! an atomic ticket and sends work. It never takes the reducer lock.
use std::sync::{Arc, Mutex, OnceLock, Weak, mpsc};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::time::{Duration, Instant};
use nexus_core::nexus::events::{stats, read_queue::{Access, Call, Effects, ReadQueue, Status, Version, Want}};
use nexus_core::nexus::requests::TransportError;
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

struct Screen {
    period: usize,
    account: JournalAccount,
    active: AtomicBool,
    paint: AtomicU64,
    #[cfg(test)]
    projections: AtomicU64,
    candidates: AtomicU64,
    clock: Clock,
    deliver: Arc<dyn Fn(Paint) + Send + Sync>,
}

impl Screen {
    fn fresh(&self, access: Option<Access>) -> Option<Want> {
        self.fresh_at(access, (self.clock)())
    }

    fn fresh_at(&self, access: Option<Access>, now: chrono::DateTime<Here>) -> Option<Want> {
        let access = access.filter(|a| account(*a) == self.account)?;
        let span = stats::span(self.period, &now);
        let fresh = access.stats(self.period, &now, span);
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
}

impl State {
    fn fresh(&self, access: Option<Access>) -> Option<Want> {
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
    current: Option<(Arc<Owner>, Arc<Screen>)>,
}

impl Window {
    pub fn subscribed(&self) -> bool {
        self.current.as_ref().is_some_and(|(_, screen)| screen.active.load(SeqCst))
    }

    pub fn invalidate(&self) {
        if let Some((_, screen)) = &self.current { screen.active.store(false, SeqCst); }
    }

    pub fn open(&mut self, period: usize, access: Access, playlists: Vec<Playlist>, clock: Clock,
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
        let screen = Arc::new(Screen {
            account: key, period, active: AtomicBool::new(true), paint: AtomicU64::new(0),
            #[cfg(test)]
            projections: AtomicU64::new(0),
            candidates: AtomicU64::new(0), clock, deliver: Arc::new(deliver),
        });
        self.current = Some((owner.clone(), screen.clone()));
        enqueue(move || owner.step(|state, access| {
            if !screen.active.load(SeqCst) { return Effects::default(); }
            state.screen = Some(screen);
            state.candidates = 0;
            state.playlists = Arc::new(playlists);
            let fresh = state.fresh(access);
            let next = state.queue.generation() + 1;
            if takeover { state.queue.restore(next, fresh) } else { state.queue.select(next, fresh) }
        }));
    }

    pub fn close(&mut self, hide: bool) {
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
            screen.active.load(SeqCst) && screen.period == period && screen.account == account(access)
        })
    }

    pub fn check(&self, refresh: Option<bool>) {
        let Some((owner, screen)) = self.current.clone() else { return };
        enqueue(move || owner.step(|state, access| {
            if !screen.active.load(SeqCst) { return Effects::default(); }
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
    pub period: usize,
    pub page: crate::pages::PageData,
    library: Option<u64>,
}

impl Paint {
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
    fn step(self: &Arc<Self>, update: impl FnOnce(&mut State, Option<Access>) -> Effects) {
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
            state.version = version;
            if let Some(screen) = state.screen.clone()
                && let Some((status, data)) = state.queue.view(version) {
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
                    if crate::nexus::with_stats_access(|access| screen.fresh_at(access, now)) != key { return; }
                    let library = crate::search::numbered().map(|(number, _)| number);
                    let words = match status {
                        Status::Cleared | Status::Loading => stats::CHECKING,
                        Status::Error(words) => words,
                        _ => "",
                    };
                    let displayed = key.map(|key| super::Displayed::new(key, now.date_naive(), data));
                    let input = displayed.as_ref().and_then(super::Displayed::input);
                    let period = screen.period;
                    let first = input.as_ref().and_then(|input| input.data.first_ms());
                    #[cfg(test)]
                    screen.projections.fetch_add(1, SeqCst);
                    let page = crate::pages::stats_page(period, first, words, input, &playlists);
                    let paint = Paint { screen: screen.clone(), revision, candidates, displayed, period, page, library };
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
                owner: self.clone(), call, granted_ask: Arc::default(), withdrawn: Arc::default(),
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
    granted_ask: Arc<OnceLock<u64>>,
    #[cfg(test)]
    finished: Arc<OnceLock<mpsc::Sender<()>>>,
    withdrawn: Arc<AtomicBool>,
}

impl Attempt {
    pub fn withdrawn(&self) -> bool { self.withdrawn.load(SeqCst) }
    pub fn withdraw(&self) { self.withdrawn.store(true, SeqCst); }

    pub fn permit(&self, access: Option<Access>, claim: Option<u64>) -> bool {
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

    pub fn ended(&self, ask: u64) {
        if self.granted_ask.get() != Some(&ask) { return; }
        self.owner.step(|state, access| {
            let fresh = state.fresh(access);
            state.queue.transport_ended(self.call, fresh, elapsed())
        });
    }

    fn run(self) {
        let result = match self.call.post() {
            Ok((path, body, _)) => calls::post_stats(self.call.scope(), path, body.bytes(), self.clone()),
            Err(_) => StatsResult::Reply(Err(TransportError::Stopped)),
        };
        let completed = match result {
            StatsResult::NoRoom => None,
            StatsResult::Reply(reply) => Some(self.call.decode(reply.as_ref()
                .map(|reply| (reply.status, reply.body.as_slice())).map_err(|err| *err))),
        };
        self.owner.step(|state, access| {
            let fresh = state.fresh(access);
            match completed {
                Some(result) => state.queue.driver_done(result, fresh, elapsed()),
                None => state.queue.no_room(self.call, fresh, elapsed()),
            }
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
    pub(super) fn counts(&self) -> (usize, u64) {
        let (sender, done) = mpsc::channel();
        enqueue(move || { let _ = sender.send(()); });
        done.recv_timeout(Duration::from_secs(10)).expect("ordered stats worker");
        let (owner, current) = self.current.as_ref().unwrap();
        let state = owner.state.lock().unwrap();
        assert!(Arc::ptr_eq(state.screen.as_ref().unwrap(), current), "newest chip selected");
        (state.prepared, current.projections.load(SeqCst))
    }
}
