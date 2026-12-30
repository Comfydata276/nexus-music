//! C61 (K1, K2): answers that came after their origin's epoch moved, with no stamp to say which
//! backend wrote them. A deed's or an app call's answer is parked whole: no verdict of it is
//! given to anyone (the app, the password sheet, the devices list) until a check of its origin
//! names our backend; then it goes to its own handler, as a late answer stamped by ours would.
//! A check that names another server, fails, or does not come by the parked answer's own limit
//! settles it as not confirmed: a deed written, not known (the devices list asked again, a
//! delete reconciled); a read, not reached. Each parked answer is settled on its own merits:
//! one that cannot be taken never stops another being taken.

use super::*;

/// K2: how long a parked answer waits for its origin's check: the check's own limit, the room
/// for the app to send it, and the floor between two checks. Past it, not confirmed.
pub(super) const LATE_WITHIN_MS: u64 = HELLO_WITHIN_MS + DISPATCH_ROOM_MS + HELLO_FLOOR_MS;
/// K2: the most answers parked at once; one more settles the oldest as not confirmed.
const LATE_MAX: usize = 16;

impl Late {
    /// The app call a parked answer still owes a result to.
    pub(super) fn parked_request(&self) -> Option<u64> {
        match &self.deed {
            Some(Parked { what: Purpose::App { request, .. }, caller_gone: false, .. }) => Some(*request),
            _ => None,
        }
    }
}

impl Purpose {
    /// K1: a deed written to the server (a password change, a force out, a held-history answer)
    /// or an app call that is not sharing's: a late answer with no stamp is parked whole for its
    /// handler.
    pub(super) fn parks_late(&self) -> bool {
        match self {
            Purpose::ChangePassword | Purpose::ForceOut { .. } | Purpose::HeldHistory { said: Some(_), .. } => true,
            Purpose::App { endpoint, .. } => !endpoint.sharing(),
            _ => false,
        }
    }
}

impl Client {
    /// K1: parks a late answer with no stamp, whole, and asks a check of its origin.
    pub(super) fn park(&mut self, origin: String, what: Purpose, status: u16, bytes: &[u8], out: &mut Vec<Do>) {
        let parked = Parked { what, status, body: Zeroizing::new(bytes.to_vec()), caller_gone: false };
        self.park_late(origin, None, Some(parked), out);
    }

    /// The receipt of a late answer with no stamp whose own part was dealt with (`common`).
    pub(super) fn park_receipt(&mut self, origin: String, seen: Seen, out: &mut Vec<Do>) {
        self.park_late(origin, Some(seen), None, out);
    }

    fn park_late(&mut self, origin: String, seen: Option<Seen>, deed: Option<Parked>, out: &mut Vec<Do>) {
        let generation = self.generation;
        let now = self.line_clock();
        let is_held = deed.as_ref().is_some_and(|parked| matches!(parked.what, Purpose::HeldHistory { .. }));
        // Held-history answers share ONE reconciliation budget across parking and look-ups;
        // every other call type keeps `LATE_WITHIN_MS` unchanged.
        let until = now.saturating_add(if is_held { RECONCILE_MS } else { LATE_WITHIN_MS });
        let no_check = self.line_network_down || self.live.as_ref().is_none_or(|live| live.offline);
        if no_check {
            // No check is coming (Offline, no network): not confirmed at once.
            return self.late_not_confirmed(Late { origin, generation, seen, deed, until }, out);
        }
        let Some(live) = self.live.as_mut() else { return };
        if is_held {
            live.held.parked_at = Some(now);
        }
        let oldest = (live.late.len() >= LATE_MAX).then(|| live.late.remove(0));
        live.late.push(Late { origin: origin.clone(), generation, seen, deed, until });
        if let Some(oldest) = oldest {
            self.late_not_confirmed(oldest, out);
        }
        self.ask_check(&origin, out);
    }

    /// C2, K1: a check of `origin` named our backend: each answer parked there is taken, on
    /// its own merits: a receipt absorbed; a whole answer given to its own handler as a late
    /// answer stamped by ours.
    pub(super) fn settle_late_confirmed(&mut self, origin: &str, named: BackendId, given: &Given, out: &mut Vec<Do>) {
        let at = canonical(origin);
        let ours = self.live.as_ref().and_then(|live| live.saved.as_ref())
            .is_some_and(|saved| canonical(&saved.nexus) == at && BackendId::from_hex(&saved.backend_id) == Some(named));
        if !ours {
            return self.settle_late_unconfirmed(origin, out);
        }
        for late in self.take_late(|late| canonical(&late.origin) == at) {
            if late.generation != self.generation {
                self.late_not_confirmed(late, out);
                continue;
            }
            if let Some(seen) = late.seen {
                self.absorb(seen, out);
            }
            if let Some(parked) = late.deed {
                self.late_given(&late.origin, parked, named, given, out);
            }
        }
    }

    /// C2, K1: a check of `origin` did not name our backend: nothing parked there is taken.
    pub(super) fn settle_late_unconfirmed(&mut self, origin: &str, out: &mut Vec<Do>) {
        let at = canonical(origin);
        for late in self.take_late(|late| canonical(&late.origin) == at) {
            self.late_not_confirmed(late, out);
        }
    }

    /// K2: no check is coming (Offline, no network): nothing parked is taken.
    pub(super) fn settle_all_late(&mut self, out: &mut Vec<Do>) {
        for late in self.take_late(|_| true) {
            self.late_not_confirmed(late, out);
        }
    }

    /// K2: parked answers whose check has not settled them by their own limit.
    pub(super) fn expire_late(&mut self, out: &mut Vec<Do>) {
        let now = self.line_clock();
        for late in self.take_late(|late| now >= late.until) {
            self.late_not_confirmed(late, out);
        }
    }

    /// K2: the soonest a parked answer reaches its limit, for the driver's wake.
    pub(super) fn late_due(&self) -> Option<u64> {
        self.live.as_ref()?.late.iter().map(|late| late.until).min()
    }

    /// K2: the app's caller gave up: a parked answer to it still has its receipt taken on a
    /// check that names our backend, and gives no result.
    pub(super) fn late_caller_gone(&mut self, request: u64) {
        if let Some(live) = self.live.as_mut() {
            for late in &mut live.late {
                if late.parked_request() == Some(request)
                    && let Some(parked) = late.deed.as_mut()
                {
                    parked.caller_gone = true;
                }
            }
        }
    }

    fn take_late(&mut self, which: impl Fn(&Late) -> bool) -> Vec<Late> {
        let Some(live) = self.live.as_mut() else { return Vec::new() };
        let (taken, kept): (Vec<Late>, Vec<Late>) = std::mem::take(&mut live.late).into_iter().partition(which);
        live.late = kept;
        taken
    }

    /// A parked answer's verdict, now that a check named our backend.
    fn late_given(&mut self, origin: &str, parked: Parked, named: BackendId, given: &Given, out: &mut Vec<Do>) {
        let from = AnswerContext { current: false, stamp: Some(named) };
        let Parked { what, status, body, caller_gone } = parked;
        // MUST 3: a terminal answer ("this session has ended", "data put back"), now known to
        // be our server's: the deed was refused, not done, and the ending is obeyed, as a late
        // one stamped by ours would be.
        if let Outcome::Refused(why @ (Why::SessionEnded | Why::DataPutBack), _) = outcome(account::read_reply::<SignedOut>(status, &body)) {
            match what {
                Purpose::App { request, .. } if !caller_gone => out.push(Do::AppResult { request, result: AppResult::Stopped }),
                Purpose::App { .. } => {}
                what => self.stale_terminal(what),
            }
            self.terminal_reply(origin, named, Some(named), Ending::Session(why), given.now_ms, out);
            return;
        }
        match what {
            Purpose::ForceOut { device, session } => {
                let outcome = outcome(account::read_reply::<ForcedOut>(status, &body));
                self.answered_force_out(device, session, outcome, from, given, out);
            }
            Purpose::ChangePassword => {
                let outcome = outcome(account::read_reply::<PasswordChanged>(status, &body));
                self.answered_change(outcome, from, given, out);
            }
            Purpose::HeldHistory { scope, said, .. } => {
                self.answered_held(scope, said, status, &body, from, given, out);
            }
            Purpose::App { request, endpoint, scope, write } => {
                let result = self.answer_for_app(endpoint, scope, write, status, &body, from, given, out);
                if !caller_gone {
                    self.give_app_result(request, endpoint, scope, result, out);
                }
            }
            _ => {}
        }
    }

    /// MUST 3: a password change or a force out our server refused with an ending: not done.
    fn stale_terminal(&mut self, what: Purpose) {
        match what {
            Purpose::ChangePassword => self.set_password(PasswordState::NotChanged, 0),
            Purpose::ForceOut { device, .. } => self.force_out_refused(device, super::words::Devices::NotSignedOut),
            _ => {}
        }
    }

    /// A parked answer not taken: its receipt dropped; an app call ends unreachable, or, for a
    /// deed written, not known (a delete goes to its reconciliation); a password change or a
    /// force out says it could not be confirmed. A sign-out since: the app call stopped (the
    /// account it was made for is gone), unless it was a deed written: not known.
    fn late_not_confirmed(&mut self, late: Late, out: &mut Vec<Do>) {
        let Some(parked) = late.deed else { return };
        if parked.caller_gone {
            return;
        }
        let ended = late.generation != self.generation;
        match parked.what {
            Purpose::App { request, endpoint, scope, .. } => {
                let result = match () {
                    _ if endpoint.written_deed() => AppResult::Unsure,
                    _ if ended => AppResult::Stopped,
                    _ => AppResult::Unreachable,
                };
                self.give_app_result(request, endpoint, scope, result, out);
            }
            // The sheet and the list were reset with the account.
            _ if ended => {}
            what => {
                self.written_unconfirmed(&what, out);
            }
        }
    }

    /// An app call's result, given: a written delete not known goes to its reconciliation
    /// first (K6), and its result comes from that.
    pub(super) fn give_app_result(&mut self, request: u64, endpoint: app_calls::Endpoint, scope: AppScope, result: AppResult, out: &mut Vec<Do>) {
        if result == AppResult::Unsure && endpoint.written_deed() {
            self.unsure_deed(request, scope, out);
        } else {
            out.push(Do::AppResult { request, result });
        }
    }
}
