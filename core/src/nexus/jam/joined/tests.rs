//! The guest page's cases (`server/tests/page.test.mjs`) for the apps' own guest, and the apps'
//! own besides.

use super::shown::*;
use super::words;
use crate::nexus::jam::ids::{Handle, SongId};
use std::sync::Arc;

#[test]
fn nothing_a_stranger_typed_and_no_link_shows_itself() {
    let name = |start: &str| Name { start: start.into(), number: " (2)".into() };
    let secret = "Secretive";
    let link = "https://nexus.invalid/jam/000102030405060708090a0b0c0d0e0f1011121314151617".to_owned();
    let row = Row { entry: SongId::from_bytes([1; 16]), title: secret.into(), artist: secret.into(), by: Some(By::Guest(name(secret))), take_back: Can::Yes, going: false };
    let controls = Controls {
        play_pause: Can::Yes, sounding: true, skip: Can::Yes, back: Can::Yes, seek: Can::Yes, shuffle: Can::Grey, shuffle_on: false, repeat: Can::Grey,
        repeat_is: crate::nexus::jam::app::Repeat::Off, clear: Can::Yes, rows: Can::Yes, add: Can::Yes, next: Can::Hidden,
    };
    let jam = Jam {
        strip: words::strip(2), line: Line::Steady, steering: true, rule: words::YOU_CHOOSE.into(), me: name(secret), people: vec![Person::Host, Person::You(name(secret)), Person::Guest(name(secret))],
        song: Some(Song {
            song: SongId::from_bytes([2; 16]), title: secret.into(), artist: secret.into(), by: Some(By::Gone), duration_ms: 1, position: Position::default(), picture: Some(Arc::new([0; 3])),
        }),
        instead: String::new(), controls, queue: vec![row.clone()], more: 0, later: vec![row], working: String::new(), room: String::new(),
        find: Find { text: secret.into(), set: 1, note: String::new(), again: false, results: vec![Found { handle: Handle::from_bytes([3; 16]), title: secret.into(), artist: secret.into(), stands: Stands::Ready }] },
        own: Some(Own { n: 1, is: Looked::Looking }),
    };
    let shown = Shown {
        stage: Stage::In,
        door: Door { link: link.clone(), name: secret.into(), browser: Some(link.clone()), ..Door::default() },
        jam: Some(jam.clone()),
        ended: Some(Ended { why: End::Lost, words: words::ended(End::Lost).into(), again: true, browser: Some(link.clone()) }),
        message: Some(Message { n: 1, words: words::added(secret) }),
    };
    let presses = [
        Press::Join { link: link.clone(), name: secret.into() }, Press::Type(secret.into()), Press::Own { title: secret.into(), artist: secret.into(), when: When::Now },
        Press::Choose(Handle::from_bytes([0xab; 16])),
    ];
    let parts = format!("{:?} {:?} {:?} {:?} {:?} {:?}", jam.queue, jam.song, jam.find, jam.people, shown.door, shown.message);
    let all = format!("{shown:?} {shown:#?} {jam:?} {presses:?} {parts}");
    for not in [secret, "jam/", "nexus.invalid", "abab"] {
        assert!(!all.contains(not), "{not}: {all}");
    }
}

#[test]
fn a_position_goes_on_by_itself_and_never_past_the_end() {
    let at = Position { ms: 10_000, at: 500, runs: true };
    assert_eq!([500, 1_500, 900_000].map(|now| at.now(now, 60_000)), [10_000, 11_000, 60_000]);
    // An app's clock read a moment before the machine's.
    assert_eq!(at.now(400, 60_000), 10_000);
    assert_eq!(at.now(900_500, 0), 910_000, "no length is known");
    assert_eq!(Position { runs: false, ..at }.now(900_000, 60_000), 10_000);
}
