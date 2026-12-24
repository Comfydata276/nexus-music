//! What is known of a person's requests: the rows the server last gave, and the presses still
//! out. Everything that draws a request (the page, a mark in a search, the number in the side
//! bar) draws from here, so that they agree.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use nexus_core::nexus::account::RequestId;
use nexus_core::nexus::asks::{Row, RowId, State, What};

/// What has arrived is shown on the page for this long.
pub(crate) const ARRIVED_SHOWN_MS: u64 = 14 * 24 * 60 * 60 * 1000;

/// How one thing that is not in the library stands with the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mark {
    /// Not asked for: it can be.
    Free,
    /// Pressed, and not answered yet.
    Asking,
    Requested(RowId),
    /// It couldn't be had, or not all of it: pressing tries the same request again.
    TryAgain(RowId),
    /// It came while the app was open; the search that shows it was made before that.
    Here(RowId),
}

/// What a press sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Go {
    Ask(RequestId, What),
    Again(RowId),
}

#[derive(Debug, Clone)]
struct Held {
    row: Row,
    /// The read or the press it was last heard in: an older one does not change it.
    turn: u64,
    /// It was seen here before it had arrived.
    awaited: bool,
}

#[derive(Debug)]
struct Press {
    what: What,
    id: RequestId,
    out: bool,
}

/// One look at the list, page by page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Look {
    connection: u64,
    turn: u64,
    pub before: Option<RowId>,
}

/// The parts of the page, each with the newest first.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Parts<'a> {
    pub arrived: Vec<&'a Row>,
    pub coming: Vec<&'a Row>,
    pub missing: Vec<&'a Row>,
}

#[derive(Debug, Default)]
pub(crate) struct Known {
    connection: u64,
    turn: u64,
    /// The look that is out. An older one's answer is not taken.
    looking: Option<u64>,
    rows: BTreeMap<RowId, Held>,
    /// The end of the list has been seen: from then on a look goes only as far as it must.
    whole: bool,
    /// Presses out, and those that got no answer: pressed again they go as they were.
    presses: Vec<Press>,
    /// Rows being taken off or tried again.
    changing: BTreeSet<RowId>,
}

impl Known {
    /// Nothing is carried from one connection (an account, or a server put back) to another.
    pub fn select(&mut self, connection: u64) {
        if self.connection != connection {
            *self = Self { connection, ..Self::default() };
        }
    }

    pub fn connection(&self) -> u64 {
        self.connection
    }

    /// Whether the list has been read to its end, and so "nothing asked for" can be said.
    pub fn ready(&self) -> bool {
        self.whole
    }

    // ---- reading ---------------------------------------------------------------------------------

    /// A look at the list begins, unless one is out.
    pub fn look(&mut self) -> Option<Look> {
        if self.looking.is_some() {
            return None;
        }
        self.turn += 1;
        self.looking = Some(self.turn);
        Some(Look { connection: self.connection, turn: self.turn, before: None })
    }

    /// The look ended with no answer: what is known stays.
    pub fn failed(&mut self, look: Look) {
        if self.is_out(look) {
            self.looking = None;
        }
    }

    /// One page of the list. Gives the next to read, if there is a reason to.
    pub fn took(&mut self, look: Look, rows: Vec<Row>, more: bool) -> Option<Look> {
        if !self.is_out(look) {
            return None;
        }
        let last = rows.last().map(|row| row.row).filter(|_| more);
        // What stood in this stretch of the list and is not there now is gone; a row that was
        // changed here after the look began is newer than the look.
        let there: BTreeSet<RowId> = rows.iter().map(|row| row.row).collect();
        self.rows.retain(|id, held| {
            let covered = look.before.is_none_or(|before| *id < before) && last.is_none_or(|last| *id >= last);
            !covered || held.turn > look.turn || there.contains(id)
        });
        for row in rows {
            self.put(row, look.turn);
        }
        let further = last.filter(|last| look.before.is_none_or(|before| *last < before)).filter(|last| {
            !self.whole || self.rows.range(..*last).any(|(_, held)| held.row.state.open() || missing(held.row.state))
        });
        match further {
            Some(last) => Some(Look { before: Some(last), ..look }),
            None => {
                self.whole |= !more;
                self.looking = None;
                None
            }
        }
    }

    fn is_out(&self, look: Look) -> bool {
        self.connection == look.connection && self.looking == Some(look.turn)
    }

    fn put(&mut self, row: Row, turn: u64) {
        let before = self.rows.get(&row.row);
        if before.is_some_and(|held| held.turn > turn) {
            return;
        }
        let awaited = row.state != State::Here || before.is_some_and(|held| held.awaited);
        self.rows.insert(row.row, Held { row, turn, awaited });
    }

    /// When to look again: often while the page is in front, else only for what is waited for.
    pub fn next_look(in_front: bool, waiting: bool) -> Option<Duration> {
        match (in_front, waiting) {
            (true, _) => Some(Duration::from_secs(10)),
            (false, true) => Some(Duration::from_secs(5 * 60)),
            (false, false) => None,
        }
    }

    // ---- drawing ---------------------------------------------------------------------------------

    pub fn rows(&self) -> impl Iterator<Item = &Row> {
        self.rows.values().rev().map(|held| &held.row)
    }

    pub fn row(&self, id: RowId) -> Option<&Row> {
        self.rows.get(&id).map(|held| &held.row)
    }

    pub fn parts(&self, now_ms: u64) -> Parts<'_> {
        let mut parts = Parts::default();
        for row in self.rows() {
            match row.state {
                State::Here if now_ms.saturating_sub(row.asked_ms) <= ARRIVED_SHOWN_MS || self.rows[&row.row].awaited => parts.arrived.push(row),
                State::Here | State::TakenBack => {}
                state if missing(state) => parts.missing.push(row),
                _ => parts.coming.push(row),
            }
        }
        parts
    }

    /// How many are on their way: the number beside "Requests".
    pub fn on_their_way(&self) -> usize {
        self.rows().filter(|row| row.state.open()).count()
    }

    pub fn mark(&self, what: &What) -> Mark {
        if self.presses.iter().any(|press| press.out && press.what.same(what)) {
            return Mark::Asking;
        }
        // The newest request for it says how it stands.
        let Some(held) = self.rows.values().rev().find(|held| held.row.what.same(what)) else { return Mark::Free };
        let id = held.row.row;
        match held.row.state {
            State::TakenBack if self.changing.contains(&id) => Mark::Asking,
            State::TakenBack => Mark::Free,
            State::Here if held.awaited => Mark::Here(id),
            // Here long ago, by the row, and yet the search says it is not: it can be asked for.
            State::Here => Mark::Free,
            state if missing(state) => if self.changing.contains(&id) { Mark::Asking } else { Mark::TryAgain(id) },
            _ => Mark::Requested(id),
        }
    }

    // ---- pressing --------------------------------------------------------------------------------

    /// The plus was pressed. None: it is asked for already, or that press is still out. A press
    /// that got no answer goes again as it was, so that nothing is asked for twice.
    pub fn press(&mut self, what: What, new_id: RequestId) -> Option<Go> {
        match self.mark(&what) {
            Mark::Asking | Mark::Requested(_) | Mark::Here(_) => return None,
            Mark::TryAgain(row) => return self.change(row).then_some(Go::Again(row)),
            Mark::Free => {}
        }
        if let Some(press) = self.presses.iter_mut().find(|press| press.what.same(&what)) {
            press.out = true;
            return Some(Go::Ask(press.id, press.what.clone()));
        }
        self.presses.push(Press { what: what.clone(), id: new_id, out: true });
        Some(Go::Ask(new_id, what))
    }

    /// The answer to a press: the row made for it. True: it is in the library already, and no
    /// request was needed.
    pub fn pressed(&mut self, connection: u64, id: RequestId, row: Row) -> bool {
        if !self.answered(connection, id, true) {
            return false;
        }
        let here = row.state == State::Here;
        if !here {
            self.turn += 1;
            self.put(row, self.turn);
        }
        here
    }

    /// A press that was turned down (`for_good`), or that got no answer.
    pub fn not_pressed(&mut self, connection: u64, id: RequestId, for_good: bool) {
        self.answered(connection, id, for_good);
    }

    fn answered(&mut self, connection: u64, id: RequestId, for_good: bool) -> bool {
        if self.connection != connection {
            return false;
        }
        let Some(at) = self.presses.iter().position(|press| press.id == id) else { return false };
        if for_good {
            self.presses.remove(at);
        } else {
            self.presses[at].out = false;
        }
        true
    }

    /// A row is to be taken off or tried again. False: that is being done already.
    pub fn change(&mut self, row: RowId) -> bool {
        self.rows.contains_key(&row) && self.changing.insert(row)
    }

    pub fn changing(&self, row: RowId) -> bool {
        self.changing.contains(&row)
    }

    /// The row as it is after the change; None: there was no answer, or no such change.
    pub fn changed(&mut self, connection: u64, id: RowId, row: Option<Row>) {
        if self.connection != connection || !self.changing.remove(&id) {
            return;
        }
        if let Some(row) = row {
            self.turn += 1;
            self.put(row, self.turn);
        }
    }
}

fn missing(state: State) -> bool {
    matches!(state, State::Failed | State::Part)
}

#[cfg(test)]
mod tests;
