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
    /// the page had been pressed (C102). A queue that is there but can't be used just now
    /// ([`QueueForMoves::Held`]) keeps the keys, and the move does nothing (C102 fix round 1).
    /// `page_has_list`: the page is one with songs to move through.
    pub fn before_a_move(self, queue: QueueForMoves, page_has_list: bool) -> Keys {
        if self.in_queue && queue == QueueForMoves::Nothing && page_has_list { self.after(Pressed::Page) } else { self }
    }
}

/// What the queue has for a key that moves, for [`Keys::before_a_move`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueForMoves {
    /// Songs coming that the keys can take.
    Rows,
    /// Nothing to move through: its last song plays, or "Recently played" is shown.
    Nothing,
    /// There, but not usable just now: another device's queue while that device is away or
    /// its rows are awaited, or a panel (Connect, a Jam) over it. Its rows may be painted dimmed.
    Held,
}

/// A key as the window names it, for [`past_a_menu`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Named {
    Escape,
    Space,
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    /// Any other: a letter, Delete, F6, F5, ...
    Other,
}

/// Whether a key pressed while one of the window's menus is open goes past it (C102). The menu
/// has its own keys first (the arrows, Tab, Return, and Space once an entry is chosen); Escape
/// puts it away; the player's own keys reach the player, as C100 left them: Space, Left and
/// Right (back or on a few seconds), and the arrows with Ctrl (the song before or after, the
/// volume). Any other key would act on what is behind the menu, so it waits until the menu is
/// put away.
pub fn past_a_menu(key: Named, control: bool, alt: bool) -> bool {
    match key {
        Named::Escape => true,
        _ if alt => false,
        Named::Space | Named::Left | Named::Right => true,
        Named::Up | Named::Down => control,
        Named::PageUp | Named::PageDown | Named::Home | Named::End | Named::Other => false,
    }
}

/// How far an arrow moves a notice's words: about two of their lines.
pub const NOTICE_LINE: f32 = 40.0;

/// Where a notice's words stand after a key (C102): `top` is how far down they are scrolled,
/// `shown` how much of them is in view and `whole` how tall they are, all in the window's
/// points. The arrows move them by about two lines, Page Up and Down by what is in view less
/// that, Home and End to the top and to the end; never past either. Any other key leaves them
/// where they are.
pub fn notice_scrolled(key: Named, top: f32, shown: f32, whole: f32) -> f32 {
    let end = (whole - shown).max(0.0);
    let page = (shown - NOTICE_LINE).max(NOTICE_LINE);
    let to = match key {
        Named::Down => top + NOTICE_LINE,
        Named::Up => top - NOTICE_LINE,
        Named::PageDown => top + page,
        Named::PageUp => top - page,
        Named::Home => 0.0,
        Named::End => end,
        _ => return top,
    };
    to.clamp(0.0, end)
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
/// the keyboard's, counted from the song after it. `deleted`: the song Delete was pressed on,
/// here, since the queue was last shown. It counts for that song only: if no answer came (the
/// other device went away) and the keyboard has moved on, a later change does not keep its
/// place for another song (C102).
pub fn stands<T: PartialEq>(was: &[T], is: &[T], place: usize, deleted: Option<&T>) -> Stands {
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
    if deleted == Some(song) && was.first() == is.first() { Stands::Kept } else { Stands::Gone }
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
        use QueueForMoves::*;
        let (page, queue) = (Keys { in_queue: false, row: Some(3) }, Keys { in_queue: true, row: Some(3) });
        // Nothing coming, or "Recently played" shown: to the page, the row kept for Tab / F6.
        assert_eq!(queue.before_a_move(Nothing, true), page);
        assert_eq!(Keys { in_queue: true, row: None }.before_a_move(Nothing, true), Keys { in_queue: false, row: None });
        // Songs to move through: the queue's, as before.
        assert_eq!(queue.before_a_move(Rows, true), queue);
        // A page with no list to move in: nothing changes.
        assert_eq!(queue.before_a_move(Nothing, false), queue);
        // The page's already: it stays so.
        for rows in [Rows, Nothing, Held] {
            for list in [true, false] { assert_eq!(page.before_a_move(rows, list), page); }
        }
    }

    /// C102 fix round 1: a queue that is there but can't be used just now (another device's,
    /// painted dimmed while that device sleeps or its rows are awaited) keeps the keys: the
    /// move does nothing, as on C101, so a Delete after it takes nothing from the page.
    #[test]
    fn a_move_in_a_queue_held_just_now_stays_the_queue_s() {
        for keys in [Keys { in_queue: true, row: Some(2) }, Keys { in_queue: true, row: None }] {
            for list in [true, false] {
                assert_eq!(keys.before_a_move(QueueForMoves::Held, list), keys);
            }
        }
    }

    /// C102 item 5: with a menu open, only Escape and the player's own keys go past it.
    #[test]
    fn with_a_menu_open_only_escape_and_the_player_s_keys_go_past_it() {
        use Named::*;
        // (key, Ctrl, Alt) → goes past.
        for (key, control, alt, past) in [
            (Escape, false, false, true),
            (Space, false, false, true),
            (Left, false, false, true),
            (Right, false, false, true),
            (Left, true, false, true),
            (Right, true, false, true),
            (Up, true, false, true),
            (Down, true, false, true),
            // Behind it: the page's or the queue's row, back and forward, moving a song.
            (Up, false, false, false),
            (Down, false, false, false),
            (Left, false, true, false),
            (Right, false, true, false),
            (Up, false, true, false),
            (Down, false, true, false),
            // F6, M, Delete, Page Down, Ctrl+A, Ctrl+F, F5 and the rest.
            (PageDown, false, false, false),
            (PageUp, false, false, false),
            (Home, false, false, false),
            (End, false, false, false),
            (Other, false, false, false),
            (Other, true, false, false),
            (Other, false, true, false),
        ] {
            assert_eq!(past_a_menu(key, control, alt), past, "{key:?} Ctrl {control} Alt {alt}");
        }
    }

    /// C102 item 7: the keys scroll a long notice's words, never past the top or the end.
    #[test]
    fn the_keys_scroll_a_notice_s_words_to_its_end_and_back() {
        use Named::*;
        // 1000 points of words, 300 in view: the end is at 700.
        let at = |key, top| notice_scrolled(key, top, 300.0, 1000.0);
        assert_eq!((at(Down, 0.0), at(Up, 80.0), at(PageDown, 0.0), at(PageUp, 520.0)), (40.0, 40.0, 260.0, 260.0));
        assert_eq!((at(End, 0.0), at(Home, 700.0)), (700.0, 0.0));
        assert_eq!((at(Down, 690.0), at(PageDown, 600.0), at(Up, 10.0), at(PageUp, 100.0)), (700.0, 700.0, 0.0, 0.0), "never past either");
        // Other keys leave them; words that fit move for none.
        for key in [Escape, Space, Left, Right, Other] { assert_eq!(at(key, 123.0), 123.0, "{key:?}"); }
        for key in [Down, PageDown, End] { assert_eq!(notice_scrolled(key, 0.0, 300.0, 200.0), 0.0, "{key:?}"); }
        // A tiny view still moves by a line a page.
        assert_eq!(notice_scrolled(PageDown, 0.0, 30.0, 1000.0), NOTICE_LINE);
    }

    fn now(was: &str, is: &str, song: char) -> Option<char> {
        let (was, is): (Vec<char>, Vec<char>) = (was.chars().collect(), is.chars().collect());
        let place = was.iter().position(|&one| one == song).unwrap() - 1;
        match stands(&was, &is, place, None) {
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
            let was: Vec<char> = was.chars().collect();
            super::stands(&was, &is.chars().collect::<Vec<_>>(), place, was.get(place + 1))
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

    /// C102 item 8: Delete was pressed on another song, and no answer came: the keyboard has
    /// moved on since, and its own song went otherwise.
    #[test]
    fn a_delete_counts_for_the_song_it_was_pressed_on_only() {
        let (was, is): (Vec<char>, Vec<char>) = ("PABCDE".chars().collect(), "PABDE".chars().collect());
        assert_eq!(stands(&was, &is, 2, Some(&'C')), Stands::Kept);
        assert_eq!(stands(&was, &is, 2, Some(&'B')), Stands::Gone, "Delete was on B, the keyboard is on C");
        assert_eq!(stands(&was, &is, 2, Some(&'X')), Stands::Gone);
    }

    /// Nobody here chose what comes to its place.
    #[test]
    fn a_song_gone_in_any_other_way_leaves_the_keyboard_on_no_row() {
        assert_eq!(now("PABCDE", "PABDE", 'C'), None, "taken out on another device");
        assert_eq!(now("PABCDE", "P", 'C'), None, "the queue was cleared");
        assert_eq!(now("PABCDE", "PDE", 'C'), None, "shuffle was switched off: it lies before the song that plays");
        assert_eq!(stands::<char>(&[], &['P', 'A'], 0, None), Stands::Gone, "nothing was in it");
    }

    #[test]
    fn the_heading_takes_a_row_only_between_the_two_parts() {
        assert_eq!([0, 1, 2, 3].map(|place| row_of(place, 2, 4)), [0, 1, 3, 4]);
        assert_eq!([0, 1].map(|place| row_of(place, 0, 2)), [0, 1]);
        assert_eq!([0, 1].map(|place| row_of(place, 2, 2)), [0, 1], "nothing after those queued by hand");
    }
}
