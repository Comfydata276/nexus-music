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

#[derive(Default)]
pub(super) struct HeldHistory {
    enabled: bool,
    offer: Option<(String, BackendId, u64)>,
    now: Option<(AppScope, History)>,
    /// Asked for this session in this epoch.
    checked: Option<(AppScope, u64)>,
    asked_at: Option<u64>,
    /// Something happened that may have changed it: looked at again, at the pace.
    look_again: bool,
    later: Option<AppScope>,
    /// The answer pressed and not settled.
    answer: Option<(AppScope, Said)>,
    /// That answer itself, while it waits for a look that was out when it was pressed.
    waits: Option<Answer>,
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
}

impl Client {
    pub fn held_status(&self) -> Option<HeldStatus> {
        let live = self.live.as_ref()?;
        let scope = self.app_session()?.scope;
        let recap_first = || self.recap_status().is_some_and(|recap| recap.row() == RecapRow::Checking);
        live.held.held(scope).then(|| HeldStatus {
            account: JournalAccount { backend_id: scope.backend, account: scope.account },
            ask: !live.offline && !recap_first() && !live.held.later.is_some_and(|later| later.same_session(scope)),
            working: live.held.answer.is_some(),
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
            // Not from under an answer that is on its way: how it ended is shown there.
            HeldInput::Later | HeldInput::Turned if live.held.answer.is_some() => {}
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
        if !self.history_held() || self.live.as_ref().is_some_and(|live| live.held.answer.is_some()) { return; }
        let looking = self.live.as_ref().is_some_and(|live| live.waiting(|what| matches!(what, Purpose::HeldHistory { .. })));
        let mut answer = answer;
        let waits = if looking { answer.take() } else { None };
        let words = if waits.is_some() {
            None
        } else if answer.is_none() {
            Some(words::HELD_NO_PASSWORD)
        } else if self.ask_held(scope, Some(said), answer, out) {
            None
        } else {
            Some(words::HELD_UNREACHED)
        };
        let Some(live) = self.live.as_mut() else { return };
        live.held.answer = words.is_none().then_some((scope, said));
        live.held.waits = waits;
        live.held.words = words.map(str::to_owned);
    }

    fn ask_held(&mut self, scope: AppScope, said: Option<Said>, answer: Option<Answer>, out: &mut Vec<Do>) -> bool {
        let (Some(session), Some(head)) = (self.session(), self.head()) else { return false };
        let Some(body) = hidden(account::encode(&Request { head, answer })) else { return false };
        self.ask(Purpose::HeldHistory { scope, said }, held::PATH, Some(&session), Some(body), out)
    }

    /// After every step.
    pub(super) fn held_due(&mut self, out: &mut Vec<Do>) {
        self.waiting_answer_due(out);
        // An answer with nothing of it out any more and no result: cut off, dropped, unread.
        // What the history is now is asked, and says what became of it.
        if let Some(live) = self.live.as_mut()
            && live.held.answer.is_some() && live.held.waits.is_none()
            && !live.flight.iter().any(|flight| matches!(flight.what, Purpose::HeldHistory { said: Some(_), .. }))
        {
            live.held.answer = None;
            live.held.words = Some(words::HELD_UNREACHED.to_owned());
            live.held.checked = None;
        }
        let now = self.line_clock();
        if self.held_look_due().is_none_or(|due| now < due) { return; }
        let Some((scope, epoch)) = self.held_authority() else { return };
        if self.ask_held(scope, None, None, out) && let Some(live) = self.live.as_mut() {
            live.held.checked = Some((scope, epoch));
            live.held.asked_at = Some(now);
            live.held.look_again = false;
        }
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
        if live.waiting(|what| matches!(what, Purpose::HeldHistory { .. })) { return None; }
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
        if !from.current || self.app_session().is_none_or(|session| session.scope != scope) { return; }
        let Some(live) = self.live.as_mut() else { return };
        match taken {
            Some(Outcome::Done(now, seen)) if (seen.restore, seen.life) == (scope.restore, scope.life) => {
                let was_held = live.held.held(scope);
                live.held.now = Some((scope, now.history));
                if now.history == History::Held { return; }
                let seen_by_the_person = was_held && !live.held.later.is_some_and(|later| later.same_session(scope));
                live.held.answer = None;
                live.held.waits = None;
                live.held.words = None;
                live.held.said = match said {
                    Some(Said::Keep) => Some(words::HELD_KEPT),
                    Some(Said::DeleteAgain) => Some(words::HELD_DELETED),
                    // Answered by a call whose answer was lost, or on another device.
                    None => seen_by_the_person.then_some(words::HELD_SETTLED),
                };
                if was_held { self.history_opened(out); }
            }
            Some(Outcome::Refused(why, _)) if said.is_some() => {
                live.held.answer = None;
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
