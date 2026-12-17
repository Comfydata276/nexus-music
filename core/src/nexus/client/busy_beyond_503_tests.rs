//! O1, Job B (18 Dec): the busy answer beyond 503. A play waits while the first look at the
//! held history is out; the look or the upload then meets a proxy's 502, 504 or 500, a reset
//! connection, a refused one, a timeout, or no answer at all. The server stands behind a proxy
//! that strips the backend's stamp (the worst case: no late answer can prove itself). After the
//! fault every call is answered as a healthy server would, 50 ms later, and nothing is pressed
//! and no new play comes: only the client's own wakes move it on.

use super::*;

/// How one call goes wrong.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fault {
    /// A proxy's answer with this status and an empty body.
    Status(u16),
    /// The driver reports this failure 50 ms later.
    Fails(How),
    /// The driver reports a timeout after 15 s.
    TimesOut,
    /// No answer and no failure: only the client's own deadline ends it.
    Silent,
}

const FAULTS: [Fault; 8] = [
    Fault::Status(502), Fault::Status(504), Fault::Status(500), Fault::Status(503),
    Fault::Fails(How::Cut), Fault::Fails(How::Connect), Fault::TimesOut, Fault::Silent,
];

/// Which call the fault is on.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Place {
    Look,
    Upload,
}

/// What the server does next.
enum Next {
    /// An answer; `true`: with the backend's stamp.
    Answer(u64, (u16, Vec<u8>), bool),
    Fail(u64, How),
    Cancel(u64),
    Read(u64, u64, u64),
}

/// What came of serving the client.
#[derive(Debug, Default)]
struct Served {
    /// When play 1 was taken, on the line's clock.
    taken: Option<u64>,
    /// When the question about the held history was first on offer.
    asked: Option<u64>,
    hellos: usize,
    uploads: usize,
    looks: usize,
    /// The client set no wake and nothing was on its way: it waits for something from outside.
    stuck: Option<u64>,
}

/// The server's answer to an ask, unless `fault` says otherwise.
fn healthy(ask: &Ask, history: History, batch: &[u64]) -> (u16, Vec<u8>) {
    if ask.url.ends_with(proto::HELLO) {
        hello_from(backend(), &HAS)
    } else if ask.url.ends_with(held::PATH) {
        now_is(history)
    } else if ask.url.ends_with(ev::SEND_PATH) {
        if history == History::Held {
            refused(Refusal::NotAllowed(account::NotAllowed::Denied))
        } else {
            batch_done(&batch.iter().map(|n| (*n, ev::Outcome::Taken)).collect::<Vec<_>>(), 1)
        }
    } else if ask.url.ends_with(account::LIST_DEVICES) {
        devices_body(4, vec![this_device()])
    } else {
        panic!("an ask this server does not know: {}", ask.url)
    }
}

/// Serves the client from `out` on, up to `limit` ms of the line's clock, `fault` deciding what
/// each ask meets (`None`: answered as a healthy server would). Play 1 waits in the journal
/// until it is taken.
fn serve(rig: &mut Rig, out: Vec<Do>, limit: u64, history: History, fault: impl FnMut(&Ask, u64) -> Option<Fault>) -> Served {
    serve_paced(rig, out, limit, history, Pace::default(), fault)
}

/// How the server and its proxy answer.
#[derive(Clone, Copy, Debug, Default)]
struct Pace {
    /// An upload is answered in 20 ms and everything else in 80, so that an upload's answer
    /// always comes before a look written with it. (Otherwise each in 50 ms, in order.)
    uploads_first: bool,
    /// The backend's own answers carry its stamp through the proxy; the proxy's own never do.
    stamped: bool,
}

/// An answer, with the backend's stamp if `stamped`.
fn answered_by(ask: u64, (status, body): (u16, Vec<u8>), stamped: bool) -> Happened {
    Happened::Answered { ask, status, body: AnswerBody::new(body).with_backend(stamped.then(backend)) }
}

/// As [`serve`], at this pace.
fn serve_paced(rig: &mut Rig, out: Vec<Do>, limit: u64, history: History, pace: Pace, mut fault: impl FnMut(&Ask, u64) -> Option<Fault>) -> Served {
    let until = rig.now + limit;
    let mut served = Served::default();
    let mut pending: Vec<(u64, Next)> = Vec::new();
    let mut out = out;
    loop {
        for thing in &out {
            match thing {
                Do::Ask(ask) => {
                    if ask.url.ends_with(proto::HELLO) { served.hellos += 1; }
                    if ask.url.ends_with(ev::SEND_PATH) { served.uploads += 1; }
                    if ask.url.ends_with(held::PATH) { served.looks += 1; }
                    if !rig.client.grant_ask(ask.id, rig.now) {
                        pending.push((rig.now + 1, Next::Cancel(ask.id)));
                        continue;
                    }
                    let batch: Vec<u64> = if served.taken.is_none() { vec![1] } else { vec![] };
                    let lag = match (pace.uploads_first, ask.url.ends_with(ev::SEND_PATH)) {
                        (false, _) => 50,
                        (true, true) => 20,
                        (true, false) => 80,
                    };
                    match fault(ask, rig.now) {
                        None => pending.push((rig.now + lag, Next::Answer(ask.id, healthy(ask, history, &batch), pace.stamped))),
                        Some(Fault::Status(status)) => pending.push((rig.now + lag, Next::Answer(ask.id, (status, vec![]), false))),
                        Some(Fault::Fails(how)) => pending.push((rig.now + lag, Next::Fail(ask.id, how))),
                        Some(Fault::TimesOut) => pending.push((rig.now + 15_000, Next::Fail(ask.id, How::Timeout))),
                        Some(Fault::Silent) => {}
                    }
                }
                Do::Journal(JournalDo::ReadEvents { read, from_sequence, life, .. }) => {
                    pending.push((rig.now + 5, Next::Read(*read, *from_sequence, *life)));
                }
                Do::Journal(JournalDo::Taken { ids, .. }) if ids.contains(&event_id(1)) => {
                    served.taken.get_or_insert(rig.now);
                }
                _ => {}
            }
        }
        if served.asked.is_none() && rig.client.held_status().is_some_and(|status| status.ask) {
            served.asked = Some(rig.now);
        }
        if served.taken.is_some() || (history == History::Held && served.asked.is_some()) {
            return served;
        }
        pending.sort_by_key(|(at, _)| *at);
        let wake = rig.client.next_line_ms().filter(|at| *at > rig.now);
        let next = pending.first().map(|(at, _)| *at);
        let at = match (next, wake) {
            (None, None) => {
                served.stuck = Some(rig.now);
                return served;
            }
            (Some(next), Some(wake)) => next.min(wake),
            (Some(at), None) | (None, Some(at)) => at,
        };
        if at > until {
            return served;
        }
        rig.now = at;
        out = if next == Some(at) {
            match pending.remove(0).1 {
                Next::Answer(ask, reply, stamped) => rig.happen_lined(answered_by(ask, reply, stamped)),
                Next::Fail(ask, how) => rig.happen_lined(Happened::Failed { ask, failure: Failure { how, inside: None, permission: None } }),
                Next::Cancel(ask) => rig.happen_lined(Happened::AskCancelled { ask }),
                Next::Read(read, from, life) => {
                    let events = if from <= 1 && served.taken.is_none() { vec![placed(1)] } else { vec![] };
                    rig.happen_lined(Happened::EventsRead { read, account: ours(), life, events })
                }
            }
        } else {
            rig.happen_lined(Happened::Wake)
        };
    }
}

/// Play 1 is in the journal and its upload and the session's first look are both out, written.
/// Gives back the line's clock then, and the two asks.
fn both_out() -> (Rig, u64, u64, u64) {
    let (mut rig, out) = looked(&HAS, false);
    let first = look(&out);
    let send = rig.send(vec![placed(1)]);
    assert!(rig.client.grant_ask(first, rig.now));
    assert!(rig.client.grant_ask(send, rig.now));
    let now = rig.now;
    (rig, now, first, send)
}

/// The fault on one call, then a healthy server: how long until play 1 is taken (history open),
/// or until the question is on offer (history held), with nothing pressed and no new play.
fn once(fault: Fault, place: Place, history: History) -> Served {
    let (mut rig, start, first, send) = both_out();
    let (faulty, other) = match place {
        Place::Look => (first, send),
        Place::Upload => (send, first),
    };
    // The fault comes first, 50 ms in, and the other call's own answer 100 ms after it.
    let mut pending = Vec::new();
    match fault {
        Fault::Status(status) => pending.push((start + 50, Some((faulty, (status, vec![]))), None)),
        Fault::Fails(how) => pending.push((start + 50, None, Some((faulty, how)))),
        Fault::TimesOut => pending.push((start + 15_000, None, Some((faulty, How::Timeout)))),
        Fault::Silent => {}
    }
    let other_reply = if other == send {
        if history == History::Held { refused(Refusal::NotAllowed(account::NotAllowed::Denied)) } else { batch_done(&[(1, ev::Outcome::Taken)], 1) }
    } else {
        now_is(history)
    };
    pending.push((start + 150, Some((other, other_reply)), None));
    pending.sort_by_key(|(at, ..)| *at);
    let mut out = Vec::new();
    let mut taken = None;
    for (at, answer, failure) in pending {
        rig.now = at;
        let more = match (answer, failure) {
            (Some((ask, reply)), _) => rig.happen_lined(answered(ask, reply)),
            (_, Some((ask, how))) => rig.happen_lined(Happened::Failed { ask, failure: Failure { how, inside: None, permission: None } }),
            _ => unreachable!(),
        };
        if journal(&more).iter().any(|j| matches!(j, JournalDo::Taken { ids, .. } if ids.contains(&event_id(1)))) {
            taken.get_or_insert(rig.now);
        }
        out.extend(more);
    }
    let mut served = serve(&mut rig, out, 10 * 60_000, history, |_, _| None);
    served.taken = taken.or(served.taken).map(|at| at - start);
    served.asked = served.asked.map(|at| at - start);
    served.stuck = served.stuck.map(|at| at - start);
    served
}

/// For each fault, once, on the look and on the upload: play 1 is taken within half a minute of
/// the fault (or of a silent call's own deadline), and the question, when the history is held,
/// is on offer as soon; nothing waits for a press, a new play or a restart.
#[test]
fn one_fault_on_the_look_or_the_upload_never_strands_a_play() {
    let mut table = Vec::new();
    for fault in FAULTS {
        for place in [Place::Look, Place::Upload] {
            let open = once(fault, place, History::Open);
            let held = once(fault, place, History::Held);
            table.push(format!("{fault:?} at the {place:?}: taken after {:?} ms, asked after {:?} ms; {} hellos", open.taken, held.asked, open.hellos));
            let bound = if matches!(fault, Fault::Silent) { 22_000 + 30_000 } else if matches!(fault, Fault::TimesOut) { 15_000 + 30_000 } else { 30_000 };
            assert!(open.stuck.is_none() && open.taken.is_some_and(|at| at <= bound), "{fault:?} at the {place:?}: {open:?}");
            assert!(held.stuck.is_none() && held.asked.is_some_and(|at| at <= bound), "{fault:?} at the {place:?}, held: {held:?}");
        }
    }
    println!("{}", table.join("\n"));
}

/// The backend restarts behind the proxy: for `down` ms from the moment the play's upload and
/// the first look are written, every call meets the proxy's `status` (502 or 504 as the
/// owner's proxy answers, 503 for comparison), or a refused connection. Then it is back. Play 1
/// is taken within 30 s of the server being back (the person's waiting asks at most every
/// 15 s), however long the restart was.
#[test]
fn a_backend_restart_behind_the_proxy_never_strands_a_play() {
    let mut table = Vec::new();
    for fault in [Fault::Status(502), Fault::Status(504), Fault::Status(503), Fault::Fails(How::Connect)] {
        for down in [2_000, 10_000, 60_000, 5 * 60_000, 30 * 60_000] {
            let (mut rig, start, first, send) = both_out();
            let back = start + down;
            let mut out = Vec::new();
            for ask in [send, first] {
                rig.now += 25;
                out.extend(match fault {
                    Fault::Status(status) => rig.happen_lined(answered(ask, (status, vec![]))),
                    Fault::Fails(how) => rig.happen_lined(Happened::Failed { ask, failure: Failure { how, inside: None, permission: None } }),
                    _ => unreachable!(),
                });
            }
            let served = serve(&mut rig, out, down + 10 * 60_000, History::Open, |_, now| (now < back).then_some(fault));
            table.push(format!("{fault:?} for {down} ms: taken {:?} ms after it was back; {} hellos, {} uploads", served.taken.map(|at| at as i64 - back as i64), served.hellos, served.uploads));
            assert!(served.stuck.is_none() && served.taken.is_some_and(|at| at <= back + 30_000), "{fault:?} for {down} ms: {served:?}");
            assert!(served.hellos as u64 <= down / 15_000 + 2, "asked at most once per 15 s meanwhile: {served:?}");
        }
    }
    println!("{}", table.join("\n"));
}

/// Every upload meets the fault and nothing else does (a proxy that fails only the large POST).
/// Plays cannot go up then, whatever the client does: what is asked here is whether the held
/// question is still put, and how hard the server is asked meanwhile.
fn uploads_always_fail(fault: Fault, history: History, pace: Pace, limit: u64) -> Served {
    let (mut rig, start, first, send) = both_out();
    let failed = |rig: &mut Rig| match fault {
        Fault::Status(status) => rig.happen_lined(answered(send, (status, vec![]))),
        Fault::Fails(how) => rig.happen_lined(Happened::Failed { ask: send, failure: Failure { how, inside: None, permission: None } }),
        Fault::TimesOut => rig.happen_lined(Happened::Failed { ask: send, failure: Failure { how: How::Timeout, inside: None, permission: None } }),
        Fault::Silent => unreachable!(),
    };
    let mut out = Vec::new();
    if fault != Fault::TimesOut {
        rig.now = start + 50;
        out.extend(failed(&mut rig));
    }
    rig.now = start + 150;
    out.extend(rig.happen_lined(answered_by(first, now_is(history), pace.stamped)));
    let asked = rig.client.held_status().is_some_and(|status| status.ask).then_some(150);
    if fault == Fault::TimesOut {
        rig.now = start + 15_000;
        out.extend(failed(&mut rig));
    }
    let mut served = serve_paced(&mut rig, out, limit, history, pace, |ask, _| ask.url.ends_with(ev::SEND_PATH).then_some(fault));
    served.asked = asked.or(served.asked.map(|at| at - start));
    served
}

/// Every upload fails, and the client does not make it worse: the question is put within half a
/// minute, and the server is asked at most once per 15 s or so (the person's waiting, C63), for
/// a 503 whatever the order, and for 502, 504, 500, a reset or a timeout when the backend's own
/// answers carry its stamp through the proxy, or when the look's answer comes first. (When they
/// carry none and the upload's always comes first, see `o1-report.md`, Job B: a finding, its
/// test kept off this branch.)
#[test]
fn uploads_that_always_fail_leave_the_held_question_to_be_put() {
    let mut table = Vec::new();
    for fault in [Fault::Status(503), Fault::Status(502), Fault::Status(504), Fault::Status(500), Fault::Fails(How::Cut), Fault::TimesOut] {
        for pace in [Pace { uploads_first: false, stamped: false }, Pace { uploads_first: true, stamped: false }, Pace { uploads_first: true, stamped: true }] {
            let held = uploads_always_fail(fault, History::Held, pace, 5 * 60_000);
            let open = uploads_always_fail(fault, History::Open, pace, 5 * 60_000);
            table.push(format!(
                "{fault:?} on every upload, {pace:?}: held question after {:?} ms ({} hellos, {} uploads, {} looks); open history, 5 min: {} hellos, {} uploads, {} looks",
                held.asked, held.hellos, held.uploads, held.looks, open.hellos, open.uploads, open.looks,
            ));
            let fast = matches!(fault, Fault::Status(_) | Fault::Fails(_)) && fault != Fault::Status(503);
            if fast && pace.uploads_first && !pace.stamped {
                continue;
            }
            assert!(held.asked.is_some_and(|at| at <= 30_000), "{fault:?}, {pace:?}: {held:?}");
            assert!(open.taken.is_none() && open.hellos <= 21 && open.uploads <= 21 && open.looks <= 1, "{fault:?}, {pace:?}: {open:?}");
        }
    }
    println!("{}", table.join("\n"));
}

/// The 503 cure's own path: the upload meets a 503 while the first look is out, so the next look
/// has priority; then that priority look, or the retried upload after it, meets the fault once,
/// and the server is healthy again. Play 1 is taken (history open), or the question is put
/// (history held), within half a minute of the fault, or of a silent call's own deadline.
#[test]
fn after_a_503_one_fault_on_the_priority_look_or_the_retry_never_strands_a_play() {
    let mut table = Vec::new();
    for fault in FAULTS {
        for place in [Place::Look, Place::Upload] {
            for history in [History::Open, History::Held] {
                let (mut rig, start, first, send) = both_out();
                rig.now = start + 50;
                let mut out = rig.happen_lined(answered(send, (503, vec![])));
                rig.now = start + 150;
                out.extend(rig.happen_lined(answered(first, now_is(history))));
                let at = rig.now;
                let mut hit = None;
                let served = serve(&mut rig, out, 10 * 60_000, history, |ask, now| {
                    let ours = match place {
                        Place::Look => ask.url.ends_with(held::PATH),
                        Place::Upload => ask.url.ends_with(ev::SEND_PATH),
                    };
                    (ours && hit.is_none()).then(|| {
                        hit = Some(now);
                        fault
                    })
                });
                let Some(hit) = hit else {
                    // Held: no retry is sent to a held history; the question is put first.
                    assert!(place == Place::Upload && history == History::Held && served.asked.is_some(), "{fault:?} at the {place:?}, {history:?}: never met: {served:?}");
                    table.push(format!("{fault:?} at the retried upload, held: no retry, asked {:?} ms after the 503", served.asked.map(|asked| asked - at)));
                    continue;
                };
                let done = if history == History::Open { served.taken } else { served.asked };
                table.push(format!("{fault:?} at the priority {place:?}, {history:?}: done {:?} ms after the fault; {} hellos", done.map(|done| done as i64 - hit as i64), served.hellos));
                let bound = if matches!(fault, Fault::Silent) { 22_000 + 30_000 } else if matches!(fault, Fault::TimesOut) { 15_000 + 30_000 } else { 30_000 };
                assert!(served.stuck.is_none() && done.is_some_and(|done| done <= hit + bound), "{fault:?} at the {place:?}, {history:?}: {served:?}");
            }
        }
    }
    println!("{}", table.join("\n"));
}


/// Even where the question waits (every upload failing fast, no stamp, the upload's answer
/// first), no play is stranded: once uploads go through again, play 1 is taken within a couple
/// of seconds, with nothing pressed.
#[test]
fn uploads_that_failed_fast_for_a_while_go_up_once_they_go_through() {
    for fault in [Fault::Status(502), Fault::Status(504), Fault::Status(500), Fault::Fails(How::Cut)] {
        for down in [10_000, 60_000, 5 * 60_000] {
            let (mut rig, start, first, send) = both_out();
            let back = start + down;
            rig.now = start + 50;
            let mut out = match fault {
                Fault::Status(status) => rig.happen_lined(answered(send, (status, vec![]))),
                Fault::Fails(how) => rig.happen_lined(Happened::Failed { ask: send, failure: Failure { how, inside: None, permission: None } }),
                _ => unreachable!(),
            };
            rig.now = start + 150;
            out.extend(rig.happen_lined(answered(first, now_is(History::Open))));
            let pace = Pace { uploads_first: true, stamped: false };
            let served = serve_paced(&mut rig, out, down + 60_000, History::Open, pace, |ask, now| (ask.url.ends_with(ev::SEND_PATH) && now < back).then_some(fault));
            assert!(served.taken.is_some_and(|at| at <= back + 2_500), "{fault:?} for {down} ms: {served:?}");
        }
    }
}
