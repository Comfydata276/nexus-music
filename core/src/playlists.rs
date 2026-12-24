//! Changing a playlist that something else may have changed too.
//!
//! A page shows a copy of a playlist as it was when the page loaded. Another device, or
//! another app, can add or remove songs after that. So a change made on the page is never
//! described as "song number 7" or as the page's whole list: it's described by the songs
//! themselves, and worked out on the playlist as the server has it at that moment. This is
//! the describing and the working out; reading the playlist and sending the change is each
//! app's own.
//!
//! Aurral leaves the songs of a playlist that are not there (not downloaded yet, or their file
//! gone) out of its answer, out of the count, and out of the places it counts by: the place of
//! a song is its place in the list it sent. It keeps the ones left out where it is told what to
//! add and what to remove, and **loses them where it is given a whole new list** (`createPlaylist`
//! with a `playlistId`). So a change is always sent as [`sending`] works it out, and a whole
//! list never.

use crate::model::Playlist;
use std::collections::{HashMap, HashSet};

/// A song a playlist asks for, in a file it is read from.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Wanted {
    pub title: String,
    pub artists: Vec<String>,
    pub album: String,
    /// Its length in seconds; 0 if the file doesn't say.
    pub seconds: u32,
    /// When it was added to the playlist, in seconds since 1970; 0 if the file doesn't say.
    pub added: i64,
}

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

/// Whether this playlist is Aurral's own to fill (a flow): nothing in it can be added, moved
/// or removed, and neither its name nor its description changed. Every such call is refused.
pub fn read_only(id: &str) -> bool {
    id.starts_with("flow:")
}

/// The most that one step of [`sending`] takes as a form's text. Aurral refuses a request of
/// more than 100 KB; what is left is for the sign-in and the playlist's own id.
pub const STEP_BYTES: usize = 80 * 1024;

/// One `updatePlaylist`: the places to take out (each of them a place in the list as it is
/// before this step), and the songs to put at the end.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Step {
    pub remove: Vec<usize>,
    pub add: Vec<String>,
}

/// A change on its way to the server, one `updatePlaylist` at a time:
///
/// 1. read the playlist, work out `next` from it ([`apply`]), and make a [`sending`] of the two;
/// 2. [`Sending::step`] with the list just read gives the call to make;
/// 3. after **every** call read the playlist again, and go on from 2 until there is no step.
///
/// The list has to be read between two calls because Aurral, at any change, lists again the
/// songs it had left out for their missing file (as `shared-song:…`): every place after such a
/// song is then one further on, and a place worked out before would take out the wrong song.
#[derive(Debug, Clone)]
pub struct Sending {
    next: Vec<String>,
    /// What was in the list when the change was worked out. A song that turns up later is
    /// nobody's to move or take out here, and one that has gone was taken out elsewhere.
    known: HashSet<String>,
    /// Calls it may still take, so that a server that does something else is not asked for ever.
    left: usize,
}

/// The change from `now` (the list the server just sent) to `next`.
///
/// Aurral keeps a song once in a playlist: one added that is there already is answered "ok"
/// and changes nothing. So a second of the same id in `next` is left out here.
pub fn sending(now: &[String], next: &[String]) -> Sending {
    let known: HashSet<String> = now.iter().cloned().collect();
    let mut given = HashSet::with_capacity(next.len());
    let next: Vec<String> = next.iter().filter(|id| given.insert(id.as_str())).cloned().collect();
    // One more than it should take: places grow a digit where a song is listed again.
    let left = match steps(now, &next, &known).len() {
        0 => 0,
        calls => calls + 1,
    };
    Sending { next, known, left }
}

impl Sending {
    /// The next call to make, given the playlist as the server has it now. None: it is done.
    ///
    /// A call is done whole or not at all, and takes out and puts back the same songs, so a
    /// change that stops part way (a refusal, or no answer) leaves some songs in the wrong
    /// place and never loses one.
    pub fn step(&mut self, now: &[String]) -> Option<Step> {
        self.left = self.left.checked_sub(1)?;
        steps(now, &self.next, &self.known).into_iter().next()
    }
}

/// The calls it would take if nothing else happened to the list between them.
///
/// Aurral only adds at the end, so everything from the first song that has to come later is
/// taken out and put back in the new order; a plain removal takes out only what goes, and a
/// plain addition takes out nothing. About a thousand ordinary songs moved fit in one call
/// ([`STEP_BYTES`]).
fn steps(now: &[String], next: &[String], known: &HashSet<String>) -> Vec<Step> {
    let listed: HashSet<&String> = now.iter().collect();
    let next: Vec<&String> = next.iter().filter(|id| listed.contains(id) || !known.contains(*id)).collect();
    let wanted: HashSet<&String> = next.iter().copied().collect();
    // What can stay: the most of `next`, from its start, that `now` has in that order.
    let mut kept = 0;
    let mut there = vec![true; now.len()];
    let mut moving: HashMap<&str, Vec<usize>> = HashMap::new();
    for (place, id) in now.iter().enumerate() {
        if next.get(kept) == Some(&id) {
            kept += 1;
        } else if known.contains(id) || wanted.contains(id) {
            moving.entry(id).or_default().push(place);
        }
    }
    let taken_out = |places: &[usize]| places.iter().map(|place| "&songIndexToRemove=".len() + place.to_string().len()).sum::<usize>();
    // What goes for good, and then each song in its new order with where it was.
    let later: HashSet<&str> = next[kept..].iter().map(|id| id.as_str()).collect();
    let mut gone: Vec<usize> = moving.iter().filter(|(id, _)| !later.contains(*id)).flat_map(|(_, places)| places.clone()).collect();
    gone.sort_unstable();
    let moved = next[kept..].iter().map(|id| (moving.get(id.as_str()).cloned().unwrap_or_default(), Some(*id)));
    let (mut steps, mut places, mut add, mut bytes) = (Vec::new(), Vec::new(), Vec::new(), 0);
    let mut close = |places: &mut Vec<usize>, add: &mut Vec<String>| {
        // A place is counted in the list as this call finds it: without what went before.
        places.sort_unstable();
        let (mut remove, mut before, mut from) = (Vec::with_capacity(places.len()), 0, 0);
        for &place in places.iter() {
            before += there[from..place].iter().filter(|there| **there).count();
            remove.push(before);
            (before, from) = (before + 1, place + 1);
        }
        for place in places.drain(..) {
            there[place] = false;
        }
        steps.push(Step { remove, add: std::mem::take(add) });
    };
    for (from, id) in gone.into_iter().map(|place| (vec![place], None)).chain(moved) {
        let cost = taken_out(&from) + id.map_or(0, |id| "&songIdToAdd=".len() + crate::text::encode(id).len());
        if bytes > 0 && bytes + cost > STEP_BYTES {
            close(&mut places, &mut add);
            bytes = 0;
        }
        bytes += cost;
        places.extend(from);
        add.extend(id.cloned());
    }
    if bytes > 0 {
        close(&mut places, &mut add);
    }
    steps
}

/// Whether the server holds songs in this playlist that its answer leaves out. **Aurral's
/// answers never show it** (its list of playlists leaves them out of the count too), and with
/// [`sending`] it no longer matters: here only until the Windows app stops asking. Navidrome keeps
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

    /// The list the server ends with, as Aurral 3.5.2 answered a try of each: out by place,
    /// then the additions at the end, but for a song that is there already.
    fn carried(now: &[String], step: &Step) -> Vec<String> {
        assert!(step.remove.iter().all(|place| *place < now.len()), "a place that is not there is refused");
        let out: HashSet<usize> = step.remove.iter().copied().collect();
        let mut list: Vec<String> = now.iter().enumerate().filter(|(place, _)| !out.contains(place)).map(|(_, id)| id.clone()).collect();
        let mut there: HashSet<String> = list.iter().cloned().collect();
        list.extend(step.add.iter().filter(|id| there.insert((*id).clone())).cloned());
        list
    }

    /// The change carried out call by call as an app does it: the calls, and the list after
    /// each of them.
    fn sent(now: &[String], next: &[String]) -> Vec<(Step, Vec<String>)> {
        let (mut list, mut sending, mut done) = (now.to_vec(), sending(now, next), Vec::new());
        while let Some(step) = sending.step(&list) {
            list = carried(&list, &step);
            done.push((step, list.clone()));
        }
        done
    }

    fn ends(now: &[String], next: &[String]) -> Vec<String> {
        sent(now, next).pop().map_or_else(|| now.to_vec(), |(_, list)| list)
    }

    #[test]
    fn a_change_is_sent_as_what_to_take_out_and_what_to_add() {
        let step = |remove: &[usize], add: &str| vec![Step { remove: remove.to_vec(), add: list(add) }];
        for (now, next, steps) in [
            ("a b c", "a b c", vec![]),
            ("", "", vec![]),
            ("", "a b", step(&[], "a b")),
            ("a b", "", step(&[0, 1], "")),
            // Added at the end, or taken out: nothing else is touched.
            ("a b c", "a b c d", step(&[], "d")),
            ("a b c d", "a c", step(&[1, 3], "")),
            // Moved: everything from the first song that has to come later.
            ("a b c d", "a d b c", step(&[1, 2], "b c")),
            ("a b c d", "b c d a", step(&[0], "a")),
            ("a b c", "x a b c", step(&[0, 1, 2], "x a b c")),
            // Moved, taken out and added at once.
            ("a b c d", "c a e", step(&[0, 1, 3], "a e")),
        ] {
            let calls: Vec<Step> = sent(&list(now), &list(next)).into_iter().map(|(step, _)| step).collect();
            assert_eq!(calls, steps, "{now} -> {next}");
            assert_eq!(ends(&list(now), &list(next)), list(next));
        }
        // A song is in a playlist once: the first place it is given.
        assert_eq!(sending(&list("a b"), &list("a b a")).step(&list("a b")), None);
        assert_eq!(ends(&list("a b"), &list("b c a c b")), list("b c a"));
        // The same recording from two albums is two songs to a playlist.
        use crate::ids::samples::{SONG, SONG_COPY};
        let both = vec![SONG_COPY.to_string(), SONG.to_string()];
        assert_eq!(ends(&[], &both), both);
    }

    #[test]
    fn a_change_too_long_for_one_call_is_sent_in_several_and_never_loses_a_song() {
        let now: Vec<String> = (0..3_000).map(|n| format!("song:recording:0f3b1c2d-4e5f-4a6b-8c7d-9e0f1a2b{n:04}")).collect();
        let mut next = apply(&now, &moving(&now, 2_999, 0));
        next.retain(|id| !id.ends_with("77"));
        next.push("new".into());
        let calls = sent(&now, &next);
        assert!(calls.len() > 1 && calls.len() < 8, "{}", calls.len());
        assert_eq!(calls.last().unwrap().1, next);
        for (step, list) in &calls {
            let form: usize = step.remove.iter().map(|place| 19 + place.to_string().len()).sum::<usize>()
                + step.add.iter().map(|id| 13 + crate::text::encode(id).len()).sum::<usize>();
            assert!(form <= STEP_BYTES);
            // Cut off after any of them: every song that is to stay is still there, and what
            // is left can be worked out from the list as it is then.
            let there: HashSet<&String> = list.iter().collect();
            assert!(next.iter().filter(|id| *id != "new").all(|id| there.contains(id)));
            assert_eq!(ends(list, &next), next);
        }
        // The longest ids there can be still go, a few to a call.
        let long: Vec<String> = (0..100).map(crate::ids::samples::longest).collect();
        assert_eq!(ends(&[], &long), long);
    }

    /// Recorded from Aurral 3.5.2 (`rest-playlist-gap`): a song whose file is gone is left out
    /// of the list until the playlist is changed, and is in it from then on.
    #[test]
    fn a_missing_song_that_is_listed_again_part_way_is_left_where_it_is() {
        let now: Vec<String> = (0..3_000).map(|n| format!("song:recording:0f3b1c2d-4e5f-4a6b-8c7d-9e0f1a2b{n:04}")).collect();
        let next = apply(&now, &moving(&now, 2_999, 0));
        let mut sending = sending(&now, &next);
        let mut list = carried(&now, &sending.step(&now).unwrap());
        // It was the third song, and the first two have been moved by now or not: at the start.
        let missing = crate::ids::samples::SONG_OF_A_PLAYLIST.to_string();
        list.insert(0, missing.clone());
        let mut calls = 1;
        while let Some(step) = sending.step(&list) {
            list = carried(&list, &step);
            calls += 1;
        }
        assert!(calls > 1);
        assert_eq!(list[0], missing);
        assert_eq!(list[1..], next, "nothing lost, nothing out of its order");
        // The next change of the person's knows it, and can take it out.
        assert_eq!(ends(&list, &next), next);
    }

    #[test]
    fn what_another_device_does_between_two_calls_stands() {
        let now: Vec<String> = (0..3_000).map(|n| format!("song:recording:0f3b1c2d-4e5f-4a6b-8c7d-9e0f1a2b{n:04}")).collect();
        let next = apply(&now, &moving(&now, 2_999, 0));
        let mut sending = sending(&now, &next);
        let mut list = carried(&now, &sending.step(&now).unwrap());
        let gone = now[2_500].clone();
        list.retain(|id| *id != gone);
        list.push("theirs".into());
        while let Some(step) = sending.step(&list) {
            list = carried(&list, &step);
        }
        let expected: Vec<String> = next.into_iter().filter(|id| *id != gone).collect();
        assert_eq!(list.iter().filter(|id| *id != "theirs").cloned().collect::<Vec<_>>(), expected);
        assert_eq!(list.iter().filter(|id| *id == "theirs").count(), 1);
    }

    #[test]
    fn a_server_that_does_not_do_it_is_not_asked_for_ever() {
        let (now, next) = (list("a b"), list("b a"));
        let mut sending = sending(&now, &next);
        assert_eq!((0..5).filter(|_| sending.step(&now).is_some()).count(), 2);
    }

    #[test]
    fn a_flow_is_not_the_persons_to_change() {
        use crate::ids::samples;
        assert!(read_only(samples::FLOW) && !read_only(samples::PLAYLIST) && !read_only("flow"));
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
