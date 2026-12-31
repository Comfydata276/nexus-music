//! The queue, when the list it was started from changes.
//!
//! A queue started from a playlist or an album goes on following it: a song added to the
//! list (here or on another device) joins the queue, one removed leaves it, a reordered list
//! is played in its new order. This is the working out, on the songs and their places alone;
//! the player, and noticing that a list has changed, are each app's own.

use crate::model::Song;

/// Compares a list of song ids as it was with how it is now. Returns where each old entry
/// has gone (`None` if it's no longer there), and which of the new entries are arrivals.
/// A song that's in the list more than once is matched copy for copy.
pub fn compare_lists(old: &[String], new: &[String]) -> (Vec<Option<usize>>, Vec<usize>) {
    let mut places: std::collections::HashMap<&str, std::collections::VecDeque<usize>> = Default::default();
    for (index, id) in new.iter().enumerate() {
        places.entry(id.as_str()).or_default().push_back(index);
    }
    let moved: Vec<Option<usize>> =
        old.iter().map(|id| places.get_mut(id.as_str()).and_then(|at| at.pop_front())).collect();
    let mut arrivals: Vec<usize> = places.into_values().flatten().collect();
    arrivals.sort_unstable();
    (moved, arrivals)
}

/// The queue: its songs, where each sits in the list it came from, the order they play in
/// (as positions in `songs`), and which of those is playing.
#[derive(Debug, Clone, PartialEq)]
pub struct Lineup {
    pub songs: Vec<Song>,
    pub origins: Vec<Option<usize>>,
    pub order: Vec<usize>,
    pub cursor: usize,
}

/// Where the song that plays stood on its list, once it has left the list while playing: kept
/// by the app for that one play, nothing stored (C102 fix round 1). Places are in the list as
/// it is after the change that made it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LostPlace {
    /// Just after the list's entry at this place (in the list's own order); `None`: first. With
    /// how many copies of the same song stood between that entry and it, in what was taken off
    /// with it (Ctrl+A, Delete on a list that has it twice, say: C102 fix round 2).
    After(Option<usize>, usize),
    /// Not known any more (the entry it followed has left the list too). A copy of the song
    /// the list gains while it plays is not taken into the queue: the queue stays as it was.
    Unknown,
}

/// Works out the queue after the list it came from has changed.
///
/// Songs that left the list leave the queue, except the one playing (which takes its place
/// again if the list has it back where it stood and that is where it plays: an Undo, say; see
/// [`LostPlace`] for the rest). Songs that joined it
/// are added: in their place if the queue plays in the list's order, somewhere among what's
/// still to come if it's shuffled. Songs the list was reordered around take up the new
/// order. Songs that were never part of the list (added to the queue by hand) keep their
/// place after whatever they followed.
///
/// `was` is the list as it was; `moved` and `arrivals` are from `compare_lists`; `view` is the new list in the order its
/// page shows it; `lost` is what the last change gave back for this same play (else `None`);
/// `song_at` gives the song at a position in the new list; `pick(n)` chooses a number below
/// `n`. Gives back the queue, and where the song that plays stood if it has no place now.
pub fn follow_list(
    lineup: Lineup,
    shuffled: bool,
    was: &[String],
    moved: &[Option<usize>],
    arrivals: &[usize],
    view: &[usize],
    lost: Option<LostPlace>,
    song_at: &dyn Fn(usize) -> Option<Song>,
    pick: &mut dyn FnMut(usize) -> usize,
) -> (Lineup, Option<LostPlace>) {
    let Lineup { songs, origins, order, cursor } = lineup;
    let Some(&current) = order.get(cursor) else {
        return (Lineup { songs, origins, order, cursor }, None);
    };
    // Where each entry now sits in the list, and which entries go.
    let mut now: Vec<Option<usize>> =
        origins.iter().map(|origin| origin.and_then(|at| moved.get(at).copied().flatten())).collect();
    // Where the song that plays stood on the list, carried to the list as it is now (only while
    // it has no place in it). If it leaves the list in this change: just after the nearest entry
    // before it that stays (C102 fix round 1).
    let mut lost = lost.filter(|_| origins[current].is_none()).map(|lost| match lost {
        LostPlace::After(Some(place), nth) => moved.get(place).copied().flatten().map_or(LostPlace::Unknown, |at| LostPlace::After(Some(at), nth)),
        other => other,
    });
    if let Some(place) = origins[current]
        && now[current].is_none()
    {
        let kept = (0..place.min(moved.len())).rev().find(|&at| moved[at].is_some());
        // Copies of the same song taken off with it, before it (C102 fix round 2).
        let id = &songs[current].id;
        let nth = was.get(kept.map_or(0, |at| at + 1)..place.min(was.len())).map_or(0, |taken| taken.iter().filter(|other| *other == id).count());
        lost = Some(LostPlace::After(kept.and_then(|at| moved[at]), nth));
    }
    // The list's copy of the song that plays that stands where it stood: its own place, back.
    let its_own = |place: usize| song_at(place).is_some_and(|song| song.id == songs[current].id);
    let before = |place: usize| (0..place).rev().find(|at| arrivals.binary_search(at).is_err());
    // Of the copies that come back there, the one that stood where it stood among them. Where
    // fewer come back than that, which is its own can't be told: none of them joins the queue.
    let (own, untold) = match lost {
        Some(LostPlace::After(after, nth)) => {
            let copies: Vec<usize> = arrivals.iter().copied().filter(|&place| its_own(place) && before(place) == after).collect();
            match copies.get(nth) {
                Some(&own) => (Some(own), Vec::new()),
                None => (None, copies),
            }
        }
        _ => (None, Vec::new()),
    };
    let gone = |entry: usize| origins[entry].is_some() && now[entry].is_none() && entry != current;
    // The arrangement to keep for entries that aren't in the list: the playing order, or
    // when shuffled the order underneath the shuffle.
    let base: Vec<usize> = if shuffled { (0..songs.len()).collect() } else { order.clone() };
    let mut followers: std::collections::HashMap<Option<usize>, Vec<usize>> = Default::default();
    let mut holder: std::collections::HashMap<usize, usize> = Default::default();
    let mut last = None;
    // The entry the playing one follows, when the playing one has no place in the list.
    let mut playing_after = None;
    for &entry in base.iter().filter(|&&entry| !gone(entry)) {
        match now[entry] {
            Some(place) => {
                holder.insert(place, entry);
                last = Some(entry);
            }
            None => {
                if entry == current {
                    playing_after = Some(last);
                }
                followers.entry(last).or_default().push(entry)
            }
        }
    }
    // The song that plays had left the list, and the list has it again where it stood (put back
    // by an Undo, say). Where that is just where it plays now (only new songs between it and the
    // place it follows), it takes that place again, with what was queued by hand after it (C102).
    // Where it isn't (it was moved in the queue, say), the queue stays as it was: the list's copy
    // doesn't join it, so the song that plays is never listed twice. Nor does any copy of it the
    // list gains while where it stood isn't known. A song that plays with no place on the list
    // ever (queued by hand) has no copy of its own there: the list's are songs of the list.
    let back = own.and_then(|own| playing_after.and_then(|after| {
        let from = match after {
            None => 0,
            Some(entry) => view.iter().position(|place| holder.get(place) == Some(&entry))? + 1,
        };
        view[from..].iter().take_while(|place| !holder.contains_key(place)).any(|&place| place == own).then_some((after, own))
    }));
    let left_out: Vec<usize> = match lost {
        Some(LostPlace::Unknown) => arrivals.iter().copied().filter(|&place| its_own(place)).collect(),
        _ => own.filter(|_| back.is_none()).into_iter().chain(untold).collect(),
    };
    // Where the song that plays can't take its place back, the queue keeps its order and its
    // cursor, a person's moves in it included; what else the change brings back goes in just
    // after the song before it on the list (C102 fix round 2). Only where the change added
    // and took off songs; a list reordered is played in its new order, as ever.
    let keep_order = !shuffled && own.is_some() && back.is_none() && moved.iter().flatten().is_sorted();
    let mut returning = Vec::new();
    if let Some((after, place)) = back {
        let group = followers.entry(after).or_default();
        let at = group.iter().position(|&entry| entry == current).unwrap_or(group.len());
        returning = group.split_off(at);
        now[current] = Some(place);
    }
    enum Item {
        Kept(usize),
        Arrival(usize),
    }
    let mut items: Vec<Item> = Vec::new();
    if keep_order {
        // Each song the list gains, by the nearest place before it (in the page's order) that
        // a song of the queue holds.
        let mut gained: std::collections::HashMap<Option<usize>, Vec<usize>> = Default::default();
        let mut held = None;
        for &place in view {
            if holder.contains_key(&place) {
                held = Some(place);
            } else if arrivals.binary_search(&place).is_ok() && !left_out.contains(&place) && song_at(place).is_some() {
                gained.entry(held).or_default().push(place);
            }
        }
        items.extend(gained.remove(&None).unwrap_or_default().into_iter().map(Item::Arrival));
        // After that song and what was queued by hand after it.
        let mut waiting = Vec::new();
        for &entry in &base {
            if origins[entry].is_some() && now[entry].is_none() && entry != current {
                continue;
            }
            if let Some(place) = now[entry] {
                items.extend(std::mem::take(&mut waiting).into_iter().map(Item::Arrival));
                waiting = gained.remove(&Some(place)).unwrap_or_default();
            }
            items.push(Item::Kept(entry));
        }
        items.extend(waiting.into_iter().map(Item::Arrival));
    } else {
        items.extend(followers.remove(&None).unwrap_or_default().into_iter().map(Item::Kept));
    }
    for &place in view.iter().filter(|_| !keep_order) {
        if let Some(&entry) = holder.get(&place) {
            items.push(Item::Kept(entry));
            items.extend(followers.remove(&Some(entry)).unwrap_or_default().into_iter().map(Item::Kept));
        } else if back.is_some_and(|(_, at)| at == place) {
            items.extend(std::mem::take(&mut returning).into_iter().map(Item::Kept));
        } else if arrivals.binary_search(&place).is_ok() && !left_out.contains(&place) && song_at(place).is_some() {
            items.push(Item::Arrival(place));
        }
    }
    // The new set of songs, and where each old entry went in it.
    let mut new_songs = Vec::with_capacity(items.len());
    let mut new_origins = Vec::with_capacity(items.len());
    let mut went: Vec<Option<usize>> = vec![None; songs.len()];
    let mut added = Vec::new();
    for item in &items {
        match *item {
            Item::Kept(entry) => {
                went[entry] = Some(new_songs.len());
                new_songs.push(songs[entry].clone());
                new_origins.push(now[entry]);
            }
            Item::Arrival(place) => {
                added.push(new_songs.len());
                new_songs.extend(song_at(place));
                new_origins.push(Some(place));
            }
        }
    }
    let playing = went[current].unwrap_or(0);
    let (new_order, new_cursor) = if shuffled {
        let mut new_order: Vec<usize> = order.iter().filter_map(|&entry| went[entry]).collect();
        let at = new_order.iter().position(|&entry| entry == playing).unwrap_or(0);
        // What was queued by hand to play next ("Next in queue") stays next (C102 fix round 1).
        let ahead = new_order[at + 1..].iter().take_while(|&&entry| new_songs[entry].queued).count();
        for entry in added {
            // Somewhere after the song that's playing and what was queued by hand after it.
            let slot = at + 1 + ahead + pick(new_order.len() - at - ahead);
            new_order.insert(slot.min(new_order.len()), entry);
        }
        (new_order, at)
    } else {
        ((0..new_songs.len()).collect(), playing)
    };
    (Lineup { songs: new_songs, origins: new_origins, order: new_order, cursor: new_cursor }, lost.filter(|_| back.is_none()))
}

/// How far into a song a queue says it is, **made safe where it comes in**: from another
/// device, from the server's saved queue, from a file. Nothing negative and nothing that
/// is not a number; nothing past the song's length where that is known (`duration`, in
/// seconds; 0 for not known); and nothing past a day where it is not.
pub fn place_in_song(seconds: f64, duration: u32) -> f64 {
    let most = if duration > 0 { f64::from(duration) } else { 86_400.0 };
    if seconds.is_finite() { seconds.clamp(0.0, most) } else { 0.0 }
}

/// A place in a song as a length of time, **whatever number it is handed**: what is not a
/// number, or is below nothing, is nothing; what is beyond a day is a day. (Turning a
/// number of seconds into a `Duration` stops the app if the number is too large.)
pub fn span(seconds: f64) -> std::time::Duration {
    std::time::Duration::try_from_secs_f64(place_in_song(seconds, 0)).unwrap_or_default()
}

/// How the queue is moving from its current position (`cursor` in `order`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Moving on by itself (the current song ended, or arming the next for gapless playback):
    /// repeat-one (`2`) stays on `cursor`, repeat-all (`1`) wraps once, repeat-off (`0`) ends.
    Auto,
    /// Manual Next press: advances past `cursor` even on repeat-one; past the end, repeat-off
    /// wraps paused while repeat-all/one wraps without pausing.
    Next,
    /// Manual Previous press (within the first 3 s, with `cursor > 0`): steps backward toward `0`.
    Previous,
}

/// Where [`step`] says the queue should go next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepOutcome {
    /// Move to this position in `order`, keeping playing/paused state as before.
    Play(usize),
    /// Past the end on manual Next with repeat off: wrap to this position and pause.
    WrapPaused(usize),
    /// Nothing left in this direction (ordinary end of queue, or `Previous` at `0`).
    End,
    /// Offline, there is an entry to go to (`usize` is the next/previous entry online),
    /// but no remaining candidate can play without the server.
    Blocked(usize),
}

impl StepOutcome {
    /// Whether a press that comes to this is refused: nothing it could go to can play, and with
    /// nothing `playing` nothing changes. (While music plays, `Blocked` leaves the song it is on.)
    pub fn is_refused(self, playing: bool) -> bool {
        !playing && matches!(self, Self::Blocked(_))
    }
}

/// Decides the next position in `order` from `cursor` (`len = order.len()`, `repeat`: `0` off,
/// `1` all, `2` one). When `offline` is `false`, `can_play` is never called and the queue moves
/// strictly in order. When `offline` is `true`, entries for which `can_play(at)` is `false` are
/// passed over (staying in the queue); repeat-all goes round once at most, never forever.
pub fn step(
    len: usize,
    cursor: usize,
    repeat: u8,
    offline: bool,
    kind: Step,
    mut can_play: impl FnMut(usize) -> bool,
) -> StepOutcome {
    if len == 0 || cursor >= len {
        return StepOutcome::End;
    }
    match kind {
        Step::Auto => {
            if repeat == 2 {
                return if !offline || can_play(cursor) {
                    StepOutcome::Play(cursor)
                } else {
                    StepOutcome::Blocked(cursor)
                };
            }
            let raw = if cursor + 1 < len {
                cursor + 1
            } else if repeat == 1 {
                0
            } else {
                return StepOutcome::End;
            };
            if !offline {
                return StepOutcome::Play(raw);
            }
            let found = if repeat == 1 {
                ((cursor + 1)..len).chain(0..=cursor).find(|&at| can_play(at))
            } else {
                ((cursor + 1)..len).find(|&at| can_play(at))
            };
            found.map_or(StepOutcome::Blocked(raw), StepOutcome::Play)
        }
        Step::Next => {
            let raw = if cursor + 1 < len { cursor + 1 } else { 0 };
            if !offline {
                return if cursor + 1 < len || repeat != 0 {
                    StepOutcome::Play(raw)
                } else {
                    StepOutcome::WrapPaused(0)
                };
            }
            if repeat != 0 {
                return ((cursor + 1)..len)
                    .chain(0..=cursor)
                    .find(|&at| can_play(at))
                    .map_or(StepOutcome::Blocked(raw), StepOutcome::Play);
            }
            if cursor + 1 < len {
                ((cursor + 1)..len)
                    .find(|&at| can_play(at))
                    .map_or(StepOutcome::Blocked(raw), StepOutcome::Play)
            } else {
                (0..=cursor)
                    .find(|&at| can_play(at))
                    .map_or(StepOutcome::Blocked(0), StepOutcome::WrapPaused)
            }
        }
        Step::Previous => {
            let Some(raw) = cursor.checked_sub(1) else {
                return StepOutcome::End;
            };
            if !offline {
                return StepOutcome::Play(raw);
            }
            (0..cursor)
                .rev()
                .find(|&at| can_play(at))
                .map_or(StepOutcome::Blocked(raw), StepOutcome::Play)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A queue handed over by another device says how far into the song it is, and the app
    /// took the number as it came: a large enough one stopped it, where the system's media
    /// controls are told the position (0.40.10 and before).
    #[test]
    fn a_place_in_a_song_is_made_safe_whatever_number_is_handed() {
        // As it should be: left as it is.
        assert_eq!((place_in_song(12.5, 200), place_in_song(12.5, 0), place_in_song(0.0, 200)), (12.5, 12.5, 0.0));
        // Past the end of the song, where its length is known; past a day, where it is not.
        assert_eq!((place_in_song(1e18, 200), place_in_song(201.0, 200), place_in_song(1e18, 0), place_in_song(86_401.0, 0)), (200.0, 200.0, 86_400.0, 86_400.0));
        // Below nothing, and not a number at all.
        for not_one in [-1.0, -1e300, f64::NAN, f64::INFINITY, f64::NEG_INFINITY, f64::MAX, f64::MIN] {
            let made = place_in_song(not_one, 0);
            assert!(made == 0.0 || made == 86_400.0, "{not_one} became {made}");
            assert!((0.0..=200.0).contains(&place_in_song(not_one, 200)), "{not_one}");
            // And it becomes a length of time without stopping anything.
            assert!(span(not_one) <= std::time::Duration::from_secs(86_400), "{not_one}");
        }
        assert_eq!((span(1.5), span(-3.0), span(f64::NAN), span(1e300)), (std::time::Duration::from_millis(1500), std::time::Duration::ZERO, std::time::Duration::ZERO, std::time::Duration::from_secs(86_400)));
    }

    fn named(id: &str) -> Song {
        Song { id: id.to_string(), ..Default::default() }
    }

    /// A queue of these songs, each from the same place in its list, playing the one at `cursor`.
    fn lineup(ids: &[&str], cursor: usize) -> Lineup {
        Lineup {
            songs: ids.iter().map(|id| named(id)).collect(),
            origins: (0..ids.len()).map(Some).collect(),
            order: (0..ids.len()).collect(),
            cursor,
        }
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|id| id.to_string()).collect()
    }

    /// The queue in playing order, with the song that's playing in brackets.
    fn playing_order(lineup: &Lineup) -> String {
        lineup
            .order
            .iter()
            .enumerate()
            .map(|(at, &entry)| {
                let id = &lineup.songs[entry].id;
                if at == lineup.cursor { format!("[{id}]") } else { id.clone() }
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn follow(lineup: Lineup, shuffled: bool, old: &[&str], new: &[&str], view: Option<&[usize]>) -> Lineup {
        follow_lost(lineup, None, shuffled, old, new, view).0
    }

    /// [`follow`], with where the song that plays stood on its list carried from one change to the next.
    fn follow_lost(lineup: Lineup, lost: Option<LostPlace>, shuffled: bool, old: &[&str], new: &[&str], view: Option<&[usize]>) -> (Lineup, Option<LostPlace>) {
        let (moved, arrivals) = compare_lists(&ids(old), &ids(new));
        let in_order: Vec<usize> = (0..new.len()).collect();
        let song_at = |place: usize| new.get(place).map(|id| named(id));
        // "Random" here means as late as possible, to keep the tests the same every run.
        follow_list(lineup, shuffled, &ids(old), &moved, &arrivals, view.unwrap_or(&in_order), lost, &song_at, &mut |n| n - 1)
    }

    #[test]
    fn compares_lists_copy_for_copy() {
        let (moved, arrivals) = compare_lists(&ids(&["a", "b", "a", "c"]), &ids(&["b", "a", "d", "a", "a"]));
        assert_eq!(moved, [Some(1), Some(0), Some(3), None]);
        assert_eq!(arrivals, [2, 4]);
    }

    #[test]
    fn the_queue_follows_its_list() {
        let list = ["a", "b", "c", "d"];
        // Songs added to the list join the queue in their place; removed ones leave it.
        let after = follow(lineup(&list, 1), false, &list, &["a", "b", "x", "c", "y"], None);
        assert_eq!(playing_order(&after), "a [b] x c y");
        assert_eq!(after.origins, [Some(0), Some(1), Some(2), Some(3), Some(4)]);
        // The song that's playing stays even if it was removed, and what followed it still does.
        let after = follow(lineup(&list, 1), false, &list, &["a", "c", "d"], None);
        assert_eq!(playing_order(&after), "a [b] c d");
        assert_eq!(after.origins, [Some(0), None, Some(1), Some(2)]);
        // A reordered list is played in its new order from the current song on.
        let after = follow(lineup(&list, 1), false, &list, &["d", "b", "a", "c"], None);
        assert_eq!(playing_order(&after), "d [b] a c");
        // The page may show the list in another order (newest first, say): that's the order.
        // (The queue was started from that view, so its entries came from places 2, 1, 0.)
        let mut queue = lineup(&["c", "b", "a"], 0);
        queue.origins = vec![Some(2), Some(1), Some(0)];
        let after = follow(queue, false, &["a", "b", "c"], &["a", "b", "c", "x"], Some(&[3, 2, 1, 0]));
        assert_eq!(playing_order(&after), "x [c] b a");
    }

    #[test]
    fn songs_queued_by_hand_keep_their_place() {
        // "q" was added to play after "b"; it isn't part of the list.
        let mut queue = lineup(&["a", "b", "q", "c"], 1);
        queue.origins = vec![Some(0), Some(1), None, Some(2)];
        let after = follow(queue, false, &["a", "b", "c"], &["a", "b", "x", "c"], None);
        assert_eq!(playing_order(&after), "a [b] q x c");
        // A queue played from part of a list (a filtered view) doesn't gain the rest of it.
        let mut queue = lineup(&["b", "d"], 0);
        queue.origins = vec![Some(1), Some(3)];
        let after = follow(queue, false, &["a", "b", "c", "d"], &["a", "b", "c", "d", "e"], None);
        assert_eq!(playing_order(&after), "[b] d e");
    }

    #[test]
    fn a_shuffled_queue_takes_arrivals_among_what_is_to_come() {
        let list = ["a", "b", "c", "d"];
        let mut queue = lineup(&list, 1);
        queue.order = vec![2, 0, 3, 1];
        // Playing "a"; "c" has been played, "d" and "b" are to come. "b" is removed, "x" added.
        let after = follow(queue, true, &list, &["a", "x", "c", "d"], None);
        assert_eq!(playing_order(&after), "c [a] d x");
        // Underneath the shuffle the songs are in the list's order, for when shuffle is turned off.
        let titles: Vec<&str> = after.songs.iter().map(|song| song.id.as_str()).collect();
        assert_eq!(titles, ["a", "x", "c", "d"]);
    }

    /// C102 item 3: the song that plays is taken off its list and then put back (an Undo, say):
    /// it takes its place in the list again, and what was to come is to come again. On 1e4c3e53
    /// the put-back copy joined the queue as another song, so the one playing was listed twice.
    #[test]
    fn the_song_that_plays_put_back_on_its_list_takes_its_place_again() {
        let list = ["a", "b", "c", "d"];
        // Playing "b": taken off, then put back.
        let (off, lost) = follow_lost(lineup(&list, 1), None, false, &list, &["a", "c", "d"], None);
        assert_eq!(playing_order(&off), "a [b] c d");
        let (back, _) = follow_lost(off, lost, false, &["a", "c", "d"], &list, None);
        assert_eq!(playing_order(&back), "a [b] c d");
        assert_eq!(back.origins, [Some(0), Some(1), Some(2), Some(3)]);
        // As the page shows it (newest first), with a song queued by hand to play after it.
        let mut queue = lineup(&["d", "q", "c", "b", "a"], 0);
        queue.origins = vec![Some(3), None, Some(2), Some(1), Some(0)];
        let (off, lost) = follow_lost(queue, None, false, &list, &["a", "b", "c"], Some(&[2, 1, 0]));
        assert_eq!(playing_order(&off), "[d] q c b a");
        let (back, _) = follow_lost(off, lost, false, &["a", "b", "c"], &list, Some(&[3, 2, 1, 0]));
        assert_eq!(playing_order(&back), "[d] q c b a");
        assert_eq!(back.origins, [Some(3), None, Some(2), Some(1), Some(0)]);
        // Taken off with the songs around it, and put back: those before it are behind it again.
        let (off, lost) = follow_lost(lineup(&list, 1), None, false, &list, &["d"], None);
        assert_eq!(playing_order(&off), "[b] d");
        let (back, _) = follow_lost(off, lost, false, &["d"], &list, None);
        assert_eq!(playing_order(&back), "a [b] c d");
        // Everything taken off but the one that plays, and put back.
        let (off, lost) = follow_lost(lineup(&list, 3), None, false, &list, &[], None);
        assert_eq!(playing_order(&off), "[d]");
        let (back, _) = follow_lost(off, lost, false, &[], &list, None);
        assert_eq!(playing_order(&back), "a b c [d]");
        // Shuffled: the same order as before it was taken off.
        let mut queue = lineup(&list, 1);
        queue.order = vec![2, 0, 3, 1];
        let (off, lost) = follow_lost(queue, None, true, &list, &["b", "c", "d"], None);
        assert_eq!(playing_order(&off), "c [a] d b");
        let (back, _) = follow_lost(off, lost, true, &["b", "c", "d"], &list, None);
        assert_eq!(playing_order(&back), "c [a] d b");
        // A song queued by hand that the list gains somewhere else is not moved there: the list
        // has it a second time, later on, as before.
        let mut queue = lineup(&["a", "q", "b", "c", "d"], 1);
        queue.origins = vec![Some(0), None, Some(1), Some(2), Some(3)];
        let after = follow(queue, false, &list, &["a", "b", "c", "d", "q"], None);
        assert_eq!(playing_order(&after), "a [q] b c d q");
    }

    /// C102 fix round 1, the reader's first sequence: "c" was moved above "b" in the queue and
    /// played from there, then taken off its list and put back. It can't take its place again
    /// without moving what is to come, so the queue stays exactly as it was: never a second copy
    /// of the song that plays. (On 292d41a6: "a [c] b c d".)
    #[test]
    fn the_song_that_plays_out_of_its_list_s_order_put_back_leaves_the_queue_as_it_was() {
        let list = ["a", "b", "c", "d"];
        let mut queue = lineup(&list, 1);
        queue.order = vec![0, 2, 1, 3];
        let (off, lost) = follow_lost(queue, None, false, &list, &["a", "b", "d"], None);
        assert_eq!(playing_order(&off), "a [c] b d");
        let (back, lost) = follow_lost(off, lost, false, &["a", "b", "d"], &list, None);
        assert_eq!(playing_order(&back), "a [c] b d");
        // Taken off and put back again: the same.
        let (off, lost) = follow_lost(back, lost, false, &list, &["a", "b", "d"], None);
        let (back, _) = follow_lost(off, lost, false, &["a", "b", "d"], &list, None);
        assert_eq!(playing_order(&back), "a [c] b d");
    }

    /// C102 fix round 1, the reader's second sequence: "b" queued by hand with Play next and
    /// playing, the list's own "b" still to come. The list's "b" taken off and put back comes
    /// back as itself, after the one playing: the second play is not swallowed. (On 292d41a6:
    /// "a [b] c".)
    #[test]
    fn a_play_queued_by_hand_is_not_taken_for_the_list_s_copy_of_the_song() {
        let list = ["a", "b", "c"];
        let mut queue = lineup(&["a", "b", "b", "c"], 1);
        queue.origins = vec![Some(0), None, Some(1), Some(2)];
        let (off, lost) = follow_lost(queue, None, false, &list, &["a", "c"], None);
        assert_eq!(playing_order(&off), "a [b] c");
        let (back, _) = follow_lost(off, lost, false, &["a", "c"], &list, None);
        assert_eq!(playing_order(&back), "a [b] b c");
        assert_eq!(back.origins, [Some(0), None, Some(1), Some(2)]);
    }

    /// C102 fix round 1, the reader's third: shuffled, with a song queued by hand under "Next in
    /// queue", songs the list gains (an Undo of Ctrl+A, Delete, say) go among what is to come
    /// after it, never ahead of it: here the picker takes the first slot it is offered.
    #[test]
    fn a_shuffled_queue_takes_arrivals_after_what_was_queued_by_hand() {
        let mut queue = lineup(&["a", "q"], 0);
        queue.origins = vec![Some(0), None];
        queue.songs[1].queued = true;
        let (moved, arrivals) = compare_lists(&ids(&["a"]), &ids(&["a", "b", "c", "d"]));
        let new = ["a", "b", "c", "d"];
        let song_at = |place: usize| new.get(place).map(|id| named(id));
        let (after, _) = follow_list(queue, true, &ids(&["a"]), &moved, &arrivals, &[0, 1, 2, 3], None, &song_at, &mut |_| 0);
        assert_eq!(playing_order(&after), "[a] q d c b");
    }

    /// C102 fix round 1: where the song that plays stood is no longer known (the song before it
    /// left the list too): a copy of it the list gains while it plays leaves the queue as it was.
    #[test]
    fn a_place_no_longer_known_leaves_the_queue_as_it_was() {
        let list = ["a", "b", "c", "d"];
        let (off, lost) = follow_lost(lineup(&list, 2), None, false, &list, &["a", "b", "d"], None);
        let (off, lost) = follow_lost(off, lost, false, &["a", "b", "d"], &["a", "d"], None);
        assert_eq!((playing_order(&off), lost), ("a [c] d".to_string(), Some(LostPlace::Unknown)));
        let (back, _) = follow_lost(off, lost, false, &["a", "d"], &["a", "c", "d"], None);
        assert_eq!(playing_order(&back), "a [c] d");
    }

    /// C102 fix round 2, must-fix 2: the same song twice on the list, the second copy playing,
    /// every song taken off (Ctrl+A, Delete) and put back. The copy that plays takes its own
    /// place again, not the first copy's. (On 35f67522: "a [b] c b d".)
    #[test]
    fn the_same_song_twice_put_back_takes_the_place_of_the_copy_that_plays() {
        let list = ["a", "b", "c", "b", "d"];
        for (playing, expected) in [(1, "a [b] c b d"), (3, "a b c [b] d")] {
            // Everything taken off, and put back.
            let (off, lost) = follow_lost(lineup(&list, playing), None, false, &list, &[], None);
            assert_eq!(playing_order(&off), "[b]");
            let (back, lost) = follow_lost(off, lost, false, &[], &list, None);
            assert_eq!((playing_order(&back), lost), (expected.to_string(), None), "copy {playing}");
            assert_eq!(back.origins, [Some(0), Some(1), Some(2), Some(3), Some(4)], "copy {playing}");
            // Taken off again after the Undo, and put back again.
            let (off, lost) = follow_lost(back, None, false, &list, &[], None);
            let (back, _) = follow_lost(off, lost, false, &[], &list, None);
            assert_eq!(playing_order(&back), expected, "copy {playing}, a second time");
            // Only the song that plays taken off after the Undo, and put back.
            let (off, lost) = follow_lost(back, None, false, &list, &list.iter().enumerate().filter(|&(at, _)| at != playing).map(|(_, id)| *id).collect::<Vec<_>>(), None);
            let (back, _) = follow_lost(off, lost, false, &list.iter().enumerate().filter(|&(at, _)| at != playing).map(|(_, id)| *id).collect::<Vec<_>>(), &list, None);
            assert_eq!(playing_order(&back), expected, "copy {playing}, alone");
            // Taken off with the songs around it (both copies), and put back.
            let (off, lost) = follow_lost(back, None, false, &list, &["a", "d"], None);
            let (back, _) = follow_lost(off, lost, false, &["a", "d"], &list, None);
            assert_eq!(playing_order(&back), expected, "copy {playing}, with both copies");
        }
        // Where it can't be told which copy plays (fewer copies come back than stood before it),
        // the queue stays as it was: no copy of the song that plays joins it.
        let (off, lost) = follow_lost(lineup(&list, 3), None, false, &list, &[], None);
        let (back, _) = follow_lost(off, lost, false, &[], &["a", "b", "c", "d"], None);
        assert_eq!(playing_order(&back), "[b] a c d");
    }

    /// C102 fix round 2, must-fix 3: "c" moved above "b" in the queue and played, taken off its
    /// list, then "d" moved above "b" in the queue, then the list put back (Ctrl+Z). The song
    /// that plays can't take its place back, so the queue keeps its order and its cursor (the
    /// person's move stands), and the song that plays is not listed again. (On 35f67522:
    /// "a [c] b d", the move undone.) Then a next change to the list acts on the right songs.
    #[test]
    fn a_queue_moved_by_hand_keeps_its_order_when_the_playing_song_cannot_take_its_place_back() {
        let list = ["a", "b", "c", "d"];
        let mut queue = lineup(&list, 1);
        queue.order = vec![0, 2, 1, 3];
        let (mut off, lost) = follow_lost(queue, None, false, &list, &["a", "b", "d"], None);
        assert_eq!(playing_order(&off), "a [c] b d");
        // "d" moved above "b" in the queue.
        off.order = vec![0, 1, 3, 2];
        assert_eq!(playing_order(&off), "a [c] d b");
        let (back, lost) = follow_lost(off.clone(), lost, false, &["a", "b", "d"], &list, None);
        assert_eq!(playing_order(&back), "a [c] d b");
        // Each song's place on the list is where it is on the list now.
        let places: Vec<(String, Option<usize>)> = back.order.iter().map(|&entry| (back.songs[entry].id.clone(), back.origins[entry])).collect();
        assert_eq!(places, [("a".into(), Some(0)), ("c".into(), None), ("d".into(), Some(3)), ("b".into(), Some(1))]);
        // The next change: "b" taken off the list leaves the queue; nothing else does.
        let (after, lost) = follow_lost(back.clone(), lost, false, &list, &["a", "c", "d"], None);
        assert_eq!(playing_order(&after), "a [c] d");
        // Or "d" taken off.
        let (after, _) = follow_lost(back, lost, false, &list, &["a", "b", "c"], None);
        assert_eq!(playing_order(&after), "a [c] b");
        // Other songs the same Undo brings back are to come again, just after the song before
        // them on the list. "c" moved above "b" and playing; "c" and "e" taken off; "d" moved
        // above "b"; both put back.
        let list = ["a", "b", "c", "d", "e"];
        let mut queue = lineup(&list, 1);
        queue.order = vec![0, 2, 1, 3, 4];
        let (mut off, lost) = follow_lost(queue, None, false, &list, &["a", "b", "d"], None);
        assert_eq!(playing_order(&off), "a [c] b d");
        off.order = vec![0, 1, 3, 2];
        let (back, lost) = follow_lost(off, lost, false, &["a", "b", "d"], &list, None);
        assert_eq!(playing_order(&back), "a [c] d e b");
        // The next change: "e" taken off leaves the queue, and only "e".
        let (after, _) = follow_lost(back, lost, false, &list, &["a", "b", "c", "d"], None);
        assert_eq!(after.songs.len(), 4);
        assert!(!after.songs.iter().any(|song| song.id == "e"));
        assert_eq!(after.songs[after.order[after.cursor]].id, "c");
    }

    #[test]
    fn step_online_matches_order_without_consulting_availability() {
        let never = |_: usize| -> bool { panic!("online step must not ask can_play") };
        assert_eq!(step(0, 0, 0, false, Step::Auto, never), StepOutcome::End);
        assert_eq!(step(3, 0, 0, false, Step::Auto, never), StepOutcome::Play(1));
        assert_eq!(step(3, 2, 0, false, Step::Auto, never), StepOutcome::End);
        assert_eq!(step(3, 2, 1, false, Step::Auto, never), StepOutcome::Play(0));
        assert_eq!(step(3, 1, 2, false, Step::Auto, never), StepOutcome::Play(1));
        assert_eq!(step(3, 0, 0, false, Step::Next, never), StepOutcome::Play(1));
        assert_eq!(step(3, 2, 0, false, Step::Next, never), StepOutcome::WrapPaused(0));
        assert_eq!(step(3, 2, 1, false, Step::Next, never), StepOutcome::Play(0));
        assert_eq!(step(3, 2, 2, false, Step::Next, never), StepOutcome::Play(0));
        assert_eq!(step(3, 0, 0, false, Step::Previous, never), StepOutcome::End);
        assert_eq!(step(3, 2, 0, false, Step::Previous, never), StepOutcome::Play(1));
    }

    #[test]
    fn step_offline_skips_unplayable_and_handles_repeat_and_blocked() {
        let here = |flags: &'static [bool]| move |at: usize| flags[at];

        // [here, away, here]: Auto, Next and Previous skip the middle entry.
        assert_eq!(step(3, 0, 0, true, Step::Auto, here(&[true, false, true])), StepOutcome::Play(2));
        assert_eq!(step(3, 0, 0, true, Step::Next, here(&[true, false, true])), StepOutcome::Play(2));
        assert_eq!(step(3, 2, 0, true, Step::Previous, here(&[true, false, true])), StepOutcome::Play(0));
        // Ordinary end of queue at the last entry is End, not Blocked.
        assert_eq!(step(3, 2, 0, true, Step::Auto, here(&[true, false, true])), StepOutcome::End);
        assert_eq!(step(3, 2, 0, true, Step::Next, here(&[true, false, true])), StepOutcome::WrapPaused(0));
        // Past the end on Next with repeat off skips an unplayable first entry when parking paused.
        assert_eq!(step(2, 1, 0, true, Step::Next, here(&[false, true])), StepOutcome::WrapPaused(1));

        // [here, away]: nothing playable ahead -> Blocked(1).
        assert_eq!(step(2, 0, 0, true, Step::Auto, here(&[true, false])), StepOutcome::Blocked(1));
        assert_eq!(step(2, 0, 0, true, Step::Next, here(&[true, false])), StepOutcome::Blocked(1));
        // [away, here]: nothing playable behind -> Blocked(0).
        assert_eq!(step(2, 1, 0, true, Step::Previous, here(&[false, true])), StepOutcome::Blocked(0));

        // Repeat one stays on its song if playable, blocks if not; manual Next still advances.
        assert_eq!(step(3, 0, 2, true, Step::Auto, here(&[true, false, true])), StepOutcome::Play(0));
        assert_eq!(step(3, 0, 2, true, Step::Auto, here(&[false, true, true])), StepOutcome::Blocked(0));
        assert_eq!(step(3, 0, 2, true, Step::Next, here(&[true, false, true])), StepOutcome::Play(2));

        // Repeat all wraps once at most, never forever.
        assert_eq!(step(2, 0, 1, true, Step::Auto, here(&[true, false])), StepOutcome::Play(0));
        let mut seen = Vec::new();
        let outcome = step(3, 1, 1, true, Step::Auto, |at| {
            seen.push(at);
            false
        });
        assert_eq!(outcome, StepOutcome::Blocked(2));
        assert_eq!(seen, vec![2, 0, 1], "repeat-all checks each entry once at most");
    }

    /// WIN-JAM-BEFORE-ON 2: a press is refused where there is something to go to, none of it can
    /// play, and nothing plays that the press would leave.
    #[test]
    fn a_press_is_refused_only_where_nothing_changes() {
        for (outcome, playing, refused) in [
            (StepOutcome::Blocked(1), false, true),
            (StepOutcome::Blocked(1), true, false),
            (StepOutcome::Play(1), false, false),
            (StepOutcome::WrapPaused(0), false, false),
            (StepOutcome::End, false, false),
        ] {
            assert_eq!(outcome.is_refused(playing), refused, "{outcome:?}, playing: {playing}");
        }
        // Paused on the first of two, the other not here: refused; with it here, or online, not.
        for (offline, other_here, refused) in [(true, false, true), (true, true, false), (false, false, false)] {
            assert_eq!(step(2, 0, 0, offline, Step::Next, |at| at == 0 || other_here).is_refused(false), refused);
        }
    }
}
