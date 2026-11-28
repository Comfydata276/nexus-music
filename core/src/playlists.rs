//! Changing a playlist that something else may have changed too.
//!
//! A page shows a copy of a playlist as it was when the page loaded. Another device, or
//! another app, can add or remove songs after that. So a change made on the page is never
//! described as "song number 7" or as the page's whole list: it's described by the songs
//! themselves, and worked out on the playlist as the server has it at that moment. This is
//! the describing and the working out; reading the playlist and sending the change is each
//! app's own.
//!
//! `apply` and `positions` work on whatever list they are given. They do not check that the
//! list is all the server holds: before sending a removal by position, or a whole new list,
//! an app has to ask `hides_songs` of the same read of the playlist, and send nothing if it
//! says yes (the Windows app's `playlists::carry_out` is that).

use crate::model::Playlist;

/// The playlist the secret is kept in. A name the app keeps for itself, where linking is on.
pub const PLAYLIST_NAME: &str = "Nexus Music link";

/// Whether a playlist of the person's own may have this name: not this one, **where
/// linking is in use**. An app in which it is not has no business with the name.
pub fn reserved(name: &str) -> bool {
    name.trim() == PLAYLIST_NAME
}

/// What the app says when a playlist of the person's own is given the name.
pub const RESERVED: &str = "Nexus Music keeps that name for itself, for linking your devices. Choose another.";
pub(crate) const LINK_MARK: &str = "nexus_music_link";
pub(crate) const LINK_LAYOUT: u64 = 1;

/// Why a playlist of the person's own may not have this name, if it may not. Each feature
/// keeps a name to itself with its own words, and linking only where it is on (`linking`):
/// with it off, nothing of it exists, and a playlist of its name is the person's own.
pub fn kept_name(name: &str, linking: bool) -> Option<&'static str> {
    if crate::step::reserved(name) {
        Some(crate::step::RESERVED)
    } else if linking && reserved(name) {
        Some(RESERVED)
    } else {
        None
    }
}

/// Whether a playlist of this name is left out of every ordinary listing of playlists:
/// the one devices are kept in step through, always; and, where linking is on, the one
/// that holds the secret. What is not listed is not opened, and a page that is not opened
/// is not written to an app's cache of pages.
pub fn unlisted(name: &str, linking: bool) -> bool {
    name == crate::sync::PLAYLIST_NAME || (linking && name == PLAYLIST_NAME)
}

/// Whether a playlist's page may be written to an app's cache of pages on disk: never the
/// one devices are kept in step through, whose comment is not a description; and never one
/// whose comment is a linking record, **whatever the playlist is called**, and whether or
/// not linking is on in this copy (it may be on in another, and what that one keeps there
/// is a secret). A playlist renamed somewhere else (on the music server's own page, in
/// another app) is an ordinary playlist to every listing, and its comment is still the
/// record: a page that holds one is not written, and one found on disk is thrown away
/// unread.
///
/// **By what it holds, and by nothing else.** A playlist that only has linking's name,
/// with songs of the person's own or a description of their own, is theirs: its page is
/// kept as any other is. So is one whose description merely looks like a record.
pub fn page_may_be_kept(playlist: &str, comment: &str) -> bool {
    playlist != crate::sync::PLAYLIST_NAME && !is_record(comment)
}

/// Whether a comment is a linking record: whether it **reads as one**. That is the mark
/// with a layout this version knows and a well-formed secret; or the mark with a later
/// layout, whose secret this version cannot know the form of and will not put on a disk.
/// A description that only has the mark's name in it (with nothing behind it, with no
/// secret, with a secret that is not one) is a description.
pub fn is_record(comment: &str) -> bool {
    matches!(link_comment(comment), LinkComment::Current(_) | LinkComment::Later(_))
}

/// Recognize the retired linking comment even if the playlist has been renamed.
pub(crate) enum LinkComment {
    Empty,
    Broken,
    Later(u64),
    Current(zeroize::Zeroizing<[u8; 32]>),
}

pub(crate) fn link_comment(comment: &str) -> LinkComment {
    if comment.is_empty() {
        return LinkComment::Empty;
    }
    let Ok(serde_json::Value::Object(fields)) = serde_json::from_str(comment) else {
        return LinkComment::Broken;
    };
    match fields.get(LINK_MARK).and_then(serde_json::Value::as_u64) {
        None | Some(0) => LinkComment::Broken,
        Some(layout) if layout > LINK_LAYOUT => LinkComment::Later(layout),
        Some(_) => {
            let bytes = fields.get("secret").and_then(serde_json::Value::as_str)
                .and_then(crate::link::text::from_base64)
                .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok());
            bytes.map_or(LinkComment::Broken, |bytes| LinkComment::Current(zeroize::Zeroizing::new(bytes)))
        }
    }
}

/// Whether the server holds songs in this playlist that its answer leaves out. Navidrome keeps
/// an entry whose song has gone missing from the library (its file gone, or a disk offline
/// during a scan) and still counts it when told to remove the song at a position, but leaves
/// it out of the playlist's own answer, and out of that answer's count. The list of playlists
/// still counts it. So a playlist whose count in that list is more than the songs its own
/// answer lists is hiding some; so is one the list doesn't hold at all.
pub fn hides_songs(playlist: &Playlist, all: &[Playlist]) -> bool {
    all.iter().find(|other| other.id == playlist.id).is_none_or(|listed| listed.song_count as usize > playlist.songs.len())
}

/// One song's place in a list where the same song can appear more than once: the song, and
/// which of its appearances this is (0 for the first).
#[derive(Debug, Clone, PartialEq)]
pub struct Spot {
    pub id: String,
    pub nth: usize,
}

/// A change to a playlist, described so that it still means the same thing if the playlist
/// has changed in the meantime.
#[derive(Debug, Clone, PartialEq)]
pub enum Edit {
    /// Take these out.
    Remove(Vec<Spot>),
    /// Put one song straight after another, or first.
    Move { song: Spot, after: Option<Spot> },
    /// Put songs in, each straight after another (or first), in the order given.
    Insert(Vec<(String, Option<Spot>)>),
}

/// The spot of the song at `index`; none if the list isn't that long.
pub fn spot(list: &[String], index: usize) -> Option<Spot> {
    let id = list.get(index)?.clone();
    let nth = list[..index].iter().filter(|other| **other == id).count();
    Some(Spot { id, nth })
}

/// Where a spot is in a list, if that appearance of the song is there.
fn place(list: &[String], spot: &Spot) -> Option<usize> {
    list.iter().enumerate().filter(|(_, id)| **id == spot.id).nth(spot.nth).map(|(index, _)| index)
}

/// Where to put something that goes after `after`: straight after it, first if there's
/// nothing it goes after, and last if what it went after has gone.
fn following(list: &[String], after: &Option<Spot>) -> usize {
    match after {
        None => 0,
        Some(spot) => place(list, spot).map_or(list.len(), |index| index + 1),
    }
}

/// The positions of these songs in the list as it is now, lowest first. A song that's no
/// longer there (or whose second copy is no longer there) is left out.
pub fn positions(now: &[String], spots: &[Spot]) -> Vec<usize> {
    let mut found: Vec<usize> = spots.iter().filter_map(|spot| place(now, spot)).collect();
    found.sort_unstable();
    found.dedup();
    found
}

/// Carries out an edit on the list as it is now.
pub fn apply(now: &[String], edit: &Edit) -> Vec<String> {
    let mut list = now.to_vec();
    match edit {
        Edit::Remove(spots) => {
            for index in positions(now, spots).into_iter().rev() {
                list.remove(index);
            }
        }
        Edit::Move { song, after } => {
            // A song that has been taken out elsewhere isn't put back by moving it.
            if let Some(from) = place(&list, song) {
                let id = list.remove(from);
                let to = following(&list, after);
                list.insert(to, id);
            }
        }
        Edit::Insert(songs) => {
            for (id, after) in songs {
                let to = following(&list, after);
                list.insert(to, id.clone());
            }
        }
    }
    list
}

/// The edit that moves the song at `from` to `to` in `list`. A `from` the list doesn't
/// reach is a song that isn't there, and the edit moves nothing; a `to` past the end is the
/// end.
pub fn moving(list: &[String], from: usize, to: usize) -> Edit {
    let Some(song) = spot(list, from) else { return Edit::Remove(Vec::new()) };
    let mut without = list.to_vec();
    without.remove(from);
    let after = to.min(without.len()).checked_sub(1).and_then(|before| spot(&without, before));
    Edit::Move { song, after }
}

/// The edit that puts back the songs that were at these places in `before` (lowest first).
/// A place `before` doesn't reach held nothing, and nothing is put back for it.
pub fn restoring(before: &[String], places: &[usize]) -> Edit {
    Edit::Insert(places.iter().filter_map(|&index| Some((before.get(index)?.clone(), index.checked_sub(1).and_then(|before_it| spot(before, before_it))))).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMENT: &str = r#"{"nexus_music_link":1,"secret":"ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8"}"#;

    #[test]
    fn the_names_the_app_keeps_for_itself() {
        // Not listed: the sync record's always; linking's where linking is on. With it
        // off, a playlist of that name is the person's own and is listed like any other.
        assert!(unlisted("Nexus Music sync", false) && unlisted("Nexus Music sync", true));
        assert!(unlisted("Nexus Music link", true) && !unlisted("Nexus Music link", false));
        assert!(!unlisted("Morning mix", true));
        // Not to be given to a playlist of the person's own, each with its own words.
        assert_eq!(kept_name("Nexus Music link", false), None);
        assert_eq!(kept_name("Nexus Music link", true), Some(RESERVED));
        assert_eq!(kept_name("Nexus Music sync", false), Some(crate::step::RESERVED));
        assert_eq!(kept_name("Nexus Music sync", true), Some(crate::step::RESERVED));
        assert_eq!(kept_name("Morning mix", true), None);
        // Never on disk, by what it holds, whether linking is on here or not.
        assert!(page_may_be_kept("Morning mix", "For the walk to work"));
        for (name, comment) in [("Nexus Music link", COMMENT), ("Nexus Music sync", ""), ("Renamed elsewhere", COMMENT), ("A later layout", r#"{"nexus_music_link":2,"key":"…"}"#)] {
            assert!(!page_may_be_kept(name, comment), "{name}");
        }
    }

    #[test]
    fn a_comment_is_a_record_only_if_it_reads_as_one() {
        // The mark and a well-formed secret; or a later layout, whose secret this version
        // cannot know the form of and so will not put on a disk.
        let spaced = format!(" {COMMENT} ");
        for record in [COMMENT, spaced.as_str(), r#"{"nexus_music_link":2,"key":"later"}"#, r#"{"nexus_music_link":9}"#] {
            assert!(is_record(record), "{record}");
        }
        // A description that only looks like one is somebody's description: a key of that
        // name with nothing behind it, a layout that is no layout, a secret that is not one.
        let others = [
            "",
            "For the walk to work",
            r#"{"nexus_music_sync":1}"#,
            r#"["nexus_music_link"]"#,
            r#""nexus_music_link""#,
            "{nexus_music_link",
            r#"{"nexus_music_link":null,"secret":7}"#,
            r#"{"nexus_music_link":null}"#,
            r#"{"nexus_music_link":0,"secret":"ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8"}"#,
            r#"{"nexus_music_link":"1","secret":"ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8"}"#,
            r#"{"nexus_music_link":1}"#,
            r#"{"nexus_music_link":1,"secret":"x"}"#,
            r#"{"nexus_music_link":1,"secret":"ICEiIyQl"}"#,
            r#"{"nexus_music_link":1,"secret":7}"#,
        ];
        for other in others {
            assert!(!is_record(other), "{other}");
        }
        // And a page is kept or not by that alone, for every playlist but the one devices
        // are kept in step through: an ordinary playlist that has the name, and one whose
        // description looks like a record and is not, are the person's own, cached as any.
        assert!(!page_may_be_kept("Road trip", COMMENT) && !page_may_be_kept(PLAYLIST_NAME, COMMENT));
        assert!(page_may_be_kept(PLAYLIST_NAME, "") && page_may_be_kept(PLAYLIST_NAME, "Songs for linking arms to"));
        assert!(page_may_be_kept("Road trip", r#"{"nexus_music_link":null}"#) && page_may_be_kept("Road trip", ""));
        assert!(!page_may_be_kept(crate::sync::PLAYLIST_NAME, ""));
    }


    fn list(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn removes_the_songs_meant_from_a_playlist_that_changed() {
        let page = list("a b c d e");
        let remove = Edit::Remove(vec![spot(&page, 1).unwrap(), spot(&page, 3).unwrap()]);
        // Nothing else has touched it.
        assert_eq!(apply(&page, &remove), list("a c e"));
        // Another device reordered it and added a song: the same two songs go, not whatever
        // now sits at positions 1 and 3.
        assert_eq!(apply(&list("e d c b a x"), &remove), list("e c a x"));
        // One of them was already taken out elsewhere.
        assert_eq!(apply(&list("a c d e"), &remove), list("a c e"));
        assert_eq!(positions(&list("x a b c d e"), &[spot(&page, 1).unwrap(), spot(&page, 3).unwrap()]), [2, 4]);
    }

    #[test]
    fn a_position_that_is_out_of_range_is_a_song_that_is_not_there() {
        let page = list("a b c");
        assert_eq!((spot(&page, 2).map(|spot| spot.id), spot(&page, 3)), (Some("c".to_string()), None));
        // Moving what isn't there moves nothing; moving to past the end moves to the end.
        assert_eq!(apply(&page, &moving(&page, 9, 0)), page);
        assert_eq!(apply(&page, &moving(&page, 0, 99)), list("b c a"));
        assert_eq!(apply(&list(""), &moving(&list(""), 0, 0)), list(""));
        // Putting back what was at places that never were puts nothing back for them.
        assert_eq!(apply(&list("a c"), &restoring(&page, &[1, 9])), page);
    }

    #[test]
    fn tells_copies_of_the_same_song_apart() {
        let page = list("a b a c a");
        // The second "a".
        let remove = Edit::Remove(vec![spot(&page, 2).unwrap()]);
        assert_eq!(apply(&page, &remove), list("a b c a"));
        // If only one copy is left on the server there is no second copy to take out.
        assert_eq!(apply(&list("b a c"), &remove), list("b a c"));
    }

    #[test]
    fn moves_a_song_to_follow_the_same_neighbour() {
        let page = list("a b c d e");
        // "d" dragged up to sit after "a".
        let edit = moving(&page, 3, 1);
        assert_eq!(apply(&page, &edit), list("a d b c e"));
        // Meanwhile another device added "x" and "y": they're kept, and "d" still follows "a".
        assert_eq!(apply(&list("x a b c d e y"), &edit), list("x a d b c e y"));
        // Moved to the top.
        assert_eq!(apply(&list("x a b c d e"), &moving(&page, 4, 0)), list("e x a b c d"));
        // Moved down.
        assert_eq!(apply(&page, &moving(&page, 0, 3)), list("b c d a e"));
        // The song was taken out elsewhere: moving it doesn't bring it back.
        assert_eq!(apply(&list("a b c e"), &edit), list("a b c e"));
        // The neighbour was taken out elsewhere: it goes to the end.
        assert_eq!(apply(&list("b c d e"), &edit), list("b c e d"));
    }

    #[test]
    fn puts_removed_songs_back_where_they_were() {
        let before = list("a b c d e");
        let removed = [1, 2, 4];
        let after = apply(&before, &Edit::Remove(removed.iter().filter_map(|&at| spot(&before, at)).collect()));
        assert_eq!(after, list("a d"));
        let undo = restoring(&before, &removed);
        assert_eq!(apply(&after, &undo), before);
        // Something was added elsewhere before the undo: it stays, and the rest goes back
        // beside its old neighbours.
        assert_eq!(apply(&list("a x d"), &undo), list("a b c x d e"));
        // The first song of the list, put back first.
        assert_eq!(apply(&list("b"), &restoring(&list("a b"), &[0])), list("a b"));
    }

    #[test]
    fn a_playlist_hides_songs_when_the_list_of_playlists_counts_more_than_it_shows() {
        // As Navidrome 0.64.2 answered for the stored [X, A, B, C] with X's file gone: the
        // playlist's own answer lists three and counts three, the list of playlists counts four.
        let shown: Playlist = serde_json::from_str(
            r#"{"id":"p1","name":"exp1 read","songCount":3,"duration":155,"owner":"tester","readonly":false,
                "entry":[{"id":"a","title":"Side B"},{"id":"b","title":"Rust Thunder"},{"id":"c","title":"Under Engine"}]}"#,
        )
        .unwrap();
        let listed: Vec<Playlist> = serde_json::from_str(
            r#"[{"id":"p0","name":"Other","songCount":1},{"id":"p1","name":"exp1 read","songCount":4,"duration":215,"owner":"tester"}]"#,
        )
        .unwrap();
        assert!(hides_songs(&shown, &listed));
        // Once X is back, or an administrator has removed it, the two agree.
        let mut agreed = listed.clone();
        agreed[1].song_count = 3;
        assert!(!hides_songs(&shown, &agreed));
        // A song taken out elsewhere between the two reads makes the list count fewer: that's
        // not hiding, and the change goes ahead as any other would.
        agreed[1].song_count = 2;
        assert!(!hides_songs(&shown, &agreed));
        // Not in the list at all: nothing to go by, so it's taken to hide songs.
        assert!(hides_songs(&shown, &listed[..1]));
        assert!(hides_songs(&shown, &[]));
    }
}
