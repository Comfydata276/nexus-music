//! How a song is asked for, to be played or saved as a download, and whether what came of it is
//! the whole song, so that it may be kept. One rule for every app: a song taken for cut short that is not is fetched for
//! nothing, again and again; one taken for whole that is not ends early for as long as it is kept.
//!
//! A file as it is has a size: that decides, whatever is in it. **What the server converts has
//! none**, and it can end early without the server saying so. There the length in time is held
//! against the rate it came at, which is read from the MP3 itself: the encoder goes lower than it
//! was asked to where a song has few kHz (an MP3 of 24 kHz or less has 160 kbps at most), and the
//! server does not say so. The rate of the song's own file has no part in it: the server makes an
//! MP3 of 320 kbps from an Opus file of 128 if it is asked to.
use std::io::{Read, Seek, SeekFrom};

use crate::model::Song;

/// The file of a song at the music server. 0: not known, as the `size` of a flow's songs always is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct File {
    /// This app can play a file of that kind as it is.
    pub plays: bool,
    pub kbps: u32,
    pub size: u64,
    pub seconds: u32,
}

/// The rate of a conversion where there is no limit: the most an MP3 can have.
const MOST_KBPS: u32 = 320;

/// How a song is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asked {
    /// As the server has it. `size`: in bytes, as the library gives it. 0: not known, as with
    /// `seconds` below.
    AsItIs { size: u64 },
    /// As an MP3 at this rate, **from its beginning**: what is asked for from a later moment on
    /// is never the whole song.
    Converted { seconds: u32, kbps: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Came {
    Whole,
    Nothing,
    /// Not as many bytes as the server said it would send, or as the library has for the file.
    OtherSize,
    /// A conversion that is over long before the song is.
    CutShort,
}

impl Asked {
    /// `limit`: the most kbps the person wants, for playing on this network or for downloads. 0:
    /// none. A file that is known to be within it is taken as it is, **whatever kind it is**:
    /// converted it would be bigger and no better.
    pub fn within(limit: u32, file: File) -> Self {
        if file.plays && (limit == 0 || (1..=limit).contains(&file.kbps)) {
            Self::AsItIs { size: file.size }
        } else {
            Self::Converted { seconds: file.seconds, kbps: if limit == 0 { MOST_KBPS } else { limit } }
        }
    }

    /// About how many bytes will come, to show how far it is. `came_at`: from [`mp3_kbps`], once
    /// the beginning is there. 0: nobody knows. (A length the server states goes before it.)
    pub fn expected(self, came_at: Option<u32>) -> u64 {
        match self {
            Self::AsItIs { size } => size,
            Self::Converted { seconds, kbps } => u64::from(seconds) * u64::from(came_at.map_or(kbps, |came| came.min(kbps))) * 125,
        }
    }

    /// What came of it, now that the server has nothing more to send, or of a file that is there
    /// from before. `stated`: the length the server gave with its answer, where it gave one: it
    /// goes before the library's, as a song may have been retagged since. Of one that was carried on
    /// from the middle it is the length of the whole file (`Content-Range`). `file` is what came,
    /// from its first byte; only a conversion's beginning is read. If it cannot be, the rate is
    /// taken to be the one asked for.
    pub fn came(self, bytes: u64, stated: Option<u64>, file: impl Read + Seek) -> Came {
        let size = stated.or(match self {
            Self::AsItIs { size } if size > 0 => Some(size),
            _ => None,
        });
        if bytes == 0 {
            Came::Nothing
        } else if size.is_some_and(|size| size != bytes) {
            Came::OtherSize
        } else if matches!(self, Self::Converted { .. }) && bytes < self.expected(mp3_kbps(file)) / 5 * 4 {
            Came::CutShort
        } else {
            Came::Whole
        }
    }

    /// The song to save with a download that came whole. `bytes`: how many came, all of the file;
    /// `content_type`: what the answer said it is.
    ///
    /// A file as it is may be another than the song's at the library: written again since, or of
    /// another album whose file the server gives in its place. Its size and kind are then what came,
    /// so that [`crate::renamed`] knows the file for what it is. A conversion says nothing of the
    /// file it was made from: the song stays as it is.
    pub fn to_save(self, song: &Song, bytes: u64, content_type: &str) -> Song {
        let mut song = song.clone();
        if matches!(self, Self::AsItIs { .. }) {
            song.size = bytes;
            if let Some(kinds) = kinds(content_type).filter(|kinds| !kinds.iter().any(|kind| song.suffix.eq_ignore_ascii_case(kind))) {
                song.suffix = kinds[0].to_owned();
            }
        }
        song
    }
}

/// The endings of the files that the music server sends under a `Content-Type`, the usual one
/// first. None: a type that says nothing, and the song's own ending stands.
fn kinds(content_type: &str) -> Option<&'static [&'static str]> {
    let kind = content_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    Some(match kind.as_str() {
        "audio/flac" | "audio/x-flac" => &["flac"],
        "audio/mpeg" | "audio/mp3" => &["mp3"],
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => &["m4a", "mp4", "m4b"],
        "audio/aac" => &["aac"],
        "audio/ogg" => &["ogg", "opus", "oga"],
        "audio/wav" | "audio/x-wav" => &["wav"],
        "audio/aiff" | "audio/x-aiff" => &["aiff", "aif"],
        "audio/webm" => &["webm"],
        "audio/x-ms-wma" => &["wma"],
        _ => return None,
    })
}

/// How far into an MP3's sound is looked for its first two frames: the longest has 1441 bytes, and
/// a tag can be followed by a few empty ones.
const NEAR: u64 = 4096;

/// The rate of an MP3's sound in kbps, for one with the same rate from end to end, as the server
/// makes them. None: this is no beginning of an MP3, or not enough of one yet.
///
/// It is what the second frame has. The first can be the encoder's own note about the file, at a
/// rate that the sound hasn't.
pub fn mp3_kbps(mut file: impl Read + Seek) -> Option<u32> {
    let mut head = [0; 10];
    file.seek(SeekFrom::Start(0)).ok()?;
    file.read_exact(&mut head).ok()?;
    let mut sound = 0;
    if head.starts_with(b"ID3") {
        // Its length has seven bits to a byte.
        sound = 10 + head[6..].iter().fold(0, |length, byte| length << 7 | u64::from(byte & 0x7f));
    }
    file.seek(SeekFrom::Start(sound)).ok()?;
    let mut near = Vec::new();
    file.take(NEAR).read_to_end(&mut near).ok()?;
    let frame = |at: usize| near.get(at..).and_then(mp3_frame);
    // Two bytes that look like a frame's may be anything; one frame right after another is sound.
    let second = |at: usize| frame(at + frame(at)?.1);
    let (kbps, _) = (0..near.len()).find_map(second).or_else(|| (0..near.len()).find_map(frame))?;
    Some(kbps)
}

/// The rate in kbps and the length in bytes of the MP3 frame that begins here, if one does.
fn mp3_frame(bytes: &[u8]) -> Option<(u32, usize)> {
    const FULL: [u32; 14] = [32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
    const LOW: [u32; 14] = [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    let &[0xff, kind, rates, ..] = bytes else { return None };
    // MPEG 1, or 2 and 2.5: those have half as many samples to a frame, at a half or a quarter of
    // the kHz. All of layer 3.
    let (table, samples, part) = match (kind >> 5, kind >> 3 & 3, kind >> 1 & 3) {
        (7, 3, 1) => (FULL, 144_000, 1),
        (7, 2, 1) => (LOW, 72_000, 2),
        (7, 0, 1) => (LOW, 72_000, 4),
        _ => return None,
    };
    let kbps = *table.get(usize::from(rates >> 4).checked_sub(1)?)?;
    let hz = [44_100, 48_000, 32_000].get(usize::from(rates >> 2 & 3))? / part;
    Some((kbps, (samples * kbps / hz + u32::from(rates >> 1 & 1)) as usize))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// The beginnings of frames of silence, with their lengths by the standard.
    const K320: ([u8; 4], usize) = ([0xff, 0xfb, 0xe0, 0x64], 1044); // 44.1 kHz
    const K192: ([u8; 4], usize) = ([0xff, 0xfb, 0xb4, 0x64], 576); // 48 kHz
    const K128: ([u8; 4], usize) = ([0xff, 0xfb, 0x90, 0x64], 417); // 44.1 kHz
    const K160: ([u8; 4], usize) = ([0xff, 0xf3, 0xe0, 0x64], 522); // 22.05 kHz, the most it can have
    const K64: ([u8; 4], usize) = ([0xff, 0xe3, 0x88, 0x64], 576); // 8 kHz, the most the server's encoder gives it

    fn frames(of: &[([u8; 4], usize)]) -> Vec<u8> {
        of.iter().flat_map(|(head, length)| head.iter().copied().chain(std::iter::repeat_n(0, length - 4))).collect()
    }

    /// `seconds` at a rate, or as much of it as `part` hundredths.
    fn bytes(seconds: u64, kbps: u64, part: u64) -> u64 {
        seconds * kbps * 125 * part / 100
    }

    fn converted(seconds: u32, kbps: u32, came: u64, of: &[([u8; 4], usize)]) -> Came {
        Asked::Converted { seconds, kbps }.came(came, None, Cursor::new(frames(of)))
    }

    #[test]
    fn a_file_is_converted_only_if_it_must_be() {
        let as_it_is = Asked::AsItIs { size: 9 };
        let at = |kbps| Asked::Converted { seconds: 200, kbps };
        for (what, plays, kbps, limit, asked) in [
            ("no limit", true, 2_890, 0, as_it_is),
            ("over the limit", true, 2_890, 320, at(320)),
            ("an M4A or an MP3 within it", true, 256, 320, as_it_is),
            ("just within it", true, 192, 192, as_it_is),
            ("just over it", true, 193, 192, at(192)),
            ("nobody knows its rate", true, 0, 192, at(192)),
            ("the same, with no limit", true, 0, 0, as_it_is),
            ("of a kind the app can't play", false, 128, 0, at(320)),
            ("the same, with a limit", false, 128, 192, at(192)),
        ] {
            assert_eq!(Asked::within(limit, File { plays, kbps, size: 9, seconds: 200 }), asked, "{what}");
        }
    }

    #[test]
    fn a_file_as_it_is_has_its_size_and_nothing_else_is_asked_of_it() {
        let came = |size, bytes, stated| Asked::AsItIs { size }.came(bytes, stated, Cursor::new(frames(&[K320, K320, K320])));
        assert_eq!(came(5_000_000, 5_000_000, Some(5_000_000)), Came::Whole);
        assert_eq!(came(5_000_000, 5_000_000, None), Came::Whole);
        assert_eq!(came(5_000_000, 5_000_100, Some(5_000_100)), Came::Whole, "retagged since the library was read");
        assert_eq!(came(0, 5_000_000, None), Came::Whole, "nothing is known against it");
        assert_eq!(came(5_000_000, 4_999_999, Some(5_000_000)), Came::OtherSize);
        assert_eq!(came(5_000_000, 4_999_999, None), Came::OtherSize);
        // A song of a flow: no size anywhere but with the file itself.
        assert_eq!((came(0, 648_003, Some(648_003)), came(0, 324_001, Some(648_003))), (Came::Whole, Came::OtherSize));
        assert_eq!(came(5_000_000, 0, Some(0)), Came::Nothing);
        assert_eq!(came(0, 0, None), Came::Nothing);
    }

    #[test]
    fn a_download_is_saved_with_the_size_and_the_kind_that_came() {
        let song = |size, suffix: &str| Song { id: "album-song:32:x".into(), title: "Low tide".into(), size, suffix: suffix.into(), ..Song::default() };
        let as_it_is = |suffix, bytes, kind| {
            let saved = Asked::AsItIs { size: 900 }.to_save(&song(900, suffix), bytes, kind);
            assert_eq!(saved, Song { size: saved.size, suffix: saved.suffix.clone(), ..song(0, "") }, "nothing else changes");
            (saved.size, saved.suffix)
        };
        for (suffix, bytes, kind, size, saved) in [
            ("flac", 900, "audio/flac", 900, "flac"),
            ("flac", 880, "audio/flac", 880, "flac"),
            ("flac", 400, "audio/mpeg", 400, "mp3"),
            ("mp3", 880, "Audio/FLAC; charset=binary", 880, "flac"),
            // One type for several endings: the song's own is as good as any of them.
            ("opus", 880, "audio/ogg", 880, "opus"),
            ("M4B", 880, "audio/mp4", 880, "M4B"),
            ("flac", 880, "audio/ogg", 880, "ogg"),
            ("flac", 880, "application/octet-stream", 880, "flac"),
            ("flac", 880, "", 880, "flac"),
        ] {
            assert_eq!(as_it_is(suffix, bytes, kind), (size, saved.to_owned()), "{suffix} {kind}");
        }
        let made = Asked::Converted { seconds: 200, kbps: 320 };
        assert_eq!(made.to_save(&song(900, "flac"), 400, "audio/mpeg"), song(900, "flac"));
    }

    /// The beginning of an MP3 whose rate changes says nothing of the rest: 320 kbps here, and
    /// less than half of that on the whole.
    #[test]
    fn an_mp3_whose_rate_changes_is_judged_by_its_size_alone() {
        let whole = bytes(200, 140, 100);
        let came = |bytes, stated| Asked::AsItIs { size: whole }.came(bytes, stated, Cursor::new(frames(&[K128, K320, K320])));
        assert_eq!(came(whole, Some(whole)), Came::Whole);
        assert_eq!(came(whole, None), Came::Whole);
        assert_eq!(came(whole - 1, None), Came::OtherSize);
    }

    #[test]
    fn a_conversion_is_judged_by_the_rate_it_came_at() {
        for (what, asked, came_at, of) in [
            ("as asked", 320, 320, [K320, K320, K320]),
            ("another", 192, 192, [K192, K192, K192]),
            ("a song of 22.05 kHz", 320, 160, [K160, K160, K160]),
            ("a song of 8 kHz", 192, 64, [K64, K64, K64]),
            ("after the encoder's own note", 320, 320, [K128, K320, K320]),
        ] {
            assert_eq!(converted(200, asked, bytes(200, came_at, 100), &of), Came::Whole, "{what}");
            // Lengths in whole seconds, and a song that is a little shorter than its file says.
            assert_eq!(converted(200, asked, bytes(200, came_at, 80), &of), Came::Whole, "{what}");
            assert_eq!(converted(200, asked, bytes(200, came_at, 79), &of), Came::CutShort, "{what}");
            assert_eq!(converted(200, asked, 0, &of), Came::Nothing, "{what}");
        }
    }

    #[test]
    fn a_conversion_with_little_known_of_it() {
        // No length in time: whatever came is taken.
        assert_eq!(converted(0, 320, 2_000, &[K320]), Came::Whole);
        // No MP3 to be read: then it should have come as it was asked for.
        assert_eq!(converted(200, 320, bytes(200, 160, 100), &[]), Came::CutShort);
        assert_eq!(converted(200, 320, bytes(200, 320, 100), &[]), Came::Whole);
        // More than was asked for is not asked of it.
        assert_eq!(converted(200, 128, bytes(200, 128, 100), &[K320, K320]), Came::Whole);
        // One that does state its length.
        let stated = |came| Asked::Converted { seconds: 200, kbps: 320 }.came(came, Some(8_000_000), Cursor::new(frames(&[K320, K320])));
        assert_eq!((stated(8_000_000), stated(7_999_999)), (Came::Whole, Came::OtherSize));
    }

    #[test]
    fn the_rate_is_found_behind_a_tag_and_never_past_the_end() {
        let read = |bytes: Vec<u8>| mp3_kbps(Cursor::new(bytes));
        // 20 000 bytes of tag, with something in it that looks like a frame.
        let mut tag = [b"ID3\x04\0\0".as_slice(), &[0, 1, 0x1c, 0x20], &K128.0, &[0; 19_996]].concat();
        assert_eq!(tag.len(), 20_010);
        assert_eq!(read(tag.clone()), None, "its beginning alone");
        tag.extend([0; 30]);
        assert_eq!(read([tag.clone(), frames(&[K320, K320])].concat()), Some(320));
        assert_eq!(read([tag, frames(&[K160])].concat()), Some(160), "the only one there is");
        // What looks like a frame, and no other after it.
        assert_eq!(read([K128.0.to_vec(), vec![0; 60], frames(&[K192, K192])].concat()), Some(192));
        for no_mp3 in [vec![], b"ID3".to_vec(), vec![0xff; 5_000], vec![0; 5_000], b"<html>The server is restarting</html>".to_vec()] {
            assert_eq!(read(no_mp3.clone()), None, "{:?}", no_mp3.first());
        }
        let whole = frames(&[K128, K320]);
        for end in 0..whole.len() {
            let _ = read(whole[..end].to_vec());
        }
    }

    #[test]
    fn how_much_is_to_come() {
        let song = Asked::Converted { seconds: 200, kbps: 320 };
        assert_eq!((song.expected(None), song.expected(Some(160)), song.expected(Some(1_000))), (8_000_000, 4_000_000, 8_000_000));
        assert_eq!((Asked::AsItIs { size: 7 }.expected(Some(160)), Asked::AsItIs { size: 0 }.expected(None)), (7, 0));
        assert_eq!(Asked::Converted { seconds: 0, kbps: 320 }.expected(None), 0);
    }
}
