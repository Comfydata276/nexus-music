//! Steer-only capability and volume evidence for one pair of authorized live places.

use super::{AskId, player_order};
use crate::link::message::{APPLIED_STEPS, APPLIED_VOLUME, AppliedState, Against};

#[derive(Debug, Default, Clone, Copy)]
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
    steps: Support,
    pub serving: bool,
    pub serving_steps: Option<u64>,
    pub edit: Option<u64>,
    latest: Option<(u64, Against)>,
    pub level: Option<f64>,
    pub can_set: bool,
}

impl AppliedVolume {
    pub fn offer_mask(&self, steps: bool) -> u64 {
        if matches!(self.support, Support::Unclassified) {
            APPLIED_VOLUME
        } else if steps && self.confirmed() && matches!(self.steps, Support::Unclassified) {
            APPLIED_VOLUME | APPLIED_STEPS
        } else {
            0
        }
    }

    pub fn offered(&mut self, id: AskId, mask: u64) {
        let support = if mask & APPLIED_STEPS == 0 { &mut self.support } else { &mut self.steps };
        *support = Support::Offered { id, mask };
    }

    pub fn steps_confirmed(&self) -> bool {
        matches!(self.steps, Support::Confirmed)
    }

    pub fn covers_edit_at(&self, against: Against) -> bool {
        self.latest.is_some_and(|(_, latest)| player_order(against) >= player_order(latest))
    }

    pub fn confirmed(&self) -> bool {
        matches!(self.support, Support::Confirmed)
    }

    /// Keep the one-probe limit for a place that has never confirmed support.
    pub fn revoke(&mut self) -> bool {
        let served = self.serving;
        let retire = |support| match support {
            Support::Offered { .. } | Support::Legacy => Support::Legacy,
            Support::Unclassified | Support::Confirmed => Support::Unclassified,
        };
        let steps = if matches!(self.steps, Support::Legacy) { Support::Legacy } else { Support::Unclassified };
        *self = Self { support: retire(self.support), steps, ..Self::default() };
        served
    }

    /// The offer outlives the read slot. Its reply can establish support but
    /// still be too old to establish any player state.
    pub fn classify(&mut self, id: AskId, applied: Option<AppliedState>) -> bool {
        for (capability, support) in [(APPLIED_VOLUME, &mut self.support), (APPLIED_STEPS, &mut self.steps)] {
            let Support::Offered { id: offered_id, mask: offered } = *support else { continue };
            if id != offered_id { continue; }
            let (confirmed, measured) = match applied {
                Some(AppliedState::Confirmed { mask, edit, .. }) => {
                    let mask = accepted_mask(mask, offered, APPLIED_VOLUME | APPLIED_STEPS);
                    let measured = mask & APPLIED_VOLUME != 0;
                    (measured && mask & capability != 0 && (capability == APPLIED_VOLUME || edit.is_some()), measured)
                }
                _ => (false, false),
            };
            *support = if confirmed { Support::Confirmed } else { Support::Legacy };
            return measured;
        }
        false
    }

    pub fn heard(&mut self, sample: u64, against: Against, level: f64, can_set: bool, edit: Option<u64>) -> bool {
        if self.latest.is_some_and(|(last, prior)| sample <= last || player_order(against) < player_order(prior)) {
            return false;
        }
        self.latest = Some((sample, against));
        self.level = Some(level);
        self.can_set = can_set;
        if self.steps_confirmed() && let Some(edit) = edit.filter(|edit| self.edit.is_none_or(|old| *edit >= old)) {
            self.edit = Some(edit);
        }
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
