//! Transport replays with the clock and delivery order supplied by the model. All
//! credentials and addresses are fixtures. The baseline replay is in the C38 evidence.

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
fn origin_confirmation_search() {
    // P1 and P2, including requests still at the first-write callback and requests
    // which began before a boundary and complete after it.
    for boundary in [
        Happened::Network { up: false }, Happened::TransportChanged,
        Happened::Offline(true), Happened::Offline(false),
    ] {
        let mut rig = rig();
        let out = rig.start_verified(kept_signed_in(4));
        let list = ask_to(&out, account::LIST_DEVICES).id;
        let stale = check(&mut rig);
        if matches!(boundary, Happened::Offline(false)) {
            rig.happen_lined(Happened::Offline(true));
        }
        rig.happen_lined(boundary);
        assert!(!rig.client.grant_ask(list, rig.now), "P1: obsolete credential");
        let out = reply(&mut rig, stale, hello(), Some(backend()));
        assert!(asks(&out).iter().all(|ask| ask.method == Method::Get), "P1: stale release");
        let out = reply(&mut rig, list, session_ended(), Some(backend()));
        assert!(!forgets(&out).contains(&Forget::Saved), "P2: obsolete refusal");
    }

    for stamp in [None, Some(backend()), Some(stranger())] {
        let mut rig = rig();
        let out = rig.start_verified(kept_signed_in(4));
        let list = ask_to(&out, account::LIST_DEVICES).id;
        let stale = check(&mut rig);
        assert!(rig.client.grant_ask(list, rig.now));
        let out = reply(&mut rig, list, session_ended(), stamp);
        assert_eq!(forgets(&out).contains(&Forget::Saved), stamp == Some(backend()));
        if stamp == Some(stranger()) {
            assert!(rig.client.live.as_ref().unwrap().stranger);
        }
        let out = reply(&mut rig, stale, hello(), Some(backend()));
        assert!(!forgets(&out).contains(&Forget::Saved), "P2: an old hello is never a verdict");
        if stamp.is_none() {
            let out = pass(&mut rig, HELLO_FLOOR_MS + 1);
            let fresh = ask_to(&out, proto::HELLO).id;
            let out = reply(&mut rig, fresh, hello(), None);
            assert!(forgets(&out).contains(&Forget::Saved));
        }
    }

    // No cadence from callbacks alone. Advance modulo independent offsets, and
    // observe the actual emitted checks and deadlines rather than the client's budget.
    for stamped in [false, true] {
        for signed in [false, true] {
            let mut rig = rig();
            let mut kept = kept_signed_in(4);
            if !signed {
                kept.saved.as_mut().unwrap().session = None;
                kept.saved.as_mut().unwrap().sign_out = None;
            }
            let mut b = old_note(78);
            b.nexus = OTHER.to_owned();
            b.backend_id = stranger().to_hex();
            kept.notes = vec![old_note(77), b];
            let mut out = rig.start(kept);
            let mut issued = std::collections::BTreeMap::<String, Vec<u64>>::new();
            for step in 0..1_300 {
                let mut replies = Vec::new();
                for ask in asks(&out) {
                    if let Some(origin) = ask.url.strip_suffix(proto::HELLO) {
                        let times = issued.entry(origin.to_owned()).or_default();
                        times.retain(|&previous| rig.now.saturating_sub(previous) < 60_000);
                        assert!(times.last().is_none_or(|&at| rig.now - at >= HELLO_FLOOR_MS));
                        times.push(rig.now);
                        assert!(times.len() <= 60, "P3: {origin}");
                        let named = if (step + usize::from(origin == OTHER)) % 5 < 3 { stranger() } else { backend() };
                        if step % 11 != 0 {
                            replies.push((ask.id, named));
                        }
                    }
                }
                out.clear();
                for (id, named) in replies {
                    out.extend(reply(&mut rig, id, hello_from(named, &["accounts"]), stamped.then_some(named)));
                }
                out.extend(pass(&mut rig, 91));
                if step % 37 == 0 {
                    out.extend(rig.happen_lined(Happened::Look { origin: NEXUS.to_owned() }));
                }
                if step % 83 == 0 {
                    out.extend(rig.happen_lined(Happened::TransportChanged));
                }
                let live = rig.client.live.as_ref().unwrap();
                for flight in live.flight.iter().filter(|flight| flight.held.is_some()) {
                    let origin = &rig.client.origins[&flight.origin];
                    assert!(origin.hello.is_some() || origin.verify_due.is_some(), "P4: {}", flight.origin);
                }
            }
        }
    }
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
            assert_eq!(forgets(&out), if !old && stamp == Some(backend()) { vec![note_forget(77)] } else { Vec::new() });
            if old || stamp == Some(stranger()) {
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
            assert_eq!(rig.client.grant_ask(queued[1], rig.now), !global, "P1: note origin independence");

            // An answer to an earlier write is never a verdict. At the independent
            // origin a current, stamped settlement is permitted.
            for index in if selector & 32 == 0 { [0, 1] } else { [1, 0] } {
                let backend = ids[index];
                let out = if written_before || (index == 1 && !global) {
                    reply(&mut rig, queued[index], session_ended(), stamped.then_some(backend))
                } else {
                    rig.happen_lined(Happened::AskCancelled { ask: queued[index] })
                };
                let expected_forget = index == 1 && !global && stamped;
                assert_eq!(forgets(&out).len(), usize::from(expected_forget), "P2: epoch verdict {selector}");
                assert!(!rig.client.knows_ask(queued[index]), "P6: old call retired");
            }
            pass(&mut rig, HELLO_WITHIN_MS + DISPATCH_ROOM_MS + 1);
            traversed += 1;
        }
    }
    eprintln!("two-origin stamped/unstamped write and reply replays: {traversed}");
}
