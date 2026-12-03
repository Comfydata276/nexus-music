//! S32 timing checks for a recovered claim on the first reopened line.

use super::{OWED_HOLD_MS, REPORT_WATCHDOG_MS, REPORT_WRITE_MS};
use crate::nexus::line::REOPEN_FIRST_MS;

pub(crate) const PLAYER_STOP_MS: u64 = 1_000;
pub(crate) const REVIEW_GRANT_MS: u64 = 1_800;
pub(crate) const OLD_OVERLAP_MS: u64 = REPORT_WATCHDOG_MS + REOPEN_FIRST_MS + OWED_HOLD_MS + PLAYER_STOP_MS;
pub(crate) const FIRST_REOPEN_OVERLAP_MS: u64 = 2 * REPORT_WATCHDOG_MS + REOPEN_FIRST_MS + PLAYER_STOP_MS;
/// Two uncovered fresh lines that fail just before their watchdog, with a fresh
/// retry series and immediate first words. The second transport retry takes 2 s.
pub(crate) const TWO_RETIRED_OVERLAP_MS: u64 = 3 * REPORT_WATCHDOG_MS + 4 * REOPEN_FIRST_MS + PLAYER_STOP_MS;

/// Times relative to the reopened line's first rival word. Exercise every millisecond of
/// each write window with the covering word delivered immediately or at the last live turn.
pub(crate) fn successful_writes() -> impl Iterator<Item = (u64, u64, u64)> {
    [REVIEW_GRANT_MS, REPORT_WATCHDOG_MS - REPORT_WRITE_MS].into_iter().flat_map(|grant| {
        let write_by = (grant + REPORT_WRITE_MS).min(REPORT_WATCHDOG_MS);
        (grant..write_by).flat_map(move |written| {
            [written, REPORT_WATCHDOG_MS - 1].into_iter().map(move |seen| (grant, written, seen))
        })
    })
}
