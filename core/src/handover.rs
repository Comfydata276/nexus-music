//! The play queue between devices: what both ends of it hold to. The deciding is
//! [`crate::nexus::queue`]'s (`sharing_look`); whose the queue is, is said at the person's own
//! action ([`crate::ways`]).
//!
//! **A queue the person has made their own is never replaced by itself.** Another device's newer
//! queue is put in its place, paused, only while this one is empty, or is one taken up from
//! another device with nothing done to it since. Otherwise it is only ever **offered**
//! ("Continue here"), for the person to take or leave; once taken, it is this device's own.
//!
//! **A queue that has been handed to another device is that device's.** When the person moves
//! their music from this device to another, the other took the queue by the person's own choice.
//! Here it is from that moment as a queue taken up from that device and not touched: it is not
//! saved, and it follows, until the person uses it here. [`HANDED`] is the mark of it, set
//! before this device's sound is stopped: otherwise the stop, on a device that had played on
//! since its last save, would be saved as the newest thing that happened.

use crate::model::Song;

/// How much of a long queue is passed on: this many songs before the current one...
pub const QUEUE_BEHIND: usize = 50;
/// ...and this many from it onwards.
pub const QUEUE_AHEAD: usize = 450;
/// For how long after another device saved its queue it is offered as "Continue here" to one that
/// is playing.
pub const OFFER_FOR: i64 = 30 * 60;

/// What stands for "taken up from" while the queue is one this device has handed to another and
/// not used since (see the top of this file).
pub const HANDED: &str = "handed to another device";

/// Whose the queue is as the app starts (what it was "taken up from"), from what was kept with the queue's place.
/// **Where linking the person's devices does not exist in this run** (it is behind a
/// switch), a queue found marked as handed to another device is this device's own:
/// nothing in such a run hands a queue on or takes a mark back, and the mark would keep
/// the queue from being saved for as long as it was left alone.
pub fn restored(taken: Option<String>, linking: bool) -> Option<String> {
    taken.filter(|taken| linking || taken != HANDED)
}

pub(crate) fn saved_eligible(song: &Song) -> bool {
    song.radio_url.is_empty() && crate::ids::ok(&song.id)
}

pub(crate) fn saved_span(cursor: usize) -> (usize, usize) {
    let from = cursor.saturating_sub(QUEUE_BEHIND);
    (from, cursor - from + QUEUE_AHEAD)
}

pub(crate) fn resume_position(position_ms: u64, duration: f64) -> f64 {
    let position = position_ms as f64 / 1000.0;
    if duration > 0.0 && position >= duration - 1.0 { 0.0 } else { position.max(0.0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A run of the app in which linking does not exist never hands a queue on, follows
    /// nothing and gives nothing back: a mark left by a run in which it did is not kept.
    #[test]
    fn a_queue_found_marked_as_handed_on_is_this_devices_own_where_linking_does_not_exist() {
        assert_eq!(restored(Some(HANDED.into()), false), None);
        assert_eq!(restored(Some(HANDED.into()), true), Some(HANDED.into()));
        // One taken up from another device is that device's still, either way.
        for linking in [false, true] {
            assert_eq!(restored(Some("2026-11-26T10:00:00Z".into()), linking), Some("2026-11-26T10:00:00Z".into()));
            assert_eq!(restored(None, linking), None);
        }
    }
}
