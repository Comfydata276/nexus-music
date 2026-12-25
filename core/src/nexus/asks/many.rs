//! One press that asks for several things, sent call by call.

use super::{Trouble, What, in_calls};
use crate::nexus::account::RequestId;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

#[derive(Debug)]
pub(super) struct Many {
    wants: Vec<What>,
    calls: VecDeque<(RequestId, Vec<What>)>,
    taken: u32,
    /// The call that is out went unanswered once already.
    lost: bool,
    /// The turn in which the last answer came.
    ended: Option<u64>,
}

/// How a press for several things ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Went {
    /// Songs, or albums.
    pub songs: bool,
    pub taken: u32,
    pub total: u32,
    /// What stopped it. None and fewer taken than wanted: the most that may be open are open.
    /// (So they are at `TooManyOpen`, where an earlier call took the last places.)
    pub trouble: Option<Trouble>,
}

impl Many {
    pub fn new(wants: Vec<What>, mut new_id: impl FnMut() -> Option<RequestId>) -> Option<Self> {
        let calls: VecDeque<_> = in_calls(wants.clone()).into_iter().map(|call| Some((new_id()?, call))).collect::<Option<_>>()?;
        (!calls.is_empty()).then_some(Self { wants, calls, taken: 0, lost: false, ended: None })
    }

    pub fn call(&self) -> Option<(RequestId, Vec<What>)> {
        self.calls.front().cloned()
    }

    pub fn asks_for(&self, it: impl Fn(&What) -> bool) -> bool {
        self.wants.iter().any(it)
    }

    pub fn ended(&self) -> Option<u64> {
        self.ended
    }

    /// One with no answer goes once more as it was: it is the same request.
    pub fn answered(&mut self, answer: Result<u32, Trouble>, turn: u64) -> Option<Went> {
        if answer == Err(Trouble::NoAnswer) && !std::mem::replace(&mut self.lost, true) {
            return None;
        }
        self.lost = false;
        let sent = self.calls.pop_front().map_or(0, |(_, call)| call.len() as u32);
        let count = answer.map(|count| count.min(sent));
        self.taken += count.unwrap_or(0);
        // The most that may be open are open: the rest would be turned down too.
        if count != Ok(sent) {
            self.calls.clear();
        }
        if !self.calls.is_empty() {
            return None;
        }
        self.ended = Some(turn);
        Some(Went { songs: matches!(self.wants[0], What::Song(_)), taken: self.taken, total: self.wants.len() as u32, trouble: count.err() })
    }
}
