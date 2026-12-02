//! Send authority and check pacing for one canonical HTTPS origin.

use super::*;

pub const HELLO_FLOOR_MS: u64 = 1_000;
const QUIET_MS: u64 = 5 * 60_000;
pub(super) const REOPEN_HELLO_MS: u64 = 3_000;
// The transport's budget starts when it takes the effect. Bound effects that never get
// there too, allowing for startup delay and collecting the child's output on desktop.
pub(super) const DISPATCH_ROOM_MS: u64 = 7_000;

#[derive(Default)]
pub(super) struct OriginState {
    pub epoch: u64,
    // Sightings drive presentation. Only a hello in this epoch grants send authority.
    pub seen: Option<BackendId>,
    pub confirmed: Option<BackendId>,
    pub heard: u64,
    pub next_hello: u64,
    pub hello: Option<(u64, u64)>,
    pub verify_due: Option<u64>,
    pub sign_in: Option<Pending>,
    pub ending: Option<Ending>,
}

impl OriginState {
    fn quiet(&self, now: u64) -> bool {
        self.confirmed.is_some() && now.saturating_sub(self.heard) > QUIET_MS
    }
}

/// Legacy endings wait for one check in the epoch created on receipt. Any subsequent
/// boundary clears it. A note owns its verdict even when there is no signed-in session.
pub(super) enum Ending {
    Session(Why),
    Note { backend: BackendId, session: u64, why: Why },
}

impl Client {
    pub(super) fn origin_state(&self, origin: &str) -> Option<&OriginState> {
        self.origins.get(&canonical(origin))
    }

    pub(super) fn origin_state_mut(&mut self, origin: &str) -> &mut OriginState {
        self.origins.entry(canonical(origin)).or_default()
    }

    pub(super) fn epoch(&self, origin: &str) -> u64 {
        self.origin_state(origin).map_or(0, |state| state.epoch)
    }

    pub(super) fn confirmed(&self, origin: &str) -> Option<BackendId> {
        self.origin_state(origin)?.confirmed
    }

    pub(super) fn invalidate(&mut self, origin: &str) {
        let state = self.origin_state_mut(origin);
        state.epoch = state.epoch.checked_add(1).expect("origin epoch exhausted");
        state.confirmed = None;
        state.ending = None;
        if let Some((id, _)) = state.hello.take()
            && let Some(live) = self.live.as_mut()
            && let Some(index) = live.flight.iter().position(|flight| flight.id == id)
            && let Purpose::Hello(pending) = live.flight.remove(index).what
        {
            self.origin_state_mut(origin).sign_in = Some(pending);
        }
    }

    pub(super) fn invalidate_origins(&mut self) {
        let origins: Vec<_> = self.origins.keys().cloned().collect();
        for origin in origins {
            self.invalidate(&origin);
        }
    }

    pub(super) fn observed_hello(&mut self, origin: &str, backend: BackendId) {
        let now = self.line_clock();
        if self.confirmed(origin).is_some_and(|seen| seen != backend) {
            self.invalidate(origin);
        } else {
            let state = self.origin_state_mut(origin);
            state.confirmed = Some(backend);
            state.heard = now;
        }
        self.origin_state_mut(origin).seen = Some(backend);
    }

    pub(super) fn heard_at(&mut self, origin: &str) {
        let now = self.line_clock();
        self.origin_state_mut(origin).heard = now;
    }

    pub(super) fn can_check(&self, origin: &str, now: u64) -> bool {
        self.origin_state(origin).is_none_or(|state| {
            state.hello.is_none_or(|(_, until)| until <= now) && state.next_hello <= now
        })
    }

    pub(super) fn check_finished(&mut self, origin: &str, ask: u64, fast: bool) {
        let after = self.line_clock().saturating_add(HELLO_FLOOR_MS);
        let state = self.origin_state_mut(origin);
        if state.hello.is_some_and(|(id, _)| id == ask) {
            state.hello = None;
            if !fast {
                state.next_hello = state.next_hello.max(after);
            }
        }
    }

    pub(super) fn check_later(&mut self, origin: &str, due: u64) {
        let state = self.origin_state_mut(origin);
        state.verify_due = Some(state.verify_due.map_or(due, |before| before.min(due)));
    }

    pub(super) fn flush_checks(&mut self, out: &mut Vec<Do>) {
        if self.line_network_down || self.live.as_ref().is_none_or(|live| live.offline) {
            return;
        }
        let now = self.line_clock();
        let due: Vec<_> = self.origins.iter().filter(|(origin, state)| {
            self.can_check(origin, now)
                && (state.sign_in.is_some() || state.verify_due.is_some_and(|due| due <= now))
        }).map(|(origin, _)| origin.clone()).collect();
        for origin in due {
            let Some(live) = self.live.as_ref() else { return };
            if live.flight.len() >= FLIGHT_MAX {
                self.origin_state_mut(&origin).next_hello = now.saturating_add(HELLO_FLOOR_MS);
                continue;
            }
            let state = self.origin_state_mut(&origin);
            let purpose = if state.ending.is_some() {
                Purpose::Verify { origin: origin.clone() }
            } else {
                state.sign_in.take().map_or_else(|| Purpose::Verify { origin: origin.clone() }, Purpose::Hello)
            };
            state.verify_due = None;
            self.ask(purpose, proto::HELLO, None, None, out);
        }
    }

    #[cfg(test)]
    pub(super) fn check_scheduled(&self, origin: &str) -> bool {
        let now = self.line_clock();
        let wake = self.next_line_ms();
        self.origin_state(origin).is_some_and(|state| {
            state.hello.is_some_and(|(id, until)| until > now && self.live.as_ref().is_some_and(|live| {
                live.flight.iter().any(|flight| flight.id == id && flight.epoch == state.epoch)
            })) || state.verify_due.is_some_and(|due| {
                let due = due.max(state.next_hello);
                due > now && wake.is_some_and(|wake| wake <= due)
            })
        }) || (self.active_origin() == Some(origin) && self.recheck_due().is_some_and(|due| {
            due > now && wake.is_some_and(|wake| wake <= due)
        }))
    }

    pub(super) fn confirmation_wake(&self) -> Option<u64> {
        let pending = if self.line_network_down || self.live.as_ref().is_none_or(|live| live.offline) {
            None
        } else {
            self.origins.values().filter_map(|state| {
                let due = if state.sign_in.is_some() { Some(self.line_clock()) } else { state.verify_due }?;
                Some(due.max(state.next_hello).max(state.hello.map_or(0, |(_, until)| until)))
            }).min()
        };
        let expiry = self.live.as_ref().and_then(|live| live.flight.iter().filter_map(|flight| flight.until).min());
        [pending, expiry].into_iter().flatten().min()
    }

    pub(super) fn expire_quiet_origins(&mut self) {
        let now = self.line_clock();
        let quiet: Vec<_> = self.origins.iter().filter(|(_, state)| state.quiet(now))
            .map(|(origin, _)| origin.clone()).collect();
        for origin in quiet {
            self.invalidate(&origin);
        }
    }

    pub(super) fn expire_authority(&mut self, given: &Given, out: &mut Vec<Do>) {
        let now = self.line_clock();
        self.expire_quiet_origins();
        let ids: Vec<_> = self.live.as_ref().into_iter()
            .flat_map(|live| &live.flight)
            .filter(|flight| flight.until.is_some_and(|until| now >= until))
            .map(|flight| flight.id).collect();
        for ask in ids {
            self.failed(ask, Failure { how: How::Timeout, inside: None, permission: None }, given, out);
        }
    }

    /// Sample at the first write permit. A previously released ask can lose authority
    /// while its transport is queued, connecting, or negotiating TLS.
    pub fn grant_ask(&mut self, ask: u64, at_ms: u64) -> bool {
        self.advance_line_clock(at_ms);
        self.expire_quiet_origins();
        if let Some(origin) = self.expired_line_origin() {
            self.invalidate(&origin);
        }
        if !self.waits_for(ask) {
            return false;
        }
        if let Some(flight) = self.live.as_mut().and_then(|live| live.flight.iter_mut().find(|flight| flight.id == ask)) {
            flight.granted = true;
        }
        true
    }
}
