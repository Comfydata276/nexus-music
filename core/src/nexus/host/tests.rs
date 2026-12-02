//! The traces of design D2 (fifth version), 4.14: list (a), the required traces, one test a
//! row named as the table names it; and list (b), the traces whose outcome is now accepted,
//! each asserting that accepted outcome (exactly one device ends as the host and the other is
//! answered with it), so that nobody later "fixes" them. The device-rule traces of list (a)
//! (a7, a8) are in `model.rs`, beside the model's device rule; a39 is today's `link/rule.rs`.
//!
//! How a row reads here: A, B, C are devices and P, Q phones. `sounding(1).at(s(10))` is
//! activation 1 of that device, sounding, whose start the server will see at 10 s.

use std::collections::{BTreeMap, BTreeSet};

use super::*;
use crate::nexus::account::{DeviceId, SessionId};
use crate::nexus::line::{Act, ClientFrame, ServerFrame, Sound, Word};
use crate::nexus::wire::Value;

const fn s(seconds: i64) -> Time {
    seconds * 1000
}

const MINUTE: Time = 60_000;

fn dev(c: char) -> DeviceId {
    DeviceId::new(u64::from(c) - u64::from('A') + 1).unwrap()
}

fn act(c: char, n: u64) -> Act {
    Act::new(u64::from(c) * 1000 + n).unwrap()
}

fn session(c: char) -> SessionId {
    SessionId::new(u64::from(c)).unwrap()
}

fn d(line: u8, outcome: Outcome) -> Decision {
    Decision { line, outcome }
}

use Outcome::{Host as Hosts, Nobody, Nothing, Stop};

#[derive(Clone, Copy, Debug)]
enum Start {
    /// No age: an unknown time.
    Unknown,
    /// The server will see the start at this time.
    At(Time),
    /// This age, as written.
    Age(u64),
}

#[derive(Clone, Debug)]
struct R {
    n: Option<u64>,
    sounding: bool,
    start: Start,
    car: bool,
    deliberate: bool,
    holding: bool,
    leaving: bool,
}

fn sounding(n: u64) -> R {
    R { n: Some(n), sounding: true, start: Start::Unknown, car: false, deliberate: false, holding: false, leaving: false }
}
fn quiet(n: u64) -> R {
    R { sounding: false, ..sounding(n) }
}
/// A paused move, or a pick held paused.
fn holding(n: u64) -> R {
    R { deliberate: true, holding: true, ..quiet(n) }
}
fn nothing() -> R {
    R { n: None, sounding: false, start: Start::Unknown, car: false, deliberate: false, holding: false, leaving: false }
}

impl R {
    fn at(mut self, time: Time) -> Self {
        self.start = Start::At(time);
        self
    }
    fn age(mut self, age: u64) -> Self {
        self.start = Start::Age(age);
        self
    }
    fn car(mut self) -> Self {
        self.car = true;
        self
    }
    fn deliberate(mut self) -> Self {
        self.deliberate = true;
        self
    }
    fn leaving(mut self) -> Self {
        self.leaving = true;
        self
    }
}

/// One account in front of the judge, and the lines' slots as the server keeps them.
struct Rig {
    kept: Option<Kept>,
    now: Time,
    next_line: u64,
    lines: BTreeMap<char, LineId>,
    seq: BTreeMap<LineId, u64>,
    slots: BTreeMap<LineId, Word>,
    words: Vec<(LineId, Word)>,
    last: Option<Told>,
}

impl Rig {
    fn new(devices: &str) -> Self {
        let mut rig = Rig {
            kept: Some(Kept::new()),
            now: 0,
            next_line: 1,
            lines: BTreeMap::new(),
            seq: BTreeMap::new(),
            slots: BTreeMap::new(),
            words: Vec::new(),
            last: None,
        };
        for c in devices.chars() {
            rig.open(c);
        }
        rig
    }

    /// `host` sounding as the host with activation 1, its start at `start`.
    fn hosted(devices: &str, host: char, start: Time) -> Self {
        let mut rig = Self::new(devices);
        assert_eq!(rig.report(host, sounding(1).at(start)), d(5, Hosts));
        rig
    }

    /// A phone sounding in the car as the host, its start at `start`; its lease is fresh.
    fn car_host(devices: &str, host: char, start: Time) -> Self {
        let mut rig = Self::new(devices);
        assert_eq!(rig.report(host, sounding(1).at(start).car()), d(5, Hosts));
        assert!(rig.seat().lease_until.is_some());
        rig
    }

    fn kept(&self) -> &Kept {
        self.kept.as_ref().unwrap()
    }

    fn step(&mut self, happened: Happened) -> Told {
        let (kept, told) = judge(self.kept.take().unwrap(), happened, self.now);
        self.kept = Some(kept);
        for (line, word) in &told.words {
            word.check().expect("every word built is a readable word");
            self.slots.insert(*line, word.clone());
            self.words.push((*line, word.clone()));
        }
        self.last = Some(told.clone());
        told
    }

    fn open(&mut self, c: char) -> LineId {
        let line = LineId(self.next_line);
        self.next_line += 1;
        self.lines.insert(c, line);
        let told = self.step(Happened::Opened { line, device: dev(c), session: session(c) });
        assert!(told.words.iter().any(|(l, _)| *l == line), "the first word, at the opening");
        line
    }

    fn close(&mut self, c: char, cause: Cause, heard_ago: Time) {
        let line = self.lines.remove(&c).unwrap();
        self.step(Happened::Closed { line, cause, heard_at: self.now - heard_ago });
    }

    fn at(&mut self, now: Time) {
        assert!(now >= self.now, "the server's clock never goes back");
        self.now = now;
        self.step(Happened::Tick);
    }

    fn line(&self, c: char) -> LineId {
        self.lines[&c]
    }

    fn set_seq(&mut self, c: char, seq: u64) {
        self.seq.insert(self.line(c), seq);
    }

    fn sound(&mut self, c: char, r: &R) -> Sound {
        let line = self.line(c);
        let seq = {
            let seq = self.seq.entry(line).or_insert(0);
            *seq += 1;
            *seq
        };
        let age_ms = match r.start {
            Start::Unknown => None,
            Start::At(time) => {
                if self.now < time {
                    self.at(time);
                }
                Some((self.now - time) as u64)
            }
            Start::Age(age) => Some(age),
        };
        let act = r.n.map(|n| act(c, n));
        Sound {
            seq,
            act,
            sounding: r.sounding,
            age_ms: act.and(age_ms),
            car: r.car,
            deliberate: act.is_some() && r.deliberate,
            holding: act.is_some() && r.holding,
            leaving: r.leaving,
        }
    }

    fn report(&mut self, c: char, r: R) -> Decision {
        let sound = self.sound(c, &r);
        self.send(c, sound)
    }

    fn send(&mut self, c: char, sound: Sound) -> Decision {
        let line = self.line(c);
        sound.check().expect("a readable report");
        let told = self.step(Happened::Reported { line, sound });
        assert!(told.words.iter().any(|(l, _)| *l == line), "every report is answered with a word");
        told.decision.expect("a report is decided")
    }

    fn host(&self) -> Option<(char, u64)> {
        self.kept().seat().map(|seat| {
            let c = char::from_u32(u32::try_from(seat.device.get() - 1).unwrap() + u32::from('A')).unwrap();
            (c, seat.act.get() % 1000)
        })
    }

    fn seat(&self) -> Seat {
        self.kept().seat().unwrap()
    }

    /// The newest word made for the device's current line.
    fn word(&self, c: char) -> &Word {
        let line = self.line(c);
        &self.words.iter().rev().find(|(l, _)| *l == line).unwrap().1
    }

    fn words_to(&self, c: char) -> Vec<&Word> {
        let line = self.line(c);
        self.words.iter().filter(|(l, _)| *l == line).map(|(_, word)| word).collect()
    }

    /// The device's newest word names `host` (or nobody), and has seen its report `seen`.
    fn told(&self, c: char, host: Option<char>, seen: u64) {
        let word = self.word(c);
        assert_eq!(word.device, host.map(dev), "{c}'s word names the host");
        assert!(word.seen >= seen, "{c}'s word has seen its report {seen}: {word:?}");
    }

    /// Exactly one of the two is the host, and the other's newest word names it.
    fn exactly_one(&self, a: char, b: char) {
        let (host, _) = self.host().expect("one of them is the host");
        assert!(host == a || host == b);
        let other = if host == a { b } else { a };
        assert_eq!(self.word(other).device, Some(dev(host)), "the other is answered with the host");
    }
}

// ---------------------------------------------------------------------------------------
// (a) The required traces.
// ---------------------------------------------------------------------------------------

#[test]
fn near_equal_starts_end_with_one() {
    let mut rig = Rig::new("AB");
    assert_eq!(rig.report('A', sounding(1).at(s(100))), d(5, Hosts));
    assert_eq!(rig.report('B', sounding(1).at(s(100))), d(8, Stop));
    assert_eq!(rig.host(), Some(('A', 1)));
    rig.told('B', Some('A'), 1);
}

#[test]
fn a_start_well_after_another_wins() {
    let mut rig = Rig::hosted("AB", 'A', s(10));
    assert_eq!(rig.report('B', sounding(1).at(s(14))), d(8, Hosts));
    assert_eq!(rig.host(), Some(('B', 1)));
    rig.told('A', Some('B'), 1);
}

#[test]
fn only_ages_are_used() {
    let mut rig = Rig::new("AB");
    rig.at(s(1000));
    assert_eq!(rig.report('A', sounding(1).age(60_000)), d(5, Hosts));
    assert_eq!(rig.seat().start, Some(s(940)));
    rig.at(s(1001));
    assert_eq!(rig.report('B', sounding(1).age(5_000)), d(8, Hosts));
    assert_eq!(rig.seat().start, Some(s(996)));
    assert_eq!(rig.host(), Some(('B', 1)));
    // No field of a report holds a wall time.
    let sound = rig.sound('A', &sounding(1).age(1));
    let encoded = ClientFrame::Sound(sound).encode().unwrap();
    let value: serde_json::Value = serde_json::from_slice(encoded.bytes()).unwrap();
    let keys: BTreeSet<&str> = value["sound"].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, BTreeSet::from(["seq", "act", "sounding", "age_ms", "car", "deliberate", "holding", "leaving"]));
}

#[test]
fn an_older_start_does_not_take_a_later_quiet_seat() {
    let mut rig = Rig::hosted("AB", 'A', s(30));
    assert_eq!(rig.report('B', sounding(1).at(s(31))), d(8, Hosts));
    assert_eq!(rig.report('B', quiet(1)), d(2, Nothing));
    assert_eq!(rig.report('A', sounding(1).at(s(30))), d(8, Stop));
    assert_eq!(rig.host(), Some(('B', 1)));
    assert!(!rig.seat().sounding);
}

#[test]
fn a_quiet_report_never_makes_a_host() {
    let mut rig = Rig::hosted("AB", 'A', s(10));
    assert_eq!(rig.report('B', sounding(1).at(s(20))), d(8, Hosts));
    rig.close('B', Cause::Transport, s(1));
    assert!(rig.seat().away_until.is_some());
    rig.at(rig.now + AWAY_MS);
    assert_eq!(rig.host(), None);
    assert_eq!(rig.report('A', quiet(1).at(s(10))), d(4, Nothing));
    assert_eq!(rig.report('A', nothing()), d(4, Nothing));
    assert_eq!(rig.host(), None);
}

/// The row has A's report 9 say the car connected, and expects host B in its answer. A car
/// start that sounds takes the seat by line 6 (B is neither in a car nor deliberate), so the
/// answer here names A. Written to the precedence list; raised with the lead (S25 round 2).
#[test]
fn every_seat_change_makes_a_word_for_every_line() {
    let mut rig = Rig::new("AB");
    rig.set_seq('A', 7);
    assert_eq!(rig.report('A', sounding(1).at(s(10))), d(5, Hosts));
    let before = rig.words_to('A').len();
    assert_eq!(rig.report('B', sounding(1).at(s(20))), d(8, Hosts));
    // A word is made for A at the change, though A reported nothing.
    assert_eq!(rig.words_to('A').len(), before + 1);
    rig.told('A', Some('B'), 8);
    // Report 9, sent before A has read anything, is answered with a word that has seen it.
    rig.report('A', sounding(1).at(s(10)).car());
    let slot = rig.slots.remove(&rig.line('A')).unwrap();
    assert_eq!(slot.seen, 9, "the slot holds only the newest");
    assert_eq!(slot.device, Some(dev('A')), "line 6: a car start takes the seat");
    // Without the car, A's old start is told to stop.
    let mut rig = Rig::hosted("AB", 'A', s(10));
    rig.report('B', sounding(1).at(s(20)));
    assert_eq!(rig.report('A', sounding(1).at(s(10))), d(8, Stop));
    rig.told('A', Some('B'), 2);
}

#[test]
fn a_taker_that_goes_quiet_stays_the_host() {
    let mut rig = Rig::hosted("AB", 'A', s(10));
    assert_eq!(rig.report('B', sounding(1).at(s(20)).deliberate()), d(8, Hosts));
    assert_eq!(rig.report('B', quiet(1)), d(2, Nothing));
    assert_eq!(rig.report('A', sounding(1).at(s(10))), d(8, Stop));
    assert_eq!(rig.host(), Some(('B', 1)));
    assert!(!rig.seat().sounding);
}

#[test]
fn the_fifteen_minutes_are_counted_once() {
    let mut rig = Rig::hosted("A", 'A', s(10));
    let t = s(100);
    rig.at(t);
    rig.report('A', quiet(1));
    rig.at(t + 5 * MINUTE);
    rig.report('A', quiet(1));
    rig.at(t + 10 * MINUTE);
    rig.report('A', quiet(1));
    assert_eq!(rig.seat().quiet_since, Some(t));
    rig.at(t + 15 * MINUTE - 1);
    assert_eq!(rig.host(), Some(('A', 1)));
    rig.at(t + 15 * MINUTE);
    assert_eq!(rig.host(), None);
    rig.at(t + 20 * MINUTE);
    assert_eq!(rig.host(), None);
}

/// The row expects A, coming back sounding with its start at 100, to be told to stop. Its
/// start is the later by the plain numbers (99 and unknown are both earlier), so line 8 gives
/// it the seat; the two are within the accepted three seconds, and exactly one is the host.
/// Raised with the lead (S25 round 2).
#[test]
fn any_start_takes_an_away_seat() {
    for b in [sounding(1).at(s(99)), sounding(1)] {
        let mut rig = Rig::hosted("AB", 'A', s(100));
        rig.close('A', Cause::Transport, 0);
        assert!(rig.seat().away_until.is_some());
        assert_eq!(rig.report('B', b), d(5, Hosts), "line 5, whatever B's time");
        rig.open('A');
        rig.told('A', Some('B'), 0);
        rig.report('A', sounding(1).at(s(100)));
        rig.exactly_one('A', 'B');
    }
}

#[test]
fn a_start_with_no_time_takes_an_empty_or_quiet_seat() {
    let mut rig = Rig::new("AB");
    assert_eq!(rig.report('B', sounding(1)), d(5, Hosts));
    let mut rig = Rig::hosted("AB", 'A', s(10));
    rig.report('A', quiet(1));
    assert_eq!(rig.report('B', sounding(1)), d(8, Hosts));
    assert_eq!(rig.host(), Some(('B', 1)));
}

#[test]
fn a_start_with_no_time_does_not_stop_a_sounding_host_unless_deliberate() {
    let mut rig = Rig::hosted("AB", 'A', s(10));
    assert_eq!(rig.report('B', sounding(1)), d(8, Stop));
    assert_eq!(rig.host(), Some(('A', 1)));
    assert_eq!(rig.report('B', sounding(2).deliberate()), d(8, Hosts));
    assert_eq!(rig.host(), Some(('B', 2)));
}

#[test]
fn a_known_start_beats_a_host_with_no_time() {
    let mut rig = Rig::new("AB");
    assert_eq!(rig.report('A', sounding(1)), d(5, Hosts));
    assert_eq!(rig.seat().start, None);
    assert_eq!(rig.report('B', sounding(1).at(s(50))), d(8, Hosts));
    assert_eq!(rig.host(), Some(('B', 1)));
}

#[test]
fn a_car_start_takes_the_seat_whatever_its_age() {
    for p in [sounding(1).at(s(40)).car(), sounding(1).car()] {
        let mut rig = Rig::hosted("BP", 'B', s(100));
        assert_eq!(rig.report('P', p), d(6, Hosts));
        assert_eq!(rig.host(), Some(('P', 1)));
        rig.told('B', Some('P'), 1);
    }
}

#[test]
fn a_start_from_the_list_makes_a_host() {
    let mut rig = Rig::new("AB");
    assert_eq!(rig.report('B', sounding(1).at(s(10)).deliberate()), d(5, Hosts));
    assert_eq!(rig.host(), Some(('B', 1)));
}

#[test]
fn a_stale_take_loses_on_age() {
    let mut rig = Rig::hosted("ABC", 'A', s(5));
    assert_eq!(rig.report('C', sounding(1).at(s(20))), d(8, Hosts));
    rig.at(s(30));
    assert_eq!(rig.report('B', sounding(1).at(s(10)).deliberate()), d(8, Stop));
    assert_eq!(rig.host(), Some(('C', 1)));
    rig.told('B', Some('C'), 1);
}

#[test]
fn a_take_loses_to_a_giver_that_started_again_well_after() {
    let mut rig = Rig::hosted("AB", 'A', s(5));
    assert_eq!(rig.report('A', sounding(2).at(s(15))), d(3, Hosts));
    assert_eq!(rig.report('B', sounding(1).at(s(10)).deliberate()), d(8, Stop));
    assert_eq!(rig.host(), Some(('A', 2)));
}

#[test]
fn a_paused_take_never_takes_a_sounding_seat() {
    let mut rig = Rig::hosted("AB", 'A', s(5));
    rig.report('A', quiet(1));
    assert_eq!(rig.report('A', sounding(2).at(s(15))), d(3, Hosts));
    assert_eq!(rig.report('B', holding(1).at(s(10))), d(4, Nothing));
    rig.told('B', Some('A'), 1);
    assert_eq!(rig.report('B', holding(2).at(s(20))), d(4, Nothing));
    rig.told('B', Some('A'), 2);
    assert_eq!(rig.host(), Some(('A', 2)));
}

#[test]
fn a_paused_take_makes_a_quiet_host_from_now() {
    let mut rig = Rig::hosted("AB", 'A', s(5));
    let t = s(100);
    rig.at(t);
    rig.report('A', quiet(1));
    rig.at(t + s(60));
    assert_eq!(rig.report('B', holding(1).at(s(60))), d(4, Hosts));
    let seat = rig.seat();
    assert_eq!((seat.device, seat.sounding, seat.quiet_since), (dev('B'), false, Some(t + s(60))));
    rig.told('A', Some('B'), 2);
    rig.at(t + s(60) + 15 * MINUTE);
    assert_eq!(rig.host(), None);
}

#[test]
fn the_host_s_time_is_fixed_for_its_activation() {
    let mut rig = Rig::hosted("A", 'A', s(10));
    rig.at(s(20));
    assert_eq!(rig.report('A', sounding(1).at(s(12))), d(2, Nothing));
    assert_eq!(rig.seat().start, Some(s(10)));
}

#[test]
fn the_away_host_returns_as_it_reports() {
    for back in [quiet(1), sounding(1)] {
        let mut rig = Rig::hosted("AB", 'A', s(5));
        let t = s(100);
        rig.at(t);
        rig.report('A', quiet(1));
        rig.at(t + s(60));
        rig.close('A', Cause::Transport, s(1));
        assert!(rig.word('B').away);
        rig.at(t + s(62));
        rig.open('A');
        let sounds = back.sounding;
        assert_eq!(rig.report('A', back), d(2, Nothing));
        let seat = rig.seat();
        assert_eq!((seat.device, seat.away_until, seat.sounding), (dev('A'), None, sounds));
        assert!(!rig.word('B').away, "the followers are told");
        if sounds {
            assert_eq!(seat.quiet_since, None);
        } else {
            assert_eq!(seat.quiet_since, Some(t));
            rig.at(t + 15 * MINUTE);
            assert_eq!(rig.host(), None);
        }
    }
}

#[test]
fn an_away_host_that_returns_with_nothing_is_nobody() {
    let mut rig = Rig::hosted("AB", 'A', s(5));
    rig.close('A', Cause::Transport, 0);
    rig.open('A');
    assert_eq!(rig.report('A', nothing()), d(3, Nobody));
    assert_eq!(rig.host(), None, "at once, not after fifteen minutes");
    rig.told('B', None, 0);
}

#[test]
fn an_away_host_returns_under_its_new_quiet_activation() {
    let mut rig = Rig::hosted("AB", 'A', s(5));
    rig.close('A', Cause::Transport, 0);
    rig.at(s(8));
    rig.open('A');
    assert_eq!(rig.report('A', quiet(2).at(s(7))), d(3, Hosts));
    assert_eq!(rig.host(), Some(('A', 2)));
    let seat = rig.seat();
    assert_eq!((seat.away_until, seat.sounding, seat.quiet_since), (None, false, Some(s(8))));
    assert_eq!(rig.word('B').act, Some(act('A', 2)));
    assert!(!rig.word('B').away);
}

#[test]
fn a_lapsed_lease_lets_an_ordinary_start_win() {
    let mut rig = Rig::car_host("PB", 'P', s(10));
    rig.at(s(100));
    rig.report('P', sounding(1).at(s(10)).car());
    rig.at(s(112) - 1);
    assert!(rig.word('B').car);
    rig.at(s(112));
    assert_eq!(rig.seat().lease_until, None, "the lease lapsed at 112");
    assert!(!rig.word('B').car, "a word says so");
    rig.at(s(113));
    assert_eq!(rig.report('B', sounding(1).at(s(113))), d(8, Hosts));
    assert_eq!(rig.host(), Some(('B', 1)));
}

#[test]
fn a_fresh_lease_stops_an_ordinary_start_and_passes_a_deliberate_one() {
    let mut rig = Rig::car_host("PB", 'P', s(10));
    rig.at(s(100));
    rig.report('P', sounding(1).at(s(10)).car());
    assert_eq!(rig.report('B', sounding(1).at(s(105))), d(7, Stop));
    assert_eq!(rig.host(), Some(('P', 1)));
    assert_eq!(rig.report('B', sounding(2).at(s(106)).deliberate()), d(8, Hosts));
    assert_eq!(rig.host(), Some(('B', 2)));
    rig.told('P', Some('B'), 2);
}

#[test]
fn each_close_cause_gets_its_outcome() {
    let away = [Cause::DeviceClosed, Cause::Transport, Cause::Replaced];
    let nobody = [Cause::Silence, Cause::Unreadable, Cause::TooMany, Cause::Unwritable, Cause::Ended];
    let case = |cause: Cause, heard_ago: Time| {
        let mut rig = Rig::car_host("PB", 'P', s(10));
        rig.at(s(20));
        rig.close('P', cause, heard_ago);
        rig
    };
    for cause in away {
        for heard_ago in [0, s(45)] {
            let mut rig = case(cause, heard_ago);
            let seat = rig.seat();
            assert_eq!((seat.away_until, seat.lease_until), (Some(s(30)), None), "{cause:?}: away, the lease cleared");
            assert!(rig.word('B').away && !rig.word('B').car);
            rig.at(s(30));
            assert_eq!(rig.host(), None, "{cause:?}: after ten seconds nobody");
            assert_eq!(rig.word('B').device, None);
        }
        let rig = case(cause, s(45) + 1);
        assert_eq!(rig.host(), None, "{cause:?} not heard from for over 45 s");
        assert_eq!(rig.word('B').device, None);
    }
    for cause in nobody {
        let rig = case(cause, 0);
        assert_eq!(rig.host(), None, "{cause:?}");
        assert_eq!(rig.word('B').device, None, "{cause:?}: every follower's word says so");
    }
}

#[test]
fn a_lease_ends_when_its_line_closes() {
    let mut rig = Rig::car_host("PB", 'P', s(10));
    rig.at(s(100));
    rig.report('P', sounding(1).at(s(10)).car());
    rig.at(s(101));
    rig.close('P', Cause::Transport, s(1));
    assert!(rig.seat().away_until.is_some());
    assert_eq!(rig.seat().lease_until, None);
    rig.at(s(103));
    assert_eq!(rig.report('B', sounding(1).at(s(103))), d(5, Hosts));
}

#[test]
fn a_second_car_start_takes_the_seat_and_the_first_does_not_take_it_back() {
    let mut rig = Rig::car_host("PQ", 'P', s(10));
    assert_eq!(rig.report('Q', sounding(1).at(s(50)).car()), d(6, Hosts));
    assert_eq!(rig.report('P', sounding(1).at(s(10)).car()), d(7, Stop));
    assert_eq!(rig.host(), Some(('Q', 1)));
    rig.told('P', Some('Q'), 2);
}

#[test]
fn a_deliberate_take_from_the_car_is_not_undone_by_a_renewal() {
    let mut rig = Rig::car_host("PB", 'P', s(10));
    assert_eq!(rig.report('B', sounding(1).at(s(50)).deliberate()), d(8, Hosts));
    assert_eq!(rig.report('P', sounding(1).at(s(10)).car()), d(8, Stop));
    assert_eq!(rig.host(), Some(('B', 1)));
}

#[test]
fn a_follower_play_gives_the_host_a_new_start() {
    let mut rig = Rig::hosted("AB", 'A', 0);
    rig.report('A', quiet(1));
    assert_eq!(rig.report('A', sounding(2).at(s(100))), d(3, Hosts));
    assert_eq!(rig.seat().start, Some(s(100)));
    assert_eq!(rig.report('B', sounding(1).at(s(50))), d(8, Stop));
    assert_eq!(rig.host(), Some(('A', 2)));
}

#[test]
fn a_host_s_report_repeated_after_a_reconnect_changes_nothing() {
    let mut rig = Rig::new("AB");
    assert_eq!(rig.report('B', sounding(1).at(s(10)).deliberate()), d(5, Hosts));
    rig.close('B', Cause::Replaced, 0);
    rig.open('B');
    assert_eq!(rig.report('B', sounding(1).at(s(10)).deliberate()), d(2, Nothing));
    assert_eq!(rig.host(), Some(('B', 1)));
    let word = rig.word('B');
    assert_eq!((word.device, word.act), (Some(dev('B')), Some(act('B', 1))));
}

#[test]
fn the_car_s_release() {
    let mut rig = Rig::car_host("PB", 'P', s(10));
    rig.report('P', quiet(1).car());
    assert_eq!(rig.report('P', quiet(1)), d(2, Nobody));
    assert_eq!(rig.host(), None, "at once, with no fifteen minutes");
    let mut rig = Rig::car_host("PB", 'P', s(10));
    assert_eq!(rig.report('P', sounding(1)), d(2, Nothing));
    assert_eq!(rig.host(), Some(('P', 1)));
    assert_eq!(rig.seat().lease_until, None);
}

/// The judge's half; the server's is in `server/tests/live/host.rs`.
#[test]
fn report_numbers_must_rise() {
    let mut rig = Rig::car_host("PB", 'P', s(10));
    rig.set_seq('P', 1);
    let release = rig.sound('P', &quiet(1));
    assert_eq!(release.seq, 2);
    assert_eq!(rig.send('P', release.clone()), d(2, Nobody));
    assert_eq!(rig.report('P', sounding(2).at(s(20))), d(5, Hosts));
    assert_eq!(rig.send('P', release.clone()), d(0, Nothing), "a repeated number changes nothing");
    assert_eq!(rig.word('P').seen, 3, "and is answered with the current word");
    let lower = Sound { seq: 1, ..release };
    assert_eq!(rig.send('P', lower), d(0, Nothing));
    assert_eq!(rig.host(), Some(('P', 2)));
    // Gaps are allowed: a restaged report takes a new number.
    rig.set_seq('P', 10);
    assert_eq!(rig.report('P', quiet(2)), d(2, Nothing));
    assert_eq!(rig.word('P').seen, 11);
}

/// The judge's half of a37; the server's is in `server/tests/live/host.rs`.
#[test]
fn the_counters_end_and_the_impossible_word() {
    let mut rig = Rig::new("");
    rig.kept = Some(Kept::with_counter(u64::MAX - 1));
    rig.open('A');
    assert!(!rig.last.as_ref().unwrap().exhausted);
    let line = rig.line('A');
    let sound = rig.sound('A', &sounding(1).at(0));
    let told = rig.step(Happened::Reported { line, sound });
    assert!(told.exhausted, "the counter could not rise");
    assert!(told.words.is_empty());
    assert_eq!(rig.kept().seat(), None);
    assert_eq!(rig.kept().lines().count(), 0, "the server closes the account's judged lines");
    // A word that is away and holds a lease is never built, and a reader refuses one.
    let bad = Word { n: 1, device: Some(dev('A')), act: Some(act('A', 1)), away: true, car: true, seen: 0 };
    assert!(bad.check().is_err());
    assert!(ServerFrame::Host(bad).encode().is_err());
    let text = br#"{"host":{"n":1,"device":1,"act":65001,"away":true,"car":true,"seen":0}}"#;
    assert!(ServerFrame::read(text).is_err());
}

#[test]
fn after_a_restart_the_device_that_is_sounding_is_the_host() {
    let mut rig = Rig::new("AB");
    assert_eq!(rig.report('B', quiet(1).at(s(5))), d(4, Nothing));
    assert_eq!(rig.report('A', sounding(1).at(s(10))), d(5, Hosts));
    assert_eq!(rig.host(), Some(('A', 1)));
}

// ---------------------------------------------------------------------------------------
// The two frames, both directions.
// ---------------------------------------------------------------------------------------

#[test]
fn the_frames_read_back_as_written_and_refuse_what_they_cannot_be() {
    let sound = Sound { seq: 3, act: Act::new(9), sounding: true, age_ms: Some(1_500), car: true, deliberate: true, holding: false, leaving: false };
    let text = ClientFrame::Sound(sound.clone()).encode().unwrap();
    assert_eq!(text.bytes(), br#"{"sound":{"seq":3,"act":9,"sounding":true,"age_ms":1500,"car":true,"deliberate":true,"holding":false,"leaving":false}}"#);
    let ClientFrame::Sound(read) = ClientFrame::read(text.bytes()).unwrap() else { panic!("a report") };
    assert_eq!(read, sound);
    let word = Word { n: 7, device: DeviceId::new(2), act: Act::new(9), away: false, car: true, seen: 3 };
    let text = ServerFrame::Host(word.clone()).encode().unwrap();
    assert_eq!(text.bytes(), br#"{"host":{"n":7,"device":2,"act":9,"away":false,"car":true,"seen":3}}"#);
    let ServerFrame::Host(read) = ServerFrame::read(text.bytes()).unwrap() else { panic!("a word") };
    assert_eq!(read, word);
    for bad in [
        r#"{"sound":{"seq":0,"act":9,"sounding":true,"age_ms":0,"car":false,"deliberate":false,"holding":false,"leaving":false}}"#,
        r#"{"sound":{"seq":1,"act":0,"sounding":true,"age_ms":0,"car":false,"deliberate":false,"holding":false,"leaving":false}}"#,
        r#"{"sound":{"seq":1,"act":null,"sounding":true,"age_ms":null,"car":false,"deliberate":false,"holding":false,"leaving":false}}"#,
        r#"{"sound":{"seq":1,"act":null,"sounding":false,"age_ms":5,"car":false,"deliberate":false,"holding":false,"leaving":false}}"#,
        r#"{"sound":{"seq":1,"act":null,"sounding":false,"age_ms":null,"car":false,"deliberate":true,"holding":false,"leaving":false}}"#,
        r#"{"sound":{"seq":1,"act":9,"sounding":true,"age_ms":0,"car":false,"deliberate":false,"holding":true,"leaving":false}}"#,
        r#"{"sound":{"seq":1,"act":null,"sounding":false,"age_ms":null,"car":false,"deliberate":false,"holding":true,"leaving":false}}"#,
        r#"{"sound":{"seq":1,"act":9,"sounding":true,"age_ms":-1,"car":false,"deliberate":false,"holding":false,"leaving":false}}"#,
        r#"{"sound":{"seq":1,"act":9,"sounding":true,"age_ms":0,"car":false,"deliberate":false,"holding":false}}"#,
        r#"{"sound":{"seq":1,"act":9,"sounding":true,"age_ms":0,"car":false,"deliberate":false,"holding":false,"leaving":false,"move":null}}"#,
    ] {
        assert!(ClientFrame::read(bad.as_bytes()).is_err(), "{bad}");
    }
    for bad in [
        r#"{"host":{"n":0,"device":null,"act":null,"away":false,"car":false,"seen":0}}"#,
        r#"{"host":{"n":1,"device":2,"act":null,"away":false,"car":false,"seen":0}}"#,
        r#"{"host":{"n":1,"device":null,"act":null,"away":true,"car":false,"seen":0}}"#,
        r#"{"host":{"n":1,"device":null,"act":null,"away":false,"car":true,"seen":0}}"#,
    ] {
        assert!(ServerFrame::read(bad.as_bytes()).is_err(), "{bad}");
    }
    // An age of a year is readable, and makes the start's time unknown.
    let mut rig = Rig::hosted("AB", 'A', s(10));
    assert_eq!(rig.report('B', sounding(1).age(366 * 24 * 3_600 * 1_000)), d(8, Stop));
    assert_eq!(rig.report('B', sounding(2).age(MAX_AGE_MS)), d(8, Stop), "seven days exactly is known, and earlier");
    assert_eq!(rig.report('B', sounding(3).age(366 * 24 * 3_600 * 1_000).deliberate()), d(8, Hosts), "unknown and deliberate");
}

// ---------------------------------------------------------------------------------------
// Each line of the order of precedence, on its own and against the line after it.
// ---------------------------------------------------------------------------------------

#[test]
fn line_1_leaving_from_the_host_is_nobody_and_from_anyone_else_nothing() {
    let mut rig = Rig::hosted("AB", 'A', s(10));
    assert_eq!(rig.report('B', sounding(1).at(s(20)).leaving()), d(1, Nothing), "a device about to close takes nothing");
    assert_eq!(rig.host(), Some(('A', 1)));
    assert_eq!(rig.report('A', sounding(1).at(s(10)).leaving()), d(1, Nobody));
    assert_eq!(rig.host(), None);
}

#[test]
fn line_2_the_seat_s_activation_updates_only_its_facts() {
    let mut rig = Rig::hosted("AB", 'A', s(10));
    assert_eq!(rig.report('A', quiet(1).at(s(50)).deliberate()), d(2, Nothing));
    let seat = rig.seat();
    assert_eq!((seat.start, seat.deliberate, seat.sounding), (Some(s(10)), false, false));
}

#[test]
fn line_3_a_different_activation_of_the_host() {
    let mut rig = Rig::hosted("AB", 'A', s(10));
    assert_eq!(rig.report('A', sounding(2).at(s(15))), d(3, Hosts));
    assert_eq!(rig.seat().start, Some(s(15)));
    rig.at(s(20));
    assert_eq!(rig.report('A', holding(3).at(s(18))), d(3, Hosts));
    assert_eq!((rig.seat().sounding, rig.seat().quiet_since), (false, Some(s(20))));
    rig.at(s(22));
    assert_eq!(rig.report('A', quiet(4).at(s(21))), d(3, Hosts));
    assert_eq!(rig.host(), Some(('A', 4)));
    assert_eq!((rig.seat().sounding, rig.seat().quiet_since), (false, Some(s(22))));
    assert_eq!(rig.word('B').act, Some(act('A', 4)));
    assert_eq!(rig.report('A', nothing()), d(3, Nobody));
}

#[test]
fn a_late_report_of_the_hosts_older_activation_does_not_replace_it() {
    let mut rig = Rig::hosted("AB", 'A', s(10));
    let delayed = rig.sound('A', &sounding(1).at(s(10)));
    assert_eq!(rig.report('A', quiet(2).at(s(20))), d(3, Hosts));
    let seat = rig.seat();
    let words = rig.words_to('B').len();
    assert_eq!(rig.send('A', delayed), d(0, Nothing), "the line's sequence fence");
    assert_eq!(rig.report('A', sounding(1).at(s(10))), d(3, Nothing), "older start with a higher sequence");
    assert_eq!(rig.report('A', holding(3).at(s(20))), d(3, Nothing), "equal start time");
    assert_eq!(rig.report('A', sounding(3)), d(3, Nothing), "unknown start time");
    assert_eq!(rig.seat(), seat);
    assert_eq!(rig.words_to('B').len(), words);
    assert_eq!(rig.word('A').act, Some(act('A', 2)));
}

#[test]
fn a_known_new_start_replaces_the_hosts_activation_with_unknown_age() {
    let mut rig = Rig::new("AB");
    assert_eq!(rig.report('A', sounding(1)), d(5, Hosts));
    assert_eq!(rig.report('A', quiet(2).at(s(20))), d(3, Hosts));
    assert_eq!(rig.host(), Some(('A', 2)));
}

#[test]
fn line_4_a_holding_report_takes_only_an_empty_away_or_earlier_quiet_seat() {
    let mut rig = Rig::new("AB");
    assert_eq!(rig.report('B', holding(1).at(s(5))), d(4, Hosts));
    let mut rig = Rig::hosted("AB", 'A', s(10));
    rig.report('A', quiet(1));
    assert_eq!(rig.report('B', holding(1).at(s(10))), d(4, Nothing), "equal is not later");
    assert_eq!(rig.report('B', holding(2).at(s(11))), d(4, Hosts));
    let mut rig = Rig::hosted("AB", 'A', s(10));
    rig.close('A', Cause::Transport, 0);
    assert_eq!(rig.report('B', holding(1).at(s(5))), d(4, Hosts), "an away seat");
}

#[test]
fn line_5_comes_before_the_lease_and_the_comparison() {
    let mut rig = Rig::car_host("PB", 'P', s(10));
    rig.close('P', Cause::Transport, 0);
    assert_eq!(rig.report('B', sounding(1).at(s(1))), d(5, Hosts));
}

#[test]
fn line_6_comes_before_the_lease_and_does_not_undo_a_later_car_or_deliberate_host() {
    let mut rig = Rig::car_host("PQ", 'P', s(10));
    assert_eq!(rig.report('Q', sounding(1).at(s(5)).car()), d(7, Stop), "an earlier car start against a car host");
    assert_eq!(rig.report('Q', sounding(2).at(s(11)).car()), d(6, Hosts), "a later one");
    let mut rig = Rig::hosted("AP", 'A', s(10));
    assert_eq!(rig.report('P', sounding(1).at(s(5)).car()), d(6, Hosts), "an ordinary host, whatever the age");
}

#[test]
fn line_7_the_lease_turns_away_ordinary_starts_only() {
    let mut rig = Rig::car_host("PB", 'P', s(10));
    assert_eq!(rig.report('B', sounding(1).at(s(11))), d(7, Stop));
    assert_eq!(rig.report('B', sounding(2).at(s(9)).deliberate()), d(8, Stop), "deliberate, but earlier");
    assert_eq!(rig.report('B', sounding(3).at(s(12)).deliberate()), d(8, Hosts));
}

#[test]
fn line_8_equal_times_stay_with_the_host() {
    let mut rig = Rig::hosted("AB", 'A', s(10));
    assert_eq!(rig.report('B', sounding(1).at(s(10))), d(8, Stop));
    assert_eq!(rig.report('B', sounding(2).at(s(10)).deliberate()), d(8, Stop));
    assert_eq!(rig.host(), Some(('A', 1)));
}

#[test]
fn a_sign_out_or_put_back_clears_the_seat_even_while_away() {
    for ending in [Some(session('A')), None] {
        let mut rig = Rig::hosted("AB", 'A', s(10));
        rig.close('A', Cause::Transport, 0);
        assert!(rig.seat().away_until.is_some());
        rig.step(Happened::Ended { session: ending });
        assert_eq!(rig.host(), None);
        assert_eq!(rig.word('B').device, None, "B is told");
    }
    // Another session's ending leaves the seat alone.
    let mut rig = Rig::hosted("AB", 'A', s(10));
    rig.step(Happened::Ended { session: Some(session('B')) });
    assert_eq!(rig.host(), Some(('A', 1)));
}

#[test]
fn the_due_time_is_the_earliest_deadline() {
    let mut rig = Rig::car_host("PB", 'P', s(10));
    assert_eq!(rig.kept().due(), Some(s(22)));
    rig.report('P', quiet(1).car());
    assert_eq!(rig.kept().due(), Some(s(10) + QUIET_MS));
    rig.at(s(30));
    rig.close('P', Cause::Transport, 0);
    assert_eq!(rig.kept().due(), Some(s(40)));
    assert_eq!(rig.last.as_ref().unwrap().due, Some(s(40)));
}

// ---------------------------------------------------------------------------------------
// (b) Traces whose outcome is now accepted: exactly one host, the other answered with it.
// ---------------------------------------------------------------------------------------

#[test]
fn b1_a_buffered_press_and_a_moment_later_one() {
    let mut rig = Rig::new("AB");
    rig.at(s(11));
    rig.report('B', sounding(1).at(s(11)));
    rig.at(s(12));
    rig.report('A', sounding(1).at(s(10)));
    rig.exactly_one('A', 'B');
}

#[test]
fn b2_a_delayed_report_after_a_restart_looks_later() {
    let mut rig = Rig::new("AB");
    rig.report('B', sounding(1).at(s(100)));
    // A pressed at 98 and wrote its report then; it arrives at 105, so its start looks like 105.
    rig.at(s(105));
    rig.report('A', sounding(1).age(0));
    rig.exactly_one('A', 'B');
}

#[test]
fn b3_a_buffering_press_is_not_stopped_before_it_sounds() {
    let mut rig = Rig::hosted("AB", 'A', s(10));
    rig.at(s(12));
    rig.report('B', sounding(1).at(s(9)));
    rig.exactly_one('A', 'B');
}

#[test]
fn b4_an_activation_that_once_lost_takes_an_empty_seat() {
    let mut rig = Rig::hosted("AB", 'A', s(10));
    rig.report('B', sounding(1).at(s(20)));
    rig.report('B', quiet(1).leaving());
    rig.report('A', sounding(1).at(s(10)));
    assert_eq!(rig.host(), Some(('A', 1)));
    rig.told('B', Some('A'), 0);
}

#[test]
fn b5_a_command_carried_out_late_takes_the_seat() {
    let mut rig = Rig::hosted("AC", 'A', s(10));
    rig.report('C', sounding(1).at(s(20)));
    rig.report('A', sounding(2).at(s(25)));
    rig.exactly_one('A', 'C');
}

#[test]
fn b6_the_offer_beats_a_lease_that_has_lapsed() {
    let mut rig = Rig::car_host("PB", 'P', s(10));
    rig.at(s(30));
    rig.report('B', sounding(1).at(s(30)).deliberate());
    rig.report('P', sounding(1).at(s(10)).car());
    rig.exactly_one('P', 'B');
}

#[test]
fn b7_a_follower_play_is_timed_from_the_host_s_carrying_out() {
    let mut rig = Rig::hosted("AB", 'A', 0);
    rig.report('A', quiet(1));
    rig.report('A', sounding(2).at(50_200));
    assert_eq!(rig.seat().start, Some(50_200));
    rig.report('B', sounding(1).at(s(50)));
    rig.exactly_one('A', 'B');
}

#[test]
fn b8_a_take_across_a_restart_completes_when_it_sounds() {
    let mut rig = Rig::new("AB");
    rig.report('A', sounding(1).at(s(10)));
    rig.report('B', sounding(1).at(s(20)).deliberate());
    rig.exactly_one('A', 'B');
}

#[test]
fn b9_a_late_start_from_the_list_takes_the_seat() {
    let mut rig = Rig::hosted("BC", 'C', s(20));
    rig.report('B', sounding(1).at(s(25)).deliberate());
    rig.exactly_one('B', 'C');
}

#[test]
fn b10_a_start_from_the_list_is_timed_from_its_carrying_out() {
    let mut rig = Rig::new("AB");
    rig.report('B', sounding(1).at(10_300).deliberate());
    assert_eq!(rig.seat().start, Some(10_300));
}

#[test]
fn b11_a_challenger_s_time_is_worked_out_at_each_report() {
    let mut rig = Rig::hosted("AB", 'A', s(10));
    rig.report('B', sounding(1).at(s(9)));
    rig.report('B', sounding(1).at(s(11)));
    rig.exactly_one('A', 'B');
}

#[test]
fn b12_a_seek_on_the_giver_is_not_a_start() {
    let mut rig = Rig::hosted("AB", 'A', s(10));
    rig.report('B', sounding(1).at(s(20)).deliberate());
    rig.report('A', sounding(1).at(s(10)));
    rig.exactly_one('A', 'B');
    assert_eq!(rig.host(), Some(('B', 1)));
}

#[test]
fn b13_there_are_no_move_reports() {
    let text = br#"{"sound":{"seq":1,"act":9,"sounding":true,"age_ms":0,"car":false,"deliberate":true,"holding":false,"leaving":false,"move":{}}}"#;
    assert!(ClientFrame::read(text).is_err());
}

#[test]
fn b14_play_on_two_devices_within_three_seconds() {
    for (first, second) in [('A', 'B'), ('B', 'A')] {
        let mut rig = Rig::new("AB");
        rig.at(s(102));
        rig.report(first, sounding(1).at(if first == 'A' { 100_000 } else { 101_500 }));
        rig.report(second, sounding(1).at(if second == 'A' { 100_000 } else { 101_500 }));
        rig.exactly_one('A', 'B');
    }
}

/// a39: today's rule in `core/src/link/rule.rs`, unchanged. A follower's Pause made against
/// the host's earlier state arrives after another follower's tapped song was carried out.
#[test]
fn older_transport_work_is_refused_by_today_s_rule() {
    use crate::link::message::{At, Why};
    use crate::link::rule::Rule;
    let mut rule = Rule::default();
    let earlier = At { generation: rule.generation(), minute: 0 };
    // The tapped song, made against the same state, is carried out and moves the generation.
    let tap = rule.admit(earlier, 0, 0).unwrap();
    let carrying = rule.finish(tap, earlier, 0, 0, true).unwrap();
    rule.carried(carrying, true, Some([1; 24]));
    // The Pause, made against the state before it, is refused.
    assert_eq!(rule.admit(earlier, 0, 10).map(|_| ()), Err(Why::Changed));
}

/// Ruling 2 of 16:35: a deliberate start that stalls is not holding, and `deliberate` may ride
/// on any report of its activation.
#[test]
fn a_stalled_take_is_not_a_holding_report() {
    let mut rig = Rig::new("AB");
    let stalled = R { deliberate: true, ..quiet(1).at(s(5)) };
    assert_eq!(rig.report('B', stalled), d(4, Nothing), "it takes no empty seat");
    assert_eq!(rig.host(), None);
    let mut rig = Rig::hosted("AB", 'A', s(10));
    assert_eq!(rig.report('B', sounding(1).at(s(20)).deliberate()), d(8, Hosts));
    let stalled = R { deliberate: true, ..quiet(1) };
    assert_eq!(rig.report('B', stalled), d(2, Nothing), "the host's own stall: its facts only");
    assert_eq!(rig.seat().quiet_since, Some(s(20)));
}

/// a40, the lead's ruling 3 of 16:35: the press, pause and pick case. A presses and sounds,
/// but its report is held up, so its start looks as late as everything that follows; it
/// pauses; the pick starts B. All three reach the server in the same moment, and B takes the
/// quiet seat. (Round 3's comparison, "made at or after the host went quiet", is subsumed by
/// a41's rule for every fresh claim: a host's quiet time is never earlier than its start.)
#[test]
fn a_start_made_after_a_quiet_host_went_quiet_takes_its_seat() {
    let mut rig = Rig::new("AB");
    rig.at(300);
    // A's report, written at 100 with age 0, arrives at 300: its start looks like 300.
    assert_eq!(rig.report('A', sounding(1).age(0)), d(5, Hosts));
    assert_eq!(rig.report('A', quiet(1).age(0)), d(2, Nothing));
    assert_eq!(rig.seat().quiet_since, Some(300));
    // The pick, carried out by B at 300.
    assert_eq!(rig.report('B', sounding(1).age(0).deliberate()), d(8, Hosts));
    assert_eq!(rig.host(), Some(('B', 1)));
    rig.told('A', Some('B'), 2);
    // Not against a sounding host: there equal times stay with the host.
    let mut rig = Rig::new("AB");
    rig.at(300);
    rig.report('A', sounding(1).age(0));
    assert_eq!(rig.report('B', sounding(1).age(0)), d(8, Stop));
}

/// a41, the re-check's MUST 1 (the lead's ruling of 19:20). A plays at 100 and pauses at 200,
/// both reports held up; B is pressed at 300 and buffers; A's two reports arrive at 1300, so A
/// is a quiet host whose start looks like 1300; B sounds at 1300, its start 300. B's is a fresh
/// claim near a quiet host, a second earlier: it takes the seat, and a device plays. (The
/// model's `a_delayed_pause_report_does_not_silence_a_later_press` counts the players at rest.)
#[test]
fn a_fresh_claim_near_a_quiet_host_takes_its_seat_even_a_little_earlier() {
    let mut rig = Rig::new("AB");
    rig.at(1_300);
    assert_eq!(rig.report('A', sounding(1).age(0)), d(5, Hosts));
    assert_eq!(rig.report('A', quiet(1).age(1_100)), d(2, Nothing));
    assert_eq!(rig.report('B', sounding(1).age(1_000)), d(8, Hosts));
    assert_eq!(rig.host(), Some(('B', 1)));
    rig.told('A', Some('B'), 2);
    // More than three seconds earlier, it is the older start and stays out.
    let mut rig = Rig::new("AB");
    rig.at(s(10));
    rig.report('A', sounding(1).age(0));
    rig.report('A', quiet(1).age(0));
    assert_eq!(rig.report('B', sounding(1).age(3_001)), d(8, Stop));
    // The activation that last lost on its line is not fresh: a4 and a9 hold.
    let mut rig = Rig::hosted("AB", 'A', s(30));
    rig.report('B', sounding(1).at(s(31)));
    rig.report('B', quiet(1));
    assert_eq!(rig.report('A', sounding(1).at(s(30))), d(8, Stop));
    // An activation told to stop, reported again after the host went quiet, is not fresh.
    let mut rig = Rig::hosted("AB", 'A', s(10));
    assert_eq!(rig.report('B', sounding(1).at(s(9))), d(8, Stop));
    rig.report('A', quiet(1));
    assert_eq!(rig.report('B', sounding(1).at(s(9))), d(8, Stop));
    // On a new line it is a claim again.
    rig.close('B', Cause::Transport, 0);
    rig.open('B');
    assert_eq!(rig.report('B', sounding(1).at(s(9))), d(8, Hosts));
}

/// a42, the re-check's MUST 2 (the lead's ruling of 19:20): a holding report in flight at the
/// fifteen-minute expiry does not give the same paused activation another fifteen minutes.
#[test]
fn a_paused_take_does_not_renew_itself_past_its_fifteen_minutes() {
    let setup = || {
        let mut rig = Rig::hosted("AP", 'A', s(1));
        rig.report('A', quiet(1));
        rig.at(s(2));
        assert_eq!(rig.report('P', holding(1).at(s(2))), d(4, Hosts));
        assert_eq!(rig.seat().quiet_since, Some(s(2)));
        rig
    };
    let expiry = s(2) + QUIET_MS;
    // The report judged at the instant, before the timer has run: the judge expires first.
    let mut rig = setup();
    rig.now = expiry;
    assert_eq!(rig.report('P', holding(1).car()), d(4, Nothing));
    assert_eq!(rig.host(), None);
    // The report arriving after the expiry word was made.
    let mut rig = setup();
    rig.at(expiry);
    assert_eq!(rig.word('P').device, None, "the expiry word");
    assert_eq!(rig.report('P', holding(1).car()), d(4, Nothing));
    assert_eq!(rig.host(), None);
    assert_eq!(rig.kept().due(), None, "no new fifteen minutes");
    // Judged a moment before the expiry it is the host's own report and changes nothing.
    let mut rig = setup();
    rig.at(expiry - 1);
    assert_eq!(rig.report('P', holding(1).car()), d(2, Nothing));
    assert_eq!(rig.seat().quiet_since, Some(s(2)));
    rig.at(expiry);
    assert_eq!(rig.host(), None);
    // A new paused move is a new activation, and real sound is always eligible.
    let mut rig = setup();
    rig.at(expiry);
    assert_eq!(rig.report('P', holding(2).at(expiry)), d(4, Hosts));
    let mut rig = setup();
    rig.at(expiry);
    assert_eq!(rig.report('P', sounding(1)), d(5, Hosts));
}

/// A follower's Play makes a new activation on the paused host. The host reports the
/// activation before it sounds, and the follower keeps its selection through that report.
#[test]
fn w32_a_paused_host_starting_again_stays_the_host_until_it_sounds() {
    let mut rig = Rig::hosted("AB", 'A', s(10));
    rig.at(s(20));
    assert_eq!(rig.report('A', quiet(1)), d(2, Nothing), "paused: still the host");
    rig.told('B', Some('A'), 0);
    let before = rig.words_to('B').len();
    rig.at(s(22));
    // The follower's Play, carried out on the host: a new activation, not yet sounding.
    assert_eq!(rig.report('A', quiet(2).age(5)), d(3, Hosts));
    assert_eq!(rig.host(), Some(('A', 2)));
    assert!(!rig.seat().sounding);
    assert_eq!(rig.words_to('B').len(), before + 1, "the follower learns the new activation");
    assert_eq!(rig.word('B').act, Some(act('A', 2)));
    assert_eq!(rig.word('A').act, Some(act('A', 2)));
    rig.at(s(22) + 110);
    assert_eq!(rig.report('A', sounding(2).age(115)), d(2, Nothing));
    assert!(rig.seat().sounding);
    let named: Vec<_> = rig.words_to('B')[before..].iter().map(|word| word.device).collect();
    assert!(named.iter().all(|host| *host == Some(dev('A'))), "B is never told nobody is the host: {named:?}");
}

#[test]
fn a_quiet_activation_expires_fifteen_minutes_after_adoption() {
    let mut rig = Rig::hosted("AB", 'A', s(10));
    rig.at(s(20));
    assert_eq!(rig.report('A', quiet(1)), d(2, Nothing));
    let adopted_at = s(22);
    rig.at(adopted_at);
    assert_eq!(rig.report('A', quiet(2).at(s(21))), d(3, Hosts));
    let expiry = adopted_at + QUIET_MS;
    assert_eq!(rig.kept().due(), Some(expiry));

    rig.at(expiry - 1);
    assert_eq!(rig.report('A', quiet(2).at(s(21))), d(2, Nothing));
    assert_eq!(rig.kept().due(), Some(expiry), "a repeat does not restart the clock");
    assert_eq!(rig.host(), Some(('A', 2)));
    rig.at(expiry);
    assert_eq!(rig.host(), None);
    rig.told('B', None, 0);
    assert_eq!(rig.report('A', quiet(2).at(s(21))), d(4, Nothing));
}

#[test]
fn two_starts_in_the_same_second_are_judged_while_the_hosts_start_is_pending() {
    for challenger_first in [true, false] {
        let mut rig = Rig::hosted("AB", 'A', s(10));
        rig.at(s(20));
        assert_eq!(rig.report('A', quiet(1)), d(2, Nothing));
        rig.at(s(22));
        assert_eq!(rig.report('A', quiet(2).at(s(22))), d(3, Hosts));
        assert_eq!(rig.report('B', quiet(1).at(s(22) + 100)), d(4, Nothing));
        assert_eq!(rig.host(), Some(('A', 2)));

        rig.at(s(22) + 200);
        if challenger_first {
            assert_eq!(rig.report('B', sounding(1).at(s(22) + 100)), d(8, Hosts));
            assert_eq!(rig.report('A', sounding(2).at(s(22))), d(8, Stop));
        } else {
            assert_eq!(rig.report('A', sounding(2).at(s(22))), d(2, Nothing));
            assert_eq!(rig.report('B', sounding(1).at(s(22) + 100)), d(8, Hosts));
        }
        assert_eq!(rig.host(), Some(('B', 1)));
        rig.told('A', Some('B'), 0);
    }
}

#[test]
fn a_host_that_pauses_its_pending_start_keeps_that_activations_quiet_deadline() {
    let mut rig = Rig::hosted("AB", 'A', s(10));
    rig.at(s(20));
    assert_eq!(rig.report('A', quiet(1)), d(2, Nothing));
    rig.at(s(22));
    assert_eq!(rig.report('A', quiet(2).at(s(22))), d(3, Hosts));
    let paused = rig.seat();
    let words = rig.words_to('B').len();
    rig.at(s(22) + 50);
    assert_eq!(rig.report('A', quiet(2).at(s(22))), d(2, Nothing));
    assert_eq!(rig.seat(), paused);
    assert_eq!(rig.words_to('B').len(), words);
    assert_eq!(rig.kept().due(), Some(s(22) + QUIET_MS));

    assert_eq!(rig.report('A', quiet(3).at(s(23))), d(3, Hosts));
    assert_eq!(rig.report('A', sounding(3).at(s(23))), d(2, Nothing));
    assert_eq!(rig.host(), Some(('A', 3)));
    assert_eq!(rig.kept().due(), None);
}

#[test]
fn a_host_can_sign_out_while_its_start_is_pending() {
    for away in [false, true] {
        let mut rig = Rig::hosted("AB", 'A', s(10));
        rig.at(s(20));
        assert_eq!(rig.report('A', quiet(2).at(s(20))), d(3, Hosts));
        if away {
            rig.close('A', Cause::Transport, 0);
        }
        rig.step(Happened::Ended { session: Some(session('A')) });
        assert_eq!(rig.host(), None);
        rig.told('B', None, 0);
    }
}

#[test]
fn a_host_line_that_drops_during_a_pending_start_gets_its_ten_seconds() {
    for returns in [false, true] {
        let mut rig = Rig::hosted("AB", 'A', s(10));
        rig.at(s(20));
        assert_eq!(rig.report('A', quiet(2).at(s(20))), d(3, Hosts));
        rig.close('A', Cause::Transport, 0);
        assert!(rig.word('B').away);
        rig.told('B', Some('A'), 0);
        assert_eq!(rig.kept().due(), Some(s(20) + AWAY_MS));

        rig.at(s(20) + AWAY_MS - 1);
        assert_eq!(rig.host(), Some(('A', 2)));
        if returns {
            rig.open('A');
            assert_eq!(rig.report('A', quiet(2)), d(2, Nothing));
            assert!(!rig.word('B').away, "the seated activation is reachable again");
            assert_eq!(rig.kept().due(), Some(s(20) + QUIET_MS));
            rig.at(s(20) + AWAY_MS);
            assert_eq!(rig.host(), Some(('A', 2)));
        } else {
            rig.at(s(20) + AWAY_MS);
            assert_eq!(rig.host(), None);
            rig.told('B', None, 0);
        }
    }
}
