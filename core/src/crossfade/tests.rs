use super::*;

const LONGEST: u32 = 8_000;

fn side<'a>(song_id: &'a str, album_id: &'a str, disc: u32, track: u32, length_ms: u32) -> Side<'a> {
    Side { song_id, place: AlbumPlace { album_id, disc, track }, length_ms: Some(length_ms) }
}

/// A song of an album of its own, so that only its length counts.
fn song(song_id: &str, length_ms: u32) -> Side<'_> {
    side(song_id, song_id, 1, 1, length_ms)
}

fn then(song: Side) -> Option<Next> {
    Some(Next { song, again: false })
}

fn again(song: Side) -> Option<Next> {
    Some(Next { song, again: true })
}

fn samples(rate: u32, channels: u32) -> Samples {
    Samples { rate, channels, sixteen_bit: true }
}

#[test]
fn off_and_nothing_next_are_plain_whatever_the_songs_are() {
    let (a, b) = (song("a", 200_000), song("b", 200_000));
    assert_eq!(length(0, LONGEST, a, then(b)), Err(Plain::Off));
    assert_eq!(length(0, LONGEST, a, again(a)), Err(Plain::Off));
    assert_eq!(length(0, LONGEST, a, None), Err(Plain::Off));
    assert_eq!(length(5_000, LONGEST, a, None), Err(Plain::NothingNext));
    assert_eq!(length(5_000, LONGEST, a, then(b)), Ok(5_000));
}

#[test]
fn a_blend_is_the_least_of_the_setting_the_devices_longest_and_a_third_of_either_song() {
    let long = song("long", 200_000);
    assert_eq!(length(8_000, LONGEST, long, then(song("b", 200_000))), Ok(8_000));
    assert_eq!(length(12_000, LONGEST, long, then(song("b", 200_000))), Ok(8_000), "a setting over the longest");
    assert_eq!(length(8_000, 6_000, long, then(song("b", 200_000))), Ok(6_000), "another device's longest");
    // 24 s is the shortest song that has all of 8 s, on either side.
    for (ms, blend) in [(24_000, 8_000), (23_999, 7_999), (12_000, 4_000), (3_000, 1_000)] {
        assert_eq!(length(8_000, LONGEST, song("short", ms), then(long)), Ok(blend), "the old song has {ms} ms");
        assert_eq!(length(8_000, LONGEST, long, then(song("short", ms))), Ok(blend), "the new song has {ms} ms");
        assert_eq!(length(8_000, LONGEST, song("short", ms), again(song("short", ms))), Ok(blend), "again, {ms} ms");
    }
}

#[test]
fn under_a_second_is_no_blend() {
    let long = song("long", 200_000);
    for short in [song("short", 2_999), song("short", 1)] {
        assert_eq!(length(8_000, LONGEST, short, then(long)), Err(Plain::TooShort));
        assert_eq!(length(8_000, LONGEST, long, then(short)), Err(Plain::TooShort));
    }
    assert_eq!(length(999, LONGEST, long, then(song("b", 200_000))), Err(Plain::TooShort));
    assert_eq!(length(1_000, LONGEST, long, then(song("b", 200_000))), Ok(1_000));
}

#[test]
fn a_length_not_known_yet_is_no_blend_until_it_is() {
    let long = song("long", 200_000);
    let converted = song("converted", 30_000);
    for unknown in [Side { length_ms: None, ..converted }, Side { length_ms: Some(0), ..converted }] {
        assert_eq!(length(8_000, LONGEST, long, then(unknown)), Err(Plain::LengthNotKnown));
        assert_eq!(length(8_000, LONGEST, unknown, then(long)), Err(Plain::LengthNotKnown));
        assert_eq!(length(8_000, LONGEST, unknown, again(unknown)), Err(Plain::LengthNotKnown));
    }
    // Loaded since: nothing of the first answer stays.
    assert_eq!(length(8_000, LONGEST, long, then(converted)), Ok(8_000));
}

#[test]
fn an_album_in_order_runs_on_without_a_blend() {
    let ms = 200_000;
    let ask = |old, new| length(8_000, LONGEST, old, then(new));
    for (name, old, new) in [
        ("the next track", side("a", "x", 1, 3, ms), side("b", "x", 1, 4, ms)),
        ("the next track, one naming no disc", side("a", "x", 0, 3, ms), side("b", "x", 1, 4, ms)),
        ("disc 1 into disc 2", side("a", "x", 1, 12, ms), side("b", "x", 2, 1, ms)),
        ("disc 0 into disc 2", side("a", "x", 0, 12, ms), side("b", "x", 2, 1, ms)),
        ("no number on the old one", side("a", "x", 1, 0, ms), side("b", "x", 1, 4, ms)),
        ("no number on the new one", side("a", "x", 1, 3, ms), side("b", "x", 1, 0, ms)),
        ("no numbers", side("a", "x", 0, 0, ms), side("b", "x", 0, 0, ms)),
    ] {
        assert_eq!(ask(old, new), Err(Plain::Album), "{name}");
    }
    for (name, old, new) in [
        ("a track missed", side("a", "x", 1, 3, ms), side("b", "x", 1, 5, ms)),
        ("backwards", side("a", "x", 1, 4, ms), side("b", "x", 1, 3, ms)),
        ("disc 1 into the middle of disc 2", side("a", "x", 1, 12, ms), side("b", "x", 2, 2, ms)),
        ("disc 1 into disc 3", side("a", "x", 1, 12, ms), side("b", "x", 3, 1, ms)),
        ("disc 2 back into disc 1", side("a", "x", 2, 12, ms), side("b", "x", 1, 1, ms)),
        ("another album", side("a", "x", 1, 3, ms), side("b", "y", 1, 4, ms)),
        ("another album, no numbers", side("a", "x", 0, 0, ms), side("b", "y", 0, 0, ms)),
        ("songs of no album", side("a", "", 1, 3, ms), side("b", "", 1, 4, ms)),
        ("songs of no album, no numbers", side("a", "", 0, 0, ms), side("b", "", 0, 0, ms)),
    ] {
        assert_eq!(ask(old, new), Ok(8_000), "{name}");
    }
}

/// Repeat one, and a song that stands twice in the queue: it never carries on itself.
#[test]
fn a_song_blends_into_itself_whatever_its_album() {
    for track in [0, 1, 7] {
        let one = side("a", "x", 1, track, 200_000);
        assert_eq!(length(8_000, LONGEST, one, again(one)), Ok(8_000), "the same entry, track {track}");
        assert_eq!(length(8_000, LONGEST, one, then(one)), Ok(8_000), "another entry of it, track {track}");
    }
    // The entry alone says it too, should the song have no ID; two songs without one are still two.
    let (one, other) = (side("", "x", 1, 0, 200_000), side("", "x", 1, 0, 200_000));
    assert_eq!(length(8_000, LONGEST, one, again(one)), Ok(8_000));
    assert_eq!(length(8_000, LONGEST, one, then(other)), Err(Plain::Album));
}

/// The first reason that fits is the one given.
#[test]
fn the_reasons_come_in_their_order() {
    let not_known = |song_id, track| Side { length_ms: None, ..side(song_id, "x", 1, track, 0) };
    assert_eq!(length(8_000, LONGEST, not_known("a", 1), then(not_known("b", 2))), Err(Plain::Album));
    assert_eq!(length(8_000, LONGEST, not_known("a", 1), then(song("b", 10))), Err(Plain::LengthNotKnown));
    assert_eq!(length(8_000, LONGEST, song("b", 10), then(not_known("a", 1))), Err(Plain::LengthNotKnown));
}

#[test]
fn a_setting_changed_while_held_counts_whole_or_not_at_all() {
    let set = |new, left_ms| while_held(Change::Setting, 5_000, new, left_ms);
    assert_eq!(set(Ok(3_000), 6_000), Ok(3_000), "shorter");
    assert_eq!(set(Ok(6_000), 6_000), Ok(6_000), "longer, and just enough is left");
    assert_eq!(set(Ok(6_001), 6_000), Err(Plain::SettingChanged), "longer than what is left: no part of it");
    assert_eq!(set(Ok(2_000), 1_999), Err(Plain::SettingChanged), "shorter, but the song is nearly over");
    assert_eq!(set(Err(Plain::Off), 6_000), Err(Plain::Off));
    assert_eq!(set(Err(Plain::TooShort), 6_000), Err(Plain::TooShort));
}

#[test]
fn a_length_put_right_while_held_only_shortens_the_blend() {
    let put_right = |new, left_ms| while_held(Change::Length, 5_000, new, left_ms);
    assert_eq!(put_right(Ok(4_990), 6_000), Ok(4_990));
    assert_eq!(put_right(Ok(5_010), 6_000), Ok(5_000), "a longer one is left");
    // How much is left is the join's own question, not this one's: a late song still blends.
    assert_eq!(put_right(Ok(5_010), 4_000), Ok(5_000));
    assert_eq!(put_right(Ok(4_990), 4_000), Ok(4_990));
    assert_eq!(put_right(Err(Plain::TooShort), 6_000), Err(Plain::TooShort));
    assert_eq!(put_right(Err(Plain::LengthNotKnown), 6_000), Err(Plain::LengthNotKnown));
}

#[test]
fn songs_of_one_kind_are_mixed_over_what_is_left_at_most() {
    let cd = samples(44_100, 2);
    for (left_ms, joined) in [
        (20_000, Join::Mixed { ms: 5_000 }),
        (5_000, Join::Mixed { ms: 5_000 }),
        (4_999, Join::Mixed { ms: 4_999 }),
        (1_000, Join::Mixed { ms: 1_000 }),
        (999, Join::Plain(Plain::Late)),
        (0, Join::Plain(Plain::Late)),
    ] {
        assert_eq!(join(5_000, left_ms, cd, cd), joined, "{left_ms} ms left");
    }
}

#[test]
fn songs_that_cannot_be_mixed_fade_out_and_then_in() {
    let cd = samples(44_100, 2);
    for other in [samples(48_000, 2), samples(44_100, 1), samples(96_000, 1)] {
        for (old, new) in [(cd, other), (other, cd)] {
            for (left_ms, joined) in [
                (20_000, Join::OutThenIn { out_ms: 2_500, in_ms: 2_500 }),
                (2_500, Join::OutThenIn { out_ms: 2_500, in_ms: 2_500 }),
                (2_499, Join::OutThenIn { out_ms: 2_499, in_ms: 2_500 }),
                (500, Join::OutThenIn { out_ms: 500, in_ms: 2_500 }),
                (499, Join::Plain(Plain::Late)),
                (0, Join::Plain(Plain::Late)),
            ] {
                assert_eq!(join(5_000, left_ms, old, new), joined, "{old:?} into {new:?}, {left_ms} ms left");
            }
        }
    }
    // The shortest blend there is still has its two halves.
    assert_eq!(join(1_000, 9_000, cd, samples(48_000, 2)), Join::OutThenIn { out_ms: 500, in_ms: 500 });
}

#[test]
fn samples_of_another_kind_are_left_alone() {
    let cd = samples(44_100, 2);
    let float = Samples { sixteen_bit: false, ..cd };
    for (old, new) in [(cd, float), (float, cd), (float, float)] {
        assert_eq!(join(5_000, 20_000, old, new), Join::Plain(Plain::Samples), "{old:?} into {new:?}");
    }
}

#[test]
fn no_blend_is_over_a_third_of_either_song_or_over_what_is_left() {
    let lengths = [1, 2_999, 3_000, 3_001, 7_000, 23_999, 24_000, 200_000, u32::MAX];
    let (cd, other) = (samples(44_100, 2), samples(48_000, 2));
    for setting_ms in (1_000..=12_000).step_by(1_000) {
        for old_ms in lengths {
            for new_ms in lengths {
                let Ok(ms) = length(setting_ms, LONGEST, song("a", old_ms), then(song("b", new_ms))) else {
                    assert!(old_ms.min(new_ms) < 3_000, "{setting_ms}: {old_ms} into {new_ms} is plain");
                    continue;
                };
                assert!((SHORTEST_MS..=setting_ms.min(LONGEST)).contains(&ms));
                assert!(ms <= old_ms / 3 && ms <= new_ms / 3, "{setting_ms}: {old_ms} into {new_ms} is {ms}");
                for left_ms in [0, 499, 500, 999, 1_000, 2_700, 8_000, 20_000] {
                    match join(ms, left_ms, cd, cd) {
                        Join::Mixed { ms: mixed } => assert!((SHORTEST_MS..=ms.min(left_ms)).contains(&mixed)),
                        joined => assert_eq!((joined, left_ms < SHORTEST_MS), (Join::Plain(Plain::Late), true)),
                    }
                    match join(ms, left_ms, cd, other) {
                        Join::OutThenIn { out_ms, in_ms } => assert!((500..=in_ms.min(left_ms)).contains(&out_ms) && out_ms + in_ms <= ms),
                        joined => assert_eq!((joined, left_ms < 500), (Join::Plain(Plain::Late), true)),
                    }
                }
            }
        }
    }
}

#[test]
fn the_two_songs_together_stay_as_loud_as_one() {
    let half = std::f64::consts::FRAC_1_SQRT_2;
    for (done, old, new) in [(0.0, 1.0, 0.0), (0.25, 0.923_879_5, 0.382_683_4), (0.5, half, half), (0.75, 0.382_683_4, 0.923_879_5), (1.0, 0.0, 1.0)] {
        let (falls, rises) = loudness(done);
        assert!((falls - old).abs() < 1e-6 && (rises - new).abs() < 1e-6, "{done}: {falls}, {rises}");
        assert!((falls * falls + rises * rises - 1.0).abs() < 1e-9, "{done}");
    }
    assert_eq!((loudness(-1.0), loudness(2.0)), (loudness(0.0), loudness(1.0)));
}

/// The words the app gets over the bridge.
#[test]
fn the_answers_have_their_words() {
    let words = |plain| serde_json::to_value(plain).unwrap();
    for (plain, word) in [
        (Plain::Off, "off"), (Plain::NothingNext, "nothing_next"), (Plain::Album, "album"),
        (Plain::LengthNotKnown, "length_not_known"), (Plain::TooShort, "too_short"), (Plain::Late, "late"),
        (Plain::SettingChanged, "setting_changed"), (Plain::Samples, "samples"),
    ] {
        assert_eq!(words(plain), word);
    }
    let words = |join| serde_json::to_value(join).unwrap();
    assert_eq!(words(Join::Mixed { ms: 5_000 }), serde_json::json!({ "mixed": { "ms": 5_000 } }));
    assert_eq!(words(Join::OutThenIn { out_ms: 499, in_ms: 500 }), serde_json::json!({ "out_then_in": { "out_ms": 499, "in_ms": 500 } }));
    assert_eq!(words(Join::Plain(Plain::Late)), serde_json::json!({ "plain": "late" }));
}
