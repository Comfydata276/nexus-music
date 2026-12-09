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

/// One try: the watcher is on, with whether Windows' caption is still on the window once the
/// frame was worked out again; or why it isn't on.
pub type Tried = Result<bool, Refusal>;

/// A takeover not done by then is said, once: where C57-2's retry stopped trying.
pub const SAY_NOT_YET_MS: u64 = 10_000;

/// The takeover at this start.
#[derive(Debug, Default)]
pub struct Takeover {
    tries: u32,
    first_ms: Option<u64>,
    taken: bool,
    said_not_yet: bool,
}

impl Takeover {
    /// Whether to try again: until the watcher is on, for as long as the window is open.
    pub fn wanted(&self) -> bool {
        !self.taken
    }

    /// Counts a try made at `at_ms` (milliseconds on any steady clock). `own`: the setting asks
    /// for the app's title bar (nothing is said when it doesn't); `in_front`: the window had
    /// the foreground. The line to write, if any: once when taken over, once if not by
    /// [`SAY_NOT_YET_MS`] after the first try.
    pub fn tried(&mut self, at_ms: u64, own: bool, tried: Tried, in_front: bool) -> Option<String> {
        if self.taken {
            return None;
        }
        let ms = at_ms.saturating_sub(*self.first_ms.get_or_insert(at_ms));
        self.tries += 1;
        let tries = if self.tries == 1 { "1 try".to_string() } else { format!("{} tries", self.tries) };
        match tried {
            Ok(caption) => {
                self.taken = true;
                own.then(|| {
                    format!(
                        "taken over at this start after {tries}, {ms} ms after the first; the window {} in front; frame {}",
                        if in_front { "was" } else { "was not" },
                        if caption { "still Windows' own" } else { "the app's own" }
                    )
                })
            }
            Err(why) if own && !self.said_not_yet && ms >= SAY_NOT_YET_MS => {
                self.said_not_yet = true;
                let why = match why {
                    Refusal::NoWindow => "there was no window yet",
                    Refusal::Refused => "Windows refused the watcher",
                };
                Some(format!("not taken over yet after {tries}, {ms} ms: {why}; still tried while the window is open"))
            }
            Err(_) => None,
        }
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
        let said = takeover.tried(1_120, true, Ok(false), true).unwrap();
        assert_eq!(said, "taken over at this start after 3 tries, 120 ms after the first; the window was in front; frame the app's own");
        assert!(!takeover.wanted());
        assert_eq!(takeover.tried(1_180, true, Ok(false), true), None, "said once");
        // Taken at the first try, not in front (an update's relaunch), and the caption still there.
        let mut first = Takeover::default();
        assert_eq!(
            first.tried(5, true, Ok(true), false).unwrap(),
            "taken over at this start after 1 try, 0 ms after the first; the window was not in front; frame still Windows' own"
        );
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
        assert!(takeover.tried(31_000, true, Ok(false), false).unwrap().starts_with("taken over at this start after 122 tries, 31000 ms"));
        let mut refused = Takeover::default();
        refused.tried(0, true, Err(Refusal::Refused), false);
        assert!(refused.tried(10_000, true, Err(Refusal::Refused), false).unwrap().contains("Windows refused the watcher"));
    }

    /// Windows' own title bar by the setting: tried and taken as before, nothing said.
    #[test]
    fn nothing_is_said_when_the_setting_asks_for_windows_title_bar() {
        let mut takeover = Takeover::default();
        assert_eq!(takeover.tried(0, false, Err(Refusal::NoWindow), false), None);
        assert_eq!(takeover.tried(20_000, false, Err(Refusal::NoWindow), false), None);
        assert_eq!(takeover.tried(20_060, false, Ok(true), true), None);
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
