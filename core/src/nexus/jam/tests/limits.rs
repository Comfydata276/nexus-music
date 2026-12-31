//! The counters, what is counted against whom, and a long run of anything at all.

use super::*;
use super::super::ops::{Numbers, Taken};
use crate::nexus::line::{REOPEN_FIRST_MS, REOPEN_MAX_MS};
use std::collections::{HashMap, HashSet};

#[test]
fn a_window_is_any_sixty_seconds() {
    let mut window = Window::new(3, MINUTE);
    assert!(window.take(0) && window.take(50_000) && window.take(59_999));
    assert!(!window.take(59_999));
    assert!(window.open(60_000) && window.open(60_000), "looking costs nothing");
    assert!(window.take(60_000) && !window.take(109_999) && window.take(110_000));
}

#[test]
fn a_bucket_is_two_at_once_and_ten_a_minute() {
    let mut bucket = Bucket::new(10, 2, 1_000);
    assert!(bucket.take(1_000) && bucket.take(1_000) && !bucket.take(1_000));
    assert!(!bucket.take(6_999) && bucket.take(7_000) && !bucket.take(7_000));
    let mut taken = 0;
    for now in 100_000..160_000 {
        taken += u32::from(bucket.take(now));
    }
    assert_eq!(taken, 11, "ten, and the one it was ahead");
    // A clock that steps back gives nothing away.
    assert!(!bucket.take(0) && !bucket.take(160_000 - 1));
}

#[test]
fn numbers_and_outcomes_do_not_grow() {
    let mut numbers = Numbers::default();
    for n in 1..=100 {
        assert_eq!(numbers.take(n, n), Taken::Fresh);
        numbers.settle(n, Outcome::Added, n);
    }
    assert_eq!(numbers.look(68, 100), Taken::Old);
    assert_eq!(numbers.look(69, 100), Taken::Was(Outcome::Added));
    assert_eq!(numbers.look(100, 100 + OUTCOMES_FOR_MS), Taken::Old);
    assert_eq!(numbers.take(100, 100), Taken::Old);
    assert_eq!(numbers.next(), 101);
}

#[test]
fn a_flood_of_what_is_refused_for_nothing_costs_nobody_else() {
    let mut rig = Rig::new();
    let (mut flood, mut sam) = (rig.join("Flood"), rig.join("Sam"));
    rig.found(&mut sam, &[1]);
    for number in 0..500 {
        rig.add(&mut flood, 99);
        rig.search(&mut flood, "anything");
        rig.now += 10;
        if number % 100 == 0 {
            rig.pulse();
        }
    }
    rig.pulse();
    assert!(matches!(rig.add(&mut sam, 1)[0], ToGuest::Pending(_)));
    assert!(rig.search(&mut sam, "anything").is_some());
    let searches = MEMBER_SEARCHES_PER_MINUTE + 1;
    let noisy = rig.seen.iter().filter(|effect| matches!(effect, Effect::Host { say: ToHost::Search(search), .. } if search.participant == 1)).count();
    assert!(noisy < searches, "{noisy}");
    // Unknown links spend the openings' count alone, and no join's.
    for _ in 0..1_000 {
        assert!(rig.hall.open(ConnId(7_000), &super::super::ids::Invitation::from_bytes([200; 24]), rig.now).is_err());
    }
    assert!(rig.try_join("Ann").is_ok());
}

/// Links that are nobody's are counted apart from those that are a Jam's, so that only one who
/// has a link can spend the attempts its guests come back by.
#[test]
fn a_flood_of_links_that_are_nobodys_shuts_nobody_out() {
    let mut rig = Rig::new();
    let (ours, nobodys) = (rig.link.invitation(), super::super::ids::Invitation::from_bytes([200; 24]));
    let mut knocks = |link| (0..1_000).filter(|_| rig.hall.knock(&link, rig.now)).count();
    assert_eq!(knocks(nobodys), ATTEMPTS_PER_MINUTE);
    assert_eq!(knocks(ours), ATTEMPTS_PER_MINUTE);
    assert_eq!((knocks(nobodys), knocks(ours)), (0, 0));
}

#[test]
fn forty_come_in_a_minute_and_no_more() {
    let mut rig = Rig::new();
    let mut joined = 0;
    for _ in 0..60 {
        if let Ok(guest) = rig.try_join("Sam") {
            joined += 1;
            rig.say(guest.conn, FromGuest::Leave(super::super::form::Nothing {}));
        }
    }
    assert_eq!(joined, JOINS_PER_MINUTE);
    rig.pass(MINUTE, true);
    assert!(rig.try_join("Sam").is_ok());
}

#[test]
fn names_of_people_long_gone_are_let_go() {
    let mut rig = Rig::starting(Who { seat: Some(seat(1, 1, true)), ..who(1) }, waiting_view());
    let mut keeper = rig.join("Keeper");
    rig.pick(&mut keeper, 1);
    rig.say(keeper.conn, FromGuest::Leave(super::super::form::Nothing {}));
    for _ in 0..600 {
        let guest = rig.join("Sam");
        rig.say(guest.conn, FromGuest::Leave(super::super::form::Nothing {}));
        rig.now += 2_000;
        rig.pulse();
        rig.seen.clear();
    }
    let guest = rig.join("Last");
    assert_eq!(rig.views(guest.conn).pop().unwrap().later[0].name.as_ref().unwrap().as_str(), "Keeper");
    assert!(rig.hall.names_kept() <= NAMES_KEPT + 1);

    // One whose name was let go, and whose song comes back: the whole state is shown, the
    // song its own as it was, with no name to it.
    rig.seen.clear();
    rig.publish(|view| {
        view.state = Playing::Playing;
        view.now = playing(9).map(|now| app::Now { by: Some(2), ..now });
        let pick = Pick { pick: song(8), by: 3, title: shown("Found"), artist: shown("Band") };
        view.picks = Upto::new(view.picks.iter().cloned().chain([pick]).collect()).unwrap();
    });
    assert_eq!(noes_to_host(&rig.seen), []);
    let view = rig.views(guest.conn).pop().expect("a view");
    let now = view.now.as_ref().expect("the song");
    assert_eq!((view.state, now.by, &now.name), (State::Playing, Some(2), &None));
    let picks: Vec<_> = view.later.iter().map(|pick| (pick.by, pick.name.as_ref().map(|name| name.as_str()))).collect();
    assert_eq!(picks, [(Some(1), Some("Keeper")), (Some(3), None)]);
    let told = ToGuest::View(view).encode().unwrap();
    assert!(ToGuest::read(told.bytes()).is_ok());
}

fn noes_to_host(seen: &[Effect]) -> Vec<(Option<u64>, app::Why)> {
    seen.iter().filter_map(|effect| match effect {
        Effect::Host { say: ToHost::No(no), .. } => Some((no.ask, no.why)),
        _ => None,
    }).collect()
}

/// A credit that can be nobody's is a fault of the app's, and it is told so every time: the
/// state is not shown, and no state is dropped without a word.
#[test]
fn a_credit_that_is_nobodys_is_answered() {
    let mut rig = Rig::starting(Who { seat: Some(seat(1, 1, true)), ..who(1) }, waiting_view());
    let mut sam = rig.join("Sam");
    rig.seen.clear();
    let wrong = Upto::new(vec![Pick { pick: song(8), by: 2, title: shown("x"), artist: shown("y") }]).unwrap();
    for by in [0, 2, u64::MAX] {
        rig.publish(|view| view.picks = Upto::new(vec![Pick { by, ..wrong[0].clone() }]).unwrap());
        assert_eq!(noes_to_host(&rig.seen), [(None, app::Why::NoOne)], "{by}");
        assert_eq!(rig.views(sam.conn), []);
    }
    // The answer to a change is still the answer, whatever came with it.
    rig.publish(|view| view.picks = Upto::none());
    rig.found(&mut sam, &[1]);
    rig.add(&mut sam, 1);
    let apply = rig.applies().pop().unwrap();
    rig.view.revision += 1;
    let view = HostView { picks: wrong.clone(), ..rig.view.clone() };
    rig.host(FromHost::Refused(app::Refused { run: rig.run, op: apply.op, why: WhyNot::Unavailable, view: Some(view.clone()) }));
    assert_eq!(noes_to_host(&rig.seen), [(None, app::Why::NoOne)]);
    assert_eq!(outcomes(&told(&rig.seen, sam.conn)), [Outcome::Unavailable]);
    rig.seen.clear();
    rig.add(&mut sam, 1);
    let apply = rig.applies().pop().unwrap();
    rig.host(FromHost::Applied(app::Applied { run: rig.run, op: apply.op, pick: Some(song(8)), view: view.clone() }));
    assert_eq!(noes_to_host(&rig.seen), [(None, app::Why::NoOne)]);
    assert_eq!(outcomes(&told(&rig.seen, sam.conn)), [Outcome::Unknown]);
    // And coming back with one is refused before anything is changed.
    rig.fact(Fact::Closed { device: rig.who.device, place: place(1), grace: true });
    let back = Who { place: place(2), ..rig.who };
    let (run, proof) = (rig.run, rig.proof.clone());
    assert!(matches!(rig.ask(back, FromHost::Attach(app::Attach { ask: 9, run, proof: proof.clone(), view })), ToHost::No(no) if no.ask == Some(9) && no.why == app::Why::NoOne));
    let view = rig.view.clone();
    assert!(matches!(rig.ask(back, FromHost::Attach(app::Attach { ask: 10, run, proof, view })), ToHost::Attached(_)));
}

/// Anything, in any order, for a long time: nothing is done twice, answered twice, said to
/// one who has gone, or left without an end.
#[test]
fn whatever_happens_the_bounds_hold() {
    let (mut long, mut done) = (0, 0);
    for seed in 1..=40u64 {
        let mut random = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut pick = move |of: u64| {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            (random >> 11) % of
        };
        let mut rig = Rig::new();
        let mut guests: Vec<Guest> = Vec::new();
        let mut open: Vec<Apply> = Vec::new();
        let mut queries: Vec<u64> = Vec::new();
        let (mut ops, mut settled, mut closed) = (HashSet::new(), HashMap::new(), HashSet::new());
        let (mut at, mut heard) = (0, rig.now);
        for step in 0..1_500 {
            long += usize::from(step == 1_499);
            rig.now += pick(2_500);
            let mut left = None;
            if rig.now - heard > 15_000 {
                heard = rig.now;
                rig.pulse();
            }
            let one = |pick: &mut dyn FnMut(u64) -> u64, len: usize| (len > 0).then(|| pick(len as u64) as usize);
            match pick(14) {
                0 | 1 => guests.extend(rig.try_join("Sam").ok()),
                2 => if let Some(index) = one(&mut pick, guests.len()) {
                    let conn = guests.swap_remove(index).conn;
                    let effects = rig.hall.gone(conn, rig.now, &mut rig.world);
                    assert_eq!(told(&effects, conn), []);
                    left = Some(conn);
                    rig.saw(effects);
                },
                3 | 4 => if let Some(index) = one(&mut pick, guests.len()) {
                    queries.extend(rig.search(&mut guests[index], "anything"));
                },
                5 | 6 | 7 => if let Some(index) = one(&mut pick, guests.len()) {
                    let number = pick(4) as u8 + 1;
                    rig.add(&mut guests[index], number);
                },
                8 => if let (Some(index), Some(song)) = (one(&mut pick, guests.len()), one(&mut pick, rig.view.picks.len())) {
                    let song = rig.view.picks[song].pick;
                    rig.withdraw(&mut guests[index], song);
                },
                // Sometimes long after it was given up on, and said twice.
                9 => if let Some(index) = one(&mut pick, open.len()) && rig.view.picks.len() < PICKS {
                    let apply = open.swap_remove(index);
                    rig.do_it(&apply);
                    let (run, view) = (rig.run, rig.view.clone());
                    rig.host(FromHost::Applied(app::Applied { run, op: apply.op, pick: Some(song(1)), view }));
                },
                10 | 11 => if let Some(query) = queries.pop() {
                    let found = Upto::new((1..4).map(|number| Song { handle: handle(number), title: shown("x"), artist: shown("y") }).collect());
                    let run = rig.run;
                    rig.host(FromHost::Matches(app::Matches { run, query, library: 1, found }));
                },
                12 => rig.pulse(),
                _ => {
                    let act = pick(3) + 1;
                    let now = rig.now;
                    if rig.hall.due(now).is_some_and(|due| due <= now) {
                        let effects = rig.hall.tick(now, &mut rig.world);
                        rig.saw(effects);
                        assert!(rig.hall.due(now).is_none_or(|due| due > now), "a tick leaves nothing overdue");
                    }
                    rig.fact(Fact::Seat(Some(seat(1, act, true))));
                    if pick(4) != 0 {
                        rig.publish(|_| {});
                    }
                }
            }
            if !rig.live() {
                break;
            }
            for effect in &rig.seen[at..] {
                match effect {
                    Effect::Host { say: ToHost::Apply(apply), .. } => {
                        assert!(ops.insert(apply.op), "sent twice");
                        open.push(apply.clone());
                    }
                    Effect::Host { say, .. } => assert!(say.encode().is_ok()),
                    Effect::Guests { to, say } => {
                        assert!(to.iter().all(|conn| !closed.contains(conn)), "said to one who has gone");
                        assert!(say.encode().is_ok());
                        if let ToGuest::Result(result) = say {
                            let was = settled.insert((to[0], result.n), result.outcome);
                            assert!(was.is_none_or(|was| was == result.outcome || was == Outcome::Unknown), "two answers to one change");
                        }
                    }
                    Effect::Close { conn, .. } => {
                        closed.insert(*conn);
                    }
                    Effect::Keep { .. } => panic!("no history is kept of this one"),
                }
            }
            at = rig.seen.len();
            closed.extend(left);
            guests.retain(|guest| !closed.contains(&guest.conn));
            let (_, members) = rig.hall.totals();
            assert!(members <= PLACES && guests.len() <= members);
        }
        done += settled.values().filter(|outcome| **outcome == Outcome::Added).count();
    }
    assert!(long > 20 && done > 200, "too little happened to show anything: {long} {done}");
}

/// A newer search that is refused leaves the older one to its answer, and neither it nor a
/// change that is refused costs a member any of its minute.
#[test]
fn what_is_refused_takes_nothing_from_the_member() {
    let mut rig = Rig::new();
    let mut sam = rig.join("Sam");
    let mut others: Vec<Guest> = (0..2).map(|number| rig.join(&format!("Guest {number}"))).collect();
    // The host has been asked all it may be in this second.
    let mine = rig.search(&mut sam, "river").expect("sent");
    for other in &mut others {
        rig.search(other, "lake").expect("sent");
    }
    rig.world.unsent = vec![Unsent::Search(mine)];
    for _ in 0..50 {
        assert_eq!(rig.search(&mut sam, "river run"), None, "busy");
    }
    assert_eq!(rig.world.unsent, [Unsent::Search(mine)], "the older one still goes");
    rig.seen.clear();
    let (run, library, found) = (rig.run, 1, Upto::new(vec![Song { handle: handle(1), title: shown("x"), artist: shown("y") }]));
    rig.host(FromHost::Matches(app::Matches { run, query: mine, library, found }));
    assert!(matches!(&told(&rig.seen, sam.conn)[..], [ToGuest::Matches(matches)] if matches.n == 1), "and is answered");
    // Fifty refusals later it has eleven left of its twelve, and its two changes at once.
    for _ in 0..50 {
        assert_eq!(outcomes(&rig.add(&mut sam, 99)), [Outcome::SearchAgain]);
    }
    rig.now += 1_000;
    assert!(matches!(rig.add(&mut sam, 1)[0], ToGuest::Pending(_)));
    let mut sent = 1;
    for _ in 0..40 {
        rig.now += 1_000;
        rig.pulse();
        sent += usize::from(rig.search(&mut sam, "again").is_some());
    }
    assert_eq!(sent, MEMBER_SEARCHES_PER_MINUTE);
}

/// A made-up way back is nobody's return: it is counted with the unknown links, over the whole
/// server, and shuts nobody out of the Jam it was tried on.
#[test]
fn made_up_ways_back_do_not_shut_a_jam() {
    let mut rig = Rig::new();
    let sam = rig.join("Sam");
    let (mut refused, mut busy) = (0, 0);
    for number in 0..ATTEMPTS_PER_MINUTE + 10 {
        let conn = rig.open().unwrap();
        let mut made = [7; 32];
        made[..8].copy_from_slice(&(number as u64).to_le_bytes());
        match &rig.say(conn, FromGuest::Resume(guest::Resume { proof: Proof::from_bytes(made) }))[..] {
            [ToGuest::No(no)] if no.why == guest::Why::PlaceGone => refused += 1,
            [ToGuest::No(no)] if no.why == guest::Why::Busy => busy += 1,
            other => panic!("{other:?}"),
        }
        rig.hall.gone(conn, rig.now, &mut rig.world);
        if number == JOINS_PER_MINUTE {
            rig.join("Ann");
        }
    }
    assert_eq!((refused, busy), (ATTEMPTS_PER_MINUTE, 10));
    // Its own people still come and go: thirty-eight more of the forty.
    rig.hall.gone(sam.conn, rig.now, &mut rig.world);
    let mut proof = sam.welcome.proof.clone();
    for _ in 0..JOINS_PER_MINUTE - 2 {
        let conn = rig.open().unwrap();
        let told = rig.say(conn, FromGuest::Resume(guest::Resume { proof }));
        let ToGuest::Welcome(welcome) = &told[0] else { panic!("{told:?}") };
        proof = welcome.proof.clone();
        rig.hall.gone(conn, rig.now, &mut rig.world);
    }
    let conn = rig.open().unwrap();
    assert!(matches!(&rig.say(conn, FromGuest::Resume(guest::Resume { proof }))[0], ToGuest::No(no) if no.why == guest::Why::Busy), "a real one is counted as before");
}

/// What the server asks of the host it must answer on a line that allows so many messages a
/// second: however many guests press at once, the host is asked three things in any second.
#[test]
fn the_host_is_never_asked_more_than_it_may_answer() {
    let mut rig = Rig::new();
    let mut guests: Vec<Guest> = (0..PLACES).map(|number| rig.join(&format!("Guest {number}"))).collect();
    for guest in guests.iter_mut().take(8) {
        rig.found(guest, &[1]);
        rig.now += 300;
    }
    rig.now += 2_000;
    rig.seen.clear();
    // The worst of it: a host that answers at once, so that nothing but the rule holds it.
    let (mut asked, mut added, mut busy) = (Vec::new(), 0, 0);
    let from = rig.now;
    for step in 0..40 {
        if step == 0 {
            for guest in guests.iter_mut().take(8) {
                assert!(matches!(rig.add(guest, 1)[0], ToGuest::Pending(_)));
            }
        }
        for guest in guests.iter_mut().skip(8).take(4) {
            if step % 4 == 0 {
                rig.search(guest, "anything");
            }
        }
        loop {
            let seen = std::mem::take(&mut rig.seen);
            let mut more = false;
            for effect in seen {
                match effect {
                    Effect::Host { say: ToHost::Apply(apply), .. } => {
                        (more, _) = (true, asked.push(rig.now));
                        rig.do_it(&apply);
                    }
                    Effect::Host { say: ToHost::Search(search), .. } => {
                        (more, _) = (true, asked.push(rig.now));
                        let (run, query, library) = (rig.run, search.query, rig.view.library);
                        rig.host(FromHost::Matches(app::Matches { run, query, library, found: Some(Upto::none()) }));
                    }
                    Effect::Guests { say: ToGuest::Result(result), .. } => {
                        assert_eq!(result.outcome, Outcome::Added);
                        added += 1;
                    }
                    Effect::Guests { say: ToGuest::No(no), .. } => {
                        assert_eq!(no.why, guest::Why::Busy);
                        busy += 1;
                    }
                    _ => {}
                }
            }
            if !more {
                break;
            }
        }
        rig.pass(100, true);
    }
    for (index, at) in asked.iter().enumerate() {
        assert!(asked[index..].iter().take_while(|later| **later < at + 1_000).count() <= HOST_ASKED_PER_SECOND, "from {}: {asked:?}", at - from);
    }
    assert_eq!(added, 8, "every song is added, in its turn");
    assert!(busy > 0, "a search past it is told so at once");
}

/// The first six steps of a line that doubles them, 1 to 32 seconds, are inside the wait, with
/// five seconds to open and attach. (A host's own line takes shorter ones while its Jam waits:
/// `client/jam_line_tests.rs`.) And a line that goes just before the host's next word was due has
/// the whole of it.
#[test]
fn a_jam_waits_longer_than_six_doubling_steps_of_a_line() {
    let tries: Time = (0..6).map(|n| (REOPEN_FIRST_MS << n).min(REOPEN_MAX_MS)).sum();
    assert!(tries + 5_000 <= GRACE_MS);
    assert_eq!(EXPIRE_MS, GRACE_MS + PULSE_MS);
}
