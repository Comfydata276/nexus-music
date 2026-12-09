//! The app's own title bar on Windows (C68): whether to try taking it over again, whether
//! Windows' caption is on the window, and the fixed words of the PC's log line about it. The
//! app measures the window and tries; this decides and words. Nothing private is in the words.

/// Why a try at taking the title bar over didn't put the watcher on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// No window yet to watch (it is made as the event loop starts).
    NoWindow,
    /// Windows refused the watcher.
    Refused,
}

/// One try: the watcher is on, with what a measurement of the window then said (Windows'
/// caption still on it, or `None` when there was nothing to measure: minimised or hidden); or
/// why it isn't on.
pub type Tried = Result<Option<bool>, Refusal>;

/// A takeover not done by then is said, once: where C57-2's retry stopped trying.
pub const SAY_NOT_YET_MS: u64 = 10_000;

/// While the watcher is on and Windows' caption is still measured on the window, the frame is
/// worked out again (one SetWindowPos) at most this often (C68 F2).
pub const REFRAME_EVERY_MS: u64 = 1_000;

/// After this many of them leave Windows' caption on the window, the tries stop working the
/// frame out (they still measure); only the moments may then (C68 S3).
pub const REFRAMES_AT_MOST: u32 = 20;

/// The takeover at this start.
#[derive(Debug, Default)]
pub struct Takeover {
    tries: u32,
    first_ms: Option<u64>,
    reframed_ms: Option<u64>,
    reframes_left_on: u32,
    taken: bool,
    said_not_yet: bool,
}

impl Takeover {
    /// Whether to try again: until a measurement shows Windows' caption gone (or, with
    /// Windows' own title bar asked for, the watcher is on), for as long as the window is open.
    pub fn wanted(&self) -> bool {
        !self.taken
    }

    /// Whether a moment's check may work the frame out again: once taken over, always; while
    /// not, not within [`REFRAME_EVERY_MS`] of the last time, whoever did it (C68 S1).
    pub fn reframe_due(&self, at_ms: u64) -> bool {
        self.taken || self.reframed_ms.is_none_or(|last| at_ms.saturating_sub(last) >= REFRAME_EVERY_MS)
    }

    /// Whether a try may: as a moment, and not once [`REFRAMES_AT_MOST`] left the caption on.
    pub fn try_may_reframe(&self, at_ms: u64) -> bool {
        self.reframe_due(at_ms) && self.reframes_left_on < REFRAMES_AT_MOST
    }

    /// Notes a SetWindowPos really made at `at_ms` while not taken over, and whether the
    /// caption was measured gone after. The line when the tries stop working the frame out.
    pub fn reframed(&mut self, at_ms: u64, gone: bool) -> Option<String> {
        if self.taken {
            return None;
        }
        self.reframed_ms = Some(at_ms);
        self.reframes_left_on += u32::from(!gone);
        let ms = at_ms.saturating_sub(self.first_ms.unwrap_or(at_ms));
        (!gone && self.reframes_left_on == REFRAMES_AT_MOST).then(|| format!(
            "stopped working the frame out at each try after {REFRAMES_AT_MOST} times left Windows' caption on, {ms} ms after the first; still measured, and worked out again only when the window is shown, activated or restored"
        ))
    }

    /// Counts a try made at `at_ms` (milliseconds on any steady clock). `own`: the setting asks
    /// for the app's title bar (nothing is said when it doesn't); `in_front`: the window had
    /// the foreground. Taken only when a measurement shows Windows' caption gone. The line to
    /// write, if any: once when taken over, once if not by [`SAY_NOT_YET_MS`] after the first try.
    pub fn tried(&mut self, at_ms: u64, own: bool, tried: Tried, in_front: bool) -> Option<String> {
        if self.taken {
            return None;
        }
        let ms = at_ms.saturating_sub(*self.first_ms.get_or_insert(at_ms));
        self.tries += 1;
        let tries = if self.tries == 1 { "1 try".to_string() } else { format!("{} tries", self.tries) };
        if matches!(tried, Ok(Some(false))) || (tried.is_ok() && !own) {
            self.taken = true;
            let front = if in_front { "was" } else { "was not" };
            return own.then(|| format!("taken over at this start after {tries}, {ms} ms after the first; the window {front} in front; frame the app's own"));
        }
        if !own || self.said_not_yet || ms < SAY_NOT_YET_MS {
            return None;
        }
        self.said_not_yet = true;
        let why = match tried {
            Err(Refusal::NoWindow) => "there was no window yet",
            Err(Refusal::Refused) => "Windows refused the watcher",
            Ok(None) => "nothing to measure (minimised or hidden)",
            Ok(_) => "Windows' caption still on the window",
        };
        Some(format!("not taken over yet after {tries}, {ms} ms: {why}; still tried while the window is open"))
    }
}

/// Whether Windows' caption is on the window, from how far the client area's top is below the
/// window's top and the resize border's thickness (both in screen pixels). The app's own frame
/// leaves nothing there (the border, maximised); Windows' caption is at least 18 px more.
pub fn caption_shown(top_inset: i32, border: i32) -> bool {
    top_inset > border + 4
}

/// A moment the window's frame can be worked out anew, when it is checked again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moment {
    Shown,
    Activated,
    /// Restored, maximised or resized.
    Restored,
}

/// Lines about Windows' caption found back on the window: each moment and outcome is said once
/// a start.
#[derive(Debug, Default)]
pub struct CameBack {
    said: u8,
}

impl CameBack {
    /// Whether working the frame out again at `moment` didn't help once already: not tried again.
    pub fn gave_up(&self, moment: Moment) -> bool {
        self.said & (1u8 << (moment as u8 * 2 + 1)) != 0
    }

    /// The line for Windows' caption found at `moment`, the frame then worked out again, and
    /// `still` whether the caption is there after; `None` if this one was said already.
    pub fn line(&mut self, moment: Moment, still: bool) -> Option<String> {
        let bit = 1u8 << (moment as u8 * 2 + u8::from(still));
        if self.said & bit != 0 {
            return None;
        }
        self.said |= bit;
        let moment = match moment {
            Moment::Shown => "shown",
            Moment::Activated => "activated",
            Moment::Restored => "restored or resized",
        };
        let now = if still { "still Windows' own" } else { "the app's own again" };
        Some(format!("was Windows' own when the window was {moment}; worked out again: {now}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// R1, R2: tried until taken, at any time; said once when taken, with the tries and time.
    #[test]
    fn tried_until_taken_and_said_once() {
        let mut takeover = Takeover::default();
        assert!(takeover.wanted());
        assert_eq!(takeover.tried(1_000, true, Err(Refusal::NoWindow), false), None);
        assert_eq!(takeover.tried(1_060, true, Err(Refusal::NoWindow), false), None);
        let said = takeover.tried(1_120, true, Ok(Some(false)), true).unwrap();
        assert_eq!(said, "taken over at this start after 3 tries, 120 ms after the first; the window was in front; frame the app's own");
        assert!(!takeover.wanted());
        assert_eq!(takeover.tried(1_180, true, Ok(Some(false)), true), None, "said once");
    }

    /// C68 F2: the watcher on is not "taken": Windows' caption still measured, or nothing to
    /// measure (minimised, hidden to the tray), keeps it tried and says nothing of success;
    /// the line comes when a measurement finally shows the caption gone.
    #[test]
    fn taken_only_when_a_measurement_shows_the_caption_gone() {
        let mut takeover = Takeover::default();
        assert_eq!(takeover.tried(0, true, Ok(Some(true)), false), None);
        assert!(takeover.wanted(), "caption still there: still tried");
        assert_eq!(takeover.tried(500, true, Ok(None), false), None);
        assert!(takeover.wanted(), "nothing to measure: still tried");
        let said: Vec<_> = (1..=40).filter_map(|n| takeover.tried(500 + n * 250, true, Ok(None), false)).collect();
        assert_eq!(said, ["not taken over yet after 40 tries, 10000 ms: nothing to measure (minimised or hidden); still tried while the window is open"]);
        let late = takeover.tried(60_000, true, Ok(Some(false)), true).unwrap();
        assert!(late.starts_with("taken over at this start after 43 tries, 60000 ms") && late.ends_with("frame the app's own"), "{late}");
        let mut still = Takeover::default();
        still.tried(0, true, Ok(Some(true)), false);
        assert!(still.tried(10_000, true, Ok(Some(true)), false).unwrap().contains(": Windows' caption still on the window;"));
    }

    /// C68 F2, S1: while not taken over, the frame is worked out again at most once a second,
    /// by the tries and the moments' checks together; once taken over the moments are free.
    #[test]
    fn the_frame_is_worked_out_again_at_most_once_a_second() {
        let mut takeover = Takeover::default();
        assert!(takeover.reframe_due(0) && takeover.try_may_reframe(0));
        takeover.reframed(0, false);
        assert!(!takeover.reframe_due(60) && !takeover.reframe_due(999), "a moment's check too");
        assert!(!takeover.try_may_reframe(999));
        assert!(takeover.reframe_due(1_000) && takeover.try_may_reframe(1_000));
        takeover.reframed(1_250, false);
        assert!(!takeover.reframe_due(2_000) && takeover.reframe_due(2_250));
        takeover.tried(1_300, true, Ok(Some(false)), true);
        assert!(takeover.reframe_due(1_301), "taken over: the moments' own rule only");
        assert_eq!(takeover.reframed(1_302, false), None);
    }

    /// C68 S3: after 20 workings out that left the caption on, the tries stop working the frame
    /// out (said once, with the count and time); they still measure, and the moments still may,
    /// once a second.
    #[test]
    fn the_tries_stop_working_the_frame_out_after_twenty_that_did_not_help() {
        let mut takeover = Takeover::default();
        takeover.tried(0, true, Ok(Some(true)), false);
        let said: Vec<_> = (0..25).filter_map(|n| takeover.reframed(1_000 + n * 1_000, false)).collect();
        assert_eq!(said, ["stopped working the frame out at each try after 20 times left Windows' caption on, 20000 ms after the first; still measured, and worked out again only when the window is shown, activated or restored"]);
        assert!(!takeover.try_may_reframe(60_000) && !takeover.try_may_reframe(600_000), "never again by the tries");
        assert!(takeover.reframe_due(60_000), "the moments may");
        assert!(takeover.tried(61_000, true, Ok(Some(false)), true).unwrap().starts_with("taken over at this start after 2 tries"), "still measured");
        let mut helped = Takeover::default();
        for n in 0..30 {
            helped.reframed(n * 1_000, true);
        }
        assert!(helped.try_may_reframe(30_000), "only those that left it on count");
    }

    /// R1: past C57-2's 10 s it is still wanted; "not yet" is said once, then the late takeover.
    #[test]
    fn not_taken_by_ten_seconds_is_said_once_and_still_tried() {
        let mut takeover = Takeover::default();
        let mut said = Vec::new();
        for at in (0..=30_000).step_by(250) {
            said.extend(takeover.tried(at, true, Err(Refusal::NoWindow), false));
            assert!(takeover.wanted(), "still tried at {at} ms");
        }
        assert_eq!(said, ["not taken over yet after 41 tries, 10000 ms: there was no window yet; still tried while the window is open"]);
        assert!(takeover.tried(31_000, true, Ok(Some(false)), false).unwrap().starts_with("taken over at this start after 122 tries, 31000 ms"));
        let mut refused = Takeover::default();
        refused.tried(0, true, Err(Refusal::Refused), false);
        assert!(refused.tried(10_000, true, Err(Refusal::Refused), false).unwrap().contains("Windows refused the watcher"));
    }

    /// Windows' own title bar by the setting: taken once the watcher is on, whatever is
    /// measured (the frame isn't touched), and nothing said.
    #[test]
    fn nothing_is_said_when_the_setting_asks_for_windows_title_bar() {
        let mut takeover = Takeover::default();
        assert_eq!(takeover.tried(0, false, Err(Refusal::NoWindow), false), None);
        assert_eq!(takeover.tried(20_000, false, Err(Refusal::NoWindow), false), None);
        assert_eq!(takeover.tried(20_060, false, Ok(None), true), None);
        assert!(!takeover.wanted());
    }

    #[test]
    fn the_caption_is_told_from_the_client_areas_top() {
        // 100%: the app's own frame (0, or the border maximised) against Windows' (31, 39).
        assert!(!caption_shown(0, 8) && !caption_shown(8, 8));
        assert!(caption_shown(31, 8) && caption_shown(39, 8));
        // 200%.
        assert!(!caption_shown(16, 16) && caption_shown(62, 16));
    }

    /// R1, R2: found back, said once for each moment and outcome.
    #[test]
    fn a_caption_found_back_is_said_once_for_each_moment_and_outcome() {
        let mut came = CameBack::default();
        assert_eq!(came.line(Moment::Activated, false).unwrap(), "was Windows' own when the window was activated; worked out again: the app's own again");
        assert_eq!(came.line(Moment::Activated, false), None);
        assert!(!came.gave_up(Moment::Activated), "it helped: checked again at the next activation");
        assert!(came.line(Moment::Activated, true).unwrap().ends_with("still Windows' own"));
        assert!(came.gave_up(Moment::Activated) && !came.gave_up(Moment::Shown), "it didn't help: not tried again at that moment");
        assert!(came.line(Moment::Shown, false).unwrap().contains("when the window was shown"));
        assert!(came.line(Moment::Restored, true).unwrap().contains("when the window was restored or resized"));
        assert_eq!(came.line(Moment::Restored, true), None);
    }
}
