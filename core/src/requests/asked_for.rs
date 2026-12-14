//! "Asked for" on the Requests page: what its rows are, in which order, and when what is
//! still to arrive is read again (C98).
//!
//! Two answers make a row. The history says who asked for what and when, and comes at once
//! from the server's own records. What is still to arrive comes from Lidarr, which can take
//! many seconds. The history alone decides the order, so a row stays where it is when its
//! progress comes, and a new request is the first row however far it is.

use std::collections::{HashMap, HashSet};

use crate::asked::Asked;
use crate::nexus::requests::PendingView;

/// A row of "Asked for".
#[derive(Clone)]
pub enum AskedRow {
    /// Asked for, with nothing known of how far it is.
    Asked(Asked),
    /// On Lidarr's list: being looked for, or on its way.
    Coming(PendingView),
}

impl AskedRow {
    pub fn album(&self) -> &str {
        match self {
            Self::Asked(row) => &row.album,
            Self::Coming(row) => row.album.as_str(),
        }
    }
}

/// The rows, the newest request first: the history's own order (the server gives it newest
/// first). What Lidarr is still to get that this person did not ask for comes after, in
/// Lidarr's order. An album that is in the library already is a row for as long as Lidarr
/// still lacks some of it.
pub fn asked_rows(history: &[Asked], pending: &[PendingView]) -> Vec<AskedRow> {
    let mut coming: HashMap<&str, &PendingView> = pending.iter().map(|row| (row.album.as_str(), row)).collect();
    let mut rows: Vec<AskedRow> = history.iter().filter_map(|asked| match coming.remove(asked.album.as_str()) {
        Some(row) => Some(AskedRow::Coming(row.clone())),
        None => (asked.arrived == 0).then(|| AskedRow::Asked(asked.clone())),
    }).collect();
    rows.extend(pending.iter().filter(|row| coming.remove(row.album.as_str()).is_some()).cloned().map(AskedRow::Coming));
    rows
}

/// What the app does after an answer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[must_use]
pub struct Then {
    /// Draw the page from [`AskedFor`] as it now is.
    pub draw: bool,
    /// Read what is still to arrive.
    pub read: bool,
}

/// What an open Requests page knows, and whether it is reading.
///
/// Whatever happens (a request confirmed, a download moving, half a minute gone) the app reads
/// the history, which costs the server nothing. What is still to arrive is read **one at a
/// time**: while one read is out, whatever happens only makes sure that one more follows it.
/// With a slow Lidarr each thing that happened had a read of its own, three at once, and they
/// held the places that "is it done?" was waiting for.
#[derive(Default)]
pub struct AskedFor {
    /// The connection all of this is of. Another's rows give no right to remove anything.
    connection: u64,
    /// The last read of the history begun, and the one `history` is from.
    begun: u64,
    from: u64,
    history: Vec<Asked>,
    /// Whether the history has been read since the page was opened.
    opened: bool,
    /// `None` until the first answer since the page was opened.
    pending: Option<Vec<PendingView>>,
    /// Why the last read of what is still to arrive had no answer.
    words: String,
    reading: bool,
    again: bool,
    /// Taken off the list since the read that is out began: its answer may still have them.
    gone: HashSet<String>,
}

impl AskedFor {
    /// The page is opened: it starts from what is read from now on. A read still out from an
    /// earlier visit is this visit's too.
    pub fn open(&mut self) {
        self.opened = false;
        self.pending = None;
        self.words.clear();
    }

    /// Something happened, or it is time: the history is to be read, under this number.
    pub fn ask(&mut self, connection: u64) -> u64 {
        if connection != self.connection {
            *self = Self { connection, begun: self.begun, from: self.begun, ..Self::default() };
        }
        self.begun += 1;
        self.begun
    }

    /// The history as read under `number`.
    pub fn history(&mut self, connection: u64, number: u64, rows: Vec<Asked>) -> Then {
        if self.late(connection, number) {
            return Then::default();
        }
        self.from = number;
        let now: HashSet<&str> = rows.iter().map(|row| row.album.as_str()).collect();
        self.gone.retain(|album| !now.contains(album.as_str()));
        self.gone.extend(self.history.iter().filter(|row| !now.contains(row.album.as_str())).map(|row| row.album.clone()));
        if let Some(pending) = self.pending.as_mut() {
            pending.retain(|row| !self.gone.contains(row.album.as_str()));
        }
        self.history = rows;
        self.opened = true;
        let read = !self.reading;
        self.again = !read;
        if read {
            self.read_begins();
        }
        Then { draw: true, read }
    }

    /// The history could not be read under `number`. Whether to say so.
    pub fn failed(&self, connection: u64, number: u64) -> bool {
        !self.late(connection, number)
    }

    /// Whether a newer history has answered already, or this one is another connection's.
    fn late(&self, connection: u64, number: u64) -> bool {
        connection != self.connection || number <= self.from
    }

    /// What is still to arrive, or why it could not be read. `open`: the page is on screen.
    pub fn pending(&mut self, connection: u64, answer: Result<Vec<PendingView>, String>, open: bool) -> Then {
        if connection != self.connection {
            return Then::default();
        }
        let (mut rows, words) = match answer {
            Ok(rows) => (rows, String::new()),
            Err(words) => (Vec::new(), words),
        };
        rows.retain(|row| !self.gone.contains(row.album.as_str()));
        (self.pending, self.words) = (Some(rows), words);
        self.reading = false;
        let read = std::mem::take(&mut self.again) && open;
        if read {
            self.read_begins();
        }
        Then { draw: self.opened, read }
    }

    fn read_begins(&mut self) {
        self.reading = true;
        self.gone.clear();
    }

    /// The albums asked for that have arrived, with nothing of them still to come.
    pub fn arrived(&self) -> impl Iterator<Item = &Asked> {
        let pending: HashSet<&str> = self.pending.iter().flatten().map(|row| row.album.as_str()).collect();
        self.history.iter().filter(move |row| row.arrived != 0 && !pending.contains(row.album.as_str()))
    }

    pub fn rows(&self) -> Vec<AskedRow> {
        asked_rows(&self.history, self.pending.as_deref().unwrap_or_default())
    }

    /// The first answer about what is still to arrive is waited for.
    pub fn checking(&self) -> bool {
        self.pending.is_none()
    }

    pub fn words(&self) -> &str {
        &self.words
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nexus::requests::{LidarrNumber, MusicBrainzId};

    fn id(n: i64) -> MusicBrainzId {
        MusicBrainzId::new(&format!("c9800000-0000-4000-a000-{n:012}")).unwrap()
    }

    fn asked(n: i64) -> Asked {
        Asked { album: id(n).into(), title: format!("Album {n}"), at: n, ..Asked::default() }
    }

    fn coming(n: i64, progress: Option<u8>) -> PendingView {
        PendingView { id: LidarrNumber::new(n).unwrap(), album: id(n), title: format!("Album {n}"), artist: "Made up".into(), removable: true, progress }
    }

    fn shown(rows: &[AskedRow]) -> String {
        rows.iter().map(|row| match row {
            AskedRow::Asked(row) => format!("{} asked", row.at),
            AskedRow::Coming(row) => match row.progress {
                Some(percent) => format!("{} {percent}%", row.id.get()),
                None => format!("{} looked for", row.id.get()),
            },
        }).collect::<Vec<_>>().join(", ")
    }

    const BOTH: Then = Then { draw: true, read: true };
    const DRAW: Then = Then { draw: true, read: false };

    #[test]
    fn the_newest_request_is_the_first_row_however_far_it_is() {
        let history = [asked(3), asked(2), asked(1)];
        for (pending, rows) in [
            (vec![], "3 asked, 2 asked, 1 asked"),
            (vec![coming(3, None)], "3 looked for, 2 asked, 1 asked"),
            (vec![coming(1, Some(80)), coming(3, Some(5))], "3 5%, 2 asked, 1 80%"),
            // What somebody else asked for has no time of this person's: after their own.
            (vec![coming(9, None), coming(2, None), coming(8, Some(4))], "3 asked, 2 looked for, 1 asked, 9 looked for, 8 4%"),
        ] {
            assert_eq!(shown(&asked_rows(&history, &pending)), rows);
        }
    }

    #[test]
    fn what_arrived_is_a_row_only_while_some_of_it_is_still_to_come() {
        let history = [asked(3), Asked { arrived: 5, ..asked(2) }, asked(1)];
        assert_eq!(shown(&asked_rows(&history, &[coming(2, Some(90))])), "3 asked, 2 90%, 1 asked");
        let mut page = AskedFor::default();
        let number = page.ask(7);
        assert_eq!(page.history(7, number, history.to_vec()), BOTH);
        assert_eq!((shown(&page.rows()).as_str(), page.arrived().count()), ("3 asked, 1 asked", 1));
        assert_eq!(page.pending(7, Ok(vec![coming(2, Some(90))]), true), DRAW);
        assert_eq!((shown(&page.rows()).as_str(), page.arrived().count()), ("3 asked, 2 90%, 1 asked", 0));
    }

    /// A request confirmed while the page is open: its row is the first at once, the others
    /// keep their progress and their places, and it stays the first as it gets its own.
    #[test]
    fn a_request_just_confirmed_is_the_first_row_at_once_and_stays_it() {
        let mut page = AskedFor::default();
        let number = page.ask(7);
        let _ = page.history(7, number, vec![asked(2), asked(1)]);
        let _ = page.pending(7, Ok(vec![coming(1, Some(40)), coming(2, None)]), true);
        assert_eq!(shown(&page.rows()), "2 looked for, 1 40%");

        let number = page.ask(7);
        assert_eq!(page.history(7, number, vec![asked(3), asked(2), asked(1)]), BOTH);
        assert!(!page.checking());
        assert_eq!(shown(&page.rows()), "3 asked, 2 looked for, 1 40%");
        assert_eq!(page.pending(7, Ok(vec![coming(1, Some(41)), coming(2, None), coming(3, None)]), true), DRAW);
        assert_eq!(shown(&page.rows()), "3 looked for, 2 looked for, 1 41%");
    }

    #[test]
    fn one_read_is_out_at_a_time_and_one_more_follows_whatever_happened_meanwhile() {
        let mut page = AskedFor::default();
        let mut reads = 0;
        for _ in 0..3 {
            let number = page.ask(7);
            reads += usize::from(page.history(7, number, vec![asked(1)]).read);
        }
        assert_eq!(reads, 1, "three things happened, one read is out");
        assert_eq!(page.pending(7, Ok(vec![coming(1, None)]), true), BOTH, "and one more for all of them");
        assert_eq!(page.pending(7, Ok(vec![coming(1, Some(3))]), true), DRAW, "then none");
        let number = page.ask(7);
        assert_eq!(page.history(7, number, vec![asked(1)]), BOTH);
        // Failed: said, and the next thing that happens reads again.
        assert_eq!(page.pending(7, Err("Out of reach.".into()), true), DRAW);
        assert_eq!((page.words(), shown(&page.rows()).as_str()), ("Out of reach.", "1 asked"));
        let number = page.ask(7);
        assert!(page.history(7, number, vec![asked(1)]).read);
        let _ = page.pending(7, Ok(Vec::new()), true);
        assert_eq!(page.words(), "");
    }

    #[test]
    fn the_newest_history_stays_whatever_comes_late() {
        let mut page = AskedFor::default();
        let (older, newer) = (page.ask(7), page.ask(7));
        assert_eq!(page.history(7, newer, vec![asked(2), asked(1)]), BOTH);
        assert_eq!(page.history(7, older, vec![asked(1)]), Then::default());
        assert_eq!(shown(&page.rows()), "2 asked, 1 asked");
        assert_eq!(page.pending(7, Ok(Vec::new()), true), DRAW, "no read follows for what came late");
    }

    /// A history that comes after a newer one does nothing at all: it starts no read, and what
    /// was taken off the list meanwhile stays off.
    #[test]
    fn a_history_that_comes_late_starts_nothing_and_forgets_nothing() {
        let mut page = AskedFor::default();
        let number = page.ask(7);
        let _ = page.history(7, number, vec![asked(2), asked(1)]);
        let (older, newer) = (page.ask(7), page.ask(7));
        let _ = page.history(7, newer, vec![asked(1)]);
        assert_eq!(page.history(7, older, vec![asked(2), asked(1)]), Then::default());
        assert!(page.pending(7, Ok(vec![coming(1, None), coming(2, None)]), false).draw);
        assert_eq!(shown(&page.rows()), "1 looked for");
        assert_eq!(page.history(7, older, vec![asked(2), asked(1)]), Then::default(), "nor with no read out");
    }

    /// An older read of the history that failed says nothing once a newer one has answered.
    #[test]
    fn a_failure_that_comes_late_does_not_take_the_place_of_the_list() {
        let mut page = AskedFor::default();
        let (older, newer) = (page.ask(7), page.ask(7));
        assert!(page.failed(7, older), "nothing newer is known");
        let _ = page.history(7, newer, vec![asked(1)]);
        assert!(!page.failed(7, older));
        let next = page.ask(7);
        assert!(page.failed(7, next), "the newest one is said");
        let _ = page.ask(8);
        assert!(!page.failed(7, next), "another connection's is not");
    }

    /// An album taken off the list while a read is out stays off when that read's answer, begun
    /// before, still has it. The read after it is believed.
    #[test]
    fn what_was_taken_off_does_not_come_back_with_an_older_answer() {
        let mut page = AskedFor::default();
        let number = page.ask(7);
        let _ = page.history(7, number, vec![asked(2), asked(1)]);
        let _ = page.pending(7, Ok(vec![coming(1, None), coming(2, None)]), true);
        let number = page.ask(7);
        assert!(page.history(7, number, vec![asked(2), asked(1)]).read);

        let number = page.ask(7);
        assert_eq!(page.history(7, number, vec![asked(1)]), DRAW);
        assert_eq!(shown(&page.rows()), "1 looked for");
        assert_eq!(page.pending(7, Ok(vec![coming(1, None), coming(2, None)]), true), BOTH);
        assert_eq!(shown(&page.rows()), "1 looked for");
        let _ = page.pending(7, Ok(vec![coming(1, None), coming(2, None)]), true);
        assert_eq!(shown(&page.rows()), "1 looked for, 2 looked for", "somebody else wants it too");
    }

    #[test]
    fn a_page_left_reads_no_more_and_one_opened_again_takes_the_read_still_out() {
        let mut page = AskedFor::default();
        for _ in 0..2 {
            let number = page.ask(7);
            let _ = page.history(7, number, vec![asked(1)]);
        }
        assert!(!page.pending(7, Ok(vec![coming(1, None)]), false).read, "nobody looks at it");

        let number = page.ask(7);
        assert!(page.history(7, number, vec![asked(1)]).read);
        page.open();
        assert!(page.checking(), "old progress is not shown as if it were new");
        assert_eq!(page.pending(7, Ok(vec![coming(1, Some(9))]), true), Then::default(), "no history yet: nothing to draw");
        let number = page.ask(7);
        assert_eq!(page.history(7, number, vec![asked(1)]), BOTH);
        assert_eq!(shown(&page.rows()), "1 9%");
    }

    /// Another account, or the same one let in again: nothing of the one before is shown, or
    /// gives a right to remove, and its read still out holds nothing up.
    #[test]
    fn another_connection_starts_afresh() {
        let mut page = AskedFor::default();
        let number = page.ask(7);
        let _ = page.history(7, number, vec![asked(1)]);
        let late = page.ask(7);
        let first = page.ask(8);
        assert!(page.rows().is_empty() && page.checking());
        assert_eq!(page.history(7, late, vec![asked(1)]), Then::default());
        assert_eq!(page.history(8, first, vec![asked(5)]), BOTH);
        assert_eq!(page.pending(7, Ok(vec![coming(1, None)]), true), Then::default());
        assert_eq!(shown(&page.rows()), "5 asked");
    }
}
