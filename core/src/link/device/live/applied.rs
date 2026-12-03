//! Steer capabilities and volume evidence for the life of a peer place.

use super::{AskId, player_order};
use crate::link::message::{APPLIED_STEPS, APPLIED_VOLUME, AppliedState, Against};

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
    pub fn offer_mask(&self, steps: bool) -> u64 {
        if matches!(self.support, Support::Unclassified) {
            APPLIED_VOLUME | if steps { APPLIED_STEPS } else { 0 }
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
        matches!(self.support, Support::Classified(mask) if mask & APPLIED_VOLUME != 0)
    }

    /// An otherwise valid answer classifies the place even after its read slot expires.
    pub fn classify(&mut self, id: AskId, applied: Option<AppliedState>) -> bool {
        let Support::Offered { id: offered, mask } = self.support else { return false };
        if id != offered {
            return false;
        }
        let accepted = match applied {
            Some(AppliedState::Confirmed { mask: answer, .. }) => answer & mask,
            _ => 0,
        };
        self.support = Support::Classified(accepted);
        accepted & APPLIED_VOLUME != 0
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
