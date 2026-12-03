//! Steer-only applied volume negotiation and ordered observations for one live place.

use super::state_order;
use crate::link::message::Against;

pub(super) const LEASE_MS: u64 = 10_000;

#[derive(Debug, Default)]
enum Support {
    #[default]
    Unclassified,
    Legacy,
    Confirmed { until_ms: u64 },
}

#[derive(Debug, Default)]
pub(super) struct AppliedVolume {
    support: Support,
    pub serving_until_ms: u64,
    // Keep the sequence fence until this place goes away, even on fallback.
    latest: Option<(u64, Against)>,
    pub level: Option<f64>,
}

impl AppliedVolume {
    pub fn offer(&self) -> bool {
        !matches!(self.support, Support::Legacy)
    }

    pub fn confirmed(&self, now_ms: u64) -> bool {
        matches!(self.support, Support::Confirmed { until_ms } if now_ms < until_ms)
    }

    pub fn confirm(&mut self, sent_ms: u64) {
        // The serving end grants the lease after we send the look. Using the
        // earlier time prevents us from counting a delayed reply as renewal.
        self.support = Support::Confirmed { until_ms: sent_ms.saturating_add(LEASE_MS) };
    }

    pub fn legacy(&mut self) {
        self.support = Support::Legacy;
    }

    pub fn heard(&mut self, sample: u64, against: Against, level: f64) -> bool {
        if self.latest.is_some_and(|(last, prior)| sample <= last || state_order(against) < state_order(prior)) {
            return false;
        }
        self.latest = Some((sample, against));
        self.level = Some(level);
        true
    }
}
