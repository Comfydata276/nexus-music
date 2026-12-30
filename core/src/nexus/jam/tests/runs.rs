//! A run from its start to each of its ends, with a scripted host.

use super::*;
use super::super::app::Ending;

fn attach(rig: &Rig, proof: Proof) -> FromHost {
    FromHost::Attach(app::Attach { ask: 9, run: rig.run, proof, view: rig.view.clone() })
}

fn lost_line(rig: &Rig) -> Fact {
    Fact::Closed { device: rig.who.device, place: rig.who.place, grace: true }
}

#[test]
fn a_jam_starts_in_silence_and_goes_on_into_the_first_song() {
    let mut rig = Rig::new();
    assert!(rig.live());
    let ToHost::Mine(mine) = rig.ask(rig.who, FromHost::Read(app::Ask { ask: 3 })) else { panic!() };
    let jam = mine.jam.unwrap();
    assert_eq!((jam.run, jam.grant, jam.generation, jam.revision, jam.lasts_ms, jam.quiet_ms), (rig.run, 1, 1, 1, LASTS_MS, Some(QUIET_MS)));
    let mut guest = rig.join("Sam");
    let view = rig.views(guest.conn).pop().unwrap();
    assert_eq!((view.state, view.open, view.here, view.now.is_none(), view.later.len()), (State::Waiting, true, 1, true, 0));

    let pick = rig.pick(&mut guest, 1);
    let view = rig.views(guest.conn).pop().unwrap();
    assert_eq!((view.state, view.later[0].entry, view.later[0].name.as_ref().unwrap().as_str()), (State::Waiting, pick, "Sam"));

    // The first song: the device takes the seat, then says what plays.
    rig.fact(Fact::Seat(Some(seat(1, 1, true))));
    assert_eq!(rig.views(guest.conn).pop().unwrap().state, State::Changing);
    rig.publish(|view| (view.state, view.now, view.picks) = (Playing::Playing, playing(9), view.picks.clone()));
    let view = rig.views(guest.conn).pop().unwrap();
    assert_eq!((view.state, view.open, view.now.unwrap().ago_ms, view.later[0].entry), (State::Playing, true, 5, pick));
    let ToHost::Mine(mine) = rig.ask(rig.who, FromHost::Read(app::Ask { ask: 4 })) else { panic!() };
    assert_eq!(mine.jam.unwrap().quiet_ms, None);
}

#[test]
fn a_draft_is_one_lines_once_and_for_half_a_minute() {
    let mut rig = Rig::new();
    let other = who(2);
    let draft = |rig: &mut Rig| match rig.ask(other, FromHost::Prepare(app::Ask { ask: 1 })) {
        ToHost::Prepared(prepared) => (prepared.draft, prepared.mode, prepared.within_ms),
        other => panic!("{other:?}"),
    };
    let start = |rig: &mut Rig, who, draft| match rig.ask(who, FromHost::Start(app::Start { ask: 2, draft, view: waiting_view(), record: None })) {
        ToHost::Started(_) => None,
        ToHost::No(no) => Some((no.ask, no.why)),
        other => panic!("{other:?}"),
    };
    let gone = Some((Some(2), app::Why::DraftGone));

    let (late, mode, within) = draft(&mut rig);
    assert_eq!((mode, within), (Mode::Waiting, DRAFT_FOR_MS));
    rig.pass(DRAFT_FOR_MS - 1, true);
    rig.pulse();
    rig.now += 1;
    assert_eq!(start(&mut rig, other, late), gone);

    let (elsewhere, ..) = draft(&mut rig);
    assert_eq!(start(&mut rig, Who { place: place(2), ..other }, elsewhere), gone);

    let (older, ..) = draft(&mut rig);
    let (newer, ..) = draft(&mut rig);
    assert_eq!(start(&mut rig, other, older), gone);
    assert_eq!(start(&mut rig, other, newer), gone, "a wrong guess uses the draft up");

    let (closed, ..) = draft(&mut rig);
    rig.hall.happened(other.account, Fact::Closed { device: other.device, place: other.place, grace: true }, rig.now, &mut rig.world);
    assert!(!rig.hall.watches(other.account));
    assert_eq!(start(&mut rig, other, closed), gone);

    let (good, ..) = draft(&mut rig);
    assert_eq!(start(&mut rig, other, good), None);
    // Said again, after an answer that was lost: there is a run, and it is asked about.
    assert_eq!(start(&mut rig, other, good), Some((Some(2), app::Why::Already)));
}

#[test]
fn only_the_device_that_may_play_starts_one() {
    let playing_view = || HostView { state: Playing::Playing, now: playing(1), ..waiting_view() };
    let by = |by| HostView { state: Playing::Playing, now: playing(1).map(|now| app::Now { by, ..now }), ..waiting_view() };
    let ours = Some(seat(1, 1, true));
    for (what, who, view, why) in [
        ("not judged", Who { judged: false, ..who(2) }, waiting_view(), Some(app::Why::NotJudged)),
        ("another has the seat", Who { seat: Some(seat(2, 1, false)), ..who(2) }, waiting_view(), Some(app::Why::OtherDevice)),
        ("its own seat is away", Who { seat: Some(Seat { away: true, ..seat(1, 1, true) }), ..who(2) }, waiting_view(), Some(app::Why::OtherDevice)),
        ("in the car", Who { seat: Some(Seat { car: true, ..seat(1, 1, true) }), ..who(2) }, playing_view(), Some(app::Why::Car)),
        ("a song and no seat", who(2), playing_view(), Some(app::Why::NoSeat)),
        ("a song asked for by somebody", Who { seat: ours, ..who(2) }, by(Some(1)), Some(app::Why::Unreadable)),
        ("a song and the seat", Who { seat: ours, ..who(2) }, playing_view(), None),
    ] {
        let mut rig = Rig::new();
        assert_eq!(rig.start(who, view).err(), why, "{what}");
        assert_eq!(rig.hall.totals().0, if why.is_none() { 2 } else { 1 }, "{what}");
    }
}

#[test]
fn eight_jams_and_none_without_random_bytes() {
    let mut rig = Rig::new();
    rig.world.dry = true;
    assert_eq!(rig.start(who(2), waiting_view()).err(), Some(app::Why::Busy));
    let replace = FromHost::Replace(app::Replace { ask: 5, run: rig.run, generation: 1 });
    assert!(matches!(rig.ask(rig.who, replace), ToHost::No(no) if no.why == app::Why::Busy));
    assert!(rig.open().is_ok(), "and the old link still works");
    rig.world.dry = false;
    for account in 2..=JAMS as u64 {
        assert!(rig.start(who(account), waiting_view()).is_ok());
    }
    assert_eq!(rig.start(who(20), waiting_view()).err(), Some(app::Why::Busy));
    let end = FromHost::End(app::EndRun { ask: 6, run: rig.run, record: None, last: None });
    assert!(matches!(rig.ask(rig.who, end), ToHost::Done(_)));
    assert!(rig.start(who(20), waiting_view()).is_ok());
}

#[test]
fn every_ending_the_server_can_see_ends_it() {
    let device = DeviceId::new(1).unwrap();
    let closed = |grace| Fact::Closed { device, place: place(1), grace };
    for (fact, why) in [
        (Fact::Seat(Some(seat(2, 1, false))), Some(Ending::OtherDevice)),
        (Fact::Seat(Some(Seat { car: true, ..seat(1, 1, true) })), Some(Ending::Car)),
        (closed(false), Some(Ending::HostLost)),
        (Fact::Leaving(device), Some(Ending::Left)),
        (Fact::Car(device), Some(Ending::Car)),
        (Fact::SignedOut(SessionId::new(1).unwrap()), Some(Ending::SignedOut)),
        (Fact::Restored, Some(Ending::Restored)),
        // And what is another device's, or another session's, does not.
        (closed(true), None),
        (Fact::Closed { device, place: place(2), grace: false }, None),
        (Fact::Closed { device: DeviceId::new(2).unwrap(), place: place(1), grace: false }, None),
        (Fact::Leaving(DeviceId::new(2).unwrap()), None),
        (Fact::Car(DeviceId::new(2).unwrap()), None),
        (Fact::SignedOut(SessionId::new(2).unwrap()), None),
        (Fact::Seat(None), None),
        (Fact::Seat(Some(seat(1, 1, true))), None),
    ] {
        let mut rig = Rig::new();
        let guest = rig.join("Sam");
        let (proof, link) = (guest.welcome.proof, rig.link.invitation());
        rig.seen.clear();
        rig.fact(fact);
        assert_eq!((rig.over(), rig.live()), (why, why.is_none()), "{fact:?}");
        if why.is_none() {
            continue;
        }
        // The guest hears only that it is over, and neither the link nor the proof is any use.
        assert_eq!(rig.closes(), [(guest.conn, Closing::Ended)], "{fact:?}");
        assert_eq!(rig.hall.open(ConnId(99), &link, rig.now), Err(guest::Why::Unavailable));
        assert!(rig.say(guest.conn, FromGuest::Resume(guest::Resume { proof })).is_empty());
        let again = attach(&rig, rig.proof);
        assert!(matches!(rig.ask(rig.who, again), ToHost::No(no) if no.why == app::Why::NoJam));
        assert_eq!(rig.hall.due(rig.now), None);
    }
}

#[test]
fn an_end_is_final_before_anybody_is_told() {
    let mut rig = Rig::new();
    let (mut first, mut second) = (rig.join("Sam"), rig.join("Ann"));
    rig.found(&mut first, &[1]);
    rig.found(&mut second, &[2]);
    rig.pass(1_000, true);
    rig.add(&mut first, 1);
    rig.add(&mut second, 2);
    let applies = rig.applies();
    assert_eq!(applies.len(), 1, "one at a time");
    // The one sent has not left the server, and a search waits beside it.
    let query = rig.search(&mut second, "something").unwrap();
    rig.world.unsent = vec![Unsent::Change(applies[0].op), Unsent::Search(query), Unsent::People];
    rig.seen.clear();
    let end = FromHost::End(app::EndRun { ask: 7, run: rig.run, record: None, last: None });
    let effects = rig.hall.host(rig.who, end, rig.now, &mut rig.world);
    assert!(rig.world.unsent.is_empty(), "nothing of it goes to the host after its end");
    // Nothing but the closing, and the answer last.
    assert!(matches!(&effects[..], [Effect::Close { .. }, Effect::Close { .. }, Effect::Host { say: ToHost::Done(_), .. }]), "{effects:?}");
    assert!(!rig.live());
    // What was on its way does nothing to it, or to the next one.
    rig.start(rig.who, waiting_view()).unwrap();
    rig.seen.clear();
    rig.view.revision += 1;
    let applied = FromHost::Applied(app::Applied { run: rig.run, op: applies[0].op, pick: Some(song(1)), view: rig.view.clone() });
    assert!(matches!(rig.ask(rig.who, applied), ToHost::No(no) if no.ask.is_none() && no.why == app::Why::NoJam));
    assert!(rig.add(&mut first, 1).is_empty() && rig.seen.iter().all(|effect| matches!(effect, Effect::Host { .. })));
}

#[test]
fn an_old_link_is_no_way_into_the_next_jam() {
    let mut rig = Rig::new();
    let guest = rig.join("Sam");
    let end = FromHost::End(app::EndRun { ask: 7, run: rig.run, record: None, last: None });
    rig.ask(rig.who, end);
    rig.start(rig.who, waiting_view()).unwrap();
    assert_eq!(rig.open().err(), Some(guest::Why::Unavailable));
    assert!(rig.add(&mut Guest { conn: guest.conn, welcome: guest.welcome, n: 0, search: 0 }, 1).is_empty());
}

#[test]
fn a_run_whose_line_is_there_is_not_taken_to_another() {
    let mut rig = Rig::new();
    let take = attach(&rig, rig.proof);
    assert!(matches!(rig.ask(Who { place: place(2), ..rig.who }, take.clone()), ToHost::No(no) if no.why == app::Why::NoJam));
    // On its own line, an attach whose answer was lost may be said again.
    assert!(matches!(rig.ask(rig.who, take), ToHost::Attached(attached) if attached.jam.grant == 2));
}

#[test]
fn the_same_device_comes_back_inside_seventy_seconds_and_not_after() {
    let mut rig = Rig::new();
    let mut guest = rig.join("Sam");
    rig.found(&mut guest, &[1]);
    rig.seen.clear();
    rig.fact(lost_line(&rig));
    assert_eq!(rig.views(guest.conn).pop().unwrap().state, State::HostAway);
    assert_eq!(outcomes(&rig.add(&mut guest, 1)), [Outcome::HostAway]);
    let publish = FromHost::Pulse(app::Pulse { run: rig.run, grant: 1, revision: 1, clock: 5 });
    assert!(matches!(rig.ask(rig.who, publish), ToHost::No(no) if no.why == app::Why::NoJam), "not until it is attached");

    rig.pass(GRACE_MS - 1, false);
    let back = Who { place: place(2), ..rig.who };
    for (what, who, proof) in [
        ("another proof", back, Proof::from_bytes([99; 32])),
        ("another device", Who { device: DeviceId::new(2).unwrap(), ..back }, rig.proof),
        ("another session", Who { session: SessionId::new(2).unwrap(), ..back }, rig.proof),
        ("another account", Who { account: AccountId::new(2).unwrap(), ..back }, rig.proof),
        ("not judged yet", Who { judged: false, ..back }, rig.proof),
    ] {
        let attach = attach(&rig, proof);
        assert!(matches!(rig.ask(who, attach), ToHost::No(no) if no.why == app::Why::NoJam), "{what}");
    }
    rig.view.revision += 1;
    let again = attach(&rig, rig.proof);
    let ToHost::Attached(attached) = rig.ask(back, again) else { panic!() };
    assert_eq!((attached.jam.grant, attached.jam.revision, attached.jam.people.len()), (2, 2, 1));
    let view = rig.views(guest.conn).pop().unwrap();
    assert_eq!((view.state, view.open), (State::Waiting, true));
    // The old line's going, heard of late, is not the new one's.
    let old = lost_line(&rig);
    (rig.who, rig.grant) = (back, 2);
    rig.fact(old);
    assert_eq!(rig.views(guest.conn).len(), 0);

    let gone = lost_line(&rig);
    rig.fact(gone);
    rig.pass(GRACE_MS, false);
    assert_eq!(rig.over(), None, "nobody is there to tell");
    assert_eq!((rig.live(), rig.closes()), (false, vec![(guest.conn, Closing::Ended)]));
    let again = attach(&rig, rig.proof);
    assert!(matches!(rig.ask(rig.who, again), ToHost::No(no) if no.why == app::Why::NoJam));
}

/// Seventy seconds, whole, even for a line that went just before the host's next word was due.
#[test]
fn a_host_whose_line_was_lost_a_minute_ago_comes_back_to_its_jam() {
    let mut rig = Rig::new();
    let mut guest = rig.join("Sam");
    let pick = rig.pick(&mut guest, 1);
    rig.pass(9_999, false);
    rig.fact(lost_line(&rig));
    rig.pass(69_999, false);
    assert!(rig.live() && rig.closes().is_empty());
    let back = Who { place: place(2), ..rig.who };
    let again = attach(&rig, rig.proof);
    let ToHost::Attached(attached) = rig.ask(back, again) else { panic!("its Jam") };
    assert_eq!((attached.jam.run, attached.jam.generation, attached.jam.people.len()), (rig.run, 1, 1));
    let view = rig.views(guest.conn).pop().unwrap();
    assert_eq!((view.state, view.open), (State::Waiting, true));
    assert_eq!(view.later.iter().map(|entry| entry.entry).collect::<Vec<_>>(), [pick]);

    rig.who = back;
    rig.fact(lost_line(&rig));
    rig.pass(69_999, false);
    assert!(rig.live() && rig.closes().is_empty());
    rig.pass(1, false);
    assert_eq!((rig.live(), rig.closes()), (false, vec![(guest.conn, Closing::Ended)]));
}

/// Its line may be there and nothing come over it, in a lift or a tunnel, and then all go on.
#[test]
fn a_host_silent_for_a_minute_on_an_open_line_is_heard_again() {
    let mut rig = Rig::new();
    let guest = rig.join("Sam");
    rig.seen.clear();
    rig.pass(60_000, false);
    assert!(rig.live());
    assert_eq!(rig.views(guest.conn).pop().unwrap().state, State::HostAway);
    rig.pulse();
    assert_eq!(rig.views(guest.conn).pop().unwrap().state, State::Waiting);
    rig.pass(79_999, false);
    assert!(rig.live());
    rig.pass(1, false);
    assert_eq!((rig.over(), rig.live()), (Some(Ending::HostLost), false));
}

/// What ends a Jam ends one that waits for its host too, and its times go on being counted.
#[test]
fn a_jam_that_waits_for_its_host_still_ends_as_any_other() {
    let begun = || {
        let mut rig = Rig::begun(who(1), waiting_view(), Some(1));
        let guest = rig.join("Sam");
        rig.seen.clear();
        (rig, guest.conn)
    };
    let ended = |rig: &Rig, conn| {
        assert!(!rig.live());
        assert_eq!(rig.closes(), [(conn, Closing::Ended)]);
        let Some(Entry::Over { why, .. }) = rig.kept.last() else { panic!("an end") };
        *why
    };
    let (mut rig, conn) = begun();
    rig.fact(lost_line(&rig));
    rig.pass(40_000, false);
    rig.fact(Fact::Seat(None));
    assert!(rig.live(), "nobody has the music, and nobody took it");
    rig.fact(Fact::Seat(Some(seat(2, 1, true))));
    assert_eq!(ended(&rig, conn), Ending::OtherDevice);

    let (mut rig, conn) = begun();
    rig.pass(QUIET_MS - 30_000, true);
    rig.fact(lost_line(&rig));
    rig.pass(29_999, false);
    assert!(rig.live());
    rig.pass(1, false);
    assert_eq!(ended(&rig, conn), Ending::Quiet);
}

/// An app that has given its Jam up, or was closed and opened again, has no proof to attach with,
/// and could start no other until the wait was over.
#[test]
fn a_jam_that_waits_for_its_host_may_be_ended_by_it_from_another_line() {
    let mut rig = Rig::begun(who(1), waiting_view(), Some(1));
    let guest = rig.join("Sam");
    rig.seen.clear();
    let end = |run| FromHost::End(app::EndRun { ask: 8, run, record: None, last: None });
    let (run, back) = (rig.run, Who { place: place(2), ..rig.who });
    assert!(matches!(rig.ask(back, end(run)), ToHost::No(no) if no.why == app::Why::NoJam), "its own line is there");
    rig.fact(lost_line(&rig));
    for (what, who, run) in [
        ("another device", Who { device: DeviceId::new(2).unwrap(), ..back }, run),
        ("another session", Who { session: SessionId::new(2).unwrap(), ..back }, run),
        ("another account", Who { account: AccountId::new(2).unwrap(), ..back }, run),
        ("another Jam", back, RunId::from_bytes([99; 16])),
    ] {
        assert!(matches!(rig.ask(who, end(run)), ToHost::No(no) if no.why == app::Why::NoJam), "{what}");
    }
    assert!(rig.live() && rig.closes().is_empty());
    assert_eq!(rig.start(back, waiting_view()).err(), Some(app::Why::Already));

    assert!(matches!(rig.ask(back, end(run)), ToHost::Done(done) if (done.ask, done.run) == (8, run)));
    assert_eq!((rig.live(), rig.closes()), (false, vec![(guest.conn, Closing::Ended)]));
    assert_eq!(rig.kept.last(), Some(&Entry::Over { why: Ending::HostLost, whole: false }), "which is what had happened to it");
    assert!(rig.start(back, waiting_view()).is_ok());
}

#[test]
fn a_state_out_of_order_or_from_before_is_dropped() {
    let mut rig = Rig::new();
    let guest = rig.join("Sam");
    rig.publish(|view| view.revision = 7);
    rig.seen.clear();
    for revision in [6, 7, 1] {
        let view = HostView { revision, search: false, ..rig.view.clone() };
        rig.host(FromHost::Publish(app::Publish { run: rig.run, grant: 1, view }));
        assert_eq!(rig.views(guest.conn), [], "{revision}");
    }
    // One that credits nobody there has been.
    let picks = Upto::new(vec![Pick { pick: song(1), by: 5, title: shown("x"), artist: shown("y") }]).unwrap();
    rig.host(FromHost::Publish(app::Publish { run: rig.run, grant: 1, view: HostView { revision: 8, picks, ..rig.view.clone() } }));
    assert_eq!(rig.views(guest.conn), []);
    // One made before the seat changed, however new.
    rig.fact(Fact::Seat(Some(seat(1, 1, true))));
    assert_eq!(rig.grant, 2);
    rig.seen.clear();
    rig.host(FromHost::Publish(app::Publish { run: rig.run, grant: 1, view: HostView { revision: 9, ..rig.view.clone() } }));
    assert_eq!(rig.views(guest.conn), []);
    rig.publish(|view| view.revision = 9);
    assert_eq!(rig.views(guest.conn).pop().unwrap().state, State::Waiting);
}

#[test]
fn a_missed_update_is_asked_for_and_the_view_rebuilt() {
    let mut rig = Rig::new();
    let guest = rig.join("Sam");
    rig.seen.clear();
    // Revision 2 was lost on the way; the pulse says it is the newest.
    rig.view.revision = 2;
    rig.view.search = false;
    rig.pulse();
    let shows = rig.seen.iter().filter(|effect| matches!(effect, Effect::Host { say: ToHost::Show(show), .. } if show.run == rig.run && show.grant == 1)).count();
    assert_eq!(shows, 1);
    rig.host(FromHost::Publish(app::Publish { run: rig.run, grant: 1, view: rig.view.clone() }));
    assert!(!rig.views(guest.conn).pop().unwrap().search);
    rig.pulse();
    assert!(rig.seen.is_empty());
}

#[test]
fn a_new_activation_closes_changes_until_the_host_says_where_it_is() {
    let mut rig = Rig::starting(Who { seat: Some(seat(1, 1, true)), ..who(1) }, HostView { state: Playing::Playing, now: playing(1), ..waiting_view() });
    let mut guest = rig.join("Sam");
    rig.found(&mut guest, &[1]);
    for moved in [Some(seat(1, 2, true)), Some(Seat { away: true, ..seat(1, 2, true) }), Some(seat(1, 3, true))] {
        rig.fact(Fact::Seat(moved));
        rig.now += READ_EVERY_MS;
        let told = rig.say(guest.conn, FromGuest::Read(guest::Read { n: None }));
        assert!(matches!(&told[..], [ToGuest::View(view)] if (view.state, view.open, &view.now) == (State::Changing, false, &None)));
        rig.seen.clear();
        assert_eq!(outcomes(&rig.add(&mut guest, 1)), [Outcome::Changed]);
        rig.publish(|_| {});
        let shown = rig.views(guest.conn).pop();
        let away = moved.is_some_and(|seat| seat.away);
        // With the seat let go, a song is nobody's to show, however fresh the word.
        assert_eq!(shown.is_some_and(|view| view.state == State::Playing), !away);
        rig.now += 10_000;
    }
    // The same activation, louder or quieter, is no change of grant.
    rig.fact(Fact::Seat(Some(seat(1, 3, false))));
    assert_eq!((rig.grant, rig.views(guest.conn).len()), (4, 0));
}

#[test]
fn a_quiet_jam_ends_after_fifteen_minutes_whatever_is_added() {
    let quiet = Seat { quiet_since: Some(700_000), ..seat(1, 1, false) };
    let mut rig = Rig::starting(Who { seat: Some(quiet), ..who(1) }, waiting_view());
    let until = 700_000 + QUIET_MS;
    let mut guest = rig.join("Sam");
    rig.pass(until - rig.now - 801, true);
    rig.pick(&mut guest, 1);
    assert_eq!(rig.now, until - 1);
    rig.fact(Fact::Seat(Some(Seat { quiet_since: Some(1_500_000), ..seat(1, 1, false) })));
    assert!(rig.live());
    rig.pass(1, true);
    assert_eq!((rig.over(), rig.live()), (Some(Ending::Quiet), false));

    // Confirmed sound begins the fifteen minutes again, and that alone.
    let mut rig = Rig::starting(Who { seat: Some(quiet), ..who(1) }, waiting_view());
    rig.pass(60_000, true);
    rig.fact(Fact::Seat(Some(seat(1, 1, true))));
    rig.pass(QUIET_MS, true);
    rig.fact(Fact::Seat(Some(seat(1, 1, false))));
    rig.pass(QUIET_MS - 1, true);
    assert!(rig.live());
    rig.pass(1, true);
    assert_eq!(rig.over(), Some(Ending::Quiet));
}

#[test]
fn twelve_hours_is_the_end_however_lively() {
    let mut rig = Rig::starting(Who { seat: Some(seat(1, 1, true)), ..who(1) }, HostView { state: Playing::Playing, now: playing(1), ..waiting_view() });
    rig.pass(LASTS_MS - 1, true);
    assert!(rig.live());
    // A new link is not a new Jam.
    let replace = FromHost::Replace(app::Replace { ask: 5, run: rig.run, generation: 1 });
    assert!(matches!(rig.ask(rig.who, replace), ToHost::Replaced(_)));
    rig.pass(1, true);
    assert_eq!(rig.over(), Some(Ending::TwelveHours));
}

#[test]
fn a_host_not_heard_from_freezes_at_twenty_seconds_and_ends_at_eighty() {
    let mut rig = Rig::new();
    let guest = rig.join("Sam");
    rig.seen.clear();
    rig.pass(FREEZE_MS - 1, false);
    assert_eq!(rig.views(guest.conn), []);
    rig.pass(1, false);
    assert_eq!(rig.views(guest.conn).pop().unwrap().state, State::HostAway);
    rig.pulse();
    assert_eq!(rig.views(guest.conn).pop().unwrap().state, State::Waiting);
    rig.pass(EXPIRE_MS - 1, false);
    assert!(rig.live());
    rig.pass(1, false);
    assert_eq!((rig.over(), rig.live()), (Some(Ending::HostLost), false));
}

#[test]
fn a_run_whose_time_is_up_does_nothing_more_before_its_tick() {
    let mut rig = Rig::new();
    let guest = rig.join("Sam");
    rig.seen.clear();
    rig.now += EXPIRE_MS;
    rig.pulse();
    assert_eq!((rig.over(), rig.live()), (Some(Ending::HostLost), false));
    assert_eq!(rig.closes(), [(guest.conn, Closing::Ended)]);
}

#[test]
fn a_new_link_sends_everyone_home_and_keeps_the_music() {
    let mut rig = Rig::new();
    let mut guest = rig.join("Sam");
    let pick = rig.pick(&mut guest, 1);
    let old = rig.link.clone();
    let wrong = FromHost::Replace(app::Replace { ask: 5, run: rig.run, generation: 2 });
    assert!(matches!(rig.ask(rig.who, wrong), ToHost::No(no) if no.why == app::Why::Changed));
    rig.seen.clear();
    let replace = FromHost::Replace(app::Replace { ask: 5, run: rig.run, generation: 1 });
    let ToHost::Replaced(replaced) = rig.ask(rig.who, replace.clone()) else { panic!() };
    assert_eq!((replaced.generation, replaced.run), (2, rig.run));
    assert_ne!(replaced.link, old);
    assert_eq!(rig.closes(), [(guest.conn, Closing::LinkReplaced)]);
    assert!(matches!(rig.ask(rig.who, replace), ToHost::No(no) if no.why == app::Why::Changed), "said twice, done once");
    assert_eq!(rig.open().err(), Some(guest::Why::Unavailable));
    rig.link = replaced.link;
    let conn = rig.open().unwrap();
    let proof = guest.welcome.proof;
    assert!(matches!(&rig.say(conn, FromGuest::Resume(guest::Resume { proof }))[..], [ToGuest::No(no)] if no.why == guest::Why::PlaceGone));
    // Its pick stays, under its name, which the next of that name does not get.
    let next = rig.join("Sam");
    assert_eq!((next.welcome.name.as_str(), next.welcome.generation, next.welcome.participant), ("Sam (2)", 2, 2));
    let view = rig.views(next.conn).pop().unwrap();
    assert_eq!((view.generation, view.later[0].entry, view.later[0].name.as_ref().unwrap().as_str()), (2, pick, "Sam"));
}

#[test]
fn one_removed_is_gone_by_every_way_in() {
    let mut rig = Rig::new();
    let (mut guest, mut other) = (rig.join("Sam"), rig.join("Ann"));
    let pick = rig.pick(&mut guest, 1);
    rig.found(&mut guest, &[1]);
    rig.found(&mut other, &[2]);
    rig.pass(1_000, true);
    rig.seen.clear();
    rig.add(&mut other, 2);
    rig.withdraw(&mut guest, pick);
    let sent = rig.applies().remove(0);
    let participant = guest.welcome.participant;
    let remove = FromHost::Remove(app::Remove { ask: 5, run: rig.run, participant });
    rig.seen.clear();
    assert!(matches!(rig.ask(rig.who, remove.clone()), ToHost::Done(done) if done.ask == 5));
    assert_eq!(rig.closes(), [(guest.conn, Closing::Removed)]);
    assert!(rig.add(&mut guest, 1).is_empty());
    // What it had waiting behind another's is not sent when its turn comes.
    rig.do_it(&sent);
    assert!(!rig.seen.iter().any(|effect| matches!(effect, Effect::Host { say: ToHost::Apply(_), .. })));
    let conn = rig.open().unwrap();
    let proof = guest.welcome.proof;
    assert!(matches!(&rig.say(conn, FromGuest::Resume(guest::Resume { proof }))[..], [ToGuest::No(no)] if no.why == guest::Why::PlaceGone));
    assert!(matches!(rig.ask(rig.who, remove), ToHost::No(no) if no.why == app::Why::NoOne));
    let people = rig.seen.iter().rev().find_map(|effect| match effect {
        Effect::Host { say: ToHost::People(people), .. } => Some(people.people.iter().map(|person| person.name.as_str().to_owned()).collect::<Vec<_>>()),
        _ => None,
    });
    assert_eq!(people, Some(vec!["Ann".to_owned()]));
    assert_eq!(rig.views(other.conn).pop().unwrap().here, 1);
}

#[test]
fn another_accounts_host_has_no_say_here() {
    let mut rig = Rig::new();
    rig.start(who(2), waiting_view()).unwrap();
    for other in [who(2), who(3), Who { device: DeviceId::new(5).unwrap(), ..rig.who }, Who { place: place(5), ..rig.who }] {
        for said in [
            FromHost::End(app::EndRun { ask: 1, run: rig.run, record: None, last: None }),
            FromHost::Remove(app::Remove { ask: 1, run: rig.run, participant: 1 }),
            FromHost::Replace(app::Replace { ask: 1, run: rig.run, generation: 1 }),
            FromHost::Publish(app::Publish { run: rig.run, grant: 1, view: HostView { revision: 5, ..waiting_view() } }),
        ] {
            assert!(matches!(rig.ask(other, said), ToHost::No(no) if no.why == app::Why::NoJam));
        }
    }
    assert_eq!(rig.hall.totals().0, 2);
    // A second device of the same account is told of no Jam of its own.
    let second = Who { device: DeviceId::new(5).unwrap(), ..rig.who };
    assert!(matches!(rig.ask(second, FromHost::Read(app::Ask { ask: 1 })), ToHost::Mine(mine) if mine.jam.is_none()));
}

#[test]
fn a_cover_is_the_playing_songs_and_said_once() {
    let mut rig = Rig::starting(Who { seat: Some(seat(1, 1, true)), ..who(1) }, HostView { state: Playing::Playing, now: playing(1), ..waiting_view() });
    let guest = rig.join("Sam");
    let cover = |rig: &mut Rig, number| {
        rig.seen.clear();
        let run = rig.run;
        rig.host(FromHost::Cover(app::Cover { run, song: song(number), pixels: Pixels::new(&[number; Pixels::BYTES]) }));
        told(&rig.seen, guest.conn)
    };
    assert_eq!(cover(&mut rig, 2), [], "of a song that is not playing");
    assert!(matches!(&cover(&mut rig, 1)[..], [ToGuest::Cover(cover)] if cover.song == song(1)));
    assert_eq!(cover(&mut rig, 1), []);
    let late = rig.join("Ann");
    assert!(told(&rig.seen, late.conn).iter().any(|told| matches!(told, ToGuest::Cover(_))));
    rig.seen.clear();
    rig.publish(|view| view.now = playing(3));
    let after = rig.join("Bo");
    assert!(!told(&rig.seen, after.conn).iter().any(|told| matches!(told, ToGuest::Cover(_))));
}

/// The picture says what plays as well as the title does, so it waits for the song to be shown.
#[test]
fn a_cover_waits_while_its_song_is_not_shown() {
    let mut rig = Rig::starting(Who { seat: Some(seat(1, 1, true)), ..who(1) }, HostView { state: Playing::Playing, now: playing(1), ..waiting_view() });
    let covers = |rig: &Rig, guest: &Guest| told(&rig.seen, guest.conn).iter().filter(|told| matches!(told, ToGuest::Cover(_))).count();
    let sam = rig.join("Sam");
    rig.host(FromHost::Cover(app::Cover { run: rig.run, song: song(1), pixels: Pixels::new(&[1; Pixels::BYTES]) }));
    assert_eq!(covers(&rig, &sam), 1);
    rig.pass(21_000, false);
    assert_eq!(rig.views(sam.conn).pop().unwrap().state, State::HostAway);
    rig.seen.clear();
    let gone = rig.join("Bo");
    rig.hall.gone(gone.conn, rig.now, &mut rig.world);
    let late = rig.join("Ann");
    assert_eq!(covers(&rig, &late), 0, "of a song it is not shown");
    assert_eq!(rig.views(late.conn).pop().unwrap().now, None);
    // The host is heard from again, and the song shown: now, and once.
    rig.seen.clear();
    rig.pulse();
    assert_eq!([covers(&rig, &sam), covers(&rig, &late), covers(&rig, &gone)], [0, 1, 0]);
    assert!(rig.views(late.conn).pop().unwrap().now.is_some());
}

/// A change is out at the host when its line goes. Whatever comes of it, it is asked for once,
/// answered once, and the next has a number of its own.
#[test]
fn a_change_out_when_the_line_goes_is_done_at_most_once() {
    // What the host did with the change before it lost its line, and when it says so.
    for (done, late) in [(true, false), (true, true), (false, false), (false, true)] {
        let mut rig = Rig::new();
        let mut sam = rig.join("Sam");
        rig.found(&mut sam, &[1, 2]);
        rig.pass(1_000, true);
        rig.seen.clear();
        rig.add(&mut sam, 1);
        let sent = rig.applies();
        assert_eq!(sent.len(), 1);
        let first = &sent[0];

        rig.fact(Fact::Closed { device: rig.who.device, place: rig.who.place, grace: true });
        rig.pass(if late { CHANGE_WITHIN_MS } else { 1_000 }, false);
        // Nothing more goes to a line that is not there, and a change is not asked for again.
        assert_eq!(rig.applies().len(), 0);
        assert!(matches!(&rig.add(&mut sam, 2)[..], [ToGuest::Result(told)] if told.n == 2 && told.outcome == Outcome::HostAway));

        rig.who.place = place(2);
        if done {
            let pick = Pick { pick: song(9), by: first.participant, title: shown("Found"), artist: shown("Band") };
            rig.view.picks = Upto::new(vec![pick]).unwrap();
            rig.view.revision += 1;
        }
        rig.seen.clear();
        let attach = FromHost::Attach(app::Attach { ask: 9, run: rig.run, proof: rig.proof.clone(), view: rig.view.clone() });
        let ToHost::Attached(attached) = rig.ask(rig.who, attach) else { panic!("attached") };
        rig.grant = attached.jam.grant;
        assert_eq!(rig.applies().len(), 0, "not sent again on the new line");
        // The late word of the old line, on the new one; twice.
        for again in [false, true] {
            let (run, view) = (rig.run, rig.view.clone());
            let answer = if done {
                FromHost::Applied(app::Applied { run, op: first.op, pick: Some(song(9)), view })
            } else {
                FromHost::Refused(app::Refused { run, op: first.op, why: WhyNot::Expired, view: None })
            };
            rig.host(answer);
            // (Not done in its time at the PC: `busy`, as one that ran out waiting at the server. 16 Dec.)
            let wanted = if again { vec![] } else { vec![if done { Outcome::Added } else { Outcome::Busy }] };
            assert_eq!(outcomes(&told(&rig.seen, sam.conn)), wanted, "{done} {late} {again}");
            rig.seen.clear();
        }
        // Pressed again by its number, it is what it was; and the next has the next number.
        let (run, generation) = (rig.run, sam.welcome.generation);
        let repeat = rig.say(sam.conn, FromGuest::Add(guest::Add { n: 1, run, generation, handle: handle(1), next: false }));
        assert_eq!(outcomes(&repeat), [if done { Outcome::Added } else { Outcome::Busy }]);
        assert_eq!(rig.applies().len(), 0);
        rig.pass(6_000, true);
        rig.add(&mut sam, 2);
        let next = rig.applies();
        assert_eq!(next.iter().map(|apply| (apply.op, apply.grant)).collect::<Vec<_>>(), [(first.op + 1, rig.grant)]);
        rig.do_it(&next[0]);
        assert_eq!((outcomes(&told(&rig.seen, sam.conn)), rig.view.picks.len()), (vec![Outcome::Added], 1 + usize::from(done)));
    }
}
