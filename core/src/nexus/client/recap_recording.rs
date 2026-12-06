//! Account-wide consent and the second journal's send cursor. The original
//! journal effects stay source-compatible with adapters that only record v3.

use super::machine::hidden;
use super::*;
use crate::nexus::events::recap::{self, NoticeRequest, NoticeStatus, ResultOfUpload, Row, Upload};

#[derive(Debug)]
pub enum RecapInput {
    /// Only adapters which can keep format 2 should enable it.
    Enable,
    /// Ask for the account's current choice again when the notice is opened.
    Refresh,
    /// The person pressed Accept on the notice `recap_status` offers. Held for that session
    /// (account, sign-in and life) and the notice status on screen until it can be sent (C53).
    Accept,
    /// The person put the notice off (Later, or the dialog closed): a held Accept is dropped.
    Later,
    Waiting { account: JournalAccount, life: u64, pending: u64, from_sequence: u64 },
    Read { read: u64, account: JournalAccount, life: u64, rows: Vec<Row> },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecapJournalDo {
    Read { read: u64, account: JournalAccount, life: u64, from_sequence: u64, max_events: usize, max_bytes: usize },
    Taken { account: JournalAccount, life: u64, ids: Vec<EventId>, at_ms: u64 },
    Refused { account: JournalAccount, life: u64, ids: Vec<EventId> },
    /// Apply after this many ordinary effects from the same turn.
    LifeMoved { account: JournalAccount, life: u64, after: usize },
    /// Apply after this many ordinary effects, before persisting the session ending.
    ResendAll { #[serde(serialize_with = "hex_id")] backend_id: BackendId, after: usize },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RecapStatus {
    pub account: JournalAccount,
    pub life: u64,
    /// When true, an adapter may durably switch this journal life to recap.
    pub confirmed: bool,
    pub notice: Option<&'static str>,
    /// An Accept is out or held: the dialog shows [`RecapStatus::words`] and does not take
    /// another press.
    pub accepting: bool,
    pub account_full: bool,
    /// The last Accept could not reach the server, and nothing is held: the next press tries
    /// again (C53).
    pub unreachable: bool,
    /// What the dialog shows beside its buttons while the notice is offered, in core's words:
    /// [`words::RECAP_ACCEPTING`] or [`words::RECAP_UNREACHED`]; `None` for nothing.
    pub words: Option<&'static str>,
}

/// C53: an Accept pressed while the server's yes cannot be asked yet. It is sent only for
/// this exact session (account, sign-in, life) and only while the account's notice status is
/// the one that was on screen at the press; it is dropped on any change of them, on Later,
/// on Offline, and when the check it waits for fails; it is taken (never sent twice) when the
/// Accept is asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HeldAccept {
    scope: AppScope,
    /// The account's notice status version the person saw the notice under.
    shown: u64,
}

#[derive(Default)]
pub(super) struct RecapSending {
    pub(super) enabled: bool,
    offer: Option<(String, BackendId, u64)>,
    // A notice answer is scoped to the exact session and its life.
    status: Option<(AppScope, NoticeStatus)>,
    checked: Option<(AppScope, u64)>,
    accept_held: Option<HeldAccept>,
    /// The last Accept for this session could not reach the server (C53).
    unreached: Option<AppScope>,
    waiting: Option<Waiting>,
    reading: Option<(u64, u64)>,
    next: Option<u64>,
    serial: u64,
    held: bool,
    storage_held: bool,
    storage_held_now: bool,
    blocked_read: Option<BlockedRead>,
    retry_at: Option<u64>,
    effects: Vec<RecapJournalDo>,
}

// Only a change that could make another read useful releases a failed attempt.
struct BlockedRead {
    flights: Vec<u64>,
    legacy_ready: bool,
    authority: Option<(AppScope, u64)>,
}

#[derive(Clone, Copy)]
struct Waiting {
    account: JournalAccount,
    life: u64,
    pending: u64,
    from_sequence: u64,
}

impl RecapSending {
    pub(super) fn clear_scope(&mut self) {
        let offer = self.offer.take();
        let enabled = self.enabled;
        let effects = std::mem::take(&mut self.effects);
        *self = Self { offer, enabled, effects, ..Self::default() };
    }

    pub(super) fn pause(&mut self) {
        self.checked = None;
        self.accept_held = None;
        self.unreached = None;
        self.reading = None;
        self.next = None;
        self.held = false;
        self.storage_held = false;
        self.storage_held_now = false;
        self.blocked_read = None;
        self.retry_at = None;
    }

    pub(super) fn note_unreached(&mut self, scope: AppScope) {
        self.unreached = Some(scope);
    }

    pub(super) fn reached(&mut self) {
        if self.storage_held && !self.storage_held_now {
            self.storage_held = false;
            self.held = false;
        }
        self.blocked_read = None;
    }
}

impl Live {
    pub(super) fn journals_life_moved(&mut self, account: JournalAccount, life: u64, out: &mut Vec<Do>) {
        out.push(Do::Journal(JournalDo::LifeMoved { account, life }));
        if self.recap.enabled {
            self.recap.effects.push(RecapJournalDo::LifeMoved { account, life, after: out.len() });
        }
    }

    pub(super) fn journals_resend_all(&mut self, backend_id: BackendId, out: &mut Vec<Do>) {
        out.push(Do::Journal(JournalDo::ResendAll { backend_id }));
        if self.recap.enabled {
            self.recap.effects.push(RecapJournalDo::ResendAll { backend_id, after: out.len() });
        }
    }
}

impl Client {
    /// Drain each turn. Lifecycle effects specify their position among that
    /// turn's ordinary effects so both journals move under the same durable fence.
    pub fn take_recap_journal(&mut self) -> Vec<RecapJournalDo> {
        self.live.as_mut().map_or_else(Vec::new, |live| std::mem::take(&mut live.recap.effects))
    }

    pub fn recap_status(&self) -> Option<RecapStatus> {
        let live = self.live.as_ref().filter(|live| live.recap.enabled)?;
        let scope = self.app_session()?.scope;
        let origin = self.active_origin()?;
        let (at, backend, _) = live.recap.offer.as_ref()?;
        if at != origin || *backend != scope.backend { return None; }
        let current = live.recap.status.as_ref().filter(|(owner, _)| *owner == scope).map(|(_, status)| status);
        let notice = current.filter(|status| status.version < recap::NOTICE_VERSION).map(|_| account::Notice::RECAP_TEXT);
        let accepting = live.recap.accept_held.is_some_and(|held| held.scope == scope)
            || live.waiting(|purpose| matches!(purpose, Purpose::RecapNotice { scope: asked, accept: true } if *asked == scope));
        let unreachable = !accepting && live.recap.unreached == Some(scope);
        Some(RecapStatus {
            account: JournalAccount { backend_id: scope.backend, account: scope.account },
            life: scope.life,
            confirmed: current.is_some_and(|status| status.version >= recap::NOTICE_VERSION),
            notice,
            accepting,
            account_full: current.is_some_and(|status| status.account_full),
            unreachable: notice.is_some() && unreachable,
            words: notice.and_then(|_| match () {
                _ if accepting => Some(words::RECAP_ACCEPTING),
                _ if unreachable => Some(words::RECAP_UNREACHED),
                _ => None,
            }),
        })
    }

    pub(super) fn heard_recap_hello(&mut self, origin: &str, hello: &proto::Hello) {
        if self.confirmed(origin) != Some(hello.id) { return; }
        let epoch = self.epoch(origin);
        let Some(live) = &mut self.live else { return; };
        let supported = hello.speaks.meets(&SPEAKS) && hello.does(proto::HAS_ACCOUNTS)
            && hello.does(recap::CAPABILITY) && hello.does(recap::NOTICE_CAPABILITY);
        if supported {
            live.recap.offer = Some((origin.to_owned(), hello.id, epoch));
        } else if live.recap.offer.as_ref().is_some_and(|(at, _, _)| at == origin) {
            live.recap.offer = None;
            live.recap.pause();
        }
    }

    pub(super) fn recap_authority(&self) -> Option<(AppScope, u64)> {
        let live = self.live.as_ref()?;
        let (origin, backend, epoch) = live.recap.offer.as_ref()?;
        if !live.recap.enabled || live.offline || self.line_network_down || !self.may_send()
            || self.active_origin() != Some(origin) || self.confirmed(origin) != Some(*backend)
            || self.epoch(origin) != *epoch
        {
            return None;
        }
        let scope = self.app_session()?.scope;
        (scope.backend == *backend).then_some((scope, *epoch))
    }

    pub(super) fn recap_input(&mut self, input: RecapInput, out: &mut Vec<Do>) {
        let Some(live) = &mut self.live else { return; };
        match input {
            RecapInput::Enable => live.recap.enabled = true,
            _ if !live.recap.enabled => {}
            RecapInput::Refresh => live.recap.checked = None,
            RecapInput::Accept => {
                if self.recap_status().is_some_and(|view| view.notice.is_some()) {
                    self.accept_recap_notice(out);
                }
            }
            RecapInput::Later => {
                live.recap.accept_held = None;
                live.recap.unreached = None;
            }
            RecapInput::Waiting { account, life, pending, from_sequence } => {
                if live.journal() != Some((account, life)) { return; }
                let more = live.recap.waiting.is_none_or(|waiting| waiting.pending < pending || waiting.from_sequence != from_sequence);
                live.recap.waiting = Some(Waiting { account, life, pending, from_sequence });
                if more {
                    live.recap.serial = live.recap.serial.wrapping_add(1);
                    live.recap.held = false;
                    live.recap.storage_held = false;
                    live.recap.blocked_read = None;
                }
            }
            RecapInput::Read { read, account, life, rows } => self.recap_read(read, account, life, rows, out),
        }
    }

    pub(super) fn recap_due(&mut self, given: &Given, out: &mut Vec<Do>) {
        if let Some(live) = &mut self.live {
            live.recap.storage_held_now = false;
        }
        self.keep_held_accept(out);
        let Some((scope, epoch)) = self.recap_authority() else { return; };
        let Some(live) = self.live.as_mut() else { return; };
        if live.recap.retry_at.is_some_and(|at| given.now_ms >= at) {
            live.recap.retry_at = None;
            live.recap.held = false;
        }
        if live.recap.checked != Some((scope, epoch)) {
            self.ask_recap_notice(false, out);
            return;
        }
        let account = JournalAccount { backend_id: scope.backend, account: scope.account };
        let legacy_ready = live.sending.legacy_drained(account, scope.life);
        if let Some(blocked) = &live.recap.blocked_read {
            let changed = blocked.authority != Some((scope, epoch))
                || (!blocked.legacy_ready && legacy_ready)
                || blocked.flights.iter().any(|id| !live.flight.iter().any(|flight| flight.id == *id));
            if !changed { return; }
            live.recap.blocked_read = None;
        }
        let state = &live.recap;
        if !legacy_ready || live.flight.len() >= FLIGHT_MAX || live.waiting(|purpose| matches!(purpose, Purpose::Events { .. } | Purpose::RecapEvents { .. }))
            || state.held || state.reading.is_some()
            || state.status.as_ref().is_none_or(|(for_scope, status)| *for_scope != scope || status.version < recap::NOTICE_VERSION)
        {
            return;
        }
        let Some(waiting) = state.waiting.filter(|waiting|
            (waiting.account, waiting.life) == (account, scope.life) && waiting.pending > 0
        ) else { return; };
        let from_sequence = state.next.unwrap_or(waiting.from_sequence);
        let read = self.next_read();
        if let Some(live) = &mut self.live {
            live.recap.reading = Some((read, live.recap.serial));
            live.recap.effects.push(RecapJournalDo::Read {
                read, account, life: scope.life, from_sequence,
                max_events: events::BATCH_EVENTS, max_bytes: events::BATCH_BYTES,
            });
        }
    }

    /// C53: the press is held for this session and the status on screen; `keep_held_accept`
    /// (this same step, and every step after) sends it once the server's yes can be asked,
    /// after a check of the account's status in the current epoch. Without authority the
    /// person is waiting for the server (C32): its check is asked at once.
    fn accept_recap_notice(&mut self, out: &mut Vec<Do>) {
        let Some(scope) = self.app_session().map(|session| session.scope) else { return; };
        let Some(live) = &mut self.live else { return; };
        let Some(shown) = live.recap.status.as_ref().filter(|(owner, _)| *owner == scope).map(|(_, status)| status.version) else { return; };
        live.recap.unreached = None;
        if live.waiting(|purpose| matches!(purpose, Purpose::RecapNotice { scope: asked, accept: true } if *asked == scope)) {
            return;
        }
        live.recap.accept_held = Some(HeldAccept { scope, shown });
        if self.recap_authority().is_none() {
            self.person_waiting(out);
        }
    }

    /// C53: a held Accept is sent when, and only when, the server's yes can be asked for the
    /// session it was pressed in, with the account's status still the one on screen, checked
    /// in the current epoch. It is dropped when any of that changes, and when nothing will
    /// ask the server for it (the check failed, Offline, no network): the dialog then says the
    /// server could not be reached, and the next press asks again.
    fn keep_held_accept(&mut self, out: &mut Vec<Do>) {
        let Some(held) = self.live.as_ref().and_then(|live| live.recap.accept_held) else { return; };
        let offered = self.recap_status().is_some_and(|view| view.notice.is_some() && view.account.account == held.scope.account);
        let Some(live) = self.live.as_mut() else { return; };
        let shown = live.recap.status.as_ref().filter(|(owner, _)| *owner == held.scope).map(|(_, status)| status.version);
        if !offered || self.app_session().map(|session| session.scope) != Some(held.scope) || shown != Some(held.shown) {
            if let Some(live) = self.live.as_mut() { live.recap.accept_held = None; }
            return;
        }
        let Some(live) = self.live.as_ref() else { return; };
        // A check of the status is out: its answer sends the Accept or drops it.
        if live.waiting(|purpose| matches!(purpose, Purpose::RecapNotice { scope, .. } if *scope == held.scope)) {
            return;
        }
        let checked = live.recap.checked;
        match self.recap_authority() {
            Some((scope, epoch)) => {
                // Not yet checked in this epoch: `recap_due` asks the check, and its answer decides.
                if scope == held.scope && checked == Some((scope, epoch)) && self.ask_recap_notice(true, out)
                    && let Some(live) = self.live.as_mut()
                {
                    live.recap.accept_held = None;
                }
            }
            None if self.server_check_coming() => {}
            None => {
                if let Some(live) = self.live.as_mut() {
                    live.recap.accept_held = None;
                    live.recap.unreached = Some(held.scope);
                }
            }
        }
    }

    /// A `hello` at the session's address is out or due: the server's yes may be asked when it
    /// answers.
    fn server_check_coming(&self) -> bool {
        let Some(live) = self.live.as_ref() else { return false; };
        // A check due while Offline or with no network is not coming until they change.
        if live.offline || self.line_network_down { return false; }
        let Some(origin) = live.saved.as_ref().map(|saved| saved.nexus.as_str()) else { return false; };
        live.waiting(|purpose| matches!(purpose, Purpose::Verify { origin: asked } if asked == origin))
            || self.origin_state(origin).is_some_and(|state| state.hello.is_some() || state.verify_due.is_some())
    }

    fn ask_recap_notice(&mut self, accept: bool, out: &mut Vec<Do>) -> bool {
        let Some((scope, epoch)) = self.recap_authority() else { return false; };
        if self.live.as_ref().is_some_and(|live| live.waiting(|purpose| matches!(purpose, Purpose::RecapNotice { .. }))) {
            return false;
        }
        let (Some(session), Some(head)) = (self.session(), self.head()) else { return false; };
        let request = NoticeRequest { head, version: accept.then_some(recap::NOTICE_VERSION) };
        let Some(body) = hidden(account::encode(&request)) else { return false; };
        let asked = self.ask(Purpose::RecapNotice { scope, accept }, recap::NOTICE_PATH, Some(&session), Some(body), out);
        if asked && let Some(live) = &mut self.live {
            live.recap.checked = Some((scope, epoch));
        }
        asked
    }

    fn recap_read(&mut self, read: u64, account: JournalAccount, life: u64, rows: Vec<Row>, out: &mut Vec<Do>) {
        let authority = self.recap_authority();
        let Some(live) = &mut self.live else { return; };
        let Some((expected, serial)) = live.recap.reading else { return; };
        if expected != read || live.journal() != Some((account, life)) { return; }
        live.recap.reading = None;
        if rows.is_empty() {
            if serial == live.recap.serial {
                live.recap.waiting = None;
                live.recap.next = None;
            }
            return;
        }

        // Consume the read first. Every exit after this point either starts a
        // call or waits on this snapshot. The read's own turn cannot demand it again.
        let legacy_ready = live.sending.legacy_drained(account, life);
        live.recap.blocked_read = Some(BlockedRead {
            flights: live.flight.iter().map(|flight| flight.id).collect(),
            legacy_ready,
            authority,
        });
        if !legacy_ready || live.waiting(|purpose| matches!(purpose, Purpose::Events { .. })) {
            return;
        }
        let Some((scope, _)) = authority else { return; };
        if !self.recap_status().is_some_and(|status| status.confirmed) { return; }
        let (Some(session), Some(head)) = (self.session(), self.head()) else { return; };
        let Ok(batch) = Upload::prefix(head, life, &rows) else { return; };
        let Some(body) = batch.write().ok().and_then(|body| hidden(Ok(body))) else { return; };
        if self.ask(Purpose::RecapEvents { scope, batch }, recap::PATH, Some(&session), Some(body), out)
            && let Some(live) = &mut self.live
        {
            live.recap.blocked_read = None;
        }
    }

    pub(super) fn answered_recap_notice(&mut self, scope: AppScope, status: u16, body: &[u8], from: AnswerContext, given: &Given, out: &mut Vec<Do>) {
        // A held Accept waits for this answer only: taken here, whatever it says.
        let held = self.live.as_mut().and_then(|live| live.recap.accept_held.take_if(|held| held.scope == scope));
        let reply = outcome(account::read_reply::<NoticeStatus>(status, body));
        let Some(Outcome::Done(status, seen)) = self.common(reply, from, given, out) else { return; };
        if !from.current || self.recap_authority().is_none_or(|(current, _)| current != scope)
            || (seen.restore, seen.life) != (scope.restore, scope.life) { return; }
        let Some(live) = &mut self.live else { return; };
        let (accepted, version) = (status.version >= recap::NOTICE_VERSION, status.version);
        live.recap.status = Some((scope, status));
        live.recap.held = false;
        live.recap.storage_held = false;
        live.recap.retry_at = None;
        if accepted && let Some(saved) = live.saved.as_mut() {
            // Version 4 covers the older terms. Legacy adapters still receive
            // their own version and data when opening the same folder.
            if saved.notice.take().is_some() {
                if let Some(seen) = saved.recording_notice_acknowledged()
                    && !live.notice_seen.contains(&seen)
                {
                    live.notice_seen.push(seen);
                }
                out.push(Do::Keep(Keep::Saved(saved.copy())));
            }
        }
        // Sent only while the account's status is the one the person saw the notice under; a
        // different one is offered again (C53).
        if let Some(held) = held && !accepted && version == held.shown && !self.ask_recap_notice(true, out)
            && let Some(live) = &mut self.live
        {
            live.recap.accept_held = Some(held);
        }
    }

    pub(super) fn answered_recap_events(&mut self, scope: AppScope, batch: Upload, status: u16, body: &[u8], from: AnswerContext, given: &Given, out: &mut Vec<Do>) {
        let reply = outcome(account::read_reply::<ResultOfUpload>(status, body));
        let accepted = self.common(reply, from, given, out);
        if self.app_session().is_none_or(|current| current.scope != scope) { return; }
        let Some(live) = &mut self.live else { return; };
        live.recap.held = true;
        live.recap.retry_at = Some(given.now_ms.saturating_add(30_000));
        let Some(Outcome::Done(result, seen)) = accepted else { return; };
        if !from.current || (seen.restore, seen.life) != (scope.restore, scope.life) { return; }
        match result {
            ResultOfUpload::NoticeNeeded { .. } => {
                live.recap.status = Some((scope, NoticeStatus { version: 0, account_full: false }));
                live.recap.next = None;
                live.recap.retry_at = None;
            }
            ResultOfUpload::AccountFull | ResultOfUpload::DataFull => {
                if matches!(result, ResultOfUpload::AccountFull)
                    && let Some((_, status)) = &mut live.recap.status
                {
                    status.account_full = true;
                }
                live.recap.next = None;
                live.recap.storage_held = true;
                live.recap.storage_held_now = true;
                live.recap.retry_at = None;
            }
            ResultOfUpload::Events { result } if batch.matches(&result) => {
                let (mut taken, mut refused) = (Vec::new(), Vec::new());
                for answer in result.answers() {
                    match answer.outcome {
                        events::Outcome::Taken => taken.push(answer.id),
                        events::Outcome::Refused => refused.push(answer.id),
                        events::Outcome::NotDealtWith => {}
                    }
                }
                let account = JournalAccount { backend_id: scope.backend, account: scope.account };
                live.recap.held = taken.is_empty() && refused.is_empty();
                if !taken.is_empty() {
                    live.recap.effects.push(RecapJournalDo::Taken { account, life: scope.life, ids: taken, at_ms: given.now_ms });
                    if let Some((_, status)) = &mut live.recap.status { status.account_full = false; }
                }
                if !refused.is_empty() {
                    live.recap.effects.push(RecapJournalDo::Refused { account, life: scope.life, ids: refused });
                }
                live.recap.retry_at = None;
                live.recap.next = Some(batch.next());
            }
            ResultOfUpload::Events { .. } => {}
        }
    }
}
