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

    /// Keep the one-probe limit for a place that has never confirmed support.
    pub fn revoke(&mut self) -> bool {
        let served = self.serving;
        let support = match self.support {
            Support::Offered { .. } | Support::Legacy => Support::Legacy,
            Support::Unclassified | Support::Confirmed => Support::Unclassified,
        };
        *self = Self { support, ..Self::default() };
        served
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
