//! Which of the Windows app's two lists the keyboard is for, the page's or the queue's, and
//! which row of the queue it is on (C101). The app says where the mouse was pressed and what
//! the queue was and is; this says where that leaves the keyboard. A row is never given to a
//! key that the person did not choose, by a press or by a key.

/// Where the mouse was pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pressed {
    /// In the queue's panel. (On one of its rows: the row then takes the keyboard itself.)
    Queue,
    /// On the page, or on the sidebar that opens pages.
    Page,
    /// Anywhere else: the player bar, the title bar, a message, a menu, another panel.
    Elsewhere,
}

/// Where the keyboard is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keys {
    /// The arrows, Return and Delete are for the queue, and not for the page's list.
    pub in_queue: bool,
    /// The queue's row under them; none after a press beside the rows.
    pub row: Option<usize>,
}

impl Keys {
    /// The keys are for the list that was pressed last.
    pub fn after(self, pressed: Pressed) -> Keys {
        match pressed {
            Pressed::Queue => Keys { in_queue: true, row: None },
            // (The row stays, for the key that goes back to the queue.)
            Pressed::Page => Keys { in_queue: false, ..self },
            Pressed::Elsewhere => self,
        }
    }

    /// A key that moves through a list (an arrow, Page Up or Down, Home, End) is about to
    /// come. While the keys are the queue's but it has nothing to move through (its last song
    /// plays, or "Recently played" is shown), it is the page's, and the keys go with it, as if
    /// the page had been pressed (C102). `queue_has_rows`: the queue has songs coming that the
    /// keys can take; `page_has_list`: the page is one with songs to move through.
    pub fn before_a_move(self, queue_has_rows: bool, page_has_list: bool) -> Keys {
        if self.in_queue && !queue_has_rows && page_has_list { self.after(Pressed::Page) } else { self }
    }
}

/// What became of the keyboard's song when the queue changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stands {
    /// Delete took it out: the keyboard keeps its place in the list, for the next one.
    Kept,
    /// It is here now, counted from the song after the one that plays.
    At(usize),
    /// It plays, or has played, or something else took it out: the keyboard is on no row.
    Gone,
}

/// `was` and `is` are the queue before and after, each from the song that plays; `place` is
/// the keyboard's, counted from the song after it. `deleted`: Delete was pressed on it, here.
pub fn stands<T: PartialEq>(was: &[T], is: &[T], place: usize, deleted: bool) -> Stands {
    // (Counted from the song that plays, as the lists are.)
    let at = place + 1;
    if at >= was.len() { return Stands::Gone; }
    let now = |at: usize| at.checked_sub(1).map_or(Stands::Gone, Stands::At);
    let shorter = was.len().min(is.len());
    let before = (0..shorter).take_while(|&i| was[i] == is[i]).count();
    if at < before { return now(at); }
    let after = (1..=shorter - before).take_while(|&i| was[was.len() - i] == is[is.len() - i]).count();
    if at >= was.len() - after { return now(at + is.len() - was.len()); }
    // In the part that changed: put elsewhere in it, or not there any more. (With the same song
    // twice in it there is no telling which is which.)
    let song = &was[at];
    if was[before..was.len() - after].iter().filter(|one| *one == song).count() == 1 {
        let mut found = (before..is.len() - after).filter(|&i| is[i] == *song);
        if let (Some(at), None) = (found.next(), found.next()) { return now(at); }
    }
    if deleted && was.first() == is.first() { Stands::Kept } else { Stands::Gone }
}

/// The row of the panel that shows `place`: the heading before the rest of the list (after the
/// `ahead` songs queued by hand, when there are some and it is not at the end) takes a row.
pub fn row_of(place: usize, ahead: usize, songs: usize) -> usize {
    if ahead > 0 && ahead < songs && place >= ahead { place + 1 } else { place }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_keys_are_for_the_list_that_was_pressed_last() {
        let (page, queue) = (Keys { in_queue: false, row: Some(3) }, Keys { in_queue: true, row: Some(3) });
        for keys in [page, queue] {
            // Beside the rows: the queue has them, on no row, so that Delete takes nothing.
            assert_eq!(keys.after(Pressed::Queue), Keys { in_queue: true, row: None });
            // (The row is kept for the key that flips back.)
            assert_eq!(keys.after(Pressed::Page), page);
            assert_eq!(keys.after(Pressed::Elsewhere), keys);
        }
    }

    /// C102 item 4: with nothing in the queue for them, a key that moves is the page's.
    #[test]
    fn a_move_with_nothing_in_the_queue_for_it_is_the_page_s() {
        let (page, queue) = (Keys { in_queue: false, row: Some(3) }, Keys { in_queue: true, row: Some(3) });
        // Nothing coming, or "Recently played" shown: to the page, the row kept for Tab / F6.
        assert_eq!(queue.before_a_move(false, true), page);
        assert_eq!(Keys { in_queue: true, row: None }.before_a_move(false, true), Keys { in_queue: false, row: None });
        // Songs to move through: the queue's, as before.
        assert_eq!(queue.before_a_move(true, true), queue);
        // A page with no list to move in: nothing changes.
        assert_eq!(queue.before_a_move(false, false), queue);
        // The page's already: it stays so.
        for (rows, list) in [(true, true), (false, true), (true, false), (false, false)] {
            assert_eq!(page.before_a_move(rows, list), page);
        }
    }

    fn now(was: &str, is: &str, song: char) -> Option<char> {
        let (was, is): (Vec<char>, Vec<char>) = (was.chars().collect(), is.chars().collect());
        let place = was.iter().position(|&one| one == song).unwrap() - 1;
        match stands(&was, &is, place, false) {
            Stands::Kept => is.get(place + 1).copied(),
            Stands::At(place) => Some(is[place + 1]),
            Stands::Gone => None,
        }
    }

    /// The first letter plays; the rest is what comes.
    #[test]
    fn the_keyboard_stays_on_its_song_when_the_queue_moves() {
        for (what, is) in [
            ("the next song came on", "ABCDE"),
            ("two were skipped", "BCDE"),
            ("back to the song before", "OPABCDE"),
            ("one was queued in front", "PXABCDE"),
            ("one was added at the end", "PABCDEF"),
            ("one above it was taken out", "PACDE"),
            ("one below it was taken out", "PABCD"),
            ("shuffled", "PEACDB"),
            ("a song queued by hand was jumped to past it", "EPABCD"),
        ] {
            assert_eq!(now("PABCDE", is, 'C'), Some('C'), "{what}");
        }
    }

    #[test]
    fn a_song_that_plays_or_has_played_leaves_the_keyboard_on_no_row() {
        assert_eq!(now("PABCDE", "CDE", 'C'), None, "it plays");
        assert_eq!(now("PABCDE", "CABDE", 'C'), None, "it was jumped to from among those queued by hand");
        assert_eq!(now("PABCDE", "DE", 'C'), None, "it was skipped past");
        assert_eq!(now("PABCDE", "VWXYZ", 'C'), None, "another list was started");
    }

    /// With Delete, pressed here, the keyboard keeps its place, for the next one.
    #[test]
    fn a_song_deleted_here_leaves_the_keyboard_where_it_was() {
        let stands = |was: &str, is: &str, place| {
            super::stands(&was.chars().collect::<Vec<_>>(), &is.chars().collect::<Vec<_>>(), place, true)
        };
        assert_eq!(stands("PABCDE", "PABDE", 2), Stands::Kept);
        assert_eq!(stands("PABCDE", "PABCD", 4), Stands::Kept, "the last: the window puts it on the one before");
        assert_eq!(stands("PA", "P", 0), Stands::Kept);
        // The same song further down is another row.
        assert_eq!(stands("PABA", "PBA", 0), Stands::Kept);
        // Not for another song than the one deleted, nor once another plays.
        assert_eq!(stands("PABCDE", "PACDE", 2), Stands::At(1));
        assert_eq!(stands("PABCDE", "ABDE", 2), Stands::Gone);
    }

    /// Nobody here chose what comes to its place.
    #[test]
    fn a_song_gone_in_any_other_way_leaves_the_keyboard_on_no_row() {
        assert_eq!(now("PABCDE", "PABDE", 'C'), None, "taken out on another device");
        assert_eq!(now("PABCDE", "P", 'C'), None, "the queue was cleared");
        assert_eq!(now("PABCDE", "PDE", 'C'), None, "shuffle was switched off: it lies before the song that plays");
        assert_eq!(stands::<char>(&[], &['P', 'A'], 0, false), Stands::Gone, "nothing was in it");
    }

    #[test]
    fn the_heading_takes_a_row_only_between_the_two_parts() {
        assert_eq!([0, 1, 2, 3].map(|place| row_of(place, 2, 4)), [0, 1, 3, 4]);
        assert_eq!([0, 1].map(|place| row_of(place, 0, 2)), [0, 1]);
        assert_eq!([0, 1].map(|place| row_of(place, 2, 2)), [0, 1], "nothing after those queued by hand");
    }
}
