use std::cell::RefCell;

use super::*;

fn a_box(kind: &[u8; 4], inside: &[u8]) -> Vec<u8> {
    [&(inside.len() as u32 + 8).to_be_bytes()[..], kind, inside].concat()
}

fn boxes(kind: &[u8; 4], inside: &[Vec<u8>]) -> Vec<u8> { a_box(kind, &inside.concat()) }

fn handler(kind: &[u8; 4]) -> Vec<u8> { a_box(b"hdlr", &[&[0; 8][..], kind, &[0; 13]].concat()) }

/// What stands before the codec's own box: the depth and the rate the outer box claims.
fn entry(kind: &[u8; 4], version: u16, bits: u16, hz: u16, own: &[u8]) -> Vec<u8> {
    let mut fixed = vec![0, 0, 0, 0, 0, 0, 0, 1];
    for word in [version, 0, 0, 0, 2, bits, 0, 0, hz, 0] { fixed.extend(word.to_be_bytes()); }
    fixed.extend(vec![0; match version { 1 => 16, 2 => 36, _ => 0 }]);
    a_box(kind, &[&fixed, own].concat())
}

fn track(kind: &[u8; 4], entry: Vec<u8>) -> Vec<u8> {
    let list = a_box(b"stsd", &[&[0, 0, 0, 0, 0, 0, 0, 1][..], &entry].concat());
    let table = boxes(b"stbl", &[list, a_box(b"stts", &[0; 300])]);
    let media = boxes(b"mdia", &[a_box(b"mdhd", &[0; 24]), handler(kind), boxes(b"minf", &[a_box(b"smhd", &[0; 8]), table])]);
    boxes(b"trak", &[a_box(b"tkhd", &[0; 84]), media])
}

fn sound(entry: Vec<u8>) -> Vec<u8> { track(b"soun", entry) }

/// As ffmpeg and iTunes write one: the sound first, or `moov` first.
fn file(tracks: &[Vec<u8>], moov_first: bool) -> Vec<u8> { file_of(70_000, tracks, moov_first) }

fn file_of(sound: usize, tracks: &[Vec<u8>], moov_first: bool) -> Vec<u8> {
    let moov = boxes(b"moov", &[&[a_box(b"mvhd", &[0; 100])], tracks].concat());
    let (kind, data) = (a_box(b"ftyp", b"M4A \0\0\0\0"), a_box(b"mdat", &vec![7; sound]));
    if moov_first { [kind, moov, data].concat() } else { [kind, data, moov].concat() }
}

fn apple(bits: u8, hz: u32) -> Vec<u8> {
    let mut own = vec![0; 28];
    (own[4 + 5], own[4 + 9]) = (bits, 2);
    own[24..].copy_from_slice(&hz.to_be_bytes());
    a_box(b"alac", &own)
}

/// A whole file of Apple Lossless, `moov` last.
pub(in crate::quality) fn lossless_m4a(bits: u8, hz: u32) -> Vec<u8> { file(&[sound(entry(b"alac", 0, bits.into(), 48_000, &apple(bits, hz)))], false) }

fn described(tag: u8, inside: &[u8]) -> Vec<u8> {
    // The long way of writing a length, as iTunes does.
    [&[tag, 0x80, 0x80, 0x80, inside.len() as u8][..], inside].concat()
}

fn esds(object: u8, config: &[u8]) -> Vec<u8> {
    let decoder = [&[object, 0x15][..], &[0; 11], &described(5, config)].concat();
    a_box(b"esds", &[&[0; 4][..], &described(3, &[&[0, 1, 0][..], &described(4, &decoder), &described(6, &[2])].concat())].concat())
}

fn aac_file(config: &[u8]) -> Vec<u8> { file(&[sound(entry(b"mp4a", 0, 16, 44_100, &esds(0x40, config)))], false) }

/// Bits written out, each with how many it takes.
fn packed(parts: &[(u32, usize)]) -> Vec<u8> {
    let bits: Vec<u32> = parts.iter().flat_map(|(value, count)| (0..*count).rev().map(move |at| value >> at & 1)).collect();
    bits.chunks(8).map(|eight| eight.iter().enumerate().fold(0, |byte, (at, bit)| byte | (*bit as u8) << (7 - at))).collect()
}

/// What a file may cost: figures of their own, not the reader's.
const MOST: usize = 8;
const LARGEST: usize = 4096;

/// What was read, and which pieces for it.
fn look(size: u64, bytes: &[u8]) -> (Option<Quality>, Vec<(u64, usize)>) {
    let asked = RefCell::new(Vec::new());
    let read = read(size, async |from: u64, count: usize| {
        asked.borrow_mut().push((from, count));
        assert!(from + count as u64 <= size, "past the end of the file");
        assert!(count <= LARGEST, "{count} at once");
        let from = (from as usize).min(bytes.len());
        Ok::<_, ()>(bytes[from..(from + count).min(bytes.len())].to_vec())
    });
    let read = futures_now(read).unwrap();
    (read, asked.into_inner())
}

fn futures_now<T>(work: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(work)
}

fn of(bytes: &[u8]) -> Option<Quality> { look(bytes.len() as u64, bytes).0 }

#[test]
fn apple_lossless_has_the_rate_and_depth_of_its_own_box_not_of_the_outer_one() {
    for (bits, hz, outer_bits, outer_hz) in [(16, 44_100, 16, 44_100), (24, 48_000, 24, 48_000), (24, 96_000, 24, 48_000), (24, 192_000, 16, 0), (20, 44_100, 16, 44_100), (32, 384_000, 16, 0)] {
        for moov_first in [true, false] {
            let bytes = file(&[sound(entry(b"alac", 0, outer_bits, outer_hz, &apple(bits, hz)))], moov_first);
            let (read, asked) = look(bytes.len() as u64, &bytes);
            assert_eq!(read, Some(quality("ALAC", Some(hz), Some(bits), Some(true))));
            assert!(asked.len() <= 2, "{asked:?}");
        }
    }
}

#[test]
fn quicktimes_versions_and_wrapping_are_read_too() {
    for version in [1, 2] {
        let plain = file(&[sound(entry(b"alac", version, 16, 44_100, &apple(24, 88_200)))], true);
        let wrapped = file(&[sound(entry(b"alac", version, 16, 44_100, &boxes(b"wave", &[a_box(b"frma", b"alac"), apple(24, 88_200)])))], true);
        for bytes in [plain, wrapped] { assert_eq!(of(&bytes), Some(quality("ALAC", Some(88_200), Some(24), Some(true)))); }
    }
    assert_eq!(of(&file(&[sound(entry(b"alac", 3, 16, 44_100, &apple(24, 88_200)))], true)), None);
}

#[test]
fn a_picture_or_a_film_ahead_of_the_sound_is_passed() {
    let film = track(b"vide", entry(b"avc1", 0, 0, 0, &[0; 9_000]));
    let bytes = file(&[film, sound(entry(b"alac", 0, 16, 44_100, &apple(16, 44_100)))], false);
    assert_eq!(of(&bytes), Some(quality("ALAC", Some(44_100), Some(16), Some(true))));
    assert_eq!(of(&file(&[track(b"vide", entry(b"avc1", 0, 0, 0, &[0; 90]))], false)), None, "no sound");
}

#[test]
fn aac_has_no_depth_and_he_aac_the_rate_it_plays_at() {
    let known = |hz| Some(quality("AAC", hz, None, Some(false)));
    // Kind 2 is the plain one. 4: 44,100. 7: 22,050. 6: 24,000. 3: 48,000.
    assert_eq!(of(&aac_file(&packed(&[(2, 5), (4, 4), (2, 4), (0, 3)]))), known(Some(44_100)));
    assert_eq!(of(&aac_file(&packed(&[(2, 5), (15, 4), (48_000, 24), (2, 4), (0, 3)]))), known(Some(48_000)), "a rate written out");
    // Said ahead of everything: with and without joined stereo.
    for kind in [5, 29] { assert_eq!(of(&aac_file(&packed(&[(kind, 5), (7, 4), (1, 4), (4, 4), (2, 5)]))), known(Some(44_100))); }
    // Said behind it.
    let behind = |is: u32| packed(&[(2, 5), (6, 4), (2, 4), (0, 3), (0x2b7, 11), (5, 5), (is, 1), (3, 4)]);
    assert_eq!(of(&aac_file(&behind(1))), known(Some(48_000)));
    assert_eq!(of(&aac_file(&behind(0))), known(Some(24_000)), "it says that it is not");
    // Not said at all: at 22,050 it may play at 44,100.
    for low in [6, 7, 8] { assert_eq!(of(&aac_file(&packed(&[(2, 5), (low, 4), (2, 4), (0, 3)]))), known(None)); }
    assert_eq!(of(&aac_file(&packed(&[(31, 5), (10, 6), (3, 4), (2, 4)]))), known(None), "xHE-AAC");
    assert_eq!(of(&aac_file(&packed(&[(31, 5), (4, 6), (4, 4), (2, 4)]))), None, "a lossless kind nobody uses");
}

/// FLAC's own box: 96,000 in 20 bits, two channels, 24 bits.
fn flac_info() -> Vec<u8> {
    let info = [&[0, 0, 0, 0, 0x80, 0, 0, 34][..], &[0; 10], &((96_000u64 << 44 | 1 << 41 | 23 << 36).to_be_bytes()), &[0; 16]].concat();
    a_box(b"dfLa", &info)
}

#[test]
fn other_sound_in_an_m4a_is_what_it_says() {
    assert_eq!(of(&file(&[sound(entry(b"fLaC", 0, 16, 0, &flac_info()))], true)), Some(quality("FLAC", Some(96_000), Some(24), Some(true))));
    assert_eq!(of(&file(&[sound(entry(b"mp4a", 0, 16, 44_100, &esds(0x6b, &[])))], true)), Some(quality("MP3", None, None, Some(false))), "its rate is said nowhere that can be relied on");
    assert_eq!(of(&file(&[sound(entry(b"Opus", 0, 16, 48_000, &[]))], true)), Some(quality("Opus", Some(48_000), None, Some(false))));
    assert_eq!(of(&file(&[sound(entry(b"drms", 0, 16, 44_100, &apple(16, 44_100)))], true)), None, "locked, and anything else");
}

#[test]
fn a_file_cut_off_anywhere_says_nothing() {
    let whole = file(&[sound(entry(b"alac", 0, 24, 48_000, &apple(24, 96_000)))], true);
    let own = whole.windows(4).rposition(|four| four == b"alac").unwrap() + 32;
    for end in 0..own {
        // Cut on the disk, and cut on its way here.
        assert_eq!(of(&whole[..end]), None, "{end}");
        assert_eq!(look(whole.len() as u64, &whole[..end]).0, None, "{end}");
    }
    assert_eq!(of(b"ID3\x04 and nothing of a box"), None);
    assert_eq!(of(&[0; 9_000]), None);
    assert_eq!(of(&[0xff; 9_000]), None);
}

#[test]
fn no_size_in_the_file_is_believed_beyond_the_box_it_is_in() {
    let good = file(&[sound(entry(b"alac", 0, 24, 48_000, &apple(24, 96_000)))], true);
    let expected = of(&good).unwrap();
    // Any four bytes up to the codec's own box, read as a size or anything else, may be a lie: it
    // must end, within its pieces, and never with a figure that is not in the codec's box.
    let last = good.windows(4).rposition(|four| four == b"alac").unwrap() - 4;
    for at in 0..=last {
        for lie in [0, 1, 7, 8, 0x7fff_ffff, u32::MAX] {
            let mut bytes = good.clone();
            bytes[at..at + 4].copy_from_slice(&u32::to_be_bytes(lie));
            let (read, asked) = look(bytes.len() as u64, &bytes);
            assert!(asked.len() <= MOST, "{at} {lie}");
            assert!(read.is_none() || read.as_ref() == Some(&expected), "{at} {lie}: {read:?}");
        }
    }
}

#[test]
fn boxes_without_end_are_given_up() {
    // Millions of empty boxes; a size of 64 bits that goes round; one that is said to be nothing.
    let empty: Vec<u8> = std::iter::repeat_n(a_box(b"free", &[]), 100_000).flatten().collect();
    let (read, asked) = look(empty.len() as u64, &empty);
    assert!(read.is_none() && asked.len() <= MOST, "{asked:?}");
    // Large ones, so that each costs a piece.
    let large: Vec<u8> = std::iter::repeat_n(a_box(b"free", &[0; 5_000]), 100).flatten().collect();
    let (read, asked) = look(large.len() as u64, &large);
    assert!(read.is_none() && asked.len() == MOST, "{asked:?}");
    let round = [&1u32.to_be_bytes()[..], b"free", &u64::MAX.to_be_bytes(), &[0; 100]].concat();
    assert_eq!(of(&round), None);
    assert_eq!(look(u64::MAX, &round).0, None);
    let nothing = [&1u32.to_be_bytes()[..], b"free", &0u64.to_be_bytes(), &[0; 100]].concat();
    assert_eq!(of(&nothing), None);
}

#[test]
fn a_box_of_64_bits_and_one_to_the_end_are_ordinary() {
    let moov = boxes(b"moov", &[sound(entry(b"alac", 0, 24, 48_000, &apple(24, 96_000)))]);
    let data = [&1u32.to_be_bytes()[..], b"mdat", &(16 + 9_000u64).to_be_bytes(), &[1; 9_000]].concat();
    let mut bytes = [a_box(b"ftyp", b"M4A "), data, moov].concat();
    let at = bytes.windows(4).position(|four| four == b"moov").unwrap() - 4;
    assert!(of(&bytes).is_some());
    bytes[at..at + 4].copy_from_slice(&[0; 4]);
    assert_eq!(of(&bytes), Some(quality("ALAC", Some(96_000), Some(24), Some(true))));
}

#[test]
fn what_makes_no_sense_in_the_codecs_own_box_is_not_repeated() {
    for (bits, hz) in [(0, 44_100), (17, 44_100), (255, 44_100), (24, 0), (24, 999), (24, u32::MAX)] {
        assert_eq!(of(&file(&[sound(entry(b"alac", 0, 24, 48_000, &apple(bits, hz)))], true)), None, "{bits} {hz}");
    }
}

#[test]
fn a_failed_read_is_a_failure_and_not_an_unclear_file() {
    let read = futures_now(read(90_000, async |_: u64, _: usize| Err::<Vec<u8>, _>("away")));
    assert_eq!(read, Err("away"));
}

/// A box whose size is written in 64 bits, as `size`.
fn long_box(kind: &[u8; 4], size: u64, inside: &[u8]) -> Vec<u8> { [&1u32.to_be_bytes()[..], kind, &size.to_be_bytes(), inside].concat() }

fn places(bytes: &[u8], what: &[u8]) -> Vec<usize> { (0..bytes.len() - what.len()).filter(|at| bytes[*at..].starts_with(what)).collect() }

/// The first track has no box of its codec's own. Its sizes are made to reach to the second
/// track's (O13's file). What is there is not the first track's.
#[test]
fn a_box_that_reaches_into_the_next_track_brings_nothing_from_there() {
    let good = sound(entry(b"alac", 0, 24, 48_000, &apple(24, 96_000)));
    for long in [false, true] {
        let bare = entry(b"alac", 0, 16, 44_100, &if long { long_box(b"free", 28, &[0; 12]) } else { a_box(b"free", &[0; 20]) });
        let bare = if long { long_box(b"alac", bare.len() as u64 + 8, &bare[8..]) } else { bare };
        let mut bytes = file(&[sound(bare.clone()), good.clone()], true);
        assert_eq!(of(&bytes), None, "it has none");
        let entry = places(&bytes, &bare)[0];
        let free = places(&bytes, b"free")[0] - 4;
        let own = *places(&bytes, &apple(24, 96_000)).last().unwrap();
        assert!(entry < free && free < own);
        for (at, reaches) in [(free, own), (entry, own + 36)] {
            let size = (reaches - at) as u64;
            if long { bytes[at + 8..at + 16].copy_from_slice(&size.to_be_bytes()) } else { bytes[at..at + 4].copy_from_slice(&(size as u32).to_be_bytes()) }
        }
        assert_eq!(of(&bytes), None, "long: {long}");
    }
}

#[test]
fn the_codecs_own_box_is_not_smaller_than_its_head_nor_so_large_that_its_end_goes_round() {
    let own = apple(24, 96_000);
    for size in [2u32, 4, 7] {
        let own = [&size.to_be_bytes()[..], &own[4..]].concat();
        assert_eq!(of(&file(&[sound(entry(b"alac", 0, 24, 48_000, &own))], true)), None, "{size}");
    }
    for size in [0, 8, 15, u64::MAX, u64::MAX - 8, u64::MAX - 400] {
        assert_eq!(of(&file(&[sound(entry(b"alac", 0, 24, 48_000, &long_box(b"alac", size, &own[8..])))], true)), None, "{size}");
    }
    assert!(of(&file(&[sound(entry(b"alac", 0, 24, 48_000, &long_box(b"alac", 44, &own[8..])))], true)).is_some());
}

/// One of every kind that is read: its name, the file, and its codec's own box.
fn every_kind() -> Vec<(&'static str, Vec<u8>, Vec<u8>)> {
    let (studio, cd, info) = (apple(24, 96_000), apple(16, 44_100), flac_info());
    let aac = esds(0x40, &packed(&[(2, 5), (4, 4), (2, 4), (0, 3)]));
    let doubled = esds(0x40, &packed(&[(2, 5), (6, 4), (2, 4), (0, 3), (0x2b7, 11), (5, 5), (1, 1), (3, 4)]));
    let mp3 = esds(0x6b, &[]);
    let opus = a_box(b"dOps", &[0, 2, 1, 56, 0, 0, 187, 128, 0, 0, 0]);
    let wave = boxes(b"wave", &[a_box(b"frma", b"alac"), studio.clone()]);
    let film = track(b"vide", entry(b"avc1", 0, 0, 0, &[0; 90]));
    let one = |kind, version, own: &[u8], first| file_of(5_000, &[sound(entry(kind, version, 16, 44_100, own))], first);
    vec![
        ("Apple Lossless, moov first", one(b"alac", 0, &studio, true), studio.clone()),
        ("Apple Lossless, moov last", one(b"alac", 0, &cd, false), cd.clone()),
        ("QuickTime 1", one(b"alac", 1, &studio, true), studio.clone()),
        ("QuickTime 2", one(b"alac", 2, &studio, true), studio.clone()),
        ("QuickTime 1, wrapped", one(b"alac", 1, &wave, false), studio),
        ("AAC", one(b"mp4a", 0, &aac, true), aac),
        ("HE-AAC", one(b"mp4a", 0, &doubled, true), doubled),
        ("MP3", one(b"mp4a", 0, &mp3, true), mp3),
        ("FLAC", one(b"fLaC", 0, &info, true), info),
        ("Opus", one(b"Opus", 0, &opus, true), opus),
        ("a film ahead", file_of(5_000, &[film, sound(entry(b"alac", 0, 16, 44_100, &cd))], true), cd),
    ]
}

/// Random damage, always the same (a failure names its kind and round). [`look`] sees to it that
/// no piece is too large or goes past the end.
#[test]
fn files_damaged_at_random_end_too() {
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut any = |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % below as u64) as usize
    };
    for (name, whole, own) in every_kind() {
        let expected = of(&whole);
        assert!(expected.is_some(), "{name}");
        let (mut same, mut nothing) = (0, 0);
        for round in 0..2_000 {
            let mut bytes = whole.clone();
            // Half of them keep the codec's own box as it is.
            let kept = any(2) == 0;
            for _ in 0..=any(3) {
                let near = places(&bytes, b"moov").first().map_or(0, |at| at - 4);
                let end = if kept { *places(&bytes, &own).last().expect("it is kept") } else { bytes.len().min(near + 1_400) };
                let at = near + any(end.saturating_sub(near + 9).max(1));
                match any(5) {
                    0 => bytes[at] = any(256) as u8,
                    1 => bytes[at..at + 4].copy_from_slice(&[0, 1, 7, 8, 28, 0x7fff_ffff, u32::MAX, any(3_000) as u32][any(8)].to_be_bytes()),
                    2 => bytes[at..at + 8].copy_from_slice(&[0, 1, 1 << 32, u64::MAX, u64::MAX - any(3_000) as u64][any(5)].to_be_bytes()),
                    3 => drop(bytes.drain(at..at + 1 + any(8))),
                    _ => { let again = bytes[at..at + 8].to_vec(); bytes.splice(at..at, again); }
                }
            }
            if !kept && any(6) == 0 { bytes.truncate(1 + any(bytes.len())); }
            // Its size as it was listed, and sizes that are a lie.
            let size = match any(6) { 0 => i64::MAX as u64, 1 => u64::MAX, 2 => 1 + any(bytes.len()) as u64, _ => bytes.len() as u64 };
            let (read, asked) = look(size, &bytes);
            assert!(asked.len() <= MOST, "{name}, round {round}: {asked:?}");
            match read {
                None => nothing += 1,
                Some(read) => {
                    if read == *expected.as_ref().unwrap() { same += 1 } else { assert!(!kept, "{name}, round {round}: {read:?} is in no box of the codec's own") }
                    assert!(read.hz.is_none_or(|hz| (1_000..=1_000_000).contains(&hz)) && (read.bits.is_none() || read.lossless == Some(true)), "{name}, round {round}: {read:?}");
                }
            }
        }
        assert!(same > 100 && nothing > 100, "{name}: damage that does nothing, or leaves nothing: {same}, {nothing}");
    }
}
