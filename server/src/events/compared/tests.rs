//! The server's cases of the comparisons (`comparisons-cases.md`), each test named by its case.
//! House A and the answers to it are core's own files: nothing of them is written again here.
//! The clock is the bench's, and it stands in January 2027.

use std::collections::BTreeSet;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nexus_core::nexus::account::{NotAllowed, Refusal};
use nexus_core::nexus::events::compared::{self as rules, REPLY_BYTES};
use nexus_core::nexus::events::recap::Choice;

use tokio::sync::Semaphore;

use super::{Comparisons, WAIT, WHOLE};
use house::{House, HouseArtist, HousePlay, HouseSong, Resident};
use town::{Town, refusal, text};

#[path = "../../../../core/tests/fixtures/compared/house.rs"]
mod house;
mod town;

const SECOND: u64 = 1_000;
const HOUR: u64 = 3_600_000;
/// 1 January 2027, 14:00:00 UTC: December is over everywhere.
const OVER: u64 = 1_798_812_000_000;
const NONE: &str = r#"{"state":"none"}"#;

fn town(name: &str, house: &House) -> Town {
    Town::new(name, house, Some(Comparisons::new()))
}

/// Everybody's answer is the one of this table of the cases, letter for letter.
fn check(town: &Town, table: &str) {
    let answers = house::expected(table);
    assert_eq!(answers.len(), 7);
    for (person, answer) in answers {
        assert_eq!(town.text(&person), answer, "{table}, {person}");
    }
}

// ---- When, and what may be asked ------------------------------------------------------------------

#[test]
fn s1_s2_nothing_before_december_is_over_everywhere_and_the_cards_from_then() {
    let house = House::a();
    let town = town("s1", &house);
    for early in [OVER - SECOND, OVER - 1] {
        town.bench.set(early);
        for person in &house.people {
            assert_eq!(town.text(&person.key), NONE, "{} at {early}", person.key);
        }
    }
    town.bench.set(OVER);
    check(&town, "house_a");
}

#[test]
fn s4_only_the_period_there_is_can_be_asked_for() {
    let town = town("s4", &House::a());
    let asked = String::from_utf8(town.question("robin")).unwrap();
    for other in [
        r#""december_2027""#,
        r#""""#,
        "null",
        r#"{"from_date":"2026-12-01","through_date":"2026-12-31"}"#,
        r#"["december_2026"]"#,
    ] {
        let asked = asked.replace(r#""december_2026""#, other);
        // Too early or not, it is no period: that comes before the clock.
        for now in [OVER - SECOND, OVER + HOUR] {
            town.bench.set(now);
            let (status, body) = town.post(rules::PATH, Some("robin"), asked.as_bytes());
            let reply = rules::read_reply(status, &body).unwrap();
            assert!(matches!(reply, nexus_core::nexus::account::Reply::Refused(Refusal::Malformed)), "{other}: {status}");
        }
    }
}

// ---- House A ----------------------------------------------------------------------------------------

/// Cases 2.1 and 2.2, D-7 (two of Robin's plays have no local time), E-1, E-12 and E-13 (Priya
/// accepted the notice there was before, and never touched the switch), S-3, and S-9 as far as
/// House A goes.
#[test]
fn house_a_every_answer_and_the_names_in_it() {
    let house = House::a();
    let town = town("house-a", &house);
    check(&town, "house_a");
    let may_see = |person: &str| match person {
        "robin" => vec!["Sam"],
        "sam" | "priya" => vec!["Robin"],
        _ => vec![],
    };
    for person in &house.people {
        let (status, body) = town.compared(&person.key);
        assert_eq!(status, 200);
        assert!(body.len() <= REPLY_BYTES);
        let body = String::from_utf8(body).unwrap();
        for other in &house.people {
            let named = body.contains(&format!("\"{}\"", other.shown));
            assert_eq!(named, may_see(&person.key).contains(&other.shown.as_str()), "{} in what {} gets", other.shown, person.key);
            assert!(!body.contains(&other.email), "an email in what {} gets", person.key);
        }
        if let Some(only) = town.cards(&person.key).and_then(|cards| cards.only_you) {
            assert!(only.top.len() <= 5);
        }
    }
    let (status, _) = town.post(rules::PATH, None, &town.question("robin"));
    assert_eq!(status, 401, "nobody is told anything without a session");
}

/// Each change is made by the app's own calls, one after another on the same server.
#[test]
fn v1_to_v6_and_e3_by_the_real_calls() {
    let house = House::a();
    let town = town("v1-v6", &house);
    // V1: Sam leaves.
    town.choose("sam", Choice::LeaveComparisons);
    check(&town, "v1");
    town.choose("sam", Choice::RejoinComparisons);
    check(&town, "house_a");
    // V1 again: Sam's recording goes off.
    town.choose("sam", Choice::Off);
    check(&town, "v1");
    town.choose("sam", Choice::On);
    check(&town, "house_a");
    // V2: Alex joins, and leaves again.
    town.choose("alex", Choice::RejoinComparisons);
    check(&town, "v2");
    town.choose("alex", Choice::LeaveComparisons);
    check(&town, "house_a");
    // V3 and E-3: Priya's recording goes off. V4: and Sam leaves.
    town.choose("priya", Choice::Off);
    check(&town, "v3");
    town.choose("sam", Choice::LeaveComparisons);
    check(&town, "v4");
    town.choose("priya", Choice::On);
    town.choose("sam", Choice::RejoinComparisons);
    check(&town, "house_a");
    // V6: Robin leaves.
    town.choose("robin", Choice::LeaveComparisons);
    check(&town, "v6");
    town.choose("robin", Choice::RejoinComparisons);
    // V5: Lee's fiftieth play comes in.
    let more = house.clone().v5_lee_reaches_fifty();
    town.send(&more, &more.plays[house.plays.len()..]);
    check(&town, "v5");
}

/// The person never accepted the notice, and was told then, or never.
fn told(town: &Town, person: &str, at_ms: Option<i64>) {
    town.by_hand(person, move |tx, number| {
        let change = "UPDATE accounts SET recap_notice_version = 0, recap_notice_accepted_ms = NULL, recap_told_ms = ?2 WHERE number = ?1";
        tx.execute(change, rusqlite::params![number, at_ms]).map(|_| ())
    });
}

/// Everybody but `gone` gets the answer of this table.
fn check_others(town: &Town, table: &str, gone: &str) {
    for (person, answer) in house::expected(table) {
        if person != gone {
            assert_eq!(town.text(&person), answer, "{table}, {person}, without {gone}");
        }
    }
}

/// E-5, E-9 to E-11: Priya leaves; has 49 plays, and then the fiftieth; deletes the history.
/// Each time the others get what they get when Priya's recording is off.
#[test]
fn e5_e9_e10_e11_left_too_few_enough_and_deleted() {
    let whole = House::a();
    let mut fewer = whole.clone();
    let last = whole.plays.iter().rposition(|play| {
        play.person == "priya" && play.heard_ms.is_some_and(|heard| heard >= 30_000) && (SECOND_DAY..OVER - 48 * HOUR).contains(&play.start_ms)
    });
    let fiftieth = fewer.plays.remove(last.unwrap());
    let town = town("fifty", &fewer);
    check(&town, "v3");
    town.send(&whole, &[fiftieth]);
    check(&town, "house_a");
    town.choose("priya", Choice::LeaveComparisons);
    check(&town, "v3");
    town.choose("priya", Choice::RejoinComparisons);
    check(&town, "house_a");
    town.delete_history("priya");
    check(&town, "v3");
}

/// E-2, E-4 and E-7: whichever way somebody goes, the others' answers are the same. Somebody who
/// is held is refused, and not told "none".
#[test]
fn e2_e4_e7_not_told_told_and_held() {
    let town = town("told", &House::a());
    // E-4: neither told nor accepted. E-2: told, and never asked to accept anything.
    told(&town, "priya", None);
    check(&town, "v3");
    told(&town, "priya", Some(1));
    check(&town, "house_a");

    town.hold("priya", true);
    check_others(&town, "v3", "priya");
    town.hold("priya", false);
    check(&town, "house_a");
    town.hold("priya", true);
    assert_eq!(town.refusal("priya"), Refusal::NotAllowed(NotAllowed::Denied));
}

/// E-6 and E-8, and V1 by a history deleted: the same, for somebody switched off or removed.
#[test]
fn e6_e8_switched_off_removed_and_v1_by_a_history_deleted() {
    let town = town("gone", &House::a());
    town.switch("priya", false);
    check_others(&town, "v3", "priya");
    assert!(matches!(town.refusal("priya"), Refusal::NotAllowed(_) | Refusal::NotSignedIn(_)));
    town.switch("priya", true);
    check_others(&town, "house_a", "priya");

    town.delete_history("sam");
    check_others(&town, "v1", "priya");

    town.remove("priya");
    for left in ["robin", "sam", "alex", "kim", "lee", "jo"] {
        assert_eq!(town.text(left), NONE, "Robin alone is left");
    }
    assert!(matches!(town.refusal("priya"), Refusal::NotSignedIn(_)));
}

// ---- Small houses -------------------------------------------------------------------------------------

/// People with nothing but the plays given them. Each plays a song and an artist of their own.
struct Small(House);

/// 2 December 2026, 00:00 at +10 h.
const SECOND_DAY: u64 = 1_796_133_600_000;

impl Small {
    fn new() -> Self {
        Small(House { people: Vec::new(), songs: Vec::new(), plays: Vec::new() })
    }

    /// Somebody new, younger than everybody before them.
    fn person(mut self, shown: &str) -> Self {
        let (account, key) = (self.0.people.len() as u64 + 1, shown.to_lowercase());
        self.0.songs.push(HouseSong {
            id: format!("song-{key}"),
            title: format!("Song of {shown}"),
            album: "An album".into(),
            artist: format!("Artist of {shown}"),
            artists: vec![HouseArtist { id: format!("artist-{key}"), name: format!("Artist of {shown}") }],
            recording_id: None,
        });
        self.0.people.push(Resident {
            email: format!("mail{account}@example.test"),
            key,
            account,
            shown: shown.into(),
            switched_on: true,
            held: false,
            recording: "accepted".into(),
            in_comparisons: true,
            notice: "newer".into(),
            usual_offset_min: None,
        });
        self
    }

    /// One counted play more of the last person's.
    fn at(mut self, start_ms: u64, offset_min: Option<i16>) -> Self {
        let person = self.0.people.last().unwrap().key.clone();
        self.0.plays.push(HousePlay { song: format!("song-{person}"), person, start_ms, offset_min, heard_ms: Some(100_000), old_form: false });
        self
    }

    /// So many of them, one an hour from the start of 2 December.
    fn plays(mut self, count: u64, offset_min: Option<i16>) -> Self {
        for hour in 0..count {
            self = self.at(SECOND_DAY + hour * HOUR, offset_min);
        }
        self
    }

    fn left(mut self) -> Self {
        self.0.people.last_mut().unwrap().in_comparisons = false;
        self
    }
}

const EAST: Option<i16> = Some(600);
const WEST: Option<i16> = Some(480);

fn compared_with(town: &Town, person: &str) -> Option<u64> {
    town.cards(person).map(|cards| cards.people)
}

/// Dana has no local time on any play: 49 inside the month, and one at 30 November 15:00 UTC,
/// which is 1 December 01:00 at +10 h.
#[test]
fn d8_with_no_offset_of_their_own_the_common_one_goes_whoever_asks() {
    let dana = SECOND_DAY - 23 * HOUR;
    let small = Small::new().person("Robin").plays(60, EAST).person("Sam").plays(50, EAST).person("Dana").plays(49, None).at(dana, None);
    let town = town("d8", &small.0);
    for person in ["robin", "sam", "dana"] {
        assert_eq!(compared_with(&town, person), Some(3), "{person}");
    }
}

/// D-9: 120 plays at +10 h against 100 at +8 h, so Dana's last play, at 31 December 15:00 UTC, is
/// of January. D-11: Alex, who left, has no say in it with 200 more at +8 h.
#[test]
fn d9_d11_the_common_offset_goes_by_plays_and_only_of_people_who_are_in() {
    let late = OVER - 23 * HOUR;
    let d9 = || {
        Small::new().person("Robin").plays(120, EAST).person("Sam").plays(50, WEST).person("Priya").plays(50, WEST)
            .person("Dana").plays(49, None).at(late, None)
    };
    for (name, small) in [("d9", d9()), ("d11", d9().person("Alex").plays(200, WEST).left())] {
        let town = town(name, &small.0);
        for person in ["robin", "sam", "priya"] {
            assert_eq!(compared_with(&town, person), Some(3), "{name}, {person}");
        }
        assert_eq!(compared_with(&town, "dana"), None, "{name}");
    }
}

fn d10() -> Small {
    let late = OVER - 23 * HOUR;
    Small::new().person("Robin").plays(60, EAST).person("Sam").plays(55, WEST).person("Lee").plays(49, WEST)
        .person("Dana").plays(49, None).at(late, None)
}

/// Lee, with 49 plays, isn't compared, and helps to choose +8 h, by which Dana's last play counts.
#[test]
fn d10_somebody_with_too_few_plays_still_has_a_say_in_the_offset() {
    let town = town("d10", &d10().0);
    for person in ["robin", "sam", "dana"] {
        assert_eq!(compared_with(&town, person), Some(3), "{person}");
    }
    assert_eq!(compared_with(&town, "lee"), None);
}

/// R3: a stored name that is no name passes that person over, as a row that can't be read is.
/// Nobody else's answer fails.
#[test]
fn a_person_whose_stored_name_is_none_is_passed_over() {
    let town = town("name", &House::a());
    town.by_hand("sam", |tx, number| tx.execute("UPDATE accounts SET shown = ' ' WHERE number = ?1", [number]).map(|_| ()));
    check(&town, "v1");
}

// ---- While an answer is worked out ---------------------------------------------------------------------

/// Stops every read once it has read, until the test says go on. It keeps its place meanwhile.
struct Gate {
    has_read: Receiver<()>,
    go_on: Sender<()>,
}

/// Longer than anything here takes; it only ends a test that would hang.
const LONG: Duration = Duration::from_secs(20);

impl Gate {
    fn wait(&self) {
        self.has_read.recv_timeout(LONG).expect("a read");
    }

    fn open(&self) {
        self.go_on.send(()).unwrap();
    }

    fn nothing_read(&self) -> bool {
        self.has_read.try_recv() == Err(TryRecvError::Empty)
    }
}

fn gated(wait: Duration, whole: Duration) -> (Arc<Comparisons>, Gate) {
    let ((read, has_read), (go_on, go)) = (channel(), channel());
    let go = Mutex::new(go);
    let after_read = Arc::new(move || {
        let _ = read.send(());
        let _ = go.lock().unwrap().recv_timeout(LONG);
    });
    let here = Comparisons { place: Arc::new(Semaphore::new(1)), wait, whole, after_read: Some(after_read) };
    (Arc::new(here), Gate { has_read, go_on })
}

/// What `person` gets if the first of `changes` happens after the first read, the next after the
/// second, and so on. There must be as many reads.
fn during(town: &Town, gate: &Gate, person: &str, changes: &[&dyn Fn()]) -> (u16, Vec<u8>) {
    let answer = std::thread::scope(|threads| {
        let asked = threads.spawn(|| town.compared(person));
        for change in changes {
            gate.wait();
            change();
            gate.open();
        }
        asked.join().unwrap()
    });
    assert!(gate.nothing_read());
    answer
}

/// S-6: however Sam goes after Robin's answer was worked out, it is worked out once more, and it
/// is the answer without Sam.
#[test]
fn s6_somebody_goes_meanwhile_and_the_answer_is_without_them() {
    let (here, gate) = gated(WAIT, WHOLE);
    let town = Town::new("s6", &House::a(), Some(here));
    let (with, without) = (house::expected("house_a").remove("robin").unwrap(), house::expected("v1").remove("robin").unwrap());
    let nothing: &dyn Fn() = &|| {};
    let choose = |choice| _ = town.choose("sam", choice);
    let ways: [(&str, &dyn Fn(), &dyn Fn()); 4] = [
        ("leaves", &|| choose(Choice::LeaveComparisons), &|| choose(Choice::RejoinComparisons)),
        ("stops recording", &|| choose(Choice::Off), &|| choose(Choice::On)),
        ("is held", &|| town.hold("sam", true), &|| town.hold("sam", false)),
        ("is switched off", &|| town.switch("sam", false), &|| town.switch("sam", true)),
    ];
    for (way, goes, comes_back) in ways {
        assert_eq!(text(during(&town, &gate, "robin", &[nothing])), with, "before Sam {way}");
        assert_eq!(text(during(&town, &gate, "robin", &[goes, nothing])), without, "Sam {way}");
        comes_back();
    }
}

/// S-6, a history deleted: the account is as it was, but for its life.
#[test]
fn s6_a_history_deleted_meanwhile_is_seen() {
    let (here, gate) = gated(WAIT, WHOLE);
    let town = Town::new("s6-deleted", &House::a(), Some(here));
    let answer = during(&town, &gate, "robin", &[&|| town.delete_history("sam"), &|| {}]);
    assert_eq!(text(answer), house::expected("v1")["robin"]);
}

/// S-7: Sam goes during the first go and Priya during the second. There is no third.
#[test]
fn s7_a_change_each_time_is_busy() {
    let (here, gate) = gated(WAIT, WHOLE);
    let town = Town::new("s7", &House::a(), Some(here));
    let sam: &dyn Fn() = &|| _ = town.choose("sam", Choice::LeaveComparisons);
    let priya: &dyn Fn() = &|| _ = town.choose("priya", Choice::Off);
    let answer = during(&town, &gate, "robin", &[sam, priya]);
    assert_eq!(refusal(answer), Refusal::Busy { retry_after_seconds: None });
}

/// Plays that come in meanwhile are no reason to start again: the answer is of what was read.
#[test]
fn plays_that_come_in_meanwhile_change_nothing() {
    let house = House::a();
    let (here, gate) = gated(WAIT, WHOLE);
    let town = Town::new("meanwhile", &house, Some(here));
    let more = house.clone().v5_lee_reaches_fifty();
    let answer = during(&town, &gate, "robin", &[&|| town.send(&more, &more.plays[house.plays.len()..])]);
    assert_eq!(text(answer), house::expected("house_a")["robin"]);
}

/// D-10, and Lee, who isn't compared, leaves meanwhile. Then +10 h is the commonest, and by that
/// Dana's last play is of January.
#[test]
fn d10_somebody_not_compared_whose_offsets_were_used_is_looked_at_too() {
    let (here, gate) = gated(WAIT, WHOLE);
    let town = Town::new("d10-leaves", &d10().0, Some(here));
    let answer = during(&town, &gate, "robin", &[&|| _ = town.choose("lee", Choice::LeaveComparisons), &|| {}]);
    let rules::Answer::Ready(cards) = read(answer) else { panic!("no cards") };
    assert_eq!(cards.people, 2);
}

fn read((status, body): (u16, Vec<u8>)) -> rules::Answer {
    match rules::read_reply(status, &body) {
        Ok(nexus_core::nexus::account::Reply::Done { result, .. }) => result,
        _ => panic!("{status}, {}", String::from_utf8_lossy(&body)),
    }
}

/// S-1: before the period is over nothing is read, for anybody.
#[test]
fn s1_nothing_is_read_before_the_period_is_over() {
    let (here, gate) = gated(WAIT, WHOLE);
    let town = Town::new("s1-read", &House::a(), Some(here));
    town.bench.set(OVER - 1);
    for person in ["robin", "sam", "alex"] {
        assert_eq!(town.text(person), NONE);
        assert!(gate.nothing_read(), "{person}");
    }
}

/// S-5: of two at once the second waits for the first, and both get their answer.
#[test]
fn s5_two_at_once_are_answered_one_after_the_other() {
    let (here, gate) = gated(WAIT, WHOLE);
    let town = Town::new("s5", &House::a(), Some(here));
    let answers = house::expected("house_a");
    std::thread::scope(|threads| {
        let robin = threads.spawn(|| town.compared("robin"));
        gate.wait();
        let sam = threads.spawn(|| town.compared("sam"));
        assert!(gate.has_read.recv_timeout(Duration::from_millis(500)).is_err(), "two reads at once");
        gate.open();
        assert_eq!(text(robin.join().unwrap()), answers["robin"]);
        gate.wait();
        gate.open();
        assert_eq!(text(sam.join().unwrap()), answers["sam"]);
    });
}

/// S-5: the wait has an end. (It is shortened here.)
#[test]
fn s5_whoever_waits_too_long_is_told_busy() {
    let (here, gate) = gated(Duration::from_millis(200), WHOLE);
    let town = Town::new("s5-busy", &House::a(), Some(here));
    std::thread::scope(|threads| {
        let robin = threads.spawn(|| town.compared("robin"));
        gate.wait();
        assert_eq!(town.refusal("sam"), Refusal::Busy { retry_after_seconds: None });
        assert!(gate.nothing_read());
        gate.open();
        assert_eq!(text(robin.join().unwrap()), house::expected("house_a")["robin"]);
    });
}

/// The whole call has an end, and it is this that says "busy", not the door. Its read is still
/// going on, so the place isn't free until that has ended. (The time is shortened here.)
#[test]
fn a_call_given_up_keeps_its_place_until_its_read_has_ended() {
    let (here, gate) = gated(WAIT, Duration::from_secs(3));
    let town = Town::new("given-up", &House::a(), Some(here.clone()));
    assert_eq!(town.refusal("robin"), Refusal::Busy { retry_after_seconds: None });
    gate.wait();
    assert_eq!(here.place.available_permits(), 0, "its read hasn't ended");
    assert_eq!(town.refusal("sam"), Refusal::Busy { retry_after_seconds: None });
    assert!(gate.nothing_read(), "two reads at once");
    gate.open();
    let until = Instant::now() + LONG;
    while here.place.available_permits() == 0 {
        assert!(Instant::now() < until, "the place never came back");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(text(during(&town, &gate, "robin", &[&|| {}])), house::expected("house_a")["robin"]);
}

// ---- What a call leaves behind ------------------------------------------------------------------------

/// S-8: a call changes no cell but those that say when the asking device was last here, and how far
/// the data has got.
#[test]
fn s8_a_call_changes_nothing_but_when_the_device_was_last_used() {
    let town = town("s8", &House::a());
    let _ = town.compared("robin");
    for person in ["robin", "alex", "jo"] {
        let before = town.everything_kept();
        town.bench.advance(10 * HOUR);
        assert_eq!(town.compared(person).0, 200);
        let after = town.everything_kept();
        assert_eq!(before.len(), after.len(), "no row more and none less");
        let device = format!("Integer({})", town.device(person));
        for (was, is) in before.iter().zip(&after).filter(|(was, is)| was != is) {
            assert_eq!((&was.table, &was.column, was.row), (&is.table, &is.column, is.row));
            let last_used = matches!((is.table.as_str(), is.column.as_str()), ("sessions", "last_used") | ("devices", "last_heard"));
            let how_far = is.table == "meta" && ["changes", "written_at"].contains(&is.column.as_str());
            assert!(how_far || last_used && is.device.as_ref() == Some(&device), "{}.{} changed as {person} asked", is.table, is.column);
        }
    }
}

/// S-13, and "off" on the whole listener: what the recap switch says is the same to the byte with
/// comparisons and without, and without them the call is not there and nothing is touched by it.
#[test]
fn s13_the_recap_state_is_the_same_off_and_on() {
    let small = || Small::new().person("Robin").plays(50, EAST).person("Sam").plays(50, EAST);
    let (on, off) = (town("s13-on", &small().0), Town::new("s13-off", &small().0, None));
    for choice in [Choice::LeaveComparisons, Choice::RejoinComparisons, Choice::Off, Choice::On, Choice::Shown] {
        let said = [&on, &off].map(|town| serde_json::to_string(&town.choose("robin", choice)).unwrap());
        assert_eq!(said[0], said[1], "{choice:?}");
    }
    assert_eq!(compared_with(&on, "robin"), Some(2));
    let before = off.everything_kept();
    assert_eq!(off.compared("robin"), off.post("/nexus/api/events/compered", Some("robin"), &off.question("robin")));
    assert_eq!(off.compared("robin").0, 405);
    assert_eq!(off.everything_kept(), before);
}

/// S-9 with the longest names there can be: five songs at most, and well inside its limit.
#[test]
fn s9_an_answer_is_never_larger_than_it_may_be() {
    let mut small = Small::new().person("Robin").plays(50, EAST).person("Sam").plays(1, EAST);
    let long = |of: &str, number: usize| format!("{number:02}{}", of.repeat(198));
    for number in 0..8 {
        small.0.songs.push(HouseSong {
            id: format!("{number}{}", "i".repeat(1_000)),
            title: long("T", number),
            album: long("L", number),
            artist: long("A", 0),
            artists: vec![HouseArtist { id: "a".repeat(1_000), name: long("A", 0) }],
            recording_id: None,
        });
        for hour in 0..10 {
            small.0.plays.push(HousePlay {
                person: "sam".into(),
                song: small.0.songs.last().unwrap().id.clone(),
                start_ms: SECOND_DAY + (number as u64 * 10 + hour + 2) * HOUR,
                offset_min: EAST,
                heard_ms: Some(100_000),
                old_form: false,
            });
        }
    }
    let town = town("s9", &small.0);
    let (status, body) = town.compared("sam");
    assert_eq!(status, 200);
    assert!((5_000..REPLY_BYTES).contains(&body.len()), "{} bytes", body.len());
    let only = town.cards("sam").unwrap().only_you.unwrap();
    assert_eq!((only.songs, only.top.len()), (9, 5));
    let ids: BTreeSet<_> = only.top.iter().map(|song| song.song_id.len()).collect();
    assert_eq!(ids, [1_001].into(), "whole ids");
}

// ---- How long it takes ---------------------------------------------------------------------------------

/// A line of /proc/self/status, in KiB.
fn memory(field: &str) -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find_map(|line| line.strip_prefix(field)).unwrap();
    line.split_whitespace().next().unwrap().parse().unwrap()
}

/// Five people with a busy December, 300 songs each; then with a year before it, and a play that
/// doesn't say its local time, so that every whole history is looked through; then with a second
/// go. For a machine with nothing else on it:
/// `cargo test --release -p nexus-music-server --lib how_long -- --ignored --nocapture`
#[test]
#[ignore = "a measurement: run it by itself, in --release, on a quiet machine"]
fn how_long_five_people_take() {
    const DECEMBER: u64 = 1_000;
    const YEAR: u64 = 12_000;
    let small = |before: u64| {
        let mut small = Small::new();
        for name in ["Robin", "Sam", "Priya", "Lee", "Dana"] {
            small = small.person(name);
            let person = name.to_lowercase();
            for number in 0..300 {
                let mut song = small.0.songs.last().unwrap().clone();
                song.id = format!("song-{person}-{number}");
                song.title = format!("Song {number} of {name}");
                small.0.songs.push(song);
            }
            for number in 0..before + DECEMBER {
                let minutes = if number < before { (before - number) * 43 } else { (number - before) * 43 };
                let start_ms = if number < before { SECOND_DAY - 48 * HOUR - minutes * 60_000 } else { SECOND_DAY + minutes * 60_000 };
                small.0.plays.push(HousePlay {
                    person: person.clone(),
                    song: format!("song-{person}-{}", number * 7 % 300),
                    start_ms,
                    offset_min: if before > 0 && number == before { None } else { EAST },
                    heard_ms: Some(200_000),
                    old_form: false,
                });
            }
        }
        small.0
    };
    for (what, before) in [("December alone", 0), ("a year before it", YEAR)] {
        let (here, gate) = gated(WAIT, WHOLE);
        let town = Town::new("how-long", &small(before), Some(here));
        // Told where it was accepted: Dana's row says something else, and Dana is still compared.
        let another = || told(&town, "dana", Some(1));
        let goes: [(&str, &[&dyn Fn()]); 2] = [("one go", &[&|| {}]), ("two goes", &[&another, &|| {}])];
        for (how, changes) in goes {
            // From here on the peak is counted afresh (proc(5), clear_refs).
            std::fs::write("/proc/self/clear_refs", "5").unwrap();
            let (at_rest, began) = (memory("VmRSS:"), Instant::now());
            let rules::Answer::Ready(cards) = read(during(&town, &gate, "robin", changes)) else { panic!("no cards") };
            let (took, peak) = (began.elapsed(), memory("VmHWM:"));
            assert_eq!(cards.people, 5);
            println!("{what}, {how}: {} ms, {} MiB more at its peak", took.as_millis(), peak.saturating_sub(at_rest) / 1024);
        }
    }
}
