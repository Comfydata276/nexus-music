//! What is to be said of a file, from what Aurral read of it. Aurral's reader is right about the
//! format of every file, and about kHz and bits of all but M4A: there it gives what the outer
//! box says, which cannot hold a rate above 65,535 and has a bit depth even for AAC. Those files
//! are read here ([`super::header`]).

use nexus_core::nexus::quality::Quality;
use serde::Deserialize;

/// As Aurral has it for one file. (Its reader is `music-metadata`, and `format` is the name it
/// gives the codec.)
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Said {
    pub format: Option<String>,
    pub sample_rate: Option<f64>,
    pub bits_per_sample: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fact {
    Known(Quality),
    /// To be read from the file.
    Header,
    Nothing,
}

pub fn quality(format: &'static str, hz: Option<u32>, bits: Option<u8>, lossless: Option<bool>) -> Quality {
    Quality { format: Some(format.into()), hz, bits, lossless }
}

/// AAC at or below this may be HE-AAC, which plays at double the rate and need not say so.
pub const MAY_BE_DOUBLED: u32 = 24_000;

fn rate(hz: Option<f64>) -> Option<u32> {
    hz.filter(|hz| hz.fract() == 0.0 && (1_000.0..=1_000_000.0).contains(hz)).map(|hz| hz as u32)
}

fn depth(bits: Option<f64>) -> Option<u8> {
    bits.filter(|bits| bits.fract() == 0.0 && (4.0..=64.0).contains(bits)).map(|bits| bits as u8)
}

/// `ending`: of the file's name, in small letters.
pub fn of(ending: &str, said: Option<&Said>) -> Fact {
    let Some(said) = said else { return Fact::Nothing; };
    let Some(codec) = said.format.as_deref() else { return Fact::Nothing; };
    let (hz, bits) = (rate(said.sample_rate), depth(said.bits_per_sample));
    let lossless = |format| quality(format, hz, bits, Some(true));
    Fact::Known(match (codec, ending) {
        (_, "m4a" | "mp4" | "m4b") | ("ALAC" | "MPEG-4/AAC", _) => return Fact::Header,
        ("FLAC", _) => lossless("FLAC"),
        ("PCM" | "IEEE_FLOAT", "wav") => lossless("WAV"),
        ("PCM", "aif" | "aiff") => lossless("AIFF"),
        ("Monkey's Audio", _) => lossless("APE"),
        // It may have been made to lose something, and Aurral does not keep whether it was.
        ("PCM", "wv") => quality("WavPack", hz, None, None),
        ("Vorbis I", _) => quality("Vorbis", hz, None, Some(false)),
        // Whatever it was made from (which is what Aurral says), it plays at this.
        ("Opus", _) => quality("Opus", Some(48_000), None, Some(false)),
        ("AAC", _) => quality("AAC", hz.filter(|hz| *hz > MAY_BE_DOUBLED), None, Some(false)),
        (_, "wma") => quality("WMA", hz, None, None),
        (layer, _) if layer.starts_with("MPEG ") && layer.ends_with(" Layer 3") => quality("MP3", hz, None, Some(false)),
        _ => return Fact::Nothing,
    })
}

#[cfg(test)]
mod tests;
