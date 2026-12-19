//! H1: a listening history the server holds, asked about once and answered.
//!
//! A server put back to a copy from before a person deleted their history has that history
//! again, and holds it: it is shown to nobody and added to by nobody until the person says
//! what becomes of it. Putting data back ends every session, so a hold always comes before a
//! sign-in; what the history is is asked once for each session, again in each new epoch while
//! it is held, and never of a server that does not offer it ([`held::CAPABILITY`]) nor by an
//! app that cannot put the question ([`HeldInput::Enable`]).
//!
//! **While it is held nothing is sent of either journal.** The plays wait in the files they
//! are written to anyway, as they do while the server is away, and go up in their order as
//! soon as the server says the history is open: at this device's answer, or at another's,
//! which this one hears of by asking again when more plays wait, when the line says the
//! account's history changed, and in a new epoch.
//!
//! An answer that went and whose result is not known is not called anything: the server is
//! asked what the history is now, and that settles it.
//!
//! **One call about it is out at a time.** An answer pressed while the server is being asked
//! waits for that look and goes when it is back, so no look from before an answer can come in
//! after it. A wait shows as an answer on its way does.

use super::machine::{hidden, request_id};
use super::*;
use crate::nexus::events::held::{self, Answer, History, Now, Request};

/// The least time between two looks at a history known to be held.
pub const HELD_LOOK_MS: u64 = 15_000;
/// The same while the server has given no answer that could be used.
const UNKNOWN_LOOK_MS: u64 = 60_000;

pub enum HeldInput {
    /// The app can put the question to the person. Without it the machine never asks.
    Enable,
    /// "Keep it".
    Keep,
    /// "Delete it again", with the Nexus password.
    DeleteAgain { password: Typed },
    /// "Later": not asked again while the app runs, unless the person opens it or signs in
    /// again. The next start asks.
    Later,
    /// The person opens the question themselves.
    Open,
    /// The person went to the password or back from it: what was said of the answer before is
    /// not of what they see now.
    Turned,
}

impl fmt::Debug for HeldInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Enable => "Enable",
            Self::Keep => "Keep",
            Self::DeleteAgain { .. } => "DeleteAgain(..)",
            Self::Later => "Later",
            Self::Open => "Open",
            Self::Turned => "Turned",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Said {
    Keep,
    DeleteAgain,
}

/// What the app shows of it. There is none until the server has said, for this session, that
/// the history is held.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct HeldStatus {
    pub account: JournalAccount,
    /// The question is to be on screen: not put off, not Offline, and not before it is known
    /// whether the recap notice is to be read first ([`RecapRow::Checking`] always ends).
    pub ask: bool,
    /// An answer is on its way: no other press is taken.
    pub working: bool,
    /// What is shown beside the buttons: why the last answer was not taken.
    pub words: Option<String>,
}

struct HeldReconcile {
    /// The session and life the written answer (or pre-retry check) was made under.
    scope: AppScope,
    /// The line's clock at which reconciliation ends: start plus [`RECONCILE_MS`].
    deadline: u64,
    /// When the next reconciliation look may go, while none is out.
    next_ms: u64,
    /// Clock time of the last trusted `History::Held` look, cleared whenever a later look fails
    /// or returns an untrusted/unusable reply.
    last_held_at: Option<u64>,
    /// A fresh retry pressed after an unconfirmed result: sent only once a trusted look says Held.
    retry: Option<(Said, Answer)>,
}

#[derive(Default)]
pub(super) struct HeldHistory {
    enabled: bool,
    offer: Option<(String, BackendId, u64)>,
    now: Option<(AppScope, History)>,
    /// Asked for this session in this epoch.
    checked: Option<(AppScope, u64)>,
    /// The look interrupted by a play upload's 503. Give its replacement one turn.
    pub(super) interrupted: Option<(AppScope, u64)>,
    asked_at: Option<u64>,
    /// Something happened that may have changed it: looked at again, at the pace.
    look_again: bool,
    later: Option<AppScope>,
    /// The answer pressed and not settled.
    answer: Option<(AppScope, Said)>,
    /// Whether the current answer's write was granted.
    pub(super) answer_written: bool,
    /// When a late unstamped reply to the current answer was parked, so parking and any
    /// subsequent reconciliation share ONE [`RECONCILE_MS`] budget.
    pub(super) parked_at: Option<u64>,
    /// After an unconfirmed result, a trusted look must confirm `History::Held` before any
    /// fresh retry answer is sent.
    needs_look: bool,
    /// That answer itself, while it waits for a look that was out when it was pressed.
    waits: Option<Answer>,
    /// Bounded reconciliation of a written answer whose reply was lost (or a retry waiting for
    /// a trusted look after an unconfirmed result).
    reconcile: Option<HeldReconcile>,
    words: Option<String>,
    /// How it ended, once, for the app to say.
    said: Option<&'static str>,
}

impl HeldHistory {
    pub(super) fn clear_scope(&mut self) {
        *self = Self { enabled: self.enabled, offer: self.offer.take(), said: self.said.take(), ..Self::default() };
    }

    /// Plays that cannot go up: a reason to look whether they can now.
    pub(super) fn more_waits(&mut self, more: bool) {
        self.look_again |= more;
    }

    pub(super) fn held(&self, scope: AppScope) -> bool {
        self.enabled && self.now == Some((scope, History::Held))
    }

    pub(super) fn working(&self) -> bool {
        self.answer.is_some() || self.reconcile.is_some()
    }
}

impl Client {
    pub fn held_status(&self) -> Option<HeldStatus> {
        let live = self.live.as_ref()?;
        let scope = self.app_session()?.scope;
        let recap_first = || self.recap_status_all().is_some_and(|recap| recap.row() == Some(RecapRow::Checking));
        live.held.held(scope).then(|| HeldStatus {
            account: JournalAccount { backend_id: scope.backend, account: scope.account },
            ask: !live.offline && !recap_first() && !live.held.later.is_some_and(|later| later.same_session(scope)),
            working: live.held.working(),
            words: live.held.words.clone(),
        })
    }

    /// How the question ended, for the app to say once. Drained each turn.
    pub fn take_held_said(&mut self) -> Option<&'static str> {
        self.live.as_mut()?.held.said.take()
    }

    /// The signed-in account's history is known to be held: nothing is sent to it.
    pub(super) fn history_held(&self) -> bool {
        self.live.as_ref().zip(self.app_session()).is_some_and(|(live, session)| live.held.held(session.scope))
    }

    pub(super) fn heard_held_hello(&mut self, origin: &str, hello: &proto::Hello) {
        if self.confirmed(origin) != Some(hello.id) { return; }
        let epoch = self.epoch(origin);
        let Some(live) = &mut self.live else { return };
        if hello.speaks.meets(&SPEAKS) && hello.does(proto::HAS_ACCOUNTS) && hello.does(held::CAPABILITY) {
            live.held.offer = Some((origin.to_owned(), hello.id, epoch));
        } else if live.held.offer.as_ref().is_some_and(|(at, ..)| at == origin) {
            // Put back to a server from before this: it holds and says "denied", as it did.
            live.held.offer = None;
            live.held.clear_scope();
        }
    }

    fn held_authority(&self) -> Option<(AppScope, u64)> {
        let live = self.live.as_ref()?;
        let (origin, backend, epoch) = live.held.offer.as_ref()?;
        let ours = live.held.enabled && !live.offline && !self.line_network_down && self.may_send()
            && self.active_origin() == Some(origin) && self.confirmed(origin) == Some(*backend) && self.epoch(origin) == *epoch;
        let scope = self.app_session()?.scope;
        (ours && scope.backend == *backend).then_some((scope, *epoch))
    }

    /// A retry must not keep invalidating the first look before it can answer.
    /// Keep the origin fence. Wait for a new look, then only while it is out:
    /// even if that look fails, plays get their turn again.
    pub(super) fn upload_unavailable(&mut self) {
        if let Some(live) = self.live.as_mut()
            && live.waiting(|what| matches!(what, Purpose::HeldHistory { said: None, .. }))
        {
            live.held.interrupted = live.held.checked;
        }
    }

    pub(super) fn interrupted_look(&self) -> Option<(AppScope, u64)> {
        let held = &self.live.as_ref()?.held;
        let old = held.interrupted?;
        (self.app_session()?.scope == old.0 && held.now.is_none_or(|(scope, _)| scope != old.0)).then_some(old)
    }

    /// Yield only to work with a deadline or a scheduled wake. The old epoch
    /// alone promises neither: confirmation can lapse while the device sleeps.
    pub(super) fn look_before_upload(&self) -> bool {
        let Some(old) = self.interrupted_look() else { return false };
        let Some(live) = &self.live else { return false };
        live.waiting(|what| matches!(what, Purpose::HeldHistory { said: None, .. }))
            || (live.held.checked == Some(old) && (self.held_look_due().is_some() || self.server_check_coming()))
    }

    /// Something may have changed it elsewhere.
    pub(super) fn held_may_have_changed(&mut self) {
        if let Some(live) = self.live.as_mut() {
            live.held.look_again = true;
        }
    }

    pub(super) fn held_input(&mut self, input: HeldInput, given: &Given, out: &mut Vec<Do>) {
        let scope = self.app_session().map(|session| session.scope);
        let Some(live) = self.live.as_mut() else { return };
        match input {
            HeldInput::Enable => live.held.enabled = true,
            // Not from under an answer that is on its way or reconciling: how it ended is shown there.
            HeldInput::Later | HeldInput::Turned if live.held.working() => {}
            HeldInput::Turned => live.held.words = None,
            HeldInput::Later => {
                live.held.later = scope;
                live.held.words = None;
            }
            HeldInput::Open => {
                live.held.later = None;
                live.held.look_again = true;
            }
            HeldInput::Keep => self.answer_held(Said::Keep, Some(Answer::Keep {}), out),
            HeldInput::DeleteAgain { password } => {
                let answer = request_id(given).zip(Password::presented(password.expose()))
                    .map(|(request_id, password)| Answer::DeleteAgain { request_id, password });
                self.answer_held(Said::DeleteAgain, answer, out);
            }
        }
    }

    fn answer_held(&mut self, said: Said, answer: Option<Answer>, out: &mut Vec<Do>) {
        let Some(scope) = self.app_session().map(|session| session.scope) else { return };
        if !self.history_held() || self.live.as_ref().is_some_and(|live| live.held.working()) { return; }
        let Some(answer) = answer else {
            if let Some(live) = self.live.as_mut() {
                live.held.words = Some(words::HELD_NO_PASSWORD.to_owned());
            }
            return;
        };
        // After an unconfirmed result, the outstanding lookup always goes first: the retry waits
        // as working inside the same reconciliation bound and is sent only once a trusted look
        // has confirmed `History::Held`.
        if self.live.as_ref().is_some_and(|live| live.held.needs_look) {
            let now = self.line_clock();
            let Some(live) = self.live.as_mut() else { return };
            live.held.words = None;
            live.held.parked_at = None;
            live.held.reconcile = Some(HeldReconcile {
                scope,
                deadline: now.saturating_add(RECONCILE_MS),
                next_ms: now,
                last_held_at: None,
                retry: Some((said, answer)),
            });
            return;
        }
        let looking = self.live.as_ref().is_some_and(|live| live.waiting(|what| matches!(what, Purpose::HeldHistory { .. })));
        let mut answer = Some(answer);
        let waits = if looking { answer.take() } else { None };
        let words = if waits.is_some() {
            None
        } else if self.ask_held(scope, Some(said), answer, None, out) {
            None
        } else {
            Some(words::HELD_UNREACHED)
        };
        let Some(live) = self.live.as_mut() else { return };
        live.held.answer = words.is_none().then_some((scope, said));
        live.held.answer_written = false;
        live.held.parked_at = None;
        live.held.waits = waits;
        live.held.words = words.map(str::to_owned);
    }

    fn ask_held(&mut self, scope: AppScope, said: Option<Said>, answer: Option<Answer>, within_ms: Option<u64>, out: &mut Vec<Do>) -> bool {
        let (Some(session), Some(head)) = (self.session(), self.head()) else { return false };
        let Some(body) = hidden(account::encode(&Request { head, answer })) else { return false };
        self.ask(Purpose::HeldHistory { scope, said, within_ms }, held::PATH, Some(&session), Some(body), out)
    }

    /// A written held-history answer whose reply was lost (timeout, cut, unreadable/5xx, or parked
    /// and not confirmed): stay working and ask the server what the history is now under ONE limit.
    pub(super) fn unsure_held(&mut self, scope: AppScope) {
        let now = self.line_clock();
        if self.app_session().is_none_or(|session| session.scope != scope) {
            return;
        }
        let Some(live) = self.live.as_mut() else { return };
        if !live.held.held(scope) {
            return;
        }
        let started = live.held.parked_at.take().unwrap_or(now);
        live.held.answer = None;
        live.held.answer_written = false;
        live.held.waits = None;
        live.held.words = None;
        live.held.checked = None;
        live.held.reconcile = Some(HeldReconcile {
            scope,
            deadline: started.saturating_add(RECONCILE_MS),
            next_ms: now,
            last_held_at: None,
            retry: None,
        });
    }

    /// After every step.
    pub(super) fn held_due(&mut self, out: &mut Vec<Do>) {
        self.waiting_answer_due(out);
        // An answer with nothing of it out (nor parked) any more and no result: if it belongs to
        // an older scope, drop it; if it was written, reconcile it; if it was never written, say
        // the server could not be reached.
        let orphan = self.live.as_ref().and_then(|live| {
            let (scope, _) = live.held.answer?;
            let backed = live.held.waits.is_some()
                || live.flight.iter().any(|flight| matches!(flight.what, Purpose::HeldHistory { said: Some(_), .. }))
                || live.late.iter().any(|late| matches!(late.deed.as_ref().map(|parked| &parked.what), Some(Purpose::HeldHistory { said: Some(_), .. })));
            (!backed).then_some((scope, live.held.answer_written))
        });
        if let Some((scope, written)) = orphan {
            if self.app_session().is_none_or(|session| session.scope != scope) {
                if let Some(live) = self.live.as_mut() {
                    live.held.answer = None;
                    live.held.answer_written = false;
                    live.held.parked_at = None;
                    live.held.waits = None;
                }
            } else if written {
                self.unsure_held(scope);
            } else if let Some(live) = self.live.as_mut() {
                live.held.answer = None;
                live.held.answer_written = false;
                live.held.parked_at = None;
                live.held.words = Some(words::HELD_UNREACHED.to_owned());
                live.held.checked = None;
            }
        }
        let reconciling = self.live.as_ref().is_some_and(|live| live.held.reconcile.is_some());
        if reconciling {
            self.held_reconcile_step(out);
            return;
        }
        let now = self.line_clock();
        if self.held_look_due().is_none_or(|due| now < due) { return; }
        let Some((scope, epoch)) = self.held_authority() else { return };
        if self.ask_held(scope, None, None, None, out) && let Some(live) = self.live.as_mut() {
            live.held.checked = Some((scope, epoch));
            live.held.asked_at = Some(now);
            live.held.look_again = false;
        }
    }

    fn held_reconcile_step(&mut self, out: &mut Vec<Do>) {
        let Some(live) = self.live.as_ref() else { return };
        let Some(reconcile) = live.held.reconcile.as_ref() else { return };
        let (scope, deadline, next_ms, last_held_at, has_retry) = (
            reconcile.scope,
            reconcile.deadline,
            reconcile.next_ms,
            reconcile.last_held_at,
            reconcile.retry.is_some(),
        );
        let now = self.line_clock();
        let session = self.app_session().filter(|session| session.scope == scope);
        if session.is_none() || !live.held.held(scope) {
            self.clear_held_reconcile();
            return;
        }
        let cut_off = session.is_none_or(|session| session.offline)
            || self.line_network_down
            || live.stranger
            || live.too_old.is_some();
        if cut_off {
            return self.end_held_reconcile(words::HELD_UNCONFIRMED, false);
        }
        let waiting = live.waiting(|what| matches!(what, Purpose::HeldHistory { .. }));
        if now >= deadline {
            // "That didn't go through. Try again." only when the LAST look was a fresh trusted
            // `History::Held` right up to the limit and nothing after it failed or stayed silent.
            let fresh_held = !has_retry
                && !waiting
                && last_held_at.is_some_and(|at| {
                    at.saturating_add(RECONCILE_GAP_MS) >= deadline
                        && now.saturating_sub(at) <= RECONCILE_GAP_MS
                });
            return self.end_held_reconcile(
                if fresh_held { words::HELD_STILL_HELD } else { words::HELD_UNCONFIRMED },
                fresh_held,
            );
        }
        if waiting || now < next_ms {
            return;
        }
        let within_ms = deadline - now;
        if !self.ask_held(scope, None, None, Some(within_ms), out) {
            self.end_held_reconcile(words::HELD_UNCONFIRMED, false);
        }
    }

    fn end_held_reconcile(&mut self, words: &str, confirmed_held: bool) {
        let authority = confirmed_held.then(|| self.held_authority()).flatten();
        let now = self.line_clock();
        let Some(live) = self.live.as_mut() else { return };
        live.held.reconcile = None;
        live.held.answer = None;
        live.held.answer_written = false;
        live.held.parked_at = None;
        live.held.needs_look = !confirmed_held;
        live.held.words = Some(words.to_owned());
        live.held.checked = authority;
        live.held.asked_at = Some(now);
        live.flight.retain(|flight| !matches!(flight.what, Purpose::HeldHistory { within_ms: Some(_), .. }));
    }

    fn clear_held_reconcile(&mut self) {
        let Some(live) = self.live.as_mut() else { return };
        live.held.reconcile = None;
        live.held.answer = None;
        live.held.answer_written = false;
        live.held.parked_at = None;
        live.held.needs_look = false;
        live.flight.retain(|flight| !matches!(flight.what, Purpose::HeldHistory { within_ms: Some(_), .. }));
    }

    pub(super) fn held_reconcile_due(&self) -> Option<u64> {
        let live = self.live.as_ref()?;
        let reconcile = live.held.reconcile.as_ref()?;
        let reading = live.waiting(|what| matches!(what, Purpose::HeldHistory { said: None, .. }));
        let due = if reading { reconcile.deadline } else { reconcile.next_ms.min(reconcile.deadline) };
        Some(due.max(self.line_clock().saturating_add(1)))
    }

    pub(super) fn held_reconcile_deadline(&self) -> Option<u64> {
        self.live.as_ref()?.held.reconcile.as_ref().map(|reconcile| reconcile.deadline)
    }

    pub(super) fn held_reconcile_read_failed(&mut self) {
        let now = self.line_clock();
        if let Some(reconcile) = self.live.as_mut().and_then(|live| live.held.reconcile.as_mut()) {
            reconcile.last_held_at = None;
            reconcile.next_ms = now.saturating_add(RECONCILE_GAP_MS);
        }
    }

    #[cfg(test)]
    pub(super) fn held_working_orphan(&self) -> bool {
        let Some(live) = self.live.as_ref() else { return false };
        if !self.held_status().is_some_and(|status| status.working) {
            return false;
        }
        let backed = live.held.waits.is_some()
            || live.held.reconcile.is_some()
            || live.flight.iter().any(|flight| matches!(flight.what, Purpose::HeldHistory { said: Some(_), .. }))
            || live.late.iter().any(|late| matches!(late.deed.as_ref().map(|parked| &parked.what), Some(Purpose::HeldHistory { said: Some(_), .. })));
        !backed
    }

    /// The answer that waited for a look: the look is back, or lost, and it goes now. If the look
    /// said there is nothing to answer any more, it was dropped with that.
    fn waiting_answer_due(&mut self, out: &mut Vec<Do>) {
        let Some(live) = self.live.as_mut() else { return };
        if live.held.waits.is_none() || live.waiting(|what| matches!(what, Purpose::HeldHistory { .. })) { return; }
        let (answer, pressed) = (live.held.waits.take(), live.held.answer.take());
        // Not for another account, session or life than it was pressed in.
        if let Some((scope, said)) = pressed && self.app_session().is_some_and(|session| session.scope == scope) {
            self.answer_held(said, answer, out);
        }
    }

    /// When the server is next asked what the history is, for the line's `next_ms`.
    pub(super) fn held_look_due(&self) -> Option<u64> {
        let authority = self.held_authority()?;
        let live = self.live.as_ref()?;
        if live.held.working() || live.waiting(|what| matches!(what, Purpose::HeldHistory { .. })) { return None; }
        let state = live.held.now.filter(|(scope, _)| *scope == authority.0).map(|(_, history)| history);
        match state {
            // It can only be held by a put-back, which ends this session.
            Some(History::Open) => None,
            _ if live.held.checked != Some(authority) => Some(self.line_clock()),
            Some(History::Held) if !live.held.look_again => None,
            _ => {
                let gap = if state.is_some() { HELD_LOOK_MS } else { UNKNOWN_LOOK_MS };
                Some(live.held.asked_at.map_or(0, |at| at.saturating_add(gap)).max(self.line_clock()))
            }
        }
    }

    pub(super) fn answered_held(&mut self, scope: AppScope, said: Option<Said>, status: u16, body: &[u8], from: AnswerContext, given: &Given, out: &mut Vec<Do>) {
        let reply = outcome(account::read_reply::<Now>(status, body));
        let taken = self.common(reply, from, given, out);
        let trusted = from.current || from.stamp == Some(scope.backend);
        let now_ms = self.line_clock();
        if self.app_session().is_none_or(|session| session.scope != scope) { return; }
        if said.is_none()
            && let Some(reconcile) = self.live.as_mut().and_then(|live| live.held.reconcile.as_mut()).filter(|reconcile| reconcile.scope == scope)
        {
            reconcile.last_held_at = None;
            reconcile.next_ms = now_ms.saturating_add(RECONCILE_GAP_MS);
        }
        if !trusted { return; }
        let Some(live) = self.live.as_mut() else { return };
        match taken {
            Some(Outcome::Done(now, seen))
                if (seen.backend, seen.account, seen.restore, seen.life)
                    == (scope.backend, scope.account, scope.restore, scope.life) =>
            {
                if live.held.now == Some((scope, History::Open)) { return; }
                let was_held = live.held.held(scope);
                live.held.now = Some((scope, now.history));
                live.held.interrupted = None;
                if now.history == History::Held {
                    live.held.needs_look = false;
                    let retry = live.held.reconcile.as_mut()
                        .filter(|reconcile| reconcile.scope == scope)
                        .and_then(|reconcile| reconcile.retry.take());
                    if let Some((retry_said, retry_answer)) = retry {
                        live.held.reconcile = None;
                        self.answer_held(retry_said, Some(retry_answer), out);
                        return;
                    }
                    if let Some(reconcile) = live.held.reconcile.as_mut().filter(|reconcile| reconcile.scope == scope) {
                        reconcile.last_held_at = Some(now_ms);
                    } else if live.held.words.as_deref() == Some(words::HELD_UNCONFIRMED) {
                        live.held.words = Some(words::HELD_STILL_HELD.to_owned());
                    }
                    return;
                }
                let seen_by_the_person = was_held && !live.held.later.is_some_and(|later| later.same_session(scope));
                live.held.answer = None;
                live.held.answer_written = false;
                live.held.parked_at = None;
                live.held.needs_look = false;
                live.held.waits = None;
                live.held.reconcile = None;
                live.held.words = None;
                live.held.said = match said {
                    Some(Said::Keep) => Some(words::HELD_KEPT),
                    Some(Said::DeleteAgain) => Some(words::HELD_DELETED),
                    // Answered by a call whose answer was lost, or on another device.
                    None => seen_by_the_person.then_some(words::HELD_SETTLED),
                };
                if was_held { self.history_opened(out); }
            }
            Some(Outcome::Refused(Why::NotDealtWith, _)) | Some(Outcome::Nothing) if said.is_some() => {
                self.unsure_held(scope);
            }
            Some(Outcome::Refused(why, _)) if said.is_some() => {
                live.held.answer = None;
                live.held.answer_written = false;
                live.held.parked_at = None;
                live.held.words = Some(match why {
                    Why::WrongLogin => words::HELD_WRONG_PASSWORD.to_owned(),
                    Why::TooManyTries { seconds } => words::too_many_tries(seconds),
                    Why::Busy { seconds: Some(seconds) } => words::held_busy(seconds),
                    _ => {
                        // "Denied": nothing is held any more, most likely answered elsewhere.
                        live.held.checked = None;
                        words::HELD_NOT_TAKEN.to_owned()
                    }
                });
            }
            _ => {}
        }
    }

    /// The server takes plays again: what each journal holds back because it did not is let
    /// go, and goes up now, the older journal first.
    fn history_opened(&mut self, out: &mut Vec<Do>) {
        let Some(live) = self.live.as_mut() else { return };
        live.sending.history_opened();
        live.recap.history_opened();
        self.events_due(out);
    }
}
