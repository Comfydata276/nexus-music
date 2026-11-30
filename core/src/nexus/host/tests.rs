//! The judge's required tests (design D2): the forty-six traces of 4.14, one test a row and
//! named as the table names it; then the tests of 4.12 that concern the judge; then
//! `every_order_ends_with_one` for two and three devices.
//!
//! How a row reads here. A, B, C, D are devices and P, Q phones. `act('A', 1)` is A's
//! activation number 1. A span `[e, l]` is written `.span(s(e), s(l))`: the report says an age
//! and names a word whose sending time gives exactly that span on the server's clock.

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};

use super::*;
use crate::nexus::account::DeviceId;
use crate::nexus::line::{Epoch, MoveId, Offer, Picked, PlaceId, Press, Remote, RunId, Sound, SoundState, Word};

const fn s(seconds: i64) -> Time {
    seconds * 1000
}

const MINUTE: Time = 60_000;

fn dev(c: char) -> DeviceId {
    DeviceId::new(u64::from(c) - u64::from('A') + 1).unwrap()
}

fn run(c: char) -> RunId {
    RunId::from_bytes([c as u8; 16])
}

fn act(c: char, n: u64) -> Press {
    Press { run: run(c), n }
}

fn remote(c: char, n: u64) -> Remote {
    Remote { device: dev(c), run: run(c), n }
}

fn epoch(k: u8) -> Epoch {
    Epoch::from_bytes([k; 16])
}

fn d(line: u8, outcome: Outcome) -> Decision {
    Decision { line, outcome }
}

use Outcome::{Host as Hosts, Nobody, Nothing, Retired, Waits};

#[derive(Clone, Copy, Debug)]
enum When {
    /// No age: an unknown press time.
    Unknown,
    /// Exactly this span.
    Span(Time, Time),
    /// As the device says it: its age, how long it held the word it names, and how long ago
    /// the server sent that word (none: the server does not remember it).
    Raw { age: Option<u64>, since: u64, cited_ago: Option<Time> },
}

#[derive(Clone, Debug)]
struct R {
    press: Option<(u64, SoundState)>,
    run: Option<RunId>,
    when: When,
    car: bool,
    moving: Option<MoveId>,
    picked: Option<Picked>,
    offer: Option<Offer>,
    by: Option<Remote>,
    release: bool,
    leaving: bool,
}

fn report(press: Option<(u64, SoundState)>) -> R {
    R { press, run: None, when: When::Unknown, car: false, moving: None, picked: None, offer: None, by: None, release: false, leaving: false }
}
fn pending(n: u64) -> R {
    report(Some((n, SoundState::Pending)))
}
fn sounding(n: u64) -> R {
    report(Some((n, SoundState::Sounding)))
}
fn quiet(n: u64) -> R {
    report(Some((n, SoundState::Quiet)))
}
fn sent(n: u64) -> R {
    report(Some((n, SoundState::Sent)))
}
fn nothing() -> R {
    report(None)
}

impl R {
    fn span(mut self, earliest: Time, latest: Time) -> Self {
        self.when = When::Span(earliest, latest);
        self
    }
    fn raw(mut self, age: Option<u64>, since: u64, cited_ago: Option<Time>) -> Self {
        self.when = When::Raw { age, since, cited_ago };
        self
    }
    fn car(mut self) -> Self {
        self.car = true;
        self
    }
    fn moving(mut self, id: MoveId) -> Self {
        self.moving = Some(id);
        self
    }
    fn picked(mut self, picked: Picked) -> Self {
        self.picked = Some(picked);
        self
    }
    fn offer(mut self, offer: Offer) -> Self {
        self.offer = Some(offer);
        self
    }
    fn by(mut self, by: Remote) -> Self {
        self.by = Some(by);
        self
    }
    fn leaving(mut self) -> Self {
        self.leaving = true;
        self
    }
    fn release(mut self) -> Self {
        self.release = true;
        self
    }
    fn in_run(mut self, run: RunId) -> Self {
        self.run = Some(run);
        self
    }
}

/// One account in front of the judge, and the lines' slots as the server keeps them: a word
/// made later takes the place of one made earlier and not yet written.
struct Rig {
    kept: Option<Kept>,
    now: Time,
    next_line: u64,
    lines: BTreeMap<char, LineId>,
    places: BTreeMap<char, PlaceId>,
    seq: BTreeMap<LineId, u64>,
    slots: BTreeMap<LineId, Word>,
    words: Vec<(LineId, Word)>,
    last: Option<Decision>,
}

impl Rig {
    fn new(devices: &str) -> Self {
        Self::in_epoch(epoch(1), devices)
    }

    fn in_epoch(epoch: Epoch, devices: &str) -> Self {
        let mut rig = Rig {
            kept: Some(Kept::new(epoch)),
            now: 0,
            next_line: 1,
            lines: BTreeMap::new(),
            places: BTreeMap::new(),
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

    /// `host` is the host with its activation number 1, made at [10, 10] from nobody.
    fn hosted(devices: &str, host: char) -> Self {
        let mut rig = Self::new(devices);
        rig.at(s(10));
        assert_eq!(rig.report(host, sounding(1).span(s(10), s(10))), d(10, Hosts));
        rig
    }

    /// A phone sounding in the car as the host, made at [10, 10]; its lease is fresh.
    fn car_host(devices: &str, host: char) -> Self {
        let mut rig = Self::new(devices);
        rig.at(s(10));
        assert_eq!(rig.report(host, sounding(1).span(s(10), s(10)).car()), d(8, Hosts));
        rig
    }

    fn kept(&self) -> &Kept {
        self.kept.as_ref().unwrap()
    }

    fn step(&mut self, happened: Happened) -> Told {
        let (kept, told) = judge(self.kept.take().unwrap(), happened, self.now);
        self.kept = Some(kept);
        for (line, word) in &told.words {
            self.slots.insert(*line, word.clone());
            self.words.push((*line, word.clone()));
        }
        self.last = told.decision;
        told
    }

    fn open(&mut self, c: char) -> LineId {
        let line = LineId(self.next_line);
        self.next_line += 1;
        let place = PlaceId::from_bytes([line.0 as u8; 16]);
        self.places.insert(c, place);
        self.lines.insert(c, line);
        self.step(Happened::Opened { line, device: dev(c), place });
        line
    }

    fn close(&mut self, c: char, cause: Cause, heard_ago: Time) {
        let line = self.lines.remove(&c).unwrap();
        self.step(Happened::Closed { line, cause, heard_at: self.now - heard_ago });
    }

    /// A server restart: a new epoch, nothing kept, and every device opens a new line.
    fn restart(&mut self, epoch: Epoch) {
        self.kept = Some(Kept::new(epoch));
        let devices: Vec<char> = self.lines.keys().copied().collect();
        self.lines.clear();
        self.slots.clear();
        for c in devices {
            self.open(c);
        }
    }

    fn at(&mut self, now: Time) {
        assert!(now >= self.now, "the server's clock never goes back");
        self.now = now;
        self.step(Happened::Tick);
    }

    fn line(&self, c: char) -> LineId {
        self.lines[&c]
    }

    /// The place of the device's current line, or of its last one.
    fn place(&self, c: char) -> PlaceId {
        self.places[&c]
    }

    fn set_seq(&mut self, c: char, seq: u64) {
        self.seq.insert(self.line(c), seq);
    }

    fn report(&mut self, c: char, r: R) -> Decision {
        let line = self.line(c);
        let seq = {
            let seq = self.seq.entry(line).or_insert(0);
            *seq += 1;
            *seq
        };
        let (age_ms, since_ms, cited_at) = match r.when {
            When::Unknown => (None, 0, Some(self.now)),
            When::Span(earliest, latest) => {
                assert!(earliest <= latest);
                if self.now < latest {
                    self.at(latest);
                }
                let age = self.now - latest;
                (Some(age as u64), 0, Some(earliest + age))
            }
            When::Raw { age, since, cited_ago } => (age, since, cited_ago.map(|ago| self.now - ago)),
        };
        let heard = self.words.iter().rev().find(|(l, _)| *l == line).map_or(1, |(_, word)| word.n);
        let press = r.press.map(|(n, _)| Press { run: r.run.unwrap_or(run(c)), n });
        let sound = Sound {
            seq,
            press,
            state: r.press.map(|(_, state)| state),
            age_ms: press.and(age_ms),
            heard,
            since_ms,
            car: r.car,
            moving: r.moving,
            picked: r.picked,
            offer: r.offer,
            by: r.by,
            release: r.release,
            leaving: r.leaving,
        };
        let told = self.step(Happened::Reported { line, sound, cited_at });
        assert!(told.words.iter().any(|(l, _)| *l == line), "every report is answered with a word");
        told.decision.expect("a report is decided by one line")
    }

    fn host(&self) -> Option<(char, u64)> {
        self.kept().host().map(|host| {
            let c = char::from_u32(u32::try_from(host.device.get() - 1).unwrap() + u32::from('A')).unwrap();
            (c, host.act.n)
        })
    }

    fn seat(&self) -> Host {
        self.kept().host().unwrap()
    }

    fn rev(&self) -> u64 {
        self.kept().rev()
    }

    fn mark(&self, c: char) -> Option<Press> {
        self.kept().mark(dev(c))
    }

    /// The latest word made for the device's current line.
    fn word(&self, c: char) -> &Word {
        let line = self.line(c);
        &self.words.iter().rev().find(|(l, _)| *l == line).unwrap().1
    }

    fn words_to(&self, c: char) -> Vec<&Word> {
        let line = self.line(c);
        self.words.iter().filter(|(l, _)| *l == line).map(|(_, word)| word).collect()
    }

    /// The socket writes the word waiting in the line's slot.
    fn write(&mut self, c: char) -> Option<Word> {
        self.slots.remove(&self.line(c))
    }

    fn move_id(&self, rev: u64, source: char, taker: char, taker_n: u64) -> MoveId {
        MoveId {
            epoch: self.kept().epoch(),
            rev,
            source: dev(source),
            source_act: self.seat().act,
            source_line: self.place(source),
            to: dev(taker),
            taker: act(taker, taker_n),
        }
    }

    fn offer_for(&self, host: char, n: u64) -> Offer {
        Offer { epoch: self.kept().epoch(), device: dev(host), act: act(host, n) }
    }

    fn picked(&self, rev: u64, at: char, n: u64) -> Picked {
        Picked { epoch: self.kept().epoch(), rev, press: remote(at, n) }
    }
}

fn span(earliest: Time, latest: Time) -> Option<Span> {
    Some(Span { earliest, latest })
}

// ---------------------------------------------------------------------------------------
// 4.14, the forty-six rows.
// ---------------------------------------------------------------------------------------

#[test]
fn equal_starts_end_with_one() {
    let mut rig = Rig::new("AB");
    rig.at(s(100));
    assert_eq!(rig.report('A', sounding(1).span(s(100), s(100))), d(10, Hosts));
    assert_eq!(rig.host(), Some(('A', 1)));
    assert_eq!(rig.report('B', sounding(1).span(s(100), s(100))), d(12, Retired));
    assert_eq!(rig.host(), Some(('A', 1)));
    assert_eq!(rig.mark('B'), Some(act('B', 1)));
}

#[test]
fn an_earlier_press_that_sounds_later_loses() {
    let mut rig = Rig::new("AB");
    assert_eq!(rig.report('A', pending(1).span(s(10), s(10))), d(13, Waits));
    assert_eq!(rig.report('B', pending(1).span(s(12), s(12))), d(13, Waits));
    assert_eq!(rig.report('B', sounding(1)), d(10, Hosts));
    assert_eq!(rig.host(), Some(('B', 1)));
    // a1 is judged again when the seat changes, and retired by line 13.
    assert_eq!(rig.mark('A'), Some(act('A', 1)));
    assert_eq!(rig.word('A').retired, Some(act('A', 1)));
    assert_eq!(rig.report('A', sounding(1)), d(2, Retired));
    assert_eq!(rig.host(), Some(('B', 1)));
}

#[test]
fn only_ages_are_used_never_a_device_clock() {
    let mut rig = Rig::new("AB");
    rig.at(s(1000));
    assert_eq!(rig.report('A', sounding(1).raw(Some(60_000), 0, Some(0))), d(10, Hosts));
    assert_eq!(rig.seat().order, span(s(940), s(940)));
    rig.at(s(1001));
    assert_eq!(rig.report('B', sounding(1).raw(Some(5_000), 0, Some(0))), d(12, Hosts));
    assert_eq!(rig.seat().order, span(s(996), s(996)));
    assert_eq!(rig.mark('A'), Some(act('A', 1)));
    // No field of a report holds a wall time.
    let sound = Sound {
        seq: 1, press: Some(act('A', 1)), state: Some(SoundState::Sounding), age_ms: Some(1), heard: 1, since_ms: 0,
        car: false, moving: None, picked: None, offer: None, by: None, release: false, leaving: false,
    };
    let encoded = crate::nexus::line::ClientFrame::Sound(sound).encode().unwrap();
    let value: serde_json::Value = serde_json::from_slice(encoded.bytes()).unwrap();
    let keys: BTreeSet<&str> = value["sound"].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, BTreeSet::from([
        "seq", "press", "state", "age_ms", "heard", "since_ms", "car", "move", "picked", "offer", "by", "release", "leaving",
    ]));
}

#[test]
fn a_recovered_stream_takes_nothing() {
    let mut rig = Rig::new("AB");
    assert_eq!(rig.report('A', sounding(1).span(s(30), s(30))), d(10, Hosts));
    assert_eq!(rig.report('B', sounding(1).span(s(31), s(31))), d(12, Hosts));
    assert_eq!(rig.mark('A'), Some(act('A', 1)));
    assert_eq!(rig.report('B', quiet(1)), d(6, Hosts));
    assert_eq!(rig.host(), Some(('B', 1)));
    assert!(!rig.seat().sounding);
    assert_eq!(rig.report('A', sounding(1)), d(2, Retired));
    assert_eq!(rig.host(), Some(('B', 1)));
}

#[test]
fn the_old_host_reconnecting_quiet_is_not_the_host() {
    let mut rig = Rig::hosted("AB", 'A');
    assert_eq!(rig.report('B', sounding(1).span(s(20), s(20))), d(12, Hosts));
    rig.close('B', Cause::Transport, s(1));
    assert!(rig.seat().away_until.is_some());
    rig.at(rig.now + s(10));
    assert_eq!(rig.host(), None);
    assert_eq!(rig.report('A', quiet(1)), d(2, Retired));
    assert_eq!(rig.report('A', nothing()), d(14, Nothing));
    assert_eq!(rig.host(), None);
}

/// The row's "P's lease flag changes" is the new host's own report from the car: its lease
/// becomes fresh, which is a word to every line.
#[test]
fn the_loser_is_told_in_every_word() {
    let mut rig = Rig::hosted("AB", 'A');
    rig.write('A');
    let before = rig.words_to('A').len();
    assert_eq!(rig.report('B', sounding(1).span(s(20), s(20))), d(12, Hosts));
    // A word is made for A at once, though A reported nothing.
    assert_eq!(rig.words_to('A').len(), before + 1);
    assert_eq!(rig.word('A').retired, Some(act('A', 1)));
    assert_eq!(rig.report('B', sounding(1).car()), d(6, Hosts));
    assert!(rig.word('A').car);
    assert_eq!(rig.words_to('A').len(), before + 2);
    assert_eq!(rig.word('A').retired, Some(act('A', 1)));
}

#[test]
fn the_mark_survives_a_later_report_that_names_no_press() {
    let mut rig = Rig::hosted("AB", 'A');
    rig.write('A');
    rig.set_seq('A', 8);
    assert_eq!(rig.report('B', sounding(1).span(s(20), s(20))), d(12, Hosts));
    // A's report 9 arrives before the word made for A was written.
    assert_eq!(rig.report('A', nothing()), d(14, Nothing));
    let slot = rig.write('A').unwrap();
    assert_eq!(slot.seen, 9);
    assert_eq!(slot.retired, Some(act('A', 1)));
    assert!(rig.write('A').is_none(), "one slot");
}

#[test]
fn a_taker_that_goes_quiet_stays_the_host() {
    let mut rig = Rig::hosted("AB", 'A');
    let r = rig.rev();
    let id = rig.move_id(r, 'A', 'B', 1);
    assert_eq!(rig.report('B', pending(1).moving(id).span(s(11), s(11))), d(4, Waits));
    assert_eq!(rig.report('B', sounding(1).moving(id)), d(4, Hosts));
    assert_eq!(rig.rev(), r + 1);
    assert_eq!(rig.mark('A'), Some(act('A', 1)));
    assert_eq!(rig.report('B', quiet(1)), d(6, Hosts));
    assert!(!rig.seat().sounding);
    assert_eq!(rig.report('A', sounding(1)), d(2, Retired));
    assert_eq!(rig.host(), Some(('B', 1)));
}

#[test]
fn the_fifteen_minutes_are_counted_once_from_the_first_quiet() {
    let mut rig = Rig::hosted("A", 'A');
    let t = s(100);
    rig.at(t);
    assert_eq!(rig.report('A', quiet(1)), d(6, Hosts));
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

#[test]
fn sound_from_late_remote_work_is_not_a_fresh_press() {
    let mut rig = Rig::hosted("AB", 'A');
    assert_eq!(rig.report('A', quiet(1)), d(6, Hosts));
    assert_eq!(rig.report('B', sent(1).span(s(20), s(20))), d(3, Nothing));
    let offer = rig.offer_for('A', 1);
    assert_eq!(rig.report('B', pending(2).offer(offer).span(s(25), s(25))), d(13, Waits));
    assert_eq!(rig.report('B', sounding(2).offer(offer)), d(11, Hosts));
    assert_eq!(rig.mark('A'), Some(act('A', 1)));
    assert_eq!(rig.report('A', sounding(1).by(remote('B', 1))), d(2, Retired));
    assert_eq!(rig.host(), Some(('B', 2)));
}

#[test]
fn a_tap_during_the_hold_takes_the_seat_without_comparison() {
    let mut rig = Rig::new("AB");
    assert_eq!(rig.report('A', sounding(1).span(s(100), s(101))), d(10, Hosts));
    rig.close('A', Cause::Transport, 0);
    assert_eq!(rig.seat().away_until, Some(s(111)));
    assert_eq!(rig.report('B', sounding(1).span(100_500, s(102))), d(10, Hosts));
    assert_eq!(rig.mark('A'), Some(act('A', 1)));
    rig.at(s(105));
    rig.open('A');
    assert_eq!(rig.words_to('A').first().unwrap().retired, Some(act('A', 1)), "its first word carries the mark");
    assert_eq!(rig.report('A', sounding(1)), d(2, Retired));
    assert_eq!(rig.host(), Some(('B', 1)));
}

#[test]
fn a_start_from_the_list_makes_a_host() {
    let mut rig = Rig::new("AB");
    let r = rig.rev();
    assert_eq!(rig.report('A', sent(1).span(s(50), s(50))), d(3, Nothing));
    let picked = rig.picked(r, 'A', 1);
    assert_eq!(rig.report('B', pending(1).picked(picked).span(s(51), s(51))), d(5, Waits));
    assert_eq!(rig.report('B', sounding(1).picked(picked)), d(5, Hosts));
    assert_eq!(rig.host(), Some(('B', 1)));
    assert_eq!(rig.seat().order, span(s(50), s(50)));
}

#[test]
fn a_move_overtaken_by_a_third_device_is_refused_and_not_ordered() {
    let mut rig = Rig::hosted("ABC", 'A');
    let r = rig.rev();
    let id = rig.move_id(r, 'A', 'B', 1);
    assert_eq!(rig.report('B', pending(1).moving(id)), d(4, Waits));
    assert_eq!(rig.report('C', sounding(1).span(s(20), s(20))), d(12, Hosts));
    assert_eq!(rig.rev(), r + 1);
    assert_eq!(rig.mark('B'), Some(act('B', 1)), "b1 is judged again and retired");
    assert_eq!(rig.report('B', sounding(1).span(s(30), s(30)).moving(id)), d(2, Retired));
    assert_eq!(rig.host(), Some(('C', 1)));
}

#[test]
fn a_delayed_snapshot_after_a_restart_does_not_displace() {
    assert_eq!(estimate(Some(4_200), 0, 7_200, Some(1_200)), span(-3_000, 3_000));
    let mut rig = Rig::in_epoch(epoch(2), "AB");
    assert_eq!(rig.report('B', sounding(1).span(900, 1_100)), d(10, Hosts));
    rig.at(7_200);
    assert_eq!(rig.report('A', sounding(1).raw(Some(4_200), 0, Some(6_000))), d(12, Retired));
    assert_eq!(rig.host(), Some(('B', 1)));
}

#[test]
fn an_old_mark_does_not_retire_a_newer_press() {
    let mut rig = Rig::new("AB");
    assert_eq!(rig.report('A', sounding(1).span(s(4), s(6))), d(10, Hosts));
    assert_eq!(rig.report('B', sounding(1).span(s(3), s(3))), d(12, Retired));
    assert_eq!(rig.mark('B'), Some(act('B', 1)));
    assert_eq!(rig.report('B', pending(2).span(s(5), s(5))), d(13, Waits));
    assert_eq!(rig.word('B').retired, Some(act('B', 1)));
    assert_eq!(rig.kept().waiting(dev('B')), Some(act('B', 2)));
}

#[test]
fn a_pending_press_is_retired_only_on_proof() {
    let mut rig = Rig::hosted("ABC", 'A');
    rig.at(s(11));
    assert_eq!(rig.report('B', pending(1).span(s(9), s(11))), d(13, Waits));
    assert_eq!(rig.report('C', pending(1).span(s(5), s(6))), d(13, Retired));
    assert_eq!(rig.host(), Some(('A', 1)));
}

#[test]
fn an_unknown_age_host_gives_way_to_a_known_start() {
    let mut rig = Rig::new("AB");
    assert_eq!(rig.report('A', sounding(1)), d(10, Hosts));
    assert_eq!(rig.seat().order, None);
    assert_eq!(rig.report('B', sounding(1).span(s(50), s(50))), d(12, Hosts));
    assert_eq!(rig.mark('A'), Some(act('A', 1)));
}

#[test]
fn an_unknown_age_start_does_not_displace_a_known_host() {
    let mut rig = Rig::hosted("AB", 'A');
    assert_eq!(rig.report('B', sounding(1)), d(12, Retired));
    assert_eq!(rig.host(), Some(('A', 1)));
}

#[test]
fn a_car_press_with_no_age_still_takes_the_seat() {
    let mut rig = Rig::hosted("AP", 'A');
    assert_eq!(rig.report('P', sounding(1).car()), d(8, Hosts));
    assert_eq!(rig.mark('A'), Some(act('A', 1)));
}

#[test]
fn a_retired_start_does_not_take_an_empty_seat() {
    let mut rig = Rig::hosted("AB", 'A');
    assert_eq!(rig.report('B', sounding(1).span(s(20), s(20))), d(12, Hosts));
    assert_eq!(rig.mark('A'), Some(act('A', 1)));
    assert_eq!(rig.report('B', nothing().leaving()), d(1, Nobody));
    assert_eq!(rig.host(), None);
    assert_eq!(rig.report('A', sounding(1)), d(2, Retired));
    assert_eq!(rig.host(), None);
}

#[test]
fn an_estimate_is_made_once() {
    let mut rig = Rig::new("A");
    assert_eq!(rig.report('A', pending(1).span(s(10), 10_100)), d(13, Waits));
    assert_eq!(rig.kept().estimate_of(dev('A'), act('A', 1)), Some(span(s(10), 10_100)));
    rig.at(s(12));
    assert_eq!(rig.report('A', sounding(1).span(s(12), s(12))), d(10, Hosts));
    assert_eq!(rig.seat().order, span(s(10), 10_100));
}

#[test]
fn the_away_host_returns_quiet_and_keeps_its_first_quiet_time() {
    let mut rig = Rig::hosted("A", 'A');
    let t = s(100);
    rig.at(t);
    assert_eq!(rig.report('A', quiet(1)), d(6, Hosts));
    rig.at(t + s(60));
    rig.close('A', Cause::Transport, s(1));
    assert!(rig.seat().away_until.is_some());
    rig.at(t + s(62));
    rig.open('A');
    assert_eq!(rig.report('A', quiet(1)), d(6, Hosts));
    assert_eq!(rig.seat().away_until, None);
    assert_eq!(rig.seat().quiet_since, Some(t));
    rig.at(t + 15 * MINUTE);
    assert_eq!(rig.host(), None);
}

#[test]
fn a_lapsed_lease_lets_an_ordinary_start_win() {
    let mut rig = Rig::car_host("PB", 'P');
    rig.at(s(100));
    assert_eq!(rig.report('P', sounding(1).car()), d(6, Hosts));
    rig.at(s(112) - 1);
    assert!(rig.word('B').car);
    rig.at(s(112));
    assert_eq!(rig.seat().lease_until, None, "the lease lapsed at 112");
    assert!(!rig.word('B').car, "a word says so");
    rig.at(s(113));
    assert_eq!(rig.report('B', pending(1).span(s(113), s(113))), d(13, Waits));
    assert_eq!(rig.report('B', sounding(1)), d(12, Hosts));
    assert_eq!(rig.mark('P'), Some(act('P', 1)));
}

#[test]
fn a_fresh_lease_refuses_an_ordinary_start() {
    let mut rig = Rig::car_host("PB", 'P');
    rig.at(s(100));
    rig.report('P', sounding(1).car());
    rig.at(s(105));
    assert_eq!(rig.report('B', pending(1).span(s(105), s(105))), d(9, Retired));
    rig.at(s(106));
    assert_eq!(rig.report('B', sounding(1)), d(2, Retired));
    assert_eq!(rig.host(), Some(('P', 1)));
}

/// Also 4.12's test of the same name.
#[test]
fn each_close_cause_gets_its_outcome() {
    let away = [Cause::DeviceClosed, Cause::Transport, Cause::Replaced];
    let nobody = [Cause::Silence, Cause::Unreadable, Cause::TooMany, Cause::Unwritable, Cause::Ended];
    let case = |cause: Cause, heard_ago: Time| {
        let mut rig = Rig::car_host("PB", 'P');
        rig.at(s(20));
        assert!(rig.seat().lease_until.is_some());
        let r = rig.rev();
        rig.close('P', cause, heard_ago);
        assert_eq!(rig.rev(), r + 1, "{cause:?}");
        rig
    };
    for cause in away {
        for heard_ago in [0, s(1), s(45)] {
            let mut rig = case(cause, heard_ago);
            let seat = rig.seat();
            assert_eq!((seat.away_until, seat.lease_until), (Some(s(30)), None), "{cause:?}");
            assert!(rig.word('B').away && !rig.word('B').car);
            rig.at(s(30));
            assert_eq!(rig.host(), None, "{cause:?}: after ten seconds nobody");
        }
        let rig = case(cause, s(45) + 1);
        assert_eq!(rig.host(), None, "{cause:?} not heard from for over 45 s");
    }
    for cause in nobody {
        let rig = case(cause, 0);
        assert_eq!(rig.host(), None, "{cause:?}");
        assert_eq!(rig.word('B').device, None);
    }
}

#[test]
fn sound_admitted_under_a_lost_hostship_is_retired() {
    let mut rig = Rig::hosted("ABC", 'A');
    assert_eq!(rig.report('B', sounding(1).span(s(20), s(20))), d(12, Hosts));
    assert_eq!(rig.report('B', nothing().leaving()), d(1, Nobody));
    assert_eq!(rig.report('A', sounding(2).span(s(30), s(30))), d(10, Hosts));
    assert_eq!(rig.host(), Some(('A', 2)));
    let r = rig.rev();
    assert_eq!(rig.report('A', sounding(1).by(remote('C', 1))), d(2, Retired));
    assert_eq!(rig.host(), Some(('A', 2)));
    assert_eq!(rig.rev(), r, "the seat is unchanged");
}

#[test]
fn a_commit_is_refused_after_the_giver_started_again() {
    let mut rig = Rig::hosted("AB", 'A');
    let r = rig.rev();
    let id = rig.move_id(r, 'A', 'B', 1);
    assert_eq!(rig.report('B', pending(1).moving(id)), d(4, Waits));
    assert_eq!(rig.report('A', pending(2).span(s(30), s(30))), d(7, Hosts));
    assert_eq!(rig.host(), Some(('A', 2)));
    assert_eq!(rig.rev(), r + 1);
    assert_eq!(rig.mark('B'), Some(act('B', 1)), "b1 judged again and retired");
    assert_eq!(rig.report('B', sounding(1).moving(id)), d(2, Retired));
    assert_eq!(rig.host(), Some(('A', 2)));
}

#[test]
fn a_paused_commit_is_refused_the_same_way() {
    let mut rig = Rig::hosted("AB", 'A');
    let r = rig.rev();
    let id = rig.move_id(r, 'A', 'B', 1);
    assert_eq!(rig.report('B', pending(1).moving(id)), d(4, Waits));
    assert_eq!(rig.report('A', pending(2).span(s(30), s(30))), d(7, Hosts));
    assert_eq!(rig.mark('B'), Some(act('B', 1)));
    assert_eq!(rig.report('B', quiet(1).moving(id)), d(2, Retired));
    assert_eq!(rig.host(), Some(('A', 2)));
    // Nothing goes quiet: a2 is untouched.
    assert_eq!(rig.mark('A'), Some(act('A', 1)));
}

/// Also 4.12's test of the same name.
#[test]
fn a_paused_commit_makes_a_quiet_host_from_now() {
    let mut rig = Rig::hosted("AB", 'A');
    let t = s(100);
    rig.at(t);
    assert_eq!(rig.report('A', quiet(1)), d(6, Hosts));
    let r = rig.rev();
    let id = rig.move_id(r, 'A', 'B', 1);
    assert_eq!(rig.report('B', pending(1).moving(id).span(t, t)), d(4, Waits));
    rig.at(t + s(60));
    assert_eq!(rig.report('B', quiet(1).moving(id)), d(4, Hosts));
    let seat = rig.seat();
    assert_eq!((seat.device, seat.sounding, seat.quiet_since), (dev('B'), false, Some(t + s(60))));
    assert_eq!(seat.order, span(t, t), "its press time is the take press");
    assert_eq!(rig.rev(), r + 1);
    assert_eq!(rig.mark('A'), Some(act('A', 1)));
    assert_eq!(rig.word('A').retired, Some(act('A', 1)));
    rig.at(t + s(60) + 15 * MINUTE);
    assert_eq!(rig.host(), None);
}

#[test]
fn a_buffering_car_press_is_not_retired_and_takes_the_seat() {
    let mut rig = Rig::new("PB");
    assert_eq!(rig.report('P', pending(1).span(s(10), s(10))), d(13, Waits));
    assert_eq!(rig.report('P', pending(1).car()), d(13, Waits));
    assert_eq!(rig.report('B', sounding(1).span(s(20), s(20))), d(10, Hosts));
    assert_eq!(rig.kept().waiting(dev('P')), Some(act('P', 1)), "judged again and still waits");
    assert_eq!(rig.mark('P'), None);
    assert_eq!(rig.report('P', sounding(1).car()), d(8, Hosts));
    assert_eq!(rig.mark('B'), Some(act('B', 1)));
}

#[test]
fn a_retired_activation_stays_retired_after_forty_others() {
    let mut rig = Rig::hosted("ABCP", 'A');
    rig.close('A', Cause::Transport, s(1));
    assert_eq!(rig.report('P', sounding(1).car()), d(8, Hosts));
    assert_eq!(rig.mark('A'), Some(act('A', 1)));
    for i in 1..=40u64 {
        let (c, n) = if i % 2 == 1 { ('B', i.div_ceil(2)) } else { ('C', i / 2) };
        let now = rig.now;
        assert_eq!(rig.report(c, pending(n).span(now, now)), d(9, Retired), "press {i}");
    }
    assert!(rig.kept().estimates() <= ESTIMATES);
    assert_eq!(rig.report('P', sounding(1)), d(6, Hosts));
    assert_eq!(rig.seat().lease_until, None);
    rig.open('A');
    assert_eq!(rig.kept().estimate_of(dev('A'), act('A', 1)), None, "a1's estimate is not in the cache");
    let now = rig.now;
    assert_eq!(rig.report('A', sounding(1).span(now, now)), d(2, Retired));
    assert_eq!(rig.host(), Some(('P', 1)));
}

#[test]
fn a_lease_ends_when_its_line_closes() {
    let mut rig = Rig::car_host("PB", 'P');
    rig.at(s(100));
    rig.report('P', sounding(1).car());
    rig.at(s(101));
    rig.close('P', Cause::Transport, s(1));
    assert!(rig.seat().away_until.is_some());
    assert_eq!(rig.seat().lease_until, None);
    rig.at(s(103));
    assert_eq!(rig.report('B', sounding(1).span(s(103), s(103))), d(10, Hosts));
}

#[test]
fn the_offer_wins_with_an_unknown_time_against_its_own_seat() {
    let mut rig = Rig::car_host("PB", 'P');
    rig.at(s(30));
    assert_eq!(rig.seat().lease_until, None);
    let offer = rig.offer_for('P', 1);
    assert_eq!(rig.report('B', sounding(1).offer(offer)), d(11, Hosts));
    assert_eq!(rig.mark('P'), Some(act('P', 1)));
}

#[test]
fn the_offer_cannot_displace_a_different_host() {
    let mut rig = Rig::hosted("ABC", 'A');
    let offer = rig.offer_for('A', 1);
    assert_eq!(rig.report('B', pending(1).offer(offer).span(s(15), s(15))), d(13, Waits));
    assert_eq!(rig.report('C', sounding(1).span(s(20), s(20))), d(12, Hosts));
    assert_eq!(rig.kept().waiting(dev('B')), Some(act('B', 1)));
    assert_eq!(rig.report('B', sounding(1).offer(offer)), d(11, Retired));
    assert_eq!(rig.host(), Some(('C', 1)));
}

#[test]
fn the_offer_loses_to_a_renewed_lease() {
    let mut rig = Rig::car_host("PB", 'P');
    rig.at(s(30));
    let offer = rig.offer_for('P', 1);
    assert_eq!(rig.report('B', pending(1).offer(offer)), d(13, Waits));
    assert_eq!(rig.report('P', sounding(1).car()), d(6, Hosts));
    assert!(rig.seat().lease_until.is_some(), "the lease is fresh again");
    assert_eq!(rig.report('B', sounding(1).offer(offer)), d(9, Retired));
    assert_eq!(rig.host(), Some(('P', 1)));
}

#[test]
fn a_second_car_start_takes_the_seat_from_a_fresh_lease() {
    let mut rig = Rig::car_host("PQ", 'P');
    assert_eq!(rig.report('Q', pending(1).car()), d(9, Waits));
    assert_eq!(rig.report('Q', sounding(1).car()), d(8, Hosts));
    assert_eq!(rig.mark('P'), Some(act('P', 1)));
    assert_eq!(rig.report('P', sounding(1).car()), d(2, Retired));
    assert_eq!(rig.host(), Some(('Q', 1)));
}

#[test]
fn a_follower_play_orders_the_seat() {
    let mut rig = Rig::new("ABC");
    assert_eq!(rig.report('A', sounding(1).span(0, 0)), d(10, Hosts));
    assert_eq!(rig.report('A', quiet(1)), d(6, Hosts));
    assert_eq!(rig.report('C', sent(1).span(s(100), s(100))), d(3, Nothing));
    let r = rig.rev();
    assert_eq!(rig.report('A', sounding(1).by(remote('C', 1))), d(6, Hosts));
    assert_eq!(rig.rev(), r + 1);
    assert_eq!(rig.seat().order, span(s(100), s(100)));
    assert_eq!(rig.report('B', sounding(1).span(s(50), s(50))), d(12, Retired));
    assert_eq!(rig.host(), Some(('A', 1)));
}

#[test]
fn a_follower_press_reported_late_still_orders_the_seat() {
    let mut rig = Rig::new("AC");
    assert_eq!(rig.report('A', sounding(1).span(0, 0)), d(10, Hosts));
    let r = rig.rev();
    assert_eq!(rig.report('A', sounding(1).by(remote('C', 1))), d(6, Hosts));
    assert_eq!(rig.rev(), r + 1);
    assert_eq!(rig.seat().order, span(0, 0), "the order is unchanged");
    assert_eq!(rig.report('C', sent(1).span(s(100), s(100))), d(3, Nothing));
    assert_eq!(rig.seat().order, span(s(100), s(100)));
}

#[test]
fn a_take_is_not_retired_by_a_car_lease() {
    let mut rig = Rig::car_host("PB", 'P');
    let r = rig.rev();
    let id = rig.move_id(r, 'P', 'B', 1);
    assert_eq!(rig.report('B', pending(1).moving(id)), d(4, Waits));
    assert_eq!(rig.report('B', sounding(1).moving(id)), d(4, Hosts));
    assert_eq!(rig.mark('P'), Some(act('P', 1)));
}

#[test]
fn a_commit_from_before_a_restart_is_refused() {
    let mut rig = Rig::hosted("AB", 'A');
    let r = rig.rev();
    let id = rig.move_id(r, 'A', 'B', 1);
    assert_eq!(rig.report('B', pending(1).moving(id)), d(4, Waits));
    rig.restart(epoch(2));
    assert_eq!(rig.report('A', sounding(1).span(s(10), s(10))), d(10, Hosts));
    assert_eq!(rig.report('B', sounding(1).moving(id)), d(4, Retired));
    assert_eq!(rig.host(), Some(('A', 1)));
    assert_eq!(rig.kept().epoch(), epoch(2));
}

#[test]
fn a_commit_against_a_replaced_line_is_refused() {
    let mut rig = Rig::hosted("AB", 'A');
    let r = rig.rev();
    let id = rig.move_id(r, 'A', 'B', 1);
    assert_eq!(rig.report('B', pending(1).moving(id)), d(4, Waits));
    rig.close('A', Cause::Replaced, s(1));
    rig.open('A');
    assert_eq!(rig.rev(), r + 1, "rev r+1 at the close");
    assert_eq!(rig.mark('B'), Some(act('B', 1)), "b1 judged again and retired");
    assert_eq!(rig.report('A', sounding(1)), d(6, Hosts));
    assert_eq!(rig.host(), Some(('A', 1)));
    assert_eq!(rig.report('B', sounding(1).moving(id)), d(2, Retired));
}

#[test]
fn a_paused_commit_is_refused_after_a_follower_resumed_the_giver() {
    let mut rig = Rig::hosted("ABC", 'A');
    assert_eq!(rig.report('A', quiet(1)), d(6, Hosts));
    let r = rig.rev();
    let id = rig.move_id(r, 'A', 'B', 1);
    assert_eq!(rig.report('B', pending(1).moving(id)), d(4, Waits));
    assert_eq!(rig.report('C', sent(1).span(s(20), s(20))), d(3, Nothing));
    assert_eq!(rig.report('A', sounding(1).by(remote('C', 1))), d(6, Hosts));
    assert_eq!(rig.rev(), r + 1);
    assert_eq!(rig.mark('B'), Some(act('B', 1)));
    assert_eq!(rig.report('B', quiet(1).moving(id)), d(2, Retired));
    assert_eq!(rig.host(), Some(('A', 1)));
    assert!(rig.seat().sounding, "A plays on");
}

#[test]
fn a_move_report_from_the_host_is_judged_as_a_move() {
    let mut rig = Rig::hosted("AD", 'D');
    let r = rig.rev();
    let id = MoveId {
        epoch: rig.kept().epoch(), rev: r - 1, source: dev('A'), source_act: act('A', 1), source_line: rig.place('A'),
        to: dev('D'), taker: act('D', 2),
    };
    assert_eq!(rig.report('D', sounding(2).moving(id)), d(4, Retired));
    assert_eq!(rig.host(), Some(('D', 1)));
}

#[test]
fn the_seat_revision_does_not_rise_with_a_line_s_own_words() {
    let mut rig = Rig::new("AB");
    let r = rig.rev();
    let before = rig.words.len();
    assert_eq!(rig.report('A', nothing()), d(14, Nothing));
    assert_eq!(rig.report('B', nothing()), d(14, Nothing));
    assert_eq!(rig.report('A', sent(1).span(s(5), s(5))), d(3, Nothing));
    let words = &rig.words[before..];
    assert!(words.len() >= 3, "each report is answered with a word");
    assert!(words.iter().all(|(_, word)| word.rev == r));
    assert_eq!(rig.rev(), r);
}

#[test]
fn a_stale_start_from_the_list_is_refused_as_such() {
    let mut rig = Rig::new("ABC");
    let r = rig.rev();
    assert_eq!(rig.report('A', sent(1).span(s(10), s(10))), d(3, Nothing));
    assert_eq!(rig.report('C', sounding(1).span(s(20), s(20))), d(10, Hosts));
    assert_eq!(rig.rev(), r + 1);
    let picked = rig.picked(r, 'A', 1);
    assert_eq!(rig.report('B', sounding(1).span(s(30), s(30)).picked(picked)), d(5, Retired));
    assert_eq!(rig.host(), Some(('C', 1)));
}

#[test]
fn a_start_from_the_list_is_ordered_by_the_press_at_the_list() {
    let mut rig = Rig::new("ABC");
    let r = rig.rev();
    assert_eq!(rig.report('A', sent(1).span(s(10), s(10))), d(3, Nothing));
    let picked = rig.picked(r, 'A', 1);
    assert_eq!(rig.report('B', pending(1).picked(picked)), d(5, Waits));
    rig.at(s(13));
    assert_eq!(rig.report('B', sounding(1).picked(picked).span(s(13), s(13))), d(5, Hosts));
    assert_eq!(rig.seat().order, span(s(10), s(10)), "not by 13");
    assert_eq!(rig.report('C', sounding(1).span(s(11), s(11))), d(12, Hosts));
}

// ---------------------------------------------------------------------------------------
// 4.12: one test for each line of the order, and one for each pair of lines that could
// both apply, showing that the earlier line decides.
// ---------------------------------------------------------------------------------------

macro_rules! case {
    ($name:ident, $setup:expr, $who:literal, $report:expr, $expected:expr) => {
        #[test]
        fn $name() {
            let mut rig: Rig = $setup;
            let report = ($report)(&rig);
            assert_eq!(rig.report($who, report), $expected);
        }
    };
}

/// The host's line closed and a new one opened: the seat is away until the host reports.
fn away_host(devices: &str, host: char) -> Rig {
    let mut rig = Rig::hosted(devices, host);
    rig.close(host, Cause::Transport, s(1));
    rig.open(host);
    assert!(rig.seat().away_until.is_some());
    rig
}

fn retired_b(devices: &str) -> Rig {
    let mut rig = Rig::hosted(devices, 'A');
    assert_eq!(rig.report('B', sounding(1).span(s(1), s(1))), d(12, Retired));
    rig
}

fn lapsed_car_host(devices: &str) -> Rig {
    let mut rig = Rig::car_host(devices, 'P');
    rig.at(s(30));
    rig
}

fn host_a_mark_covers_its_act() -> Rig {
    // Row 43's ground: D's own move press is retired, and the mark covers D's activation.
    let mut rig = Rig::hosted("AB", 'A');
    let id = MoveId {
        epoch: rig.kept().epoch(), rev: 0, source: dev('B'), source_act: act('B', 9), source_line: rig.place('B'),
        to: dev('A'), taker: act('A', 2),
    };
    assert_eq!(rig.report('A', sounding(2).moving(id)), d(4, Retired));
    rig
}

// Each line on its own.
case!(line_1_from_the_host_makes_nobody, Rig::hosted("AB", 'A'), 'A', |_: &Rig| nothing().leaving(), d(1, Nobody));
case!(line_1_from_anyone_else_changes_nothing, Rig::hosted("AB", 'A'), 'B', |_: &Rig| nothing().release(), d(1, Nothing));
case!(line_2_a_retired_press_changes_nothing, retired_b("AB"), 'B', |_: &Rig| sounding(1).span(s(20), s(20)), d(2, Retired));
case!(line_2_a_press_below_a_newer_one_is_retired, {
    let mut rig = Rig::hosted("AB", 'A');
    rig.report('B', pending(3).span(s(5), s(20)));
    rig
}, 'B', |_: &Rig| sounding(2).span(s(20), s(20)), d(2, Retired));
case!(line_2_a_press_from_an_earlier_run_is_retired, {
    let mut rig = Rig::hosted("AB", 'A');
    rig.report('B', pending(1).in_run(RunId::from_bytes([7; 16])).span(s(5), s(20)));
    rig.close('B', Cause::Transport, 0);
    rig.open('B');
    assert_eq!(rig.report('B', pending(1).span(s(5), s(20))), d(13, Waits), "a new run on a newer line");
    rig
}, 'B', |_: &Rig| sounding(1).in_run(RunId::from_bytes([7; 16])), d(2, Retired));
case!(line_3_a_sent_press_is_noted, Rig::hosted("AB", 'A'), 'B', |_: &Rig| sent(1).span(s(20), s(20)), d(3, Nothing));
case!(line_4_a_valid_move_waits, Rig::hosted("AB", 'A'), 'B', |rig: &Rig| pending(1).moving(rig.move_id(rig.rev(), 'A', 'B', 1)), d(4, Waits));
case!(line_5_a_valid_list_start_waits, Rig::new("AB"), 'B', |rig: &Rig| pending(1).picked(rig.picked(rig.rev(), 'A', 1)), d(5, Waits));
case!(line_6_the_host_s_own_activation, Rig::hosted("AB", 'A'), 'A', |_: &Rig| quiet(1), d(6, Hosts));
case!(line_7_a_newer_activation_of_the_host, Rig::hosted("AB", 'A'), 'A', |_: &Rig| pending(2).span(s(5), s(20)), d(7, Hosts));
case!(line_8_a_sounding_car_press, Rig::hosted("AP", 'A'), 'P', |_: &Rig| sounding(1).car(), d(8, Hosts));
case!(line_9_a_fresh_lease_retires_an_ordinary_press, Rig::car_host("PB", 'P'), 'B', |_: &Rig| sounding(1).span(s(20), s(20)), d(9, Retired));
case!(line_10_a_sounding_press_takes_an_empty_seat, Rig::new("AB"), 'A', |_: &Rig| sounding(1), d(10, Hosts));
case!(line_11_a_press_from_the_offer_takes_its_seat, Rig::hosted("AB", 'A'), 'B', |rig: &Rig| sounding(1).offer(rig.offer_for('A', 1)), d(11, Hosts));
case!(line_12_a_later_sounding_press_takes_the_seat, Rig::hosted("AB", 'A'), 'B', |_: &Rig| sounding(1).span(s(20), s(20)), d(12, Hosts));
case!(line_13_a_pending_press_waits, Rig::hosted("AB", 'A'), 'B', |_: &Rig| pending(1).span(s(20), s(20)), d(13, Waits));
case!(line_14_a_quiet_report_changes_nothing, Rig::hosted("AB", 'A'), 'B', |_: &Rig| quiet(1).span(s(20), s(20)), d(14, Nothing));

// Pairs: both lines apply; the earlier decides.
case!(pair_1_2_leaving_with_a_retired_press, host_a_mark_covers_its_act(), 'A', |_: &Rig| sounding(1).leaving(), d(1, Nobody));
case!(pair_1_6_the_host_leaving_with_its_activation, Rig::hosted("AB", 'A'), 'A', |_: &Rig| quiet(1).leaving(), d(1, Nobody));
case!(pair_1_7_the_host_giving_up_with_a_newer_press, Rig::hosted("AB", 'A'), 'A', |_: &Rig| pending(2).release(), d(1, Nobody));
case!(pair_1_8_a_car_press_giving_up, Rig::hosted("AP", 'A'), 'P', |_: &Rig| sounding(1).car().release(), d(1, Nothing));
case!(pair_1_10_leaving_with_an_empty_seat, Rig::new("AB"), 'A', |_: &Rig| sounding(1).leaving(), d(1, Nothing));
case!(pair_1_12_leaving_with_a_later_press, Rig::hosted("AB", 'A'), 'B', |_: &Rig| sounding(1).span(s(20), s(20)).leaving(), d(1, Nothing));
case!(pair_1_13_leaving_with_a_pending_press, Rig::hosted("AB", 'A'), 'B', |_: &Rig| pending(1).span(s(1), s(1)).leaving(), d(1, Nothing));
case!(pair_2_3_a_retired_sent_press, retired_b("AB"), 'B', |_: &Rig| sent(1).span(s(20), s(20)), d(2, Retired));
case!(pair_2_4_a_retired_press_with_a_valid_move, retired_b("AB"), 'B', |rig: &Rig| sounding(1).moving(rig.move_id(rig.rev(), 'A', 'B', 1)), d(2, Retired));
case!(pair_2_5_a_retired_press_with_a_valid_list_start, {
    let mut rig = retired_b("AB");
    rig.report('A', nothing().leaving());
    rig
}, 'B', |rig: &Rig| sounding(1).picked(rig.picked(rig.rev(), 'A', 1)), d(2, Retired));
case!(pair_2_6_the_host_s_activation_under_its_own_mark, host_a_mark_covers_its_act(), 'A', |_: &Rig| sounding(1), d(2, Retired));
case!(pair_2_8_a_retired_car_press, retired_b("AB"), 'B', |_: &Rig| sounding(1).car(), d(2, Retired));
case!(pair_2_10_a_retired_press_and_an_empty_seat, {
    let mut rig = retired_b("AB");
    rig.report('A', nothing().leaving());
    rig
}, 'B', |_: &Rig| sounding(1), d(2, Retired));
case!(pair_2_11_a_retired_press_from_the_offer, retired_b("AB"), 'B', |rig: &Rig| sounding(1).offer(rig.offer_for('A', 1)), d(2, Retired));
case!(pair_2_12_a_retired_later_press, retired_b("AB"), 'B', |_: &Rig| sounding(1).span(s(20), s(20)), d(2, Retired));
case!(pair_2_13_a_retired_pending_press, retired_b("AB"), 'B', |_: &Rig| pending(1).span(s(20), s(20)), d(2, Retired));
case!(pair_3_7_the_host_s_newer_press_sent, Rig::hosted("AB", 'A'), 'A', |_: &Rig| sent(2).span(s(20), s(20)), d(3, Nothing));
case!(pair_3_9_a_sent_press_under_a_fresh_lease, Rig::car_host("PB", 'P'), 'B', |_: &Rig| sent(1).span(s(20), s(20)), d(3, Nothing));
case!(pair_4_6_a_move_naming_the_host_s_activation, Rig::hosted("AB", 'A'), 'A', |rig: &Rig| sounding(1).moving(rig.move_id(rig.rev(), 'B', 'A', 1)), d(4, Retired));
case!(pair_4_7_a_move_from_the_host, Rig::hosted("AB", 'A'), 'A', |rig: &Rig| sounding(2).moving(rig.move_id(rig.rev() + 1, 'A', 'A', 2)), d(4, Retired));
case!(pair_4_8_an_invalid_move_in_the_car, Rig::hosted("AP", 'A'), 'P', |rig: &Rig| sounding(1).car().moving(rig.move_id(rig.rev() + 1, 'A', 'P', 1)), d(4, Retired));
case!(pair_4_9_a_valid_move_under_a_fresh_lease, Rig::car_host("PB", 'P'), 'B', |rig: &Rig| pending(1).moving(rig.move_id(rig.rev(), 'P', 'B', 1)), d(4, Waits));
case!(pair_4_10_an_invalid_move_and_an_away_seat, away_host("AB", 'A'), 'B', |rig: &Rig| sounding(1).moving(rig.move_id(rig.rev() - 1, 'A', 'B', 1)), d(4, Retired));
case!(pair_4_12_an_invalid_move_with_a_later_press, Rig::hosted("AB", 'A'), 'B', |rig: &Rig| sounding(1).span(s(20), s(20)).moving(rig.move_id(rig.rev() + 1, 'A', 'B', 1)), d(4, Retired));
case!(pair_4_13_an_invalid_pending_move, Rig::hosted("AB", 'A'), 'B', |rig: &Rig| pending(1).span(s(20), s(20)).moving(rig.move_id(rig.rev() + 1, 'A', 'B', 1)), d(4, Retired));
case!(pair_5_8_a_stale_list_start_in_the_car, Rig::hosted("AP", 'A'), 'P', |rig: &Rig| sounding(1).car().picked(rig.picked(rig.rev(), 'A', 1)), d(5, Retired));
case!(pair_5_9_a_stale_list_start_under_a_lease, Rig::car_host("PB", 'P'), 'B', |rig: &Rig| pending(1).picked(rig.picked(rig.rev(), 'P', 1)), d(5, Retired));
case!(pair_5_10_a_stale_list_start_and_an_away_seat, away_host("AB", 'A'), 'B', |rig: &Rig| sounding(1).picked(rig.picked(rig.rev(), 'A', 1)), d(5, Retired));
case!(pair_5_12_a_stale_list_start_with_a_later_press, Rig::hosted("AB", 'A'), 'B', |rig: &Rig| sounding(1).span(s(20), s(20)).picked(rig.picked(rig.rev(), 'A', 1)), d(5, Retired));
case!(pair_5_13_a_valid_list_start_pending, Rig::new("AB"), 'B', |rig: &Rig| pending(1).span(s(1), s(1)).picked(rig.picked(rig.rev(), 'A', 1)), d(5, Waits));
case!(pair_6_8_the_host_in_the_car, Rig::hosted("AP", 'P'), 'P', |_: &Rig| sounding(1).car(), d(6, Hosts));
case!(pair_6_9_the_lease_holder_s_own_report, Rig::car_host("PB", 'P'), 'P', |_: &Rig| sounding(1), d(6, Hosts));
case!(pair_6_10_the_away_host_s_own_report, away_host("AB", 'A'), 'A', |_: &Rig| sounding(1), d(6, Hosts));
case!(pair_6_12_the_host_s_own_sounding, Rig::hosted("AB", 'A'), 'A', |_: &Rig| sounding(1).span(s(20), s(20)), d(6, Hosts));
case!(pair_6_14_the_host_s_own_quiet, Rig::hosted("AB", 'A'), 'A', |_: &Rig| quiet(1), d(6, Hosts));
case!(pair_7_8_the_host_s_newer_car_press, Rig::hosted("AP", 'P'), 'P', |_: &Rig| sounding(2).car(), d(7, Hosts));
case!(pair_7_9_the_lease_holder_s_newer_ordinary_press, Rig::car_host("PB", 'P'), 'P', |_: &Rig| sounding(2), d(7, Hosts));
case!(pair_7_10_the_away_host_s_newer_press, away_host("AB", 'A'), 'A', |_: &Rig| sounding(2), d(7, Hosts));
case!(pair_7_12_the_host_s_newer_press_with_an_earlier_span, Rig::hosted("AB", 'A'), 'A', |_: &Rig| sounding(2).span(s(1), s(1)), d(7, Hosts));
case!(pair_7_13_the_host_s_newer_pending_press, Rig::hosted("AB", 'A'), 'A', |_: &Rig| pending(2).span(s(1), s(1)), d(7, Hosts));
case!(pair_8_9_a_car_press_against_a_fresh_lease, Rig::car_host("PQ", 'P'), 'Q', |_: &Rig| sounding(1).car(), d(8, Hosts));
case!(pair_8_10_a_car_press_and_an_away_seat, away_host("AP", 'A'), 'P', |_: &Rig| sounding(1).car(), d(8, Hosts));
case!(pair_8_11_a_car_press_from_the_offer_for_another_seat, Rig::hosted("AP", 'A'), 'P', |rig: &Rig| sounding(1).car().offer(Offer { epoch: rig.kept().epoch(), device: dev('Z'), act: act('Z', 1) }), d(8, Hosts));
case!(pair_8_12_an_earlier_car_press, Rig::hosted("AP", 'A'), 'P', |_: &Rig| sounding(1).car().span(s(1), s(1)), d(8, Hosts));
case!(pair_9_11_the_offer_against_a_fresh_lease, Rig::car_host("PB", 'P'), 'B', |rig: &Rig| sounding(1).offer(rig.offer_for('P', 1)), d(9, Retired));
case!(pair_9_12_a_later_press_against_a_fresh_lease, Rig::car_host("PB", 'P'), 'B', |_: &Rig| sounding(1).span(s(20), s(20)), d(9, Retired));
case!(pair_9_13_a_pending_press_against_a_fresh_lease, Rig::car_host("PB", 'P'), 'B', |_: &Rig| pending(1).span(s(20), s(20)), d(9, Retired));
case!(pair_9_13_a_pending_car_press_against_a_fresh_lease, Rig::car_host("PQ", 'P'), 'Q', |_: &Rig| pending(1).car().span(s(1), s(1)), d(9, Waits));
case!(pair_10_11_the_offer_for_another_seat_and_an_away_seat, away_host("ABC", 'A'), 'B', |rig: &Rig| sounding(1).offer(rig.offer_for('C', 1)), d(10, Hosts));
case!(pair_10_12_an_earlier_press_and_an_away_seat, away_host("AB", 'A'), 'B', |_: &Rig| sounding(1).span(s(1), s(1)), d(10, Hosts));
case!(pair_11_12_the_offer_for_another_seat_with_a_later_press, Rig::hosted("ABC", 'A'), 'B', |rig: &Rig| sounding(1).span(s(20), s(20)).offer(rig.offer_for('C', 1)), d(11, Retired));
case!(pair_11_12_the_offer_for_its_seat_with_an_earlier_press, Rig::hosted("AB", 'A'), 'B', |rig: &Rig| sounding(1).span(s(1), s(1)).offer(rig.offer_for('A', 1)), d(11, Hosts));
case!(line_12_a_lapsed_lease_leaves_an_ordinary_seat, lapsed_car_host("PB"), 'B', |_: &Rig| sounding(1).span(s(20), s(20)), d(12, Hosts));

// ---------------------------------------------------------------------------------------
// 4.12: the named tests that concern the judge.
// ---------------------------------------------------------------------------------------

#[test]
fn an_estimate_is_made_once_and_never_moves() {
    // At the first report that names the press, from its age, the word it names, and how
    // long the device held that word.
    assert_eq!(estimate(Some(2_000), 500, 10_000, Some(7_000)), span(5_500, 8_000));
    // A round trip it cannot see makes a point.
    assert_eq!(estimate(Some(2_000), 4_000, 10_000, Some(7_000)), span(8_000, 8_000));
    assert_eq!(estimate(None, 0, 10_000, Some(7_000)), None);
    assert_eq!(estimate(Some(MAX_AGE_MS + 1), 0, 10_000, Some(7_000)), None);
    assert_eq!(estimate(Some(MAX_AGE_MS), 0, 10_000, Some(7_000)), span(10_000 - MAX_AGE_MS as Time - 3_000, 10_000 - MAX_AGE_MS as Time));
    assert_eq!(estimate(Some(2_000), 0, 10_000, None), None, "a word the server does not remember");

    let mut rig = Rig::new("AB");
    assert_eq!(rig.report('B', sent(1).span(s(5), s(6))), d(3, Nothing));
    rig.at(s(30));
    assert_eq!(rig.report('B', sent(1).span(s(29), s(29))), d(3, Nothing));
    assert_eq!(rig.kept().estimate_of(dev('B'), act('B', 1)), Some(span(s(5), s(6))));
    assert_eq!(rig.report('A', pending(1)), d(13, Waits));
    assert_eq!(rig.kept().estimate_of(dev('A'), act('A', 1)), Some(None));
    assert_eq!(rig.report('A', sounding(1).span(s(30), s(30))), d(10, Hosts));
    assert_eq!(rig.seat().order, None, "the unknown estimate stays unknown");
}

#[test]
fn a_press_is_later_only_when_its_whole_span_is_later() {
    let a = span(10, 20);
    assert!(later(span(21, 30), a));
    assert!(!later(span(20, 30), a));
    assert!(!later(span(15, 30), a));
    assert!(!later(a, a));
    assert!(!later(span(0, 9), a));
    assert!(later(a, span(0, 9)));
}

#[test]
fn overlapping_spans_stay_with_the_host() {
    let mut rig = Rig::new("AB");
    assert_eq!(rig.report('A', sounding(1).span(s(10), s(12))), d(10, Hosts));
    assert_eq!(rig.report('B', sounding(1).span(s(11), s(13))), d(12, Retired));
    assert_eq!(rig.report('B', pending(2).span(s(12), s(14))), d(13, Waits));
    assert_eq!(rig.report('B', sounding(2)), d(12, Retired));
    assert_eq!(rig.host(), Some(('A', 1)));
}

#[test]
fn an_unknown_age_never_wins_over_a_known_one_and_never_blocks_one() {
    // An unknown one becomes the host only when nobody is.
    let mut rig = Rig::new("ABC");
    assert_eq!(rig.report('A', sounding(1)), d(10, Hosts));
    assert_eq!(rig.report('B', sounding(1)), d(12, Retired), "unknown against unknown: the host stays");
    // It never retires a pending one, and never keeps a known one out.
    assert_eq!(rig.report('C', pending(1).span(s(1), s(1))), d(13, Waits));
    assert_eq!(rig.report('C', sounding(1)), d(12, Hosts));
    // A known host is never displaced by an unknown one.
    assert_eq!(rig.report('A', sounding(2)), d(12, Retired));
    assert_eq!(rig.host(), Some(('C', 1)));
}

#[test]
fn a_retired_activation_never_returns_even_to_an_empty_seat() {
    let mut rig = Rig::hosted("AB", 'A');
    assert_eq!(rig.report('B', sounding(1).span(s(20), s(20))), d(12, Hosts));
    rig.close('B', Cause::Silence, 0);
    assert_eq!(rig.host(), None);
    for _ in 0..3 {
        assert_eq!(rig.report('A', sounding(1).span(s(30), s(30))), d(2, Retired));
    }
    rig.at(s(60) + 16 * MINUTE);
    assert_eq!(rig.report('A', sounding(1)), d(2, Retired));
    assert_eq!(rig.host(), None);
    // Only a new press makes a new activation.
    assert_eq!(rig.report('A', sounding(2)), d(10, Hosts));
}

#[test]
fn quiet_time_runs_from_the_first_quiet_report() {
    let mut rig = Rig::hosted("AB", 'A');
    rig.at(s(20));
    rig.report('A', quiet(1));
    rig.at(s(80));
    rig.report('A', quiet(1));
    assert_eq!(rig.seat().quiet_since, Some(s(20)));
    rig.report('A', sounding(1));
    assert_eq!(rig.seat().quiet_since, None);
    rig.at(s(90));
    rig.report('A', quiet(1));
    assert_eq!(rig.seat().quiet_since, Some(s(90)));
    assert_eq!(rig.kept().due(), Some(s(90) + QUIET_MS));
    rig.at(s(90) + QUIET_MS);
    assert_eq!(rig.host(), None);
}

#[test]
fn an_away_host_is_restored_as_it_reports_sounding_or_quiet_when_unreplaced() {
    for state in [SoundState::Sounding, SoundState::Quiet] {
        let mut rig = Rig::hosted("AB", 'A');
        rig.close('A', Cause::DeviceClosed, s(2));
        let r = rig.rev();
        assert!(rig.word('B').away);
        rig.at(s(19));
        rig.open('A');
        assert_eq!(rig.report('A', report(Some((1, state)))), d(6, Hosts));
        let seat = rig.seat();
        assert_eq!((seat.away_until, seat.sounding), (None, state == SoundState::Sounding));
        assert!(!rig.word('B').away, "the followers are told");
        assert_eq!(rig.rev(), r, "coming back is not a change of seat");
        rig.at(s(40));
        assert_eq!(rig.host(), Some(('A', 1)));
    }
}

#[test]
fn a_reconnect_never_restarts_the_fifteen_minutes() {
    let mut rig = Rig::hosted("A", 'A');
    rig.report('A', quiet(1));
    for minute in 1..15 {
        rig.at(s(10) + minute * MINUTE);
        rig.close('A', Cause::Transport, s(1));
        rig.open('A');
        assert_eq!(rig.report('A', quiet(1)), d(6, Hosts));
        assert_eq!(rig.seat().quiet_since, Some(s(10)));
    }
    rig.at(s(10) + 15 * MINUTE);
    assert_eq!(rig.host(), None);
}

#[test]
fn a_device_that_is_not_the_incumbent_is_never_made_the_host_by_a_quiet_report() {
    let mut rig = Rig::new("AB");
    assert_eq!(rig.report('A', quiet(1).span(s(1), s(1))), d(14, Nothing));
    assert_eq!(rig.host(), None);
    assert_eq!(rig.report('A', sounding(1)), d(10, Hosts));
    rig.close('A', Cause::Transport, 0);
    rig.at(s(30));
    rig.open('A');
    assert_eq!(rig.report('A', quiet(1)), d(14, Nothing), "its ten seconds ran out");
    assert_eq!(rig.host(), None);
    let mut rig = Rig::hosted("AB", 'A');
    assert_eq!(rig.report('B', quiet(1).span(s(20), s(20))), d(14, Nothing));
    assert_eq!(rig.host(), Some(('A', 1)));
}

#[test]
fn a_line_not_heard_from_for_45_seconds_gets_no_ten_seconds() {
    let mut rig = Rig::hosted("AB", 'A');
    rig.at(s(100));
    rig.close('A', Cause::DeviceClosed, s(46));
    assert_eq!(rig.host(), None);
    let mut rig = Rig::hosted("AB", 'A');
    rig.at(s(100));
    rig.close('A', Cause::DeviceClosed, s(45));
    assert!(rig.seat().away_until.is_some());
}

#[test]
fn a_car_lease_lapses_without_renewal_and_with_its_line() {
    let mut rig = Rig::car_host("PB", 'P');
    let r = rig.rev();
    assert_eq!(rig.seat().lease_until, Some(s(22)));
    assert!(rig.word('B').car);
    rig.at(s(15));
    rig.report('P', sounding(1).car());
    assert_eq!(rig.seat().lease_until, Some(s(27)));
    rig.at(s(27));
    assert_eq!(rig.seat().lease_until, None);
    assert!(!rig.word('B').car, "a word says so");
    assert_eq!(rig.rev(), r, "a lease lapsing is not a change of seat");
    assert_eq!(rig.host(), Some(('P', 1)), "the host stays, as an ordinary host");
    // Renewed, then the line closes: the lease ends at once.
    rig.report('P', sounding(1).car());
    assert!(rig.seat().lease_until.is_some());
    rig.close('P', Cause::Transport, 0);
    assert_eq!(rig.seat().lease_until, None);
    assert!(!rig.word('B').car);
    // Not in the car: no lease.
    let mut rig = Rig::car_host("PB", 'P');
    rig.report('P', sounding(1));
    assert_eq!(rig.seat().lease_until, None);
}

#[test]
fn a_move_is_refused_when_the_source_started_again() {
    // Started again by its own press (line 7), or by carrying out a follower's start (line 6).
    let mut rig = Rig::hosted("ABC", 'A');
    let id = rig.move_id(rig.rev(), 'A', 'B', 1);
    rig.report('B', pending(1).moving(id));
    rig.report('A', sounding(2).span(s(20), s(20)));
    assert_eq!(rig.mark('B'), Some(act('B', 1)));
    let mut rig = Rig::hosted("ABC", 'A');
    rig.report('A', quiet(1));
    let id = rig.move_id(rig.rev(), 'A', 'B', 1);
    rig.report('B', pending(1).moving(id));
    rig.report('C', sent(1).span(s(20), s(20)));
    rig.report('A', sounding(1).by(remote('C', 1)));
    assert_eq!(rig.mark('B'), Some(act('B', 1)));
}

#[test]
fn a_refused_move_is_never_an_ordinary_press() {
    // Not as a pending press under nobody (line 13 would let it wait) ...
    let mut rig = Rig::hosted("AB", 'A');
    let id = rig.move_id(rig.rev(), 'A', 'B', 1);
    rig.report('A', nothing().leaving());
    assert_eq!(rig.report('B', pending(1).moving(id)), d(4, Retired));
    // ... nor as a sounding press into an empty seat (line 10) or with a later span (line 12).
    let mut rig = Rig::hosted("AB", 'A');
    let id = rig.move_id(rig.rev(), 'A', 'B', 1);
    rig.report('A', nothing().leaving());
    assert_eq!(rig.report('B', sounding(1).span(s(20), s(20)).moving(id)), d(4, Retired));
    assert_eq!(rig.host(), None);
    let mut rig = Rig::hosted("AB", 'A');
    let id = rig.move_id(rig.rev() + 1, 'A', 'B', 1);
    assert_eq!(rig.report('B', sounding(1).span(s(20), s(20)).moving(id)), d(4, Retired));
    assert_eq!(rig.host(), Some(('A', 1)));
    // A move must name the device reporting it as its destination, and the press as its taker.
    let mut rig = Rig::hosted("ABC", 'A');
    let id = rig.move_id(rig.rev(), 'A', 'C', 1);
    assert_eq!(rig.report('B', sounding(1).moving(id)), d(4, Retired));
    let id = rig.move_id(rig.rev(), 'A', 'B', 2);
    assert_eq!(rig.report('B', sounding(3).moving(id)), d(4, Retired));
    assert_eq!(rig.host(), Some(('A', 1)));
}

#[test]
fn the_retired_mark_is_in_every_word_and_retires_only_up_to_its_number() {
    let mut rig = Rig::hosted("ABC", 'A');
    assert_eq!(rig.report('B', sounding(1).span(s(20), s(20))), d(12, Hosts));
    // Every word to A from here carries the mark, whatever it is about.
    rig.report('C', nothing());
    rig.report('B', quiet(1));
    rig.report('B', sounding(1).car());
    rig.report('A', nothing());
    let from = rig.words_to('A').iter().position(|word| word.retired.is_some()).unwrap();
    assert!(rig.words_to('A')[from..].iter().all(|word| word.retired == Some(act('A', 1))));
    // It does not retire a newer press.
    assert_eq!(rig.report('A', pending(2).span(s(30), s(30))), d(9, Retired), "under B's lease");
    assert_eq!(rig.mark('A'), Some(act('A', 2)));
    rig.report('B', sounding(1));
    assert_eq!(rig.report('A', pending(3).span(s(31), s(31))), d(13, Waits));
    assert_eq!(rig.word('A').retired, Some(act('A', 2)));
    // And it is in the first word on the device's next line.
    rig.close('A', Cause::Transport, 0);
    rig.open('A');
    assert_eq!(rig.words_to('A').first().unwrap().retired, Some(act('A', 2)));
    // A new run of the app is not covered by the old run's mark.
    let other = RunId::from_bytes([42; 16]);
    assert_eq!(rig.report('A', sounding(1).in_run(other).span(s(40), s(40))), d(12, Hosts));
    assert_eq!(rig.word('A').retired, None);
}

#[test]
fn the_seat_revision_rises_only_when_the_seat_changes() {
    let mut rig = Rig::new("ABP");
    let mut r = rig.rev();
    let mut expect = |rig: &Rig, rises: bool, why: &str| {
        if rises {
            r += 1;
        }
        assert_eq!(rig.rev(), r, "{why}");
    };
    rig.report('A', nothing());
    expect(&rig, false, "a report");
    rig.report('A', sounding(1).span(s(1), s(1)));
    expect(&rig, true, "a host");
    rig.report('A', quiet(1));
    rig.report('A', sounding(1));
    expect(&rig, false, "the host's own facts");
    rig.report('B', sounding(1));
    expect(&rig, false, "a retirement");
    rig.write('A');
    expect(&rig, false, "a word written");
    rig.report('A', pending(2).span(s(2), s(2)));
    expect(&rig, true, "the host's activation");
    rig.report('P', sounding(1).car());
    expect(&rig, true, "the host's device");
    rig.report('P', sounding(1).car());
    expect(&rig, false, "a lease renewed");
    rig.at(rig.now + LEASE_MS);
    expect(&rig, false, "a lease lapsed");
    rig.report('B', sent(2).span(s(3), s(3)));
    rig.report('P', sounding(1).by(remote('B', 2)));
    expect(&rig, true, "the press that orders the seat");
    rig.close('B', Cause::Transport, 0);
    expect(&rig, false, "a follower's line closing");
    rig.close('P', Cause::Transport, 0);
    expect(&rig, true, "the host's line closing");
    rig.open('P');
    rig.report('P', sounding(1));
    expect(&rig, false, "the host coming back");
    rig.report('P', nothing().leaving());
    expect(&rig, true, "nobody");
}

#[test]
fn a_follower_press_keeps_its_identity_to_the_final_apply_and_orders_the_seat() {
    // The judge's half (the final apply is core's link, slice C22): the press is noted under
    // the follower's own identity and orders the seat when the host's sound names it, so a
    // device that was cut off and comes back sounding wins only if its press is later.
    let mut rig = Rig::new("ABC");
    assert_eq!(rig.report('A', sounding(1).span(s(1), s(1))), d(10, Hosts));
    rig.report('A', quiet(1));
    rig.at(s(60));
    assert_eq!(rig.report('B', sent(1).span(s(50), s(50))), d(3, Nothing));
    assert_eq!(rig.kept().estimate_of(dev('B'), act('B', 1)), Some(span(s(50), s(50))));
    assert_eq!(rig.report('A', sounding(1).by(remote('B', 1))), d(6, Hosts));
    assert_eq!(rig.seat().order, span(s(50), s(50)));
    assert_eq!(rig.host(), Some(('A', 1)), "what the host plays stays under its own activation");
    assert_eq!(rig.report('C', sounding(1).span(s(40), s(40))), d(12, Retired));
    assert_eq!(rig.report('C', sounding(2).span(s(55), s(55))), d(12, Hosts));
}

#[test]
fn the_offer_is_fenced_to_its_seat() {
    // To the device, the activation and the epoch.
    let offers: [fn(&Rig) -> Offer; 3] = [
        |rig: &Rig| Offer { epoch: rig.kept().epoch(), device: dev('C'), act: act('A', 1) },
        |rig: &Rig| Offer { epoch: rig.kept().epoch(), device: dev('A'), act: act('A', 2) },
        |_: &Rig| Offer { epoch: epoch(9), device: dev('A'), act: act('A', 1) },
    ];
    for offer in offers {
        let mut rig = Rig::hosted("ABC", 'A');
        let offer = offer(&rig);
        assert_eq!(rig.report('B', sounding(1).offer(offer)), d(11, Retired));
        assert_eq!(rig.host(), Some(('A', 1)));
    }
    let mut rig = Rig::hosted("ABC", 'A');
    let offer = rig.offer_for('A', 1);
    assert_eq!(rig.report('B', sounding(1).offer(offer)), d(11, Hosts));
}

// ---------------------------------------------------------------------------------------
// 4.12: every order in which reports and words can be delivered is tried; at rest at most
// one device intends to play, and it is the host.
// ---------------------------------------------------------------------------------------

mod every_order_ends_with_one {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Device {
        name: char,
        line: LineId,
        presses: u8,
        next: u64,
        /// The activation its player intends to play, when it was pressed, and whether it sounds.
        playing: Option<(u64, Time)>,
        sounding: bool,
        outbox: VecDeque<(u64, SoundState, Time)>,
        seq: u64,
        car: bool,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    enum Ages {
        Known,
        Unknown,
        Mixed,
    }

    #[derive(Clone)]
    struct World {
        kept: Kept,
        now: Time,
        devices: Vec<Device>,
        slots: BTreeMap<LineId, Word>,
        ages: Ages,
    }

    impl World {
        fn new(names: &str, presses: u8, ages: Ages, car: Option<char>) -> Self {
            let mut kept = Kept::new(epoch(1));
            let mut slots = BTreeMap::new();
            let mut devices = Vec::new();
            for (i, name) in names.chars().enumerate() {
                let line = LineId(i as u64 + 1);
                let told;
                (kept, told) = judge(kept, Happened::Opened { line, device: dev(name), place: PlaceId::from_bytes([i as u8; 16]) }, 0);
                slots.extend(told.words);
                devices.push(Device {
                    name, line, presses, next: 1, playing: None, sounding: false, outbox: VecDeque::new(), seq: 0,
                    car: car == Some(name),
                });
            }
            World { kept, now: 0, devices, slots, ages }
        }

        fn key(&self) -> String {
            format!("{:?}|{:?}|{:?}", self.kept, self.devices, self.slots)
        }

        fn tick(&mut self) {
            self.now += 1_000;
        }

        /// Every action that can happen next.
        fn next(&self) -> Vec<(usize, u8)> {
            let mut actions = Vec::new();
            for (i, device) in self.devices.iter().enumerate() {
                if device.presses > 0 {
                    actions.push((i, 0));
                }
                if device.playing.is_some() && !device.sounding {
                    actions.push((i, 1));
                }
                if !device.outbox.is_empty() {
                    actions.push((i, 2));
                }
                if self.slots.contains_key(&device.line) {
                    actions.push((i, 3));
                }
            }
            actions
        }

        fn act(&mut self, i: usize, action: u8) {
            // Presses are a second apart; deliveries take no time, so two orders that reach
            // the same state are the same state.
            if action == 0 {
                self.tick();
            }
            let now = self.now;
            let device = &mut self.devices[i];
            match action {
                // A press that starts, here.
                0 => {
                    device.presses -= 1;
                    let n = device.next;
                    device.next += 1;
                    device.playing = Some((n, now));
                    device.sounding = false;
                    device.outbox.push_back((n, SoundState::Pending, now));
                }
                // Its sound is confirmed.
                1 => {
                    let (n, at) = device.playing.unwrap();
                    device.sounding = true;
                    device.outbox.push_back((n, SoundState::Sounding, at));
                }
                // The next report reaches the server.
                2 => {
                    let (n, state, at) = device.outbox.pop_front().unwrap();
                    device.seq += 1;
                    let known = match self.ages {
                        Ages::Known => true,
                        Ages::Unknown => false,
                        Ages::Mixed => i % 2 == 0,
                    };
                    let sound = Sound {
                        seq: device.seq,
                        press: Some(act(device.name, n)),
                        state: Some(state),
                        age_ms: known.then_some((now - at) as u64),
                        heard: 1,
                        since_ms: 0,
                        car: device.car,
                        moving: None, picked: None, offer: None, by: None, release: false, leaving: false,
                    };
                    let line = device.line;
                    let kept = std::mem::replace(&mut self.kept, Kept::new(epoch(1)));
                    let (kept, told) = judge(kept, Happened::Reported { line, sound, cited_at: Some(now) }, now);
                    self.kept = kept;
                    self.slots.extend(told.words);
                }
                // The word in its slot reaches the device: an activation of its own at or below
                // the mark is retired, and stops.
                _ => {
                    let word = self.slots.remove(&device.line).unwrap();
                    if let (Some(mark), Some((n, _))) = (word.retired, device.playing)
                        && mark.run == run(device.name) && n <= mark.n
                    {
                        device.playing = None;
                        device.sounding = false;
                    }
                }
            }
        }

        fn check_at_rest(&self) {
            let playing: Vec<&Device> = self.devices.iter().filter(|device| device.playing.is_some()).collect();
            assert!(playing.len() <= 1, "two intend to play: {:?}", self.devices);
            if let [device] = playing.as_slice() {
                let host = self.kept.host().expect("the one that plays is the host");
                assert_eq!((host.device, host.act), (dev(device.name), act(device.name, device.playing.unwrap().0)));
            }
        }
    }

    fn explore(world: World, seen: &mut HashSet<String>, rests: &mut usize) {
        if !seen.insert(world.key()) {
            return;
        }
        let actions = world.next();
        if actions.is_empty() {
            world.check_at_rest();
            *rests += 1;
            return;
        }
        for (i, action) in actions {
            let mut next = world.clone();
            next.act(i, action);
            explore(next, seen, rests);
        }
    }

    fn every_order(names: &str, presses: u8, ages: Ages, car: Option<char>) -> usize {
        let mut seen = HashSet::new();
        let mut rests = 0;
        explore(World::new(names, presses, ages, car), &mut seen, &mut rests);
        assert!(rests > 0);
        eprintln!("{names} x{presses} {ages:?}: {} states, {rests} at rest", seen.len());
        rests
    }

    #[test]
    fn two_devices() {
        for ages in [Ages::Known, Ages::Unknown, Ages::Mixed] {
            every_order("AB", 2, ages, None);
            every_order("AP", 1, ages, Some('P'));
        }
    }

    #[test]
    fn three_devices() {
        for ages in [Ages::Known, Ages::Unknown, Ages::Mixed] {
            every_order("ABC", 1, ages, None);
        }
        every_order("ABP", 1, Ages::Known, Some('P'));
    }
}
