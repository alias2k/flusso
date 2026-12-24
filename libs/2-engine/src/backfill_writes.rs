//! How many backfill writes a sink engine runs at once.
//!
//! Live writes keep `writes`. Backfill writes may run up to a second, larger
//! number: the one set for the deployment, else what the sink suggests for
//! its destination, held within [`writes`, [`MAX_SUGGESTED_BACKFILL_WRITES`]],
//! else `writes` itself. Never below `writes`, so nothing gets slower. A
//! deployment that set `writes` and no backfill number keeps `writes` for
//! both, and its sinks are not asked. An ordered sink writes one item at a
//! time, whatever either number says.
//!
//! ```
//! use engine::{BackfillWrites, BackfillWritesSource};
//!
//! // A destination that suggests 8 beside 4 live writes.
//! let writes = BackfillWrites::in_force(4, None, Some(8));
//! assert_eq!((writes.limit, writes.source), (8, BackfillWritesSource::Suggested));
//!
//! // A suggestion below the live writes changes nothing.
//! assert_eq!(BackfillWrites::in_force(4, None, Some(2)).limit, 4);
//!
//! // A set value wins over any suggestion.
//! let writes = BackfillWrites::in_force(4, Some(12), Some(8));
//! assert_eq!((writes.limit, writes.source), (12, BackfillWritesSource::Set));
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
    /// were not: backfill follows that number, and the sink is not asked.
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
        Self {
            limit: writes.max(1),
            source: BackfillWritesSource::WritesSet,
        }
    }

    /// An ordered sink's: one write at a time, live or backfill.
    pub fn ordered() -> Self {
        Self {
            limit: 1,
            source: BackfillWritesSource::Ordered,
        }
    }

    /// The backfill writes in force beside `writes` live writes: `set` when
    /// given, else `suggested` held within
    /// [`writes`, [`MAX_SUGGESTED_BACKFILL_WRITES`]], else `writes`.
    pub fn in_force(writes: usize, set: Option<usize>, suggested: Option<usize>) -> Self {
        let writes = writes.max(1);
        match (set, suggested) {
            (Some(set), _) => Self {
                limit: set.max(writes),
                source: BackfillWritesSource::Set,
            },
            (None, Some(suggested)) => Self {
                limit: suggested.min(MAX_SUGGESTED_BACKFILL_WRITES).max(writes),
                source: BackfillWritesSource::Suggested,
            },
            (None, None) => Self {
                limit: writes,
                source: BackfillWritesSource::Writes,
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

    #[test]
    fn a_set_value_wins_and_is_not_held_to_the_ceiling() {
        let writes = BackfillWrites::in_force(4, Some(48), Some(8));
        assert_eq!(
            (writes.limit, writes.source),
            (48, BackfillWritesSource::Set)
        );
    }
}
