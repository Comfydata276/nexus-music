//! What an app's own player found in the sound it is playing: the second witness beside the
//! server's list, and the one that knows what a conversion came at.

use super::Quality;
use super::words::is_one_of;
use serde::Deserialize;

/// What sort of sound it is. The player's name for anything else is left out: then nothing was
/// heard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Codec {
    Flac,
    Alac,
    /// Sound with nothing packed. It counts for a WAV or an AIFF alone: a player says the same
    /// of any sound it has unpacked itself.
    Pcm,
    Mp3,
    Aac,
    Opus,
    Vorbis,
}

/// Read from the file's or the codec's own header, never from what goes to the sound card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Heard {
    pub codec: Codec,
    /// Samples a second. 0: not known, as with the two below.
    #[serde(default)]
    pub hz: u32,
    #[serde(default)]
    pub bits: u8,
    /// Bits a second: of an MP3 what its frames have ([`crate::whole::mp3_kbps`]), or the average
    /// it states.
    #[serde(default)]
    pub bitrate: u32,
}

impl Heard {
    /// As the list would have it. `suffix`: the ending of the song's file.
    fn quality(self, suffix: &str) -> Option<Quality> {
        let (format, lossless) = match self.codec {
            Codec::Flac => ("FLAC", true),
            Codec::Alac => ("ALAC", true),
            Codec::Pcm if is_one_of(suffix, &["wav"]) => ("WAV", true),
            Codec::Pcm if is_one_of(suffix, &["aiff", "aif"]) => ("AIFF", true),
            Codec::Pcm => return None,
            Codec::Mp3 => ("MP3", false),
            Codec::Aac => ("AAC", false),
            Codec::Opus => ("Opus", false),
            Codec::Vorbis => ("Vorbis", false),
        };
        let hz = match self.codec {
            // By its definition, whatever it was made from.
            Codec::Opus => 48_000,
            // It may be the half of what the file plays at: a player need not notice (HE-AAC).
            Codec::Aac if self.hz <= 24_000 => 0,
            _ => self.hz,
        };
        Some(Quality { format: Some(format.into()), hz: (hz > 0).then_some(hz), bits: (lossless && self.bits > 0).then_some(self.bits), lossless: Some(lossless) })
    }
}

/// What to say of the file that is played **as it is**: the list's facts, unless the player finds
/// another sound in it, as the file was changed since the server read it. `listed`: from
/// [`super::Book::of`]. (For a song that isn't playing, that alone is said.)
///
/// Another sound is another codec, or, of a lossless one, other kHz. Of a lossy file a player may
/// not know the kHz: there the list has the more of it. With all that alike and only the depths
/// different, one of the two is of another file, and nobody can tell which: no depth is said. (So
/// a player that does not have the depth from the file's own header gives 0.)
pub fn facts(listed: Option<&Quality>, heard: Option<&Heard>, suffix: &str) -> Option<Quality> {
    let heard = heard.and_then(|heard| heard.quality(suffix));
    let (Some(listed), Some(heard)) = (listed, &heard) else { return listed.cloned().or(heard) };
    let differ = |a: Option<u32>, b: Option<u32>| a.zip(b).is_some_and(|(a, b)| a != b);
    let lossless = heard.lossless == Some(true);
    if listed.format != heard.format || listed.lossless != heard.lossless || lossless && differ(listed.hz, heard.hz) {
        return Some(heard.clone());
    }
    let mut said = listed.clone();
    if lossless {
        said.hz = said.hz.or(heard.hz);
        said.bits = if said.bits.zip(heard.bits).is_some_and(|(a, b)| a != b) { None } else { said.bits.or(heard.bits) };
    }
    Some(said)
}

/// The ending to go by for a kept copy that is **not** the server's file any more (another size), in
/// the place of the song's own: that one is of the file there is now, which may be of another kind.
/// `song`: the song's. It stays where it fits what the player found, or nothing was found.
pub fn ending_of_copy<'a>(heard: Option<&Heard>, song: &'a str) -> &'a str {
    let (own, fits): (&'static str, &[&str]) = match heard.map(|heard| heard.codec) {
        // (Unpacked by the player: that says nothing of the file.)
        None | Some(Codec::Pcm) => return song,
        Some(Codec::Mp3) => ("mp3", &["mp3"]),
        Some(Codec::Flac) => ("flac", &["flac", "ogg", "oga"]),
        Some(Codec::Alac) => ("m4a", &["m4a", "mp4", "m4b", "caf"]),
        Some(Codec::Aac) => ("m4a", &["m4a", "mp4", "m4b", "aac"]),
        Some(Codec::Opus) => ("opus", &["opus", "ogg", "oga"]),
        Some(Codec::Vorbis) => ("ogg", &["ogg", "oga"]),
    };
    // Matroska holds anything.
    if is_one_of(song, fits) || is_one_of(song, &["mka", "webm"]) { song } else { own }
}

/// The rates an MP3 can have, in kbps.
const RATES: [u32; 18] = [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 192, 224, 256, 320];

/// The rate that an average of so many bits a second is of, if it is within a twenty-fifth of
/// one: what the server converts to has one rate from end to end, and the average has the bytes
/// around the sound in it.
fn rate(bitrate: u64) -> Option<u32> {
    let far = |rate: u32| (u64::from(rate) * 1_000).abs_diff(bitrate);
    RATES.into_iter().min_by_key(|rate| far(*rate)).filter(|rate| far(*rate) * 25 <= u64::from(*rate) * 1_000)
}

/// Whether so many bytes are about so many seconds at this rate: within a twenty-fifth, and a
/// second more or less, as lengths are given in whole ones. With either unknown nothing speaks
/// against it.
fn bears_out(bytes: u64, seconds: u32, bitrate: u32) -> bool {
    let (bits, rate, seconds) = (bytes.saturating_mul(8), u64::from(bitrate), u64::from(seconds));
    bytes == 0 || seconds == 0 || bits.saturating_mul(25) <= rate * (seconds + 1) * 26 && bits.saturating_mul(25) >= rate * (seconds - 1) * 24
}

/// The rate of an MP3 that a song was converted to, in kbps, for [`super::words::converted`]: as
/// the player reads it off the MP3; before that is opened, from the size of one that is on this
/// device whole, in bytes and seconds. 0: not known yet. **Never the rate that was asked for:** the
/// server's encoder goes lower where a song has few kHz.
///
/// Give both where both are known: a rate that the size does not bear out is not said. Such an MP3
/// is no conversion, but an old copy of the song's file, with a rate that changes: its first frame
/// says nothing of the rest. (What the server converts has no picture in it.)
pub fn arriving(heard: Option<&Heard>, size: Option<(u64, u32)>) -> u32 {
    if let Some(heard) = heard.filter(|heard| heard.codec == Codec::Mp3 && heard.bitrate > 0) {
        if size.is_some_and(|(bytes, seconds)| !bears_out(bytes, seconds, heard.bitrate)) {
            return 0;
        }
        return rate(heard.bitrate.into()).unwrap_or(heard.bitrate.saturating_add(500) / 1_000);
    }
    size.filter(|(_, seconds)| *seconds > 0).and_then(|(bytes, seconds)| rate(bytes.saturating_mul(8) / u64::from(seconds))).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heard(codec: Codec, hz: u32, bits: u8) -> Heard {
        Heard { codec, hz, bits, bitrate: 0 }
    }

    fn quality(format: &'static str, hz: u32, bits: u8, lossless: bool) -> Quality {
        Quality { format: Some(format.into()), hz: (hz > 0).then_some(hz), bits: (bits > 0).then_some(bits), lossless: Some(lossless) }
    }

    fn mp3(bitrate: u32) -> Heard {
        Heard { bitrate, ..heard(Codec::Mp3, 44_100, 0) }
    }

    #[test]
    fn what_the_player_finds_is_said_where_the_list_has_nothing() {
        for (suffix, found, said) in [
            ("flac", heard(Codec::Flac, 96_000, 24), Some(quality("FLAC", 96_000, 24, true))),
            ("m4a", heard(Codec::Alac, 48_000, 0), Some(quality("ALAC", 48_000, 0, true))),
            ("WAV", heard(Codec::Pcm, 44_100, 16), Some(quality("WAV", 44_100, 16, true))),
            ("aif", heard(Codec::Pcm, 44_100, 24), Some(quality("AIFF", 44_100, 24, true))),
            // Unpacked by the player: that says nothing of the file.
            ("flac", heard(Codec::Pcm, 48_000, 16), None),
            // No depth for a lossy one, whatever the player says it hands on.
            ("mp3", heard(Codec::Mp3, 22_050, 16), Some(quality("MP3", 22_050, 0, false))),
            ("m4a", heard(Codec::Aac, 44_100, 16), Some(quality("AAC", 44_100, 0, false))),
            ("m4a", heard(Codec::Aac, 22_050, 16), Some(quality("AAC", 0, 0, false))),
            ("opus", heard(Codec::Opus, 44_100, 0), Some(quality("Opus", 48_000, 0, false))),
        ] {
            assert_eq!(facts(None, Some(&found), suffix), said, "{suffix}: {found:?}");
        }
        assert_eq!(facts(None, None, "flac"), None);
    }

    #[test]
    fn the_list_is_said_unless_the_player_finds_another_sound() {
        let alac = quality("ALAC", 96_000, 24, true);
        let of = |listed: &Quality, found: Heard, suffix: &str| facts(Some(listed), Some(&found), suffix);
        assert_eq!(facts(Some(&alac), None, "m4a"), Some(alac.clone()), "a song in a list, or one that isn't open yet");
        for less in [heard(Codec::Alac, 96_000, 0), heard(Codec::Alac, 0, 0), heard(Codec::Alac, 96_000, 24), heard(Codec::Pcm, 48_000, 16)] {
            assert_eq!(of(&alac, less, "m4a"), Some(alac.clone()), "the list has the more of it: {less:?}");
        }
        // One of the two is of another file, and which cannot be told.
        assert_eq!(of(&alac, heard(Codec::Alac, 96_000, 16), "m4a"), Some(quality("ALAC", 96_000, 0, true)));
        assert_eq!(of(&quality("FLAC", 44_100, 16, true), heard(Codec::Flac, 44_100, 24), "flac"), Some(quality("FLAC", 44_100, 0, true)));
        // The file was changed since the server read it.
        assert_eq!(of(&alac, heard(Codec::Alac, 44_100, 16), "m4a"), Some(quality("ALAC", 44_100, 16, true)));
        assert_eq!(of(&alac, heard(Codec::Aac, 44_100, 0), "m4a"), Some(quality("AAC", 44_100, 0, false)));
        assert_eq!(of(&quality("AAC", 44_100, 0, false), heard(Codec::Alac, 44_100, 16), "m4a"), Some(quality("ALAC", 44_100, 16, true)));
        // What the list leaves out: a lossless file's own header says it.
        assert_eq!(of(&quality("FLAC", 44_100, 0, true), heard(Codec::Flac, 44_100, 16), "flac"), Some(quality("FLAC", 44_100, 16, true)));
        // HE-AAC: the list has the kHz it plays at, or knows that nobody can tell.
        for listed in [quality("AAC", 44_100, 0, false), quality("AAC", 0, 0, false)] {
            for hz in [22_050, 48_000] {
                assert_eq!(of(&listed, heard(Codec::Aac, hz, 0), "m4a"), Some(listed.clone()), "{hz}");
            }
        }
    }

    /// Kept as an MP3; the server's file is a FLAC now, and the other way round.
    #[test]
    fn a_kept_copy_has_the_name_of_what_is_in_it() {
        use crate::nexus::quality::words::{File, Line};
        let line = |song: &str, found: Option<Heard>| {
            let suffix = ending_of_copy(found.as_ref(), song);
            let quality = facts(None, found.as_ref(), suffix);
            File { suffix, kbps: 0, quality: quality.as_ref() }.line()
        };
        let said = |text: &str, lossless| Line { text: text.into(), lossless };
        assert_eq!(line("flac", Some(mp3(256_000))), said("MP3", false));
        assert_eq!(line("mp3", Some(heard(Codec::Flac, 44_100, 16))), said("FLAC · 44.1 kHz · 16-bit", true));
        assert_eq!(line("flac", Some(heard(Codec::Alac, 48_000, 24))), said("M4A · 48 kHz · 24-bit", true));
        assert_eq!(line("FLAC", Some(heard(Codec::Aac, 44_100, 0))), said("M4A", false));
        for (codec, name) in [(Codec::Opus, "opus"), (Codec::Vorbis, "ogg")] {
            assert_eq!(ending_of_copy(Some(&heard(codec, 48_000, 0)), "flac"), name);
        }
        // The same kind as now, by whichever of its endings; and what tells nothing.
        for (song, codec) in [("flac", Codec::Flac), ("ogg", Codec::Flac), ("ogg", Codec::Opus), ("oga", Codec::Vorbis), ("mp4", Codec::Alac), ("aac", Codec::Aac), ("mka", Codec::Mp3), ("wav", Codec::Pcm), ("flac", Codec::Pcm)] {
            assert_eq!(ending_of_copy(Some(&heard(codec, 44_100, 0)), song), song, "{codec:?}");
        }
        assert_eq!(ending_of_copy(None, "flac"), "flac");
    }

    #[test]
    fn a_conversion_has_the_rate_it_came_at() {
        assert_eq!(arriving(None, None), 0);
        for (bitrate, kbps) in [(160_000, 160), (192_914, 192), (320_000, 320), (0, 0)] {
            assert_eq!(arriving(Some(&mp3(bitrate)), None), kbps, "{bitrate}");
        }
        assert_eq!(arriving(Some(&mp3(239_700)), None), 240, "of no one rate: as it is");
        // One that is on this device, before it is opened; and what the player says goes first.
        assert_eq!(arriving(None, Some((4_812_000, 200))), 192);
        assert_eq!(arriving(None, Some((5_990_000, 200))), 0, "no rate is near: nothing is claimed");
        assert_eq!(arriving(None, Some((5_990_000, 0))), 0);
        assert_eq!(arriving(Some(&mp3(160_000)), Some((4_012_000, 200))), 160);
        assert_eq!(arriving(Some(&heard(Codec::Flac, 44_100, 16)), Some((4_812_000, 200))), 192, "of the song before");
    }

    /// An old copy of an MP3 whose own rate changes looks like a conversion: the server's file has
    /// another size by now.
    #[test]
    fn a_rate_that_the_size_does_not_bear_out_is_not_said() {
        // 245 kbps on the whole, with a quiet beginning; and the other way round.
        assert_eq!(arriving(Some(&mp3(128_000)), Some((6_125_000, 200))), 0);
        assert_eq!(arriving(Some(&mp3(320_000)), Some((6_125_000, 200))), 0);
        // A real one, also a very short one whose length was rounded; and with nothing to hold it against.
        for (bytes, seconds) in [(6_400_000, 200), (6_401_500, 200), (345_000, 10), (300_000, 10), (0, 200), (6_400_000, 0)] {
            assert_eq!(arriving(Some(&mp3(256_000)), Some((bytes, seconds))), 256, "{bytes} in {seconds}");
        }
    }
}
