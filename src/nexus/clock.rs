use std::time::Instant;

use nexus_core::nexus::queue::{ClockReading, ClockSample, MAX_SAMPLE_AGE};

#[derive(Clone, Copy, Debug)]
pub(super) struct Point {
    wall_ms: i64,
    boot_ms: u64,
    awake: Instant,
}

impl Point {
    pub(super) fn now() -> Self {
        Self {
            wall_ms: chrono::Utc::now().timestamp_millis(),
            boot_ms: super::live::now_ms(),
            awake: Instant::now(),
        }
    }

    fn elapsed(self, later: Self) -> Option<u64> {
        let elapsed = later.boot_ms.checked_sub(self.boot_ms)?;
        let wall = later.wall_ms.checked_sub(self.wall_ms)?.try_into().ok()?;
        let awake = later.awake.checked_duration_since(self.awake)?.as_millis();
        // A wall-clock step or suspend makes this exchange or old sample unusable.
        (elapsed.abs_diff(wall) <= 1000 && u128::from(elapsed).abs_diff(awake) <= 1000).then_some(elapsed)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Observation {
    sample: ClockSample,
    received: Point,
}

impl Observation {
    pub(super) fn measure(server_ms: u64, sent: Point, received: Point) -> Option<Self> {
        sent.elapsed(received)?;
        let lower = i128::from(server_ms) - i128::from(received.wall_ms);
        let upper = i128::from(server_ms) - i128::from(sent.wall_ms);
        // The core interval is in whole seconds. Round the uncertainty outwards.
        let min = lower.div_euclid(1000).try_into().ok()?;
        let max = (-(-upper).div_euclid(1000)).try_into().ok()?;
        Some(Self { sample: ClockSample::new(min, max)?, received })
    }

    #[allow(dead_code)] // The queue driver consumes the sample at its player turn.
    pub(crate) fn reading(self) -> Option<ClockReading> {
        self.read_at(Point::now())
    }

    fn read_at(self, at: Point) -> Option<ClockReading> {
        let age_seconds = self.received.elapsed(at)?.div_ceil(1000);
        (age_seconds <= MAX_SAMPLE_AGE).then_some(ClockReading { sample: self.sample, age_seconds })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;
    use nexus_core::nexus::queue::ClockReport;
    use super::*;

    #[test]
    fn measures_milliseconds_and_rounds_the_interval_outwards() {
        let awake = Instant::now();
        let sent = Point { wall_ms: 100_500, boot_ms: 500, awake };
        let received = Point { wall_ms: 101_250, boot_ms: 1250, awake: awake + Duration::from_millis(750) };
        let seen = Observation::measure(101_000, sent, received).unwrap();
        let report = ClockReport::from(seen.read_at(received).unwrap());
        assert_eq!((report.min_offset, report.max_offset, report.age_seconds), (-1, 1, 0));
        assert!(Observation::measure(401_001, sent, received).is_none());
    }

    #[test]
    fn wall_clock_steps_suspend_and_expiry_invalidate_a_sample() {
        let point = Point { wall_ms: 100_000, boot_ms: 1000, awake: Instant::now() };
        let seen = Observation::measure(100_000, point, point).unwrap();
        assert!(seen.read_at(Point { wall_ms: point.wall_ms + 2000, ..point }).is_none());
        assert!(seen.read_at(Point { boot_ms: point.boot_ms + 2000, wall_ms: point.wall_ms + 2000, ..point }).is_none());
        let later = |ms| Point { boot_ms: point.boot_ms + ms, wall_ms: point.wall_ms + ms as i64,
            awake: point.awake + Duration::from_millis(ms) };
        assert_eq!(seen.read_at(later(299_999)).unwrap().age_seconds, 300);
        assert!(seen.read_at(later(300_001)).is_none());
    }
}
