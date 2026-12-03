//! The reader: the future that reads the live stream, resolves each change to
//! the documents it touches, and marks them pending, ahead of the builds (ADR
//! 0012 stage 8a, slice 6a; the rules R1–R10 are in the stage note, §3.8).
//! The engine run polls it beside the builder in its own task ([`reading`],
//! [`together`](mod@super::together)): a hand-over or a grant wakes one task,
//! never another worker, and the two interleave at their awaits as `main`'s
//! one task did. Which of the two a pass polls first decides nothing: a run
//! handed over is queued before any batch is formed (R3).
//!
//! **A run** is what one read takes: every change the stream has ready, cut
//! at `max_changes` changes, at `max_delay` from its first change, when the
//! stream would block, or at the stop (R1). Per run, in this order:
//!
//! 1. resolve each change, in position order;
//! 2. mark every document in [`Progress`] (one lock per touched index; a
//!    document of an index with no lane is dropped there);
//! 3. count the run's changes read ([`Progress::read_changes`]);
//! 4. hand the run to the builder ([`Run`], over an unbounded channel).
//!
//! So whatever the builder sees of a run is already marked, and counted
//! unless its slice went ahead (below).
//!
//! **Root indexes first** (issue #547). With several builders, a change to
//! some index's own root table is resolved in two steps
//! ([`DocumentBuilder::resolve_scope`]): the documents of the indexes rooted
//! at that table, then every other index's. Between the two, each root
//! index's documents are marked and its slice ([`Run::own`]) handed to its
//! builder, so the row's own document is built, and its lane's fence
//! passes, while the reverse lookups for the indexes that only embed the
//! row are still out.
//!
//! **A slice goes ahead of its run only from a reader that has caught up,
//! and a burst is one slice.** Before the first of those lookups, and again
//! before each one after it, the reader takes every change the stream has
//! ready on the same table and resolves its root scope. When the stream
//! then has nothing more ready (or the reader holds a run's worth), the
//! root indexes are handed one slice for all of them: a lone change's
//! document goes out at once, a burst on one table is one batch for its
//! index, and a row changed twice is built once. When a change to another
//! table is ready behind them, the reader is behind: nothing goes ahead of
//! the run, since a slice per root change would be a build, a lane item and
//! a write per change. The changes whose lookups are owed wait in order, at
//! most a run's worth of them, and the change to another table waits behind
//! them unresolved.
//!
//! **A run's cut hands over every document the run holds.** The lookups go
//! one per turn of the run. A run cut at its deadline or `max_changes`
//! counts and routes the changes resolved whole, and hands over their
//! slices together with the root documents of the changes still owed their
//! lookup, whether the reader has caught up or not: those are marked with
//! the rest, and their index's slice runs past the read count as one handed
//! ahead does. The owed changes go on in the next run. A run cut by its
//! deadline makes only the lookups that fit in `max_delay`, and the next
//! one takes more changes up to `max_changes`, so an owed change can wait
//! several runs for its lookup: as long, end to end, as it waited unread in
//! the stream when each change was resolved in one call.
//!
//! What keeps that safe:
//!
//! - **An index's documents are marked in read order.** A slice handed
//!   ahead holds every change read so far that touched the index, and all
//!   their documents are marked with it. Every change before the ones owed
//!   their lookups is resolved whole by then, and the lookup owed to a
//!   change names no index rooted at its own table, which is why only
//!   changes to that one table are resolved ahead: the rest of an owed
//!   change may name any other index. So a lane's newest position, and the
//!   index's frontier, never name a change before one still unmarked.
//! - **Only that index's documents are marked ahead.** Every other index's
//!   wait until the change is resolved whole, with the count and `routed`.
//!   Until then no frontier or catch-up covers the change (the count is
//!   still before it) and no quiet lane answers through it (`routed` is), so
//!   confirmation, a sink's committed count and a fence on any other index,
//!   or on every index, wait for the change's last document.
//! - **A run cut between the two steps** (a lookup failed) counts every
//!   change it read as read and never marked, like any cut run: nothing
//!   passes them until their replay, which resolves each whole and builds
//!   the root documents again.
//! - **A stop** costs at most the lookup in flight, as when each change was
//!   resolved in one call: it is read before every lookup, of either scope,
//!   and a change taken past a group is given up with none. The changes still owed theirs, and the one taken
//!   from the stream past them, are given up like a cut run's: read and
//!   never marked, so nothing is confirmed past them and the next start
//!   replays them. What was handed over of them (their root documents,
//!   when they went ahead) is built and written, and written again by the
//!   replay: the root documents of up to `max_changes` changes. When the
//!   last change resolved whole shares its transaction with a given-up one,
//!   the source confirms nothing of that commit and the whole transaction
//!   replays, as it does for any transaction a stop splits.
//!
//! At the run's end, when a root slice went ahead and the lookups never
//! pended, the reader lets the task's woken futures be polled once before it
//! hands over the rest, so the root index's builder asks the gate for its
//! permit first. The yield is best effort, not the guarantee: a builder of
//! an embedding index woken for another reason is polled in the same pass,
//! and the gate's G4′ is what puts the root build ahead of it in the line.
//! The documents were marked before the yield, so a builder that enters or
//! leaves the fold during it has them in its backlog and is handed no slice
//! of the run. A source that names its root tables and answers nothing for
//! the root scope keeps the order of its hand-over: root slices first, at
//! the run's end.
//!
//! **The lead** (R2). Before reading a run the reader waits while one index
//! has [`MaxWaiting::per_index`] documents waiting (marked, not taken), every
//! index together has [`MaxWaiting::total`], or `total` changes are read and
//! not yet in a granted batch. It waits on the builder's take and on the
//! stop, registering the wake-up before it reads the lead, so a take between
//! the two still wakes it.
//!
//! **The end** (R7, R8). The stop is checked before every read. Once it is
//! requested, or the stream ends, the reader hands over the run it was
//! reading, closes the channel by ending, and returns the live stream, which
//! the builder closes. An error (the stream's, a resolve's) ends it the same
//! way, without handing over the run in progress. On every path its changes
//! count as read, the run dropped included (the run's guard counts them when
//! it is dropped), as each change did when `main` read it. The one change
//! taken from the stream and not resolved yet (`peeked`: the one that
//! begins a run, or one waiting behind a group's lookups) is neither
//! captured nor counted when the reader ends on an error or gives it up at
//! a stop: nothing was confirmed past it, and it is replayed.
//!
//! ```text
//! stream ─▶ resolve ─▶ mark ─▶ count ─▶ Run ──channel──▶ builder
//!   ▲                                                       │
//!   └──────────── wait while the lead is reached ◀── take ──┘
//! ```

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, fence};
use std::task::Poll;

use futures::task::AtomicWaker;
use futures::{FutureExt, StreamExt};
use kernel::{IndexName, Position, TableName};
use source::cdc::{ChangeEvent, LiveChange};
use source::document::{DocumentBuilder, DocumentId, ResolveScope};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Duration, Instant};

use super::LiveStream;
use super::outstanding::Outstanding;
use crate::error::{EngineError, Result};
use crate::index_states::{ExemptionState, IndexStates, PacingReader};
use crate::observer::{Observer, ReaderBound};
use crate::policy::{BatchPolicy, MaxWaiting};
use crate::progress::Progress;
use crate::stop::Stop;
pub(super) use log::ExemptionLog;
use log::Shown;

/// One run's slice for one builder, handed over once its documents are
/// marked: with one builder every change of the run, with several the
/// changes that touched the builder's index (§3.9 I2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Run {
    /// Each change, in order, with the moment the reader read it and its
    /// read number: the builder cuts batches by these as `main` cut them (R3).
    pub(super) changes: Vec<(Position, Instant, u64)>,
    /// The read number of its last change.
    pub(super) read: u64,
    /// How long reading and resolving it took: the builder reports it as
    /// [`Stage::Resolve`](crate::Stage::Resolve) once it closed the idle
    /// wait before it, so the two are reported in the order they happened.
    pub(super) resolved: Duration,
    /// The read number of its newest change on the builder's index's own
    /// root table: that row's document is what a writer reads back, so the
    /// builds that take the index's documents through it go ahead of other
    /// indexes' at the gate (G4′). Never set with one builder.
    pub(super) own: Option<u64>,
}

impl Run {
    /// When its first change was read: the builder's idle wait ends here.
    pub(super) fn started(&self) -> Option<Instant> {
        self.changes.first().map(|(_, at, _)| *at)
    }
}

/// What the reader and the builders share for the lead.
#[derive(Debug)]
pub(super) struct Lead {
    max: MaxWaiting,
    /// With two or more builders, each queue's index and the bound on the
    /// exempt indexes' documents (6b-2, §3.9 §5); `None` with one builder,
    /// which keeps 6b-1b's check.
    exemption: Option<Exemption>,
    /// The reader's wake-up, woken after a live take while it waits: the
    /// lead may have room. One waiter, so no list and no lock.
    taken: AtomicWaker,
    /// The reader waits, or is about to: a grant wakes it only then, so a
    /// reader that keeps up costs no wake-up.
    waiting: AtomicBool,
    /// One per builder, in the builders' order.
    queues: Vec<Queue>,
    /// The reader ended while waiting (on the stream, or at its lead), not
    /// in the middle of a run: a builder's wait until then was idle.
    ended_waiting: AtomicBool,
}

/// One builder's queue as the lead counts it (§3.9 I6): the read number of
/// its oldest change queued and not granted (`u64::MAX` for none) and of
/// the last change routed to it; changes read ahead are counted from the
/// oldest queued change of any builder that doesn't fold.
#[derive(Debug)]
pub(super) struct Queue {
    oldest: AtomicU64,
    routed: AtomicU64,
    folding: AtomicBool,
    /// How many times its builder entered or left the fold.
    folds: AtomicU64,
    /// Its builder is held (§3.9 §5): its live batch refused by the budget,
    /// or a publish blocked on a full lane, since its last live grant.
    /// Written by the builder.
    held: AtomicBool,
    /// The reader latched its index exempt: held with `max_waiting_per_index`
    /// documents or more waiting while another index wasn't, until fewer
    /// wait. Written by the reader.
    exempt: AtomicBool,
    /// While latched and not growing (its hold ended, or every index is
    /// held), the count it stopped growing at: it may drain, not pass it.
    /// `usize::MAX` while it grows or isn't latched. Written by the reader.
    ceiling: AtomicUsize,
}

/// What a latched index may do this lead check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Exempt {
    /// Not latched: it paces the reading at its cap.
    No,
    /// Held while another index isn't: it counts only toward
    /// `max_pending_documents`.
    Growing,
    /// Latched, but its hold ended or every index is held: it stops the
    /// reading at this count, and drains.
    Frozen(usize),
}

/// What the reader needs to exempt a held index (6b-2).
#[derive(Debug)]
struct Exemption {
    /// Each queue's index, in queue order.
    indexes: Vec<IndexName>,
    /// The exempt indexes together stop the reading at this many documents.
    max_pending: usize,
    /// What each index has waiting on lanes unacknowledged: whether another
    /// index is free (review round 2 of #452).
    outstanding: Arc<Outstanding>,
    /// The engine's lines, checked on the tick (review round 3 of #452).
    log: Arc<ExemptionLog>,
    /// What `/status` shows of each index's exemption (slice 7), written on
    /// the tick with the lines.
    states: Arc<IndexStates>,
}

impl Lead {
    /// A lead of `max` over one builder, nothing read ahead past `read`.
    #[cfg(test)]
    pub(super) fn new(max: MaxWaiting, read: u64) -> Arc<Self> {
        Self::over(max, read, 1)
    }

    /// A lead of `max` over `builders` builders, nothing read ahead past
    /// `read`.
    pub(super) fn over(max: MaxWaiting, read: u64, builders: usize) -> Arc<Self> {
        Arc::new(Self::of(max, read, builders, None))
    }

    /// A lead of `max` over a builder per index of `indexes` (in queue
    /// order), nothing read ahead past `read`, exempting a held index at its
    /// cap: the exempt indexes together stop the reading at
    /// `max_pending_documents` (6b-2).
    pub(super) fn exempting(
        max: MaxWaiting,
        read: u64,
        indexes: Vec<IndexName>,
        max_pending_documents: usize,
        outstanding: Arc<Outstanding>,
        log: Arc<ExemptionLog>,
        states: Arc<IndexStates>,
    ) -> Arc<Self> {
        let builders = indexes.len();
        Arc::new(Self::of(
            max,
            read,
            builders,
            Some(Exemption {
                indexes,
                max_pending: max_pending_documents,
                outstanding,
                log,
                states,
            }),
        ))
    }

    fn of(max: MaxWaiting, read: u64, builders: usize, exemption: Option<Exemption>) -> Self {
        Self {
            max,
            exemption,
            taken: AtomicWaker::new(),
            waiting: AtomicBool::new(false),
            ended_waiting: AtomicBool::new(false),
            queues: (0..builders.max(1))
                .map(|_| Queue {
                    oldest: AtomicU64::new(u64::MAX),
                    routed: AtomicU64::new(read),
                    folding: AtomicBool::new(false),
                    folds: AtomicU64::new(0),
                    held: AtomicBool::new(false),
                    exempt: AtomicBool::new(false),
                    ceiling: AtomicUsize::new(usize::MAX),
                })
                .collect(),
        }
    }

    /// Builder `queue` is held, or no longer (§3.9 §5). Either edge wakes
    /// the reader: becoming held may turn the index's cap into an exemption
    /// (D4), and a hold ending may let another held index grow again (every
    /// index held: nobody is exempt). With one builder there is no
    /// exemption and this does nothing.
    pub(super) fn hold(&self, queue: usize, held: bool) {
        if self.exemption.is_none() {
            return;
        }
        let Some(queue) = self.queues.get(queue) else {
            return;
        };
        if queue.held.swap(held, Ordering::Relaxed) != held {
            self.wake();
        }
    }

    /// A live batch of the first builder through its change read `read`th
    /// was granted, the builder's changes read one after another (one
    /// builder, handed every change).
    #[cfg(test)]
    pub(super) fn granted(&self, read: u64) {
        let next = self
            .queues
            .first()
            .is_some_and(|queue| queue.routed.load(Ordering::Relaxed) > read)
            .then_some(read + 1);
        self.queued(0, next);
    }

    /// Builder `queue` granted a live batch and took its documents: its
    /// oldest change still queued is the `next`th read (`None`: none). The
    /// reader may have room again.
    pub(super) fn queued(&self, queue: usize, next: Option<u64>) {
        if let Some(queue) = self.queues.get(queue) {
            queue
                .oldest
                .store(next.unwrap_or(u64::MAX), Ordering::Relaxed);
        }
        self.wake();
    }

    /// Whether the reader ended while waiting, not in the middle of a run.
    pub(super) fn ended_waiting(&self) -> bool {
        self.ended_waiting.load(Ordering::Relaxed)
    }

    /// Whether builder `queue` folds: the reader hands it nothing.
    pub(super) fn folds(&self, queue: usize) -> bool {
        self.queues
            .get(queue)
            .is_some_and(|queue| queue.folding.load(Ordering::Relaxed))
    }

    /// Builder `queue` enters or leaves the fold (§3.9 I7): its queue counts
    /// toward no bound while it folds, and leaving it, nothing it had is
    /// outstanding. Wakes the reader: the bound may have moved.
    pub(super) fn fold(&self, queue: usize, folding: bool) {
        if let Some(queue) = self.queues.get(queue) {
            queue.oldest.store(u64::MAX, Ordering::Relaxed);
            queue.folding.store(folding, Ordering::Relaxed);
            queue.folds.fetch_add(1, Ordering::Relaxed);
        }
        self.wake();
    }

    /// How many times builder `queue` entered or left the fold: unchanged
    /// across a stretch, the builder neither took a backlog nor will.
    fn folds_counted(&self, queue: usize) -> u64 {
        self.queues
            .get(queue)
            .map_or(0, |queue| queue.folds.load(Ordering::Relaxed))
    }

    /// The reader routed builder `queue` a slice from its `first`th read to
    /// its `last`th.
    fn routed(&self, queue: usize, first: u64, last: u64) {
        if let Some(queue) = self.queues.get(queue) {
            queue.oldest.fetch_min(first, Ordering::Relaxed);
            queue.routed.fetch_max(last, Ordering::Relaxed);
        }
    }

    /// The reader may have room again: a folding builder took some of its
    /// backlog, so its index waits on fewer documents.
    pub(super) fn wake(&self) {
        // Pairs with the fence in `Reader::room`: either the reader sees
        // this grant's take when it reads the lead, or this sees it waiting.
        fence(Ordering::SeqCst);
        if self.waiting.load(Ordering::Relaxed) {
            self.taken.wake();
        }
    }

    /// Whether the reader is as far ahead as it may be.
    #[cfg(test)]
    pub(super) fn reached(&self, progress: &Progress) -> bool {
        self.reached_by(progress).is_some()
    }

    /// The bound the reader is at, if any, and for a per-index bound the
    /// queue of the index at it: the first found, per index before the
    /// totals, documents before changes.
    pub(super) fn reached_by(&self, progress: &Progress) -> Option<(ReaderBound, Option<usize>)> {
        match &self.exemption {
            None => {
                if progress.most_waiting() >= self.max.per_index {
                    // One builder builds one index: its queue's.
                    return Some((ReaderBound::PerIndex, (self.queues.len() == 1).then_some(0)));
                }
                if progress.waiting() >= self.max.total {
                    return Some((ReaderBound::Total, None));
                }
            }
            Some(exemption) => {
                if let Some(bound) = self.documents_reached(progress, exemption) {
                    return Some(bound);
                }
            }
        }
        let read = progress.changes_read();
        self.queues
            .iter()
            .any(|queue| {
                // A folding queue holds nothing: entering the fold cleared
                // it, and the reader routes it nothing while it folds.
                let oldest = queue.oldest.load(Ordering::Relaxed);
                oldest != u64::MAX && read.saturating_sub(oldest - 1) >= self.max.total as u64
            })
            .then_some((ReaderBound::Changes, None))
    }
}

impl Lead {
    /// The documents bounds with exemption (§3.9 §5): each non-exempt index
    /// at `max_waiting_per_index`, the non-exempt indexes together at
    /// `max_waiting`, a frozen exempt index at the count it stopped growing
    /// at, the exempt ones together at `max_pending_documents`.
    fn documents_reached(
        &self,
        progress: &Progress,
        exemption: &Exemption,
    ) -> Option<(ReaderBound, Option<usize>)> {
        let someone_free = self.someone_free(exemption);
        let mut others = 0;
        let mut exempt = 0;
        for (slot, (queue, index)) in self.queues.iter().zip(&exemption.indexes).enumerate() {
            let waiting = progress.waiting_on(index);
            match Self::decide(queue, waiting, self.max.per_index, someone_free) {
                Exempt::Growing => exempt += waiting,
                Exempt::Frozen(ceiling) => {
                    if waiting >= ceiling.max(self.max.per_index) {
                        return Some((ReaderBound::PerIndex, Some(slot)));
                    }
                    exempt += waiting;
                }
                Exempt::No => {
                    if waiting >= self.max.per_index {
                        return Some((ReaderBound::PerIndex, Some(slot)));
                    }
                    others += waiting;
                }
            }
        }
        if others >= self.max.total {
            Some((ReaderBound::Total, None))
        } else {
            (exempt >= exemption.max_pending).then_some((ReaderBound::Pending, None))
        }
    }

    /// Whether some index is free: not held, and nothing of it waiting
    /// unacknowledged for `STUCK_AFTER` (a quiet index with nothing
    /// outstanding is free). The exemption is there so other indexes keep
    /// going: a held index grows exempt only while one is. Read only while
    /// some index is held.
    fn someone_free(&self, exemption: &Exemption) -> bool {
        !self
            .queues
            .iter()
            .any(|queue| queue.held.load(Ordering::Relaxed))
            || self
                .queues
                .iter()
                .zip(&exemption.indexes)
                .any(|(queue, index)| {
                    !queue.held.load(Ordering::Relaxed) && !exemption.outstanding.stuck(index)
                })
    }

    /// What `queue`'s index, with `waiting` documents, may do now: latched
    /// when its builder is held at the cap while some index is free, cleared
    /// below the cap; latched and not growing (its hold ended, or no index
    /// is free), frozen at the count it stopped growing at. Writes the latch
    /// and the ceiling.
    fn decide(queue: &Queue, waiting: usize, cap: usize, someone_free: bool) -> Exempt {
        let exempt = Self::deciding(queue, waiting, cap, someone_free);
        match exempt {
            Exempt::No => {
                if waiting < cap {
                    queue.ceiling.store(usize::MAX, Ordering::Relaxed);
                    queue.exempt.store(false, Ordering::Relaxed);
                }
            }
            Exempt::Growing => {
                queue.exempt.store(true, Ordering::Relaxed);
                queue.ceiling.store(usize::MAX, Ordering::Relaxed);
            }
            Exempt::Frozen(ceiling) => queue.ceiling.store(ceiling, Ordering::Relaxed),
        }
        exempt
    }

    /// [`decide`](Self::decide)'s answer, writing nothing.
    fn deciding(queue: &Queue, waiting: usize, cap: usize, someone_free: bool) -> Exempt {
        if waiting < cap {
            return Exempt::No;
        }
        if queue.held.load(Ordering::Relaxed) && someone_free {
            return Exempt::Growing;
        }
        if !queue.exempt.load(Ordering::Relaxed) {
            return Exempt::No;
        }
        match queue.ceiling.load(Ordering::Relaxed) {
            usize::MAX => Exempt::Frozen(waiting),
            ceiling => Exempt::Frozen(ceiling),
        }
    }

    /// The dispatcher's tick (1 s), with two or more builders: wake a reader
    /// waiting at its lead, so it checks its bounds again, then log each
    /// line that came due. An acknowledgement wakes nobody; this is what
    /// lets a reader stopped because no index was free read on once one is
    /// (review round 2 of #452). The lines are checked for every index and
    /// the cap, whether or not the reader is parked, the stream idle, or an
    /// earlier index over its bound (review round 3 of #452); the check
    /// writes nothing the reader reads.
    pub(super) fn tick(&self, progress: &Progress) {
        let Some(exemption) = &self.exemption else {
            return;
        };
        self.wake();
        let someone_free = self.someone_free(exemption);
        let mut exempt = 0;
        for (queue, index) in self.queues.iter().zip(&exemption.indexes) {
            let waiting = progress.waiting_on(index);
            let shown = match Self::deciding(queue, waiting, self.max.per_index, someone_free) {
                Exempt::No => Shown::Quiet,
                Exempt::Growing => Shown::Raised,
                Exempt::Frozen(_) => Shown::Frozen,
            };
            if shown != Shown::Quiet {
                exempt += waiting;
            }
            exemption.log.index(index, shown, waiting);
            exemption.states.set_exemption(
                index,
                match shown {
                    Shown::Quiet => ExemptionState::None,
                    Shown::Raised => ExemptionState::Exempt,
                    Shown::Frozen => ExemptionState::Frozen,
                },
            );
        }
        exemption.log.cap(
            exempt >= exemption.max_pending,
            exempt,
            exemption.max_pending,
        );
    }
}

/// Where a test's hook in [`Reader::room`] runs, once the lead was found
/// reached.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Check {
    /// After the first check, before the wake-up is registered.
    BeforeRegistering,
    /// After the check made once it is registered, just before waiting.
    BeforeWaiting,
}

/// How the reader ended without an error.
pub(super) struct Ended {
    /// The live stream, for the builder to close.
    pub(super) live: LiveStream,
    /// The stream ended (rather than the stop being requested).
    pub(super) stream_ended: bool,
}

/// The reader of one engine run (its stream is handed to [`reading`] apart:
/// a stream is `Send`, not `Sync`).
pub(super) struct Reader {
    pub(super) resolver: Arc<dyn DocumentBuilder>,
    pub(super) progress: Arc<Progress>,
    pub(super) observer: Arc<dyn Observer>,
    pub(super) stop: Stop,
    pub(super) batch: BatchPolicy,
    pub(super) lead: Arc<Lead>,
    /// Each builder's hand-over, in the lead's queue order, with the index it
    /// builds. With one builder it is handed every change.
    pub(super) runs: Vec<(IndexName, mpsc::UnboundedSender<Run>)>,
    /// Each builder's index's root table, in the same order
    /// ([`DocumentBuilder::root_tables`]); none known when shorter.
    pub(super) roots: Vec<Option<TableName>>,
    /// What `/status` shows of each index: which one the reader waits on.
    pub(super) states: Option<Arc<IndexStates>>,
    /// A test's look at each run just before it is handed over.
    #[cfg(test)]
    pub(super) handing: Option<Box<dyn Fn(&Run) + Send + Sync>>,
    /// A test's hook where the lead was found reached: before the wake-up
    /// is registered, and after, just before waiting.
    #[cfg(test)]
    pub(super) checked: Option<Box<dyn Fn(Check) + Send + Sync>>,
}

/// The run being read: its documents with their changes' positions and
/// read numbers, each change with when it was read, how many changes were
/// counted before the run and how many were read and not yet counted.
/// Dropped with changes still uncounted (an error, the engine run dropped),
/// it counts them read, so `changes_captured` and the read count move
/// together on every path, as `main` counted each change as it read it; as
/// read and never marked, so their replay is waited for (§3.9 D2).
struct Reading<'a> {
    progress: &'a Progress,
    /// With one builder, the run's documents.
    marks: Vec<(DocumentId, Position, u64)>,
    changes: Vec<(Position, Instant, u64)>,
    /// With several builders, each one's slice of the run not yet handed
    /// over: the changes that touched its index, with their read numbers.
    slices: Vec<Vec<(Position, Instant, u64)>>,
    /// Per slice, its index's documents not yet marked: an index's marks
    /// and its slice go together, the marks first.
    pending: Vec<Vec<(DocumentId, Position, u64)>>,
    /// Per slice, the read number of its newest change on its index's own
    /// root table.
    own: Vec<Option<u64>>,
    /// Changes to one root table whose root scope is resolved, marked and
    /// handed over, and whose rest is still to look up, oldest first. They
    /// are read and not counted; a run cut before their lookups leaves them
    /// to the next.
    rest: VecDeque<(Position, Instant, u64, ChangeEvent)>,
    /// A change taken from the stream and not resolved yet: the one that
    /// begins a run, or one to another table than `rest`'s, which waits for
    /// their lookups.
    peeked: Option<LiveChange>,
    /// The stream ended; it is not polled again.
    ended: bool,
    /// Each builder's fold count when the run's last documents were marked.
    folds: Vec<u64>,
    /// A root index's slice was handed over ahead in this run.
    ahead: bool,
    /// When the run's first change was read, and how much of the time since
    /// went out with a slice handed over ahead.
    started: Instant,
    reported: Duration,
    counted: u64,
    uncounted: usize,
    deadline: Instant,
}

impl Reading<'_> {
    /// Give up the changes not resolved whole: those owed their rest, and
    /// the one taken from the stream past them. What of them is not marked
    /// yet is dropped. They stay read and uncounted, so the guard counts
    /// them read and never marked, as a run cut by an error leaves them:
    /// nothing passes them until their replay.
    ///
    /// An index whose newest root change is given up loses the mark of it
    /// ([`Reading::own`]) even when an earlier root change stays on its
    /// slice. That slice then waits its turn in the gate's line, which
    /// costs nothing here: the builders build everything handed over
    /// before the stop ends.
    fn abandon(&mut self) {
        self.peeked = None;
        let Some(&(_, _, from, _)) = self.rest.front() else {
            return;
        };
        self.rest.clear();
        for pending in &mut self.pending {
            pending.retain(|(_, _, read)| *read < from);
        }
        for slice in &mut self.slices {
            slice.retain(|(_, _, read)| *read < from);
        }
        for own in &mut self.own {
            if own.is_some_and(|own| own >= from) {
                *own = None;
            }
        }
    }
}

impl Drop for Reading<'_> {
    fn drop(&mut self) {
        if self.uncounted > 0 {
            self.progress.read_unmarked(self.uncounted as u64);
        }
    }
}

impl Reader {
    /// Read runs until the stop or the stream's end (see the module docs).
    pub(super) async fn run(self, mut live: LiveStream) -> Result<Ended> {
        let builders = if self.runs.len() > 1 {
            self.runs.len()
        } else {
            0
        };
        let mut reading = Reading {
            progress: &self.progress,
            marks: Vec::with_capacity(self.batch.max_changes),
            counted: self.progress.changes_read(),
            changes: Vec::new(),
            slices: vec![Vec::new(); builders],
            pending: vec![Vec::new(); builders],
            own: vec![None; builders],
            rest: VecDeque::new(),
            peeked: None,
            ended: false,
            folds: vec![0; builders],
            ahead: false,
            started: Instant::now(),
            reported: Duration::ZERO,
            uncounted: 0,
            deadline: Instant::now(),
        };
        let mut handed = true;
        loop {
            // A wait before a run that keeps the last one's start is no
            // time spent resolving.
            let waiting = (!handed).then(Instant::now);
            // A stop reads nothing more: `read_run` gives up what is owed.
            let room = self.room().await;
            if reading.rest.is_empty() && reading.peeked.is_none() {
                if !room {
                    return Ok(self.end(live, false, true));
                }
                match next_live(&mut live, &self.stop).await {
                    Next::Stopped => return Ok(self.end(live, false, true)),
                    Next::Change(None) => return Ok(self.end(live, true, true)),
                    Next::Change(Some(Err(error))) => return Err(error.into()),
                    Next::Change(Some(Ok(change))) => reading.peeked = Some(change),
                }
            }
            let started = Instant::now();
            // A run that resolved no change whole reported nothing: its
            // time goes with the next one's.
            match waiting {
                None => reading.started = started,
                Some(since) => reading.started += started.duration_since(since),
            }
            reading.deadline = started + self.batch.max_delay;
            reading.changes = Vec::with_capacity(self.batch.max_changes.min(64));
            self.read_run(&mut live, &mut reading).await?;
            handed = self.hand_over(&mut reading).await;
            if reading.ended && reading.rest.is_empty() && reading.peeked.is_none() {
                return Ok(self.end(live, true, false));
            }
        }
    }

    /// The reader's end, recording on the lead whether it ended `waiting`.
    fn end(&self, live: LiveStream, stream_ended: bool, waiting: bool) -> Ended {
        self.lead.ended_waiting.store(waiting, Ordering::Relaxed);
        end(live, stream_ended)
    }

    /// Wait while the lead is reached. `false` when the stop came first.
    /// The wake-up is registered before the lead is read again, so a take
    /// between the two still wakes it. The stop is read on every poll; what
    /// wakes a reader waiting here for it is the engine run's watch
    /// ([`together`](mod@super::together)).
    ///
    /// The bound it waits at is read again on every wake: when it changes,
    /// the wait so far is reported under the bound it was, and a new one
    /// starts under the new bound, `/status`'s `pacing_reader` moving with it
    /// (review of #456). A wait that returned at its first poll stopped
    /// nothing and is not reported.
    async fn room(&self) -> bool {
        // Room now: nothing to register.
        let Some(first) = self.lead.reached_by(&self.progress) else {
            return !self.stop.is_requested();
        };
        #[cfg(test)]
        if let Some(checked) = &self.checked {
            checked(Check::BeforeRegistering);
        }
        let mut at = first;
        let mut began = Instant::now();
        let mut pacing = self.pacing(at);
        let mut waited = false;
        let room = std::future::poll_fn(|cx| {
            self.lead.taken.register(cx.waker());
            self.lead.waiting.store(true, Ordering::Relaxed);
            fence(Ordering::SeqCst);
            let reached = if self.stop.is_requested() {
                None
            } else {
                self.lead.reached_by(&self.progress)
            };
            let Some(now) = reached else {
                self.lead.waiting.store(false, Ordering::Relaxed);
                return Poll::Ready(!self.stop.is_requested());
            };
            if now != at {
                if waited {
                    self.observer
                        .on_reader_wait(at.0, self.index_at(at), began.elapsed());
                }
                drop(pacing.take());
                at = now;
                began = Instant::now();
                pacing = self.pacing(at);
            }
            #[cfg(test)]
            if let Some(checked) = &self.checked {
                checked(Check::BeforeWaiting);
            }
            waited = true;
            Poll::Pending
        })
        .await;
        if waited {
            self.observer
                .on_reader_wait(at.0, self.index_at(at), began.elapsed());
        }
        drop(pacing);
        room
    }

    /// The index of the queue a bound names, if it names one.
    fn index_at(&self, (_, queue): (ReaderBound, Option<usize>)) -> Option<&IndexName> {
        queue
            .and_then(|queue| self.runs.get(queue))
            .map(|(index, _)| index)
    }

    /// `/status`'s `pacing_reader` for the index at its cap, while the
    /// reader waits on it (slice 7).
    fn pacing(&self, at: (ReaderBound, Option<usize>)) -> Option<PacingReader<'_>> {
        self.index_at(at)
            .zip(self.states.as_ref())
            .map(|(index, states)| states.pacing_reader(index))
    }

    /// Read a run: the change that begins it, then every change the stream
    /// has ready right now, until the run is full, past its deadline, the
    /// stream would block or ended, or the stop is requested. The lookups
    /// still owed to a root table's changes ([`Reading::rest`]) come before
    /// anything more is read, one per turn, and a run cut before them
    /// leaves them to the next.
    ///
    /// A stop costs at most the lookup in flight, whichever scope it is
    /// for: it is read before every lookup, and the changes still owed
    /// theirs, and the one taken past them, are given up
    /// ([`Reading::abandon`]) and replayed on the next start.
    async fn read_run(&self, live: &mut LiveStream, reading: &mut Reading<'_>) -> Result<()> {
        let mut first = true;
        loop {
            let first = std::mem::take(&mut first);
            if self.stop.is_requested() {
                reading.abandon();
                return Ok(());
            }
            // A full run reads no clock.
            if !first && reading.changes.len() >= self.batch.max_changes {
                return Ok(());
            }
            let now = Instant::now();
            if !first && now >= reading.deadline {
                return Ok(());
            }
            if !reading.rest.is_empty() {
                self.gather(live, reading, now, None).await?;
                // The stop may have come while a root scope was looked up.
                if self.stop.is_requested() {
                    reading.abandon();
                    return Ok(());
                }
                if let Some((position, at, read, event)) = reading.rest.pop_front() {
                    self.resolve_rest(reading, (position, at, read), &event)
                        .await?;
                }
                continue;
            }
            let (position, event) = match reading.peeked.take() {
                Some(change) => change,
                None if reading.ended => return Ok(()),
                None => match live.next().now_or_never() {
                    None => return Ok(()),
                    Some(None) => {
                        reading.ended = true;
                        return Ok(());
                    }
                    Some(Some(Err(error))) => return Err(error.into()),
                    Some(Some(Ok(change))) => change,
                },
            };
            self.resolve(live, reading, position, event, now).await?;
        }
    }

    /// Resolve one change into the run: the documents it touches, each with
    /// its position.
    ///
    /// With several builders, a change to some index's root table is
    /// resolved in two steps (issue #547): the documents of the indexes
    /// rooted there first, with those of every change to the same table the
    /// stream has ready ([`gather`](Self::gather)), marked and handed to
    /// their builders at once ([`hand_roots`](Self::hand_roots)); then, a
    /// change per turn of [`read_run`](Self::read_run), every other
    /// index's, whose reverse lookups the rows' own documents no longer
    /// wait for.
    async fn resolve(
        &self,
        live: &mut LiveStream,
        reading: &mut Reading<'_>,
        position: Position,
        event: ChangeEvent,
        at: Instant,
    ) -> Result<()> {
        if !reading.slices.is_empty()
            && self
                .roots
                .iter()
                .flatten()
                .any(|root| root == event.table())
        {
            let read = self.resolve_roots(reading, position, event, at).await?;
            return self.gather(live, reading, at, Some(read)).await;
        }
        self.observer.on_change_captured();
        reading.uncounted += 1;
        let read = reading.counted + reading.uncounted as u64;
        let table = event.table();
        let affected = self
            .resolver
            .resolve(table, event.key(), event.before(), event.after())
            .await?;
        tracing::trace!(documents = affected.len(), "change resolved to documents");
        if reading.slices.is_empty() {
            reading
                .marks
                .extend(affected.into_iter().map(|id| (id, position, read)));
        } else {
            self.route(reading, affected, (position, at, read), table, false);
        }
        reading.changes.push((position, at, read));
        Ok(())
    }

    /// The first step for a change to a root table: count it read, resolve
    /// the documents of the indexes rooted at its table and put it with the
    /// changes whose rest is owed. Returns its read number.
    async fn resolve_roots(
        &self,
        reading: &mut Reading<'_>,
        position: Position,
        event: ChangeEvent,
        at: Instant,
    ) -> Result<u64> {
        self.observer.on_change_captured();
        reading.uncounted += 1;
        let read = reading.counted + reading.uncounted as u64;
        let table = event.table();
        let affected = self
            .resolver
            .resolve_scope(
                ResolveScope::Roots,
                table,
                event.key(),
                event.before(),
                event.after(),
            )
            .await?;
        tracing::trace!(
            documents = affected.len(),
            "root scope resolved to documents"
        );
        self.route(reading, affected, (position, at, read), table, true);
        reading.rest.push_back((position, at, read, event));
        Ok(read)
    }

    /// The second step: every other index's documents of a change whose
    /// root scope went ahead. The change is resolved whole after it.
    async fn resolve_rest(
        &self,
        reading: &mut Reading<'_>,
        change: (Position, Instant, u64),
        event: &ChangeEvent,
    ) -> Result<()> {
        let table = event.table();
        let affected = self
            .resolver
            .resolve_scope(
                ResolveScope::Rest,
                table,
                event.key(),
                event.before(),
                event.after(),
            )
            .await?;
        tracing::trace!(documents = affected.len(), "rest resolved to documents");
        self.route(reading, affected, change, table, false);
        reading.changes.push(change);
        Ok(())
    }

    /// Resolve the root scope of every change the stream has ready on the
    /// table whose changes are owed their rest; then, **only when the
    /// stream has nothing more ready** (or the reader holds a run's worth),
    /// mark and hand over those root documents in one slice per index: a
    /// burst on a root table is one batch for its index, and a row changed
    /// twice is built once. `since` is the read number of a change just put
    /// with them and not handed over yet.
    ///
    /// While more is ready on another table the reader is behind, and
    /// nothing goes ahead: a slice per root change would be a build, a lane
    /// item and a write per change where a run makes one of each per index.
    /// The root documents then leave at the run's cut
    /// ([`hand_over`](Self::hand_over)), which hands over every document
    /// the run holds: those of changes still owed their lookup included,
    /// so a root slice can run past the read count there too.
    ///
    /// Only the same table is resolved ahead: the rest of an owed change
    /// names no index rooted at its own table, and may name any other, so a
    /// change to another table waits ([`Reading::peeked`]) until every
    /// lookup before it answered, or its index's documents would be marked
    /// out of read order. Nothing is read once the stop is requested, and
    /// the stream is never awaited.
    async fn gather(
        &self,
        live: &mut LiveStream,
        reading: &mut Reading<'_>,
        at: Instant,
        mut since: Option<u64>,
    ) -> Result<()> {
        let mut caught_up = reading.ended;
        while reading.peeked.is_none() && !reading.ended && !self.stop.is_requested() {
            if reading.changes.len() + reading.rest.len() >= self.batch.max_changes {
                caught_up = true;
                break;
            }
            let (position, event) = match live.next().now_or_never() {
                None => {
                    caught_up = true;
                    break;
                }
                Some(None) => {
                    reading.ended = true;
                    caught_up = true;
                    break;
                }
                Some(Some(Err(error))) => return Err(error.into()),
                Some(Some(Ok(change))) => change,
            };
            let same = reading
                .rest
                .back()
                .is_some_and(|(_, _, _, owed)| owed.table() == event.table());
            if !same {
                reading.peeked = Some((position, event));
                break;
            }
            let read = self.resolve_roots(reading, position, event, at).await?;
            since.get_or_insert(read);
        }
        if let Some(since) = since.filter(|_| caught_up) {
            self.hand_roots(reading, since);
        }
        Ok(())
    }

    /// Put a change's documents with their builders' slices: each index's
    /// documents to mark, and the change on its slice. A document of an
    /// index with no builder has no lane, and nothing would publish it.
    fn route(
        &self,
        reading: &mut Reading<'_>,
        affected: Vec<DocumentId>,
        (position, at, read): (Position, Instant, u64),
        table: &TableName,
        roots_only: bool,
    ) {
        // A change's documents come grouped by index: the builder is looked
        // up once per group, not per document.
        let mut current: Option<usize> = None;
        for id in affected {
            let same = current
                .and_then(|queue| self.runs.get(queue))
                .is_some_and(|(index, _)| *index == id.index);
            if !same {
                current = self.runs.iter().position(|(index, _)| *index == id.index);
                let own = current.is_some_and(|queue| {
                    self.roots.get(queue).and_then(Option::as_ref) == Some(table)
                });
                // A root scope names only indexes rooted at the table: any
                // other index's documents come with the rest, in read order.
                if roots_only && !own {
                    current = None;
                }
                if let Some(queue) = current {
                    if let Some(slice) = reading.slices.get_mut(queue)
                        && slice.last().is_none_or(|(_, _, last)| *last != read)
                    {
                        slice.push((position, at, read));
                    }
                    if let Some(newest) = reading.own.get_mut(queue)
                        && own
                    {
                        *newest = Some(read);
                    }
                }
            }
            if let Some(pending) = current.and_then(|queue| reading.pending.get_mut(queue)) {
                pending.push((id, position, read));
            }
        }
    }

    /// Mark and hand over, ahead of the run, the slice of each index whose
    /// own root table changed in a change read `since`th or later.
    ///
    /// The slice holds every change read so far that touched the index and
    /// was not handed over, and all their documents are marked with it, in
    /// read order: every change before the ones owed their rest is resolved
    /// whole by now, and the rest of an owed change names no index rooted
    /// at its table, so nothing of the index at or before these changes is
    /// still unmarked, which is what a lane's newest position and the
    /// index's frontier are read from. No other index's documents are
    /// marked here; the read count and `routed` wait until a change is
    /// resolved whole, so no frontier, catch-up or quiet lane answers for a
    /// change whose other documents are not marked yet.
    fn hand_roots(&self, reading: &mut Reading<'_>, since: u64) {
        for at in 0..reading.slices.len() {
            let Some(own) = reading.own.get(at).copied().flatten() else {
                continue;
            };
            if own < since {
                continue;
            }
            if let Some(pending) = reading.pending.get_mut(at) {
                self.progress.mark_reads(pending.drain(..));
            }
            let changes = reading
                .slices
                .get_mut(at)
                .map(std::mem::take)
                .unwrap_or_default();
            if let Some(own) = reading.own.get_mut(at) {
                *own = None;
            }
            // A folding builder takes them with its backlog.
            let Some(&(_, _, read)) = changes.last() else {
                continue;
            };
            if self.lead.folds(at) {
                continue;
            }
            let elapsed = reading.started.elapsed();
            let resolved = elapsed.saturating_sub(reading.reported);
            reading.reported = elapsed;
            reading.ahead = true;
            self.hand(
                at,
                Run {
                    changes,
                    read,
                    resolved,
                    own: Some(own),
                },
            );
        }
    }

    /// Mark the run's documents not yet marked, count its changes resolved
    /// whole, route the last of them, then hand over what was not handed
    /// ahead (R1; routed after the marks, §3.9 D1). The documents marked
    /// include the root documents of the changes still owed their lookup,
    /// whose index's slice then ends past the count, as one handed ahead
    /// does: only that index's documents, in read order, with the count
    /// and `routed` at the last change resolved whole. When a root index's
    /// slice went ahead in this run, the rest goes once their builders had
    /// a poll (see the module docs).
    ///
    /// `false` when the run resolved no change whole: nothing is marked,
    /// counted or handed over, and what it read goes with the next run.
    async fn hand_over(&self, reading: &mut Reading<'_>) -> bool {
        let Some(&(last, _, _)) = reading.changes.last() else {
            return false;
        };
        self.progress.mark_reads(reading.marks.drain(..));
        for pending in &mut reading.pending {
            self.progress.mark_reads(pending.drain(..));
        }
        // Only what is resolved whole is counted: a change owed its rest
        // stays read and uncounted.
        let whole = reading.changes.len().min(reading.uncounted);
        reading.uncounted -= whole;
        let read = self.progress.read_changes(whole as u64);
        reading.counted = read;
        self.progress.routed(last);
        let resolved = reading
            .started
            .elapsed()
            .saturating_sub(std::mem::take(&mut reading.reported));
        let changes = std::mem::take(&mut reading.changes);
        // One builder is handed the whole run, changes that touched nothing
        // included: its batches are 6b-1b's (§3.9, 6b-1c against the code).
        if reading.slices.is_empty() {
            let run = Run {
                changes,
                read,
                resolved,
                own: None,
            };
            self.hand(0, run);
            return true;
        }
        // What is left of the run's `Resolve` goes with its first slice; a
        // run with none left reports its own.
        let mut resolved = Some(resolved);
        // A source that names its root tables and answers nothing for the
        // root scope has its root slices here: they still go first.
        let mut ahead = std::mem::take(&mut reading.ahead);
        let mut yielded = false;
        for first in [true, false] {
            for at in 0..reading.slices.len() {
                let own = reading.own.get(at).copied().flatten();
                if own.is_some() != first {
                    continue;
                }
                let Some(slice) = reading.slices.get_mut(at).filter(|slice| !slice.is_empty())
                else {
                    continue;
                };
                let changes = std::mem::take(slice);
                if !first && std::mem::take(&mut ahead) {
                    for (queue, folds) in reading.folds.iter_mut().enumerate() {
                        *folds = self.lead.folds_counted(queue);
                    }
                    polled_once().await;
                    yielded = true;
                }
                // A builder that folded during the yield took the run's
                // documents with its backlog, or will: they were marked
                // before it. Still folding or not, it gets no slice.
                let folded =
                    yielded && reading.folds.get(at).copied() != Some(self.lead.folds_counted(at));
                if folded || self.lead.folds(at) {
                    continue;
                }
                let run = Run {
                    read: changes.last().map_or(read, |(_, _, read)| *read),
                    changes,
                    resolved: resolved.take().unwrap_or_default(),
                    own,
                };
                self.hand(at, run);
                ahead |= first;
            }
        }
        reading.own.fill(None);
        if let Some(resolved) = resolved {
            self.observer.on_stage(
                crate::observer::StageTiming::new(crate::observer::Stage::Resolve, resolved)
                    .work(crate::observer::Work::Live),
            );
        }
        true
    }

    /// Hand builder `at` its slice.
    fn hand(&self, at: usize, run: Run) {
        #[cfg(test)]
        if let Some(handing) = &self.handing {
            handing(&run);
        }
        if let Some(&(_, _, first)) = run.changes.first() {
            self.lead.routed(at, first, run.read);
        }
        // A builder is gone only when the engine run ended, which drops this
        // reader with it.
        if let Some((_, runs)) = self.runs.get(at) {
            let _ = runs.send(run);
        }
    }
}

/// Pending once, woken at once: the futures of the task already woken (the
/// builders just handed a slice) are polled before the caller goes on. The
/// wake-up is the future's own, so under [`together`](mod@super::together)
/// it costs a flag, not a trip through the scheduler.
async fn polled_once() {
    let mut yielded = false;
    std::future::poll_fn(|cx| {
        if std::mem::replace(&mut yielded, true) {
            return Poll::Ready(());
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    })
    .await;
}

/// The reader's end: the stream for the builder to close, and how it ended.
/// Dropping the reader drops its channel's sender, which is what the
/// builder sees first.
fn end(live: LiveStream, stream_ended: bool) -> Ended {
    Ended { live, stream_ended }
}

/// What the live read got.
pub(super) enum Next {
    /// The stop was requested first; nothing was read.
    Stopped,
    Change(Option<source::Result<LiveChange>>),
}

/// The next live change, unless the stop is requested first: checked before
/// the stream on every poll, so a stop is never raced by a ready change. The
/// check is an atomic load and nothing is registered for the stop: the
/// engine run's watch wakes the reader when it is requested
/// ([`together`](mod@super::together)).
pub(super) async fn next_live(live: &mut LiveStream, stop: &Stop) -> Next {
    std::future::poll_fn(|cx| {
        if stop.is_requested() {
            return Poll::Ready(Next::Stopped);
        }
        live.poll_next_unpin(cx).map(Next::Change)
    })
    .await
}

/// The reader as a future for the engine run to poll beside the builder in
/// its own task (§3.8, review round 3), and the builder's handle on its end.
/// The future hands the reader's result to the handle when the reader
/// returns, then stays pending: the run ends with the builder. Nothing is
/// spawned, so dropping the run drops the reader in place (R9), and a panic
/// of the reader unwinds the run's task, as a panic of `main`'s one task did.
pub(super) fn reading(
    reader: Reader,
    live: LiveStream,
) -> (impl Future<Output = ()> + Send, ReaderEnd) {
    let (sender, receiver) = oneshot::channel();
    let reading = async move {
        // The builder may already have ended on its own error: then nobody
        // asks for the reader's end.
        let _ = sender.send(reader.run(live).await);
        std::future::pending::<()>().await;
    };
    (reading, ReaderEnd(Some(receiver)))
}

/// The builder's handle on the reader's end: the live stream to close, or
/// the reader's error.
pub(super) struct ReaderEnd(Option<oneshot::Receiver<Result<Ended>>>);

impl ReaderEnd {
    /// Wait for the reader's end. Its channel closes just before, so the
    /// builder asks only once the reader returned.
    pub(super) async fn join(&mut self) -> Result<Ended> {
        let gone = || {
            EngineError::Source(source::SourceError::Connection(
                "the live reader ended without an answer".to_owned(),
            ))
        };
        let Some(receiver) = self.0.as_mut() else {
            return Err(gone());
        };
        let ended = receiver.await;
        self.0 = None;
        ended.unwrap_or_else(|_| Err(gone()))
    }
}

mod log;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;
