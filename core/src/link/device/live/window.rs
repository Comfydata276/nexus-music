//! The window (C58): a summary of the same player is ahead of the Full this device holds,
//! because a press was carried out there and its Full has not come yet.
//!
//! * What of the Full stays painted: [`SteeringSummary::over_full`].
//! * For how long: [`KeptFull`]. Past [`KEPT_FULL_MS`] the Full is no longer painted as current,
//!   and the device shows what it shows with no Full.
//! * Where the bar's clock stands meanwhile, and whether it runs: [`WindowClock`].
//!
//! Both are plain values an app holds one of and asks at every paint, so the phone's bridge can
//! call them as the Windows app does.

use super::{LivePeer, PressResult, RemoteView, SteeringSummary, SummaryOverFull};
use crate::nexus::line::Nonce;
use crate::link::message::{Against, SoundSample, SoundStatus};

/// How long a Full stays painted under a summary of the same player. In the C58 films the
/// Full came 0.1 to 0.9 s after the summary; a Full owed for longer than this is taken as not
/// coming, and the rows that look live stop being painted.
pub const KEPT_FULL_MS: u64 = 5_000;

/// How long a seek pressed here is waited on for the player's own place.
const SEEK_ASKED_MS: u64 = 2 * KEPT_FULL_MS;

/// When the Full now painted under a summary began to be: the window's bound.
#[derive(Debug, Clone, Default)]
pub struct KeptFull {
    since: Option<(LivePeer, Against, u64)>,
}

impl KeptFull {
    /// What of `full` stays painted under `summary` now ([`SteeringSummary::over_full`]), within
    /// the bound: a Full kept under summaries for [`KEPT_FULL_MS`] is `Not` from then on, until
    /// another Full is painted.
    pub fn judge(&mut self, summary: Option<&SteeringSummary>, full: Option<&RemoteView>, now_ms: u64) -> SummaryOverFull {
        let (Some(summary), Some(full)) = (summary, full) else {
            self.since = None;
            return SummaryOverFull::Not;
        };
        let over = summary.over_full(full);
        if over == SummaryOverFull::Not {
            self.since = None;
            return over;
        }
        let since = match self.since {
            Some((peer, against, since)) if peer == full.peer && against == full.against => since,
            _ => {
                self.since = Some((full.peer, full.against, now_ms));
                now_ms
            }
        };
        if now_ms.saturating_sub(since) >= KEPT_FULL_MS { SummaryOverFull::Not } else { over }
    }

    /// When the Full now kept stops being painted, for a repaint then. None when none is kept,
    /// or once that time has gone.
    pub fn deadline_ms(&self, now_ms: u64) -> Option<u64> {
        self.since.map(|(_, _, since)| since.saturating_add(KEPT_FULL_MS)).filter(|at| *at > now_ms)
    }
}

/// Where the clock stands, in seconds, and whether it runs on from there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClockShown {
    pub position: f64,
    pub running: bool,
}

#[derive(Debug, Clone, Copy)]
struct SeekAsked {
    to: f64,
    nonce: Nonce,
    at_ms: u64,
    /// The seek was carried out: Some(the player's version painted when its answer came).
    done_over: Option<Option<Against>>,
}

/// The bar's clock in the window. The app tells it what it drew and what was pressed here, and
/// asks it where the clock stands at each paint in the window.
///
/// A seek pressed here stands for that seek only. The place asked for is let go when the
/// player's own place is heard after the press, when the seek is refused or comes to nothing,
/// when anything else is pressed here, when a summary or Full of a version other than the one
/// painted at the seek's own answer is painted, and at the bound; it is never carried into a
/// later window.
#[derive(Debug, Clone, Default)]
pub struct WindowClock {
    drawn: Option<(f64, u64)>,
    asked: Option<SeekAsked>,
}

impl WindowClock {
    /// The clock was drawn at `position` at `now_ms`: at every paint, in the window or not.
    pub fn drew(&mut self, position: f64, now_ms: u64) {
        self.drawn = Some((position, now_ms));
    }

    /// A seek to `to` was pressed here, handed to core as the press `nonce`.
    pub fn seek_asked(&mut self, to: f64, nonce: Nonce, now_ms: u64) {
        self.asked = Some(SeekAsked { to, nonce, at_ms: now_ms, done_over: None });
    }

    /// Anything other than a seek was pressed here on the player: a seek asked before it no
    /// longer says where the clock stands.
    pub fn pressed(&mut self) {
        self.asked = None;
    }

    /// What came of a press, as core gives it ([`PressResult::from_effect`]), with the player's
    /// version painted now (the summary's when one is ahead, else the Full's). The seek asked
    /// here, carried out: it stands until another version is painted; refused, replaced or
    /// lost: it is let go.
    pub fn settled(&mut self, result: &PressResult, painted: Option<Against>) {
        let Some(asked) = self.asked.as_mut() else { return };
        match *result {
            PressResult::CarriedOut { id, .. } if id.nonce == asked.nonce => {
                asked.done_over.get_or_insert(painted);
            }
            PressResult::ReadAnswered { id } | PressResult::NotDelivered { id } | PressResult::Unknown { id }
                if id.nonce == asked.nonce => self.asked = None,
            PressResult::Refused { nonce, .. } | PressResult::Replaced { nonce } | PressResult::RoutedHere { nonce }
                if nonce == asked.nonce => self.asked = None,
            _ => {}
        }
    }

    /// At every paint: the player's version painted (the summary's when one is ahead, else the
    /// Full's) and the sound sample heard for it at `heard_ms`. The player's own place heard
    /// after the seek, or a version after the one its answer came over, lets the seek go.
    pub fn painted(&mut self, against: Against, sound: Option<SoundSample>, heard_ms: u64) {
        let Some(asked) = self.asked else { return };
        let placed = sound.is_some_and(|sample| sample.position_ms.is_some()) && heard_ms > asked.at_ms;
        let moved_on = asked.done_over.is_some_and(|over| over != Some(against));
        if placed || moved_on {
            self.asked = None;
        }
    }

    /// Where the clock stands now in the window, and whether it runs:
    ///
    /// * **The same song** (`SameEntry`): the player's own place when a sound sample for the
    ///   summary's version carries one. Otherwise: while a seek pressed here stands (see the
    ///   type), the place asked for; after a sample with no place (a seek carried out there on its own, or sound not
    ///   yet started), where it was drawn; paused, where it was drawn; playing, on from where
    ///   it was drawn. Never the Full's stored place, which is from before the press.
    /// * **Another song among the rows** (`Moved { row: Some }`): the sample's place when it has
    ///   one, else its start.
    /// * Nothing known of the song (`Moved { row: None }`, `Not`): its start, standing (the app
    ///   shows no clock then).
    ///
    /// Never past `duration`; a song with no length (radio) has no end to stop at.
    pub fn shown(
        &self, over: SummaryOverFull, summary: &SteeringSummary, sound: Option<SoundSample>, heard_ms: u64,
        duration: f64, now_ms: u64,
    ) -> ClockShown {
        let end = if duration > 0.0 { duration } else { f64::INFINITY };
        let stand = |position: f64| ClockShown { position: position.clamp(0.0, end), running: false };
        let sampled = sound.filter(|sample| sample.position_ms.is_some()).map(|sample| ClockShown {
            position: crate::link::sound::position(sample, 0.0, end, heard_ms, now_ms),
            running: sample.status == SoundStatus::Playing,
        });
        let drawn = self.drawn.map_or(0.0, |(position, _)| position);
        match over {
            SummaryOverFull::Not | SummaryOverFull::Moved { row: None } => stand(0.0),
            SummaryOverFull::Moved { row: Some(_) } => sampled.unwrap_or_else(|| stand(0.0)),
            SummaryOverFull::SameEntry => {
                if let Some(sampled) = sampled {
                    return sampled;
                }
                let asked = self.asked.filter(|asked| now_ms.saturating_sub(asked.at_ms) < SEEK_ASKED_MS);
                if let Some(asked) = asked {
                    return stand(asked.to);
                }
                if sound.is_some() || !summary.playing {
                    return stand(drawn);
                }
                let since = self.drawn.map_or(0, |(_, at)| now_ms.saturating_sub(at));
                let position = drawn + since as f64 / 1_000.0;
                ClockShown { position: position.min(end), running: position < end }
            }
        }
    }
}
