//! How many backfill writes a sink engine runs at once, and how large one
//! may be.
//!
//! **How many.** Live writes keep `writes`. Backfill writes may run up to a
//! second, larger number: the one set for the deployment, else what the sink
//! suggests for its destination, held within
//! [`writes`, [`MAX_SUGGESTED_BACKFILL_WRITES`]], else `writes` itself. Never
//! below `writes`, so nothing gets slower. A deployment that set `writes` and
//! no backfill number keeps `writes` for both. An ordered sink writes one
//! item at a time, whatever either number says. While the destination
//! answers that it is busy, fewer of them are [`in_use`](BackfillWrites::in_use),
//! never fewer than `writes`.
//!
//! **How large.** A live write holds about one batch. A backfill write may
//! hold several ready items of one lane, up to a [`BackfillBulk`] in bytes of
//! built documents: the size set for the deployment, else the bytes the sink
//! says its destination takes in flight, shared by the backfill writes and
//! held within [[`MIN_SUGGESTED_BULK`], [`MAX_SUGGESTED_BULK`]], else no
//! target, and a backfill write is sized as a live one.
//!
//! ```
//! use engine::{BackfillBulk, BackfillBulkSource, BackfillWrites, BackfillWritesSource};
//!
//! // A destination that suggests 8 beside 4 live writes.
//! let writes = BackfillWrites::in_force(4, None, Some(8));
//! assert_eq!((writes.limit, writes.source), (8, BackfillWritesSource::Suggested));
//! assert_eq!(writes.in_use, 8, "all of them, until the destination is busy");
//!
//! // A suggestion below the live writes changes nothing.
//! assert_eq!(BackfillWrites::in_force(4, None, Some(2)).limit, 4);
//!
//! // A set value wins over any suggestion.
//! let writes = BackfillWrites::in_force(4, Some(12), Some(8));
//! assert_eq!((writes.limit, writes.source), (12, BackfillWritesSource::Set));
//!
//! // 32 MiB in flight over 8 backfill writes: 4 MiB a write.
//! let bulk = BackfillBulk::in_force(None, Some(32 << 20), 8);
//! assert_eq!((bulk.bytes, bulk.source), (Some(4 << 20), BackfillBulkSource::Suggested));
//!
//! // Set to 0, backfill writes are sized as live ones.
//! assert_eq!(BackfillBulk::in_force(Some(0), Some(32 << 20), 8).bytes, None);
//! ```

/// The most backfill writes a sink's suggestion is followed to. On a
/// 4-processor OpenSearch node a backfill ran fastest at 8 writes and no
/// faster at 16 (issue #654); past 16 only a set value goes.
pub const MAX_SUGGESTED_BACKFILL_WRITES: usize = 16;

/// The backfill writes a sink engine runs at once, and where the number
/// came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct BackfillWrites {
    /// Writes in flight at most while backfill items are written. Live
    /// writes among them never pass the engine's `writes`.
    pub limit: usize,
    /// Where `limit` came from.
    pub source: BackfillWritesSource,
    /// Writes in flight at most before another backfill write starts, right
    /// now: `limit`, or fewer for a while after the destination answered
    /// that it was busy, never fewer than the live writes.
    pub in_use: usize,
}

/// Where a sink engine's backfill writes came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum BackfillWritesSource {
    /// Set for the deployment (`[concurrency] backfill_writes`).
    Set,
    /// The sink's suggestion for its destination.
    Suggested,
    /// Nothing set and no suggestion: the live writes.
    Writes,
    /// The live writes were set for the deployment and the backfill writes
    /// were not: backfill follows that number, whatever the sink suggests.
    /// The sink is still asked how large a backfill write may be, unless
    /// that is set too.
    WritesSet,
    /// The sink takes its items in order, one write at a time, whatever is
    /// set or suggested.
    Ordered,
}

impl BackfillWritesSource {
    /// The word `/status` and the log use.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Set => "set",
            Self::Suggested => "suggested",
            Self::Writes => "writes",
            Self::WritesSet => "writes_set",
            Self::Ordered => "ordered",
        }
    }
}

impl BackfillWrites {
    /// The backfill writes beside live `writes` that were set for the
    /// deployment while the backfill writes were not: the same number. A
    /// deployment that chose its `writes` gets no more of them unasked.
    pub fn at_set_writes(writes: usize) -> Self {
        Self::of(writes.max(1), BackfillWritesSource::WritesSet)
    }

    /// An ordered sink's: one write at a time, live or backfill.
    pub fn ordered() -> Self {
        Self::of(1, BackfillWritesSource::Ordered)
    }

    fn of(limit: usize, source: BackfillWritesSource) -> Self {
        Self {
            limit,
            source,
            in_use: limit,
        }
    }

    /// The same writes with `in_use` of them in use, held within `live`
    /// writes and the limit.
    #[must_use]
    pub fn eased_to(mut self, in_use: usize, live: usize) -> Self {
        self.in_use = in_use.max(live.max(1)).min(self.limit);
        self
    }

    /// The backfill writes in force beside `writes` live writes: `set` when
    /// given, else `suggested` held within
    /// [`writes`, [`MAX_SUGGESTED_BACKFILL_WRITES`]], else `writes`.
    pub fn in_force(writes: usize, set: Option<usize>, suggested: Option<usize>) -> Self {
        let writes = writes.max(1);
        match (set, suggested) {
            (Some(set), _) => Self::of(set.max(writes), BackfillWritesSource::Set),
            (None, Some(suggested)) => Self::of(
                suggested.min(MAX_SUGGESTED_BACKFILL_WRITES).max(writes),
                BackfillWritesSource::Suggested,
            ),
            (None, None) => Self::of(writes, BackfillWritesSource::Writes),
        }
    }
}

/// The least bytes of built documents a suggested backfill write is sized
/// to: below it a write of small documents would merge nothing.
pub const MIN_SUGGESTED_BULK: usize = 1 << 20;

/// The most bytes of built documents a suggested backfill write is sized to.
/// The request a write renders is smaller than its built documents, and a
/// request past the sink's own byte cap is sent as several; past this only a
/// set value goes.
pub const MAX_SUGGESTED_BULK: usize = 8 << 20;

/// How large one backfill write may be, in bytes of built documents (what
/// the memory budget counts), and where the number came from. A sink engine
/// merges ready backfill items of one lane into one write up to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct BackfillBulk {
    /// The bytes of built documents one backfill write holds at most.
    /// `None`: no target, a backfill write is sized as a live one.
    pub bytes: Option<usize>,
    /// Where `bytes` came from.
    pub source: BackfillBulkSource,
}

/// Where a sink engine's backfill write size came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum BackfillBulkSource {
    /// Set for the deployment (`[concurrency] backfill_write_mib`); 0 sizes
    /// a backfill write as a live one.
    Set,
    /// The sink's suggestion for its destination.
    Suggested,
    /// Nothing set and no suggestion: sized as a live write, about a batch.
    Batch,
    /// The sink takes its items in order, one at a time: nothing is merged.
    Ordered,
}

impl BackfillBulkSource {
    /// The word `/status` and the log use.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Set => "set",
            Self::Suggested => "suggested",
            Self::Batch => "batch",
            Self::Ordered => "ordered",
        }
    }
}

impl BackfillBulk {
    /// An ordered sink's: one item a write.
    pub fn ordered() -> Self {
        Self {
            bytes: None,
            source: BackfillBulkSource::Ordered,
        }
    }

    /// The size in force: `set` bytes when given (0 for none: as a live
    /// write), else the sink's `suggested_in_flight` bytes shared by the
    /// `backfill_writes` that may run at once, held within
    /// [[`MIN_SUGGESTED_BULK`], [`MAX_SUGGESTED_BULK`]], else none.
    pub fn in_force(
        set: Option<usize>,
        suggested_in_flight: Option<u64>,
        backfill_writes: usize,
    ) -> Self {
        match (set, suggested_in_flight) {
            (Some(set), _) => Self {
                bytes: (set > 0).then_some(set),
                source: BackfillBulkSource::Set,
            },
            (None, Some(in_flight)) => {
                let writes = u64::try_from(backfill_writes.max(1)).unwrap_or(u64::MAX);
                let share = usize::try_from(in_flight / writes).unwrap_or(usize::MAX);
                Self {
                    bytes: Some(share.clamp(MIN_SUGGESTED_BULK, MAX_SUGGESTED_BULK)),
                    source: BackfillBulkSource::Suggested,
                }
            }
            (None, None) => Self {
                bytes: None,
                source: BackfillBulkSource::Batch,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_suggestion_is_held_between_the_live_writes_and_the_ceiling() {
        let limit =
            |writes, suggested| BackfillWrites::in_force(writes, None, Some(suggested)).limit;
        assert_eq!(limit(4, 1), 4);
        assert_eq!(limit(4, 4), 4);
        assert_eq!(limit(4, 8), 8);
        assert_eq!(limit(4, 16), 16);
        assert_eq!(limit(4, 128), 16);
        assert_eq!(limit(32, 128), 32, "never below the live writes");
    }

    #[test]
    fn nothing_set_and_no_suggestion_is_the_live_writes() {
        let writes = BackfillWrites::in_force(4, None, None);
        assert_eq!(
            (writes.limit, writes.source),
            (4, BackfillWritesSource::Writes)
        );
    }

    #[test]
    fn set_writes_are_the_backfill_writes_and_say_so() {
        let writes = BackfillWrites::at_set_writes(1);
        assert_eq!((writes.limit, writes.source.as_str()), (1, "writes_set"));
    }

    #[test]
    fn an_ordered_sink_is_one_write_and_says_so() {
        let writes = BackfillWrites::ordered();
        assert_eq!(
            (writes.limit, writes.source.as_str()),
            (1, "ordered"),
            "never reported as `writes`, which may be set to more"
        );
    }

    const MIB: usize = 1 << 20;

    #[test]
    fn a_suggested_bulk_is_the_bytes_in_flight_shared_by_the_backfill_writes_within_its_bounds() {
        let bytes = |in_flight: usize, writes| {
            BackfillBulk::in_force(None, Some(in_flight as u64), writes).bytes
        };
        assert_eq!(bytes(32 * MIB, 8), Some(4 * MIB));
        assert_eq!(bytes(32 * MIB, 16), Some(2 * MIB));
        assert_eq!(bytes(32 * MIB, 4), Some(8 * MIB));
        assert_eq!(bytes(4 * MIB, 16), Some(MIB), "never below the least");
        assert_eq!(bytes(1, 8), Some(MIB));
        assert_eq!(bytes(1024 * MIB, 4), Some(8 * MIB), "never past the most");
        assert_eq!(bytes(32 * MIB, 0), Some(8 * MIB), "no writes read as one");
        assert_eq!(
            BackfillBulk::in_force(None, Some(u64::MAX), 1).bytes,
            Some(8 * MIB)
        );
        assert_eq!(
            BackfillBulk::in_force(None, Some(32 << 20), 8).source,
            BackfillBulkSource::Suggested
        );
    }

    #[test]
    fn a_set_bulk_wins_and_is_not_held_to_the_bounds() {
        for set in [1, MIB / 2, 64 * MIB, 1024 * MIB] {
            let bulk = BackfillBulk::in_force(Some(set), Some(32 << 20), 8);
            assert_eq!((bulk.bytes, bulk.source.as_str()), (Some(set), "set"));
        }
    }

    #[test]
    fn a_bulk_set_to_zero_sizes_backfill_as_live_and_says_set() {
        let bulk = BackfillBulk::in_force(Some(0), Some(32 << 20), 8);
        assert_eq!((bulk.bytes, bulk.source.as_str()), (None, "set"));
    }

    #[test]
    fn nothing_set_and_no_suggestion_sizes_backfill_as_live() {
        let bulk = BackfillBulk::in_force(None, None, 8);
        assert_eq!((bulk.bytes, bulk.source.as_str()), (None, "batch"));
    }

    #[test]
    fn an_ordered_sink_merges_nothing_and_says_so() {
        let bulk = BackfillBulk::ordered();
        assert_eq!((bulk.bytes, bulk.source.as_str()), (None, "ordered"));
    }

    #[test]
    fn the_writes_in_use_stay_between_the_live_writes_and_the_limit() {
        let writes = BackfillWrites::in_force(4, None, Some(16));
        assert_eq!(writes.in_use, 16);
        assert_eq!(writes.eased_to(8, 4).in_use, 8);
        assert_eq!(writes.eased_to(1, 4).in_use, 4);
        assert_eq!(writes.eased_to(64, 4).in_use, 16);
        assert_eq!(writes.eased_to(8, 4).limit, 16);
    }

    #[test]
    fn a_set_value_wins_and_is_not_held_to_the_ceiling() {
        let writes = BackfillWrites::in_force(4, Some(48), Some(8));
        assert_eq!(
            (writes.limit, writes.source),
            (48, BackfillWritesSource::Set)
        );
    }
}
