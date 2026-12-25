//! One-host mode: one look more as the song of the device followed ends.
//!
//! The routine look goes every [`LOOK_EVERY_MS`], and news makes one go sooner. Without news the
//! player here stands at the end of a song that is over, for up to that long: where the next song
//! has the same title and artist or is the same one again (neither is news), and where the other
//! device is late to tell. So a look is due once the song must be over, if none has gone since.
//!
//! **The end** is the song's length after its place, counted from when that place arrived here
//! and not from when it was asked for: on a slow line this is later than the true end, never
//! sooner. The place is that of the sound, where the other device tells it, else its player's.
//! Lengths are told in whole seconds, so [`AFTER_END_MS`] is added.
//!
//! **There is no such end,** and only the routine look, where the length is not known, the device is
//! paused, its sound is known not to be moving (starting, buffering, stalled), or nothing comes
//! after the song (the last one, repeat off: its stop is news).
//!
//! **Once for each round of a song.** What the look finds may still be the old song, longer than its
//! length says or with the next one slow to begin. No other goes then, until the device is heard to
//! play another song, or this one from further back.
//!
//! An app needs nothing for this but to ask what [`LiveDevice::looks_due`] says at each turn, which
//! both do four times a second while they follow a device that plays. So it is no deadline of
//! [`LiveDevice::next_deadline_ms`], as the routine look is none in this mode.

use super::*;
use crate::link::message::Entry;

/// How long after the reckoned end the look goes.
const AFTER_END_MS: u64 = 1_000;

/// The round of a song that has had its look.
#[derive(Debug)]
pub(super) struct EndLooked {
    song: String,
    /// The player's place when last heard before that look, in seconds.
    place: f64,
}

impl Peer {
    /// When the look past the end of the song may go, if one is still to go for it.
    pub(super) fn end_look_at(&self, now_ms: u64) -> Option<u64> {
        // (A command's answer brings its own look.)
        if self.end_looked.is_some() || self.look.is_some() || self.outgoing.is_some() || !self.pressed.is_empty() {
            return None;
        }
        let due = self.song_over(now_ms)?.0;
        self.last_look.is_none_or(|(last, _)| last < due).then_some(due)
    }

    /// For a look that goes now, whatever it goes for: the round it is past the end of, if it is.
    pub(super) fn past_end(&self, now_ms: u64) -> Option<EndLooked> {
        let (due, song, place) = self.song_over(now_ms)?;
        (due <= now_ms).then(|| EndLooked { song: song.id.clone(), place })
    }

    /// The device has said in full what it plays: another song, or this one begun again, has its own look.
    pub(super) fn end_heard(&mut self, full: &Full) {
        // (A second, so that an unsteady place is not taken for a new round.)
        self.end_looked.take_if(|looked|
            full.now.as_ref().is_none_or(|song| song.id != looked.song) || full.position + 1.0 < looked.place);
    }

    /// From when on the song last heard of must be over, the song, and its player's place as heard.
    fn song_over(&self, now_ms: u64) -> Option<(u64, &Entry, f64)> {
        let heard = self.state.as_ref().filter(|heard| heard.state.playing && heard.fresh(now_ms))?;
        let player = &heard.view.as_ref()?.player;
        let full = &player.full;
        let song = full.now.as_ref().filter(|song| song.duration > 0)?;
        if full.repeat == 0 && full.queue.is_empty() && full.more == 0 {
            return None;
        }
        let (place, since_ms) = match self.heard_sound(heard.state.against, now_ms) {
            Some((sound, _)) if sound.status != SoundStatus::Playing => return None,
            Some((SoundSample { position_ms: Some(ms), .. }, heard_ms)) if heard_ms >= player.heard_ms =>
                (f64::from(ms) / 1_000.0, heard_ms),
            _ => (full.position, player.heard_ms),
        };
        let left_ms = ((f64::from(song.duration) - place).max(0.0) * 1_000.0) as u64;
        Some((since_ms.saturating_add(left_ms).saturating_add(AFTER_END_MS), song, full.position))
    }
}
