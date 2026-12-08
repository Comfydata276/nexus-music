//! C61 (K6): a delete written to the server whose answer was lost (it could not be read, never
//! came, or was parked and not confirmed). Whether it was done is not known, so core reads the
//! account's stats and lets the life tell: core's own life for the session, which only rises,
//! moved past the one the delete was made under, it was done. Reads go a short gap apart under
//! ONE limit from the first, each read's wait cut to what is left of it. Every read core
//! trusts at that limit still showing the old life: the server shows nothing deleted yet. No
//! read it could trust: it could not be confirmed. The apps only start this (by posting the
//! delete) and show its words.

use super::*;
use super::machine::hidden;

/// The one limit for a reconciliation, from its first read: about the time a person waits on
/// the sheet's "working" before being told something. A proxy that gave up on the delete while
/// the backend was still doing it has this long to land it.
pub const RECONCILE_MS: u64 = 10_000;
/// Between one read's end and the next read.
pub const RECONCILE_GAP_MS: u64 = 2_000;

pub(super) struct Reconcile {
    request: u64,
    /// The delete's session and the life it was made under.
    scope: AppScope,
    /// The line's clock at which it ends: its first read plus [`RECONCILE_MS`].
    deadline: u64,
    /// When the next read may go, while none is out.
    next_ms: u64,
    /// A read core trusts (current, or late and stamped by ours) showed the delete's own life.
    seen_old: bool,
}

impl Reconcile {
    pub(super) fn request(&self) -> u64 {
        self.request
    }
}

impl Client {
    /// A written delete's result is not known: core reconciles it. One at a time: another still
    /// being reconciled ends not confirmed.
    pub(super) fn unsure_deed(&mut self, request: u64, scope: AppScope, out: &mut Vec<Do>) {
        if self.live.as_ref().and_then(|live| live.reconcile.as_ref()).is_some_and(|earlier| earlier.request != request) {
            self.end_reconcile(AppResult::Unsure, out);
        }
        let now = self.line_clock();
        let Some(live) = self.live.as_mut() else {
            out.push(Do::AppResult { request, result: AppResult::Unsure });
            return;
        };
        // Its first read goes at the end of this step (`reconcile_step`), once everything the
        // step did to the origin (a failure's new epoch) is in place.
        live.reconcile = Some(Reconcile { request, scope, deadline: now.saturating_add(RECONCILE_MS), next_ms: now, seen_old: false });
    }

    /// After every step, and when one starts: ended by the life core holds, the session gone,
    /// nothing able to be sent, or its limit; else a read asked when one is due.
    pub(super) fn reconcile_step(&mut self, out: &mut Vec<Do>) {
        let Some(live) = self.live.as_ref() else { return };
        let Some(reconcile) = live.reconcile.as_ref() else { return };
        let (request, scope, deadline, next_ms, seen_old) =
            (reconcile.request, reconcile.scope, reconcile.deadline, reconcile.next_ms, reconcile.seen_old);
        let now = self.line_clock();
        let session = self.app_session().filter(|now| now.scope.same_session(scope));
        // The life core holds for this session only rises: an old body read late never takes
        // back a move already seen.
        if let Some(session) = session.filter(|session| session.scope.life > scope.life) {
            return self.end_reconcile(AppResult::Done { life: session.scope.life }, out);
        }
        let cut_off = session.is_none_or(|session| session.offline) || self.line_network_down || live.stranger || live.too_old.is_some();
        if cut_off {
            return self.end_reconcile(AppResult::Unsure, out);
        }
        if now >= deadline {
            return self.end_reconcile(if seen_old { AppResult::NotYet } else { AppResult::Unsure }, out);
        }
        if live.waiting(|what| matches!(what, Purpose::Reconcile { request: asked, .. } if *asked == request)) || now < next_ms {
            return;
        }
        let (Some(bearer), Some(head)) = (self.session(), self.head()) else { return self.end_reconcile(AppResult::Unsure, out) };
        let Some(body) = hidden(account::encode(&events::StatsRequest::summary(head))) else { return self.end_reconcile(AppResult::Unsure, out) };
        let within_ms = deadline - now;
        if !self.ask(Purpose::Reconcile { request, within_ms }, events::STATS_PATH, Some(&bearer), Some(body), out) {
            // Not askable (another server seen there, too old, too much out): not confirmed.
            self.end_reconcile(AppResult::Unsure, out);
        }
    }

    /// When the reconciliation next needs a step: its next read, or its limit.
    pub(super) fn reconcile_due(&self) -> Option<u64> {
        let live = self.live.as_ref()?;
        let reconcile = live.reconcile.as_ref()?;
        let reading = live.waiting(|what| matches!(what, Purpose::Reconcile { request, .. } if *request == reconcile.request));
        let due = if reading { reconcile.deadline } else { reconcile.next_ms.min(reconcile.deadline) };
        Some(due.max(self.line_clock().saturating_add(1)))
    }

    /// The reconciliation's one limit, while one runs.
    pub(super) fn reconcile_deadline(&self) -> Option<u64> {
        self.live.as_ref()?.reconcile.as_ref().map(|reconcile| reconcile.deadline)
    }

    fn end_reconcile(&mut self, result: AppResult, out: &mut Vec<Do>) {
        let Some(live) = self.live.as_mut() else { return };
        let Some(reconcile) = live.reconcile.take() else { return };
        let request = reconcile.request;
        live.flight.retain(|flight| !matches!(flight.what, Purpose::Reconcile { request: asked, .. } if asked == request));
        out.push(Do::AppResult { request, result });
    }

    /// The app's caller gave up on the delete: nothing more is read for it.
    pub(super) fn reconcile_caller_gone(&mut self, request: u64) {
        if let Some(live) = self.live.as_mut()
            && live.reconcile.as_ref().is_some_and(|reconcile| reconcile.request == request)
        {
            live.reconcile = None;
            live.flight.retain(|flight| !matches!(flight.what, Purpose::Reconcile { request: asked, .. } if asked == request));
        }
    }

    /// A read's answer. Its receipt goes through `common` as every answer's does (a late one
    /// with no stamp parked for a check); the life it moves is what ends the reconciliation
    /// (`reconcile_step`). Only a read core trusts counts as seeing the old life.
    pub(super) fn answered_reconcile(&mut self, request: u64, status: u16, body: &[u8], from: AnswerContext, given: &Given, out: &mut Vec<Do>) {
        let reply = outcome(events::read_stats_reply(status, body));
        let taken = self.common(reply, from, given, out);
        let now = self.line_clock();
        let trusted = from.current || from.stamp.is_some();
        let Some(reconcile) = self.live.as_mut().and_then(|live| live.reconcile.as_mut()).filter(|reconcile| reconcile.request == request) else { return };
        reconcile.next_ms = now.saturating_add(RECONCILE_GAP_MS);
        if let Some(Outcome::Done(_, seen)) = taken
            && trusted
            && (seen.backend, seen.account, seen.restore, seen.life) == (reconcile.scope.backend, reconcile.scope.account, reconcile.scope.restore, reconcile.scope.life)
        {
            reconcile.seen_old = true;
        }
    }

    /// A read failed, timed out, or was not written: the next is due after the gap.
    pub(super) fn reconcile_read_failed(&mut self, request: u64) {
        let now = self.line_clock();
        if let Some(reconcile) = self.live.as_mut().and_then(|live| live.reconcile.as_mut()).filter(|reconcile| reconcile.request == request) {
            reconcile.next_ms = now.saturating_add(RECONCILE_GAP_MS);
        }
    }
}
