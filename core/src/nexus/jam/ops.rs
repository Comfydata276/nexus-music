//! Each change at most once: a member's numbers and the outcomes kept for them, and the one
//! change out at the host with those waiting behind it.

use super::Time;
use super::app::Change;
use super::guest::Outcome;
use super::limits::{CHANGES_WAITING, CHANGE_WITHIN_MS, NUMBERS_END, OUTCOMES_FOR_MS, OUTCOMES_KEPT};
use std::collections::VecDeque;

/// A member's sequence. A number is used up before anything is done for it, and never again.
#[derive(Debug, Clone, Default)]
pub struct Numbers {
    high: u64,
    pending: Option<u64>,
    kept: VecDeque<(u64, Outcome, Time)>,
}

/// What a number is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Taken {
    /// The next: now used up.
    Fresh,
    /// Used, and this is what became of it.
    Was(Outcome),
    /// Used, and not settled yet.
    Pending,
    /// Used, and its outcome is no longer kept.
    Old,
    /// Not the next.
    OutOfOrder,
    /// The sequence has reached its end: the member joins again.
    End,
}

impl Numbers {
    pub fn next(&self) -> u64 {
        self.high + 1
    }

    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }

    /// What became of `n`, without using anything up.
    pub fn look(&mut self, n: u64, now: Time) -> Taken {
        while self.kept.front().is_some_and(|(_, _, at)| now.saturating_sub(*at) >= OUTCOMES_FOR_MS) {
            self.kept.pop_front();
        }
        if n == 0 || n > self.high {
            return Taken::OutOfOrder;
        }
        match self.kept.iter().find(|(kept, ..)| *kept == n) {
            Some((_, outcome, _)) => Taken::Was(*outcome),
            None if self.pending == Some(n) => Taken::Pending,
            None => Taken::Old,
        }
    }

    pub fn take(&mut self, n: u64, now: Time) -> Taken {
        if n != self.next() {
            return self.look(n, now);
        }
        if n >= NUMBERS_END {
            return Taken::End;
        }
        self.high = n;
        Taken::Fresh
    }

    /// `n` is waiting, or out at the host.
    pub fn wait(&mut self, n: u64) {
        self.pending = Some(n);
    }

    /// Keep what became of `n`. A late answer takes the place of "unknown".
    pub fn settle(&mut self, n: u64, outcome: Outcome, now: Time) {
        self.kept.retain(|(kept, ..)| *kept != n);
        self.kept.push_back((n, outcome, now));
        if self.kept.len() > OUTCOMES_KEPT {
            self.kept.pop_front();
        }
        self.pending.take_if(|pending| *pending == n);
    }
}

/// Who asked for a change: the member and its own number for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct From {
    pub participant: u64,
    pub n: u64,
}

#[derive(Debug, Clone)]
pub struct Waiting {
    pub from: From,
    pub change: Change,
    /// A steer's: the state the guest pressed on. None for an add or a take back, which are
    /// sent with the newest state the server has.
    pub revision: Option<u64>,
    pub until: Time,
}

#[derive(Debug, Clone)]
pub struct Out {
    pub op: u64,
    pub waiting: Waiting,
}

/// A Jam's changes, in the order they were asked for. A member has one at a time, so first
/// come is also each in turn.
#[derive(Debug, Clone, Default)]
pub struct Changes {
    waiting: VecDeque<Waiting>,
    out: Option<Out>,
    last_op: u64,
    /// Sent and never answered, in case an answer comes late.
    unknown: VecDeque<Out>,
}

impl Changes {
    pub fn full(&self) -> bool {
        self.waiting.len() >= CHANGES_WAITING
    }

    /// Adds asked for and not settled.
    pub fn adds(&self) -> usize {
        let out = self.out.iter().map(|out| &out.waiting);
        self.waiting.iter().chain(out).filter(|waiting| matches!(waiting.change, Change::Add(_))).count()
    }

    pub fn ask(&mut self, from: From, change: Change, revision: Option<u64>, now: Time) {
        self.waiting.push_back(Waiting { from, change, revision, until: now + CHANGE_WITHIN_MS });
    }

    /// Whether one waits that nothing is before.
    pub fn ready(&self) -> bool {
        self.out.is_none() && !self.waiting.is_empty()
    }

    /// The next to try, if none is out.
    pub fn next(&mut self) -> Option<Waiting> {
        if self.out.is_some() { None } else { self.waiting.pop_front() }
    }

    /// `waiting` is being sent: its number at the host, used up before it is.
    pub fn send(&mut self, waiting: Waiting) -> u64 {
        self.last_op += 1;
        self.out = Some(Out { op: self.last_op, waiting });
        self.last_op
    }

    /// Everyone a change not yet forgotten is credited to.
    pub fn participants(&self) -> impl Iterator<Item = u64> + '_ {
        let sent = self.out.iter().chain(&self.unknown).map(|out| &out.waiting);
        self.waiting.iter().chain(sent).map(|waiting| waiting.from.participant)
    }

    pub fn out(&self) -> Option<&Out> {
        self.out.as_ref()
    }

    /// The change answered by `op`: the one out, or one given up on (`late`).
    pub fn answered(&mut self, op: u64) -> Option<(Out, bool)> {
        if let Some(out) = self.out.take_if(|out| out.op == op) {
            return Some((out, false));
        }
        let at = self.unknown.iter().position(|out| out.op == op)?;
        self.unknown.remove(at).map(|out| (out, true))
    }

    /// Give up on the one out. It is kept for a late answer only if it may have been done.
    pub fn give_up(&mut self, sent: bool) -> Option<Out> {
        let out = self.out.take()?;
        if sent {
            self.unknown.push_back(out.clone());
            if self.unknown.len() > CHANGES_WAITING {
                self.unknown.pop_front();
            }
        }
        Some(out)
    }

    /// Those waiting whose time is up.
    pub fn late(&mut self, now: Time) -> Vec<Waiting> {
        self.drop_waiting(|waiting| now >= waiting.until)
    }

    pub fn drop_waiting(&mut self, gone: impl Fn(&Waiting) -> bool) -> Vec<Waiting> {
        let (gone, stay) = std::mem::take(&mut self.waiting).into_iter().partition(gone);
        self.waiting = stay;
        Vec::from(gone)
    }

    pub fn due(&self) -> Option<Time> {
        let out = self.out.iter().map(|out| out.waiting.until);
        self.waiting.iter().map(|waiting| waiting.until).chain(out).min()
    }
}
