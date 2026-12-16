//! Send authority and check pacing for one canonical HTTPS origin.

use super::*;

pub const HELLO_FLOOR_MS: u64 = 1_000;
const QUIET_MS: u64 = 5 * 60_000;
pub(super) const REOPEN_HELLO_MS: u64 = 3_000;
// The transport's budget starts when it takes the effect. Bound effects that never get
// there too, allowing for startup delay and collecting the child's output on desktop.
pub(super) const DISPATCH_ROOM_MS: u64 = 7_000;
/// C61: how many times one call may go back to wait for a check after its write was refused
/// because the epoch moved. A server that keeps answering garbage cannot keep it waiting.
pub const REHOLD_MAX: u8 = 2;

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
        // K2: a parked answer's own limit wakes the driver, whatever else is quiet.
        let late = self.late_due().map(|due| due.max(self.line_clock().saturating_add(1)));
        [pending, expiry, late].into_iter().flatten().min()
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
        self.expire_late(out);
    }

    /// Sample at the first write permit. A previously released ask can lose authority
    /// while its transport is queued, connecting, or negotiating TLS.
    pub fn grant_ask(&mut self, ask: u64, at_ms: u64) -> bool {
        self.advance_line_clock(at_ms);
        self.expire_quiet_origins();
        if let Some(origin) = self.expired_line_origin() {
            self.invalidate(&origin);
        }
        // K10: a grant is a one-use permit: a second for the same ask is refused, and holds
        // nothing again (it was written once already).
        if self.live.as_ref().is_some_and(|live| live.flight.iter().any(|flight| flight.id == ask && flight.granted)) {
            return false;
        }
        if !self.waits_for(ask) {
            self.hold_again(ask);
            return false;
        }
        let Some(live) = self.live.as_mut() else { return false };
        if let Some(flight) = live.flight.iter_mut().find(|flight| flight.id == ask) {
            flight.granted = true;
            flight.unsent = None;
            match flight.what {
                // K2, L2: a deed written stays "written" until the app has taken its result.
                Purpose::App { request, endpoint, .. } if endpoint.written_deed() => {
                    if let Some(call) = self.calls.get_mut(&request) {
                        call.written = true;
                    }
                }
                // L3: what a password change, force out or held-history answer that ends with
                // nothing behind it says depends on whether it was written.
                Purpose::ChangePassword => live.password_written = true,
                Purpose::ForceOut { device, .. } if !live.force_written.contains(&device) => live.force_written.push(device),
                Purpose::HeldHistory { said: Some(_), .. } => live.held.answer_written = true,
                _ => {}
            }
        }
        true
    }

    /// C61 (R2): a pressed deed refused at its write **only** because its origin's epoch moved,
    /// or its backend is no longer confirmed (another call's answer could not be read), goes
    /// back to wait for the check, as an ask held before it was handed out does (C37). Nothing
    /// of it was written. Every other reason stands: Offline, no network, another server seen,
    /// past its time, another session or life, the caller gone. Its caller hears nothing yet:
    /// it is sent under a new number once a check names our backend ([`Client::release_held`]),
    /// or fails with the check ([`Client::check_not_confirmed`]). A grant is not a step, so it
    /// cannot ask the check itself: the check falls due a moment from now, and the driver's next
    /// wake (or any step before it, [`Client::ask_for_held`]) asks it. Says whether it was held
    /// again.
    pub(super) fn hold_again(&mut self, ask: u64) -> bool {
        let now = self.line_clock();
        let Some(live) = self.live.as_ref() else { return false };
        if live.offline || self.line_network_down || live.stranger || live.too_old.is_some() {
            return false;
        }
        let Some(flight) = live.flight.iter().find(|flight| flight.id == ask && flight.held.is_none()) else { return false };
        let Some(expected) = flight.expected else { return false };
        let moved = flight.epoch != self.epoch(&flight.origin) || self.confirmed(&flight.origin) != Some(expected);
        if !moved
            || flight.granted
            || flight.unsent.is_none()
            || flight.reheld >= REHOLD_MAX
            || flight.until.is_none_or(|until| now >= until)
            || self.seen(&flight.origin).is_some_and(|seen| seen != expected)
            || !self.may_hold_again(&flight.what)
        {
            return false;
        }
        let origin = flight.origin.clone();
        let due = now.saturating_add(1);
        // A recap Accept waits as C53 holds one: its status checked again in the new epoch,
        // and sent only while it is still the one the person saw.
        if matches!(flight.what, Purpose::RecapNotice { .. }) {
            let held = self.hold_accept_again(ask);
            if held {
                self.check_later(&origin, due);
            }
            return held;
        }
        let Some(live) = self.live.as_mut() else { return false };
        let Some(flight) = live.flight.iter_mut().find(|flight| flight.id == ask) else { return false };
        let Some(unsent) = flight.unsent.take() else { return false };
        flight.held = Some((origin.clone(), unsent));
        flight.until = None;
        flight.reheld += 1;
        self.check_later(&origin, due);
        true
    }

    /// C61: the call is still the present session's (and life's, for a call bound to it).
    fn may_hold_again(&self, what: &Purpose) -> bool {
        let Some(now) = self.app_session().filter(|now| !now.offline) else { return false };
        match what {
            Purpose::App { endpoint, scope, .. } => !endpoint.sharing() && now.scope.same_session(*scope)
                && (!endpoint.life_bound() || now.scope.life == scope.life),
            Purpose::RecapNotice { scope, accept: true } | Purpose::HeldHistory { scope, said: Some(_), .. } => now.scope == *scope,
            Purpose::ChangePassword | Purpose::ForceOut { .. } => true,
            _ => false,
        }
    }
}
