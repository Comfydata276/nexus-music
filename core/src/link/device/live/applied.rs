//! Steer capabilities and volume evidence for the life of a peer place.

use super::{AskId, player_order};
use crate::link::message::{APPLIED_STEPS, APPLIED_VOLUME, Against};

#[derive(Debug, Default)]
enum Support {
    #[default]
    Unclassified,
    Offered { id: AskId, mask: u64 },
    Classified(u64),
}

#[derive(Debug, Default)]
pub(super) struct AppliedVolume {
    support: Support,
    pub serving: u64,
    latest: Option<(u64, Against)>,
    pub level: Option<f64>,
    pub can_set: bool,
}

impl AppliedVolume {
    pub fn offer_mask(&self, enabled: u64) -> u64 {
        if matches!(self.support, Support::Unclassified) {
            enabled
        } else {
            0
        }
    }

    pub fn offered(&mut self, id: AskId, mask: u64) {
        self.support = Support::Offered { id, mask };
    }

    pub fn steps_confirmed(&self) -> bool {
        matches!(self.support, Support::Classified(mask) if mask & APPLIED_STEPS != 0)
    }

    pub fn confirmed(&self) -> bool {
        self.confirmed_bit(APPLIED_VOLUME)
    }

    pub fn confirmed_bit(&self, bit: u64) -> bool {
        matches!(self.support, Support::Classified(mask) if mask & bit != 0)
    }

    /// An otherwise valid answer classifies the place even after its read slot expires.
    pub fn classify(&mut self, id: AskId, answer: u64) -> bool {
        let Support::Offered { id: offered, mask } = self.support else { return false };
        if id != offered {
            return false;
        }
        let accepted = answer & mask;
        self.support = Support::Classified(accepted);
        accepted & APPLIED_VOLUME != 0
    }

    pub fn knows_level_at(&self, against: Against) -> bool {
        self.level.is_some() && self.latest.is_some_and(|(_, measured)| player_order(measured) >= player_order(against))
    }

    pub fn saw_full(&mut self, against: Against) {
        if self.latest.is_some_and(|(_, measured)| player_order(measured) < player_order(against)) {
            self.level = None;
        }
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
