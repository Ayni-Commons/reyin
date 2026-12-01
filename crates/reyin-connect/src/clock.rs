//! Monotonic floor clock: freshness checks never move backwards.

use std::time::Duration;

/// A guarded wall clock.
///
/// The connector persists the highest wall time it has ever observed. Within a
/// process it also anchors that value to a monotonic clock; when the wall clock
/// jumps backwards, the anchored value plus the monotonic elapsed time is used
/// instead. Freshness checks therefore never see a time earlier than one they
/// already accepted, so a rolled-back clock cannot make an expired revocation
/// list valid again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClockFloor {
    high_water: i64,
    anchor: Option<(i64, Duration)>,
}

impl ClockFloor {
    /// A floor that starts at a persisted high-water mark.
    pub fn new(high_water: i64) -> Self {
        Self {
            high_water,
            anchor: None,
        }
    }

    /// The persisted high-water mark.
    pub fn high_water(&self) -> i64 {
        self.high_water
    }

    /// Observe the wall clock and the monotonic elapsed time since the process
    /// started, returning the effective time used for every security check.
    ///
    /// The monotonic source must never move backwards; it is only meaningful
    /// within one process. The returned value becomes the new high-water mark.
    pub fn observe(&mut self, wall: i64, monotonic: Duration) -> i64 {
        let elapsed = monotonic.as_secs();
        let monotonic_now = match self.anchor {
            Some((guarded, anchor_elapsed)) => guarded.saturating_add(
                i64::try_from(elapsed.saturating_sub(anchor_elapsed.as_secs())).unwrap_or(i64::MAX),
            ),
            None => wall,
        };
        let effective = self.high_water.max(wall).max(monotonic_now);
        self.high_water = effective;
        if self.anchor.is_none() {
            self.anchor = Some((effective, monotonic));
        }
        effective
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wall_clock_rollback_keeps_the_high_water() {
        let mut clock = ClockFloor::new(0);
        assert_eq!(clock.observe(1_000, Duration::ZERO), 1_000);
        assert_eq!(clock.high_water(), 1_000);
        let mut restarted = ClockFloor::new(clock.high_water());
        assert_eq!(restarted.observe(500, Duration::ZERO), 1_000);
        assert_eq!(restarted.observe(1_200, Duration::ZERO), 1_200);
    }

    #[test]
    fn monotonic_elapsed_advances_the_effective_time() {
        let mut clock = ClockFloor::new(0);
        assert_eq!(clock.observe(1_000, Duration::from_secs(10)), 1_000);
        // The wall clock is frozen but the monotonic clock advanced 60 s.
        assert_eq!(clock.observe(1_000, Duration::from_secs(70)), 1_060);
        // The wall clock catches up past the monotonic value.
        assert_eq!(clock.observe(5_000, Duration::from_secs(80)), 5_000);
    }

    #[test]
    fn a_persisted_floor_above_the_wall_clock_is_kept() {
        let mut clock = ClockFloor::new(9_000);
        assert_eq!(clock.observe(1_000, Duration::ZERO), 9_000);
        assert_eq!(clock.high_water(), 9_000);
    }
}
