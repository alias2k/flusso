//! Fewer backfill writes at once while the destination answers that it is
//! busy (issue #665).
//!
//! One number per sink engine, between its live `writes` and the backfill
//! writes in force: how many writes may be out before another backfill write
//! starts. A write that returns busy halves it, once per wave: the writes
//! already out when it was cut were sent under the old number and cut nothing
//! more. Every busy return restarts the come-back clock, and a write that
//! returns with no busy answer brings back one write per [`EASE_BACK_EVERY`]
//! the clock has run. Nothing here waits or wakes: the number moves when a
//! write returns.
//!
//! ```text
//! limit 16, writes 4
//! busy            -> 8
//! busy (new wave) -> 4
//! busy (new wave) -> 4          never below the live writes
//! 10 s quiet      -> 5
//! 25 s quiet      -> 7          two more, 5 s kept on the clock
//! ```

use std::time::Duration;

use tokio::time::Instant;

/// How long without a busy answer brings one backfill write back.
pub(crate) const EASE_BACK_EVERY: Duration = Duration::from_secs(10);

/// A sink engine's backfill writes in use, kept across its runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Easing {
    /// The writes in use while eased; `None` for all of them.
    eased: Option<usize>,
    /// When the come-back clock started: the last busy return, moved on by
    /// each step back.
    clock: Option<Instant>,
}

impl Easing {
    /// The backfill writes in use, between `writes` and `limit`.
    pub(super) fn in_use(&self, writes: usize, limit: usize) -> usize {
        let limit = limit.max(writes);
        self.eased.map_or(limit, |eased| eased.clamp(writes, limit))
    }

    /// A write returned busy. `cuts`: it was sent after the last cut, so it
    /// tells of the number now in use. Whether the number in use changed.
    pub(super) fn busy(&mut self, cuts: bool, now: Instant, writes: usize, limit: usize) -> bool {
        if limit <= writes {
            return false;
        }
        self.clock = Some(now);
        if !cuts {
            return false;
        }
        let before = self.in_use(writes, limit);
        let eased = before.div_ceil(2).max(writes);
        self.eased = Some(eased);
        eased != before
    }

    /// A write returned with no busy answer: one write comes back for each
    /// [`EASE_BACK_EVERY`] since the clock started. Whether the number in use
    /// changed.
    pub(super) fn clean(&mut self, now: Instant, writes: usize, limit: usize) -> bool {
        if self.eased.is_none() {
            return false;
        }
        let before = self.in_use(writes, limit);
        let since = *self.clock.get_or_insert(now);
        let steps = now.saturating_duration_since(since).as_nanos() / EASE_BACK_EVERY.as_nanos();
        let steps = usize::try_from(steps).unwrap_or(usize::MAX);
        let after = before.saturating_add(steps).min(limit.max(writes));
        if after >= limit {
            *self = Self::default();
        } else if steps > 0 {
            self.eased = Some(after);
            self.clock = u32::try_from(steps)
                .ok()
                .and_then(|steps| EASE_BACK_EVERY.checked_mul(steps))
                .and_then(|run| since.checked_add(run))
                .or(Some(now));
        }
        after != before
    }

    /// Hold the number within a limit a staging settled: at or past it,
    /// nothing is eased any more.
    pub(super) fn hold_within(&mut self, writes: usize, limit: usize) {
        if self.eased.is_some_and(|eased| eased >= limit.max(writes)) {
            *self = Self::default();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WRITES: usize = 4;
    const LIMIT: usize = 16;

    fn after(start: Instant, seconds: u64) -> Instant {
        start + Duration::from_secs(seconds)
    }

    #[test]
    fn a_cut_halves_and_never_goes_below_the_live_writes() {
        let now = Instant::now();
        let mut easing = Easing::default();
        assert_eq!(easing.in_use(WRITES, LIMIT), LIMIT);
        assert!(easing.busy(true, now, WRITES, LIMIT));
        assert_eq!(easing.in_use(WRITES, LIMIT), 8);
        assert!(easing.busy(true, now, WRITES, LIMIT));
        assert_eq!(easing.in_use(WRITES, LIMIT), 4);
        assert!(
            !easing.busy(true, now, WRITES, LIMIT),
            "nothing left to cut"
        );
        assert_eq!(easing.in_use(WRITES, LIMIT), 4);

        let mut odd = Easing::default();
        odd.busy(true, now, 2, 5);
        assert_eq!(odd.in_use(2, 5), 3, "half, rounded up");
    }

    #[test]
    fn a_busy_return_from_before_the_cut_cuts_nothing() {
        let now = Instant::now();
        let mut easing = Easing::default();
        easing.busy(true, now, WRITES, LIMIT);
        assert!(!easing.busy(false, now, WRITES, LIMIT));
        assert_eq!(easing.in_use(WRITES, LIMIT), 8);
    }

    #[test]
    fn one_write_comes_back_every_ten_seconds_and_the_clock_keeps_the_rest() {
        let start = Instant::now();
        let mut easing = Easing::default();
        easing.busy(true, start, WRITES, LIMIT);
        assert!(!easing.clean(after(start, 9), WRITES, LIMIT));
        assert!(easing.clean(after(start, 10), WRITES, LIMIT));
        assert_eq!(easing.in_use(WRITES, LIMIT), 9);
        assert!(easing.clean(after(start, 35), WRITES, LIMIT));
        assert_eq!(easing.in_use(WRITES, LIMIT), 11, "two more, 5 s kept");
        assert!(easing.clean(after(start, 40), WRITES, LIMIT));
        assert_eq!(easing.in_use(WRITES, LIMIT), 12);
    }

    #[test]
    fn any_busy_return_restarts_the_clock() {
        let start = Instant::now();
        let mut easing = Easing::default();
        easing.busy(true, start, WRITES, LIMIT);
        assert!(!easing.busy(false, after(start, 9), WRITES, LIMIT));
        assert!(!easing.clean(after(start, 18), WRITES, LIMIT));
        assert!(easing.clean(after(start, 19), WRITES, LIMIT));
        assert_eq!(easing.in_use(WRITES, LIMIT), 9);
    }

    #[test]
    fn a_long_quiet_stretch_brings_every_write_back_at_once() {
        let start = Instant::now();
        let mut easing = Easing::default();
        easing.busy(true, start, WRITES, LIMIT);
        easing.busy(true, start, WRITES, LIMIT);
        assert!(easing.clean(after(start, 3600), WRITES, LIMIT));
        assert_eq!(easing, Easing::default(), "back at the limit: not eased");
        assert!(!easing.clean(after(start, 7200), WRITES, LIMIT));
    }

    #[test]
    fn with_no_backfill_writes_past_the_live_ones_nothing_moves() {
        let now = Instant::now();
        let mut easing = Easing::default();
        assert!(!easing.busy(true, now, WRITES, WRITES));
        assert_eq!(easing, Easing::default());
        assert!(!easing.busy(true, now, 1, 1));
    }

    #[test]
    fn a_smaller_limit_holds_the_number_and_ends_the_easing_at_it() {
        let now = Instant::now();
        let mut easing = Easing::default();
        easing.busy(true, now, WRITES, LIMIT);
        easing.hold_within(WRITES, 12);
        assert_eq!(easing.in_use(WRITES, 12), 8, "still eased below 12");
        easing.hold_within(WRITES, 8);
        assert_eq!(easing, Easing::default(), "8 of 8 is not eased");
        assert_eq!(easing.in_use(WRITES, 8), 8);

        let mut easing = Easing::default();
        easing.busy(true, now, WRITES, LIMIT);
        assert_eq!(easing.in_use(WRITES, 6), 6, "read within a smaller limit");
    }
}
