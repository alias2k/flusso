//! Since when each committed transaction has waited to become visible.
//!
//! The clock belongs to the capture and outlives its streams: a reopened
//! stream reads the same transactions again, and their waits, and the pace of
//! the warning about them, go on from where they were. The stream records into
//! it (`cdc::stream`); the capture reports the wait in front, which every
//! later change waits behind.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

/// How long a transaction may stay held before the stream warns about it, and
/// checks whether the server made flusso a synchronous standby.
pub(super) const STALL_WARNING: Duration = Duration::from_secs(5);

/// How often the warning repeats while transactions are held.
const STALL_REPEAT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Default)]
pub(crate) struct HoldClock(Arc<Mutex<Holds>>);

#[derive(Debug, Default)]
struct Holds {
    /// When each transaction not emitted yet was first found invisible.
    since: HashMap<u32, Instant>,
    /// The transaction every later one waits behind.
    front: Option<u32>,
    /// The last warning, while any transaction it may have covered waits.
    warned: Option<Instant>,
}

impl HoldClock {
    /// `xids` are not visible: time those not timed yet from now.
    pub(crate) fn found_invisible(&self, xids: impl IntoIterator<Item = u32>) {
        let now = Instant::now();
        let mut holds = self.lock();
        for xid in xids {
            holds.since.entry(xid).or_insert(now);
        }
    }

    /// `xid` is the transaction the stream waits for. Answers since when.
    pub(crate) fn holds_front(&self, xid: u32) -> Instant {
        let mut holds = self.lock();
        holds.front = Some(xid);
        *holds.since.entry(xid).or_insert_with(Instant::now)
    }

    /// When to warn about a hold that began at `since`.
    pub(crate) fn warn_at(&self, since: Instant) -> Instant {
        let first = since + STALL_WARNING;
        self.lock()
            .warned
            .map_or(first, |warned| first.max(warned + STALL_REPEAT))
    }

    pub(crate) fn warned(&self) {
        self.lock().warned = Some(Instant::now());
    }

    /// `xid` was emitted, so it waits no longer.
    pub(crate) fn emitted(&self, xid: u32) {
        let mut holds = self.lock();
        holds.since.remove(&xid);
        if holds.front == Some(xid) {
            holds.front = None;
        }
        if holds.since.is_empty() {
            holds.warned = None;
        }
    }

    /// How long the transaction in front has waited; `None` when nothing does.
    pub(crate) fn waited(&self) -> Option<Duration> {
        let holds = self.lock();
        let since = holds.since.get(&holds.front?)?;
        Some(since.elapsed())
    }

    /// Forget every hold: the capture refuses the server.
    pub(crate) fn clear(&self) {
        *self.lock() = Holds::default();
    }

    fn lock(&self) -> MutexGuard<'_, Holds> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
