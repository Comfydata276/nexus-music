use super::*;

fn read(ending: &str, codec: &str, hz: u32, bits: Option<u8>) -> Fact {
    of(ending, Some(&Said { format: Some(codec.into()), sample_rate: Some(hz.into()), bits_per_sample: bits.map(f64::from) }))
}

/// As Aurral 3.5.2's own reader said of files made for it (24 Dec 2026).
#[test]
fn what_aurral_read_of_each_kind_of_file() {
    let known = |format, hz, bits, lossless| Fact::Known(quality(format, hz, bits, lossless));
    for (ending, codec, hz, bits, fact) in [
        ("flac", "FLAC", 44_100, Some(16), known("FLAC", Some(44_100), Some(16), Some(true))),
        ("flac", "FLAC", 96_000, Some(24), known("FLAC", Some(96_000), Some(24), Some(true))),
        ("flac", "FLAC", 22_050, Some(16), known("FLAC", Some(22_050), Some(16), Some(true))),
        ("wav", "PCM", 96_000, Some(24), known("WAV", Some(96_000), Some(24), Some(true))),
        ("wav", "IEEE_FLOAT", 44_100, Some(32), known("WAV", Some(44_100), Some(32), Some(true))),
        ("aiff", "PCM", 44_100, Some(24), known("AIFF", Some(44_100), Some(24), Some(true))),
        ("mp3", "MPEG 1 Layer 3", 44_100, None, known("MP3", Some(44_100), None, Some(false))),
        ("mp3", "MPEG 2 Layer 3", 22_050, None, known("MP3", Some(22_050), None, Some(false))),
        ("ogg", "Vorbis I", 44_100, None, known("Vorbis", Some(44_100), None, Some(false))),
        ("opus", "Opus", 44_100, None, known("Opus", Some(48_000), None, Some(false))),
        ("aac", "AAC", 44_100, None, known("AAC", Some(44_100), None, Some(false))),
        // It may play at 44.1.
        ("aac", "AAC", 22_050, None, known("AAC", None, None, Some(false))),
        // 16 bits of what?
        ("wma", "Windows Media Audio V8", 44_100, Some(16), known("WMA", Some(44_100), None, None)),
        ("wv", "PCM", 44_100, Some(16), known("WavPack", Some(44_100), None, None)),
        // It said 48,000 of a file of 96,000, and 16 bits of an AAC.
        ("m4a", "ALAC", 48_000, Some(24), Fact::Header),
        ("m4a", "MPEG-4/AAC", 44_100, Some(16), Fact::Header),
        ("wav", "ADPCM", 44_100, Some(4), Fact::Nothing),
        ("ogg", "Speex 1.2", 16_000, None, Fact::Nothing),
    ] {
        assert_eq!(read(ending, codec, hz, bits), fact, "{ending} {codec}");
    }
}

#[test]
fn a_part_that_makes_no_sense_is_left_out_and_a_file_not_read_says_nothing() {
    assert_eq!(of("flac", None), Fact::Nothing);
    assert_eq!(of("flac", Some(&Said::default())), Fact::Nothing);
    let odd = |hz, bits| of("flac", Some(&Said { format: Some("FLAC".into()), sample_rate: hz, bits_per_sample: bits }));
    for (hz, bits) in [(None, None), (Some(0.0), Some(0.0)), (Some(44_100.5), Some(f64::NAN)), (Some(-1.0), Some(900.0)), (Some(f64::INFINITY), Some(16.5))] {
        assert_eq!(odd(hz, bits), Fact::Known(quality("FLAC", None, None, Some(true))));
    }
}
