//! The Requests page, as it is known at the moment.

use super::{Here, Known, Own, Refusal, Row, State, Trouble};
use serde::Serialize;

/// How many of what has arrived are listed before "Show all".
pub const ARRIVED_LISTED: usize = 4;

const NOTHING_ASKED: &str = "No requests to show. Search for something that isn't in your library.";
const RETRYING: &str = "Requests can't be reached right now. Nexus Music will retry.";
/// Shown on an arrived album row while waiting for the post-arrival library refresh.
pub const UPDATING_LIBRARY: &str = "Updating your library";

/// What the page shows. Nothing on it moves when it is drawn again but what has changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Page<'a> {
    /// Nothing is known yet: the page is grey rows.
    pub opening: bool,
    /// The parts there are, in their order.
    pub sections: Vec<Section<'a>>,
    /// "Show all" stands under what has arrived.
    pub more_arrived: bool,
    /// In place of the list if there is none, else above it: why what is shown may be old.
    pub words: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    Arrived,
    OnTheirWay,
    CouldNotGet,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Section<'a> {
    pub part: Part,
    pub title: String,
    pub rows: Vec<Shown<'a>>,
}

/// A row with its sentence and its buttons.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Shown<'a> {
    pub row: &'a Row,
    pub line: String,
    /// "Take off".
    pub may_take_back: bool,
    /// "Try now".
    pub may_try_again: bool,
    /// "Listen", "Keep it" and "Find another", for each of [`Row::held`]: on the row itself for
    /// a song, on the list of them for an album ([`super::Held::words`] says why).
    pub may_decide: bool,
    /// Where it can be played as soon as the app's own copy of the library has it: until then
    /// there is no Play button.
    pub here: bool,
}

impl Known {
    /// `now_ms`: the time of day. `all`: somebody pressed "Show all" under what has arrived.
    pub fn page(&self, now_ms: u64, all: bool) -> Page<'_> {
        self.page_with(now_ms, all, None, Here::Pc)
    }

    /// Like [`Known::page`], checking arrived albums with a known total against `own` so a
    /// locally short album says how many songs are on `here` and keeps `here = false`.
    pub fn page_in(&self, now_ms: u64, all: bool, own: &dyn Own, here: Here) -> Page<'_> {
        self.page_with(now_ms, all, Some(own), here)
    }

    fn page_with(&self, now_ms: u64, all: bool, own: Option<&dyn Own>, here: Here) -> Page<'_> {
        let parts = self.parts(now_ms);
        let listed = if all { parts.arrived.len() } else { ARRIVED_LISTED.min(parts.arrived.len()) };
        let sections = [
            (Part::Arrived, "Arrived".to_owned(), &parts.arrived[..listed]),
            (Part::OnTheirWay, format!("On their way ({})", parts.coming.len()), &parts.coming[..]),
            (Part::CouldNotGet, format!("Couldn't get ({})", parts.missing.len()), &parts.missing[..]),
        ];
        let sections: Vec<Section<'_>> = sections.into_iter().filter(|(_, _, rows)| !rows.is_empty())
            .map(|(part, title, rows)| Section { part, title, rows: rows.iter().map(|row| self.shown(row, own, here)).collect() }).collect();
        let words = match self.trouble() {
            Some(Trouble::Refused { reason: reason @ (Refusal::SwitchedOff | Refusal::NotSetUp) }) => Some(reason.sentence()),
            Some(_) => Some(RETRYING),
            None if self.ready() && sections.is_empty() => Some(NOTHING_ASKED),
            None => None,
        };
        Page { opening: words.is_none() && sections.is_empty(), more_arrived: listed < parts.arrived.len(), sections, words }
    }

    fn shown<'a>(&self, row: &'a Row, own: Option<&dyn Own>, here: Here) -> Shown<'a> {
        let still = !self.changing(row.row);
        let updating = row.state == State::Here && self.album_updating(row.row);
        let short = (!updating).then(|| own.and_then(|own| row.short_line(own, here))).flatten();
        let line = if updating {
            UPDATING_LIBRARY.to_owned()
        } else if let Some(short) = &short {
            short.clone()
        } else {
            row.line()
        };
        Shown {
            row,
            line,
            may_take_back: row.may_take_back && still,
            may_try_again: row.retryable() && still,
            may_decide: row.may_decide && still,
            here: row.state == State::Here && !updating && short.is_none(),
        }
    }
}

/// The way to the page: "Requests (3)" while something is on its way.
pub fn entry(on_their_way: usize) -> String {
    if on_their_way == 0 { "Requests".into() } else { format!("Requests ({on_their_way})") }
}

#[cfg(test)]
mod tests;
