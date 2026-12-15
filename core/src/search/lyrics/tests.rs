use super::*;

fn hits(ids: &[&str]) -> Vec<Hit> {
    ids.iter().map(|id| Hit { id: id.to_string(), line: Some(format!("Original {id}")) }).collect()
}

#[test]
fn all_fills_four_places_then_grows_only_when_four_titles_already_show() {
    let ordinary = ["a", "b", "c", "d", "e"];
    let found = hits(&["x", "y", "z", "w", "v", "a"]);
    for (n, expected) in ["xyzw", "axyz", "abxy", "abcx", "abcdxy", "abcdxy"].iter().enumerate() {
        let rows = merge(View::All, ordinary[..n].iter().copied(), &found, |_| true);
        assert_eq!(rows.iter().map(|r| r.id).collect::<String>(), *expected);
        assert!(rows.iter().take(n.min(4)).all(|r| !matches!(r.source, Source::Lyrics(_))));
        assert!(rows.iter().skip(n.min(4)).all(|r| matches!(r.source, Source::Lyrics(Some(_)))));
        if n != 0 {
            assert!(rows[0].source == Source::Both(Some("Original a")));
        }
    }
}

#[test]
fn a_lower_title_can_appear_by_lyrics_on_all_and_in_its_original_place_on_songs() {
    let ordinary = ["a", "a", "b", "c", "d", "e"];
    let mut found = hits(&["gone", "e", "x", "x", "b", "y"]);
    found[2].line = None;
    let rows = |view| merge(view, ordinary, &found, |id| id != "gone");
    let all = rows(View::All);
    assert_eq!(all.iter().map(|r| r.id).collect::<String>(), "abcdex");
    assert!(all[1].source == Source::Both(Some("Original b")));
    assert!(all[4].source == Source::Lyrics(Some("Original e")));
    assert!(all[5].source == Source::Lyrics(None));
    let songs = rows(View::Songs);
    assert_eq!(songs.iter().map(|r| r.id).collect::<String>(), "abcdexy");
    assert!(songs[4].source == Source::Both(Some("Original e")));
    assert!(songs[5].source == Source::Lyrics(None));
    assert!(songs[6].source == Source::Lyrics(Some("Original y")));
}

#[test]
fn songs_keeps_sixty_titles_then_twenty_in_rank_order() {
    let ids: Vec<_> = (0..83).map(|i| i.to_string()).collect();
    let found: Vec<_> = ids[60..].iter().rev().map(|id| Hit { id: id.clone(), line: None }).collect();
    let songs = merge(View::Songs, ids.iter().map(String::as_str), &found, |_| true);
    assert_eq!(songs.len(), 80);
    assert_eq!((songs[59].id, songs[60].id, songs[79].id), ("59", "82", "63"));
}

#[test]
fn preview_marks_even_when_full_and_never_displaces_a_local_result() {
    let found = hits(&["x", "a", "y"]);
    for spare in 0..=2 {
        let rows = merge(View::Preview { spare }, ["a", "b"], &found, |_| true);
        assert_eq!(rows.len(), 2 + spare);
        assert!(rows[0].source == Source::Both(Some("Original a")));
        assert!(rows[1].source == Source::Ordinary);
    }
    assert!(merge(View::Songs, [], &found, |_| false).is_empty());
}
