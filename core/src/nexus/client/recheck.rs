//! C29: **while an account is signed in but unverified, and the app has said neither Offline
//! nor no network, core asks the Nexus server again on a back-off of its own**, until its
//! `hello` names the backend the session belongs to. A start with the server down (a
//! redeploy) left the session unverified, and with it the line, Requests and sharing, until the
//! network changed or the app was restarted.
//!
//! The back-off, less up to a quarter at random: 2, 4, 8, then every 15 s for the first two
//! minutes of a series (a redeploy is usually back within them), then 30 s doubling to 5
//! minutes. An answer that is not the Nexus server at all and is not a proxy's "the server is
//! not there" (a 4xx page, a 200 that is not the hello) doubles on to 15 minutes. A fresh series, asked at once: the
//! network coming back, Offline turned off, a start, the app in use again, or `Reconnect`.
//!
//! The due time is woken by the line's `next_ms` (both apps wake on it) and, failing that, by
//! the app's tick.
//!
//! C32: every call is automatic and waits for the series' due time, unless the app has said
//! **the person is waiting for the server** ([`Press::WaitingForServer`], at a press that needs
//! it): then the check is asked at once (if none is in flight and none was asked in the last
//! 15 s), and the series is brought to its quick spacing without restarting its ramp.

use super::*;

/// The first re-check after a failed one.
pub const RECHECK_FIRST_MS: u64 = 2_000;
/// The most between checks in the first two minutes of a series.
pub const RECHECK_QUICK_MS: u64 = 15_000;
/// How long a series stays quick.
pub const RECHECK_QUICK_FOR_MS: u64 = 2 * 60_000;
/// The ceiling while the server is not there (no answer, or a proxy's 502, 503, 504).
pub const RECHECK_MAX_MS: u64 = 5 * 60_000;
/// The ceiling while something that is not the Nexus server answers at its address.
pub const RECHECK_STRANGE_MAX_MS: u64 = 15 * 60_000;

/// The re-check's series.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Recheck {
    /// When the next check is asked.
    pub(super) due_ms: Option<u64>,
    /// The next delay; None starts a series.
    delay_ms: Option<u64>,
    /// The last check was answered by something that is not the Nexus server.
    strange: bool,
    /// When the series' first check failed.
    began_ms: u64,
}

impl Recheck {
    /// A series has begun: a check has failed since it was fresh.
    pub(super) fn begun(&self) -> bool {
        self.delay_ms.is_some()
    }
}

impl Client {
    /// The rule's condition: signed in, the session not verified this run, the app neither
    /// Offline nor without a network. A backend of another id, or one too old, answered: that
    /// is an answer, not an absence, and is not asked again here.
    pub(super) fn wants_recheck(&self) -> bool {
        let Some(live) = self.live.as_ref() else { return false };
        let Some(saved) = live.saved.as_ref().filter(|_| live.signed_in()) else { return false };
        // A different server answering at the address is watched on the slow series too, so
        // that ours coming back there restores the session (C37); it is never "checking".
        !live.offline && !self.line_network_down && live.too_old.is_none()
            && BackendId::from_hex(&saved.backend_id).is_some_and(|backend| self.seen(&saved.nexus) != Some(backend))
    }

    pub(super) fn recheck_in_flight(&self) -> bool {
        let Some(live) = self.live.as_ref() else { return false };
        let Some(origin) = live.saved.as_ref().map(|saved| saved.nexus.as_str()) else { return false };
        live.flight.iter().any(|flight| {
            flight.epoch == self.epoch(origin) && matches!(&flight.what, Purpose::Verify { origin: asked } if asked == origin)
        })
    }

    /// A fresh series, asked at once (the network back, Offline off, a start, in use again,
    /// `Reconnect`).
    pub(super) fn recheck_now(&mut self, now_ms: u64) {
        if let Some(live) = self.live.as_mut() {
            live.recheck = Recheck { due_ms: Some(now_ms), ..Recheck::default() };
        }
    }

    /// The check asked at the Nexus server's address failed. `strange`: something that is not
    /// the Nexus server answered, and not with a status that says the server is not there.
    pub(super) fn recheck_failed(&mut self, strange: bool) {
        let now = self.line_clock();
        if let Some(live) = self.live.as_mut() {
            live.recheck.strange = strange;
            // The series has begun: the next is asked after its delay.
            if live.recheck.delay_ms.is_none() {
                live.recheck.delay_ms = Some(RECHECK_FIRST_MS);
                live.recheck.began_ms = now;
            }
        }
    }

    /// After every step: keep the rule. Asks when due; schedules the next when nothing is in
    /// flight; forgets the series when the rule does not hold.
    pub(super) fn keep_rechecking(&mut self, given: &Given, now_ms: u64, out: &mut Vec<Do>) {
        self.keep_rechecking_series(given, now_ms, out);
        // A list waiting on the check says why it is not there once none is out or due soon,
        // and is shown so in this same step.
        self.settle_devices_wait();
        self.show(given, out);
    }

    fn keep_rechecking_series(&mut self, given: &Given, now_ms: u64, out: &mut Vec<Do>) {
        if !self.wants_recheck() {
            if let Some(live) = self.live.as_mut() {
                live.recheck = Recheck::default();
            }
            return;
        }
        if self.recheck_in_flight() {
            if let Some(live) = self.live.as_mut() {
                live.recheck.due_ms = None;
            }
            return;
        }
        let Some(live) = self.live.as_mut() else { return };
        // Due, or a fresh series (nothing has failed since it began): asked now. After a
        // failure with nothing due: the next is scheduled.
        let ask_now = match live.recheck.due_ms {
            Some(due) => now_ms >= due,
            None => live.recheck.delay_ms.is_none(),
        };
        if ask_now {
            live.recheck.due_ms = None;
            let origin = live.saved.as_ref().map(|saved| saved.nexus.clone()).unwrap_or_default();
            if !self.ask(Purpose::Verify { origin }, proto::HELLO, None, None, out) {
                if let Some(live) = self.live.as_mut() && live.recheck.delay_ms.is_none() {
                    live.recheck.delay_ms = Some(RECHECK_FIRST_MS);
                    live.recheck.began_ms = now_ms;
                }
                self.schedule_recheck(given, now_ms);
            }
        } else if live.recheck.due_ms.is_none() {
            self.schedule_recheck(given, now_ms);
        }
    }

    fn schedule_recheck(&mut self, given: &Given, now_ms: u64) {
        let Some(live) = self.live.as_mut() else { return };
        let quick = now_ms.saturating_sub(live.recheck.began_ms) < RECHECK_QUICK_FOR_MS;
        let ceiling = match () {
            _ if quick => RECHECK_QUICK_MS,
            _ if live.recheck.strange => RECHECK_STRANGE_MAX_MS,
            _ => RECHECK_MAX_MS,
        };
        let delay = live.recheck.delay_ms.unwrap_or(RECHECK_FIRST_MS).min(ceiling);
        let jitter = given.random.as_ref().map_or(0, |random| random.spread(b"session recheck", delay / 4));
        live.recheck.due_ms = Some(now_ms.saturating_add(delay - jitter));
        live.recheck.delay_ms = Some(delay.saturating_mul(2).min(ceiling));
    }

    /// The session's re-check has begun and its next check is not due yet: a hello at the
    /// active origin waits for it.
    pub(super) fn recheck_waits(&self, origin: &str) -> bool {
        let Some(live) = self.live.as_ref() else { return false };
        live.saved.as_ref().is_some_and(|saved| saved.nexus == origin)
            && live.recheck.begun()
            && live.recheck.due_ms.is_some_and(|due| self.line_clock() < due)
    }

    /// **The person is waiting for the server now** ([`Press::WaitingForServer`], C32). Signed
    /// in, not Offline, no other backend heard at the address, the session not verified, or
    /// its backend seen but not confirmed in this epoch (a cut call cleared it, C53):
    /// - the session's check is asked at once if none is in flight and none was asked in the
    ///   last [`RECHECK_QUICK_MS`] (by anything: the series, a call in its place, the person);
    /// - otherwise the series' next check is due no later than that gap after the last one;
    /// - the series is brought to its quick spacing (its next delay at most
    ///   [`RECHECK_QUICK_MS`]) without restarting its ramp; and its quick phase is counted
    ///   from now unless the person's waiting began one within the last
    ///   [`RECHECK_QUICK_FOR_MS`].
    ///
    /// So the person's waiting adds at most one check per 15 s, for as long as they keep
    /// waiting, to what the series asks.
    pub(super) fn person_waiting(&mut self, out: &mut Vec<Do>) {
        let now = self.line_clock();
        let Some(live) = self.live.as_ref() else { return };
        let Some(saved) = live.saved.as_ref().filter(|_| live.signed_in()) else { return };
        if live.offline || live.stranger || live.too_old.is_some() {
            return;
        }
        let Some(backend) = BackendId::from_hex(&saved.backend_id) else { return };
        // Verified in this epoch: nothing to ask. A backend seen whose confirmation a cut call
        // cleared (C53) is asked as an unverified one is: until a hello in this epoch names it,
        // nothing that needs the server's yes can be asked.
        if self.confirmed(&saved.nexus) == Some(backend) {
            return;
        }
        let seen_here = self.seen(&saved.nexus) == Some(backend);
        let origin = saved.nexus.clone();
        let in_flight = self.recheck_in_flight();
        let Some(live) = self.live.as_mut() else { return };
        if live.person_quick_ms.is_none_or(|at| now >= at.saturating_add(RECHECK_QUICK_FOR_MS)) {
            live.person_quick_ms = Some(now);
            live.recheck.began_ms = now;
        }
        if let Some(delay) = live.recheck.delay_ms {
            live.recheck.delay_ms = Some(delay.min(RECHECK_QUICK_MS));
        }
        if in_flight {
            return;
        }
        match live.verify_asked_ms.filter(|at| now < at.saturating_add(RECHECK_QUICK_MS)) {
            Some(at) => {
                let soon = at.saturating_add(RECHECK_QUICK_MS).max(now.saturating_add(RECHECK_FIRST_MS));
                if seen_here {
                    // The series does not run for a backend seen this run (C29); the address's
                    // own check is due instead, woken by the line's `next_ms` (C53).
                    self.check_later(&origin, soon);
                } else if live.recheck.begun() {
                    live.recheck.due_ms = Some(live.recheck.due_ms.map_or(soon, |due| due.min(soon)));
                }
            }
            None => {
                self.ask(Purpose::Verify { origin }, proto::HELLO, None, None, out);
            }
        }
    }

    /// The session's check is wanted and out, or due within [`RECHECK_QUICK_MS`] (C34).
    pub(super) fn session_checking(&self) -> bool {
        let now = self.line_clock();
        self.wants_recheck() && !self.live.as_ref().is_some_and(|live| live.stranger)
            && (self.recheck_in_flight() || self.recheck_due().is_some_and(|due| due <= now.saturating_add(RECHECK_QUICK_MS)))
    }

    /// When "checking" next turns true by time alone: the quick spacing before a check that
    /// is due further off (C34), for the line's `next_ms`.
    pub(super) fn recheck_checking_from(&self) -> Option<u64> {
        let now = self.line_clock();
        self.recheck_due().map(|due| due.saturating_sub(RECHECK_QUICK_MS)).filter(|at| *at > now)
    }

    /// When the next re-check is due, for the line's `next_ms`.
    pub(super) fn recheck_due(&self) -> Option<u64> {
        let live = self.live.as_ref()?;
        let scheduled = self.active_origin().and_then(|origin| {
            let state = self.origin_state(origin)?;
            self.wants_recheck().then(|| state.verify_due.map(|at| {
                at.max(state.next_hello).max(state.hello.map_or(0, |(_, until)| until))
            })).flatten()
        });
        [live.recheck.due_ms, scheduled].into_iter().flatten().min()
    }
}

/// For the tests' search: the rule's condition as the code has it, a check in flight, the
/// next due time, and the line's clock.
#[cfg(test)]
#[derive(Debug)]
pub(super) struct RecheckLook {
    pub wanting: bool,
    pub in_flight: bool,
    pub due_ms: Option<u64>,
    pub now_ms: u64,
}

#[cfg(test)]
impl Client {
    pub(super) fn recheck_look(&self) -> RecheckLook {
        RecheckLook { wanting: self.wants_recheck(), in_flight: self.recheck_in_flight(), due_ms: self.recheck_due(), now_ms: self.line_clock() }
    }
}
