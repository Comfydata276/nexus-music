//! C29: while an account is signed in but unverified, online and not Offline, core asks the
//! Nexus server again on a back-off of its own (P35: a start with the server down stayed
//! unverified until the network changed or the app restarted).

use super::*;

/// What the session's check is answered with.
#[derive(Clone, Copy, Debug)]
enum Answer {
    /// No connection, or no answer in time.
    Fails,
    /// A proxy's 502 page: the server is not there (a redeploy).
    Proxy502,
    /// A page that is not the Nexus server's (a 404 from something else at the address).
    Page404,
    /// The Nexus server's hello, naming the session's backend.
    Hello,
    /// The hello of another backend at the address.
    Stranger,
}

#[derive(Clone, Copy, Debug)]
enum Step {
    /// The app starts (a new process) with its saved sign-in.
    Start,
    /// A sign-out and a sign-in again in the same run (what was heard of the server is kept).
    SignIn,
    SignOut,
    /// The oldest check in flight is answered.
    Check(Answer),
    /// The server answers the session's next call "this session has ended".
    SessionEnded,
    Offline(bool),
    Network(bool),
    /// The app in use again, or not.
    InUse(bool),
    Reconnect,
    /// Time passes and the line's timer wakes.
    Pass(u64),
    /// Time passes and only the app's tick comes.
    Tick(u64),
    /// The list of devices is asked for, with nothing said of the person: automatic (C32).
    OpenDevices,
    /// The app says the person is waiting for the server now (C32).
    Waiting,
}

const STEPS: [Step; 26] = [
    Step::Start, Step::SignIn, Step::SignOut,
    Step::Check(Answer::Fails), Step::Check(Answer::Fails), Step::Check(Answer::Proxy502), Step::Check(Answer::Proxy502),
    Step::Check(Answer::Page404), Step::Check(Answer::Hello), Step::Check(Answer::Stranger),
    Step::SessionEnded, Step::Offline(true), Step::Offline(false), Step::Network(false), Step::Network(true),
    Step::InUse(true), Step::InUse(false), Step::Reconnect, Step::Pass(1_000), Step::Pass(60_000), Step::Tick(60_000),
    Step::OpenDevices, Step::Waiting, Step::Waiting, Step::Pass(15_000), Step::Pass(15_000),
];

/// The search's own model of when a check is wanted.
#[derive(Debug, Default)]
struct Model {
    running: bool,
    signed_in: bool,
    offline: bool,
    network_down: bool,
    /// The server's hello was heard, naming the session's backend, in this run.
    seen: bool,
    stranger: bool,
    /// C37: a "session ended" waits for the owed check: obeyed if it names our backend.
    ending: bool,
    /// The last answer was something that is not the Nexus server.
    strange: bool,
    in_use: bool,
}

impl Model {
    fn wants(&self) -> bool {
        // A different server at the address is watched too (C37): ours coming back restores.
        self.running && self.signed_in && !self.offline && !self.network_down && !self.seen
    }
}

struct World {
    client: Client,
    model: Model,
    now: u64,
    /// Checks asked and not answered, oldest first; the session's other calls.
    hellos: Vec<u64>,
    calls: Vec<u64>,
    chance: Seeded,
    /// The saved session's backend, as its start named it.
    backend: Option<BackendId>,
    /// The app's next wake, as the last update said.
    wake: Option<u64>,
    /// When each check was asked, and when each fresh series began (C31's budget).
    asked: Vec<u64>,
    fresh: Vec<u64>,
    asked_now: usize,
    /// When the person said they were waiting (C32's budget).
    waits: Vec<u64>,
    /// The person's waiting asked a check within 15 s of another.
    person_early: bool,
    random_stamps: bool,
}

/// A small fixed generator, so a seed always gives the same sequence.
struct Seeded(u64);

impl Seeded {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

impl World {
    fn new(seed: u64) -> Self {
        Self {
            client: Client::default(), model: Model::default(), now: 1, hellos: Vec::new(), calls: Vec::new(),
            chance: Seeded(seed.wrapping_mul(0xD1B5_4A32_D192_ED03) | 1), backend: None, wake: None,
            asked: Vec::new(), fresh: Vec::new(), asked_now: 0, waits: Vec::new(), person_early: false, random_stamps: false,
        }
    }

    fn given(&mut self) -> Given {
        let mut bytes = [0; 32];
        for byte in &mut bytes {
            *byte = self.chance.below(256) as u8;
        }
        Given { random: Some(Random::new(bytes)), ..given() }
    }

    fn take(&mut self, things: &[Do]) {
        for thing in things {
            if let Do::Ask(ask) = thing {
                if ask.url.ends_with(proto::HELLO) {
                    self.hellos.push(ask.id);
                    self.asked.push(self.now);
                    self.asked_now += 1;
                } else if ask.authorization.is_some() {
                    // A note uses its own credential and cannot end the active session.
                    self.calls.push(ask.id);
                }
            }
        }
    }

    fn happened(&mut self, event: Happened) {
        let given = self.given();
        let update = self.client.happened_with_line(event, self.now, &given);
        self.wake = update.next_ms;
        self.hellos.retain(|&ask| self.client.knows_ask(ask));
        self.calls.retain(|&ask| self.client.knows_ask(ask));
        self.take(&update.things);
    }

    fn line(&mut self, event: LineEvent) {
        let given = self.given();
        let update = self.client.line_happened(event, self.now, &given);
        self.wake = update.next_ms;
        self.hellos.retain(|&ask| self.client.knows_ask(ask));
        self.calls.retain(|&ask| self.client.knows_ask(ask));
        self.take(&update.things);
    }

    /// A start with the saved sign-in, then the line configured as the apps do.
    fn start(&mut self) {
        self.client.advance_line_clock(self.now);
        let things = start_saved(&mut self.client, 10);
        self.take(&things);
        self.model = Model { running: true, signed_in: true, seen: self.model.seen, ..Model::default() };
        let scope = self.client.app_session().unwrap().scope;
        self.backend = Some(scope.backend);
        self.line(LineEvent::Configure {
            scope, steering: true, sharing: false, eligible_until_ms: Some(u64::MAX), cursors: LineCursors::default(),
        });
    }

    /// Applies a step; whether it must ask at once (a fresh series) if a check is wanted.
    fn apply(&mut self, step: Step) -> bool {
        let prompt = match step {
            Step::Start | Step::SignIn | Step::Reconnect => true,
            // Only a real change, down to up (C31).
            Step::Network(true) => self.model.network_down,
            Step::Offline(false) => self.model.offline,
            Step::InUse(true) => !self.model.in_use,
            _ => false,
        };
        self.asked_now = 0;
        let last = self.asked.last().copied();
        self.act(step);
        let prompt = prompt && self.model.running;
        if prompt || matches!(step, Step::SignOut | Step::SessionEnded) {
            self.fresh.push(self.now);
        }
        // The person waiting is not a fresh series (C32): it buys one check per 15 s.
        if matches!(step, Step::Waiting) && self.model.running {
            self.waits.push(self.now);
            self.person_early |= self.asked_now > 0 && last.is_some_and(|at| self.now < at + RECHECK_QUICK_MS);
        }
        prompt
    }

    fn act(&mut self, step: Step) {
        match step {
            Step::Start => {
                self.client = Client::default();
                self.model.seen = false;
                self.hellos.clear();
                self.calls.clear();
                self.start();
            }
            Step::SignIn => {
                self.client.stop_with_line();
                self.hellos.clear();
                self.calls.clear();
                self.start();
            }
            Step::SignOut if self.model.running => {
                self.happened(Happened::Pressed(Press::SignOut));
                // The session's calls are fenced. Keep the independent check of the
                // note's origin in the transport, including an obsolete one settling.
                self.calls.clear();
                self.model.signed_in = false;
                self.model.offline = false;
                self.model.stranger = false;
                self.model.ending = false;
            }
            Step::Check(answer) if !self.hellos.is_empty() => {
                let ask = self.hellos.remove(0);
                let ours = self.backend;
                let current = self.client.waits_for(ask);
                let foreign = BackendId::from_bytes([0x5a; 16]);
                let stamp = if self.random_stamps && matches!(answer, Answer::Hello | Answer::Stranger) {
                    match self.chance.below(3) { 0 => None, 1 => ours, _ => Some(foreign) }
                } else {
                    None
                };
                let heard = match (answer, stamp) {
                    (_, Some(id)) if Some(id) != ours => Answer::Stranger,
                    (Answer::Stranger, Some(_)) => Answer::Hello,
                    (answer, _) => answer,
                };
                let event = match answer {
                    Answer::Fails => Happened::Failed { ask, failure: Failure { how: How::Connect, inside: None, permission: None } },
                    Answer::Proxy502 => Happened::Answered { ask, status: 502, body: AnswerBody::new(b"<html>502 Bad Gateway</html>".to_vec()).with_backend(stamp) },
                    Answer::Page404 => Happened::Answered { ask, status: 404, body: AnswerBody::new(b"<html>Not Found</html>".to_vec()).with_backend(stamp) },
                    Answer::Hello | Answer::Stranger => {
                        let backend = stamp.unwrap_or_else(|| match (answer, ours) {
                            (Answer::Hello, Some(ours)) => ours,
                            _ => foreign,
                        });
                        let hello = proto::Hello::new(Version::parse("0.41.1").unwrap(), backend, SPEAKS, &[proto::HAS_ACCOUNTS, proto::HAS_LIVE]).unwrap();
                        Happened::Answered { ask, status: 200, body: AnswerBody::new(hello.to_json().into_bytes()).with_backend(stamp) }
                    }
                };
                self.happened(event);
                // An answer after Offline, a sign-out or a new start is not taken.
                if current && self.model.running && !self.model.offline {
                    match if matches!(answer, Answer::Fails) { answer } else { heard } {
                        Answer::Hello => {
                            self.model.seen = true;
                            self.model.stranger = false;
                            // A "session ended" that waited for this check is obeyed now (C37).
                            // (The hello that confirmed it named our backend: still seen this run.)
                            if std::mem::take(&mut self.model.ending) {
                                self.hellos.clear();
                                self.calls.clear();
                                self.model.signed_in = false;
                            }
                        }
                        // What was heard at the address is now another backend; a "session
                        // ended" said meanwhile was not from ours, and is not obeyed (C37).
                        Answer::Stranger => {
                            self.model.seen = false;
                            self.model.stranger |= self.model.signed_in;
                            self.model.ending = false;
                        }
                        Answer::Page404 => {
                            self.model.strange = true;
                            self.model.ending = false;
                        }
                        _ => {
                            self.model.strange = false;
                            self.model.ending = false;
                        }
                    }
                }
            }
            Step::SessionEnded if !self.calls.is_empty() && self.model.seen => {
                let ask = self.calls.remove(0);
                let body = serde_json::to_vec(&Reply::<SignedOut>::Refused(Refusal::NotSignedIn(NotSignedIn::SessionEnded))).unwrap();
                if !self.client.grant_ask(ask, self.now) {
                    self.happened(Happened::AskCancelled { ask });
                    return;
                }
                let signed_before = self.model.signed_in;
                let stamp = if self.random_stamps {
                    match self.chance.below(3) {
                        0 => None,
                        1 => self.backend,
                        _ => Some(BackendId::from_bytes([0x5a; 16])),
                    }
                } else {
                    None
                };
                self.happened(Happened::Answered { ask, status: 401, body: AnswerBody::new(body).with_backend(stamp) });
                if signed_before {
                    match stamp {
                        Some(id) if Some(id) == self.backend => {
                            self.calls.clear();
                            self.model.signed_in = false;
                            self.model.ending = false;
                        }
                        Some(_) => {
                            self.model.seen = false;
                            self.model.stranger = true;
                            self.model.ending = false;
                        }
                        None => self.model.ending = true,
                    }
                }
            }
            Step::Offline(on) if self.model.running => {
                if on {
                    self.hellos.clear();
                    self.calls.clear();
                }
                self.happened(Happened::Offline(on));
                if self.model.offline != on {
                    self.model.ending = false;
                }
                self.model.offline = on;
            }
            Step::Network(up) if self.model.running => {
                self.happened(Happened::Network { up });
                if self.model.network_down == up {
                    self.model.ending = false;
                }
                self.model.network_down = !up;
            }
            Step::InUse(on) if self.model.running => {
                self.happened(Happened::InUse(on));
                self.model.in_use = on;
            }
            Step::Reconnect if self.model.running => {
                if let Some(scope) = self.client.app_session().map(|session| session.scope) {
                    self.line(LineEvent::Reconnect { scope });
                }
            }
            Step::Pass(ms) if self.model.running => {
                self.now += ms;
                if let Some(scope) = self.client.app_session().map(|session| session.scope) {
                    self.line(LineEvent::Tick { scope });
                } else {
                    self.happened(Happened::Tick);
                }
            }
            Step::OpenDevices if self.model.running => self.happened(Happened::Pressed(Press::OpenDevices)),
            Step::Waiting if self.model.running => self.happened(Happened::Pressed(Press::WaitingForServer)),
            Step::Tick(ms) if self.model.running => {
                self.now += ms;
                self.happened(Happened::Tick);
            }
            _ => {}
        }
    }
}

/// The rule, after every step, against the search's model: a signed-in, unverified account,
/// online and not Offline, has a check in flight or one due between 1.5 s and the series'
/// ceiling away; otherwise nothing is due.
fn check(world: &World, before: Option<u64>, series_before: Option<u64>, prompt: bool, step: Step) -> Result<(), String> {
    let look = world.client.recheck_look();
    let wants = world.model.wants();
    // C37 (the review's M5): nothing held waits without an outstanding or future check.
    let line = world.client.line_look();
    if line.waiting_for_check && !line.all_checks_scheduled {
        return Err(format!("something waits for a check, and none is out after {step:?}: {line:?}"));
    }
    // C31: a check is asked only by a fresh series, a sign-in or sign-out, its due time, or
    // the person waiting; a repeated "network up" cannot ask one.
    let may_ask = prompt || matches!(step, Step::Start | Step::SignIn | Step::SignOut | Step::SessionEnded | Step::Pass(_) | Step::Tick(_) | Step::OpenDevices | Step::Waiting);
    // C32: a call with nothing said of the person is automatic, and never asks the check
    // before the series' due time.
    if matches!(step, Step::OpenDevices) && world.asked_now > 0 && before.is_some_and(|due| due > look.now_ms) {
        return Err(format!("an automatic call asked the check before its due time {before:?}: {look:?}"));
    }
    // C32: the person waiting, while a check is wanted, has one in flight or one due within
    // 15 s; and asks one only if none was asked in the 15 s before.
    let waiting_limit = look.now_ms + RECHECK_QUICK_MS;
    if matches!(step, Step::Waiting) && wants && !world.model.stranger && !look.in_flight && look.due_ms.is_none_or(|due| due > waiting_limit) {
        return Err(format!("the person waiting has no check in flight or due by {waiting_limit}: {look:?}"));
    }
    if world.person_early {
        return Err("the person waiting asked a check within 15 s of another".into());
    }
    // (Signed out, a sign-out's note is told on its own pacing, and a network event asks it.)
    // (C37: a check owed after a failure is asked before anything carrying the session goes,
    // whatever the series' time: that is its rule, not the series'.)
    let owed = !world.client.active_confirmed();
    if world.asked_now > 0 && !may_ask && !owed && world.model.signed_in {
        return Err(format!("{} check(s) asked by {step:?}, neither fresh nor due", world.asked_now));
    }
    if world.hellos.len() > 1 {
        return Err(format!("{} checks in flight", world.hellos.len()));
    }
    // The budget: in any ten minutes, at most twenty checks for each series begun in them,
    // and one per 15 s that the person was waiting in them (the two minutes after each time
    // they said so). The person's waiting never restarts the series' ramp (C32).
    let (asked, allowed) = budget(world);
    if asked > allowed {
        return Err(format!("{asked} checks in ten minutes, {allowed} allowed"));
    }
    if prompt && wants && !look.in_flight && look.due_ms.is_none_or(|due| due <= look.now_ms || due > look.now_ms + HELLO_FLOOR_MS) {
        return Err(format!("a fresh series, and no check asked at once: {look:?}"));
    }
    if look.wanting != wants {
        return Err(format!("the client says wanted {}, the model {wants}: {:?} {look:?}", look.wanting, world.model));
    }
    if wants && !look.in_flight && look.due_ms.is_none_or(|due| due <= look.now_ms) {
        return Err(format!("unverified, and no check in flight or due: {look:?}"));
    }
    // The app wakes for it: the next wake it was given is no later than the check.
    if let Some(due) = look.due_ms
        && world.wake.is_none_or(|wake| wake > due)
    {
        return Err(format!("a check due at {due} and the app's next wake {:?}", world.wake));
    }
    // C34: "checking" is the one source for the screens: a check wanted and out, or due within
    // the quick spacing; and the app is woken when it turns true by time alone.
    if let Some(session) = world.client.app_session() {
        let should = !session.verified && wants && !world.model.stranger && (look.in_flight || look.due_ms.is_some_and(|due| due <= look.now_ms + RECHECK_QUICK_MS));
        if session.checking != should {
            return Err(format!("checking {} where the rule says {should}: {look:?}", session.checking));
        }
    }
    if let Some(due) = look.due_ms.filter(|due| *due > look.now_ms + RECHECK_QUICK_MS)
        && world.wake.is_none_or(|wake| wake > due - RECHECK_QUICK_MS)
    {
        return Err(format!("\"checking\" turns true at {} and the app's next wake {:?}", due - RECHECK_QUICK_MS, world.wake));
    }
    if !wants && look.due_ms.is_some() {
        return Err(format!("not wanted, yet a check is due: {look:?}"));
    }
    if let Some(due) = world.client.live.as_ref().and_then(|live| live.recheck.due_ms).filter(|due| Some(*due) != series_before) {
        let most = if world.model.strange { RECHECK_STRANGE_MAX_MS } else { RECHECK_MAX_MS };
        if due < look.now_ms + RECHECK_FIRST_MS * 3 / 4 || due > look.now_ms + most {
            return Err(format!("a check due outside [{} ms, {most} ms]: {look:?}", RECHECK_FIRST_MS * 3 / 4));
        }
    }
    Ok(())
}

/// The checks asked in the last ten minutes, and how many the budget allows.
fn budget(world: &World) -> (usize, usize) {
    let window = world.now.saturating_sub(10 * 60_000);
    let asked = world.asked.iter().filter(|at| **at >= window).count();
    let began = world.fresh.iter().filter(|at| **at >= window).count();
    // The time in the window within two minutes after a time the person said they waited.
    let mut waiting = 0;
    let mut covered = window;
    for at in &world.waits {
        let from = (*at).max(covered);
        let to = (at + RECHECK_QUICK_FOR_MS).min(world.now.max(window));
        if to > from {
            waiting += to - from;
            covered = to;
        }
    }
    (asked, 20 * (began + 1) + waiting.div_ceil(RECHECK_QUICK_MS) as usize + 1)
}

fn run(seed: u64, length: usize) -> Result<(), (Vec<Step>, String)> {
    let mut chance = Seeded(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut world = World::new(seed);
    world.random_stamps = true;
    let mut steps = Vec::new();
    for _ in 0..length {
        let step = STEPS[chance.below(STEPS.len())];
        steps.push(step);
        let before = world.client.recheck_look().due_ms;
        let series_before = world.client.live.as_ref().and_then(|live| live.recheck.due_ms);
        let prompt = world.apply(step);
        check(&world, before, series_before, prompt, step).map_err(|why| (steps.clone(), why))?;
    }
    Ok(())
}

#[derive(Debug)]
enum SequenceFailure {
    Rule(Vec<Step>, String),
    Panic(Box<dyn std::any::Any + Send>),
}

struct Sequences {
    pending: std::ops::Range<u64>,
    completed: u64,
    first: Option<(u64, SequenceFailure)>,
}

impl Sequences {
    fn new(n: u64) -> Self {
        Self { pending: 0..n, completed: 0, first: None }
    }

    fn claim(&mut self) -> Option<u64> {
        if self.first.is_some() { None } else { self.pending.next() }
    }

    // Every smaller seed has already been claimed. Let those finish before
    // reporting the serial winner, even when a later seed panics first.
    fn failed(&mut self, seed: u64, failure: SequenceFailure) {
        if self.first.as_ref().is_none_or(|(earlier, _)| seed < *earlier) {
            self.first = Some((seed, failure));
        }
    }
}

fn search_sequences(
    n: u64,
    workers: usize,
    on_start: impl FnOnce(usize),
    run: impl Fn(u64, usize) -> Result<(), (Vec<Step>, String)> + Sync + std::panic::RefUnwindSafe,
) -> Result<u64, (u64, SequenceFailure)> {
    let state = std::sync::Mutex::new(Sequences::new(n));
    let worker = || loop {
        let next = state.lock().unwrap().claim();
        let Some(seed) = next else { break };
        let result = std::panic::catch_unwind(|| run(seed, 40));
        let mut state = state.lock().unwrap();
        match result {
            Ok(Ok(())) => state.completed += 1,
            Ok(Err((steps, why))) => state.failed(seed, SequenceFailure::Rule(steps, why)),
            Err(payload) => state.failed(seed, SequenceFailure::Panic(payload)),
        }
    };
    std::thread::scope(|scope| {
        let start = state.lock().unwrap();
        let mut started = 1;
        for _ in 1..workers {
            if let Err(error) = std::thread::Builder::new().spawn_scoped(scope, worker) {
                eprintln!("re-check: could not start another worker: {error}");
                break;
            }
            started += 1;
        }
        on_start(started);
        drop(start);
        worker();
    });
    let state = state.into_inner().unwrap();
    match state.first {
        Some(failure) => Err(failure),
        None => Ok(state.completed),
    }
}

#[test]
fn recheck_runs_every_seed_once_with_forty_steps() {
    for n in [0, 1, 101, 20_000] {
        for workers in [1, 4] {
            let seen = std::sync::Mutex::new(Vec::new());
            let completed = search_sequences(n, workers, |_| {}, |seed, steps| {
                seen.lock().unwrap().push((seed, steps));
                Ok(())
            }).unwrap();
            assert_eq!(completed, n);
            let mut seen = seen.into_inner().unwrap();
            seen.sort_unstable();
            assert_eq!(seen, (0..n).map(|seed| (seed, 40)).collect::<Vec<_>>());
        }
    }
}

#[test]
fn recheck_keeps_the_first_bad_seed_even_if_a_later_one_panics() {
    let mut state = Sequences::new(3);
    let first = state.claim().unwrap();
    let second = state.claim().unwrap();
    state.failed(second, SequenceFailure::Panic(Box::new("later")));
    assert!(state.claim().is_none());
    state.failed(first, SequenceFailure::Rule(vec![Step::SignIn], "first".into()));
    assert!(state.claim().is_none());
    let (seed, failure) = state.first.unwrap();
    assert_eq!(seed, 0);
    assert!(matches!(failure, SequenceFailure::Rule(steps, why) if matches!(&steps[..], [Step::SignIn]) && why == "first"));

    let mut state = Sequences::new(3);
    let first = state.claim().unwrap();
    let second = state.claim().unwrap();
    state.failed(first, SequenceFailure::Panic(Box::new("first")));
    assert!(state.claim().is_none());
    state.failed(second, SequenceFailure::Rule(vec![Step::SignIn], "later".into()));
    assert!(state.claim().is_none());
    let (seed, failure) = state.first.unwrap();
    assert_eq!(seed, 0);
    assert!(matches!(failure, SequenceFailure::Panic(payload) if payload.downcast_ref::<&str>() == Some(&"first")));
}

#[test]
fn recheck_reports_an_unwind_on_the_last_seed() {
    for workers in [1, 4] {
        let (seed, failure) = search_sequences(20_000, workers, |_| {}, |seed, _| {
            if seed == 19_999 {
                panic!("last seed");
            }
            Ok(())
        }).unwrap_err();
        assert_eq!(seed, 19_999);
        assert!(matches!(failure, SequenceFailure::Panic(payload) if payload.downcast_ref::<&str>() == Some(&"last seed")));
    }
}

/// The rule over random sequences of start, sign-in, sign-out, checks failing each way and
/// succeeding, another backend answering, the session ended, Offline, the network, in use,
/// Reconnect, and time passing (by the line's timer or only the tick), with the random spread
/// drawn. Runs `NEXUS_RECHECK_SEQUENCES` fixed deterministic seeds (default 20,000) of 40
/// steps, with no wall-clock cap so CPU contention never fails or trims the search.
/// Set `NEXUS_RECHECK_SERIAL=1` to run on the calling thread alone.
#[test]
fn a_signed_in_unverified_account_online_always_has_a_check_in_flight_or_due() {
    let sequences: u64 = std::env::var("NEXUS_RECHECK_SEQUENCES").ok().and_then(|v| v.parse().ok()).unwrap_or(20_000);
    let workers = match std::env::var("NEXUS_RECHECK_SERIAL").as_deref() {
        Ok("1") => 1,
        Ok("0") | Err(std::env::VarError::NotPresent) =>
            std::thread::available_parallelism().map_or(1, |cpus| (cpus.get() / 2).clamp(1, 4)),
        _ => panic!("NEXUS_RECHECK_SERIAL must be 0 or 1"),
    };
    // Only the real search reports its actual worker count outside libtest capture.
    let log_workers = |started| {
        use std::io::Write;
        writeln!(std::io::stdout().lock(), "re-check workers: {started}").unwrap();
    };
    match search_sequences(sequences, workers, log_workers, run) {
        Ok(completed) => assert_eq!(completed, sequences),
        Err((seed, SequenceFailure::Rule(steps, why))) => panic!("seed {seed}: {why}\n  steps: {steps:?}"),
        Err((seed, SequenceFailure::Panic(payload))) => {
            let message = payload.downcast_ref::<String>().map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied()).unwrap_or("non-string panic payload");
            eprintln!("seed {seed} panicked: {message}");
            std::panic::resume_unwind(payload);
        }
    }
    eprintln!("the re-check rule: {sequences} sequences of 40 steps, no failure");
}

/// P35's case and the numbers: a start with the server down (a proxy's 502), the checks back
/// off 2, 4, 8 … 300 s; a page that is not the Nexus server doubles on to 15 minutes; the
/// server back, the next check verifies, and nothing more is due. Prints the gaps.
#[test]
fn a_start_with_the_server_down_is_checked_again_until_it_answers() {
    for (answer, ceiling) in [(Answer::Proxy502, RECHECK_MAX_MS), (Answer::Page404, RECHECK_STRANGE_MAX_MS)] {
        let mut world = World::new(1);
        world.apply(Step::Start);
        let mut gaps = Vec::new();
        let began = world.now;
        for _ in 0..22 {
            world.apply(Step::Check(answer));
            let look = world.client.recheck_look();
            let due = look.due_ms.expect("a check is due");
            gaps.push((due - look.now_ms) / 1_000);
            world.now = due;
            world.apply(Step::Pass(0));
            assert!(world.client.recheck_look().in_flight, "asked when due");
        }
        eprintln!("{answer:?}: the gaps (s): {gaps:?}");
        assert!(gaps.iter().all(|gap| *gap * 1_000 <= ceiling));
        // Quick for the first two minutes: never more than fifteen seconds between checks.
        let mut at = began;
        for gap in &gaps {
            if at - began < RECHECK_QUICK_FOR_MS {
                assert!(*gap * 1_000 <= RECHECK_QUICK_MS, "{gaps:?}");
            }
            at += gap * 1_000;
        }
        assert!(*gaps.last().unwrap() * 1_000 >= ceiling * 3 / 4 - 1_000, "at its ceiling");
        world.apply(Step::Check(Answer::Hello));
        let look = world.client.recheck_look();
        assert!(!look.wanting && look.due_ms.is_none(), "verified: {look:?}");
        assert!(world.client.app_session().unwrap().verified);
    }
}

/// C31 (the C29 review): the back-offs' spread comes from a hash of the random bytes under its
/// own label, never from the bytes themselves, which may become a device secret: no window of
/// the bytes is the number used, the two labels differ, and the line's retry uses the hash.
#[test]
fn the_timing_spread_is_never_the_bytes_of_a_secret() {
    let most = u64::MAX - 1;
    for fill in 0..64u8 {
        let mut bytes = [0u8; 32];
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = fill ^ (i as u8).wrapping_mul(29);
        }
        let random = Random::new(bytes);
        let line = random.spread(b"line reopen", most);
        let recheck = random.spread(b"session recheck", most);
        assert_ne!(line, recheck);
        for at in 0..=24 {
            let mut window = [0; 8];
            window.copy_from_slice(&bytes[at..at + 8]);
            let raw = u64::from_be_bytes(window);
            assert!(line != raw && recheck != raw, "a window of the bytes is the spread");
        }
    }
    // The line's retry: its spread is the hash's.
    let bytes = [0x5c; 32];
    let mut client = Client::default();
    let scope = super::start(&mut client, 10, true);
    let permit = opening(&configure(&mut client, scope, false, u64::MAX));
    ready(&mut client, permit, 1);
    let given = Given { random: Some(Random::new(bytes)), ..given() };
    let lost = client.line_happened(LineEvent::Closed { line: permit.line }, 10, &given);
    let spread = Random::new(bytes).spread(b"line reopen", line::REOPEN_FIRST_MS / 4);
    assert_eq!(lost.next_ms, Some(10 + line::REOPEN_FIRST_MS - spread));
}

/// C31 (the C29 review): an app that leaves out `at_ms` (the phone with no line driver) still
/// has the session checked again: the line's clock is moved on by the wall clock's step, and
/// the check comes on the app's tick.
#[test]
fn without_the_line_s_clock_the_check_comes_on_the_tick() {
    let mut client = Client::default();
    let things = start_saved(&mut client, 10);
    let hello = things.iter().find_map(|thing| match thing {
        Do::Ask(ask) if ask.url.ends_with(proto::HELLO) => Some(ask.id),
        _ => None,
    }).expect("the start's check");
    let call = |client: &mut Client, event: serde_json::Value, now: u64| -> String {
        let input = json!({"happened": {"event": event, "given": {"now_ms": now}}});
        String::from_utf8(client.call_json(input.to_string().as_bytes())).unwrap()
    };
    let t0 = 1_800_000_000_000u64;
    let failed = call(&mut client, json!({"failed": {"ask": hello, "failure": {"how": "connect"}}}), t0);
    assert!(!failed.contains("/nexus/api/hello"), "not asked again at once");
    let tick = call(&mut client, json!({"tick": {}}), t0 + 60_000);
    assert!(tick.contains("/nexus/api/hello"), "asked again on the tick: {tick}");
}

/// A world in the series' long phase: the server not there (a proxy's 502) for more than two
/// minutes since a start.
fn in_the_long_phase() -> World {
    let mut world = World::new(1);
    world.apply(Step::Start);
    while world.now < RECHECK_QUICK_FOR_MS + 60_000 {
        world.apply(Step::Check(Answer::Proxy502));
        let due = world.client.recheck_look().due_ms.expect("due");
        world.now = due;
        world.apply(Step::Pass(0));
    }
    world.apply(Step::Check(Answer::Proxy502));
    let look = world.client.recheck_look();
    assert!(look.due_ms.unwrap() - look.now_ms > RECHECK_QUICK_MS, "in the long phase: {look:?}");
    world
}

/// C32 (the C31 round 2 review's MUST and LATER 2): in the series' long phase, the person
/// waiting asks the session's check at once; the same again within 15 s asks nothing but has
/// the series' next check due within 15 s of the last; after 15 s it asks again. A call with
/// nothing said of the person (the devices list asked) is automatic and asks nothing early.
#[test]
fn in_the_long_phase_the_person_waiting_asks_the_check_at_once() {
    let mut world = in_the_long_phase();
    // Half a minute after the series' last check, with its next minutes away.
    world.now += 30_000;
    world.apply(Step::OpenDevices);
    assert_eq!(world.asked_now, 0, "an automatic call waits for the series");
    world.apply(Step::Waiting);
    assert!(world.client.recheck_look().in_flight, "asked at once");
    let asked = world.now;
    world.apply(Step::Check(Answer::Proxy502));
    let look = world.client.recheck_look();
    assert!(look.due_ms.unwrap() <= asked + RECHECK_QUICK_MS, "the series at its quick spacing: {look:?}");
    world.now += 5_000;
    world.apply(Step::Waiting);
    assert_eq!(world.asked_now, 0, "not again within 15 s");
    assert!(world.client.recheck_look().due_ms.unwrap() <= asked + RECHECK_QUICK_MS);
    world.now = asked + RECHECK_QUICK_MS;
    world.apply(Step::Waiting);
    assert!(world.client.recheck_look().in_flight, "again after 15 s");
    // The server back: the check names the backend, and the session is verified.
    world.apply(Step::Check(Answer::Hello));
    assert!(world.client.app_session().unwrap().verified);
}

/// The person waiting, at `every` ms, for ten minutes, with the server not there: every check
/// fails as soon as it is asked. Gives the checks asked in the last ten minutes and the budget.
fn waiting_every(every: u64) -> (usize, usize) {
    let mut world = in_the_long_phase();
    let end = world.now + 11 * 60_000;
    let mut next = world.now;
    while world.now < end {
        if world.now >= next {
            world.apply(Step::Waiting);
            next = world.now + every;
        }
        while !world.hellos.is_empty() {
            world.apply(Step::Check(Answer::Proxy502));
        }
        world.apply(Step::Pass(500));
    }
    budget(&world)
}

/// C32 (the C31 round 2 review's LATER 2): the person's waiting brings the series to its quick
/// spacing without restarting its 2, 4, 8 s ramp, so it adds at most one check per 15 s. With
/// the person's ask restarting the series (C31 round 2's `Recheck::default()`), waiting every
/// 15 s asks about four checks per 15 s, and the budget finds it.
#[test]
fn the_person_waiting_adds_at_most_one_check_per_15_s() {
    for every in [RECHECK_QUICK_MS, 30_000, 60_000, RECHECK_QUICK_FOR_MS + 1_000, 5 * 60_000] {
        let (asked, allowed) = waiting_every(every);
        eprintln!("waiting every {} s: {asked} checks in ten minutes, {allowed} allowed", every / 1_000);
        assert!(asked <= allowed, "waiting every {every} ms: {asked} checks, {allowed} allowed");
    }
}

/// C34 (the C32 review's finding 5): an app with no line configured (Windows' debug build with
/// shared state off) drives the client with the line's clock all the same; after the person
/// waits, a later tick asks the session's check again. (Driven without the clock, the press's
/// due time was set on a clock that never moved, and nothing asked again.)
#[test]
fn with_no_line_configured_the_check_comes_again_after_the_person_waits() {
    let mut client = Client::default();
    let things = start_saved(&mut client, 10);
    let hello = things.iter().find_map(|thing| match thing {
        Do::Ask(ask) if ask.url.ends_with(proto::HELLO) => Some(ask.id),
        _ => None,
    }).expect("the start's check");
    let t0 = 5_000_000;
    let failed = Happened::Failed { ask: hello, failure: Failure { how: How::Connect, inside: None, permission: None } };
    client.happened_with_line(failed, t0, &given());
    let pressed = client.happened_with_line(Happened::Pressed(Press::WaitingForServer), t0 + 20_000, &given());
    let asked = |update: &LineUpdate| update.things.iter().find_map(|thing| match thing {
        Do::Ask(ask) if ask.url.ends_with(proto::HELLO) => Some(ask.id),
        _ => None,
    });
    let check = asked(&pressed).expect("the person waiting asks");
    client.happened_with_line(Happened::Failed { ask: check, failure: Failure { how: How::Connect, inside: None, permission: None } }, t0 + 20_100, &given());
    let ticked = client.happened_with_line(Happened::Tick, t0 + 20_000 + TICK_MS, &given());
    assert!(asked(&ticked).is_some(), "asked again on the tick");
}
