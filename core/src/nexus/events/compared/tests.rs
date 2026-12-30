//! The cases of the comparisons (`comparisons-cases.md`, version 2), each test named by its
//! case. House A and the answers to it are files that the server's tests load too. All people,
//! songs and artists are made up.

use super::*;
use crate::nexus::account::{DeviceId, Receipt, Refusal, Stamp, StampTag};
use crate::nexus::events::EventId;
use crate::nexus::events::plays::{ArtistCredit, LocalMoment, SourceForm};
use crate::nexus::proto::{BackendId, SPEAKS};
use house::House;

#[path = "../../../../tests/fixtures/compared/house.rs"]
mod house;
mod random;

const HOUR: u64 = 3_600_000;
const EAST: i16 = 600;
/// Midnight at +10 h, in UTC.
const NOVEMBER_30: u64 = 1_795_960_800_000;
const DECEMBER_1: u64 = 1_796_047_200_000;
const DECEMBER_2: u64 = 1_796_133_600_000;
const JANUARY_1: u64 = 1_798_725_600_000;
/// The same day at midnight UTC.
const DECEMBER_1_UTC: u64 = 1_796_083_200_000;
const JANUARY_1_UTC: u64 = 1_798_761_600_000;

// ---- Making people and plays --------------------------------------------------------------------

#[derive(Clone)]
struct Song {
    id: String,
    title: String,
    artist: String,
    credits: Vec<(String, String)>,
    recording: Option<String>,
}

/// A song by these artists, each with an id made of its name.
fn song(title: &str, artists: &[&str]) -> Song {
    Song {
        id: format!("{title} by {}", artists.join("+")),
        title: title.into(),
        artist: artists.join(", "),
        credits: artists.iter().map(|name| (format!("id-{name}"), name.to_string())).collect(),
        recording: None,
    }
}

impl Song {
    fn id(mut self, id: &str) -> Self {
        self.id = id.into();
        self
    }

    fn titled(mut self, title: &str) -> Self {
        self.title = title.into();
        self
    }

    fn recording(mut self, id: &str) -> Self {
        self.recording = Some(id.into());
        self
    }

    /// As older plays have it: this display name, and no artist id.
    fn old_form(mut self, artist: &str) -> Self {
        self.artist = artist.into();
        self.credits.clear();
        self
    }

    /// The one artist under another id or spelling.
    fn credited(mut self, id: &str, name: &str) -> Self {
        self.artist = name.into();
        self.credits = vec![(id.into(), name.into())];
        self
    }
}

const GOOD: Standing =
    Standing { switched_on: true, held: false, recording: Recording::Accepted, in_comparisons: true };

/// Somebody on the server, and what they played.
#[derive(Clone)]
struct Who {
    account: AccountId,
    shown: Name,
    standing: Standing,
    usual_offset_min: Option<i16>,
    plays: Vec<Play>,
    counted: u64,
}

fn who(account: u64, shown: &str) -> Who {
    Who {
        account: AccountId::new(account).unwrap(),
        shown: Name::new(shown).unwrap(),
        standing: GOOD,
        usual_offset_min: Some(EAST),
        plays: Vec::new(),
        counted: 0,
    }
}

fn robin() -> Who {
    who(1, "Robin")
}

fn sam() -> Who {
    who(2, "Sam")
}

fn priya() -> Who {
    who(3, "Priya")
}

impl Who {
    /// One start, whatever it comes to.
    fn start(mut self, song: &Song, started_at_ms: u64, offset_min: Option<i16>, heard_ms: Option<u32>) -> Self {
        let number = self.plays.len() as u64 + 1;
        let mut id = [0; 16];
        id[..8].copy_from_slice(&self.account.get().to_be_bytes());
        id[8..].copy_from_slice(&number.to_be_bytes());
        self.plays.push(Play {
            id: EventId::from_bytes(id),
            device: DeviceId::new(self.account.get()).unwrap(),
            sequence: number,
            form: SourceForm::Recap,
            song_id: song.id.clone(),
            title: song.title.clone(),
            artist: song.artist.clone(),
            album: "An album".into(),
            genres: Vec::new(),
            artists: song
                .credits
                .iter()
                .map(|(id, name)| ArtistCredit { id: id.clone(), name: name.clone(), mbid: None })
                .collect(),
            artists_total: None,
            album_artists: Vec::new(),
            album_artists_total: None,
            album_id: None,
            release_year: None,
            track_length_ms: None,
            track_number: None,
            disc_number: None,
            recording_mbid: song.recording.clone(),
            album_mbid: None,
            start_position_ms: 0,
            started_at_ms,
            started_local: offset_min.map(|offset| LocalMoment::from_utc(started_at_ms, offset).unwrap()),
            local_zone: None,
            received_ms: None,
            clock_ahead: false,
            from: None,
            began: None,
            sound: None,
            car_connected: None,
            offline_mode: None,
            shuffle: None,
            repeat: None,
            heard_ms,
            why: None,
            end_position_ms: None,
            stop_duration_ms: None,
            ended_at_ms: None,
            ended_local: None,
            stop_count: 0,
            pauses: 0,
            resumes: 0,
            seeks: Vec::new(),
        });
        self
    }

    /// This many starts in mid-December, each heard so long.
    fn heard(mut self, count: u64, song: &Song, heard_ms: Option<u32>) -> Self {
        let offset = self.usual_offset_min;
        for _ in 0..count {
            let slot = self.plays.len() as u64 % 5_000;
            self = self.start(song, DECEMBER_2 + slot * HOUR / 10, offset, heard_ms);
        }
        if heard_ms.is_some_and(|heard| heard >= 30_000) {
            self.counted += count;
        }
        self
    }

    /// This many counted plays of 100 seconds.
    fn plays(self, count: u64, song: &Song) -> Self {
        self.heard(count, song, Some(100_000))
    }

    /// A song and an artist nobody else has, played until there are this many counted plays.
    fn own(self, total: u64) -> Self {
        let name = self.shown.as_str().to_owned();
        let left = total - self.counted;
        self.plays(left, &song(&format!("Own song of {name}"), &[&format!("Own artist of {name}")]))
    }

    /// Plays are recorded at this offset, or with no local time at all. Say it first.
    fn at(mut self, offset_min: Option<i16>) -> Self {
        self.usual_offset_min = offset_min;
        self
    }

    fn standing(mut self, change: impl FnOnce(&mut Standing)) -> Self {
        change(&mut self.standing);
        self
    }

    fn person(&self) -> Option<Person<'_>> {
        Person::new(self.standing, self.account, &self.shown, self.usual_offset_min, &self.plays)
    }
}

fn together(everybody: &[Who]) -> Counted {
    let people: Vec<Person<'_>> = everybody.iter().filter_map(Who::person).collect();
    compared(&people, Period::December2026)
}

fn answer(everybody: &[Who], shown: &str) -> Answer {
    let viewer = everybody.iter().find(|who| who.shown.as_str() == shown).unwrap();
    together(everybody).answer(viewer.account)
}

/// The cards of somebody who has them.
fn cards(everybody: &[Who], shown: &str) -> Cards {
    match answer(everybody, shown) {
        Answer::Ready(cards) => *cards,
        Answer::None => panic!("not compared"),
    }
}

fn is_compared(everybody: &[Who], shown: &str) -> bool {
    answer(everybody, shown) != Answer::None
}

fn written(answer: &Answer) -> String {
    String::from_utf8(wire::encode(answer).unwrap().bytes().to_vec()).unwrap()
}

fn read_answer(text: &str) -> Result<Answer, BadMessage> {
    wire::read::<Answer>(text.as_bytes())
}

fn top_listener(cards: &Cards) -> Option<(&str, Option<&str>)> {
    cards.top_listener.as_ref().map(|top| (top.artist.as_str(), top.artist_id.as_deref()))
}

fn shared(cards: &Cards) -> Option<(&str, &str)> {
    cards.shared_artist.as_ref().map(|shared| (shared.person.as_str(), shared.artist.as_str()))
}

fn server_song_of(cards: &Cards) -> Option<(&str, &str)> {
    cards.server_song.as_ref().map(|song| (song.title.as_str(), song.artist.as_str()))
}

fn only(cards: &Cards) -> Vec<(&str, u64)> {
    let Some(only) = &cards.only_you else { return Vec::new() };
    only.top.iter().map(|song| (song.title.as_str(), song.plays)).collect()
}

fn closest(cards: &Cards) -> Option<(&str, u8)> {
    cards.closest.as_ref().map(|closest| (closest.person.as_str(), closest.percent))
}

// ---- House A ------------------------------------------------------------------------------------

/// The people of the house, with everything the file says. The names in the file are the cases'.
fn people_of(house: &House) -> Vec<(String, Who)> {
    house
        .people
        .iter()
        .map(|person| {
            let mut one = who(person.account, &person.shown).at(person.usual_offset_min).standing(|standing| {
                *standing = Standing {
                    switched_on: person.switched_on,
                    held: person.held,
                    recording: match person.recording.as_str() {
                        "accepted" => Recording::Accepted,
                        "on" => Recording::On,
                        "off" => Recording::Off,
                        "not_told" => Recording::NotTold,
                        _ => panic!("no such recording"),
                    },
                    in_comparisons: person.in_comparisons,
                }
            });
            for play in house.plays.iter().filter(|play| play.person == person.key) {
                let from = house.song(&play.song);
                let credits = from.artists.iter().map(|artist| (artist.id.clone(), artist.name.clone()));
                let song = Song {
                    id: from.id.clone(),
                    title: from.title.clone(),
                    artist: from.artist.clone(),
                    credits: if play.old_form { Vec::new() } else { credits.collect() },
                    recording: from.recording_id.clone(),
                };
                one = one.start(&song, play.start_ms, play.offset_min, play.heard_ms);
            }
            (person.key.clone(), one)
        })
        .collect()
}

/// Everybody's answer, as it is sent.
fn answers(house: &House) -> BTreeMap<String, String> {
    let (keys, everybody): (Vec<_>, Vec<_>) = people_of(house).into_iter().unzip();
    let counted = together(&everybody);
    keys.into_iter().zip(&everybody).map(|(key, who)| (key, written(&counted.answer(who.account)))).collect()
}

fn check_house(house: &House, table: &str) {
    let (got, expected) = (answers(house), house::expected(table));
    assert_eq!(got.len(), 7);
    for (person, answer) in &expected {
        assert_eq!(&got[person], answer, "{table}, {person}");
    }
}

/// How many plays of each song the person has that the filter lets through.
fn song_plays(house: &House, person: &str, which: impl Fn(&house::HousePlay) -> bool) -> BTreeMap<String, u64> {
    let mut songs = BTreeMap::new();
    for play in house.plays.iter().filter(|play| play.person == person && which(play)) {
        *songs.entry(play.song.clone()).or_default() += 1;
    }
    songs
}

/// December by the play's own local date, or the person's usual offset. Written out here so
/// that the file is not judged by the code it is there to test.
fn in_december(play: &house::HousePlay) -> bool {
    let local = play.start_ms as i64 + i64::from(play.offset_min.unwrap_or(600)) * 60_000;
    (DECEMBER_1_UTC as i64..JANUARY_1_UTC as i64).contains(&local)
}

fn counts_in_december(play: &house::HousePlay) -> bool {
    in_december(play) && play.heard_ms.is_some_and(|heard| heard >= 30_000)
}

#[test]
fn house_a_file_holds_the_plays_of_table_1_2() {
    let house = House::a();
    assert_eq!((house.people.len(), house.songs.len()), (7, 25));
    let table: [(&str, u64, u64, &[(&str, u64)]); 7] = [
        ("robin", 60, 12_000_000, &[
            ("s1", 12), ("s2", 5), ("s21", 2), ("s22", 1), ("s4", 4), ("s3", 4), ("s18", 2), ("s5", 4),
            ("s14", 3), ("s15", 3), ("s6", 5), ("s19", 3), ("s7", 7), ("s8", 2), ("s16", 2), ("s17", 1),
        ]),
        ("sam", 80, 14_400_000, &[
            ("s1", 16), ("s2", 8), ("s3", 5), ("s5", 20), ("s6", 1), ("s7", 12), ("s13", 6), ("s10", 4), ("s11", 8),
        ]),
        ("priya", 50, 2_970_000, &[
            ("s1", 3), ("s3", 1), ("s6", 7), ("s19b", 2), ("s7", 8), ("s8", 2), ("s11", 6), ("s12", 9), ("s23", 5),
            ("s24", 7),
        ]),
        ("alex", 70, 8_400_000, &[("s1", 10), ("s5", 40), ("s15", 5), ("s25", 15)]),
        ("kim", 55, 11_000_000, &[("s6", 55)]),
        ("lee", 49, 8_820_000, &[("s8", 49)]),
        ("jo", 0, 0, &[]),
    ];
    for (person, plays, heard_ms, songs) in table {
        let counted = song_plays(&house, person, counts_in_december);
        let expected: BTreeMap<String, u64> = songs.iter().map(|(id, n)| (id.to_string(), *n)).collect();
        assert_eq!(counted, expected, "{person}");
        assert_eq!(counted.values().sum::<u64>(), plays, "{person}");
        let heard: u64 = house
            .plays
            .iter()
            .filter(|play| play.person == person && counts_in_december(play))
            .map(|play| u64::from(play.heard_ms.unwrap()))
            .sum();
        assert_eq!(heard, heard_ms, "{person}");
    }
}

#[test]
fn house_a_file_holds_every_line_of_1_3() {
    let house = House::a();
    let count = |person: &str, song: &str, start: Option<u64>, offset: Option<i16>, heard: Option<u32>| {
        house
            .plays
            .iter()
            .filter(|play| {
                play.person == person
                    && play.song == song
                    && start.is_none_or(|start| play.start_ms == start)
                    && play.offset_min == offset
                    && play.heard_ms == heard
            })
            .count()
    };
    let half_past_one = JANUARY_1 - HOUR / 2;
    assert_eq!(count("robin", "s1", None, Some(EAST), Some(29_999)), 20);
    assert_eq!(count("robin", "s5", Some(half_past_one), None, Some(200_000)), 1);
    assert_eq!(count("robin", "s5", Some(JANUARY_1), None, Some(200_000)), 1);
    assert_eq!(count("sam", "s5", Some(JANUARY_1_UTC + 3 * HOUR), Some(-300), Some(180_000)), 1);
    assert_eq!(count("sam", "s10", Some(JANUARY_1_UTC - 12 * HOUR), Some(780), Some(180_000)), 1);
    assert_eq!(count("sam", "s14", None, Some(EAST), Some(12_000)), 1);
    assert_eq!(count("sam", "s18b", None, Some(EAST), None), 1);
    assert_eq!(song_plays(&house, "sam", in_december).get("s16"), None);
    assert_eq!(count("sam", "s16", None, Some(EAST), Some(180_000)), 3);
    assert_eq!(count("priya", "s1", Some(DECEMBER_1), Some(EAST), Some(60_000)), 1);
    assert_eq!(count("priya", "s12", None, Some(EAST), Some(30_000)), 1);
    assert_eq!(count("lee", "s8", None, Some(EAST), Some(29_999)), 1);
    assert_eq!(count("lee", "s8", None, Some(EAST), None), 1);
    assert_eq!(count("lee", "s8", Some(JANUARY_1), Some(EAST), Some(180_000)), 1);
    assert_eq!(count("lee", "s8", Some(DECEMBER_1 - 1), Some(EAST), Some(180_000)), 1);
    let jo: Vec<u64> = house.plays.iter().filter(|play| play.person == "jo").map(|play| play.start_ms).collect();
    assert_eq!((jo.len(), jo.iter().max()), (60, Some(&(DECEMBER_1 - 60_000))));
    assert!(!house.plays.iter().any(|play| play.person == "jo" && in_december(play)));

    // Sam's 24 old plays of Juniper Static, and nobody else's.
    let old: Vec<_> = house.plays.iter().filter(|play| play.old_form).collect();
    assert_eq!(old.len(), 24);
    assert!(old.iter().all(|play| play.person == "sam" && house.song(&play.song).artist == "Juniper Static"));
    // Every other play: +10 h, from the 2nd to the 24th, one an hour.
    let plain = house.plays.iter().filter(|play| {
        play.offset_min == Some(EAST) && (DECEMBER_2..DECEMBER_2 + 23 * 24 * HOUR).contains(&play.start_ms)
    });
    assert_eq!(plain.count(), house.plays.len() - 2 - 2 - 3 - 1 - 2 - 60);
    let emails: Vec<&str> = house.people.iter().map(|person| person.email.as_str()).collect();
    for person in &house.people {
        let name = person.shown.to_lowercase();
        assert!(emails.iter().all(|email| !email.contains(&name)), "an email like a name hides a mix-up");
    }
}

#[test]
fn house_a_every_answer_is_the_one_in_the_cases() {
    check_house(&House::a(), "house_a");
}

#[test]
fn v1_sam_leaves_whichever_way() {
    check_house(&House::a().v1_sam_leaves(), "v1");
    let ways: [fn(&mut House); 6] = [
        |house| house.person("sam").recording = "off".into(),
        |house| house.plays.retain(|play| play.person != "sam"),
        |house| house.person("sam").switched_on = false,
        |house| house.person("sam").held = true,
        |house| house.person("sam").recording = "not_told".into(),
        |house| house.person("sam").in_comparisons = false,
    ];
    for way in ways {
        let mut house = House::a();
        way(&mut house);
        check_house(&house, "v1");
    }
}

#[test]
fn v2_alex_joins_with_all_of_december_and_leaves_again() {
    let mut house = House::a().v2_alex_joins();
    check_house(&house, "v2");
    house.person("alex").in_comparisons = false;
    check_house(&house, "house_a");
}

#[test]
fn v3_priya_stops_recording() {
    check_house(&House::a().v3_priya_stops_recording(), "v3");
}

#[test]
fn v4_one_person_left_sees_nothing() {
    check_house(&House::a().v4_robin_alone(), "v4");
}

#[test]
fn v5_lee_reaches_fifty() {
    check_house(&House::a().v5_lee_reaches_fifty(), "v5");
}

#[test]
fn v6_robin_leaves() {
    check_house(&House::a().v6_robin_leaves(), "v6");
}

/// Cases 2.2: looked for in the written bytes, for every table.
#[test]
fn names_that_must_not_appear_are_in_no_answer() {
    let may_see: [(House, &[(&str, &[&str])]); 7] = [
        (House::a(), &[("robin", &["Sam"]), ("sam", &["Robin"]), ("priya", &["Robin"])]),
        (House::a().v1_sam_leaves(), &[("robin", &["Priya"]), ("priya", &["Robin"])]),
        (House::a().v2_alex_joins(), &[
            ("robin", &["Sam"]), ("sam", &["Robin"]), ("priya", &["Robin"]), ("alex", &["Sam"]),
        ]),
        (House::a().v3_priya_stops_recording(), &[("robin", &["Sam"]), ("sam", &["Robin"])]),
        (House::a().v4_robin_alone(), &[]),
        (House::a().v5_lee_reaches_fifty(), &[
            ("robin", &["Sam"]), ("sam", &["Robin"]), ("priya", &["Robin"]), ("lee", &["Robin"]),
        ]),
        (House::a().v6_robin_leaves(), &[("sam", &["Priya"]), ("priya", &["Sam"])]),
    ];
    for (house, seen) in may_see {
        for (viewer, answer) in answers(&house) {
            let allowed = seen.iter().find(|(key, _)| *key == viewer).map_or(&[][..], |(_, names)| *names);
            for person in &house.people {
                assert_eq!(
                    answer.contains(&person.shown),
                    allowed.contains(&person.shown.as_str()),
                    "{viewer} and {}",
                    person.key
                );
                assert!(!answer.contains(&person.email));
            }
        }
    }
}

// ---- Time zones ---------------------------------------------------------------------------------

/// Whether a fiftieth play at this time, with this recorded offset, counts.
fn fiftieth_counts(started_at_ms: u64, offset_min: i16) -> bool {
    let dana = who(4, "Dana").own(49).start(&song("The last", &["X"]), started_at_ms, Some(offset_min), Some(30_000));
    is_compared(&[robin().own(50), dana], "Dana")
}

#[test]
fn d1_to_d6_each_play_counts_by_its_own_local_date() {
    assert!(!fiftieth_counts(DECEMBER_1 - 1, 600), "D-1");
    assert!(fiftieth_counts(DECEMBER_1, 600), "D-2");
    assert!(fiftieth_counts(JANUARY_1 - 1, 600), "D-3");
    assert!(!fiftieth_counts(JANUARY_1, 600), "D-4");
    assert!(fiftieth_counts(JANUARY_1_UTC + 12 * HOUR - 60_000, -720), "D-5");
    assert!(fiftieth_counts(DECEMBER_1_UTC - 14 * HOUR, 840), "D-6");
}

#[test]
fn d7_a_play_without_local_time_goes_by_the_persons_own_usual_offset() {
    let dana = |at| who(4, "Dana").own(49).start(&song("The last", &["X"]), at, None, Some(30_000));
    // Everybody else is at UTC, and that has no say.
    let robin = robin().at(Some(0)).own(200);
    assert!(is_compared(&[robin.clone(), dana(JANUARY_1 - 1)], "Dana"));
    assert!(!is_compared(&[robin, dana(JANUARY_1)], "Dana"));
}

/// Dana: no local time on any play, 49 in mid-December and one more at this time.
fn dana(last: u64) -> Who {
    who(4, "Dana").at(None).own(49).start(&song("The last", &["X"]), last, None, Some(30_000))
}

#[test]
fn d8_with_no_offset_of_their_own_the_common_one_whoever_asks() {
    let house = |last| [robin().own(50), sam().own(50), dana(last)];
    for shown in ["Robin", "Sam", "Dana"] {
        assert_eq!(cards(&house(JANUARY_1 - 1), shown).people, 3);
    }
    for shown in ["Robin", "Sam"] {
        assert_eq!(cards(&house(JANUARY_1), shown).people, 2);
    }
    assert!(!is_compared(&house(JANUARY_1), "Dana"));
}

const THREE_PM_ON_THE_31ST: u64 = JANUARY_1 + HOUR;

fn d9() -> Vec<Who> {
    vec![
        robin().own(120),
        sam().at(Some(480)).own(50),
        priya().at(Some(480)).own(50),
        dana(THREE_PM_ON_THE_31ST),
    ]
}

#[test]
fn d9_the_common_offset_is_counted_by_plays_not_people() {
    assert!(!is_compared(&d9(), "Dana"));
    assert_eq!(cards(&d9(), "Robin").people, 3);
}

#[test]
fn d10_somebody_with_too_few_plays_still_has_a_say_in_it() {
    let house = [
        robin().own(60),
        sam().at(Some(480)).own(55),
        who(5, "Lee").at(Some(480)).own(49),
        dana(THREE_PM_ON_THE_31ST),
    ];
    assert!(is_compared(&house, "Dana"));
    assert!(!is_compared(&house, "Lee"));
    assert_eq!(cards(&house, "Robin").people, 3);
}

#[test]
fn d11_somebody_who_left_has_no_say_in_it() {
    let mut house = d9();
    house.push(who(6, "Alex").standing(|standing| standing.in_comparisons = false).at(Some(480)).own(200));
    assert!(!is_compared(&house, "Dana"));
}

#[test]
fn q3_a_start_of_29_seconds_has_no_say_in_the_common_offset() {
    let sam = sam().own(50).at(Some(480)).heard(200, &song("Short", &["Y"]), Some(29_999));
    assert!(!is_compared(&[robin().own(50), sam, dana(THREE_PM_ON_THE_31ST)], "Dana"));
}

#[test]
fn q3_a_play_outside_december_by_its_own_time_has_no_say_either() {
    let november = song("Before", &["Y"]);
    let mut sam = sam().own(50);
    for hour in 0..200 {
        sam = sam.start(&november, NOVEMBER_30 - hour * HOUR, Some(480), Some(100_000));
    }
    assert!(!is_compared(&[robin().own(50), sam, dana(THREE_PM_ON_THE_31ST)], "Dana"));
}

#[test]
fn q3_of_equal_counts_the_lower_offset() {
    let house = |sams| [robin().own(50), sam().at(Some(480)).own(sams), dana(THREE_PM_ON_THE_31ST)];
    assert!(is_compared(&house(50), "Dana"));
    // One less, and +10 h has it.
    let house = [robin().own(51), sam().at(Some(480)).own(50), dana(THREE_PM_ON_THE_31ST)];
    assert!(!is_compared(&house, "Dana"));
}

#[test]
fn q3_nobody_has_an_offset_so_utc() {
    let house = |last| [robin().at(None).own(50), dana(last)];
    assert!(is_compared(&house(JANUARY_1_UTC - 1), "Dana"));
    assert!(!is_compared(&house(JANUARY_1_UTC), "Dana"));
    assert!(is_compared(&house(DECEMBER_1_UTC), "Dana"));
    assert!(!is_compared(&house(DECEMBER_1_UTC - 1), "Dana"));
}

// ---- Who is compared ----------------------------------------------------------------------------

/// Priya, with 50 plays, is in: House A. Or out: Robin and Sam see exactly V3, and Priya nothing.
fn priya_is(compared: bool, change: impl FnOnce(&mut House)) {
    let mut house = House::a();
    change(&mut house);
    check_house(&house, if compared { "house_a" } else { "v3" });
}

#[test]
fn e1_recording_accepted() {
    priya_is(true, |house| house.person("priya").recording = "accepted".into());
}

#[test]
fn e2_recording_on() {
    priya_is(true, |house| house.person("priya").recording = "on".into());
}

#[test]
fn e3_recording_off() {
    priya_is(false, |house| house.person("priya").recording = "off".into());
}

#[test]
fn e4_recording_not_told() {
    priya_is(false, |house| house.person("priya").recording = "not_told".into());
}

#[test]
fn e5_left() {
    priya_is(false, |house| house.person("priya").in_comparisons = false);
}

#[test]
fn e6_account_switched_off() {
    priya_is(false, |house| house.person("priya").switched_on = false);
}

#[test]
fn e7_account_held() {
    priya_is(false, |house| house.person("priya").held = true);
}

/// A removed account is not there to be handed in, and its number has no answer.
#[test]
fn e8_account_removed() {
    let everybody = people_of(&House::a());
    let expected = house::expected("v3");
    let left: Vec<Who> =
        everybody.iter().filter(|(key, _)| key != "priya").map(|(_, who)| who.clone()).collect();
    let counted = together(&left);
    for (key, who) in &everybody {
        assert_eq!(written(&counted.answer(who.account)), expected[key], "{key}");
    }
}

#[test]
fn e9_forty_nine_counted_plays() {
    priya_is(false, |house| {
        let at = house.plays.iter().position(|play| play.person == "priya").unwrap();
        house.plays.remove(at);
    });
}

#[test]
fn e10_fifty_counted_plays() {
    let house = House::a();
    assert_eq!(song_plays(&house, "priya", counts_in_december).values().sum::<u64>(), 50);
    check_house(&house, "house_a");
}

#[test]
fn e11_history_deleted() {
    priya_is(false, |house| house.plays.retain(|play| play.person != "priya"));
}

/// Neither the notice nor the app somebody uses is among the facts that decide.
#[test]
fn e12_and_e13_the_older_notice_only_or_an_app_from_before_the_switch() {
    let house = House::a();
    let priya = house.people.iter().find(|person| person.key == "priya").unwrap();
    assert_eq!((priya.notice.as_str(), priya.recording.as_str()), ("older", "accepted"));
    let Standing { switched_on, held, recording, in_comparisons } = GOOD;
    assert!(may_be_compared(Standing { switched_on, held, recording, in_comparisons }));
    check_house(&house, "house_a");
}

/// Each fact alone keeps somebody out, before any play is read.
#[test]
fn may_be_compared_over_every_standing() {
    for switched_on in [false, true] {
        for held in [false, true] {
            for recording in [Recording::Accepted, Recording::On, Recording::Off, Recording::NotTold] {
                for in_comparisons in [false, true] {
                    let standing = Standing { switched_on, held, recording, in_comparisons };
                    let expected = switched_on
                        && !held
                        && in_comparisons
                        && [Recording::Accepted, Recording::On].contains(&recording);
                    assert_eq!(may_be_compared(standing), expected);
                    let name = Name::new("Robin").unwrap();
                    let person = Person::new(standing, AccountId::new(1).unwrap(), &name, None, &[]);
                    assert_eq!(person.is_some(), expected);
                }
            }
        }
    }
}

/// The two plays that House A puts exactly on an edge. Without either, Priya has 49.
#[test]
fn house_a_edges_each_make_priyas_fiftieth_play() {
    for edge in [("s1", DECEMBER_1), ("s12", 0)] {
        priya_is(false, |house| {
            let before = house.plays.len();
            house.plays.retain(|play| {
                !(play.person == "priya"
                    && play.song == edge.0
                    && if edge.1 == 0 { play.heard_ms == Some(30_000) } else { play.start_ms == edge.1 })
            });
            assert_eq!(house.plays.len(), before - 1);
        });
    }
}

#[test]
fn n1_none_or_one_compared_so_nothing_for_anybody() {
    assert_eq!(written(&together(&[]).answer(AccountId::new(1).unwrap())), r#"{"state":"none"}"#);
    let house = [robin().own(49), sam().own(49)];
    assert!(!is_compared(&house, "Robin") && !is_compared(&house, "Sam"));
    let house = [robin().own(50), sam().own(49)];
    assert!(!is_compared(&house, "Robin") && !is_compared(&house, "Sam"));
    let house = [robin().own(50), sam().own(50)];
    assert!(is_compared(&house, "Robin") && is_compared(&house, "Sam"));
}

// ---- Card 1 and card 2 --------------------------------------------------------------------------

#[test]
fn c1_house_a_three_people() {
    let everybody: Vec<Who> = people_of(&House::a()).into_iter().map(|(_, who)| who).collect();
    for (shown, share) in [("Robin", 41), ("Sam", 49), ("Priya", 10)] {
        let cards = cards(&everybody, shown);
        assert_eq!((cards.people, cards.share_percent), (3, share));
    }
}

/// Robin's and Sam's percent, for so many plays of so many milliseconds.
fn shares(robins: (u64, u32), sams: (u64, u32)) -> (u8, u8) {
    let any = |name: &str| song("Any", &[name]);
    let house = [
        robin().heard(robins.0, &any("Y"), Some(robins.1)),
        sam().heard(sams.0, &any("Z"), Some(sams.1)),
    ];
    (cards(&house, "Robin").share_percent, cards(&house, "Sam").share_percent)
}

#[test]
fn c2_1_never_0_and_never_100() {
    assert_eq!(shares((50, 30_000), (300, 1_800_000)), (1, 99));
}

#[test]
fn c2_2_equal_time() {
    assert_eq!(shares((50, 60_000), (50, 60_000)), (50, 50));
}

#[test]
fn c2_3_half_a_percent_goes_up_for_both() {
    assert_eq!(shares((50, 81_000), (50, 119_000)), (41, 60));
}

#[test]
fn c2_4_three_thirds_are_not_adjusted_to_100() {
    let house = [robin().own(50), sam().own(50), priya().own(50)];
    for shown in ["Robin", "Sam", "Priya"] {
        assert_eq!(cards(&house, shown).share_percent, 33);
    }
}

// ---- Joining artist names -----------------------------------------------------------------------

#[test]
fn j1_old_plays_belong_to_the_artist_whose_only_name_it_is() {
    let everybody: Vec<Who> = people_of(&House::a()).into_iter().map(|(_, who)| who).collect();
    let robin = cards(&everybody, "Robin");
    assert_eq!(top_listener(&robin), Some(("Paper Harbour", Some("ar2"))), "Juniper Static is a tie, 24 and 24");
    assert_eq!(shared(&robin), Some(("Sam", "Juniper Static")));
    assert_eq!(closest(&robin), Some(("Sam", 66)));
}

#[test]
fn j2_joining_ignores_capitals_and_outer_spaces() {
    let mut everybody: Vec<Who> = people_of(&House::a()).into_iter().map(|(_, who)| who).collect();
    let sam = everybody.iter_mut().find(|who| who.shown.as_str() == "Sam").unwrap();
    for play in sam.plays.iter_mut().filter(|play| play.artists.is_empty()) {
        play.artist = " juniper static ".into();
    }
    let robin = cards(&everybody, "Robin");
    assert_eq!(top_listener(&robin), Some(("Paper Harbour", Some("ar2"))));
    assert_eq!(shared(&robin), Some(("Sam", "Juniper Static")));
    assert_eq!(closest(&robin), Some(("Sam", 66)));
}

fn echo(id: &str) -> Song {
    song("An echo", &["Echo"]).id(&format!("echo-{id}")).credited(id, "Echo")
}

#[test]
fn j3_a_name_of_two_artists_is_joined_to_neither() {
    let house = [
        robin().plays(10, &echo("ar20")).own(50),
        sam().plays(6, &echo("old").old_form("Echo")).own(50),
        priya().plays(5, &echo("ar21")).own(50),
    ];
    for shown in ["Robin", "Sam", "Priya"] {
        let cards = cards(&house, shown);
        assert_eq!((top_listener(&cards), shared(&cards), closest(&cards)), (None, None, None), "{shown}");
    }
}

#[test]
fn j4_an_artist_nobody_has_an_id_for() {
    let dust = song("Dust", &["Dust Choir"]).old_form("Dust Choir");
    let house = [robin().plays(6, &dust).own(50), sam().plays(2, &dust).own(50)];
    let cards = cards(&house, "Robin");
    assert_eq!(top_listener(&cards), Some(("Dust Choir", None)));
    let text = written(&answer(&house, "Robin"));
    assert!(text.contains(r#""top_listener":{"artist":"Dust Choir","artist_id":null}"#));
}

#[test]
fn j5_where_a_persons_own_page_and_the_comparison_differ() {
    let house = [
        robin().plays(5, &echo("ar20")).own(50),
        sam().plays(2, &echo("ar20")).plays(6, &echo("old").old_form("Echo")).own(50),
        priya().plays(3, &echo("ar21")).own(50),
    ];
    let page = lookback::tally(&house[1].plays, december::query(EAST), None, 0, Some(EAST));
    assert_eq!((page.artists[1].name.as_str(), page.artists[1].plays), ("Echo", 8), "Sam's own page");

    let (robin, sam) = (cards(&house, "Robin"), cards(&house, "Sam"));
    assert_eq!(top_listener(&robin), Some(("Echo", Some("ar20"))));
    assert_eq!(top_listener(&sam), None);
    assert_eq!(shared(&robin), Some(("Sam", "Echo")));
    assert_eq!(shared(&sam), Some(("Robin", "Echo")));
    assert_eq!(closest(&robin), Some(("Sam", 4)));
    assert_eq!(closest(&sam), Some(("Robin", 4)));
}

#[test]
fn j6_the_spelling_on_the_most_compared_plays() {
    let lanes = |name| song("Any", &["X"]).credited("ar30", name);
    let house = [robin().plays(10, &lanes("The Lanes")).own(50), sam().plays(4, &lanes("the lanes")).own(50)];
    assert_eq!(top_listener(&cards(&house, "Robin")), Some(("The Lanes", Some("ar30"))));
    // N3: card 4 keeps the spelling of the viewer's own page.
    assert_eq!(shared(&cards(&house, "Robin")), Some(("Sam", "The Lanes")));
    assert_eq!(shared(&cards(&house, "Sam")), Some(("Robin", "the lanes")));

    // The most plays, not the viewer's own spelling; and of equals the first in name order.
    let others = |sams, priyas| {
        [
            robin().plays(10, &lanes("the lanes")).own(50),
            sam().plays(sams, &lanes("The Lanes")).own(50),
            priya().plays(priyas, &lanes("The Lanes")).own(50),
        ]
    };
    assert_eq!(top_listener(&cards(&others(6, 5), "Robin")), Some(("The Lanes", Some("ar30"))));
    assert_eq!(top_listener(&cards(&others(5, 5), "Robin")), Some(("The Lanes", Some("ar30"))));
    assert_eq!(top_listener(&cards(&others(5, 4), "Robin")), Some(("the lanes", Some("ar30"))));
}

/// Two rows of one page can be one artist here: old plays under two spellings. The higher
/// place counts.
#[test]
fn two_rows_of_a_page_that_are_one_artist_count_by_the_higher_place() {
    let dust = |name| song("Dust", &["Dust Choir"]).old_form(name);
    let house = [
        robin().plays(12, &dust("Dust Choir")).plays(11, &dust("dust choir")).plays(20, &song("Any", &["Y"])).own(50),
        sam().plays(30, &song("Any", &["Y"])).plays(20, &dust("DUST CHOIR")).own(50),
    ];
    // Y is 1 + 1; Dust Choir is 2 + 2 or 3 + 2.
    assert_eq!(shared(&cards(&house, "Robin")), Some(("Sam", "Y")));
    let without_y = [house[0].clone(), {
        let mut sam = house[1].clone();
        sam.plays.retain(|play| play.artist != "Y");
        sam.own(80)
    }];
    assert_eq!(shared(&cards(&without_y, "Robin")), Some(("Sam", "Dust Choir")));
}

/// A play that says nothing about its artist is still a play and still listening.
#[test]
fn a_play_with_no_artist_counts_and_is_nobodys_artist() {
    let nameless = song("Unlabelled", &["X"]).old_form("");
    let blank = song("Unlabelled, too", &["X"]).old_form("  ");
    let house = [
        robin().plays(30, &nameless).plays(10, &blank).own(50),
        sam().plays(30, &nameless).plays(10, &blank).own(50),
    ];
    let cards = cards(&house, "Robin");
    assert_eq!((cards.people, cards.share_percent), (2, 50));
    assert_eq!((top_listener(&cards), shared(&cards), closest(&cards)), (None, None, None));
    assert_eq!(server_song_of(&cards), Some(("Unlabelled", "")));
}

// ---- Card 3 -------------------------------------------------------------------------------------

/// Robin and Sam, each with so many plays of each artist.
fn two(robins: &[(&str, u64)], sams: &[(&str, u64)]) -> [Who; 2] {
    let fill = |mut who: Who, plays: &[(&str, u64)]| {
        for (artist, count) in plays {
            who = who.plays(*count, &song("Any", &[artist]));
        }
        who.own(100)
    };
    [fill(robin(), robins), fill(sam(), sams)]
}

#[test]
fn c3_1_strictly_the_most_and_five() {
    assert_eq!(top_listener(&cards(&two(&[("X", 5)], &[("X", 4)]), "Robin")), Some(("X", Some("id-X"))));
}

#[test]
fn c3_2_under_five() {
    assert_eq!(top_listener(&cards(&two(&[("X", 4)], &[("X", 3)]), "Robin")), None);
}

#[test]
fn c3_3_a_tie_goes_on_to_the_next_artist() {
    let house = two(&[("X", 10), ("Y", 6)], &[("X", 10), ("Y", 2)]);
    assert_eq!(top_listener(&cards(&house, "Robin")), Some(("Y", Some("id-Y"))));
}

#[test]
fn c3_4_only_ties() {
    let house = two(&[("X", 10), ("Y", 5)], &[("X", 10), ("Y", 5)]);
    assert_eq!(top_listener(&cards(&house, "Robin")), None);
    assert_eq!(top_listener(&cards(&house, "Sam")), None);
}

#[test]
fn c3_5_a_tie_at_the_top_of_three() {
    let x = song("Any", &["X"]);
    let house = [robin().plays(8, &x).own(50), sam().plays(8, &x).own(50), priya().plays(2, &x).own(50)];
    for shown in ["Robin", "Sam", "Priya"] {
        assert_eq!(top_listener(&cards(&house, shown)), None, "{shown}");
    }
}

#[test]
fn c3_6_starts_under_30_seconds_are_not_plays() {
    let x = song("Any", &["X"]);
    let house = [robin().plays(10, &x).own(50), sam().heard(3, &x, Some(10_000)).own(50)];
    assert_eq!(top_listener(&cards(&house, "Robin")), None);
}

#[test]
fn c3_7_whole_plays_not_halves() {
    let house = [
        robin().plays(6, &song("A duet", &["X", "Y"])).own(50),
        sam().plays(5, &song("Alone", &["X"])).own(50),
    ];
    assert_eq!(top_listener(&cards(&house, "Robin")), Some(("X", Some("id-X"))));
}

#[test]
fn c3_8_past_the_ten_artists_of_the_page() {
    let mut robin = robin();
    for number in 0..10 {
        robin = robin.plays(6, &song("Any", &[&format!("Own artist {number}")]));
    }
    let x = song("Any", &["X"]);
    let house = [robin.plays(5, &x), sam().plays(1, &x).own(50)];
    assert_eq!(top_listener(&cards(&house, "Robin")), Some(("X", Some("id-X"))));
}

#[test]
fn c3_the_most_played_first_then_by_name_as_on_the_page() {
    let house = two(&[("Birch", 9), ("Cedar", 9), ("Aster", 8)], &[("Birch", 1), ("Cedar", 1), ("Aster", 1)]);
    assert_eq!(top_listener(&cards(&house, "Robin")), Some(("Birch", Some("id-Birch"))));
}

// ---- Card 4 -------------------------------------------------------------------------------------

#[test]
fn c4_1_the_same_places_so_by_the_persons_name() {
    let x = song("Any", &["X"]);
    let house = [robin().plays(30, &x).own(50), sam().plays(30, &x).own(50), priya().plays(30, &x).own(50)];
    assert_eq!(shared(&cards(&house, "Robin")), Some(("Priya", "X")));
}

#[test]
fn c4_2_a_sixth_place_is_not_in_the_top_five() {
    let ladder = |mut who: Who, above: usize| {
        for number in 0..above {
            let artist = format!("{} {number}", who.shown.as_str());
            who = who.plays(10, &song("Any", &[&artist]));
        }
        who.plays(9, &song("Any", &["X"]))
    };
    let house = |sams| [ladder(robin(), 4).own(50), ladder(sam(), sams)];
    // Robin's fiftieth play is one of an artist far down, so X is the fifth.
    assert_eq!(shared(&cards(&house(5), "Robin")), None);
    assert_eq!(shared(&cards(&[ladder(robin(), 5), ladder(sam(), 5)], "Robin")), None);
    let fifth = [ladder(robin(), 4).own(50), ladder(sam(), 4).own(50)];
    assert_eq!(shared(&cards(&fifth, "Robin")), Some(("Sam", "X")));
}

#[test]
fn c4_3_equal_sums_go_by_the_viewers_own_higher_place() {
    let everybody: Vec<Who> = people_of(&House::a()).into_iter().map(|(_, who)| who).collect();
    assert_eq!(shared(&cards(&everybody, "Priya")), Some(("Robin", "Old Copper")));
}

/// In C4-3 the name would choose the same person as the place does. Here it would not: Sam
/// shares Robin's first artist (1 + 3), Priya Robin's second (2 + 2).
#[test]
fn c4_3_the_own_higher_place_comes_before_the_name() {
    let [x, y, other] = ["X", "Y", "Z"].map(|artist| song("Any", &[artist]));
    let house = [
        robin().plays(30, &x).plays(20, &y),
        sam().plays(20, &other).own(40).plays(10, &x),
        priya().plays(20, &y).own(50),
    ];
    assert_eq!(shared(&cards(&house, "Robin")), Some(("Sam", "X")));
}

#[test]
fn c4_4_each_top_five_is_that_persons_own_pages() {
    let house = House::a().v2_alex_joins().v5_lee_reaches_fifty();
    let everybody: Vec<Who> = people_of(&house).into_iter().map(|(_, who)| who).collect();
    let counted = together(&everybody);
    assert_eq!(counted.people.len(), 5);
    for person in &counted.people {
        let who = everybody.iter().find(|who| who.account == person.account).unwrap();
        // The page is asked with the device's own offset, and the person's usual one is found.
        let page = lookback::tally(&who.plays, december::query(0), None, 0, None);
        let first: Vec<&str> = page.artists.iter().take(5).map(|row| row.name.as_str()).collect();
        let top: Vec<&str> = person.top.iter().map(|artist| artist.name.as_str()).collect();
        assert_eq!(top, first);
        assert!(person.top.iter().zip(1..).all(|(artist, place)| artist.place == place));
    }
    let robin: Vec<&str> = counted.people[0].top.iter().map(|artist| artist.name.as_str()).collect();
    assert_eq!(robin, ["Juniper Static", "Paper Harbour", "The Low Tides", "Old Copper", "Marrow Lane"]);
}

#[test]
fn c4_5_names_in_order_whatever_their_capitals() {
    let x = song("Any", &["X"]);
    let house = [
        robin().plays(30, &x).own(50),
        who(2, "Bea").plays(30, &x).own(50),
        who(3, "alex").plays(30, &x).own(50),
    ];
    assert_eq!(shared(&cards(&house, "Robin")), Some(("alex", "X")));
}

// ---- Card 5 -------------------------------------------------------------------------------------

#[test]
fn c5_1_more_people_decide_equal_plays() {
    let (aster, birch) = (song("Aster", &["X"]), song("Birch", &["Y"]));
    let house = [
        robin().plays(5, &aster).plays(4, &birch).own(50),
        sam().plays(5, &aster).plays(3, &birch).own(50),
        priya().plays(3, &birch).own(50),
    ];
    assert_eq!(server_song_of(&cards(&house, "Robin")), Some(("Birch", "Y")));
}

#[test]
fn c5_2_then_more_time() {
    let everybody: Vec<Who> =
        people_of(&House::a().v1_sam_leaves()).into_iter().map(|(_, who)| who).collect();
    assert_eq!(server_song_of(&cards(&everybody, "Robin")), Some(("Glass Lantern", "Juniper Static")));
}

/// In V1 the title would choose the same song as the time does. Here it would not.
#[test]
fn c5_2_time_comes_before_the_title() {
    let (aster, birch) = (song("Aster", &["X"]), song("Birch", &["Y"]));
    let play = |who: Who| who.plays(5, &aster).heard(5, &birch, Some(101_000)).own(50);
    assert_eq!(server_song_of(&cards(&[play(robin()), play(sam())], "Robin")), Some(("Birch", "Y")));
}

/// Two songs with the same plays, people and time.
fn even(first: &Song, second: &Song) -> [Who; 2] {
    [robin().plays(5, first).plays(5, second).own(50), sam().plays(5, first).plays(5, second).own(50)]
}

#[test]
fn c5_3_then_the_title() {
    let (aster, birch) = (song("Aster", &["Y"]).id("2"), song("Birch", &["X"]).id("1"));
    assert_eq!(server_song_of(&cards(&even(&birch, &aster), "Robin")), Some(("Aster", "Y")));
}

#[test]
fn c5_4_a_song_only_one_person_played_is_not_the_servers() {
    let both = song("Both", &["Y"]);
    let house = [
        robin().plays(40, &song("Solo", &["X"])).plays(1, &both).own(50),
        sam().plays(1, &both).own(50),
    ];
    assert_eq!(server_song_of(&cards(&house, "Robin")), Some(("Both", "Y")));
}

#[test]
fn c5_5_a_start_is_not_a_play() {
    let almost = song("Almost", &["X"]);
    let house = [robin().plays(20, &almost).own(50), sam().heard(1, &almost, Some(29_999)).own(50)];
    assert_eq!(server_song_of(&cards(&house, "Robin")), None);
}

#[test]
fn c5_6_copies_are_separate_songs_here() {
    let copy = |id| song("One recording", &["X"]).id(id).recording("rec-1");
    let both = song("Both", &["Y"]);
    let house = [
        robin().plays(10, &copy("a")).plays(2, &both).own(50),
        sam().plays(10, &copy("b")).plays(1, &both).own(50),
    ];
    assert_eq!(server_song_of(&cards(&house, "Robin")), Some(("Both", "Y")));
}

#[test]
fn c5_7_then_the_artist_and_then_the_lower_id() {
    let (by_x, by_y) = (song("Aster", &["X"]).id("2"), song("Aster", &["Y"]).id("1"));
    assert_eq!(server_song_of(&cards(&even(&by_y, &by_x), "Robin")), Some(("Aster", "X")));
    let (first, second) = (song("Aster", &["X"]).id("1"), song("Aster", &["X"]).id("2"));
    let cards = cards(&even(&second, &first), "Robin");
    assert_eq!(cards.server_song.unwrap().song_id, "1");
}

/// "aster" is before "Birch", though capitals come first letter for letter.
#[test]
fn c5_8_the_title_and_the_artist_go_by_name_whatever_their_capitals() {
    let (aster, birch) = (song("aster", &["Y"]).id("2"), song("Birch", &["X"]).id("1"));
    assert_eq!(server_song_of(&cards(&even(&birch, &aster), "Robin")), Some(("aster", "Y")));
    let (by_xeno, by_yarrow) = (song("Aster", &["xeno"]).id("2"), song("Aster", &["Yarrow"]).id("1"));
    assert_eq!(server_song_of(&cards(&even(&by_yarrow, &by_xeno), "Robin")), Some(("Aster", "xeno")));
}

/// One song under two spellings of its title and artist.
fn spelled(title: &str, artist: &str) -> Song {
    song(LANTERN, &["X"]).id("1").titled(title).credited("ar30", artist)
}

/// Shown as on the most of everybody's plays, not as on the viewer's own; of equals, the first
/// in name order.
#[test]
fn c5_9_shown_in_the_spelling_on_the_most_plays() {
    let (small, large) = (spelled("glass lantern", "the lanes"), spelled("Glass Lantern", "The Lanes"));
    let house = |first: &Song, second: &Song, priyas: u64| {
        [
            robin().plays(5, first).own(50),
            sam().plays(4, second).own(50),
            priya().plays(priyas, second).own(50),
        ]
    };
    let shown = |house: &[Who]| {
        let song = cards(house, "Robin").server_song.unwrap();
        (song.title, song.artist)
    };
    let as_in = |song: &Song| (song.title.clone(), song.artist.clone());
    assert_eq!(shown(&house(&small, &large, 2)), as_in(&large));
    assert_eq!(shown(&house(&large, &small, 2)), as_in(&small));
    assert_eq!(shown(&house(&small, &large, 1)), as_in(&large));
    assert_eq!(shown(&house(&large, &small, 1)), as_in(&large));
}

// ---- Card 6 -------------------------------------------------------------------------------------

const LANTERN: &str = "Glass Lantern";

fn lantern() -> Song {
    song(LANTERN, &["Juniper Static"]).id("r")
}

/// Whether Robin's song is one only Robin played, when Sam also has these starts.
fn only_robins(robins: &Song, sams: impl FnOnce(Who) -> Who) -> bool {
    let house = [robin().plays(10, robins).own(50), sams(sam()).own(50)];
    let cards = cards(&house, "Robin");
    let named = only(&cards).contains(&(robins.title.as_str(), 10));
    assert_eq!(cards.only_you.unwrap().songs, if named { 2 } else { 1 });
    named
}

#[test]
fn c6_1_the_same_song_counted() {
    assert!(!only_robins(&lantern(), |sam| sam.plays(1, &lantern())));
}

#[test]
fn c6_2_the_same_song_for_a_second() {
    assert!(!only_robins(&lantern(), |sam| sam.heard(1, &lantern(), Some(1_000))));
}

#[test]
fn c6_3_the_same_song_time_unknown() {
    assert!(!only_robins(&lantern(), |sam| sam.heard(1, &lantern(), None)));
}

#[test]
fn c6_4_another_copy_by_recording_id() {
    let copy = lantern().id("other").titled("Another title").recording("rec-1");
    assert!(!only_robins(&lantern().recording("rec-1"), |sam| sam.heard(1, &copy, Some(1_000))));
}

#[test]
fn c6_5_another_copy_by_title_and_artist() {
    assert!(!only_robins(&lantern(), |sam| sam.heard(1, &lantern().id("other"), Some(1_000))));
}

#[test]
fn c6_6_different_recording_ids_and_the_same_title_and_artist() {
    let copy = lantern().id("other").recording("rec-2");
    assert!(!only_robins(&lantern().recording("rec-1"), |sam| sam.heard(1, &copy, Some(1_000))));
}

#[test]
fn c6_7_the_same_title_by_another_artist() {
    assert!(only_robins(&lantern(), |sam| sam.plays(1, &song(LANTERN, &["Someone Else"]))));
}

#[test]
fn c6_8_a_start_on_30_november() {
    let last_minute = DECEMBER_1 - 60_000;
    assert!(only_robins(&lantern(), |sam| sam.start(&lantern(), last_minute, Some(EAST), Some(100_000))));
    // A minute later is December.
    assert!(!only_robins(&lantern(), |sam| sam.start(&lantern(), DECEMBER_1, Some(EAST), Some(100_000))));
}

#[test]
fn c6_9_somebody_who_is_not_compared() {
    let alex = who(4, "Alex").standing(|standing| standing.in_comparisons = false).plays(60, &lantern());
    let lee = who(5, "Lee").plays(49, &lantern());
    let house = [robin().plays(10, &lantern()).own(50), sam().own(50), alex, lee];
    assert!(only(&cards(&house, "Robin")).contains(&(LANTERN, 10)));
}

#[test]
fn c6_10_capitals_and_outer_spaces_are_ignored() {
    let copy = lantern().id("other").titled(" glass LANTERN ").old_form("juniper static");
    assert!(!only_robins(&lantern(), |sam| sam.heard(1, &copy, Some(1_000))));
}

#[test]
fn c6_13_a_space_inside_is_not() {
    let copy = lantern().id("other").titled("Glass  Lantern");
    assert!(only_robins(&lantern(), |sam| sam.heard(1, &copy, Some(1_000))));
}

/// Robin's plays of each of these, and nothing else of Robin's is only Robin's.
fn robins_copies(copies: &[(&Song, u64)], sams: Option<&Song>) -> Cards {
    let common = song("Common", &["Z"]);
    let mut robin = robin().plays(50, &common);
    for (copy, plays) in copies {
        robin = robin.plays(*plays, copy);
    }
    let mut sam = sam().plays(50, &common);
    if let Some(copy) = sams {
        sam = sam.heard(1, copy, Some(1_000));
    }
    cards(&[robin, sam], "Robin")
}

#[test]
fn c6_11_two_copies_of_ones_own_are_one_song() {
    let copy = |id, title| lantern().id(id).titled(title).recording("rec-1");
    let (three, two) = (copy("b", "The one with three"), copy("a", "The one with two"));
    let cards = robins_copies(&[(&three, 3), (&two, 2)], None);
    assert_eq!(cards.only_you.as_ref().unwrap().songs, 1);
    assert_eq!(only(&cards), [("The one with three", 5)]);
    assert_eq!(cards.only_you.unwrap().top[0].song_id, "b");
    // N2: a tie goes to the lower id.
    let cards = robins_copies(&[(&three, 2), (&two, 2)], None);
    assert_eq!(cards.only_you.unwrap().top[0].song_id, "a");
}

#[test]
fn c6_14_somebody_else_started_one_of_the_two() {
    let copy = |id, title| lantern().id(id).titled(title).recording("rec-1");
    let (first, second) = (copy("a", "One title"), copy("b", "Another title"));
    assert_eq!(robins_copies(&[(&first, 3), (&second, 2)], Some(&first)).only_you, None);
    assert_eq!(robins_copies(&[(&first, 3), (&second, 2)], Some(&second)).only_you, None);
}

/// One song under two spellings is one, shown in the one on the most of the viewer's plays; of
/// equals, the first in name order.
#[test]
fn c6_15_shown_in_the_spelling_on_the_most_plays() {
    let (small, large) = (spelled("glass lantern", "the lanes"), spelled("Glass Lantern", "The Lanes"));
    for (smalls, larges, shown) in [(2, 3, &large), (3, 2, &small), (2, 2, &large)] {
        let only = robins_copies(&[(&small, smalls), (&large, larges)], None).only_you.unwrap();
        let top: Vec<_> = only.top.iter().map(|song| (song.title.as_str(), song.artist.as_str(), song.plays)).collect();
        assert_eq!(top, [(shown.title.as_str(), shown.artist.as_str(), smalls + larges)]);
    }
}

#[test]
fn c6_12_nothing_left_so_no_card() {
    let house = [robin().plays(50, &lantern()), sam().plays(50, &lantern())];
    assert_eq!(cards(&house, "Robin").only_you, None);
}

/// Q4: the first and second share a recording id, the second and third a title and artist.
#[test]
fn a_chain_of_copies_is_one_song_in_any_order() {
    let first = lantern().id("c").titled("First title").recording("rec-1");
    let second = lantern().id("a").recording("rec-1");
    let third = lantern().id("b");
    for order in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
        let copies = [(&first, 3), (&second, 2), (&third, 1)];
        let copies = order.map(|place| copies[place]);
        let cards = robins_copies(&copies, None);
        assert_eq!(cards.only_you.as_ref().unwrap().songs, 1);
        assert_eq!(only(&cards), [("First title", 6)]);
        assert_eq!(robins_copies(&copies, Some(&third)).only_you, None);
    }
    // The one in the middle holds the chain even if Robin only started it.
    let house = |sams: &Song| {
        let common = song("Common", &["Z"]);
        [
            robin().plays(50, &common).plays(3, &first).heard(1, &second, Some(1_000)).plays(1, &third),
            sam().plays(50, &common).heard(1, sams, Some(1_000)),
        ]
    };
    assert_eq!(only(&cards(&house(&song("Common", &["Z"])), "Robin")), [("First title", 4)]);
    assert_eq!(cards(&house(&third), "Robin").only_you, None);
}

#[test]
fn an_empty_title_artist_or_recording_id_matches_nothing() {
    let no_title = |id| lantern().id(id).titled("");
    assert!(only_robins(&no_title("r"), |sam| sam.plays(1, &no_title("other"))));
    let blank_title = |id| lantern().id(id).titled("  ");
    let house = [robin().plays(10, &blank_title("r")).own(50), sam().plays(1, &blank_title("other")).own(50)];
    assert_eq!(cards(&house, "Robin").only_you.unwrap().songs, 2);
    let no_artist = |id| lantern().id(id).old_form("");
    assert!(only_robins(&no_artist("r"), |sam| sam.plays(1, &no_artist("other"))));
    let no_recording = |id, title| lantern().id(id).titled(title).recording("");
    assert!(only_robins(&no_recording("r", "One"), |sam| sam.plays(1, &no_recording("other", "Two"))));
}

#[test]
fn c6_in_the_order_of_the_page_and_five_at_most() {
    let named = |title: &str| song(title, &["X"]);
    let everything = ["elm", "Fir", "Ash", "Beech", "Cedar", "Dogwood"].map(named);
    let copies: Vec<(&Song, u64)> = everything.iter().map(|song| (song, 2)).collect();
    let cards = robins_copies(&copies, None);
    assert_eq!(cards.only_you.as_ref().unwrap().songs, 6);
    let titles: Vec<&str> = only(&cards).into_iter().map(|(title, _)| title).collect();
    let mut robin = robin();
    for (song, plays) in &copies {
        robin = robin.plays(*plays, song);
    }
    let page = lookback::tally(&robin.plays, december::query(EAST), None, 0, Some(EAST));
    let first: Vec<&str> = page.songs.iter().take(5).map(|row| row.name.as_str()).collect();
    assert_eq!(titles, first);
}

// ---- Card 7 -------------------------------------------------------------------------------------

#[test]
fn c7_1_one_duet_and_nothing_else() {
    let duet = song("A duet", &["X", "Y"]);
    let house = [robin().plays(50, &duet), sam().plays(50, &duet)];
    assert_eq!(closest(&cards(&house, "Robin")), Some(("Sam", 99)));
}

#[test]
fn c7_2_identical_plays() {
    let everything = [song("One", &["X"]), song("Two", &["Y"]), song("Three", &["X", "Z"])];
    let play = |mut who: Who| {
        for (song, plays) in everything.iter().zip([31, 17, 8]) {
            who = who.plays(plays, song);
        }
        who
    };
    let house = [play(robin()), play(sam())];
    assert_eq!(closest(&cards(&house, "Robin")), Some(("Sam", 99)));
}

#[test]
fn c7_3_a_song_by_two_is_half_for_each() {
    let house = [
        robin().plays(30, &song("A duet", &["X", "Y"])).own(60),
        sam().plays(30, &song("Alone", &["X"])).own(60),
    ];
    assert_eq!(closest(&cards(&house, "Robin")), Some(("Sam", 25)));
}

#[test]
fn c7_4_a_song_by_three() {
    let trio = song("A trio", &["X", "Y", "Z"]);
    let house = [robin().plays(50, &trio), sam().plays(50, &trio)];
    assert_eq!(closest(&cards(&house, "Robin")), Some(("Sam", 99)));
}

/// Robin has one play of X among so many; Sam 50 of X in 100.
fn one_play_of_x_in(total: u64) -> Cards {
    let x = song("Any", &["X"]);
    cards(&[robin().plays(1, &x).own(total), sam().plays(50, &x).own(100)], "Robin")
}

#[test]
fn c7_5_half_a_percent() {
    assert_eq!(closest(&one_play_of_x_in(200)), None);
}

#[test]
fn c7_6_under_1_percent_before_rounding() {
    assert_eq!(closest(&one_play_of_x_in(101)), None);
}

#[test]
fn c7_7_exactly_1_percent() {
    assert_eq!(closest(&one_play_of_x_in(100)), Some(("Sam", 1)));
}

/// Robin X 10, Y 20, Z 30 of 100. One of the others has Z 30, the other X 10 and Y 20.
fn exact_tie(with_z: Who, with_x_and_y: Who) -> Option<(String, u8)> {
    let [x, y, z] = ["X", "Y", "Z"].map(|artist| song("Any", &[artist]));
    let house = [
        robin().plays(10, &x).plays(20, &y).plays(30, &z).own(100),
        with_z.plays(30, &z).own(100),
        with_x_and_y.plays(10, &x).plays(20, &y).own(100),
    ];
    closest(&cards(&house, "Robin")).map(|(person, percent)| (person.to_owned(), percent))
}

#[test]
fn c7_8_an_exact_tie_goes_by_name() {
    assert_eq!(exact_tie(priya(), sam()), Some(("Priya".into(), 30)));
}

#[test]
fn c7_9_and_the_other_way_round() {
    assert_eq!(exact_tie(sam(), priya()), Some(("Priya".into(), 30)));
}

#[test]
fn c7_10_the_closest_is_judged_on_the_exact_figure() {
    let x = song("Any", &["X"]);
    let house = [robin().plays(125, &x), sam().plays(78, &x).own(125), priya().plays(77, &x).own(125)];
    assert_eq!(closest(&cards(&house, "Robin")), Some(("Sam", 62)));
}

#[test]
fn c7_11_half_a_percent_goes_up() {
    let x = song("Any", &["X"]);
    let house = [robin().plays(200, &x), sam().plays(125, &x).own(200)];
    assert_eq!(closest(&cards(&house, "Robin")), Some(("Sam", 63)));
}

#[test]
fn c7_12_names_in_order_whatever_their_capitals() {
    let x = song("Any", &["X"]);
    let house = [
        robin().plays(30, &x).own(100),
        who(2, "Bea").plays(30, &x).own(100),
        who(3, "alex").plays(30, &x).own(100),
    ];
    assert_eq!(closest(&cards(&house, "Robin")), Some(("alex", 30)));
}

#[test]
fn c7_13_an_artist_credited_twice_has_one_share() {
    let mut twice = song("A duet", &["X", "Y"]);
    twice.credits.insert(1, twice.credits[0].clone());
    let house = [robin().plays(50, &twice), sam().plays(50, &song("Alone", &["X"]))];
    assert_eq!(closest(&cards(&house, "Robin")), Some(("Sam", 50)));
    assert_eq!(top_listener(&cards(&[house[0].clone(), sam().plays(49, &twice).own(50)], "Robin")), Some(("X", Some("id-X"))));
}

/// The one closest is chosen across people with different numbers of plays.
#[test]
fn c7_shares_are_of_each_persons_own_plays() {
    let x = song("Any", &["X"]);
    // Sam has more plays of X, Priya the larger share.
    let house = [robin().plays(100, &x), sam().plays(90, &x).own(300), priya().plays(40, &x).own(100)];
    assert_eq!(closest(&cards(&house, "Robin")), Some(("Priya", 40)));
}

/// 32 artists on every play and 100,000 plays each: every product fits. Checked at a hundred
/// million plays too, which is what the comment in `closest` says.
#[test]
fn c7_the_largest_numbers_fit() {
    assert!((1..=32).all(|artists| WHOLE_PLAY % artists == 0));
    for plays in [100_000u64, 100_000_000] {
        let share = u128::from(plays) * WHOLE_PLAY / 32;
        let person = |number, shown: &str| Compared {
            account: AccountId::new(number).unwrap(),
            shown: Name::new(shown).unwrap(),
            plays,
            heard_ms: plays * 604_800_000,
            top: Vec::new(),
            only_you: None,
        };
        let artist = |number: u32| Artist {
            id: Some(format!("ar{number}")),
            shown: format!("Artist {number}"),
            by: (0..3).map(|person| (person, (plays, share))).collect(),
        };
        let counted = Counted {
            people: vec![person(1, "Robin"), person(2, "Sam"), person(3, "Priya")],
            artists: (0..32).map(artist).collect(),
            server_song: None,
        };
        let Answer::Ready(cards) = counted.answer(AccountId::new(1).unwrap()) else { panic!("compared") };
        assert_eq!((cards.share_percent, closest(&cards)), (33, Some(("Priya", 99))));
    }
}

// ---- How many -----------------------------------------------------------------------------------

#[test]
fn n2_and_n3_two_and_three() {
    let count = |house: &House| {
        let everybody: Vec<Who> = people_of(house).into_iter().map(|(_, who)| who).collect();
        cards(&everybody, "Robin").people
    };
    assert_eq!((count(&House::a().v1_sam_leaves()), count(&House::a())), (2, 3));
}

#[test]
fn n8_eight_people_and_still_one_name_a_card() {
    let names = ["Ada", "Ben", "Cal", "Dot", "Eli", "Fay", "Gus", "Hal"];
    let common = song("Common Ground", &["X"]);
    let everybody: Vec<Who> = names
        .iter()
        .zip(1..)
        .map(|(name, number)| {
            let mut who = who(number, name).plays(number, &common).own(50);
            for play in who.plays.iter_mut().filter(|_| *name == "Ada") {
                play.heard_ms = Some(200_000);
            }
            who
        })
        .collect();
    let next = ["Ben", "Cal", "Dot", "Eli", "Fay", "Gus", "Hal", "Gus"];
    let match_percent = [2, 4, 6, 8, 10, 12, 14, 14];
    for (place, name) in names.into_iter().enumerate() {
        let cards = cards(&everybody, name);
        assert_eq!(cards.people, 8);
        assert_eq!(cards.share_percent, if name == "Ada" { 22 } else { 11 });
        assert_eq!(top_listener(&cards), (name == "Hal").then_some(("X", Some("id-X"))), "{name}");
        assert_eq!(shared(&cards), Some((if name == "Ada" { "Ben" } else { "Ada" }, "X")), "{name}");
        assert_eq!(server_song_of(&cards), Some(("Common Ground", "X")));
        assert_eq!(only(&cards), [(format!("Own song of {name}").as_str(), 49 - place as u64)]);
        assert_eq!(closest(&cards), Some((next[place], match_percent[place])), "{name}");
    }
}

// ---- The request, and the first of January ------------------------------------------------------

fn head() -> RequestHead {
    RequestHead { speaks: SPEAKS, restore: 8 }
}

#[test]
fn s1_and_s2_no_answer_before_14_00_utc_on_the_first_of_january() {
    assert_eq!(JANUARY_1_UTC + 14 * HOUR, 1_798_812_000_000);
    assert!(!may_be_answered(Period::December2026, 0));
    assert!(!may_be_answered(Period::December2026, 1_798_812_000_000 - 1), "13:59:59.999");
    assert!(may_be_answered(Period::December2026, 1_798_812_000_000), "14:00:00.000");
}

/// Where the server looks for a period's plays: every moment one can have started, whatever its
/// zone, and not one more. Its end is the moment the period is over everywhere.
#[test]
fn a_periods_bounds_hold_every_play_of_it_in_any_zone() {
    let (from_ms, before_ms) = Period::December2026.utc_bounds();
    assert_eq!((from_ms, before_ms), (DECEMBER_1_UTC - 14 * HOUR, JANUARY_1_UTC + 14 * HOUR));
    assert!(!may_be_answered(Period::December2026, before_ms - 1));
    assert!(may_be_answered(Period::December2026, before_ms));

    let widest = 14 * 60;
    let holds = |started_at_ms, offset_min| {
        let who = robin().start(&song("Edge", &["X"]), started_at_ms, Some(offset_min), Some(100_000));
        Period::December2026.holds(&who.plays[0], 0)
    };
    assert!(holds(from_ms, widest), "the first moment of 1 December, in the zone it comes to first");
    assert!(holds(before_ms - 1, -widest), "the last of 31 December, in the zone it leaves last");
    for offset_min in [-widest, -300, 0, 600, widest] {
        assert!(!holds(from_ms - 1, offset_min) && !holds(before_ms, offset_min), "{offset_min}");
    }
}

#[test]
fn s4_a_request_names_the_one_period_there_is() {
    let body = write_request(head(), Period::December2026).unwrap();
    let text = std::str::from_utf8(body.bytes()).unwrap();
    assert!(text.ends_with(r#","period":"december_2026"}"#));
    assert_eq!(wire::read::<Request>(body.bytes()).unwrap().period, Period::December2026);

    let read = |period: &str| wire::read::<Request>(text.replace(r#""december_2026""#, period).as_bytes());
    for other in [
        r#""december_2027""#,
        r#""December_2026""#,
        r#""december_2026 ""#,
        r#""""#,
        "null",
        "2026",
        r#"{"from_date":"2026-12-01","through_date":"2026-12-31"}"#,
        r#"["december_2026"]"#,
    ] {
        assert_eq!(read(other).unwrap_err(), BadMessage::Form, "{other}");
    }
    let dates = text.replace(r#""period":"december_2026""#, r#""from_date":"2026-12-24","through_date":"2026-12-24""#);
    assert_eq!(wire::read::<Request>(dates.as_bytes()).unwrap_err(), BadMessage::Form);
    // An unknown field is skipped, as in every other call. Dates beside the name change nothing.
    let extra = read(r#""december_2026","from_date":"2026-12-24""#).unwrap();
    assert_eq!(extra.period, Period::December2026);
}

// ---- The answer, written and read ---------------------------------------------------------------

fn full() -> serde_json::Value {
    serde_json::from_str(&house::expected("house_a")["robin"]).unwrap()
}

#[test]
fn an_answer_is_read_back_as_it_was_written() {
    for table in ["house_a", "v1", "v2", "v3", "v4", "v5", "v6"] {
        for (person, text) in house::expected(table) {
            assert_eq!(written(&read_answer(&text).unwrap()), text, "{table}, {person}");
        }
    }
    let stamp = Stamp {
        backend: BackendId::from_bytes([17; 16]),
        restore: 8,
        account: AccountId::new(1).unwrap(),
        life: 3,
        change: 6,
        tag: StampTag::from_bytes([69; 32]),
    };
    let result = read_answer(&full().to_string()).unwrap();
    let reply = Reply::Done { result: result.clone(), receipt: Receipt { stamp, music_login_count: 1 } };
    let body = account::encode(&reply).unwrap();
    match read_reply(200, body.bytes()).unwrap() {
        Reply::Done { result: read, .. } => assert!(read == result),
        _ => panic!("done"),
    }
    let refused = account::encode(&Reply::<Answer>::Refused(Refusal::NotDealtWith)).unwrap();
    assert!(matches!(read_reply(503, refused.bytes()), Ok(Reply::Refused(Refusal::NotDealtWith))));
}

#[test]
fn k6_a_card_that_is_null_is_left_out_and_the_others_stay() {
    let names = ["top_listener", "shared_artist", "server_song", "only_you", "closest"];
    for left_out in names {
        let mut value = full();
        value[left_out] = serde_json::Value::Null;
        let Answer::Ready(cards) = read_answer(&value.to_string()).unwrap() else { panic!("ready") };
        let there = [
            cards.top_listener.is_some(),
            cards.shared_artist.is_some(),
            cards.server_song.is_some(),
            cards.only_you.is_some(),
            cards.closest.is_some(),
        ];
        assert_eq!(there, names.map(|name| name != left_out));
        assert_eq!(words::lines(&cards).len(), 6);
    }
}

/// Every object in a value, by the way to it.
fn objects(value: &serde_json::Value, way: String, found: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(fields) => {
            for (key, inner) in fields {
                objects(inner, format!("{way}/{key}"), found);
            }
            found.push(way);
        }
        serde_json::Value::Array(items) => {
            for (place, inner) in items.iter().enumerate() {
                objects(inner, format!("{way}/{place}"), found);
            }
        }
        _ => {}
    }
}

#[test]
fn k7_unknown_fields_are_skipped_wherever_they_are() {
    let mut value = full();
    let mut ways = Vec::new();
    objects(&value, String::new(), &mut ways);
    assert_eq!(ways.len(), 11, "the answer, five cards and five songs");
    for way in ways {
        value.pointer_mut(&way).unwrap()["not_known_yet"] = serde_json::json!({ "a": [1, "b"] });
    }
    assert!(read_answer(&value.to_string()).unwrap() == read_answer(&full().to_string()).unwrap());
    assert!(read_answer(r#"{"state":"none","why":"not told"}"#).unwrap() == Answer::None);
}

#[test]
fn k8_a_known_field_missing_drops_the_whole_part() {
    let mut ways = Vec::new();
    objects(&full(), String::new(), &mut ways);
    let mut missing = 0;
    for way in ways {
        let fields: Vec<String> = full().pointer(&way).unwrap().as_object().unwrap().keys().cloned().collect();
        for field in fields {
            let mut value = full();
            value.pointer_mut(&way).unwrap().as_object_mut().unwrap().remove(&field);
            assert_eq!(read_answer(&value.to_string()).unwrap_err(), BadMessage::Form, "{way}/{field}");
            missing += 1;
        }
    }
    assert_eq!(missing, 8 + 2 + 3 + 3 + 2 + 5 * 4 + 2);
}

#[test]
fn k8_a_figure_out_of_range_drops_the_whole_part() {
    let wrong = |way: &str, to: serde_json::Value| {
        let mut value = full();
        *value.pointer_mut(way).unwrap() = to.clone();
        assert_eq!(read_answer(&value.to_string()).unwrap_err(), BadMessage::Form, "{way} {to}");
    };
    for percent in ["/share_percent", "/closest/percent"] {
        for figure in [0, 100, 256, 298, -1] {
            wrong(percent, figure.into());
        }
        wrong(percent, serde_json::json!(41.0));
        wrong(percent, serde_json::Value::Null);
    }
    wrong("/people", 1.into());
    wrong("/people", 0.into());
    wrong("/state", "later".into());
    wrong("/only_you/songs", 0.into());
    wrong("/only_you/songs", 4.into());
    wrong("/only_you/top/0/plays", 0.into());
    wrong("/only_you/top/4/plays", 9.into());
    wrong("/only_you/top", serde_json::json!([]));
    let mut six = full();
    let songs = six["only_you"]["top"].as_array_mut().unwrap();
    songs.push(songs[4].clone());
    wrong("/only_you/top", six["only_you"]["top"].clone());
    for name in ["/shared_artist/person", "/closest/person", "/top_listener/artist", "/shared_artist/artist"] {
        wrong(name, "".into());
        wrong(name, "two\nlines".into());
    }
    wrong("/server_song/song_id", "".into());
    wrong("/top_listener/artist_id", "".into());
    wrong("/server_song/title", "x".repeat(201).into());
    for text in ["", "[]", "null", r#"{"state":null}"#, "{}", r#"{"state":"none"} "#] {
        assert_eq!(read_answer(text).is_ok(), text.ends_with(' '), "{text}");
    }
}

/// S-9: the longest everything can be, in the characters that take the most room.
#[test]
fn the_largest_answer_fits() {
    let clef = "\u{1d11e}";
    let (text, quotes, name) = (clef.repeat(TEXT_CHARS), "\"".repeat(TEXT_CHARS), clef.repeat(32));
    for (text, name) in [(text, name), (quotes, "\"".repeat(128))] {
        let person = Name::new(&name).unwrap();
        let id = crate::ids::samples::longest;
        let own = OwnSong { song_id: id(1), title: text.clone(), artist: text.clone(), plays: u64::MAX };
        let answer = Answer::Ready(Box::new(Cards {
            people: u64::MAX,
            share_percent: 99,
            top_listener: Some(TopListener { artist: text.clone(), artist_id: Some(id(2)) }),
            shared_artist: Some(SharedArtist {
                person: person.clone(),
                artist: text.clone(),
                artist_id: Some(id(3)),
            }),
            server_song: Some(ServerSong { song_id: id(4), title: text.clone(), artist: text.clone() }),
            only_you: Some(OnlyYou { songs: u64::MAX, top: vec![own; ONLY_YOU_NAMED] }),
            closest: Some(Closest { person, percent: 99 }),
        }));
        let bytes = written(&answer);
        // Half of the room is left for what goes around it.
        assert!(bytes.len() < REPLY_BYTES / 4 * 3, "{}", bytes.len());
        assert!(read_answer(&bytes).unwrap() == answer);
    }
}

/// An id the library made from names holds them as `%E6…`, and is read back as it was.
#[test]
fn an_id_made_from_names_is_read() {
    let odd = crate::ids::samples::SONG_IN_JAPANESE;
    let copy = song("Any", &["X"]).id(odd).credited(crate::ids::samples::ARTIST_BY_NAME, "X");
    let house = [robin().plays(50, &copy), sam().plays(6, &copy).own(50)];
    let text = written(&answer(&house, "Robin"));
    assert!(text.contains(odd));
    assert_eq!(written(&read_answer(&text).unwrap()), text);
}

#[test]
fn debug_text_holds_no_names() {
    let everybody: Vec<Who> = people_of(&House::a()).into_iter().map(|(_, who)| who).collect();
    let counted = together(&everybody);
    let answer = counted.answer(everybody[0].account);
    let Answer::Ready(cards) = &answer else { panic!("ready") };
    let lines = words::lines(cards);
    let text = format!(
        "{:?}{counted:?}{answer:?}{cards:?}{:?}{:?}{:?}{:?}{:?}{:?}{lines:?}{:?}",
        everybody[0].person(),
        cards.top_listener,
        cards.shared_artist,
        cards.server_song,
        cards.only_you,
        cards.only_you.as_ref().unwrap().top,
        cards.closest,
        lines[5].songs,
    );
    let answer = written(&answer);
    let texts: Vec<&str> = answer.split('"').skip(1).step_by(2).filter(|text| text.contains(char::is_uppercase)).collect();
    assert!(texts.len() > 10);
    for name in texts.into_iter().chain(["Robin", "ar1", "s4"]) {
        assert!(!text.contains(name), "a name in a debug text");
    }
}

// ---- The words ----------------------------------------------------------------------------------

fn sentences(text: &str) -> Vec<String> {
    let Answer::Ready(cards) = read_answer(text).unwrap() else { return Vec::new() };
    words::lines(&cards).into_iter().map(|line| line.text).collect()
}

#[test]
fn the_words_of_house_a() {
    let expected = house::expected("house_a");
    assert_eq!(sentences(&expected["robin"]), [
        "3 people on this server are compared here",
        "You did 41% of the listening in December",
        "You're the top listener of Paper Harbour here",
        "You and Sam both have Juniper Static in your top 5",
        "This server's song of December: Glass Lantern by Juniper Static",
        "6 songs only you played",
        "You and Sam match 66% on artists",
    ]);
    assert_eq!(sentences(&expected["sam"]), [
        "3 people on this server are compared here",
        "You did 49% of the listening in December",
        "You're the top listener of The Low Tides here",
        "You and Robin both have Juniper Static in your top 5",
        "This server's song of December: Glass Lantern by Juniper Static",
        "2 songs only you played",
        "You and Robin match 66% on artists",
    ]);
    assert_eq!(sentences(&expected["priya"]), [
        "3 people on this server are compared here",
        "You did 10% of the listening in December",
        "You're the top listener of Old Copper here",
        "You and Robin both have Old Copper in your top 5",
        "This server's song of December: Glass Lantern by Juniper Static",
        "3 songs only you played",
        "You and Robin match 37% on artists",
    ]);
    assert_eq!(sentences(&expected["jo"]), [""; 0]);

    let Answer::Ready(cards) = read_answer(&expected["robin"]).unwrap() else { panic!("ready") };
    let lines = words::lines(&cards);
    let songs: Vec<(&str, &str)> =
        lines[5].songs.iter().map(|song| (song.title.as_str(), song.artist.as_str())).collect();
    assert_eq!(songs, [
        ("Nine Candles", "Paper Harbour, Juniper Static"),
        ("Undertow", "The Low Tides"),
        ("Blue Shale", "Velvet Quarry"),
        ("Postcard Weather", "Juniper Static"),
        ("Kettle Hymn", "Juniper Static"),
    ]);
    assert!(lines.iter().enumerate().all(|(place, line)| place == 5 || line.songs.is_empty()));
}

#[test]
fn the_words_for_one_song_and_for_cards_left_out() {
    let alex = sentences(&house::expected("v2")["alex"]);
    assert_eq!(alex[5], "1 song only you played");
    assert_eq!(sentences(&house::expected("v5")["lee"]), [
        "4 people on this server are compared here",
        "You did 23% of the listening in December",
        "You're the top listener of Velvet Quarry here",
        "This server's song of December: Quarry Song by Velvet Quarry",
        "You and Robin match 8% on artists",
    ]);
}

#[test]
fn a_song_without_a_title_or_an_artist_still_makes_a_sentence() {
    let mut value = full();
    value["server_song"]["title"] = "".into();
    assert_eq!(sentences(&value.to_string())[4], "This server's song of December: Unknown song by Juniper Static");
    value["server_song"]["artist"] = "".into();
    assert_eq!(sentences(&value.to_string())[4], "This server's song of December: Unknown song");
    value["only_you"]["songs"] = 1_234.into();
    assert_eq!(sentences(&value.to_string())[5], "1,234 songs only you played");
}

#[test]
fn the_notes_the_lines_under_the_switch_and_the_failure_line() {
    assert_eq!(words::HEADING, "On this server");
    assert_eq!(words::UNDER_THE_CARDS, [
        r#"Everyone compared here can see the others' names on lines like these. To leave, switch off "Include me in comparisons" in Settings, About."#,
        "Among the people compared here: recap recording on, and at least 50 songs heard in December.",
        "Match: how much of your listening went to the same artists. A song by two artists counts half for each.",
        "For the song of December, separate copies in the library count as different songs.",
    ]);
    assert_eq!(
        words::SWITCH_IS_ON,
        "Other people here can see your name with an artist you share and how closely you match, and you count in the totals. Switch this off to leave; you then won't see comparisons either."
    );
    assert_eq!(
        words::SWITCH_IS_OFF,
        "You aren't compared with anyone here, and you don't see comparisons. Switch this on to join."
    );
    assert_eq!(words::FAILED, "Couldn't get the comparisons. Choose Refresh to try again.");
}

// ---- How long it takes --------------------------------------------------------------------------

/// For S1: run by hand, in a release build, with `--ignored --nocapture`.
#[test]
#[ignore = "a measurement, not a check"]
fn timing() {
    let many = |people: u64, plays: u64| -> Vec<Who> {
        (1..=people)
            .map(|number| {
                let mut one = who(number, &format!("Person {number}"));
                for play in 0..plays {
                    let pick = play * play % 997 * (number + 3) % 900;
                    let artist = format!("Artist {}", pick % 160);
                    one = one.plays(1, &song(&format!("Song {pick}"), &[&artist]));
                }
                one
            })
            .collect()
    };
    for (people, plays) in [(5, 600), (8, 5_000)] {
        let everybody = many(people, plays);
        let began = std::time::Instant::now();
        let counted = together(&everybody);
        let counting = began.elapsed();
        for who in &everybody {
            assert!(counted.answer(who.account) != Answer::None);
        }
        println!("{people} people, {plays} plays each: counted in {counting:?}, all answered in {:?}", began.elapsed());
    }
}

/// The artist of a song the library does not have is known by the name alone.
#[test]
fn an_artist_known_only_by_name_is_the_same_one_for_everybody() {
    const KESTREL: &str = "artist:mbid:11111111-2222-3333-4444-555555555555";
    const OTHER: &str = "artist:mbid:66666666-7777-4888-8999-aaaaaaaaaaaa";
    const BY_NAME: &str = "artist:name:artist:kestrel%20trio";
    let own = song("Dusk", &[]).credited(KESTREL, "Kestrel Trio");
    let by_name = song("Dawn", &[]).credited(BY_NAME, "Kestrel Trio");

    // Sam has only a flow's song of theirs, Robin has their album.
    let house = [robin().plays(60, &own), sam().plays(70, &by_name)];
    assert_eq!(together(&house).artists.len(), 1);
    assert_eq!(top_listener(&cards(&house, "Sam")), Some(("Kestrel Trio", Some(KESTREL))));
    for (shown, other) in [("Robin", "Sam"), ("Sam", "Robin")] {
        let cards = cards(&house, shown);
        assert_eq!(shared(&cards), Some((other, "Kestrel Trio")));
        assert_eq!(cards.shared_artist.unwrap().artist_id.as_deref(), Some(KESTREL), "{shown}");
        assert_eq!(cards.closest.map(|closest| closest.percent), Some(99), "never 100%");
    }
    // Two artists of that name: nobody can tell which, so it stays apart.
    let two = [robin().plays(60, &own), sam().plays(70, &by_name), priya().plays(80, &song("Noon", &[]).credited(OTHER, "Kestrel Trio"))];
    assert_eq!(together(&two).artists.len(), 3);
    // Both on one play: one play of one artist.
    let mut both = by_name.clone();
    both.credits.push((KESTREL.into(), "Kestrel Trio".into()));
    let counted = together(&[robin().plays(60, &both), sam().plays(70, &own)]);
    assert_eq!(counted.artists.iter().map(|artist| artist.by[&0]).collect::<Vec<_>>(), [(60, 60 * WHOLE_PLAY)]);
}
