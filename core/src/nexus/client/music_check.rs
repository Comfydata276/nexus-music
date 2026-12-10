//! P89: bounded re-check schedule for a refused music login.
use super::*;
pub const MUSIC_CHECK_FLOOR_MS: u64 = 30_000;
const STEPS_MS: [u64; 4] = [30_000, 60_000, 120_000, 300_000];
/// Result of one [`Do::CheckMusic`] probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MusicCheckOutcome { Accepted, Refused, NoAnswer }
/// Pure schedule step: wait after `refusals` failed checks (0 = after refusal settled).
pub fn music_check_delay_ms(refusals: u8) -> u64 { STEPS_MS[(refusals as usize).min(STEPS_MS.len() - 1)] }

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct MusicCheck {
    count: Option<u64>, refusals: u8, in_flight: bool, was_active: bool, anchor_ms: u64, due_ms: Option<u64>,
}

impl MusicCheck {
    fn step(&mut self, refused: Option<u64>, asking: bool, active: bool, now_ms: u64) -> bool {
        if refused.is_none() || self.count.is_some_and(|c| Some(c) != refused) { *self = Self::default(); return false; }
        if self.count.is_none() {
            if asking { return false; }
            *self = Self { count: refused, anchor_ms: now_ms, was_active: active, due_ms: active.then_some(now_ms.saturating_add(STEPS_MS[0])), ..Self::default() };
            return false;
        }
        if self.in_flight || !active || asking { self.was_active = self.in_flight && active; self.due_ms = None; return false; }
        if !self.was_active || self.due_ms.is_none() {
            self.was_active = true;
            self.due_ms = Some(now_ms.max(self.anchor_ms.saturating_add(MUSIC_CHECK_FLOOR_MS)));
        }
        if self.due_ms.is_some_and(|due| now_ms >= due) { self.in_flight = true; self.due_ms = None; return true; }
        false
    }
}

impl Client {
    pub(super) fn music_check_due(&self) -> Option<u64> { self.live.as_ref()?.music_check.due_ms }

    pub(super) fn keep_music_check(&mut self, now_ms: u64, out: &mut Vec<Do>) {
        let net_up = !self.line_network_down;
        let Some(live) = self.live.as_mut() else { return };
        let active = !live.offline && net_up && live.diagnostics.in_use;
        let refused = live.renewal.refused.filter(|c| live.held_count() == Some(*c));
        let asking = live.waiting(|what| matches!(what, Purpose::Music { .. }));
        if live.music_check.step(refused, asking, active, now_ms) && let Some(count) = refused {
            out.push(Do::CheckMusic { count, generation: live.account_generation });
        }
    }

    pub(super) fn music_checked(&mut self, count: u64, generation: u64, outcome: MusicCheckOutcome, out: &mut Vec<Do>) {
        let (now_ms, net_up) = (self.line_clock(), !self.line_network_down);
        let Some(live) = self.live.as_mut() else { return };
        if generation != live.account_generation || live.held_count() != Some(count)
            || live.renewal.refused != Some(count) || !live.music_check.in_flight || live.music_check.count != Some(count) { return; }
        if outcome == MusicCheckOutcome::Accepted {
            live.renewal.refused = None;
            live.renewal.refreshed = None;
            live.music_state = None;
            live.music_check = MusicCheck::default();
            if let Some(login) = live.saved.as_ref().and_then(|s| s.music.as_ref()) {
                out.push(Do::Hand(Hand::Login { login: copy(login), generation }));
            }
            return;
        }
        let active = !live.offline && net_up && live.diagnostics.in_use;
        let mc = &mut live.music_check;
        mc.in_flight = false;
        mc.anchor_ms = now_ms;
        mc.was_active = active;
        let wait = if outcome == MusicCheckOutcome::Refused { mc.refusals = mc.refusals.saturating_add(1); music_check_delay_ms(mc.refusals) } else { MUSIC_CHECK_FLOOR_MS };
        mc.due_ms = active.then_some(now_ms.saturating_add(wait));
    }
}
