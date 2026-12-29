//! Splits a song's artist line into separate clickable artist links and plain joining text
//! (WIN-CREDITS item 1, Jeremy's T04).
//!
//! Preserves the server's exact joining words (" & ", " feat. ", ", ", etc.) when every credited
//! performer appears in `song.artist_label()`; falls back to listing the credited names parted by
//! ", " when the label omits some of them.

use crate::subsonic::{Credit, Song};
use crate::ui;
use slint::{ModelRc, VecModel};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistSegment {
    /// Text preceding this segment on the line (measured by Slint to place the segment at exact x).
    pub before: String,
    /// Text drawn for this segment.
    pub text: String,
    /// Artist id to open when clicked; empty for plain joining text or an unlinked performer.
    pub id: String,
    /// Artist name passed when opening the artist page.
    pub name: String,
}

/// Splits `label` into display text and segments for `credits` (stub for red-first test commit).
pub fn split_label(label: &str, _credits: &[Credit], fallback_id: &str) -> (String, Vec<ArtistSegment>) {
    if label.is_empty() {
        return (String::new(), Vec::new());
    }
    (
        label.to_string(),
        vec![ArtistSegment {
            before: String::new(),
            text: label.to_string(),
            id: fallback_id.to_string(),
            name: label.to_string(),
        }],
    )
}

/// Display text and artist segments for a library song.
pub fn for_song(song: &Song) -> (String, Vec<ArtistSegment>) {
    split_label(song.artist_label(), &song.artists, song.artist_link())
}

/// Display text and artist segments for a song missing from the library (`Not in your library · …`).
pub fn for_missing_song(song: &Song, prefix: &str) -> (String, Vec<ArtistSegment>) {
    let (display, mut parts) = for_song(song);
    if display.is_empty() {
        return (prefix.to_string(), Vec::new());
    }
    let lead = format!("{prefix} · ");
    for part in &mut parts {
        part.before.insert_str(0, &lead);
    }
    parts.insert(
        0,
        ArtistSegment { before: String::new(), text: lead.clone(), id: String::new(), name: String::new() },
    );
    (format!("{lead}{display}"), parts)
}

/// Converts segments into Slint's model. Single-part lines return an empty model so `ArtistLinks`
/// takes its zero-allocation `LinkText` fast path.
pub fn to_ui_parts(parts: &[ArtistSegment]) -> ModelRc<ui::ArtistPart> {
    if parts.len() <= 1 {
        return ModelRc::default();
    }
    let rows: Vec<ui::ArtistPart> = parts
        .iter()
        .map(|part| ui::ArtistPart {
            before: part.before.as_str().into(),
            text: part.text.as_str().into(),
            id: part.id.as_str().into(),
            name: part.name.as_str().into(),
        })
        .collect();
    ModelRc::new(VecModel::from(rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credit(id: &str, name: &str) -> Credit {
        Credit { id: id.into(), name: name.into(), music_brainz_id: String::new() }
    }

    fn summary(parts: &[ArtistSegment]) -> Vec<(&str, &str, &str)> {
        parts.iter().map(|p| (p.before.as_str(), p.text.as_str(), p.id.as_str())).collect()
    }

    #[test]
    fn splits_compound_artist_line_preserving_joins_and_prefixes() {
        let credits = vec![
            credit("ar-yungblud", "YUNGBLUD"),
            credit("ar-halsey", "Halsey"),
            credit("ar-travis", "Travis Barker"),
        ];
        let (display, parts) = split_label("YUNGBLUD & Halsey feat. Travis Barker", &credits, "ar-yungblud");
        assert_eq!(display, "YUNGBLUD & Halsey feat. Travis Barker");
        assert_eq!(
            summary(&parts),
            vec![
                ("", "YUNGBLUD", "ar-yungblud"),
                ("YUNGBLUD", " & ", ""),
                ("YUNGBLUD & ", "Halsey", "ar-halsey"),
                ("YUNGBLUD & Halsey", " feat. ", ""),
                ("YUNGBLUD & Halsey feat. ", "Travis Barker", "ar-travis"),
            ]
        );
    }

    #[test]
    fn respects_word_boundaries_punctuation_and_unicode_case() {
        let credits = vec![credit("ar-al", "Al"), credit("ar-alex", "Alex")];
        let (_, parts) = split_label("Al & Alex", &credits, "ar-al");
        assert_eq!(summary(&parts), vec![("", "Al", "ar-al"), ("Al", " & ", ""), ("Al & ", "Alex", "ar-alex")]);

        let credits_m = vec![credit("ar-m", "M"), credit("ar-mac", "Mac Miller")];
        let (_, parts_m) = split_label("M feat. Mac Miller", &credits_m, "ar-m");
        assert_eq!(summary(&parts_m), vec![("", "M", "ar-m"), ("M", " feat. ", ""), ("M feat. ", "Mac Miller", "ar-mac")]);

        let credits_punct = vec![credit("ar-nsync", "*NSYNC"), credit("ar-pink", "P!nk")];
        let (_, parts_punct) = split_label("*NSYNC,P!nk", &credits_punct, "ar-nsync");
        assert_eq!(summary(&parts_punct), vec![("", "*NSYNC", "ar-nsync"), ("*NSYNC", ",", ""), ("*NSYNC,", "P!nk", "ar-pink")]);

        // Unicode case folding and multi-char lowercase expansion (Turkish dotted I) must not panic or mis-slice.
        let credits_uni = vec![credit("ar-1", "björk"), credit("ar-2", "Halsey")];
        let (disp_uni, parts_uni) = split_label("Björk & HALSEY", &credits_uni, "ar-1");
        assert_eq!(disp_uni, "Björk & HALSEY");
        assert_eq!(
            summary(&parts_uni),
            vec![("", "Björk", "ar-1"), ("Björk", " & ", ""), ("Björk & ", "HALSEY", "ar-2")]
        );

        let credits_tr = vec![credit("ar-1", "İstanbul"), credit("ar-2", "Halsey")];
        let (disp_tr, parts_tr) = split_label("İstanbul & Halsey", &credits_tr, "ar-1");
        assert_eq!(disp_tr, "İstanbul & Halsey");
        assert_eq!(
            summary(&parts_tr),
            vec![("", "İstanbul", "ar-1"), ("İstanbul", " & ", ""), ("İstanbul & ", "Halsey", "ar-2")]
        );
    }

    #[test]
    fn handles_out_of_order_credits_and_falls_back_to_comma_list_when_label_omits_performers() {
        let credits = vec![credit("ar-y", "YUNGBLUD"), credit("ar-h", "Halsey")];
        let (display, parts) = split_label("Halsey & YUNGBLUD", &credits, "ar-y");
        assert_eq!(display, "Halsey & YUNGBLUD");
        assert_eq!(summary(&parts), vec![("", "Halsey", "ar-h"), ("Halsey", " & ", ""), ("Halsey & ", "YUNGBLUD", "ar-y")]);

        // Label only names first artist while song.artists names all three -> fall back to ", " list.
        let all_three = vec![credit("ar-y", "YUNGBLUD"), credit("ar-h", "Halsey"), credit("ar-t", "Travis Barker")];
        let (fallback_display, fallback_parts) = split_label("YUNGBLUD", &all_three, "ar-y");
        assert_eq!(fallback_display, "YUNGBLUD, Halsey, Travis Barker");
        assert_eq!(
            summary(&fallback_parts),
            vec![
                ("", "YUNGBLUD", "ar-y"),
                ("YUNGBLUD", ", ", ""),
                ("YUNGBLUD, ", "Halsey", "ar-h"),
                ("YUNGBLUD, Halsey", ", ", ""),
                ("YUNGBLUD, Halsey, ", "Travis Barker", "ar-t"),
            ]
        );
    }

    #[test]
    fn single_artist_and_unlinked_credit_and_missing_song_prefix() {
        // Single artist matching whole label -> 1 segment (fast path).
        let (d1, p1) = split_label("Shinedown", &[credit("ar-s", "Shinedown")], "ar-s");
        assert_eq!(d1, "Shinedown");
        assert_eq!(summary(&p1), vec![("", "Shinedown", "ar-s")]);

        // Single credited artist inside a compound label -> only that artist links; rest is plain.
        let (_, p_partial) = split_label("Frank Sinatra feat. Count Basie", &[credit("ar-f", "Frank Sinatra")], "ar-f");
        assert_eq!(
            summary(&p_partial),
            vec![("", "Frank Sinatra", "ar-f"), ("Frank Sinatra", " feat. Count Basie", "")]
        );

        // Credit with empty id stays plain text.
        let (_, p_unlinked) = split_label("Main feat. Guest", &[credit("ar-m", "Main"), credit("", "Guest")], "ar-m");
        assert_eq!(
            summary(&p_unlinked),
            vec![("", "Main", "ar-m"), ("Main", " feat. ", ""), ("Main feat. ", "Guest", "")]
        );

        // Missing song keeps "Not in your library · " as plain text before clickable performers.
        let song = Song {
            artist: "YUNGBLUD & Halsey".into(),
            artist_id: "ar-y".into(),
            artists: vec![credit("ar-y", "YUNGBLUD"), credit("ar-h", "Halsey")],
            ..Default::default()
        };
        let (dm, pm) = for_missing_song(&song, "Not in your library");
        assert_eq!(dm, "Not in your library · YUNGBLUD & Halsey");
        assert_eq!(
            summary(&pm),
            vec![
                ("", "Not in your library · ", ""),
                ("Not in your library · ", "YUNGBLUD", "ar-y"),
                ("Not in your library · YUNGBLUD", " & ", ""),
                ("Not in your library · YUNGBLUD & ", "Halsey", "ar-h"),
            ]
        );
    }

    #[test]
    fn track_row_populates_separate_artist_parts_for_multi_artist_songs() {
        use slint::Model;

        let _events = crate::controller::test_loop::take();
        let folder = std::env::temp_dir().join(crate::config::temp_for(std::path::Path::new("artist-links-track-row")));
        let ctl = crate::controller::Controller::test_window(crate::config::Paths::in_dir(&folder));

        let multi = Song {
            id: "s-multi".into(),
            title: "11 Minutes".into(),
            artist: "YUNGBLUD & Halsey feat. Travis Barker".into(),
            artist_id: "ar-y".into(),
            artists: vec![
                credit("ar-y", "YUNGBLUD"),
                credit("ar-h", "Halsey"),
                credit("ar-t", "Travis Barker"),
            ],
            size: 1_000,
            ..Default::default()
        };
        let row = ctl.track_row(&multi);
        assert_eq!(row.artist.as_str(), "YUNGBLUD & Halsey feat. Travis Barker");
        let got: Vec<(String, String, String, String)> = (0..row.artists.row_count())
            .filter_map(|i| row.artists.row_data(i))
            .map(|p| (p.before.into(), p.text.into(), p.id.into(), p.name.into()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("".into(), "YUNGBLUD".into(), "ar-y".into(), "YUNGBLUD".into()),
                ("YUNGBLUD".into(), " & ".into(), "".into(), "".into()),
                ("YUNGBLUD & ".into(), "Halsey".into(), "ar-h".into(), "Halsey".into()),
                ("YUNGBLUD & Halsey".into(), " feat. ".into(), "".into(), "".into()),
                ("YUNGBLUD & Halsey feat. ".into(), "Travis Barker".into(), "ar-t".into(), "Travis Barker".into()),
            ]
        );

        let single = Song {
            id: "s-single".into(),
            title: "Cut the Cord".into(),
            artist: "Shinedown".into(),
            artist_id: "ar-s".into(),
            artists: vec![credit("ar-s", "Shinedown")],
            size: 1_000,
            ..Default::default()
        };
        let single_row = ctl.track_row(&single);
        assert_eq!(single_row.artist.as_str(), "Shinedown");
        assert_eq!(single_row.artists.row_count(), 0, "single-artist song uses LinkText fast path");

        ctl.release_test_window();
        drop(ctl);
        let _ = std::fs::remove_dir_all(&folder);
    }
}
