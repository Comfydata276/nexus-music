//! What the account lines tell the Jams. The registry of lines writes here under its own lock,
//! a step or two for each thing that happens, and only for an account a Jam watches; a Jam's
//! turn reads it under its own. So neither ever waits for the other's work.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use nexus_core::nexus::account::{AccountId, DeviceId, SessionId};
use nexus_core::nexus::jam::seat::{Fact, Seat};
use tokio::sync::Notify;

/// More than this untaken and the rest cannot be followed: the run ends.
const WAITING: usize = 64;

#[derive(Default)]
pub(crate) struct Feed {
    watched: Mutex<HashMap<AccountId, Watched>>,
    /// Woken when there is something to take, or a deadline may have moved.
    pub wake: Notify,
}

struct Watched {
    /// Whose sign-out ends it, though no line of it may be open.
    host: (DeviceId, SessionId),
    facts: Vec<Fact>,
}

impl Feed {
    fn watched(&self) -> MutexGuard<'_, HashMap<AccountId, Watched>> {
        self.watched.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Follow this account from now. Called with the lines locked, so that nothing falls
    /// between what is seen of them and what is followed.
    pub fn watch(&self, account: AccountId, host: (DeviceId, SessionId)) {
        self.watched().entry(account).or_insert_with(|| Watched { host, facts: Vec::new() });
    }

    /// Follow on only those that `host` still names someone for.
    pub fn follow(&self, host: impl Fn(AccountId) -> Option<Option<(DeviceId, SessionId)>>) {
        self.watched().retain(|account, watched| match host(*account) {
            None => false,
            Some(host) => {
                watched.host = host.unwrap_or(watched.host);
                true
            }
        });
    }

    pub fn host(&self, account: AccountId) -> Option<(DeviceId, SessionId)> {
        self.watched().get(&account).map(|watched| watched.host)
    }

    pub fn push(&self, account: AccountId, fact: Fact) {
        if let Some(watched) = self.watched().get_mut(&account) {
            note(&mut watched.facts, fact);
            self.wake.notify_one();
        }
    }

    pub fn push_all(&self, fact: Fact) {
        for watched in self.watched().values_mut() {
            note(&mut watched.facts, fact);
        }
        self.wake.notify_one();
    }

    /// All that has happened since the last time.
    pub fn take(&self) -> Vec<(AccountId, Fact)> {
        self.watched().iter_mut().flat_map(|(account, watched)| watched.facts.drain(..).map(|fact| (*account, fact))).collect()
    }
}

fn note(facts: &mut Vec<Fact>, fact: Fact) {
    if let (Some(Fact::Seat(last)), Fact::Seat(seat)) = (facts.last_mut(), &fact)
        && same_grant(last, seat)
    {
        // Sound begun is kept: it starts the quiet time again.
        *last = *seat;
        return;
    }
    if facts.len() < WAITING {
        facts.push(fact);
    } else {
        facts.clear();
        facts.push(Fact::Restored);
    }
}

/// The later of the two says all that the earlier did.
fn same_grant(last: &Option<Seat>, seat: &Option<Seat>) -> bool {
    match (last, seat) {
        (None, None) => true,
        (Some(last), Some(seat)) => {
            (last.device, last.act, last.away, last.car) == (seat.device, seat.act, seat.away, seat.car) && (seat.sounding || !last.sounding)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::nexus::line::Act;

    fn seat(act: u64, sounding: bool) -> Fact {
        Fact::Seat(Some(Seat { device: DeviceId::new(1).unwrap(), act: Act::new(act).unwrap(), away: false, sounding, car: false, quiet_since: None }))
    }

    #[test]
    fn what_happens_is_kept_in_order_within_a_bound() {
        let (feed, account) = (Feed::default(), AccountId::new(1).unwrap());
        let host = (DeviceId::new(1).unwrap(), SessionId::new(1).unwrap());
        feed.push(account, seat(1, true));
        assert!(feed.take().is_empty(), "nobody asked");
        feed.watch(account, host);
        // A report twenty times a second is one thing known; a stop after sound is another.
        for _ in 0..500 {
            feed.push(account, seat(1, false));
        }
        feed.push(account, seat(1, true));
        feed.push(account, seat(1, false));
        feed.push(account, seat(2, false));
        feed.push(account, Fact::Leaving(host.0));
        feed.push(account, seat(2, false));
        let facts: Vec<_> = feed.take().into_iter().map(|(_, fact)| fact).collect();
        assert_eq!(facts, [seat(1, true), seat(1, false), seat(2, false), Fact::Leaving(host.0), seat(2, false)]);
        for act in 1..=WAITING as u64 + 1 {
            feed.push(account, seat(act, false));
        }
        assert_eq!(feed.take(), [(account, Fact::Restored)]);
        feed.follow(|_| None);
        feed.push_all(Fact::Restored);
        assert!(feed.take().is_empty());
    }
}
