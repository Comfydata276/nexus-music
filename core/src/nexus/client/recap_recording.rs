//! Account-wide consent and the second journal's send cursor. The original
//! journal effects stay source-compatible with adapters that only record v3.

use super::machine::hidden;
use super::*;
use crate::nexus::events::recap::{self, Choice, NoticeRequest, NoticeStatus, RecapChoice, RecapState, Recording, ResultOfUpload, Row, Upload};

#[derive(Debug)]
pub enum RecapInput {
    /// Only adapters which can keep format 2 should enable it.
    Enable,
    /// Ask for the account's current choice again when the notice is opened.
    Refresh,
    /// The person pressed Accept on the notice `recap_status` offers. Held for that session
    /// (account, sign-in and life) and the notice status on screen until it can be sent (C53).
    Accept,
    /// The person put the notice off (Later, or the dialog closed): a held Accept is dropped,
    /// and nothing that ends later shows a line on it.
    Later,
    /// The dialog is not on screen (closed, another notice or a prompt over it, the window in
    /// the tray): until [`RecapInput::Shown`], an Accept is refused and none held is sent; a
    /// held one is dropped, and the dialog says so when it shows again (C53). A yes is never
    /// sent for a dialog the person cannot see.
    Hidden,
    /// The dialog is on screen again: a press counts from here (C53).
    Shown,
    /// "In view": the row that shows the notice's state (or the recording state) came into
    /// view (Settings or its section shown, or the window back in front with it showing).
    /// Core asks the server again on its own pacing: at most once per [`RECAP_WANTED_MS`],
    /// never beside an ask already out, never while signed out, Offline or with nothing to ask
    /// (C54). C64: it stays in view until [`RecapInput::Unwanted`], and while it is, core asks
    /// again [`RECAP_WANTED_MS`] after the last ask, woken on the line's clock, so what the row
    /// shows is never more than about 15 s behind the server. The adapter runs no timer or
    /// poll of its own for it.
    Wanted,
    /// C64: "out of view": the row left the screen (another section or page, the window in
    /// the background, minimised or in the tray, the app behind another). Nothing more is
    /// asked for it until [`RecapInput::Wanted`].
    Unwanted,
    Waiting { account: JournalAccount, life: u64, pending: u64, from_sequence: u64 },
    Read { read: u64, account: JournalAccount, life: u64, rows: Vec<Row> },
    /// A2: a press on the one-time notice or on a switch in Settings, About
    /// ([`Client::recap_choice`]). Only a server with the choice capability is sent anything.
    Choose(RecapPress),
}

/// A2: the one input for recap recording, from either app.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecapPress {
    /// OK on the one-time notice: sends `shown`, only while the account is `not_told`.
    Ok,
    /// Switch off, on the notice or the recording switch: sends `off`.
    SwitchOff,
    /// The recording switch turned on: sends `on`, from `off` or `not_told`.
    SwitchOn,
    /// The comparisons switch, while recording is `accepted` or `on`.
    LeaveComparisons,
    RejoinComparisons,
    /// The notice closed without OK or Switch off (the window closed, Escape, a click outside):
    /// nothing is sent, it is not wanted again in this run, and it is wanted on the next.
    Closed,
}

/// A2: what both apps show about recap recording, all from the server's last answer for this
/// account and life, never from a press. `None` from [`Client::recap_choice`] when the server
/// has no choice capability (the apps show what they showed before A2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RecapChoiceView {
    pub account: JournalAccount,
    pub life: u64,
    /// The state the server last answered, in this run; `None` until it answers.
    pub recording: Option<Recording>,
    /// The one-time notice is to be on screen.
    pub notice_wanted: bool,
    /// A press's call is out: the notice's buttons and both switches take no press, and show
    /// [`RecapWords::saving`].
    pub working: bool,
    /// The recording switch: `Some(on)`, or `None` while not known (shown with
    /// [`RecapChoiceView::unknown_line`] and takes no press).
    pub switch_on: Option<bool>,
    /// The comparisons switch: shown only while `Some(in)` (recording `accepted` or `on`).
    pub comparisons: Option<bool>,
    /// After a press that was not saved: the line to show, until the next press.
    pub line: Option<&'static str>,
    /// While the state is not known: why, under the recording switch.
    pub unknown_line: Option<&'static str>,
    pub words: RecapWords,
}

/// A2: the words of the notice and the two Settings rows, the same in both apps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct RecapWords {
    pub title: &'static str,
    pub body: &'static str,
    pub ok: &'static str,
    pub switch_off: &'static str,
    pub read: &'static str,
    /// What "Read what is recorded" opens: the existing text of what is recorded.
    pub recorded: &'static str,
    pub recording_row: &'static str,
    pub on: &'static str,
    pub off: &'static str,
    pub recording_line: &'static str,
    pub comparisons_row: &'static str,
    pub saving: &'static str,
}

impl RecapWords {
    pub const WORDS: Self = Self {
        title: words::RECAP_ONCE_TITLE,
        body: words::RECAP_ONCE_BODY,
        ok: words::RECAP_ONCE_OK,
        switch_off: words::RECAP_ONCE_SWITCH_OFF,
        read: words::RECAP_ONCE_READ,
        recorded: account::Notice::RECAP_TEXT,
        recording_row: words::RECAP_RECORDING_ROW,
        on: words::RECAP_RECORDING_ON,
        off: words::RECAP_RECORDING_OFF,
        recording_line: words::RECAP_RECORDING_LINE,
        comparisons_row: words::RECAP_COMPARISONS_ROW,
        saving: words::RECAP_SAVING,
    };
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
    /// A2: the server answered `accepted` or `on` for this life: write the switch file
    /// ([`recap::SWITCH_FILE`], `{"life": life}`), then remove the off marker
    /// ([`recap::OFF_FILE`]). Plays from then on go in the recap form.
    SwitchOn { account: JournalAccount, life: u64 },
    /// A2: the server answered `off` or `not_told` for this life, or a Switch off is going to
    /// it: write the off marker ([`recap::OFF_FILE`], `{"life": life}`), then remove the switch
    /// file. From then on, this run and every later start, plays of this life go in the old
    /// form until a [`RecapJournalDo::SwitchOn`]. Rows already in the recap journal are still
    /// sent (core reads them).
    SwitchOff { account: JournalAccount, life: u64 },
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
    /// The last Accept ended without the server's yes, and nothing is held or out: the next
    /// press tries again (C53). [`RecapStatus::words`] says why.
    pub unreachable: bool,
    /// What the dialog shows beside its buttons while the notice is offered, in core's words:
    /// [`words::RECAP_ACCEPTING`] while an Accept is held or out; after one ended without a
    /// yes, why ([`words::RECAP_UNREACHED`], [`words::RECAP_OFFLINE`],
    /// [`words::RECAP_STRANGER`], [`words::RECAP_TOO_OLD`], [`words::RECAP_NOT_SENT`]);
    /// `None` for nothing.
    pub words: Option<&'static str>,
    /// What the one Settings row leading to the notice says (C54). A2: absent at a server
    /// that takes choices (the row is not drawn there: [`Client::recap_choice`] is).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub row: Option<RecapRow>,
    /// Its words, [`RecapRow::words`], for an app that shows core's own; empty when `row` is
    /// absent.
    #[serde(skip_serializing_if = "str::is_empty")]
    pub row_words: &'static str,
}

/// C54: what the one Settings row that leads to the recap notice says, and so which form of
/// the notice it opens. From core's state alone: accepted only on the server's confirmed yes
/// for this account and life, offered only while the server says this account has not taken
/// the current notice, and checking until one of those is known.
///
/// While neither is known, the row says why, and "checking" only while an ask is out or about
/// to go: it always ends (C54 closing round). Only `Offered` and `Accepted` have a notice to
/// open; the others re-ask the next time the row comes into view ([`RecapInput::Wanted`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecapRow {
    /// An ask for the notice's state is out or about to go.
    Checking,
    /// Not accepted: the row says so and opens the notice with Later and Accept.
    Offered,
    /// Accepted: the row says so and opens the accepted text with Done.
    Accepted,
    /// Not known, and Offline mode is on: nothing is asked until it is off.
    Offline,
    /// Not known: the last ask had no answer core could use, or the server cannot be asked
    /// now (no network, no answer to the session's check).
    Unreached,
    /// Not known: another server answers at the address, so nothing is sent to it.
    Stranger,
    /// Not known: this copy of the app is too old for the server.
    TooOld,
}

impl RecapRow {
    pub fn words(self) -> &'static str {
        match self {
            Self::Checking => words::RECAP_ROW_CHECKING,
            Self::Offered => words::RECAP_ROW_OFFERED,
            Self::Accepted => words::RECAP_ROW_ACCEPTED,
            Self::Offline => words::RECAP_ROW_OFFLINE,
            Self::Unreached => words::RECAP_ROW_UNREACHED,
            Self::Stranger => words::RECAP_STRANGER,
            Self::TooOld => words::RECAP_TOO_OLD,
        }
    }

    /// Whether the row has a notice to open (Read pressable).
    pub fn readable(self) -> bool {
        matches!(self, Self::Offered | Self::Accepted)
    }
}

impl RecapStatus {
    pub fn row(&self) -> Option<RecapRow> {
        self.row
    }
}

/// C54 closing round: the least time between two asks a [`RecapInput::Wanted`] starts.
pub const RECAP_WANTED_MS: u64 = 15_000;

/// A2: after an upload batch the state is read again at most this often (the lead's 21:45).
pub const RECAP_UPLOAD_READ_MS: u64 = 60_000;

/// C53: the longest an Accept is held from its press. Not sent by then, it is dropped and the
/// dialog says the server could not be reached.
pub const RECAP_HOLD_MS: u64 = 60_000;

/// C53: why the last Accept ended without the server's yes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unsent {
    /// No answer, a proxy's answer, a refusal, an unreadable or stale answer, or the hold's limit.
    Unreached,
    /// Offline mode is on: the person's own switch.
    Offline,
    /// Another server answers at the address.
    Stranger,
    /// This copy of the app is too old for the server.
    TooOld,
    /// Held while the dialog was not on screen.
    NotSent,
}

impl Unsent {
    fn words(self) -> &'static str {
        match self {
            Unsent::Unreached => words::RECAP_UNREACHED,
            Unsent::Offline => words::RECAP_OFFLINE,
            Unsent::Stranger => words::RECAP_STRANGER,
            Unsent::TooOld => words::RECAP_TOO_OLD,
            Unsent::NotSent => words::RECAP_NOT_SENT,
        }
    }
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
    /// When it was pressed, on the line's clock ([`RECAP_HOLD_MS`]): the press's own deadline
    /// runs from here through every hold, ask and hold again (C61, K3).
    at_ms: u64,
    /// C61 (K3): how many times the press's Accept went back to wait for a check after its
    /// write was refused because the epoch moved ([`REHOLD_MAX`]).
    reheld: u8,
}

/// How an answer to the notice ended (C53).
enum NoticeEnd {
    /// Not taken: no status (a proxy's answer, a refusal, unreadable, stale).
    Nothing,
    /// The server's yes.
    Yes,
    /// Not accepted, at this status version.
    Status(u64),
    /// The held Accept was sent.
    Sent,
    /// The held Accept could not be asked yet, and is held again.
    HeldAgain,
}

#[derive(Default)]
pub(super) struct RecapSending {
    pub(super) enabled: bool,
    offer: Option<(String, BackendId, u64)>,
    // A notice answer is scoped to the exact session and its life.
    status: Option<(AppScope, NoticeStatus)>,
    checked: Option<(AppScope, u64)>,
    accept_held: Option<HeldAccept>,
    /// An Accept call that went for this session, the press it was asked for (its status
    /// version, deadline and count), not put off by Later since (C53): how it ends is said on
    /// the dialog. C61 (K4): its write is granted only while this press is live.
    accept_out: Option<HeldAccept>,
    /// The last Accept for this session ended without the server's yes, and why (C53).
    unreached: Option<(AppScope, Unsent)>,
    /// The dialog is not on screen, as the adapter last told (C53). Kept over sign-ins: it is
    /// the window's state, not the session's.
    off_screen: bool,
    /// When the notice's state was last asked (an ask that went), on the line's clock: a
    /// [`RecapInput::Wanted`] starts no ask within [`RECAP_WANTED_MS`] of it (C54).
    asked_at: Option<u64>,
    /// C64: the row showing the notice's state is in view, as the adapter last told
    /// ([`RecapInput::Wanted`] / [`RecapInput::Unwanted`]). Kept over sign-ins: it is the
    /// window's state, not the session's.
    in_view: bool,
    /// C64: when the row in view last asked again (the notice's state, or the server's check
    /// first while its yes is not held), on the line's clock: the next is due
    /// [`RECAP_WANTED_MS`] after this or the last ask, whichever is later.
    view_asked_at: Option<u64>,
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
    /// A2: the offer's server takes choices ([`recap::CHOICE_CAPABILITY`]): the state is read
    /// with the choice call, and only then is anything new sent.
    choosing: bool,
    /// A2: the state the server last answered for this session, in this run.
    choice: Option<(AppScope, RecapState)>,
    /// A2: the press whose call is out, for this session.
    pressed: Option<(AppScope, Choice)>,
    /// A2: a read's answer that came while a press was out: not taken over the press, but the
    /// newest thing the server said, so it is what a press that never left falls back to
    /// (R-A2W round 2). Gone when the press is answered or ends any other way.
    kept: Option<(AppScope, RecapState)>,
    /// A2: moved on by every press that ends: a read asked before it is not taken (asked again).
    choice_serial: u64,
    /// A2: the last press for this session was not saved: its line shows until the next press
    /// or the next read answered.
    not_saved: Option<AppScope>,
    /// A2: a press for this session ended without its answer (cut, timed out, unreadable,
    /// dropped): it may have been done, so the view stays working until a read answers.
    confirming: Option<(AppScope, Choice)>,
    /// A2: what the journal was last told for this session, in this run: `true` after
    /// [`RecapJournalDo::SwitchOn`], `false` after [`RecapJournalDo::SwitchOff`].
    said: Option<(AppScope, bool)>,
    /// A2: the notice was closed in this run without OK or Switch off.
    put_off: Option<AppScope>,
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
        let off_screen = self.off_screen;
        let in_view = self.in_view;
        let choosing = self.choosing;
        *self = Self { offer, enabled, effects, off_screen, in_view, choosing, ..Self::default() };
    }

    /// Offline turned on: as [`Self::pause`], and an Accept held or out ends saying Offline
    /// mode is on (C53).
    pub(super) fn went_offline(&mut self) {
        let pressed = self.accept_held.map(|held| held.scope).or(self.accept_out.map(|press| press.scope));
        self.pause();
        if let Some(scope) = pressed {
            self.unreached = Some((scope, Unsent::Offline));
        }
    }

    pub(super) fn pause(&mut self) {
        self.checked = None;
        self.accept_held = None;
        self.accept_out = None;
        self.unreached = None;
        self.reading = None;
        self.next = None;
        self.held = false;
        self.storage_held = false;
        self.storage_held_now = false;
        self.blocked_read = None;
        self.retry_at = None;
    }

    /// H1: the account's history was held, and is open: whatever held a round back was that.
    pub(super) fn history_opened(&mut self) {
        self.held = false;
        self.storage_held = false;
        self.storage_held_now = false;
        self.blocked_read = None;
        self.retry_at = None;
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
        let mut status = self.recap_status_all()?;
        // A2: the old row is not drawn at a server that takes choices: the view is.
        if self.live.as_ref().is_some_and(|live| live.recap.choosing) {
            status.row = None;
            status.row_words = "";
        }
        Some(status)
    }

    /// Confirmed detailed-recording state for December 2026 entry gating and notices.
    pub fn december_recording(&self) -> crate::nexus::events::december::RecordingState {
        use crate::nexus::events::december::RecordingState;
        let Some(live) = self.live.as_ref().filter(|live| live.recap.enabled) else {
            return RecordingState::Unknown;
        };
        let Some(scope) = self.app_session().map(|session| session.scope) else {
            return RecordingState::Unknown;
        };
        let Some(origin) = self.active_origin() else {
            return RecordingState::Unknown;
        };
        let Some((at, backend, _)) = live.recap.offer.as_ref() else {
            return RecordingState::Unknown;
        };
        if at != origin || *backend != scope.backend {
            return RecordingState::Unknown;
        }
        if live.recap.choosing {
            if live.recap.pressed == Some((scope, Choice::Off))
                || live.recap.confirming == Some((scope, Choice::Off))
            {
                return RecordingState::SwitchingOff;
            }
            match live
                .recap
                .choice
                .as_ref()
                .filter(|(owner, _)| *owner == scope)
                .map(|(_, state)| state.recording)
            {
                Some(Recording::Accepted | Recording::On) => RecordingState::On,
                Some(Recording::Off) => RecordingState::Off,
                Some(Recording::NotTold) => RecordingState::NotAccepted,
                None => RecordingState::Unknown,
            }
        } else {
            match live
                .recap
                .status
                .as_ref()
                .filter(|(owner, _)| *owner == scope)
                .map(|(_, status)| status)
            {
                Some(status) if status.version >= recap::NOTICE_VERSION => RecordingState::On,
                Some(_) => RecordingState::NotAccepted,
                None => RecordingState::Unknown,
            }
        }
    }

    /// The old Settings row's state, also where no row is drawn (A2: the view's not-known line).
    fn recap_row(&self) -> RecapRow {
        self.recap_status_all().and_then(|status| status.row).unwrap_or(RecapRow::Unreached)
    }

    pub(super) fn recap_status_all(&self) -> Option<RecapStatus> {
        let live = self.live.as_ref().filter(|live| live.recap.enabled)?;
        let scope = self.app_session()?.scope;
        let origin = self.active_origin()?;
        let (at, backend, _) = live.recap.offer.as_ref()?;
        if at != origin || *backend != scope.backend { return None; }
        let current = live.recap.status.as_ref().filter(|(owner, _)| *owner == scope).map(|(_, status)| status);
        // A2: a server that takes choices is never offered the old Accept notice.
        let choosing = live.recap.choosing;
        let notice = current.filter(|status| !choosing && status.version < recap::NOTICE_VERSION).map(|_| account::Notice::RECAP_TEXT);
        let accepting = live.recap.accept_held.is_some_and(|held| held.scope == scope)
            || live.waiting(|purpose| matches!(purpose, Purpose::RecapNotice { scope: asked, accept: true } if *asked == scope));
        let unsent = live.recap.unreached.filter(|(owner, _)| !accepting && *owner == scope).map(|(_, why)| why);
        let unreachable = unsent.is_some();
        // A2: the recap form only on the server's `accepted` or `on`.
        let confirmed = if choosing { recap_records(live, scope) } else { current.is_some_and(|status| status.version >= recap::NOTICE_VERSION) };
        let asking = live.waiting(|purpose| matches!(purpose, Purpose::RecapNotice { scope: asked, .. } | Purpose::RecapChoice { scope: asked, .. } if *asked == scope));
        let authority = self.recap_authority();
        // The server's own check out for this session's address: the ask follows its answer.
        let verifying = authority.is_none()
            && live.waiting(|purpose| matches!(purpose, Purpose::Verify { origin: asked } if asked == at));
        // "Checking" only while an ask is out, or goes in this same step; it always ends.
        let row = match () {
            _ if confirmed => RecapRow::Accepted,
            _ if notice.is_some() => RecapRow::Offered,
            _ if live.offline => RecapRow::Offline,
            _ if asking || verifying => RecapRow::Checking,
            _ if live.stranger => RecapRow::Stranger,
            _ if live.too_old.is_some() => RecapRow::TooOld,
            // Askable and not yet asked in this epoch: `recap_due` asks in this same step.
            _ if authority.is_some_and(|(_, epoch)| live.recap.checked != Some((scope, epoch))) => RecapRow::Checking,
            // Nothing out or due, and nothing known: the last ask had no answer core could use
            // (no answer, a refusal, unreadable, another account's), or the server cannot be
            // asked now. An unusable answer never moves a known state; it lands here only
            // while nothing is known.
            _ => RecapRow::Unreached,
        };
        Some(RecapStatus {
            account: JournalAccount { backend_id: scope.backend, account: scope.account },
            life: scope.life,
            confirmed,
            notice,
            accepting,
            account_full: current.is_some_and(|status| status.account_full),
            unreachable: notice.is_some() && unreachable,
            words: notice.and_then(|_| if accepting { Some(words::RECAP_ACCEPTING) } else { unsent.map(Unsent::words) }),
            row: Some(row),
            row_words: row.words(),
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
            live.recap.choosing = hello.does(recap::CHOICE_CAPABILITY);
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
        let now = self.line_clock();
        // C64: in view or out of view, whatever else holds.
        if let (Some(live), RecapInput::Wanted | RecapInput::Unwanted) = (self.live.as_mut(), &input) {
            live.recap.in_view = matches!(input, RecapInput::Wanted);
        }
        let signed_in = self.app_session().is_some();
        let askable = signed_in && self.recap_authority().is_some();
        if matches!(input, RecapInput::Wanted) && signed_in && !askable && !self.line_network_down
            && self.live.as_ref().is_some_and(|live| live.recap.enabled && live.recap.offer.is_some())
        {
            // The server's yes is not held now (a cut call, an unusable answer): asking for it
            // is the person's waiting, at most one check per 15 s (C32); the notice's state is
            // asked when it answers. Nothing while Offline, at a stranger or too old.
            self.person_waiting(out);
            return;
        }
        let Some(live) = &mut self.live else { return; };
        match input {
            RecapInput::Enable => live.recap.enabled = true,
            RecapInput::Hidden => {
                live.recap.off_screen = true;
                if let Some(held) = live.recap.accept_held.take() {
                    live.recap.unreached = Some((held.scope, Unsent::NotSent));
                }
                // C61 (K4): the press ends with the dialog: an Accept made for it and not yet
                // written never is; one written already is answered as it is.
                if drop_unwritten_accepts(live) && let Some(press) = live.recap.accept_out.take() {
                    live.recap.unreached = Some((press.scope, Unsent::NotSent));
                }
            }
            RecapInput::Shown => live.recap.off_screen = false,
            RecapInput::Unwanted => {}
            _ if !live.recap.enabled => {}
            RecapInput::Refresh => live.recap.checked = None,
            RecapInput::Wanted => {
                let asking = recap_asking(live);
                let paced = live.recap.asked_at.is_some_and(|at| now < at.saturating_add(RECAP_WANTED_MS));
                if askable && !asking && !paced {
                    live.recap.checked = None;
                }
            }
            RecapInput::Accept => {
                if self.recap_status().is_some_and(|view| view.notice.is_some()) {
                    self.accept_recap_notice(out);
                }
            }
            RecapInput::Later => {
                live.recap.accept_held = None;
                live.recap.accept_out = None;
                live.recap.unreached = None;
                // C61 (K4): Later ends the press, and every Accept made for it not yet written:
                // none is written after it.
                drop_unwritten_accepts(live);
            }
            RecapInput::Waiting { account, life, pending, from_sequence } => {
                if live.journal() != Some((account, life)) { return; }
                let more = live.recap.waiting.is_none_or(|waiting| waiting.pending < pending || waiting.from_sequence != from_sequence);
                live.recap.waiting = Some(Waiting { account, life, pending, from_sequence });
                live.held.more_waits(more);
                if more {
                    live.recap.serial = live.recap.serial.wrapping_add(1);
                    live.recap.held = false;
                    live.recap.storage_held = false;
                    live.recap.blocked_read = None;
                }
            }
            RecapInput::Read { read, account, life, rows } => self.recap_read(read, account, life, rows, out),
            RecapInput::Choose(press) => self.recap_press(press, out),
        }
    }

    pub(super) fn recap_due(&mut self, given: &Given, out: &mut Vec<Do>) {
        if let Some(live) = &mut self.live {
            live.recap.storage_held_now = false;
        }
        self.expire_ungranted_accept();
        self.settle_accept_out();
        self.settle_press_out(out);
        self.keep_held_accept(out);
        self.reask_in_view(out);
        let Some((scope, epoch)) = self.recap_authority() else { return; };
        let uploads = self.recap_uploads(scope);
        let Some(live) = self.live.as_mut() else { return; };
        if live.recap.retry_at.is_some_and(|at| given.now_ms >= at) {
            live.recap.retry_at = None;
            live.recap.held = false;
        }
        if live.recap.checked != Some((scope, epoch)) {
            self.ask_recap_notice(None, out);
            return;
        }
        if live.held.held(scope) { return; }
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
            || (state.choosing && !uploads)
            || (!state.choosing && state.status.as_ref().is_none_or(|(for_scope, status)| *for_scope != scope || status.version < recap::NOTICE_VERSION))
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
        let at_ms = self.line_clock();
        let Some(live) = &mut self.live else { return; };
        let Some(shown) = live.recap.status.as_ref().filter(|(owner, _)| *owner == scope).map(|(_, status)| status.version) else { return; };
        // A press on a dialog not on screen (a key reaching a covered Accept, or told late)
        // does not count; the dialog says so when it shows again (C53).
        if live.recap.off_screen {
            live.recap.accept_held = None;
            live.recap.unreached = Some((scope, Unsent::NotSent));
            return;
        }
        live.recap.unreached = None;
        if live.waiting(|purpose| matches!(purpose, Purpose::RecapNotice { scope: asked, accept: true } if *asked == scope)) {
            return;
        }
        live.recap.accept_held = Some(HeldAccept { scope, shown, at_ms, reheld: 0 });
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
        // Its own limit, whatever is out for it, and never while the dialog is off screen (C53).
        if !self.recap_hold_live(&held) {
            self.recap_unsent(held.scope, None);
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
                if scope == held.scope && checked == Some((scope, epoch)) && self.ask_recap_notice(Some(held), out)
                    && let Some(live) = self.live.as_mut()
                {
                    live.recap.accept_held = None;
                }
            }
            None if self.server_check_coming() => {}
            None => self.recap_unsent(held.scope, None),
        }
    }

    /// C61 (R2, K3): an Accept refused at its write only because the epoch moved (`hold_again`
    /// checked that): nothing of it was written. It is held as C53 holds a press made while
    /// the server is not confirmed: the status is checked in the new epoch, and the Accept
    /// goes only while it is the one the person saw the notice under. The press keeps its
    /// identity, its own deadline (from the press, [`RECAP_HOLD_MS`]) and its count through the
    /// round trip: past either budget, or with the dialog gone, it is not held, and the press
    /// ends in words (the write refused, the driver cancels it: `cancel_ask`). Says whether it
    /// was held.
    pub(super) fn hold_accept_again(&mut self, ask: u64) -> bool {
        let now = self.line_clock();
        let Some(live) = self.live.as_mut() else { return false; };
        let Some(index) = live.flight.iter().position(|flight| flight.id == ask && flight.held.is_none()) else { return false; };
        let Purpose::RecapNotice { scope, accept: true } = live.flight[index].what else { return false; };
        let Some(press) = live.recap.accept_out.filter(|press| press.scope == scope) else { return false; };
        if press.reheld >= super::confirmation::REHOLD_MAX || now >= press.at_ms.saturating_add(RECAP_HOLD_MS) || live.recap.off_screen {
            return false;
        }
        live.recap.accept_out = None;
        live.flight.remove(index);
        live.recap.accept_held = Some(HeldAccept { reheld: press.reheld + 1, ..press });
        true
    }

    /// C61 (K4): an Accept for `scope` may be written now: the press that asked for it is still
    /// live (not ended by Later, its own deadline, or the dialog going off screen).
    pub(super) fn accept_press_live(&self, scope: AppScope) -> bool {
        let Some(live) = self.live.as_ref() else { return false; };
        live.recap.accept_out.is_some_and(|press| press.scope == scope && self.recap_hold_live(&press))
    }

    /// C53: a hold may still be sent: within its limit, and the dialog on screen.
    fn recap_hold_live(&self, held: &HeldAccept) -> bool {
        self.line_clock() < held.at_ms.saturating_add(RECAP_HOLD_MS)
            && !self.live.as_ref().is_some_and(|live| live.recap.off_screen)
    }

    /// C53: the Accept pressed for `scope` ends without the server's yes: nothing is held or
    /// out for it any more, and the dialog says why (`why`, or what core knows of the server).
    fn recap_unsent(&mut self, scope: AppScope, why: Option<Unsent>) {
        let why = why.unwrap_or_else(|| self.recap_unsent_why());
        let Some(live) = self.live.as_mut() else { return; };
        live.recap.accept_held = live.recap.accept_held.filter(|held| held.scope != scope);
        live.recap.accept_out = live.recap.accept_out.filter(|press| press.scope != scope);
        live.recap.unreached = Some((scope, why));
    }

    fn recap_unsent_why(&self) -> Unsent {
        let Some(live) = self.live.as_ref() else { return Unsent::Unreached; };
        match () {
            _ if live.offline => Unsent::Offline,
            _ if live.recap.off_screen => Unsent::NotSent,
            _ if live.stranger => Unsent::Stranger,
            _ if live.too_old.is_some() => Unsent::TooOld,
            _ => Unsent::Unreached,
        }
    }

    /// C53: an Accept call that went and is no longer out, but was neither answered here nor
    /// failed (dropped unread: an answer after the connection changed, another server's
    /// answer, the session ended), ends without a yes: said on the dialog.
    pub(super) fn settle_accept_out(&mut self) {
        let Some(scope) = self.live.as_ref().and_then(|live| live.recap.accept_out).map(|press| press.scope) else { return; };
        let out = self.live.as_ref().is_some_and(|live|
            live.waiting(|purpose| matches!(purpose, Purpose::RecapNotice { scope: asked, accept: true } if *asked == scope)));
        if !out {
            self.recap_unsent(scope, None);
        }
    }

    /// C53: an Accept call failed (no answer). Said on the dialog unless it was put off since.
    pub(super) fn recap_accept_failed(&mut self, scope: AppScope) {
        if self.live.as_ref().is_some_and(|live| live.recap.accept_out.is_some_and(|press| press.scope == scope)) {
            self.recap_unsent(scope, None);
        }
    }

    /// C61 (L4): an Accept handed to the app and not yet granted its write ends at its press's
    /// own deadline, not the transport's: retired then (its grant is refused, nothing of it
    /// was written), and the dialog says so then (`settle_accept_out`).
    fn expire_ungranted_accept(&mut self) {
        let now = self.line_clock();
        let Some(live) = self.live.as_mut() else { return; };
        let Some(press) = live.recap.accept_out else { return; };
        if now < press.at_ms.saturating_add(RECAP_HOLD_MS) { return; }
        live.flight.retain(|flight| flight.granted
            || !matches!(flight.what, Purpose::RecapNotice { scope, accept: true } if scope == press.scope));
    }

    /// When a held Accept, or one handed out and not yet granted, reaches its press's limit,
    /// for the line's `next_ms`.
    pub(super) fn recap_hold_due(&self) -> Option<u64> {
        let live = self.live.as_ref()?;
        let held = live.recap.accept_held.map(|held| held.at_ms);
        let ungranted = live.recap.accept_out.filter(|press| live.flight.iter().any(|flight| !flight.granted
            && matches!(flight.what, Purpose::RecapNotice { scope, accept: true } if scope == press.scope))).map(|press| press.at_ms);
        let accept = held.into_iter().chain(ungranted).min().map(|at_ms| at_ms.saturating_add(RECAP_HOLD_MS));
        // C63: rows held after a batch's answer are sent again at their retry, woken for it
        // rather than left for the app's tick or the next press.
        // Once passed, it is taken when the server's yes is held again; it wakes nothing more.
        // F3: the retry is on the wall clock (`given.now_ms`, as `recap_due` takes it); the wake
        // is on the line's, through the two last noted together.
        let retry = live.recap.retry_at.filter(|_| live.recap.held && self.recap_rows_waiting())
            .and_then(|at| self.line_wall.map(|(wall, line)| line.saturating_add(at.saturating_sub(wall))))
            .filter(|at| *at > self.line_clock());
        accept.into_iter().chain(retry).min()
    }

    /// C64: **while the row is in view, what it shows is no older than about 15 s behind the
    /// server.** The notice's state is asked again [`RECAP_WANTED_MS`] after the last ask (or
    /// the last time the row in view asked), woken on the line's clock ([`Self::recap_view_due`]).
    /// With the server's yes not held now (its confirmation lapsed or taken away), the server's
    /// check is asked first, paced as a person's wait (C32), and the notice's state follows its
    /// answer. It only reads: never an Accept, never beside an ask out, never while an Accept
    /// is held or out (the press goes first, and nothing read before it undoes it), never while
    /// out of view, signed out, Offline, with no network, at a stranger or too old. An ask
    /// with no usable answer says nothing: the row keeps what it knew.
    fn reask_in_view(&mut self, out: &mut Vec<Do>) {
        let now = self.line_clock();
        if self.recap_view_due().is_none_or(|due| now < due) { return; }
        let askable = self.recap_authority().is_some();
        let Some(live) = self.live.as_mut() else { return; };
        live.recap.view_asked_at = Some(now);
        // Asked in this same step by `recap_due`, or when the server's check answers.
        live.recap.checked = None;
        if !askable {
            self.person_waiting(out);
        }
    }

    /// C64: when the row in view next asks again, for the line's `next_ms`; `None` while
    /// nothing would be asked.
    pub(super) fn recap_view_due(&self) -> Option<u64> {
        let live = self.live.as_ref()?;
        let recap = &live.recap;
        if !recap.in_view || !recap.enabled || recap.offer.is_none() || self.app_session().is_none()
            || live.offline || self.line_network_down || live.stranger || live.too_old.is_some()
            || recap.accept_held.is_some() || recap.accept_out.is_some()
            || recap_asking(live)
        {
            return None;
        }
        let last = recap.asked_at.into_iter().chain(recap.view_asked_at).max();
        Some(last.map_or(self.line_clock(), |at| at.saturating_add(RECAP_WANTED_MS)))
    }

    /// C63: rows of the recap journal waiting to be sent for the signed-in account, in its life.
    fn recap_rows_waiting(&self) -> bool {
        let Some(live) = self.live.as_ref() else { return false };
        let Some((account, life)) = live.journal() else { return false };
        live.recap.enabled
            && live.recap.waiting.is_some_and(|waiting| (waiting.account, waiting.life) == (account, life) && waiting.pending > 0)
    }

    /// C63: **listening rows waiting ask the server's check themselves, at most once per 15 s.**
    /// After an unreadable answer (or a cut call) the server's confirmation is gone and its
    /// backend is still the one seen this run, so the session's re-check series does not run
    /// (C29) and nothing else asks the server by itself: the rows waited for a press. Rows
    /// waiting to be sent are a person waiting for the server (C32): the check is asked at once
    /// if none is out and none was asked in the last 15 s, else it is due 15 s after the last
    /// one, woken by the line's `next_ms`. So a play is on the server within about half a
    /// minute of the server being reachable again, with nothing pressed. Nothing while Offline,
    /// with no network, at a stranger, too old, or while confirmed.
    ///
    /// An unreadable answer or cut owes a check until confirmed. A play waiting for
    /// an interrupted history look still needs confirmation if it lapses again.
    /// Quiet alone never retries rows the server deferred.
    pub(super) fn rows_wait_for_server(&mut self, out: &mut Vec<Do>) {
        if self.active_confirmed() {
            if let Some(live) = self.live.as_mut() {
                live.rows_check_owed = false;
            }
            return;
        }
        let interrupted = self.interrupted_look().is_some() && self.legacy_rows_waiting();
        if self.line_network_down || !self.may_send()
            || !(interrupted || self.live.as_ref().is_some_and(|live| live.rows_check_owed))
            || !(self.recap_rows_waiting() || self.legacy_rows_waiting())
        {
            return;
        }
        self.person_waiting(out);
    }

    /// C63: an unreadable answer, a cut call, or any answer `common` rejects (F2: a proxy's JSON
    /// error too) at the session's address: rows waiting may ask the check until the server is
    /// confirmed again.
    pub(super) fn rows_owe_check(&mut self, origin: &str) {
        if self.active_origin() == Some(origin)
            && let Some(live) = self.live.as_mut()
        {
            live.rows_check_owed = true;
        }
    }

    /// A `hello` at the session's address is out or due: the server's yes may be asked when it
    /// answers.
    pub(super) fn server_check_coming(&self) -> bool {
        let Some(live) = self.live.as_ref() else { return false; };
        // A check due while Offline, with no network, or of a server nothing is sent to, is
        // not coming until that changes.
        if live.offline || self.line_network_down || live.stranger || live.too_old.is_some() { return false; }
        let Some(origin) = live.saved.as_ref().map(|saved| saved.nexus.as_str()) else { return false; };
        live.waiting(|purpose| matches!(purpose, Purpose::Verify { origin: asked } if asked == origin))
            || self.origin_state(origin).is_some_and(|state| state.hello.is_some() || state.verify_due.is_some())
    }

    /// `press`: an Accept, for that press; `None`: the notice's status.
    fn ask_recap_notice(&mut self, press: Option<HeldAccept>, out: &mut Vec<Do>) -> bool {
        let accept = press.is_some();
        let Some((scope, epoch)) = self.recap_authority() else { return false; };
        if self.live.as_ref().is_some_and(recap_asking) {
            return false;
        }
        let (Some(session), Some(head)) = (self.session(), self.head()) else { return false; };
        let Some(live) = self.live.as_ref() else { return false; };
        // A2: a server that takes choices is read with the choice call, and nothing else.
        let asked = if live.recap.choosing {
            if accept { return false; }
            let serial = live.recap.choice_serial;
            let Some(body) = hidden(account::encode(&RecapChoice { head, choice: None })) else { return false; };
            self.ask(Purpose::RecapChoice { scope, choice: None, serial }, recap::CHOICE_PATH, Some(&session), Some(body), out)
        } else {
            let request = NoticeRequest { head, version: accept.then_some(recap::NOTICE_VERSION) };
            let Some(body) = hidden(account::encode(&request)) else { return false; };
            self.ask(Purpose::RecapNotice { scope, accept }, recap::NOTICE_PATH, Some(&session), Some(body), out)
        };
        let now = self.line_clock();
        if asked && let Some(live) = &mut self.live {
            live.recap.checked = Some((scope, epoch));
            live.recap.asked_at = Some(now);
            if let Some(press) = press {
                live.recap.accept_out = Some(press);
            }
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
        if !self.recap_uploads(scope) { return; }
        let (Some(session), Some(head)) = (self.session(), self.head()) else { return; };
        let Ok(batch) = Upload::prefix(head, life, &rows) else { return; };
        let Some(body) = batch.write().ok().and_then(|body| hidden(Ok(body))) else { return; };
        if self.ask(Purpose::RecapEvents { scope, batch }, recap::PATH, Some(&session), Some(body), out)
            && let Some(live) = &mut self.live
        {
            live.recap.blocked_read = None;
        }
    }

    /// C53: a press waits on this answer when it is the check a held Accept waits for, or the
    /// Accept call itself (not put off since). Unless it ends in an Accept sent, the server's
    /// yes, or a different status (the notice offered again), the dialog says why: a proxy's
    /// 502 or 504, a refusal, an unreadable or older-form answer, or one that came after the
    /// connection changed are all "couldn't reach".
    pub(super) fn answered_recap_notice(&mut self, scope: AppScope, accept: bool, status: u16, body: &[u8], from: AnswerContext, given: &Given, out: &mut Vec<Do>) {
        // A held Accept waits for this answer only: taken here, whatever it says.
        let held = self.live.as_mut().and_then(|live| live.recap.accept_held.take_if(|held| held.scope == scope));
        let sent = if accept { self.live.as_mut().and_then(|live| live.recap.accept_out.take_if(|press| press.scope == scope)) } else { None };
        let pressed = held.map(|held| held.shown).or(sent.map(|press| press.shown));
        // Past its limit, or the dialog off screen, at the answer: not held (C53).
        let live_held = held.filter(|held| self.recap_hold_live(held));
        let ended = self.read_recap_notice(scope, accept, live_held, status, body, from, given, out);
        let Some(shown) = pressed else { return; };
        let quiet = match ended {
            NoticeEnd::Yes | NoticeEnd::Sent | NoticeEnd::HeldAgain => true,
            NoticeEnd::Status(version) => version != shown,
            NoticeEnd::Nothing => false,
        };
        if !quiet {
            self.recap_unsent(scope, None);
        }
    }

    fn read_recap_notice(&mut self, scope: AppScope, accept: bool, held: Option<HeldAccept>, status: u16, body: &[u8], from: AnswerContext, given: &Given, out: &mut Vec<Do>) -> NoticeEnd {
        let reply = outcome(account::read_reply::<NoticeStatus>(status, body));
        let Some(Outcome::Done(status, seen)) = self.common(reply, from, given, out) else { return NoticeEnd::Nothing; };
        // C61 (C4): a yes that came after the epoch moved is taken only under the owner's rule
        // (nothing is recorded without a known yes from that person, for that account, that
        // life and that notice): see `late_recap_yes`. Anything else late stays as C53 has it.
        let late_yes = !from.current && accept && self.late_recap_yes(scope, from, &status, &seen);
        if !late_yes && (!from.current || self.recap_authority().is_none_or(|(current, _)| current != scope)
            || (seen.restore, seen.life) != (scope.restore, scope.life)) { return NoticeEnd::Nothing; }
        let Some(live) = &mut self.live else { return NoticeEnd::Nothing; };
        let (accepted, version) = (status.version >= recap::NOTICE_VERSION, status.version);
        live.recap.status = Some((scope, status));
        live.recap.held = false;
        live.recap.storage_held = false;
        live.recap.retry_at = None;
        if accepted {
            accepted_covers_notice(live, out);
        }
        if accepted {
            return NoticeEnd::Yes;
        }
        // Sent only while the account's status is the one the person saw the notice under; a
        // different one is offered again (C53).
        match held {
            Some(held) if version == held.shown => {
                if self.ask_recap_notice(Some(held), out) {
                    NoticeEnd::Sent
                } else {
                    if let Some(live) = &mut self.live { live.recap.accept_held = Some(held); }
                    NoticeEnd::HeldAgain
                }
            }
            _ => NoticeEnd::Status(version),
        }
    }

    /// C61 (C4): a late answer to an Accept is a known yes only when the answer itself says
    /// so for this person: stamped by the backend the Accept went to, its receipt naming this
    /// account, this restore number and this life, its status naming exactly the notice
    /// version the Accept carried, and the session the Accept was pressed under still the
    /// present one. Any one of them not so: not taken, and the dialog says it was not sent.
    fn late_recap_yes(&self, scope: AppScope, from: AnswerContext, status: &NoticeStatus, seen: &Seen) -> bool {
        from.stamp == Some(scope.backend)
            && seen.backend == scope.backend
            && seen.account == scope.account
            && (seen.restore, seen.life) == (scope.restore, scope.life)
            && status.version == recap::NOTICE_VERSION
            && self.app_session().is_some_and(|now| now.scope == scope)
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
                // A2: the server's own word that the account is not told (another device's
                // state ahead of this one's): the old form at once, and the state read again.
                if live.recap.choosing {
                    if let Some((owner, state)) = live.recap.choice.as_mut() && *owner == scope {
                        state.recording = Recording::NotTold;
                    }
                    live.recap.checked = None;
                    tell_journal(live, scope, false);
                }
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
                    // A2: a row refused may be another device's switch-off: read the state again.
                    if live.recap.choosing { live.recap.checked = None; }
                }
                live.recap.retry_at = None;
                live.recap.next = Some(batch.next());
                let account = JournalAccount { backend_id: scope.backend, account: scope.account };
                self.read_again_after_upload(account, scope.life);
            }
            ResultOfUpload::Events { .. } => {}
        }
    }
}

/// A2: the choice call, its view and its presses.
impl Client {
    /// A2: what both apps show about recap recording; `None` unless the server takes choices
    /// (and recap recording is enabled, someone is signed in, and the server is the session's).
    pub fn recap_choice(&self) -> Option<RecapChoiceView> {
        let status = self.recap_status()?;
        let live = self.live.as_ref()?;
        if !live.recap.choosing { return None; }
        let scope = self.app_session()?.scope;
        let recording = live.recap.choice.as_ref().filter(|(owner, _)| *owner == scope).map(|(_, state)| state.recording);
        let in_comparisons = live.recap.choice.as_ref().filter(|(owner, _)| *owner == scope).is_some_and(|(_, state)| state.in_comparisons);
        let recorded = matches!(recording, Some(Recording::Accepted | Recording::On));
        Some(RecapChoiceView {
            account: status.account,
            life: status.life,
            recording,
            notice_wanted: recording == Some(Recording::NotTold) && live.recap.put_off != Some(scope),
            working: live.recap.pressed.is_some_and(|(owner, _)| owner == scope)
                || live.recap.confirming.is_some_and(|(owner, _)| owner == scope),
            switch_on: recording.map(|_| recorded),
            comparisons: recorded.then_some(in_comparisons),
            line: (live.recap.not_saved == Some(scope))
                .then_some(if live.offline { words::RECAP_STATE_OFFLINE } else { words::RECAP_NOT_SAVED }),
            unknown_line: recording.is_none().then_some(match self.recap_row() {
                RecapRow::Checking => words::RECAP_STATE_CHECKING,
                RecapRow::Offline => words::RECAP_STATE_OFFLINE,
                row => row.words(),
            }),
            words: RecapWords::WORDS,
        })
    }

    /// A2: a press is sent only to a server that takes choices, only from a state the server
    /// answered, one at a time, and only for what it can change: OK only while `not_told`
    /// (never `shown` for an `accepted` account). With nothing to send it to now, it is not
    /// held: the line says it was not saved.
    fn recap_press(&mut self, press: RecapPress, out: &mut Vec<Do>) {
        let Some(view) = self.recap_choice() else { return; };
        let Some(scope) = self.app_session().map(|session| session.scope) else { return; };
        // Closed also while a press is out: the notice stays put off for this run.
        if press == RecapPress::Closed {
            if view.notice_wanted && let Some(live) = self.live.as_mut() {
                live.recap.put_off = Some(scope);
            }
            return;
        }
        if view.working { return; }
        let Some(recording) = view.recording else { return; };
        let choice = match (press, recording) {
            (RecapPress::Ok, Recording::NotTold) => Choice::Shown,
            (RecapPress::SwitchOff, Recording::Accepted | Recording::On | Recording::NotTold) => Choice::Off,
            (RecapPress::SwitchOn, Recording::Off | Recording::NotTold) => Choice::On,
            (RecapPress::LeaveComparisons, _) if view.comparisons == Some(true) => Choice::LeaveComparisons,
            (RecapPress::RejoinComparisons, _) if view.comparisons == Some(false) => Choice::RejoinComparisons,
            _ => return,
        };
        if let Some(live) = self.live.as_mut() {
            live.recap.not_saved = None;
        }
        if self.ask_recap_choice(scope, choice, out) {
            // A switch-off is kept by the journal as it goes: a crash before its answer comes
            // back leaves the old form (the answer, or the next read, says on if it was not done).
            if choice == Choice::Off && let Some(live) = self.live.as_mut() {
                tell_journal(live, scope, false);
            }
            return;
        }
        if let Some(live) = self.live.as_mut() {
            live.recap.not_saved = Some(scope);
        }
        // The server's yes not held now (a cut call): its check is asked, as a person waits
        // (C32); the state is read again when it answers. The press itself is not held.
        if self.recap_authority().is_none() {
            self.person_waiting(out);
        }
    }

    fn ask_recap_choice(&mut self, scope: AppScope, choice: Choice, out: &mut Vec<Do>) -> bool {
        if self.recap_authority().is_none_or(|(current, _)| current != scope) { return false; }
        let (Some(session), Some(head)) = (self.session(), self.head()) else { return false; };
        let Some(serial) = self.live.as_ref().map(|live| live.recap.choice_serial) else { return false; };
        let Some(body) = hidden(account::encode(&RecapChoice { head, choice: Some(choice) })) else { return false; };
        let asked = self.ask(Purpose::RecapChoice { scope, choice: Some(choice), serial }, recap::CHOICE_PATH, Some(&session), Some(body), out);
        if asked && let Some(live) = self.live.as_mut() {
            live.recap.pressed = Some((scope, choice));
            // A read asked before the press is never taken (R-A2W must fix 1).
            live.recap.choice_serial = live.recap.choice_serial.wrapping_add(1);
        }
        asked
    }

    /// A2: the press for `scope` is still the one out (for `waits_for`).
    pub(super) fn recap_press_live(&self, scope: AppScope, choice: Choice) -> bool {
        self.live.as_ref().is_some_and(|live| live.recap.pressed == Some((scope, choice)))
    }

    /// A2: a press whose call is no longer out and was not answered here (failed, cut, dropped
    /// at Offline or a change of session, refused its write) may have been done: the view stays
    /// working and the state is read again; the read's answer says whether it was saved. With
    /// no read to be had (the server's yes not held), the state is not known.
    fn settle_press_out(&mut self, out: &mut Vec<Do>) {
        let Some(live) = self.live.as_mut() else { return; };
        if let Some((scope, choice)) = live.recap.pressed {
            let still_out = live.waiting(|purpose| matches!(purpose, Purpose::RecapChoice { scope: asked, choice: Some(asked_for), .. }
                if *asked == scope && *asked_for == choice));
            if !still_out {
                live.recap.pressed = None;
                // It may have been done: what was kept from before is not newer than it.
                live.recap.kept = None;
                live.recap.confirming = Some((scope, choice));
                live.recap.choice_serial = live.recap.choice_serial.wrapping_add(1);
                live.recap.checked = None;
            }
        }
        let Some((scope, _)) = live.recap.confirming else { return; };
        // With the server's yes held, the read goes in this same step.
        if self.recap_authority().is_some_and(|(current, _)| current == scope) { return; }
        // A cut call took the server's yes: its check is asked, as a person waits (C32), and the
        // read follows it. With neither out, whether the press was done is not known.
        self.person_waiting(out);
        let checking = self.recheck_in_flight();
        let Some(live) = self.live.as_mut() else { return; };
        let reading = live.waiting(|purpose| matches!(purpose, Purpose::RecapChoice { scope: asked, .. } if *asked == scope));
        if !checking && !reading {
            not_known_after_a_press(live, scope);
        }
    }

    /// A2: a press whose call never reached the server (no connection was opened, or it could
    /// not be made secure): nothing has changed, and the line says so at once. A Switch off
    /// told the journal off as it went: the journal is told the server's last answer again,
    /// and the state is read again (R-A2C round 2, should-know 1).
    pub(super) fn recap_press_not_sent(&mut self, scope: AppScope, choice: Choice) {
        let Some(live) = self.live.as_mut() else { return; };
        if live.recap.pressed == Some((scope, choice)) {
            live.recap.pressed = None;
            live.recap.not_saved = Some(scope);
            live.recap.choice_serial = live.recap.choice_serial.wrapping_add(1);
            // An answer that came while it was out is newer than the last one taken.
            if let Some(kept) = live.recap.kept.take().filter(|(owner, _)| *owner == scope) {
                live.recap.choice = Some(kept);
            }
            let on = recap_records(live, scope);
            tell_journal(live, scope, on);
            live.recap.checked = None;
        }
    }

    /// A2: after an upload batch the server answered, the state is read again, so a device
    /// behind another device's Switch on or off learns it within one batch (the lead's 21:45,
    /// R-A2C round 2 should-know 2): only at a server that takes choices, for this session's
    /// journal, at most once in [`RECAP_UPLOAD_READ_MS`] and so never within 15 s of the last
    /// ask of the state.
    pub(super) fn read_again_after_upload(&mut self, account: JournalAccount, life: u64) {
        let now = self.line_clock();
        let Some(scope) = self.app_session().map(|session| session.scope) else { return; };
        if (JournalAccount { backend_id: scope.backend, account: scope.account }, scope.life) != (account, life) { return; }
        let Some(live) = self.live.as_mut() else { return; };
        if !live.recap.enabled || !live.recap.choosing { return; }
        if live.recap.asked_at.is_some_and(|at| now < at.saturating_add(RECAP_UPLOAD_READ_MS)) { return; }
        live.recap.checked = None;
    }

    /// A2: rows of the recap journal go while the server's last answer is `accepted`, `on` or
    /// `off` (rows from before the off window are the server's to take; it strips or refuses
    /// the rest). Without choices, as before: only on the server's yes.
    pub(super) fn recap_uploads(&self, scope: AppScope) -> bool {
        let Some(live) = self.live.as_ref() else { return false; };
        if !live.recap.choosing {
            return self.recap_status().is_some_and(|status| status.confirmed);
        }
        live.recap.choice.as_ref().is_some_and(|(owner, state)| *owner == scope
            && matches!(state.recording, Recording::Accepted | Recording::On | Recording::Off))
    }

    /// A2: the state, read or after a press. Taken only for this session's account and life,
    /// and a read only if it was asked after the last press went and no press ended since
    /// (R-A2W must fix 1: a read that saw the state from before a Switch off never switches
    /// the journal back on; none is asked while a press is out); otherwise it is asked again.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn answered_recap_choice(&mut self, scope: AppScope, choice: Option<Choice>, serial: u64, status: u16, body: &[u8], from: AnswerContext, given: &Given, out: &mut Vec<Do>) {
        let pressed = choice.is_some() && self.live.as_mut()
            .and_then(|live| live.recap.pressed.take_if(|pressed| Some(*pressed) == choice.map(|choice| (scope, choice))))
            .is_some();
        let reply = outcome(account::read_reply::<RecapState>(status, body));
        let answer = self.common(reply, from, given, out);
        let current = from.current && self.recap_authority().is_some_and(|(current, _)| current == scope);
        let Some(live) = self.live.as_mut() else { return; };
        let stale = choice.is_none() && serial != live.recap.choice_serial;
        if choice.is_some() {
            live.recap.choice_serial = live.recap.choice_serial.wrapping_add(1);
        }
        let state = match answer {
            Some(Outcome::Done(state, seen)) if current && (seen.restore, seen.life) == (scope.restore, scope.life) => Some(state),
            _ => None,
        };
        let (state, newer) = if stale { (None, state) } else { (state, None) };
        // Kept only if asked just before the press that is out (one step behind: no press ended
        // since it was asked; none is asked while a press is out): never older than an answered write.
        if let Some(newer) = newer && live.recap.pressed.is_some_and(|(owner, _)| owner == scope)
            && serial.wrapping_add(1) == live.recap.choice_serial
        {
            live.recap.kept = Some((scope, newer));
        }
        if choice.is_some() {
            live.recap.kept = None;
        }
        let Some(state) = state else {
            if pressed {
                // It may have been done: read again before saying anything.
                live.recap.confirming = choice.map(|choice| (scope, choice));
            } else if !stale && live.recap.confirming.is_some_and(|(owner, _)| owner == scope) {
                not_known_after_a_press(live, scope);
            }
            if pressed || stale {
                live.recap.checked = None;
            }
            return;
        };
        // The line shows the last press's outcome until a read shows the state: after a press
        // whose answer was lost, only if this read shows it was not done.
        let confirmed = live.recap.confirming.take_if(|(owner, _)| *owner == scope);
        live.recap.not_saved = match confirmed {
            Some((_, asked)) if choice.is_none() && !done(asked, &state) => Some(scope),
            _ => None,
        };
        live.recap.status = Some((scope, NoticeStatus { version: state.version, account_full: state.account_full }));
        live.recap.held = false;
        live.recap.storage_held = false;
        live.recap.retry_at = None;
        let accepted = state.version >= recap::NOTICE_VERSION;
        let records = matches!(state.recording, Recording::Accepted | Recording::On);
        live.recap.choice = Some((scope, state));
        tell_journal(live, scope, records);
        if accepted {
            accepted_covers_notice(live, out);
        }
    }
}

/// For the tests: a hold put in as if it had outlived what the code drops it for (another
/// sign-in, another status, the offer gone, its time), so each of `keep_held_accept`'s guards
/// is shown alone.
#[cfg(test)]
impl Client {
    pub(super) fn recap_hold_for_test(&mut self, scope: AppScope, shown: u64, at_ms: u64) {
        if let Some(live) = self.live.as_mut() {
            live.recap.accept_held = Some(HeldAccept { scope, shown, at_ms, reheld: 0 });
        }
    }

    pub(super) fn recap_holding_for_test(&self) -> bool {
        self.live.as_ref().is_some_and(|live| live.recap.accept_held.is_some())
    }
}

/// Version 4 covers the older terms. Legacy adapters still receive their own version and data
/// when opening the same folder.
fn accepted_covers_notice(live: &mut Live, out: &mut Vec<Do>) {
    if let Some(saved) = live.saved.as_mut()
        && saved.notice.take().is_some()
    {
        if let Some(seen) = saved.recording_notice_acknowledged()
            && !live.notice_seen.contains(&seen)
        {
            live.notice_seen.push(seen);
        }
        out.push(Do::Keep(Keep::Saved(saved.copy())));
    }
}

/// A2: tells the journal of `scope` to record in the recap form from now on (`on`) or not,
/// once per change in this run (each run tells it at its first answer).
fn tell_journal(live: &mut Live, scope: AppScope, on: bool) {
    if live.recap.said == Some((scope, on)) { return; }
    live.recap.said = Some((scope, on));
    let (account, life) = (JournalAccount { backend_id: scope.backend, account: scope.account }, scope.life);
    live.recap.effects.push(if on { RecapJournalDo::SwitchOn { account, life } } else { RecapJournalDo::SwitchOff { account, life } });
}

/// A2: whether `state` shows `choice` done.
fn done(choice: Choice, state: &RecapState) -> bool {
    match choice {
        Choice::Shown => matches!(state.recording, Recording::Accepted | Recording::On),
        // The server keeps an earlier Accept: switched on again, it answers `accepted` (R-A2W must fix 2).
        Choice::On => matches!(state.recording, Recording::Accepted | Recording::On),
        Choice::Off => state.recording == Recording::Off,
        Choice::LeaveComparisons => !state.in_comparisons,
        Choice::RejoinComparisons => state.in_comparisons,
    }
}

/// A2: a press whose answer was lost and whose state could not be read: whether it was done
/// is not known, so the state is not known (never "nothing has changed").
fn not_known_after_a_press(live: &mut Live, scope: AppScope) {
    live.recap.confirming = None;
    live.recap.not_saved = None;
    if live.recap.choice.as_ref().is_some_and(|(owner, _)| *owner == scope) {
        live.recap.choice = None;
    }
}

/// A read of the notice's status or of the recap state is out.
fn recap_asking(live: &Live) -> bool {
    live.waiting(|purpose| matches!(purpose, Purpose::RecapNotice { .. } | Purpose::RecapChoice { .. }))
}

/// A2: the server's last answer for `scope` is `accepted` or `on`.
fn recap_records(live: &Live, scope: AppScope) -> bool {
    live.recap.choice.as_ref().is_some_and(|(owner, state)| *owner == scope && matches!(state.recording, Recording::Accepted | Recording::On))
}

/// C61 (K4): every Accept not yet written is dropped (held, or handed to the app and not granted
/// its write). Says whether one was.
fn drop_unwritten_accepts(live: &mut Live) -> bool {
    let before = live.flight.len();
    live.flight.retain(|flight| flight.granted || !matches!(flight.what, Purpose::RecapNotice { accept: true, .. }));
    live.flight.len() != before
}
