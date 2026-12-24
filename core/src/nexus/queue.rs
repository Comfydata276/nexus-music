//! Saved queues and the account's authority (§15.11). Queue writes use the same
//! durable stream as record edits. The caller supplies checked scope, clocks and
//! live places and commits each new disposition atomically with its receipt.

use super::{
    account::{self, DeviceId, RequestHead},
    line::PlaceId,
    wire::{self, BadMessage, Fields, Value},
    write::{self, Identity, Numbered, Operation, Scope, Semantic, StoredReceipt},
};
use crate::{
    handover::{QUEUE_AHEAD, QUEUE_BEHIND},
    link::{command::MOST_CONTEXT, text},
    time::CLOCK_SLACK,
};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

#[path = "../handover/sharing.rs"]
mod sharing;
pub use sharing::*;

pub const MAX_ID_BYTES: usize = crate::ids::LONGEST;
pub const MAX_CONTEXT_CHARS: usize = MOST_CONTEXT;
/// A whole window of the longest ids there are, and room for the rest of the save.
pub const SAVE_BYTES: usize = (QUEUE_BEHIND + QUEUE_AHEAD + 1) * crate::ids::LONGEST_LISTED + 8 * 1024;
pub const READ_BYTES: usize = 1024;
pub const MAX_SAVE_AGE: i64 = 30;
pub const MAX_SAMPLE_AGE: u64 = 300;
pub const MAX_SAMPLE_UNCERTAINTY: i64 = 30;
pub const SOUND_FOR: i64 = 90;
/// Seconds to wait for a burst of local queue choices to settle.
pub const SAVE_SETTLE_SECONDS: u64 = 3;
/// Seconds between fresh saves while the device is sounding.
pub const SOUND_SAVE_EVERY: u64 = 60;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Queue {
    ids: Vec<String>,
    current: String,
    index: usize,
    position_ms: u64,
    queued: usize,
    context: String,
}

impl Queue {
    pub fn new(
        ids: Vec<String>, current: String, index: usize, position_ms: u64, queued: usize,
        context: String,
    ) -> Result<Self, BadMessage> {
        if ids.len() > QUEUE_BEHIND + QUEUE_AHEAD || ids.iter().any(|id| id.len() > MAX_ID_BYTES) {
            return Err(BadMessage::TooLarge);
        }
        if ids.get(index) != Some(&current)
            || index > QUEUE_BEHIND
            || ids.len() - index > QUEUE_AHEAD
            || queued >= ids.len() - index
            || !ids.iter().all(|id| crate::ids::ok(id))
            || text::cut(&context, MAX_CONTEXT_CHARS) != context
        {
            return Err(BadMessage::Form);
        }
        Ok(Self { ids, current, index, position_ms, queued, context })
    }

    pub fn ids(&self) -> &[String] { &self.ids }
    pub fn current(&self) -> &str { &self.current }
    pub fn index(&self) -> usize { self.index }
    pub fn position_ms(&self) -> u64 { self.position_ms }
    pub fn queued(&self) -> usize { self.queued }
    pub fn context(&self) -> &str { &self.context }
}

impl Value for Queue {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Input {
            ids: Vec<String>,
            current: String,
            index: usize,
            position_ms: u64,
            queued: usize,
            context: String,
        }
        let input: Input = wire::plain_json(raw.get())?;
        Self::new(input.ids, input.current, input.index, input.position_ms, input.queued, input.context)
    }
}
impl wire::Message for Queue {
    const MAX_BYTES: usize = SAVE_BYTES;
}

/// Frozen with the write number. The capture's own time prevents an old position
/// from acquiring a new life just by changing the transport's send time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Capture {
    queue: Queue,
    observed_revision: u64,
    claimed_at: i64,
    captured_at: i64,
    sounding: bool,
    place: Option<PlaceId>,
}

impl Capture {
    fn new(
        queue: Queue, observed_revision: u64, claimed_at: i64, captured_at: i64,
        sounding: bool, place: Option<PlaceId>,
    ) -> Result<Self, BadMessage> {
        if claimed_at <= 0 || claimed_at > captured_at || (!sounding && place.is_some()) {
            return Err(BadMessage::Form);
        }
        Ok(Self { queue, observed_revision, claimed_at, captured_at, sounding, place })
    }

    pub fn queue(&self) -> &Queue { &self.queue }
    pub fn observed_revision(&self) -> u64 { self.observed_revision }
    pub fn claimed_at(&self) -> i64 { self.claimed_at }
    pub fn captured_at(&self) -> i64 { self.captured_at }
    pub fn sounding(&self) -> bool { self.sounding }
    pub fn place(&self) -> Option<PlaceId> { self.place }
}

impl Value for Capture {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let f = exact(raw, 6)?;
        Self::new(f.get("queue")?, f.get("observed_revision")?, signed(&f, "claimed_at")?,
            signed(&f, "captured_at")?, f.get("sounding")?, f.get("place")?)
    }
}
impl wire::Message for Capture {
    const MAX_BYTES: usize = SAVE_BYTES;
}
impl Semantic for Capture {
    const OPERATION: Operation = Operation::Queue;

    fn canonical(&self) -> Result<Vec<u8>, BadMessage> {
        serde_json::to_vec(self).map_err(|_| BadMessage::Form)
    }
}

fn exact(raw: &RawValue, count: usize) -> Result<Fields<'_>, BadMessage> {
    let fields = Fields::read(raw)?;
    if fields.0.len() != count {
        return Err(BadMessage::Form);
    }
    Ok(fields)
}

fn signed(fields: &Fields<'_>, field: &str) -> Result<i64, BadMessage> {
    wire::plain_json(fields.0.get(field).ok_or(BadMessage::Form)?.get())
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct SaveRequest {
    pub head: RequestHead,
    pub write: Numbered<Capture>,
    pub sent_at: i64,
    pub clock: Option<ClockReport>,
}

impl Value for SaveRequest {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let f = exact(raw, 4)?;
        Ok(Self {
            head: f.get("head")?, write: f.get("write")?, sent_at: signed(&f, "sent_at")?,
            clock: f.get("clock")?,
        })
    }

    fn check(&self) -> Result<(), BadMessage> {
        if self.head.restore != self.write.scope.restore {
            return Err(BadMessage::Form);
        }
        Ok(())
    }
}
impl wire::Message for SaveRequest {
    const MAX_BYTES: usize = SAVE_BYTES;
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct ReadRequest {
    pub head: RequestHead,
    pub clock: Option<ClockReport>,
}
impl Value for ReadRequest {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let f = exact(raw, 2)?;
        Ok(Self { head: f.get("head")?, clock: f.get("clock")? })
    }
}
impl wire::Message for ReadRequest {
    const MAX_BYTES: usize = READ_BYTES;
}

/// Inclusive time bounds, in Unix seconds when used on a queue. A claim only
/// beats another when it could not have been made at or before that other claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct TimeRange {
    pub earliest: i64,
    pub latest: i64,
}
impl TimeRange {
    fn after(self, other: Self) -> bool {
        self.earliest > other.latest
    }
}
impl Value for TimeRange {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let f = exact(raw, 2)?;
        let earliest = signed(&f, "earliest")?;
        let latest = signed(&f, "latest")?;
        if earliest > latest {
            return Err(BadMessage::Form);
        }
        Ok(Self { earliest, latest })
    }
}

/// A checked server-minus-device offset interval. Adapters derive it from an
/// authenticated exchange, discard it on clock/network/scope changes, and track
/// elapsed age on a monotonic clock. Time values in the protocol are whole seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockSample(TimeRange);

impl ClockSample {
    pub fn new(min_offset: i64, max_offset: i64) -> Option<Self> {
        if min_offset > max_offset
            || min_offset < -CLOCK_SLACK
            || max_offset > CLOCK_SLACK
            || max_offset - min_offset > MAX_SAMPLE_UNCERTAINTY
        {
            return None;
        }
        Some(Self(TimeRange { earliest: min_offset, latest: max_offset }))
    }

    /// The server read its clock between the local start and finish. Include any
    /// additional uncertainty from the transport's time encoding in new() instead.
    pub fn measured(device_started: i64, server_at: i64, device_finished: i64) -> Option<Self> {
        Self::new(server_at.checked_sub(device_finished)?, server_at.checked_sub(device_started)?)
    }

    fn server_time(self, device_at: i64) -> Option<TimeRange> {
        Some(TimeRange {
            earliest: device_at.checked_add(self.0.earliest)?,
            latest: device_at.checked_add(self.0.latest)?,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ClockReading {
    pub sample: ClockSample,
    pub age_seconds: u64,
}

impl ClockReading {
    fn fresh(self) -> Option<ClockSample> {
        (self.age_seconds <= MAX_SAMPLE_AGE).then_some(self.sample)
    }

    /// Translate from backend Unix seconds into the viewing device's clock.
    pub fn device_time(self, server_time: TimeRange) -> Option<TimeRange> {
        let ClockSample(offset) = self.fresh()?;
        Some(TimeRange {
            earliest: server_time.earliest.checked_sub(offset.latest)?,
            latest: server_time.latest.checked_sub(offset.earliest)?,
        })
    }
}

/// The device's last verified HTTP Date interval, with monotonic elapsed age.
/// It travels with the request and can change without changing the write identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ClockReport {
    pub min_offset: i64,
    pub max_offset: i64,
    pub age_seconds: u64,
}

impl From<ClockReading> for ClockReport {
    fn from(reading: ClockReading) -> Self {
        let ClockSample(offset) = reading.sample;
        Self { min_offset: offset.earliest, max_offset: offset.latest, age_seconds: reading.age_seconds }
    }
}

impl ClockReport {
    fn fresh(self) -> Option<ClockSample> {
        ClockReading {
            sample: ClockSample::new(self.min_offset, self.max_offset)?,
            age_seconds: self.age_seconds,
        }.fresh()
    }
}

impl Value for ClockReport {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let f = exact(raw, 3)?;
        Ok(Self {
            min_offset: signed(&f, "min_offset")?,
            max_offset: signed(&f, "max_offset")?,
            age_seconds: f.get("age_seconds")?,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sound {
    #[default]
    Unknown,
    Now,
    WasSounding,
}

/// Sound observed in a new, timely save. A placed observation loses its proof
/// when that exact place goes. HTTP-only observations expire on the same clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SoundEvidence {
    Unknown,
    Http,
    Place(PlaceId),
}

impl SoundEvidence {
    fn reported(capture: &Capture, current_place: Option<PlaceId>) -> Self {
        match (capture.sounding, capture.place, current_place) {
            (true, None, None) => Self::Http,
            (true, Some(claimed), Some(current)) if claimed == current => Self::Place(current),
            _ => Self::Unknown,
        }
    }
}

impl Value for SoundEvidence {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        if raw.get().starts_with('"') {
            return wire::read_text(raw, |word| match word {
                "unknown" => Some(Self::Unknown),
                "http" => Some(Self::Http),
                _ => None,
            });
        }
        Ok(Self::Place(exact(raw, 1)?.get("place")?))
    }
}

/// Durable latest save for one device. The row's receipt time bounds its sound.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DeviceSave {
    pub entry: Authority,
    pub sound_evidence: SoundEvidence,
}

impl DeviceSave {
    pub fn sound(&self, current_place: Option<PlaceId>, now: i64) -> Sound {
        let matches = match self.sound_evidence {
            SoundEvidence::Unknown => return Sound::Unknown,
            SoundEvidence::Http => current_place.is_none(),
            SoundEvidence::Place(place) => current_place == Some(place),
        };
        if matches && (0..SOUND_FOR).contains(&now.saturating_sub(self.entry.saved_at)) {
            Sound::Now
        } else {
            Sound::WasSounding
        }
    }
}

impl Value for DeviceSave {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let f = exact(raw, 2)?;
        Ok(Self { entry: f.get("entry")?, sound_evidence: f.get("sound_evidence")? })
    }
}
impl wire::Message for DeviceSave {
    const MAX_BYTES: usize = SAVE_BYTES;
}

/// The current authority's queue in a response, or the payload of a stored device
/// save. All times here are on the backend's clock.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Authority {
    pub device: DeviceId,
    pub claimed_at: TimeRange,
    pub saved_at: i64,
    pub queue: Queue,
}

fn saved_times(fields: &Fields<'_>) -> Result<(TimeRange, i64), BadMessage> {
    let claimed_at: TimeRange = fields.get("claimed_at")?;
    let saved_at = signed(fields, "saved_at")?;
    if saved_at <= 0 || claimed_at.latest > saved_at {
        return Err(BadMessage::Form);
    }
    Ok((claimed_at, saved_at))
}

impl Value for Authority {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let f = exact(raw, 4)?;
        let (claimed_at, saved_at) = saved_times(&f)?;
        Ok(Self { device: f.get("device")?, claimed_at, saved_at, queue: f.get("queue")? })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct View {
    pub revision: u64,
    pub authority: Option<Authority>,
    pub sound: Sound,
}

impl Value for View {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let f = exact(raw, 3)?;
        let view = Self {
            revision: f.get("revision")?,
            authority: f.get("authority")?,
            sound: wire::plain_json(f.0.get("sound").ok_or(BadMessage::Form)?.get())?,
        };
        if !view.valid() {
            return Err(BadMessage::Form);
        }
        Ok(view)
    }
}

impl View {
    fn valid(&self) -> bool {
        if self.authority.is_some() {
            self.revision > 0
        } else {
            self.sound == Sound::Unknown
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ReadAnswer {
    pub current: View,
}

impl Value for ReadAnswer {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        Ok(Self { current: exact(raw, 1)?.get("current")? })
    }
}
impl account::ReplyResult for ReadAnswer {
    const MAX_DONE_BYTES: usize = wire::BODY_MAX_BYTES;

    fn agrees(&self, _: &account::Receipt) -> bool {
        self.current.valid()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refused {
    Clock,
    Late,
    FutureRevision,
    RevisionExhausted,
    ConflictingReuse,
    TooOld,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Mine { claimed_at: TimeRange, saved_at: i64 },
    Other { device: DeviceId, claimed_at: TimeRange, saved_at: i64 },
    Refused(Refused),
}

impl Value for Outcome {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        match exact(raw, 1)?.select(&["mine", "other", "refused"])? {
            ("mine", raw) => {
                let (claimed_at, saved_at) = saved_times(&exact(raw, 2)?)?;
                Ok(Self::Mine { claimed_at, saved_at })
            }
            ("other", raw) => {
                let fields = exact(raw, 3)?;
                let (claimed_at, saved_at) = saved_times(&fields)?;
                Ok(Self::Other { device: fields.get("device")?, claimed_at, saved_at })
            }
            (_, raw) => Ok(Self::Refused(wire::plain_json(raw.get())?)),
        }
    }
}

/// What a matched save reply means for the requesting device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AfterSave {
    Stored,
    ReadQueue,
    Refused,
}

/// Immutable terminal answer. After a loss, read the current queue to build an offer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SaveAnswer {
    pub identity: Identity,
    /// The authenticated stream's high-water mark in the original decision.
    pub floor: u64,
    pub revision: u64,
    pub outcome: Outcome,
}

impl SaveAnswer {
    fn valid(&self) -> bool {
        self.identity.operation == Operation::Queue
            && self.floor >= self.identity.number.get()
            && match &self.outcome {
                Outcome::Mine { .. } => self.revision > 0,
                Outcome::Other { device, .. } => self.revision > 0 && *device != self.identity.scope.device,
                Outcome::Refused(_) => true,
            }
    }

    /// Both successful outcomes have stored the requester's own queue.
    pub fn authority_device(&self) -> Option<DeviceId> {
        match &self.outcome {
            Outcome::Mine { .. } => Some(self.identity.scope.device),
            Outcome::Other { device, .. } => Some(*device),
            Outcome::Refused(_) => None,
        }
    }

    /// Apply only after the enclosing receipt and current app generation were
    /// checked. Persist the stream and the local disposition together. ReadQueue
    /// requests one ordinary Queue read after the sender's own save was accepted.
    pub fn finish_reservation(&self, stream: &mut write::Stream) -> Option<AfterSave> {
        if !self.valid() || !stream.retire(self.identity) {
            return None;
        }
        stream.skip_past(self.floor).ok()?;
        Some(match self.outcome {
            Outcome::Mine { .. } => AfterSave::Stored,
            Outcome::Other { .. } => AfterSave::ReadQueue,
            Outcome::Refused(_) => AfterSave::Refused,
        })
    }
}

impl Value for SaveAnswer {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let f = exact(raw, 4)?;
        Ok(Self {
            identity: f.get("identity")?,
            floor: f.get("floor")?,
            revision: f.get("revision")?,
            outcome: f.get("outcome")?,
        })
    }
}
impl account::ReplyResult for SaveAnswer {
    const MAX_DONE_BYTES: usize = account::SMALL_REPLY_MAX_BYTES;

    fn agrees(&self, receipt: &account::Receipt) -> bool {
        let scope = self.identity.scope;
        self.valid()
            && scope.backend == receipt.stamp.backend
            && scope.account == receipt.stamp.account
            && scope.restore == receipt.stamp.restore
    }
}

/// The account's latest authority revision and the saved row to which it points.
/// A missing row (e.g. after device removal) can have a nonzero revision.
#[derive(Clone, Copy, Debug, Default)]
pub struct State<'a> {
    pub revision: u64,
    pub authority: Option<&'a DeviceSave>,
}

pub struct SaveTurn<'a> {
    pub state: State<'a>,
    /// Other potentially sounding saves for this account. The authority row is
    /// considered separately, whether or not it is included here.
    pub candidates: &'a [&'a DeviceSave],
    pub current_place: &'a dyn Fn(DeviceId) -> Option<PlaceId>,
    /// Backend time when the complete request arrived.
    pub received_at: i64,
    /// Backend time in the serialized write turn.
    pub now: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SaveDecision<'a> {
    /// Commit receipt, high-water mark, per-device row if any, and authority if
    /// changed. Notify only after that commit.
    New {
        answer: SaveAnswer,
        store: Option<DeviceSave>,
        authority_changed: bool,
    },
    Previous(&'a SaveAnswer),
    /// Send the refusal and current floor. Leave durable receipts intact.
    Rejected(SaveAnswer),
}

impl SaveTurn<'_> {
    fn claim(&self, request: &SaveRequest) -> Result<TimeRange, Refused> {
        let clock = request.clock.and_then(ClockReport::fresh).ok_or(Refused::Clock)?;
        let capture = &request.write.payload;
        let sent_at = request.sent_at;
        if self.received_at <= 0 || self.received_at > self.now || capture.captured_at > sent_at {
            return Err(Refused::Clock);
        }
        let sent = clock.server_time(sent_at).ok_or(Refused::Clock)?;
        if sent.earliest > self.received_at {
            return Err(Refused::Clock);
        }
        let captured = clock.server_time(capture.captured_at).ok_or(Refused::Clock)?;
        if self.received_at.saturating_sub(captured.earliest) > MAX_SAVE_AGE {
            return Err(Refused::Late);
        }
        let mut claimed = clock.server_time(capture.claimed_at).ok_or(Refused::Clock)?;
        claimed.latest = claimed.latest.min(self.received_at);
        Ok(claimed)
    }

    fn current_sound(&self, save: &DeviceSave) -> Sound {
        save.sound((self.current_place)(save.entry.device), self.now)
    }

    fn winner<'a>(&'a self, mine: &'a DeviceSave, observed: u64) -> &'a DeviceSave {
        let incumbent = self.state.authority;
        let others = incumbent.filter(|save| save.entry.device != mine.entry.device);
        if self.current_sound(mine) == Sound::Now {
            let sounding = others.into_iter().chain(self.candidates.iter().copied()).filter(|save| {
                save.entry.device != mine.entry.device && self.current_sound(save) == Sound::Now
            });
            let latest = sounding.clone().map(|save| save.entry.claimed_at.latest).max();
            // Rows 1–2. The challenger must be later than every sounding contender.
            if latest.is_none_or(|latest| mine.entry.claimed_at.earliest > latest) {
                return mine;
            }
            if let Some(newest) = sounding.max_by_key(|save| (save.entry.claimed_at.earliest, save.entry.device)) {
                // Preserve a sounding incumbent on a tie. Its own new
                // save replaces the old observation when it is the requester.
                let incumbent = incumbent.map(|save| if save.entry.device == mine.entry.device { mine } else { save });
                if let Some(incumbent) = incumbent.filter(|save| {
                    self.current_sound(save) == Sound::Now && !newest.entry.claimed_at.after(save.entry.claimed_at)
                }) {
                    return incumbent;
                }
                return newest;
            }
        }
        match others {
            // Row 3 takes precedence over having looked.
            Some(other) if self.current_sound(other) == Sound::Now => other,
            // Row 5: a stale view plus an older, tied or ambiguous claim loses.
            Some(other) if observed != self.state.revision && !mine.entry.claimed_at.after(other.entry.claimed_at) => other,
            // Row 4, or no competing incumbent.
            _ => mine,
        }
    }
}

/// Decide with the floor, original outcome and queue rows from the same transaction.
/// The authenticated scope and current proof must still hold in that write turn.
pub fn save<'a>(
    request: &SaveRequest, scope: Scope, floor: u64, receipt: Option<&'a StoredReceipt<SaveAnswer>>,
    turn: SaveTurn<'_>,
) -> Result<SaveDecision<'a>, BadMessage> {
    request.check()?;
    // Bind the envelope before exposing a floor. An unrelated identity cannot
    // be echoed in a reply stamped for this authenticated scope.
    if request.write.scope != scope {
        return Err(BadMessage::Form);
    }
    let identity = request.write.identity()?;
    let now = turn.now.try_into().map_err(|_| BadMessage::Form)?;
    let revision = turn.state.revision;
    let floor_at_decision = floor.max(identity.number.get());
    let refusal = |reason| SaveAnswer {
        identity, floor: floor_at_decision, revision, outcome: Outcome::Refused(reason),
    };
    match write::decide(&identity, scope, floor, receipt, now) {
        write::Decision::New => {}
        write::Decision::Previous(answer) => return Ok(SaveDecision::Previous(answer)),
        write::Decision::ConflictingReuse => return Ok(SaveDecision::Rejected(refusal(Refused::ConflictingReuse))),
        write::Decision::TooOld => return Ok(SaveDecision::Rejected(refusal(Refused::TooOld))),
    }

    let refused = |reason| Ok(SaveDecision::New {
        answer: refusal(reason),
        store: None,
        authority_changed: false,
    });
    let capture = &request.write.payload;
    let claimed_at = match turn.claim(request) {
        Ok(claim) => claim,
        Err(reason) => return refused(reason),
    };
    if capture.observed_revision > revision {
        return refused(Refused::FutureRevision);
    }

    let mine = DeviceSave {
        entry: Authority { device: scope.device, claimed_at, saved_at: turn.received_at, queue: capture.queue.clone() },
        sound_evidence: SoundEvidence::reported(capture, (turn.current_place)(scope.device)),
    };
    let winner = turn.winner(&mine, capture.observed_revision);
    let mine_wins = winner.entry.device == scope.device;
    let authority_changed = mine_wins
        || turn.state.authority.is_none_or(|old| old.entry.device != winner.entry.device);
    let revision = if authority_changed {
        let Some(revision) = revision.checked_add(1) else { return refused(Refused::RevisionExhausted) };
        revision
    } else {
        revision
    };

    let outcome = if mine_wins {
        Outcome::Mine { claimed_at, saved_at: turn.received_at }
    } else {
        Outcome::Other { device: winner.entry.device, claimed_at: winner.entry.claimed_at, saved_at: winner.entry.saved_at }
    };
    Ok(SaveDecision::New {
        answer: SaveAnswer { identity, floor: floor_at_decision, revision, outcome },
        store: Some(mine),
        authority_changed,
    })
}

/// Read a full snapshot even at an unchanged revision. The authenticated
/// response also lets a device measure the clock before it makes an offer.
pub fn read(
    state: State<'_>, now: i64, current_place: impl FnOnce(DeviceId) -> Option<PlaceId>,
) -> ReadAnswer {
    let sound = state.authority.map_or(Sound::Unknown, |save| save.sound(current_place(save.entry.device), now));
    ReadAnswer { current: View { revision: state.revision, authority: state.authority.map(|save| save.entry.clone()), sound } }
}

#[cfg(test)]
mod tests;
