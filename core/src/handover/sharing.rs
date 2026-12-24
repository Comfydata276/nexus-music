//! The player's side of Nexus saved-queue sharing. The legacy music-server
//! handover still uses its original entry points.

use super::{
    Authority, Capture, ClockReading, MAX_CONTEXT_CHARS, Queue, Sound, TimeRange, View, exact, signed,
    wire::{self, BadMessage, Value},
};
use crate::{
    handover::{HANDED, OFFER_FOR, resume_position, saved_eligible, saved_span},
    link::text,
    model::Song,
    nexus::{account::DeviceId, line::PlaceId},
    ways::Owed,
};

use serde::Serialize;
use serde_json::value::RawValue;

/// At most fifty before the exact current occurrence and 450 from it. Count
/// only surviving manual entries and keep their order when station slots drop.
pub fn saved_window(
    songs: &[&Song], cursor: usize, position: f64, queued: usize, context: &str,
) -> Result<Option<Queue>, BadMessage> {
    let Some(current) = songs.get(cursor).filter(|song| saved_eligible(song)) else {
        return Ok(None);
    };
    let (from, count) = saved_span(cursor);
    let mut ids = Vec::new();
    let mut index = 0;
    let mut kept_queued = 0;
    for (slot, song) in songs.iter().enumerate().skip(from).take(count) {
        if saved_eligible(song) {
            index += usize::from(slot < cursor);
            kept_queued += usize::from(slot > cursor && slot - cursor <= queued);
            ids.push(song.id.clone());
        }
    }
    Queue::new(
        ids, current.id.clone(), index, (position.max(0.0) * 1000.0) as u64,
        kept_queued, text::cut(context, MAX_CONTEXT_CHARS),
    ).map(Some)
}

/// The unsaved choice kept beside the local queue in its account scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct PendingClaim {
    claimed_at: i64,
    observed_revision: u64,
}

impl Value for PendingClaim {
    fn read(raw: &RawValue) -> Result<Self, BadMessage> {
        let f = exact(raw, 2)?;
        let claimed_at = signed(&f, "claimed_at")?;
        if claimed_at <= 0 {
            return Err(BadMessage::Form);
        }
        Ok(Self { claimed_at, observed_revision: f.get("observed_revision")? })
    }
}

impl wire::Message for PendingClaim {
    const MAX_BYTES: usize = 128;
}

/// Runtime claim for a currently owned player queue. Resume an unsaved choice
/// when its queue is restored in the same scope. A passive restore without a
/// pending choice starts empty, as do account changes and handing on.
#[derive(Clone, Copy, Debug, Default)]
pub struct QueueClaim(Option<Choice>);

#[derive(Clone, Copy, Debug)]
struct Choice {
    stamp: PendingClaim,
    pending: bool,
    may_report_sound: bool,
}

impl QueueClaim {
    /// A restored choice may be saved with its original stamp and revision.
    /// Sound comes from a new player choice in this run.
    pub fn resume(pending: PendingClaim) -> Self {
        Self(Some(Choice { stamp: pending, pending: true, may_report_sound: false }))
    }

    pub fn pending(&self) -> Option<PendingClaim> {
        self.0.filter(|choice| choice.pending).map(|choice| choice.stamp)
    }

    /// Feed the result of the one Ways statement for this choice. Automatic
    /// playback progress can update a capture under an existing claim. Use the
    /// authority revision seen at the press, or the offered revision for Continue.
    pub fn chose(&mut self, owed: Owed, at: i64, observed_revision: u64) {
        if owed.claim {
            self.0 = (at > 0).then_some(Choice {
                stamp: PendingClaim { claimed_at: at, observed_revision },
                pending: true,
                may_report_sound: true,
            });
        }
    }

    /// Clear the persisted obligation after a checked successful save of this
    /// choice, whichever device won. The app also fences the player choice
    /// generation, including distinct presses in the same second.
    pub fn stored(&mut self, capture: &Capture) -> bool {
        let Some(choice) = self.0.as_mut() else { return false };
        if !choice.pending || choice.stamp.claimed_at != capture.claimed_at()
            || choice.stamp.observed_revision != capture.observed_revision()
        {
            return false;
        }
        choice.pending = false;
        true
    }

    pub fn clear(&mut self) {
        self.0 = None;
    }

    /// Take a fresh player snapshot for each opportunity. The caller fences
    /// its account and player generation at send and uses the shared Stream.
    pub fn capture(
        self, queue: Queue, captured_at: i64, sounding: bool, place: Option<PlaceId>,
    ) -> Result<Option<Capture>, BadMessage> {
        self.0.map(|choice| {
            let (sounding, place) = if choice.may_report_sound { (sounding, place) } else { (false, None) };
            Capture::new(queue, choice.stamp.observed_revision, choice.stamp.claimed_at, captured_at, sounding, place)
        }).transpose()
    }
}

/// A saved local queue can be protected across restart independently of whether
/// it has an unsaved choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ownership {
    Empty,
    Own { claimed_at: i64 },
    Following { revision: u64, claimed_at: i64 },
    HandedOn { claimed_at: i64 },
}

impl Ownership {
    /// Retain ownership of a nonempty queue saved by the released apps. The
    /// caller supplies Empty for an empty player and scopes any pending claim
    /// separately.
    pub fn from_released(stamp: i64, taken: Option<&str>) -> Self {
        match taken {
            None => Self::Own { claimed_at: stamp },
            Some(HANDED) => Self::HandedOn { claimed_at: stamp },
            Some(_) => Self::Following { revision: 0, claimed_at: stamp },
        }
    }
}

pub struct SharingHere<'a> {
    pub device: DeviceId,
    pub ownership: Ownership,
    pub sounding: bool,
    /// The window for comparison, if the current entry is eligible to save.
    /// A radio or locally owned queue outside wire bounds is still protected.
    pub queue: Option<&'a Queue>,
    /// The latest offer taken or acted past. Scope this to backend/restore.
    pub dismissed_through: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Offered<'a> {
    pub revision: u64,
    pub authority: &'a Authority,
    /// Claim range on the viewing device's clock.
    pub claimed_at: TimeRange,
    pub sound: Sound,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SharingLook<'a> {
    Nothing,
    TakeUp(Offered<'a>),
    Continue(Offered<'a>),
}

/// The app applies only an in-order, scope-checked view. A look can never
/// generate a save, so restoring the player's own queue stays passive.
pub fn sharing_look<'a>(
    view: &'a View, here: &SharingHere<'_>, clock: Option<ClockReading>, now: i64,
) -> SharingLook<'a> {
    let (Some(theirs), Some(clock)) = (&view.authority, clock) else {
        return SharingLook::Nothing;
    };
    if theirs.device == here.device || view.revision <= here.dismissed_through {
        return SharingLook::Nothing;
    }
    let Some(claimed_at) = clock.device_time(theirs.claimed_at) else {
        return SharingLook::Nothing;
    };
    let (stamp, own) = match here.ownership {
        Ownership::Empty => (0, false),
        Ownership::Own { claimed_at } => (claimed_at, true),
        Ownership::Following { revision, .. } if view.revision <= revision => return SharingLook::Nothing,
        Ownership::Following { claimed_at, .. } | Ownership::HandedOn { claimed_at } => (claimed_at, false),
    };
    let offered = Offered { revision: view.revision, authority: theirs, claimed_at, sound: view.sound };
    if !here.sounding && !own && claimed_at.earliest >= stamp {
        return SharingLook::TakeUp(offered);
    }

    // Position moves during playback without making a different queue. The
    // exact occurrence of a repeated id still matters.
    let same = here.queue.is_some_and(|mine| mine.index() == theirs.queue.index() && mine.ids() == theirs.queue.ids());
    let timely = if here.sounding {
        let at = TimeRange { earliest: theirs.saved_at, latest: theirs.saved_at };
        clock.device_time(at).is_some_and(|at| {
            at.earliest <= now && now.saturating_sub(at.earliest) < OFFER_FOR
        })
    } else {
        claimed_at.earliest > stamp
    };
    if timely && !same {
        SharingLook::Continue(offered)
    } else {
        SharingLook::Nothing
    }
}

#[derive(Debug)]
pub struct Pickup<'a> {
    pub songs: Vec<&'a Song>,
    pub index: usize,
    pub position: f64,
    pub queued: usize,
    pub context: &'a str,
}

/// The caller resolves each slot with its existing local playability checks: the id as it is,
/// and if the copy of the library has no such song, one of the same recording. (Aurral names a
/// song anew when the album it was named by goes: `album-song:4:…` becomes `song:…`.)
/// Start at the exact saved occurrence if playable, or at the first playable
/// occurrence after it. No network is needed to use an accepted offer.
pub fn pickup<'a>(queue: &'a Queue, resolved: &[Option<&'a Song>]) -> Option<Pickup<'a>> {
    if resolved.len() != queue.ids().len() {
        return None;
    }
    let playable = |slot: usize| {
        resolved[slot].filter(|song| saved_eligible(song) && crate::ids::same(&song.id, &queue.ids()[slot]))
    };
    let (start_slot, start) = (queue.index()..resolved.len())
        .find_map(|slot| playable(slot).map(|song| (slot, song)))?;
    let manual_end = queue.index() + queue.queued();
    let mut songs = Vec::new();
    let mut index = 0;
    let mut queued = 0;
    for slot in 0..resolved.len() {
        if let Some(song) = playable(slot) {
            index += usize::from(slot < start_slot);
            queued += usize::from(slot > start_slot && slot <= manual_end);
            songs.push(song);
        }
    }
    let position = if start_slot == queue.index() {
        resume_position(queue.position_ms(), start.duration as f64)
    } else {
        0.0
    };
    Some(Pickup { songs, index, queued, context: queue.context(), position })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::samples::{SONG, SONG_BY_NAME, SONG_COPY};

    #[test]
    fn a_song_that_is_named_anew_is_still_picked_up() {
        let song = |id: &str| Song { id: id.into(), duration: 200, ..Song::default() };
        let queue = Queue::new(vec![SONG_BY_NAME.into(), SONG_COPY.into(), "b".into()], SONG_COPY.into(), 1, 30_000, 0, String::new()).unwrap();
        let (first, now, other) = (song(SONG_BY_NAME), song(SONG), song("c"));
        // The last slot was resolved to another song, which is a fault of the caller's.
        let picked = pickup(&queue, &[Some(&first), Some(&now), Some(&other)]).unwrap();
        assert_eq!(picked.songs.iter().map(|song| song.id.as_str()).collect::<Vec<_>>(), [SONG_BY_NAME, SONG]);
        assert_eq!((picked.index, picked.position), (1, 30.0));
    }
}
