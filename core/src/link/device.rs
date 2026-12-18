//! What the Nexus account line's player-side state machine (`live`) shares with the apps:
//! what a device says it is playing, what a command needs found, and how one is carried out.

use crate::requests::Library;

/// How long a device that was being steered may be gone from the room before the player
/// goes back to this device.
pub const LOST_MS: u64 = 45_000;
/// The most songs to come that a command from another device may leave in this device's
/// queue. An Add that would leave more is refused. (A queue to take over is bounded by
/// what one message carries, which is less. What the person adds at the device itself
/// is not bounded by this: an app's own bound for that, if it has one, is its own.)
pub const MOST_TO_COME: usize = 10_000;

/// What a device says it is playing, in brief.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Brief {
    pub playing: bool,
    pub title: String,
    pub artist: String,
}

/// What a command needs found before it can be carried out, as the app is handed it.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Ready {
    Nothing,
    /// The entry of the queue it means, as the queue stands now: its place after the
    /// current song.
    Entry(usize),
    /// The songs to queue, by id: the ones this device has.
    Songs(Vec<String>),
    /// The queue to take: each song this device has, and whether it was queued by hand;
    /// and where in them to start.
    Queue(Vec<(String, bool)>, usize),
}

/// What came of asking the player to carry a command out: one of three things, and the
/// player says which. (Which it was is not worked out from "nothing changed".)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Carried {
    /// It changed the player.
    Changed,
    /// **It was so already**, and nothing was done: Play while playing, Pause or the stop
    /// that ends a move while not playing, the volume, shuffle or repeat set to what it
    /// is, nothing to clear, an entry put down where it was as what it was.
    AlreadySo,
    /// **It refused**, or could not: the player's own rules would not have it (it may not
    /// play just now), there is nowhere to seek to, nothing to go on to, the entry is not
    /// there. The player is as it was.
    Refused,
}

/// Which entry after the current song a command means: the one at `at`, if it is still
/// the song its sender saw there, or else the nearest copy of that song.
pub fn entry(ahead: &[String], at: u64, id: &str) -> Option<usize> {
    let at = at as usize;
    if ahead.get(at).is_some_and(|there| there == id) {
        return Some(at);
    }
    ahead.iter().enumerate().filter(|(_, there)| there.as_str() == id).map(|(place, _)| place).min_by_key(|place| place.abs_diff(at))
}

/// The songs of a queue sent by another device that this device has, each with whether it
/// was queued by hand (the `queued` straight after the one to start with), and where in
/// them to start. Songs this library doesn't have are left out.
pub fn known(library: &dyn Library, ids: &[String], start: usize, queued: usize) -> (Vec<(String, bool)>, usize) {
    let has = library.has_songs(ids);
    let (mut songs, mut begin) = (Vec::new(), 0);
    for (place, id) in ids.iter().enumerate() {
        if place == start {
            begin = songs.len();
        }
        if has.get(place) == Some(&true) {
            songs.push((id.clone(), place > start && place <= start + queued));
        }
    }
    let begin = begin.min(songs.len().saturating_sub(1));
    (songs, begin)
}

#[cfg(test)]
mod tests;

mod live;
pub use live::{AskId, HostRow, HostView, LeftMusic, OfferPlay, OfferTaken, nexus_latest_claim, LiveDevice, LiveEffect, LiveFacts, LivePeer, LivePlayer, LiveRow, LiveTurn, PressFailure, PressRefusalReason, PressResult, PressWaiting, SummaryAim, RemotePlayerFacts, ScopedRefusal, SteeringFullDelay, SteeringSummary, SummaryOverFull, nexus_peer_authority, ClockShown, KEPT_FULL_MS, KeptFull, WindowClock};
