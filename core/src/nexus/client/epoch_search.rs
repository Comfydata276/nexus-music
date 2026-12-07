//! Seeded transport search and directed regression cases. All credentials and
//! addresses are fixtures.

use super::*;

const OTHER: &str = "https://other.invalid";

fn rig() -> Rig {
    let mut rig = Rig::new(DeviceKind::Pc);
    rig.client.advance_line_clock(rig.now);
    rig.confirm = false;
    rig
}

fn pass(rig: &mut Rig, ms: u64) -> Vec<Do> {
    rig.now += ms;
    let given = rig.given();
    let update = rig.client.happened_with_line(Happened::Wake, rig.now, &given);
    assert!(update.next_ms.is_none_or(|wake| wake > rig.now), "P5: {:?}", update.next_ms);
    rig.take(update.things)
}

fn reply(rig: &mut Rig, id: u64, (status, body): (u16, Vec<u8>), stamp: Option<BackendId>) -> Vec<Do> {
    rig.happen_lined(Happened::Answered { ask: id, status, body: AnswerBody::new(body).with_backend(stamp) })
}

fn check(rig: &mut Rig) -> u64 {
    pass(rig, HELLO_FLOOR_MS + 1);
    let out = rig.happen_lined(Happened::Look { origin: NEXUS.to_owned() });
    ask_to(&out, proto::HELLO).id
}

fn hello_at(out: &[Do], origin: &str) -> Option<u64> {
    asks(out).iter().find(|ask| ask.url == format!("{origin}{}", proto::HELLO)).map(|ask| ask.id)
}

#[test]
fn an_undispatched_check_expires_and_another_origin_survives_line_end() {
    let mut rig = rig();
    let mut kept = kept_signed_in(4);
    let mut b = old_note(78);
    b.nexus = OTHER.to_owned();
    kept.notes.push(b);
    let start = rig.start(kept);
    let a = hello_at(&start, NEXUS).unwrap();
    let b = hello_at(&start, OTHER).unwrap();
    reply(&mut rig, a, hello_from(backend(), &["accounts", proto::HAS_LIVE]), Some(backend()));
    let out = reply(&mut rig, b, hello(), Some(backend()));
    let tell = ask_to(&out, account::SIGN_OUT).id;
    rig.happen_lined(Happened::Failed { ask: tell, failure: Failure { how: How::Connect, inside: None, permission: None } });
    pass(&mut rig, HELLO_FLOOR_MS + 1);
    let out = rig.happen_lined(Happened::Network { up: true });
    let b = hello_at(&out, OTHER).unwrap();
    let scope = rig.client.app_session().unwrap().scope;
    let given = rig.given();
    let update = rig.client.line_happened(LineEvent::Configure {
        scope, steering: true, sharing: false, eligible_until_ms: Some(u64::MAX), cursors: LineCursors::default(),
    }, rig.now, &given);
    let permit = update.effects.iter().find_map(|effect| match effect {
        LineEffect::Open { permit, .. } => Some(*permit),
        _ => None,
    }).unwrap();
    assert!(rig.client.waits_for_line(permit, rig.now).is_some());
    rig.client.line_happened(LineEvent::IdentifiedUpgrade { line: permit.line, backend: backend() }, rig.now, &given);
    rig.client.line_happened(LineEvent::Text {
        line: permit.line, body: AnswerBody::new(include_bytes!("../../../tests/fixtures/line/end.json").to_vec()),
    }, rig.now, &given);
    assert!(rig.client.app_session().is_none());
    assert!(rig.client.knows_ask(b), "P4: another origin's check stays registered");
    pass(&mut rig, HELLO_WITHIN_MS + DISPATCH_ROOM_MS + 1);
    assert!(!rig.client.knows_ask(b), "P6: an undispatched check must expire");
}

#[test]
fn note_settlement_uses_the_reply_header_or_one_fresh_hello() {
    for stamp in [None, Some(backend()), Some(stranger())] {
        for old in [false, true] {
            let mut rig = rig();
            let start = rig.start(Kept { notes: vec![old_note(77)], ..Kept::default() });
            let verify = hello_at(&start, NEXUS).unwrap();
            let out = reply(&mut rig, verify, hello(), stamp.filter(|id| *id == backend()));
            let tell = ask_to(&out, account::SIGN_OUT).id;
            assert!(rig.client.grant_ask(tell, rig.now));
            if old {
                rig.happen_lined(Happened::TransportChanged);
            }
            let out = reply(&mut rig, tell, session_ended(), stamp);
            assert_eq!(forgets(&out), if stamp == Some(backend()) { vec![note_forget(77)] } else { Vec::new() });
            if stamp == Some(stranger()) {
                assert!(!rig.client.live.as_ref().unwrap().notes.is_empty());
            } else if stamp.is_none() {
                let out = pass(&mut rig, HELLO_FLOOR_MS + 1);
                let fresh = hello_at(&out, NEXUS).unwrap();
                let out = reply(&mut rig, fresh, hello(), None);
                assert_eq!(forgets(&out), vec![note_forget(77)]);
            }
        }
    }
}

#[test]
fn a_quiet_unlinked_origin_cannot_grant_a_queued_credential() {
    let mut rig = rig();
    let out = rig.start_verified(kept_signed_in(4));
    let list = ask_to(&out, account::LIST_DEVICES).id;
    reply(&mut rig, list, devices_body(4, vec![this_device()]), Some(backend()));
    pass(&mut rig, 300_001);
    let out = rig.happen_lined(Happened::Pressed(Press::OpenDevices));
    let check = hello_at(&out, NEXUS).unwrap();
    assert_eq!(asks_to(&out, account::LIST_DEVICES), 0);
    let out = reply(&mut rig, check, hello(), Some(backend()));
    let new = ask_to(&out, account::LIST_DEVICES).id;
    assert!(rig.client.grant_ask(new, rig.now));
    assert!(!rig.client.grant_ask(list, rig.now));
}

#[test]
fn the_first_http_write_observes_an_opening_deadline_before_the_timer_turn() {
    let mut rig = rig();
    let start = rig.start(kept_signed_in(4));
    let hello = hello_at(&start, NEXUS).unwrap();
    let out = reply(&mut rig, hello, hello_from(backend(), &["accounts", proto::HAS_LIVE]), Some(backend()));
    let list = ask_to(&out, account::LIST_DEVICES).id;
    let scope = rig.client.app_session().unwrap().scope;
    let given = rig.given();
    let update = rig.client.line_happened(LineEvent::Configure {
        scope, steering: true, sharing: false, eligible_until_ms: Some(u64::MAX), cursors: LineCursors::default(),
    }, rig.now, &given);
    let deadline = update.effects.iter().find_map(|effect| match effect {
        LineEffect::Open { deadline_ms, .. } => Some(*deadline_ms),
        _ => None,
    }).unwrap();
    assert!(rig.client.grant_ask(list, deadline - 1));
    assert!(!rig.client.grant_ask(list, deadline));
}

#[test]
fn epoch_fences_signed_in_and_note_writes_independently() {
    let mut traversed = 0;
    for stamped in [false, true] {
        for selector in 0..64 {
            let mut rig = rig();
            let mut kept = kept_signed_in(4);
            let mut note = old_note(78);
            note.nexus = OTHER.to_owned();
            note.backend_id = stranger().to_hex();
            kept.notes.push(note);
            let start = rig.start(kept);
            let checks = [hello_at(&start, NEXUS).unwrap(), hello_at(&start, OTHER).unwrap()];
            let ids = [backend(), stranger()];
            let mut queued = [0; 2];
            for index in if selector & 1 == 0 { [0, 1] } else { [1, 0] } {
                let backend = ids[index];
                let out = reply(&mut rig, checks[index], hello_from(backend, &["accounts"]), stamped.then_some(backend));
                queued[index] = ask_to(&out, if index == 0 { account::LIST_DEVICES } else { account::SIGN_OUT }).id;
            }

            // Independently track which origin the injected boundary invalidates.
            // The other origin still has authority unless the actual device changes.
            let global = selector & 2 != 0;
            let written_before = selector & 4 != 0;
            if written_before {
                for id in queued {
                    assert!(rig.client.grant_ask(id, rig.now));
                }
            }
            if global {
                let boundary = match (selector >> 3) & 3 {
                    0 => Happened::TransportChanged,
                    1 => Happened::Offline(true),
                    2 => Happened::Network { up: false },
                    _ => {
                        rig.happen_lined(Happened::Offline(true));
                        Happened::Offline(false)
                    }
                };
                rig.happen_lined(boundary);
            } else {
                let verifying = check(&mut rig);
                rig.happen_lined(Happened::Failed {
                    ask: verifying, failure: Failure { how: How::Connect, inside: None, permission: None },
                });
            }
            assert!(!rig.client.grant_ask(queued[0], rig.now), "P1: the active origin changed");
            if written_before {
                // C61 (K10): a grant is a one-use permit.
                assert!(!rig.client.grant_ask(queued[1], rig.now), "K10: a second grant is refused");
            } else {
                assert_eq!(rig.client.grant_ask(queued[1], rig.now), !global, "P1: note origin independence");
            }

            // A stamped settlement of a granted write may settle at either epoch.
            // An unstamped settlement waits for a fresh check of its own origin.
            for index in if selector & 32 == 0 { [0, 1] } else { [1, 0] } {
                let backend = ids[index];
                let out = if written_before || (index == 1 && !global) {
                    reply(&mut rig, queued[index], session_ended(), stamped.then_some(backend))
                } else {
                    rig.happen_lined(Happened::AskCancelled { ask: queued[index] })
                };
                let expected_forget = stamped && (written_before || (index == 1 && !global));
                assert_eq!(forgets(&out).len(), usize::from(expected_forget), "P2: epoch verdict {selector}");
                assert!(!rig.client.knows_ask(queued[index]), "P6: old call retired");
            }
            pass(&mut rig, HELLO_WITHIN_MS + DISPATCH_ROOM_MS + 1);
            traversed += 1;
        }
    }
    eprintln!("two-origin stamped/unstamped write and reply replays: {traversed}");
}

const ORIGINS: [&str; 2] = [NEXUS, OTHER];
const RESUME: Happened = Happened::TransportChanged;

fn address(origin: &str) -> &str {
    origin.strip_prefix("https://").unwrap()
}

fn change_password() -> Press {
    Press::ChangePassword {
        current: Typed::new(PASSWORD),
        new: Typed::new("another long password"),
        again: Typed::new("another long password"),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Call {
    Hello, SignIn, Devices, Password, ForceOut, App(u64), Note, Other,
}

#[derive(Clone, Copy, Debug)]
struct Wire {
    id: u64,
    call: Call,
    origin: usize,
    target: Option<BackendId>,
    issued: u64,
    written: Option<u64>,
}

#[derive(Default)]
struct Origin {
    epoch: u64,
    confirmed: Option<BackendId>,
    heard_at: u64,
    pending_ending: Option<Call>,
    hellos: std::collections::VecDeque<u64>,
}

impl Origin {
    fn boundary(&mut self) {
        self.epoch += 1;
        self.confirmed = None;
        self.pending_ending = None;
    }
}

struct RandomSteps(u64);

impl RandomSteps {
    fn pick(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

struct Search {
    rig: Rig,
    rng: RandomSteps,
    origins: [Origin; 2],
    wire: Vec<Wire>,
    line: Option<LinePermit>,
    legacy_line: bool,
    online: bool,
    offline: bool,
    next_request: u64,
    history: Vec<String>,
    errors: Vec<(&'static str, String)>,
    covered: [usize; 9],
    /// C61 (K9): late answers with no stamp the machine parked, by call and origin, each owed
    /// exactly one resolution after its origin's check (or that check's failure).
    parked: Vec<(Call, usize)>,
    /// How many results each app call has been given.
    results: std::collections::BTreeMap<u64, usize>,
}

impl Search {
    fn new(seed: u64) -> Self {
        Self {
            rig: rig(), rng: RandomSteps(seed.wrapping_mul(0x9e3779b97f4a7c15)),
            origins: Default::default(), wire: Vec::new(), line: None, legacy_line: false,
            online: true, offline: false, next_request: 0,
            history: Vec::new(), errors: Vec::new(), covered: [0; 9],
            parked: Vec::new(), results: std::collections::BTreeMap::new(),
        }
    }

    /// K9: whether the machine holds a parked answer for this call at this origin.
    fn parked_in_machine(&self, call: Call, origin: usize) -> bool {
        self.rig.client.live.as_ref().is_some_and(|live| live.late.iter().any(|late| {
            canonical(&late.origin) == canonical(ORIGINS[origin]) && late.deed.as_ref().is_some_and(|parked| match (call, &parked.what) {
                (Call::App(request), Purpose::App { request: asked, .. }) => request == *asked && !parked.caller_gone,
                (Call::Password, Purpose::ChangePassword) | (Call::ForceOut, Purpose::ForceOut { .. }) => true,
                _ => false,
            })
        }))
    }

    /// K9: after every step: each app call has at most one result; a parked answer the machine
    /// no longer holds was resolved in this step, exactly once.
    fn settle_parked(&mut self, out: &[Do]) {
        for thing in out {
            if let Do::AppResult { request, .. } = thing {
                *self.results.entry(*request).or_default() += 1;
            }
        }
        let many = self.results.values().any(|count| *count > 1);
        self.check(!many, "K9 one result per app call");
        let parked = std::mem::take(&mut self.parked);
        for (call, origin) in parked {
            if self.parked_in_machine(call, origin) {
                self.parked.push((call, origin));
                continue;
            }
            let shown = self.rig.shown.clone();
            let flying = |what: fn(&Purpose) -> bool| self.rig.client.live.as_ref().is_some_and(|live| live.waiting(what));
            let resolved = match call {
                Call::App(request) => out.iter().filter(|thing| matches!(thing, Do::AppResult { request: given, .. } if *given == request)).count() == 1
                    || self.rig.client.app_session().is_none(),
                Call::Password => shown.is_some_and(|shown| shown.password.state != PasswordState::Working)
                    || flying(|what| matches!(what, Purpose::ChangePassword)),
                Call::ForceOut => shown.is_some_and(|shown| shown.devices.rows.iter().all(|row| row.id != 9 || !row.working))
                    || flying(|what| matches!(what, Purpose::ForceOut { .. })),
                _ => true,
            };
            self.check(resolved, "K9 a parked answer is resolved exactly once after its check");
        }
    }

    fn check(&mut self, ok: bool, property: &'static str) {
        if !ok && !self.errors.iter().any(|(seen, _)| *seen == property) {
            self.errors.push((property, self.history.join(" → ")));
        }
    }

    fn start(&mut self, shape: usize) {
        self.history.push(format!("start {shape}"));
        let mut kept = match shape {
            0 => Kept::default(),
            _ => kept_signed_in(4),
        };
        if shape == 1 {
            kept.saved.as_mut().unwrap().session = None;
            kept.saved.as_mut().unwrap().sign_out = None;
        }
        let mut note = old_note(78);
        note.nexus = OTHER.to_owned();
        note.backend_id = stranger().to_hex();
        kept.notes = vec![old_note(77), note];
        let out = self.rig.start(kept);
        self.take(&out, &[]);
    }

    fn take(&mut self, out: &[Do], effects: &[LineEffect]) {
        for ask in asks(out) {
            let origin = usize::from(ask.url.starts_with(OTHER));
            let path = ask.url.strip_prefix(ORIGINS[origin]).unwrap();
            let call = match path {
                proto::HELLO => Call::Hello,
                account::SIGN_IN => Call::SignIn,
                account::LIST_DEVICES => Call::Devices,
                account::CHANGE_PASSWORD => Call::Password,
                account::FORCE_OUT => Call::ForceOut,
                account::SIGN_OUT => Call::Note,
                _ => ask.app_request.map_or(Call::Other, Call::App),
            };
            let target = self.rig.client.live.as_ref().unwrap().flight.iter()
                .find(|flight| flight.id == ask.id).unwrap().expected;
            if call == Call::Hello {
                self.check(ask.authorization.is_none() && ask.body.is_none(), "P1 public hello");
                let times = &mut self.origins[origin].hellos;
                let now = self.rig.now;
                times.retain(|&at| now - at < 60_000);
                let paced = times.len() < 60 && times.back().is_none_or(|&at| now - at >= 1_000);
                times.push_back(now);
                self.check(paced, "P3 paced hello");
            }
            self.wire.push(Wire {
                id: ask.id, call, origin, target, issued: self.origins[origin].epoch, written: None,
            });
        }
        for effect in effects {
            match effect {
                LineEffect::Open { permit, .. } => {
                    self.line = Some(*permit);
                    self.legacy_line = false;
                }
                LineEffect::Cancel { line } if self.line.is_some_and(|permit| permit.line == *line) => {
                    self.line = None;
                    self.legacy_line = false;
                }
                _ => {}
            }
        }
        let now = self.rig.now;
        let next = self.rig.client.next_line_ms();
        self.check(next.is_none_or(|wake| wake > now), "P5 future wake");
        for origin in ORIGINS {
            let client = &self.rig.client;
            let state = client.origins.get(origin);
            let held = client.live.as_ref().is_some_and(|live| live.flight.iter().any(|flight| {
                flight.held.is_some() && flight.origin == origin
            }) || live.late.iter().any(|late| canonical(&late.origin) == canonical(origin)));
            let current = state.and_then(|state| state.hello).is_some_and(|(id, until)| {
                until > now && client.live.as_ref().unwrap().flight.iter().any(|flight| {
                    flight.id == id && flight.epoch == client.epoch(origin)
                })
            });
            let check_due = state.and_then(|state| state.verify_due).is_some_and(|due| {
                let at = due.max(state.unwrap().next_hello).max(state.unwrap().hello.map_or(0, |(_, until)| until));
                at > now && next.is_some_and(|wake| wake <= at)
            });
            let active = client.active_origin() == Some(origin);
            let opening_waits = active && client.open_awaits_confirmation();
            let series_due = active && client.recheck_due().is_some_and(|due| {
                due > now && next.is_some_and(|wake| wake <= due)
            });
            self.check(!(held || opening_waits) || current || check_due || series_due,
                "P4 held work has a current check or future wake");
        }
    }

    fn event(&mut self, event: Happened) -> Vec<Do> {
        self.history.push(format!("{event:?}"));
        let given = self.rig.given();
        let update = self.rig.client.happened_with_line(event, self.rig.now, &given);
        let things = self.rig.take(update.things);
        self.take(&things, &update.effects);
        self.settle_parked(&things);
        things
    }

    fn line(&mut self, event: LineEvent) -> Vec<Do> {
        self.history.push(format!("{event:?}"));
        let given = self.rig.given();
        let update = self.rig.client.line_happened(event, self.rig.now, &given);
        let things = self.rig.take(update.things);
        self.take(&things, &update.effects);
        things
    }

    fn write(&mut self, index: usize) -> bool {
        let ask = self.wire[index];
        let model = &self.origins[ask.origin];
        let epoch = model.epoch;
        let allowed = self.online && !self.offline && ask.issued == model.epoch
            && ask.target.is_none_or(|expected| model.confirmed == Some(expected));
        let granted = self.rig.client.grant_ask(ask.id, self.rig.now);
        self.history.push(format!("grant {:?} {}: {granted}", ask.call, ask.id));
        self.check(!granted || allowed || ask.call == Call::Hello, "P1 only current confirmed writes");
        if granted {
            self.wire[index].written = Some(epoch);
        }
        self.take(&[], &[]);
        granted
    }

    fn deliver(&mut self, index: usize) {
        if self.wire[index].written.is_none() && !self.write(index) {
            let ask = self.wire.swap_remove(index);
            self.event(Happened::AskCancelled { ask: ask.id });
            self.check(!self.rig.client.knows_ask(ask.id), "P6 cancelled ask retired");
            return;
        }
        let ask = self.wire.swap_remove(index);
        let ours = ask.target.unwrap_or_else(|| self.origins[ask.origin].confirmed.unwrap_or(backend()));
        let other = if ours == backend() { stranger() } else { backend() };
        let stamp = match self.rng.pick(5) { 0 => None, 1 => Some(other), _ => Some(ours) };
        let ending = self.rng.pick(7) == 0 && !matches!(ask.call, Call::Hello | Call::SignIn | Call::Other);
        let current = ask.written == Some(self.origins[ask.origin].epoch);
        let live = self.rig.client.knows_ask(ask.id);
        let signed_before = self.rig.client.app_session().is_some();
        let (status, body) = if ending {
            session_ended()
        } else {
            match ask.call {
                Call::Hello => hello_from(stamp.unwrap_or(ours), &["accounts", proto::HAS_LIVE]),
                Call::SignIn => signed_in_body(4),
                Call::Devices => devices_body(4, vec![this_device(), device(9, Some(90), false)]),
                Call::Password => done(PasswordChanged {}, receipt(4)),
                Call::ForceOut => done(ForcedOut { music_cut_off: false }, receipt(4)),
                Call::Note => done(SignedOut {}, receipt_full(ours, account(), 1, 1, 4)),
                _ => refused(Refusal::Busy { retry_after_seconds: Wait::new(2) }),
            }
        };
        self.history.push(format!("deliver {:?} {} after boundary={} stamp={stamp:?} ending={ending}", ask.call, ask.id, !current));
        let model = &mut self.origins[ask.origin];
        let pending = model.pending_ending;
        if live && ask.call == Call::Hello && current {
            model.confirmed = Some(stamp.unwrap_or(ours));
            model.heard_at = self.rig.now;
        } else if live && (stamp == Some(other) || (stamp.is_none() && (ending || ask.call == Call::Note))) {
            model.boundary();
            if stamp.is_none() {
                model.pending_ending = Some(ask.call);
            }
        } else if live && current && ask.target.is_some() {
            model.heard_at = self.rig.now;
        }
        let out = self.event(Happened::Answered { ask: ask.id, status, body: AnswerBody::new(body).with_backend(stamp) });
        self.check(!self.rig.client.knows_ask(ask.id), "P6 answered ask retired");
        if !live {
            self.check(forgets(&out).is_empty(), "P2 retired answer cannot forget");
            return;
        }
        if forgets(&out).contains(&Forget::Saved) {
            let authorized = (ending && stamp == Some(ours))
                || (ask.call == Call::Hello && current && stamp != Some(other)
                    && pending.is_some_and(|call| call != Call::Note));
            self.check(authorized, "P2 saved state requires own stamp or fresh matching hello");
            self.origins[ask.origin].boundary();
        }
        if stamp == Some(other) && !matches!(ask.call, Call::Hello) {
            self.check(forgets(&out).is_empty(), "P2 foreign answer cannot forget");
            match ask.call {
                Call::Password if current => {
                    self.covered[0] += 1;
                    self.check(self.rig.shown().password.state == PasswordState::CantReach, "M2 foreign password settles caller");
                }
                Call::SignIn if current => {
                    self.covered[1] += 1;
                    self.check(self.rig.shown().sign_in.state != SignInState::Working, "M2 foreign sign-in settles caller");
                }
                Call::App(request) => self.check(app_result(&out, request).is_some(), "M2 foreign app settles caller"),
                _ => {}
            }
        }
        if !current && signed_before && !ending && stamp != Some(other) {
            match ask.call {
                // Stamped by ours: given at once, exactly as before C61.
                Call::Password if stamp.is_some() => {
                    self.covered[2] += 1;
                    self.check(self.rig.shown().password.state == PasswordState::Changed, "M1 carried-out password reply survives boundary");
                }
                Call::App(request) if stamp.is_some() => {
                    self.check(app_result(&out, request) == Some(AppResult::Checked), "M1 carried-out app reply survives boundary");
                }
                // C61 (K1, K9): with no stamp, no verdict at once: the whole answer is parked for
                // its own request and origin, and resolved once after the check (`settle_parked`).
                Call::Password | Call::ForceOut | Call::App(_) => {
                    let immediate = match ask.call {
                        Call::App(request) => app_result(&out, request).is_some(),
                        Call::Password => self.rig.shown().password.state != PasswordState::Working,
                        _ => self.rig.shown().devices.rows.iter().any(|row| row.id == 9 && !row.working),
                    };
                    let parked = self.parked_in_machine(ask.call, ask.origin);
                    self.check(!immediate && parked, "M1 an unstamped late reply is parked for its check, with no verdict");
                    if parked {
                        // Counted from this step on; this step's own results were counted.
                        self.parked.push((ask.call, ask.origin));
                    }
                }
                _ => {}
            }
        }
        if ending && stamp.is_none() {
            self.covered[3] += 1;
            self.check(forgets(&out).is_empty(), "P2 unstamped verdict requires a new hello");
        }
    }

    fn step(&mut self) {
        let action = self.rng.pick(36);
        let index = self.rng.pick(self.wire.len().max(1));
        let scope = self.rig.client.app_session().map(|session| session.scope);
        match action {
            0..=3 if !self.wire.is_empty() => { self.write(index); }
            4..=16 if !self.wire.is_empty() => self.deliver(index),
            17 if !self.wire.is_empty() => {
                let ask = self.wire.swap_remove(index);
                if self.rig.client.knows_ask(ask.id) && ask.issued == self.origins[ask.origin].epoch {
                    self.origins[ask.origin].boundary();
                }
                self.event(Happened::Failed { ask: ask.id, failure: Failure { how: How::Connect, inside: None, permission: None } });
                self.check(!self.rig.client.knows_ask(ask.id), "P6 failed ask retired");
            }
            18..=19 if scope.is_some() => { self.event(Happened::Pressed(change_password())); }
            20 if scope.is_none() => {
                let origin = self.rng.pick(2);
                self.event(Happened::Pressed(sign_in(address(ORIGINS[origin]), EMAIL)));
            }
            21 => {
                for origin in &mut self.origins { origin.boundary(); }
                self.event(RESUME);
                self.covered[4] += 1;
            }
            22 | 23 => {
                if action == 22 { self.online = !self.online; } else { self.offline = !self.offline; }
                for origin in &mut self.origins { origin.boundary(); }
                self.event(if action == 22 { Happened::Network { up: self.online } } else { Happened::Offline(self.offline) });
            }
            24 if scope.is_some() => { self.event(Happened::Pressed(Press::ForceOut { device: 9 })); }
            25 if scope.is_some() => {
                let scope = scope.unwrap();
                self.next_request += 1;
                let body = account::encode(&events::StatsRequest { head: scope.head(), after: None }).unwrap();
                self.event(Happened::AppPost { request: self.next_request, scope, path: events::STATS_PATH.into(), body: Typed::new(std::str::from_utf8(body.bytes()).unwrap()) });
            }
            26 if scope.is_some() => {
                let scope = scope.unwrap();
                self.line(LineEvent::Configure { scope, steering: true, sharing: false, eligible_until_ms: Some(u64::MAX), cursors: LineCursors::default() });
            }
            27 | 28 if self.line.is_some() => {
                let permit = self.line.unwrap();
                if self.rig.client.waits_for_line(permit, self.rig.now).is_some() {
                    let origin = usize::from(self.rig.client.active_origin() == Some(OTHER));
                    let authorized = self.online && !self.offline
                        && scope.is_some_and(|scope| self.origins[origin].confirmed == Some(scope.backend));
                    self.check(authorized, "P1 upgrade needs current origin confirmation");
                    if action == 27 {
                        self.legacy_line = true;
                        self.origins[origin].heard_at = self.rig.now;
                        self.covered[5] += 1;
                        self.line(LineEvent::Upgraded { line: permit.line });
                    } else {
                        let ours = scope.unwrap().backend;
                        let other = if ours == backend() { stranger() } else { backend() };
                        let origin = usize::from(self.rig.client.active_origin() == Some(OTHER));
                        self.origins[origin].boundary();
                        self.covered[6] += 1;
                        self.line(LineEvent::IdentifiedUpgrade { line: permit.line, backend: other });
                    }
                }
            }
            29 if self.line.is_some() => {
                let line = self.line.unwrap().line;
                if self.legacy_line {
                    self.covered[7] += 1;
                    let origin = usize::from(self.rig.client.active_origin() == Some(OTHER));
                    let model = &mut self.origins[origin];
                    model.boundary();
                    model.pending_ending = Some(Call::Devices);
                    let out = self.line(LineEvent::Text { line, body: AnswerBody::new(include_bytes!("../../../tests/fixtures/line/end.json").to_vec()) });
                    self.check(forgets(&out).is_empty(), "P2 unstamped line End requires a fresh check");
                } else {
                    let origin = usize::from(self.rig.client.active_origin() == Some(OTHER));
                    self.origins[origin].boundary();
                    self.line(LineEvent::Closed { line });
                }
            }
            30 => { self.event(Happened::Pressed(Press::OpenDevices)); }
            31 if scope.is_some() => {
                self.offline = false;
                let origin = usize::from(self.rig.client.active_origin() == Some(OTHER));
                self.origins[origin].boundary();
                self.event(Happened::Pressed(Press::SignOut));
            }
            _ => {
                // Some replies are never delivered. Step to and across a live deadline too.
                let jump = match self.rng.pick(5) {
                    0 => 18_000,
                    1 => 1_007,
                    4 if action == 35 => 5 * 60_000 + 1,
                    _ => 137,
                };
                self.rig.now += jump;
                let expired = self.origins.each_mut().map(|origin| {
                    let quiet = origin.confirmed.is_some() && self.rig.now - origin.heard_at > 5 * 60_000;
                    if quiet {
                        origin.boundary();
                        self.covered[8] += 1;
                    }
                    quiet
                });
                self.event(Happened::Wake);
                for (origin, expired) in ORIGINS.into_iter().zip(expired) {
                    self.check(!expired || self.rig.client.confirmed(origin).is_none(),
                        "P1 quiet origin loses confirmation after five minutes");
                }
            }
        }
    }
}

#[test]
fn origin_confirmation_search() {
    let mut errors = std::collections::BTreeMap::new();
    let mut covered = [0; 9];
    for seed in 1..=1_200 {
        let mut search = Search::new(seed);
        search.start(seed as usize % 3);
        for _ in 0..80 {
            search.step();
        }
        search.event(Happened::Offline(true));
        search.rig.now += SIGN_IN_WITHIN_MS + DISPATCH_ROOM_MS + 1;
        search.event(Happened::Wake);
        let retired = search.wire.iter().all(|ask| !search.rig.client.knows_ask(ask.id));
        search.check(retired, "P6 a registered transport expires after its deadline");
        for (property, trace) in search.errors {
            errors.entry(property).or_insert((seed, trace));
        }
        for (sum, count) in covered.iter_mut().zip(search.covered) { *sum += count; }
    }
    eprintln!("epoch search: 1,200 × 80; foreign password/sign-in, old password, legacy verdict, resume, legacy/foreign upgrade, legacy End, quiet expiries: {covered:?}");
    assert!(covered.into_iter().all(|count| count > 0), "missing search coverage: {covered:?}");
    for (property, (seed, trace)) in &errors {
        eprintln!("{property}, seed {seed}: {trace}");
    }
    assert!(errors.is_empty(), "epoch search found {:?}", errors.keys().collect::<Vec<_>>());
}

fn enter_linked() -> (Rig, LinePermit) {
    let mut rig = rig();
    let out = rig.start(kept_signed_in(4));
    let id = ask_to(&out, proto::HELLO).id;
    let out = reply(&mut rig, id, hello_from(backend(), &["accounts", proto::HAS_LIVE]), Some(backend()));
    let list = ask_to(&out, account::LIST_DEVICES).id;
    reply(&mut rig, list, devices_body(4, vec![this_device(), device(9, Some(90), false)]), Some(backend()));
    let scope = rig.client.app_session().unwrap().scope;
    let update = rig.client.line_happened(LineEvent::Configure {
        scope, steering: true, sharing: false, eligible_until_ms: Some(u64::MAX), cursors: LineCursors::default(),
    }, rig.now, &rig.given());
    let permit = update.effects.iter().find_map(|effect| match effect {
        LineEffect::Open { permit, .. } => Some(*permit),
        _ => None,
    }).unwrap();
    assert!(rig.client.waits_for_line(permit, rig.now).is_some());
    rig.client.line_happened(LineEvent::IdentifiedUpgrade { line: permit.line, backend: backend() }, rig.now, &rig.given());
    rig.client.line_happened(LineEvent::Text {
        line: permit.line, body: AnswerBody::new(include_bytes!("../../../tests/fixtures/line/ready.json").to_vec()),
    }, rig.now, &rig.given());
    assert!(rig.client.line_is_live(permit.line, rig.now));
    (rig, permit)
}

fn press_lined(rig: &mut Rig, press: Press) -> Vec<Do> {
    rig.happen_lined(Happened::Pressed(press))
}

fn break_line(rig: &mut Rig, permit: LinePermit) {
    rig.client.line_happened(LineEvent::Closed { line: permit.line }, rig.now, &rig.given());
    assert!(!rig.client.active_confirmed());
}

#[test]
fn a_password_change_reports_success_after_a_line_loss() {
    let (mut rig, permit) = enter_linked();
    let id = only_ask(&press_lined(&mut rig, change_password())).id;
    assert!(rig.client.grant_ask(id, rig.now));
    break_line(&mut rig, permit);
    let epoch = rig.client.epoch(NEXUS);
    reply(&mut rig, id, done(PasswordChanged {}, receipt(4)), Some(backend()));
    assert_eq!(rig.shown().password.state, PasswordState::Changed);
    assert_eq!(rig.client.epoch(NEXUS), epoch);
    assert!(!rig.client.active_confirmed());
}

/// C61 (K1): with no stamp, the success waits for a check of the address: the row stays
/// "working" with the answer parked, and is shown signed out once the check names ours.
#[test]
fn a_force_out_reports_success_after_a_line_loss() {
    let (mut rig, permit) = enter_linked();
    let id = only_ask(&press_lined(&mut rig, Press::ForceOut { device: 9 })).id;
    assert!(rig.client.grant_ask(id, rig.now));
    break_line(&mut rig, permit);
    let mut out = reply(&mut rig, id, done(ForcedOut { music_cut_off: false }, receipt(4)), None);
    let row = rig.shown().devices.rows.iter().find(|row| row.id == 9).unwrap();
    assert!(row.working && row.session.is_some(), "no verdict before the check");
    assert!(!rig.client.active_confirmed());
    if hello_at(&out, NEXUS).is_none() {
        out = pass(&mut rig, HELLO_FLOOR_MS + 1);
    }
    let check = hello_at(&out, NEXUS).expect("a check of the address is asked");
    reply(&mut rig, check, hello_from(backend(), &["accounts", proto::HAS_LIVE]), Some(backend()));
    let row = rig.shown().devices.rows.iter().find(|row| row.id == 9).unwrap();
    assert_eq!((row.session, row.working, row.can_force_out), (None, false, false));
}

fn requests_add(rig: &mut Rig, request: u64) -> Vec<Do> {
    use crate::nexus::requests::{Call, Change, Message, MusicBrainzId, REQUESTS};
    let scope = rig.client.app_session().unwrap().scope;
    let change = Change::AddArtist { artist: MusicBrainzId::new("c9110000-0000-4000-a000-000000000001").unwrap() };
    let body = account::encode(&Message {
        head: scope.head(), call: Call::Begin { request_id: account::RequestId::new(request).unwrap(), change },
    }).unwrap();
    rig.happen_lined(Happened::AppPost {
        request, scope, path: REQUESTS.to_owned(), body: Typed::new(std::str::from_utf8(body.bytes()).unwrap()),
    })
}

type RequestsReply = crate::nexus::requests::Answer;

#[test]
fn requests_add_reports_success_after_a_line_loss() {
    let (mut rig, permit) = enter_linked();
    let id = only_ask(&requests_add(&mut rig, 42)).id;
    assert!(rig.client.grant_ask(id, rig.now));
    break_line(&mut rig, permit);
    let result = RequestsReply::Done { result: crate::nexus::requests::Completed::ArtistAdded { count: 1 } };
    let out = reply(&mut rig, id, done(result, receipt(4)), Some(backend()));
    assert_eq!(app_result(&out, 42), Some(AppResult::Checked));
    assert!(!rig.client.active_confirmed());
}

#[test]
fn an_old_unstamped_ending_waits_for_a_current_check() {
    let (mut rig, permit) = enter_linked();
    let id = only_ask(&press_lined(&mut rig, change_password())).id;
    assert!(rig.client.grant_ask(id, rig.now));
    break_line(&mut rig, permit);
    let out = reply(&mut rig, id, session_ended(), None);
    assert!(!forgets(&out).contains(&Forget::Saved));
    let out = pass(&mut rig, HELLO_FLOOR_MS);
    let check = ask_to(&out, proto::HELLO).id;
    let out = reply(&mut rig, check, hello(), None);
    assert!(forgets(&out).contains(&Forget::Saved));
}

#[test]
fn a_foreign_sign_in_finishes_the_form_with_its_address() {
    let mut rig = rig();
    rig.start(Kept::default());
    let typed = "https://Nexus.example.org/";
    let out = press_lined(&mut rig, sign_in(typed, EMAIL));
    let id = only_ask(&out).id;
    let out = reply(&mut rig, id, hello(), None);
    let id = only_ask(&out).id;
    let out = reply(&mut rig, id, signed_in_body(4), Some(stranger()));
    assert!(forgets(&out).is_empty() && kept_saved(&out).is_empty());
    assert_eq!(rig.shown().sign_in.words, words::different_server());
    assert_eq!(rig.shown().sign_in.address, typed);
}

#[test]
fn a_foreign_password_header_finishes_the_form_without_reading_its_body() {
    let (mut rig, _) = enter_linked();
    let id = only_ask(&press_lined(&mut rig, change_password())).id;
    let out = rig.happen_lined(Happened::ResponseHead { ask: id, backend: stranger() });
    assert!(forgets(&out).is_empty());
    assert_eq!(rig.shown().password.state, PasswordState::CantReach);
    assert!(!rig.client.knows_ask(id));
    assert!(rig.client.app_session().is_some());
    let out = reply(&mut rig, id, session_ended(), Some(stranger()));
    assert!(forgets(&out).is_empty());
}

#[test]
fn a_foreign_force_out_resets_the_waiting_row() {
    let (mut rig, _) = enter_linked();
    let id = only_ask(&press_lined(&mut rig, Press::ForceOut { device: 9 })).id;
    assert!(rig.shown().devices.rows.iter().any(|row| row.id == 9 && row.working));
    let out = reply(&mut rig, id, done(ForcedOut { music_cut_off: false }, receipt(4)), Some(stranger()));
    assert!(forgets(&out).is_empty());
    assert!(rig.shown().devices.rows.iter().all(|row| !row.working));
    assert!(!rig.client.knows_ask(id));
    assert!(rig.client.app_session().is_some());
}

#[test]
fn a_foreign_requests_header_completes_the_caller_once() {
    let (mut rig, _) = enter_linked();
    let id = only_ask(&requests_add(&mut rig, 42)).id;
    let out = rig.happen_lined(Happened::ResponseHead { ask: id, backend: stranger() });
    assert_eq!(app_result(&out, 42), Some(AppResult::Stopped));
    assert!(forgets(&out).is_empty());
    let out = reply(&mut rig, id, session_ended(), Some(stranger()));
    assert!(forgets(&out).is_empty() && app_result(&out, 42).is_none());
}

#[test]
fn resume_retires_the_old_check_and_fences_a_queued_call_without_quiet_expiry() {
    let (mut rig, _) = enter_linked();
    let old = check(&mut rig);
    let queued = only_ask(&press_lined(&mut rig, change_password())).id;
    let before = rig.client.epoch(NEXUS);
    assert!(rig.client.waits_for(queued) && rig.client.waits_for(old));
    let out = rig.happen_lined(RESUME);
    assert_eq!(rig.client.epoch(NEXUS), before + 1);
    assert!(asks(&out).is_empty());
    assert!(!rig.client.waits_for(queued) && !rig.client.knows_ask(old));
    assert_eq!(rig.client.next_line_ms(), Some(rig.now + HELLO_FLOOR_MS));
    let out = pass(&mut rig, HELLO_FLOOR_MS);
    assert_ne!(ask_to(&out, proto::HELLO).id, old);
}

#[test]
fn a_good_check_reanchors_a_ready_line() {
    let (mut rig, permit) = enter_linked();
    let id = only_ask(&press_lined(&mut rig, change_password())).id;
    rig.happen_lined(Happened::Failed { ask: id, failure: Failure { how: How::Connect, inside: None, permission: None } });
    let verify = check(&mut rig);
    reply(&mut rig, verify, hello_from(backend(), &["accounts", proto::HAS_LIVE]), Some(backend()));
    rig.now += 40;
    rig.client.line_happened(LineEvent::Text {
        line: permit.line, body: AnswerBody::new(include_bytes!("../../../tests/fixtures/line/heartbeat.json").to_vec()),
    }, rig.now, &rig.given());
    assert_eq!(rig.client.origin_state(NEXUS).unwrap().heard, rig.now);
    let update = rig.client.line_happened(LineEvent::Text {
        line: permit.line, body: AnswerBody::new(include_bytes!("../../../tests/fixtures/line/end.json").to_vec()),
    }, rig.now, &rig.given());
    assert!(forgets(&update.things).contains(&Forget::Saved));
}

#[test]
fn a_reopen_retires_the_first_timed_out_hello_and_retries_at_once() {
    let (mut rig, permit) = enter_linked();
    break_line(&mut rig, permit);
    let reopen = rig.client.line_look().reopen_at.unwrap();
    let due = reopen.max(START_MS + HELLO_FLOOR_MS);
    let out = pass(&mut rig, due - START_MS);
    let first = ask_to(&out, proto::HELLO);
    assert_eq!(first.within_ms, 3_000);
    assert!(rig.client.grant_ask(first.id, rig.now));
    let at = rig.now;
    assert!(asks(&pass(&mut rig, 2_999)).is_empty());
    let out = pass(&mut rig, 1);
    let retry = ask_to(&out, proto::HELLO);
    assert!(!rig.client.knows_ask(first.id));
    assert_eq!(rig.now, at + 3_000);
    assert_eq!(retry.within_ms, HELLO_WITHIN_MS);
    let out = reply(&mut rig, first.id, hello(), Some(backend()));
    assert!(forgets(&out).is_empty() && !rig.client.active_confirmed());
    reply(&mut rig, retry.id, hello_from(backend(), &["accounts", proto::HAS_LIVE]), Some(backend()));
    assert!(rig.client.active_confirmed());
    assert!(rig.client.line_look().connection.is_some());
}

#[test]
fn foreign_account_answer_paths_retire_without_obeying_the_body() {
    for path in [account::LIST_DEVICES, account::MUSIC_LOGIN, events::SEND_PATH, diag::SEND_PATH] {
        let (mut rig, _) = enter_linked();
        let mut out = Vec::new();
        if path == events::SEND_PATH {
            let account = ours();
            let batch = events::Batch::prefix(rig.client.head().unwrap(), 1, &[placed(1)], events::BATCH_BYTES).unwrap();
            let session = rig.client.session().unwrap();
            assert!(rig.client.ask(Purpose::Events { account, batch }, events::SEND_PATH, Some(&session), Some(Hidden(Zeroizing::new("{}".to_owned()))), &mut out));
        } else {
            let purpose = match path {
                account::LIST_DEVICES => Purpose::Devices { page: 0, opened: true },
                account::MUSIC_LOGIN => Purpose::Music { count: 4, refused: false },
                _ => Purpose::Diagnostics,
            };
            let session = rig.client.session().unwrap();
            assert!(rig.client.ask(purpose, path, Some(&session), Some(Hidden(Zeroizing::new("{}".to_owned()))), &mut out));
        }
        let id = only_ask(&out).id;
        assert!(rig.client.grant_ask(id, rig.now));
        let out = reply(&mut rig, id, session_ended(), Some(stranger()));
        assert!(!rig.client.knows_ask(id) && forgets(&out).is_empty(), "{path}");
        assert!(!rig.client.active_confirmed());
        assert!(rig.client.app_session().is_some());
    }
}

#[test]
fn a_foreign_upgrade_cancels_the_opening_and_keeps_the_session() {
    let mut rig = rig();
    let out = rig.start(kept_signed_in(4));
    let id = ask_to(&out, proto::HELLO).id;
    reply(&mut rig, id, hello_from(backend(), &["accounts", proto::HAS_LIVE]), Some(backend()));
    let scope = rig.client.app_session().unwrap().scope;
    let open = rig.client.line_happened(LineEvent::Configure {
        scope, steering: true, sharing: false, eligible_until_ms: Some(u64::MAX), cursors: LineCursors::default(),
    }, rig.now, &rig.given());
    let permit = open.effects.iter().find_map(|effect| match effect {
        LineEffect::Open { permit, .. } => Some(*permit),
        _ => None,
    }).unwrap();
    assert!(rig.client.waits_for_line(permit, rig.now).is_some());
    let foreign = rig.client.line_happened(LineEvent::IdentifiedUpgrade { line: permit.line, backend: stranger() }, rig.now, &rig.given());
    assert!(foreign.effects.iter().any(|effect| matches!(effect, LineEffect::Cancel { line } if *line == permit.line)));
    assert!(forgets(&foreign.things).is_empty());
    assert!(rig.client.app_session().is_some());
}

#[test]
fn stop_keeps_only_the_hello_floor_before_a_new_sign_in() {
    let mut rig = rig();
    let out = rig.start(kept_signed_in(4));
    let old = ask_to(&out, proto::HELLO).id;
    rig.client.stop();
    assert!(!rig.client.knows_ask(old));
    assert!(rig.client.origin_state(NEXUS).unwrap().hello.is_none());
    rig.start(Kept::default());
    assert!(asks(&press_lined(&mut rig, sign_in(address(NEXUS), EMAIL))).is_empty());
    assert_eq!(rig.client.next_line_ms(), Some(rig.now + HELLO_FLOOR_MS));
    let next = pass(&mut rig, HELLO_FLOOR_MS);
    assert_ne!(ask_to(&next, proto::HELLO).id, old);
}

#[test]
fn an_origin_alias_has_the_same_epoch_confirmation_and_check_slot() {
    let mut rig = rig();
    let alias = "https://NEXUS.example.org:443/";
    let out = rig.start_verified(kept_signed_in(4));
    assert!(ask_to(&out, account::LIST_DEVICES).authorization.is_some());
    assert_eq!(rig.client.confirmed(alias), Some(backend()));
    let old = check(&mut rig);
    assert_eq!(rig.client.origin_state(alias).unwrap().hello.unwrap().0, old);
    let epoch = rig.client.epoch(NEXUS);
    rig.client.invalidate(alias);
    assert_eq!(rig.client.epoch(NEXUS), epoch + 1);
    assert_eq!(rig.client.confirmed(NEXUS), None);
    assert!(!rig.client.knows_ask(old));
}
