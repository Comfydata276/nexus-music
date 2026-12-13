//! Searches out at the host, and the results a member may still pick from. The words searched
//! for are never kept: only whose search it is, and until when.

use super::Time;
use super::ids::Handle;
use super::limits::{SEARCHES_OUT, SEARCH_WITHIN_MS, SETS_KEPT, SET_FOR_MS};
use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Out {
    /// The Jam's own number for it, which the host answers by.
    pub query: u64,
    pub participant: u64,
    /// The guest's number for it.
    pub n: u64,
    pub generation: u64,
    pub until: Time,
}

#[derive(Debug, Clone, Default)]
pub struct Searches {
    last: u64,
    out: Vec<Out>,
}

impl Searches {
    /// The member's search that a newer one takes the place of.
    pub fn newer(&mut self, participant: u64) -> Option<Out> {
        let at = self.out.iter().position(|out| out.participant == participant)?;
        Some(self.out.remove(at))
    }

    /// Whether the member's next would be one too many. Its own older one makes room.
    pub fn full(&self, participant: u64) -> bool {
        self.out.iter().filter(|out| out.participant != participant).count() >= SEARCHES_OUT
    }

    pub fn send(&mut self, participant: u64, n: u64, generation: u64, now: Time) -> u64 {
        self.last += 1;
        self.out.push(Out { query: self.last, participant, n, generation, until: now + SEARCH_WITHIN_MS });
        self.last
    }

    /// The search `query` answers, if it is still wanted.
    pub fn answered(&mut self, query: u64) -> Option<Out> {
        let at = self.out.iter().position(|out| out.query == query)?;
        Some(self.out.remove(at))
    }

    pub fn late(&mut self, now: Time) -> Vec<Out> {
        self.out.extract_if(.., |out| now >= out.until).collect()
    }

    pub fn clear(&mut self) -> Vec<Out> {
        std::mem::take(&mut self.out)
    }

    pub fn due(&self) -> Option<Time> {
        self.out.iter().map(|out| out.until).min()
    }
}

/// One answer a member was given: what may be picked from it, and for how long.
#[derive(Debug, Clone)]
pub struct Set {
    pub query: u64,
    pub library: u64,
    pub handles: Vec<Handle>,
    pub until: Time,
}

/// A member's own sets. They belong to one link generation, as the member does.
#[derive(Debug, Clone, Default)]
pub struct Sets(VecDeque<Set>);

impl Sets {
    pub fn keep(&mut self, query: u64, library: u64, handles: Vec<Handle>, now: Time) {
        self.0.push_back(Set { query, library, handles, until: now + SET_FOR_MS });
        while self.0.len() > SETS_KEPT {
            self.0.pop_front();
        }
    }

    /// The set that holds `handle`, if it can still be picked from.
    pub fn with(&mut self, handle: Handle, library: u64, now: Time) -> Option<&Set> {
        self.0.retain(|set| now < set.until && set.library == library);
        self.0.iter().find(|set| set.handles.contains(&handle))
    }
}
