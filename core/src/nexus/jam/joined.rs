//! A person in somebody else's Jam, inside one of our own apps (`docs/JAMS.md`, "A guest in an
//! app"): what the guest page does, as one state machine for both apps. No socket, clock, player
//! or randomness here, and nothing on disk.
//!
//! The app hands in what happens (a press, its line, being in or out of sight), with the time,
//! and does each [`Do`]; it calls [`Joined::tick`] when [`Joined::due`] says; and it paints
//! [`Joined::shown`], what the screens show and what can be pressed ([`shown`]). Every sentence
//! is in [`words`].
//!
//! The rules are the guest page's (`server/src/jam/page.html`), function by function, and what
//! the page has not: Play now, and a song of one's own library looked for in the host's. One
//! change at a time; what the server has heard is never said twice; what it has not is said again
//! with the target it was pressed for, but for what would be wrong late: a Clear, and the jump
//! of a Play now.

pub mod shown;
pub mod words;

#[cfg(test)]
mod tests;

use super::Time;
use super::app::{MoveTo, OnEntry, OnSong, Repeat, RepeatTo, SeekTo, Song as Match, Switch};
use super::form::Nothing;
use super::guest::{self, Act, Closing, Entry, FromGuest, Outcome, State, ToGuest, View, Welcome, Why};
use super::ids::{Handle, Link, Proof, RunId, SongId};
use super::limits::{MEMBER_SEARCHES_PER_MINUTE, MINUTE, NAME_BYTES, NAME_CHARS, PICKS, QUERY_BYTES, QUERY_CHARS};
use super::text::{Label, Shown as Text, Typed};
use crate::text::fold;
use shown::{By, Can, Controls, End, Ended, Find, Found, Jam, Line, Looked, Message, Name, Own, Person, Position, Press, Row, Shown, Song, Stage, Stands, When};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::Arc;

/// Between two frames, whatever is pressed: never more than the server takes in a second.
const GAP: Time = 300;
/// A sign of life; how long it may go unanswered before what is shown is no longer called live;
/// and before the line is given up.
const BEAT: Time = 2_000;
const STALE: Time = 2_000;
const DEAD: Time = 10_000;
/// Out of sight for so long, the line is let go and the place held.
const HIDDEN: Time = 30_000;
/// A place is held while the Jam lasts, which is twelve hours at most.
const HELD: Time = 43_500_000;
/// After the last letter typed, before it is searched for.
const PAUSE: Time = 500;
const UNANSWERED: Time = 5_000;
/// A line that has stood for so long is a good one: the next loss is tried again soon.
const STOOD: Time = 20_000;
/// How long before the same is asked for again, while the host's player is busy.
const AGAIN: [Time; 5] = [2_000, 4_000, 8_000, 8_000, 8_000];
const TOO_FAST: Time = 6_000;
const SLOW_START: Time = 2_000;
/// A Clear is for the queue as it was when the question was answered.
const CLEAR_AGE: Time = 30_000;
const READ_EVERY: Time = 1_100;
/// Searches and changes are numbered apart, from one each, and a refusal names only the number.
/// The server asks of a search's that it rises: so they begin where no change's will come.
const SEARCH_FROM: u64 = 1_000_000_000;
const NEARLY: usize = 35;
const SAID_FOR: Time = 9_000;
/// Changes whose answer may still come, as many as the server remembers.
const LATE: usize = 32;

/// What the app does now, in order.
#[derive(Clone, PartialEq, Eq)]
pub enum Do {
    /// Open the Jam's socket, `wss` at the link's origin and path with [`super::ids::LIVE`] after
    /// it, saying that origin as its `Origin` and nothing of the person's account; follow no
    /// redirect. Everything that comes of it is said to [`Joined::line`] with this number.
    Open { line: u64, link: Link },
    /// Say this, a whole text message.
    Send { line: u64, text: String },
    /// Close it. Nothing more of it need be said.
    Close { line: u64 },
}

impl fmt::Debug for Do {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open { line, .. } => write!(f, "Open({line})"),
            Self::Send { line, .. } => write!(f, "Send({line})"),
            Self::Close { line } => write!(f, "Close({line})"),
        }
    }
}

/// What came of a line.
#[derive(Clone, Copy)]
pub enum Heard<'a> {
    Opened,
    /// The server answered with this status, and no socket was opened.
    Refused(u16),
    /// A whole text message. Anything else a server may send that is no sign of life, a message
    /// that is not text or is longer than [`super::limits::GUEST_VIEW_MAX`], is said as an empty one.
    Message(&'a [u8]),
    /// It is gone, or never came to be, and nobody said why.
    Closed,
}

pub struct Joined {}

impl Joined {
    /// `random` fills the bytes it is given, or says that it could not.
    pub fn new(_random: impl FnMut(&mut [u8]) -> bool + Send + 'static) -> Self {
        Self {}
    }

    pub fn account(&mut self, _name: &str) {}

    pub fn press(&mut self, _press: Press, _now: Time) -> Vec<Do> {
        Vec::new()
    }

    pub fn line(&mut self, _line: u64, _heard: Heard<'_>, _now: Time) -> Vec<Do> {
        Vec::new()
    }

    pub fn sight(&mut self, _seen: bool, _now: Time) -> Vec<Do> {
        Vec::new()
    }

    pub fn network(&mut self, _up: bool, _now: Time) -> Vec<Do> {
        Vec::new()
    }

    pub fn due(&self) -> Option<Time> {
        None
    }

    pub fn tick(&mut self, _now: Time) -> Vec<Do> {
        Vec::new()
    }

    pub fn shown(&self) -> Shown {
        Shown::default()
    }
}
