//! Splits a song's artist line into separate clickable artist links and plain joining text
//! (WIN-CREDITS item 1, the owner's T04).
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

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric()
}

fn same_fold(a: &str, b: &str) -> bool {
    a.chars().flat_map(char::to_lowercase).eq(b.chars().flat_map(char::to_lowercase))
}

/// If `haystack[start..]` begins with a case-insensitive match for `needle` respecting word
/// boundaries at both ends when `needle` starts/ends with an alphanumeric char, returns the
/// exclusive byte end offset in `haystack` without slicing through lowercase-expanded bytes.
fn match_at(haystack: &str, start: usize, needle: &str) -> Option<usize> {
    let mut needle_chars = needle.chars();
    let first_n = needle_chars.next()?;
    let last_n = needle_chars.next_back().unwrap_or(first_n);
    if is_word_char(first_n)
        && let Some(prev) = haystack[..start].chars().next_back()
        && is_word_char(prev)
    {
        return None;
    }

    let mut n_low = needle.chars().flat_map(char::to_lowercase);
    let mut h_iter = haystack[start..].char_indices();
    let mut matched_end = start;
    let mut pending_h: Option<std::char::ToLowercase> = None;

    for want in &mut n_low {
        let got = loop {
            if let Some(iter) = pending_h.as_mut()
                && let Some(ch) = iter.next()
            {
                break ch;
            }
            let (rel, h_ch) = h_iter.next()?;
            matched_end = start + rel + h_ch.len_utf8();
            pending_h = Some(h_ch.to_lowercase());
        };
        if got != want {
            return None;
        }
    }
    if let Some(iter) = pending_h.as_mut()
        && iter.next().is_some()
    {
        return None;
    }

    if is_word_char(last_n)
        && let Some(next) = haystack[matched_end..].chars().next()
        && is_word_char(next)
    {
        return None;
    }
    Some(matched_end)
}

fn find_credit_span(
    haystack: &str,
    from: usize,
    needle: &str,
    occupied: &[(usize, usize)],
) -> Option<(usize, usize)> {
    for (rel, _) in haystack[from..].char_indices() {
        let start = from + rel;
        if let Some(end) = match_at(haystack, start, needle)
            && !occupied.iter().any(|&(s, e)| start < e && end > s)
        {
            return Some((start, end));
        }
    }
    None
}

/// Splits `label` into display text and clickable artist segments for `credits`.
///
/// When every credited performer appears in `label` (first tried sequentially, then out-of-order
/// longest-name-first), the server's exact joining text (" & ", " feat. ", ", ", etc.) is kept
/// untouched as plain text between clickable artist links. When multiple performers are credited
/// and `label` omits some of them, falls back to listing the credited performers parted by `", "`.
pub fn split_label(label: &str, credits: &[Credit], fallback_id: &str) -> (String, Vec<ArtistSegment>) {
    let mut unique: Vec<(&str, &str)> = Vec::with_capacity(credits.len());
    for credit in credits {
        let name = credit.name.trim();
        if name.is_empty() {
            continue;
        }
        let id = credit.id.as_str();
        if let Some(existing) = unique.iter_mut().find(|(prev_id, prev_name)| {
            (!id.is_empty() && *prev_id == id) || same_fold(prev_name, name)
        }) {
            if existing.0.is_empty() && !id.is_empty() {
                existing.0 = id;
            }
            continue;
        }
        unique.push((id, name));
    }

    if unique.is_empty() {
        if label.is_empty() {
            return (String::new(), Vec::new());
        }
        return (
            label.to_string(),
            vec![ArtistSegment {
                before: String::new(),
                text: label.to_string(),
                id: fallback_id.to_string(),
                name: label.to_string(),
            }],
        );
    }

    // Pass 1: sequential match in credit order.
    let mut cursor = 0;
    let mut spans: Vec<(usize, usize, &str, &str)> = Vec::with_capacity(unique.len());
    let mut all_found = !label.is_empty();
    if all_found {
        for &(id, name) in &unique {
            if let Some((start, end)) = find_credit_span(label, cursor, name, &[]) {
                spans.push((start, end, id, name));
                cursor = end;
            } else {
                all_found = false;
                break;
            }
        }
    }

    // Pass 2: out-of-order fallback, longest name first so shorter names never steal a prefix.
    if !all_found && !label.is_empty() && unique.len() > 1 {
        spans.clear();
        let mut order: Vec<usize> = (0..unique.len()).collect();
        order.sort_by(|&a, &b| {
            unique[b].1.chars().count().cmp(&unique[a].1.chars().count()).then_with(|| a.cmp(&b))
        });
        let mut occupied: Vec<(usize, usize)> = Vec::with_capacity(unique.len());
        all_found = true;
        for idx in order {
            let (id, name) = unique[idx];
            if let Some((start, end)) = find_credit_span(label, 0, name, &occupied) {
                occupied.push((start, end));
                spans.push((start, end, id, name));
            } else {
                all_found = false;
                break;
            }
        }
        if all_found {
            spans.sort_by_key(|&(start, _, _, _)| start);
        }
    }

    if all_found && !spans.is_empty() {
        let mut parts = Vec::with_capacity(spans.len() * 2 + 1);
        let mut pos = 0;
        for (start, end, id, name) in spans {
            if start > pos {
                parts.push(ArtistSegment {
                    before: label[..pos].to_string(),
                    text: label[pos..start].to_string(),
                    id: String::new(),
                    name: String::new(),
                });
            }
            parts.push(ArtistSegment {
                before: label[..start].to_string(),
                text: label[start..end].to_string(),
                id: id.to_string(),
                name: name.to_string(),
            });
            pos = end;
        }
        if pos < label.len() {
            parts.push(ArtistSegment {
                before: label[..pos].to_string(),
                text: label[pos..].to_string(),
                id: String::new(),
                name: String::new(),
            });
        }
        return (label.to_string(), parts);
    }

    if unique.len() > 1 {
        let mut display = String::new();
        let mut parts = Vec::with_capacity(unique.len() * 2);
        for (i, &(id, name)) in unique.iter().enumerate() {
            if i > 0 {
                parts.push(ArtistSegment {
                    before: display.clone(),
                    text: ", ".to_string(),
                    id: String::new(),
                    name: String::new(),
                });
                display.push_str(", ");
            }
            parts.push(ArtistSegment {
                before: display.clone(),
                text: name.to_string(),
                id: id.to_string(),
                name: name.to_string(),
            });
            display.push_str(name);
        }
        return (display, parts);
    }

    let (id, name) = unique[0];
    let link_id = if id.is_empty() { fallback_id } else { id };
    let display = if label.is_empty() { name } else { label };
    (
        display.to_string(),
        vec![ArtistSegment {
            before: String::new(),
            text: display.to_string(),
            id: link_id.to_string(),
            name: name.to_string(),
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
