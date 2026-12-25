//! Actual output status for a linked player. The adapter supplies observations and events.

use super::message::{SoundSample, SoundStatus};

const BUFFERING_MS: u64 = 250;
const STALLED_MS: u64 = 1_500;
/// A place at least this far before the parked one, in seconds, is another time round. Anything
/// nearer may be the output's own unsteady reading, and is soon past the parked place if it isn't.
const ROUND_BACK: f64 = 1.0;

/// The outer output option is absent when the sample could not be read. A readable
/// observation without a position says there is no output from an entry.
pub struct SoundTick {
    pub now_ms: u64,
    pub has_entry: bool,
    pub playing: bool,
    pub current: u64,
    pub next: u64,
    /// The audio engine reached the current entry's end of stream.
    pub decoder_finished: bool,
    pub output: Option<Option<(u64, f64)>>,
    pub server_wait: bool,
}

#[derive(Debug, Clone, Copy)]
enum PositionFence {
    Resume(Option<f64>),
    Seek(Option<f64>),
}

impl PositionFence {
    fn allows(&mut self, position: f64) -> bool {
        match self {
            Self::Resume(Some(parked)) => {
                if position <= *parked - ROUND_BACK {
                    // The same entry has begun again (repeat one): from here on it has to move.
                    *parked = position;
                    return false;
                }
                position > *parked
            }
            Self::Seek(Some(before)) => position != *before,
            Self::Resume(parked) => {
                // The first readable sample could still be the exact parked position.
                *parked = Some(position);
                false
            }
            Self::Seek(_) => true,
        }
    }
}

#[derive(Default)]
pub struct SoundTracker {
    token: u64,
    sounded: bool,
    failed: bool,
    position: Option<f64>,
    advance_ms: Option<u64>,
    fence: Option<PositionFence>,
    sample: Option<SoundSample>,
}

impl SoundTracker {
    /// A new entry, including another occurrence of the same song.
    pub fn start(&mut self, token: u64) {
        *self = Self { token, ..Self::default() };
    }

    /// A stream opened again for the same entry, after a seek or during recovery.
    pub fn reload(&mut self, token: u64) {
        self.token = token;
        self.position = None;
        self.advance_ms = None;
        self.fence = None;
    }

    pub fn play_press(&mut self, playing: bool, parked: Option<f64>) {
        self.failed = false;
        if playing {
            self.sounded = false;
            self.position = parked;
            self.advance_ms = None;
            self.fence = Some(PositionFence::Resume(parked));
        }
    }

    pub fn seek(&mut self, before: Option<f64>) {
        self.fence = Some(PositionFence::Seek(before.or(self.position)));
        self.position = None;
        self.advance_ms = None;
    }

    pub fn failed(&mut self) {
        self.failed = true;
    }

    pub fn observe(&mut self, tick: SoundTick) {
        if !tick.has_entry {
            *self = Self::default();
            return;
        }
        let output = tick.output.flatten().filter(|(_, seconds)| seconds.is_finite() && *seconds >= 0.0);
        let token = if tick.next != 0 && output.is_some_and(|(token, _)| token == tick.next) {
            // Gapless output leads the logical cursor. Count the new entry's sound now.
            tick.next
        } else if self.token != 0 && self.token == tick.next {
            self.token
        } else {
            tick.current
        };
        if token != self.token && !(token == 0 && self.failed) {
            self.start(token);
        }

        // The ring can be between tokens while the next entry is already armed. Give
        // that boundary the existing stall window without calling the old title buffering.
        let handing_off = token == tick.current && tick.next != 0 && tick.decoder_finished && self.position.is_some()
            && self.sample.is_some_and(|sample| sample.status == SoundStatus::Playing);
        let status = if self.failed {
            SoundStatus::Stalled
        } else if !tick.playing {
            if let Some((_, seconds)) = output.filter(|(out, _)| *out == token) {
                self.position = Some(seconds);
            }
            SoundStatus::Paused
        } else {
            let advance = output.filter(|(out, seconds)| {
                token != 0 && *out == token && self.position != Some(*seconds)
                    && self.fence.as_mut().is_none_or(|fence| fence.allows(*seconds))
            });
            if let Some((_, seconds)) = advance {
                self.position = Some(seconds);
                self.advance_ms = Some(tick.now_ms);
                self.fence = None;
                self.sounded = true;
                SoundStatus::Playing
            } else if !self.sounded {
                SoundStatus::Starting
            } else {
                let elapsed = tick.now_ms.saturating_sub(*self.advance_ms.get_or_insert(tick.now_ms));
                if tick.server_wait || elapsed >= STALLED_MS {
                    SoundStatus::Stalled
                } else if tick.output.is_none() && self.position.is_some() {
                    self.sample.map_or(SoundStatus::Playing, |sample| sample.status)
                } else if handing_off {
                    SoundStatus::Playing
                } else if elapsed >= BUFFERING_MS || self.position.is_none() {
                    SoundStatus::Buffering
                } else {
                    SoundStatus::Playing
                }
            }
        };
        self.sample = Some(SoundSample { status, position_ms: self.position.map(|seconds| (seconds * 1_000.0) as u32) });
    }

    /// Get the reading only for the entry the adapter is about to describe.
    pub fn sample(&self, token: u64) -> Option<SoundSample> {
        (token == self.token || token == 0 && self.failed).then_some(self.sample).flatten()
    }
}

/// The remote clock projects a sampled position only while advancing audio was reported.
pub fn position(sample: SoundSample, fallback: f64, duration: f64, heard_ms: u64, now_ms: u64) -> f64 {
    let at = sample.position_ms.map_or(fallback, |ms| f64::from(ms) / 1_000.0);
    let advance = if sample.status == SoundStatus::Playing {
        now_ms.saturating_sub(heard_ms) as f64 / 1_000.0
    } else {
        0.0
    };
    (at + advance).min(duration)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tick(tracker: &mut SoundTracker, now_ms: u64, playing: bool, current: u64, output: Option<(u64, f64)>) -> SoundStatus {
        tracker.observe(SoundTick { now_ms, has_entry: true, playing, current, next: 0, decoder_finished: false, output: Some(output), server_wait: false });
        tracker.sample(current).unwrap().status
    }

    #[test]
    fn a_slow_first_start_is_still_starting() {
        let mut tracker = SoundTracker::default();
        assert_eq!(tick(&mut tracker, 0, true, 1, None), SoundStatus::Starting);
        assert_eq!(tick(&mut tracker, 5_000, true, 1, None), SoundStatus::Starting);
        assert_eq!(tick(&mut tracker, 5_250, true, 1, Some((1, 0.3))), SoundStatus::Playing);
        assert_eq!(tick(&mut tracker, 5_500, true, 1, Some((1, 0.3))), SoundStatus::Buffering);
        assert_eq!(tick(&mut tracker, 6_750, true, 1, None), SoundStatus::Stalled);
    }

    #[test]
    fn resume_waits_past_the_parked_position_with_or_without_a_read_at_the_press() {
        for parked in [Some(13.0), None] {
            let mut tracker = SoundTracker::default();
            assert_eq!(tick(&mut tracker, 0, true, 1, Some((1, 12.0))), SoundStatus::Playing);
            tracker.play_press(false, None);
            assert_eq!(tick(&mut tracker, 200, false, 1, Some((1, 13.0))), SoundStatus::Paused);
            tracker.play_press(true, parked);
            assert_eq!(tick(&mut tracker, 500, true, 1, Some((1, 13.0))), SoundStatus::Starting);
            assert_eq!(tick(&mut tracker, 3_000, true, 1, Some((1, 13.0))), SoundStatus::Starting);
            assert_eq!(tick(&mut tracker, 3_250, true, 1, Some((1, 13.2))), SoundStatus::Playing);
        }
    }

    /// One song on repeat, paused in its last seconds and played on: the phone then hears nothing of the
    /// old round any more, and the new one begins far before the place it was paused at, under the same token.
    #[test]
    fn a_play_at_the_end_of_a_round_is_playing_soon_after_the_next_begins() {
        let mut tracker = SoundTracker::default();
        assert_eq!(tick(&mut tracker, 0, true, 1, Some((1, 170.5))), SoundStatus::Playing);
        tracker.play_press(false, None);
        assert_eq!(tick(&mut tracker, 200, false, 1, Some((1, 170.7))), SoundStatus::Paused);
        tracker.play_press(true, Some(170.7));
        assert_eq!(tick(&mut tracker, 1_000, true, 1, None), SoundStatus::Starting);
        assert_eq!(tick(&mut tracker, 2_000, true, 1, None), SoundStatus::Starting);
        // The new round. One reading of it isn't sound yet, nor is the same place read again.
        assert_eq!(tick(&mut tracker, 2_250, true, 1, Some((1, 0.1))), SoundStatus::Starting);
        assert_eq!(tick(&mut tracker, 2_500, true, 1, Some((1, 0.1))), SoundStatus::Starting);
        assert_eq!(tick(&mut tracker, 2_750, true, 1, Some((1, 0.35))), SoundStatus::Playing);
        assert_eq!(tracker.sample(1).unwrap().position_ms, Some(350));
    }

    #[test]
    fn an_output_that_reads_a_little_before_the_parked_place_is_no_new_sound() {
        let mut tracker = SoundTracker::default();
        tick(&mut tracker, 0, true, 1, Some((1, 12.0)));
        tracker.play_press(false, None);
        tick(&mut tracker, 200, false, 1, Some((1, 13.0)));
        tracker.play_press(true, Some(13.0));
        for (now_ms, at) in [(500, 12.1), (750, 12.6), (1_000, 13.0)] {
            assert_eq!(tick(&mut tracker, now_ms, true, 1, Some((1, at))), SoundStatus::Starting, "{at} s");
        }
        assert_eq!(tick(&mut tracker, 1_250, true, 1, Some((1, 13.2))), SoundStatus::Playing);
    }

    #[test]
    fn a_seek_does_not_turn_the_old_position_into_new_sound() {
        let mut tracker = SoundTracker::default();
        tick(&mut tracker, 0, true, 1, Some((1, 12.0)));
        tracker.seek(Some(12.0));
        assert_eq!(tick(&mut tracker, 250, true, 1, Some((1, 12.0))), SoundStatus::Buffering);
        assert!(tracker.sample(1).unwrap().position_ms.is_none());
        assert_eq!(tick(&mut tracker, 500, true, 1, Some((1, 12.0))), SoundStatus::Buffering);
        assert_eq!(tick(&mut tracker, 750, true, 1, Some((1, 3.0))), SoundStatus::Playing);
        assert_eq!(tracker.sample(1).unwrap().position_ms, Some(3_000));
    }

    #[test]
    fn gapless_output_changes_entry_before_the_cursor() {
        let mut tracker = SoundTracker::default();
        tick(&mut tracker, 0, true, 1, Some((1, 12.0)));
        tracker.observe(SoundTick {
            now_ms: 250, has_entry: true, playing: true, current: 1, next: 2, decoder_finished: true,
            output: Some(Some((2, 0.2))), server_wait: false,
        });
        assert!(tracker.sample(1).is_none());
        assert_eq!(tracker.sample(2), Some(SoundSample { status: SoundStatus::Playing, position_ms: Some(200) }));
        assert_eq!(tick(&mut tracker, 300, true, 2, Some((2, 0.25))), SoundStatus::Playing);
    }

    #[test]
    fn a_sample_at_the_end_of_the_old_track_does_not_flash_buffering_at_a_gapless_boundary() {
        let mut tracker = SoundTracker::default();
        // The position is well clear of rounded library durations. EOF is the evidence.
        tick(&mut tracker, 10, true, 1, Some((1, 26.3)));
        tracker.observe(SoundTick {
            now_ms: 260, has_entry: true, playing: true, current: 1, next: 2, decoder_finished: true,
            output: Some(None), server_wait: false,
        });
        assert_eq!(tracker.sample(1).unwrap().status, SoundStatus::Playing);
        tracker.observe(SoundTick {
            now_ms: 510, has_entry: true, playing: true, current: 1, next: 2, decoder_finished: true,
            output: Some(Some((2, 0.23))), server_wait: false,
        });
        assert!(tracker.sample(1).is_none());
        assert_eq!(tracker.sample(2).unwrap().status, SoundStatus::Playing);

        // An armed successor alone is no evidence of a handoff.
        tracker.start(1);
        tick(&mut tracker, 0, true, 1, Some((1, 19.74)));
        tracker.observe(SoundTick {
            now_ms: 250, has_entry: true, playing: true, current: 1, next: 2, decoder_finished: false,
            output: Some(None), server_wait: false,
        });
        assert_eq!(tracker.sample(1).unwrap().status, SoundStatus::Buffering);

        // If the next entry never begins, the usual stall deadline still applies.
        tracker.start(1);
        tick(&mut tracker, 0, true, 1, Some((1, 19.74)));
        tracker.observe(SoundTick {
            now_ms: STALLED_MS, has_entry: true, playing: true, current: 1, next: 2, decoder_finished: true,
            output: Some(None), server_wait: false,
        });
        assert_eq!(tracker.sample(1).unwrap().status, SoundStatus::Stalled);
    }

    /// One song on repeat. The phone keeps the entry's token and its place goes back to the start;
    /// the PC loads the song again under another token. Both are Playing in every round, at the
    /// round's own place, as long as the adapter says which entry sounds.
    #[test]
    fn a_song_on_repeat_is_playing_in_every_round() {
        const LENGTH_MS: u64 = 6_000;
        for anew in [false, true] {
            let mut tracker = SoundTracker::default();
            for round in 0..4u64 {
                let (current, next) = if anew { (round + 1, round + 2) } else { (1, 0) };
                for ms in (250..LENGTH_MS).step_by(250) {
                    tracker.observe(SoundTick {
                        now_ms: round * LENGTH_MS + ms, has_entry: true, playing: true, current, next,
                        decoder_finished: ms > LENGTH_MS - 1_000, output: Some(Some((current, ms as f64 / 1_000.0))), server_wait: false,
                    });
                    assert_eq!(tracker.sample(current), Some(SoundSample { status: SoundStatus::Playing, position_ms: Some(ms as u32) }),
                        "another token each time: {anew}, round {round}, {ms} ms");
                }
            }
        }
    }

    #[test]
    fn unreadable_output_stalls_after_the_same_deadline_as_an_unchanged_sample() {
        let mut tracker = SoundTracker::default();
        assert_eq!(tick(&mut tracker, 0, true, 1, Some((1, 19.74))), SoundStatus::Playing);
        for (now_ms, status) in [(400, SoundStatus::Playing), (1_500, SoundStatus::Stalled), (10_000, SoundStatus::Stalled)] {
            tracker.observe(SoundTick {
                now_ms, has_entry: true, playing: true, current: 1, next: 0, decoder_finished: false,
                output: None, server_wait: false,
            });
            assert_eq!(tracker.sample(1).unwrap().status, status, "{now_ms} ms");
        }
    }

    #[test]
    fn giving_up_latches_stalled_until_a_press_or_idle() {
        let mut tracker = SoundTracker::default();
        tick(&mut tracker, 0, true, 1, None);
        tracker.failed();
        assert_eq!(tick(&mut tracker, 3_000, false, 0, None), SoundStatus::Stalled);
        tracker.seek(None);
        assert_eq!(tick(&mut tracker, 6_000, false, 0, None), SoundStatus::Stalled);
        tracker.play_press(false, None);
        assert_eq!(tick(&mut tracker, 6_001, false, 0, None), SoundStatus::Paused);
        tracker.failed();
        tracker.observe(SoundTick { now_ms: 6_002, has_entry: false, playing: false, current: 0, next: 0, decoder_finished: false, output: Some(None), server_wait: false });
        assert!(tracker.sample(0).is_none());
    }

    #[test]
    fn passing_over_a_failed_entry_follows_the_new_entry() {
        let mut tracker = SoundTracker::default();
        tick(&mut tracker, 0, true, 1, Some((1, 12.0)));
        tracker.failed();
        assert_eq!(tick(&mut tracker, 1, true, 1, None), SoundStatus::Stalled);
        assert_eq!(tick(&mut tracker, 250, true, 2, Some((1, 12.0))), SoundStatus::Starting);
        assert_eq!(tick(&mut tracker, 500, true, 2, Some((2, 0.2))), SoundStatus::Playing);
    }

    #[test]
    fn the_clock_only_advances_when_playing() {
        for status in [SoundStatus::Paused, SoundStatus::Starting, SoundStatus::Buffering, SoundStatus::Stalled] {
            assert_eq!(position(SoundSample { status, position_ms: Some(700) }, 3.0, 12.0, 1_000, 4_000), 0.7);
        }
        assert_eq!(position(SoundSample { status: SoundStatus::Playing, position_ms: None }, 3.0, 12.0, 1_000, 4_000), 6.0);
        assert_eq!(position(SoundSample { status: SoundStatus::Playing, position_ms: None }, 3.0, 5.0, 1_000, 4_000), 5.0);
    }
}
