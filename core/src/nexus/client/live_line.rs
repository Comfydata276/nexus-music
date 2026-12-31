//! Live-line authority beside the ordinary request machine. All monotonic
//! milliseconds use the driver's clock for this boot that counts through sleep.

use super::*;
use crate::link::host::{ClaimHold, RivalRetirements, REPORT_WATCHDOG_MS as REPORT_WITHIN_MS, REPORT_WRITE_MS};
use crate::link::message::{LikeHint, LiveState, PlaylistHint};
use crate::nexus::jam::{HAS_JAMS, JAM_HEADER, JAM_VALUE, app::ToHost, limits::GRACE_MS};
use crate::nexus::line::{self, ClientFrame, FromPeer, Kind, Nonce, PeerKind, PlaceId, PlaceList, Ready, ServerFrame, ToPeer};
use serde::Deserialize;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};

const JUDGE_WITHIN_MS: u64 = 5_000;
const REPORT_PERMIT_MS: u64 = 1_000;
const REPORT_SPACING_MS: u64 = 100;
const WRITE_WINDOW_MS: u64 = 1_000;
const LINE_WRITE_LIMIT: usize = 18;
// A report needs no ordinary credit. The single writer can have at most one
// frame granted before a window and written inside it, so leave one place for it.
const ORDINARY_WRITE_LIMIT: usize = LINE_WRITE_LIMIT - (WRITE_WINDOW_MS / REPORT_SPACING_MS) as usize - 1;
const PRESSURE_SPACING_MS: u64 = (WRITE_WINDOW_MS + ORDINARY_WRITE_LIMIT as u64 - 1) / ORDINARY_WRITE_LIMIT as u64;
// A command and a read can each be outstanding. Allow for a replaced read
// and an older completion per peer as well, independently of our own asks.
const WAITING_REPLIES: usize = (line::MAX_PLACES - 1) * 4;
const LEAVE_BEFORE_MS: u64 = 2_000;
const MAX_UNSEEN_REPORTS: usize = line::MAX_MESSAGES_PER_SECOND * (REPORT_WITHIN_MS as usize / 1_000);
// A Sound has two u64s, an optional u64 age, and five booleans.
const REPORT_TEXT_BYTES: usize = 192;
// A Jam message (`docs/JAMS.md`) goes when nothing of the line's own waits, and leaves this many
// places of the window for what comes next. One that has waited this long is let in between.
const JAM_LEAVES: usize = 2;
const JAM_PATIENCE_MS: u64 = 600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LineId {
    pub account_generation: u64,
    pub line_generation: u64,
}

/// A single attempt, bound to its exact opening or outbound frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinePermit {
    pub line: LineId,
    pub serial: u64,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LineCursors {
    pub record: Option<u64>,
    pub queue: Option<u64>,
    pub recent: Option<u64>,
}

/// Current playback state, independent of any particular socket.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LineReport {
    #[serde(deserialize_with = "read_activation")]
    pub act: Option<line::Act>,
    pub sounding: bool,
    pub holding: bool,
    pub car: bool,
    pub deliberate: bool,
    pub leaving: bool,
    /// Start from this boot's sleep-inclusive clock, as for every line `at_ms`.
    /// Use Android `elapsedRealtime` or Windows `GetTickCount64`. Use `None`
    /// if the boot or clock cannot be established, including a restored sample.
    pub started_at_ms: Option<u64>,
    /// A start carried out for another device, which gives way to the news that somebody else
    /// has the music (L28). Hand it over as the link gave it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gives_way: Option<LineGivesWay>,
}

/// The news a start gives way to: a word of this line, newer than `under`, which has seen the
/// claim of `before`. On any other line the start argues its case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LineGivesWay {
    pub line: LineId,
    pub under: u64,
    #[serde(deserialize_with = "read_activation")]
    pub before: Option<line::Act>,
}

impl LineReport {
    fn sound(self, seq: u64, at_ms: Option<u64>) -> line::Sound {
        line::Sound {
            seq,
            act: self.act,
            sounding: self.sounding,
            holding: self.holding,
            age_ms: at_ms.zip(self.started_at_ms).and_then(|(now, started)| now.checked_sub(started)),
            car: self.car,
            deliberate: self.deliberate,
            leaving: self.leaving,
        }
    }

    fn normalized(self) -> Self {
        if self.act.is_none() {
            return Self { car: self.car, leaving: self.leaving, ..Self::default() };
        }
        Self { holding: self.holding && !self.sounding, ..self }
    }
}

fn read_activation<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<line::Act>, D::Error> {
    Option::<u64>::deserialize(input)?.map(|number| {
        line::Act::new(number).ok_or_else(|| serde::de::Error::custom("activation must be nonzero"))
    }).transpose()
}

#[derive(Debug)]
pub enum HostLineEvent {
    /// One-host mode. Ordinary Configure selects Steer mode.
    Configure {
        scope: AppScope,
        sharing: bool,
        eligible_until_ms: Option<u64>,
        cursors: LineCursors,
        report: LineReport,
    },
    Report { scope: AppScope, report: LineReport },
    /// The Jam on this device has something to say on this line. Said once or many times, it
    /// is given one [`LineSend::Jam`], and asks again for the next.
    Jam { line: LineId },
    /// No write was attempted. Return unused grants before requesting another.
    NotWritten { permit: LinePermit },
    /// The worker finished writing the report to the socket.
    Written { permit: LinePermit },
}

/// Capability confirmed on this socket, independently of hello.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LineJudging {
    Waiting,
    Judging,
    Unsupported,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HostLineEffect {
    Judging { line: LineId, status: LineJudging },
    Word { line: LineId, word: line::Word },
    /// The line was opened for Jams, and is judged: the device may host from here until the
    /// line's `Cancel`.
    #[serde(skip)]
    Jams { line: LineId },
    /// What the server said to the Jam on this device.
    #[serde(skip)]
    Jam { line: LineId, said: Box<ToHost> },
}

/// A report granted to the socket writer. Core records any claim at this grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LineReportWrite {
    pub permit: LinePermit,
    pub seq: u64,
    pub report: LineReport,
    /// Finish writing before this exclusive instant on the same clock as the grant.
    /// Return NotWritten if no write was attempted. Close on an incomplete write.
    pub write_by_ms: u64,
    /// A terminal send closes by the same deadline as its write.
    pub close_by_ms: Option<u64>,
}

#[derive(Debug)]
pub enum LineEvent {
    Host(HostLineEvent),
    /// A fresh session starts with both switches disabled. A driver's eligibility
    /// is an exclusive deadline. Use u64::MAX while foreground or playing.
    Configure {
        scope: AppScope,
        steering: bool,
        sharing: bool,
        eligible_until_ms: Option<u64>,
        cursors: LineCursors,
    },
    Reconnect { scope: AppScope },
    /// Recheck capability on the signed-in origin without restarting the account.
    CheckHello { scope: AppScope },
    /// A cut-over app has a shared write waiting for the server.
    SharingWaiting { scope: AppScope, waiting: bool },
    /// A fresh HTTP read opportunity, on foreground entry or after an accepted write.
    Refresh { scope: AppScope },
    Tick { scope: AppScope },
    Upgraded { line: LineId },
    IdentifiedUpgrade { line: LineId, backend: BackendId },
    Rejected { line: LineId, status: u16, body: AnswerBody },
    Closed { line: LineId },
    Text { line: LineId, body: AnswerBody },
    /// A binary or oversized message, or a protocol error detected by the transport.
    Malformed { line: LineId },
    /// A peer frame and, for an Ask, the device request's local deadline.
    Peer { line: LineId, peer: ToPeer, until_ms: Option<u64> },
    /// Answer every Fetch, including a failure. Supply a page only after the
    /// typed HTTP ask, receipt, scope, and page were accepted.
    Fetched { scope: AppScope, fetch: u64, page: Option<LinePage> },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinePage {
    pub cursor: u64,
    pub more: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LineStatus {
    Disabled,
    Unsupported,
    Offline,
    Away,
    Opening,
    Ready,
    Unavailable,
    Reopening,
}

impl LineStatus {
    pub fn needs_attention(self) -> bool {
        matches!(self, Self::Offline | Self::Away | Self::Opening | Self::Unavailable | Self::Reopening)
    }

    pub fn sharing_words(self) -> &'static str {
        match self {
            Self::Disabled => "Sharing is paused on this PC.",
            Self::Unsupported => "This Nexus server does not offer shared settings and saved queues.",
            Self::Offline => "Sharing is paused while Offline is on.",
            _ => "Sharing is waiting for your Nexus server. Your changes are kept on this PC.",
        }
    }
}

/// How long a loss of the line is not told in Connect (W28): a local stall or a proxy dropping
/// an idle line is back within it.
pub const CONNECT_HOLD_MS: u64 = 3_000;

/// What an app's Connect shows (W28).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectShows {
    /// No Connect: nobody signed in to the Nexus server, or a different server answers at its
    /// address (the person is signed out of it).
    Hidden,
    /// Today's panel: linking works, or a loss is young, or a refusal (Settings says that one).
    Linking,
    /// Why it can't link, in place of what could not act.
    Reason(ConnectReason),
}

/// Why an app's Connect can't link just now (W28): said in its panel in place of what could
/// not act, the same on the PC and the phone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectReason {
    /// Offline mode is on: the panel offers to turn it off.
    Offline,
    /// The session is not verified, and core's check of it is out or near.
    Connecting,
    /// The Nexus server can't be reached, and comes back by itself (core's checks, the
    /// line's own reopening).
    CantReach,
    /// The Nexus server answered, and does not offer linking.
    NoLinking,
    /// The Nexus server refused this copy as too old: nothing comes back until it is updated.
    TooOld,
    /// C37 R5: the line's opening was refused by something that will not change by itself (C28:
    /// not a 408, 429 or 5xx, not an end of the session). The line keeps trying on its long
    /// back-off, up to every 15 minutes.
    Refused,
}

/// C37 R5: the line's last refusal of the kind that will not change by itself, for the app's
/// record: its status, and whether the body was a recognised Nexus refusal or a page from
/// a proxy or front. The reply's stamp is handled independently by the confirmation rules.
/// No address and no body. `serial` rises with each one. `scope`: the account and session the
/// line was for when it was refused, so the record goes to that account and no other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LineRefusal {
    pub serial: u64,
    pub status: u16,
    pub from_server: bool,
    pub scope: AppScope,
}

impl ConnectReason {
    pub fn words(self) -> &'static str {
        words::connect(self)
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LineEffect {
    Host(HostLineEffect),
    Open { permit: LinePermit, deadline_ms: u64 },
    Send { permit: LinePermit },
    /// Close this exact socket (or opening). Retire the steering epoch immediately.
    Cancel { line: LineId },
    /// A reason to issue a fresh typed HTTP read. 'cursor' is the last applied page.
    Fetch { scope: AppScope, fetch: u64, kind: Kind, cursor: Option<u64> },
    Ready { line: LineId, ready: Ready },
    Places { line: LineId, places: PlaceList },
    Dispatch { line: LineId, peer: FromPeer },
    Delivery { line: LineId, reply: line::Reply },
    Show { status: LineStatus, words: &'static str },
}

#[derive(Debug, Serialize)]
pub struct LineOpening {
    pub method: &'static str,
    pub url: String,
    pub authorization: Hidden,
    pub headers: Vec<(&'static str, String)>,
    pub deadline_ms: u64,
}

/// Returned only once, immediately before the transport writes. The driver
/// writes to the line named in the permit, and closes it on any send failure.
#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LineSend {
    Upgrade(LineOpening),
    Text(Hidden),
    Report { body: Hidden, write: LineReportWrite },
    /// Write what the Jam has to say now, if it still has anything: made at this moment, it is
    /// never out of date.
    #[serde(skip)]
    Jam,
    // The local JSON adapter retains its text field and gets a write deadline beside it.
    #[serde(untagged)]
    Ask { #[serde(rename = "text")] body: Hidden, write_by_ms: u64 },
}

#[derive(Debug, Default)]
pub struct LineUpdate {
    pub effects: Vec<LineEffect>,
    /// These are the normal account effects, in their ordinary order.
    pub things: Vec<Do>,
    /// Replace the driver's wake-up with this absolute monotonic deadline.
    pub next_ms: Option<u64>,
}

struct Policy {
    scope: AppScope,
    steering: bool,
    sharing: bool,
    until: Option<u64>,
    report: Option<LineReport>,
}

impl Policy {
    fn eligible(&self, at_ms: u64) -> bool {
        self.until.is_some_and(|until| at_ms < until)
    }

    fn leave_at(&self, at_ms: u64) -> Option<u64> {
        let report = self.report?;
        if report.leaving {
            return Some(at_ms);
        }
        self.until.filter(|until| *until != u64::MAX).map(|until| until.saturating_sub(LEAVE_BEFORE_MS))
    }

    fn leaving(&self, at_ms: u64) -> bool {
        self.leave_at(at_ms).is_some_and(|leave| at_ms >= leave)
    }
}

enum ConnState {
    Opening { deadline: u64, permit: Option<LinePermit>, upgraded: bool },
    Ready { place: PlaceId, device: DeviceId, places: PlaceList, ready_since: u64, heard: u64, sent: u64 },
}

struct Conn {
    id: LineId,
    epoch: u64,
    backend: Option<BackendId>,
    state: ConnState,
    host: Option<HostSocket>,
    /// It was opened for Jams.
    jams: bool,
}

/// The Jam's place among what waits to be written.
struct JamTurn {
    permit: LinePermit,
    since: u64,
    offered: bool,
}

#[derive(Clone, Copy)]
struct ReportTicket {
    permit: LinePermit,
    seq: u64,
    expires: u64,
}

struct UnseenReport {
    ticket: ReportTicket,
    owed_since: u64,
    claim: Option<line::Act>,
    hold_from: Option<u64>,
    written: bool,
}

struct HostSocket {
    status: LineJudging,
    first_by: Option<u64>,
    seq: u64,
    last_seen: u64,
    owed_since: Option<u64>,
    pending: Option<ReportTicket>,
    unseen: VecDeque<UnseenReport>,
    seen_claims: HashMap<line::Act, u64>,
    closing: Option<(LinePermit, u64)>,
    /// When the first claim of this socket's unwritten stretch became owed: the owed claim's
    /// hold is measured from then (C32; no word restarts it, C34: nor a newer claim, a pause
    /// or another activation while nothing has been written). Cleared by a write.
    hold_from: Option<u64>,
    /// The claim taken back before its report was granted ([`ClaimHold::TakeBack`]): not said
    /// until the player's next report, which is on its way (L28).
    taken_back: TakenBack,
    /// The newest word's number and `seen`, if it names another device that has not gone away.
    elsewhere: Option<(u64, u64)>,
    /// The report last granted said, of a start that gives way, that it does not sound: the line
    /// had read the word that stops it, and the player has yet to come to that word (L28).
    withheld: bool,
}

/// An activation, or none (0, which no activation is), that a look at the client can note. The
/// account's lock puts the looks in order; this only lets the client be shared between threads.
#[derive(Default)]
struct TakenBack(AtomicU64);

impl TakenBack {
    fn get(&self) -> Option<line::Act> {
        line::Act::new(self.0.load(Ordering::Relaxed))
    }

    fn set(&self, act: Option<line::Act>) {
        self.0.store(act.map_or(0, line::Act::get), Ordering::Relaxed);
    }
}

impl HostSocket {
    fn new() -> Self {
        Self {
            status: LineJudging::Waiting,
            first_by: None,
            seq: 0,
            last_seen: 0,
            owed_since: None,
            pending: None,
            unseen: VecDeque::new(),
            seen_claims: HashMap::new(),
            closing: None,
            hold_from: None,
            taken_back: TakenBack::default(),
            elsewhere: None,
            withheld: false,
        }
    }

    fn check_first_word(&mut self, line: LineId, at_ms: u64, effects: &mut Vec<LineEffect>) {
        if self.first_by.is_some_and(|due| at_ms >= due) {
            self.first_by = None;
            self.status = LineJudging::Unsupported;
            effects.push(LineEffect::Host(HostLineEffect::Judging { line, status: self.status }));
        }
    }

    fn owe(&mut self, at_ms: u64) {
        if self.status == LineJudging::Judging && self.closing.is_none() {
            self.owed_since.get_or_insert(at_ms);
        }
    }

    /// After the report became owed: a claim it holds, unwritten, anchors the hold if nothing
    /// unwritten has claimed since the last write (C34: the first claim of the stretch).
    fn note_claim(&mut self, at_ms: u64, claim: Option<line::Act>) {
        if claim.is_some() && self.report_unwritten() && self.hold_from.is_none() {
            self.hold_from = Some(at_ms);
        }
    }

    fn report_unwritten(&self) -> bool {
        self.owed_since.is_some() || self.pending.is_some()
    }

    fn report_due(&self) -> Option<u64> {
        [self.owed_since, self.unseen.iter().map(|report| report.owed_since).min()]
            .into_iter().flatten().min().map(|since| since.saturating_add(REPORT_WITHIN_MS))
    }

    fn latest_grant(&self) -> u64 {
        self.unseen.back().map_or(self.last_seen, |report| report.ticket.seq)
    }

    fn latest_claim(&self, act: line::Act) -> Option<u64> {
        self.unseen.iter().rev().find(|report| report.written && report.claim == Some(act))
            .map(|report| report.ticket.seq).or_else(|| self.seen_claims.get(&act).copied())
    }

    /// The number the claim of `act` went out under, or is on its way out under.
    fn claim_out(&self, act: line::Act) -> Option<u64> {
        self.unfinished().rev().find(|report| report.claim == Some(act)).map(|report| report.ticket.seq)
            .or_else(|| self.latest_claim(act))
    }

    fn covers_claim(&self, act: line::Act, seen: u64) -> bool {
        // A newer owed or granted claim may still be unacknowledged. In that
        // case coverage of an earlier written claim does not end this run.
        !self.report_unwritten()
            && !self.unfinished().any(|report| report.claim == Some(act))
            && self.latest_claim(act).is_some_and(|claim| claim <= seen)
    }

    fn unfinished(&self) -> impl DoubleEndedIterator<Item = &UnseenReport> {
        self.unseen.iter().filter(|report| !report.written)
    }

    fn written(&mut self, permit: LinePermit) {
        if let Some(report) = self.unseen.iter_mut().find(|report| report.ticket.permit == permit) {
            report.written = true;
        }
    }

    fn acknowledge(&mut self, seen: u64) {
        self.last_seen = self.last_seen.max(seen);
        while let Some(report) = self.unseen.pop_front_if(|report| report.ticket.seq <= seen) {
            if let Some(act) = report.claim {
                self.seen_claims.insert(act, report.ticket.seq);
            }
        }
    }

    fn not_written(&mut self, permit: LinePermit) {
        if self.pending.is_some_and(|ticket| ticket.permit == permit) {
            self.pending = None;
        }
        if let Some(index) = self.unseen.iter().position(|report| !report.written && report.ticket.permit == permit)
            && let Some(report) = self.unseen.remove(index)
        {
            let since = self.owed_since.get_or_insert(report.owed_since);
            *since = (*since).min(report.owed_since);
            // Its claim is owed again, held from when it was first owed: the earlier of that and
            // a newer claim's anchor, so failed writes never push the hold's start forward (C34).
            if let Some(from) = report.hold_from {
                self.hold_from = Some(self.hold_from.map_or(from, |pending| pending.min(from)));
            }
            if self.closing.is_some_and(|(closing, _)| closing == permit) {
                self.closing = None;
            }
        }
    }

    fn write_blocked(&self, at_ms: u64) -> bool {
        self.closing.is_some() || self.report_due().is_some_and(|due| at_ms >= due)
    }

    fn can_stage_report(&self) -> bool {
        self.owed_since.is_some() && self.pending.is_none() && self.unseen.len() < MAX_UNSEEN_REPORTS
    }

    fn next_ms(&self, at_ms: u64, next_report_at: u64) -> Option<u64> {
        if let Some((_, deadline)) = self.closing {
            return Some(deadline);
        }
        let pacing = (self.can_stage_report() && next_report_at > at_ms).then_some(next_report_at);
        [self.first_by, self.report_due(), self.pending.map(|ticket| ticket.expires), pacing]
            .into_iter().flatten().min()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PeerSend {
    Ask,
    Reply,
    State { sound: bool },
    Like,
    Playlist,
}

#[derive(Clone, Copy)]
enum FrameKind {
    Heartbeat,
    Peer(PlaceId, Nonce, PeerSend),
}

impl FrameKind {
    fn priority(self) -> u8 {
        match self {
            Self::Peer(_, _, PeerSend::Reply) => 0,
            Self::Heartbeat => 1,
            Self::Peer(_, _, PeerSend::Ask) => 2,
            Self::Peer(_, _, PeerSend::State { .. }) => 3,
            Self::Peer(_, _, PeerSend::Like) => 4,
            Self::Peer(_, _, PeerSend::Playlist) => 5,
        }
    }

    fn hint_order(self) -> u8 {
        match self { Self::Peer(_, _, PeerSend::Like) => 1, Self::Peer(_, _, PeerSend::Playlist) => 2, _ => 0 }
    }

    fn is_hint(self) -> bool {
        self.hint_order() > 0
    }

    fn is_reply(self) -> bool {
        matches!(self, Self::Peer(_, _, PeerSend::Reply))
    }
}

struct PendingFrame {
    permit: LinePermit,
    expires: u64,
    ask_deadline: bool,
    kind: FrameKind,
    body: Hidden,
    offered: bool,
}

impl PendingFrame {
    fn undelivered(&self) -> Option<LineEffect> {
        match self.kind {
            FrameKind::Peer(to, nonce, _) => Some(not_delivered(self.permit.line, to, nonce)),
            FrameKind::Heartbeat => None,
        }
    }

    fn target_missing(&self, places: &PlaceList) -> bool {
        matches!(self.kind, FrameKind::Peer(to, _, _) if places.find(to).is_none())
    }
}

fn not_delivered(line: LineId, to: PlaceId, nonce: Nonce) -> LineEffect {
    LineEffect::Delivery { line, reply: line::Reply { to, nonce, delivery: line::Delivery::NotDelivered } }
}

#[derive(Default)]
struct Read {
    cursor: Option<u64>,
    target: u64,
    dirty: bool,
    refresh: bool,
    flight: Option<(u64, u64)>, // request id, target when asked
}

impl Read {
    fn notice(&mut self, kind: Kind, revision: u64) {
        if kind == Kind::Recent {
            // Recent replaces the whole list. Its watermark can change in either direction.
            self.target = revision;
            self.dirty = self.flight.map_or(self.cursor != Some(revision), |(_, asked)| asked != revision);
            return;
        }
        self.target = self.target.max(revision);
        // An equivalent notice during an outstanding read adds no work.
        self.dirty |= self.cursor.is_none_or(|cursor| cursor < revision)
            && self.flight.is_none_or(|(_, asked)| asked < revision);
    }

    fn finish(&mut self, kind: Kind, page: Option<LinePage>) {
        if self.flight.take().is_none() {
            return;
        }
        if kind == Kind::Recent {
            if let Some(page) = page.filter(|page| !page.more) {
                self.cursor = Some(page.cursor);
                self.dirty &= page.cursor != self.target;
            }
            return;
        }
        if let Some(page) = page
            && self.cursor.is_none_or(|old| old <= page.cursor)
            && (!page.more || self.cursor != Some(page.cursor))
        {
            let advanced = self.cursor != Some(page.cursor);
            self.cursor = Some(page.cursor);
            self.dirty = page.more || ((self.dirty || advanced) && page.cursor < self.target);
        }
        // Failed or inconsistent pages preserve the last cursor. A notice/timer
        // that came in during the request can still prompt a fresh read.
    }
}

#[cfg(test)]
#[derive(Debug)]
pub(super) struct LineLook {
    pub wanting: bool,
    pub connection: Option<(LineId, bool)>,
    pub reopen_at: Option<u64>,
    pub at_ms: u64,
    /// C37: the opening is due and waits for the owed check of the server, which is out.
    pub checking: bool,
    /// C37 (the review's M5): something is held, or the opening was set to wait for a check;
    /// and whether any check (`Verify`) is out.
    pub waiting_for_check: bool,
    pub all_checks_scheduled: bool,
}

#[derive(Default)]
pub(super) struct LiveLine {
    policy: Option<Policy>,
    connection: Option<Conn>,
    rival_retirements: RivalRetirements,
    frames: Vec<PendingFrame>,
    /// This app hosts Jams where the server does. One that never says so is shown nothing of them.
    hosts_jams: bool,
    jam: Option<JamTurn>,
    // The relay's window follows the device across connection replacements.
    ordinary_writes: VecDeque<u64>,
    next_report_at: u64,
    ordinary_waited: bool,
    deliveries: Vec<LineEffect>,
    reads: [Read; 3],
    reconcile_at: Option<u64>,
    sharing_waiting: bool,
    sharing_check_at: Option<u64>,
    sharing_hello_at: Option<(AppScope, u64)>,
    sharing_hello_due: Option<u64>,
    attempt: bool,
    at_ms: u64,
    reopen_at: Option<u64>,
    fast_check_retried: bool,
    // The next reopen's delay while lines keep failing; None starts a series at a second.
    retry_delay: Option<u64>,
    /// C37 R5: the last refusal that will not change by itself, for the app's record.
    last_refusal: Option<LineRefusal>,
    /// C37: the line was lost (failed, dropped, refused or stuck) since the client last
    /// looked: a fresh check of the server is owed before the session goes there again.
    lost_since: bool,
    // Lines in a row that came back whole and then died within a minute (C27's damping), and
    // when the last of them died: the count is forgotten after a quiet `REOPEN_QUIET_MS` (C28).
    young: u32,
    young_at: u64,
    // The series is of refusals that will not change by themselves (C28): its ceiling is long.
    refused: bool,
    // Until when a Jam could be waiting for this line: it was Ready, and opened for Jams.
    jam_waits_until: u64,
    serial: u64,
    generation: u64,
    cancelled: Option<LineId>,
    terminal_closed: bool,
    shown: Option<LineStatus>,
    // When the line was last lost after it had been ready, while it has not been ready since:
    // a loss younger than `CONNECT_HOLD_MS` is not told in Connect (W28).
    lost_at: Option<u64>,
    // Whether that hold was in force when the status was last told.
    held_told: Option<bool>,
}

/// Why a line ended or an open failed, for the back-off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lost {
    /// The server or the way to it: dropped, silent, malformed, or refused with 408, 429 or 5xx.
    Failed,
    /// Refused in a way that will not change by itself: a proxy's 401 or 403, a 404 or 405
    /// while the hello still says the server links, an answer that is not the server's.
    Refused,
    /// This client's own report watchdog (one-host: reports owed five seconds and not written).
    Watchdog,
}

/// The first reopen after the `young`th line in a row that came back whole and died within a
/// minute: 1, 2, 4, 8, 16, 32, then 60 seconds.
fn young_delay(young: u32) -> u64 {
    line::REOPEN_FIRST_MS.saturating_mul(1 << young.saturating_sub(1).min(16)).min(line::REOPEN_MAX_MS)
}

impl LiveLine {
    fn serial(&mut self) -> Option<u64> {
        self.serial = self.serial.checked_add(1)?;
        Some(self.serial)
    }

    fn forget(&mut self) {
        self.cancel();
        self.rival_retirements = RivalRetirements::default();
        self.young = 0;
        self.jam_waits_until = 0;
        // A refusal belongs to the account and session it was made under (R5).
        self.last_refusal = None;
        self.policy = None;
        self.terminal_closed = false;
        self.reads = Default::default();
        self.reconcile_at = None;
        self.sharing_waiting = false;
        self.sharing_check_at = None;
        self.sharing_hello_at = None;
        self.sharing_hello_due = None;
        self.shown = None;
    }

    fn cancel(&mut self) {
        if let Some(connection) = self.connection.take() {
            if connection.host.is_some() {
                self.rival_retirements.retire(self.policy.as_ref().and_then(|policy| policy.report)
                    .is_some_and(|report| report.sounding && !report.leaving));
            }
            if let ConnState::Ready { ready_since, .. } = connection.state {
                // A line that held Ready a minute clears the damping, however it ended (C28).
                if self.at_ms.saturating_sub(ready_since) >= line::REOPEN_STABLE_MS {
                    self.young = 0;
                }
                // However it ended here too: a change of the network closes it without `lost`.
                if connection.jams {
                    self.jam_waits_until = self.at_ms.saturating_add(GRACE_MS);
                }
            }
            self.cancelled = Some(connection.id);
        }
        self.discard_frames(|_| true);
        self.jam = None;
        self.ordinary_waited = false;
        self.attempt = false;
        self.reopen_at = None;
        self.fast_check_retried = false;
        self.retry_delay = None;
        self.refused = false;
    }

    fn discard_frames(&mut self, discard: impl Fn(&PendingFrame) -> bool) {
        self.frames.retain(|frame| {
            if !discard(frame) {
                return true;
            }
            self.deliveries.extend(frame.undelivered());
            false
        });
    }

    fn ordinary_places(&self, at: u64) -> usize {
        let spent = self.ordinary_writes.iter().filter(|&&sent| sent.saturating_add(WRITE_WINDOW_MS) > at).count();
        let offered = self.frames.iter().map(|frame| frame.offered).chain(self.jam.iter().map(|jam| jam.offered)).filter(|is| *is).count();
        ORDINARY_WRITE_LIMIT.saturating_sub(spent + offered)
    }

    fn offer_ordinary(&mut self, effects: &mut Vec<LineEffect>) {
        let places = self.ordinary_places(self.at_ms);
        let waiting = self.frames.iter().filter(|frame| !frame.offered).count();
        let prioritize = self.ordinary_waited || waiting > places;
        // Once there is a backlog, spread the writes as the allowance comes
        // back. Giving it all back in one burst makes an older controller
        // send its next group of asks in one burst too.
        let places = if prioritize {
            if self.frames.iter().any(|frame| frame.offered) || self.pressure_due() > self.at_ms { 0 }
            else { places.min(1) }
        } else {
            places
        };
        for _ in 0..places.min(waiting) {
            let frame = self.frames.iter_mut().filter(|frame| !frame.offered)
                .min_by_key(|frame| if prioritize { frame.kind.priority() } else { frame.kind.hint_order() })
                .expect("there is a waiting frame for each place offered");
            frame.offered = true;
            effects.push(LineEffect::Send { permit: frame.permit });
        }
        self.ordinary_waited = waiting > places;
    }

    /// The Jam's turn comes after all that waits of the line's own; with `impatient`, before it,
    /// if it has waited long enough.
    fn offer_jam(&mut self, impatient: bool, effects: &mut Vec<LineEffect>) {
        let at = self.at_ms;
        let places = self.ordinary_places(at);
        let others = self.frames.iter().any(|frame| !frame.offered);
        let Some(jam) = self.jam.as_mut().filter(|jam| !jam.offered) else { return };
        if if impatient { places > 0 && at >= jam.since.saturating_add(JAM_PATIENCE_MS) } else { places > JAM_LEAVES && !others } {
            jam.offered = true;
            effects.push(LineEffect::Send { permit: jam.permit });
        }
    }

    fn jam_due(&self, at: u64) -> Option<u64> {
        let jam = self.jam.as_ref().filter(|jam| !jam.offered)?;
        let patience = Some(jam.since.saturating_add(JAM_PATIENCE_MS)).filter(|due| *due > at);
        let place = self.ordinary_writes.iter().map(|sent| sent.saturating_add(WRITE_WINDOW_MS)).find(|due| *due > at);
        [patience, place].into_iter().flatten().min().or_else(|| Some(at.saturating_add(PRESSURE_SPACING_MS)))
    }

    fn ordinary_due(&self, at: u64) -> Option<u64> {
        if self.frames.iter().all(|frame| frame.offered) {
            return None;
        }
        // A place promised to the writer still counts until it is written
        // or returned. If it has not yet reached the socket, check later.
        let free = if self.ordinary_places(at) == 0 {
            self.ordinary_writes.iter().map(|sent| sent.saturating_add(WRITE_WINDOW_MS))
                .find(|&due| due > at).unwrap_or_else(|| at.saturating_add(WRITE_WINDOW_MS))
        } else {
            at.saturating_add(1)
        };
        let in_writer = self.frames.iter().any(|frame| frame.offered) || self.jam.as_ref().is_some_and(|jam| jam.offered);
        let spaced = if !self.ordinary_waited { 0 }
            else if in_writer { at.saturating_add(PRESSURE_SPACING_MS) }
            else { self.pressure_due() };
        Some(free.max(spaced))
    }

    fn pressure_due(&self) -> u64 {
        self.ordinary_writes.back().map_or(0, |sent| sent.saturating_add(PRESSURE_SPACING_MS))
    }

    fn note_ordinary_write(&mut self, at: u64) {
        while self.ordinary_writes.front().is_some_and(|sent| sent.saturating_add(WRITE_WINDOW_MS) <= at) {
            self.ordinary_writes.pop_front();
        }
        debug_assert!(self.ordinary_writes.len() < ORDINARY_WRITE_LIMIT);
        self.ordinary_writes.push_back(at);
    }

    fn suspend_reads(&mut self) {
        for read in &mut self.reads {
            read.flight = None;
            read.dirty = false;
            read.refresh = false;
        }
        self.reconcile_at = None;
    }

    fn configure(&mut self, policy: Policy, cursors: LineCursors) {
        // C31 (the lead's ruling): on the same session a host configure keeps the line's report;
        // only a report event changes it, so an app cannot talk itself out of the seat by a
        // configure. A new session starts from the report the app hands over.
        let policy = match self.policy.as_ref() {
            Some(old) if old.scope.same_session(policy.scope) && old.report.is_some() && policy.report.is_some() =>
                Policy { report: old.report, ..policy },
            _ => policy,
        };
        let old = self.policy.as_ref();
        if old.is_none() {
            self.reads = [cursors.record, cursors.queue, cursors.recent].map(|cursor| Read { cursor, ..Read::default() });
        }
        let eligible = policy.eligible(self.at_ms);
        let old_eligible = old.is_some_and(|p| p.eligible(self.at_ms));
        let mode_changed = old.is_some_and(|p| p.report.is_some() != policy.report.is_some());
        let report_changed = old.and_then(|p| p.report) != policy.report;
        let start = !old_eligible || old.is_none_or(|p| !p.steering) || mode_changed;
        let at = self.at_ms;
        if mode_changed {
            self.cancel();
        } else if report_changed && let Some(host) = self.host_mut() {
            host.owe(at);
            host.note_claim(at, policy.report.and_then(|report| report.held_claim()));
        }
        self.attempt |= eligible && policy.steering && start;
        if !policy.sharing {
            self.suspend_reads();
        }
        self.rival_retirements.activation(policy.report.and_then(|report| report.act));
        self.policy = Some(policy);
        self.resume_after_leave();
    }

    fn host_mut(&mut self) -> Option<&mut HostSocket> {
        self.connection.as_mut()?.host.as_mut()
    }

    fn update_report(&mut self, report: LineReport) {
        let Some(policy) = self.policy.as_mut().filter(|p| p.report.is_some()) else { return };
        policy.report = Some(report);
        self.rival_retirements.activation(report.act);
        let at = self.at_ms;
        if let Some(host) = self.host_mut() {
            host.taken_back.set(None);
            host.withheld = false;
            host.owe(at);
            host.note_claim(at, report.held_claim());
        }
        self.resume_after_leave();
    }

    fn resume_after_leave(&mut self) {
        if self.terminal_closed && self.policy.as_ref().is_some_and(|p| !p.leaving(self.at_ms)) {
            self.terminal_closed = false;
            self.attempt = true;
        }
    }

    fn finish_leave(&mut self) {
        self.cancel();
        self.terminal_closed = true;
        self.resume_after_leave();
    }

    /// The next reopen: the series' delay less up to a quarter at random, and never sooner than
    /// a server's `Retry-After`. The series doubles up to `ceiling`. `last`: a time the next is not
    /// to pass over, unless it is hardly a step away.
    fn retry(&mut self, given: &Given, ceiling: u64, at_least_ms: u64, last: Option<u64>) {
        let delay = self.retry_delay.unwrap_or(line::REOPEN_FIRST_MS);
        let jitter = given.random.as_ref().map_or(0, |random| random.spread(b"line reopen", delay / 4));
        let to_last = last.map(|last| last.saturating_sub(self.at_ms)).filter(|wait| *wait >= line::REOPEN_FIRST_MS);
        let wait = (delay - jitter).min(to_last.unwrap_or(u64::MAX));
        self.reopen_at = Some(self.at_ms.saturating_add(wait.max(at_least_ms)));
        self.retry_delay = Some(delay.saturating_mul(2).min(ceiling));
    }

    /// The line is lost, or an open failed before Ready: it is asked for again on the back-off,
    /// whatever came before (C27: an open that failed before any Ready was never retried).
    /// `retry_after_ms`: a server's own wait (`Busy`), honoured as the least.
    fn lost(&mut self, given: &Given, why: Lost, retry_after_ms: u64) {
        if self.host_mut().is_some_and(|host| host.closing.is_some()) {
            self.finish_leave();
            return;
        }
        let lived = match self.connection.as_ref().map(|conn| &conn.state) {
            Some(ConnState::Ready { ready_since, .. }) => Some(self.at_ms.saturating_sub(*ready_since)),
            _ => None,
        };
        // A line that came back whole (C25, X6 fault 5): it held Ready a few seconds, or (a
        // judging line) its first word came.
        let judged = self.connection.as_ref().and_then(|conn| conn.host.as_ref()).is_some_and(|host| host.status == LineJudging::Judging);
        let whole = judged || lived.is_some_and(|ms| ms >= line::REOPEN_SETTLED_MS);
        let series = self.retry_delay;
        self.lost_since = true;
        // `cancel` also clears the damping for a line that lived a minute.
        self.cancel();
        // An old count is forgotten after a quiet stretch with no line dying young (C28).
        if self.at_ms.saturating_sub(self.young_at) >= line::REOPEN_QUIET_MS {
            self.young = 0;
        }
        // While a Jam could be waiting, a server that is not there is asked for in short steps.
        // (Core does not know whether there is one, only that the line was open for them.)
        let short = why == Lost::Failed && lived.is_none() && self.at_ms < self.jam_waits_until;
        let most = if short { line::REOPEN_JAM_MS } else { line::REOPEN_MAX_MS };
        self.retry_delay = match why {
            // This client's own five-second report watchdog closed a stuck line (a host in the
            // middle of a move has ten seconds at the judge): back in a second, not counted.
            Lost::Watchdog => None,
            _ if lived.is_some_and(|ms| ms >= line::REOPEN_STABLE_MS) => None,
            // Back in a second after it came back whole, however long the outage before (C25);
            // but each such line in a row that dies within a minute doubles that (C27).
            _ if whole => {
                self.young = self.young.saturating_add(1);
                self.young_at = self.at_ms;
                Some(young_delay(self.young))
            }
            // A refusal that will not change by itself: the series goes on, up to the long ceiling.
            Lost::Refused => series,
            // Failed before Ready, or dropped at once: the series goes on, within a minute.
            Lost::Failed => series.map(|delay| delay.min(most)),
        };
        self.refused = why == Lost::Refused;
        let ceiling = if self.refused { line::REOPEN_REFUSED_MAX_MS } else { most };
        let last = short.then(|| self.jam_waits_until.saturating_sub(line::REOPEN_JAM_LAST_MS));
        self.retry(given, ceiling, retry_after_ms.min(line::REOPEN_REFUSED_MAX_MS), last);
    }

    fn fetch_all(&mut self) {
        for read in &mut self.reads {
            read.refresh = true;
        }
    }

    fn read(&mut self, kind: Kind) -> &mut Read {
        &mut self.reads[match kind { Kind::Record => 0, Kind::Queue => 1, Kind::Recent => 2 }]
    }

    fn accepts(&self, line: LineId) -> bool {
        self.connection.as_ref().is_some_and(|conn| conn.id == line)
    }

    fn opening_sent(&self) -> bool {
        self.connection.as_ref().is_some_and(|conn| matches!(conn.state, ConnState::Opening { permit: None, upgraded: false, .. }))
    }
}

impl Client {
    pub(super) fn stop_line(&mut self) {
        self.line.forget();
        self.line_network_down = false;
    }

    /// Drain after each ordinary `happened`, `start` or `stop`, under the same
    /// driver lock. A new line update also drains this effect before making work.
    pub fn take_line_cancellation(&mut self) -> Option<LineId> {
        self.line.cancelled.take()
    }

    /// Local outcomes already decided by a send check or an ordinary account
    /// transition. Drain under the driver lock with the result of that call.
    pub fn take_line_deliveries(&mut self) -> Vec<LineEffect> {
        std::mem::take(&mut self.line.deliveries)
    }

    pub(super) fn fence_line(&mut self) {
        let Some(policy) = self.line.policy.as_ref() else { return };
        let Some(session) = self.app_session().filter(|now| now.scope.same_session(policy.scope)) else {
            self.line.forget();
            return;
        };
        let life_moved = session.scope.life != policy.scope.life;
        if session.offline || self.line_network_down
            || (!self.line_supported() && (self.line.connection.is_some() || self.line.reopen_at.is_some()))
        {
            self.line.cancel();
            self.line.suspend_reads();
        }
        if life_moved {
            self.line.reads = Default::default();
            self.line.reconcile_at = None;
            self.line.sharing_waiting = false;
            self.line.sharing_check_at = None;
            self.line.sharing_hello_due = None;
            if let Some(policy) = &mut self.line.policy {
                policy.scope = session.scope;
            }
        }
    }

    /// Start the account machine and return any line effects from replacing it.
    /// Configure the new scope separately when it is available.
    pub fn start_with_line(&mut self, app: App, kept: Kept, given: &Given) -> LineUpdate {
        let configured = self.line.policy.is_some();
        let things = self.start(app, kept, given);
        self.finish_account_line_update(things, configured)
    }

    /// Start with the same clock that the driver will use for its first write.
    pub fn start_with_line_at(&mut self, app: App, kept: Kept, at_ms: u64, given: &Given) -> LineUpdate {
        self.advance_line_clock(at_ms);
        self.start_with_line(app, kept, given)
    }

    /// Stop the account machine and retire its exact line and next wake.
    pub fn stop_with_line(&mut self) -> LineUpdate {
        let configured = self.line.policy.is_some();
        self.stop();
        self.finish_account_line_update(Vec::new(), configured)
    }

    /// Drive an ordinary account event and the configured line together.
    /// Pass the same monotonic clock used for line events and send checks.
    /// The line's clock for an event that came without one (C31; C32 for a sleep). The wall
    /// clock alone cannot tell a sleep (real time) from a correction (not time at all), so:
    /// - **The line configured** (the app has a line driver, which wakes the line at its
    ///   `next_ms`): the line's clock is not moved. The driver's own events bring the line's
    ///   time, a sleep included (its clock counts through suspend); a wall jump forward cannot
    ///   run the line's deadlines out and close a healthy line.
    /// - **An app without one**: the wall clock's whole step, never backwards. A sleep is then
    ///   the time it was, and the session's re-check due during it is asked on waking. A
    ///   correction forward is taken as time too: the safe side, as nothing on this clock but
    ///   that re-check (with no line) can come due, and it comes due at most once early.
    pub(super) fn line_clock_by_wall(&self, wall_ms: u64) -> u64 {
        let Some((wall, at)) = self.line_wall else { return self.line.at_ms };
        if self.line.policy.is_some() {
            return self.line.at_ms;
        }
        at.saturating_add(wall_ms.saturating_sub(wall)).max(self.line.at_ms)
    }

    /// The line's clock moves on, never back. A check asked before the clock was first told
    /// (at a start) was asked at the clock's first time (C32: the person's 15 s count from it).
    pub(super) fn advance_line_clock(&mut self, at_ms: u64) {
        if self.line.at_ms == 0
            && let Some(live) = self.live.as_mut()
            && live.verify_asked_ms == Some(0)
        {
            live.verify_asked_ms = Some(at_ms);
        }
        self.line.at_ms = self.line.at_ms.max(at_ms);
    }

    pub(super) fn note_line_wall(&mut self, wall_ms: u64) {
        self.line_wall = Some((wall_ms, self.line.at_ms));
    }

    pub fn happened_with_line(&mut self, event: Happened, at_ms: u64, given: &Given) -> LineUpdate {
        let configured = self.line.policy.is_some();
        let was_usable = configured && self.line_online() && self.line_supported();
        // Offline switched off is the person's act: the line is asked at once, its damping of
        // young losses from before reset (C37 R4; the 0.41.10 notes' "at once").
        let offline_off = matches!(event, Happened::Offline(false)) && self.live.as_ref().is_some_and(|live| live.offline);
        // An ordinary sharing POST's answer can ask for a scoped hello.
        self.advance_line_clock(at_ms);
        self.note_line_wall(given.now_ms);
        // C37 (the review's M3): the line's deadlines first. After a sleep (Windows tells core
        // nothing of one) the first thing heard, even a press, finds the line's silence over:
        // the line is lost and the check owed before that event's call can go.
        if self.line.policy.is_some() {
            self.check_line_deadlines(given);
            self.invalidate_lost_line();
        }
        let mut things = self.happened(event, given);
        // C29: the session's re-check, on the line's clock.
        let now = self.line.at_ms;
        self.keep_rechecking(given, now, &mut things);
        if self.line.policy.is_none() {
            return self.finish_account_line_update(things, configured);
        }
        self.check_line_deadlines(given);
        if !was_usable && self.line_online() && self.line_supported() {
            self.line.attempt = true;
        }
        if offline_off {
            self.line.young = 0;
            self.line.attempt |= self.line.connection.is_none();
        }
        let mut effects = Vec::new();
        self.drive_line(given, &mut effects, &mut things);
        self.flush_checks(&mut things);
        self.drain_line_effects(&mut effects);
        LineUpdate { effects, things, next_ms: self.next_line_ms() }
    }

    fn finish_account_line_update(&mut self, things: Vec<Do>, configured: bool) -> LineUpdate {
        let mut effects = Vec::new();
        if configured && self.line.policy.is_none() {
            let status = LineStatus::Disabled;
            effects.push(LineEffect::Show { status, words: words::line(status) });
        }
        self.drain_line_effects(&mut effects);
        LineUpdate { effects, things, next_ms: self.next_line_ms() }
    }

    fn drain_line_effects(&mut self, effects: &mut Vec<LineEffect>) {
        effects.extend(self.take_line_deliveries());
        if let Some(line) = self.take_line_cancellation() {
            effects.retain(|effect| !matches!(effect,
                LineEffect::Host(HostLineEffect::Word { line: stale, .. } | HostLineEffect::Judging { line: stale, .. }
                    | HostLineEffect::Jams { line: stale } | HostLineEffect::Jam { line: stale, .. }) if *stale == line));
            effects.insert(0, LineEffect::Cancel { line });
        }
    }

    /// The verified account's backend advertises the devices-together feature.
    /// The app's rollout switch and the person's choices are separate.
    pub fn line_supported(&self) -> bool {
        let Some(session) = self.app_session().filter(|session| session.verified) else { return false };
        self.live.as_ref().and_then(|live| live.saved.as_ref()).is_some_and(|saved|
            self.line_hello.iter().any(|(at, id)| *at == saved.nexus && *id == session.scope.backend)
        )
    }

    /// This app can host a Jam, where the server offers them. Until it says so nothing is asked
    /// of the server about them and nothing said.
    pub fn host_jams(&mut self) {
        self.line.hosts_jams = true;
    }

    /// Whether the server of the account signed in here offers Jams, as it last said.
    pub fn offers_jams(&self) -> bool {
        let Some(backend) = self.app_session().map(|session| session.scope.backend) else { return false };
        self.line.hosts_jams && self.live.as_ref().and_then(|live| live.saved.as_ref())
            .is_some_and(|saved| self.jams_hello.iter().any(|(at, id)| *at == saved.nexus && *id == backend))
    }

    fn line_online(&self) -> bool {
        !self.line_network_down && self.app_session().is_some_and(|now| !now.offline && now.verified)
    }

    pub(super) fn heard_line_hello(&mut self, origin: &str, hello: &proto::Hello) {
        let supports = hello.does(proto::HAS_LIVE) && hello.does(proto::HAS_ACCOUNTS) && hello.speaks.meets(&SPEAKS);
        self.line_hello.retain(|(at, _)| at != origin);
        self.jams_hello.retain(|(at, _)| at != origin);
        if supports {
            self.line_hello.push((origin.to_owned(), hello.id));
            if hello.does(HAS_JAMS) {
                self.jams_hello.push((origin.to_owned(), hello.id));
            }
        }
        if self.active_identity().as_ref().is_some_and(|(at, expected)| at == origin && *expected == hello.id)
            && self.confirmed(origin) == Some(hello.id)
        {
            let epoch = self.epoch(origin);
            if let Some(conn) = self.line.connection.as_mut().filter(|conn| matches!(conn.state, ConnState::Ready { .. })) {
                conn.epoch = epoch;
            }
        }
    }

    pub(super) fn check_line_hello(&mut self, scope: AppScope, out: &mut Vec<Do>) {
        if self.app_session().is_none_or(|session| session.scope != scope || session.offline) {
            return;
        }
        let Some(live) = self.live.as_ref() else { return };
        let Some(origin) = live.saved.as_ref().map(|saved| saved.nexus.clone()) else { return };
        // A sharing POST and the live upgrade can both report missing routes.
        // Keep one scoped check per interval and remember a refusal received
        // during the wait, even if nothing is queued to be shared.
        let at = self.line.at_ms;
        if let Some((checked, last)) = self.line.sharing_hello_at
            && checked == scope && at < last.saturating_add(line::RECONCILE_MS)
        {
            self.line.sharing_hello_due = Some(last.saturating_add(line::RECONCILE_MS));
            return;
        }
        self.line.sharing_hello_due = None;
        if self.ask(Purpose::Verify { origin }, proto::HELLO, None, None, out) {
            self.line.sharing_hello_at = Some((scope, at));
            if self.line.sharing_check_at.is_some() {
                self.line.sharing_check_at = Some(at.saturating_add(line::RECONCILE_MS));
            }
        }
    }

    fn same_line_scope(&self, scope: AppScope) -> bool {
        self.app_session().is_some_and(|session| session.scope == scope)
    }

    /// Test and consume one live send permit. Each worker must call this under
    /// the account driver lock immediately before its actual upgrade or write.
    /// Sample the sleep-inclusive line clock in that turn.
    pub fn waits_for_line(&mut self, permit: LinePermit, at_ms: u64) -> Option<LineSend> {
        if !self.line.accepts(permit.line) {
            return None;
        }
        let sampled_at = at_ms;
        let age_at = (sampled_at >= self.line.at_ms).then_some(sampled_at);
        self.advance_line_clock(sampled_at);
        let at_ms = self.line.at_ms;
        let allowed_at_write = self.steering_allowed(permit.line, at_ms);
        self.expire_quiet_origins();
        let current = self.active_origin().map(|origin| self.epoch(origin));
        let confirmed = self.active_confirmed();
        let offers_jams = self.offers_jams();
        let gives_way = self.start_gives_way();
        // (Given back whatever comes of it: the Jam asks again.)
        let jam = self.line.jam.take_if(|jam| jam.offered && jam.permit == permit).is_some();
        let policy = self.line.policy.as_ref()?;
        let conn = self.line.connection.as_mut()?;
        if let Some(host) = &mut conn.host {
            if host.write_blocked(at_ms) {
                return None;
            }
            if host.pending.is_some_and(|ticket| ticket.permit == permit) {
                let ticket = host.pending.take()?;
                let ConnState::Ready { heard, sent, .. } = &mut conn.state else { return None };
                if !allowed_at_write || at_ms >= ticket.expires || at_ms >= heard.saturating_add(line::SILENCE_MS) {
                    return None;
                }
                let mut report = policy.report?;
                let owed_since = host.owed_since?;
                report.leaving = policy.leaving(at_ms);
                let taken_back = report.act.is_some() && report.act == host.taken_back.get();
                // The permit was asked for whatever is true when it is used. The player may have
                // sounded since, and the line may have read the word that stops it (L28).
                let withheld = gives_way && !taken_back && !report.leaving;
                if taken_back || withheld {
                    (report.sounding, report.holding) = (false, false);
                }
                let eligible_until = policy.until?;
                let limit = if report.leaving && eligible_until != u64::MAX {
                    eligible_until
                } else {
                    host.report_due()?
                };
                let write_by_ms = sampled_at.saturating_add(REPORT_WRITE_MS).min(eligible_until).min(limit);
                let close_by_ms = report.leaving.then_some(write_by_ms);
                let body = ClientFrame::Sound(report.sound(ticket.seq, age_at)).encode().ok()?;
                let text = std::str::from_utf8(body.bytes()).ok()?;
                host.owed_since = None;
                host.withheld = withheld;
                let hold_from = host.hold_from.take();
                self.line.next_report_at = at_ms.saturating_add(REPORT_SPACING_MS);
                let claim = report.act.filter(|_| report.sounding || report.holding);
                host.unseen.push_back(UnseenReport { ticket, owed_since, claim, hold_from, written: false });
                host.closing = close_by_ms.map(|deadline| (permit, deadline));
                *sent = at_ms;
                return Some(LineSend::Report {
                    body: Hidden(Zeroizing::new(text.to_owned())),
                    write: LineReportWrite { permit, seq: ticket.seq, report, write_by_ms, close_by_ms },
                });
            }
        }
        match &mut conn.state {
            ConnState::Opening { deadline, permit: allowed, .. } => {
                // Checked again as it is written (the review's M4): a call that failed while the
                // connection was being made owes a check, and the upgrade with the session does
                // not go; the opening then fails and comes back, the hello first.
                if !allowed_at_write || *allowed != Some(permit) || at_ms >= *deadline
                    || !confirmed || current != Some(conn.epoch)
                {
                    return None;
                }
                let deadline_ms = *deadline;
                *allowed = None;
                let saved = self.live.as_ref()?.saved.as_ref()?;
                let origin = NexusOrigin::typed(&saved.nexus).ok()?;
                let https = origin.call(line::LIVE).ok()?.wire();
                let one_host = conn.host.is_some();
                conn.jams = one_host && offers_jams;
                let mut headers = line::head_headers(&self.head()?).to_vec();
                if one_host {
                    headers.push((line::HOST_HEADER, line::HOST_VALUE.to_owned()));
                }
                if one_host && offers_jams {
                    headers.push((JAM_HEADER, JAM_VALUE.to_owned()));
                }
                Some(LineSend::Upgrade(LineOpening {
                    method: line::METHOD,
                    url: format!("wss://{}", https.strip_prefix("https://")?),
                    authorization: Hidden(saved.session.as_ref()?.authorization()),
                    headers,
                    deadline_ms,
                }))
            }
            ConnState::Ready { heard, sent, .. } if jam => {
                if !allowed_at_write || at_ms >= heard.saturating_add(line::SILENCE_MS) {
                    return None;
                }
                *sent = at_ms;
                self.line.note_ordinary_write(at_ms);
                Some(LineSend::Jam)
            }
            ConnState::Ready { places, heard, sent, .. } => {
                let index = self.line.frames.iter().position(|frame| frame.offered && frame.permit == permit)?;
                let frame = self.line.frames.remove(index);
                if !allowed_at_write || at_ms >= frame.expires || at_ms >= heard.saturating_add(line::SILENCE_MS)
                    || frame.target_missing(places)
                    || (matches!(frame.kind, FrameKind::Peer(..)) && conn.host.as_ref().is_some_and(|host| host.latest_grant() == 0))
                {
                    self.line.deliveries.extend(frame.undelivered());
                    return None;
                }
                *sent = at_ms;
                self.line.note_ordinary_write(at_ms);
                Some(if frame.ask_deadline {
                    LineSend::Ask { body: frame.body, write_by_ms: frame.expires }
                } else {
                    LineSend::Text(frame.body)
                })
            }
        }
    }

    fn steering_allowed(&self, line: LineId, at_ms: u64) -> bool {
        self.line_online() && self.line_supported()
            && self.line.policy.as_ref().is_some_and(|policy| {
                policy.steering && policy.eligible(at_ms) && line.account_generation == policy.scope.generation
            })
    }

    /// Read the latest claim under the account driver lock, including grants
    /// after the word being checked. A replaced socket has no claims.
    pub fn line_latest_claim(&self, line: LineId, act: line::Act) -> Option<u64> {
        self.line_claim_for_stop(line, act, ClaimHold::Bounded)
    }

    /// Read against the word being applied by the player, which can lag the line's newest word.
    pub fn line_claim_for_stop(&self, line: LineId, act: line::Act, hold: ClaimHold) -> Option<u64> {
        let host = self.line.connection.as_ref().filter(|conn| conn.id == line)?.host.as_ref()?;
        let protects_unwritten = match hold {
            ClaimHold::Bounded => self.owed_hold(host).is_some(),
            ClaimHold::UntilWritten => host.status == LineJudging::Judging,
            ClaimHold::GiveWay => return self.line.rival_retirements.give_way(act),
            ClaimHold::TakeBack => return self.take_back(host, act),
        };
        if protects_unwritten {
            if host.report_unwritten() && self.owed_claims(act) && host.taken_back.get() != Some(act) {
                return Some(host.seq.saturating_add(1));
            }
            if let Some(report) = host.unfinished().rev().find(|report| report.claim == Some(act)) {
                return Some(report.ticket.seq);
            }
        }
        host.latest_claim(act)
    }

    /// [`ClaimHold::TakeBack`]. The claim is noted as taken back in the same call that finds it
    /// unwritten: the writer asks for its text under the same lock, so it can't send the claim
    /// between this answer and the player's next report.
    fn take_back(&self, host: &HostSocket, act: line::Act) -> Option<u64> {
        let waiting = (host.report_unwritten() || host.withheld) && self.owed_claims(act);
        match host.claim_out(act) {
            Some(_) if waiting => Some(host.seq.saturating_add(1)),
            // Asked again before the next report, it is the same answer: a stop the player
            // declined is tried again later.
            None if waiting || host.taken_back.get() == Some(act) => {
                host.taken_back.set(Some(act));
                Some(0)
            }
            out => out,
        }
    }

    /// The report the line holds claims a start that gives way, none of whose claims is out, and
    /// the newest word is one that stops it (the rule's `due`, asked of the line's newest word:
    /// the player comes to that word later).
    fn start_gives_way(&self) -> bool {
        let claimed = || {
            let conn = self.line.connection.as_ref()?;
            let host = conn.host.as_ref()?;
            let report = self.line.policy.as_ref()?.report?;
            let way = report.gives_way.filter(|way| way.line == conn.id)?;
            let (_, seen) = host.elsewhere.filter(|(n, _)| *n > way.under)?;
            let unclaimed = host.claim_out(report.held_claim()?).is_none();
            Some(unclaimed && way.before.and_then(|act| self.line_claim_for_stop(conn.id, act, ClaimHold::UntilWritten))
                .is_none_or(|claim| seen >= claim))
        };
        claimed().unwrap_or(false)
    }

    /// After a word: a claim withheld for the word before it, which this one does not stop, is
    /// owed again. (The player goes on, and somebody must be told.)
    fn claim_again(&mut self) {
        let withheld = self.line.connection.as_ref().and_then(|conn| conn.host.as_ref()).is_some_and(|host| host.withheld);
        if !withheld || self.start_gives_way() {
            return;
        }
        let at = self.line.at_ms;
        let claim = self.line.policy.as_ref().and_then(|policy| policy.report).and_then(|report| report.held_claim());
        if let Some(host) = self.line.host_mut() {
            host.withheld = false;
            host.owe(at);
            host.note_claim(at, claim);
        }
    }

    /// The report the line holds claims `act` (sounding or holding).
    fn owed_claims(&self, act: line::Act) -> bool {
        self.line.policy.as_ref().and_then(|policy| policy.report)
            .is_some_and(|report| report.held_claim() == Some(act))
    }

    /// While the line holds a claim it has not written, less than `OWED_HOLD_MS` since the first
    /// claim of the unwritten stretch became owed: when that hold ends (C32, C34).
    fn owed_hold(&self, host: &HostSocket) -> Option<u64> {
        let from = host.hold_from.into_iter().chain(host.unfinished().filter_map(|report| report.hold_from)).min()?;
        let until = from.saturating_add(crate::link::host::OWED_HOLD_MS);
        (host.status == LineJudging::Judging && self.line.at_ms < until).then_some(until)
    }

    /// True only while this exact epoch can still deliver to the steering layer.
    pub fn line_is_live(&self, line: LineId, at_ms: u64) -> bool {
        let at_ms = self.line.at_ms.max(at_ms);
        self.steering_allowed(line, at_ms)
            && self.line.connection.as_ref().is_some_and(|conn| conn.id == line
                && matches!(conn.state, ConnState::Ready { heard, .. } if at_ms < heard.saturating_add(line::SILENCE_MS))
                && conn.host.as_ref().is_none_or(|host| !host.write_blocked(at_ms)))
    }

    /// This session's current Ready place for a saved queue's sound evidence.
    pub fn line_place(&self, scope: AppScope, at_ms: u64) -> Option<PlaceId> {
        if self.app_session()?.scope != scope {
            return None;
        }
        let conn = self.line.connection.as_ref()?;
        match conn.state {
            ConnState::Ready { place, .. } if self.line_is_live(conn.id, at_ms) => Some(place),
            _ => None,
        }
    }

    /// Recheck the exact peer against the current roster at the player turn.
    /// A queued Places effect may not have reached the player yet.
    pub fn line_has_peer(&self, line: LineId, place: PlaceId, device: DeviceId, at_ms: u64) -> bool {
        self.line_is_live(line, at_ms) && self.peer_mode_ready()
            && self.line.connection.as_ref().is_some_and(|conn| {
                matches!(&conn.state, ConnState::Ready { place: own, places, .. }
                    if *own != place && places.find(place).is_some_and(|peer| peer.device == device))
            })
    }

    pub fn line_happened(&mut self, mut event: LineEvent, at_ms: u64, given: &Given) -> LineUpdate {
        if let LineEvent::Host(HostLineEvent::Configure { report, .. } | HostLineEvent::Report { report, .. }) = &mut event {
            report.started_at_ms = report.started_at_ms.filter(|started| *started <= at_ms);
        }
        let mut update = LineUpdate::default();
        self.fence_line();
        let current = match &event {
            LineEvent::Host(HostLineEvent::Configure { scope, .. }) => self.same_line_scope(*scope),
            // A report from the same session counts whatever its life: the life is not part of
            // who the device is for linking, and a report is handed once (C31 round 2, B).
            LineEvent::Host(HostLineEvent::Report { scope, .. }) =>
                self.app_session().is_some_and(|session| session.scope.same_session(*scope)),
            LineEvent::Host(HostLineEvent::NotWritten { permit } | HostLineEvent::Written { permit }) => self.line.accepts(permit.line),
            LineEvent::Host(HostLineEvent::Jam { line }) => self.line.accepts(*line),
            LineEvent::Configure { scope, .. } | LineEvent::Tick { scope } | LineEvent::Reconnect { scope }
            | LineEvent::CheckHello { scope } | LineEvent::SharingWaiting { scope, .. } | LineEvent::Refresh { scope }
            | LineEvent::Fetched { scope, .. } => self.same_line_scope(*scope),
            LineEvent::Upgraded { line } | LineEvent::IdentifiedUpgrade { line, .. } | LineEvent::Rejected { line, .. } | LineEvent::Closed { line }
            | LineEvent::Text { line, .. } | LineEvent::Malformed { line } | LineEvent::Peer { line, .. } => self.line.accepts(*line),
        };
        if current {
            self.advance_line_clock(at_ms);
            self.note_line_wall(given.now_ms);
            // Check the old grace and connection deadlines before accepting a callback.
            // Configure can renew eligibility afterwards but cannot revive the old socket.
            self.check_line_deadlines(given);
            self.invalidate_lost_line();
            self.expire_authority(given, &mut update.things);
            match event {
                LineEvent::Configure { scope, steering, sharing, eligible_until_ms, cursors } => {
                    self.line.configure(Policy { scope, steering, sharing, until: eligible_until_ms, report: None }, cursors);
                }
                LineEvent::Host(HostLineEvent::Configure { scope, sharing, eligible_until_ms, cursors, report }) => {
                    self.line.configure(Policy { scope, steering: true, sharing, until: eligible_until_ms, report: Some(report.normalized()) }, cursors);
                }
                LineEvent::Host(HostLineEvent::Report { report, .. }) => self.line.update_report(report.normalized()),
                LineEvent::Host(HostLineEvent::Jam { line }) => {
                    if self.line_is_live(line, at_ms) && self.peer_mode_ready() && self.line.jam.is_none()
                        && self.line.connection.as_ref().is_some_and(|conn| conn.jams)
                        && let Some(serial) = self.line.serial()
                    {
                        self.line.jam = Some(JamTurn { permit: LinePermit { line, serial }, since: self.line.at_ms, offered: false });
                    }
                }
                LineEvent::Host(HostLineEvent::NotWritten { permit }) => {
                    if let Some(host) = self.line.host_mut() {
                        host.not_written(permit);
                    }
                }
                LineEvent::Host(HostLineEvent::Written { permit }) => {
                    if let Some(host) = self.line.host_mut() {
                        host.written(permit);
                        if host.closing.is_some_and(|(p, _)| p == permit) {
                            self.line.finish_leave();
                        }
                    }
                }
                LineEvent::Reconnect { .. } => {
                    if self.line.connection.is_none() {
                        self.line.attempt = true;
                    }
                    // And the session's re-check, if it is owed, at once (C29).
                    let now = self.line.at_ms;
                    self.recheck_now(now);
                }
                LineEvent::Tick { .. } => {}
                LineEvent::CheckHello { scope } => self.check_line_hello(scope, &mut update.things),
                LineEvent::SharingWaiting { waiting, .. } => self.line.sharing_waiting = waiting,
                LineEvent::Refresh { .. } => self.line.fetch_all(),
                LineEvent::Fetched { fetch, page, .. } => {
                    for kind in Kind::ALL {
                        let read = self.line.read(kind);
                        if read.flight.is_some_and(|(id, _)| id == fetch) {
                            read.finish(kind, page);
                            break;
                        }
                    }
                }
                LineEvent::Upgraded { line } if self.line.accepts(line) && self.line.opening_sent() => {
                    self.accept_upgrade(None, given, &mut update.things);
                }
                LineEvent::IdentifiedUpgrade { line, backend } if self.line.accepts(line) && self.line.opening_sent() => {
                    self.accept_upgrade(Some(backend), given, &mut update.things);
                }
                LineEvent::Rejected { line, status, body } if self.line.accepts(line) && self.line.opening_sent() => {
                    self.reject_line(status, body, given, &mut update.things);
                }
                LineEvent::Closed { line } if self.line.accepts(line) => self.line.lost(given, Lost::Failed, 0),
                LineEvent::Malformed { line } if self.line.accepts(line) => self.line.lost(given, Lost::Failed, 0),
                LineEvent::Text { line, body } if self.line.accepts(line) => self.line_text(body, given, &mut update),
                LineEvent::Peer { line, peer, until_ms } => {
                    if self.line_is_live(line, at_ms) && self.peer_mode_ready() {
                        self.stage_peer(peer, until_ms, &mut update.effects);
                    } else {
                        update.effects.push(not_delivered(line, peer.to, peer.nonce));
                    }
                }
                _ => {}
            }
            self.fence_line();
            self.drive_line(given, &mut update.effects, &mut update.things);
        } else if let LineEvent::Peer { line, peer, .. } = event {
            update.effects.push(not_delivered(line, peer.to, peer.nonce));
        }
        let now = self.line.at_ms;
        self.keep_rechecking(given, now, &mut update.things);
        self.ask_for_held(&mut update.things);
        self.flush_checks(&mut update.things);
        self.drain_line_effects(&mut update.effects);
        update.next_ms = self.next_line_ms();
        update
    }

    // The transport can reach its grant before the clock's next turn. Fence its
    // origin even then. The next account step also retires the expired connection.
    pub(super) fn expired_line_origin(&self) -> Option<String> {
        let conn = self.line.connection.as_ref()?;
        let at = self.line.at_ms;
        let expired = match conn.state {
            ConnState::Opening { deadline, .. } => at >= deadline,
            ConnState::Ready { heard, .. } => at >= heard.saturating_add(line::SILENCE_MS),
        };
        let origin = self.active_origin()?;
        (expired && conn.epoch == self.epoch(origin)).then(|| origin.to_owned())
    }

    fn check_line_deadlines(&mut self, given: &Given) {
        let at = self.line.at_ms;
        if self.line.policy.as_ref().is_some_and(|p| !p.eligible(at)) {
            self.line.cancel();
            self.line.suspend_reads();
        } else if self.line.host_mut().is_some_and(|host| host.closing.is_some_and(|(_, deadline)| at >= deadline)) {
            self.line.finish_leave();
        } else if self.line.connection.as_ref().is_some_and(|conn| match conn.state {
            ConnState::Opening { deadline, .. } => at >= deadline,
            ConnState::Ready { heard, .. } => at >= heard.saturating_add(line::SILENCE_MS),
        }) {
            self.line.lost(given, Lost::Failed, 0);
        } else if self.line.connection.as_ref().and_then(|conn| conn.host.as_ref())
            .is_some_and(|host| host.closing.is_none() && host.report_due().is_some_and(|due| at >= due))
        {
            self.line.lost(given, Lost::Watchdog, 0);
        }
        self.line.discard_frames(|frame| at >= frame.expires);
        if let Some(host) = self.line.host_mut() && host.pending.is_some_and(|p| at >= p.expires) {
            host.pending = None;
        }
    }

    fn active_identity(&self) -> Option<(String, BackendId)> {
        let saved = self.live.as_ref()?.saved.as_ref()?;
        Some((saved.nexus.clone(), BackendId::from_hex(&saved.backend_id)?))
    }

    fn accept_upgrade(&mut self, stamp: Option<BackendId>, given: &Given, things: &mut Vec<Do>) {
        let Some((origin, expected)) = self.active_identity() else { return };
        if self.foreign_reply(&origin, Some(expected), stamp, things) {
            self.line.cancel();
            return;
        }
        let epoch = self.epoch(&origin);
        if self.line.connection.as_ref().is_none_or(|conn| conn.epoch != epoch) {
            self.line.lost(given, Lost::Failed, 0);
            return;
        }
        self.heard_at(&origin);
        if let Some(Conn { state: ConnState::Opening { upgraded, .. }, backend, .. }) = &mut self.line.connection {
            *upgraded = true;
            *backend = stamp;
        }
    }

    pub(super) fn reach_changed(&mut self) {
        if self.line.policy.is_some() {
            self.line.cancel();
            self.line.suspend_reads();
            self.line.attempt = !self.line_network_down;
        }
    }

    fn invalidate_lost_line(&mut self) {
        if std::mem::take(&mut self.line.lost_since)
            && let Some(origin) = self.active_origin().map(str::to_owned)
        {
            self.invalidate(&origin);
        }
    }

    fn reject_line(&mut self, status: u16, body: AnswerBody, given: &Given, things: &mut Vec<Do>) {
        let Some((origin, expected)) = self.active_identity() else { return };
        if self.foreign_reply(&origin, Some(expected), body.1, things) {
            self.line.cancel();
            return;
        }
        let answer = outcome(account::read_reply::<SignedOut>(status, &body.0));
        if let Outcome::Refused(why @ (Why::SessionEnded | Why::DataPutBack), _) = answer {
            self.line.cancel();
            self.line.attempt = true;
            self.terminal_reply(&origin, expected, body.1, Ending::Session(why), things);
            return;
        }
        if self.line.connection.as_ref().is_none_or(|conn| conn.epoch != self.epoch(&origin)) {
            self.line.lost(given, Lost::Failed, 0);
            return;
        }
        if matches!(status, 408 | 429 | 500..=599) {
            // The server's own wait, when it says one (C28).
            let wait = match answer {
                Outcome::Refused(Why::Busy { seconds: Some(seconds) }, _) => seconds.saturating_mul(1_000),
                _ => 0,
            };
            self.line.lost(given, Lost::Failed, wait);
            return;
        }
        if matches!(answer, Outcome::Refused(Why::Incompatible { .. }, _)) {
            self.invalidate(&origin);
            self.line.cancel();
            self.apply_line_outcome(answer, given, things);
            return;
        }
        // Any other refusal is asked again (C27), on its own long back-off (C28); a 404 or 405
        // also asks whether the server still links devices, and a no there ends the series.
        let serial = self.line.last_refusal.map_or(1, |last| last.serial.wrapping_add(1));
        if let Some(scope) = self.line.policy.as_ref().map(|policy| policy.scope) {
            self.line.last_refusal = Some(LineRefusal { serial, status, from_server: matches!(answer, Outcome::Refused(..)), scope });
        }
        self.line.lost(given, Lost::Refused, 0);
        if matches!(status, 404 | 405) && let Some(scope) = self.line.policy.as_ref().map(|policy| policy.scope) {
            self.check_line_hello(scope, things);
        }
    }

    fn apply_line_outcome(&mut self, answer: Outcome<SignedOut>, given: &Given, things: &mut Vec<Do>) {
        self.common(answer, AnswerContext { current: true, stamp: None }, given, things);
        self.show(given, things);
    }

    fn line_text(&mut self, body: AnswerBody, given: &Given, update: &mut LineUpdate) {
        let jams = self.line.connection.as_ref().is_some_and(|conn| conn.jams && matches!(conn.state, ConnState::Ready { .. }));
        let frame = match ServerFrame::read(&body.0) {
            Ok(frame) => frame,
            // A Jam's message that cannot be read is nothing to the line, which heard it.
            Err(_) if jams && line::Envelope::meant(&body.0) => ServerFrame::Heartbeat {},
            Err(_) => {
                self.line.lost(given, Lost::Failed, 0);
                return;
            }
        };
        // The claim the line holds, for its hold's anchor at the first word (C32).
        let claim = self.line.policy.as_ref().and_then(|policy| policy.report).and_then(|report| report.held_claim());
        if let ServerFrame::End(ending) = frame
            && let Some(conn) = self.line.connection.as_ref()
            && matches!(conn.state, ConnState::Opening { upgraded: true, .. } | ConnState::Ready { .. })
        {
            let (sent, stamp) = (conn.epoch, conn.backend);
            self.line.cancel();
            self.line.attempt = true;
            if let Some((origin, backend)) = self.active_identity()
                && self.epoch(&origin) == sent
            {
                let why = match ending {
                    line::End::SessionEnded => Why::SessionEnded,
                    line::End::DataPutBack => Why::DataPutBack,
                };
                self.terminal_reply(&origin, backend, stamp, Ending::Session(why), &mut update.things);
            }
            self.show(given, &mut update.things);
            return;
        }
        if let Some((origin, _)) = self.active_identity()
            && self.line.connection.as_ref().is_some_and(|conn| conn.epoch == self.epoch(&origin))
        {
            self.heard_at(&origin);
        }
        let Some(conn) = self.line.connection.as_mut() else { return };
        let id = conn.id;
        let at = self.line.at_ms;
        if let ConnState::Opening { upgraded, .. } = conn.state {
            if !upgraded {
                return;
            }
            let ServerFrame::Ready(ready) = frame else {
                self.line.lost(given, Lost::Failed, 0);
                return;
            };
            let device = self.live.as_ref().and_then(|live| live.saved.as_ref()).and_then(|saved| DeviceId::new(saved.device));
            let Some(device) = device.filter(|device| ready.places.find(ready.place).is_some_and(|own| own.device == *device)) else {
                self.line.lost(given, Lost::Failed, 0);
                return;
            };
            conn.state = ConnState::Ready { place: ready.place, device, places: ready.places.clone(), ready_since: at, heard: at, sent: at };
            self.line.reopen_at = None;
            if self.line.policy.as_ref().is_some_and(|p| p.sharing) {
                for kind in Kind::ALL {
                    self.line.read(kind).notice(kind, ready.revisions.get(kind));
                }
            }
            // Whatever the line missed while it was away may have been an answer.
            self.held_may_have_changed();
            update.effects.push(LineEffect::Ready { line: id, ready });
            if let Some(host) = self.line.host_mut() {
                host.first_by = Some(at.saturating_add(JUDGE_WITHIN_MS));
                update.effects.push(LineEffect::Host(HostLineEffect::Judging { line: id, status: LineJudging::Waiting }));
            }
            return;
        }
        let peer_ready = conn.host.as_ref().is_none_or(|host| host.status == LineJudging::Judging && host.closing.is_none());
        let ConnState::Ready { place, device, places, heard, .. } = &mut conn.state else { return };
        *heard = at;
        match frame {
            ServerFrame::Ready(_) => self.line.lost(given, Lost::Failed, 0),
            ServerFrame::Host(word) => {
                let Some(host) = &mut conn.host else {
                    self.line.lost(given, Lost::Failed, 0);
                    return;
                };
                if word.seen > host.latest_grant() {
                    self.line.lost(given, Lost::Failed, 0);
                    return;
                }
                host.check_first_word(id, at, &mut update.effects);
                if host.status != LineJudging::Judging {
                    host.status = LineJudging::Judging;
                    host.first_by = None;
                    host.owe(at);
                    host.note_claim(at, claim);
                    update.effects.push(LineEffect::Host(HostLineEffect::Judging { line: id, status: LineJudging::Judging }));
                    if jams {
                        update.effects.push(LineEffect::Host(HostLineEffect::Jams { line: id }));
                    }
                }
                host.acknowledge(word.seen);
                let covered = claim.is_some_and(|act| host.covers_claim(act, word.seen));
                let elsewhere = word.device.is_some_and(|host| host != *device);
                host.elsewhere = (elsewhere && !word.away).then_some((word.n, word.seen));
                self.line.rival_retirements.word(elsewhere, covered);
                update.effects.push(LineEffect::Host(HostLineEffect::Word { line: id, word }));
                self.claim_again();
            }
            ServerFrame::Places(new) => {
                if new.places.find(*place).is_none_or(|own| own.device != *device) {
                    self.line.lost(given, Lost::Failed, 0);
                    return;
                }
                *places = new.places.clone();
                // A departed target cannot become a viable queued send later.
                let places = &new.places;
                self.line.discard_frames(|frame| frame.target_missing(places));
                update.effects.push(LineEffect::Places { line: id, places: new.places });
            }
            ServerFrame::Notice(notice) => {
                if notice.kind == Kind::Recent { self.held_may_have_changed(); }
                if self.line.policy.as_ref().is_some_and(|p| p.sharing) {
                    self.line.read(notice.kind).notice(notice.kind, notice.revision);
                }
            }
            ServerFrame::FetchAll {} => {
                if self.line.policy.as_ref().is_some_and(|p| p.sharing) {
                    self.line.fetch_all();
                }
            }
            ServerFrame::Peer(peer) => {
                if peer_ready && peer.from != *place && places.find(peer.from).is_some_and(|p| p.device == peer.device) {
                    update.effects.push(LineEffect::Dispatch { line: id, peer });
                }
            }
            ServerFrame::Reply(reply) if peer_ready => update.effects.push(LineEffect::Delivery { line: id, reply }),
            ServerFrame::Reply(_) => {}
            ServerFrame::End(_) | ServerFrame::Heartbeat {} => {}
            // A line that was not opened for Jams is sent none of them.
            ServerFrame::Jam(_) if !jams => self.line.lost(given, Lost::Failed, 0),
            ServerFrame::Jam(envelope) => if let Ok(said) = ToHost::read(envelope.bytes()) {
                update.effects.push(LineEffect::Host(HostLineEffect::Jam { line: id, said: Box::new(said) }));
            },
        }
    }

    fn peer_mode_ready(&self) -> bool {
        self.line.connection.as_ref().and_then(|conn| conn.host.as_ref())
            .is_none_or(|host| host.status == LineJudging::Judging && host.closing.is_none())
    }

    fn stage_peer(&mut self, peer: ToPeer, until_ms: Option<u64>, effects: &mut Vec<LineEffect>) {
        let Some(Conn { id, state: ConnState::Ready { place, places, .. }, .. }) = &self.line.connection else { return };
        let (id, to, nonce) = (*id, peer.to, peer.nonce);
        let kind = match peer.kind {
            PeerKind::Ask => PeerSend::Ask,
            PeerKind::Answer => PeerSend::Reply,
            PeerKind::State if LikeHint::read(&peer.payload).is_some() => PeerSend::Like,
            PeerKind::State if PlaylistHint::read(&peer.payload).is_some() => PeerSend::Playlist,
            PeerKind::State => PeerSend::State {
                sound: LiveState::read(&peer.payload).is_some_and(|state| state.is_sound_notice()),
            },
        };
        let delivery = if to == *place || places.find(to).is_none() {
            line::Delivery::NotThere
        } else if self.stage_frame(ClientFrame::Peer(peer), FrameKind::Peer(to, nonce, kind), until_ms) {
            if !self.line.ordinary_waited {
                self.line.offer_ordinary(effects);
            }
            return;
        } else if matches!(kind, PeerSend::Like | PeerSend::Playlist) {
            return;
        } else {
            line::Delivery::NotDelivered
        };
        effects.push(LineEffect::Delivery { line: id, reply: line::Reply { to, nonce, delivery } });
    }

    fn stage_frame(&mut self, mut frame: ClientFrame, kind: FrameKind, until_ms: Option<u64>) -> bool {
        let expires = self.line.at_ms.saturating_add(line::SEND_WITHIN_MS).min(until_ms.unwrap_or(u64::MAX));
        if expires <= self.line.at_ms {
            return false;
        }
        let Some(conn) = &self.line.connection else { return false };
        let id = conn.id;
        let old_hint = if let FrameKind::Peer(to, _, hint @ (PeerSend::Like | PeerSend::Playlist)) = kind {
            self.line.frames.iter().position(|queued|
                !queued.offered && matches!(queued.kind, FrameKind::Peer(place, _, prior) if place == to && prior == hint))
        } else {
            None
        };
        if let Some(old) = old_hint && let ClientFrame::Peer(mut next) = frame {
            if let Ok(ClientFrame::Peer(prior)) = ClientFrame::read(self.line.frames[old].body.expose().as_bytes()) {
                let merged = match kind {
                    FrameKind::Peer(_, _, PeerSend::Like) => LikeHint::read(&prior.payload)
                        .zip(LikeHint::read(&next.payload))
                        .and_then(|(a, b)| a.merge(b).payload()),
                    FrameKind::Peer(_, _, PeerSend::Playlist) => PlaylistHint::read(&prior.payload)
                        .zip(PlaylistHint::read(&next.payload))
                        .and_then(|(a, b)| a.merge(b).payload()),
                    _ => None,
                };
                if let Some(merged) = merged {
                    next.payload = merged;
                }
            }
            frame = ClientFrame::Peer(next);
        }
        let Ok(body) = frame.encode() else { return false };
        if let FrameKind::Peer(to, _, state @ PeerSend::State { .. }) = kind
            && let Some(old) = self.line.frames.iter().position(|frame|
                !frame.offered && matches!(frame.kind, FrameKind::Peer(place, _, prior) if place == to && prior == state))
        {
            self.line.frames.remove(old);
        }
        if kind.is_reply() {
            if self.line.frames.iter().filter(|frame| frame.kind.is_reply()).count() >= WAITING_REPLIES {
                return false;
            }
        } else if matches!(kind, FrameKind::Peer(..)) {
            let other = self.line.frames.iter().filter(|frame| !frame.kind.is_reply());
            let staged_bytes: usize = other.clone().map(|frame| frame.body.expose().len()).sum();
            let host_slot = usize::from(conn.host.is_some());
            let max_count = line::MAX_WAITING_MESSAGES - 1 - host_slot;
            let max_bytes = line::MAX_WAITING_BYTES - line::HEARTBEAT_TEXT_BYTES - host_slot * REPORT_TEXT_BYTES;
            let (cap_count, cap_bytes) = if kind.is_hint() {
                (max_count / 2, max_bytes / 2)
            } else {
                (max_count, max_bytes)
            };
            let old_len = old_hint.map_or(0, |i| self.line.frames[i].body.expose().len());
            if other.count().saturating_sub(usize::from(old_hint.is_some())) >= cap_count
                || staged_bytes.saturating_sub(old_len) + body.bytes().len() > cap_bytes
            {
                return false;
            }
        }
        if let Some(old) = old_hint {
            self.line.frames.remove(old);
        }
        let Ok(text) = std::str::from_utf8(body.bytes()) else { return false };
        let Some(serial) = self.line.serial() else { return false };
        let permit = LinePermit { line: id, serial };
        self.line.frames.push(PendingFrame {
            permit, kind, offered: false,
            expires, ask_deadline: until_ms.is_some() && matches!(kind, FrameKind::Peer(_, _, PeerSend::Ask)),
            body: Hidden(Zeroizing::new(text.to_owned())),
        });
        true
    }

    fn drive_line(&mut self, given: &Given, effects: &mut Vec<LineEffect>, things: &mut Vec<Do>) {
        self.invalidate_lost_line();
        let Some(policy) = &self.line.policy else { return };
        let at = self.line.at_ms;
        let scope = policy.scope;
        let eligible = policy.eligible(at);
        let capable = self.line_supported();
        let online = self.line_online();
        let steering = policy.steering;
        let sharing = policy.sharing;
        let steer_mode = policy.report.is_none();
        if !steering || !eligible || !capable || !online {
            // An explicit opening while waiting on the initial hello is kept
            // pending. There is no transport ticket until the hello is verified.
            let awaiting_hello = self.app_session().is_some_and(|s| !s.offline && !s.verified)
                && self.live.as_ref().is_some_and(|live| !live.stranger && live.too_old.is_none())
                && eligible && steering && !self.line_network_down;
            let attempt = awaiting_hello && self.line.attempt;
            self.line.cancel();
            self.line.attempt = attempt;
        } else if self.line.connection.is_none() && !self.line.terminal_closed
            && (self.line.attempt || self.line.reopen_at.is_some_and(|due| at >= due))
        {
            if self.active_confirmed() {
                self.issue_open(scope, effects);
            } else if let Some(origin) = self.active_origin().map(str::to_owned) {
                self.shorten_reopen_check(&origin);
                self.ask_check(&origin, things);
            }
        }
        self.drive_host(given, effects);
        if let Some(Conn { state: ConnState::Ready { sent, .. }, host, .. }) = &self.line.connection
            && host.as_ref().is_none_or(|host| host.closing.is_none())
            && at >= sent.saturating_add(line::HEARTBEAT_MS)
            && !self.line.frames.iter().any(|frame| matches!(frame.kind, FrameKind::Heartbeat))
        {
            self.stage_frame(ClientFrame::Heartbeat {}, FrameKind::Heartbeat, None);
        }
        self.line.offer_jam(true, effects);
        self.line.offer_ordinary(effects);
        self.line.offer_jam(false, effects);

        if eligible && capable && online && sharing {
            if self.line.reconcile_at.is_none_or(|due| at >= due) {
                self.line.fetch_all();
                self.line.reconcile_at = Some(at.saturating_add(line::RECONCILE_MS));
                if !self.active_confirmed()
                    && let Some(origin) = self.active_origin().map(str::to_owned)
                    && self.line.reopen_at.is_none_or(|reopen| reopen <= at)
                {
                    self.ask_check(&origin, things);
                }
            }
            if self.active_confirmed() {
                self.issue_fetches(scope, effects);
            }
        } else {
            self.line.suspend_reads();
        }
        if !eligible || !online || !capable {
            self.line.sharing_hello_due = None;
        } else if self.line.sharing_hello_due.is_some_and(|due| at >= due) {
            self.check_line_hello(scope, things);
        }
        // An idle PC with steering enabled also needs to discover that its
        // server has restored linking. Both reasons use the same hello clock.
        let pc_steering = steering && self.live.as_ref().is_some_and(|live| live.app.kind == DeviceKind::Pc);
        if eligible && online && !capable && (self.line.sharing_waiting || pc_steering) {
            if self.line.sharing_check_at.is_some_and(|due| at >= due) {
                self.check_line_hello(scope, things);
                self.line.sharing_check_at = None;
            }
            self.line.sharing_check_at.get_or_insert(at.saturating_add(line::RECONCILE_MS));
        } else {
            self.line.sharing_check_at = None;
        }
        let status = if !steering {
            LineStatus::Disabled
        } else if !eligible {
            LineStatus::Away
        } else if self.app_session().is_some_and(|s| s.offline) {
            LineStatus::Offline
        } else if self.line.terminal_closed {
            LineStatus::Away
        } else if online && !capable {
            LineStatus::Unsupported
        } else {
            match self.line.connection.as_ref().map(|conn| &conn.state) {
                Some(ConnState::Opening { .. }) => LineStatus::Opening,
                Some(ConnState::Ready { .. }) => LineStatus::Ready,
                // This opening is already requested but still needs its confirmation.
                None if online && self.line.attempt && steer_mode => LineStatus::Opening,
                // A refusal that will not change by itself is "unavailable" (C28; the same words).
                None if self.line.reopen_at.is_some() && !self.line.refused => LineStatus::Reopening,
                None => LineStatus::Unavailable,
            }
        };
        // A loss is held only while the line is reopening or opening again after it; Offline,
        // away, a refusal or no linking are said for what they are.
        match status {
            LineStatus::Reopening | LineStatus::Opening if self.line.shown == Some(LineStatus::Ready) => self.line.lost_at = Some(at),
            LineStatus::Reopening | LineStatus::Opening => {}
            _ => self.line.lost_at = None,
        }
        // Told again when Connect's hold of a young loss ends, so that an app asks
        // `connect_shows` then (W28).
        let held = self.connect_held();
        if self.line.shown != Some(status) || self.line.held_told != Some(held) {
            self.line.shown = Some(status);
            self.line.held_told = Some(held);
            effects.push(LineEffect::Show { status, words: words::line(status) });
        }
    }

    /// A loss of the line younger than `CONNECT_HOLD_MS` (W28).
    fn connect_held(&self) -> bool {
        self.line.lost_at.is_some_and(|lost| self.line.at_ms < lost.saturating_add(CONNECT_HOLD_MS))
    }

    /// The session ended (signed out, or out by the server): its line's refusal goes with it.
    pub(super) fn forget_line_refusal(&mut self) {
        self.line.last_refusal = None;
    }

    /// C37 R5: the line's last refusal that will not change by itself, for the app's record:
    /// only one made under the session signed in now (another account's is never given).
    pub fn line_refusal(&self) -> Option<LineRefusal> {
        let now = self.app_session()?.scope;
        self.line.last_refusal.filter(|refusal| refusal.scope.same_session(now))
    }

    /// What an app's Connect shows (W28): core's answer from the session and the line, the
    /// same on the PC and the phone. `offline_here`: Offline mode as the app has it this
    /// moment (core is told of it too, a step later).
    pub fn connect_shows(&self, offline_here: bool) -> ConnectShows {
        let Some(live) = self.live.as_ref().filter(|live| live.signed_in()) else { return ConnectShows::Hidden };
        let Some(session) = self.app_session() else { return ConnectShows::Hidden };
        // A different server answers at the address: the person is signed out of it.
        if live.stranger {
            return ConnectShows::Hidden;
        }
        if offline_here || session.offline {
            return ConnectShows::Reason(ConnectReason::Offline);
        }
        if live.too_old.is_some() {
            return ConnectShows::Reason(ConnectReason::TooOld);
        }
        if !session.verified {
            return ConnectShows::Reason(if self.session_checking() { ConnectReason::Connecting } else { ConnectReason::CantReach });
        }
        if !self.line_supported() {
            return ConnectShows::Reason(ConnectReason::NoLinking);
        }
        // A refusal that will not change by itself (C28's long back-off): an answer, not a loss,
        // so not held; said until the line opens again (C37 R5).
        if self.line.refused && !matches!(self.line.shown, Some(LineStatus::Ready)) {
            return ConnectShows::Reason(ConnectReason::Refused);
        }
        // An explicit loss of the network cancels the line and its retry. There is no
        // Reopening status or young-loss timer to account for this outage.
        if self.line_network_down && self.line.policy.as_ref().is_some_and(|policy| policy.steering && policy.report.is_none()) {
            return ConnectShows::Reason(ConnectReason::CantReach);
        }
        // A young loss (a local stall, a proxy dropping an idle line) keeps today's panel.
        if self.connect_held() {
            return ConnectShows::Linking;
        }
        match self.line.shown {
            // The first open, or reopening after a loss: not a refusal's retry, which keeps
            // today's panel as the refusal does.
            Some(LineStatus::Opening) if !self.line.refused => ConnectShows::Reason(ConnectReason::Connecting),
            Some(LineStatus::Reopening) => ConnectShows::Reason(ConnectReason::CantReach),
            _ => ConnectShows::Linking,
        }
    }



    fn drive_host(&mut self, given: &Given, effects: &mut Vec<LineEffect>) {
        let at = self.line.at_ms;
        let leaving = self.line.policy.as_ref().is_some_and(|p| p.leaving(at));
        let Some(Conn { id, host: Some(host), .. }) = &mut self.line.connection else { return };
        host.check_first_word(*id, at, effects);
        if leaving {
            host.owe(at);
        }
        if !host.can_stage_report() || at < self.line.next_report_at {
            return;
        }
        let line = *id;
        let Some((seq, serial)) = host.seq.checked_add(1).zip(self.line.serial.checked_add(1)) else {
            self.line.lost(given, Lost::Failed, 0);
            return;
        };
        let permit = LinePermit { line, serial };
        self.line.serial = serial;
        host.seq = seq;
        host.pending = Some(ReportTicket { permit, seq, expires: at.saturating_add(REPORT_PERMIT_MS) });
        effects.push(LineEffect::Send { permit });
    }

    fn issue_open(&mut self, scope: AppScope, effects: &mut Vec<LineEffect>) {
        self.line.attempt = false;
        self.line.reopen_at = None;
        let Some(generation) = self.line.generation.checked_add(1) else { return };
        let Some(serial) = self.line.serial() else { return };
        self.line.generation = generation;
        let id = LineId { account_generation: scope.generation, line_generation: generation };
        let permit = LinePermit { line: id, serial };
        let deadline = self.line.at_ms.saturating_add(line::OPEN_WITHIN_MS);
        let host = self.line.policy.as_ref().and_then(|policy| policy.report).map(|_| HostSocket::new());
        let epoch = self.active_origin().map_or(0, |origin| self.epoch(origin));
        self.line.connection = Some(Conn { id, epoch, backend: None, state: ConnState::Opening { deadline, permit: Some(permit), upgraded: false }, host, jams: false });
        effects.push(LineEffect::Open { permit, deadline_ms: deadline });
    }

    /// C37: the check asked in place of an opening failed: it counts as the opening's
    /// failure, on the line's own back-off.
    pub(super) fn line_check_failed(&mut self, given: &Given) {
        if self.open_awaits_confirmation() {
            self.line.lost(given, Lost::Failed, 0);
        }
    }

    pub(super) fn fast_reopen_check(&self, origin: &str) -> bool {
        self.active_origin() == Some(origin) && self.open_awaits_confirmation()
            && self.line.reopen_at.is_some() && !self.line.fast_check_retried
    }

    pub(super) fn retry_fast_reopen_check(&mut self, origin: &str, out: &mut Vec<Do>) -> bool {
        if !self.fast_reopen_check(origin) {
            return false;
        }
        // A slow, healthy backend gets the normal timeout on the second try.
        self.line.fast_check_retried = true;
        self.ask_check(origin, out);
        true
    }

    fn shorten_reopen_check(&mut self, origin: &str) {
        if !self.fast_reopen_check(origin) {
            return;
        }
        let Some((id, until)) = self.origin_state(origin).and_then(|state| state.hello) else { return };
        let short = until.min(self.line.at_ms.saturating_add(confirmation::REOPEN_HELLO_MS));
        if let Some(flight) = self.live.as_mut().and_then(|live| live.flight.iter_mut()
            .find(|flight| flight.id == id && matches!(flight.what, Purpose::Verify { .. })))
        {
            flight.until = Some(short);
            flight.fast_check = true;
            self.origin_state_mut(origin).hello = Some((id, short));
        }
    }

    pub(super) fn open_awaits_confirmation(&self) -> bool {
        self.line.connection.is_none() && !self.active_confirmed()
            && (self.line.attempt || self.line.reopen_at.is_some_and(|due| due <= self.line.at_ms))
    }

    fn issue_fetches(&mut self, scope: AppScope, effects: &mut Vec<LineEffect>) {
        for kind in Kind::ALL {
            let read = self.line.read(kind);
            if (!read.dirty && !read.refresh) || read.flight.is_some() {
                continue;
            }
            let Some(fetch) = self.line.serial() else { return };
            let read = self.line.read(kind);
            read.flight = Some((fetch, read.target));
            read.dirty = false;
            read.refresh = false;
            effects.push(LineEffect::Fetch { scope, fetch, kind, cursor: read.cursor });
        }
    }

    /// For the tests' search (C30): when the report watchdog closes the line, if a report is owed.
    #[cfg(test)]
    pub(super) fn line_report_due(&self) -> Option<u64> {
        self.line.connection.as_ref()?.host.as_ref()?.report_due()
    }

    /// For the tests' search (C30): the host side's report state, as a fingerprint: owed since,
    /// a pending grant, the report numbers, judging.
    #[cfg(test)]
    pub(super) fn line_host_look(&self) -> Option<String> {
        let host = self.line.connection.as_ref()?.host.as_ref()?;
        Some(format!("{:?} {:?} {} {:?} {}", host.owed_since, host.pending.as_ref().map(|p| p.seq), host.seq, host.status, host.unseen.len()))
    }

    /// For the tests' search (C27): whether the app wants a line now, and what the client holds.
    #[cfg(test)]
    pub(super) fn line_look(&self) -> LineLook {
        let at = self.line.at_ms;
        let wanting = self.line.policy.as_ref().is_some_and(|p| p.steering && p.eligible(at) && !p.leaving(at))
            && !self.line.terminal_closed && self.line_online() && self.line_supported();
        LineLook {
            wanting,
            connection: self.line.connection.as_ref().map(|conn| (conn.id, matches!(conn.state, ConnState::Ready { .. }))),
            reopen_at: self.line.reopen_at,
            at_ms: at,
            checking: self.open_awaits_confirmation() && self.active_origin().is_some_and(|origin| self.check_scheduled(origin)),
            waiting_for_check: self.open_awaits_confirmation()
                || self.live.as_ref().is_some_and(|live| live.flight.iter().any(|flight| flight.held.is_some())),
            all_checks_scheduled: (!self.open_awaits_confirmation() || self.active_origin().is_some_and(|origin| self.check_scheduled(origin)))
                && self.live.as_ref().is_none_or(|live| live.flight.iter().all(|flight| flight.held.is_none() || self.check_scheduled(&flight.origin))),
        }
    }

    /// The line's clock as last told (monotonic; what `next_ms` is in).
    pub(super) fn line_clock(&self) -> u64 {
        self.line.at_ms
    }

    pub fn next_line_ms(&self) -> Option<u64> {
        // The session's re-check is woken by the same timer (C29).
        let recheck = [self.recheck_due(), self.recheck_checking_from(), self.confirmation_wake(), self.recap_hold_due(), self.recap_view_due(), self.held_look_due(), self.held_reconcile_due(), self.reconcile_due(), self.music_check_due()]
            .into_iter().flatten().min();
        let Some(policy) = self.line.policy.as_ref() else { return recheck };
        let at = self.line.at_ms;
        let deadline = policy.until.filter(|deadline| *deadline > at && *deadline != u64::MAX);
        let connection = self.line.connection.as_ref().map(|conn| match conn.state {
            ConnState::Opening { deadline, .. } => deadline,
            ConnState::Ready { sent, heard, .. } => {
                let heartbeat = self.line.frames.iter().find(|frame| matches!(frame.kind, FrameKind::Heartbeat))
                    .map_or(sent.saturating_add(line::HEARTBEAT_MS), |frame| frame.expires);
                heartbeat.min(heard.saturating_add(line::SILENCE_MS))
            }
        });
        let frame_expiry = self.line.frames.iter().map(|frame| frame.expires).min();
        let host = self.line.connection.as_ref().and_then(|conn| conn.host.as_ref());
        let host_due = host.and_then(|host| host.next_ms(at, self.line.next_report_at));
        // The owed claim's hold ends: the device's turn is then told the written claim.
        let hold = host.and_then(|host| self.owed_hold(host));
        let leave = host.filter(|host| host.status == LineJudging::Judging && host.closing.is_none())
            .and_then(|_| policy.leave_at(at)).filter(|leave| *leave > at);
        // Connect's hold of a young loss ends (W28).
        let held_until = self.line.lost_at.map(|lost| lost.saturating_add(CONNECT_HOLD_MS)).filter(|until| *until > at);
        // While the check stands in for a due opening, its answer or failure is what moves the
        // line on: the opening's passed due time is not a wake (C37; it spun the app's clock).
        let reopen = self.line.reopen_at.filter(|_| !self.open_awaits_confirmation());
        [recheck, deadline, connection, reopen, self.line.reconcile_at, held_until, self.line.ordinary_due(at), self.line.jam_due(at),
            self.line.sharing_check_at, self.line.sharing_hello_due, frame_expiry, host_due, leave, hold]
            .into_iter().flatten().min()
    }
}
