use super::*;
use Doubt::*;

const DAY_MS: u64 = 24 * 60 * 60 * 1000;

fn held(doubts: &[Doubt]) -> Held {
    Held { held: HeldId::new("job-7_a").unwrap(), found_ms: 9 * DAY_MS, title: Text::new("Isobar").unwrap(), doubts: doubts.to_vec() }
}

/// As Aurral 3.5.2 writes them.
#[test]
fn what_aurral_doubts_is_told_in_our_words() {
    for (error, doubts, words) in [
        ("downloaded file is 20.0s longer than the requested track", vec![Longer], "It's longer than the song"),
        ("Held for review: file is 9.5s shorter than the requested track and has no artist tag", vec![Shorter, NoArtist], "It's shorter than the song, and it doesn't say who the artist is"),
        ("downloaded file has no comparable length, has a title that only partly matches the requested track and has an artist tag that only partly matches the requested artist",
            vec![NoLength, Title, Artist], "Its length can't be compared, its title isn't quite the same, and its artist isn't quite the same"),
        ("Blocked for review", vec![CannotTell], "It can't be told what it is"),
        ("", vec![CannotTell], "It can't be told what it is"),
    ] {
        assert_eq!(Doubt::read(error), doubts, "{error}");
        assert_eq!(held(&doubts).words(), words);
    }
    assert_eq!(held(&[]).words(), "");
}

#[test]
fn a_doubt_of_a_later_server_is_read_as_one_that_cannot_be_told() {
    let read: Held = serde_json::from_str(r#"{"held":"7","found_ms":1,"title":"Isobar","doubts":["longer","too_quiet"]}"#).unwrap();
    assert_eq!(read.doubts, [Longer, CannotTell]);
    for wrong in ["", "a/b", "a b", "..", &"a".repeat(129)] {
        assert_eq!(HeldId::new(wrong), None, "it goes into an address: {wrong}");
    }
}

/// The choice the owner was asked about. Another one is made at [`WHO_DECIDES`] and nowhere else.
#[test]
fn who_decides_is_chosen_in_one_place() {
    assert_eq!((Deciders::AskerOrAdmin.asker_may(), Deciders::AdminOnly.asker_may()), (true, false));
    assert!(WHO_DECIDES.asker_may());
}
