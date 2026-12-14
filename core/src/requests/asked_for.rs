//! "Asked for" on the Requests page: what its rows are, in which order, and when what is
//! still to arrive is read again (C98).
//!
//! Two answers make a row. The history says who asked for what and when, and comes at once
//! from the server's own records. What is still to arrive comes from Lidarr, which can take
//! many seconds. The history alone decides the order, so a row stays where it is when its
//! progress comes, and a new request is the first row however far it is.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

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

/// How long the first opening of the page waits with its lists, at most ([`AskedFor::ready`]).
pub const FIRST_WAIT: Duration = Duration::from_secs(1);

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
    /// The page was opened under it, or has learned of it since.
    known: bool,
    /// The last read of the history begun, and the one `history` is from.
    begun: u64,
    from: u64,
    history: Vec<Asked>,
    /// Whether the history has been read since the page was opened.
    opened: bool,
    /// What was still to arrive at the last answer. `None`: no answer yet, or a refusal.
    pending: Option<Vec<PendingView>>,
    /// Whether that answer came since the page was opened.
    checked: bool,
    /// The page was drawn under this connection, or could have been: the first opening is over.
    settled: bool,
    /// This opening has had its [`FIRST_WAIT`].
    waited: bool,
    /// Why the last read of what is still to arrive had no answer.
    words: String,
    reading: bool,
    again: bool,
    /// The read that is out began before [`Self::forget`]: its answer is not kept.
    void: bool,
    /// Taken off the list since the read that is out began: its answer may still have them.
    gone: HashSet<String>,
}

impl AskedFor {
    /// The page is opened, under `connection` (`None`: it is not known which, or it cannot be
    /// reached). Whether there is something to draw at once: what was last known under the same
    /// connection, to be put right by what is read from now on. Never another's. A read still
    /// out from an earlier visit is this visit's too.
    pub fn open(&mut self, connection: Option<u64>) -> bool {
        match connection {
            Some(number) if number != self.connection => self.begin(number),
            Some(_) => {}
            None => self.forget(),
        }
        (self.known, self.waited) = (connection.is_some(), false);
        self.not_new();
        self.ready()
    }

    /// The connection all of what is known is of.
    pub fn connection(&self) -> u64 {
        self.connection
    }

    /// It cannot be reached, or not be read: nothing that was known holds any longer, and what
    /// is read after it is as at a first opening, with a [`FIRST_WAIT`] of its own.
    pub fn forget(&mut self) {
        self.history.clear();
        (self.pending, self.settled, self.waited) = (None, false, false);
        self.void = self.reading;
        self.not_new();
    }

    /// Nothing of what is known was read in this visit.
    fn not_new(&mut self) {
        (self.opened, self.checked) = (false, false);
        // A refusal says nothing of what is still to arrive.
        if !self.words.is_empty() {
            (self.pending, self.words) = (None, String::new());
        }
    }

    fn begin(&mut self, connection: u64) {
        // Learning which connection it is was part of the opening; another one after it is not.
        let waited = self.waited && !self.known;
        *self = Self { connection, known: true, begun: self.begun, from: self.begun, waited, ..Self::default() };
    }

    /// [`FIRST_WAIT`] is over since the page was opened. Whether the page is to be drawn now.
    pub fn waited(&mut self) -> bool {
        let before = self.ready();
        self.waited = true;
        self.settle();
        !before && self.ready()
    }

    fn settle(&mut self) {
        self.settled |= self.waited && !self.history.is_empty();
    }

    /// Whether there is nothing to draw yet, and this opening's [`FIRST_WAIT`] is still to end.
    pub fn waits(&self) -> bool {
        !self.waited && !self.ready()
    }

    /// Whether there is a page to draw. "Arrived" stands above "Asked for", and Lidarr's first
    /// answer can take an album out of it and move all that is under it. So at the first opening
    /// the lists wait for that answer, or a refusal, or [`FIRST_WAIT`], if anything has arrived.
    pub fn ready(&self) -> bool {
        (self.pending.is_some() || !self.history.is_empty()) && (self.settled || self.arrived().next().is_none())
    }

    /// Something happened, or it is time: the history is to be read, under this number.
    pub fn ask(&mut self, connection: u64) -> u64 {
        if connection != self.connection {
            self.begin(connection);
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
        self.settle();
        let read = !self.reading;
        self.again = !read;
        if read {
            self.read_begins();
        }
        Then { draw: true, read }
    }

    /// The history could not be read under `number`. Whether to say so: then what was known
    /// before is forgotten, and nothing still out draws it over those words.
    pub fn failed(&mut self, connection: u64, number: u64) -> bool {
        let said = !self.late(connection, number);
        if said { self.forget(); }
        said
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
        let void = std::mem::take(&mut self.void);
        if !void {
            let (mut rows, words) = match answer {
                Ok(rows) => (rows, String::new()),
                Err(words) => (Vec::new(), words),
            };
            rows.retain(|row| !self.gone.contains(row.album.as_str()));
            (self.pending, self.words) = (Some(rows), words);
            (self.checked, self.settled) = (true, true);
        }
        self.reading = false;
        let read = std::mem::take(&mut self.again) && open;
        if read {
            self.read_begins();
        }
        Then { draw: self.opened && !void, read }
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

    /// The first answer of this visit about what is still to arrive is waited for.
    pub fn checking(&self) -> bool {
        !self.checked
    }

    pub fn words(&self) -> &str {
        &self.words
    }
}

/// Which rows of a list a person has chosen, and which one the keyboard is on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chosen {
    /// The row the keyboard is on.
    pub cursor: Option<usize>,
    /// Where a selection made with Shift starts.
    pub anchor: Option<usize>,
    pub rows: BTreeSet<usize>,
}

impl Chosen {
    /// The same after an update: each on the request it was on (`old` and `new` are the rows'
    /// albums), wherever its row is now. If that row has gone, the keyboard's is the nearest
    /// one below it that is still there, else the nearest above, and it is chosen if the one
    /// that went was.
    pub fn follow<S: AsRef<str>>(&self, old: &[S], new: &[S]) -> Self {
        let place = |row: usize| new.iter().position(|album| album.as_ref() == old[row].as_ref());
        let near = |row: usize| {
            if row >= old.len() { return None; }
            (row..old.len()).find_map(place).or_else(|| (0..row).rev().find_map(place))
        };
        let cursor = self.cursor.and_then(near);
        let mut rows: BTreeSet<usize> = self.rows.iter().filter(|row| **row < old.len()).filter_map(|row| place(*row)).collect();
        rows.extend(cursor.filter(|_| self.cursor.is_some_and(|row| self.rows.contains(&row))));
        Self { cursor, anchor: self.anchor.and_then(near), rows }
    }
}

/// The person's place in the rows, kept through the updates of one visit: through one that has
/// no rows at all too (it cannot be reached for a moment).
#[derive(Debug, Default)]
pub struct Place {
    rows: Vec<String>,
    chosen: Chosen,
}

impl Place {
    /// What is on screen before an update. No rows: what was there before them holds.
    pub fn before(&mut self, rows: Vec<String>, chosen: Chosen) {
        if !rows.is_empty() {
            (self.rows, self.chosen) = (rows, chosen);
        }
    }

    /// What is chosen among the rows of the update.
    pub fn after(&self, rows: &[String]) -> Chosen {
        self.chosen.follow(&self.rows, rows)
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

    fn at(cursor: usize) -> Chosen {
        Chosen { cursor: Some(cursor), anchor: Some(cursor), rows: [cursor].into() }
    }

    /// C99: going down the rows with the arrow keys, while a download moves or a request is
    /// confirmed: the keyboard stays on its request, not on its place.
    #[test]
    fn the_keyboard_stays_on_its_request_through_an_update() {
        let old = ["d", "c", "b", "a"];
        for (new, from, to) in [
            (vec!["d", "c", "b", "a"], 2, 2),
            (vec!["e", "d", "c", "b", "a"], 2, 3),
            (vec!["f", "e", "d", "c", "b", "a", "z"], 0, 2),
            (vec!["d", "b", "a"], 2, 1),
            (vec!["b", "d", "c", "a"], 2, 0),
            // Gone: the nearest below it that is still there, else the nearest above.
            (vec!["d", "c", "a"], 2, 2),
            (vec!["d", "c"], 2, 1),
            (vec!["e", "d"], 2, 1),
            (vec!["e", "d", "c", "b"], 3, 3),
        ] {
            assert_eq!(at(from).follow(&old, &new), at(to), "{from} in {new:?}");
        }
        assert_eq!(at(2).follow(&old, &["y", "z"]), Chosen::default(), "nothing of it is left");
        assert_eq!(Chosen::default().follow(&old, &old), Chosen::default(), "on no row before, on none after");
        assert_eq!(at(9).follow(&old, &old), Chosen::default());
    }

    #[test]
    fn the_place_is_kept_through_an_update_without_rows() {
        let rows = |list: &[&str]| list.iter().map(|album| album.to_string()).collect::<Vec<_>>();
        let mut place = Place::default();
        assert_eq!(place.after(&rows(&["a"])), Chosen::default());
        place.before(rows(&["c", "b", "a"]), at(1));
        assert_eq!(place.after(&[]), Chosen::default());
        place.before(Vec::new(), Chosen::default());
        assert_eq!(place.after(&rows(&["d", "c", "b", "a"])), at(2));
    }

    /// Several rows chosen with Shift or Ctrl: each with its request. One that went takes none
    /// in its place, but the row the keyboard went on to is chosen as the one before it was.
    #[test]
    fn several_rows_chosen_stay_chosen_with_their_requests() {
        let old = ["d", "c", "b", "a"];
        let chosen = Chosen { cursor: Some(2), anchor: Some(0), rows: [0, 1, 2].into() };
        assert_eq!(chosen.follow(&old, &["e", "d", "c", "b", "a"]), Chosen { cursor: Some(3), anchor: Some(1), rows: [1, 2, 3].into() });
        assert_eq!(chosen.follow(&old, &["d", "b", "a"]), Chosen { cursor: Some(1), anchor: Some(0), rows: [0, 1].into() });
        assert_eq!(chosen.follow(&old, &["d", "c", "a"]), Chosen { cursor: Some(2), anchor: Some(0), rows: [0, 1, 2].into() });
        let other = Chosen { cursor: Some(3), anchor: Some(3), rows: [0].into() };
        assert_eq!(other.follow(&old, &["d", "c", "b"]), Chosen { cursor: Some(2), anchor: Some(2), rows: [0].into() }, "the keyboard's row was not chosen");
    }

    fn here(n: i64) -> Asked {
        Asked { arrived: 5, ..asked(n) }
    }

    /// C99, a later opening: what was known is there at once, in its place, and is put right by
    /// the answers. The history that comes first moves nothing that has not changed.
    #[test]
    fn a_later_opening_shows_the_last_known_rows_at_once() {
        let mut page = AskedFor::default();
        assert!(!page.open(Some(7)), "nothing is known the first time");
        let number = page.ask(7);
        let _ = page.history(7, number, vec![asked(3), here(2), asked(1)]);
        let _ = page.pending(7, Ok(vec![coming(2, Some(90)), coming(3, None), coming(9, None)]), true);
        let known = shown(&page.rows());
        assert_eq!(known, "3 looked for, 2 90%, 1 asked, 9 looked for");

        assert!(page.open(Some(7)));
        assert!(page.checking(), "it is not passed off as new");
        assert!(page.ready());
        assert_eq!((shown(&page.rows()), page.arrived().count()), (known.clone(), 0));
        let number = page.ask(7);
        assert_eq!(page.history(7, number, vec![asked(3), here(2), asked(1)]), BOTH);
        assert!(page.ready() && page.checking());
        assert_eq!((shown(&page.rows()), page.arrived().count()), (known, 0));
        assert_eq!(page.pending(7, Ok(vec![coming(3, Some(4)), coming(9, None)]), true), DRAW);
        assert!(!page.checking());
        assert_eq!((shown(&page.rows()).as_str(), page.arrived().count()), ("3 4%, 1 asked, 9 looked for", 1));
        // What was taken off meanwhile goes with the history, before Lidarr answers.
        assert!(page.open(Some(7)));
        let number = page.ask(7);
        let _ = page.history(7, number, vec![here(2), asked(1)]);
        assert_eq!(shown(&page.rows()), "1 asked, 9 looked for");
    }

    /// Nobody else's, ever: another account, another server, or the same let in again.
    #[test]
    fn a_later_opening_shows_nothing_of_another_connection() {
        for next in [Some(8), None] {
            let mut page = AskedFor::default();
            let _ = page.open(Some(7));
            let number = page.ask(7);
            let _ = page.history(7, number, vec![asked(3), here(2)]);
            let _ = page.pending(7, Ok(vec![coming(9, None)]), true);
            assert!(!page.open(next), "{next:?}");
            assert!(page.rows().is_empty() && page.arrived().count() == 0 && !page.ready(), "{next:?}");
            let number = page.ask(8);
            let _ = page.history(8, number, vec![here(5)]);
            assert!(!page.ready(), "a first opening of its own");
        }
    }

    /// C99, the first opening: "Arrived" is above "Asked for", and Lidarr's first answer can take
    /// an album out of it. With anything in it, the lists wait for that answer or that refusal.
    #[test]
    fn the_first_opening_waits_for_lidarrs_answer_or_refusal_before_arrived_is_drawn() {
        for answer in [Ok(vec![coming(2, Some(90))]), Err("Out of reach.".to_string())] {
            let mut page = AskedFor::default();
            let _ = page.open(Some(7));
            let number = page.ask(7);
            assert!(!page.ready());
            assert_eq!(page.history(7, number, vec![asked(3), here(2)]), BOTH);
            assert!(!page.ready(), "drawn before it is known what has arrived");
            assert!(page.pending(7, answer, true).draw);
            assert!(page.ready());
        }
        // Nothing arrived: nothing of Lidarr's can come in above the rows. They do not wait.
        let mut page = AskedFor::default();
        let _ = page.open(Some(7));
        let number = page.ask(7);
        let _ = page.history(7, number, vec![asked(3), asked(2)]);
        assert!(page.ready());
    }

    /// ... and for a second at most, however slow Lidarr, the history or the access check is.
    #[test]
    fn the_first_opening_does_not_wait_longer_than_its_second() {
        let history = || vec![asked(3), here(2)];
        // The history first, then the second is over.
        let mut page = AskedFor::default();
        let _ = page.open(Some(7));
        let number = page.ask(7);
        let _ = page.history(7, number, history());
        assert!(page.waited(), "to be drawn now");
        assert!(page.ready() && page.checking());
        assert!(!page.waited(), "once");
        assert_eq!(page.pending(7, Ok(vec![coming(2, Some(90))]), true), DRAW, "a late answer comes in as it did");
        assert_eq!((shown(&page.rows()).as_str(), page.arrived().count()), ("3 asked, 2 90%", 0));

        // The second over before the history, and before it is known which connection it is.
        let mut page = AskedFor::default();
        let _ = page.open(None);
        assert!(!page.waited(), "nothing to draw yet");
        let number = page.ask(7);
        let _ = page.history(7, number, history());
        assert!(page.ready());

        // Left within the second, with Lidarr not heard: the next opening is as the first.
        let mut page = AskedFor::default();
        let _ = page.open(Some(7));
        let number = page.ask(7);
        let _ = page.history(7, number, history());
        assert!(!page.open(Some(7)));
        assert!(!page.ready());
        let _ = page.waited();
        // Left after it: what was drawn is drawn again.
        assert!(page.open(Some(7)));
        assert!(page.ready());
    }

    /// Out of reach while the page was open, or a reading of the history that failed: what was
    /// known before is not drawn again, by the next opening or by an answer still on its way,
    /// and what is read after it waits for Lidarr as a first opening does.
    #[test]
    fn nothing_from_before_an_outage_or_a_failed_reading_is_known_after_it() {
        for outage in [true, false] {
            let mut page = AskedFor::default();
            let _ = page.open(Some(7));
            let number = page.ask(7);
            let _ = page.history(7, number, vec![asked(3), here(2)]);
            let _ = page.pending(7, Ok(vec![coming(2, Some(90))]), true);
            let number = page.ask(7);
            assert!(page.history(7, number, vec![asked(3), here(2)]).read, "a read is out");
            if outage {
                page.forget();
            } else {
                let number = page.ask(7);
                assert!(page.failed(7, number));
            }
            assert!(!page.ready() && page.rows().is_empty() && page.arrived().count() == 0);
            let mut opened = page;
            // Its own page: what was still out draws nothing over the words that say so.
            let late = opened.pending(7, Ok(vec![coming(2, Some(91))]), true);
            assert!(!late.draw, "outage {outage}");
            assert!(!opened.ready() && !opened.open(Some(7)), "nor the next opening, outage {outage}");
            // It is there again: the page open all along, and opened anew.
            for anew in [false, true] {
                let mut page = AskedFor::default();
                let _ = page.open(Some(7));
                let number = page.ask(7);
                let _ = page.history(7, number, vec![asked(3), here(2)]);
                let _ = page.pending(7, Ok(vec![coming(2, Some(90))]), true);
                let _ = page.waited();
                if outage { page.forget() } else { let number = page.ask(7); assert!(page.failed(7, number)); }
                if anew { assert!(!page.open(Some(7)), "outage {outage}"); }
                let number = page.ask(7);
                assert_eq!(page.history(7, number, vec![asked(3), here(2)]), BOTH);
                assert!(!page.ready(), "album 2 would stand in Arrived, outage {outage}, anew {anew}");
                assert!(page.waits(), "for a second of its own");
                assert!(page.waited(), "and no longer");
            }
        }
        // A failure that comes late changes nothing.
        let mut page = AskedFor::default();
        let (older, newer) = (page.ask(7), page.ask(7));
        let _ = page.history(7, newer, vec![asked(1)]);
        assert!(!page.failed(7, older));
        assert_eq!(shown(&page.rows()), "1 asked");
    }

    /// Another connection while the page stays open (Offline mode on and off): its first answer
    /// waits as at a first opening. Not so the first connection known at all, whose check was
    /// part of the second.
    #[test]
    fn another_connection_under_an_open_page_has_a_second_of_its_own() {
        let mut page = AskedFor::default();
        let _ = page.open(Some(7));
        let number = page.ask(7);
        let _ = page.history(7, number, vec![asked(3), here(2)]);
        assert!(page.waited());
        let number = page.ask(8);
        let _ = page.history(8, number, vec![asked(3), here(2)]);
        assert!(!page.ready() && page.waits());
        assert!(page.waited());
        // Opened with none known, after one was: the check of it is part of that second.
        let _ = page.open(None);
        let _ = page.waited();
        let number = page.ask(9);
        let _ = page.history(9, number, vec![asked(3), here(2)]);
        assert!(page.ready());
    }

    /// A refusal is not an answer: what it left out is not shown as known at the next opening.
    #[test]
    fn a_refusal_is_not_what_was_last_known() {
        let mut page = AskedFor::default();
        let _ = page.open(Some(7));
        let number = page.ask(7);
        let _ = page.history(7, number, Vec::new());
        let _ = page.pending(7, Err("Out of reach.".into()), true);
        assert!(!page.open(Some(7)), "no rows, and it is not known that there are none");
        assert!(page.words().is_empty() && !page.ready());
        let number = page.ask(7);
        let _ = page.history(7, number, Vec::new());
        assert!(!page.ready());
        let _ = page.pending(7, Ok(Vec::new()), true);
        assert!(page.ready());
        assert!(page.open(Some(7)), "known to be none");
        assert!(page.ready());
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
        let _ = page.open(Some(7));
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
