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
            let again = opening(&client.happened_with_line(Happened::Network { up: true }, 200, &given()));
            (client, scope, again, 200)
        })),
        ("an account Ready before in this run, then Offline and back", Box::new(|| {
            let mut client = Client::default();
            let scope = start(&mut client, 10, true);
            let permit = steer(&mut client, scope);
            ready(&mut client, permit, 1);
            client.happened_with_line(Happened::Offline(true), 100, &given());
            let again = opening(&client.happened_with_line(Happened::Offline(false), 200, &given()));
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
    /// Sign in as this account (signing out of another first), and want the line.
    Name(u64),
    /// Sign out.
    Retire,
    /// The open under way fails this way.
    OpenFails(Fails),
    /// The open under way is refused with this status (not a 5xx).
    Refused(u16),
    /// The open under way reaches Ready.
    OpenSucceeds,
    /// The Ready line is lost this long after its Ready.
    Lost(u64),
    Offline(bool),
    Network(bool),
    /// The app wants the line (steering), or not.
    Wanted(bool),
    Reconnect,
    /// Time passes.
    Pass(u64),
}

const STEPS: [Step; 22] = [
    Step::Name(10), Step::Name(11), Step::Retire,
    Step::OpenFails(Fails::Refused), Step::OpenFails(Fails::Dropped), Step::OpenFails(Fails::Silent),
    Step::Refused(403), Step::Refused(404),
    Step::OpenSucceeds, Step::OpenSucceeds,
    Step::Lost(20), Step::Lost(6_000), Step::Lost(61_000),
    Step::Offline(true), Step::Offline(false), Step::Network(false), Step::Network(true),
    Step::Wanted(false), Step::Wanted(true), Step::Reconnect,
    Step::Pass(700), Step::Pass(20_000),
];

struct World {
    client: Client,
    scope: Option<AppScope>,
    now: u64,
    wanted: bool,
    /// The open asked for and not yet failed or Ready, and whether it was upgraded.
    opening: Option<(LinePermit, bool)>,
    ready: Option<(LineId, u64)>,
}

impl World {
    fn new() -> Self {
        Self { client: Client::default(), scope: None, now: 1, wanted: true, opening: None, ready: None }
    }

    fn take(&mut self, update: &LineUpdate) {
        for effect in &update.effects {
            match effect {
                LineEffect::Cancel { line } => {
                    if self.opening.is_some_and(|(permit, _)| permit.line == *line) {
                        self.opening = None;
                    }
                    if self.ready.is_some_and(|(ready, _)| ready == *line) {
                        self.ready = None;
                    }
                }
                LineEffect::Open { permit, .. } => self.opening = Some((*permit, false)),
                _ => {}
            }
        }
    }

    fn configure(&mut self) {
        let Some(scope) = self.scope else { return };
        let update = drive(&mut self.client, self.now, LineEvent::Configure {
            scope, steering: self.wanted, sharing: false, eligible_until_ms: Some(u64::MAX), cursors: LineCursors::default(),
        });
        self.take(&update);
    }

    fn tick(&mut self) {
        if let Some(scope) = self.scope {
            let update = drive(&mut self.client, self.now, LineEvent::Tick { scope });
            self.take(&update);
        }
    }

    fn apply(&mut self, step: Step) {
        let now = self.now;
        match step {
            Step::Name(account) => {
                if self.scope.is_some() {
                    self.client.stop_with_line();
                }
                self.scope = Some(start(&mut self.client, account, true));
                self.opening = None;
                self.ready = None;
                self.configure();
            }
            Step::Retire => {
                if self.scope.take().is_some() {
                    self.client.stop_with_line();
                }
                self.opening = None;
                self.ready = None;
            }
            Step::OpenFails(how) => {
                let Some((permit, upgraded)) = self.opening else { return };
                let scope = self.scope.unwrap();
                match how {
                    Fails::Refused if !upgraded => {
                        assert!(self.client.waits_for_line(permit, now).is_some());
                        let update = drive(&mut self.client, now, LineEvent::Rejected { line: permit.line, status: 503, body: AnswerBody::new(Vec::new()) });
                        self.take(&update);
                    }
                    Fails::Refused | Fails::Dropped => {
                        if !upgraded {
                            upgrade(&mut self.client, permit, now);
                        }
                        let update = drive(&mut self.client, now, LineEvent::Closed { line: permit.line });
                        self.take(&update);
                    }
                    Fails::Silent => {
                        if !upgraded {
                            upgrade(&mut self.client, permit, now);
                            self.opening = Some((permit, true));
                        }
                        self.now = now + line::OPEN_WITHIN_MS;
                        let _ = scope;
                        self.tick();
                    }
                }
                self.opening = self.opening.filter(|(open, _)| open.line != permit.line || matches!(how, Fails::Silent));
            }
            Step::Refused(status) => {
                let Some((permit, false)) = self.opening else { return };
                assert!(self.client.waits_for_line(permit, now).is_some());
                let update = drive(&mut self.client, now, LineEvent::Rejected { line: permit.line, status, body: AnswerBody::new(Vec::new()) });
                self.take(&update);
            }
            Step::OpenSucceeds => {
                let Some((permit, upgraded)) = self.opening.take() else { return };
                if upgraded {
                    let mut text = std::str::from_utf8(READY).unwrap().to_owned();
                    if permit.line.line_generation != 1 {
                        let place = line::PlaceId::from_bytes([3 + permit.line.line_generation.min(250) as u8; 16]);
                        text = text.replace("01010101010101010101010101010101", &place.to_hex());
                    }
                    let update = super::text(&mut self.client, permit.line, now, text.as_bytes());
                    self.take(&update);
                } else {
                    let update = ready(&mut self.client, permit, now);
                    self.take(&update);
                }
                self.ready = Some((permit.line, now));
            }
            Step::Lost(age) => {
                let Some((line, since)) = self.ready else { return };
                // The server's heartbeats keep the line heard meanwhile.
                let mut at = now;
                while at + 30_000 < since + age {
                    at += 30_000;
                    super::text(&mut self.client, line, at, HEARTBEAT);
                }
                self.now = now.max(since + age);
                let update = drive(&mut self.client, self.now, LineEvent::Closed { line });
                self.take(&update);
            }
            Step::Offline(on) => {
                let update = self.client.happened_with_line(Happened::Offline(on), now, &given());
                self.take(&update);
            }
            Step::Network(up) => {
                let update = self.client.happened_with_line(Happened::Network { up }, now, &given());
                self.take(&update);
            }
            Step::Wanted(wanted) => {
                self.wanted = wanted;
                self.configure();
            }
            Step::Reconnect => {
                if let Some(scope) = self.scope {
                    let update = drive(&mut self.client, now, LineEvent::Reconnect { scope });
                    self.take(&update);
                }
            }
            Step::Pass(ms) => {
                self.now = now + ms;
                self.tick();
            }
        }
        if self.ready.is_some_and(|(line, _)| !self.client.line_is_live(line, self.now)) {
            self.ready = None;
        }
    }
}

/// C27's rule, after every step: an account signed in and wanting the line always has a line
/// open or opening, or a reopen scheduled, no sooner than three quarters of a second away;
/// nothing is open or scheduled when signed out, Offline, without the network, or not wanted.
fn check(world: &World, before: Option<u64>) -> Result<(), String> {
    let look = world.client.line_look();
    if look.wanting && look.connection.is_none() && look.reopen_at.is_none_or(|due| due <= look.at_ms) {
        return Err(format!("wanted, and nothing open or scheduled: {look:?}"));
    }
    if !look.wanting && (look.connection.is_some() || look.reopen_at.is_some()) {
        return Err(format!("not wanted, yet open or scheduled: {look:?}"));
    }
    if let Some(due) = look.reopen_at.filter(|due| Some(*due) != before)
        && due < look.at_ms + line::REOPEN_FIRST_MS * 3 / 4
    {
        return Err(format!("a reopen sooner than the back-off allows: {look:?}"));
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
    let mut chance = Seeded(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut world = World::new();
    let mut steps = Vec::new();
    for _ in 0..length {
        let step = STEPS[chance.below(STEPS.len())];
        steps.push(step);
        let before = world.client.line_look().reopen_at;
        world.apply(step);
        check(&world, before).map_err(|why| (steps.clone(), why))?;
    }
    Ok(())
}

/// The rule over random sequences of name, retire, opens that fail or succeed, lost lines,
/// Offline, the network, wanting the line or not, Reconnect and time passing. The search stops
/// at `NEXUS_REOPEN_SEQUENCES` sequences (default 20,000) of 40 steps, or 60 seconds.
#[test]
fn a_signed_in_account_that_wants_the_line_always_has_one_open_or_a_reopen_scheduled() {
    let sequences: u64 = std::env::var("NEXUS_REOPEN_SEQUENCES").ok().and_then(|v| v.parse().ok()).unwrap_or(20_000);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let mut ran = 0;
    for seed in 0..sequences {
        if std::time::Instant::now() >= deadline {
            break;
        }
        if let Err((steps, why)) = run(seed, 40) {
            panic!("seed {seed}: {why}\n  steps: {steps:?}");
        }
        ran += 1;
    }
    eprintln!("the reopen rule: {ran} sequences of 40 steps, no failure");
    assert_eq!(ran, sequences, "the search was cut short by its time limit");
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
        let due = drive(&mut client, cut, LineEvent::Closed { line: permit.line }).next_ms.unwrap();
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
    let due = drive(&mut client, cut, LineEvent::Closed { line: permit.line }).next_ms.unwrap();
    assert_eq!(due - cut, line::REOPEN_FIRST_MS);
    permit = opening(&drive(&mut client, due, LineEvent::Tick { scope }));
    ready(&mut client, permit, due);
    let cut = due + 10_000;
    let due = drive(&mut client, cut, LineEvent::Closed { line: permit.line }).next_ms.unwrap();
    assert_eq!(due - cut, line::REOPEN_FIRST_MS, "the first young death after one that lived");
    permit = opening(&drive(&mut client, due, LineEvent::Tick { scope }));
    ready(&mut client, permit, due);
    let cut = due + 10_000;
    let due = drive(&mut client, cut, LineEvent::Closed { line: permit.line }).next_ms.unwrap();
    assert_eq!(due - cut, 2_000, "the second");
    // The reopen fails before Ready (the server is restarting): the series goes on from there.
    permit = opening(&drive(&mut client, due, LineEvent::Tick { scope }));
    let (failed, update) = fail(&mut client, scope, permit, due, Fails::Dropped);
    assert_eq!(update.next_ms.unwrap() - failed, 4_000);
}
