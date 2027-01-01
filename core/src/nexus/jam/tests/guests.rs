//! What a guest may do, each change once, and what it is told.

use super::*;

/// Every `no` a guest was given, with its number.
fn noes(told: &[ToGuest]) -> Vec<(guest::Why, Option<u64>)> {
    told.iter().filter_map(|told| match told {
        ToGuest::No(no) => Some((no.why, no.n)),
        _ => None,
    }).collect()
}

fn again(rig: &mut Rig, guest: &Guest, n: u64, number: u8) -> Vec<ToGuest> {
    let (run, generation) = (guest.welcome.run, guest.welcome.generation);
    rig.say(guest.conn, FromGuest::Add(guest::Add { n, run, generation, handle: handle(number), next: false }))
}

fn resume(rig: &mut Rig, proof: Proof) -> Result<(ConnId, Welcome), guest::Why> {
    let conn = rig.open()?;
    match &rig.say(conn, FromGuest::Resume(guest::Resume { proof }))[0] {
        ToGuest::Welcome(welcome) => Ok((conn, welcome.clone())),
        ToGuest::No(no) => {
            let why = no.why;
            rig.hall.gone(conn, rig.now, &mut rig.world);
            Err(why)
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_add_is_done_once_however_often_it_is_said() {
    let mut rig = Rig::new();
    let mut guest = rig.join("Sam");
    let found = rig.found(&mut guest, &[1, 2]);
    assert!(matches!(&found[..], [ToGuest::Matches(matches)] if matches.n == 1 && matches.found.len() == 2));
    rig.seen.clear();
    assert!(matches!(&rig.add(&mut guest, 1)[..], [ToGuest::Pending(pending)] if pending.n == 1));
    assert!(matches!(&again(&mut rig, &guest, 1, 1)[..], [ToGuest::Pending(pending)] if pending.n == 1));
    let applies = rig.applies();
    let [apply] = &applies[..] else { panic!("sent once, not {}", applies.len()) };
    assert_eq!((apply.op, apply.grant, apply.generation, apply.participant, apply.name.as_str(), apply.mode, apply.within_ms), (1, 1, 1, 1, "Sam", Mode::Waiting, CHANGE_WITHIN_MS));
    assert!(matches!(&apply.change, Change::Add(add) if add.handle == handle(1) && add.library == 1));
    rig.do_it(apply);
    // The list first, and then the word that it is in it.
    let told = told(&rig.seen, guest.conn);
    assert!(matches!(&told[..], [ToGuest::View(view), ToGuest::Result(result)] if view.later.len() == 1 && result.outcome == Outcome::Added), "{told:?}");
    for _ in 0..3 {
        assert_eq!(outcomes(&again(&mut rig, &guest, 1, 1)), [Outcome::Added]);
    }
    rig.do_it(apply);
    assert_eq!(rig.applies().len(), 0);
    // Numbers that are not the next do nothing, and use nothing up.
    for n in [0, 3, 50] {
        assert_eq!(noes(&again(&mut rig, &guest, n, 2)), [(guest::Why::OutOfOrder, Some(n))]);
    }
    assert!(matches!(&rig.add(&mut guest, 2)[..], [ToGuest::Pending(pending)] if pending.n == 2));
}

#[test]
fn an_answer_lost_with_the_connection_is_found_on_the_way_back() {
    let mut rig = Rig::new();
    let mut guest = rig.join("Sam");
    rig.found(&mut guest, &[1]);
    rig.seen.clear();
    rig.add(&mut guest, 1);
    let apply = rig.applies().remove(0);
    rig.hall.gone(guest.conn, rig.now, &mut rig.world);
    rig.do_it(&apply);
    assert_eq!(told(&rig.seen, guest.conn), []);
    let (conn, welcome) = resume(&mut rig, guest.welcome.proof).unwrap();
    assert_eq!((welcome.participant, welcome.next, welcome.next_search), (1, 2, 2));
    let told = rig.say(conn, FromGuest::Read(guest::Read { n: Some(1) }));
    assert!(matches!(&told[..], [ToGuest::View(view), ToGuest::Result(result)] if view.later.len() == 1 && result.outcome == Outcome::Added));
}

#[test]
fn no_answer_is_said_to_be_unknown_until_one_comes() {
    let mut rig = Rig::new();
    let mut guest = rig.join("Sam");
    rig.found(&mut guest, &[1, 2, 3]);
    rig.seen.clear();
    rig.add(&mut guest, 1);
    let sent = rig.applies().remove(0);
    rig.pass(CHANGE_WITHIN_MS - 1, false);
    assert_eq!(outcomes(&told(&rig.seen, guest.conn)), []);
    rig.pass(1, false);
    assert_eq!(outcomes(&told(&rig.seen, guest.conn)), [Outcome::Unknown]);
    assert_eq!(rig.applies().len(), 0, "and it is not sent again");
    assert!(!sent.in_time(sent.clock + sent.since_ms + CHANGE_WITHIN_MS) && sent.in_time(sent.clock + sent.since_ms));
    // It was done after all, and the answer comes late: the truth takes the place of the doubt.
    rig.do_it(&sent);
    assert_eq!(outcomes(&told(&rig.seen, guest.conn)), [Outcome::Added]);
    assert_eq!(outcomes(&again(&mut rig, &guest, 1, 1)), [Outcome::Added], "from then on");

    // One that never left the server was certainly not done.
    rig.now += 10_000;
    rig.pulse();
    rig.seen.clear();
    rig.add(&mut guest, 2);
    let unsent = rig.applies().remove(0);
    rig.world.unsent = vec![Unsent::Change(unsent.op)];
    rig.pass(CHANGE_WITHIN_MS, false);
    assert_eq!(outcomes(&told(&rig.seen, guest.conn)), [Outcome::Busy]);
}

#[test]
fn a_change_the_host_contradicts_is_not_called_done() {
    let mut rig = Rig::new();
    let mut guest = rig.join("Sam");
    rig.found(&mut guest, &[1, 2]);
    rig.add(&mut guest, 1);
    let apply = rig.applies().remove(0);
    let view = HostView { revision: 2, ..rig.view.clone() };
    rig.host(FromHost::Applied(app::Applied { run: rig.run, op: apply.op, pick: Some(song(1)), view: view.clone() }));
    assert_eq!(outcomes(&told(&rig.seen, guest.conn)), [Outcome::Unknown]);
    rig.seen.clear();
    rig.add(&mut guest, 2);
    let apply = rig.applies().remove(0);
    rig.host(FromHost::Refused(app::Refused { run: rig.run, op: apply.op, why: WhyNot::AlreadyWaiting, view: None }));
    assert_eq!(outcomes(&told(&rig.seen, guest.conn)), [Outcome::AlreadyWaiting]);
}

#[test]
fn a_guest_takes_back_its_own_and_nothing_else() {
    let mut rig = Rig::new();
    // The same nickname, as near as it may come, gives nothing.
    let (mut sam, mut copy) = (rig.join("Sam"), rig.join("Sam"));
    let pick = rig.pick(&mut sam, 1);
    let other = rig.pick(&mut copy, 2);
    rig.pass(1_000, true);
    rig.seen.clear();
    assert_eq!(outcomes(&rig.withdraw(&mut copy, pick)), [Outcome::NotYours]);
    assert_eq!(rig.applies().len(), 0);
    assert!(matches!(rig.withdraw(&mut sam, pick)[0], ToGuest::Pending(_)));
    let apply = rig.applies().remove(0);
    assert!(matches!(&apply.change, Change::Withdraw(gone) if gone.pick == pick));
    rig.do_it(&apply);
    assert_eq!(outcomes(&told(&rig.seen, sam.conn)), [Outcome::Withdrawn]);
    rig.pass(MINUTE, true);
    assert_eq!(outcomes(&rig.withdraw(&mut sam, pick)), [Outcome::Gone]);
    // Once it plays it is not waiting, and is nobody's to take back.
    rig.fact(Fact::Seat(Some(seat(1, 1, true))));
    rig.publish(|view| {
        (view.state, view.picks) = (Playing::Playing, Upto::none());
        view.now = playing(1).map(|now| app::Now { song: other, by: Some(2), ..now });
    });
    let view = rig.views(copy.conn).pop().unwrap();
    assert_eq!(view.now.unwrap().name.unwrap().as_str(), "Sam (2)");
    assert_eq!(outcomes(&rig.withdraw(&mut copy, other)), [Outcome::Playing]);
}

#[test]
fn a_song_is_picked_only_from_ones_own_fresh_results() {
    let mut rig = Rig::new();
    let (mut sam, mut ann) = (rig.join("Sam"), rig.join("Ann"));
    rig.found(&mut sam, &[1]);
    let refused = |rig: &mut Rig, guest: &mut Guest, number| {
        rig.now += 6_000;
        rig.pulse();
        outcomes(&rig.add(guest, number)) == [Outcome::SearchAgain]
    };
    assert!(refused(&mut rig, &mut ann, 1), "another guest's");
    assert!(refused(&mut rig, &mut sam, 9), "one never found");
    rig.found(&mut sam, &[2]);
    rig.found(&mut sam, &[3]);
    assert!(refused(&mut rig, &mut sam, 1), "two searches ago");
    assert!(!refused(&mut rig, &mut sam, 2));
    let apply = rig.applies().pop().unwrap();
    rig.do_it(&apply);
    rig.publish(|view| view.library = 2);
    assert!(refused(&mut rig, &mut sam, 3), "from before the library changed");
    rig.found(&mut sam, &[4]);
    rig.pass(SET_FOR_MS, true);
    assert!(refused(&mut rig, &mut sam, 4), "a minute old");
}

#[test]
fn a_search_is_answered_once_to_its_own_guest() {
    let mut rig = Rig::new();
    let (mut sam, ann) = (rig.join("Sam"), rig.join("Ann"));
    let conn = sam.conn;
    let matches = |rig: &mut Rig, query, found: Option<Vec<u8>>| {
        rig.seen.clear();
        let found = found.map(|found| Upto::new(found.iter().map(|number| Song { handle: handle(*number), title: shown("x"), artist: shown("y") }).collect()).unwrap());
        let run = rig.run;
        rig.host(FromHost::Matches(app::Matches { run, query, library: 1, found }));
        assert_eq!(told(&rig.seen, ann.conn), []);
        told(&rig.seen, conn)
    };
    let first = rig.search(&mut sam, "one").unwrap();
    rig.world.unsent = vec![Unsent::Search(first)];
    let second = rig.search(&mut sam, "two").unwrap();
    assert!(rig.world.unsent.is_empty(), "the older one, unsent, never goes");
    assert_eq!(matches(&mut rig, first, Some(vec![1])), [], "the older is answered no more");
    assert!(matches!(&matches(&mut rig, second, Some(vec![2]))[..], [ToGuest::Matches(found)] if found.n == 2));
    assert_eq!(matches(&mut rig, second, Some(vec![3])), []);
    assert_eq!(matches(&mut rig, 99, Some(vec![3])), []);

    rig.pass(1_000, true);
    let third = rig.search(&mut sam, "three").unwrap();
    assert_eq!(noes(&matches(&mut rig, third, None)), [(guest::Why::SearchUnavailable, Some(3))]);

    let late = rig.search(&mut sam, "four").unwrap();
    rig.seen.clear();
    rig.pass(SEARCH_WITHIN_MS, false);
    assert_eq!(noes(&told(&rig.seen, sam.conn)), [(guest::Why::SearchSlow, Some(4))]);
    assert_eq!(matches(&mut rig, late, Some(vec![1])), []);

    sam.search = 4;
    let slow = rig.search(&mut sam, "five").unwrap();
    rig.now += SEARCH_WITHIN_MS;
    assert_eq!(noes(&matches(&mut rig, slow, Some(vec![1]))), [(guest::Why::SearchSlow, Some(5))], "late, and said so though the tick has yet to come");
    rig.seen.clear();
    rig.pass(1, false);
    assert_eq!(noes(&told(&rig.seen, sam.conn)), [], "once");

    let n = |n, text: &str| FromGuest::Search(guest::Ask { n, text: Typed::new(text) });
    for (said, why, at) in [(n(5, "again"), guest::Why::ReadAgain, 5), (n(6, "  "), guest::Why::Text, 6)] {
        assert_eq!(noes(&rig.say(sam.conn, said)), [(why, Some(at))]);
    }
    rig.publish(|view| view.search = false);
    assert_eq!(noes(&rig.say(sam.conn, n(7, "off"))), [(guest::Why::SearchUnavailable, Some(7))]);

    // One removed while its search was out hears nothing of it.
    rig.publish(|view| view.search = true);
    sam.search = 7;
    let out = rig.search(&mut sam, "last").unwrap();
    let remove = FromHost::Remove(app::Remove { ask: 5, run: rig.run, participant: 1 });
    rig.ask(rig.who, remove);
    assert_eq!(matches(&mut rig, out, Some(vec![1])), []);
}

#[test]
fn who_may_come_in() {
    let mut rig = Rig::new();
    for (name, why) in [("", guest::Why::Name), ("Host", guest::Why::Name)] {
        assert_eq!(rig.try_join(name).err(), Some(why));
    }
    let conn = rig.open().unwrap();
    let join = |terms| FromGuest::Join(guest::Join { name: Typed::new("Sam"), terms });
    assert_eq!(noes(&rig.say(conn, join(2))), [(guest::Why::Terms, None)]);
    assert_eq!(noes(&rig.say(conn, FromGuest::Read(guest::Read { n: None }))), [(guest::Why::OutOfOrder, None)]);
    // A refusal may be put right on the same socket; a second joining may not.
    assert!(matches!(rig.say(conn, join(1))[0], ToGuest::Welcome(_)));
    assert_eq!(noes(&rig.say(conn, join(1))), [(guest::Why::OutOfOrder, None)]);
    assert_eq!(rig.hall.totals(), (1, 1));

    // Five seconds to say so.
    let slow = rig.open().unwrap();
    rig.seen.clear();
    rig.pass(JOIN_WITHIN_MS, false);
    assert_eq!(rig.closes(), [(slow, Closing::TooSlow)]);
    assert!(rig.say(slow, join(1)).is_empty());

}

/// Everyone is told who is there now: not one whose place is only held, and the host not as one
/// of them. A sign of life is answered, so that a page knows its line.
#[test]
fn guests_are_told_who_is_there() {
    let mut rig = Rig::new();
    let mut first = rig.join("Sam");
    let second = rig.join("sam");
    let people = |told: &[ToGuest]| told.iter().rev().find_map(|said| match said {
        ToGuest::View(view) => Some((view.here, view.people.iter().map(|person| (person.participant, person.name.as_str().to_owned())).collect::<Vec<_>>())),
        _ => None,
    }).expect("a state");
    let sam = (1, "Sam".to_owned());
    assert_eq!(people(&told(&rig.seen, first.conn)), (2, vec![sam.clone(), (2, "sam (2)".into())]));
    rig.hall.gone(second.conn, rig.now, &mut rig.world);
    rig.found(&mut first, &[1]);
    let read = rig.say(first.conn, FromGuest::Read(guest::Read { n: None }));
    assert_eq!(people(&read), (1, vec![sam]));
    assert!(matches!(&rig.say(first.conn, FromGuest::Beat(Default::default()))[..], [ToGuest::Beat(_)]));
    // One that has not come in is told nothing for it, and has no more time for it.
    let opening = rig.open().unwrap();
    assert!(rig.say(opening, FromGuest::Beat(Default::default())).is_empty());
    rig.closes();
    rig.pass(JOIN_WITHIN_MS, true);
    assert!(rig.closes().contains(&(opening, Closing::TooSlow)));
}

/// Whoever holds every opening and says nothing keeps nobody out: one more takes the place of
/// the oldest, and one coming back has its own.
#[test]
fn openings_that_say_nothing_keep_nobody_out() {
    let mut rig = Rig::new();
    let sam = rig.join("Sam");
    rig.hall.gone(sam.conn, rig.now, &mut rig.world);
    let mut proof = sam.welcome.proof;
    for _ in 0..3 {
        let held: Vec<ConnId> = (0..OPENINGS).map(|_| { rig.now += 1; rig.open().unwrap() }).collect();
        rig.seen.clear();
        // Each has a moment to say who it is, whoever else comes.
        assert_eq!(rig.open().err(), Some(guest::Why::Busy));
        rig.now = rig.now + OPENING_KEPT_MS - OPENINGS as u64;
        assert_eq!((rig.open().err(), rig.closes()), (Some(guest::Why::Busy), vec![]));
        rig.now += 1;
        let (conn, welcome) = resume(&mut rig, proof).expect("its place was held");
        assert_eq!(rig.closes(), [(held[0], Closing::TooSlow)], "the oldest alone");
        assert_eq!(rig.open().err(), None, "the one that came in has left an opening");
        assert!(rig.say(held[0], FromGuest::Beat(Default::default())).is_empty());
        rig.hall.gone(conn, rig.now, &mut rig.world);
        proof = welcome.proof;
        rig.now += JOIN_WITHIN_MS;
        rig.pass(0, true);
    }
}

/// The openings of one Jam are no other's to lose: it is the link with the most of them that
/// gives way, at once, and a guest of another has its whole five seconds.
#[test]
fn a_crowd_at_one_jams_door_is_not_at_anothers() {
    let mut rig = Rig::new();
    let ours = rig.link.clone();
    let theirs = rig.start(who(2), waiting_view()).unwrap().link;
    let crowd: Vec<ConnId> = (0..OPENINGS).map(|_| rig.open().unwrap()).collect();
    rig.seen.clear();
    rig.link = theirs;
    let slow: Vec<ConnId> = (0..OPENINGS / 2).map(|_| rig.open().unwrap()).collect();
    assert_eq!(rig.closes(), crowd[..OPENINGS / 2].iter().map(|conn| (*conn, Closing::TooSlow)).collect::<Vec<_>>());
    // As many as the others have, and then it is their own that they wait for.
    assert_eq!(rig.open().err(), Some(guest::Why::Busy));
    // However many come and go at the first door meanwhile.
    rig.link = ours;
    for _ in 0..40 {
        rig.now += JOIN_WITHIN_MS / 50;
        let _ = rig.open();
    }
    for conn in slow {
        assert!(matches!(rig.say(conn, FromGuest::Join(guest::Join { name: Typed::new("Ann"), terms: 1 }))[..], [ToGuest::Welcome(_), ..]));
    }
}

#[test]
fn twenty_places_and_sixty_four_over_all() {
    let mut rig = Rig::new();
    let mut guests: Vec<Guest> = (0..PLACES).map(|number| rig.join(&format!("Guest {number}"))).collect();
    assert_eq!(rig.try_join("Late").err(), Some(guest::Why::Full));
    // A held place gives way to somebody new (`a_full_room_lets_go_of_the_one_away_longest`).
    let held = guests.pop().unwrap();
    rig.hall.gone(held.conn, rig.now, &mut rig.world);
    assert!(rig.try_join("Late").is_ok());
    assert_eq!(resume(&mut rig, held.welcome.proof).err(), Some(guest::Why::PlaceGone));
    // One who leaves gives theirs up at once.
    let left = guests.pop().unwrap();
    rig.say(left.conn, FromGuest::Leave(super::super::form::Nothing {}));
    assert!(rig.try_join("Later").is_ok());
    assert!(resume(&mut rig, left.welcome.proof).is_err());

    let first = rig.link.clone();
    for account in 2..=4 {
        rig.link = rig.start(who(account), waiting_view()).unwrap().link;
        for number in 0..if account == 4 { 4 } else { PLACES } {
            rig.join(&format!("Guest {number}"));
        }
    }
    assert_eq!(rig.hall.totals(), (4, GUESTS));
    assert_eq!(rig.try_join("Late").err(), Some(guest::Why::Busy));
    // The whole house being full costs no host its say.
    rig.link = first;
    let replace = FromHost::Replace(app::Replace { ask: 5, run: rig.run, generation: 1 });
    assert!(matches!(rig.ask(rig.who, replace), ToHost::Replaced(_)));
    assert_eq!(rig.hall.totals(), (4, GUESTS - PLACES));
}

#[test]
fn a_way_back_is_one_use_and_has_no_clock() {
    let mut rig = Rig::new();
    let guest = rig.join("Sam");
    // Back while the old connection is still thought open: that one closes.
    rig.seen.clear();
    let (second, welcome) = resume(&mut rig, guest.welcome.proof).unwrap();
    assert_eq!((rig.closes(), welcome.participant, welcome.name.as_str()), (vec![(guest.conn, Closing::Replaced)], 1, "Sam"));
    // Until it is heard on the new one, its answer may have been lost on the way: the proof it
    // still has is good, and the one it never had gives way to another.
    let lost = welcome.proof;
    rig.hall.gone(second, rig.now, &mut rig.world);
    let (second, welcome) = resume(&mut rig, guest.welcome.proof).expect("not used up yet");
    assert_eq!((welcome.participant, rig.hall.totals()), (1, (1, 1)));
    assert_eq!(resume(&mut rig, lost).err(), Some(guest::Why::PlaceGone), "nobody's now");
    rig.say(second, FromGuest::Beat(Default::default()));
    assert_eq!(resume(&mut rig, guest.welcome.proof).err(), Some(guest::Why::PlaceGone), "used up");
    // The old connection's own end, coming late, is not the new one's.
    rig.hall.gone(guest.conn, rig.now, &mut rig.world);
    assert!(!rig.say(second, FromGuest::Read(guest::Read { n: None })).is_empty());

    rig.hall.gone(second, rig.now, &mut rig.world);
    rig.pass(5 * MINUTE, true);
    let (third, welcome) = resume(&mut rig, welcome.proof).unwrap();
    rig.hall.gone(third, rig.now, &mut rig.world);
    rig.pass(5 * MINUTE, true);
    assert!(resume(&mut rig, welcome.proof).is_ok(), "held still, with no clock on it");
    assert_eq!(rig.hall.totals(), (1, 1));
}

#[test]
fn five_songs_each_and_one_change_at_a_time() {
    let mut rig = Rig::new();
    let mut guest = rig.join("Sam");
    for number in 1..=5 {
        rig.pick(&mut guest, number);
        rig.now += 6_000;
        rig.pulse();
    }
    rig.found(&mut guest, &[6]);
    assert_eq!(outcomes(&rig.add(&mut guest, 6)), [Outcome::FiveWaiting]);
    rig.now += 12_000;
    rig.pulse();
    let pick = rig.view.picks[0].pick;
    assert!(matches!(rig.withdraw(&mut guest, pick)[0], ToGuest::Pending(_)));
    assert_eq!(outcomes(&rig.withdraw(&mut guest, pick)), [Outcome::Busy], "the one before is not settled");
}

#[test]
fn changes_go_to_the_host_one_at_a_time_in_order() {
    let mut rig = Rig::new();
    let mut guests: Vec<Guest> = (0..10).map(|number| rig.join(&format!("Guest {number}"))).collect();
    for (number, guest) in guests.iter_mut().enumerate() {
        rig.found(guest, &[number as u8 + 1]);
    }
    rig.pass(1_000, true);
    rig.seen.clear();
    let mut said = Vec::new();
    for (number, guest) in guests.iter_mut().enumerate() {
        said.push(rig.add(guest, number as u8 + 1));
    }
    assert!(said[..9].iter().all(|told| matches!(told[0], ToGuest::Pending(_))));
    assert_eq!(outcomes(&said[9]), [Outcome::Busy], "one out and eight waiting");
    for participant in 1..=9 {
        let applies = rig.applies();
        assert_eq!(applies.iter().map(|apply| apply.participant).collect::<Vec<_>>(), [participant]);
        rig.pass(400, true);
        rig.do_it(&applies[0]);
    }
    assert_eq!((rig.applies().len(), rig.view.picks.len()), (0, 9));
}

#[test]
fn those_waiting_for_a_host_that_stops_answering_are_told() {
    let mut rig = Rig::new();
    let (mut sam, mut ann) = (rig.join("Sam"), rig.join("Ann"));
    rig.found(&mut sam, &[1]);
    rig.found(&mut ann, &[2]);
    rig.add(&mut sam, 1);
    rig.add(&mut ann, 2);
    rig.seen.clear();
    rig.pass(CHANGE_WITHIN_MS, false);
    assert_eq!(outcomes(&told(&rig.seen, sam.conn)), [Outcome::Unknown]);
    assert_eq!(outcomes(&told(&rig.seen, ann.conn)), [Outcome::Busy]);
    assert_eq!(rig.applies().len(), 0);
}

#[test]
fn a_change_bound_to_the_old_music_is_not_sent() {
    let mut rig = Rig::starting(Who { seat: Some(seat(1, 1, true)), ..who(1) }, HostView { state: Playing::Playing, now: playing(1), ..waiting_view() });
    let (mut sam, mut ann) = (rig.join("Sam"), rig.join("Ann"));
    rig.found(&mut sam, &[1]);
    rig.found(&mut ann, &[2]);
    rig.add(&mut sam, 1);
    rig.add(&mut ann, 2);
    let sent = rig.applies().remove(0);
    rig.world.unsent = vec![Unsent::Change(sent.op)];
    rig.fact(Fact::Seat(Some(seat(1, 2, true))));
    for conn in [sam.conn, ann.conn] {
        assert_eq!(outcomes(&told(&rig.seen, conn)), [Outcome::Changed]);
    }
    assert_eq!(rig.applies().len(), 0);
}

#[test]
fn reading_again_is_once_a_second() {
    let mut rig = Rig::new();
    let guest = rig.join("Sam");
    let read = || FromGuest::Read(guest::Read { n: None });
    assert!(matches!(&rig.say(guest.conn, read())[..], [ToGuest::View(_)]));
    rig.now += READ_EVERY_MS - 1;
    assert_eq!(noes(&rig.say(guest.conn, read())), [(guest::Why::TooFast, None)]);
    rig.now += 1;
    assert!(matches!(&rig.say(guest.conn, read())[..], [ToGuest::View(_)]));
}

#[test]
fn a_station_is_shown_as_one_and_names_no_song() {
    let mut rig = Rig::starting(Who { seat: Some(seat(1, 1, true)), ..who(1) }, HostView { state: Playing::Radio, ..waiting_view() });
    let guest = rig.join("Sam");
    let view = rig.views(guest.conn).pop().unwrap();
    assert_eq!((view.state, view.now), (State::Radio, None));
}

/// A phone in a pocket, however long, keeps its place while the Jam lasts: the same person,
/// under its name, with its picks and the right to take them back (J5b). There is no clock on it.
#[test]
fn a_place_is_held_for_as_long_as_the_jam_lasts() {
    let mut rig = Rig::starting(Who { seat: Some(seat(1, 1, true)), ..who(1) }, waiting_view());
    let mut sam = rig.join("Sam");
    let pick = rig.pick(&mut sam, 1);
    rig.hall.gone(sam.conn, rig.now, &mut rig.world);
    rig.pass(3 * MINUTE, true);
    let (conn, welcome) = resume(&mut rig, sam.welcome.proof).expect("its place, three minutes on");
    rig.say(conn, FromGuest::Beat(Default::default()));
    rig.hall.gone(conn, rig.now, &mut rig.world);
    rig.pass(4 * 60 * MINUTE, true);
    assert!(rig.live());
    let (conn, welcome) = resume(&mut rig, welcome.proof).expect("its place, four hours on");
    assert_eq!((welcome.participant, welcome.name.as_str()), (sam.welcome.participant, "Sam"));
    let mut back = Guest { conn, n: welcome.next - 1, welcome, search: 0 };
    assert!(matches!(rig.withdraw(&mut back, pick)[0], ToGuest::Pending(_)), "its pick is still its own to take back");
}

/// When every place is taken and somebody new comes, the one away the longest gives theirs up.
/// One the host removed, or whose link was replaced, never comes back by itself.
#[test]
fn a_full_room_lets_go_of_the_one_away_longest() {
    let mut rig = Rig::starting(Who { seat: Some(seat(1, 1, true)), ..who(1) }, waiting_view());
    let mut guests: Vec<Guest> = (0..PLACES).map(|number| rig.join(&format!("Guest {number}"))).collect();
    assert_eq!(rig.try_join("Late").err(), Some(guest::Why::Full), "everyone here: full");
    let longest = guests.remove(0);
    rig.hall.gone(longest.conn, rig.now, &mut rig.world);
    rig.pass(10_000, true);
    let shorter = guests.remove(0);
    rig.hall.gone(shorter.conn, rig.now, &mut rig.world);
    rig.pass(10_000, true);
    rig.join("Late");
    assert_eq!(resume(&mut rig, longest.welcome.proof).err(), Some(guest::Why::PlaceGone), "its place went to the newcomer");
    assert!(resume(&mut rig, shorter.welcome.proof).is_ok(), "the other away keeps theirs");
    assert_eq!(rig.try_join("Later").err(), Some(guest::Why::Full), "everyone here again: full");

    // Removed by the host while away: gone for good.
    let removed = guests.pop().unwrap();
    rig.hall.gone(removed.conn, rig.now, &mut rig.world);
    let remove = FromHost::Remove(app::Remove { ask: 5, run: rig.run, participant: removed.welcome.participant });
    rig.ask(rig.who, remove);
    rig.pass(5 * MINUTE, true);
    assert_eq!(resume(&mut rig, removed.welcome.proof).err(), Some(guest::Why::PlaceGone));
    // The link replaced while away: nobody comes back by the old one.
    let away = guests.pop().unwrap();
    rig.hall.gone(away.conn, rig.now, &mut rig.world);
    let replace = FromHost::Replace(app::Replace { ask: 6, run: rig.run, generation: 1 });
    assert!(matches!(rig.ask(rig.who, replace), ToHost::Replaced(_)));
    assert_eq!(resume(&mut rig, away.welcome.proof).err(), Some(guest::Why::Unavailable));
}

/// One the host removed may come back by the same link, as anyone with it may (the owner, 21 Dec:
/// a removed guest can come back by a valid link). They come back as someone new: a new number,
/// their name told apart from the one their old picks still show, and those picks not theirs to
/// take back. Their old way back stays gone.
#[test]
fn a_removed_guest_joins_again_by_the_same_link_as_someone_new() {
    let mut rig = Rig::new();
    let mut sam = rig.join("Sam");
    let old = rig.pick(&mut sam, 1);
    let remove = FromHost::Remove(app::Remove { ask: 5, run: rig.run, participant: sam.welcome.participant });
    assert!(matches!(rig.ask(rig.who, remove), ToHost::Done(_)));
    assert!(rig.closes().contains(&(sam.conn, Closing::Removed)));
    rig.pass(1_000, true);
    assert_eq!(resume(&mut rig, sam.welcome.proof).err(), Some(guest::Why::PlaceGone), "the old way back is gone");

    let mut back = rig.try_join("Sam").expect("the same link lets them in again");
    assert_ne!(back.welcome.participant, sam.welcome.participant, "someone new");
    assert_eq!(back.welcome.name.as_str(), "Sam (2)", "told apart from the name the old pick shows");
    rig.pass(1_000, true);
    rig.seen.clear();
    assert_eq!(outcomes(&rig.withdraw(&mut back, old)), [Outcome::NotYours], "the old pick is not theirs");
    assert!(rig.view.picks.iter().any(|pick| pick.pick == old && pick.by == sam.welcome.participant), "and keeps its credit");
    rig.pass(MINUTE, true);
    let new = rig.pick(&mut back, 2);
    assert!(rig.view.picks.iter().any(|pick| pick.pick == new && pick.by == back.welcome.participant), "they can add again");
}
