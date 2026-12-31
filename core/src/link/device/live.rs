//! The Nexus account line's player-side state machine.

use std::collections::{BTreeMap, VecDeque};

use super::{Brief, Carried, LOST_MS, MOST_TO_COME, Ready, entry, known};
use crate::{
    link::{
        Asks, FRESH_MS, LOOK_EVERY_MS, LOOK_IDLE_MS, WAIT_MS, minute,
        bind::{MarkedPeer, PeerPayload},
        command::{Adopt, Command, MOST_ADDED, MOST_STEP_NOTCHES, SourceList, id_ok},
        host::{Mode, Pressed as HostPress, Reply, Route},
        message::{APPLIED_LIST, APPLIED_MUTE, APPLIED_SONG, APPLIED_SOUND, APPLIED_STEPS, APPLIED_VOLUME, Against, AppliedState, AskRead, At, Full, Handed, LikeHint, LiveAnswer, LiveAsk, LiveState, PlayerApplied, PlaylistHint, SPEAKS, SoundSample, SoundStatus, Want, Why},
        moving::{Adopted, Adopting, Gave, Giving, MOVE_MS, MarkKey, MarkRequest, MarkResult, PlayerVersion, START_MS, Taking, Took},
        rule::{AskWindow, OPEN_MS, Reservation, Rule, SeenAsk, Waiting},
        steer::{MOST_PRESSED, Outcome, Wait},
        view::{PhoneAction, PhoneDecision, PhoneRouting, Press, RemoteView, View},
        words::{self, Here},
    },
    nexus::{
        account::{DeviceId, DeviceKind, RequestId},
        client::LineId,
        line::{self, Act, FromPeer, Nonce, Payload, PeerKind, PlaceId, PlaceList, ToPeer},
    },
    holdings::Library,
    ways::Who,
};

mod applied;
use applied::AppliedVolume;
mod end_look;
use end_look::EndLooked;
mod player_facts;
mod press_age;
mod window;
pub use window::{ClockShown, KEPT_FULL_MS, KeptFull, WindowClock};
use player_facts::{LEGACY_BITS, PLAYER_BITS, PlayerFacts};
pub use player_facts::RemotePlayerFacts;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct LivePeer {
    pub line: LineId,
    pub place: PlaceId,
    pub device: DeviceId,
}

/// Bind player and presentation checks to C12's current ingress roster.
pub fn nexus_peer_authority(client: &crate::nexus::client::Client) -> impl Fn(LivePeer, u64) -> bool + '_ {
    move |peer, now_ms| client.line_has_peer(peer.line, peer.place, peer.device, now_ms)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct AskId {
    pub peer: LivePeer,
    pub number: RequestId,
    pub nonce: Nonce,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveFacts {
    /// A new number for each wholesale replacement, including an empty queue.
    pub queue_number: u64,
    /// The player's intent to play, including buffering and held audio focus.
    pub playing: bool,
    /// Exact queue whose current entry is audibly advancing, if there is one.
    pub sounding_queue: Option<u64>,
    /// Both output capability and the receiving device's setting allow it.
    pub can_set_volume: bool,
    /// Device-wide gate. Apply command-specific call and focus rules in
    /// carry_out as well, so a blocked start does not block ordinary Pause.
    pub accepts_control: bool,
}

pub trait LivePlayer {
    /// Bring the player window up to actual audio. Return whether this changed
    /// what a command would act on. The core counts that change here.
    fn catch_up(&mut self) -> bool;
    fn facts(&self) -> LiveFacts;
    fn brief(&self) -> Brief;
    fn full(&self) -> Full;
    /// Local revision of the queue and its current entry. Required to check an older PC transport press.
    fn queue_revision(&self) -> Option<u64> { None }
    /// Effective output level after applying a volume command on the player turn.
    fn applied_volume(&self) -> Option<f64> { None }
    fn applied_song(&self) -> Option<String> { None }
    fn applied_sound(&self) -> Option<SoundSample> { None }
    fn applied_list(&self) -> Option<SourceList> { None }
    fn applied_muted(&self) -> Option<bool> { None }
    /// Apply the same signed notches as the target’s own volume keys.
    fn apply_volume_step(&mut self, _count: i8) -> Carried { Carried::Refused }
    fn handed(&self) -> Handed;
    fn has_song(&self) -> bool;
    fn entry_at(&self, at: usize) -> Option<String>;
    fn ahead(&self) -> Vec<String>;
    fn to_come(&self) -> usize;

    /// Synchronous, on the player turn. Route through the ordinary player
    /// functions with Ways::begin(who, true). The core counts the effect once.
    /// Moved is a stop with Who::Nobody and must never claim the queue.
    fn carry_out(&mut self, command: &Command, ready: &Ready, who: Who) -> Carried;

    /// One-host mode: "may be started from elsewhere" (D2 4.8): whether a remote Play could
    /// start this player now (the phone: whether Android would let it). Said to followers as
    /// `can_start`, so they show "can't be started from here" and do not send a Play that
    /// cannot work; other commands are governed by `accepts_control` as before. By default,
    /// `accepts_control`.
    fn can_start(&self) -> bool {
        self.facts().accepts_control
    }
}

/// Player and exact ingress authority, from the same monotonic clock as C12.
/// Check the current C12 line and roster even when the player has yet to
/// consume a newer Places or Cancel effect.
pub struct LiveTurn<'a> {
    pub now_ms: u64,
    pub authorized: &'a dyn Fn(LivePeer, u64) -> bool,
    pub player: &'a mut dyn LivePlayer,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveEffect {
    Send {
        line: LineId,
        peer: ToPeer,
        /// Local deadline to forward with the Ask to the line writer.
        #[serde(skip_serializing_if = "Option::is_none")]
        until_ms: Option<u64>,
    },
    /// Run any lookup outside the player and finish with the same id. For
    /// simple controls finish immediately. Only an Add needs extra lookup ids.
    Work { id: AskId, #[serde(serialize_with = "command_json")] command: Command },
    WriteMark(MarkRequest),
    PauseMarked(MarkKey),
    UndoMark(MarkKey),
    LoadPull { id: AskId, queue: Handed },
    ContinueSaved(AskId),
    Continued(AskId),
    Answered { id: AskId, answer: Option<LiveAnswer> },
    /// A successful, correlated steer volume receipt with a fresh measured level.
    VolumeApplied { id: AskId, level: f64 },
    NotDelivered(AskId),
    Unknown(AskId),
    /// A client press that never acquired an outgoing request slot.
    /// With a peer, the line is that peer's line. Both may be absent before
    /// the device has seen its first line.
    PressRefused {
        peer: Option<LivePeer>, line: Option<LineId>, nonce: Nonce, reason: PressRefusalReason,
        /// The Rust app can use the typed outcome without repeating a notice in this turn.
        #[serde(skip)]
        announced: bool,
    },
    /// The client press is routed to ordinary local handling.
    PressRoutedHere { nonce: Nonce },
    /// Some names were lost because the client left the drain unread.
    PressOutcomesLost,
    Say(String),
    /// A correlated press notice, with its cause and presentation carried separately from its words.
    #[serde(rename = "say")]
    PressNotice(#[serde(serialize_with = "notice_words")] crate::link::notice::Said),
    /// A delayed selection refusal carries its own record. JSON clients still get Say words.
    #[serde(rename = "say")]
    ScopedRefusal(ScopedRefusal),
    /// An authorised peer's hint that songs' likes changed on the music server (C70).
    LikeHint { peer: LivePeer, hint: LikeHint },
    PlaylistHint { peer: LivePeer, hint: PlaylistHint },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PressRefusalReason {
    /// The waiting queue or request slot is already occupied to capacity.
    QueueFull,
    /// A view the caller captured or the press was built from was overtaken.
    OlderView,
    /// There is no fresh view to build the press from, either before one
    /// arrives or after the last one ages out.
    ViewUnavailable,
    NoVolumePermission,
    /// The press or the exchange it was waiting behind timed out.
    Expired,
    Superseded,
    EarlierRefused,
    /// The intended remote selection or exact peer was replaced or lost.
    SelectionChanged,
    /// A let-go operation canceled the queued press.
    LetGo,
    /// The caller asked for remote control with no selected or captured device.
    NoSelection,
    /// This action is disabled under the current routing policy.
    RouteUnavailable,
    AlreadySelected,
    IncompatiblePeer,
    RemoteStartUnavailable,
    /// The request's value, song selection or queue entry cannot be encoded or used.
    InvalidInput,
    /// This device has no sounding local queue to give.
    NoLocalPlayback,
    /// Local work or an outstanding mark blocks the handover.
    LocalBusy,
    RemoteBusy,
    /// A take started and retired the presses waiting behind it.
    HandoverStarted,
    /// The line has exhausted the numbered request space for this peer and slot.
    RequestLimit,
}

/// The same completion shape for a reply and for a press that never went out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum PressResult {
    CarriedOut { id: AskId, answer: LiveAnswer },
    /// The Queue reply arrived. Local loading and handing over are separate
    /// operations with their own effects.
    ReadAnswered { id: AskId },
    Refused { peer: Option<LivePeer>, line: Option<LineId>, nonce: Nonce, reason: PressFailure, announced: bool },
    Replaced { nonce: Nonce },
    RoutedHere { nonce: Nonce },
    NotDelivered { id: AskId },
    Unknown { id: AskId },
    OutcomesLost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PressFailure {
    BeforeSend(PressRefusalReason),
    Remote(Why),
}

impl PressResult {
    /// Feed both ordinary turn effects and take_press_outcomes through this
    /// conversion. Complete only a nonce still held for a client press.
    /// Discovery and core's internal resends have their own non-client nonces.
    pub fn from_effect(effect: &LiveEffect) -> Option<Self> {
        Some(match *effect {
            LiveEffect::Answered { id, answer: Some(LiveAnswer::Refused(why)) } =>
                Self::Refused { peer: Some(id.peer), line: Some(id.peer.line), nonce: id.nonce, reason: PressFailure::Remote(why), announced: true },
            LiveEffect::Answered { id, answer: Some(answer) } => Self::CarriedOut { id, answer },
            LiveEffect::Answered { id, answer: None } => Self::ReadAnswered { id },
            LiveEffect::PressRefused { nonce, reason: PressRefusalReason::Superseded, .. } => Self::Replaced { nonce },
            LiveEffect::PressRefused { peer, line, nonce, reason, announced } =>
                Self::Refused { peer, line, nonce, reason: PressFailure::BeforeSend(reason), announced },
            LiveEffect::PressRoutedHere { nonce } => Self::RoutedHere { nonce },
            LiveEffect::NotDelivered(id) => Self::NotDelivered { id },
            LiveEffect::Unknown(id) => Self::Unknown { id },
            LiveEffect::PressOutcomesLost => Self::OutcomesLost,
            _ => return None,
        })
    }
}

fn notice_words<S: serde::Serializer>(said: &crate::link::notice::Said, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&said.words)
}

#[derive(Debug)]
pub struct ScopedRefusal {
    pub account_generation: u64,
    pub said: crate::link::notice::Said,
}

impl serde::Serialize for ScopedRefusal {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        notice_words(&self.said, serializer)
    }
}

#[derive(Debug, serde::Serialize)]
pub struct LiveRow {
    pub peer: LivePeer,
    pub name: String,
    pub about: String,
    pub ready: bool,
    pub playing: bool,
    pub update: String,
}

/// The chosen device's status and the labels for its held player presses.
#[derive(Debug, Clone, Copy, Default)]
pub struct SteeringWords {
    pub status: &'static str,
    pub play_here: &'static str,
    pub transport: &'static str,
    pub press_waiting: PressWaiting,
}

/// Current display facts when the steered device has yet to supply a matching Full.
/// A notice can supply these facts without becoming evidence for a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteeringSummary {
    pub peer: LivePeer,
    pub against: Against,
    pub title: String,
    pub artist: String,
    pub playing: bool,
    pub entry: Option<String>,
}

/// The entry and version attached to a painted summary. An older peer may
/// supply no song ID, in which case only its exact player version is evidence.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SummaryAim {
    pub peer: LivePeer,
    pub against: Against,
    pub entry: Option<String>,
    pub playing: bool,
}

/// Presses accepted by core that still owe an outcome. The play projection
/// changes the control, never the fact that sound has actually started.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct PressWaiting {
    pub pending: bool,
    pub show_words: bool,
    pub playing: Option<bool>,
}

const PRESS_WORDS_MS: u64 = 300;

impl PressWaiting {
    pub fn words(self) -> &'static str {
        if self.show_words { words::WAITING_FOR_DEVICE } else { "" }
    }
}

impl SteeringSummary {
    fn heard(peer: LivePeer, state: &LiveState) -> Self {
        Self { peer, against: state.against, title: state.title.clone(), artist: state.artist.clone(), playing: state.playing, entry: None }
    }

    pub fn aim(&self) -> SummaryAim {
        SummaryAim { peer: self.peer, against: self.against, entry: self.entry.clone(), playing: self.playing }
    }

    pub fn about(&self) -> String {
        if self.title.is_empty() {
            "Nothing playing".into()
        } else if self.playing {
            format!("Playing {}", self.title)
        } else {
            format!("Paused on {}", self.title)
        }
    }

    /// What of `full`, the last Full painted, can stay painted while this summary of a newer
    /// display is ahead of it (C58). A press carried out (Play/Pause, Next, a seek, a jump…)
    /// makes the player's display newer than its Full, and the Full follows a moment later:
    /// in between, the follower keeps what it had rather than blanking it.
    ///
    /// Only the same player's Full is kept: another peer's (another host, or this host on a
    /// line opened since) is not this player's state.
    pub fn over_full(&self, full: &RemoteView) -> SummaryOverFull {
        if full.peer != self.peer {
            return SummaryOverFull::Not;
        }
        let names = |entry: &crate::link::message::Entry| self.entry.as_deref().map_or_else(
            || entry.title == self.title && entry.artist == self.artist,
            |id| entry.id == id,
        );
        let same_queue = full.against.queue_number == self.against.queue_number;
        if same_queue && full.player.full.now.as_ref().is_some_and(names) {
            return SummaryOverFull::SameEntry;
        }
        SummaryOverFull::Moved {
            row: if same_queue { full.player.full.queue.iter().position(names) } else { None },
        }
    }
}

/// [`SteeringSummary::over_full`]: how much of the last Full stays painted under a summary.
///
/// In every case but `Not`, the Full's queue rows, context, shuffle, repeat and volume stay as
/// they were until the next Full (the rows change only with a Full, never with a summary).
/// Controls that core judges on that Full (a row's jump, remove and move, a seek, Shuffle,
/// Repeat) take no press meanwhile; transport goes by the summary (`press_on_summary`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SummaryOverFull {
    /// Not the same player: the summary alone is shown.
    Not,
    /// The summary names the very entry the Full shows (same queue, the same song by id, else
    /// by title and artist): the Full stays painted, and only playing or paused is the
    /// summary's. A queue that holds the same song twice in a row cannot be told apart here.
    SameEntry,
    /// The same player moved to another song, or to a whole new queue. The song shown is the
    /// Full's row `row` (an index into its queue) when the summary's song is among the rows
    /// shown, in the same queue; otherwise only the summary's title and artist are known.
    Moved { row: Option<usize> },
}

#[derive(Debug)]
struct DisplayState {
    // The latest presentation evidence survives invalidating the command state on Busy.
    against: Against,
    since_ms: u64,
    summary: SteeringSummary,
    from_notice: bool,
    /// Whether that state let the volume be set (C58: under a state the player pushed, the
    /// heard state is let go, and this is the newest word on it).
    can_set_volume: bool,
}

#[derive(Debug)]
struct Session {
    line: LineId,
    own: PlaceId,
    own_device: DeviceId,
    peers: BTreeMap<PlaceId, Peer>,
    asks: Asks,
    notice_look_after_ms: u64,
    sent_asks: VecDeque<u64>,
    absolute_volume_after_ms: u64,
}

#[derive(Debug)]
struct Peer {
    device: DeviceId,
    kind: DeviceKind,
    device_name: String,
    name: String,
    applied: AppliedVolume,
    player_facts: PlayerFacts,
    same_song_since: Option<(u64, Against)>,
    /// The last press of this device's run confirmed with an exact version (C52 (c)); any
    /// command sent since clears it.
    confirmed: Option<ConfirmedPress>,
    /// This device's run of presses on the peer's player (C52).
    run: Option<PressRun>,
    /// This device's latest press taken in for the peer, of any kind but relative volume; a
    /// take or a press refused as it came in clears it. Only this press can be continued: one
    /// dropped or refused since ends the chain there (C52).
    last_press: Option<Nonce>,
    incoming: AskWindow,
    incoming_reads: AskWindow,
    last_sent: u64,
    last_read: u64,
    last_look: Option<(u64, Want)>,
    /// A one-host state change prompted discovery without erasing the send time.
    discovery_prompted: bool,
    // A Steer refresh can clear the routine schedule, but cannot erase the send time.
    last_look_sent_ms: Option<u64>,
    notice_look_owed: Option<u64>,
    /// A Full refresh for the selected peer after a command or one-host reselection.
    look_owed: Option<LookOwed>,
    /// One-host mode: this round of the song has had its look past the end (`end_look.rs`).
    end_looked: Option<EndLooked>,
    /// An absolute receipt acknowledged delivery without saying what level was applied.
    volume_read_at: Option<u64>,
    /// After an answered command: whether the steered device should end up playing (Play, or
    /// Next, Previous, a seek or a Jump while it played) or paused (Pause), and since when. A
    /// full look that finds it otherwise (still loading, buffering) owes another:
    /// `LOOK_SOON_MS` apart for `EXPECT_MS`, then `LOOK_AGAIN_MS` apart until `EXPECT_LONG_MS`
    /// (W31).
    expect: Option<Expect>,
    outgoing: Option<Sent>,
    look: Option<Sent>,
    pressed: VecDeque<Pressed>,
    changed_press: Option<ChangedPress>,
    notice: Option<StateNotice>,
    display: Option<DisplayState>,
    state: Option<Heard>,
    full_wait: Option<FullWait>,
    full_delays: VecDeque<SteeringFullDelay>,
    last_volume: Option<f64>,
    // A brief acknowledgement can confirm delivery but doesn't report
    // volume or position. Keep those projections until the next Full.
    confirming: Option<Against>,
    /// One-host mode: starts dropped unsent, to be resolved under their own press (4.6).
    unresolved: Vec<(Nonce, Reply, Option<Tapped>)>,
    /// One-host mode: this device's clock, by its answers on this line (`press_age.rs`).
    clock: Option<press_age::ClockAhead>,
}

#[derive(Debug, Clone, Copy)]
enum LookOwed {
    Selection,
    Command(u64),
    Step(u64),
}

/// What an answered command should leave the steered device as (W31; `Peer::expect`).
#[derive(Debug, Clone, Copy)]
struct Expect {
    playing: bool,
    since_ms: u64,
}

impl Expect {
    /// Standing for `EXPECT_MS`; a device that should be playing and is still loading, for
    /// `EXPECT_LONG_MS` (the looks after `EXPECT_MS` are only for that).
    fn standing(&self, now_ms: u64) -> bool {
        now_ms < self.since_ms.saturating_add(if self.playing { EXPECT_LONG_MS } else { EXPECT_MS })
    }
}

#[derive(Debug, Clone, Copy)]
struct StateNotice {
    against: Against,
    playing: bool,
}

#[derive(Debug)]
struct FullWait {
    against: Against,
    title: String,
    artist: String,
    answered_ms: u64,
}

impl FullWait {
    fn deadline(&self) -> Option<u64> {
        self.answered_ms.checked_add(60_000)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteeringFullDelay {
    Completed(u64),
    OverMinute,
}

const FULL_DELAYS_KEPT: usize = 10;

#[derive(Clone, Copy)]
struct NoticeLook {
    peer: LivePeer,
    want: Want,
    at_ms: u64,
    spacing_ms: u64,
}

#[derive(Debug)]
struct Heard {
    state: LiveState,
    // For an answer use the time the look was sent, never its arrival time.
    since_ms: u64,
    view: Option<RemoteView>,
}

#[derive(Debug)]
struct Sent {
    id: AskId,
    sent_ms: u64,
    until_ms: u64,
    purpose: Purpose,
    projection: Option<(Command, Against)>,
    /// Whether the command should leave the device playing (W31; `Peer::expect`).
    expects: Option<bool>,
    /// One-host mode: a press that starts music (Play, a tapped song or list, `start`, a
    /// Jump), which is resolved once with words and the offer when it does not get through
    /// (4.6), and what was tapped.
    starts: bool,
    tapped: Option<Tapped>,
    /// This device's music, moved to the other one as it plays (an `adopt`). Refused there, it
    /// plays on here, and the words say so.
    moves_music: bool,
    /// The exact state quoted in the request.
    against: Option<Against>,
    /// The version the receiver carries this command out from, when it is not `against`: a PC
    /// host is sent the older generation of the same entry and takes it from the one it is
    /// at, which this device last heard (C52: its exact confirmation is one past that).
    proof_from: Option<Against>,
    /// The receiver fences both the queue and generation of this command.
    exact_guard: bool,
    /// When the person pressed it (the send time unless it waited): "isn't answering" counts
    /// from here (LATER 6).
    pressed_ms: u64,
    retry: Option<RetryIntent>,
    resend: bool,
    selection_read: bool,
    next: bool,
    await_volume: bool,
    await_mute: bool,
    step_followers: Vec<Nonce>,
    deferred_ask: Option<DeferredAsk>,
}

#[derive(Debug)]
struct DeferredAsk {
    packet: ToPeer,
    offer: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AskPace {
    Ordinary,
    Stop,
    AbsoluteVolume,
    VolumeStep,
}

impl AskPace {
    fn for_command(command: Option<&Command>) -> Self {
        match command {
            Some(Command::Volume { .. }) => Self::AbsoluteVolume,
            Some(Command::Pause | Command::Moved) => Self::Stop,
            Some(Command::VolumeStep { .. }) => Self::VolumeStep,
            _ => Self::Ordinary,
        }
    }
}

impl Sent {
    fn chain_answer(&self, answer: Option<LiveAnswer>, state: Option<&LiveState>, speaks: u64) -> Option<Against> {
        let before = self.proof_from.or(self.against).filter(|_| self.exact_guard && !self.resend)?;
        let after = state.filter(|state| state.speaks == speaks)?.against;
        match answer {
            Some(LiveAnswer::AlreadySo) if player_order(before) == player_order(after) => Some(after),
            Some(LiveAnswer::Changed | LiveAnswer::Done | LiveAnswer::Added(_))
                if before.at.generation.checked_add(1) == Some(after.at.generation) => Some(after),
            _ => None,
        }
    }

    fn pace(&self) -> AskPace {
        AskPace::for_command(self.projection.as_ref().map(|(command, _)| command))
    }

    fn press_ids(&self) -> impl Iterator<Item = AskId> + '_ {
        std::iter::once(self.id).chain(self.step_followers.iter().map(|&nonce| AskId { nonce, ..self.id }))
    }
}

#[derive(Debug)]
enum Purpose {
    Look(Want),
    Command(String),
    PaintedTransport(String),
    Add { name: String, requested: usize, sent: usize },
    PlayThere { name: String, sent: usize, left: usize },
    Pause(String),
    Give { giving: Giving, player: PlayerVersion, sent: usize, left: usize, name: String },
    /// `took_ms`: the press of "This phone", carried through the wait for a Full.
    Pull { player: PlayerVersion, name: String, continuing: bool, took_ms: u64, wait_until: Option<u64> },
    StopGiver { name: String, continuing: Option<AskId> },
}

impl Purpose {
    fn reads(&self) -> bool {
        matches!(self, Self::Look(_) | Self::Pull { .. })
    }
}

#[derive(Debug, Clone, Copy)]
enum PressChain {
    After(Nonce),
    At(Against),
    Unconfirmed,
}

#[derive(Debug)]
struct Pressed {
    action: PressAction,
    original: Option<Against>,
    // An absolute volume press remembers its predecessor for supersession.
    // The volume command itself still uses the ordinary volume path.
    chain: Option<PressChain>,
    pressed_ms: u64,
    nonce: Nonce,
    until_ms: u64,
    retry: Option<RetryIntent>,
    discovery_requested: bool,
    waiting_on_busy: bool,
    await_volume: bool,
}

#[derive(Debug)]
struct RetryIntent {
    queue: u64,
    control: RetryControl,
}

#[derive(Debug)]
enum RetryControl {
    Play,
    Pause,
}

#[derive(Debug)]
struct ChangedPress {
    intent: RetryIntent,
    nonce: Nonce,
    pressed_ms: u64,
}

const RETRY_PRESS_MS: u64 = 2_000;

/// C52 (c): how long after core takes the confirmation of a run's press a press of the run
/// may reach core and still continue it. Measured on core's own clock, confirmation to the
/// press's arrival: neither app passes a finger-down time, and arrival is never earlier
/// than the finger, so this errs on the side of refusing. The surface repaints from the
/// confirmation within a frame or two; a press reaching core later than this comes from a
/// player the person had time to read, so its old view is refused as before. Same span as
/// a recovering press's retry (`RETRY_PRESS_MS`).
const CONFIRMED_CHAIN_MS: u64 = 2_000;

/// C52's rule broken on purpose, for the harness's evidence that it notices (tests only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
enum C52Broken {
    No,
    /// (c) never chains: the behaviour before C52.
    NoConfirmedChain,
    /// (c) chains however long ago the confirmation came.
    NoBound,
    /// (c) chains whatever view the press quotes.
    AnyView,
    /// (a) and (b) chain behind any earlier press, whatever it quoted: the rule before C52.
    AnyEarlier,
}

#[cfg(test)]
thread_local! {
    static C52_BROKEN: std::cell::Cell<C52Broken> = const { std::cell::Cell::new(C52Broken::No) };
}

fn c52_broken(kind: C52Broken) -> bool {
    #[cfg(test)]
    return C52_BROKEN.with(std::cell::Cell::get) == kind;
    #[cfg(not(test))]
    {
        let _ = kind;
        false
    }
}

/// A press of this device's run, confirmed by the player with an exact version (C52 (c)).
#[derive(Debug, Clone, Copy)]
struct ConfirmedPress {
    nonce: Nonce,
    /// The version its exact confirmation produced.
    produced: Against,
    at_ms: u64,
}

/// C52: this device's presses on the player in a row (Next, Previous, Play, Pause on a painted
/// view or summary). A run starts with a press on a view and goes on while each press quotes a
/// view the run started from or produced itself. What can start or continue a run is decided
/// by the song: a press going on its own is carried out only on the song the person saw
/// (`ShownSong::check`), whatever else changed the player before it went (a volume change, a
/// seek, a queue edit elsewhere); a chained press acts only on what the run produced. A press
/// rebased onto a different song is never part of a run: every other command (volume, seek,
/// a tapped row, a take) ends the run instead, as does a refusal of one of its presses or a
/// press refused as it comes in.
#[derive(Debug, Clone)]
struct PressRun {
    latest: Nonce,
    members: VecDeque<Nonce>,
    /// The (generation, queue) of the views the run started from and the versions its own
    /// confirmed presses produced: nobody else's.
    views: VecDeque<(u64, u64)>,
    open: bool,
}

impl PressRun {
    const MOST: usize = 16;

    fn start(nonce: Nonce, quoted: Option<Against>) -> Self {
        Self { latest: nonce, members: VecDeque::from([nonce]), views: quoted.map(player_order).into_iter().collect(), open: true }
    }

    fn add(&mut self, nonce: Nonce) {
        self.latest = nonce;
        self.members.push_back(nonce);
        if self.members.len() > Self::MOST {
            self.members.pop_front();
        }
    }

    fn produced(&mut self, version: Against) {
        self.views.push_back(player_order(version));
        if self.views.len() > Self::MOST {
            self.views.pop_front();
        }
    }

    fn quotes(&self, quoted: Option<Against>) -> bool {
        c52_broken(C52Broken::AnyView) || quoted.is_some_and(|quoted| self.views.contains(&player_order(quoted)))
    }
}

impl RetryIntent {
    fn seen(command: &Command, view: &RemoteView) -> Option<Self> {
        let control = match command {
            Command::Play => RetryControl::Play,
            Command::Pause => RetryControl::Pause,
            _ => return None,
        };
        Some(Self { queue: view.against.queue_number, control })
    }

    fn still_means(&self, heard: &Heard) -> Option<Command> {
        if heard.state.against.queue_number != self.queue || heard.state.busy {
            return None;
        }
        match &self.control {
            RetryControl::Play if !heard.state.playing => Some(Command::Play),
            RetryControl::Pause if heard.state.playing => Some(Command::Pause),
            _ => None,
        }
    }
}

impl ChangedPress {
    fn until_ms(&self) -> u64 {
        self.pressed_ms.saturating_add(RETRY_PRESS_MS)
    }

    fn nonce(&self, look: Nonce) -> Nonce {
        use sha2::{Digest, Sha256};
        // A delayed delivery failure for either original request must not match the retry.
        let mut hash = Sha256::new();
        hash.update(b"nexus-steer-changed-retry");
        hash.update(self.nonce.to_hex());
        hash.update(look.to_hex());
        let mut bytes = [0; line::PLACE_BYTES];
        bytes.copy_from_slice(&hash.finalize()[..line::PLACE_BYTES]);
        Nonce::from_bytes(bytes)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransportEvidence {
    Current,
    Full,
    AfterPress,
}

#[derive(Debug)]
enum PressAction {
    Command(Command, Purpose),
    AfterFull(Press),
    PaintedTransport { command: Command, song: ShownSong, evidence: TransportEvidence },
    PlayHere { player: PlayerVersion, wait_until: Option<u64> },
}

impl PressAction {
    fn command(&self) -> Option<&Command> {
        match self {
            Self::Command(command, _) => Some(command),
            _ => None,
        }
    }

    fn needs_full(&self) -> bool {
        match self {
            Self::PaintedTransport { evidence, .. } => *evidence != TransportEvidence::Current,
            _ => self.command().is_none(),
        }
    }

    fn follows_playback(&self) -> bool {
        match self {
            Self::PaintedTransport { .. } => true,
            Self::Command(command, _) => matches!(command, Command::Next | Command::Previous | Command::Play | Command::Pause),
            Self::AfterFull(press) => press.follows_playback(),
            Self::PlayHere { .. } => false,
        }
    }

    fn names_a_start(&self) -> bool {
        matches!(self.command(), Some(Command::Jump { .. } | Command::Adopt(_) | Command::PlayThis(_)))
    }

    fn is_volume(&self) -> bool {
        self.command().is_some_and(Command::is_volume)
            || matches!(self, Self::AfterFull(Press::Volume(_)))
    }

    fn is_stop(&self) -> bool {
        match self {
            Self::Command(command, _) | Self::PaintedTransport { command, .. } => AskPace::for_command(Some(command)) == AskPace::Stop,
            _ => false,
        }
    }

    /// A press that starts music: Play, a tapped song or list, `start`, a Jump to a song.
    fn starts(&self) -> bool {
        match self {
            Self::Command(command, _) => starts(command),
            Self::AfterFull(press) => matches!(press, Press::Play(true) | Press::Toggle | Press::Jump(_)),
            Self::PaintedTransport { command, .. } => matches!(command, Command::Play),
            Self::PlayHere { .. } => false,
        }
    }

    fn is_guarded_transport(&self) -> bool {
        matches!(self, Self::PaintedTransport { evidence: TransportEvidence::AfterPress, .. })
    }

    fn take_wait_until(&self) -> Option<u64> {
        match self {
            Self::PlayHere { wait_until, .. } => *wait_until,
            _ => None,
        }
    }

    /// What was tapped, for the offer to play it here.
    fn tapped(&self) -> Option<Tapped> {
        self.command().and_then(Tapped::of)
    }
}

/// What the person tapped in a start aimed at the host, for the offer to play it here (4.6).
/// A plain Play names nothing: its offer plays the song the screen shows.
#[derive(Debug, Clone)]
enum Tapped {
    /// A song, album or list of the library.
    List(Adopt),
    /// A song of the host's queue: its place among those to come, and which it is.
    Queued { at: u64, id: String },
}

impl Tapped {
    fn of(command: &Command) -> Option<Self> {
        match command {
            Command::PlayThis(adopt) => Some(Self::List(adopt.clone())),
            Command::Jump { at, id } => Some(Self::Queued { at: *at, id: id.clone() }),
            _ => None,
        }
    }
}

#[derive(Debug)]
struct Selection {
    line: LineId,
    device: DeviceId,
    name: String,
    lost_ms: Option<u64>,
    last_view: Option<RemoteView>,
}

#[derive(Debug)]
struct Work {
    id: AskId,
    against: Against,
    command: Command,
    reservation: Reservation,
    until_ms: u64,
    /// When this device began to carry it out (one-host mode times an activation from it).
    admitted_ms: u64,
}

/// A painted song and the newest version proved to show it. The song ID
/// can come from a matching Full or negotiated player facts.
#[derive(Debug)]
struct ShownSong {
    against: Against,
    id: Option<String>,
    /// The version as painted, never advanced: the view the press quotes (C52).
    shown: Against,
}

impl ShownSong {
    /// A contiguous run of our exact acknowledgements can also name the
    /// entry, including when the painted Brief carried no ID.
    fn advance(&mut self, proof: Option<(u64, Against)>) {
        if let Some((first, last)) = proof
            && last.queue_number == self.against.queue_number
            && (first..=last.at.generation).contains(&self.against.at.generation)
        {
            self.against = last;
        }
    }

    fn capture(peer: LivePeer, view: Option<&RemoteView>) -> Option<Self> {
        let view = view.filter(|view| view.peer == peer)?;
        Some(Self { against: view.against, id: Some(view.player.full.now.as_ref()?.id.clone()), shown: view.against })
    }

    fn check(&self, against: Against, current_id: Option<&str>) -> Result<Against, PressRefusalReason> {
        let order = player_order(against).cmp(&player_order(self.against));
        match (order, self.id.as_deref().zip(current_id)) {
            (std::cmp::Ordering::Less, _) => Err(PressRefusalReason::ViewUnavailable),
            (_, Some((shown, current))) if shown != current => Err(PressRefusalReason::OlderView),
            (std::cmp::Ordering::Equal, _) | (_, Some(_)) => Ok(against),
            _ => Err(PressRefusalReason::ViewUnavailable),
        }
    }
}

/// The generations this PC has used for its current queue and current entry.
#[derive(Debug)]
struct QueueVersions {
    revision: u64,
    first: u64,
    observed: u64,
}

impl Pressed {
    fn playback_chain(&self) -> Option<PressChain> {
        self.chain.filter(|_| self.action.follows_playback())
    }

    fn chain_refusal(&self, latest: Option<(u64, u64)>) -> Option<PressRefusalReason> {
        match self.playback_chain() {
            // Only checked at the front with an empty command slot.
            Some(PressChain::After(_)) => Some(PressRefusalReason::EarlierRefused),
            Some(PressChain::Unconfirmed) => Some(PressRefusalReason::ViewUnavailable),
            Some(PressChain::At(against)) if latest.is_some_and(|latest| latest > player_order(against)) =>
                Some(PressRefusalReason::ViewUnavailable),
            _ => None,
        }
    }

    fn needs_state(&self, peer: &Peer, heard: &Heard, now_ms: u64) -> bool {
        if let Some(PressChain::At(against)) = self.playback_chain() {
            return player_order(heard.state.against) < player_order(against)
                || heard.view.is_none() && matches!(self.action, PressAction::AfterFull(_)
                    | PressAction::PaintedTransport { evidence: TransportEvidence::Full, .. });
        }
        if matches!(self.action.command(), Some(Command::Jump { .. })) {
            return heard.view.is_none();
        }
        if let PressAction::PaintedTransport { song, evidence, .. } = &self.action {
            let version = heard.state.against;
            let need_full = match evidence {
                TransportEvidence::Current => false,
                TransportEvidence::Full => heard.view.is_none(),
                TransportEvidence::AfterPress => heard.since_ms < self.pressed_ms || heard.state.full.is_none(),
            };
            return need_full || peer.current_player_version().is_some_and(|current| current > player_order(version))
                || player_order(song.against) != player_order(version) && song.id.is_some()
                    && heard.state.full.is_none() && peer.song_at(version, now_ms).is_none();
        }
        self.action.needs_full() && heard.view.is_none()
    }
}

#[derive(Debug)]
struct Adoption {
    id: AskId,
    adopting: Adopting,
    waiting: Waiting,
    queue: u64,
    until_ms: u64,
}

/// What a take's end says (F16 M6), for the app to act on without reading words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TakeSaid {
    /// Nothing was moved here.
    NothingMoved,
    /// This device plays now (`words::took` and its kin).
    PlaysHere,
    /// Neither (linking stopped part way; a press that was not a bounded take).
    Other,
}

#[derive(Debug)]
struct Pull {
    id: AskId,
    continuing: bool,
    name: String,
    source: Against,
    handed: Handed,
    player: PlayerVersion,
    pressed_ms: u64,
    wait_until: Option<u64>,
    /// The host was paused: one-host mode loads it paused and holds (4.7).
    paused: bool,
    /// The list the giver's own state named for the queue handed (MARK 2), as its list mark
    /// showed it here; `None` when it named none, or none for this queue.
    list: Option<SourceList>,
}

impl Pull {
    /// The bounded take this pull is, if it is one: its press nonce (F16 rule 5).
    fn take(&self) -> Option<Nonce> {
        self.wait_until.map(|_| self.id.nonce)
    }

    fn until_ms(&self) -> u64 {
        self.wait_until.unwrap_or_else(|| self.pressed_ms.saturating_add(MOVE_MS))
    }
}

#[derive(Debug)]
struct LoadedPull {
    pull: Pull,
    taking: Taking,
    queue: u64,
    waiting: Waiting,
}

#[derive(Debug)]
enum Handoff {
    Give { id: AskId, giving: Giving, name: String, sent: usize, left: usize },
    Pull(Work),
}

impl Handoff {
    fn id(&self) -> AskId {
        match self {
            Self::Give { id, .. } => *id,
            Self::Pull(work) => work.id,
        }
    }
}

#[derive(Debug)]
struct Mark {
    key: MarkKey,
    handoff: Handoff,
    written: bool,
    until_ms: u64,
}

/// State belongs to the serialized player. Ready and close are scoped to C12's
/// exact account/line generation. Keep this object across transport reopenings.
#[derive(Debug)]
pub struct LiveDevice {
    here: Here,
    rule: Rule,
    session: Option<Session>,
    newest_line: Option<LineId>,
    selection: Option<Selection>,
    pending: Option<Work>,
    adoption: Option<Adoption>,
    pull: Option<Pull>,
    loaded_pull: Option<LoadedPull>,
    mark: Option<Mark>,
    last_mark: u64,
    /// Steer (today, speaking 2) or one host (speaking 3): [`LiveDevice::one_host`].
    mode: Mode,
    host: Option<one_host::HostSide>,
    /// What was said, with its kind, its device and its reason, newest last (C36): the app asks
    /// for it with [`LiveDevice::said`]. A few are kept.
    said: std::cell::RefCell<VecDeque<crate::link::notice::Said>>,
    /// F16 second closing round (rule 5): the bounded takes whose end has been said, newest
    /// last; `say_take_end` says each once. A few are kept (one take is alive at a time).
    takes_told: std::cell::RefCell<VecDeque<Nonce>>,
    /// F16 M5: the line `close()` is closing, while it ends what was under way on it: every
    /// take end it causes is said scoped to that line's account.
    closing: Option<LineId>,
    // Retired recovery outcomes stay with their account until they can be delivered.
    retired_refusals: VecDeque<ScopedRefusal>,
    queue_versions: Option<QueueVersions>,
    press_outcomes: PressOutcomes,
    look_clock_ms: u64,
    applied_serial: Option<u64>,
    player_sample: u64,
    player_bits: u64,
    volume_steps: bool,
    step_credit_ms: u64,
}

// Two immediate sends, replenished at one per 180 ms: at most seven in a rolling second.
const STEP_SEND_MS: u64 = 180;
const STEP_BURST: u64 = 2;
const ABSOLUTE_VOLUME_SEND_MS: u64 = 250;
// Keep all key nonces from 30 seconds at 20 presses per second, even if replies stop.
const MOST_WAITING_STEPS: usize = 20 * (MOVE_MS as usize / 1_000);
/// How many recorded notices are kept for the app to ask for (C36).
const SAID_KEPT: usize = 8;
const REFUSALS_KEPT: usize = 8;
/// How many bounded takes' ends are remembered as said (F16 rule 5).
const TAKES_TOLD_KEPT: usize = 8;
// A turn can retire the old roster: up to MOST_PRESSED queued presses and one
// choice read per remote place, plus the new press being handled by the turn.
const PRESS_OUTCOME_LIMIT: usize = (line::MAX_PLACES - 1) * (MOST_PRESSED + 1) + 1;

#[derive(Debug, Default)]
struct PressOutcomes {
    kept: Vec<LiveEffect>,
    lost: bool,
    step_queue_enabled: bool,
    /// F16: bounded takes ended where nothing could be said (the host shown changed, a peer
    /// retired); each is refused, with its one notice, by `say_ended_takes`.
    ended_takes: Vec<EndedTake>,
    /// One-host mode: the presses told "isn't answering" (their words were set). Said once, so
    /// the words end after `TROUBLE_MS` though the press is still out (C36, review MUST 2), and
    /// the press's own end is then already announced. A late answer still replaces the words.
    /// The last few; nonces are never reused.
    no_answer_told: std::cell::RefCell<VecDeque<Nonce>>,
    /// One-host mode: the starts given up as the person took the offer (4.6): the one its words
    /// were about, the one still out, and those waiting. Nobody waits for that host now: how
    /// they end is not said.
    offer_taken: Vec<Nonce>,
}

/// How many presses told "isn't answering" are remembered (C36): far more than can be out.
const NO_ANSWER_KEPT: usize = 8;

/// F16 closing round: why a bounded take ("This computer" on a one-host PC) ended before it
/// went. While the host is live only its own deadline ends it (`expire_bounded_takes`); these
/// are the ways the host can stop being there to take from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TakeEnd {
    /// The host left the line's roster, or the server said it is not there.
    Gone,
    /// The host is in the roster but not live for this line.
    NotLive,
    /// The music moved to another device meanwhile.
    Elsewhere,
    /// Nobody hosts now: there is no playing queue to take.
    NoHost,
    /// This computer is the host now: the take is replaced by that.
    HostHere,
    /// The host speaks differently (its `speaks`): it cannot take part.
    Incompatible(u64),
}

#[derive(Debug)]
struct EndedTake {
    target: LivePeer,
    nonce: Nonce,
    name: String,
    end: TakeEnd,
}

impl PressOutcomes {
    fn push(&mut self, outcome: LiveEffect) {
        // Only the selected peer can also have waiting steps.
        let step_slots = if self.step_queue_enabled { MOST_WAITING_STEPS } else { 0 };
        if self.kept.len() < PRESS_OUTCOME_LIMIT + step_slots {
            self.kept.push(outcome);
        } else {
            self.lost = true;
        }
    }

    fn take(&mut self) -> Vec<LiveEffect> {
        let mut kept = std::mem::take(&mut self.kept);
        if std::mem::take(&mut self.lost) {
            kept.push(LiveEffect::PressOutcomesLost);
        }
        // One notice a press: one that was told its host isn't answering has had it, however
        // it ends after that. (Marked here, as it may be told in the turn that ends it.) One
        // given up for the offer needs none.
        for outcome in &mut kept {
            if let LiveEffect::PressRefused { nonce, announced, .. } = outcome {
                *announced |= self.told_no_answer(*nonce) || self.offer_taken.contains(nonce);
            }
        }
        kept
    }

    fn told_no_answer(&self, press: Nonce) -> bool {
        self.no_answer_told.borrow().contains(&press)
    }

    fn tell_no_answer(&self, press: Nonce) {
        let mut told = self.no_answer_told.borrow_mut();
        if told.len() == NO_ANSWER_KEPT {
            told.pop_front();
        }
        told.push_back(press);
    }
}

impl LiveDevice {
    /// Drain client press outcomes that have no ordinary wire receipt.
    ///
    /// Take these after each input or player turn, including calls that return
    /// no effects. The ordinary effects still carry wire receipts. Match them
    /// only against fresh nonces issued for your presses. A held device choice
    /// retains its own line across a close. Add, play and Continue report a
    /// local fallback here as PressRoutedHere, even when the call returns None.
    ///
    /// Wake at next_deadline_ms, call poll and drain again. A staged press
    /// without an answer or a delivery receipt can wait forever without polling.
    ///
    /// After PressOutcomesLost, settle each still-pending nonce issued before
    /// this drain as Unknown. Ignore later completions for nonces no longer
    /// pending. The marker cannot occur when draining every call and polling
    /// the deadline.
    pub fn take_press_outcomes(&mut self) -> Vec<LiveEffect> {
        self.press_outcomes.take()
    }

    fn refuse_press(&mut self, peer: Option<LivePeer>, nonce: Nonce, reason: PressRefusalReason) {
        self.record_press_refusal(peer, nonce, reason, false);
    }

    fn record_press_refusal(&mut self, peer: Option<LivePeer>, nonce: Nonce, reason: PressRefusalReason, announced: bool) {
        // C52: any press of this person's that is refused ends their run on the device it was
        // aimed at (the selected one, when it names none). A press still queued or sent is the
        // run's own business (`end_run_at`); any other was refused as it came in, wherever that
        // was decided, and ends the run there and then.
        if let Some(peer) = peer.or_else(|| self.selected_peer()).and_then(|peer| self.peer_mut(peer)) {
            if peer.holds_press(nonce) {
                peer.end_run_at(nonce);
            } else {
                peer.end_run();
                peer.last_press = None;
            }
        }
        let line = peer.map(|peer| peer.line).or_else(|| self.selection.as_ref().map(|selection| selection.line));
        self.press_outcomes.push(LiveEffect::PressRefused { peer, line, nonce, reason, announced });
    }

    fn refuse_missing_selection(&mut self, peer: Option<LivePeer>, nonce: Nonce, announced: bool) {
        let reason = if peer.is_none() && self.selection.is_none() { PressRefusalReason::NoSelection }
            else { PressRefusalReason::SelectionChanged };
        self.record_press_refusal(peer, nonce, reason, announced);
    }

    pub fn new(here: Here) -> Self {
        Self {
            here, rule: Rule::default(), session: None, newest_line: None,
            selection: None, pending: None, adoption: None, pull: None,
            loaded_pull: None, mark: None, last_mark: 0,
            mode: Mode::Steer, host: None, said: Default::default(), takes_told: Default::default(), closing: None, retired_refusals: VecDeque::new(), press_outcomes: PressOutcomes::default(), look_clock_ms: 0, applied_serial: None, player_sample: 0, player_bits: 0,
            volume_steps: false, step_credit_ms: 0, queue_versions: None,
        }
    }

    /// Enable C44 for an app that supplies measured levels and can consume receipts.
    pub fn enable_applied_volume(&mut self) {
        if !self.one_host_mode() {
            self.applied_serial.get_or_insert(0);
        }
    }

    /// The player implements its volume-key action and readback before enabling steps.
    pub fn enable_volume_steps(&mut self) {
        if !self.one_host_mode() {
            self.enable_applied_volume();
            self.volume_steps = true;
            self.press_outcomes.step_queue_enabled = true;
        }
    }

    fn applied_sample(&mut self) -> Option<u64> {
        let serial = self.applied_serial.as_mut()?;
        *serial = serial.checked_add(1)?;
        Some(*serial)
    }

    fn served_volume(&mut self, peer: LivePeer, turn: &LiveTurn<'_>) -> Option<AppliedState> {
        if !self.authorized(peer, turn) || !self.peer(peer).is_some_and(|peer| peer.applied.serving & APPLIED_VOLUME != 0) {
            return None;
        }
        let volume = turn.player.applied_volume().filter(|volume| (0.0..=1.0).contains(volume))?;
        Some(AppliedState::Volume { sample: self.applied_sample()?, volume })
    }

    /// C36: what core recorded when it said `words` (`LiveEffect::Say`): its kind, the device it
    /// is about, and a refusal's reason. Taken once; a notice with nothing recorded comes back
    /// as [`Said::plain`](crate::link::notice::Said::plain).
    /// The app takes each `Say` in order, so the oldest record with these words is its own
    /// (two notices with the same words in one batch keep their own records).
    pub fn said(&mut self, words: &str) -> crate::link::notice::Said {
        let mut said = self.said.borrow_mut();
        match said.iter().position(|said| said.words == words) {
            Some(at) => said.remove(at).expect("found"),
            None => crate::link::notice::Said::plain(words),
        }
    }

    /// Says `words` about the device `about` (named `name`), recording why (C36).
    pub(super) fn say_about(&self, words: String, about: DeviceId, name: &str, reason: Option<crate::link::notice::Reason>,
        out: &mut Vec<LiveEffect>) {
        out.push(self.say_move(words, Some(about), name, reason));
    }

    /// The `Say` for `words`, recorded with its device, name and reason (C36): every way a move
    /// can end, in either direction, goes through here.
    pub(super) fn say_move(&self, words: String, about: Option<DeviceId>, name: &str, reason: Option<crate::link::notice::Reason>) -> LiveEffect {
        let mut said = crate::link::notice::Said::plain(&words);
        said.about = about;
        said.name = name.to_owned();
        said.reason = reason;
        self.say_recorded(said)
    }

    /// "Playback has moved to another device." for a start pressed here that lost (4.7): a plain
    /// notice, timed, with no "OK" (where the music is now is on screen already), and gone once
    /// this device plays, when it is no longer true (C56 K2).
    pub(super) fn say_moved_elsewhere(&self) -> LiveEffect {
        let mut said = crate::link::notice::Said::plain(words::MOVED_ELSEWHERE);
        said.take_end = true;
        self.say_recorded(said)
    }

    fn say_recorded(&self, said: crate::link::notice::Said) -> LiveEffect {
        let effect = LiveEffect::Say(said.words.clone());
        let mut kept = self.said.borrow_mut();
        if kept.len() == SAID_KEPT {
            kept.pop_front();
        }
        kept.push_back(said);
        effect
    }

    fn say_pc_press_outcome(&self, id: AskId, name: &str, outcome: Outcome, phone_play: bool, out: &mut Vec<LiveEffect>) {
        self.say_pc_press_notice(id, name, outcome, words::pc_press_outcome(outcome, name, phone_play), out);
    }

    fn say_pc_press_notice(&self, id: AskId, name: &str, outcome: Outcome, words: String, out: &mut Vec<LiveEffect>) {
        let mut said = crate::link::notice::Said {
            words, kind: crate::link::notice::NoticeKind::Happened,
            about: Some(id.peer.device), name: name.to_owned(), reason: refused_by(outcome), in_host_view: false,
            take_end: false, plays_here: false, more: false,
        };
        said.in_host_view = self.explain_host_refusal(id.nonce, &said.words);
        out.push(LiveEffect::PressNotice(said));
    }

    /// How this device speaks: steer mode is [`SPEAKS`], one-host mode 3.
    pub fn speaks_now(&self) -> u64 {
        debug_assert!(self.mode != Mode::Steer || self.speaks() == SPEAKS);
        self.speaks()
    }

    pub fn rule(&self) -> &Rule {
        &self.rule
    }

    /// Tell the core about ordinary local/guest/automatic changes through the
    /// same Ways used by the player. The caller applies the queue claim.
    pub fn counted(&mut self, owed: crate::ways::Owed) {
        if owed.count {
            self.rule.moved();
        }
    }

    pub fn local_wait(&mut self, now_ms: u64, for_ms: u64) -> Waiting {
        self.rule.wait(now_ms, for_ms)
    }

    pub fn local_done(&mut self, waiting: Waiting) {
        self.rule.done(waiting);
    }

    pub fn player_version(&self, queue_number: u64) -> PlayerVersion {
        PlayerVersion { generation: self.rule.generation(), queue_number }
    }

    pub fn ready(&mut self, line: LineId, ready: line::Ready, now_ms: u64) -> Vec<LiveEffect> {
        let Some(own) = ready.places.find(ready.place) else { return Vec::new() };
        if self.newest_line.is_some_and(|seen| line_order(line) <= line_order(seen)) {
            return Vec::new();
        }
        let mut out = self.session.as_ref().map(|session| session.line)
            .map_or_else(Vec::new, |previous| self.close(previous, now_ms));
        self.newest_line = Some(line);
        if self.selection.as_ref().is_some_and(|selection| selection.line.account_generation != line.account_generation) {
            self.selection = None;
        }
        let own_device = own.device;
        self.retired_refusals.retain(|refusal| refusal.account_generation == line.account_generation);
        self.session = Some(Session {
            line, own: ready.place, own_device, peers: BTreeMap::new(), asks: Asks::default(),
            notice_look_after_ms: 0, sent_asks: VecDeque::new(), absolute_volume_after_ms: 0,
        });
        out.extend(self.places(line, ready.places, now_ms));
        self.host_ready(line, own_device, now_ms);
        out
    }

    pub fn close(&mut self, line: LineId, now_ms: u64) -> Vec<LiveEffect> {
        self.look_clock_ms = self.look_clock_ms.max(now_ms);
        // A close can overtake Ready on the player's queue.
        if self.newest_line.is_none_or(|seen| line_order(line) > line_order(seen)) {
            self.newest_line = Some(line);
        }
        if self.session.as_ref().is_none_or(|session| line_order(session.line) > line_order(line)) {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut retired = None;
        // F16 M3, M5: whatever state a take is in as its line closes (waiting, sent, loading,
        // loaded), it ends now, in this batch, with its one notice scoped to that line's account
        // (never shown to another after the next sign-in).
        self.closing = self.session.as_ref().map(|session| session.line);
        if let Some(session) = self.session.take() {
            retired = Some(session.line);
            for (place, peer) in session.peers {
                self.retire_peer(LivePeer { line: session.line, place, device: peer.device }, peer, &mut out);
            }
        }
        self.discard_unreachable(now_ms, &mut out);
        self.say_ended_takes(true, &mut out);
        self.closing = None;
        // A close can overtake its replacement's Ready: the line retired is the session's,
        // which is the one the host rule holds (review MUST 2).
        for closed in retired.into_iter().chain(std::iter::once(line)) {
            self.host_closed(closed, now_ms);
        }
        out
    }

    pub fn places(&mut self, line: LineId, places: PlaceList, now_ms: u64) -> Vec<LiveEffect> {
        self.look_clock_ms = self.look_clock_ms.max(now_ms);
        let Some(session) = self.session.as_mut().filter(|session| session.line == line) else {
            return Vec::new();
        };
        if places.find(session.own).is_none_or(|own| own.device != session.own_device)
            || places.as_slice().iter().any(|place| session.peers.get(&place.place).is_some_and(|old| old.device != place.device))
        {
            return self.close(line, now_ms);
        }
        let mut previous = std::mem::take(&mut session.peers);
        for place in places.as_slice().iter().filter(|place| place.place != session.own) {
            let mut peer = previous.remove(&place.place).unwrap_or_else(|| Peer::new(place));
            peer.kind = place.kind;
            peer.device_name = place.name.as_str().into();
            peer.name = if places.as_slice().iter().any(|other| other.device != place.device && other.name == place.name) {
                let detail = words::device_detail(place.kind, place.device.get());
                format!("{} ({detail})", peer.device_name)
            } else {
                peer.device_name.clone()
            };
            session.peers.insert(place.place, peer);
        }
        let mut out = Vec::new();
        for (place, peer) in previous {
            self.retire_peer(LivePeer { line, place, device: peer.device }, peer, &mut out);
        }
        self.discard_unreachable(now_ms, &mut out);
        self.say_ended_takes(false, &mut out);
        out
    }

    fn retire_peer(&mut self, target: LivePeer, mut peer: Peer, out: &mut Vec<LiveEffect>) {
        if peer.changed_press.take().is_some() {
            keep_changed_refusal(&mut self.retired_refusals, target.line, &peer, self.here);
        }
        let followers = peer.outgoing.as_ref().map(|sent| sent.id.nonce).map_or(0, |nonce|
            peer.refuse_followers(target, nonce, PressRefusalReason::SelectionChanged, &mut self.press_outcomes));
        Self::drop_waiting_for(&mut peer, Some(out), Reply::NotDelivered, &mut self.press_outcomes, target, PressRefusalReason::SelectionChanged, TakeEnd::Gone);
        for (nonce, reply, tapped) in peer.unresolved.drain(..) {
            self.resolved_press(nonce, peer.device, reply, true, tapped);
        }
        // A PC losing the line or peer does not establish whether the command ran.
        let not_delivered = self.one_host_mode() && self.here != Here::Pc;
        if let Some(sent) = peer.outgoing {
            self.unsent(sent, not_delivered, followers, out);
        }
        if let Some(look) = peer.look {
            self.unsent(look, not_delivered, 0, out);
        }
    }

    /// Drop the presses waiting for this device; a start among them is kept aside to be
    /// resolved under its own press, with `reply` (one-host mode; steer mode forgets it).
    fn drop_waiting_for(peer: &mut Peer, out: Option<&mut Vec<LiveEffect>>, reply: Reply, outcomes: &mut PressOutcomes,
        target: LivePeer, reason: PressRefusalReason, end: TakeEnd) {
        // F16: a bounded take is not one of the plain count; it ends with its own notice.
        peer.end_takes(target, end, outcomes);
        let grouped = peer.pressed.iter().any(|press| press.playback_chain().is_some());
        // A guarded Play whose host gave no answer ends as any other start does: with "isn't
        // answering" and the offer (4.6), once. It is not one of the plain count.
        let offered = |press: &Pressed| press.action.is_guarded_transport() && press.action.starts()
            && (reply == Reply::NoAnswer || outcomes.told_no_answer(press.nonce));
        let count = peer.pressed.iter().filter(|press| (grouped || !press.action.is_guarded_transport()) && !offered(press)).count();
        let announced = count > 0 && out.is_some();
        if announced && let Some(out) = out {
            out.push(LiveEffect::Say(words::steering_presses_dropped(&peer.name, count)));
        }
        for press in peer.pressed.drain(..) {
            // A guarded PC control still waiting on a Full never went out. Its
            // typed refusal supplies the cause and is its only terminal notice.
            let guarded = press.action.is_guarded_transport();
            let offered = guarded && press.action.starts() && reply == Reply::NoAnswer;
            outcomes.push(peer_press_refused(target, press.nonce, reason, announced && !offered && (grouped || !guarded)));
            if press.action.starts() && (!guarded || offered) {
                peer.unresolved.push((press.nonce, reply, press.action.tapped()));
            }
        }
    }

    fn discard_unreachable(&mut self, now_ms: u64, out: &mut Vec<LiveEffect>) {
        if self.pending.as_ref().is_some_and(|work| self.peer(work.id.peer).is_none())
            && let Some(work) = self.pending.take()
        {
            self.rule.refuse(work.reservation);
        }
        if self.adoption.as_ref().is_some_and(|work| self.peer(work.id.peer).is_none())
            && let Some(adoption) = self.adoption.take()
        {
            self.rule.done(adoption.waiting);
        }
        if self.pull.as_ref().is_some_and(|pull| self.peer(pull.id.peer).is_none())
            && let Some(pull) = self.pull.take()
        {
            self.say_take_end(pull.take(), None, Self::pull_never_came(&pull.name, pull.wait_until.is_some(), true),
                pull.id.peer.device, &pull.name, crate::link::notice::Reason::server("device-gone"), out);
        }
        if self.loaded_pull.as_ref().is_some_and(|pull| self.peer(pull.pull.id.peer).is_none())
            && let Some(pull) = self.loaded_pull.take()
        {
            self.rule.done(pull.waiting);
            self.say_take_as(TakeSaid::Other, pull.pull.take(), None, words::pull_line_lost(&pull.pull.name), pull.pull.id.peer.device,
                &pull.pull.name, crate::link::notice::Reason::server("line-lost"), out);
        }
        if self.mark.as_ref().is_some_and(|mark| self.peer(mark.handoff.id().peer).is_none())
            && let Some(mark) = self.mark.take()
        {
            self.abort_mark(mark, Why::Changed, None, out);
        }
        if self.one_host_mode() {
            self.sync_selection();
            return;
        }
        self.expire_selection(now_ms, out);
        let current = self.selected_peer().and_then(|id| self.peer(id).map(|peer| (id.line, peer.name.clone())));
        if let Some(selection) = self.selection.as_mut() {
            if let Some((line, name)) = current {
                selection.line = line;
                selection.lost_ms = None;
                selection.name = name;
            } else {
                selection.lost_ms.get_or_insert(now_ms);
            }
        }
    }

    fn peer(&self, id: LivePeer) -> Option<&Peer> {
        self.session.as_ref().filter(|session| session.line == id.line)?
            .peers.get(&id.place).filter(|peer| peer.device == id.device)
    }

    fn peer_mut(&mut self, id: LivePeer) -> Option<&mut Peer> {
        self.peer_with_outcomes(id).map(|(peer, _)| peer)
    }

    fn peer_with_outcomes(&mut self, id: LivePeer) -> Option<(&mut Peer, &mut PressOutcomes)> {
        let peer = self.session.as_mut().filter(|session| session.line == id.line)?
            .peers.get_mut(&id.place).filter(|peer| peer.device == id.device)?;
        Some((peer, &mut self.press_outcomes))
    }

    fn authorized(&self, id: LivePeer, turn: &LiveTurn<'_>) -> bool {
        self.peer(id).is_some() && (turn.authorized)(id, turn.now_ms)
    }

    pub fn selected_peer(&self) -> Option<LivePeer> {
        let selection = self.selection.as_ref()?;
        let session = self.session.as_ref()?;
        if selection.line.account_generation != session.line.account_generation {
            return None;
        }
        session.peers.iter().find(|(_, peer)| peer.device == selection.device)
            .map(|(place, peer)| LivePeer { line: session.line, place: *place, device: peer.device })
    }

    pub fn steering(&self) -> Option<&str> {
        self.selection.as_ref().map(|selection| selection.name.as_str())
    }

    pub fn play_here_pending(&self) -> bool {
        self.selected_peer().and_then(|target| self.peer(target)).is_some_and(|peer|
            peer.pressed.iter().any(|press| matches!(press.action, PressAction::PlayHere { .. })))
    }

    pub fn transport_waiting_for_full(&self) -> bool {
        self.selected_peer().and_then(|target| self.peer(target)).is_some_and(|peer|
            peer.pressed.iter().any(|press| matches!(press.action, PressAction::AfterFull(_))))
    }

    pub fn steering_words(&self, view: Option<&RemoteView>, now_ms: u64, authorized: &dyn Fn(LivePeer, u64) -> bool) -> SteeringWords {
        self.steering_words_with_summary(view, false, now_ms, authorized)
    }

    pub fn steering_presentation(&self, view: Option<&RemoteView>, now_ms: u64, authorized: &dyn Fn(LivePeer, u64) -> bool) -> (Option<SteeringSummary>, SteeringWords) {
        let summary = self.steering_summary(now_ms, authorized);
        let words = self.steering_words_with_summary(view, summary.is_some(), now_ms, authorized);
        (summary, words)
    }

    fn steering_words_with_summary(&self, view: Option<&RemoteView>, summarized: bool, now_ms: u64, authorized: &dyn Fn(LivePeer, u64) -> bool) -> SteeringWords {
        if self.selection.is_none() {
            return SteeringWords::default();
        }
        if !self.selected_peer().is_some_and(|peer| authorized(peer, now_ms)) {
            return SteeringWords { status: words::NOT_HERE, ..SteeringWords::default() };
        }
        let press_waiting = self.selected_peer().map_or_else(PressWaiting::default, |peer|
            self.press_waiting(peer, now_ms, authorized));
        let looking = !summarized && view.is_none_or(|view| view.stale);
        let waiting = if looking { words::LOOKING_FOR_IT } else { press_waiting.words() };
        SteeringWords {
            status: if looking { words::LOOKING_FOR_IT } else { "" },
            play_here: if self.play_here_pending() { waiting } else { "" },
            transport: if looking && self.transport_waiting_for_full() { words::LOOKING_FOR_IT } else { "" },
            press_waiting,
        }
    }

    /// Negotiated volume has its own evidence, even while track details are owed.
    pub fn steering_volume(&self, now_ms: u64, authorized: &dyn Fn(LivePeer, u64) -> bool) -> Option<(f64, bool)> {
        let id = self.selected_peer().filter(|id| authorized(*id, now_ms))?;
        let peer = self.peer(id)?;
        let level = peer.applied.level?;
        let can_set = self.fresh_selected(now_ms, authorized).map_or(peer.applied.can_set, |heard| heard.state.can_set_volume);
        Some((level, can_set))
    }

    /// Whether the selected player's newest state lets its volume be set (C58). While its Full is
    /// owed, `view()` marks the last Full stale and unable to take a volume; the newest state
    /// still says, and a volume press is judged on that state, not on the Full.
    /// Whether the selected player's newest state, heard within [`FRESH_MS`], lets its volume
    /// be set. C58: a state the player pushed (a notice, after a press carried out there) lets
    /// the heard state go until the next answer; its own word counts then, so the volume
    /// control is not lost for the window.
    pub fn fresh_can_set_volume(&self, now_ms: u64, authorized: &dyn Fn(LivePeer, u64) -> bool) -> Option<bool> {
        let heard = self.fresh_selected(now_ms, authorized)
            .map(|heard| (state_order(heard.state.against), heard.state.can_set_volume));
        let pushed = self.selected_peer().filter(|peer| authorized(*peer, now_ms))
            .and_then(|peer| self.peer(peer)?.display.as_ref())
            .filter(|display| now_ms.checked_sub(display.since_ms).is_some_and(|age| age < FRESH_MS))
            .map(|display| (state_order(display.against), display.can_set_volume));
        match (heard, pushed) {
            (Some(heard), Some(pushed)) if pushed.0 > heard.0 => Some(pushed.1),
            (Some(heard), _) => Some(heard.1),
            (None, pushed) => pushed.map(|(_, can_set)| can_set),
        }
    }

    /// The latest absolute target for another key press. The rendered slider
    /// still shows the measured level on peers that return measurements.
    pub fn volume_key_base(&self, now_ms: u64, authorized: &dyn Fn(LivePeer, u64) -> bool) -> Option<f64> {
        let target = self.selected_peer().filter(|target| authorized(*target, now_ms))?;
        let peer = self.peer(target)?;
        let target_level = |command: &Command| match command {
            Command::Volume { to } => Some(*to),
            _ => None,
        };
        peer.pressed.iter().rev()
            .filter(|press| now_ms < press.until_ms)
            .find_map(|press| press.action.command().and_then(target_level))
            .or_else(|| peer.outgoing.as_ref().filter(|sent| now_ms < sent.until_ms)
                .and_then(|sent| sent.projection.as_ref())
                .and_then(|(command, _)| target_level(command)))
            .or(peer.applied.level)
            .or(peer.last_volume)
    }

    /// The absolute slider target stays visible while this particular press is pending.
    pub fn pending_absolute_volume(&self, id: LivePeer, nonce: Nonce, now_ms: u64, authorized: &dyn Fn(LivePeer, u64) -> bool) -> Option<f64> {
        if self.selected_peer() != Some(id) || !authorized(id, now_ms) {
            return None;
        }
        let peer = self.peer(id)?;
        let command = peer.pressed.iter().find(|press| press.nonce == nonce && now_ms < press.until_ms)
            .and_then(|press| press.action.command())
            .or_else(|| peer.outgoing.as_ref().filter(|sent| sent.id.nonce == nonce && now_ms < sent.until_ms)
                .and_then(|sent| sent.projection.as_ref()).map(|(command, _)| command));
        match command {
            Some(Command::Volume { to }) => Some(*to),
            _ => None,
        }
    }

    /// A waiting press belongs to its peer even while the Full is missing.
    pub fn press_waiting(&self, id: LivePeer, now_ms: u64, authorized: &dyn Fn(LivePeer, u64) -> bool) -> PressWaiting {
        if !authorized(id, now_ms) { return PressWaiting::default(); }
        self.peer(id).map_or_else(PressWaiting::default, |peer| peer.press_waiting(now_ms))
    }

    /// Show the last full view greyed out while current evidence is missing.
    /// Use the same current-roster check as the player turn.
    pub fn view(&self, now_ms: u64, authorized: &dyn Fn(LivePeer, u64) -> bool) -> Option<RemoteView> {
        let mut view = self.selection.as_ref()?.last_view.clone()?;
        view.stale = self.fresh_selected(now_ms, authorized).is_none_or(|heard|
            heard.view.as_ref().is_none_or(|fresh| fresh.peer != view.peer || fresh.against != view.against)
        );
        if let Some(id) = self.selected_peer().filter(|id| *id == view.peer && authorized(*id, now_ms))
            && let Some(peer) = self.peer(id)
        {
            if let Some(volume) = peer.applied.level {
                view.player.full.volume = volume;
            }
            let same_player = |against: Against| against.queue_number == view.against.queue_number
                && against.at.generation == view.against.at.generation;
            view.pending = peer.confirming.is_some_and(same_player);
            if let Some(sent) = &peer.outgoing
                && let Some((command, against)) = &sent.projection
                && same_player(*against) && now_ms < sent.until_ms && !sent.await_volume
            {
                view.project(command, sent.sent_ms);
            }
            for press in &peer.pressed {
                if let Some(command) = press.action.command()
                    && now_ms < press.until_ms && !press.await_volume && press.original.is_none_or(|against|
                    against.queue_number == view.against.queue_number && against.at.generation == view.against.at.generation)
                {
                    view.project(command, press.pressed_ms);
                }
            }
        }
        if view.stale {
            view.confirmed_playing = false;
            view.player.playing = false;
            view.can_set_volume = false;
        }
        Some(view)
    }

    fn steering_summary(&self, now_ms: u64, authorized: &dyn Fn(LivePeer, u64) -> bool) -> Option<SteeringSummary> {
        if self.one_host_mode() {
            return None;
        }
        let id = self.selected_peer().filter(|id| authorized(*id, now_ms))?;
        let peer = self.peer(id)?;
        let display = peer.display.as_ref()?;
        if self.fresh_selected(now_ms, authorized).is_some_and(|heard|
            heard.view.is_some() && state_order(heard.state.against) >= state_order(display.against))
        {
            return None;
        }
        now_ms.checked_sub(display.since_ms).is_some_and(|age| age < FRESH_MS).then(|| SteeringSummary {
            entry: peer.observed_song(display.against, now_ms).map(str::to_owned),
            ..display.summary.clone()
        })
    }

    /// The selected peer's completed command-to-Full intervals, oldest first, on this line.
    pub fn steering_full_delays(&self) -> Option<(&str, &VecDeque<SteeringFullDelay>)> {
        if self.one_host_mode() {
            return None;
        }
        let peer = self.peer(self.selected_peer()?)?;
        Some((&peer.name, &peer.full_delays))
    }

    /// During the stale-view grace period, a car toggle shows Play and takes
    /// over locally. The underlying selection still handles remote-only presses.
    pub fn routing(&self, now_ms: u64, friend_jam: bool, authorized: &dyn Fn(LivePeer, u64) -> bool) -> PhoneRouting {
        let playing = self.fresh_selected(now_ms, authorized).is_some_and(|heard| heard.state.playing);
        PhoneRouting::new(self.selection.is_some(), friend_jam, playing)
    }

    fn fresh_selected(&self, now_ms: u64, authorized: &dyn Fn(LivePeer, u64) -> bool) -> Option<&Heard> {
        let peer = self.selected_peer()?;
        let heard = self.peer(peer)?.state.as_ref()?;
        (authorized(peer, now_ms) && heard.fresh(now_ms) && heard.state.speaks == self.speaks()).then_some(heard)
    }

    /// Repaint when the first eligible press on a peer reaches the grace period.
    pub fn press_waiting_deadline_ms(&self, now_ms: u64) -> Option<u64> {
        self.session.iter().flat_map(|session| session.peers.values())
            .filter_map(Peer::waiting_words_at).filter(|at| *at > now_ms).min()
    }

    /// Rebuild the presentation and routing snapshot when the evidence ages out.
    pub fn presentation_deadline_ms(&self, now_ms: u64) -> Option<u64> {
        self.session.iter().flat_map(|session| session.peers.values())
            .filter_map(|peer| peer.state.as_ref())
            .map(|heard| heard.since_ms.saturating_add(FRESH_MS))
            .filter(|deadline| *deadline > now_ms)
            .chain(self.press_waiting_deadline_ms(now_ms))
            .min()
    }

    pub fn rows(&self, now_ms: u64, authorized: &dyn Fn(LivePeer, u64) -> bool) -> Vec<LiveRow> {
        let Some(session) = &self.session else { return Vec::new() };
        let selected = self.selected_peer();
        let summary = self.steering_summary(now_ms, authorized);
        session.peers.iter().map(|(place, peer)| {
            let id = LivePeer { line: session.line, place: *place, device: peer.device };
            let live = authorized(id, now_ms);
            let summary = summary.as_ref().filter(|summary| live && summary.peer == id);
            let fresh = peer.state.as_ref().filter(|heard| live && heard.fresh(now_ms));
            let update = fresh.filter(|heard| heard.state.speaks != self.speaks())
                .map_or_else(String::new, |heard| words::update_to_control(&peer.name, heard.state.speaks, self.here, false));
            let display = summary.and(peer.display.as_ref());
            // A late reply can still be within the freshness window after a bare Busy.
            let fresh = fresh.filter(|heard| display.is_none_or(|display| {
                let (generation, queue, _) = state_order(heard.state.against);
                let (known_generation, known_queue, _) = state_order(display.against);
                (generation, queue) >= (known_generation, known_queue)
            }));
            let described = fresh.map(|heard| (heard.state.against, heard.state.playing))
                .or_else(|| summary.map(|summary| (summary.against, summary.playing)));
            let sound = |version| (selected == Some(id)).then(|| peer.observed_sound(version, now_ms)).flatten();
            let waiting = self.press_waiting(id, now_ms, authorized);
            let playing = described.is_some_and(|(version, playing)|
                sound(version).map_or(playing, |sample| sample.status.play_wanted(playing)));
            LiveRow {
                peer: id,
                name: peer.device_name.clone(),
                about: if waiting.show_words { waiting.words().into() }
                else if let Some(heard) = fresh {
                    let state = &heard.state;
                    (!state.busy && state.steering.is_empty()).then(||
                        sound(state.against).map(|sample| sample.status.about(&state.title))).flatten()
                        .unwrap_or_else(|| words::live_about(state, now_ms.saturating_sub(heard.since_ms) / 1_000))
                } else if let Some(summary) = summary {
                    sound(summary.against).map(|sample| sample.status.about(&summary.title)).unwrap_or_else(|| summary.about())
                } else if live {
                    words::LOOKING_FOR_IT.into()
                } else {
                    words::NOT_HERE.into()
                },
                ready: fresh.is_some_and(|heard| heard.state.speaks == self.speaks()),
                playing: waiting.playing.unwrap_or(playing),
                update,
            }
        }).collect()
    }

    pub fn steer(&mut self, peer: LivePeer, turn: &LiveTurn<'_>) -> bool {
        self.try_steer(peer, turn).is_ok()
    }

    fn try_steer(&mut self, peer: LivePeer, turn: &LiveTurn<'_>) -> Result<(), PressRefusalReason> {
        self.look_clock_ms = self.look_clock_ms.max(turn.now_ms);
        // One-host mode: no tap sets what is shown (4.4).
        if self.one_host_mode() {
            return Err(PressRefusalReason::RouteUnavailable);
        }
        if !self.authorized(peer, turn) {
            return Err(PressRefusalReason::SelectionChanged);
        }
        let target = self.peer(peer).ok_or(PressRefusalReason::SelectionChanged)?;
        if target.state.as_ref().is_some_and(|heard| heard.state.speaks != self.speaks()) {
            return Err(PressRefusalReason::IncompatiblePeer);
        }
        let selection = Selection {
            line: peer.line, device: peer.device,
            name: target.name.clone(), lost_ms: None,
            last_view: target.state.as_ref().and_then(|heard| heard.view.clone()),
        };
        if self.selected_peer() != Some(peer) {
            self.let_go();
        }
        self.selection = Some(selection);
        self.release_unselected();
        Ok(())
    }

    pub fn let_go(&mut self) {
        if let Some(target) = self.selected_peer()
            && let Some((peer, outcomes)) = self.peer_with_outcomes(target)
        {
            for press in peer.pressed.drain(..) {
                // F16: a bounded take is replaced by the later choice that let go, not refused.
                let reason = if press.action.take_wait_until().is_some() { PressRefusalReason::Superseded } else { PressRefusalReason::LetGo };
                outcomes.push(peer_press_refused(target, press.nonce, reason, false));
            }
        }
        // One-host mode: what is shown is the word's, not this device's to let go of.
        if !self.one_host_mode() {
            self.selection = None;
        }
        self.release_unselected();
    }

    /// Call immediately before the ordinary local start. Remote still uses
    /// the named handler, even if the line is down. Count fallback once, only
    /// if this call actually detached the target.
    pub fn phone_takeover(&mut self, decision: PhoneDecision) -> Option<(String, bool)> {
        if self.one_host_mode() || !matches!(decision.action(), PhoneAction::TakeOver | PhoneAction::TakeOverAndCountFallback) {
            return None;
        }
        let name = self.steering()?.to_owned();
        self.let_go();
        Some((words::phone_took_control(&name), decision.action() == PhoneAction::TakeOverAndCountFallback))
    }

    fn catch_up(&mut self, turn: &mut LiveTurn<'_>) {
        if turn.player.catch_up() {
            self.rule.moved();
        }
        if self.one_host_mode() && self.here == Here::Pc
            && let Some(revision) = turn.player.queue_revision()
        {
            let mut generation = self.rule.generation();
            match self.queue_versions.as_mut() {
                Some(versions) if versions.revision == revision => versions.observed = generation,
                previous => {
                    // Some automatic queue edits have no separate Ways event.
                    if previous.is_some_and(|versions| versions.observed == generation) {
                        self.rule.moved();
                        generation = self.rule.generation();
                    }
                    self.queue_versions = Some(QueueVersions { revision, first: generation, observed: generation });
                }
            }
        }
    }

    /// Accept an older PC transport press only for the current entry in the
    /// unchanged queue. Admission and final apply use the ordinary generation
    /// fence from here on, so a subsequent edit still refuses the press.
    fn pc_transport_version(&self, id: AskId, command: &Command, mut against: Against) -> Against {
        if self.one_host_mode() && self.here == Here::Pc
            && matches!(command, Command::Next | Command::Play | Command::Pause)
            && self.peer(id.peer).is_some_and(|peer| peer.kind == DeviceKind::Pc)
            && let Some(versions) = &self.queue_versions
            && (versions.first..versions.observed).contains(&against.at.generation)
        {
            against.at.generation = versions.observed;
        }
        against
    }

    fn state(&self, want: Want, turn: &LiveTurn<'_>) -> LiveState {
        let facts = turn.player.facts();
        let brief = turn.player.brief();
        LiveState {
            speaks: self.speaks(),
            against: Against {
                at: At { generation: self.rule.generation(), minute: minute(turn.now_ms) },
                queue_number: facts.queue_number,
            },
            busy: self.rule.busy(turn.now_ms) || self.mark.is_some(),
            playing: facts.sounding_queue == Some(facts.queue_number) && facts.playing,
            title: brief.title,
            artist: brief.artist,
            // One-host mode keeps the key an old reader requires, always empty (5.3).
            steering: if self.one_host_mode() { String::new() } else { self.steering().unwrap_or_default().into() },
            can_set_volume: facts.can_set_volume,
            full: (want == Want::Full).then(|| turn.player.full()),
            queue: (want == Want::Queue).then(|| turn.player.handed()),
            can_start: self.one_host_mode().then(|| turn.player.can_start()),
            intends: self.one_host_mode().then_some(facts.playing),
            clock: self.one_host_mode().then_some(turn.now_ms),
            applied: None,
            player_applied: None,
        }
    }

    pub fn publish(&mut self, target: LivePeer, nonce: Nonce, want: Want, turn: &mut LiveTurn<'_>) -> Option<LiveEffect> {
        if want == Want::Queue || !self.authorized(target, turn) {
            return None;
        }
        self.catch_up(turn);
        let mut state = self.state(want, turn);
        if want == Want::Brief {
            state.applied = self.served_volume(target, turn);
            state.player_applied = self.serve_player_facts(target, PLAYER_BITS, turn);
        }
        let payload = state.payload().or_else(|| {
            state.player_applied.take()?;
            state.payload()
        })?;
        let packet = send(target, nonce, PeerKind::State, None, payload);
        self.peer_mut(target)?.sent_player_facts(state.player_applied.as_ref(), turn.now_ms);
        Some(packet)
    }

    /// Sends a like hint to an authorised peer on the current line (C70).
    pub fn send_like_hint(&self, target: LivePeer, nonce: Nonce, hint: &LikeHint, turn: &LiveTurn<'_>) -> Option<LiveEffect> {
        if !self.authorized(target, turn) {
            return None;
        }
        Some(send(target, nonce, PeerKind::State, None, hint.payload()?))
    }

    /// Sends a playlist hint to an authorised peer on the current line (C72).
    pub fn send_playlist_hint(&self, target: LivePeer, nonce: Nonce, hint: &PlaylistHint, turn: &LiveTurn<'_>) -> Option<LiveEffect> {
        if !self.authorized(target, turn) {
            return None;
        }
        Some(send(target, nonce, PeerKind::State, None, hint.payload()?))
    }

    pub fn receive(&mut self, marked: MarkedPeer, turn: &mut LiveTurn<'_>) -> Vec<LiveEffect> {
        self.look_clock_ms = self.look_clock_ms.max(turn.now_ms);
        let MarkedPeer { line, frame, decoded } = marked;
        let peer = LivePeer { line, place: frame.from, device: frame.device };
        if !self.authorized(peer, turn) {
            return Vec::new();
        }
        let id = |number| AskId { peer, number, nonce: frame.nonce };
        // Steer mode reads a state exactly as it always has: one-host mode's members are not its.
        let steer = !self.one_host_mode();
        let plain = |state: Option<LiveState>| state.map(|state| if steer { LiveState { can_start: None, intends: None, clock: None, ..state } } else { state });
        let decoded = match decoded {
            PeerPayload::Answer(answer, state) => PeerPayload::Answer(answer, plain(state)),
            PeerPayload::State(state) => PeerPayload::State(plain(state)),
            other => other,
        };
        let out = match (decoded, frame.number) {
            (PeerPayload::Ask(ask), Some(number)) => self.receive_ask(id(number), frame, ask, turn),
            (PeerPayload::Answer(answer, state), Some(number)) => {
                // `done` and `not_host` are one-host words: steer mode reads them as it always
                // has, as an answer it cannot read.
                let (answer, state) = if !self.one_host_mode() && matches!(answer, Some(LiveAnswer::Done | LiveAnswer::Refused(Why::NotHost | Why::Empty))) {
                    (None, None)
                } else {
                    (answer, state)
                };
                self.receive_answer(id(number), answer, state, turn)
            }
            (PeerPayload::State(state), None) => {
                if let Some(state) = state.filter(|state| state.queue.is_none()) {
                    if let Some(theirs) = state.clock && let Some(peer) = self.peer_mut(peer) {
                        peer.clock = Some(press_age::ClockAhead::news(peer.clock, theirs, turn.now_ms));
                    }
                    if state.is_sound_notice() {
                        if state.full.is_none() && self.peer(peer).is_some_and(|peer| peer.applied.confirmed_bit(APPLIED_SOUND)) {
                            self.observe_player_facts(peer, &state, false, turn);
                        }
                    } else {
                        if state.full.is_none() {
                            self.observe_player_facts(peer, &state, true, turn);
                        }
                        self.notice_state(peer, &state, turn.now_ms);
                    }
                }
                Vec::new()
            }
            (PeerPayload::Like(hint), None) => vec![LiveEffect::LikeHint { peer, hint }],
            (PeerPayload::Playlist(hint), None) => vec![LiveEffect::PlaylistHint { peer, hint }],
            _ => Vec::new(),
        };
        self.resolve_dropped();
        out
    }

    fn receive_ask(&mut self, id: AskId, frame: FromPeer, ask: Option<AskRead>, turn: &mut LiveTurn<'_>) -> Vec<LiveEffect> {
        let Some(session) = self.session.as_mut() else { return Vec::new() };
        let can_judge = session.asks.allow(turn.now_ms);
        let Some(peer) = self.peer_mut(id.peer) else { return Vec::new() };
        let read = matches!(ask, Some(AskRead { ask: LiveAsk::Look(_), .. }));
        let window = if read { &mut peer.incoming_reads } else { &mut peer.incoming };
        match window.see(id.number, frame) {
            SeenAsk::Answer(answer) if can_judge => return vec![answer_to(id, answer)],
            SeenAsk::OldOrDifferent if can_judge => {
                return LiveAnswer::Refused(Why::Invalid).payload().map(|answer| answer_to(id, answer)).into_iter().collect();
            }
            SeenAsk::Pending | SeenAsk::Answer(_) | SeenAsk::OldOrDifferent => return Vec::new(),
            SeenAsk::New => {}
        }
        if !can_judge {
            if let Some(payload) = LiveAnswer::Refused(Why::Busy).payload() {
                window.answer(id.number, id.nonce, payload);
            }
            return Vec::new();
        }
        let mut out = Vec::new();
        if !read {
            self.expire_work(turn, &mut out);
            if self.mark.as_ref().is_some_and(|mark| matches!(&mark.handoff, Handoff::Pull(work) if work.id.peer == id.peer))
                && let Some(mark) = self.mark.take()
            {
                self.abort_mark(mark, Why::Changed, Some(turn), &mut out);
            }
        }
        let Some(AskRead { ask, speaks, offer, until }) = ask else {
            self.reply(id, LiveAnswer::Refused(Why::Invalid), &mut out);
            return out;
        };
        match ask {
            LiveAsk::Look(want) => {
                self.catch_up(turn);
                let want = if want == Want::Queue && (speaks != self.speaks() || self.selection.is_some()) { Want::Brief } else { want };
                let mut state = self.state(want, turn);
                let mut serving = 0;
                if want == Want::Full && speaks == self.speaks() && offer != 0 && self.authorized(id.peer, turn) {
                    let mut legacy = 0;
                    if speaks == SPEAKS && self.applied_serial.is_some() {
                        if turn.player.applied_volume().is_some_and(|volume| (0.0..=1.0).contains(&volume)) {
                            legacy |= APPLIED_VOLUME;
                        }
                        if self.volume_steps {
                            legacy |= APPLIED_STEPS;
                        }
                    }
                    let player = offer & self.enabled_player_bits();
                    legacy &= offer;
                    if legacy != 0 && let Some(sample) = self.applied_sample() {
                        state.applied = Some(AppliedState::Confirmed { mask: legacy | player, sample });
                        serving |= legacy;
                    }
                    if player != 0 {
                        state.player_applied = self.make_player_facts(player, Some(serving | player), None, turn);
                        if state.player_applied.is_some() {
                            serving |= player;
                        } else if let Some(AppliedState::Confirmed { mask, .. }) = &mut state.applied {
                            *mask = serving;
                        }
                    }
                }
                if want == Want::Full && state.applied.is_none() && state.player_applied.is_none() {
                    state.applied = self.served_volume(id.peer, turn);
                }
                if want == Want::Full && serving == 0 {
                    state.player_applied = self.serve_player_facts(id.peer, PLAYER_BITS, turn);
                }
                let mut payload = state.payload();
                if payload.is_none() && state.player_applied.take().is_some() {
                    serving &= LEGACY_BITS;
                    if let Some(AppliedState::Confirmed { mask, .. }) = &mut state.applied {
                        *mask = serving;
                    }
                    payload = state.payload();
                }
                let confirmed = if payload.is_some() { serving } else { 0 };
                let answer = payload.or_else(|| LiveAnswer::Refused(Why::Cannot).payload());
                if let Some(answer) = answer
                    && let Some(peer) = self.peer_mut(id.peer)
                    && peer.incoming_reads.answer(id.number, id.nonce, answer.clone())
                {
                    peer.applied.serving |= confirmed;
                    peer.sent_player_facts(state.player_applied.as_ref(), turn.now_ms);
                    out.push(answer_to(id, answer));
                }
            }
            LiveAsk::Do { mut command, mut against } => {
                if speaks != self.speaks() {
                    self.reply(id, LiveAnswer::Refused(Why::Invalid), &mut out);
                    return out;
                }
                if let Command::Adopt(adopt) | Command::PlayThis(adopt) = &mut command
                    && self.peer(id.peer).is_none_or(|peer| peer.applied.serving & APPLIED_LIST == 0)
                {
                    adopt.list = None;
                }
                if matches!(command, Command::VolumeStep { .. })
                    && self.peer(id.peer).is_none_or(|peer| peer.applied.serving & APPLIED_STEPS == 0)
                {
                    self.reply(id, LiveAnswer::Refused(Why::Invalid), &mut out);
                    return out;
                }
                if self.one_host_mode() && command == Command::Moved {
                    // `moved` pauses nothing in one-host mode (5.3): the word stops the giver.
                    self.reply(id, LiveAnswer::Done, &mut out);
                    return out;
                }
                if self.one_host_mode() {
                    // Checked here and nowhere later: a list that arrived in time may take its
                    // own time to be looked up.
                    if let Err(why) = press_age::arrived(until, turn.now_ms) {
                        self.reply(id, LiveAnswer::Refused(why), &mut out);
                        return out;
                    }
                    // The minute it quotes is that of the state it was made on, which may
                    // rightly be 45 seconds old, and says nothing of the press.
                    against.at.minute = minute(turn.now_ms);
                }
                if let Err(why) = self.host_admit(&command, id.peer.device) {
                    self.reply(id, LiveAnswer::Refused(why), &mut out);
                    return out;
                }
                self.catch_up(turn);
                if self.mark.is_some() {
                    self.reply(id, LiveAnswer::Refused(Why::Busy), &mut out);
                    return out;
                }
                let against = self.pc_transport_version(id, &command, against);
                match self.check_player(&command, against, turn.player.facts())
                    .and_then(|()| {
                        let now = turn.now_ms;
                        if command.is_volume_step() {
                            self.rule.admit_relative_volume(against.at, minute(now), now)
                        } else {
                            self.rule.admit(against.at, minute(now), now)
                        }
                    })
                {
                    Ok(reservation) => {
                        out.push(LiveEffect::Work { id, command: Self::for_the_lookup(&command) });
                        let admitted_ms = turn.now_ms;
                        self.pending = Some(Work { id, against, command, reservation, until_ms: turn.now_ms.saturating_add(OPEN_MS), admitted_ms });
                    }
                    Err(why) => self.reply(id, LiveAnswer::Refused(why), &mut out),
                }
            }
        }
        out
    }

    fn check_player(&self, command: &Command, against: Against, facts: LiveFacts) -> Result<(), Why> {
        if !command.is_volume_step() && against.queue_number != facts.queue_number {
            Err(Why::Changed)
        // (In one-host mode the selection is the host followed, and the fence decides.)
        } else if (self.selection.is_some() && !self.one_host_mode()) || !facts.accepts_control
            || (command.is_volume() && !facts.can_set_volume)
        {
            Err(Why::Cannot)
        } else {
            Ok(())
        }
    }

    fn cache_reply(&mut self, id: AskId, answer: Payload, out: &mut Vec<LiveEffect>) -> bool {
        if self.peer_mut(id.peer).is_some_and(|peer| peer.incoming.answer(id.number, id.nonce, answer.clone())) {
            out.push(answer_to(id, answer));
            return true;
        }
        false
    }

    fn reply(&mut self, id: AskId, answer: LiveAnswer, out: &mut Vec<LiveEffect>) {
        if let Some(payload) = answer.payload() {
            self.cache_reply(id, payload, out);
        }
    }

    fn reply_with_state(&mut self, id: AskId, answer: LiveAnswer, turn: &LiveTurn<'_>, out: &mut Vec<LiveEffect>) {
        let mut state = self.state(Want::Brief, turn);
        let bits = if matches!(answer, LiveAnswer::Refused(_)) { APPLIED_MUTE } else { PLAYER_BITS };
        state.player_applied = self.serve_player_facts(id.peer, bits, turn);
        self.reply_sample(id, answer, state, turn.now_ms, out);
    }

    fn reply_sample(&mut self, id: AskId, answer: LiveAnswer, mut state: LiveState, now_ms: u64, out: &mut Vec<LiveEffect>) {
        let mut payload = answer.encode(Some(&state));
        if state.player_applied.is_some() && payload.as_ref().is_none_or(|payload|
            payload.bytes().len() > crate::link::message::MOST_BRIEF)
        {
            state.player_applied = None;
            payload = answer.encode(Some(&state));
        }
        if let Some(payload) = payload && self.cache_reply(id, payload, out)
            && let Some(peer) = self.peer_mut(id.peer)
        {
            peer.sent_player_facts(state.player_applied.as_ref(), now_ms);
        }
    }

    fn still_pending(&self, id: AskId, turn: &LiveTurn<'_>) -> bool {
        self.authorized(id.peer, turn) &&
            self.peer(id.peer).is_some_and(|peer| peer.incoming.pending(id.number, id.nonce))
    }

    /// The app's song lookup lane is occupied. Release this exact work
    /// with a Busy result, without treating an unsearched library as empty.
    pub fn lookup_busy(&mut self, id: AskId, turn: &LiveTurn<'_>) -> Vec<LiveEffect> {
        let mut out = Vec::new();
        if let Some(work) = self.pending.take_if(|work| work.id == id) {
            self.rule.refuse(work.reservation);
            if self.still_pending(id, turn) {
                self.reply(id, LiveAnswer::Refused(Why::Busy), &mut out);
            }
        } else if self.pull.take_if(|pull| pull.id == id).is_some() && self.authorized(id.peer, turn) {
            out.push(LiveEffect::Say(words::outcome(Outcome::Refused(Why::Busy), self.here.this())));
        }
        out
    }

    pub fn finish(&mut self, id: AskId, library: &dyn Library, found: &[String], turn: &mut LiveTurn<'_>) -> Vec<LiveEffect> {
        if self.pending.as_ref().is_none_or(|work| work.id != id) {
            return Vec::new();
        }
        let Some(work) = self.pending.take() else { return Vec::new() };
        let mut out = Vec::new();
        if !self.still_pending(id, turn) {
            self.rule.refuse(work.reservation);
            return out;
        }
        self.catch_up(turn);
        let facts = turn.player.facts();
        if let Err(why) = self.host_admit(&work.command, id.peer.device) {
            // The final apply asks the newest word again (4.5).
            self.rule.refuse(work.reservation);
            self.reply(id, LiveAnswer::Refused(why), &mut out);
            return out;
        }
        if self.rule.local_busy(turn.now_ms) {
            self.rule.refuse(work.reservation);
            self.reply(id, LiveAnswer::Refused(Why::Busy), &mut out);
            return out;
        }
        let carrying = match self.check_player(&work.command, work.against, facts).and_then(|()|
            self.rule.finish(work.reservation, work.against.at, minute(turn.now_ms), turn.now_ms, self.still_pending(id, turn))
        ) {
            Ok(carrying) => carrying,
            Err(why) => {
                self.rule.refuse(work.reservation);
                self.reply(id, LiveAnswer::Refused(why), &mut out);
                return out;
            }
        };
        if self.one_host_mode() {
            return self.finish_one_host(work, carrying, facts, library, found, turn);
        }
        if work.command == Command::Moved {
            let player = self.player_version(facts.queue_number);
            let until_ms = work.until_ms;
            self.begin_mark(Handoff::Pull(work), player, until_ms, turn, &mut out);
            return out;
        }
        let command = &work.command;
        let Some(ready) = prepare(command, library, found, turn.player) else {
            self.rule.carried(carrying, false, None);
            self.reply(id, LiveAnswer::Refused(Why::Cannot), &mut out);
            return out;
        };
        if !self.still_pending(id, turn) {
            self.rule.carried(carrying, false, None);
            return out;
        }
        let carried = match command {
            Command::VolumeStep { count } => turn.player.apply_volume_step(*count),
            _ => turn.player.carry_out(command, &ready, command.chosen_by()),
        };
        let queue = turn.player.facts().queue_number;
        if matches!(work.command, Command::Adopt(_)) {
            let loaded = queue != facts.queue_number;
            self.rule.carried(carrying, loaded, None);
            if loaded {
                let waiting = self.rule.wait(turn.now_ms, START_MS);
                self.adoption = Some(Adoption { id, adopting: Adopting::begin(self.rule.generation(), turn.now_ms), waiting, queue, until_ms: turn.now_ms.saturating_add(START_MS) });
            } else {
                self.reply(id, LiveAnswer::Refused(Why::Cannot), &mut out);
            }
        } else {
            self.rule.carried(carrying, carried == Carried::Changed, None);
            let result = match (carried, ready) {
                (Carried::Changed, Ready::Songs(songs)) => LiveAnswer::Added(songs.len()),
                _ => result_of(carried),
            };
            if command.is_volume() && matches!(result, LiveAnswer::Changed | LiveAnswer::AlreadySo) {
                let mut state = self.state(Want::Brief, turn);
                state.applied = self.served_volume(id.peer, turn);
                state.player_applied = self.serve_player_facts(id.peer, PLAYER_BITS, turn);
                self.reply_sample(id, result, state, turn.now_ms, &mut out);
            } else {
                self.reply_with_state(id, result, turn, &mut out);
            }
        }
        out
    }

    /// Stage a one-shot exchange in its read or command slot. UI actions
    /// use press, add, play or pause_row to queue and report refusals.
    pub fn ask(&mut self, target: LivePeer, ask: LiveAsk, nonce: Nonce, turn: &LiveTurn<'_>) -> Option<LiveEffect> {
        let purpose = match &ask {
            LiveAsk::Look(Want::Queue) => return None,
            LiveAsk::Look(want) => Purpose::Look(*want),
            LiveAsk::Do { command, against } => {
                let actionable = if matches!(command, Command::Moved) {
                    Err(PressRefusalReason::RouteUnavailable)
                } else {
                    self.actionable(target, command, *against, turn)
                };
                if let Err(reason) = actionable {
                    self.refuse_press(Some(target), nonce, reason);
                    return None;
                }
                let name = self.peer(target)?.name.clone();
                match command {
                    Command::Add { ids, .. } => Purpose::Add { name, requested: ids.len(), sent: ids.len() },
                    _ => Purpose::Command(name),
                }
            }
        };
        let notice_spacing = match ask {
            LiveAsk::Look(want) => self.next_notice_look(turn.now_ms)
                .filter(|look| look.peer == target && look.want == want && look.at_ms <= turn.now_ms)
                .map(|look| look.spacing_ms),
            LiveAsk::Do { .. } => None,
        };
        let control = matches!(ask, LiveAsk::Do { .. });
        let effect = match self.stage(target, ask, nonce, purpose, turn) {
            Ok((_, effect)) => effect,
            Err(reason) => {
                if control {
                    self.refuse_press(Some(target), nonce, reason);
                }
                return None;
            }
        };
        if let Some(spacing) = notice_spacing && let Some(session) = &mut self.session {
            session.notice_look_after_ms = turn.now_ms.saturating_add(spacing);
        }
        effect
    }

    /// Handle an already routed remote press. Pass the captured view for row
    /// actions. Media Next and Previous can use a fresh Brief.
    pub fn press(&mut self, view: Option<&RemoteView>, press: Press, nonce: Nonce, turn: &LiveTurn<'_>) -> Vec<LiveEffect> {
        self.press_control(view, press, nonce, turn, false)
    }

    /// Presses on the app's transport while it is still looking use the first Full.
    pub fn press_on_player(&mut self, view: Option<&RemoteView>, press: Press, nonce: Nonce, turn: &LiveTurn<'_>) -> Vec<LiveEffect> {
        self.press_control(view, press, nonce, turn, true)
    }

    /// Transport from a painted player. Pass the summary aim saved by the
    /// surface, including when a gesture ends after a newer snapshot arrives.
    pub fn press_on_host_player(&mut self, view: Option<&RemoteView>, aim: Option<&SummaryAim>,
        press: Press, nonce: Nonce, turn: &LiveTurn<'_>) -> Vec<LiveEffect>
    {
        if let Some(aim) = aim {
            return self.press_on_summary(aim, press, nonce, turn);
        }
        if !matches!(press, Press::Next | Press::Play(_) | Press::Toggle) {
            return self.press_on_player(view, press, nonce, turn);
        }
        let Some(target) = self.selected_peer().filter(|target|
            self.one_host_mode() && self.host_route(HostPress::Transport) == Some(Route::Host(target.device))
            && self.authorized(*target, turn)) else {
            return self.press_on_player(view, press, nonce, turn);
        };
        let Some(song) = ShownSong::capture(target, view) else {
            return self.refuse_painted_transport(target, nonce, PressRefusalReason::ViewUnavailable);
        };
        self.guarded_transport(target, song, view.is_some_and(|view| view.player.playing), false, press, nonce, turn)
    }

    pub fn press_on_summary(&mut self, aim: &SummaryAim, press: Press, nonce: Nonce, turn: &LiveTurn<'_>) -> Vec<LiveEffect> {
        let target = aim.peer;
        if self.selected_peer() != Some(target) || !self.authorized(target, turn)
            || self.one_host_mode() && self.host_route(HostPress::Transport) != Some(Route::Host(target.device))
        {
            return self.refuse_painted_transport(target, nonce, PressRefusalReason::SelectionChanged);
        }
        if !matches!(press, Press::Next | Press::Previous | Press::Play(_) | Press::Toggle) {
            self.refused_at_intake(target);
            self.refuse_press(Some(target), nonce, PressRefusalReason::RouteUnavailable);
            return Vec::new();
        }
        let peer = self.peer(target).unwrap();
        let mut song = ShownSong { against: aim.against, id: aim.entry.clone(), shown: aim.against };
        song.advance(peer.same_song_since);
        let independent = peer.painted_chain(Some(aim.against), turn.now_ms).is_none();
        if independent && let Some(current) = peer.latest_player_version() {
            let current_id = peer.song_at(current, turn.now_ms);
            match song.check(current, current_id) {
                Ok(_) => {}
                // A Full may still identify the newer song, provided we know the painted ID.
                Err(PressRefusalReason::ViewUnavailable) if song.id.is_some() && current_id.is_none() => {}
                Err(reason) => return self.refuse_painted_transport(target, nonce, reason),
            }
        }
        if independent && peer.display.as_ref().is_some_and(|display|
            player_order(display.against) == player_order(aim.against) && display.summary.title.is_empty())
        {
            return self.refuse_painted_transport(target, nonce, PressRefusalReason::ViewUnavailable);
        }
        self.guarded_transport(target, song, aim.playing, true, press, nonce, turn)
    }

    /// C52: a press refused as it comes in ends this device's run there.
    fn refused_at_intake(&mut self, target: LivePeer) {
        if let Some(peer) = self.peer_mut(target) {
            peer.end_run();
            peer.last_press = None;
        }
    }

    fn refuse_painted_transport(&mut self, target: LivePeer, nonce: Nonce, reason: PressRefusalReason) -> Vec<LiveEffect> {
        self.refused_at_intake(target);
        let name = self.peer(target).map(|peer| peer.name.clone()).unwrap_or_default();
        self.record_press_refusal(Some(target), nonce, reason, true);
        let (words, cause) = match reason {
            PressRefusalReason::OlderView => (words::press_song_changed(&name), "changed"),
            PressRefusalReason::ViewUnavailable => (words::press_song_unknown(&name), "song-unavailable"),
            _ => (words::STEERING_VIEW_CHANGED.into(), "selection-changed"),
        };
        vec![self.say_move(words, Some(target.device), &name, Some(crate::link::notice::Reason::here(cause)))]
    }

    fn guarded_transport(&mut self, target: LivePeer, song: ShownSong, playing: bool, summary: bool,
        press: Press, nonce: Nonce, turn: &LiveTurn<'_>) -> Vec<LiveEffect>
    {
        let command = match press {
            Press::Next => Command::Next,
            Press::Previous => Command::Previous,
            Press::Play(true) => Command::Play,
            Press::Play(false) => Command::Pause,
            // Resolve the displayed control now. A later Full may be paused
            // on a different song and must never turn a Pause into Play.
            Press::Toggle if playing => Command::Pause,
            Press::Toggle => Command::Play,
            _ => unreachable!("only guarded transport reaches here"),
        };
        // A phone checks the exact generation. A PC can accept an older generation
        // for the same entry, so it needs the Full guard even for an explicit Pause.
        if self.one_host_mode() && press == Press::Play(false) && summary
            && self.host_summary(turn.now_ms, turn.authorized).is_some_and(|shown| shown.against == song.against)
            && let Some(peer) = self.peer(target).filter(|peer| peer.kind == DeviceKind::Phone
                && peer.outgoing.is_none() && peer.pressed.is_empty()
                && peer.display.as_ref().is_some_and(|display| turn.now_ms.saturating_sub(display.since_ms) < FRESH_MS))
        {
            let purpose = Purpose::PaintedTransport(peer.name.clone());
            let ask = LiveAsk::Do { command, against: song.against };
            let mut out = Vec::new();
            self.send_staged_asks(Some(target), turn, &mut out);
            match self.stage(target, ask, nonce, purpose, turn) {
                Ok((_, send)) => {
                    if let Some(peer) = self.peer_mut(target) {
                        peer.run = Some(PressRun::start(nonce, Some(song.shown)));
                        peer.last_press = Some(nonce);
                    }
                    self.note_press(nonce, false);
                    out.extend(send);
                }
                Err(reason) => {
                    self.refused_at_intake(target);
                    self.refuse_press(Some(target), nonce, reason);
                }
            }
            return out;
        }
        if command == Command::Play && self.peer(target).is_none_or(|peer| peer.painted_chain(Some(song.shown), turn.now_ms).is_none())
            && self.host_cannot_start(target, nonce, None, turn.now_ms)
        {
            self.refused_at_intake(target);
            self.press_outcomes.push(peer_press_refused(target, nonce, PressRefusalReason::RemoteStartUnavailable, true));
            return Vec::new();
        }
        let evidence = if self.one_host_mode() {
            TransportEvidence::AfterPress
        } else if self.peer(target).is_some_and(|peer| peer.kind == DeviceKind::Pc)
            && matches!(command, Command::Next | Command::Previous)
        {
            TransportEvidence::Full
        } else {
            TransportEvidence::Current
        };
        self.enqueue(target, PressAction::PaintedTransport { command, song, evidence }, None, nonce, turn)
    }

    fn press_control(&mut self, view: Option<&RemoteView>, press: Press, nonce: Nonce, turn: &LiveTurn<'_>, wait_for_full: bool) -> Vec<LiveEffect> {
        let mut out = Vec::new();
        if let Some(target) = self.selected_peer().filter(|target| view.is_none_or(|view| view.peer == *target)) {
            out.extend(self.supersede_retry(target));
        }
        // A Toggle in place of a recovering press needs a state to resolve now.
        // Waiting for the first Full is for a new selection.
        let wait_for_full = wait_for_full && (out.is_empty() || !matches!(press, Press::Toggle));
        out.extend(self.route_control(view, press, nonce, turn, wait_for_full));
        out
    }

    fn route_control(&mut self, view: Option<&RemoteView>, press: Press, nonce: Nonce, turn: &LiveTurn<'_>, wait_for_full: bool) -> Vec<LiveEffect> {
        let target = self.selected_peer();
        if self.host_route(HostPress::Transport) == Some(Route::Disabled) {
            // A held view: keep the existing quiet refusal (3.1).
            self.refuse_press(view.map(|view| view.peer).or(target), nonce, PressRefusalReason::RouteUnavailable);
            return Vec::new();
        }
        let starting = matches!(press, Press::Play(true) | Press::Toggle | Press::Jump(_));
        // The row tapped, also in a view too old to send it from.
        let tapped = || view.and_then(|view| press.command(&view.player)).as_ref().and_then(Tapped::of);
        let Some(target) = target.filter(|peer| self.authorized(*peer, turn)) else {
            // One-host mode: a start with no host to send it to is resolved under its own press.
            self.unsendable(nonce, Reply::NotDelivered, starting, tapped());
            self.refuse_missing_selection(view.map(|view| view.peer).or(target), nonce, true);
            return vec![LiveEffect::Say(words::NOT_HERE.into())];
        };
        if let Some(view) = view.filter(|view| view.peer != target) {
            self.unsendable(nonce, Reply::Refused, starting, tapped());
            self.record_press_refusal(Some(view.peer), nonce, PressRefusalReason::SelectionChanged, true);
            return vec![LiveEffect::Say(words::STEERING_VIEW_CHANGED.into())];
        }
        let after_press = (press.follows_playback() || matches!(press, Press::Jump(_)))
            && self.peer(target).and_then(Peer::press_predecessor).is_some();
        if starting && !after_press && self.host_cannot_start(target, nonce, tapped(), turn.now_ms) {
            // The host's trouble line already tells the person why this Play cannot be sent.
            self.press_outcomes.push(peer_press_refused(target, nonce, PressRefusalReason::RemoteStartUnavailable, true));
            return Vec::new();
        }
        if wait_for_full && self.selection.as_ref().is_some_and(|selection| selection.last_view.is_none())
            && matches!(press, Press::Toggle | Press::Next | Press::Previous | Press::Shuffle | Press::Repeat)
        {
            return self.enqueue(target, PressAction::AfterFull(press), None, nonce, turn);
        }
        let Some(name) = self.peer(target).map(|peer| peer.name.clone()) else {
            self.refuse_press(Some(target), nonce, PressRefusalReason::SelectionChanged);
            return Vec::new();
        };
        let command = match press {
            Press::Next => Some(Command::Next),
            Press::Previous => Some(Command::Previous),
            Press::Play(true) => Some(Command::Play),
            Press::Play(false) => Some(Command::Pause),
            Press::Toggle => self.view(turn.now_ms, turn.authorized).filter(|view| !view.stale)
                .map(|view| view.player.playing)
                .or_else(|| self.fresh_selected(turn.now_ms, turn.authorized).map(|heard| heard.state.playing))
                .map(|playing| if playing { Command::Pause } else { Command::Play }),
            Press::Volume(to) => Some(Command::Volume { to: if to.is_finite() { to.clamp(0.0, 1.0) } else { 1.0 } }),
            _ => view.filter(|view| !view.stale).and_then(|view| press.command(&view.player)),
        };
        let Some(command) = command else {
            // (A Play to a player already playing has nothing to resolve.)
            self.unsendable(nonce, Reply::Refused, starting && !matches!(press, Press::Play(true)), tapped());
            let reason = match view {
                Some(view) if view.stale || matches!(press, Press::Toggle) => PressRefusalReason::OlderView,
                Some(_) if matches!(press, Press::Jump(_) | Press::Remove(_) | Press::Move(..)) => PressRefusalReason::InvalidInput,
                _ => PressRefusalReason::ViewUnavailable,
            };
            self.record_press_refusal(Some(target), nonce, reason, true);
            return vec![LiveEffect::Say(words::STEERING_VIEW_CHANGED.into())];
        };
        // Row indices and track-relative positions belong to the version the
        // person saw. Rebase ordinary transport controls, never those indices.
        let original = match command {
            Command::Volume { .. } => None,
            Command::Jump { .. } | Command::Remove { .. } | Command::Move { .. }
            | Command::Seek { .. } | Command::Clear { .. } => view.map(|view| view.against),
            // One-host mode: every press is made against the host's state as the person saw
            // it, so an older Pause delayed behind a newer start there is refused, not re-based
            // onto it (a39).
            _ if self.one_host_mode() => self.fresh_selected(turn.now_ms, turn.authorized).map(|heard| heard.state.against),
            _ => None,
        };
        let retry = if self.one_host_mode() {
            None
        } else {
            // A captured player view quotes what the person saw. With no captured view,
            // only the currently presentable remote player can supply a queue for a retry.
            let current = view.is_none().then(|| self.view(turn.now_ms, turn.authorized)).flatten();
            view.or(current.as_ref()).filter(|view| !view.stale)
                .and_then(|view| RetryIntent::seen(&command, view))
        };
        let quoted = view.map(|view| view.against);
        self.enqueue_with_retry(target, PressAction::Command(command, Purpose::Command(name)), original, nonce, retry, quoted, turn)
    }

    /// Whether the selected live peer can take a hardware step. A client
    /// uses its existing absolute key path until this is true.
    pub fn volume_steps_ready(&self, now_ms: u64, authorized: &dyn Fn(LivePeer, u64) -> bool) -> bool {
        self.selected_peer().filter(|id| authorized(*id, now_ms)).and_then(|id| self.peer(id))
            .is_some_and(|peer| peer.applied.steps_confirmed())
    }

    /// Send a signed count of notches in the target’s native step size.
    /// The target determines the level. Every admitted key keeps its own nonce.
    pub fn step_volume(&mut self, count: i8, nonce: Nonce, turn: &mut LiveTurn<'_>) -> Vec<LiveEffect> {
        let Some(target) = self.selected_peer().filter(|id| self.authorized(*id, turn)) else {
            self.refuse_missing_selection(self.selected_peer(), nonce, false);
            return Vec::new();
        };
        let Some(peer) = self.peer(target).filter(|peer| peer.applied.steps_confirmed()) else {
            self.refuse_press(Some(target), nonce, PressRefusalReason::RouteUnavailable);
            return Vec::new();
        };
        if count == 0 || !(-MOST_STEP_NOTCHES..=MOST_STEP_NOTCHES).contains(&count) {
            self.refuse_press(Some(target), nonce, PressRefusalReason::InvalidInput);
            return Vec::new();
        }
        let purpose = Purpose::Command(peer.name.clone());
        self.enqueue(target, PressAction::Command(Command::VolumeStep { count }, purpose), None, nonce, turn)
    }

    fn step_send_at(&self) -> u64 {
        self.step_credit_ms.saturating_sub((STEP_BURST - 1) * STEP_SEND_MS)
    }

    fn enqueue(&mut self, target: LivePeer, action: PressAction, original: Option<Against>, nonce: Nonce, turn: &LiveTurn<'_>) -> Vec<LiveEffect> {
        let quoted = match &action {
            PressAction::PaintedTransport { song, .. } => Some(song.shown),
            _ => None,
        };
        self.enqueue_with_retry(target, action, original, nonce, None, quoted, turn)
    }

    fn supersede_retry(&mut self, target: LivePeer) -> Option<LiveEffect> {
        let peer = self.peer_mut(target)?;
        peer.clear_retry_intents();
        let recovering = peer.changed_press.take().is_some();
        peer.outgoing.take_if(|sent| sent.resend && sent.deferred_ask.is_some());
        if !recovering {
            return None;
        }
        let name = peer.name.clone();
        Some(LiveEffect::ScopedRefusal(changed_refusal(target.line, target.device, &name, self.here)))
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_with_retry(&mut self, target: LivePeer, action: PressAction, original: Option<Against>, nonce: Nonce, retry: Option<RetryIntent>,
        quoted: Option<Against>, turn: &LiveTurn<'_>) -> Vec<LiveEffect> {
        self.look_clock_ms = self.look_clock_ms.max(turn.now_ms);
        let mut out: Vec<_> = self.supersede_retry(target).into_iter().collect();
        let starting = action.starts();
        let bounded = action.take_wait_until().is_some();
        if !self.authorized(target, turn) {
            self.refused_at_intake(target);
            self.unsendable(nonce, Reply::NotDelivered, starting, action.tapped());
            self.record_press_refusal(Some(target), nonce, PressRefusalReason::SelectionChanged, true);
            // F16: a bounded take says why, about its host, and keeps the reason; a take's end (M7).
            match self.peer(target).map(|peer| peer.name.clone()).filter(|_| bounded) {
                Some(name) => self.say_take_end(Some(nonce), None, words::cannot_be_reached_to_move(&name), target.device, &name,
                    crate::link::notice::Reason::here("not-live"), &mut out),
                None => out.push(LiveEffect::Say(words::NOT_HERE.into())),
            }
            return out;
        }
        let one_host = self.one_host_mode();
        let Some((peer, outcomes)) = self.peer_with_outcomes(target) else {
            self.refuse_press(Some(target), nonce, PressRefusalReason::SelectionChanged);
            return out;
        };
        // F16: "This computer" pressed again while a take waits replaces the waiting one.
        if bounded {
            peer.pressed.retain(|earlier| {
                let replaced = earlier.action.take_wait_until().is_some();
                if replaced {
                    outcomes.push(peer_press_refused(target, earlier.nonce, PressRefusalReason::Superseded, false));
                }
                !replaced
            });
        }
        let latest_only = action.command().is_some_and(Command::latest_only);
        if latest_only && let Some(at) = peer.pressed.iter().position(|press|
            press.action.command().is_some_and(Command::latest_only))
        {
            let earlier = peer.pressed.remove(at).unwrap();
            for follower in &mut peer.pressed {
                if matches!(follower.chain, Some(PressChain::After(nonce)) if nonce == earlier.nonce) {
                    // The replacement goes at the back. A press that was
                    // ahead of it keeps its place and inherits the old aim.
                    follower.chain = earlier.chain;
                }
            }
            outcomes.push(peer_press_refused(target, earlier.nonce, PressRefusalReason::Superseded, false));
        }
        if one_host && matches!(action.command(), Some(Command::Seek { .. }))
            && original.is_some() && peer.pressed.back().is_some_and(|earlier|
                earlier.original == original && matches!(earlier.action.command(), Some(Command::Seek { .. })))
        {
            let earlier = peer.pressed.pop_back().unwrap();
            outcomes.push(peer_press_refused(target, earlier.nonce, PressRefusalReason::Superseded, false));
        }
        let step = action.command().is_some_and(Command::is_volume_step);
        if step {
            peer.expire_steps(outcomes, target, turn.now_ms);
        }
        let capacity = if step { MOST_WAITING_STEPS } else { MOST_PRESSED };
        if peer.pressed.iter().filter(|press| press.is_volume_step() == step).count() >= capacity {
            let full = words::steering_presses_full(&peer.name);
            let name = peer.name.clone();
            peer.end_run();
            peer.last_press = None;
            self.unsendable(nonce, Reply::Refused, starting, action.tapped());
            self.record_press_refusal(Some(target), nonce, PressRefusalReason::QueueFull, true);
            if bounded {
                self.say_take_end(Some(nonce), None, full, target.device, &name, crate::link::notice::Reason::here("queue-full"), &mut out);
            } else {
                out.push(LiveEffect::Say(full));
            }
            return out;
        }
        let chain = if matches!(action, PressAction::PaintedTransport { .. }) {
            // C52: a press on the player continues this device's run, whether its latest
            // press is still waiting here, outstanding, or just confirmed.
            peer.painted_chain(quoted, turn.now_ms)
        } else {
            (action.follows_playback() || latest_only).then(|| peer.press_predecessor()).flatten().map(PressChain::After)
        };
        let await_volume = peer.applied.confirmed() && action.command().is_some_and(Command::is_volume);
        let stop = action.is_stop();
        if matches!(action, PressAction::PaintedTransport { .. }) {
            peer.join_run(nonce, chain, quoted);
        } else if !step {
            // C52: a take or any other command ends the run.
            peer.end_run();
        }
        if !step {
            peer.last_press = (!matches!(action, PressAction::PlayHere { .. })).then_some(nonce);
        }
        peer.pressed.push_back(Pressed {
            action, original, chain, pressed_ms: turn.now_ms, nonce, until_ms: turn.now_ms.saturating_add(MOVE_MS),
            retry, discovery_requested: false, waiting_on_busy: false, await_volume,
        });
        self.note_press(nonce, starting);
        self.offer_last_tapped(target);
        if stop {
            self.send_staged_asks(Some(target), turn, &mut out);
        }
        self.send_waiting(target, turn, &mut out);
        self.resolve_dropped();
        out
    }

    fn drop_waiting_after_request(peer: &mut Peer, out: &mut Vec<LiveEffect>, reply: Reply, outcomes: &mut PressOutcomes,
        target: LivePeer, reason: PressRefusalReason) {
        // F16: while the host is live, nothing but its own deadline ends a bounded take. A
        // request before it that ends, however it ends (no answer, not delivered, refused, a
        // Full that cannot be used), never sweeps it: it goes on the next answer, or its own
        // deadline ends it with words that say why (`expire_bounded_takes`). Swept up here it
        // ended as "1 queued press wasn't sent", a plain notice the next repaint took away.
        let (kept, others) = std::mem::take(&mut peer.pressed).into_iter()
            .partition(|press| press.is_volume_step() || press.action.take_wait_until().is_some());
        peer.pressed = others;
        Self::drop_waiting_for(peer, Some(out), reply, outcomes, target, reason, TakeEnd::Gone);
        peer.pressed = kept;
    }

    /// F16: a bounded take ("This computer" on a one-host PC) that has not gone by its own
    /// deadline ends, and core says why, with its reason recorded: the queue could not be got
    /// from the host in time, so nothing was moved. (True whether the host was silent, answered
    /// busy, or the person's own earlier command to it was still out. A recorded reason keeps
    /// the notice until it is read; the app's own words for an expired press were plain, and
    /// went at the next repaint.)
    fn expire_bounded_takes(&mut self, target: LivePeer, now: u64, out: &mut Vec<LiveEffect>) {
        let Some(peer) = self.peer_mut(target) else { return };
        let expired = peer.expire_waiting_takes(now);
        if expired.is_empty() {
            return;
        }
        let name = peer.name.clone();
        for nonce in expired {
            self.press_outcomes.push(peer_press_refused(target, nonce, PressRefusalReason::Expired, true));
            self.say_take_end(Some(nonce), None, words::take_timed_out(&name), target.device, &name,
                crate::link::notice::Reason::here("timed-out"), out);
        }
    }

    /// F16 second closing round (rule 5): how a take ended, said here and only here. `take`:
    /// the bounded take's press nonce ("This computer" on a one-host PC), whose end is said
    /// once, whichever way it ended (waiting, sent, loading or loaded); None for a take with no
    /// bound, said as it always was. `scope`: the line it was pressed on, when said as that line closes, so kept to the account
    /// it was pressed under, as retired refusals are (never shown to another).
    /// A bounded take's end says nothing was moved (`Said::take_end`, F16 M6), unless it is
    /// said with [`LiveDevice::say_take_as`].
    #[allow(clippy::too_many_arguments)]
    fn say_take_end(&self, take: Option<Nonce>, scope: Option<LineId>, words: String, about: DeviceId, name: &str,
        why: crate::link::notice::Reason, out: &mut Vec<LiveEffect>) {
        let ended = if take.is_some() { TakeSaid::NothingMoved } else { TakeSaid::Other };
        self.say_take_as(ended, take, scope, words, about, name, why, out);
    }

    /// As [`LiveDevice::say_take_end`], saying what kind of end it is (F16 M6: typed, so the
    /// app need not read the words).
    #[allow(clippy::too_many_arguments)]
    fn say_take_as(&self, ended: TakeSaid, take: Option<Nonce>, scope: Option<LineId>, words: String, about: DeviceId,
        name: &str, why: crate::link::notice::Reason, out: &mut Vec<LiveEffect>) {
        // (A take's end that the line's close causes is kept to that line's account: M5.)
        let scope = scope.or(take.and(self.closing));
        if let Some(take) = take {
            let mut told = self.takes_told.borrow_mut();
            if told.contains(&take) {
                return;
            }
            if told.len() == TAKES_TOLD_KEPT {
                told.pop_front();
            }
            told.push_back(take);
        }
        let mut said = crate::link::notice::Said::plain(&words);
        said.about = Some(about);
        said.name = name.to_owned();
        said.reason = Some(why);
        said.take_end = ended == TakeSaid::NothingMoved;
        said.plays_here = ended == TakeSaid::PlaysHere;
        match scope {
            Some(line) => out.push(LiveEffect::ScopedRefusal(ScopedRefusal { account_generation: line.account_generation, said })),
            None => out.push(self.say_recorded(said)),
        }
    }

    /// F16 closing round: the bounded takes that ended because their host is gone, not live,
    /// elsewhere, or cannot take part are refused here, each with one notice that says why and
    /// keeps its reason (so it stays until read), and never in the plain count. One that ended
    /// because this computer is the host now is replaced by that, without words.
    fn say_ended_takes(&mut self, scoped: bool, out: &mut Vec<LiveEffect>) {
        use crate::link::notice::Reason;
        for take in std::mem::take(&mut self.press_outcomes.ended_takes) {
            let (reason, said) = match take.end {
                TakeEnd::HostHere => (PressRefusalReason::Superseded, None),
                TakeEnd::Gone => (PressRefusalReason::SelectionChanged,
                    Some((words::cannot_be_reached_to_move(&take.name), Reason::server("device-gone")))),
                TakeEnd::NotLive => (PressRefusalReason::SelectionChanged,
                    Some((words::cannot_be_reached_to_move(&take.name), Reason::here("not-live")))),
                TakeEnd::Elsewhere => (PressRefusalReason::SelectionChanged,
                    Some((words::MOVED_ELSEWHERE.into(), Reason::here("moved-elsewhere")))),
                TakeEnd::NoHost => (PressRefusalReason::SelectionChanged,
                    Some((words::cannot_get_playing_queue(&take.name), Reason::here("no-host")))),
                TakeEnd::Incompatible(theirs) => (PressRefusalReason::IncompatiblePeer,
                    Some((words::update_to_move(&take.name, theirs, self.here), Reason::here("incompatible")))),
            };
            self.press_outcomes.push(peer_press_refused(take.target, take.nonce, reason, true));
            if let Some((words, why)) = said {
                self.say_take_end(Some(take.nonce), scoped.then_some(take.target.line), words, take.target.device, &take.name, why, out);
            }
        }
    }

    /// F16 closing round: the words for a take whose queue never came. A bounded take (Windows'
    /// "This computer") says what ended it: its host gone (or not reached), or its own ten
    /// seconds; the unbounded take keeps its words.
    fn pull_never_came(name: &str, bounded: bool, gone: bool) -> String {
        match (bounded, gone) {
            (false, _) => words::queue_never_came(name),
            (true, true) => words::cannot_be_reached_to_move(name),
            (true, false) => words::take_timed_out(name),
        }
    }

    fn send_waiting_step(&mut self, target: LivePeer, turn: &LiveTurn<'_>, out: &mut Vec<LiveEffect>) {
        if self.peer(target).and_then(|peer| peer.pressed.front()).is_some_and(Pressed::is_volume_step) {
            self.send_waiting(target, turn, out);
        }
    }

    fn send_waiting(&mut self, target: LivePeer, turn: &LiveTurn<'_>, out: &mut Vec<LiveEffect>) {
        let live = self.authorized(target, turn);
        let speaks = self.speaks();
        let steer = !self.one_host_mode();
        let here = self.here;
        let ask_at = self.ask_at(turn.now_ms);
        let absolute_at = self.ask_type_at(AskPace::AbsoluteVolume);
        let step_at = self.ask_type_at(AskPace::VolumeStep);
        let read_due = self.look_schedule(turn.now_ms).any(|(peer, _, at)| peer == target && at <= turn.now_ms);
        if live && !steer {
            self.expire_bounded_takes(target, turn.now_ms, out);
        }
        let Some((peer, outcomes)) = self.peer_with_outcomes(target) else { return };
        if !live {
            Self::drop_waiting_for(peer, Some(out), Reply::NotDelivered, outcomes, target, PressRefusalReason::SelectionChanged, TakeEnd::NotLive);
            self.say_ended_takes(false, out);
            return;
        }
        peer.expire_steps(outcomes, target, turn.now_ms);
        if peer.pressed.front().is_some_and(|press| turn.now_ms >= press.until_ms) {
            Self::drop_waiting_after_request(peer, out, Reply::NoAnswer, outcomes, target, PressRefusalReason::Expired);
        }
        if peer.outgoing.is_some() { return; }
        while !peer.pressed.is_empty() {
            peer.refuse_broken_chain(target, outcomes, out);
            if peer.pressed.is_empty() { return; }
            let Some(heard) = peer.state.as_ref().filter(|heard| heard.fresh(turn.now_ms)) else { return };
            if heard.state.speaks != speaks {
                let theirs = heard.state.speaks;
                peer.end_takes(target, TakeEnd::Incompatible(theirs), outcomes);
                Self::drop_waiting_after_request(peer, out, Reply::Refused, outcomes, target, PressRefusalReason::IncompatiblePeer);
                self.say_ended_takes(false, out);
                return;
            }
            if steer && let Some(press) = peer.pressed.front_mut() {
                press.waiting_on_busy = heard.state.busy;
            }
            if heard.state.busy { return; }
            let read_due = read_due && heard.view.is_none();
            let (against, can_set_volume) = (heard.state.against, heard.state.can_set_volume);
            let name = peer.name.clone();
            let first = peer.pressed.front().unwrap();
            let pace = AskPace::for_command(first.action.command());
            if first.needs_state(peer, heard, turn.now_ms) || turn.now_ms < peer.ask_floor(turn.now_ms, ask_at)
                || (pace == AskPace::AbsoluteVolume && (read_due || turn.now_ms < absolute_at))
                || (pace == AskPace::VolumeStep && turn.now_ms < step_at)
            {
                return;
            }
            let press = peer.pressed.pop_front().unwrap();
            let chain = match press.playback_chain() {
                Some(PressChain::At(against)) => Some(against),
                _ => None,
            };
            let jump = matches!(press.action.command(), Some(Command::Jump { .. }));
            if chain.is_none() && press.original.is_some_and(|old| old.queue_number != against.queue_number
                || !jump && old.at.generation != against.at.generation)
            {
                peer.refuse_with_followers(target, press.nonce, PressRefusalReason::OlderView,
                    words::STEERING_VIEW_CHANGED.into(), true, outcomes, out);
                if press.action.starts() {
                    peer.unresolved.push((press.nonce, Reply::Refused, press.action.tapped()));
                }
                continue;
            }
            let (starting, tapped) = (press.action.starts(), press.action.tapped());
            let mut proof_from = None;
            let (mut command, purpose, against) = match press.action {
                PressAction::Command(command, purpose) => {
                    let purpose = if chain.is_some() && matches!(purpose, Purpose::Command(_)) {
                        Purpose::PaintedTransport(name.clone())
                    } else {
                        purpose
                    };
                    (command, purpose, against)
                }
                PressAction::AfterFull(input) => {
                    let Some(command) = heard.view.as_ref().and_then(|view| input.command(&view.player)) else {
                        peer.refuse_with_followers(target, press.nonce, PressRefusalReason::InvalidInput,
                            words::STEERING_VIEW_CHANGED.into(), false, outcomes, out);
                        if starting {
                            peer.unresolved.push((press.nonce, Reply::Refused, tapped));
                        }
                        continue;
                    };
                    let purpose = if chain.is_some() { Purpose::PaintedTransport(name.clone()) } else { Purpose::Command(name.clone()) };
                    (command, purpose, against)
                }
                PressAction::PaintedTransport { command, .. } if chain.is_some() =>
                    (command, Purpose::PaintedTransport(name.clone()), against),
                PressAction::PaintedTransport { command, song, .. } => {
                    let agreement = if heard.state.full.as_ref().is_some_and(|full| full.now.is_none()) {
                        Err(if player_order(against) > player_order(song.against) { PressRefusalReason::OlderView }
                            else { PressRefusalReason::ViewUnavailable })
                    } else {
                        song.check(against, peer.song_at(against, turn.now_ms))
                    };
                    match agreement {
                        Ok(current) => {
                            // In one-host, a PC can check the original generation
                            // against its own queue entry, even for two copies of
                            // the same song. Keep that receiver guard.
                            let version = if !steer && here == Here::Pc && peer.kind == DeviceKind::Pc
                                && matches!(command, Command::Next | Command::Play | Command::Pause)
                            { song.against } else { current };
                            proof_from = (player_order(version) != player_order(current)).then_some(current);
                            (command, Purpose::PaintedTransport(name.clone()), version)
                        }
                        Err(reason) => {
                            let words = if reason == PressRefusalReason::OlderView { words::press_song_changed(&name) }
                                else { words::press_song_unknown(&name) };
                            let changed = player_order(against) > player_order(song.against);
                            // The host has answered: "isn't answering" goes, and these words
                            // take its place.
                            if outcomes.told_no_answer(press.nonce) {
                                peer.unresolved.push((press.nonce, Reply::Done, None));
                            }
                            peer.refuse_with_followers(target, press.nonce, reason, words, changed, outcomes, out);
                            continue;
                        }
                    }
                }
                PressAction::PlayHere { player, wait_until } => {
                    self.ask_pull(target, player, press.nonce, false, (press.pressed_ms, wait_until), turn, out);
                    return;
                }
            };
            if let Command::Jump { id, .. } = &command
                && press.original.is_some_and(|old| player_order(old) < player_order(against))
                && let Some(view) = &heard.view
                && view.player.full.now.as_ref().is_some_and(|entry| entry.id == *id)
                && view.player.full.queue.iter().all(|entry| entry.id != *id)
            {
                // The tapped entry is now playing or paused at the head of
                // this same queue. An upcoming occurrence still takes priority.
                command = Command::Play;
            }
            if matches!(command, Command::Volume { .. }) && !can_set_volume {
                peer.refuse_with_followers(target, press.nonce, PressRefusalReason::NoVolumePermission,
                    words::remote_volume_unavailable(&name), false, outcomes, out);
                continue;
            }
            let mut followers = Vec::new();
            if let Command::VolumeStep { count } = &mut command {
                while let Some(next) = peer.pressed.front().and_then(Pressed::step_count).filter(|next|
                    next.signum() == count.signum() && (*count + *next).abs() <= MOST_STEP_NOTCHES
                ) {
                    *count += next;
                    followers.push(peer.pressed.pop_front().unwrap().nonce);
                }
            }
            let ask = LiveAsk::Do { command, against };
            match self.stage(target, ask, press.nonce, purpose, turn) {
                Ok((_, send)) => {
                    if let Some(sent) = self.peer_mut(target).and_then(|peer| peer.outgoing.as_mut()) {
                        sent.pressed_ms = press.pressed_ms;
                        sent.proof_from = proof_from;
                        sent.retry = press.retry.filter(|intent| chain.is_none() && intent.queue == against.queue_number);
                        sent.await_volume |= press.await_volume;
                        sent.step_followers = followers;
                    }
                    out.extend(send);
                }
                Err(reason) => {
                    out.push(LiveEffect::Say(words::steering_presses_dropped(&name, 1 + followers.len())));
                    for nonce in std::iter::once(press.nonce).chain(followers) {
                        self.press_outcomes.push(peer_press_refused(target, nonce, reason, true));
                    }
                }
            }
            return;
        }
    }

    /// Discovery asks are new reads. The app supplies a fresh nonce for each
    /// and issues it through ask. Check after every event, including an
    /// answer that has released the command slot without fresh state.
    pub fn looks_due(&self, now_ms: u64) -> Vec<(LivePeer, Want)> {
        self.look_schedule(now_ms).filter_map(|(peer, want, at)| (at <= now_ms).then_some((peer, want))).collect()
    }

    fn look_schedule(&self, now_ms: u64) -> impl Iterator<Item = (LivePeer, Want, u64)> + '_ {
        let selected = self.selected_peer();
        let steer = !self.one_host_mode();
        let notice = self.next_notice_look(now_ms);
        let ask_at = self.ask_at(now_ms);
        self.session.iter().flat_map(move |session| {
            session.peers.iter().filter_map(move |(place, target)| {
                if target.look.is_some() {
                    return None;
                }
                let peer = LivePeer { line: session.line, place: *place, device: target.device };
                // PH1: a take of music left here waits on a full look at a device not followed.
                let taking = !steer && target.pressed.iter().any(|press| matches!(press.action, PressAction::PlayHere { .. }));
                let want = if Some(peer) == selected || taking { Want::Full } else { Want::Brief };
                let ask_at = target.ask_floor(now_ms, ask_at);
                if !steer {
                    return one_host_look_at(target, want, now_ms).into_iter()
                        .chain((want == Want::Full).then(|| target.trailing_volume_at()).flatten())
                        .chain((Some(peer) == selected).then(|| target.end_look_at(now_ms)).flatten())
                        .min().map(|at| (peer, want, at.max(ask_at)));
                }
                let ordinary = steer_look_at(target, want, now_ms);
                let at = notice.filter(|look| look.peer == peer)
                    .map_or(ordinary, |look| look.at_ms);
                let trailing = (want == Want::Full).then(|| target.trailing_volume_at()).flatten();
                Some((peer, want, at.min(trailing.unwrap_or(u64::MAX)).max(ask_at)))
            })
        })
    }

    fn next_notice_look(&self, now_ms: u64) -> Option<NoticeLook> {
        if self.one_host_mode() {
            return None;
        }
        let session = self.session.as_ref()?;
        let selected = self.selected_peer();
        session.peers.iter().filter_map(|(place, target)| {
            let owed = target.notice_look_owed?;
            if target.look.is_some() || target.outgoing.is_some() {
                return None;
            }
            let peer = LivePeer { line: session.line, place: *place, device: target.device };
            let want = if Some(peer) == selected { Want::Full } else { Want::Brief };
            // A new press can ask immediately. Once that read has gone, further
            // notices invalidating the evidence share the notice spacing. A press
            // already waiting on Busy has its own paced read.
            if let Some(press) = target.pressed.front()
                && (press.waiting_on_busy || !press.discovery_requested || press_state_at(target, press, now_ms) > now_ms)
            {
                return None;
            }
            let spacing_ms = look_spacing(target, target.last_look_sent_ms);
            let spacing_ms = if target.pressed.front().is_some_and(Pressed::is_volume_step)
                || matches!(target.look_owed, Some(LookOwed::Step(_)))
            {
                spacing_ms.max(LOOK_AGAIN_MS)
            } else {
                spacing_ms
            };
            let at_ms = target.last_look_sent_ms.map_or(owed, |last| owed.max(last.saturating_add(spacing_ms)))
                .max(session.notice_look_after_ms);
            // A routine or command look that can go first also pays the notice debt.
            (at_ms < steer_look_at(target, want, now_ms))
                .then_some((NoticeLook { peer, want, at_ms, spacing_ms }, owed))
        }).min_by_key(|(look, owed)| (look.at_ms, *owed)).map(|(look, _)| look)
    }

    /// A Connect row selection either steers the existing player or starts
    /// a sound-first give. An idle or empty peer is a valid selection.
    pub fn choose(&mut self, target: LivePeer, friend_jam: bool, nonce: Nonce, turn: &mut LiveTurn<'_>) -> Vec<LiveEffect> {
        if friend_jam {
            self.record_press_refusal(Some(target), nonce, PressRefusalReason::RouteUnavailable, true);
            return vec![LiveEffect::Say(words::IN_A_JAM.into())];
        }
        if self.one_host_mode() {
            return self.pick(target, nonce, turn);
        }
        if self.selected_peer() == Some(target) {
            self.refuse_press(Some(target), nonce, PressRefusalReason::AlreadySelected);
            return Vec::new();
        }
        let Some(name) = self.peer(target).map(|peer| peer.name.clone()) else {
            self.refuse_press(Some(target), nonce, PressRefusalReason::SelectionChanged);
            return Vec::new();
        };
        if !self.authorized(target, turn) {
            self.record_press_refusal(Some(target), nonce, PressRefusalReason::SelectionChanged, true);
            return vec![LiveEffect::Say(words::gone(&name, self.here))];
        }
        if let Some(theirs) = self.peer(target).and_then(|peer| peer.state.as_ref()).map(|heard| heard.state.speaks)
            && theirs != self.speaks()
        {
            self.record_press_refusal(Some(target), nonce, PressRefusalReason::IncompatiblePeer, true);
            return vec![LiveEffect::Say(words::update_to_control(&name, theirs, self.here, true))];
        }
        self.catch_up(turn);
        let facts = turn.player.facts();
        let entering = self.selected_peer().is_none_or(|peer| !self.authorized(peer, turn));
        if entering && facts.playing && facts.sounding_queue == Some(facts.queue_number) {
            let handed = turn.player.handed();
            if !handed.songs.is_empty() {
                return match self.give_queue(target, nonce, handed, turn) {
                    Ok(send) => send.into_iter().chain([LiveEffect::Say(words::moving(&name))]).collect(),
                    Err(reason) => {
                        self.refuse_press(Some(target), nonce, reason);
                        self.wait_for_control(target, &name, turn)
                    }
                };
            }
        }
        if let Err(reason) = self.try_steer(target, turn) {
            self.refuse_press(Some(target), nonce, reason);
        } else {
            // Radio and a stalled local stream cannot be handed on. Keep the
            // local queue in place and stop its intent before routing keys away.
            if entering && facts.playing
                && turn.player.carry_out(&Command::Pause, &Ready::Nothing, Who::Nobody) == Carried::Changed
            {
                self.rule.moved();
            }
            match self.stage(target, LiveAsk::Look(Want::Full), nonce, Purpose::Look(Want::Full), turn) {
                Ok((_, effect)) => {
                    if let Some(sent) = self.peer_mut(target).and_then(|peer| peer.look.as_mut()) {
                        sent.selection_read = true;
                    }
                    return effect.into_iter().collect();
                }
                Err(reason) => self.refuse_press(Some(target), nonce, reason),
            }
        }
        Vec::new()
    }

    /// A handled remote selection always returns Some, including refusals.
    /// None means the normal local path runs and the drain reports PressRoutedHere.
    pub fn add(&mut self, ids: &[String], next: bool, nonce: Nonce, turn: &LiveTurn<'_>) -> Option<Vec<LiveEffect>> {
        let Some(name) = self.steering().map(str::to_owned) else {
            self.press_outcomes.push(LiveEffect::PressRoutedHere { nonce });
            return None;
        };
        let eligible = ids.iter().filter(|id| id_ok(id));
        let requested = eligible.clone().count();
        let ids: Vec<_> = eligible.take(MOST_ADDED).cloned().collect();
        if ids.is_empty() {
            self.record_press_refusal(self.selected_peer(), nonce, PressRefusalReason::InvalidInput, true);
            return Some(vec![LiveEffect::Say(words::NOT_RADIO.into())]);
        }
        let sent = ids.len();
        Some(self.ask_selection(Command::Add { ids, next }, Purpose::Add { name, requested, sent }, nonce, turn))
    }

    /// None routes the song locally and the drain reports PressRoutedHere.
    pub fn play(&mut self, ids: &[String], start: usize, context: &str, nonce: Nonce, turn: &LiveTurn<'_>) -> Option<Vec<LiveEffect>> {
        self.play_from(ids, start, context, None, nonce, turn)
    }

    /// Route an ordered list start. Only a peer that confirmed list identity sees the source.
    pub fn play_from(&mut self, ids: &[String], start: usize, context: &str, list: Option<SourceList>,
        nonce: Nonce, turn: &LiveTurn<'_>) -> Option<Vec<LiveEffect>>
    {
        self.play_asked(ids, start, context, list, false, nonce, turn)
    }

    /// The same for a list that was asked for (its Play button), not a song of it: where the one
    /// at `start` can't play there, another begins. Only one-host mode can say so.
    pub fn play_list(&mut self, ids: &[String], start: usize, context: &str, list: Option<SourceList>,
        nonce: Nonce, turn: &LiveTurn<'_>) -> Option<Vec<LiveEffect>>
    {
        self.play_asked(ids, start, context, list, self.one_host_mode(), nonce, turn)
    }

    #[allow(clippy::too_many_arguments)]
    fn play_asked(&mut self, ids: &[String], start: usize, context: &str, list: Option<SourceList>, any_start: bool,
        nonce: Nonce, turn: &LiveTurn<'_>) -> Option<Vec<LiveEffect>>
    {
        if self.host_route(HostPress::Song).is_some_and(|route| !matches!(route, Route::Host(_))) {
            // One-host mode: with nobody the host, this device the host, in the car, or a held
            // view, a tapped song is a start here (4.6).
            self.press_outcomes.push(LiveEffect::PressRoutedHere { nonce });
            return None;
        }
        let mut out: Vec<_> = self.selected_peer().and_then(|target| self.supersede_retry(target)).into_iter().collect();
        let Some(name) = self.steering().map(str::to_owned) else {
            self.press_outcomes.push(LiveEffect::PressRoutedHere { nonce });
            return None;
        };
        let fitted = if any_start { Adopt::fitted_list(ids, start, context) } else { Adopt::fitted(ids, start, 0, 0.0, context) };
        let Some((mut adopt, left)) = fitted else {
            self.record_press_refusal(self.selected_peer(), nonce, PressRefusalReason::InvalidInput, true);
            out.push(LiveEffect::Say(words::cannot_play_there(&name)));
            return Some(out);
        };
        let sent = adopt.songs.len();
        adopt.list = list.filter(SourceList::valid);
        // One-host mode sends a tapped song as `play_this` (5.3); `adopt` is for moves only.
        let command = if self.one_host_mode() { Command::PlayThis(adopt) } else { Command::Adopt(adopt) };
        out.extend(self.ask_selection(command, Purpose::PlayThere { name, sent, left }, nonce, turn));
        Some(out)
    }

    fn ask_selection(&mut self, command: Command, purpose: Purpose, nonce: Nonce, turn: &LiveTurn<'_>) -> Vec<LiveEffect> {
        let Some(target) = self.selected_peer() else {
            self.unsendable(nonce, Reply::NotDelivered, starts(&command), Tapped::of(&command));
            self.refuse_missing_selection(None, nonce, true);
            return vec![LiveEffect::Say(words::NOT_HERE.into())];
        };
        self.enqueue(target, PressAction::Command(command, purpose), None, nonce, turn)
    }

    fn wait_for_control(&self, target: LivePeer, name: &str, turn: &LiveTurn<'_>) -> Vec<LiveEffect> {
        let note = match self.peer(target).filter(|_| self.authorized(target, turn)) {
            Some(peer) => {
                let wait = if peer.outgoing.is_some() {
                    Wait::Unanswered
                } else if let Some(heard) = &peer.state {
                    if heard.state.speaks != self.speaks() {
                        Wait::Speaks(heard.state.speaks)
                    } else if heard.state.busy && heard.fresh(turn.now_ms) {
                        Wait::Busy
                    } else {
                        Wait::Look
                    }
                } else {
                    Wait::Look
                };
                words::not_sent(wait, name, self.here)
            }
            None => words::NOT_HERE.into(),
        };
        vec![LiveEffect::Say(note)]
    }

    pub fn pause_row(&mut self, target: LivePeer, nonce: Nonce, turn: &LiveTurn<'_>) -> Vec<LiveEffect> {
        let Some(name) = self.peer(target).map(|peer| peer.name.clone()) else {
            self.record_press_refusal(Some(target), nonce, PressRefusalReason::SelectionChanged, true);
            return vec![LiveEffect::Say(words::NOT_HERE.into())];
        };
        self.enqueue(target, PressAction::Command(Command::Pause, Purpose::Pause(name)), None, nonce, turn)
    }

    fn actionable(&self, target: LivePeer, command: &Command, against: Against, turn: &LiveTurn<'_>) -> Result<(), PressRefusalReason> {
        let peer = self.peer(target).ok_or(PressRefusalReason::SelectionChanged)?;
        let evidence = peer.state.as_ref().ok_or(PressRefusalReason::ViewUnavailable)?;
        if !evidence.fresh(turn.now_ms) || evidence.state.against != against {
            return Err(PressRefusalReason::OlderView);
        }
        if evidence.state.speaks != self.speaks() {
            return Err(PressRefusalReason::IncompatiblePeer);
        }
        if evidence.state.busy {
            return Err(PressRefusalReason::RemoteBusy);
        }
        if command.is_volume() && !evidence.state.can_set_volume {
            return Err(PressRefusalReason::NoVolumePermission);
        }
        Ok(())
    }

    fn stage(&mut self, target: LivePeer, ask: LiveAsk, nonce: Nonce, purpose: Purpose, turn: &LiveTurn<'_>) -> Result<(AskId, Option<LiveEffect>), PressRefusalReason> {
        self.look_clock_ms = self.look_clock_ms.max(turn.now_ms);
        if !self.authorized(target, turn) {
            return Err(PressRefusalReason::SelectionChanged);
        }
        let speaks = self.speaks();
        let steer = !self.one_host_mode();
        let offer = self.selected_peer() == Some(target) && matches!(ask, LiveAsk::Look(Want::Full));
        let enabled = self.enabled_player_bits()
            | if self.applied_serial.is_some() { APPLIED_VOLUME } else { 0 }
            | if self.volume_steps { APPLIED_STEPS } else { 0 };
        let pace = AskPace::for_command(match &ask {
            LiveAsk::Do { command, .. } => Some(command),
            _ => None,
        });
        let selected = self.selected_peer() == Some(target);
        let ask_at = self.ask_at(turn.now_ms);
        let type_at = self.ask_type_at(pace);
        let step_send_at = self.step_send_at();
        let peer = self.peer_mut(target).ok_or(PressRefusalReason::SelectionChanged)?;
        let send_now = pace == AskPace::Stop || peer.ask_floor(turn.now_ms, ask_at).max(type_at) <= turn.now_ms;
        if pace == AskPace::VolumeStep && (!selected || !peer.applied.steps_confirmed() || turn.now_ms < step_send_at) {
            return Err(PressRefusalReason::RouteUnavailable);
        }
        let offered_applied = if offer { peer.applied.offer_mask(enabled) } else { 0 };
        let volume_command = matches!(&ask, LiveAsk::Do { command, .. } if command.is_volume());
        let await_volume = peer.applied.confirmed() && volume_command;
        let await_mute = peer.applied.confirmed_bit(APPLIED_MUTE) && matches!(ask, LiveAsk::Do { .. });
        let with_list = peer.applied.confirmed_bit(APPLIED_LIST);
        let fills_press = steer && peer.outgoing.is_none() && peer.pressed.front().is_some_and(|press| {
            (matches!(ask, LiveAsk::Look(Want::Full))
                || matches!(ask, LiveAsk::Look(Want::Brief)) && !press.action.needs_full())
                && (press.waiting_on_busy || press_state_at(peer, press, turn.now_ms) <= turn.now_ms)
        });
        let attempts_volume_read = matches!(ask, LiveAsk::Look(Want::Full))
            && peer.trailing_volume_at().is_some_and(|due| due <= turn.now_ms);
        let end_looked = (!steer && selected && matches!(ask, LiveAsk::Look(Want::Full)))
            .then(|| peer.past_end(turn.now_ms)).flatten();
        let (slot, last) = if purpose.reads() {
            (&mut peer.look, &mut peer.last_read)
        } else {
            (&mut peer.outgoing, &mut peer.last_sent)
        };
        if slot.is_some() {
            return Err(PressRefusalReason::QueueFull);
        }
        let number = last.checked_add(1).and_then(RequestId::new).ok_or(PressRefusalReason::RequestLimit)?;
        let wait = if matches!(ask, LiveAsk::Do { command: Command::Adopt(_) | Command::AdoptPaused(_) | Command::PlayThis(_), .. }) { MOVE_MS } else { WAIT_MS };
        let until_ms = turn.now_ms.saturating_add(wait);
        let until_ms = match &purpose {
            Purpose::Pull { wait_until: Some(limit), .. } => until_ms.min(*limit),
            _ => until_ms,
        };
        // One-host mode: a press is good for as long as this device waits for its answer, one
        // limit for both. Worked out once, as the ask takes its slot: it then waits for the pace
        // of asking at most, inside the same time. (No press is made before the device was heard
        // on this line: there is nothing to make it on.)
        let until = if steer || matches!(ask, LiveAsk::Look(_)) {
            None
        } else {
            Some(peer.clock.ok_or(PressRefusalReason::ViewUnavailable)?.good_until(until_ms))
        };
        let payload = ask.payload_until(speaks, offered_applied, with_list, until)
            .or_else(|| with_list.then(|| ask.payload_until(speaks, offered_applied, false, until)).flatten())
            .ok_or(PressRefusalReason::InvalidInput)?;
        let id = AskId { peer: target, nonce, number };
        if send_now && offered_applied != 0 {
            peer.applied.offered(id, offered_applied);
        }
        if let LiveAsk::Look(want) = ask {
            peer.last_look = Some((turn.now_ms, want));
            peer.discovery_prompted = false;
            if end_looked.is_some() {
                peer.end_looked = end_looked;
            }
            if steer && want != Want::Queue {
                peer.last_look_sent_ms = Some(turn.now_ms);
                peer.notice_look_owed = None;
                if fills_press && let Some(press) = peer.pressed.front_mut() {
                    press.discovery_requested = true;
                }
            }
            if want == Want::Full {
                if attempts_volume_read {
                    // An answer pays the debt. A retry shares the routine Full's
                    // spacing, even if the first attempt is refused immediately.
                    peer.volume_read_at = Some(turn.now_ms.saturating_add(LOOK_EVERY_MS));
                }
                peer.look_owed = None;
            }
        }
        let asked_against = match &ask {
            LiveAsk::Do { against, .. } => Some(*against),
            LiveAsk::Look(_) => None,
        };
        let expects = match &ask {
            LiveAsk::Do { command: Command::Play, .. } => Some(true),
            LiveAsk::Do { command: Command::Pause, .. } => Some(false),
            // These keep the play state: what a run of them began with, or what was last heard.
            LiveAsk::Do { command: Command::Next | Command::Previous | Command::Seek { .. } | Command::Jump { .. }, .. } =>
                peer.expect.filter(|expect| expect.standing(turn.now_ms)).map(|expect| expect.playing)
                    .or_else(|| peer.state.as_ref().map(|heard| heard.state.playing)),
            _ => None,
        };
        let (starts, tapped) = match &ask {
            LiveAsk::Do { command, .. } => (starts(command), Tapped::of(command)),
            LiveAsk::Look(_) => (false, None),
        };
        let next = matches!(ask, LiveAsk::Do { command: Command::Next, .. });
        let moves_music = matches!(ask, LiveAsk::Do { command: Command::Adopt(_), .. });
        if matches!(ask, LiveAsk::Do { .. }) {
            // A newer command of ours: only its own confirmation can be continued (C52 (c)).
            peer.confirmed = None;
        }
        let exact_guard = matches!(&ask, LiveAsk::Do { command, .. } if !matches!(command, Command::VolumeStep { .. } | Command::Moved));
        let projection = match ask {
            LiveAsk::Do { command, against } if RemoteView::projects(&command) || matches!(command, Command::VolumeStep { .. }) => Some((command, against)),
            _ => None,
        };
        *last = number.get();
        let packet = ToPeer { to: target.place, nonce, kind: PeerKind::Ask, number: Some(number), payload };
        let (effect, deferred_ask) = if send_now {
            (Some(LiveEffect::Send { line: target.line, peer: packet, until_ms: Some(until_ms) }), None)
        } else {
            (None, Some(DeferredAsk { packet, offer: offered_applied }))
        };
        *slot = Some(Sent {
            id, sent_ms: turn.now_ms, until_ms, purpose, projection, expects, starts, tapped, moves_music, against: asked_against, proof_from: None, exact_guard,
            pressed_ms: turn.now_ms, retry: None, resend: false, selection_read: false, next, await_volume, await_mute,
            step_followers: Vec::new(), deferred_ask,
        });
        if effect.is_some() {
            self.note_ask_sent(turn.now_ms, pace);
        }
        Ok((id, effect))
    }

    pub fn give(&mut self, target: LivePeer, nonce: Nonce, turn: &mut LiveTurn<'_>) -> Option<LiveEffect> {
        if self.one_host_mode() {
            // One-host mode gives by the one-host path: an `adopt`, and only the judge's word
            // ends this device's sound (review MUST 7).
            return self.one_host_give(target, nonce, turn).into_iter().find(|effect| matches!(effect, LiveEffect::Send { .. }));
        }
        self.catch_up(turn);
        let facts = turn.player.facts();
        if facts.sounding_queue != Some(facts.queue_number) || !facts.playing {
            self.refuse_press(Some(target), nonce, PressRefusalReason::NoLocalPlayback);
            return None;
        }
        if self.selection.is_some() {
            self.refuse_press(Some(target), nonce, PressRefusalReason::RouteUnavailable);
            return None;
        }
        let handed = turn.player.handed();
        match self.give_queue(target, nonce, handed, turn) {
            Ok(send) => send,
            Err(reason) => {
                self.refuse_press(Some(target), nonce, reason);
                None
            }
        }
    }

    fn give_queue(&mut self, target: LivePeer, nonce: Nonce, handed: Handed, turn: &LiveTurn<'_>) -> Result<Option<LiveEffect>, PressRefusalReason> {
        // The steering give marks and then pauses this device; never in one-host mode.
        if self.one_host_mode() {
            return Err(PressRefusalReason::RouteUnavailable);
        }
        if self.rule.busy(turn.now_ms) || self.mark.is_some() {
            return Err(PressRefusalReason::LocalBusy);
        }
        let (adopt, left) = Adopt::fitted(&handed.songs, 0, handed.queued, handed.position, &handed.context)
            .ok_or(PressRefusalReason::InvalidInput)?;
        let sent = adopt.songs.len();
        let left = left.saturating_add(usize::try_from(handed.more).unwrap_or(usize::MAX));
        let command = Command::Adopt(adopt);
        let peer = self.peer(target).ok_or(PressRefusalReason::SelectionChanged)?;
        let against = peer.state.as_ref().filter(|heard| heard.fresh(turn.now_ms))
            .ok_or(PressRefusalReason::ViewUnavailable)?.state.against;
        let name = peer.name.clone();
        self.actionable(target, &command, against, turn)?;
        let player = self.player_version(turn.player.facts().queue_number);
        let giving = Giving::begin(player.generation, turn.now_ms);
        self.stage(target, LiveAsk::Do { command, against }, nonce, Purpose::Give { giving, player, sent, left, name }, turn)
            .map(|(_, effect)| effect)
    }

    #[allow(clippy::too_many_arguments)]
    fn ask_pull(&mut self, target: LivePeer, player: PlayerVersion, nonce: Nonce, continuing: bool,
        (took_ms, wait_until): (u64, Option<u64>), turn: &LiveTurn<'_>, out: &mut Vec<LiveEffect>) {
        let Some((peer, outcomes)) = self.peer_with_outcomes(target) else {
            self.refuse_press(Some(target), nonce, PressRefusalReason::SelectionChanged);
            return;
        };
        peer.discard_obsolete_look(outcomes);
        let name = peer.name.clone();
        let pull = Purpose::Pull { player, name: name.clone(), continuing, took_ms, wait_until };
        match self.stage(target, LiveAsk::Look(Want::Queue), nonce, pull, turn) {
            Ok((_, send)) => {
                out.extend(send);
                out.push(LiveEffect::Say(words::moving(self.here.this_lower())));
                if let Some((peer, outcomes)) = self.peer_with_outcomes(target) {
                    // What waited behind the take was not sent: a start among it is resolved under
                    // its own press, with the offer of what was tapped.
                    Self::drop_waiting_after_request(peer, out, Reply::Refused, outcomes, target, PressRefusalReason::HandoverStarted);
                }
                self.let_go();
            }
            Err(reason) => {
                let note = if continuing { words::queue_never_came(&name) } else { words::steering_presses_dropped(&name, 1) };
                out.push(self.say_move(note, Some(target.device), &name, Some(crate::link::notice::Reason::here("not-sent"))));
                self.press_outcomes.push(peer_press_refused(target, nonce, reason, true));
            }
        }
    }

    /// A saved queue can identify its source by account device number. While
    /// that exact device is live, request its current queue through Play here.
    /// An unanswered or refused handover must never start the saved copy.
    /// None leaves the saved copy to the caller and reports PressRoutedHere
    /// when a nonce was supplied.
    pub fn continue_from(&mut self, source: DeviceId, nonce: Option<Nonce>, turn: &mut LiveTurn<'_>) -> Option<Vec<LiveEffect>> {
        self.let_go();
        let Some((target, peer)) = self.session.as_ref().and_then(|session|
            session.peers.iter().find(|(_, peer)| peer.device == source).map(|(&place, peer)|
                (LivePeer { line: session.line, place, device: source }, peer)))
        else {
            if let Some(nonce) = nonce {
                self.press_outcomes.push(LiveEffect::PressRoutedHere { nonce });
            }
            return None;
        };
        if !self.authorized(target, turn) {
            if let Some(nonce) = nonce {
                self.press_outcomes.push(LiveEffect::PressRoutedHere { nonce });
            }
            return None;
        }
        if let Some(heard) = &peer.state {
            if heard.state.speaks != self.speaks() {
                let effect = self.say_move(words::update_to_move(&peer.name, heard.state.speaks, self.here), Some(source), &peer.name, Some(crate::link::notice::Reason::here("needs-update")));
                if let Some(nonce) = nonce {
                    self.refuse_press(Some(target), nonce, PressRefusalReason::IncompatiblePeer);
                }
                return Some(vec![effect]);
            }
            if heard.fresh(turn.now_ms) && !heard.state.playing {
                if let Some(nonce) = nonce {
                    self.press_outcomes.push(LiveEffect::PressRoutedHere { nonce });
                }
                return None;
            }
        }
        let Some(nonce) = nonce else { return Some(vec![self.say_move(words::no_random(self.here), Some(source), "", Some(crate::link::notice::Reason::here("no-random")))]) };
        self.catch_up(turn);
        let player = self.player_version(turn.player.facts().queue_number);
        let mut out = Vec::new();
        let now_ms = turn.now_ms;
        self.ask_pull(target, player, nonce, true, (now_ms, None), turn, &mut out);
        Some(out)
    }

    pub fn continuing(&self, nonce: Nonce) -> bool {
        let pending = |pull: &Pull| pull.continuing && pull.id.nonce == nonce;
        self.pull.as_ref().is_some_and(pending)
            || self.loaded_pull.as_ref().is_some_and(|loaded| pending(&loaded.pull))
            || self.session.as_ref().is_some_and(|session| session.peers.values().any(|peer| {
                peer.look.as_ref().is_some_and(|sent| sent.id.nonce == nonce && matches!(sent.purpose, Purpose::Pull { continuing: true, .. }))
                    || peer.outgoing.as_ref().is_some_and(|sent| matches!(sent.purpose, Purpose::StopGiver {
                        continuing: Some(id), ..
                    } if id.nonce == nonce))
            }))
    }

    pub fn play_here(&mut self, nonce: Nonce, turn: &mut LiveTurn<'_>) -> Vec<LiveEffect> {
        let Some(target) = self.selected_peer() else {
            self.refuse_missing_selection(None, nonce, true);
            return vec![LiveEffect::Say(words::NOT_HERE.into())];
        };
        self.catch_up(turn);
        let player = self.player_version(turn.player.facts().queue_number);
        self.enqueue(target, PressAction::PlayHere { player, wait_until: None }, None, nonce, turn)
    }

    /// Keep a PC take that had to wait for player evidence on its original line, with
    /// one deadline from the press through queue delivery and loading.
    pub fn play_here_with_bounded_wait(&mut self, nonce: Nonce, turn: &mut LiveTurn<'_>) -> Vec<LiveEffect> {
        if !self.one_host_mode() {
            return self.play_here(nonce, turn);
        }
        // PH1: with nobody the host, the music left here is taken as a host's is.
        let left = self.selected_peer().is_none().then(|| self.left_music(turn.now_ms, turn.authorized)).flatten();
        let Some(target) = self.selected_peer().or(left) else {
            self.refuse_missing_selection(None, nonce, true);
            // F16: a host shown but not reachable (held) is named, with the reason kept.
            let Some((device, name)) = self.selection.as_ref().map(|selection| (selection.device, selection.name.clone())) else {
                return vec![LiveEffect::Say(words::NOT_HERE.into())];
            };
            let mut out = Vec::new();
            self.say_take_end(Some(nonce), None, words::cannot_be_reached_to_move(&name), device, &name,
                crate::link::notice::Reason::here("not-live"), &mut out);
            return out;
        };
        // F16 rule 5: one take at a time, so one notice per take. Pressed again while the take
        // to this host is already under way (sent, loading or loaded), the press is that take:
        // replaced by it, with no words of its own (its outcome speaks for both). Recorded as
        // refused, it ends the person's run there as every take does (C52).
        if self.bounded_take_under_way(target) {
            self.record_press_refusal(Some(target), nonce, PressRefusalReason::Superseded, false);
            return Vec::new();
        }
        self.catch_up(turn);
        if let Some(side) = self.host.as_mut() {
            side.left_take = left.map(|_| nonce);
        }
        let player = self.player_version(turn.player.facts().queue_number);
        let wait_until = Some(turn.now_ms.saturating_add(crate::link::host::HELD_MS));
        self.enqueue(target, PressAction::PlayHere { player, wait_until }, None, nonce, turn)
    }

    /// Whether a bounded take waits to be sent (F16; the harness closes lines then).
    #[cfg(test)]
    pub(super) fn take_waiting(&self) -> bool {
        self.session.iter().flat_map(|session| session.peers.values())
            .any(|peer| peer.pressed.iter().any(|press| press.action.take_wait_until().is_some()))
    }

    /// Whether a bounded take from `target` is under way: its ask out, its queue loading, or
    /// loaded and starting.
    fn bounded_take_under_way(&self, target: LivePeer) -> bool {
        self.peer(target).and_then(|peer| peer.look.as_ref())
            .is_some_and(|sent| matches!(sent.purpose, Purpose::Pull { wait_until: Some(_), .. }))
            || self.pull.as_ref().is_some_and(|pull| pull.id.peer == target && pull.take().is_some())
            || self.loaded_pull.as_ref().is_some_and(|loaded| loaded.pull.id.peer == target && loaded.pull.take().is_some())
    }

    /// The next turn owed to a bounded take, whether waiting to send, sent, or loading.
    pub fn bounded_take_deadline(&self) -> Option<u64> {
        self.session.iter().flat_map(|session| session.peers.values()).flat_map(|peer| [
            peer.waiting_take_deadline(),
            peer.look.as_ref().filter(|sent| matches!(sent.purpose, Purpose::Pull { wait_until: Some(_), .. }))
                .map(|sent| sent.until_ms),
        ].into_iter().flatten())
            .chain(self.pull.as_ref().and_then(|pull| pull.wait_until))
            .chain((self.session.is_some() && !self.press_outcomes.ended_takes.is_empty()).then_some(self.look_clock_ms))
            .min()
    }

    fn take_sent(&mut self, id: AskId) -> Option<Sent> {
        let peer = self.peer_mut(id.peer)?;
        peer.outgoing.take_if(|sent| sent.id == id)
            .or_else(|| peer.look.take_if(|sent| sent.id == id))
    }

    pub fn delivery(&mut self, line: LineId, reply: line::Reply) -> Vec<LiveEffect> {
        let Some(session) = self.session.as_mut().filter(|session| session.line == line) else { return Vec::new() };
        let Some(peer) = session.peers.get_mut(&reply.to) else { return Vec::new() };
        let mut out = Vec::new();
        let sent = peer.outgoing.take_if(|sent| sent.id.nonce == reply.nonce)
            .or_else(|| peer.look.take_if(|sent| sent.id.nonce == reply.nonce));
        if let Some(sent) = sent {
            let changed = matches!(sent.purpose, Purpose::Look(Want::Full))
                && peer.changed_press.take().is_some();
            let name = changed.then(|| peer.name.clone());
            let gone = matches!(reply.delivery, line::Delivery::NotThere);
            let reason = if gone { PressRefusalReason::SelectionChanged } else { PressRefusalReason::EarlierRefused };
            let followers = peer.refuse_followers(sent.id.peer, sent.id.nonce, reason, &mut self.press_outcomes);
            if gone {
                Self::drop_waiting_for(peer, Some(&mut out), Reply::NotDelivered, &mut self.press_outcomes, sent.id.peer, reason, TakeEnd::Gone);
            } else if !sent.purpose.reads() || peer.outgoing.is_none() {
                Self::drop_waiting_after_request(peer, &mut out, Reply::NotDelivered, &mut self.press_outcomes, sent.id.peer,
                    if sent.purpose.reads() { PressRefusalReason::ViewUnavailable } else { reason });
            }
            if let Some(name) = name {
                self.say_changed_press(sent.id.peer, &name, &mut out);
            }
            self.unsent(sent, true, followers, &mut out);
        }
        self.say_ended_takes(false, &mut out);
        self.resolve_dropped();
        out
    }

    /// Handle a delivery result and give an independent queued key the freed slot on this turn.
    pub fn delivery_on_turn(&mut self, line: LineId, reply: line::Reply, turn: &LiveTurn<'_>) -> Vec<LiveEffect> {
        let mut out = self.delivery(line, reply);
        if let Some(target) = self.selected_peer().filter(|target| target.line == line) {
            self.send_waiting_step(target, turn, &mut out);
        }
        out
    }

    fn unsent(&mut self, sent: Sent, not_delivered: bool, followers: usize, out: &mut Vec<LiveEffect>) {
        if sent.resend && sent.deferred_ask.is_some() {
            if let Purpose::Command(name) = &sent.purpose {
                let refusal = changed_refusal(sent.id.peer.line, sent.id.peer.device, name, self.here);
                keep_scoped_refusal(&mut self.retired_refusals, refusal);
            }
            return;
        }
        let not_delivered = not_delivered || sent.deferred_ask.is_some();
        if !sent.purpose.reads() {
            self.resolved_press(sent.id.nonce, sent.id.peer.device, if not_delivered { Reply::NotDelivered } else { Reply::NoAnswer },
                sent.starts, sent.tapped.clone());
        }
        let outcome = if not_delivered {
            out.extend(sent.press_ids().map(LiveEffect::NotDelivered));
            Outcome::NotReached
        } else {
            out.extend(sent.press_ids().map(LiveEffect::Unknown));
            Outcome::Unknown
        };
        if self.press_outcomes.offer_taken.contains(&sent.id.nonce) {
            return;
        }
        let with_followers = |mut message: String| {
            if followers > 0 {
                message.push(' ');
                message.push_str(&words::press_chain_count(followers));
            }
            message
        };
        let mut bounded_take = None;
        let mut take_reason = None;
        let mut took = false;
        let note = match sent.purpose {
            Purpose::Give { name, sent, left, .. } => Some((words::gave(
                if not_delivered { Gave::NotReached } else { Gave::Unknown }, &name, left, sent, self.here,
            ), name)),
            // (A bounded take ended before its own deadline, or not delivered, or its host gone
            // from the roster: the host could not be reached.)
            Purpose::Pull { name, wait_until, .. } => {
                let gone = not_delivered || self.peer(sent.id.peer).is_none()
                    || wait_until.is_some_and(|at| self.look_clock_ms < at);
                bounded_take = wait_until.map(|_| sent.id.nonce);
                // (F16 M5: the reason says what the words say: its host gone, or its own time.)
                take_reason = wait_until.map(|_| if gone { crate::link::notice::Reason::server("device-gone") }
                    else { crate::link::notice::Reason::here("timed-out") });
                Some((Self::pull_never_came(&name, wait_until.is_some(), gone), name))
            }
            Purpose::StopGiver { name, .. } => {
                took = true;
                Some((words::took(outcome, &name), name))
            }
            Purpose::Pause(name) | Purpose::Command(name) | Purpose::PaintedTransport(name) | Purpose::Add { name, .. }
            | Purpose::PlayThere { name, .. } => {
                if self.here == Here::Pc && !sent.resend {
                    let message = with_followers(words::pc_press_outcome(outcome, &name, false));
                    self.say_pc_press_notice(sent.id, &name, outcome, message, out);
                    return;
                }
                Some((words::outcome(outcome, &name), name))
            }
            _ => None,
        };
        // (Not delivered: the server said so. No answer: a time limit here ran out, C36.)
        let reason = if not_delivered {
            crate::link::notice::Reason::server("not-delivered")
        } else {
            crate::link::notice::Reason::here("no-answer")
        };
        if let Some((note, name)) = note {
            let note = with_followers(note);
            let target = sent.id.peer;
            if sent.resend {
                let refusal = scoped_refusal(target.line, target.device, &name, &note, Some(reason));
                keep_scoped_refusal(&mut self.retired_refusals, refusal);
            } else {
                let ended = if took { TakeSaid::PlaysHere } else if bounded_take.is_some() { TakeSaid::NothingMoved } else { TakeSaid::Other };
                self.say_take_as(ended, bounded_take, None, note, target.device, &name, take_reason.unwrap_or(reason), out);
            }
        }
    }

    fn say_changed_press(&self, target: LivePeer, name: &str, out: &mut Vec<LiveEffect>) {
        out.push(LiveEffect::ScopedRefusal(changed_refusal(target.line, target.device, name, self.here)));
    }

    fn retry_changed_press(&mut self, look: AskId, full: bool, turn: &LiveTurn<'_>, out: &mut Vec<LiveEffect>) {
        let selected = self.selected_peer() == Some(look.peer);
        let speaks = self.speaks();
        let Some(peer) = self.peer_mut(look.peer) else { return };
        let Some(press) = peer.changed_press.take() else { return };
        let name = peer.name.clone();
        if full && selected && turn.now_ms < press.until_ms()
            && let Some(heard) = peer.state.as_ref().filter(|heard| heard.state.speaks == speaks)
            && let Some(command) = press.intent.still_means(heard)
        {
            let ask = LiveAsk::Do { command, against: heard.state.against };
            if let Ok((_, send)) = self.stage(look.peer, ask, press.nonce(look.nonce), Purpose::Command(name.clone()), turn) {
                if let Some(sent) = self.peer_mut(look.peer).and_then(|peer| peer.outgoing.as_mut()) {
                    sent.pressed_ms = press.pressed_ms;
                    sent.resend = true;
                    if sent.deferred_ask.is_some() {
                        sent.until_ms = sent.until_ms.min(press.until_ms());
                    }
                }
                out.extend(send);
                return;
            }
        }
        self.say_changed_press(look.peer, &name, out);
    }

    fn receive_answer(&mut self, id: AskId, answer: Option<LiveAnswer>, state: Option<LiveState>, turn: &mut LiveTurn<'_>) -> Vec<LiveEffect> {
        let speaks = self.speaks();
        let confirmed_offer = if answer.is_none()
            && let Some(state) = state.as_ref().filter(|state| state.full.is_some() && state.queue.is_none())
            && let Some(peer) = self.peer_mut(id.peer)
        {
            let legacy = match state.applied {
                Some(AppliedState::Confirmed { mask, .. }) if state.speaks == SPEAKS => mask & LEGACY_BITS,
                _ => 0,
            };
            let player = state.player_applied.as_ref().and_then(|sample| sample.mask)
                .filter(|_| state.speaks == speaks).unwrap_or(0) & PLAYER_BITS;
            peer.applied.classify(id, legacy | player)
        } else {
            false
        };
        let Some(sent) = self.peer(id.peer).and_then(|peer|
            [&peer.outgoing, &peer.look].into_iter().flatten().find(|sent| sent.id == id && sent.deferred_ask.is_none())
        ) else {
            return Vec::new();
        };
        let look = sent.purpose.reads();
        if matches!(answer, Some(LiveAnswer::Added(_))) && !matches!(&sent.purpose, Purpose::Add { .. }) {
            return Vec::new();
        }
        let valid = if look {
            (state.is_some() && answer.is_none()) || matches!(answer, Some(LiveAnswer::Refused(_)))
        } else {
            answer.is_some()
        };
        if !valid {
            return Vec::new();
        }
        let Some(mut sent) = self.take_sent(id) else { return Vec::new() };
        let mut out = Vec::new();
        if turn.now_ms >= sent.until_ms {
            if matches!(sent.purpose, Purpose::Look(Want::Full)) {
                self.retry_changed_press(id, false, turn, &mut out);
            }
            if let (Some(LiveAnswer::Changed), Purpose::Give { player, name, sent: songs, left, .. }) = (answer, &sent.purpose) {
                self.catch_up(turn);
                let current = self.player_version(turn.player.facts().queue_number);
                let gave = if current != *player {
                    Gave::StartedAndThisChanged
                } else {
                    Gave::StartedLate
                };
                out.push(LiveEffect::Answered { id, answer });
                let reason = crate::link::notice::Reason::here(if gave == Gave::StartedLate { "started-late" } else { "this-changed" });
                let words = words::gave(gave, name, *left, *songs, self.here);
                let name = name.clone();
                self.say_about(words, id.peer.device, &name, Some(reason), &mut out);
            } else {
                let mut followers = 0;
                if let Some((peer, outcomes)) = self.peer_with_outcomes(id.peer) && (!look || peer.outgoing.is_none()) {
                    followers = peer.refuse_followers(id.peer, id.nonce, PressRefusalReason::Expired, outcomes);
                    Self::drop_waiting_after_request(peer, &mut out, Reply::NoAnswer, outcomes, id.peer, PressRefusalReason::Expired);
                }
                self.unsent(sent, false, followers, &mut out);
                self.send_waiting_step(id.peer, turn, &mut out);
            }
            return out;
        }
        if let Some(theirs) = state.as_ref().and_then(|state| state.clock) && let Some(peer) = self.peer_mut(id.peer) {
            peer.clock = Some(press_age::ClockAhead::heard(peer.clock, theirs, sent.sent_ms, turn.now_ms));
        }
        out.extend(sent.press_ids().map(|id| LiveEffect::Answered { id, answer }));
        if let Purpose::Look(want) = &sent.purpose {
            if let Some(state) = state.filter(|state| matches!((want, &state.full, &state.queue),
                (Want::Brief, None, None) | (Want::Full, Some(_), None)))
            {
                if *want == Want::Full {
                    if state.player_applied.as_ref().is_some_and(|facts| !facts.sound_notice) {
                        self.observe_player_facts(id.peer, &state, true, turn);
                    }
                    match state.applied {
                        Some(AppliedState::Confirmed { sample, .. }) if confirmed_offer => {
                            self.observe_volume(id.peer, &state, sample, state.full.as_ref().unwrap().volume);
                        }
                        Some(AppliedState::Volume { sample, volume }) => {
                            self.observe_volume(id.peer, &state, sample, volume);
                        }
                        _ => {}
                    }
                }
                let usable = !state.busy && state.speaks == speaks;
                let refreshed = self.hear_state(id.peer, state, sent.sent_ms, turn.now_ms, None);
                if *want == Want::Full {
                    self.retry_changed_press(id, refreshed, turn, &mut out);
                }
                let steered = self.selected_peer() == Some(id.peer);
                if let Some(peer) = self.peer_mut(id.peer) && steered && *want == Want::Full {
                    // A Full already in flight can supply the reselected host's view.
                    if refreshed && usable {
                        peer.volume_read_at = None;
                    }
                    if refreshed && matches!(peer.look_owed, Some(LookOwed::Selection)) {
                        peer.look_owed = None;
                        peer.discovery_prompted = false;
                    }
                    if !Self::as_expected(peer, turn.now_ms) {
                        peer.owe_after_command(turn.now_ms);
                    }
                }
                self.send_waiting(id.peer, turn, &mut out);
            } else {
                if *want == Want::Full {
                    self.retry_changed_press(id, false, turn, &mut out);
                }
                if let Some((peer, outcomes)) = self.peer_with_outcomes(id.peer) && peer.outgoing.is_none() {
                    Self::drop_waiting_after_request(peer, &mut out, Reply::Refused, outcomes, id.peer, PressRefusalReason::ViewUnavailable);
                }
            }
            return out;
        }
        if let Purpose::Pull { player, name, continuing, took_ms, wait_until } = sent.purpose {
            self.pull_reply(sent.id, sent.sent_ms, (took_ms, wait_until), player, name, continuing, state, turn, &mut out);
            return out;
        }
        let outcome = match answer {
            Some(LiveAnswer::Changed | LiveAnswer::Done | LiveAnswer::AlreadySo | LiveAnswer::Added(_)) => Outcome::Done,
            Some(LiveAnswer::Refused(why)) => Outcome::Refused(why),
            None => return out,
        };
        let mut refresh = false;
        let steer = !self.one_host_mode();
        if steer && outcome == Outcome::Refused(Why::Changed)
            && self.selected_peer() == Some(id.peer)
            && let Some((peer, outcomes)) = self.peer_with_outcomes(id.peer)
        {
            let retry = sent.retry.take().filter(|_| turn.now_ms.saturating_sub(sent.pressed_ms) < RETRY_PRESS_MS
                && peer.pressed.iter().all(Pressed::is_volume_step)
                && peer.look.as_ref().is_none_or(|read| matches!(read.purpose, Purpose::Look(_))));
            refresh = sent.next || retry.is_some();
            if refresh {
                peer.expire_full_wait(turn.now_ms);
                // A bare changed refusal identifies no new song to time.
                peer.full_wait = None;
                peer.display.take_if(|display| !display.from_notice);
                // Samples requested before this refusal cannot resolve it. A fresh Full is due now.
                peer.discard_obsolete_look(outcomes);
                peer.state = None;
                peer.confirming = None;
                peer.expect = None;
                peer.last_look = None;
            }
            if let Some(intent) = retry {
                peer.changed_press = Some(ChangedPress { intent, nonce: id.nonce, pressed_ms: sent.pressed_ms });
                return out;
            }
        }
        self.resolved_press(id.nonce, id.peer.device, if outcome == Outcome::Done { Reply::Done } else { Reply::Refused }, sent.starts, sent.tapped.clone());
        let one_host = self.one_host_mode();
        if outcome == Outcome::Done && let Some(peer) = self.peer_mut(id.peer) {
            let proof = sent.chain_answer(answer, state.as_ref(), speaks);
            // C52: a press of the run, confirmed exactly, adds its version to the run's own.
            peer.confirmed = proof.zip(peer.run.as_mut().filter(|run| run.members.contains(&id.nonce))).map(|(produced, run)| {
                run.produced(produced);
                ConfirmedPress { nonce: id.nonce, produced, at_ms: turn.now_ms }
            });
            for press in &mut peer.pressed {
                if matches!(press.chain, Some(PressChain::After(nonce)) if nonce == id.nonce) {
                    press.chain = Some(proof.map_or(PressChain::Unconfirmed, PressChain::At));
                }
            }
        }
        let phone_play_refused = self.here == Here::Pc && matches!(&sent.projection, Some((Command::Play, _)))
            && self.peer(id.peer).is_some_and(|peer| peer.kind == DeviceKind::Phone);
        if outcome == Outcome::Done
            && let (Some(before), Some(state)) = (sent.against, state.as_ref())
            && state.speaks == speaks
            && let Some(peer) = self.peer_mut(id.peer)
        {
            let after = state.against;
            let same_entry = before.queue_number == after.queue_number
                && (before.at.generation == after.at.generation
                    || before.at.generation.checked_add(1) == Some(after.at.generation)
                    && sent.projection.as_ref().is_some_and(|(command, _)|
                        matches!(command, Command::Volume { .. } | Command::Seek { .. } | Command::Play | Command::Pause)));
            if same_entry {
                let first = peer.same_song_since.filter(|(_, last)| player_order(*last) == player_order(before))
                    .map_or(before.at.generation, |(first, _)| first);
                peer.same_song_since = Some((first, after));
            } else {
                peer.same_song_since = None;
            }
            let same_song_since = peer.same_song_since;
            for press in &mut peer.pressed {
                if let PressAction::PaintedTransport { song, .. } = &mut press.action {
                    song.advance(same_song_since);
                } else if one_host
                    && !matches!(press.action.command(), Some(Command::Jump { .. }))
                    && (!matches!(press.action.command(), Some(Command::Seek { .. })) || same_entry)
                    && press.original.is_some_and(|old| player_order(old) == player_order(before))
                {
                    press.original = Some(after);
                }
            }
        }
        let step = sent.projection.as_ref().is_some_and(|(command, _)| command.is_volume_step());
        let steered = self.selected_peer() == Some(id.peer);
        if let Some(state) = state.filter(|_| !refresh) {
            let sample = state.applied;
            // An intervening player change still fences the details. Relative
            // volume receipts can supply measurements even over that fence.
            let exact_ack = sent.projection.as_ref().is_some_and(|(command, before)| {
                (command.is_volume() || matches!(command, Command::Seek { .. }))
                    && state.against.queue_number == before.queue_number
                    && match answer {
                        Some(LiveAnswer::Changed) => before.at.generation.checked_add(1) == Some(state.against.at.generation),
                        Some(LiveAnswer::Done) if command.is_volume() => before.at.generation.checked_add(1) == Some(state.against.at.generation),
                        Some(LiveAnswer::AlreadySo) => state.against.at.generation == before.at.generation,
                        _ => false,
                    }
            });
            let absolute = sent.projection.as_ref().is_some_and(|(command, _)| matches!(command, Command::Volume { .. }));
            let has_full = state.full.is_some();
            let volume_receipt = sent.await_volume && if step {
                matches!(answer, Some(LiveAnswer::Changed | LiveAnswer::AlreadySo))
            } else {
                exact_ack && sent.projection.as_ref().is_some_and(|(command, _)| command.is_volume())
            };
            if outcome == Outcome::Done && state.player_applied.as_ref().is_some_and(|facts| !facts.sound_notice && facts.mask.is_none()) {
                self.observe_player_facts(id.peer, &state, sent.await_mute, turn);
            }
            let compatible = state.speaks == self.speaks();
            // Apply measured volume on the target's version and serial. Track
            // and queue state still goes through the request-time fence below.
            let measured = if volume_receipt && let Some(AppliedState::Volume { sample, volume }) = sample
                && self.observe_volume(id.peer, &state, sample, volume)
            {
                out.push(LiveEffect::VolumeApplied { id, level: volume });
                true
            } else {
                false
            };
            // A newer accepted sample may already cover this measured receipt.
            let volume_known = measured || volume_receipt && compatible && matches!(sample, Some(AppliedState::Volume { .. }))
                && self.peer(id.peer).is_some_and(|peer| peer.applied.knows_level_at(state.against));
            let confirmed = sent.projection.filter(|_| exact_ack && (!step || measured))
                .map(|(command, before)| (command, before, answer == Some(LiveAnswer::AlreadySo), measured));
            let accepted = self.hear_state(id.peer, state, sent.sent_ms, turn.now_ms, confirmed);
            // The steered device moved on past the full view shown (a Next, a Play, a Pause):
            // the view is stale until a full look, owed now rather than at the next periodic
            // one, up to `LOOK_EVERY_MS` away (W31).
            // So too when the answer finds it not yet as the command should leave it (Next
            // answered while the next song loads): looked again until it is (`Peer::expect`).
            if let Some(peer) = self.peer_mut(id.peer)
                && steered && outcome == Outcome::Done
            {
                // A command with no expectation of its own (a volume change) leaves a standing
                // one as it is (W31 review, LATER 2).
                if let Some(playing) = sent.expects {
                    peer.expect = Some(Expect { playing, since_ms: turn.now_ms });
                }
                if volume_known {
                    peer.volume_read_at = None;
                } else if accepted && compatible && absolute {
                    peer.volume_read_at = (exact_ack && !has_full
                        && peer.state.as_ref().is_some_and(|heard| heard.view.is_some()))
                        .then_some(turn.now_ms.saturating_add(ABSOLUTE_VOLUME_SEND_MS));
                }
                if peer.state.as_ref().is_some_and(|heard| heard.view.is_none()) || !Self::as_expected(peer, turn.now_ms) {
                    if step {
                        peer.owe_after_step(turn.now_ms);
                    } else {
                        peer.owe_after_command(turn.now_ms);
                    }
                }
                if steer && accepted && compatible && peer.full_wait.is_none()
                    && let Some(heard) = &peer.state
                    && (heard.view.is_none() || peer.confirming.is_some())
                    && peer.display.as_ref().is_some_and(|display| display.against == heard.state.against)
                {
                    peer.full_wait = Some(FullWait {
                        against: heard.state.against, title: heard.state.title.clone(), artist: heard.state.artist.clone(),
                        answered_ms: turn.now_ms,
                    });
                }
            }
        } else if let Some(peer) = self.peer_mut(id.peer) {
            // A bare answer cannot be used as the basis of the next press.
            if steer && outcome != Outcome::Refused(Why::Busy) {
                peer.display.take_if(|display| !display.from_notice);
            }
            peer.state = None;
            peer.confirming = None;
            if step {
                if steered {
                    peer.owe_after_step(turn.now_ms);
                }
            } else {
                peer.prompt_discovery(one_host);
            }
        }
        let mut stopped_chain = None;
        if let Some((peer, outcomes)) = self.peer_with_outcomes(id.peer) {
            if outcome != Outcome::Done {
                let waiting = peer.pressed.len();
                let mut kept = None;
                let mut refused = id.nonce;
                let mut stopped = false;
                peer.pressed.retain(|press| {
                    if press.is_volume_step() && !one_host {
                        return true;
                    }
                    // F16: a refused command before a bounded take does not end it.
                    if press.action.take_wait_until().is_some() {
                        return true;
                    }
                    let keep = match press.playback_chain() {
                        None => press.action.names_a_start() || one_host && press.action.starts(),
                        Some(PressChain::After(nonce)) => kept == Some(nonce),
                        _ => false,
                    };
                    if keep {
                        kept = Some(press.nonce);
                    } else {
                        let follows_refusal = matches!(press.chain, Some(PressChain::After(nonce)) if nonce == refused);
                        stopped |= press.action.follows_playback() && follows_refusal;
                        let reason = if press.action.follows_playback() && !follows_refusal {
                            PressRefusalReason::ViewUnavailable
                        } else {
                            PressRefusalReason::EarlierRefused
                        };
                        outcomes.push(peer_press_refused(id.peer, press.nonce, reason, true));
                        refused = press.nonce;
                    }
                    keep
                });
                let dropped = waiting - peer.pressed.len();
                if stopped {
                    stopped_chain = Some((peer.name.clone(), dropped + 1));
                } else if dropped > 0 {
                    out.push(LiveEffect::Say(words::steering_presses_dropped(&peer.name, dropped)));
                }
            } else if !peer.pressed.is_empty() && peer.state.as_ref().is_none_or(|heard| !heard.fresh(turn.now_ms)) {
                // An ambient look may have been sampled before this command.
                // Request newer evidence before sending the next press.
                peer.discard_obsolete_look(outcomes);
                if !step {
                    peer.prompt_discovery(one_host);
                }
            }
        }
        let grouped = stopped_chain.is_some() && matches!(sent.purpose, Purpose::Pause(_) | Purpose::Command(_)
            | Purpose::PaintedTransport(_) | Purpose::Add { .. } | Purpose::PlayThere { .. });
        if grouped && let Some((name, count)) = stopped_chain {
            let message = if outcome == Outcome::Refused(Why::Changed) {
                words::press_chain_changed(&name, count)
            } else {
                let cause = if self.here == Here::Pc { words::pc_press_outcome(outcome, &name, phone_play_refused) }
                    else { words::outcome(outcome, &name) };
                format!("{cause} {}", words::press_chain_count(count))
            };
            if self.here == Here::Pc {
                self.say_pc_press_notice(id, &name, outcome, message, &mut out);
            } else {
                self.say_about(message, id.peer.device, &name, refused_by(outcome), &mut out);
            }
        }
        match sent.purpose {
            Purpose::Give { giving, player, sent: songs, left, name } => {
                self.catch_up(turn);
                let current = self.player_version(turn.player.facts().queue_number);
                // A no-op receipt is never evidence that the taker audibly took the queue.
                let gave = if answer == Some(LiveAnswer::AlreadySo) {
                    Gave::Stayed(Why::Cannot)
                } else if outcome == Outcome::Done && current.queue_number != player.queue_number {
                    Gave::StartedAndThisChanged
                } else {
                    giving.ends(outcome, current.generation, turn.now_ms)
                };
                if gave == Gave::Moved {
                    let handoff = Handoff::Give { id, giving, name, sent: songs, left };
                    self.begin_mark(handoff, player, sent.until_ms, turn, &mut out);
                } else {
                    // (C36) Who decided it: an "already so" answer proves no move (decided
                    // here); a refusal is the other device's own; the rest are times here.
                    let reason = match (answer, gave) {
                        (Some(LiveAnswer::AlreadySo), _) => crate::link::notice::Reason::here("already-so"),
                        (_, Gave::Stayed(why)) => crate::link::notice::Reason::device(why),
                        (_, Gave::StartedLate) => crate::link::notice::Reason::here("started-late"),
                        (_, Gave::StartedAndThisChanged) => crate::link::notice::Reason::here("this-changed"),
                        (_, Gave::NotReached) => crate::link::notice::Reason::server("not-delivered"),
                        _ => crate::link::notice::Reason::here("no-answer"),
                    };
                    let words = words::gave(gave, &name, left, songs, self.here);
                    self.say_about(words, id.peer.device, &name, Some(reason), &mut out);
                }
            }
            Purpose::Pause(name) if !grouped => {
                if self.here == Here::Pc && outcome != Outcome::Done {
                    self.say_pc_press_outcome(id, &name, outcome, false, &mut out);
                } else {
                    let words = if outcome == Outcome::Done { words::paused(&name) } else { words::outcome(outcome, &name) };
                    self.say_about(words, id.peer.device, &name, refused_by(outcome), &mut out);
                }
            }
            Purpose::StopGiver { name, continuing } => {
                if outcome == Outcome::Done && let Some(id) = continuing {
                    out.push(LiveEffect::Continued(id));
                }
                // (F16 M6: says this device plays now, typed.)
                let mut said = crate::link::notice::Said::plain(&words::took(outcome, &name));
                said.about = Some(id.peer.device);
                said.name = name.clone();
                said.reason = refused_by(outcome);
                said.plays_here = true;
                out.push(self.say_recorded(said));
            }
            Purpose::Add { name, requested, sent } if matches!(answer, Some(LiveAnswer::Added(_))) => {
                if let Some(LiveAnswer::Added(count)) = answer {
                    out.push(LiveEffect::Say(words::added_from_list(count, sent, requested, &name)));
                }
            }
            Purpose::PlayThere { name, sent, left } if left > 0 && outcome == Outcome::Done => {
                out.push(LiveEffect::Say(words::sent_part_of_list(sent, sent + left, &name)));
            }
            Purpose::PaintedTransport(name) if !grouped && outcome == Outcome::Refused(Why::Changed) => {
                // A receiving generation fence can race even a fresh sample.
                // Its refusal does not identify the entry that won that race.
                let note = self.say_move(words::press_song_unknown(&name), Some(id.peer.device), &name,
                    Some(crate::link::notice::Reason::device(Why::Changed)));
                out.push(note);
            }
            Purpose::Command(name) if !grouped && !one_host && outcome == Outcome::Refused(Why::Changed) => {
                self.say_changed_press(id.peer, &name, &mut out);
            }
            // One-host mode's move, refused there. (Paused here since, nothing plays on: the words
            // are any refused press's.)
            Purpose::Command(name) if !grouped && one_host && self.here == Here::Pc && sent.moves_music
                && outcome == Outcome::Refused(Why::Cannot) && turn.player.facts().playing => {
                let words = words::gave(Gave::Stayed(Why::Cannot), &name, 0, 0, self.here);
                self.say_pc_press_notice(id, &name, outcome, words, &mut out);
            }
            Purpose::Command(name) | Purpose::PaintedTransport(name) | Purpose::Add { name, .. }
                | Purpose::PlayThere { name, .. } if !grouped && outcome != Outcome::Done => {
                if self.here == Here::Pc {
                    self.say_pc_press_outcome(id, &name, outcome, phone_play_refused, &mut out);
                } else {
                    self.say_about(words::outcome(outcome, &name), id.peer.device, &name, refused_by(outcome), &mut out);
                }
            }
            _ => {}
        }
        self.send_waiting(id.peer, turn, &mut out);
        out
    }

    // Equal-version frames from a peer arrive in the order it sent them. A notice can
    // update the audible state without changing the generation (e.g. after buffering).
    // Only a correlated reply can renew command evidence or establish a Full view.
    fn observe_volume(&mut self, id: LivePeer, state: &LiveState, sample: u64, level: f64) -> bool {
        if state.speaks != SPEAKS || self.selected_peer() != Some(id) {
            return false;
        }
        let Some(peer) = self.peer_mut(id) else { return false };
        peer.applied.confirmed()
            && peer.last_state().is_none_or(|last| player_order(state.against) >= player_order(last.against))
            && peer.applied.heard(sample, state.against, level, state.can_set_volume)
    }

    fn notice_state(&mut self, id: LivePeer, state: &LiveState, now_ms: u64) {
        let selected = self.selected_peer() == Some(id);
        let steer = !self.one_host_mode();
        let speaks = self.speaks();
        if steer && state.full.is_none() && state.queue.is_none()
            && let Some(AppliedState::Volume { sample, volume }) = state.applied
        {
            self.observe_volume(id, state, sample, volume);
        }
        let Some(peer) = self.peer_mut(id) else { return };
        let against = state.against;
        let notice = StateNotice { against, playing: state.playing };
        let order = state_order(against);
        if !steer && peer.last_state().is_none_or(|last| order >= state_order(last.against)) {
            peer.remember_display(id, state, now_ms, speaks, true);
        }
        if let Some(last) = peer.last_state() && order <= state_order(last.against) {
            if !steer || order < state_order(last.against) || notice.playing == last.playing {
                return;
            }
            let updated_view = if let Some(heard) = &mut peer.state {
                if heard.state.speaks != state.speaks {
                    return;
                }
                heard.state.playing = notice.playing;
                heard.view.as_mut().and_then(|view| {
                    view.player.full.position = view.player.position(now_ms);
                    view.player.heard_ms = now_ms;
                    view.player.playing = notice.playing;
                    view.confirmed_playing = notice.playing;
                    selected.then(|| view.clone())
                })
            } else {
                None
            };
            peer.notice = Some(notice);
            peer.remember_display(id, state, now_ms, speaks, true);
            peer.check_full_wait(state, now_ms, false);
            if selected {
                peer.notice_look_owed.get_or_insert(now_ms);
            }
            if let Some(view) = updated_view && let Some(selection) = self.selection.as_mut() {
                selection.last_view = Some(view);
            }
            return;
        }
        peer.notice = Some(notice);
        if steer {
            peer.notice_look_owed.get_or_insert(now_ms);
            peer.remember_display(id, state, now_ms, speaks, true);
            peer.check_full_wait(state, now_ms, false);
        } else {
            peer.prompt_discovery(true);
        }
        peer.state = None;
        if selected && let Some(selection) = self.selection.as_mut()
            && selection.last_view.as_ref().is_some_and(|view| view.against.queue_number != against.queue_number)
        {
            selection.last_view = None;
        }
    }

    /// Whether the steered device is as its last answered command should leave it (W31). The
    /// expectation is kept while it stands (`Expect::standing`), not let go at the first look
    /// that finds it so: a seek is answered while it still plays, and the buffering comes after.
    fn as_expected(peer: &mut Peer, now_ms: u64) -> bool {
        let Some(expect) = peer.expect else { return true };
        if !expect.standing(now_ms) {
            peer.expect = None;
            return true;
        }
        peer.state.as_ref().is_some_and(|heard| heard.state.playing == expect.playing)
    }

    /// A device that is not the one steered owes no look and expects nothing (W31 review,
    /// MUST 1): called wherever the selection changes, so that no owed time outlives it.
    pub(super) fn release_unselected(&mut self) {
        let selected = self.selected_peer();
        let Some(session) = self.session.as_mut() else { return };
        let line = session.line;
        for (place, peer) in &mut session.peers {
            let target = LivePeer { line, place: *place, device: peer.device };
            if selected != Some(target) {
                peer.refuse_steps(&mut self.press_outcomes, target, |_| Some(PressRefusalReason::SelectionChanged));
                peer.look_owed = None;
                if peer.state.is_some() {
                    peer.notice_look_owed = None;
                }
                peer.expect = None;
                peer.full_wait = None;
                if peer.changed_press.take().is_some() {
                    keep_changed_refusal(&mut self.retired_refusals, line, peer, self.here);
                }
                peer.clear_retry_intents();
            }
        }
    }

    fn hear_state(&mut self, id: LivePeer, state: LiveState, since_ms: u64, heard_ms: u64, confirmed: Option<(Command, Against, bool, bool)>) -> bool {
        let last_view = self.selection.as_ref()
            .filter(|_| self.selected_peer() == Some(id))
            .and_then(|selection| selection.last_view.clone());
        let selecting = self.selected_peer() == Some(id);
        let steer = !self.one_host_mode();
        let speaks = self.speaks();
        let one_host = self.one_host_mode();
        let Some((peer, outcomes)) = self.peer_with_outcomes(id) else { return false };
        if peer.notice.is_some_and(|notice| state_order(state.against) < state_order(notice.against))
            || peer.state.as_ref().is_some_and(|old|
                (state_order(state.against), since_ms) < (state_order(old.state.against), old.since_ms))
        {
            return false;
        }
        let view = if let Some(full) = state.full.clone() {
            if state.speaks == speaks {
                peer.applied.saw_full(state.against);
            }
            peer.end_heard(&full);
            peer.confirming = None;
            Some(RemoteView {
                peer: id, against: state.against, can_set_volume: state.can_set_volume, stale: false,
                confirmed_playing: state.playing, pending: false, player: View { full, playing: state.playing, heard_ms },
            })
        } else {
            let base = peer.state.take().and_then(|heard| heard.view).or(last_view);
            base.filter(|view| {
                view.peer == id && state.speaks == speaks && state.against.queue_number == view.against.queue_number
                    && (state.against.at.generation == view.against.at.generation
                        || confirmed.as_ref().is_some_and(|(_, before, _, _)| before.at.generation == view.against.at.generation))
            }).map(|mut view| {
                view.against = state.against;
                view.player.full.position = view.player.position(heard_ms);
                view.player.playing = state.playing;
                view.player.heard_ms = heard_ms;
                view.confirmed_playing = state.playing;
                view.can_set_volume = state.can_set_volume;
                if let Some((command, before, already_so, measured)) = confirmed {
                    // The exact acknowledgement preserves the track. Measured
                    // volume is reconciled separately from the detail view.
                    for press in &mut peer.pressed {
                        if matches!(press.action.command(), Some(Command::Seek { .. })) && press.original.is_some_and(|old|
                            old.queue_number == before.queue_number && old.at.generation == before.at.generation)
                        {
                            press.original = Some(state.against);
                        }
                    }
                    if command.is_volume() {
                        if measured && let Some(AppliedState::Volume { volume, .. }) = state.applied {
                            view.player.full.volume = volume;
                        } else if !already_so && !command.is_volume_step() {
                            view.player.at_once(&command, heard_ms);
                        }
                    } else {
                        view.player.at_once(&command, heard_ms);
                        peer.confirming = Some(state.against);
                        peer.prompt_discovery(one_host);
                        peer.discard_obsolete_look(outcomes);
                    }
                }
                view
            })
        };
        if state.speaks == speaks && let Some(view) = &view {
            peer.last_volume = Some(view.player.full.volume);
        }
        let new_view = selecting.then(|| view.clone()).flatten();
        let queue = state.against.queue_number;
        if steer {
            peer.remember_display(id, &state, since_ms, speaks, false);
            peer.check_full_wait(&state, heard_ms, state.speaks == speaks && state.full.is_some());
        } else if peer.display.as_ref().is_none_or(|display|
            (state_order(state.against), since_ms) >= (state_order(display.against), display.since_ms))
        {
            peer.remember_display(id, &state, since_ms, speaks, false);
        }
        // Steering follows the installation across a restart. Keep the new
        // place's update row, but don't replay waiting controls on either player.
        let release = steer && selecting && state.speaks != speaks;
        peer.state = Some(Heard { state, since_ms, view });
        if release {
            self.let_go();
        } else if selecting && let Some(selection) = self.selection.as_mut() {
            if new_view.is_some() || selection.last_view.as_ref().is_some_and(|old| old.against.queue_number != queue) {
                selection.last_view = new_view;
            }
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn pull_reply(&mut self, id: AskId, pressed_ms: u64, (took_ms, wait_until): (u64, Option<u64>),
        player: PlayerVersion, name: String, continuing: bool,
        state: Option<LiveState>, turn: &mut LiveTurn<'_>, out: &mut Vec<LiveEffect>) {
        self.catch_up(turn);
        let take = wait_until.map(|_| id.nonce);
        let device = id.peer.device;
        // (In one-host mode the selection is the host being followed, not a choice here.)
        if player != self.player_version(turn.player.facts().queue_number) || (self.selection.is_some() && !self.one_host_mode()) {
            self.say_take_end(take, None, words::chosen_here_meanwhile(&name), device, &name, crate::link::notice::Reason::here("this-changed"), out);
            return;
        }
        let Some(mut state) = state else {
            // (F16 rule 4: the host did answer; a bounded take says it sent no queue.)
            let note = if take.is_some() { words::answered_without_queue(&name) } else { words::queue_never_came(&name) };
            self.say_take_end(take, None, note, device, &name, crate::link::notice::Reason::device_state("no-state"), out);
            return;
        };
        if state.speaks != self.speaks() {
            self.say_take_end(take, None, words::update_to_move(&name, state.speaks, self.here), device, &name,
                crate::link::notice::Reason::here("needs-update"), out);
            return;
        }
        if continuing && !state.playing {
            out.push(LiveEffect::ContinueSaved(id));
            return;
        }
        // One-host mode takes a paused host's music too, and holds it (4.7).
        if state.busy || (!state.playing && !self.one_host_mode()) {
            let cause = if state.busy { "busy" } else { "not-playing" };
            self.say_take_end(take, None, words::cannot_get_playing_queue(&name), device, &name, crate::link::notice::Reason::device_state(cause), out);
            return;
        }
        let Some(handed) = state.queue.take().filter(|handed| !handed.songs.is_empty()) else {
            self.say_take_end(take, None, words::cannot_get_playing_queue(&name), device, &name, crate::link::notice::Reason::device_state("empty"), out);
            return;
        };
        let source = state.against;
        // One-host mode: a host that means to play (buffering, or a stall) is given as playing.
        let paused = !state.intends.filter(|_| self.one_host_mode()).unwrap_or(state.playing);
        self.hear_state(id.peer, state, pressed_ms, turn.now_ms, None);
        // MARK 2: nothing on the wire names the list; the giver's own facts for this very
        // queue do, if it served them.
        let list = self.peer(id.peer).and_then(|peer| peer.observed_player_facts(source, turn.now_ms).list)
            .filter(SourceList::valid);
        out.push(LiveEffect::LoadPull { id, queue: handed.clone() });
        // One-host mode times the take, and its deadline, from the press (review MUST 6); the
        // send time stays the evidence's age. Steer mode is as it was.
        let pressed_ms = if self.one_host_mode() { took_ms } else { pressed_ms };
        self.pull = Some(Pull { id, name, source, handed, player, pressed_ms, wait_until, continuing, paused, list });
    }

    pub fn finish_pull(&mut self, id: AskId, library: &dyn Library, turn: &mut LiveTurn<'_>) -> Vec<LiveEffect> {
        let mut out = Vec::new();
        let Some(pull) = self.pull.take_if(|pull| pull.id == id) else { return out };
        self.catch_up(turn);
        // PH1: a take of left music loads only while that music is still left here (another
        // device started meanwhile keeps the turn).
        if let Some(end) = self.left_take_lost(id.nonce, id.peer.device) {
            if let Some(side) = self.host.as_mut() {
                side.left_take = None;
            }
            let said = match end {
                TakeEnd::Elsewhere => Some((words::MOVED_ELSEWHERE.to_owned(), crate::link::notice::Reason::here("moved-elsewhere"))),
                TakeEnd::HostHere => None,
                _ => Some((words::cannot_get_playing_queue(&pull.name), crate::link::notice::Reason::here("no-host"))),
            };
            if let Some((words, why)) = said {
                self.say_take_end(pull.take(), None, words, id.peer.device, &pull.name, why, &mut out);
            }
            return out;
        }
        if let Some(side) = self.host.as_mut().filter(|side| side.left_take == Some(id.nonce)) {
            side.left_take = None;
        }
        let before = turn.player.facts().queue_number;
        if !self.authorized(id.peer, turn) || turn.now_ms >= pull.until_ms() {
            let gone = !self.authorized(id.peer, turn);
            let reason = if gone { crate::link::notice::Reason::server("device-gone") } else { crate::link::notice::Reason::here("too-late") };
            self.say_take_end(pull.take(), None, Self::pull_never_came(&pull.name, pull.wait_until.is_some(), gone),
                id.peer.device, &pull.name, reason, &mut out);
            return out;
        }
        if self.player_version(before) != pull.player || (self.selection.is_some() && !self.one_host_mode()) {
            self.say_take_end(pull.take(), None, words::chosen_here_meanwhile(&pull.name), id.peer.device, &pull.name,
                crate::link::notice::Reason::here("this-changed"), &mut out);
            return out;
        }
        let (songs, begin) = known(library, &pull.handed.songs, 0, pull.handed.queued);
        if songs.is_empty() {
            self.say_take_end(pull.take(), None, words::none_of_those_songs(&pull.name, self.here), id.peer.device, &pull.name,
                crate::link::notice::Reason::here("not-in-library"), &mut out);
            return out;
        }
        if !self.authorized(id.peer, turn) {
            self.say_take_end(pull.take(), None, Self::pull_never_came(&pull.name, pull.wait_until.is_some(), true),
                id.peer.device, &pull.name, crate::link::notice::Reason::server("device-gone"), &mut out);
            return out;
        }
        let adopt = Adopt {
            songs: pull.handed.songs.clone(), index: 0, queued: pull.handed.queued,
            position: pull.handed.position, context: pull.handed.context.clone(),
            list: pull.list.clone(), any_start: false,
        };
        let command = if self.one_host_mode() && pull.paused { Command::AdoptPaused(adopt) } else { Command::Adopt(adopt) };
        turn.player.carry_out(&command, &Ready::Queue(songs, begin), Who::Here);
        let queue = turn.player.facts().queue_number;
        if queue == before {
            self.say_take_end(pull.take(), None, words::could_not_load_here(&pull.name, self.here), id.peer.device, &pull.name,
                crate::link::notice::Reason::here("could-not-load"), &mut out);
            return out;
        }
        if self.one_host_mode() {
            // A take is an ordinary start here, deliberate, its age from the press. The giver
            // stops by the word, and nothing is sent to stop it (4.7).
            self.rule.moved();
            self.took(pull.paused, pull.pressed_ms, pull.id.peer.device, turn.now_ms);
            self.sounding_if_player_is(turn.player.facts());
            return out;
        }
        self.rule.moved();
        let taking = Taking::begin(pull.source.at, self.rule.generation(), pull.pressed_ms);
        let waiting = self.rule.wait(turn.now_ms, MOVE_MS);
        if let Some(earlier) = self.loaded_pull.replace(LoadedPull { pull, taking, queue, waiting }) {
            self.rule.done(earlier.waiting);
        }
        out
    }

    fn begin_mark(&mut self, handoff: Handoff, player: PlayerVersion, until_ms: u64, turn: &LiveTurn<'_>, out: &mut Vec<LiveEffect>) {
        if self.one_host_mode() {
            // No durable mark and no pause in one-host mode: only the word ends a sound.
            if let Handoff::Pull(work) = handoff {
                self.rule.refuse(work.reservation);
            }
            return;
        }
        let serial = self.last_mark.checked_add(1);
        let id = handoff.id();
        let key = MarkKey { serial: serial.unwrap_or_default(), line: id.peer.line, player };
        let mark = Mark { key, handoff, written: false, until_ms };
        if let Some(serial) = serial.filter(|_| self.mark.is_none() && self.check_mark(&mark, turn).is_ok()) {
            self.last_mark = serial;
            self.mark = Some(mark);
            out.push(LiveEffect::WriteMark(MarkRequest { key }));
        } else {
            self.abort_mark(mark, Why::Cannot, Some(turn), out);
        }
    }

    fn check_mark(&self, mark: &Mark, turn: &LiveTurn<'_>) -> Result<(), Why> {
        if turn.now_ms >= mark.until_ms {
            return Err(Why::Late);
        }
        let facts = turn.player.facts();
        if self.player_version(facts.queue_number) != mark.key.player || self.rule.local_busy(turn.now_ms) {
            return Err(Why::Changed);
        }
        if !self.authorized(mark.handoff.id().peer, turn) {
            return Err(Why::Changed);
        }
        match &mark.handoff {
            Handoff::Give { .. } if self.selection.is_some() || self.rule.busy(turn.now_ms) => Err(Why::Busy),
            Handoff::Give { giving, .. } if giving.ends(Outcome::Done, self.rule.generation(), turn.now_ms) == Gave::Moved => Ok(()),
            Handoff::Give { .. } => Err(Why::Late),
            Handoff::Pull(work) if self.still_pending(work.id, turn) => self.check_player(&work.command, work.against, facts),
            Handoff::Pull(_) => Err(Why::Changed),
        }
    }

    fn abort_mark(&mut self, mark: Mark, why: Why, turn: Option<&LiveTurn<'_>>, out: &mut Vec<LiveEffect>) {
        if mark.written {
            out.push(LiveEffect::UndoMark(mark.key));
        }
        let device = mark.handoff.id().peer.device;
        match mark.handoff {
            Handoff::Give { name, .. } => {
                out.push(self.say_move(words::started_and_kept_playing(&name, self.here), Some(device), &name,
                    Some(crate::link::notice::Reason::here(crate::link::notice::why_word(why)))));
            }
            Handoff::Pull(work) => {
                self.rule.refuse(work.reservation);
                if turn.is_some_and(|turn| self.still_pending(work.id, turn)) {
                    self.reply(work.id, LiveAnswer::Refused(why), out);
                }
            }
        }
    }

    pub fn mark_finished(&mut self, request: MarkRequest, result: MarkResult, turn: &mut LiveTurn<'_>) -> Vec<LiveEffect> {
        let key = request.key();
        let mut out = Vec::new();
        let Some(mut mark) = self.mark.take_if(|mark| mark.key == key) else {
            return vec![LiveEffect::UndoMark(key)];
        };
        // A failed write can have installed the in-memory owner. Both failure
        // paths undo only the exact mark on the same local queue.
        mark.written = true;
        self.catch_up(turn);
        match result {
            MarkResult::Written => {
                if let Err(why) = self.check_mark(&mark, turn) {
                    self.abort_mark(mark, why, Some(turn), &mut out);
                } else {
                    self.mark = Some(mark);
                    out.push(LiveEffect::PauseMarked(key));
                }
            }
            MarkResult::Failed => self.abort_mark(mark, Why::Cannot, Some(turn), &mut out),
        }
        out
    }

    pub fn pause_marked(&mut self, key: MarkKey, turn: &mut LiveTurn<'_>) -> Vec<LiveEffect> {
        let Some(mark) = self.mark.take_if(|mark| mark.key == key && mark.written) else { return Vec::new() };
        let mut out = Vec::new();
        self.catch_up(turn);
        if let Err(why) = self.check_mark(&mark, turn) {
            self.abort_mark(mark, why, Some(turn), &mut out);
            return out;
        }
        let carrying = if let Handoff::Pull(work) = &mark.handoff {
            match self.rule.finish(work.reservation, work.against.at, minute(turn.now_ms), turn.now_ms, self.still_pending(work.id, turn)) {
                Ok(carrying) => Some(carrying),
                Err(why) => {
                    self.abort_mark(mark, why, Some(turn), &mut out);
                    return out;
                }
            }
        } else {
            None
        };
        let id = mark.handoff.id();
        if !self.authorized(id.peer, turn) {
            self.abort_mark(mark, Why::Changed, Some(turn), &mut out);
            return out;
        }
        let carried = turn.player.carry_out(&Command::Moved, &Ready::Nothing, Who::Nobody);
        let facts = turn.player.facts();
        let stopped = carried != Carried::Refused && !facts.playing && facts.queue_number == key.player.queue_number;
        if let Some(carrying) = carrying {
            self.rule.carried(carrying, carried == Carried::Changed, None);
        } else if carried == Carried::Changed {
            self.rule.moved();
        }
        if !stopped {
            if let Handoff::Give { name, .. } = mark.handoff {
                out.push(LiveEffect::UndoMark(key));
                let words = if facts.playing && facts.sounding_queue == Some(facts.queue_number) {
                    words::gave_and_did_not_stop(&name, self.here)
                } else {
                    words::started_and_kept_playing(&name, self.here)
                };
                self.say_about(words, id.peer.device, &name, Some(crate::link::notice::Reason::here("kept-playing")), &mut out);
            } else {
                self.abort_mark(mark, Why::Cannot, Some(turn), &mut out);
            }
            return out;
        }
        match mark.handoff {
            Handoff::Give { name, sent, left, .. } => {
                self.steer(id.peer, turn);
                out.push(self.say_move(words::gave(Gave::Moved, &name, left, sent, self.here), Some(id.peer.device), &name, None));
            }
            Handoff::Pull(_) if self.still_pending(id, turn) => self.reply_with_state(id, result_of(carried), turn, &mut out),
            Handoff::Pull(_) => {}
        }
        out
    }

    /// Advance active work. Supply a fresh nonce when a pull may need its one
    /// stop ask. None means that ask cannot be issued.
    pub fn poll(&mut self, stop_nonce: Option<Nonce>, turn: &mut LiveTurn<'_>) -> Vec<LiveEffect> {
        self.look_clock_ms = self.look_clock_ms.max(turn.now_ms);
        let mut out = Vec::new();
        let now = turn.now_ms;
        let one_host = self.one_host_mode();
        if let Some(session) = self.session.as_mut() {
            let mut expired = Vec::new();
            let mut declined = Vec::new();
            let mut takes = Vec::new();
            for (place, peer) in &mut session.peers {
                let id = LivePeer { line: session.line, place: *place, device: peer.device };
                let live = (turn.authorized)(id, now);
                if live {
                    peer.expire_full_wait(now);
                } else {
                    peer.full_wait = None;
                }
                let sent = peer.outgoing.take_if(|sent| !live || now >= sent.until_ms);
                let look = peer.look.take_if(|sent| !live || now >= sent.until_ms);
                if peer.changed_press.take_if(|press| !live || now >= press.until_ms()
                    || look.as_ref().is_some_and(|sent| matches!(sent.purpose, Purpose::Look(Want::Full)))).is_some()
                {
                    declined.push((id, peer.name.clone()));
                }
                let reason = if live { PressRefusalReason::Expired } else { PressRefusalReason::SelectionChanged };
                let followers = sent.as_ref().map_or(0, |sent|
                    peer.refuse_followers(id, sent.id.nonce, reason, &mut self.press_outcomes));
                if !live {
                    Self::drop_waiting_for(peer, Some(&mut out), Reply::NotDelivered, &mut self.press_outcomes, id, PressRefusalReason::SelectionChanged, TakeEnd::NotLive);
                } else {
                    peer.expire_steps(&mut self.press_outcomes, id, now);
                    if one_host {
                        takes.push(id);
                    }
                    if sent.is_some() || (look.is_some() && peer.outgoing.is_none())
                        || peer.pressed.front().is_some_and(|press| now >= press.until_ms)
                    {
                        Self::drop_waiting_after_request(peer, &mut out, Reply::NoAnswer, &mut self.press_outcomes, id, PressRefusalReason::Expired);
                    }
                }
                expired.extend(sent.map(|sent| (sent, followers)).into_iter().chain(look.map(|look| (look, 0))));
            }
            for (id, name) in declined {
                self.say_changed_press(id, &name, &mut out);
            }
            for (sent, followers) in expired {
                self.unsent(sent, false, followers, &mut out);
            }
            for id in takes {
                self.expire_bounded_takes(id, now, &mut out);
            }
            self.say_ended_takes(false, &mut out);
            // Closing a line does not tell us whether this account has signed out.
            // Keep its bounded outcomes until Ready identifies the active account.
            out.extend(self.retired_refusals.drain(..).map(LiveEffect::ScopedRefusal));
        }

        self.host_poll(now);
        self.host_move_deadline(turn, &mut out);
        self.expire_work(turn, &mut out);
        let mark_ended = self.mark.as_ref().and_then(|mark| self.check_mark(mark, turn).err());
        if let Some(why) = mark_ended && let Some(mark) = self.mark.take() {
            self.abort_mark(mark, why, Some(turn), &mut out);
        }
        if let Some(pull) = self.pull.take_if(|pull| now >= pull.until_ms()) {
            self.say_take_end(pull.take(), None, Self::pull_never_came(&pull.name, pull.wait_until.is_some(), false),
                pull.id.peer.device, &pull.name, crate::link::notice::Reason::here("too-late"), &mut out);
        }

        if self.adoption.is_some() || self.loaded_pull.is_some() {
            self.catch_up(turn);
        }
        self.poll_adopt(turn, &mut out);
        self.poll_pull(stop_nonce, turn, &mut out);
        self.expire_selection(now, &mut out);
        self.send_due_asks(turn, &mut out);
        self.resolve_dropped();
        out
    }

    fn expire_selection(&mut self, now_ms: u64, out: &mut Vec<LiveEffect>) {
        if let Some(selection) = self.selection.take_if(|selection|
            selection.lost_ms.is_some_and(|lost| now_ms.saturating_sub(lost) >= LOST_MS)
        ) {
            out.push(LiveEffect::Say(words::gone(&selection.name, self.here)));
            self.release_unselected();
        }
    }

    fn expire_work(&mut self, turn: &LiveTurn<'_>, out: &mut Vec<LiveEffect>) {
        let ended = self.pending.as_ref().is_some_and(|work|
            turn.now_ms >= work.until_ms || !self.still_pending(work.id, turn)
        );
        if ended && let Some(work) = self.pending.take() {
            self.rule.refuse(work.reservation);
            if self.still_pending(work.id, turn) {
                self.reply(work.id, LiveAnswer::Refused(Why::Late), out);
            }
        }
    }

    fn poll_adopt(&mut self, turn: &mut LiveTurn<'_>, out: &mut Vec<LiveEffect>) {
        let Some(adoption) = self.adoption.as_ref() else { return };
        let facts = turn.player.facts();
        let result = if !self.authorized(adoption.id.peer, turn) {
            Some(Adopted::Changed)
        } else if facts.queue_number != adoption.queue || !facts.playing {
            Some(Adopted::Changed)
        } else {
            let sounding = facts.sounding_queue == Some(adoption.queue);
            adoption.adopting.poll(sounding, self.rule.generation(), turn.now_ms)
        };
        let (Some(result), Some(adoption)) = (result, self.adoption.take_if(|_| result.is_some())) else { return };
        self.rule.done(adoption.waiting);
        let answer = match result {
            Adopted::Started => LiveAnswer::Changed,
            Adopted::Changed => LiveAnswer::Refused(Why::Changed),
            Adopted::Failed => {
                self.pause_unsounded(adoption.id.peer, adoption.queue, turn);
                LiveAnswer::Refused(Why::Cannot)
            }
        };
        if self.still_pending(adoption.id, turn) {
            self.reply_with_state(adoption.id, answer, turn, out);
        }
    }

    fn poll_pull(&mut self, nonce: Option<Nonce>, turn: &mut LiveTurn<'_>, out: &mut Vec<LiveEffect>) {
        let Some(loaded) = self.loaded_pull.as_ref() else { return };
        let facts = turn.player.facts();
        let id = loaded.pull.id;
        let connected = self.authorized(id.peer, turn);
        let result = if !connected || facts.queue_number != loaded.queue || !facts.playing || self.selection.is_some() {
            Some(Took::ThisChanged)
        } else {
            loaded.taking.poll(facts.sounding_queue == Some(loaded.queue), self.rule.generation(), turn.now_ms)
        };
        let (Some(result), Some(loaded)) = (result, self.loaded_pull.take_if(|_| result.is_some())) else { return };
        self.rule.done(loaded.waiting);
        let take = loaded.pull.take();
        let (device, name) = (id.peer.device, loaded.pull.name.as_str());
        if !connected {
            let note = if facts.playing && facts.sounding_queue == Some(loaded.queue) {
                words::took_and_linking_ended(name)
            } else {
                words::pull_line_lost(name)
            };
            let ended = if facts.playing && facts.sounding_queue == Some(loaded.queue) { TakeSaid::PlaysHere } else { TakeSaid::Other };
            self.say_take_as(ended, take, None, note, device, name, crate::link::notice::Reason::server("line-lost"), out);
            return;
        }
        match result {
            Took::Pause(_) => {
                let name = loaded.pull.name;
                let continuing = loaded.pull.continuing.then_some(id);
                let ask = LiveAsk::Do { command: Command::Moved, against: loaded.pull.source };
                if let Some((_, effect)) = nonce.and_then(|nonce| self.stage(id.peer, ask, nonce, Purpose::StopGiver { name: name.clone(), continuing }, turn).ok()) {
                    out.extend(effect);
                } else {
                    self.say_take_as(TakeSaid::PlaysHere, take, None, words::took(Outcome::Unknown, &name), device, &name, crate::link::notice::Reason::here("not-sent"), out);
                }
            }
            Took::ThisChanged => self.say_take_end(take, None, words::chosen_here_meanwhile(name), device, name,
                crate::link::notice::Reason::here("this-changed"), out),
            Took::NotStarted if facts.sounding_queue == Some(loaded.queue) => {
                self.say_take_as(TakeSaid::PlaysHere, take, None, words::took_late(name), device, name, crate::link::notice::Reason::here("started-late"), out);
            }
            Took::NotStarted => {
                self.pause_unsounded(id.peer, loaded.queue, turn);
                let note = words::steering_take_did_not_start(&loaded.pull.name, self.here);
                self.say_take_end(take, None, note, device, &loaded.pull.name, crate::link::notice::Reason::here("did-not-start"), out);
            }
        }
    }

    fn pause_unsounded(&mut self, peer: LivePeer, queue: u64, turn: &mut LiveTurn<'_>) {
        let facts = turn.player.facts();
        if facts.queue_number == queue && facts.sounding_queue != Some(queue) && self.authorized(peer, turn)
            && turn.player.carry_out(&Command::Pause, &Ready::Nothing, Who::Nobody) == Carried::Changed
        {
            self.rule.moved();
        }
    }

    // One rolling window for the device's line, not one per peer or feature.
    fn ask_at(&self, now: u64) -> u64 {
        let limit = if self.one_host_mode() { 5 } else { 7 };
        let Some(session) = &self.session else { return now };
        session.sent_asks.len().checked_sub(limit)
            .and_then(|index| session.sent_asks.get(index))
            .map_or(now, |oldest| now.max(oldest.saturating_add(1_000)))
    }

    fn ask_type_at(&self, pace: AskPace) -> u64 {
        match pace {
            AskPace::Ordinary | AskPace::Stop => 0,
            AskPace::AbsoluteVolume => self.session.as_ref().map_or(0, |session| session.absolute_volume_after_ms),
            AskPace::VolumeStep => self.step_send_at(),
        }
    }

    fn note_ask_sent(&mut self, now: u64, pace: AskPace) {
        let Some(session) = &mut self.session else { return };
        let now = now.max(session.sent_asks.back().copied().unwrap_or(0));
        while session.sent_asks.front().is_some_and(|sent| sent.saturating_add(1_000) <= now) {
            session.sent_asks.pop_front();
        }
        // Stops pass the Ask ceiling, but still count against the next ordinary Ask.
        if session.sent_asks.len() == 7 {
            session.sent_asks.pop_front();
        }
        session.sent_asks.push_back(now);
        match pace {
            AskPace::Ordinary | AskPace::Stop => (),
            AskPace::AbsoluteVolume => session.absolute_volume_after_ms = now.saturating_add(ABSOLUTE_VOLUME_SEND_MS),
            AskPace::VolumeStep => self.step_credit_ms = self.step_credit_ms.max(now).saturating_add(STEP_SEND_MS),
        }
    }

    /// A stop releases only its own peer's staged prefix before sending.
    fn send_staged_asks(&mut self, stop_for: Option<LivePeer>, turn: &LiveTurn<'_>, out: &mut Vec<LiveEffect>) {
        loop {
            let now = turn.now_ms;
            let ask_at = if stop_for.is_some() { now } else { self.ask_at(now) };
            let Some(session) = &self.session else { return };
            let staged = session.peers.values()
                .filter(|peer| peer.ask_floor(now, ask_at) <= now)
                .flat_map(|peer| [&peer.outgoing, &peer.look].into_iter().flatten())
                .filter(|sent| stop_for.is_none_or(|target| sent.id.peer == target)
                    && sent.deferred_ask.is_some() && now < sent.until_ms
                    && self.authorized(sent.id.peer, turn) && now >= self.ask_type_at(sent.pace()))
                .min_by_key(|sent| sent.sent_ms).map(|sent| sent.id);
            let Some(id) = staged else { break };
            let peer = self.peer_mut(id.peer).unwrap();
            let sent = [&mut peer.outgoing, &mut peer.look].into_iter().flatten().find(|sent| sent.id == id).unwrap();
            let deferred = sent.deferred_ask.take().unwrap();
            let sent_pace = sent.pace();
            sent.sent_ms = turn.now_ms;
            if sent.purpose.reads() && let Some((_, want)) = peer.last_look {
                peer.last_look = Some((turn.now_ms, want));
                peer.last_look_sent_ms = Some(turn.now_ms);
            }
            if deferred.offer != 0 {
                peer.applied.offered(id, deferred.offer);
            }
            let until_ms = sent.until_ms;
            self.note_ask_sent(turn.now_ms, sent_pace);
            out.push(LiveEffect::Send { line: id.peer.line, peer: deferred.packet, until_ms: Some(until_ms) });
        }
    }

    fn send_due_asks(&mut self, turn: &LiveTurn<'_>, out: &mut Vec<LiveEffect>) {
        self.send_staged_asks(None, turn, out);
        let selected = self.selected_peer();
        if let Some(target) = selected {
            self.send_waiting(target, turn, out);
        }
        let Some(session) = &self.session else { return };
        let waiting: Vec<_> = session.peers.iter().filter_map(|(&place, peer)| {
            let target = LivePeer { line: session.line, place, device: peer.device };
            (Some(target) != selected && !peer.pressed.is_empty()).then_some(target)
        }).collect();
        for target in waiting {
            self.send_waiting(target, turn, out);
        }
    }

    fn ask_wake(&self, now: u64) -> Option<u64> {
        let session = self.session.as_ref()?;
        let pace = self.ask_at(now);
        let speaks = self.speaks();
        session.peers.values().filter_map(|peer| {
            let pace = peer.ask_floor(now, pace);
            if let Some(at) = [&peer.look, &peer.outgoing].into_iter().flatten()
                .filter(|sent| sent.deferred_ask.is_some())
                .map(|sent| pace.max(self.ask_type_at(sent.pace()))).min()
            {
                return Some(at);
            }
            let press = peer.pressed.front().filter(|_| peer.outgoing.is_none())?;
            let heard = peer.state.as_ref().filter(|heard| heard.fresh(now) && !heard.state.busy && heard.state.speaks == speaks)?;
            let kind = AskPace::for_command(press.action.command());
            (!press.needs_state(peer, heard, now)).then(|| pace.max(self.ask_type_at(kind)))
        }).min()
    }

    /// Wake for a paced press or a reserved request ready to leave its slot.
    pub fn next_paced_ask_ms(&self, now_ms: u64) -> Option<u64> {
        let trailing = self.selected_peer().and_then(|id| self.peer(id)).and_then(Peer::trailing_volume_at)
            .map(|at| at.max(self.ask_at(now_ms)));
        self.ask_wake(now_ms).into_iter().chain(trailing).min()
    }

    /// The next active deadline. Apps may poll on player changes or audible
    /// start sooner than this. A worker acknowledgment is an event of its own.
    pub fn next_deadline_ms(&self) -> Option<u64> {
        // A full look owed to the device steered, held back by its spacing: only when the look
        // could go then (W31 review, MUST 1).
        let now = self.look_clock_ms.max(1);
        if self.one_host_mode() {
            let owed = self.selected_peer().and_then(|id| self.peer(id))
                .and_then(|peer| owed_look_at(peer).into_iter().chain(peer.trailing_volume_at()).min())
                .map(|at| at.max(self.ask_at(now)));
            return self.expiries_ms().into_iter().chain(owed).chain(self.ask_wake(now)).min();
        }
        let discovery = self.look_schedule(now).map(|(_, _, at)| at).min();
        let refused = (self.session.is_some() && !self.retired_refusals.is_empty()).then_some(now);
        self.expiries_ms().into_iter().chain(discovery).chain(refused).chain(self.ask_wake(now))
            .min().map(|at| at.max(now))
    }

    /// The deadlines a poll carries out: once one is not in the future, a poll then has work.
    fn expiries_ms(&self) -> Option<u64> {
        let one_host = self.one_host_mode();
        self.session.iter().flat_map(|session| session.peers.values())
            .flat_map(|peer| [
                peer.outgoing.as_ref().map(|sent| sent.until_ms),
                peer.look.as_ref().map(|sent| sent.until_ms),
                peer.pressed.front().map(|press| press.until_ms),
                if one_host { peer.waiting_take_deadline() } else { None },
                peer.changed_press.as_ref().map(ChangedPress::until_ms),
                peer.full_wait.as_ref().and_then(FullWait::deadline),
            ].into_iter().flatten())
            .chain(self.pending.as_ref().map(|work| work.until_ms))
            .chain(self.mark.as_ref().map(|mark| mark.until_ms))
            .chain(self.adoption.as_ref().map(|adoption| adoption.until_ms))
            .chain(self.pull.as_ref().map(Pull::until_ms))
            .chain(self.loaded_pull.as_ref().map(|loaded| loaded.pull.pressed_ms.saturating_add(MOVE_MS).saturating_add(1)))
            .chain(self.selection.as_ref().and_then(|selection| selection.lost_ms).map(|lost| lost.saturating_add(LOST_MS)))
            .chain(self.host_answer_deadline())
            .chain(self.host_arriving_deadline())
            .chain(self.host_deadline())
            // F16: a bounded take ended where nothing could be said is refused on the next poll.
            .chain((self.session.is_some() && !self.press_outcomes.ended_takes.is_empty()).then_some(self.look_clock_ms))
            .min()
    }

    /// The property core's wake schedule rests on (W31 review, MUST 1): the next deadline is
    /// absent or in the future, unless a poll or a look at that moment has work to do; and it
    /// is never 0. A deadline kept once it has passed hides every later one from a caller that
    /// drops past deadlines (the phone's bridge) or sleeps to the earliest (Windows' wake).
    #[cfg(test)]
    pub(super) fn deadline_kept(&self, now_ms: u64) -> Result<(), String> {
        let Some(at) = self.next_deadline_ms() else { return Ok(()) };
        if at == 0 {
            return Err("the next deadline is 0".into());
        }
        if at > now_ms || self.expiries_ms().is_some_and(|expiry| expiry <= now_ms) || !self.looks_due(now_ms).is_empty() || !self.retired_refusals.is_empty()
            || self.ask_wake(now_ms).is_some_and(|wake| wake <= now_ms)
        {
            return Ok(());
        }
        Err(format!("the next deadline {at} is not in the future at {now_ms}, and neither a poll nor a look has work then"))
    }
}

/// The least time between the start of one look at the steered device and an owed full look
/// (W31). At most one full look is owed per answered command, and none goes while a command
/// is out to the device or a press waits for it; a device still loading after a command is
/// looked at again no more often than this for `EXPECT_MS`.
pub const LOOK_SOON_MS: u64 = 150;
/// How long after an answered command a device not yet playing or paused as the command left
/// it is looked at again `LOOK_SOON_MS` apart (W31): at most `EXPECT_MS / LOOK_SOON_MS` looks.
pub const EXPECT_MS: u64 = 2_000;
/// After `EXPECT_MS`, a device still loading is looked at again this far apart (W31 review,
/// MUST 3: a phone loading over mobile data), until it is as the command left it or
/// `EXPECT_LONG_MS` from the answer: at most ten looks more.
pub const LOOK_AGAIN_MS: u64 = 1_000;
pub const EXPECT_LONG_MS: u64 = 12_000;

/// When the owed full look may go (W31): no sooner than it was owed, and `LOOK_SOON_MS` (or,
/// for a device still loading after `EXPECT_MS`, `LOOK_AGAIN_MS`) after the last look began.
/// None while nothing is owed, or while a look or a command is out to the device or a press
/// waits for it: then the look cannot go, and its time is no deadline.
fn owed_look_at(target: &Peer) -> Option<u64> {
    if target.look.is_some() || target.outgoing.is_some() || !target.pressed.is_empty() {
        return None;
    }
    let owed = match target.look_owed? {
        // Selection needs no delay of its own. Deadline 0 is reserved.
        LookOwed::Selection => 1,
        LookOwed::Command(at) => at,
        LookOwed::Step(at) => return Some(step_look_at(target, at)),
    };
    let last = target.last_look.map(|(last, _)| last);
    Some(last.map_or(owed, |last_ms| owed.max(last_ms.saturating_add(look_spacing(target, last)))))
}

fn look_spacing(target: &Peer, last: Option<u64>) -> u64 {
    if target.expect.is_some_and(|expect|
        last.is_some_and(|last| last >= expect.since_ms.saturating_add(EXPECT_MS)))
    {
        LOOK_AGAIN_MS
    } else {
        LOOK_SOON_MS
    }
}

fn step_look_at(target: &Peer, earliest: u64) -> u64 {
    target.last_look_sent_ms.map_or(earliest, |last| earliest.max(last.saturating_add(LOOK_AGAIN_MS)))
}

fn press_state_at(target: &Peer, press: &Pressed, now_ms: u64) -> u64 {
    target.state.as_ref().filter(|heard| heard.since_ms <= now_ms
        && !press.needs_state(target, heard, now_ms))
        .map_or(now_ms, |heard| heard.since_ms.saturating_add(FRESH_MS))
}

fn one_host_look_at(target: &Peer, want: Want, now_ms: u64) -> Option<u64> {
    let every = if want == Want::Full { LOOK_EVERY_MS } else { LOOK_IDLE_MS };
    let waiting_for_state = target.outgoing.is_none() && target.pressed.front().is_some_and(|press|
        target.state.as_ref().is_none_or(|heard| !heard.fresh(now_ms) || press.needs_state(target, heard, now_ms)));
    let discovery_due = target.look_owed.is_none() && (target.discovery_prompted
        || target.last_look.is_none_or(|(last, previous)| now_ms.saturating_sub(last) >= every
            || want == Want::Full && previous != Want::Full));
    if waiting_for_state || discovery_due {
        return Some(now_ms);
    }
    (want == Want::Full).then(|| owed_look_at(target)).flatten()
}

fn steer_look_at(target: &Peer, want: Want, now_ms: u64) -> u64 {
    let every = if want == Want::Full { LOOK_EVERY_MS } else { LOOK_IDLE_MS };
    let routine = target.last_look.filter(|(_, previous)| want != Want::Full || *previous == Want::Full)
        .map_or(now_ms, |(last, _)| last.saturating_add(every));
    let front = target.pressed.front().filter(|_| target.outgoing.is_none());
    let waiting = front.filter(|press| !press.discovery_requested || press.is_volume_step()).map(|press| {
        let at = press_state_at(target, press, now_ms);
        if press.is_volume_step() { step_look_at(target, at) } else { at }
    });
    // Busy state may be fresh enough to display while the press still needs usable state.
    // Keep probing at the late-loading rate even if no further notice arrives.
    let busy = front.filter(|press| press.waiting_on_busy)
        .map(|_| target.last_look_sent_ms.map_or(now_ms, |last| last.saturating_add(LOOK_AGAIN_MS)));
    let owed = (want == Want::Full).then(|| owed_look_at(target)).flatten();
    waiting.into_iter().chain(busy).chain(owed).fold(routine, u64::min)
}

fn changed_refusal(line: LineId, device: DeviceId, name: &str, here: Here) -> ScopedRefusal {
    let outcome = Outcome::Refused(Why::Changed);
    let words = if here == Here::Pc { words::pc_press_refused(Why::Changed, name, false) }
        else { words::outcome(outcome, name) };
    scoped_refusal(line, device, name, &words, refused_by(outcome))
}

fn scoped_refusal(line: LineId, device: DeviceId, name: &str, words: &str, reason: Option<crate::link::notice::Reason>) -> ScopedRefusal {
    let mut said = crate::link::notice::Said::plain(words);
    said.about = Some(device);
    said.name = name.to_owned();
    said.reason = reason;
    ScopedRefusal { account_generation: line.account_generation, said }
}

fn keep_changed_refusal(refusals: &mut VecDeque<ScopedRefusal>, line: LineId, peer: &Peer, here: Here) {
    keep_scoped_refusal(refusals, changed_refusal(line, peer.device, &peer.name, here));
}

fn keep_scoped_refusal(refusals: &mut VecDeque<ScopedRefusal>, refusal: ScopedRefusal) {
    refusals.retain(|old| old.account_generation != refusal.account_generation
        || old.said.about != refusal.said.about || old.said.words != refusal.said.words);
    if refusals.len() == REFUSALS_KEPT {
        refusals.pop_front();
    }
    refusals.push_back(refusal);
}

impl Heard {
    fn fresh(&self, now_ms: u64) -> bool {
        now_ms.checked_sub(self.since_ms).is_some_and(|age| age < FRESH_MS)
    }
}

fn peer_press_refused(peer: LivePeer, nonce: Nonce, reason: PressRefusalReason, announced: bool) -> LiveEffect {
    LiveEffect::PressRefused { peer: Some(peer), line: Some(peer.line), nonce, reason, announced }
}

impl Pressed {
    fn is_volume_step(&self) -> bool {
        self.action.command().is_some_and(Command::is_volume_step)
    }

    fn step_count(&self) -> Option<i8> {
        match self.action.command()? {
            Command::VolumeStep { count } => Some(*count),
            _ => None,
        }
    }
}

impl Peer {
    fn press_predecessor(&self) -> Option<Nonce> {
        if let Some(last) = self.pressed.back() {
            // Relative volume and a take use their own queues and evidence.
            return (!last.is_volume_step() && !matches!(last.action, PressAction::PlayHere { .. })).then_some(last.nonce);
        }
        self.waiting_command().filter(|sent| sent.exact_guard).map(|sent| sent.id.nonce)
    }

    /// C52: the chain a press on the player joins. It continues this device's run when it
    /// quotes a view the run started from or produced itself, and the run's latest press is
    /// (a) still waiting here, in its look or behind the slot, (b) outstanding at the player,
    /// or (c) confirmed exactly, with the player still at the version that confirmation
    /// produced and this press reaching core at most `CONFIRMED_CHAIN_MS` after core took it.
    /// A press quoting any other view goes on its own and is checked against the player as
    /// it is. The chained press acts on what the run produced and nothing else, so nothing
    /// goes on the strength of a view nobody saw. (As before C52, a press right behind another
    /// press of this device follows it in order (C50): behind a start always, behind anything
    /// else when its view is what this device last heard.)
    fn painted_chain(&self, quoted: Option<Against>, now_ms: u64) -> Option<PressChain> {
        if let Some(earlier) = self.press_predecessor() {
            if c52_broken(C52Broken::AnyEarlier) {
                return Some(PressChain::After(earlier));
            }
            return match &self.run {
                Some(run) if run.members.contains(&earlier) =>
                    (run.open && run.latest == earlier && run.quotes(quoted)).then_some(PressChain::After(earlier)),
                // C50: this device's latest press, waiting or outstanding (a start, a Pause, a
                // volume), is followed in order, when this press's view is what this device last
                // heard or the press before asks the player to start something.
                _ => (self.last_press == Some(earlier)
                    && (self.starts_from(earlier) || quoted.map(player_order).is_some_and(|quoted| self.current_player_version() == Some(quoted))))
                    .then_some(PressChain::After(earlier)),
            };
        }
        let run = self.run.as_ref().filter(|run| run.open)?;
        let confirmed = self.confirmed.filter(|confirmed| !c52_broken(C52Broken::NoConfirmedChain) && run.latest == confirmed.nonce)?;
        (run.quotes(quoted)
            && self.current_player_version() == Some(player_order(confirmed.produced))
            && now_ms >= confirmed.at_ms
            && (c52_broken(C52Broken::NoBound) || now_ms - confirmed.at_ms <= CONFIRMED_CHAIN_MS))
            .then_some(PressChain::At(confirmed.produced))
    }

    /// Whether this device's waiting or outstanding press asks the player to start something.
    fn starts_from(&self, earlier: Nonce) -> bool {
        match self.pressed.iter().find(|press| press.nonce == earlier) {
            Some(press) => press.action.starts(),
            None => self.waiting_command().is_some_and(|sent| sent.id.nonce == earlier && sent.starts),
        }
    }

    /// C52: an accepted press on the player joins the run it continues or starts a new one.
    fn join_run(&mut self, nonce: Nonce, chain: Option<PressChain>, quoted: Option<Against>) {
        match (self.run.as_mut(), chain) {
            (Some(run), Some(PressChain::After(earlier))) if run.open && run.latest == earlier => run.add(nonce),
            (Some(run), Some(PressChain::At(_))) if run.open => run.add(nonce),
            _ => self.run = Some(PressRun::start(nonce, quoted)),
        }
    }

    /// Whether this press is still queued here or sent and unanswered.
    fn holds_press(&self, nonce: Nonce) -> bool {
        self.pressed.iter().any(|press| press.nonce == nonce)
            || [self.outgoing.as_ref(), self.look.as_ref()].into_iter().flatten().any(|sent| sent.id.nonce == nonce)
    }

    fn end_run(&mut self) {
        if let Some(run) = self.run.as_mut() {
            run.open = false;
        }
    }

    /// A refusal ends the run only when the press was the run's own: a late refusal of a
    /// press from before the run began leaves it.
    fn end_run_at(&mut self, nonce: Nonce) {
        if self.run.as_ref().is_some_and(|run| run.members.contains(&nonce)) {
            self.end_run();
        }
    }

    fn refuse_broken_chain(&mut self, target: LivePeer, outcomes: &mut PressOutcomes, out: &mut Vec<LiveEffect>) {
        let latest = self.current_player_version();
        while let Some(reason) = self.pressed.front().and_then(|press| press.chain_refusal(latest)) {
            let press = self.pressed.pop_front().unwrap();
            let message = if reason == PressRefusalReason::EarlierRefused {
                words::steering_presses_dropped(&self.name, 1)
            } else {
                words::press_song_unknown(&self.name)
            };
            let changed = matches!(press.playback_chain(), Some(PressChain::At(_)));
            self.refuse_with_followers(target, press.nonce, reason, message, changed, outcomes, out);
        }
    }

    fn refuse_with_followers(&mut self, target: LivePeer, nonce: Nonce, reason: PressRefusalReason,
        message: String, changed: bool, outcomes: &mut PressOutcomes, out: &mut Vec<LiveEffect>)
    {
        outcomes.push(peer_press_refused(target, nonce, reason, true));
        let count = 1 + self.refuse_followers(target, nonce, PressRefusalReason::EarlierRefused, outcomes);
        let message = match (count, changed) {
            (1, _) => message,
            (_, true) => words::press_chain_changed(&self.name, count),
            _ => format!("{message} {}", words::press_chain_count(count)),
        };
        out.push(LiveEffect::Say(message));
    }

    fn refuse_followers(&mut self, target: LivePeer, mut failed: Nonce, reason: PressRefusalReason,
        outcomes: &mut PressOutcomes) -> usize
    {
        // C52: a run never continues past one of its own presses refused.
        self.end_run_at(failed);
        let mut count = 0;
        while self.pressed.front().is_some_and(|press|
            matches!(press.chain, Some(PressChain::After(predecessor)) if predecessor == failed))
        {
            failed = self.pressed.pop_front().unwrap().nonce;
            outcomes.push(peer_press_refused(target, failed, reason, true));
            count += 1;
        }
        count
    }

    fn waiting_pull(&self) -> Option<&Sent> {
        self.look.as_ref().filter(|look| matches!(look.purpose, Purpose::Pull { .. }))
    }

    fn waiting_command(&self) -> Option<&Sent> {
        self.outgoing.as_ref().filter(|sent| !sent.resend && !matches!(sent.purpose, Purpose::StopGiver { .. }))
    }

    fn waiting_words_at(&self) -> Option<u64> {
        self.pressed.iter().filter(|press| !press.action.is_volume()).map(|press| press.pressed_ms)
            .chain(self.waiting_command().filter(|sent|
                !sent.projection.as_ref().is_some_and(|(command, _)| command.is_volume())).map(|sent| sent.pressed_ms))
            .chain(self.waiting_pull().and_then(|sent| match sent.purpose {
                Purpose::Pull { took_ms, .. } => Some(took_ms),
                _ => None,
            }))
            .min().map(|pressed| pressed.saturating_add(PRESS_WORDS_MS))
    }

    fn press_waiting(&self, now_ms: u64) -> PressWaiting {
        let version = self.current_player_version();
        let same = |against: Against| Some(player_order(against)) == version;
        let playing = |command: &Command| match command {
            Command::Play => Some(true),
            Command::Pause => Some(false),
            _ => None,
        };
        let sent = self.waiting_command();
        let projected = self.pressed.iter().rev().find_map(|press| {
            if press.chain.is_none() && press.original.is_some_and(|against| !same(against)) { return None; }
            if matches!(press.chain, Some(PressChain::Unconfirmed))
                || matches!(press.chain, Some(PressChain::At(against)) if !same(against))
            { return None; }
            match &press.action {
                PressAction::Command(command, _) => playing(command),
                PressAction::PaintedTransport { command, song, .. } if press.chain.is_some() || self.latest_player_version().is_some_and(|version|
                    song.check(version, self.song_at(version, now_ms)).is_ok()) => playing(command),
                PressAction::AfterFull(Press::Play(on)) => Some(*on),
                _ => None,
            }
        }).or_else(|| {
            let (command, against) = sent?.projection.as_ref()?;
            same(*against).then(|| playing(command)).flatten()
        });
        PressWaiting {
            pending: sent.is_some() || !self.pressed.is_empty() || self.waiting_pull().is_some(),
            show_words: self.waiting_words_at().is_some_and(|at| at <= now_ms),
            playing: projected,
        }
    }

    // Let only this peer's waiting prefix through the Ask ceiling. The line
    // writer still meters every frame, and the command slot keeps press order.
    fn ask_floor(&self, now: u64, ask_at: u64) -> u64 {
        if ask_at > now && self.pressed.iter().any(|press| now < press.until_ms && press.action.is_stop()) {
            now
        } else {
            ask_at
        }
    }

    fn trailing_volume_at(&self) -> Option<u64> {
        self.volume_read_at.filter(|_| self.look.is_none() && self.outgoing.is_none() && self.pressed.is_empty())
    }

    fn refuse_steps(&mut self, outcomes: &mut PressOutcomes, target: LivePeer,
        reason: impl Fn(&Pressed) -> Option<PressRefusalReason>) {
        self.pressed.retain(|press| {
            if press.is_volume_step() && let Some(reason) = reason(press) {
                outcomes.push(peer_press_refused(target, press.nonce, reason, false));
                return false;
            }
            true
        });
    }

    fn waiting_take_deadline(&self) -> Option<u64> {
        self.pressed.iter().filter_map(|press| press.action.take_wait_until()).min()
    }

    /// F16: the bounded takes waiting here are ended for `end`, to be refused with their notice.
    fn end_takes(&mut self, target: LivePeer, end: TakeEnd, outcomes: &mut PressOutcomes) {
        let name = self.name.clone();
        self.pressed.retain(|press| {
            if press.action.take_wait_until().is_some() {
                outcomes.ended_takes.push(EndedTake { target, nonce: press.nonce, name: name.clone(), end });
                return false;
            }
            true
        });
    }

    /// PH1: the bounded take `nonce`, if it waits here, is ended for `end`.
    fn end_take(&mut self, target: LivePeer, nonce: Nonce, end: TakeEnd, outcomes: &mut PressOutcomes) {
        let name = self.name.clone();
        self.pressed.retain(|press| {
            if press.nonce == nonce && press.action.take_wait_until().is_some() {
                outcomes.ended_takes.push(EndedTake { target, nonce: press.nonce, name: name.clone(), end });
                return false;
            }
            true
        });
    }

    /// The bounded takes past their deadline, taken out: their nonces.
    fn expire_waiting_takes(&mut self, now: u64) -> Vec<Nonce> {
        let mut expired = Vec::new();
        self.pressed.retain(|press| {
            if press.action.take_wait_until().is_some_and(|at| now >= at) {
                expired.push(press.nonce);
                return false;
            }
            true
        });
        expired
    }

    fn expire_steps(&mut self, outcomes: &mut PressOutcomes, target: LivePeer, now: u64) {
        self.refuse_steps(outcomes, target, |press| (now >= press.until_ms).then_some(PressRefusalReason::Expired));
    }

    fn discard_obsolete_look(&mut self, outcomes: &mut PressOutcomes) {
        if let Some(sent) = self.look.take_if(|sent| matches!(sent.purpose, Purpose::Look(_)))
            && sent.selection_read
        {
            outcomes.push(LiveEffect::Unknown(sent.id));
        }
    }

    fn prompt_discovery(&mut self, one_host: bool) {
        if one_host {
            self.discovery_prompted = true;
        } else {
            self.last_look = None;
        }
    }

    fn owe_after_command(&mut self, now_ms: u64) {
        if !matches!(self.look_owed, Some(LookOwed::Command(_))) {
            self.look_owed = Some(LookOwed::Command(now_ms));
        }
    }

    fn owe_after_step(&mut self, now_ms: u64) {
        self.look_owed.get_or_insert(LookOwed::Step(now_ms));
    }

    fn remember_display(&mut self, id: LivePeer, state: &LiveState, since_ms: u64, speaks: u64, from_notice: bool) {
        if self.display.as_ref().is_some_and(|last| state_order(last.against) > state_order(state.against)) {
            return;
        }
        self.display = (state.speaks == speaks).then(|| DisplayState {
            against: state.against, since_ms, summary: SteeringSummary::heard(id, state), from_notice,
            can_set_volume: state.can_set_volume,
        });
    }

    fn check_full_wait(&mut self, state: &LiveState, now_ms: u64, complete: bool) {
        self.expire_full_wait(now_ms);
        let Some(wait) = &self.full_wait else { return };
        // The minute is a freshness stamp, so it may advance without changing the song.
        let (generation, queue, _) = state_order(wait.against);
        let (incoming_generation, incoming_queue, _) = state_order(state.against);
        let expected = (generation, queue);
        let incoming = (incoming_generation, incoming_queue);
        let same_song = state.title == wait.title && state.artist == wait.artist;
        if incoming > expected || (incoming == expected && !same_song) {
            self.full_wait = None;
        } else if complete && incoming == expected && state.full.as_ref().is_some_and(|full|
            full.now.as_ref().map_or(wait.title.is_empty() && wait.artist.is_empty(), |song|
                song.title == wait.title && song.artist == wait.artist))
        {
            let elapsed = now_ms.saturating_sub(wait.answered_ms);
            self.full_wait = None;
            self.record_full_delay(SteeringFullDelay::Completed(elapsed));
        }
    }

    fn expire_full_wait(&mut self, now_ms: u64) {
        if self.full_wait.take_if(|wait| wait.deadline().is_some_and(|at| now_ms >= at)).is_some() {
            self.record_full_delay(SteeringFullDelay::OverMinute);
        }
    }

    fn record_full_delay(&mut self, delay: SteeringFullDelay) {
        if self.full_delays.len() == FULL_DELAYS_KEPT {
            self.full_delays.pop_front();
        }
        self.full_delays.push_back(delay);
    }

    fn clear_retry_intents(&mut self) {
        if let Some(sent) = &mut self.outgoing {
            sent.retry = None;
        }
        for press in &mut self.pressed {
            press.retry = None;
        }
    }

    fn last_state(&self) -> Option<StateNotice> {
        self.notice.into_iter().chain(self.state.as_ref().map(|heard| StateNotice {
            against: heard.state.against,
            playing: heard.state.playing,
        })).max_by_key(|state| state_order(state.against))
    }

    fn new(place: &line::Place) -> Self {
        Self {
            name: place.name.as_str().into(), device_name: place.name.as_str().into(), device: place.device, kind: place.kind, applied: AppliedVolume::default(), player_facts: PlayerFacts::default(), same_song_since: None, confirmed: None, run: None, last_press: None,
            incoming: AskWindow::default(), incoming_reads: AskWindow::default(), last_sent: 0,
            last_read: 0, last_look: None, discovery_prompted: false, last_look_sent_ms: None, notice_look_owed: None, look_owed: None, end_looked: None, volume_read_at: None, expect: None, outgoing: None, look: None, pressed: VecDeque::new(), changed_press: None, notice: None, state: None, confirming: None,
            display: None, full_wait: None, full_delays: VecDeque::new(), last_volume: None, unresolved: Vec::new(), clock: None,
        }
    }
}

/// A command that starts music, for the resolution of a follower's press (4.6).
fn starts(command: &Command) -> bool {
    matches!(command, Command::Play | Command::PlayThis(_) | Command::Start | Command::Jump { .. })
}

fn player_order(against: Against) -> (u64, u64) {
    (against.at.generation, against.queue_number)
}

fn state_order(against: Against) -> (u64, u64, u64) {
    (against.at.generation, against.queue_number, against.at.minute)
}

fn line_order(line: LineId) -> (u64, u64) {
    (line.account_generation, line.line_generation)
}

fn prepare(command: &Command, library: &dyn Library, found: &[String], player: &dyn LivePlayer) -> Option<Ready> {
    let entry_of = |at, id: &str| {
        let seen = usize::try_from(at).ok().filter(|at| player.entry_at(*at).as_deref() == Some(id));
        seen.or_else(|| entry(&player.ahead(), at, id)).map(Ready::Entry)
    };
    match command {
        Command::Play | Command::Pause | Command::Next | Command::Previous | Command::Seek { .. } | Command::Clear { .. } if !player.has_song() => None,
        Command::Jump { at, id } | Command::Remove { at, id } => entry_of(*at, id),
        Command::Move { from, id, .. } => entry_of(*from, id),
        Command::Add { ids, .. } if player.to_come().saturating_add(ids.len()) > MOST_TO_COME => None,
        Command::Add { ids, .. } => {
            let available = library.has_songs(ids);
            let found: std::collections::HashSet<_> = found.iter().collect();
            let songs: Vec<_> = ids.iter().enumerate()
                .filter(|(index, id)| available.get(*index) == Some(&true) || found.contains(id))
                .map(|(_, id)| id.clone())
                .collect();
            (!songs.is_empty()).then_some(Ready::Songs(songs))
        }
        Command::Adopt(adopt) | Command::PlayThis(adopt) | Command::AdoptPaused(adopt) => {
            let (songs, begin) = known(library, &adopt.songs, adopt.index, adopt.queued);
            (!songs.is_empty()).then_some(Ready::Queue(songs, begin))
        }
        Command::Start if !player.has_song() => None,
        _ => Some(Ready::Nothing),
    }
}

fn command_json<S: serde::Serializer>(command: &Command, out: S) -> Result<S::Ok, S::Error> {
    serde::Serialize::serialize(&command.value(), out)
}

fn result_of(carried: Carried) -> LiveAnswer {
    match carried {
        Carried::Changed => LiveAnswer::Changed,
        Carried::AlreadySo => LiveAnswer::AlreadySo,
        Carried::Refused => LiveAnswer::Refused(Why::Cannot),
    }
}

fn answer_to(id: AskId, payload: Payload) -> LiveEffect {
    send(id.peer, id.nonce, PeerKind::Answer, Some(id.number), payload)
}

fn send(target: LivePeer, nonce: Nonce, kind: PeerKind, number: Option<RequestId>, payload: Payload) -> LiveEffect {
    LiveEffect::Send {
        line: target.line,
        peer: ToPeer { to: target.place, nonce, kind, number, payload },
        until_ms: None,
    }
}

mod one_host;
pub use one_host::{HostRow, HostView, LeftMusic, OfferPlay, OfferTaken, nexus_latest_claim};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod host_tests;
#[cfg(test)]
mod harness;

/// A refusal's reason, from what the other device answered (C36): its own stated cause.
fn refused_by(outcome: Outcome) -> Option<crate::link::notice::Reason> {
    match outcome {
        Outcome::Refused(why) => Some(crate::link::notice::Reason::device(why)),
        Outcome::NotReached => Some(crate::link::notice::Reason::server("not-delivered")),
        Outcome::Unknown => Some(crate::link::notice::Reason::here("no-answer")),
        Outcome::Done => None,
    }
}

#[cfg(test)]
mod volume_step_model;
