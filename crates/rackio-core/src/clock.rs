use std::time::Instant;

/// Current wall-clock time in Unix milliseconds.
///
/// The single source of raw wall-clock reads; callers that need drift-proof
/// time use [`Clock`] instead.
#[must_use]
pub fn wall_now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// Wall-clock timestamps that cannot jump backwards or forwards while the
/// process runs.
///
/// Retention and staleness are *durations*, but they were derived from
/// `wall_now_ms()`. A forward NTP step or a restored VM snapshot then made the
/// next prune delete the whole history, and a backward step froze staleness
/// derivation and let new samples overwrite persisted rows. Anchoring the wall
/// clock once and advancing it monotonically keeps those decisions stable for
/// the lifetime of the process; only a restart re-anchors.
///
/// The value is still a real wall-clock timestamp, so it remains meaningful as
/// a stored label and comparable across machines.
#[derive(Debug, Clone)]
pub struct Clock {
    wall_anchor_ms: i64,
    instant_anchor: Instant,
}

impl Clock {
    #[must_use]
    pub fn new() -> Self {
        Self {
            wall_anchor_ms: wall_now_ms(),
            instant_anchor: Instant::now(),
        }
    }

    /// The anchored wall-clock time advanced by monotonic elapsed time.
    #[must_use]
    pub fn now_ms(&self) -> i64 {
        let elapsed = i64::try_from(self.instant_anchor.elapsed().as_millis()).unwrap_or(i64::MAX);
        self.wall_anchor_ms.saturating_add(elapsed)
    }
}

impl Default for Clock {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::Clock;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn system_clock_ms() -> Result<i64, Box<dyn std::error::Error>> {
        let elapsed = SystemTime::now().duration_since(UNIX_EPOCH)?;
        Ok(i64::try_from(elapsed.as_millis())?)
    }

    /// Compares against an independent reader of the system clock. Comparing
    /// `Clock` only with `wall_now_ms` cannot catch a constant `wall_now_ms`,
    /// because both sides would change together.
    #[test]
    fn wall_now_ms_matches_the_system_clock() -> Result<(), Box<dyn std::error::Error>> {
        let reference_before = system_clock_ms()?;
        let observed = super::wall_now_ms();
        let reference_after = system_clock_ms()?;
        assert!(
            (reference_before - 1..=reference_after + 1).contains(&observed),
            "wall_now_ms() = {observed}, system clock in [{reference_before}, {reference_after}]"
        );
        Ok(())
    }

    #[test]
    fn advances_monotonically_from_its_anchor() {
        let clock = Clock::new();
        let first = clock.now_ms();
        let second = clock.now_ms();
        assert!(second >= first);
    }

    #[test]
    fn stays_close_to_wall_clock_at_creation() {
        let clock = Clock::new();
        let drift = (clock.now_ms() - super::wall_now_ms()).abs();
        assert!(drift < 1_000, "anchored clock drifted by {drift} ms");
    }
}
