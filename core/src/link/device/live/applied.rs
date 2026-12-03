//! Steer-only capability and volume evidence for one pair of authorized live places.

use super::{AskId, player_order};
use crate::link::message::{AppliedState, Against};

#[derive(Debug, Default)]
enum Support {
    #[default]
    Unclassified,
    Offered { id: AskId, mask: u64 },
    Legacy,
    Confirmed,
}

#[derive(Debug, Default)]
pub(super) struct AppliedVolume {
    support: Support,
    pub serving: bool,
    latest: Option<(u64, Against)>,
    pub level: Option<f64>,
    pub can_set: bool,
}

impl AppliedVolume {
    pub fn can_offer(&self) -> bool {
        matches!(self.support, Support::Unclassified)
    }

    pub fn offered(&mut self, id: AskId, mask: u64) {
        self.support = Support::Offered { id, mask };
    }

    pub fn confirmed(&self) -> bool {
        matches!(self.support, Support::Confirmed)
    }

    /// The offer outlives the read slot. Its reply can establish support but
    /// still be too old to establish any player state.
    pub fn classify(&mut self, id: AskId, applied: Option<AppliedState>, known: u64) -> bool {
        let Support::Offered { id: offered_id, mask: offered } = self.support else { return false };
        if id != offered_id {
            return false;
        }
        let confirmed = match applied {
            Some(AppliedState::Confirmed { mask, .. }) => accepted_mask(mask, offered, known) != 0,
            _ => false,
        };
        self.support = if confirmed { Support::Confirmed } else { Support::Legacy };
        confirmed
    }

    pub fn heard(&mut self, sample: u64, against: Against, level: f64, can_set: bool) -> bool {
        if self.latest.is_some_and(|(last, prior)| sample <= last || player_order(against) < player_order(prior)) {
            return false;
        }
        self.latest = Some((sample, against));
        self.level = Some(level);
        self.can_set = can_set;
        true
    }

    pub fn is_newer_than(&self, sample: u64, against: Option<Against>) -> bool {
        self.latest.is_some_and(|(latest, version)| latest > sample
            && against.is_some_and(|answered| player_order(version) >= player_order(answered)))
    }
}

fn accepted_mask(mask: u64, offered: u64, known: u64) -> u64 {
    let understood = mask & known;
    if understood & !offered == 0 { understood } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c44_r2_accepts_offered_subset_and_ignores_unknown_bits() {
        assert_eq!(accepted_mask(0b1010, 0b0011, 0b0111), 0b0010);
        assert_eq!(accepted_mask(0b1101, 0b0011, 0b0111), 0);
        assert_eq!(accepted_mask(0b1000, 0b0011, 0b0111), 0);
    }
}

/// A legacy absolute success is provisional until a real Full replaces it.
/// A negotiated success without a trustworthy sample waits for a newer Full.
#[derive(Debug, Default)]
pub(super) struct VolumeRun {
    pub full: Option<(Against, f64)>,
    pub requested: Option<f64>,
    pub wait_for_read_after: Option<(u64, f64)>,
}

impl VolumeRun {
    pub fn reset(&mut self) {
        self.requested = None;
        self.wait_for_read_after = None;
    }

    pub fn base(&self, applied: &AppliedVolume) -> Option<f64> {
        if self.wait_for_read_after.is_some() {
            return None;
        }
        if applied.confirmed() {
            applied.level
        } else {
            self.requested.or_else(|| self.full.map(|(_, level)| level))
        }
    }
}
