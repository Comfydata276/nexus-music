//! A song's quality in words, the same in both apps.

use super::Quality;
use serde::Serialize;

/// Endings of files that are lossless whatever is in them. (An `m4a` may be either.)
const LOSSLESS: [&str; 4] = ["flac", "wav", "aiff", "aif"];

/// A song's file as the music server has it.
#[derive(Debug, Clone, Copy)]
pub struct File<'a> {
    /// The ending of its name.
    pub suffix: &'a str,
    /// 0: not known.
    pub kbps: u32,
    /// Of a song that isn't playing, from [`super::Book::of`]; of the one that is, and as it is,
    /// from [`super::facts`].
    pub quality: Option<&'a Quality>,
}

/// The line under the song that plays.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Line {
    pub text: String,
    /// It is drawn in the accent colour.
    pub lossless: bool,
}

impl File<'_> {
    pub fn lossless(&self) -> bool {
        self.quality.and_then(|quality| quality.lossless).unwrap_or_else(|| is_one_of(self.suffix, &LOSSLESS))
    }

    /// Played as it is: "FLAC · 96 kHz · 24-bit", "MP3 · 256 kbps".
    pub fn line(&self) -> Line {
        let name = self.name();
        if name.is_none() {
            return Line::default();
        }
        let lossless = self.lossless();
        let rest = if lossless { [self.khz(), self.bits()] } else { [self.rate(), None] };
        Line { text: joined([name].into_iter().chain(rest), " · "), lossless }
    }

    /// In the details of a song, and in Settings: "FLAC, 96 kHz, 24-bit, 2890 kbps". It is the
    /// file at the server, whatever is played.
    pub fn details(&self) -> String {
        joined([self.name(), self.khz(), self.bits(), self.rate()], ", ")
    }

    fn name(&self) -> Option<String> {
        Some(self.suffix.to_uppercase()).filter(|name| !name.is_empty())
    }

    fn khz(&self) -> Option<String> {
        self.quality?.hz.map(khz)
    }

    fn bits(&self) -> Option<String> {
        self.quality?.bits.map(|bits| format!("{bits}-bit"))
    }

    fn rate(&self) -> Option<String> {
        (self.kbps > 0).then(|| format!("{} kbps", self.kbps))
    }
}

/// Played as an MP3 that was made of it: "MP3 · 192 kbps". `kbps`: from [`super::arriving`]; 0
/// while it is not known.
pub fn converted(kbps: u32) -> Line {
    let rate = (kbps > 0).then(|| format!("{kbps} kbps"));
    Line { text: joined([Some("MP3".to_owned()), rate], " · "), lossless: false }
}

/// The same within a sentence: "192 kbps MP3", or "MP3".
pub fn mp3(kbps: u32) -> String {
    if kbps > 0 { format!("{kbps} kbps MP3") } else { "MP3".to_owned() }
}

pub(super) fn is_one_of(suffix: &str, kinds: &[&str]) -> bool {
    kinds.iter().any(|kind| suffix.eq_ignore_ascii_case(kind))
}

/// "44.1 kHz", "96 kHz", "22.05 kHz": as it is, and never rounded.
fn khz(hz: u32) -> String {
    let (whole, rest) = (hz / 1000, hz % 1000);
    if rest == 0 { format!("{whole} kHz") } else { format!("{whole}.{} kHz", format!("{rest:03}").trim_end_matches('0')) }
}

fn joined(parts: impl IntoIterator<Item = Option<String>>, by: &str) -> String {
    parts.into_iter().flatten().collect::<Vec<_>>().join(by)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quality(format: &'static str, hz: u32, bits: u8, lossless: bool) -> Quality {
        Quality { format: Some(format.into()), hz: (hz > 0).then_some(hz), bits: (bits > 0).then_some(bits), lossless: Some(lossless) }
    }

    fn said(suffix: &str, kbps: u32, quality: Option<Quality>) -> (String, bool, String) {
        let file = File { suffix, kbps, quality: quality.as_ref() };
        let line = file.line();
        (line.text, line.lossless, file.details())
    }

    #[test]
    fn a_file_played_as_it_is() {
        for (suffix, kbps, known, line, lossless, details) in [
            ("flac", 2890, Some(quality("FLAC", 96_000, 24, true)), "FLAC · 96 kHz · 24-bit", true, "FLAC, 96 kHz, 24-bit, 2890 kbps"),
            ("mp3", 256, Some(quality("MP3", 44_100, 0, false)), "MP3 · 256 kbps", false, "MP3, 44.1 kHz, 256 kbps"),
            // Apple Lossless, and AAC under the same ending.
            ("m4a", 900, Some(quality("ALAC", 48_000, 24, true)), "M4A · 48 kHz · 24-bit", true, "M4A, 48 kHz, 24-bit, 900 kbps"),
            ("m4a", 256, Some(quality("AAC", 44_100, 0, false)), "M4A · 256 kbps", false, "M4A, 44.1 kHz, 256 kbps"),
            // Nothing is known of it, or only what kind it is: that much, and no guess.
            ("flac", 900, None, "FLAC", true, "FLAC, 900 kbps"),
            ("m4a", 900, None, "M4A · 900 kbps", false, "M4A, 900 kbps"),
            ("m4a", 64, Some(quality("AAC", 0, 0, false)), "M4A · 64 kbps", false, "M4A, 64 kbps"),
            ("ogg", 700, Some(quality("FLAC", 44_100, 16, true)), "OGG · 44.1 kHz · 16-bit", true, "OGG, 44.1 kHz, 16-bit, 700 kbps"),
            ("mp3", 0, None, "MP3", false, "MP3"),
            ("", 320, None, "", false, "320 kbps"),
        ] {
            assert_eq!(said(suffix, kbps, known), (line.into(), lossless, details.into()), "{suffix} {kbps}");
        }
    }

    #[test]
    fn a_conversion_says_what_arrives() {
        assert_eq!(converted(160), Line { text: "MP3 · 160 kbps".into(), lossless: false });
        assert_eq!(converted(0).text, "MP3", "not known yet");
        assert_eq!((mp3(160), mp3(0)), ("160 kbps MP3".into(), "MP3".into()));
    }

    #[test]
    fn khz_are_said_as_they_are() {
        for (hz, said) in [(8_000, "8 kHz"), (11_025, "11.025 kHz"), (22_050, "22.05 kHz"), (44_100, "44.1 kHz"), (176_400, "176.4 kHz"), (192_000, "192 kHz"), (2_822_400, "2822.4 kHz")] {
            assert_eq!(khz(hz), said);
        }
    }
}
