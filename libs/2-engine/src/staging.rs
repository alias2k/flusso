//! What a sink engine's staging found, index by index.
//!
//! A staging ends with one [`SinkStaging`]: an [`IndexStaging`] for **every**
//! index the sink maintains. It can only be built by
//! [`SinkStaging::of`], which asks for an outcome per index, so no index is
//! left without one. The engine hands it to
//! [`Observer::on_sink_started`](crate::Observer::on_sink_started); a lane
//! staged on its own later reports through
//! [`Observer::on_index_staged`](crate::Observer::on_index_staged).
//!
//! ```
//! use engine::{IndexStaging, SinkStaging};
//! use kernel::IndexName;
//!
//! let users = IndexName::try_new("users").unwrap();
//! let orders = IndexName::try_new("orders").unwrap();
//! let staging = SinkStaging::of([&users, &orders], |index| {
//!     if index == &users {
//!         IndexStaging::Backfilling
//!     } else {
//!         IndexStaging::Seeded
//!     }
//! });
//! assert_eq!(staging.get(&orders), Some(IndexStaging::Seeded));
//! assert_eq!(staging.iter().count(), 2);
//! ```

use kernel::IndexName;

/// What a staging found for one index of its sink.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IndexStaging {
    /// The sink holds a complete snapshot of it.
    Seeded,
    /// A backfill of it is asked for and not yet seeded: by this staging, or
    /// by an earlier one whose request is still outstanding.
    Backfilling,
    /// Unseeded, its lane writing a copy reads don't see, and no backfill of
    /// it asked: a rebuild under way that this staging doesn't backfill.
    Rebuilding,
    /// Found unseeded on a sink that can be backfilled, and no backfill of
    /// it asked: `--skip-backfill`, a staging a stop cut short after it had
    /// asked the sink, a lane staged again on its own under the stop, or a
    /// rebuild over a gap that waits for the slot.
    Unseeded,
    /// The sink takes no backfill (`backfill = false`): it is never asked
    /// whether it holds a snapshot, and holds what is written from now on.
    LiveOnly,
    /// Detached: not ensured, not backfilled, its lane reported
    /// [`LaneHealth::Detached`](crate::LaneHealth::Detached).
    Detached,
    /// Left to its lane, which is reported
    /// [`LaneHealth::Restaging`](crate::LaneHealth::Restaging) and staged
    /// again on its own: an index this staging could not ensure, one owed a
    /// reindex, one a staging under the stop did not reopen. That staging
    /// reports what it finds.
    SetAside,
    /// The staging learned nothing a reader could rely on. One begun under
    /// the stop ensures and asks the sink nothing. One on a source with no
    /// resume point that the stop cut short never reached some indexes, and
    /// found seeds it knows are stale without staging their rebuild.
    NotStaged,
}

/// One staging's outcome for every index of its sink.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SinkStaging {
    indexes: Vec<(IndexName, IndexStaging)>,
}

impl SinkStaging {
    /// The staging of `indexes`, each with the outcome `found` gives it.
    pub fn of<'a>(
        indexes: impl IntoIterator<Item = &'a IndexName>,
        mut found: impl FnMut(&IndexName) -> IndexStaging,
    ) -> Self {
        Self {
            indexes: indexes
                .into_iter()
                .map(|index| (index.clone(), found(index)))
                .collect(),
        }
    }

    /// Every index of the sink with its outcome, in the sink's order.
    pub fn iter(&self) -> impl Iterator<Item = (&IndexName, IndexStaging)> {
        self.indexes.iter().map(|(index, found)| (index, *found))
    }

    /// `index`'s outcome; `None` for an index the sink doesn't maintain.
    pub fn get(&self, index: &IndexName) -> Option<IndexStaging> {
        self.indexes
            .iter()
            .find(|(name, _)| name == index)
            .map(|(_, found)| *found)
    }
}
