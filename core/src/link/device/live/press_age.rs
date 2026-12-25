//! How long a press may take to arrive (one-host mode). A press waits in the line of a device
//! that sleeps, and used to be carried out whenever that device woke: a laptop opened later
//! started to play by itself, 23 seconds after the tap in the walk of 26 December.
//!
//! So a press says until when it is good, as the clock of the device it is for shows it, and
//! that device reads its own clock once, as it reads the press. That is as long as its sender
//! waits for the answer, whatever kind of press it is: nothing the sender still waits for is
//! refused, and nothing it has given up on is carried out. What a song list then takes to look
//! up has a limit of its own (`OPEN_MS`). Each device's clock counts on while it sleeps, and
//! none can be set by hand; they are not compared with the time of day.
//!
//! A mistake here refuses good presses, which is worse than the fault. So wherever something
//! is not known, the press is given the longer time.
use super::*;

/// The longest anything waits in a line: the server ends one that has been silent this long.
const LINE_MS: u64 = line::SILENCE_MS;

/// How far another device's clock is ahead of this one's, as what it says on this line shows
/// it. An answer was written after the ask was sent and before the answer was read, so each
/// gives a least and a most; the truth is between them, and a slow answer only tells less.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ClockAhead {
    /// The largest of every answer's least: an answer that waited in the line (written before
    /// a sleep, read after it) says a smaller one, and changes nothing.
    least: i128,
    /// The smallest of every answer's most, never below `least`: two clocks do not run at
    /// quite the same rate, and where the two then cross, what was heard newer counts.
    most: i128,
}

impl ClockAhead {
    /// With an answer to something sent at `sent_ms` and read at `read_ms`, both here, in
    /// which the other device's clock showed `theirs`.
    pub(super) fn heard(known: Option<Self>, theirs: u64, sent_ms: u64, read_ms: u64) -> Self {
        let ahead_of = |ms: u64| i128::from(theirs) - i128::from(ms);
        let (least, most) = (ahead_of(read_ms), ahead_of(sent_ms.min(read_ms)));
        if age_broken(AgeBroken::NewestAnswer) {
            return Self { least, most: least };
        }
        let Some(known) = known else {
            return Self { least, most: if age_broken(AgeBroken::LeastAlone) { least } else { most } };
        };
        let least = least.max(known.least);
        if age_broken(AgeBroken::LeastAlone) {
            return Self { least, most: least };
        }
        Self { least, most: most.min(known.most).max(least) }
    }

    /// With news it sent unasked, read here at `read_ms`. When it was written nobody can say,
    /// only that it did not wait longer than a line lasts. A Pause can be pressed on news
    /// alone, before the first answer; the first answer then says it better.
    pub(super) fn news(known: Option<Self>, theirs: u64, read_ms: u64) -> Self {
        Self::heard(known, theirs, read_ms.saturating_sub(LINE_MS), read_ms)
    }

    /// When the other device's clock shows that it is `at_ms` here, the moment this one gives
    /// a press up. Never too soon: the most that clock can be ahead is allowed for.
    pub(super) fn good_until(self, at_ms: u64) -> u64 {
        let until = i128::from(at_ms) + self.most;
        u64::try_from(until.max(0)).unwrap_or(u64::MAX)
    }
}

/// What a press that says it is good `until` is refused for, read here at `now_ms`; nothing,
/// if it is in time. 1.x has no older devices: a press that does not say is not one of ours.
pub(super) fn arrived(until: Option<u64>, now_ms: u64) -> Result<(), Why> {
    match until {
        None => Err(Why::Invalid),
        Some(until) if now_ms > until && !age_broken(AgeBroken::NotJudged) => Err(Why::Late),
        Some(_) => Ok(()),
    }
}

/// The rule broken on purpose, for the harness's evidence that it notices (tests only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) enum AgeBroken {
    No,
    /// A press is carried out however old it is: before this rule.
    NotJudged,
    /// The newest answer is believed, though it may have waited in the line.
    NewestAnswer,
    /// The largest least alone, without what the answer's own way may have taken.
    LeastAlone,
}

#[cfg(test)]
thread_local! {
    pub(super) static AGE_BROKEN: std::cell::Cell<AgeBroken> = const { std::cell::Cell::new(AgeBroken::No) };
}

fn age_broken(kind: AgeBroken) -> bool {
    #[cfg(test)]
    return AGE_BROKEN.with(std::cell::Cell::get) == kind;
    #[cfg(not(test))]
    {
        let _ = kind;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The other clock is 1,000,000 ahead in each of these.
    const AHEAD: u64 = 1_000_000;

    fn heard(known: Option<ClockAhead>, sent: u64, written: u64, read: u64) -> ClockAhead {
        ClockAhead::heard(known, AHEAD + written, sent, read)
    }

    /// Whatever the answers' ways took, a press is never given less than its time, and never
    /// more than that and the time the quickest look waited for its answer.
    #[test]
    fn a_press_is_never_given_less_than_its_time() {
        let ways = [(0, 0), (0, 40), (40, 0), (30, 30), (5_000, 0), (0, 5_000), (9_000, 2_900), (11_900, 0), (0, 11_900)];
        for first in ways {
            for second in ways {
                for third in ways {
                    let mut known = None;
                    let mut at = 500;
                    let mut quickest = u64::MAX;
                    for (there, back) in [first, second, third] {
                        known = Some(heard(known, at, at + there, at + there + back));
                        quickest = quickest.min(there);
                        at += there + back + 1_000;
                        let good = known.unwrap().good_until(at + WAIT_MS) - (AHEAD + at);
                        assert!(good >= WAIT_MS, "{first:?} {second:?} {third:?}: {good}");
                        assert!(good <= WAIT_MS + quickest, "{first:?} {second:?} {third:?}: {good}");
                    }
                }
            }
        }
    }

    /// Two clocks that part by a tenth of a second an hour, either way, for two days: a press
    /// is still given its 12 seconds, less at most what the newest answer took to arrive.
    #[test]
    fn clocks_that_part_do_not_shorten_a_press() {
        for faster in [true, false] {
            let mut known = None;
            for hour in 0..48_u64 {
                let at = 10_000 + hour * 3_600_000;
                let parted = hour * 100;
                let clock = |ms: u64| if faster { AHEAD + ms + parted } else { AHEAD + ms - parted };
                known = Some(ClockAhead::heard(known, clock(at + 20), at, at + 40));
                let good = known.unwrap().good_until(at + 50 + WAIT_MS) - clock(at + 50);
                assert!(good + 20 >= WAIT_MS, "hour {hour}, faster {faster}: {good}");
                assert!(good <= WAIT_MS + 20 + parted, "hour {hour}, faster {faster}: {good}");
            }
        }
    }

    /// News alone allows for the longest a line can hold it; an answer then settles it.
    #[test]
    fn news_waits_for_an_answer_to_say_it_better() {
        let news = ClockAhead::news(None, AHEAD + 100_000, 140_000);
        assert_eq!(news.good_until(152_000), AHEAD + 112_000 + LINE_MS);
        assert!(news.good_until(152_000) >= AHEAD + 152_000);
        let answered = heard(Some(news), 141_000, 141_010, 141_020);
        assert_eq!(answered.good_until(154_000), AHEAD + 154_000 + 10);
        assert_eq!(ClockAhead::news(Some(answered), AHEAD + 150_000, 190_000), answered);
    }

    /// The ends of the numbers: a clock behind this one, and one that says nonsense.
    #[test]
    fn a_clock_may_be_behind_or_at_its_end() {
        let behind = ClockAhead::heard(None, 5, 90_000_000, 90_000_000);
        assert_eq!(behind.good_until(90_012_000), 5 + 12_000);
        assert_eq!(behind.good_until(0), 0);
        assert_eq!(ClockAhead::heard(None, u64::MAX, 0, 10).good_until(10), u64::MAX);
        // An answer read before it was asked for is not one to sum with.
        assert_eq!(ClockAhead::heard(None, 100, 50, 40), ClockAhead::heard(None, 100, 40, 40));
    }

    #[test]
    fn a_press_is_read_in_time_or_not() {
        assert_eq!(arrived(Some(700), 700), Ok(()));
        assert_eq!(arrived(Some(700), 701), Err(Why::Late));
        assert_eq!(arrived(None, 0), Err(Why::Invalid));
    }
}
