//! C27: a line that is not Ready is asked for again on the back-off, whatever came before
//! (P34's "a new account's line is never opened if its first attempt fails"), and a line that
//! keeps dying young backs off.

use super::*;

/// How an open can fail before Ready.
#[derive(Clone, Copy, Debug)]
enum Fails {
    /// The upgrade is answered 503.
    Refused,
    /// The socket is dropped after the upgrade.
    Dropped,
    /// Upgraded, and no Ready within `OPEN_WITHIN_MS`.
    Silent,
}

const FAILS: [Fails; 3] = [Fails::Refused, Fails::Dropped, Fails::Silent];

/// The open `permit` fails `how`, starting at `at`; returns when it failed and what that said.
fn fail(client: &mut Client, scope: AppScope, permit: LinePermit, at: u64, how: Fails) -> (u64, LineUpdate) {
    match how {
        Fails::Refused => {
            assert!(matches!(client.waits_for_line(permit, at), Some(LineSend::Upgrade(_))));
            (at, drive(client, at, LineEvent::Rejected { line: permit.line, status: 503, body: AnswerBody::new(Vec::new()) }))
        }
        Fails::Dropped => {
            upgrade(client, permit, at);
            (at, drive(client, at, LineEvent::Closed { line: permit.line }))
        }
        Fails::Silent => {
            upgrade(client, permit, at);
            let at = at + line::OPEN_WITHIN_MS;
            (at, drive(client, at, LineEvent::Tick { scope }))
        }
    }
}

/// The line is asked for again within the longest back-off after a failure at `at`.
fn asked_again(client: &mut Client, scope: AppScope, at: u64) -> bool {
    opens(&drive(client, at + line::REOPEN_MAX_MS, LineEvent::Tick { scope }))
}

fn steer(client: &mut Client, scope: AppScope) -> LinePermit {
    opening(&configure(client, scope, false, u64::MAX))
}

/// The states a first open can fail in. Each gives the client and the open about to fail.
fn shapes() -> Vec<(&'static str, Box<dyn Fn() -> (Client, AppScope, LinePermit, u64)>)> {
    vec![
        ("start-up with a saved sign-in, no Ready yet in this run", Box::new(|| {
            let mut client = Client::default();
            let scope = start(&mut client, 10, true);
            let permit = steer(&mut client, scope);
            (client, scope, permit, 1)
        })),
        ("an account Ready before in this run, its line lost", Box::new(|| {
            let mut client = Client::default();
            let scope = start(&mut client, 10, true);
            let permit = steer(&mut client, scope);
            ready(&mut client, permit, 1);
            let lost = drive(&mut client, 100, LineEvent::Closed { line: permit.line });
            let due = lost.next_ms.unwrap();
            let again = opening(&drive(&mut client, due, LineEvent::Tick { scope }));
            (client, scope, again, due)
        })),
        ("an account Ready before in this run, then the network down and up", Box::new(|| {
            let mut client = Client::default();
            let scope = start(&mut client, 10, true);
            let permit = steer(&mut client, scope);
            ready(&mut client, permit, 1);
            client.happened_with_line(Happened::Network { up: false }, 100, &given());
            let back = client.happened_with_line(Happened::Network { up: true }, 200, &given());
            let again = opening(&super::confirm(&mut client, 200, back));
            (client, scope, again, 200)
        })),
        ("an account Ready before in this run, then Offline and back", Box::new(|| {
            let mut client = Client::default();
            let scope = start(&mut client, 10, true);
            let permit = steer(&mut client, scope);
            ready(&mut client, permit, 1);
            client.happened_with_line(Happened::Offline(true), 100, &given());
            let back = client.happened_with_line(Happened::Offline(false), 200, &given());
            let again = opening(&super::confirm(&mut client, 200, back));
            (client, scope, again, 200)
        })),
        ("a sign-out and a sign-in as another account", Box::new(|| {
            let mut client = Client::default();
            let scope = start(&mut client, 10, true);
            let permit = steer(&mut client, scope);
            ready(&mut client, permit, 1);
            client.stop_with_line();
            let other = start(&mut client, 11, true);
            let permit = steer(&mut client, other);
            (client, other, permit, 200)
        })),
        ("after C25's settled reset (Ready 5 s, then lost)", Box::new(|| {
            let mut client = Client::default();
            let scope = start(&mut client, 10, true);
            let permit = steer(&mut client, scope);
            ready(&mut client, permit, 1);
            let lost = drive(&mut client, 1 + line::REOPEN_SETTLED_MS, LineEvent::Closed { line: permit.line });
            let due = lost.next_ms.unwrap();
            let again = opening(&drive(&mut client, due, LineEvent::Tick { scope }));
            (client, scope, again, due)
        })),
    ]
}

/// P34's fault, each shape and each way of failing: after the failure, the line is asked for
/// again within the back-off. Prints the table.
#[test]
fn a_first_open_that_fails_is_asked_for_again_whatever_came_before() {
    let mut never = Vec::new();
    for (name, shape) in shapes() {
        for how in FAILS {
            let (mut client, scope, permit, at) = shape();
            let (failed_at, _) = fail(&mut client, scope, permit, at, how);
            let again = asked_again(&mut client, scope, failed_at);
            eprintln!("{:<70} {how:?}: {}", name, if again { "asked for again" } else { "NEVER asked for again" });
            if !again {
                never.push(format!("{name} / {how:?}"));
            }
        }
    }
    assert!(never.is_empty(), "never asked for again: {never:#?}");
}

/// One step of the search over what the app, the person, the network and the server do.
#[derive(Clone, Copy, Debug)]
enum Step {
    /// Sign in as this account (signing out first), and want the line as the world does.
    Name(u64),
    /// Sign out.
    Retire,
    /// The open under way fails this way.
    OpenFails(Fails),
    /// Refused with this status and a body the client cannot read (a proxy's).
    Refused(u16),
    /// Refused with the server's own "busy, come back in this many seconds" (429).
    Busy(u64),
    /// Refused with the server's "this session has ended" (401): the person is signed out.
    SessionEnded,
    /// The open under way, or the Ready line, sends something that is not a frame.
    Malformed,
    /// The hello the client asked after a 404 is answered: with the live line, or without.
    Hello(bool),
    /// The open under way reaches Ready.
    OpenSucceeds,
    /// The Ready line is lost this long after its Ready.
    Lost(u64),
    /// A late Closed for a line that has already been replaced.
    Stale,
    /// The Ready line goes on this long (the server's heartbeats keep it heard).
    Hold(u64),
    /// One-host: a word on the Ready line (the first makes it judging), having seen what was
    /// written.
    Word,
    /// One-host: the oldest report the line was handed is written.
    Write,
    /// C30: the account's life moves (its history deleted on another device). The app goes on
    /// with the same session and hands the line nothing (Windows' `Driver::set_scope`).
    LifeMove,
    Offline(bool),
    Network(bool),
    /// The app wants the line (steering), or not.
    Wanted(bool),
    Reconnect,
    /// Time passes.
    Pass(u64),
    /// C37: the server answers the check owed after a failure at once (false), or only when a
    /// `Hello` step answers it (true).
    Slow(bool),
}

const STEPS: [Step; 41] = [
    Step::Slow(true), Step::Slow(false),
    Step::Name(10), Step::Name(11), Step::Retire,
    Step::OpenFails(Fails::Refused), Step::OpenFails(Fails::Dropped), Step::OpenFails(Fails::Silent),
    Step::Refused(401), Step::Refused(403), Step::Refused(404), Step::Busy(5), Step::Busy(45), Step::SessionEnded,
    Step::Malformed, Step::Hello(true), Step::Hello(false),
    Step::OpenSucceeds, Step::OpenSucceeds, Step::OpenSucceeds,
    Step::Lost(20), Step::Lost(6_000), Step::Lost(61_000), Step::Stale,
    Step::Offline(true), Step::Offline(false), Step::Network(false), Step::Network(true),
    Step::Wanted(false), Step::Wanted(true), Step::Reconnect, Step::Pass(700),
    Step::Hold(61_000), Step::Lost(6_000), Step::Pass(11 * 60_000),
    Step::Word, Step::Word, Step::Write, Step::Write, Step::LifeMove, Step::LifeMove,
];

/// What a one-host line is configured with: this device sounding activation 1.
fn sounding_report() -> LineReport {
    LineReport { act: line::Act::new(1), sounding: true, started_at_ms: Some(1), ..LineReport::default() }
}

/// The search's own model of whether the line is wanted, kept apart from the client's.
#[derive(Debug)]
struct Model {
    signed_in: bool,
    offline: bool,
    network: bool,
    wanted: bool,
    supported: bool,
    stranger: bool,
    /// The damping's count as the model keeps it, and when the last young death was.
    young: u32,
    young_at: u64,
}

impl Model {
    fn wants(&self) -> bool {
        self.signed_in && !self.offline && self.network && self.wanted && self.supported && !self.stranger
    }
}

struct World {
    client: Client,
    scope: Option<AppScope>,
    now: u64,
    model: Model,
    /// The open asked for and not yet failed or Ready, and whether it was upgraded.
    opening: Option<(LinePermit, bool)>,
    ready: Option<(LineId, u64)>,
    /// A line already replaced, for a stale callback.
    old: Option<LineId>,
    hello: Option<u64>,
    chance: Seeded,
    /// Two lines open or opening at once.
    twice: Option<String>,
    /// One-host mode: the line is configured with a report, and words come.
    host: bool,
    words: u64,
    /// Reports the line was handed and not yet written; the last report number written.
    sends: Vec<LinePermit>,
    written: u64,
    /// The phone's fault of 1 Dec: a life move answered with a configure and a quiet report.
    quiet_on_life: bool,
    /// What a life move changed about the line, if anything.
    life: Option<String>,
    /// C37: the owed check waits for a `Hello` step.
    slow: bool,
    random_stamps: bool,
}

impl World {
    fn new(seed: u64) -> Self {
        let model = Model { signed_in: false, offline: false, network: true, wanted: true, supported: true, stranger: false, young: 0, young_at: 0 };
        Self {
            client: Client::default(), scope: None, now: 1, model, opening: None, ready: None, old: None, hello: None,
            chance: Seeded(seed.wrapping_mul(0xD1B5_4A32_D192_ED03) | 1), twice: None,
            host: seed % 2 == 1, words: 0, sends: Vec::new(), written: 0, quiet_on_life: false, life: None, slow: false, random_stamps: false,
        }
    }

    /// A given with random bytes, so the back-off's spread is drawn.
    fn given(&mut self) -> Given {
        let mut bytes = [0; 32];
        for byte in &mut bytes {
            *byte = self.chance.below(256) as u8;
        }
        Given { random: Some(Random::new(bytes)), ..given() }
    }

    fn line(&mut self, event: LineEvent) -> LineUpdate {
        let given = self.given();
        let update = self.client.line_happened(event, self.now, &given);
        self.take(&update);
        self.answer_owed();
        update
    }

    fn happened(&mut self, event: Happened) -> LineUpdate {
        let given = self.given();
        let update = self.client.happened_with_line(event, self.now, &given);
        self.take(&update);
        self.answer_owed();
        update
    }

    fn stamp(&mut self, ours: BackendId, ordinary: Option<BackendId>) -> Option<BackendId> {
        if !self.random_stamps {
            return ordinary;
        }
        match self.chance.below(3) {
            0 => None,
            1 => Some(ours),
            _ => Some(BackendId::from_bytes([0x5a; 16])),
        }
    }

    fn upgrade(&mut self, permit: LinePermit, can_be_foreign: bool) -> bool {
        let Some(scope) = self.scope else { return false };
        if self.client.waits_for_line(permit, self.now).is_none() {
            return false;
        }
        let stamp = self.stamp(scope.backend, Some(scope.backend));
        let stamp = stamp.filter(|id| can_be_foreign || *id == scope.backend);
        match stamp {
            Some(backend) => {
                if backend != scope.backend {
                    self.model.stranger = true;
                }
                self.line(LineEvent::IdentifiedUpgrade { line: permit.line, backend });
                backend == scope.backend
            }
            None => {
                self.line(LineEvent::Upgraded { line: permit.line });
                true
            }
        }
    }

    /// C37: the check owed after a failure is answered at once by our server when it can be
    /// reached (the line's opening, or a refusal's verdict, waits for it); unreachable, it waits.
    fn answer_owed(&mut self) {
        if self.slow || self.model.offline || !self.model.network {
            return;
        }
        while let (Some(ask), Some(scope)) = (self.hello, self.scope) {
            let owed = !self.client.active_confirmed() && self.client.live.as_ref().is_some_and(|live| live.flight.iter().any(|flight| flight.id == ask && matches!(flight.what, Purpose::Verify { .. })));
            if !owed {
                return;
            }
            self.hello = None;
            let has = if self.model.supported { &[proto::HAS_ACCOUNTS, proto::HAS_LIVE][..] } else { &[proto::HAS_ACCOUNTS][..] };
            let stamp = self.stamp(scope.backend, None);
            let hello = proto::Hello::new(Version::parse("0.41.1").unwrap(), stamp.unwrap_or(scope.backend), SPEAKS, has).unwrap();
            if self.client.waits_for(ask) {
                self.model.stranger = stamp.is_some_and(|id| id != scope.backend);
            }
            let given = self.given();
            let update = self.client.happened_with_line(Happened::Answered {
                ask, status: 200, body: AnswerBody::new(hello.to_json().into_bytes()).with_backend(stamp),
            }, self.now, &given);
            self.take(&update);
            if self.model.signed_in && self.client.app_session().is_none() {
                self.model.signed_in = false;
                self.scope = None;
                self.hello = None;
            }
        }
    }

    fn take(&mut self, update: &LineUpdate) {
        for effect in &update.effects {
            match effect {
                LineEffect::Cancel { line } => {
                    if self.opening.is_some_and(|(permit, _)| permit.line == *line) {
                        self.opening = None;
                        self.old = Some(*line);
                    }
                    if self.ready.is_some_and(|(ready, _)| ready == *line) {
                        self.ready = None;
                        self.old = Some(*line);
                    }
                }
                LineEffect::Send { permit } => self.sends.push(*permit),
                LineEffect::Open { permit, .. } => {
                    self.sends.clear();
                    if self.opening.is_some() || self.ready.is_some() {
                        self.twice.get_or_insert(format!("an open while another line is open or opening: {permit:?}"));
                    }
                    self.opening = Some((*permit, false));
                }
                _ => {}
            }
        }
        for thing in &update.things {
            if let Do::Ask(ask) = thing && ask.url.ends_with(proto::HELLO) {
                self.hello = Some(ask.id);
            }
        }
    }

    fn configure(&mut self) {
        let Some(scope) = self.scope else { return };
        if self.host {
            self.line(LineEvent::Host(HostLineEvent::Configure {
                scope, sharing: false, eligible_until_ms: Some(u64::MAX), cursors: LineCursors::default(), report: sounding_report(),
            }));
            return;
        }
        self.line(LineEvent::Configure {
            scope, steering: self.model.wanted, sharing: false, eligible_until_ms: Some(u64::MAX), cursors: LineCursors::default(),
        });
    }

    fn reject(&mut self, status: u16, body: Vec<u8>) -> bool {
        let Some((permit, false)) = self.opening else { return false };
        assert!(self.client.waits_for_line(permit, self.now).is_some());
        let scope = self.scope.unwrap();
        let stamp = self.stamp(scope.backend, None);
        if stamp.is_some_and(|id| id != scope.backend) {
            self.model.stranger = true;
        }
        self.line(LineEvent::Rejected { line: permit.line, status, body: AnswerBody::new(body).with_backend(stamp) });
        true
    }

    /// Applies a step and keeps the model's damping: (the most the step may make the gap
    /// before a reopen it schedules, the gap it must make when a line died young).
    fn apply(&mut self, step: Step) -> (u64, Option<u64>) {
        let ready = self.ready;
        let watchdog = self.client.line_report_due();
        let most = self.act(step);
        let mut young = None;
        if let Some((line, since)) = ready && self.ready.is_none_or(|(now, _)| now != line) {
            let lived = self.now.saturating_sub(since);
            if lived >= line::REOPEN_STABLE_MS {
                // A line that held a minute clears the count, however it ended.
                self.model.young = 0;
            } else if watchdog.is_some_and(|due| self.now >= due) {
                // The client's own report watchdog closed it first: not counted (C28).
            } else if lived >= line::REOPEN_SETTLED_MS && matches!(step, Step::Lost(_) | Step::Malformed) {
                if self.now.saturating_sub(self.model.young_at) >= line::REOPEN_QUIET_MS {
                    self.model.young = 0;
                }
                self.model.young += 1;
                self.model.young_at = self.now;
                young = Some(line::REOPEN_FIRST_MS.saturating_mul(1 << (self.model.young - 1).min(16)).min(line::REOPEN_MAX_MS));
            }
        }
        (most, young)
    }

    fn act(&mut self, step: Step) -> u64 {
        let now = self.now;
        let mut most = line::REOPEN_MAX_MS;
        match step {
            Step::Name(account) => {
                self.client.stop_with_line();
                // The new sign-in confirms the server that the fixture last put at
                // this origin. Changing accounts does not change that server's offer.
                self.scope = Some(start(&mut self.client, account, self.model.supported));
                self.model = Model { signed_in: true, offline: false, network: true, stranger: false, young: 0, ..self.model };
                self.opening = None;
                self.ready = None;
                self.hello = None;
                self.configure();
            }
            Step::Retire => {
                self.client.stop_with_line();
                self.scope = None;
                self.hello = None;
                self.model = Model { signed_in: false, network: true, stranger: false, young: 0, ..self.model };
                self.opening = None;
                self.ready = None;
            }
            Step::OpenFails(how) => {
                let Some((permit, upgraded)) = self.opening else { return most };
                match how {
                    Fails::Refused if !upgraded => {
                        self.reject(503, Vec::new());
                    }
                    Fails::Refused | Fails::Dropped => {
                        if !upgraded {
                            self.upgrade(permit, false);
                        }
                        self.line(LineEvent::Closed { line: permit.line });
                    }
                    Fails::Silent => {
                        if !upgraded {
                            self.upgrade(permit, false);
                            self.opening = Some((permit, true));
                        }
                        self.now = now + line::OPEN_WITHIN_MS;
                        if let Some(scope) = self.scope {
                            self.line(LineEvent::Tick { scope });
                        }
                    }
                }
            }
            Step::Refused(status) => {
                if self.reject(status, b"<html>not the server</html>".to_vec()) {
                    most = line::REOPEN_REFUSED_MAX_MS;
                }
            }
            Step::Busy(seconds) => {
                let body = serde_json::to_vec(&Reply::<SignedOut>::Refused(Refusal::Busy { retry_after_seconds: account::Wait::new(seconds) })).unwrap();
                if self.reject(429, body) {
                    most = most.max(seconds * 1_000);
                }
            }
            Step::SessionEnded => {
                let body = serde_json::to_vec(&Reply::<SignedOut>::Refused(Refusal::NotSignedIn(NotSignedIn::SessionEnded))).unwrap();
                // (Obeyed once the owed check names our backend: answered at once above.)
                if self.reject(401, body) && self.client.app_session().is_none() {
                    self.model.signed_in = false;
                    self.scope = None;
                    self.hello = None;
                }
            }
            Step::Malformed => {
                let line = match (self.opening, self.ready) {
                    (Some((permit, true)), _) => permit.line,
                    (_, Some((line, _))) => line,
                    _ => return most,
                };
                self.line(LineEvent::Malformed { line });
            }
            Step::Hello(live) => {
                // (Offline, the client takes no answer: Offline is no to everything but a sign-out.)
                if self.model.offline || !self.model.network {
                    return most;
                }
                let (Some(ask), Some(scope)) = (self.hello.take(), self.scope) else { return most };
                let has = if live { &[proto::HAS_ACCOUNTS, proto::HAS_LIVE][..] } else { &[proto::HAS_ACCOUNTS][..] };
                let stamp = self.stamp(scope.backend, None);
                let hello = proto::Hello::new(Version::parse("0.41.1").unwrap(), stamp.unwrap_or(scope.backend), SPEAKS, has).unwrap();
                if self.client.waits_for(ask) {
                    self.model.stranger = stamp.is_some_and(|id| id != scope.backend);
                    if !self.model.stranger {
                        self.model.supported = live;
                    }
                }
                self.happened(Happened::Answered { ask, status: 200, body: AnswerBody::new(hello.to_json().into_bytes()).with_backend(stamp) });
                // C37: a "session ended" that waited for this check is obeyed now.
                if self.model.signed_in && self.client.app_session().is_none() {
                    self.model.signed_in = false;
                    self.scope = None;
                    self.hello = None;
                }
            }
            Step::OpenSucceeds => {
                let Some((permit, upgraded)) = self.opening else { return most };
                if !upgraded && !self.upgrade(permit, true) {
                    return most;
                }
                self.opening = None;
                let mut text = std::str::from_utf8(READY).unwrap().to_owned();
                if permit.line.line_generation != 1 {
                    let place = line::PlaceId::from_bytes([3 + permit.line.line_generation.min(250) as u8; 16]);
                    text = text.replace("01010101010101010101010101010101", &place.to_hex());
                }
                let update = self.line(LineEvent::Text { line: permit.line, body: AnswerBody::new(text.into_bytes()) });
                if update.effects.iter().any(|effect| matches!(effect, LineEffect::Ready { line, .. } if *line == permit.line)) {
                    self.ready = Some((permit.line, now));
                }
            }
            Step::Lost(age) => {
                let Some((line, since)) = self.ready else { return most };
                // The server's heartbeats keep the line heard meanwhile.
                let mut at = now;
                while at + 30_000 < since + age {
                    at += 30_000;
                    let update = super::text(&mut self.client, line, at, HEARTBEAT);
                    self.take(&update);
                }
                self.now = now.max(since + age);
                self.line(LineEvent::Closed { line });
            }
            Step::Hold(ms) => {
                let Some((line, _)) = self.ready else { return most };
                let mut at = now;
                while at + 30_000 <= now + ms {
                    at += 30_000;
                    let update = super::text(&mut self.client, line, at, HEARTBEAT);
                    self.take(&update);
                }
                self.now = now + ms;
                if let Some(scope) = self.scope {
                    self.line(LineEvent::Tick { scope });
                }
            }
            Step::Stale => {
                if let Some(line) = self.old {
                    self.line(LineEvent::Closed { line });
                }
            }
            Step::Offline(on) => {
                // Offline drops what was asked (the hello among it).
                if on {
                    self.hello = None;
                }
                let was_offline = self.client.app_session().is_some_and(|session| session.offline);
                self.happened(Happened::Offline(on));
                if self.scope.is_some() {
                    self.model.offline = on;
                }
                // C37 R4: Offline switched off resets the damping of young losses.
                if !on && was_offline {
                    self.model.young = 0;
                }
            }
            Step::Network(up) => {
                self.happened(Happened::Network { up });
                self.model.network = up;
            }
            // (A one-host app always wants its line.)
            Step::Wanted(_) if self.host => {}
            Step::Wanted(wanted) => {
                self.model.wanted = wanted;
                self.configure();
            }
            Step::Word => {
                let Some((line, _)) = self.ready.filter(|_| self.host) else { return most };
                self.words += 1;
                let word = ServerFrame::Host(line::Word { n: self.words, seen: self.written, device: None, act: None, away: false, car: false });
                let update = super::text(&mut self.client, line, now, word.encode().unwrap().bytes());
                self.take(&update);
            }
            Step::Write => {
                if self.sends.is_empty() {
                    return most;
                }
                let permit = self.sends.remove(0);
                if let Some(LineSend::Report { write, .. }) = self.client.waits_for_line(permit, now) {
                    self.written = write.seq;
                    self.line(LineEvent::Host(HostLineEvent::Written { permit }));
                }
            }
            Step::LifeMove => {
                let Some(scope) = self.scope else { return most };
                let old = scope;
                // What is due now is done first, so that what follows is the life move's alone.
                self.line(LineEvent::Tick { scope });
                let look = self.client.line_look();
                let before = (look.connection, look.reopen_at, self.client.line_host_look());
                self.client.move_life_for_test();
                let Some(scope) = self.client.app_session().map(|session| session.scope) else { return most };
                self.scope = Some(scope);
                let mut effects = Vec::new();
                if self.quiet_on_life && self.host {
                    let quiet = self.line(LineEvent::Host(HostLineEvent::Configure {
                        scope, sharing: false, eligible_until_ms: Some(u64::MAX), cursors: LineCursors::default(), report: LineReport::default(),
                    }));
                    effects.extend(quiet.effects);
                }
                effects.extend(self.line(LineEvent::Tick { scope }).effects);
                let look = self.client.line_look();
                let after = (look.connection, look.reopen_at, self.client.line_host_look());
                let moved = effects.iter().find(|effect| matches!(effect, LineEffect::Cancel { .. } | LineEffect::Open { .. } | LineEffect::Send { .. }));
                if after != before || moved.is_some() {
                    self.life.get_or_insert(format!("a life move changed the line: {before:?} -> {after:?}, {moved:?}"));
                }
                // C31 round 2 (B): a report the app sends still under the old life is taken,
                // and the line owes it.
                let judging = after.2.as_ref().is_some_and(|host| host.contains("Judging"));
                if self.host && judging && self.ready.is_some() {
                    let changed = LineReport { started_at_ms: Some(2 + self.words), ..sounding_report() };
                    let update = self.line(LineEvent::Host(HostLineEvent::Report { scope: old, report: changed }));
                    let owed = self.client.line_host_look().is_some_and(|host| !host.starts_with("None None"));
                    let sent = update.effects.iter().any(|effect| matches!(effect, LineEffect::Send { .. }));
                    if !owed && !sent {
                        self.life.get_or_insert("a report under the old life was lost".into());
                    }
                }
            }
            Step::Slow(slow) => {
                self.slow = slow;
                if !slow {
                    self.answer_owed();
                }
            }
            Step::Reconnect => {
                if let Some(scope) = self.scope {
                    self.line(LineEvent::Reconnect { scope });
                }
            }
            Step::Pass(ms) => {
                self.now = now + ms;
                if let Some(scope) = self.scope {
                    self.line(LineEvent::Tick { scope });
                }
            }
        }
        if self.ready.is_some_and(|(line, _)| !self.client.line_is_live(line, self.now)) {
            self.ready = None;
        }
        most
    }
}

/// The rule, after every step, against the search's own model: an account signed in and
/// wanting the line has a line open or opening, or a reopen scheduled between three quarters
/// of a second (or the server's own wait) and the step's ceiling away; nothing is open or
/// scheduled when the model says the line is not wanted; never two lines at once.
fn check(world: &World, before: Option<u64>, step: Step, (most, young): (u64, Option<u64>)) -> Result<(), String> {
    let look = world.client.line_look();
    let wants = world.model.wants();
    if let Some(twice) = &world.twice {
        return Err(twice.clone());
    }
    if let Some(life) = &world.life {
        return Err(life.clone());
    }
    if look.wanting != wants {
        return Err(format!("the client says wanted {}, the model {wants}: {:?} {look:?}", look.wanting, world.model));
    }
    // Held work and an opening waiting for confirmation have a current check or its paced wake.
    if look.waiting_for_check && !look.all_checks_scheduled {
        return Err(format!("something waits for a check, and none is out: {look:?}"));
    }
    // The app's next wake is never in the past: an app's clock that wakes for a due time and
    // finds it still due would run again at once (C37's walk: it spun with the lock held).
    if let Some(next) = world.client.next_line_ms().filter(|next| *next <= look.at_ms) {
        return Err(format!("the next wake {next} is not after now {}: {look:?}", look.at_ms));
    }
    if wants && look.connection.is_none() && !look.checking && look.reopen_at.is_none_or(|due| due <= look.at_ms) {
        return Err(format!("wanted, and nothing open or scheduled: {look:?}"));
    }
    if !wants && (look.connection.is_some() || look.reopen_at.is_some()) {
        return Err(format!("not wanted, yet open or scheduled: {look:?}"));
    }
    // (While the owed check stands in for a due opening, that due time was kept: it waits for
    // the check's answer, C37.)
    if let Some(due) = look.reopen_at.filter(|due| Some(*due) != before && !look.checking) {
        let least = match step {
            Step::Busy(seconds) => seconds * 1_000,
            _ => line::REOPEN_FIRST_MS * 3 / 4,
        };
        if due < look.at_ms + least {
            return Err(format!("a reopen sooner than the back-off allows: {look:?}"));
        }
        if due > look.at_ms + most {
            return Err(format!("a reopen later than the ceiling ({most} ms): {look:?}"));
        }
        // A line that came back whole and died young: exactly the damping's gap, less the spread.
        if let Some(gap) = young.filter(|_| world.model.wants())
            && !(look.at_ms + gap - gap / 4..=look.at_ms + gap).contains(&due)
        {
            return Err(format!("young death {} of the model: the gap should be {gap} ms: {look:?}", world.model.young));
        }
    }
    Ok(())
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

fn run(seed: u64, length: usize) -> Result<(), (Vec<Step>, String)> {
    run_as(seed, length, false)
}

fn run_as(seed: u64, length: usize, quiet_on_life: bool) -> Result<(), (Vec<Step>, String)> {
    let mut chance = Seeded(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut world = World::new(seed);
    world.quiet_on_life = quiet_on_life;
    world.random_stamps = true;
    let mut steps = Vec::new();
    for _ in 0..length {
        let step = STEPS[chance.below(STEPS.len())];
        steps.push(step);
        let before = world.client.line_look().reopen_at;
        let made = world.apply(step);
        check(&world, before, step, made).map_err(|why| (steps.clone(), why))?;
    }
    Ok(())
}

/// Replays fixed steps through the search's world and check.
fn replay(steps: &[Step]) -> Result<(), String> {
    let mut world = World::new(7);
    for (i, step) in steps.iter().enumerate() {
        let before = world.client.line_look().reopen_at;
        let made = world.apply(*step);
        check(&world, before, *step, made).map_err(|why| format!("step {i} {step:?}: {why}"))?;
    }
    Ok(())
}

/// C28, review 1, through the search's model: a line that held Ready a minute clears the
/// damping however it ends (Offline, the network, no longer wanted), and an old count is
/// forgotten after ten quiet minutes; so the first young death after either is followed in a
/// second, not after the old count's 2 to 60 seconds.
#[test]
fn the_damping_is_cleared_by_a_line_that_held_a_minute_however_it_ended_and_by_quiet() {
    use Step::*;
    let flaps = [Name(10), OpenSucceeds, Lost(6_000), Pass(700), OpenSucceeds, Lost(6_000), Pass(2_000), OpenSucceeds];
    for (name, end) in [
        ("Offline", vec![Offline(true), Offline(false)]),
        ("the network", vec![Network(false), Network(true)]),
        ("no longer wanted", vec![Wanted(false), Wanted(true)]),
    ] {
        let mut steps = flaps.to_vec();
        steps.extend([Hold(61_000)]);
        steps.extend(end);
        steps.extend([OpenSucceeds, Lost(6_000)]);
        replay(&steps).unwrap_or_else(|why| panic!("{name}: {why}"));
    }
    let mut steps = flaps.to_vec();
    steps.extend([Lost(6_000), Pass(11 * 60_000), OpenSucceeds, Lost(6_000)]);
    replay(&steps).unwrap_or_else(|why| panic!("quiet: {why}"));
}

/// The rule over random sequences of name, retire, opens that fail, are refused (readable or
/// not, busy, session ended) or succeed, the hello's answer, lost and malformed lines, stale
/// callbacks, Offline, the network, wanting the line or not, Reconnect and time passing, with
/// the back-off's random spread drawn. Run all `NEXUS_REOPEN_SEQUENCES` sequences (default
/// 20,000) of 40 steps. Only the enclosing gate step has a timeout, as for recheck.
#[test]
fn a_signed_in_account_that_wants_the_line_always_has_one_open_or_a_reopen_scheduled() {
    use std::io::Write;
    let sequences: u64 = std::env::var("NEXUS_REOPEN_SEQUENCES").ok().and_then(|v| v.parse().ok()).unwrap_or(20_000);
    let started = std::time::Instant::now();
    let mut ran = 0;
    for seed in 0..sequences {
        if let Err((steps, why)) = run(seed, 40) {
            panic!("seed {seed}: {why}\n  steps: {steps:?}");
        }
        ran += 1;
    }
    assert_eq!(ran, sequences, "the search was cut short by its time limit");
    // Write this measurement to the gate log even when libtest captures passing tests.
    let elapsed = started.elapsed().as_secs_f64();
    writeln!(std::io::stdout().lock(), "the reopen rule: {ran} sequences of 40 steps, no failure in {elapsed:.3}s").unwrap();
}

/// C27, the flap: a server (or proxy) that accepts and cuts ten seconds after Ready, again and
/// again. Before, each cut after C25 was followed by a reopen in a second, for ever (about one
/// every 11 s); now the gap grows while the lines keep dying within a minute, and a line that
/// lives a minute is followed by a reopen in a second again. A failure in between goes on
/// from where the damping left the series. Prints the numbers.
#[test]
fn a_line_that_keeps_dying_young_backs_off_and_one_that_lives_resets_it() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let mut permit = steer(&mut client, scope);
    let mut now = 1;
    let mut gaps = Vec::new();
    for _ in 0..8 {
        ready(&mut client, permit, now);
        let cut = now + 10_000;
        drive(&mut client, cut, LineEvent::Closed { line: permit.line });
        let due = client.line_look().reopen_at.unwrap();
        gaps.push(due - cut);
        now = due;
        permit = opening(&drive(&mut client, now, LineEvent::Tick { scope }));
    }
    eprintln!("cut 10 s after each Ready, the next reopen after (ms): {gaps:?}");
    assert_eq!(gaps, [1_000, 2_000, 4_000, 8_000, 16_000, 32_000, 60_000, 60_000]);

    // A line that lives a minute: back in a second, and the damping starts over.
    ready(&mut client, permit, now);
    text(&mut client, permit.line, now + line::HEARTBEAT_MS, HEARTBEAT);
    let cut = now + line::REOPEN_STABLE_MS;
    drive(&mut client, cut, LineEvent::Closed { line: permit.line });
    let due = client.line_look().reopen_at.unwrap();
    assert_eq!(due - cut, line::REOPEN_FIRST_MS);
    permit = opening(&drive(&mut client, due, LineEvent::Tick { scope }));
    ready(&mut client, permit, due);
    let cut = due + 10_000;
    drive(&mut client, cut, LineEvent::Closed { line: permit.line });
    let due = client.line_look().reopen_at.unwrap();
    assert_eq!(due - cut, line::REOPEN_FIRST_MS, "the first young death after one that lived");
    permit = opening(&drive(&mut client, due, LineEvent::Tick { scope }));
    ready(&mut client, permit, due);
    let cut = due + 10_000;
    drive(&mut client, cut, LineEvent::Closed { line: permit.line });
    let due = client.line_look().reopen_at.unwrap();
    assert_eq!(due - cut, 2_000, "the second");
    // The reopen fails before Ready (the server is restarting): the series goes on from there.
    permit = opening(&drive(&mut client, due, LineEvent::Tick { scope }));
    let (failed, _) = fail(&mut client, scope, permit, due, Fails::Dropped);
    assert_eq!(client.line_look().reopen_at.unwrap() - failed, 4_000);
}

/// C28, review 2: a refusal that will not change by itself (a proxy's 403 or a 401 the client
/// cannot read) backs off to fifteen minutes and is shown "unavailable"; a server that is down
/// (502) or busy stays within a minute (or its own wait); the person signed in stays signed in.
/// The server's own 401 (`session_ended`, a revoked or ended session) signs the person out
/// and is not retried. Prints the numbers.
#[test]
fn a_refusal_that_will_not_change_backs_off_to_fifteen_minutes_and_a_401_from_the_server_signs_out() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let mut permit = steer(&mut client, scope);
    let mut now = 1;
    let mut gaps = Vec::new();
    for status in [403, 401, 403, 403, 403, 403, 403, 403, 403, 403, 403, 403] {
        assert!(client.waits_for_line(permit, now).is_some());
        let refused = drive(&mut client, now, LineEvent::Rejected { line: permit.line, status, body: AnswerBody::new(b"<html>proxy</html>".to_vec()) });
        assert!(refused.things.is_empty() && client.app_session().is_some(), "still signed in");
        assert_eq!(client.line_look().connection, None);
        let due = refused.next_ms.unwrap();
        gaps.push((due - now) / 1_000);
        now = due;
        permit = opening(&drive(&mut client, now, LineEvent::Tick { scope }));
    }
    eprintln!("a refusal that will not change, the gaps (s): {gaps:?}");
    assert_eq!(gaps, [1, 2, 4, 8, 16, 32, 64, 128, 256, 512, 900, 900]);
    // The server down behind the proxy (502): back within a minute.
    assert!(client.waits_for_line(permit, now).is_some());
    let down = drive(&mut client, now, LineEvent::Rejected { line: permit.line, status: 502, body: AnswerBody::new(Vec::new()) });
    assert_eq!(down.next_ms.unwrap() - now, line::REOPEN_MAX_MS);
    assert!(down.effects.iter().any(|effect| matches!(effect, LineEffect::Show { status: LineStatus::Reopening, .. })));

    // The server's own 401: signed out, told, nothing retried.
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let permit = steer(&mut client, scope);
    assert!(client.waits_for_line(permit, 1).is_some());
    let body = serde_json::to_vec(&Reply::<SignedOut>::Refused(Refusal::NotSignedIn(NotSignedIn::SessionEnded))).unwrap();
    let ended = drive(&mut client, 1, LineEvent::Rejected { line: permit.line, status: 401, body: AnswerBody::new(body) });
    assert!(ended.things.iter().any(|step| matches!(step, Do::Show(shown) if shown.sign_in.state == SignInState::ForcedOut)));
    assert!(client.app_session().is_none());
    assert_eq!(ended.next_ms, None);
}

/// C30's bite, and C31's ruling: a one-host app that answers a life move with a configure
/// and a quiet report (the phone's fault of 1 Dec) was found at seed 73 (core owed the report
/// and sent it). On the same session a configure now keeps the line's report: harmless.
#[test]
fn a_life_move_answered_with_a_quiet_report_is_harmless() {
    for seed in 0..2_000 {
        if let Err((steps, why)) = run_as(seed, 40, true) {
            panic!("seed {seed}: {why}\n  steps: {steps:?}");
        }
    }
}

/// An account event without `at_ms`, at this wall clock (the phone with no line driver).
fn tick_by_wall(client: &mut Client, now: u64) -> String {
    let input = json!({"happened": {"event": {"tick": {}}, "given": {"now_ms": now}}});
    String::from_utf8(client.call_json(input.to_string().as_bytes())).unwrap()
}

/// C32 (the C31 round 2 review's LATER 4), an app with no line driver: the wall clock's whole
/// step is the line's time, never backwards. A sleep of an hour is an hour: the session's check
/// due during it is asked on waking. A correction forward cannot be told from a sleep, and is
/// taken as time too (the safe side: with no line, only that check can come due, once early).
#[test]
fn without_a_line_driver_a_sleep_is_the_time_it_was() {
    let mut client = Client::default();
    let things = start_saved(&mut client, 10);
    let hello = things.iter().find_map(|thing| match thing {
        Do::Ask(ask) if ask.url.ends_with(proto::HELLO) => Some(ask.id),
        _ => None,
    }).expect("the start's check");
    let t0 = given().now_ms;
    let failed = json!({"happened": {"event": {"failed": {"ask": hello, "failure": {"how": "connect"}}}, "given": {"now_ms": t0}}});
    client.call_json(failed.to_string().as_bytes());
    let before = client.line_clock();
    // An hour asleep: the check due two seconds after the failure is asked on waking.
    let woke = tick_by_wall(&mut client, t0 + 3_600_000);
    assert_eq!(client.line_clock(), before + 3_600_000, "an hour asleep is an hour");
    assert!(woke.contains("/nexus/api/hello"), "the check asked on waking: {woke}");
    // A correction back is no time; then the wall clock's steps again.
    let ahead = client.line_clock();
    tick_by_wall(&mut client, t0);
    assert_eq!(client.line_clock(), ahead, "backwards is no time");
    tick_by_wall(&mut client, t0 + 30_000);
    assert_eq!(client.line_clock(), ahead + 30_000);
    // A correction forward of a day is taken as a day.
    tick_by_wall(&mut client, t0 + 30_000 + 24 * 3_600_000);
    assert_eq!(client.line_clock(), ahead + 30_000 + 24 * 3_600_000);
}

/// C32 (LATER 4), an app with a line driver: its line events carry the line's clock, a sleep
/// included (it counts through suspend). An account event without `at_ms` does not move the
/// line's clock, so a wall correction forward of a day neither runs out a healthy line's
/// deadlines nor closes it; the driver's next event goes on from its own clock.
#[test]
fn with_a_line_driver_a_wall_correction_is_no_time_for_the_line() {
    let mut client = Client::default();
    let scope = start(&mut client, 10, true);
    let permit = opening(&configure(&mut client, scope, false, u64::MAX));
    ready(&mut client, permit, 1_000);
    drive(&mut client, 20_000, LineEvent::Tick { scope });
    let t0 = given().now_ms;
    let corrected = tick_by_wall(&mut client, t0 + 24 * 3_600_000);
    assert_eq!(client.line_clock(), 20_000, "the line's clock is the driver's");
    assert!(!corrected.contains("\"cancel\""), "the line is not closed: {corrected}");
    assert!(client.line_is_live(permit.line, 20_000));
    // A sleep: the driver's next event carries the time asleep (its clock counts through it).
    drive(&mut client, 20_000 + 3_600_000, LineEvent::Tick { scope });
    assert_eq!(client.line_clock(), 20_000 + 3_600_000, "a sleep comes with the driver's clock");
}
