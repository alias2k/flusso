//! One run of a sink engine: up to `writes` lane items written at once, over
//! every lane of the sink (one per index, ADR 0012 stage 7).
//!
//! The run keeps a **window** of delivered, unfinished items, each tagged
//! with its lane, in the order they were received: the ones waiting, and the
//! ones being written. It takes an item from a lane only to use it: while a
//! write slot is free, or, with only backfill waiting on that lane, to find a
//! live item behind it, never more than `LOOKAHEAD` waiting per lane. A
//! delivered item leaves the lane's bound and is acknowledged only once
//! written, so each sink holds at most `writes + LOOKAHEAD × lanes` delivered
//! (its backfill writes in place of `writes` where it runs more of those, below)
//! items beside its lanes' own capacity, plus one per lane waiting for its
//! lane's caught-up write, and with live traffic alone about `writes` (one more on a one-lane sink that runs more backfill writes). While there is room, the run waits on the `recv` of every lane
//! that wants more; between waits it takes what is already queued only when
//! a lane's `is_empty` says something is, and the `recv` futures are made only
//! when that wait is polled.
//!
//! **Admission.** An item starts only when no earlier unfinished item of its
//! lane shares a document with it (two lanes never share one: a document is
//! one index's), so a document is never written twice at once and a
//! later build always lands after an earlier one. Documents are compared by a
//! 64-bit hash of `(index, id)`, kept sorted per item so two items are
//! compared in one merge walk: a collision only holds an item back. An item
//! keeps the answer for each earlier item it was compared with, so a grant
//! pass walks only pairs it has not seen, however many documents wait. The
//! hashes are computed only when a comparison is needed: with nothing in
//! flight and one kind waiting, the front item is granted as it is, so a
//! sink writing one item at a time hashes nothing.
//!
//! **Selection.** Live items (they carry a position) go before backfill items,
//! on every lane, except every fourth grant both could take, which goes to
//! backfill. Among the lanes with a candidate of the chosen kind, a **small
//! lane** goes before the others in three write starts of four that both
//! wanted (#548): one with at most [`SMALL_LANE`] documents unwritten (and at
//! most half a write), counting what waits in the window and what its writes
//! out hold, so a lane with a bulk out is not small. So a one-document index
//! is not queued behind another index's backlog. Among small lanes, a front
//! item that has waited the merge wait since the sink engine took it into
//! its window (not since it was published) goes first, the oldest such, so
//! fresher items never keep passing it; with none that old, the lane with
//! the fewest documents unwritten. The other lanes take turns, so a busy
//! index never starves another, and every fourth write start a small and a
//! large lane both wanted goes to the large lane whose turn it is: with `G`
//! large lanes holding an admissible item, each starts a write within `4·G`
//! such starts (backfill beside a lane ending in sight: `16·G`, below). The count is the run's, not a lane's, one for live grants
//! and one for backfill grants (a shared one let the backfill grants take
//! every large turn), so a lone small item that meets the fourth such start
//! waits for that large write.
//! **A backfill that ends in sight goes first** (issue #666): among the
//! other lanes' backfill items, a lane with a `SnapshotComplete` that will
//! seed its index in the window (a backfill lane is read up to [`LOOKAHEAD`]
//! items ahead; a completion a stop or a new target cut seeds nothing and
//! doesn't count) has its writes out and the items before that completion
//! left to write, and the lane with the fewest such documents goes ahead of
//! the lane whose turn it is, so of several indexes backfilling together the
//! one closest to its seed is written and seeded first. Every fourth start
//! of a large lane that such a lane and the lane whose turn it was both
//! wanted goes to the lane in turn ([`TURN_EVERY`]), and the turn moves only
//! when a start went by it. So for backfill, while some large lane ends in
//! sight, each of `G` large lanes with an admissible item starts within
//! `4·G` starts of large lanes, which is within `16·G` of the starts a small
//! and a large lane both wanted; live items, and backfill with no lane
//! ending in sight, keep `4·G`.
//! Within a lane, its earliest admissible item. A `SnapshotComplete` is a barrier on its lane: once
//! everything before it on the lane is written, it seeds its index
//! ([`mark_seeded`](sink::Sink::mark_seeded)) as a flight holding one write
//! slot, and nothing after it on the lane starts until the seed returned;
//! other lanes go on writing and seeding meanwhile, so the seeds at the end
//! of a backfill run at once. A `SnapshotComplete` naming an older ticket
//! than its index's latest request (the backfill was cut short by a new
//! target) is acknowledged without seeding, and a snapshot batch naming one
//! records no walk mark. A reindex waits for the writes and seeds in flight,
//! then is staged.
//!
//! **Merging.** A write holds every admissible item of the chosen kind that
//! is ready, live with live and backfill with backfill, small lanes with
//! small lanes and the others with the others: the first item as above, then
//! the others of its class, up to the merge limit in documents (`[batch]
//! max_changes`, and the sink's [`write_limit`](sink::Sink::write_limit)),
//! never splitting an item. A write of large lanes takes them a lane at a
//! time from the first's lane on; a write of small lanes takes the oldest
//! item first, and two small items always fit. A lane with a write out
//! joins no other lane's write, and writes alone. So a burst over
//! many indexes goes out in writes of about a batch, as with one lane per
//! sink, and several small items of one lane go out together (#397); and a
//! small lane's write, which returns only when its slowest part does, never
//! carries another index's bulk (#548): the small lanes of a burst share one
//! request, not one each. A lone item on a quiet engine is written at once.
//!
//! **The merge wait.** With several lanes, a live item ready while a write
//! is out waits for the writes out to return, so it goes out in one write
//! with what else is ready rather than alone beside them (a burst over three
//! indexes is otherwise three times the requests, each refreshing). The
//! wait is bounded hard by `merge_wait` (`[batch] max_delay_ms`, 50 ms by
//! default), counted from when the item became ready and from when the
//! youngest write out was sent, whichever ends first: a write out longer
//! than the bound is not waited for, so a stalled or slow lane holds no
//! other index's writes past it. Each class waits only for writes of its own
//! (#548): a small lane's item that becomes ready while a bulk is out starts
//! at once, and so does a large lane's while a small write is out, when a
//! slot is free. A lane's item also waits for that lane's own writes out,
//! whatever class they went out as (a lane changes class with what it has
//! unwritten), so it goes out when its write returns, not beside it; that
//! holds no other lane. The class's deadline is taken from its own oldest
//! waiting item, where one hold over every lane took it from the oldest of
//! all: while a large write is out a large item can start up to one merge
//! wait later than it did then. An item still waits at most the merge wait
//! from when the sink engine took it. Backfill is never held (with a backfill
//! item waiting nothing is), nor is anything on an ordered sink, one lane, or
//! without merging. The slot cap and a quiet lane's one item still apply.
//!
//! **Backfill writes.** A run has `writes` slots for any write and may have
//! more for backfill: the engine's
//! [`backfill_writes`](SinkEngine::backfill_writes) (set for the deployment,
//! else the sink's suggestion for its destination, read when the run's
//! staging ran), never fewer than `writes`. Writes and seeds in flight never
//! pass that number, and the live writes among them never pass `writes`: a
//! live item starts only while fewer than `writes` live writes are out, on
//! its lane fewer than the lane's share of `writes`, so the slots past
//! `writes` are only ever backfill's (its writes and its seeds). A freed
//! slot still goes to a live item first, by the same every-fourth rule, so
//! a live item waits for one write to return, as with `writes` slots; with
//! `writes` live writes out, only backfill is a candidate and the contested
//! count does not move. A lane holds at most all slots but one beside other
//! lanes. With the two numbers equal (no number set and no suggestion, or an
//! ordered sink) none of this is looked at. With more backfill slots, a
//! free slot only backfill may take is worth one item of a lane, taken to
//! learn its kind while no live item of the lane waits: under live traffic
//! alone a one-lane sink so holds `writes + 1` delivered items where it
//! held `writes` (with several lanes, a lane with nothing waiting took one
//! already). A lane whose live item waits is read on for such a slot only
//! while a backfill write of it is out and no backfill item of it waits:
//! its next page is likely behind that item, and a waiting page is what
//! ends the item's merge wait, as when `writes` slots served both kinds.
//! Admission, the merge wait, small lanes, barriers and parking are the
//! same at any count.
//!
//! An item behind a `SnapshotComplete` of its lane is not
//! admissible; a lane behind a failed run's barrier, a parked lane's probe,
//! and an ordered sink write one item alone. Two items of one lane in a write
//! share no document (each is admissible against every earlier item of its
//! lane). The write takes one slot; when it returns each part is decided on
//! its own: a part whose index the sink reports blocked or missing, or whose
//! rejection its index decides `stop`, goes back in the window unacknowledged
//! and its lane parks or is staged again (below); the other parts land, move
//! their lanes' fences and are acknowledged in lane order. A write that fails
//! fails every part, blamed on all their lanes.
//!
//! **Caught up.** A live write is granted as caught up when some lane of it
//! has nothing else queued or waiting in the window. A backfill write never is
//! (issue #668): nothing vouches for an unseeded copy before its seed, which
//! refreshes it, so a page forces no refresh; whatever ends a backfill item
//! as the last thing on its lane (its write landing, a stop skipping it, a
//! completion that seeds nothing, a refusal parking the lane on it) sends
//! the lane's empty caught-up write when a live write before it was left
//! without one. A caught-up write's refresh can't cover a write in
//! flight beside it that returns later, so before the acknowledgement that
//! leaves the engine idle, a position not yet searchable gets an empty
//! caught-up write. The item waiting for it is written but not acknowledged:
//! it is redelivered if that write fails, so until then it still counts as
//! unfinished for admission, and no later item sharing a document with it
//! starts (a later build landed meanwhile would be written over by the
//! redelivered one).
//!
//! **Where a write runs.** A write of more than `POLLED_HERE` documents runs
//! on a task of its own: rendering its documents, the request and reading
//! the answer happen there, so the run goes on choosing, acknowledging and
//! reporting while up to `writes` of them work, on other threads where the
//! runtime has them. The run awaits each task as a flight, so what a write
//! returns is handled as before, on the run's task, one at a time. A run
//! that is dropped aborts its writes' tasks (each ends at its next wait); a
//! write that panics unwinds the run. A smaller write is polled by the run
//! itself, like an empty caught-up write, a seed and every other flight: its
//! work is less than a task's two hops.
//!
//! **One lane's failure parks that lane** (ADR 0012 stage 9, see `health`).
//! A `stop` refusal or a write block parks the lane: it is no longer granted,
//! takes nothing more from its lane, and its unacknowledged items hold its
//! marks, its fences and the source's resume point. Its front item is written
//! again alone (a probe) when its backoff is due, at once when a stop is
//! requested; landed, the lane opens. A missing target stages the lane's index
//! again once nothing of the lane is in flight, beside the other lanes'
//! writes, then the lane opens. A parked lane's items neither hold nor end a
//! merge wait. A parked lane stays parked across runs.
//!
//! **A detached lane** (ADR 0012 stage 10, `health`) is taken from one item
//! at a time and each item acknowledged unwritten before the next is taken,
//! decided before the item touches anything else. Its detach is a flight
//! holding no slot, started once nothing of the lane is in flight.
//!
//! **Failure.** A write that fails as a whole, or any other error of the run
//! (the lane failing to deliver or acknowledge, a seed, staging a reindex)
//! ends the run: no new item starts, the writes in flight are awaited (the
//! sink bounds each by its own timeouts and retries) and acknowledged when
//! they succeeded, then the first error is returned. Every unfinished item is released with its handle, and
//! the lane redelivers it, in lane order, to the restarted engine.
//!
//! **An ordered sink** ([`Sink::ordered`](sink::Sink::ordered), an emitting
//! one such as stdout) gets its items one write at a time, whatever `writes`
//! says, each lane in exact lane order: the next item is the live lane front
//! with the lowest position, backfill fronts taking every fourth turn when
//! live ones wait. So a reader sees each document's builds in order, and
//! each index's live changes in position order. Across indexes the order is
//! the lowest front's, not the changes' own: each index has its own builder
//! (ADR 0012 stage 8a, 6b-1c), so one index's item can reach its lane after
//! a newer change of another index's, and a change the document cap split
//! reaches a lane as several items of one position.
//!
//! **After a failed run, and on a fresh engine,** each lane the failure is
//! blamed on (every lane, for a fresh engine or a failure no lane caused)
//! writes its oldest item alone, as a barrier, and opens only once a write on
//! it landed; other lanes write freely.
//! A fresh engine counts because a previous process may have stopped on that
//! item. So a write that fails as a whole every time (a destination refusing
//! the request it makes) halts the sink after its first run: on every restart
//! of the engine nothing behind it lands, no progress resets the backoff, and
//! the lane fills. In the run that first meets it, writes already granted beside
//! it, and disjoint ones granted while it is in flight, can land;
//! confirmation stays before it. A new process writes its oldest *unconfirmed*
//! item alone: when that is an older item already written (a sibling sink
//! lags, or the confirmation never reached the source), it lands, the window
//! opens, and disjoint items past the failing one land again before it fails.
//! Nothing is lost.
//!
//! ```text
//! window   [L1 a] [B1 a,b] [L2 c] [SnapshotComplete] [L3 a]
//! writes   L1 a, L2 c        B1 waits for L1 (a); L3 waits behind the barrier
//! ```

use std::cmp::Ordering as Order;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures::FutureExt;
use futures::future::{AbortHandle, BoxFuture};
use kernel::{Envelope, IndexName, Position};
use sink::{CaughtUp, Visibility, WriteReport};
use stream::{
    AckHandle, Batch, Consumer, Delivery, ItemKey, LaneItem, LaneKey, Request, Substitute, Ticket,
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tracing::Instrument;

use super::flights::Flights;
use super::health::{HeldForSeed, LaneState, supersedes};
use super::walked::Walked;
use super::{
    Blame, IDLE_TICK, LaneHealth, ParkReason, ProbeOutcome, Reindexed, STAGE_CONCURRENCY,
    STAGING_AT_THE_STOP, SinkControl, SinkEngine, shown_id, until,
};
use crate::error::{EngineError, Result};
use crate::observer::{CommitStats, Stage, StageTiming, Work};
use crate::policy::FailurePolicy;

/// The most items the window holds waiting per lane, to find admissible
/// items behind blocked ones and live items behind backfill.
const LOOKAHEAD: usize = 32;

/// The most documents a lane may have unwritten and still be a small lane,
/// written apart from the others and, three starts in four, before them
/// (#548). On a
/// single-node OpenSearch a caught-up write of one index took the same 9 to
/// 10 ms from 1 to 32 documents, 12 ms at 64 and 16 ms at 256, and a write
/// of 13 indexes 34 to 38 ms whatever it held; at 16 a lane is a sixteenth of
/// a default write, and sixteen such lanes still fill one.
const SMALL_LANE: usize = 16;

/// Of the write starts a small and a large lane both wanted, how many until
/// one goes to a large lane.
const LARGE_EVERY: u64 = 4;

/// Of the backfill write starts a lane whose backfill ends in sight could
/// take from the lane whose turn it is, how many until one goes by the turn
/// (#666).
const TURN_EVERY: u64 = 4;

/// What a free slot may be given to at a grant.
#[derive(Clone, Copy)]
struct Open {
    /// Fewer live writes are out than the sink writes at once: a live write
    /// may start.
    live: bool,
    /// The sink runs more backfill writes than live ones, so live writes
    /// are counted apart, per lane too.
    extra: bool,
    /// Fewer writes are out than the backfill writes in use: a backfill
    /// write may start. Always so while the destination is not busy.
    backfill: bool,
}

/// When the merge wait of each class of lane ends, if it is held, and of
/// each lane held for a write of its own.
#[derive(Default)]
struct Holds {
    small: Option<Instant>,
    large: Option<Instant>,
    /// Per lane: held for its own writes out, whatever class they went out as.
    own: Vec<Option<Instant>>,
    /// Every waiting item the wait applies to is held.
    all: bool,
}

impl Holds {
    fn soonest(&self) -> Option<Instant> {
        [self.small, self.large]
            .into_iter()
            .chain(self.own.iter().copied())
            .flatten()
            .min()
    }

    fn own(&self, lane: usize) -> bool {
        self.own.get(lane).is_some_and(Option::is_some)
    }
}

/// The window indexes of the next write, and whether it is a write of small
/// lanes.
#[derive(Default)]
struct Pick {
    items: Vec<usize>,
    small: bool,
}

/// A delivered item waiting in the window.
struct Queued {
    item: Queue,
    handle: Box<dyn AckHandle>,
    /// The lane it came from, an index into the run's lanes.
    lane: usize,
    /// Its place in receive order within this run (lane order within a lane).
    seq: u64,
    /// When it was taken off the lane: a merge wait is bounded from here.
    ready_at: Instant,
}

/// One lane the run reads.
struct LaneRun {
    key: LaneKey,
    consumer: Box<dyn Consumer<LaneItem>>,
    closed: bool,
    /// The previous run failed on this lane and nothing has landed on it
    /// since: grant only its oldest item, alone.
    barrier: bool,
    /// A landing on this lane counts as progress after the last run's
    /// failure.
    counts: bool,
    live_waiting: usize,
    backfill_waiting: usize,
    /// How far its backfill has durably got, and when to record it.
    walked: Walked,
    /// Open, parked or being staged again; outlives the run (the engine
    /// keeps it).
    health: LaneState,
    /// The largest build number received in this run, noted while the lane
    /// has F9 entries (`prune_superseded`).
    newest: Option<u64>,
    /// The item a reindex left the lane holding until its index is seeded
    /// (stage 9, X2): neither written nor acknowledged meanwhile.
    held: Vec<Queued>,
    /// While the lane has F9 entries: every item of it received in this run
    /// and not acknowledged, by receive order, with its build number (none:
    /// unknown). What decides when an entry may go (the note's 14.10).
    account: Option<BTreeMap<u64, Option<u64>>>,
    /// The refusal a detach asked for is to be recorded on (ADR 0012 stage
    /// 10, R3): set at a refused probe or a due staging, taken when the
    /// detach starts once nothing of the lane is in flight.
    detach_due: Option<String>,
    /// Where reads of the index stood as its detach started, in the source's
    /// own text: recorded with the detach, and where the fence freezes (S3).
    detach_through: Option<String>,
    /// A reattach was asked for (O16): its steps run at the next turn, and
    /// its verdict goes to this reply.
    reattach_due: Option<super::Reply<super::ReattachVerdict>>,
    /// The parked lane's probe is its seed, refused for want of the slot
    /// (the seventh re-check, B-2): not granted again until this process
    /// holds it, which an opening wakes the loop for. Not a probe result.
    seed_waits_for_slot: bool,
}

impl LaneRun {
    fn waiting(&self) -> usize {
        self.live_waiting + self.backfill_waiting
    }
}

enum Queue {
    Batch { batch: Batch, documents: Documents },
    Complete { index: IndexName, ticket: Ticket },
}

/// An item's documents as admission keys, hashed on first use.
struct Documents {
    envelopes: Arc<[Envelope]>,
    hashes: OnceLock<Vec<u64>>,
    /// Which set of documents this is: a new one whenever an item's
    /// documents change, so an answer kept under it never goes stale.
    identity: u64,
    /// Whether it shares no document with other sets it was compared with,
    /// by their identity: two sets are walked once, however many grant
    /// passes ask.
    compared: Compared,
}

/// Answers of [`Documents::shares_none_with`], by the other set's identity.
type Compared = HashMap<u64, bool, BuildHasherDefault<Spread>>;

/// Two sets no larger than this together are walked on every ask: the walk
/// is cheaper than keeping its answer.
const WALKED_EVERY_TIME: usize = 16;

static NEXT_DOCUMENTS: AtomicU64 = AtomicU64::new(0);

impl Documents {
    fn new(envelopes: &Arc<[Envelope]>) -> Self {
        Self {
            envelopes: Arc::clone(envelopes),
            hashes: OnceLock::new(),
            identity: NEXT_DOCUMENTS.fetch_add(1, Ordering::Relaxed),
            compared: Compared::default(),
        }
    }

    /// The sorted, distinct hashes of the documents.
    fn hashes(&self) -> &[u64] {
        self.hashes.get_or_init(|| {
            let mut hashes: Vec<u64> = self.envelopes.iter().map(document_hash).collect();
            hashes.sort_unstable();
            hashes.dedup();
            hashes
        })
    }

    /// Whether no document is in both sets, remembered in `compared` (this
    /// set's answers, lent by the caller) under `other`'s identity.
    fn shares_none_with(&self, compared: &mut Compared, other: &Documents) -> bool {
        let (ours, theirs) = (self.hashes(), other.hashes());
        if ours.len() + theirs.len() <= WALKED_EVERY_TIME {
            return disjoint(ours, theirs);
        }
        *compared
            .entry(other.identity)
            .or_insert_with(|| disjoint(ours, theirs))
    }
}

/// A hasher for keys that are counters: one multiplication spreads them over
/// the table.
#[derive(Default)]
struct Spread(u64);

impl Hasher for Spread {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.write_u64(self.0 ^ u64::from(*byte));
        }
    }

    fn write_u64(&mut self, key: u64) {
        self.0 = key.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

/// A write in flight: one or more lane items, sent as one write.
struct Flight {
    parts: Vec<Part>,
    work: Work,
    /// When it was sent: a write out longer than the merge wait is not
    /// waited for.
    started: Instant,
    /// For a caught-up write, how many writes had returned at its grant, and
    /// the lanes it is caught up for.
    caught_up: Option<(u64, Vec<LaneKey>)>,
    /// The parked lane this write probes: its front item, alone.
    probe: Option<usize>,
    /// The fresh build the probe writes in its item's place (F5).
    substitute: Option<Box<Substituted>>,
    /// Every part came from a small lane. A small lane's item is held only
    /// for such a write, any other lane's only for the others.
    small: bool,
}

/// Why a lane parked on a seed the sink refused because the generation it
/// would retire is blocked (#479): the new one is built, the old one, the
/// destination's block, and the ways out.
fn retire_blocked_reason(new: &str, old: &str, block: &str, deletable: bool) -> String {
    let exits = if deletable {
        format!(
            "the block clears when the disk has room again (if disk usage set it); or lift \
             the block on {old}; or delete {old}, which this block allows but which takes \
             reads of this index offline until the seed's next probe adds the aliases to {new}"
        )
    } else {
        format!("lift the block on {old}")
    };
    let block = block.trim_end().trim_end_matches(';');
    format!(
        "the new generation {new} is built, but the old generation {old} can't be retired: \
         {block}; {exits}. The seed then finishes on its own"
    )
}

/// An item to acknowledge: its handle, lane, receive order and build, and
/// its documents when it was written.
struct Unacknowledged {
    handle: Box<dyn AckHandle>,
    lane: usize,
    seq: u64,
    build: Option<u64>,
    documents: Option<Documents>,
}

/// A held item to acknowledge: its handle, lane, receive order and build.
type HeldAck = (Box<dyn AckHandle>, usize, u64, Option<u64>);

/// What a write is, beside its parts: see [`Flight`]'s fields.
struct Role {
    work: Work,
    probe: Option<usize>,
    substitute: Option<Box<Substituted>>,
    small: bool,
}

/// A fresh build written in a parked item's place: its delivery, its build
/// number and its documents' ids (what it supersedes once it lands, F9).
struct Substituted {
    handle: Box<dyn AckHandle>,
    build: Option<u64>,
    ids: Vec<String>,
}

/// One lane item of a write.
struct Part {
    handle: Box<dyn AckHandle>,
    lane: usize,
    key: Option<ItemKey>,
    position: Option<Position>,
    documents: Documents,
    seq: u64,
    /// The item itself, put back in the window if its lane parks.
    batch: Batch,
    /// When it was first taken off the lane.
    ready_at: Instant,
}

impl Flight {
    fn lanes(&self) -> impl Iterator<Item = usize> + '_ {
        self.parts.iter().map(|part| part.lane)
    }
}

/// A seed in flight: a lane's `SnapshotComplete`, marking its index seeded.
struct Seeding {
    index: IndexName,
    /// The request the `SnapshotComplete` answers.
    ticket: Ticket,
    handle: Box<dyn AckHandle>,
    lane: usize,
    seq: u64,
}

/// What a flight returned.
enum Outcome {
    Write(sink::Result<WriteReport>),
    /// A seed; refused when this process held no slot right before it.
    Seed(std::result::Result<sink::Result<()>, super::slot::NotHeld>),
    Record(sink::Result<()>),
    /// A quiet lane's empty caught-up write.
    Refresh(sink::Result<WriteReport>),
    /// A lane's index staged again after its target went missing.
    /// `true`: staging found the index detached.
    Restage(Result<super::Restaged>),
    /// The retry of a reindex a lane is owed (X15).
    Reindex(Reindexed),
    /// A lane's detach, recorded by the sink (ADR 0012 stage 10, R4);
    /// refused when this process held no slot right before it.
    Detach(std::result::Result<sink::Result<sink::Recorded>, super::slot::NotHeld>),
    /// A record a failed detach may have left, deleted before the lane's
    /// probe.
    Clear(Result<()>),
    /// An owed seed (`land_owed_seeds`); refused when this process held no
    /// slot right before it.
    OwedSeed(std::result::Result<sink::Result<()>, super::slot::NotHeld>),
    /// A lane's records, read again once the slot is held (#502), as found:
    /// judged when it lands, unless given up meanwhile (its answer can be
    /// older than this process's own writes since).
    Read(sink::Result<sink::Detachment>),
    /// A lane's read given up for a newer opening, whose answer counts for
    /// nothing, or one its batch ended without answering.
    GaveUp,
    /// A read again's batch delivered every answer it had.
    BatchDone,
}

/// The read again of every lane's records after an opening (O29): each lane
/// is read in a flight of its own, so one index's slow or failed read holds
/// only its own lane (#502).
struct ReadAgain {
    /// The opening the reads count for.
    read_at: u64,
    /// The lanes still to read.
    due: Vec<usize>,
    /// Lanes whose read failed, decided once the read again ends: each
    /// restaged alone, or, when no lane's read got through, the sink's run
    /// fails (`read_again_done`).
    failed: Vec<(usize, IndexName, sink::SinkError)>,
    /// Detached lanes whose read failed: left detached and unread, not taken
    /// in again until the next opening.
    given_up: Vec<usize>,
    /// Some lane's read got through.
    read: bool,
}

/// A lane waiting for its empty caught-up write: the item whose
/// acknowledgement waits for it, if any (a run's opening caught-up write has
/// none). One flight may cover several lanes.
struct Refreshing {
    handle: Option<Box<dyn AckHandle>>,
    lane: usize,
    /// The waiting item's lane order.
    seq: Option<u64>,
    /// The waiting item's build number.
    build: Option<u64>,
    /// The waiting item's documents, when it was written: unacknowledged, it
    /// comes back if this write fails, so nothing sharing a document with
    /// it starts meanwhile.
    documents: Option<Documents>,
    oldest: bool,
    covers_below: u64,
    /// Something of the lane landed while this was out: its position may be
    /// one this write doesn't cover, so the lane is checked again on return.
    again: bool,
}

/// The most documents of a write the run polls itself, as it polls a seed:
/// past it the write runs on a task of its own. A task costs a hop to another
/// thread and back for each write, more than rendering and reading the answer
/// for a few documents does, and a sink that only buffers answers at its
/// first poll.
pub(super) const POLLED_HERE: usize = 16;

/// A write on its own task, aborted when dropped: a run that ends, by its
/// future being dropped too, leaves no write going on behind it. An aborted
/// write ends at its next wait, never mid-poll.
struct Aborted(JoinHandle<sink::Result<WriteReport>>);

impl Drop for Aborted {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Aborted {
    /// What the write returned. A write that panicked panics here, on the
    /// run's task, as when the run polled it itself.
    async fn join(mut self) -> sink::Result<WriteReport> {
        match (&mut self.0).await {
            Ok(result) => result,
            Err(error) => match error.try_into_panic() {
                Ok(panic) => std::panic::resume_unwind(panic),
                Err(_) => Err(sink::SinkError::Write(
                    "the write's task was cancelled before it returned".to_owned(),
                )),
            },
        }
    }
}

/// A flight that returned.
struct Landed {
    flight: u64,
    outcome: Outcome,
    took: Duration,
}

/// The state of one run.
pub(super) struct Run<'a> {
    engine: &'a SinkEngine,
    lanes: Vec<LaneRun>,
    window: VecDeque<Queued>,
    flights: Flights<'a, Landed>,
    flying: Vec<(u64, Flight)>,
    seeding: Vec<(u64, Seeding)>,
    /// Owed seeds in flight: the flight, the lane, the index and the ticket.
    owed_flying: Vec<(u64, usize, IndexName, Ticket)>,
    /// Backfill checkpoints in flight, by lane: they hold no write slot.
    recording: Vec<(u64, usize)>,
    /// The empty caught-up writes in flight, by flight.
    refreshing: Vec<(u64, Refreshing)>,
    /// Lanes being staged again, by flight: they hold no write slot.
    restaging: Vec<(u64, usize)>,
    /// The read again under way since the last opening, if any.
    reading_again: Option<ReadAgain>,
    /// Records reads in flight, one flight per lane waiting for its answer:
    /// flight, lane, and the opening it counts for. They hold no write slot.
    reading: Vec<(u64, usize, u64)>,
    /// The requests that answer them, one flight per read again's batch
    /// (`Records::detachments`): flight, the opening, and its abort. They
    /// hold no write slot.
    read_batches: Vec<(u64, u64, AbortHandle)>,
    /// Reads and batches given up for a newer opening, still to land. They
    /// hold no write slot.
    abandoned: Vec<u64>,
    /// The sink's substitute lane, when the stream has one: fresh builds of
    /// parked lanes' items (stage 9). Without it a refused lane writes its
    /// own item again.
    substitutes: Option<Box<dyn Consumer<Substitute>>>,
    /// Lanes whose F9 map has entries: while none has, a received item is
    /// not looked at for them.
    superseding: usize,
    /// Lanes holding an item for a reindex's seed (X2): while none does, a
    /// received item is not looked at for it.
    holding: usize,
    /// Held items settled (their index seeded), to acknowledge on the run's
    /// next step: lane, receive order, build number.
    unacknowledged_held: Vec<HeldAck>,
    /// Held items settled and not yet acknowledged, by lane and receive
    /// order, with their identity (X8).
    settling: BTreeMap<(usize, u64), (Option<ItemKey>, Option<u64>)>,
    /// Lanes parked or restaging: while none is, nothing of the parking is
    /// looked at.
    unhealthy: usize,
    /// Detached lanes: while none is, nothing received is looked at for it.
    detached: usize,
    /// Detaches in flight, by lane: they hold no write slot.
    detaching: Vec<(u64, usize)>,
    /// Records of failed detaches being cleared, by lane: no write slot.
    clearing: Vec<(u64, usize)>,
    /// Items of detached lanes taken and not yet acknowledged: each is
    /// acknowledged, unwritten, before the next delivery of its lane is
    /// taken (R6).
    discards: Vec<(Box<dyn AckHandle>, usize, u64)>,
    /// Lanes whose attach request is still to be sent (R8).
    to_attach: Vec<usize>,
    /// Some lane has a reattach asked for and not yet started (O16).
    reattaches: bool,
    /// Some lane owes a rebuild that could not begin (§6a item 2).
    rebuilds_owed: bool,
    /// The `Attached` each attaching lane waits for, taken and held at the
    /// lane's front until nothing of the lane is unacknowledged: lane,
    /// receive order, handle.
    attached: Vec<(usize, u64, Box<dyn AckHandle>)>,
    /// The stop's one probe of every parked lane was scheduled.
    stop_probed: bool,
    /// The slots in all, as settled when the run began: past the engine's
    /// `writes`, the rest are backfill's.
    backfill_slots: usize,
    /// How many of them are in use: fewer than all for a while after the
    /// destination answered busy (`easing`). Written through to the engine
    /// on every change, so a failed run's cut reaches the next run.
    eased: usize,
    /// Flights numbered below this were sent before the last cut: one of
    /// them returning busy cuts nothing more.
    cut_before: u64,
    /// The bytes of built documents one backfill write may hold, as settled
    /// when the run began: ready backfill items of one lane merge up to it.
    /// `None`: a backfill write is sized as a live one.
    bulk_bytes: Option<usize>,
    /// While live items wait for the writes out to merge: when the wait ends.
    hold_until: Option<Instant>,
    next_flight: u64,
    /// The lane-order number the next delivered item gets.
    next_seq: u64,
    /// Grants both kinds could take; every fourth goes to backfill.
    contested: u64,
    /// Live grants a small and a large lane could both take; every fourth
    /// goes to the large one.
    preferred_live: u64,
    /// The same count for backfill grants, so neither kind takes the other's
    /// large turns.
    preferred_backfill: u64,
    /// Backfill starts of a large lane that a lane ending in sight and the
    /// lane whose turn it was both wanted; every fourth goes by the turn.
    ending: u64,
    /// The lane whose turn is next among large lanes with a candidate.
    turn: usize,
    failure: Option<EngineError>,
    /// The lanes the failure is blamed on, none for one no lane caused.
    failed_lanes: Vec<usize>,
    /// Live (positioned) and backfill batches waiting in the window, over
    /// every lane.
    live_waiting: usize,
    backfill_waiting: usize,
    /// When the oldest written position becomes searchable, as the fences
    /// said when they last changed: refreshed when a position is received, a
    /// write returns or the timer fires, not on every turn.
    next_due: Option<Instant>,
    /// When the sink last had nothing in flight and nothing taken, while it
    /// still has nothing: the open idle window.
    idle_since: Option<Instant>,
}

impl<'a> Run<'a> {
    pub(super) fn new(
        engine: &'a SinkEngine,
        lanes: Vec<(LaneKey, Box<dyn Consumer<LaneItem>>)>,
    ) -> Self {
        // Read once: from here on this run is the one a failure is blamed on.
        let blame = engine.blame();
        engine.set_blame(Blame::Nobody);
        let lanes: Vec<LaneRun> = lanes
            .into_iter()
            .map(|(key, consumer)| {
                let blamed = blame.covers(&key);
                let health = engine.lane_state(&key);
                // A run starts its F9 account empty (14.10).
                let account = (!health.superseded.is_empty()).then(BTreeMap::new);
                LaneRun {
                    health,
                    barrier: blamed && !matches!(blame, Blame::Nobody),
                    counts: blamed,
                    key,
                    consumer,
                    closed: false,
                    live_waiting: 0,
                    backfill_waiting: 0,
                    walked: Walked::default(),
                    newest: None,
                    held: Vec::new(),
                    account,
                    detach_due: None,
                    detach_through: None,
                    seed_waits_for_slot: false,
                    reattach_due: None,
                }
            })
            .collect();
        let unhealthy = lanes
            .iter()
            .filter(|lane| lane.health.is_unhealthy())
            .count();
        let detached = lanes
            .iter()
            .filter(|lane| lane.health.health.is_detached())
            .count();
        let rebuilds_owed = lanes.iter().any(|run| run.health.rebuild_owed);
        // A run restarted while a lane waits for its attach asks again: the
        // builder attaches once per attempt and publishes `Attached` again
        // for one it attached already (R8).
        let to_attach = (0..lanes.len())
            .filter(|lane| {
                lanes
                    .get(*lane)
                    .is_some_and(|run| run.health.attaching.is_some())
            })
            .collect();
        // A restarted run keeps applying what the last one's substitutes
        // supersede (B2): the lanes it redelivers may hold older builds.
        let superseding = lanes
            .iter()
            .filter(|lane| !lane.health.superseded.is_empty())
            .count();
        let holding = lanes
            .iter()
            .filter(|lane| !lane.health.held_for_seed.is_empty())
            .count();
        let substitutes = engine
            .stream
            .substitutes(&engine.name)
            .ok()
            .map(|lane| lane.consumer);
        let backfill_writes = engine.backfill_writes();
        Self {
            engine,
            lanes,
            restaging: Vec::new(),
            reading_again: None,
            reading: Vec::new(),
            read_batches: Vec::new(),
            abandoned: Vec::new(),
            substitutes,
            superseding,
            holding,
            unacknowledged_held: Vec::new(),
            settling: BTreeMap::new(),
            unhealthy,
            detached,
            detaching: Vec::new(),
            clearing: Vec::new(),
            discards: Vec::new(),
            rebuilds_owed,
            to_attach,
            reattaches: false,
            attached: Vec::new(),
            stop_probed: false,
            window: VecDeque::new(),
            flights: Flights::new(),
            flying: Vec::new(),
            seeding: Vec::new(),
            owed_flying: Vec::new(),
            recording: Vec::new(),
            refreshing: Vec::new(),
            backfill_slots: backfill_writes.limit,
            eased: backfill_writes.in_use,
            cut_before: 0,
            bulk_bytes: engine.backfill_bulk().bytes,
            hold_until: None,
            next_flight: 0,
            next_seq: 0,
            contested: 0,
            preferred_live: 0,
            preferred_backfill: 0,
            ending: 0,
            turn: 0,
            failure: None,
            failed_lanes: Vec::new(),
            live_waiting: 0,
            backfill_waiting: 0,
            next_due: None,
            idle_since: Some(Instant::now()),
        }
    }

    /// Follow the lane until it closes and everything taken from it is done
    /// (`Ok`), or until a failure and the writes in flight beside it are done
    /// (`Err`).
    pub(super) async fn run(mut self, control: &mut mpsc::Receiver<SinkControl>) -> Result<()> {
        if let Err(error) = self.owe_opening_refreshes().await {
            self.fail(error, &[]);
        }
        let mut control_open = true;
        let mut idle_tick = tokio::time::interval_at(Instant::now() + IDLE_TICK, IDLE_TICK);
        idle_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // An opening wakes the run: its lanes vouch for nothing until read.
        let mut openings = self.engine.rereads.openings();
        let mut openings_open = true;
        loop {
            if self.failure.is_none()
                && let Err(error) = self.advance().await
            {
                self.fail(error, &[]);
            }
            if self.flights.is_empty() {
                if let Some(failure) = self.failure.take() {
                    let blamed: std::collections::BTreeSet<LaneKey> = self
                        .failed_lanes
                        .iter()
                        .filter_map(|lane| self.lanes.get(*lane))
                        .map(|run| run.key.clone())
                        .collect();
                    let blame = if blamed.is_empty() {
                        Blame::Everyone
                    } else {
                        Blame::Lanes(blamed)
                    };
                    self.engine.set_blame(blame);
                    return Err(failure);
                }
                if self.lanes.iter().all(|lane| lane.closed)
                    && self.window.is_empty()
                    && self.discards.is_empty()
                {
                    return Ok(());
                }
            }

            let wanting: Vec<bool> = (0..self.lanes.len())
                .map(|lane| self.lane_wants_more(lane))
                .collect();
            let room = wanting.contains(&true);
            let next_due = self.next_due;
            let hold_until = self.hold_until;
            let lane_wake = self.lane_wake(Instant::now());
            // A stop changes nothing for the loop but the backfill waiting
            // (skipped unwritten) and the parked lanes (probed at once), so it
            // is watched only while some wait.
            let engine = self.engine;
            let stop = &engine.stop;
            let watch_stop =
                (self.backfill_waiting > 0 || self.unhealthy > 0) && !stop.is_requested();
            let awaiting = self.awaits_a_substitute();
            if self.flights.is_empty() && self.window.is_empty() {
                self.idle_since.get_or_insert_with(Instant::now);
            }
            // Writing with nothing waiting and no room to take more, only a
            // write landing, a reindex arriving or a position coming due can
            // change anything: the lane, a stop and the idle tick are left
            // out of the wait, as one write at a time left them while it
            // flushed. A `select!` builds and polls every branch on every
            // turn: about a tenth of the loop's cost per lane item at one
            // change per batch.
            if !room && !watch_stop && self.window.is_empty() && !self.flights.is_empty() {
                tokio::select! {
                    // Control first: under a backlog a landed write is ready
                    // on every turn, and a reindex polled after it would wait
                    // until traffic thins. Taking one closes this arm.
                    biased;
                    message = control.recv(), if control_open && !self.engine.reindex_pending() && self.failure.is_none() => {
                        match message {
                            None => control_open = false,
                            Some(message) => self.control(message),
                        }
                    }
                    landed = self.flights.next() => {
                        if let Some(landed) = landed
                            && let Err(error) = self.landed(landed).await
                        {
                            self.fail(error, &[]);
                        }
                    }
                    () = until(next_due) => {
                        self.engine.report_searchable();
                        self.refresh_due();
                    }
                    woke = lane_event(lane_wake, &mut self.substitutes, awaiting), if lane_wake.is_some() || awaiting => {
                        if let Some(substitute) = woke
                            && let Err(error) = self.substituted(substitute).await
                        {
                            self.fail(error, &[]);
                        }
                    }
                }
                continue;
            }
            tokio::select! {
                landed = self.flights.next(), if !self.flights.is_empty() => {
                    self.close_idle();
                    if let Some(landed) = landed
                        && let Err(error) = self.landed(landed).await
                    {
                        self.fail(error, &[]);
                    }
                }
                (lane, delivery) = next_delivery(&mut self.lanes, &wanting), if room => {
                    self.close_idle();
                    match delivery {
                        Err(error) => self.fail(error.into(), &[lane]),
                        Ok(None) => {
                            if let Some(run) = self.lanes.get_mut(lane) {
                                run.closed = true;
                            }
                        }
                        Ok(Some(delivery)) => {
                            if let Err(error) = self.queue(lane, delivery) {
                                self.fail(error, &[lane]);
                            }
                        }
                    }
                }
                message = control.recv(), if control_open && !self.engine.reindex_pending() && self.failure.is_none() => {
                    self.close_idle();
                    match message {
                        None => control_open = false,
                        Some(message) => self.control(message),
                    }
                }
                () = until(next_due) => {
                    self.close_idle();
                    self.engine.report_searchable();
                    self.refresh_due();
                }
                () = until(hold_until), if hold_until.is_some() => {
                    // A failed run or a pending reindex grants nothing, so
                    // nothing else ends this hold: left set, its past instant
                    // is ready on every turn.
                    self.hold_until = None;
                    self.close_idle();
                }
                woke = lane_event(lane_wake, &mut self.substitutes, awaiting), if lane_wake.is_some() || awaiting => {
                    self.close_idle();
                    if let Some(substitute) = woke
                        && let Err(error) = self.substituted(substitute).await
                    {
                        self.fail(error, &[]);
                    }
                }
                () = stop.requested(), if watch_stop => self.close_idle(),
                opened = openings.changed(), if openings_open => {
                    openings_open = opened.is_ok();
                    self.close_idle();
                }
                _ = idle_tick.tick() => self.close_idle(),
            }
        }
    }

    /// Take what the lane has ready, skip waiting backfill on a stop, stage a
    /// reindex once nothing is in flight, and start what may start. An error
    /// here is the run's failure: the caller lets the writes in flight finish.
    async fn advance(&mut self) -> Result<()> {
        // The count of lanes not open drives the loop's fast paths: it is
        // none whenever every lane is open.
        debug_assert!(
            self.unhealthy == 0 || !self.lanes.iter().all(|run| run.health.is_open()),
            "{} lanes counted unhealthy with every lane open",
            self.unhealthy
        );
        // Another process changed the records (a read found it, here or in a
        // flight's staging): the deployment stops, with nothing more granted
        // and the lanes' reads under this stream uncounted.
        if let Some(foreign) = self.engine.foreign_error() {
            return Err(foreign);
        }
        if !self.discards.is_empty() {
            self.drain_detached().await?;
        }
        if !self.unacknowledged_held.is_empty() {
            self.acknowledge_held().await?;
        }
        // The reads after an opening start before anything of a lane is
        // taken up this turn (an `Attached`, a reattach, an owed rebuild),
        // which waits for its own lane's read.
        if self.reads_pending() {
            self.read_again().await?;
        }
        if !self.attached.is_empty() {
            self.take_attached().await?;
        }
        if self.reattaches && !self.engine.stop.is_requested() {
            self.start_reattaches().await?;
        }
        self.retry_rebuilds().await?;
        if !self.to_attach.is_empty() {
            self.send_attaches()?;
        }
        if self.reads_pending() {
            self.read_again().await?;
        }
        if !self.engine.stop.is_requested() {
            self.land_owed_seeds().await?;
        }
        if self.engine.stop.is_requested() {
            self.skip_backfill().await?;
            // A lane not open takes one item at a time: release and read
            // again until a restaging lane has nothing more ready, so the
            // drain doesn't wait a loop wake-up per item.
            loop {
                self.release_restaging_on_stop().await?;
                if !(self.unhealthy > 0 && self.wants_more() && self.fill()?) {
                    break;
                }
                self.skip_backfill().await?;
            }
            self.probe_on_stop();
            if self.holding > 0 {
                self.release_held_on_stop().await?;
            }
        }
        let pending = if self.flights.is_empty() {
            self.engine.take_pending_reindex()
        } else {
            None
        };
        if let Some(indexes) = pending.as_ref().filter(|_| self.engine.stop.is_requested()) {
            tracing::info!(?indexes, sink = %self.engine.name, "stopping: the reindex is not staged; ask again after the restart");
        } else if let Some(indexes) = pending {
            let started = Instant::now();
            let reindexed = self.engine.reindex(indexes).await;
            self.settle_reindex(reindexed).await?;
            self.engine.observer.on_stage(
                StageTiming::new(Stage::Reindex, started.elapsed()).sink(&self.engine.name),
            );
        }
        if !self.engine.reindex_pending() {
            if self.unhealthy > 0 {
                self.start_restages().await?;
                self.start_detaches().await?;
                self.start_clears().await?;
                self.ask_rebuilds().await?;
            }
            // An ordered sink first takes every lane's front, so the pick by
            // position sees an earlier item a lane held back while its write
            // was in flight.
            if self.ordered() && self.wants_more() {
                self.fill()?;
            }
            // Grant what is already waiting first, so an item just received
            // starts without another trip to the lane; read more only for a
            // slot still free, then grant what it brought.
            self.grant_once_read().await?;
            if self.wants_more() && self.fill()? {
                if self.engine.stop.is_requested() {
                    self.skip_backfill().await?;
                }
                self.grant_once_read().await?;
            }
            // A write that returned at its first poll, inside a grant, may
            // have found its target missing: stage it now, not at the next
            // wake-up.
            if self.unhealthy > 0 {
                self.start_restages().await?;
            }
        }
        if !self.discards.is_empty() {
            self.drain_detached().await?;
        }
        Ok(())
    }

    /// Report the open idle window, if any. Every arm closes it before its
    /// work runs, and the tick cuts it every [`IDLE_TICK`], so a quiet sink
    /// reads as idle in every scrape and no work is counted as idle.
    fn close_idle(&mut self) {
        if let Some(since) = self.idle_since.take() {
            self.engine.idle_until(since);
        }
    }

    /// Whether a lane's items are granted only from its front, one at a time:
    /// a lane behind the barrier of a failed run, or a parked lane's probe.
    fn in_lane_order(&self, lane: usize) -> bool {
        self.lanes
            .get(lane)
            .is_some_and(|lane| lane.barrier || !lane.health.is_open())
    }

    /// Whether some lane is granted in lane order.
    fn any_in_lane_order(&self) -> bool {
        self.unhealthy > 0 || self.lanes.iter().any(|lane| lane.barrier)
    }

    /// Whether `lane` is waiting to be staged again, or being staged.
    fn lane_restaging(&self, lane: usize) -> bool {
        self.lanes
            .get(lane)
            .is_some_and(|run| matches!(run.health.health, LaneHealth::Restaging { .. }))
    }

    /// Whether `lane` is written as usual (not parked, not being staged).
    fn lane_open(&self, lane: usize) -> bool {
        self.lanes.get(lane).is_some_and(|run| run.health.is_open())
    }

    /// Whether `lane` may be granted now: open, or parked with its probe due
    /// and nothing of it in flight.
    fn grantable(&self, lane: usize, now: Instant) -> bool {
        let Some(run) = self.lanes.get(lane) else {
            return false;
        };
        match &run.health.health {
            LaneHealth::Open => true,
            // Parked on its owed seed: the seed is the probe
            // (`land_owed_seeds`), nothing behind it is written meanwhile.
            LaneHealth::Parked {
                reason: ParkReason::SeedBlocked { .. },
                ..
            } if self.engine.owes_seed(&run.key.index) => false,
            LaneHealth::Parked { .. } => {
                run.health.due <= now
                    && run.detach_due.is_none()
                    && !run.health.detach_unsure
                    && (!run.seed_waits_for_slot || self.engine.rereads.may_erase_records())
                    && !self.lane_in_flight(lane)
            }
            _ => false,
        }
    }

    /// The next time a parked lane's probe or a restaging lane's staging comes
    /// due, if any is still ahead: a due one starts on the next pass, or once
    /// what holds it back (a write of the lane, every slot) returns.
    fn lane_wake(&self, now: Instant) -> Option<Instant> {
        if (self.unhealthy == 0 && !self.rebuilds_owed) || self.failure.is_some() {
            return None;
        }
        self.lanes
            .iter()
            .filter(|run| {
                (run.health.is_unhealthy() || run.health.rebuild_owed) && run.health.due > now
            })
            .map(|run| run.health.due)
            .min()
    }

    /// Once a stop is requested, every parked lane is probed at once: a block
    /// lifted meanwhile still drains, without waiting out the backoff.
    fn probe_on_stop(&mut self) {
        if self.stop_probed || self.unhealthy == 0 {
            return;
        }
        self.stop_probed = true;
        let now = Instant::now();
        let slot_held = self.engine.rereads.may_erase_records();
        for run in &mut self.lanes {
            // A seed that can't land before the drain ends (one waiting for
            // the slot, or an owed seed this lane parked on) is cut short, as
            // a stop cuts a backfill: its completion is acknowledged unseeded,
            // the lane's next item probes, and the next start backfills the
            // index (the eighth re-check, S-3).
            if (run.seed_waits_for_slot && !slot_held) || self.engine.owes_seed(&run.key.index) {
                run.seed_waits_for_slot = false;
                self.engine.drop_owed_seed(&run.key.index);
                self.engine.lock_skipped().insert(run.key.index.clone());
                tracing::info!(lane = %run.key, "stopping: the seed waiting on this lane can't land before the drain ends; the index stays unseeded and is backfilled on the next start");
            }
            if run.health.probe_now(now) {
                tracing::info!(lane = %run.key, "stopping: probing the parked lane once more now");
                self.engine.store_lane(&run.key, &run.health, true);
            }
        }
    }

    /// Stage again each lane whose target went missing, or that a staging
    /// left out (#471, with ensure's rules), or retry the reindex it is owed
    /// (X15), once nothing of it is in flight, as a flight holding no write
    /// slot; at most [`STAGE_CONCURRENCY`] such flights at once.
    async fn start_restages(&mut self) -> Result<()> {
        let now = Instant::now();
        // Once stopping, no lane is staged again and no owed reindex retried:
        // nothing new is staged or asked for, and their items are released
        // unapplied (`release_restaging_on_stop`).
        if self.engine.stop.is_requested() {
            return Ok(());
        }
        let due: Vec<usize> = (0..self.lanes.len())
            .filter(|lane| {
                self.lanes.get(*lane).is_some_and(|run| {
                    matches!(run.health.health, LaneHealth::Restaging { .. })
                        && run.health.due <= now
                })
            })
            .filter(|lane| !self.lane_in_flight(*lane))
            .take(STAGE_CONCURRENCY.saturating_sub(self.restaging.len()))
            .collect();
        for lane in due {
            // A restaging lane has no probe: its refusal was the missing
            // target, and a detach asked for happens instead of the staging.
            if let Some(run) = self.lanes.get_mut(lane)
                && run.health.detach_asked
            {
                if run.detach_due.is_none()
                    && let LaneHealth::Restaging { reason, .. } = &run.health.health
                {
                    run.detach_due = Some(format!("missing: {reason}"));
                }
                continue;
            }
            let Some((index, owed, unensured)) = self.lanes.get(lane).map(|run| {
                (
                    run.key.index.clone(),
                    run.health.reindex.is_some(),
                    run.health.unensured,
                )
            }) else {
                continue;
            };
            let flight = self.next_flight;
            self.next_flight += 1;
            self.restaging.push((flight, lane));
            let engine = self.engine;
            let restage = async move {
                let started = Instant::now();
                let outcome = if owed {
                    Outcome::Reindex(engine.reindex_again(&index).await)
                } else if unensured {
                    tracing::info!(%index, sink = %engine.name, "staging the index again: it could not be ensured");
                    Outcome::Restage(engine.ensure_again(&index).await)
                } else {
                    tracing::info!(%index, sink = %engine.name, "staging the index again: its target is gone");
                    Outcome::Restage(engine.restage(&index).await)
                };
                Landed {
                    flight,
                    outcome,
                    took: started.elapsed(),
                }
            };
            if let Some(landed) = self.flights.start(restage.boxed()) {
                Box::pin(self.landed(landed)).await?;
            }
        }
        Ok(())
    }

    /// The retry of an owed reindex returned (X15, X16): staged, it is the
    /// reindex, and the lane is handled as one (`reindexed`); failed again, it
    /// is tried again after its backoff, with the new reason.
    async fn reindex_returned(&mut self, flight: u64, reindexed: Reindexed) -> Result<()> {
        let Some(at) = self.restaging.iter().position(|(id, _)| *id == flight) else {
            return Ok(());
        };
        self.restaging.swap_remove(at);
        self.settle_reindex(reindexed).await
    }

    /// What a reindex staged and could not, from the control (staged inline)
    /// or an owed retry alike: each failure owed (X15), each staged index
    /// handled as a reindex (`reindexed`). Once stopping it is recorded only:
    /// the staged indexes are owed too and no lane opens; what they staged is
    /// the next start's (X19, X20).
    async fn settle_reindex(&mut self, reindexed: Reindexed) -> Result<()> {
        let Reindexed {
            staged,
            mut failed,
            detached,
            rebuilt,
            rebuild_failed,
            restart,
        } = reindexed;
        let lanes: Vec<usize> = detached
            .iter()
            .filter_map(|index| self.lanes.iter().position(|run| run.key.index == *index))
            .collect();
        for lane in lanes {
            self.adopt_detached(lane).await?;
        }
        for (index, reason) in rebuild_failed {
            self.owe_rebuild(&index, &reason);
        }
        for (index, attempts, target) in rebuilt {
            self.rebuilding(&index, attempts, target);
        }
        if !restart.is_empty() && !self.engine.stop.is_requested() {
            self.restart_rebuilds(restart).await?;
        }
        if self.engine.stop.is_requested() {
            failed.extend(
                staged
                    .into_iter()
                    .map(|index| (index, STAGING_AT_THE_STOP.to_owned())),
            );
            self.reindex_failed(failed);
            return Ok(());
        }
        self.reindex_failed(failed);
        self.reindexed(&staged).await
    }

    /// Each of `failed` could not stage its reindex (X15): its lane is owed
    /// it, `restaging` with the reason, retried after its backoff. An owed
    /// index is rebuilding for whoever asked, so its fences say so, also when
    /// its staging never started (review of #470, 5).
    fn reindex_failed(&mut self, failed: Vec<(IndexName, String)>) {
        let now = Instant::now();
        for (index, reason) in failed {
            self.engine
                .observer
                .on_index_rebuilding(&self.engine.name, &index);
            let Some(run) = self.lanes.iter_mut().find(|run| run.key.index == index) else {
                continue;
            };
            if run.health.reindex_failed(reason.clone(), now) {
                self.unhealthy += 1;
            }
            tracing::warn!(lane = %run.key, %reason, retry_in = ?run.health.due.saturating_duration_since(now), "the reindex could not stage; the lane waits for it and it is tried again");
            self.engine.store_lane(&run.key, &run.health, true);
        }
    }

    /// A lane's staging returned: staged, the lane opens and its items are
    /// written again; failed, it is tried again after its backoff. Either
    /// way, how far the lane's walk got in a missing target means nothing in
    /// the new one; a lane a staging left out keeps its walk (#471).
    fn restage_returned(&mut self, flight: u64, result: Result<super::Restaged>) -> Option<usize> {
        let at = self.restaging.iter().position(|(id, _)| *id == flight)?;
        let (_, lane) = self.restaging.swap_remove(at);
        let now = Instant::now();
        let run = self.lanes.get_mut(lane)?;
        // The staging found the index detached: the lane is taken as such,
        // never reopened. Its own answer decides, not the shared state, which
        // the run may have stored over meanwhile (review m4).
        match result {
            Ok(super::Restaged::Detached) => return Some(lane),
            // What the records ask waits for the slot (B-1): the lane stays
            // restaging, its items held, and is staged again after its
            // backoff; each staging reads the records again.
            Ok(super::Restaged::WaitsForSlot) => {
                run.health.restage_failed(now);
                tracing::warn!(lane = %run.key, retry_in = ?run.health.due.saturating_duration_since(now), "the records ask for a demotion or a detach, which waits until this process holds the slot; the lane stays restaging, nothing of it dropped");
                self.engine.store_lane(&run.key, &run.health, false);
                return None;
            }
            _ => {}
        }
        let restaged = result.as_ref().ok().copied();
        let result = result.map(|_| ());
        if !run.health.unensured {
            run.walked.reset();
        }
        let key = run.key.clone();
        match result {
            // Once stopping the lane stays restaging, its items released
            // unapplied: the next start stages it (X19).
            Ok(()) if self.engine.stop.is_requested() => {}
            Ok(()) => {
                if let Some(down) = run.health.reopen(now) {
                    self.unhealthy = self.unhealthy.saturating_sub(1);
                    tracing::info!(lane = %run.key, after = ?down, "the index is staged again; the lane is open");
                    self.engine.store_lane(&run.key, &run.health, true);
                }
            }
            Err(error) => {
                run.health.restage_failed(now);
                tracing::warn!(lane = %run.key, %error, retry_in = ?run.health.due.saturating_duration_since(now), "could not stage the index again; trying again later");
                self.engine.store_lane(&run.key, &run.health, false);
            }
        }
        if let Some(restaged) = restaged {
            self.engine
                .report_restaged(&key.index, restaged, &run.health.health);
        }
        None
    }

    /// An ordered sink: one write at a time over every lane.
    fn ordered(&self) -> bool {
        self.engine.sink.ordered()
    }

    /// The slots any write may hold, and the most live writes at once.
    fn slots(&self) -> usize {
        if self.ordered() {
            1
        } else {
            self.engine.writes
        }
    }

    /// The slots in all. Live writes never hold more than
    /// [`slots`](Self::slots) of them, so the ones past it are backfill's
    /// (its writes and its seeds).
    fn backfill_slots(&self) -> usize {
        self.backfill_slots.max(self.slots())
    }

    /// The writes that may be out before another backfill write starts: all
    /// the slots, or fewer for a while after the destination answered busy,
    /// never fewer than a live write may hold.
    fn eased_slots(&self) -> usize {
        self.eased.clamp(self.slots(), self.backfill_slots())
    }

    /// A write returned: one that was busy cuts the backfill writes in use
    /// (once per wave of writes: one sent before the last cut tells nothing
    /// of the number in use since), and one that was not brings them back
    /// over time. Not once stopping: nothing more starts then.
    fn ease(&mut self, flight: u64, result: &sink::Result<WriteReport>) {
        if self.backfill_slots() <= self.slots() || self.engine.stop.is_requested() {
            return;
        }
        let busy = match result {
            Ok(report) => report.busy > 0,
            Err(sink::SinkError::Busy(_)) => true,
            Err(_) => return,
        };
        let cuts = busy && flight >= self.cut_before;
        if cuts {
            self.cut_before = self.next_flight;
        }
        self.eased = self.engine.ease(busy, cuts);
    }

    /// The live writes in flight.
    fn live_writing(&self) -> usize {
        self.flying
            .iter()
            .filter(|(_, flight)| flight.work == Work::Live)
            .count()
    }

    /// The live writes of `lane` in flight.
    fn lane_live_writes(&self, lane: usize) -> usize {
        self.flying
            .iter()
            .filter(|(_, flight)| flight.work == Work::Live)
            .filter(|(_, flight)| flight.lanes().any(|at| at == lane))
            .count()
    }

    /// Whether any lane wants another item.
    fn wants_more(&self) -> bool {
        (0..self.lanes.len()).any(|lane| self.lane_wants_more(lane))
    }

    /// Whether to take another item from `lane`. Only to use it: while a write
    /// slot is free (everything waiting is blocked, or nothing waits), or,
    /// with only backfill waiting on the lane, to find a live item behind it,
    /// up to [`LOOKAHEAD`] items waiting on the lane. A delivered item leaves
    /// the lane's bound and is acknowledged only once written, so reading
    /// ahead of the writes holds memory and delays its release for nothing.
    fn lane_wants_more(&self, lane: usize) -> bool {
        let Some(run) = self.lanes.get(lane) else {
            return false;
        };
        if run.closed || self.failure.is_some() {
            return false;
        }
        // A detached lane is always taken from, one item at a time: a send
        // blocked on it completes, and each discard is acknowledged before
        // the next is taken (R6).
        if self.detached > 0 && run.health.health.is_detached() {
            return !self.discards.iter().any(|(_, at, _)| *at == lane)
                && !self.attached.iter().any(|(at, _, _)| *at == lane);
        }
        if run.barrier || !run.health.is_open() || self.ordered() {
            // Once stopping, a restaging lane is released as it is read, even
            // while its staging is still out (X19).
            let released = self.engine.stop.is_requested() && self.lane_restaging(lane);
            return run.waiting() == 0 && (released || !self.lane_in_flight(lane));
        }
        // With several lanes, a lane with nothing waiting always takes one
        // item, so a quiet index's next change is seen by live-first and the
        // lanes' turns while a busy one keeps every slot: at most one more
        // delivered item per lane.
        if self.lanes.len() > 1 && run.waiting() == 0 {
            return true;
        }
        let writing = self.writing();
        if run.waiting() >= LOOKAHEAD {
            return false;
        }
        if writing < self.slots() {
            return true;
        }
        // A slot past `writes` is worth one item to learn its kind: a live
        // item may take it while fewer than `writes` live writes are out,
        // whatever the backfill writes in use.
        if run.live_waiting == 0 {
            return run.backfill_waiting > 0 || writing < self.backfill_slots();
        }
        let backfill_slot = writing < self.eased_slots();
        // A live item waits and no backfill item does. While the lane's
        // backfill is being written its next page is likely behind that
        // item: read on for the slot, or the live item sits out a merge
        // wait that a waiting page ends (with `writes` slots alone the page
        // was read, the slot being free for either kind).
        backfill_slot && run.backfill_waiting == 0 && self.lane_backfill_writing(lane)
    }

    /// Whether a backfill write of `lane` is in flight.
    fn lane_backfill_writing(&self, lane: usize) -> bool {
        self.flying
            .iter()
            .filter(|(_, flight)| flight.work == Work::Backfill)
            .any(|(_, flight)| flight.lanes().any(|at| at == lane))
    }

    /// Whether a write, the seed, a checkpoint or a staging of `lane` is in
    /// flight.
    fn lane_in_flight(&self, lane: usize) -> bool {
        self.flying
            .iter()
            .any(|(_, flight)| flight.lanes().any(|at| at == lane))
            || self.lane_seeding(lane)
            || self.recording.iter().any(|(_, at)| *at == lane)
            || self.refreshing.iter().any(|(_, at)| at.lane == lane)
            || self.restaging.iter().any(|(_, at)| *at == lane)
            || self.detaching.iter().any(|(_, at)| *at == lane)
            || self.clearing.iter().any(|(_, at)| *at == lane)
            || self.owed_flying.iter().any(|(_, at, ..)| *at == lane)
            || self.lane_reading(lane)
    }

    /// Whether `lane`'s records read is in flight.
    fn lane_reading(&self, lane: usize) -> bool {
        self.reading.iter().any(|(_, at, _)| *at == lane)
    }

    /// Whether a flight that writes `lane`'s records is out: a read of them
    /// starts only once it returned, so a read never begins on a state from
    /// before this process's own write. One that starts while the read is
    /// out, a backfill's checkpoint, is harmless: the read is judged by who
    /// wrote the records (`known`), and a checkpoint keeps the stamp.
    fn records_in_flight(&self, lane: usize) -> bool {
        self.lane_seeding(lane)
            || self.recording.iter().any(|(_, at)| *at == lane)
            || self.restaging.iter().any(|(_, at)| *at == lane)
            || self.detaching.iter().any(|(_, at)| *at == lane)
            || self.clearing.iter().any(|(_, at)| *at == lane)
            || self.owed_flying.iter().any(|(_, at, ..)| *at == lane)
    }

    /// The flights holding a write slot: writes and seeds, not checkpoints;
    /// a quiet lane's caught-up write only for an ordered sink, which writes
    /// one thing at a time.
    fn writing(&self) -> usize {
        let refreshes = if self.ordered() {
            0
        } else {
            self.refresh_flights()
        };
        self.flights.len()
            - self.recording.len()
            - self.restaging.len()
            - self.detaching.len()
            - self.clearing.len()
            - self.reading.len()
            - self.read_batches.len()
            - self.abandoned.len()
            - refreshes
    }

    /// The caught-up write flights out: one may cover several lanes.
    fn refresh_flights(&self) -> usize {
        let mut flights: Vec<u64> = self.refreshing.iter().map(|(flight, _)| *flight).collect();
        flights.sort_unstable();
        flights.dedup();
        flights.len()
    }

    /// Whether `lane`'s seed is in flight: nothing after it on the lane
    /// starts until it returned.
    fn lane_seeding(&self, lane: usize) -> bool {
        self.seeding.iter().any(|(_, seeding)| seeding.lane == lane)
    }

    /// The writes (and the seed) of `lane` in flight: the slots it holds.
    fn lane_writes(&self, lane: usize) -> usize {
        self.flying
            .iter()
            .filter(|(_, flight)| flight.lanes().any(|at| at == lane))
            .count()
            + self
                .seeding
                .iter()
                .filter(|(_, seeding)| seeding.lane == lane)
                .count()
    }

    /// The most slots one lane may hold: with several lanes and several
    /// slots, all but one, so an index whose writes never return can't take
    /// every slot from its siblings. One slot, or one lane, can't be shared.
    fn lane_cap(&self) -> usize {
        self.cap_of(self.backfill_slots())
    }

    /// The most live writes one lane may have out: its share of the slots a
    /// live write may hold.
    fn lane_live_cap(&self) -> usize {
        self.cap_of(self.slots())
    }

    fn cap_of(&self, slots: usize) -> usize {
        if self.lanes.len() > 1 && slots > 1 {
            slots - 1
        } else {
            slots
        }
    }

    /// The parts of `lane` being written.
    fn parts_in_flight(&self, lane: usize) -> impl Iterator<Item = &Part> {
        self.flying
            .iter()
            .flat_map(|(_, flight)| &flight.parts)
            .filter(move |part| part.lane == lane)
    }

    /// The most documents one write may hold: the engine's own limit, and the
    /// sink's, whichever is lower.
    fn merge_limit(&self) -> usize {
        self.engine
            .sink
            .write_limit()
            .map_or(self.engine.write_documents, |limit| {
                limit.min(self.engine.write_documents)
            })
            .max(1)
    }

    /// Take whatever the lanes have ready, while it is wanted, the lanes in
    /// turn; whether it took anything.
    fn fill(&mut self) -> Result<bool> {
        let mut took = false;
        for lane in 0..self.lanes.len() {
            took |= self.fill_lane(lane)?;
        }
        Ok(took)
    }

    /// Take what `lane` has ready, while it is wanted; whether it took
    /// anything.
    fn fill_lane(&mut self, lane: usize) -> Result<bool> {
        let mut took = false;
        // `is_empty` is a cheap look at the lane; a `recv` future is made
        // only when something waits to be taken.
        while self.lane_wants_more(lane)
            && self
                .lanes
                .get(lane)
                .is_some_and(|run| !run.consumer.is_empty())
        {
            let Some(run) = self.lanes.get_mut(lane) else {
                break;
            };
            match run.consumer.recv().now_or_never() {
                None => break,
                Some(delivery) => match delivery {
                    Err(error) => return Err(error.into()),
                    Ok(None) => run.closed = true,
                    Ok(Some(delivery)) => {
                        self.queue(lane, delivery)?;
                        took = true;
                    }
                },
            }
        }
        Ok(took)
    }

    /// Acknowledge every discard, and take and acknowledge what the detached
    /// lanes have ready, until none is pending: a pending discard leaves its
    /// lane out of the run's wait, so one left there would wait for the
    /// run's next wake-up (review B1). Each is still acknowledged before the
    /// next item of its lane is taken. At most [`LOOKAHEAD`] rounds a call,
    /// ending with none pending, so a producer as fast as the loop never
    /// keeps it from the other lanes: the lane, wanted again, wakes the run.
    async fn drain_detached(&mut self) -> Result<()> {
        for _ in 0..LOOKAHEAD {
            if self.discards.is_empty() {
                return Ok(());
            }
            self.acknowledge_discards().await?;
            for lane in 0..self.lanes.len() {
                if self.lane_detached(lane) {
                    self.fill_lane(lane)?;
                }
            }
        }
        self.acknowledge_discards().await
    }

    /// Take a delivered item into the window. A live item (it carries a
    /// position) must carry its key: without one it could be neither marked
    /// in the progress nor fenced, and a later item's mark would cover it, so
    /// it fails the run, left unacknowledged.
    fn queue(&mut self, lane: usize, delivery: Delivery<LaneItem>) -> Result<()> {
        self.close_idle();
        let (item, handle) = delivery.into_parts();
        // An `Attached` is the attach's boundary (R8): the one the lane waits
        // for is held at its front until nothing of the lane is
        // unacknowledged; any other is acknowledged and dropped (an older
        // attempt, or one on a lane already open).
        if let LaneItem::Attached { attempt } = &item {
            let waited = self.lanes.get(lane).is_some_and(|run| {
                run.health.health.is_detached() && run.health.attaching == Some(*attempt)
            });
            let seq = self.next_seq;
            self.next_seq += 1;
            if waited {
                self.attached.push((lane, seq, handle));
            } else {
                self.discards.push((handle, lane, seq));
            }
            return Ok(());
        }
        // Decided before anything else looks at the item: a detached lane's
        // item enters no fence, account or walk (R6).
        if self.detached > 0 && self.lane_detached(lane) {
            drop(item);
            let seq = self.next_seq;
            self.next_seq += 1;
            self.discards.push((handle, lane, seq));
            return Ok(());
        }
        let item = match item {
            LaneItem::Batch(batch) => {
                if batch.position.is_some() && batch.key.is_none() {
                    let lane = self
                        .lanes
                        .get(lane)
                        .map_or_else(String::new, |run| run.key.to_string());
                    return Err(EngineError::UnkeyedLiveItem(lane));
                }
                if let Some(key) = batch.key
                    && let Some(position) = batch.position
                    && let Some(run) = self.lanes.get(lane)
                {
                    let mut fences = self.engine.lock_fences();
                    fences.received(&run.key, key, position);
                    self.next_due = fences.next_due();
                }
                let batch = if self.superseding > 0 {
                    self.past_superseded(lane, batch)
                } else {
                    batch
                };
                let documents = Documents::new(&batch.envelopes);
                Queue::Batch { batch, documents }
            }
            LaneItem::SnapshotComplete { index, ticket } => Queue::Complete { index, ticket },
            LaneItem::Attached { .. } => return Ok(()),
        };
        let seq = self.next_seq;
        self.next_seq += 1;
        // Received: into its lane's F9 account (14.10), while it keeps one.
        if self.superseding > 0
            && let Queue::Batch { batch, .. } = &item
            && let Some(run) = self.lanes.get_mut(lane)
            && let Some(account) = run.account.as_mut()
        {
            account.insert(seq, batch.build);
            run.newest = run.newest.max(batch.build);
        }
        if let Queue::Complete { .. } = &item
            && let Some(run) = self.lanes.get_mut(lane)
        {
            run.walked.boundary(seq);
        }
        if let Queue::Batch { batch, .. } = &item
            && batch.position.is_none()
            && let Some(run) = self.lanes.get_mut(lane)
        {
            // A page of a backfill cut short counts in the walk's order but
            // marks nothing: its walk is not the one filling this target.
            let mark = if self.engine.answers(&run.key.index, batch.ticket) {
                batch.walked.clone()
            } else {
                None
            };
            run.walked.received(seq, mark, batch.ticket, Instant::now());
        }
        if self.holding > 0
            && let Queue::Batch { batch, .. } = &item
            && let Some(run) = self.lanes.get(lane)
            && let Some(held) = run
                .health
                .held_for_seed
                .iter()
                .find(|held| held.key == batch.key && held.build == batch.build)
                .copied()
        {
            // The item a reindex left the lane holding, redelivered (X7):
            // held again, or, its index seeded since, acknowledged unwritten.
            let queued = Queued {
                item,
                handle,
                lane,
                seq,
                ready_at: Instant::now(),
            };
            if held.seeded {
                self.settle_held(lane, queued, true);
            } else if let Some(run) = self.lanes.get_mut(lane) {
                run.held.push(queued);
            }
            return Ok(());
        }
        self.count(lane, &item, 1);
        self.window.push_back(Queued {
            item,
            handle,
            lane,
            seq,
            ready_at: Instant::now(),
        });
        Ok(())
    }

    /// Once a stop is requested, backfill items still waiting are
    /// acknowledged unwritten and their index left unseeded: the backfill was
    /// abandoned and runs again on the next start.
    async fn skip_backfill(&mut self) -> Result<()> {
        let mut index = 0;
        while index < self.window.len() {
            let skip = matches!(
                self.window.get(index),
                Some(Queued { item: Queue::Batch { batch, .. }, .. }) if batch.position.is_none()
            );
            if !skip {
                index += 1;
                continue;
            }
            let Some(Queued {
                item: Queue::Batch { batch, .. },
                handle,
                lane,
                seq,
                ..
            }) = self.take_from_window(index)
            else {
                continue;
            };
            self.engine
                .lock_skipped()
                .extend(batch.envelopes.iter().map(|e| e.index.clone()));
            if let Some(run) = self.lanes.get_mut(lane) {
                run.walked.hold(seq);
            }
            let oldest = self.is_oldest(lane, seq);
            // The item was what kept a live write before it from being
            // caught up, and it forces no refresh now either.
            let wants = self.owed_behind_backfill(lane);
            self.acknowledge(handle, lane, seq, batch.build, oldest, wants)
                .await?;
        }
        Ok(())
    }

    /// Start writes while there is a free slot and an admissible item, and
    /// run a lane's `SnapshotComplete` once it is the oldest thing unfinished
    /// on its lane.
    async fn grant(&mut self) -> Result<()> {
        let slots = self.slots();
        let all = self.backfill_slots();
        // A write handled at its first poll may have failed the run: from
        // then on nothing new starts.
        while self.failure.is_none() {
            let writing = self.writing();
            if writing >= all {
                return Ok(());
            }
            let open = Open {
                live: all == slots || self.live_writing() < slots,
                extra: all > slots,
                backfill: writing < self.eased_slots(),
            };
            if let Some(at) = self.runnable_complete() {
                if let Some(Queued {
                    item: Queue::Complete { index, ticket },
                    handle,
                    lane,
                    seq,
                    ..
                }) = self.take_from_window(at)
                {
                    // On a parked lane this is a refused seed's probe: its walk
                    // ended at the first try, and nothing behind it landed since.
                    if self.lane_open(lane)
                        && let Some(run) = self.lanes.get_mut(lane)
                    {
                        run.walked.ended(seq, Instant::now());
                    }
                    if self.engine.cut_short(&index) || self.engine.superseded(&index, ticket) {
                        // No seed refreshes what the lane wrote.
                        let wants = self.owed_behind_backfill(lane);
                        self.acknowledge(handle, lane, seq, None, true, wants)
                            .await?;
                        continue;
                    }
                    if !self.lane_open(lane)
                        && let Some(run) = self.lanes.get_mut(lane)
                    {
                        run.health.probes += 1;
                        tracing::info!(lane = %run.key, probe = run.health.probes, "probing the parked lane: its seed, again");
                    }
                    if let Some(landed) = self.seed(index, ticket, handle, lane, seq) {
                        self.landed(landed).await?;
                    }
                }
                continue;
            }
            // Neither kind may start; an item in lane order (a failed run's
            // barrier, a parked lane's probe) still may, whatever its kind.
            if !open.live && !open.backfill && !self.any_in_lane_order() {
                return Ok(());
            }
            let holds = self.merge_holds(Instant::now());
            self.hold_until = holds.soonest();
            if holds.all {
                return Ok(());
            }
            let Pick {
                items: mut picked,
                small,
            } = self.pick(holds, open);
            if picked.is_empty() {
                return Ok(());
            }
            // Taken from the back, so the earlier indexes stay where they are;
            // then put back in window (lane) order.
            picked.sort_unstable_by(|a, b| b.cmp(a));
            let mut parts = Vec::with_capacity(picked.len());
            let mut envelopes = Vec::with_capacity(picked.len());
            for at in picked {
                if let Some(Queued {
                    item: Queue::Batch { batch, documents },
                    handle,
                    lane,
                    seq,
                    ready_at,
                }) = self.take_from_window(at)
                {
                    envelopes.push(Arc::clone(&batch.envelopes));
                    parts.push(Part {
                        handle,
                        lane,
                        key: batch.key,
                        position: batch.position,
                        documents,
                        seq,
                        batch,
                        ready_at,
                    });
                }
            }
            parts.reverse();
            envelopes.reverse();
            let Some(first) = parts.first() else {
                return Ok(());
            };
            let work = work_of(first.position);
            let probe = Some(first.lane).filter(|lane| !self.lane_open(*lane));
            if let Some(lane) = probe
                && let Some(run) = self.lanes.get_mut(lane)
            {
                // The item itself is the probe: a fresh build still awaited
                // is no longer (it would come too late, F15), and the ask
                // already counted this probe.
                if run.health.rebuild.take().is_none() {
                    run.health.probes += 1;
                }
                if run.health.probes > 1 {
                    tracing::info!(lane = %run.key, probe = run.health.probes, "probing the parked lane again: its front item, alone");
                }
            }
            // Caught up for each lane of a live write with nothing else queued
            // or waiting: as with one item per write, that lane's position need
            // not wait out a refresh. Only those lanes' indexes are refreshed.
            // A backfill part never is: nothing vouches for its documents
            // before the seed, which refreshes them itself.
            let mut caught_up: Vec<usize> = parts
                .iter()
                .filter(|part| part.position.is_some())
                .map(|part| part.lane)
                .filter(|lane| {
                    !self.window.iter().any(|queued| queued.lane == *lane)
                        && self
                            .lanes
                            .get(*lane)
                            .is_some_and(|run| run.consumer.is_empty())
                })
                .collect();
            caught_up.dedup();
            let role = Role {
                work,
                probe,
                substitute: None,
                small,
            };
            if let Some(landed) = self.launch(parts, envelopes, caught_up, role) {
                self.landed(landed).await?;
            }
        }
        Ok(())
    }

    /// How long the live items waiting are held for the writes out, so they go
    /// out merged with what else is ready once those return. Only while every
    /// waiting item is live (backfill is never held), on a merging, unordered
    /// sink with several lanes, and only for a write out shorter than the
    /// merge wait: a stalled or slow write is not waited for. A small lane's
    /// items are held only for a write of small lanes, the others only for
    /// the other writes, and any lane's for its own writes out, whatever
    /// class they went out as. A hold ends when its oldest waiting item has waited the merge
    /// wait, or when every write it waits for reaches that age, whichever
    /// comes first; a write returning ends it sooner, when nothing younger
    /// is out.
    fn merge_holds(&self, now: Instant) -> Holds {
        let bound = self.engine.merge_wait;
        if bound.is_zero()
            || self.lanes.len() < 2
            || self.flying.is_empty()
            || self.ordered()
            || self.merge_limit() < 2
        {
            return Holds::default();
        }
        if self.unhealthy == 0 {
            if self.backfill_waiting > 0 || self.live_waiting == 0 {
                return Holds::default();
            }
        } else if (0..self.lanes.len())
            .any(|lane| !self.lane_open(lane) && self.grantable(lane, now))
        {
            // A parked lane's items wait for its probe, not for a merge: they
            // neither hold nor end a hold, and a due probe is never held.
            return Holds::default();
        }
        let small = self.small_lanes();
        let mut oldest_small: Option<Instant> = None;
        let mut oldest_large: Option<Instant> = None;
        let mut oldest_of: Vec<Option<Instant>> = vec![None; self.lanes.len()];
        for queued in &self.window {
            if self.unhealthy > 0 && !self.lane_open(queued.lane) {
                continue;
            }
            match &queued.item {
                Queue::Batch { batch, .. } if batch.position.is_none() => return Holds::default(),
                Queue::Batch { .. } => {
                    let oldest = if small.get(queued.lane).copied().unwrap_or(false) {
                        &mut oldest_small
                    } else {
                        &mut oldest_large
                    };
                    *oldest = Some(oldest.map_or(queued.ready_at, |at| at.min(queued.ready_at)));
                    if let Some(oldest) = oldest_of.get_mut(queued.lane) {
                        *oldest =
                            Some(oldest.map_or(queued.ready_at, |at| at.min(queued.ready_at)));
                    }
                }
                Queue::Complete { .. } => {}
            }
        }
        let within = |oldest_ready: Option<Instant>, youngest_write: Option<Instant>| {
            let until = oldest_ready?.min(youngest_write?) + bound;
            (now < until).then_some(until)
        };
        let until = |oldest_ready: Option<Instant>, small: bool| {
            let youngest_write = self
                .flying
                .iter()
                .filter(|(_, flight)| flight.small == small)
                .map(|(_, flight)| flight.started)
                .max();
            within(oldest_ready, youngest_write)
        };
        let own: Vec<Option<Instant>> = oldest_of
            .iter()
            .enumerate()
            .map(|(lane, oldest_ready)| {
                let youngest_write = self
                    .flying
                    .iter()
                    .filter(|(_, flight)| flight.lanes().any(|at| at == lane))
                    .map(|(_, flight)| flight.started)
                    .max();
                within(*oldest_ready, youngest_write)
            })
            .collect();
        let holds = Holds {
            small: until(oldest_small, true),
            large: until(oldest_large, false),
            own,
            all: false,
        };
        let held = |lane: usize| {
            holds.own(lane)
                || if small.get(lane).copied().unwrap_or(false) {
                    holds.small.is_some()
                } else {
                    holds.large.is_some()
                }
        };
        let all = oldest_of.iter().any(Option::is_some)
            && oldest_of
                .iter()
                .enumerate()
                .all(|(lane, oldest)| oldest.is_none() || held(lane));
        Holds { all, ..holds }
    }

    /// The documents each lane has unwritten: waiting in the window, and in
    /// its writes that are out.
    fn unwritten_documents(&self) -> Vec<usize> {
        let mut unwritten = vec![0usize; self.lanes.len()];
        for queued in &self.window {
            if let (Queue::Batch { batch, .. }, Some(documents)) =
                (&queued.item, unwritten.get_mut(queued.lane))
            {
                *documents += batch.envelopes.len();
            }
        }
        for part in self.flying.iter().flat_map(|(_, flight)| &flight.parts) {
            if let Some(documents) = unwritten.get_mut(part.lane) {
                *documents += part.batch.envelopes.len();
            }
        }
        unwritten
    }

    /// Per lane, the documents it has left to write before its seed, for a
    /// lane whose backfill ends in sight: a `SnapshotComplete` that will
    /// seed its index is in the window. What is left is the lane's writes
    /// out and its items before that completion; what the lane read behind
    /// it is not. One pass over the window.
    fn ending_in_sight(&self) -> Vec<Option<usize>> {
        let mut before = vec![0usize; self.lanes.len()];
        for part in self.flying.iter().flat_map(|(_, flight)| &flight.parts) {
            if let Some(documents) = before.get_mut(part.lane) {
                *documents += part.batch.envelopes.len();
            }
        }
        let mut ends = vec![None; self.lanes.len()];
        for queued in &self.window {
            let (Some(end), Some(documents)) =
                (ends.get_mut(queued.lane), before.get_mut(queued.lane))
            else {
                continue;
            };
            if end.is_some() {
                continue;
            }
            match &queued.item {
                Queue::Batch { batch, .. } => *documents += batch.envelopes.len(),
                Queue::Complete { index, ticket } if self.engine.seeds(index, *ticket) => {
                    *end = Some(*documents);
                }
                Queue::Complete { .. } => {}
            }
        }
        ends
    }

    /// The most documents a small lane has unwritten: [`SMALL_LANE`], and
    /// half a write, so two small items always fit in one.
    fn small_most(&self) -> usize {
        SMALL_LANE.min(self.merge_limit() / 2)
    }

    /// Which lanes are small: few documents unwritten. A lane with a bulk
    /// out is not: its next item could not be reported before that bulk
    /// lands, and a write beside it would cost the lane a refresh of its own.
    fn small_lanes(&self) -> Vec<bool> {
        let most = self.small_most();
        self.unwritten_documents()
            .into_iter()
            .map(|documents| documents <= most)
            .collect()
    }

    /// The window index of a `SnapshotComplete` with nothing before it on its
    /// lane, waiting or in flight.
    fn runnable_complete(&self) -> Option<usize> {
        let now = Instant::now();
        let mut seen: Vec<usize> = Vec::new();
        for (at, queued) in self.window.iter().enumerate() {
            if seen.contains(&queued.lane) {
                continue;
            }
            seen.push(queued.lane);
            // A lane being staged again holds its completion: the staging
            // decides whether the backfill it ends was cut. A parked lane's
            // runs once nothing is in front of it and its probe is due: a seed
            // refused by a blocked old generation (#479) parks the lane on its
            // completion, which is its probe.
            if matches!(queued.item, Queue::Complete { .. })
                && !self.lane_restaging(queued.lane)
                && !self.lane_in_flight(queued.lane)
                && self.grantable(queued.lane, now)
                && !(self.reads_pending() && self.unread(queued.lane))
            {
                return Some(at);
            }
        }
        None
    }

    /// The window indexes of the next write, in window order, if one item is
    /// admissible: the item lanes' turns and live-first choose, then every
    /// other admissible item of the same kind that fits, lanes in turn, up to
    /// the merge limit in documents: a small lane first and only with small
    /// lanes, the others in turn and only with each other. Merging takes what
    /// is ready and not held by `holds`. An ordered sink, and a lane behind a
    /// failed run's barrier, write one item alone.
    fn pick(&mut self, holds: Holds, open: Open) -> Pick {
        // One lane, nothing in flight, one kind waiting: no contest, no turn
        // to take, so the front is the pick. Unless another item could join it
        // in the write, nothing needs hashing, as with one item per write.
        let reads_pending = self.reads_pending();
        if self.lanes.len() == 1
            && self.unhealthy == 0
            && !(reads_pending && self.unread(0))
            && self.flying.is_empty()
            && self.seeding.is_empty()
            && self.refreshing.is_empty()
            && !(self.live_waiting > 0 && self.backfill_waiting > 0)
            && matches!(
                self.window.front(),
                Some(Queued {
                    item: Queue::Batch { .. },
                    ..
                })
            )
            && !self.could_join_the_front()
        {
            return Pick {
                items: vec![0],
                small: false,
            };
        }
        // Every admissible live and backfill item of each lane, in window
        // order. Two lanes never share a document, so only a lane's own earlier
        // items and writes count; an item admissible here shares no document
        // with any earlier item of its lane, admissible ones included, so
        // admissible items of one lane can go out together.
        let lanes = self.lanes.len();
        let mut live: Vec<Vec<usize>> = vec![Vec::new(); lanes];
        let mut backfill: Vec<Vec<usize>> = vec![Vec::new(); lanes];
        // A seeding lane starts nothing, nor does a lane holding its share of
        // the slots.
        let cap = self.lane_cap();
        let now = Instant::now();
        let mut blocked: Vec<bool> = (0..lanes)
            .map(|lane| {
                self.lane_seeding(lane)
                    || self.lane_writes(lane) >= cap
                    || (self.unhealthy > 0 && !self.grantable(lane, now))
                    || (reads_pending && self.unread(lane))
            })
            .collect();
        // With slots only backfill takes, live writes keep their own count:
        // over the sink, and per lane.
        let live_closed: Vec<bool> = if !open.live {
            vec![true; lanes]
        } else if open.extra {
            let cap = self.lane_live_cap();
            (0..lanes)
                .map(|lane| self.lane_live_writes(lane) >= cap)
                .collect()
        } else {
            Vec::new()
        };
        // While the destination is busy backfill writes keep a count of
        // their own, below the slots in all: over the sink, and per lane, so
        // one lane whose writes never return can't hold every one of them.
        let eased = self.eased_slots();
        let backfill_closed: Vec<bool> = if !open.backfill {
            vec![true; lanes]
        } else if eased < self.backfill_slots() {
            let cap = self.cap_of(eased);
            (0..lanes)
                .map(|lane| self.lane_writes(lane) >= cap)
                .collect()
        } else {
            Vec::new()
        };
        // Each lane's batches before the one looked at, and its parts being
        // written: what an item must share no document with.
        let mut earlier: Vec<Vec<usize>> = vec![Vec::new(); lanes];
        let mut written: Vec<Vec<&Documents>> = vec![Vec::new(); lanes];
        for part in self.flying.iter().flat_map(|(_, flight)| &flight.parts) {
            if let Some(parts) = written.get_mut(part.lane) {
                parts.push(&part.documents);
            }
        }
        // Written, but unacknowledged until its caught-up write returns: it
        // comes back if that fails, and must not find a later build landed.
        for (_, refreshing) in &self.refreshing {
            if let (Some(documents), Some(parts)) =
                (&refreshing.documents, written.get_mut(refreshing.lane))
            {
                parts.push(documents);
            }
        }
        let ordered = self.engine.sink.ordered();
        for at in 0..self.window.len() {
            let Some(queued) = self.window.get(at) else {
                break;
            };
            let lane = queued.lane;
            if blocked.get(lane).copied().unwrap_or(true) {
                continue;
            }
            let Queue::Batch { batch, .. } = &queued.item else {
                // A `SnapshotComplete` waits for what is before it on its
                // lane, and nothing after it on the lane starts.
                if let Some(flag) = blocked.get_mut(lane) {
                    *flag = true;
                }
                continue;
            };
            let live_item = batch.position.is_some();
            let lane_order = ordered || self.in_lane_order(lane);
            let admissible = if lane_order {
                // Only the lane's front, alone.
                !self.lane_in_flight(lane)
            } else {
                let mut compared = match self.window.get_mut(at) {
                    Some(Queued {
                        item: Queue::Batch { documents, .. },
                        ..
                    }) => std::mem::take(&mut documents.compared),
                    _ => Compared::default(),
                };
                let admissible = match self.window.get(at) {
                    Some(Queued {
                        item: Queue::Batch { documents, .. },
                        ..
                    }) => {
                        written.get(lane).is_none_or(|parts| {
                            parts
                                .iter()
                                .all(|part| documents.shares_none_with(&mut compared, part))
                        }) && earlier.get(lane).is_none_or(|before| {
                            before.iter().all(|before| match self.window.get(*before) {
                                Some(Queued {
                                    item:
                                        Queue::Batch {
                                            documents: other, ..
                                        },
                                    ..
                                }) => documents.shares_none_with(&mut compared, other),
                                _ => true,
                            })
                        })
                    }
                    _ => false,
                };
                if let Some(Queued {
                    item: Queue::Batch { documents, .. },
                    ..
                }) = self.window.get_mut(at)
                {
                    documents.compared = compared;
                }
                admissible
            };
            // An item in lane order takes any slot: nothing of its lane moves
            // until it lands.
            let closed = if live_item {
                live_closed.get(lane).copied().unwrap_or(false)
            } else {
                !lane_order && backfill_closed.get(lane).copied().unwrap_or(false)
            };
            if admissible && !closed {
                let list = if live_item {
                    live.get_mut(lane)
                } else {
                    backfill.get_mut(lane)
                };
                if let Some(list) = list {
                    list.push(at);
                }
            }
            if lane_order {
                if let Some(flag) = blocked.get_mut(lane) {
                    *flag = true;
                }
                continue;
            }
            if let Some(before) = earlier.get_mut(lane) {
                before.push(at);
            }
        }
        drop(written);
        let any_live = live.iter().any(|list| !list.is_empty());
        let any_backfill = backfill.iter().any(|list| !list.is_empty());
        let of_backfill = match (any_live, any_backfill) {
            (true, true) => {
                self.contested += 1;
                self.contested.is_multiple_of(4)
            }
            (true, false) => false,
            (false, true) => true,
            (false, false) => return Pick::default(),
        };
        let candidates = if of_backfill { &backfill } else { &live };
        let unwritten = self.unwritten_documents();
        let most = self.small_most();
        let is_small = |lane: usize| {
            unwritten
                .get(lane)
                .is_some_and(|documents| *documents <= most)
        };
        let free = |lane: usize| {
            !holds.own(lane)
                && if is_small(lane) {
                    holds.small.is_none()
                } else {
                    holds.large.is_none()
                }
        };
        let front = |lane: usize| {
            candidates
                .get(lane)
                .and_then(|list| list.first())
                .copied()
                .filter(|_| free(lane))
        };
        let ends = if of_backfill && !ordered {
            self.ending_in_sight()
        } else {
            Vec::new()
        };
        // Whether the large lane picked is the one whose turn it was.
        let mut by_turn = true;
        // Whether a lane ending in sight and the lane in turn both wanted
        // the start.
        let mut contested = false;
        let first = if ordered {
            // The live front with the lowest position; a backfill front in
            // lane order.
            candidates
                .iter()
                .filter_map(|list| list.first())
                .copied()
                .min_by_key(|at| match self.window.get(*at) {
                    Some(Queued {
                        item: Queue::Batch { batch, .. },
                        seq,
                        ..
                    }) => (batch.position.map(|p| p.seq), *seq),
                    _ => (None, u64::MAX),
                })
        } else {
            // Among the small lanes, the oldest front item that has waited
            // the merge wait, so fresher items of lanes with fewer documents
            // can't keep passing it; with none, the front of the lane with
            // the fewest documents unwritten. Among the others lanes take
            // turns: the first with a candidate at or after the one whose
            // turn it is.
            let now = Instant::now();
            let wait = self.engine.merge_wait;
            let small_fronts = || (0..lanes).filter(|lane| is_small(*lane)).filter_map(front);
            let waited = small_fronts()
                .filter(|at| {
                    self.window
                        .get(*at)
                        .is_some_and(|queued| queued.ready_at + wait <= now)
                })
                .min();
            let small = waited.or_else(|| {
                small_fronts().min_by_key(|at| {
                    let lane = self.window.get(*at).map(|queued| queued.lane);
                    let documents = lane.and_then(|lane| unwritten.get(lane)).copied();
                    (documents.unwrap_or(0), *at)
                })
            });
            let turn = self.turn;
            let in_turn = (0..lanes)
                .map(|offset| (turn + offset) % lanes)
                .filter(|lane| !is_small(*lane))
                .find_map(front);
            // The backfill lane closest to its seed.
            let ending = ends
                .iter()
                .enumerate()
                .filter(|(lane, _)| !is_small(*lane))
                .filter_map(|(lane, left)| Some(((*left)?, front(lane)?)))
                .min()
                .map(|(_, at)| at);
            let large = match (ending, in_turn) {
                (Some(ending), Some(in_turn)) if ending != in_turn => {
                    contested = true;
                    if (self.ending + 1).is_multiple_of(TURN_EVERY) {
                        Some(in_turn)
                    } else {
                        by_turn = false;
                        Some(ending)
                    }
                }
                (_, in_turn) => in_turn,
            };
            match (small, large) {
                (Some(small), Some(large)) => {
                    let preferred = if of_backfill {
                        &mut self.preferred_backfill
                    } else {
                        &mut self.preferred_live
                    };
                    *preferred += 1;
                    if preferred.is_multiple_of(LARGE_EVERY) {
                        Some(large)
                    } else {
                        Some(small)
                    }
                }
                (small, large) => small.or(large),
            }
        };
        let Some(first) = first else {
            return Pick::default();
        };
        let Some(first_lane) = self.window.get(first).map(|queued| queued.lane) else {
            return Pick::default();
        };
        let small = is_small(first_lane);
        if !small && contested {
            self.ending += 1;
        }
        if !small && by_turn {
            self.turn = (first_lane + 1) % lanes.max(1);
        }
        if ordered || self.in_lane_order(first_lane) {
            return Pick {
                items: vec![first],
                small,
            };
        }
        let limit = self.merge_limit();
        let size = |at: usize| match self.window.get(at) {
            Some(Queued {
                item: Queue::Batch { batch, .. },
                ..
            }) => batch.envelopes.len(),
            _ => 0,
        };
        let mut picked = vec![first];
        let mut documents = size(first);
        // The other candidates of the first's class, one item per lane per
        // round, each lane in window order: large lanes a lane at a time from
        // the first's on, small lanes the one with the oldest item first. A
        // write is as slow as its slowest part, so lanes merge only while
        // none of them has a write out (it may be stuck): a lane with one
        // writes alone, several of its own items at most.
        let alone = self.lane_writes(first_lane) > 0;
        let mut others: Vec<usize> = (1..lanes)
            .map(|offset| (first_lane + offset) % lanes)
            .filter(|lane| !alone && is_small(*lane) == small && free(*lane))
            .filter(|lane| self.lane_writes(*lane) == 0)
            .collect();
        if small {
            others.sort_by_key(|lane| front(*lane));
        }
        let mut queues: Vec<std::collections::VecDeque<usize>> = std::iter::once(first_lane)
            .chain(others)
            .filter(|lane| !self.in_lane_order(*lane))
            .filter_map(|lane| candidates.get(lane))
            .map(|list| list.iter().copied().filter(|at| *at != first).collect())
            .collect();
        while documents < limit && queues.iter().any(|queue| !queue.is_empty()) {
            for queue in &mut queues {
                let Some(at) = queue.pop_front() else {
                    continue;
                };
                let more = size(at);
                if documents + more <= limit {
                    documents += more;
                    picked.push(at);
                }
            }
        }
        drop(queues);
        if of_backfill && !small {
            let own = candidates.get(first_lane).map_or(&[][..], Vec::as_slice);
            self.fill_backfill_bulk(first_lane, own, &mut picked, documents);
        }
        Pick {
            items: picked,
            small,
        }
    }

    /// Past the live limit, more of `lane`'s ready backfill items for the
    /// write `picked` starts, up to the backfill write size in bytes of
    /// built documents (issue #665): a request costs the destination about
    /// the same whatever it holds, so pages that wait anyway go out together.
    /// `own` is the lane's admissible backfill items in window order, which
    /// share no document; `documents` what `picked` holds.
    ///
    /// Only a write of this lane alone grows: lanes keep their turns and
    /// their own failures. Items are added in window order up to the first
    /// that doesn't fit: the bytes (an item that names no size ends it), the
    /// sink's own documents per write, and the lane's share, its ready items
    /// over the slots it could still take, so as many writes start as with
    /// one item each and items merge only when more are ready than slots.
    fn fill_backfill_bulk(
        &self,
        lane: usize,
        own: &[usize],
        picked: &mut Vec<usize>,
        mut documents: usize,
    ) {
        let Some(target) = self.bulk_bytes else {
            return;
        };
        let item = |at: usize| match self.window.get(at) {
            Some(Queued {
                item: Queue::Batch { batch, .. },
                lane: of,
                ..
            }) if *of == lane => Some(batch),
            _ => None,
        };
        let mut bytes = 0usize;
        for at in picked.iter() {
            let Some(size) = item(*at).and_then(|batch| batch.hold.bytes()) else {
                return;
            };
            bytes = bytes.saturating_add(size);
        }
        let eased = self.eased_slots();
        let free = eased
            .saturating_sub(self.writing())
            .min(self.cap_of(eased).saturating_sub(self.lane_writes(lane)))
            .max(1);
        let share = own.len().div_ceil(free);
        let most = self.engine.sink.write_limit().unwrap_or(usize::MAX);
        for at in own {
            if picked.len() >= share {
                return;
            }
            if picked.contains(at) {
                continue;
            }
            let Some(batch) = item(*at) else {
                return;
            };
            let Some(size) = batch.hold.bytes() else {
                return;
            };
            let (grown, held) = (
                bytes.saturating_add(size),
                documents.saturating_add(batch.envelopes.len()),
            );
            if grown > target || held > most {
                return;
            }
            (bytes, documents) = (grown, held);
            picked.push(*at);
        }
    }

    /// Whether another waiting item could join the front item in one write:
    /// merging is on for its lane, and some item before the lane's first
    /// `SnapshotComplete` is small enough to fit beside it, or the front is a
    /// backfill item with more pages behind it than backfill writes may run.
    fn could_join_the_front(&self) -> bool {
        let Some(Queued {
            item: Queue::Batch { batch, .. },
            lane,
            ..
        }) = self.window.front()
        else {
            return false;
        };
        if self.ordered() || self.in_lane_order(*lane) {
            return false;
        }
        // A backfill front shares a write past the live limit once more of
        // its lane's pages wait than writes could take one each.
        if batch.position.is_none()
            && self.bulk_bytes.is_some()
            && self
                .window
                .iter()
                .take_while(|queued| matches!(queued.item, Queue::Batch { .. }))
                .count()
                > self.eased_slots()
        {
            return true;
        }
        let room = self.merge_limit().saturating_sub(batch.envelopes.len());
        room > 0
            && self
                .window
                .iter()
                .skip(1)
                .take_while(|queued| matches!(queued.item, Queue::Batch { .. }))
                .any(|queued| match &queued.item {
                    Queue::Batch { batch, .. } => batch.envelopes.len() <= room,
                    Queue::Complete { .. } => false,
                })
    }

    fn launch(
        &mut self,
        parts: Vec<Part>,
        envelopes: Vec<Arc<[Envelope]>>,
        caught_up: Vec<usize>,
        role: Role,
    ) -> Option<Landed> {
        let flight = self.next_flight;
        self.next_flight += 1;
        let lanes: Vec<LaneKey> = caught_up
            .iter()
            .filter_map(|lane| self.lanes.get(*lane))
            .map(|run| run.key.clone())
            .collect();
        let indexes: Vec<IndexName> = lanes.iter().map(|lane| lane.index.clone()).collect();
        let caught_up = !lanes.is_empty();
        let covers_below = caught_up.then(|| (self.engine.lock_fences().returned(), lanes));
        self.flying.push((
            flight,
            Flight {
                parts,
                work: role.work,
                started: Instant::now(),
                caught_up: covers_below,
                probe: role.probe,
                substitute: role.substitute,
                small: role.small,
            },
        ));
        let sink = self.engine.sink.clone();
        let documents: usize = envelopes.iter().map(|part| part.len()).sum();
        let span = tracing::debug_span!(
            "sink.write",
            envelopes = documents,
            parts = envelopes.len(),
            caught_up
        );
        let started = Instant::now();
        let write = async move {
            let slices: Vec<&[Envelope]> = envelopes.iter().map(|part| &part[..]).collect();
            let scope = if indexes.is_empty() {
                CaughtUp::No
            } else {
                CaughtUp::Indexes(&indexes)
            };
            sink.write_parts(&slices, scope).await
        };
        let landed = move |result| Landed {
            flight,
            outcome: Outcome::Write(result),
            took: started.elapsed(),
        };
        if documents <= self.engine.polled_here {
            // A disabled span still costs an enter and exit per poll.
            let write: BoxFuture<'static, sink::Result<WriteReport>> = if span.is_disabled() {
                write.boxed()
            } else {
                write.instrument(span).boxed()
            };
            return self
                .flights
                .start(async move { landed(write.await) }.boxed());
        }
        // A task starts outside the run's span, which names the sink in
        // whatever the write logs.
        let span = if span.is_disabled() {
            tracing::Span::current()
        } else {
            span
        };
        let task = Aborted(tokio::spawn(write.instrument(span)));
        self.flights
            .start(async move { landed(task.join().await) }.boxed())
    }

    /// Seed `index` as a flight holding one write slot, its lane blocked
    /// until it returns. Like a write, it starts now, and one that completes
    /// on its first poll is handed back.
    fn seed(
        &mut self,
        index: IndexName,
        ticket: Ticket,
        handle: Box<dyn AckHandle>,
        lane: usize,
        seq: u64,
    ) -> Option<Landed> {
        let flight = self.next_flight;
        self.next_flight += 1;
        let erasing = self.engine.erasing();
        let marking = index.clone();
        self.seeding.push((
            flight,
            Seeding {
                index,
                ticket,
                handle,
                lane,
                seq,
            },
        ));
        let seed = async move {
            let started = Instant::now();
            let result = erasing.mark_seeded(&marking).await;
            Landed {
                flight,
                outcome: Outcome::Seed(result),
                took: started.elapsed(),
            }
        };
        self.flights.start(seed.boxed())
    }

    /// Land each owed seed that may (the sixth re-check, S-1): this process
    /// holds the slot, the lane's records were read under the current
    /// stream, and the lane is open with nothing in flight. A seed whose
    /// backfill was cut since waits for the backfill asked in its place.
    async fn land_owed_seeds(&mut self) -> Result<()> {
        let owed = self.engine.owed_seeds();
        if owed.is_empty() || !self.engine.rereads.may_erase_records() {
            return Ok(());
        }
        let now = Instant::now();
        for (index, ticket, due) in owed {
            if due > now || self.owed_flying.iter().any(|(_, _, at, _)| *at == index) {
                continue;
            }
            let Some(lane) = self.lanes.iter().position(|run| run.key.index == index) else {
                continue;
            };
            // The seed's gate reads records read under an earlier stream
            // again first (`slot`'s `held_fresh`), so it never stands on a
            // read from before the opening held. A lane parked on this seed
            // (#479's blocked old generation) is probed by it, on the lane's
            // backoff.
            let ready = self.lanes.get(lane).is_some_and(|run| {
                run.health.is_open()
                    || (matches!(
                        run.health.health,
                        LaneHealth::Parked {
                            reason: ParkReason::SeedBlocked { .. },
                            ..
                        }
                    ) && run.health.due <= now)
            });
            if !ready
                || self.lane_in_flight(lane)
                || self.waits_for_its_read(lane)
                || !self.engine.answers(&index, Some(ticket))
            {
                continue;
            }
            self.owed_seed(index, ticket, lane).await?;
        }
        Ok(())
    }

    /// Seed `index` as an owed seed, a flight blocking its lane until it
    /// returns.
    async fn owed_seed(&mut self, index: IndexName, ticket: Ticket, lane: usize) -> Result<()> {
        let flight = self.next_flight;
        self.next_flight += 1;
        let erasing = self.engine.erasing();
        let marking = index.clone();
        self.owed_flying.push((flight, lane, index, ticket));
        let seed = async move {
            let started = Instant::now();
            let result = erasing.mark_seeded(&marking).await;
            Landed {
                flight,
                outcome: Outcome::OwedSeed(result),
                took: started.elapsed(),
            }
        };
        if let Some(landed) = self.flights.start(seed.boxed()) {
            Box::pin(self.landed(landed)).await?;
        }
        Ok(())
    }

    /// An owed seed returned. Refused again for want of the slot, it stays
    /// owed; landed, the index is seeded; a target changed since stages the
    /// lane again (which cuts the backfill and asks it again); any other
    /// failure tries it again after a wait.
    async fn owed_seed_returned(
        &mut self,
        flight: u64,
        result: std::result::Result<sink::Result<()>, super::slot::NotHeld>,
        took: Duration,
    ) -> Result<()> {
        let Some(at) = self.owed_flying.iter().position(|(id, ..)| *id == flight) else {
            return Ok(());
        };
        let (_, lane, index, ticket) = self.owed_flying.swap_remove(at);
        match result {
            Err(refused) => {
                tracing::debug!(%index, %refused, "the owed seed waits");
            }
            Ok(Ok(())) => {
                self.engine.drop_owed_seed(&index);
                self.engine.seeded(&index, ticket, took);
                if !self.lane_open(lane) {
                    self.probed(lane, ProbeOutcome::Landed);
                }
                if let Some(run) = self.lanes.get_mut(lane)
                    && run.health.rebuilding.take().is_some()
                {
                    run.health.rebuild_target = None;
                    tracing::info!(lane = %run.key, "the rebuild is seeded: the index is current again");
                    self.engine.store_lane(&run.key, &run.health, false);
                }
                if self.holding > 0 && !self.engine.is_outstanding(&index) {
                    self.release_held(lane).await?;
                }
            }
            Ok(Err(sink::SinkError::TargetChanged(reason))) => {
                self.engine.drop_owed_seed(&index);
                self.hold(lane, Held::Missing(reason), false);
            }
            // The old generation is blocked (#479): the lane parks on the
            // owed seed, which is its probe, as a seed's completion is, so
            // `/status` says why the index stays backfilling (m-3).
            Ok(Err(sink::SinkError::RetireBlocked {
                new,
                old,
                block,
                deletable,
            })) => {
                let probe = !self.lane_open(lane);
                self.hold(
                    lane,
                    Held::SeedBlocked(retire_blocked_reason(&new, &old, &block, deletable)),
                    probe,
                );
            }
            Ok(Err(error)) => {
                tracing::warn!(%index, sink = %self.engine.name, %error, "the owed seed failed; trying again later");
                self.engine.owed_seed_later(&index);
            }
        }
        Ok(())
    }

    /// A seed returned: once it succeeded the index is seeded and its
    /// `SnapshotComplete` acknowledged; a failed one fails the run blamed on
    /// its lane, and the lane hands the `SnapshotComplete` back.
    async fn seed_returned(
        &mut self,
        flight: u64,
        result: std::result::Result<sink::Result<()>, super::slot::NotHeld>,
        took: Duration,
    ) -> Result<()> {
        let Some(at) = self.seeding.iter().position(|(id, _)| *id == flight) else {
            return Ok(());
        };
        let (_, seeding) = self.seeding.swap_remove(at);
        if let Some(run) = self.lanes.get_mut(seeding.lane) {
            run.seed_waits_for_slot = false;
        }
        // O29: a seed writes the marker whole, erasing whatever record
        // another process wrote since: refused while this process holds no
        // slot (`slot`). A parked lane's seed is its probe: the refusal is no
        // probe result, and the seed waits out of the grant until the slot is
        // held (B-2: put back still due, it was granted again in the same
        // poll, without end). An open lane's is owed: its documents are
        // written, and it lands once the slot is held (`land_owed_seeds`).
        let result = match result {
            Ok(result) => result,
            Err(refused) => {
                tracing::debug!(index = %seeding.index, %refused, "the seed waits");
                let lane = seeding.lane;
                if !self.lane_open(lane) {
                    self.put_back_complete(seeding);
                    if let Some(run) = self.lanes.get_mut(lane) {
                        run.seed_waits_for_slot = true;
                    }
                    return Ok(());
                }
                self.engine.owe_seed(&seeding.index, seeding.ticket);
                let oldest = self.is_oldest(lane, seeding.seq);
                return self
                    .acknowledge(seeding.handle, lane, seeding.seq, None, oldest, None)
                    .await;
            }
        };
        match result {
            Ok(()) => {}
            // The target is not the one staged: the lane is staged again,
            // which cuts the backfill, and the `SnapshotComplete` waits for
            // it, seeding nothing.
            Err(sink::SinkError::TargetChanged(reason)) => {
                let lane = seeding.lane;
                self.put_back_complete(seeding);
                self.hold(lane, Held::Missing(reason), false);
                return Ok(());
            }
            // The new generation is built but the old one can't be retired
            // (#479): the lane parks on its completion, whose seed is the
            // probe. Once stopping it is acknowledged unseeded instead, as a
            // cut backfill's is, so the drain ends and the next start seeds.
            Err(sink::SinkError::RetireBlocked {
                new,
                old,
                block,
                deletable,
            }) => {
                let lane = seeding.lane;
                if self.engine.stop.is_requested() {
                    tracing::info!(index = %seeding.index, %old, "stopping: the seed is refused while the old generation is blocked; the index stays unseeded for the next start");
                    self.engine.lock_skipped().insert(seeding.index.clone());
                    let oldest = self.is_oldest(lane, seeding.seq);
                    return self
                        .acknowledge(seeding.handle, lane, seeding.seq, None, oldest, None)
                        .await;
                }
                let probe = !self.lane_open(lane);
                self.put_back_complete(seeding);
                self.hold(
                    lane,
                    Held::SeedBlocked(retire_blocked_reason(&new, &old, &block, deletable)),
                    probe,
                );
                return Ok(());
            }
            Err(error) => {
                self.fail(error.into(), &[seeding.lane]);
                return Ok(());
            }
        }
        self.engine.seeded(&seeding.index, seeding.ticket, took);
        // r4: the rebuild is finished with its seed (the sink deleted its
        // record).
        if let Some(run) = self.lanes.get_mut(seeding.lane)
            && run.health.rebuilding.take().is_some()
        {
            run.health.rebuild_target = None;
            tracing::info!(lane = %run.key, "the rebuild is seeded: the index is current again");
            self.engine.store_lane(&run.key, &run.health, false);
        }
        if !self.lane_open(seeding.lane) {
            self.probed(seeding.lane, ProbeOutcome::Landed);
        }
        if self.holding > 0 && !self.engine.is_outstanding(&seeding.index) {
            self.release_held(seeding.lane).await?;
        }
        let oldest = self.is_oldest(seeding.lane, seeding.seq);
        self.acknowledge(
            seeding.handle,
            seeding.lane,
            seeding.seq,
            None,
            oldest,
            None,
        )
        .await?;
        if let Some(run) = self.lanes.get_mut(seeding.lane) {
            run.barrier = false;
        }
        Ok(())
    }

    /// A write returned: decide each part, move the fences, and acknowledge
    /// every part that landed. A part whose index was refused under `stop`,
    /// blocked, or found missing goes back in the window unacknowledged and
    /// its lane parks (or is staged again); the run goes on. The other parts
    /// landed and are acknowledged. A write that failed fails every part,
    /// blamed on all their lanes, and ends the run.
    async fn landed(&mut self, landed: Landed) -> Result<()> {
        let result = match landed.outcome {
            Outcome::Write(result) => result,
            Outcome::Seed(result) => {
                return self.seed_returned(landed.flight, result, landed.took).await;
            }
            Outcome::Record(result) => {
                self.record_returned(landed.flight, result);
                return Ok(());
            }
            Outcome::Refresh(result) => {
                return self
                    .refresh_returned(landed.flight, result, landed.took)
                    .await;
            }
            Outcome::Restage(result) => {
                if let Some(lane) = self.restage_returned(landed.flight, result) {
                    self.adopt_detached(lane).await?;
                }
                return Ok(());
            }
            Outcome::Reindex(reindexed) => {
                return self.reindex_returned(landed.flight, reindexed).await;
            }
            Outcome::Detach(result) => {
                return self.detach_returned(landed.flight, result).await;
            }
            Outcome::Clear(result) => {
                self.clear_returned(landed.flight, result);
                return Ok(());
            }
            Outcome::OwedSeed(result) => {
                return self
                    .owed_seed_returned(landed.flight, result, landed.took)
                    .await;
            }
            Outcome::Read(found) => {
                if let Some(at) = self.abandoned.iter().position(|id| *id == landed.flight) {
                    self.abandoned.swap_remove(at);
                    return Ok(());
                }
                return self.read_returned(landed.flight, found).await;
            }
            Outcome::GaveUp => {
                if let Some(at) = self.abandoned.iter().position(|id| *id == landed.flight) {
                    self.abandoned.swap_remove(at);
                    return Ok(());
                }
                let unanswered = sink::SinkError::Read(
                    "the records read ended with no answer for this index".to_owned(),
                );
                return self.read_returned(landed.flight, Err(unanswered)).await;
            }
            Outcome::BatchDone => {
                self.read_batches.retain(|(id, ..)| *id != landed.flight);
                self.abandoned.retain(|id| *id != landed.flight);
                return Ok(());
            }
        };
        let Some(index) = self.flying.iter().position(|(id, _)| *id == landed.flight) else {
            return Ok(());
        };
        let (_, mut flight) = self.flying.swap_remove(index);
        self.ease(landed.flight, &result);
        let mut substitute = flight.substitute.take();
        self.engine.observer.on_stage(
            StageTiming::new(Stage::Write, landed.took)
                .work(flight.work)
                .sink(&self.engine.name),
        );
        let report = match result {
            Ok(report) => report,
            Err(error) => {
                let lanes: Vec<usize> = flight.lanes().collect();
                if let Some(lane) = flight.probe {
                    self.probed(lane, ProbeOutcome::Failed);
                }
                self.hold_walks(&flight.parts);
                self.fail(error.into(), &lanes);
                return Ok(());
            }
        };
        let held = self.engine.held_indexes(&report);
        if let Some(stray) = held.keys().find(|index| {
            !flight.parts.iter().any(|part| {
                self.lanes
                    .get(part.lane)
                    .is_some_and(|run| run.key.index.as_ref() == index.as_str())
            })
        }) {
            // A refusal naming an index no part holds can't be placed: every
            // part of the write is redelivered, as for a write that failed.
            let lanes: Vec<usize> = flight.lanes().collect();
            self.hold_walks(&flight.parts);
            self.fail(
                EngineError::Sink(sink::SinkError::Write(format!(
                    "the sink refused index {stray}, which no part of the write holds"
                ))),
                &lanes,
            );
            return Ok(());
        }
        let held_lane = |run: Option<&LaneRun>| {
            run.is_some_and(|run| held.contains_key(run.key.index.as_ref()))
        };
        let (failed, landed_parts): (Vec<Part>, Vec<Part>) = std::mem::take(&mut flight.parts)
            .into_iter()
            .partition(|part| held_lane(self.lanes.get(part.lane)));
        self.engine
            .quarantine(&report, |index| !held.contains_key(index));
        let mut parked: Vec<usize> = Vec::new();
        let mut held_backfill: Vec<usize> = Vec::new();
        for mut part in failed {
            if !parked.contains(&part.lane) {
                parked.push(part.lane);
            }
            if part.position.is_none() && !held_backfill.contains(&part.lane) {
                held_backfill.push(part.lane);
            }
            // The item a lane parks on, for a reindex to hold even when it is
            // not in the window then (X12).
            if let Some(run) = self.lanes.get_mut(part.lane)
                && run.health.is_open()
            {
                run.health.parked_item = Some((part.key, part.batch.build));
            }
            // A substitute refused again is done with (F6): the item goes
            // back as it was, and the next probe asks for another. Its
            // documents that were not refused landed, at its newer build: the
            // parked item, older, is written without them from now on (F9).
            let mut landed_anyway = None;
            let mut done_with = None;
            if flight.probe == Some(part.lane)
                && let Some(substitute) = substitute.take()
            {
                part.documents = Documents::new(&part.batch.envelopes);
                done_with = Some(substitute.handle);
                let refused = self
                    .lanes
                    .get(part.lane)
                    .and_then(|run| held.get(run.key.index.as_ref()))
                    .and_then(|why| match why {
                        Held::Refused { .. } => Some(run_rejected(&report, part.lane, &self.lanes)),
                        _ => None,
                    });
                if let (Some(refused), Some(build)) = (refused, substitute.build) {
                    let landed: Vec<String> = substitute
                        .ids
                        .into_iter()
                        .filter(|id| !refused.contains(id))
                        .collect();
                    landed_anyway = Some((part.lane, build, landed));
                }
            }
            self.put_back(part);
            if let Some((lane, build, landed)) = landed_anyway {
                self.supersede(lane, build, landed);
            }
            // Acknowledged once its landed documents are in the map: a
            // failing acknowledgement can't leave them out (m4).
            if let Some(handle) = done_with {
                handle.ack().await?;
            }
        }
        for &lane in &parked {
            let Some(index) = self.lanes.get(lane).map(|run| run.key.index.to_string()) else {
                continue;
            };
            if let Some(why) = held.get(index.as_str()) {
                self.hold(lane, why.clone(), flight.probe == Some(lane));
            }
        }
        if !landed_parts.is_empty() {
            let envelopes = landed_parts
                .iter()
                .map(|part| part.documents.envelopes.len())
                .sum();
            self.engine.observer.on_batch_committed(
                &self.engine.name,
                CommitStats::new(envelopes, landed.took, flight.work).sent(report.bytes),
            );
        }
        let written: Vec<(LaneKey, ItemKey)> = landed_parts
            .iter()
            .filter_map(|part| {
                let lane = self.lanes.get(part.lane)?.key.clone();
                Some((lane, part.key?))
            })
            .collect();
        if report.refreshes > 0 {
            self.engine
                .observer
                .on_refreshes(&self.engine.name, report.refreshes);
        }
        let returned = self.engine.write_returned(
            &written,
            report.visibility,
            flight
                .caught_up
                .as_ref()
                .map(|(covers_below, lanes)| (*covers_below, lanes.as_slice())),
        );
        self.next_due = returned.next_due;
        // A lane's last part of the write is the one whose acknowledgement may
        // leave the lane quiet.
        let last_of_lane: Vec<bool> = landed_parts
            .iter()
            .enumerate()
            .map(|(at, part)| {
                !landed_parts
                    .iter()
                    .skip(at + 1)
                    .any(|later| later.lane == part.lane)
            })
            .collect();
        let mut walked: Vec<usize> = Vec::new();
        for part in &landed_parts {
            if part.position.is_none()
                && let Some(run) = self.lanes.get_mut(part.lane)
            {
                run.walked.landed(part.seq);
                if !walked.contains(&part.lane) {
                    walked.push(part.lane);
                }
            }
        }
        if let Some(lane) = flight.probe
            && !parked.contains(&lane)
        {
            self.probed(lane, ProbeOutcome::Landed);
        }
        let mut acknowledged = Ok(());
        for (part, last) in landed_parts.into_iter().zip(last_of_lane) {
            let lane = part.lane;
            let oldest = self.is_oldest(lane, part.seq);
            // `wanting` names only lanes this write gave a keyed item: a
            // backfill part landing last on its lane asks the fences, since it
            // forced no refresh and no live write follows to cover an earlier
            // one of the lane.
            let wants = if !last {
                Some(false)
            } else if part.key.is_none() {
                self.owed_behind_backfill(part.lane)
            } else {
                Some(
                    self.lanes
                        .get(part.lane)
                        .is_some_and(|run| returned.wanting.contains(&run.key)),
                )
            };
            if let Err(error) = self.acknowledge_written(part, oldest, wants).await {
                acknowledged = Err(error);
                break;
            }
            if let Some(run) = self.lanes.get_mut(lane) {
                run.barrier = false;
                if run.health.landed() {
                    self.engine.store_lane(&run.key, &run.health, false);
                }
            }
        }
        acknowledged?;
        // The item landed through its substitute (F5): the substitute is done
        // with, and the builds it is newer than are left out (F9).
        if let (Some(substitute), Some(lane)) = (substitute.take(), flight.probe) {
            if let Some(build) = substitute.build {
                self.supersede(lane, build, substitute.ids);
            }
            substitute.handle.ack().await?;
        }
        for lane in walked {
            if let Some(landed) = self.record_walked(lane) {
                Box::pin(self.landed(landed)).await?;
            }
        }
        for lane in held_backfill {
            self.refresh_behind_parked_backfill(lane).await?;
        }
        Ok(())
    }

    /// `lane` parked on a backfill item the sink held back: the item stays
    /// in the window, so the lane isn't quiet and no acknowledgement asks for
    /// its caught-up write, and nothing more of the lane is written until a
    /// probe lands. A live write before the item that is owed one gets it
    /// now, with nothing to acknowledge. One with a write of the lane still
    /// out is left: that write's own landing can't ask either while the lane
    /// is parked, and the probe that lands does.
    async fn refresh_behind_parked_backfill(&mut self, lane: usize) -> Result<()> {
        let Some(run) = self.lanes.get(lane) else {
            return Ok(());
        };
        let parked = matches!(run.health.health, LaneHealth::Parked { .. });
        if !parked
            || self.failure.is_some()
            || self.lane_in_flight(lane)
            || self.owed_behind_backfill(lane) != Some(true)
        {
            return Ok(());
        }
        let waiting = Refreshing {
            handle: None,
            lane,
            seq: None,
            build: None,
            documents: None,
            oldest: false,
            covers_below: 0,
            again: false,
        };
        self.start_refresh(vec![(waiting, run.key.clone())]).await
    }

    /// A reindex staged `staged` (stage 9, 15.1): each of their lanes not
    /// open opens; a parked one holds its parked item, unwritten and
    /// unacknowledged, until the index is seeded (X2): taken from the window,
    /// or, not received yet in this run, held when it comes (X12). Items
    /// behind it go to the new generation; a restaging lane writes its items
    /// (X5). A second reindex adds to what the lane holds (X9).
    async fn reindexed(&mut self, staged: &[IndexName]) -> Result<()> {
        let now = Instant::now();
        for lane in 0..self.lanes.len() {
            let Some(run) = self.lanes.get(lane) else {
                continue;
            };
            if !staged.contains(&run.key.index)
                || run.health.is_open()
                || run.health.health.is_detached()
            {
                continue;
            }
            let parked = matches!(run.health.health, LaneHealth::Parked { .. })
                || run.health.reindex.is_some_and(|owed| owed.parked);
            let identity = run.health.parked_item;
            let front = parked
                .then(|| {
                    self.window
                        .iter()
                        .position(|queued| queued.lane == lane)
                        .filter(|at| {
                            matches!(
                                self.window.get(*at),
                                Some(Queued {
                                    item: Queue::Batch { .. },
                                    ..
                                })
                            )
                        })
                })
                .flatten();
            let held = front.and_then(|at| self.take_from_window(at));
            let identity = match &held {
                Some(Queued {
                    item: Queue::Batch { batch, .. },
                    ..
                }) => Some((batch.key, batch.build)),
                _ => identity.filter(|_| parked),
            };
            let Some(run) = self.lanes.get_mut(lane) else {
                continue;
            };
            if let Some(down) = run.health.open(now) {
                self.unhealthy = self.unhealthy.saturating_sub(1);
                tracing::info!(lane = %run.key, after = ?down, "reindexed: the lane is open; its parked item waits for the new generation's backfill");
            }
            if let Some((key, build)) = identity {
                let was_empty = run.health.held_for_seed.is_empty();
                if !run
                    .health
                    .held_for_seed
                    .iter()
                    .any(|held| held.key == key && held.build == build)
                {
                    run.health.held_for_seed.push(HeldForSeed {
                        key,
                        build,
                        seeded: false,
                    });
                }
                if was_empty {
                    self.holding += 1;
                }
            }
            if let Some(held) = held {
                run.held.push(held);
            }
            self.engine.store_lane(&run.key, &run.health, true);
        }
        Ok(())
    }

    /// `lane`'s index is seeded: every item a reindex left it holding is
    /// settled, its position applied (X2); one not received yet in this run is
    /// settled when it comes. Each identity stays until its acknowledgement
    /// returned (X8).
    async fn release_held(&mut self, lane: usize) -> Result<()> {
        let Some(run) = self.lanes.get_mut(lane) else {
            return Ok(());
        };
        for held in &mut run.health.held_for_seed {
            held.seeded = true;
        }
        let held = std::mem::take(&mut run.held);
        self.engine.store_lane(&run.key, &run.health, false);
        for queued in held {
            self.settle_held(lane, queued, true);
        }
        self.acknowledge_held().await
    }

    /// Once stopping, the held items are acknowledged without their positions
    /// applied (X10): the slot stays before their changes, the drain ends, and
    /// the next start replays them.
    async fn release_held_on_stop(&mut self) -> Result<()> {
        for lane in 0..self.lanes.len() {
            let held = self
                .lanes
                .get_mut(lane)
                .map(|run| std::mem::take(&mut run.held))
                .unwrap_or_default();
            for queued in held {
                self.settle_held(lane, queued, false);
            }
        }
        self.acknowledge_held().await
    }

    /// Once stopping, the live items and the completion of a `restaging`
    /// lane (its target gone, or owed its reindex) are acknowledged unwritten
    /// and unapplied, as held items are (X10): it is not staged again, so the
    /// drain doesn't wait for it, its applied mark (so the slot) stays before
    /// their changes, its index stays unseeded, and the next start stages it
    /// and replays them (§15.3, X19). Its backfill pages are `skip_backfill`'s.
    async fn release_restaging_on_stop(&mut self) -> Result<()> {
        let mut index = 0;
        while index < self.window.len() {
            let release = self.window.get(index).is_some_and(|queued| {
                let positioned = match &queued.item {
                    Queue::Batch { batch, .. } => batch.position.is_some(),
                    Queue::Complete { .. } => true,
                };
                positioned && self.lane_restaging(queued.lane)
            });
            if !release {
                index += 1;
                continue;
            }
            let Some(Queued {
                item,
                handle,
                lane,
                seq,
                ..
            }) = self.take_from_window(index)
            else {
                continue;
            };
            let build = match item {
                Queue::Batch { batch, .. } => batch.build,
                Queue::Complete { index, .. } => {
                    tracing::info!(%index, sink = %self.engine.name, "stopping: the lane is restaging, so its backfill's completion seeds nothing; the next start stages and backfills it");
                    if let Some(run) = self.lanes.get_mut(lane) {
                        run.walked.ended(seq, Instant::now());
                    }
                    None
                }
            };
            let oldest = self.is_oldest(lane, seq);
            self.acknowledge(handle, lane, seq, build, oldest, None)
                .await?;
        }
        Ok(())
    }

    /// Acknowledge the held items settled since the last step.
    async fn acknowledge_held(&mut self) -> Result<()> {
        for (handle, lane, seq, build) in std::mem::take(&mut self.unacknowledged_held) {
            let oldest = self.is_oldest(lane, seq);
            self.acknowledge(handle, lane, seq, build, oldest, None)
                .await?;
        }
        Ok(())
    }

    /// Settle a held item: its position applied when `apply` (its documents
    /// are in the seeded generation), then acknowledged on the run's next
    /// step; its identity leaves the lane's state only once that
    /// acknowledgement returned (`acknowledged`, X8).
    fn settle_held(&mut self, lane: usize, queued: Queued, apply: bool) {
        let Queued {
            item, handle, seq, ..
        } = queued;
        let Queue::Batch { batch, .. } = item else {
            return;
        };
        self.settling.insert((lane, seq), (batch.key, batch.build));
        if apply && let (Some(key), Some(run)) = (batch.key, self.lanes.get(lane)) {
            let written = [(run.key.clone(), key)];
            let returned = self
                .engine
                .write_returned(&written, Visibility::Immediate, None);
            self.next_due = returned.next_due;
        }
        self.unacknowledged_held
            .push((handle, lane, seq, batch.build));
    }

    /// A settled held item's acknowledgement returned: its identity leaves
    /// the lane's state (X8).
    fn held_acknowledged(&mut self, lane: usize, seq: u64) {
        let Some((key, build)) = self.settling.remove(&(lane, seq)) else {
            return;
        };
        let Some(run) = self.lanes.get_mut(lane) else {
            return;
        };
        run.health
            .held_for_seed
            .retain(|held| !(held.key == key && held.build == build));
        if run.health.held_for_seed.is_empty() {
            self.holding = self.holding.saturating_sub(1);
        }
        self.engine.store_lane(&run.key, &run.health, false);
    }

    /// Whether some lane waits for its fresh build's substitute.
    fn awaits_a_substitute(&self) -> bool {
        // No probe starts once the run failed (review of #458, m2).
        self.unhealthy > 0
            && self.failure.is_none()
            && self.substitutes.is_some()
            && self.lanes.iter().any(|run| run.health.rebuild.is_some())
            && !(self.reads_pending()
                && (0..self.lanes.len()).any(|lane| {
                    self.lanes
                        .get(lane)
                        .is_some_and(|run| run.health.rebuild.is_some())
                        && self.unread(lane)
                }))
    }

    /// Ask, for each lane parked on a refusal whose probe is due, for a fresh
    /// build of its front item's documents (F1): the item goes unwritten until
    /// the substitute comes. Not once the stop is asked (F13), not without a
    /// substitute lane, and not for an item that doesn't carry its keys: those
    /// write the item itself (F2).
    async fn ask_rebuilds(&mut self) -> Result<()> {
        if self.substitutes.is_none() || self.engine.stop.is_requested() {
            return Ok(());
        }
        let now = Instant::now();
        for lane in 0..self.lanes.len() {
            let wants = self
                .lanes
                .get(lane)
                .is_some_and(|run| run.health.wants_rebuild(now) && run.detach_due.is_none());
            if !wants || self.lane_in_flight(lane) {
                continue;
            }
            let keys = self
                .window
                .iter()
                .find(|queued| queued.lane == lane)
                .and_then(|queued| match &queued.item {
                    Queue::Batch { batch, .. } => keys_of(batch),
                    _ => None,
                });
            let (Some(keys), Some(run)) = (keys, self.lanes.get_mut(lane)) else {
                continue;
            };
            let ticket = Ticket::new(self.engine.tickets.fetch_add(1, Ordering::Relaxed) + 1);
            let producer = self.engine.stream.requests()?.producer;
            let request = Request::Rebuild {
                index: run.key.index.clone(),
                sink: run.key.sink.clone(),
                keys,
                ticket,
            };
            // Offered, never waited for: a request lane nobody reads (the
            // ingest engine stopping) would stall every lane of the sink.
            // Not taken, the probe writes the item itself (F16).
            match producer.publish(request).now_or_never() {
                Some(published) => published?,
                None => continue,
            }
            tracing::info!(lane = %run.key, %ticket, "asking for the parked item's documents to be built again");
            run.health.asked(ticket, now);
            self.engine.store_lane(&run.key, &run.health, false);
        }
        Ok(())
    }

    /// A substitute arrived: written alone, as its lane's probe, in its
    /// parked item's place (F5); one the lane no longer waits for is
    /// acknowledged and dropped (F8).
    async fn substituted(
        &mut self,
        delivery: Option<stream::Result<Option<Delivery<Substitute>>>>,
    ) -> Result<()> {
        let Some(delivery) = delivery else {
            return Ok(());
        };
        let Some(delivery) = delivery? else {
            tracing::warn!("the substitute lane closed: parked lanes write their own items again");
            self.substitutes = None;
            for run in &mut self.lanes {
                run.health.rebuild = None;
            }
            return Ok(());
        };
        let (substitute, handle) = delivery.into_parts();
        // O29: a substitute is written past `grant`, as its lane's probe: the
        // records are read again first when due, and a lane they detach
        // waits for it no more.
        if self.reads_pending() {
            self.read_again().await?;
        }
        let lane = self.lanes.iter().position(|run| run.key == substitute.lane);
        let front = lane.and_then(|lane| {
            let awaited = self.lanes.get(lane).is_some_and(|run| {
                !run.health.is_open() && run.health.rebuild == Some(substitute.ticket)
            });
            if !awaited || self.lane_in_flight(lane) || self.unread(lane) {
                return None;
            }
            self.window
                .iter()
                .position(|queued| queued.lane == lane)
                .filter(|at| {
                    matches!(
                        self.window.get(*at),
                        Some(Queued {
                            item: Queue::Batch { .. },
                            ..
                        })
                    )
                })
        });
        let (Some(lane), Some(at)) = (lane, front) else {
            tracing::debug!(lane = %substitute.lane, ticket = %substitute.ticket, "a substitute no lane waits for; dropped");
            handle.ack().await?;
            return Ok(());
        };
        let Some(Queued {
            item: Queue::Batch { batch, .. },
            handle: item_handle,
            seq,
            ready_at,
            ..
        }) = self.take_from_window(at)
        else {
            return Ok(());
        };
        if let Some(run) = self.lanes.get_mut(lane) {
            run.health.rebuild = None;
        }
        let fresh = substitute.batch;
        let substituted = Box::new(Substituted {
            handle,
            build: fresh.build,
            ids: fresh
                .envelopes
                .iter()
                .map(|envelope| envelope.id.clone())
                .collect(),
        });
        let envelopes = Arc::clone(&fresh.envelopes);
        let part = Part {
            handle: item_handle,
            lane,
            key: batch.key,
            position: batch.position,
            documents: Documents::new(&fresh.envelopes),
            seq,
            batch,
            ready_at,
        };
        let work = work_of(part.position);
        let quiet = part.position.is_some()
            && !self.window.iter().any(|queued| queued.lane == lane)
            && self
                .lanes
                .get(lane)
                .is_some_and(|run| run.consumer.is_empty());
        let caught_up = if quiet { vec![lane] } else { Vec::new() };
        let role = Role {
            work,
            probe: Some(lane),
            substitute: Some(substituted),
            small: false,
        };
        if let Some(landed) = self.launch(vec![part], vec![envelopes], caught_up, role) {
            self.landed(landed).await?;
        }
        Ok(())
    }

    /// `batch` of `lane` without the documents a landed substitute built later
    /// (F9), noting how far the lane's deliveries got.
    fn past_superseded(&mut self, lane: usize, batch: Batch) -> Batch {
        let Some(run) = self.lanes.get_mut(lane) else {
            return batch;
        };
        if run.health.superseded.is_empty() {
            return batch;
        }
        let superseded = &run.health.superseded;
        let build = batch.build;
        without(batch, |id| {
            superseded
                .get(id)
                .is_some_and(|substitute| supersedes(*substitute, build))
        })
    }

    /// `lane`'s substitute numbered `build` landed with the documents `ids`:
    /// merge them into the lane's map and leave them out of the older items
    /// already waiting. A lane without entries yet starts its account (14.10)
    /// from every place a received, unacknowledged item of it can be: the
    /// window, the writes in flight, the items waiting for a caught-up write.
    fn supersede(&mut self, lane: usize, build: u64, ids: Vec<String>) {
        if ids.is_empty() {
            return;
        }
        let mut found: BTreeMap<u64, Option<u64>> = BTreeMap::new();
        for queued in self.window.iter_mut().filter(|queued| queued.lane == lane) {
            if let Queue::Batch { batch, documents } = &mut queued.item {
                found.insert(queued.seq, batch.build);
                if supersedes(build, batch.build)
                    && batch.envelopes.iter().any(|e| ids.contains(&e.id))
                {
                    *batch = without(std::mem::take(batch), |id| ids.iter().any(|own| own == id));
                    *documents = Documents::new(&batch.envelopes);
                }
            }
        }
        for part in self.parts_in_flight(lane) {
            found.insert(part.seq, part.batch.build);
        }
        if let Some(run) = self.lanes.get(lane) {
            for held in &run.held {
                if let Queue::Batch { batch, .. } = &held.item {
                    found.insert(held.seq, batch.build);
                }
            }
        }
        for (_, refreshing) in &self.refreshing {
            if refreshing.lane == lane
                && refreshing.handle.is_some()
                && let Some(seq) = refreshing.seq
            {
                found.insert(seq, refreshing.build);
            }
        }
        let Some(run) = self.lanes.get_mut(lane) else {
            return;
        };
        let was_empty = run.health.superseded.is_empty();
        for id in ids {
            let entry = run.health.superseded.entry(id).or_insert(build);
            *entry = (*entry).max(build);
        }
        if run.account.is_none() {
            run.newest = found.values().copied().max().flatten();
            run.account = Some(found);
        }
        if was_empty && !run.health.superseded.is_empty() {
            self.superseding += 1;
        }
        self.engine.store_lane(&run.key, &run.health, false);
    }

    /// Drop the F9 entries of `lane` no item can be written over any more
    /// (14.10): those numbered at most the smallest build number in the
    /// lane's account, or, with the account empty, at most one past the
    /// newest received in this run. Nothing once the run has failed, nor
    /// while an item of unknown number is unacknowledged.
    fn prune_superseded(&mut self, lane: usize) {
        if self.failure.is_some() {
            return;
        }
        let Some(run) = self.lanes.get_mut(lane) else {
            return;
        };
        let Some(account) = &run.account else {
            return;
        };
        let floor = if account.is_empty() {
            match run.newest {
                Some(newest) => newest.saturating_add(1),
                None => return,
            }
        } else {
            let mut least = u64::MAX;
            for build in account.values() {
                match build {
                    Some(build) => least = least.min(*build),
                    None => return,
                }
            }
            least
        };
        let before = run.health.superseded.len();
        run.health
            .superseded
            .retain(|_, substitute| *substitute > floor);
        if run.health.superseded.len() == before {
            return;
        }
        if run.health.superseded.is_empty() {
            run.account = None;
            run.newest = None;
            self.superseding = self.superseding.saturating_sub(1);
        }
        self.engine.store_lane(&run.key, &run.health, false);
    }

    /// Put a seed's `SnapshotComplete` back in the window, at its place in
    /// receive order, still unacknowledged: it runs again once its lane is
    /// staged again.
    fn put_back_complete(&mut self, seeding: Seeding) {
        let at = self
            .window
            .partition_point(|queued| queued.seq < seeding.seq);
        self.window.insert(
            at,
            Queued {
                item: Queue::Complete {
                    index: seeding.index,
                    ticket: seeding.ticket,
                },
                handle: seeding.handle,
                lane: seeding.lane,
                seq: seeding.seq,
                ready_at: Instant::now(),
            },
        );
    }

    /// Put a part of a returned write back in the window, at its place in
    /// receive order, still unacknowledged: its lane parked or is staged
    /// again, and writes it again later, before anything after it.
    fn put_back(&mut self, part: Part) {
        let at = self.window.partition_point(|queued| queued.seq < part.seq);
        let item = Queue::Batch {
            batch: part.batch,
            documents: part.documents,
        };
        self.count(part.lane, &item, 1);
        self.window.insert(
            at,
            Queued {
                item,
                handle: part.handle,
                lane: part.lane,
                seq: part.seq,
                ready_at: part.ready_at,
            },
        );
    }

    /// `lane`'s part of a write was held back by `why`: park the lane (a
    /// refusal, a block) or stage it again (a missing target). `probe`: the
    /// write was the lane's probe, so a park doubles its backoff.
    fn hold(&mut self, lane: usize, why: Held, probe: bool) {
        let now = Instant::now();
        let Some(run) = self.lanes.get_mut(lane) else {
            return;
        };
        let was_open = run.health.is_open();
        if probe && run.health.detach_asked && !self.engine.stop.is_requested() {
            run.detach_due = Some(why.to_string());
        }
        let (changed, outcome) = match why {
            Held::Missing(reason) => (run.health.restage(reason, now), ProbeOutcome::Missing),
            Held::Blocked(reason) => (
                run.health.park(ParkReason::Blocked { reason }, probe, now),
                ProbeOutcome::Blocked,
            ),
            Held::SeedBlocked(reason) => (
                run.health
                    .park(ParkReason::SeedBlocked { reason }, probe, now),
                ProbeOutcome::Blocked,
            ),
            Held::Refused { ids, reason } => (
                run.health
                    .park(ParkReason::Refused { ids, reason }, probe, now),
                ProbeOutcome::Refused,
            ),
        };
        if was_open && !run.health.is_open() {
            self.unhealthy += 1;
        }
        if changed {
            let retry_in = run.health.due.saturating_duration_since(now);
            match &run.health.health {
                LaneHealth::Parked { reason, .. } if was_open => tracing::warn!(
                    index = %run.key.index,
                    sink = %run.key.sink,
                    %reason,
                    backoff = ?retry_in,
                    "the lane is parked: its item is written again alone after the backoff; the other indexes go on"
                ),
                LaneHealth::Parked { reason, .. } => tracing::info!(
                    index = %run.key.index,
                    sink = %run.key.sink,
                    %reason,
                    backoff = ?retry_in,
                    "the parked lane's probe did not land; probing again after the backoff"
                ),
                LaneHealth::Restaging { reason, .. } => tracing::warn!(
                    index = %run.key.index,
                    sink = %run.key.sink,
                    %reason,
                    retry_in = ?retry_in,
                    "the index's target is gone: staging it again; the other indexes go on"
                ),
                LaneHealth::Open | LaneHealth::Detached { .. } => {}
            }
        }
        self.engine.store_lane(&run.key, &run.health, changed);
        if probe {
            self.engine.observer.on_lane_probe(&run.key, outcome);
        }
    }

    /// A parked lane's probe returned `outcome` without being held: landed,
    /// it opens; failed with the write, it stays parked.
    fn probed(&mut self, lane: usize, outcome: ProbeOutcome) {
        let Some(run) = self.lanes.get_mut(lane) else {
            return;
        };
        self.engine.observer.on_lane_probe(&run.key, outcome);
        if outcome != ProbeOutcome::Landed {
            return;
        }
        if let Some(parked) = run.health.open(Instant::now()) {
            self.unhealthy = self.unhealthy.saturating_sub(1);
            tracing::info!(index = %run.key.index, sink = %run.key.sink, after = ?parked, "the parked lane's probe landed; the lane is open");
            self.engine.store_lane(&run.key, &run.health, true);
        }
    }

    /// An operation from the daemon.
    fn control(&mut self, message: SinkControl) {
        match message {
            SinkControl::Reindex { indexes } => self.engine.set_pending_reindex(indexes),
            SinkControl::Detach { index } => self.ask_detach(&index),
            SinkControl::Attach { index } => self.ask_attach(&index),
            SinkControl::Reattach { index, reply } => self.ask_reattach(&index, reply),
        }
    }

    /// Ask for `index`'s detached lane to be reattached at the next turn
    /// (O16). Only a sink that can't rebuild reattaches: on one that can, a
    /// reindex rebuilds the index with nothing missing. A lane not detached,
    /// or one being attached already, is left as it is.
    fn ask_reattach(&mut self, index: &IndexName, reply: super::Reply<super::ReattachVerdict>) {
        let backfill = self.engine.options.backfill;
        let sink = self.engine.name.clone();
        let Some(run) = self.lanes.iter_mut().find(|run| run.key.index == *index) else {
            reply.send(super::ReattachVerdict::Refused(format!(
                "sink {sink} doesn't maintain {index}"
            )));
            return;
        };
        let refusal = if backfill {
            Some(format!(
                "this sink can rebuild the index (backfill = true), with nothing missing: \
                 flusso reindex {index} --sink {sink}"
            ))
        } else if !run.health.health.is_detached() {
            Some("the lane is not detached".to_owned())
        } else if run.health.attaching.is_some() {
            Some("the lane is being attached already".to_owned())
        } else {
            None
        };
        if let Some(why) = refusal {
            tracing::warn!(lane = %run.key, %why, "not reattached");
            reply.send(super::ReattachVerdict::Refused(why));
            return;
        }
        run.reattach_due = Some(reply);
        self.reattaches = true;
    }

    /// Each reattach asked for, in order (O16, §6a): the sink checks its
    /// records and keeps the gap, the record goes (the commit point), and
    /// the lane is asked to be attached. One refused or failed is logged and
    /// dropped: the lane stays detached, and the operator asks again.
    async fn start_reattaches(&mut self) -> Result<()> {
        self.reattaches = false;
        for lane in 0..self.lanes.len() {
            // Its records are to be read, or being read: the reattach reads
            // them itself, once that read returned.
            if self.waits_for_its_read(lane) {
                self.reattaches = true;
                continue;
            }
            let Some(run) = self.lanes.get_mut(lane) else {
                continue;
            };
            let Some(reply) = run.reattach_due.take() else {
                continue;
            };
            let index = run.key.index.clone();
            let Some(mapping) = self.engine.mappings.iter().find(|m| m.index == index) else {
                continue;
            };
            match self.engine.reattach(mapping).await {
                Ok(Ok(gaps)) => {
                    if let Some(run) = self.lanes.get_mut(lane) {
                        run.health.reattach = Some(gaps);
                    }
                    self.ask_attach(&index);
                    reply.send(super::ReattachVerdict::Started);
                }
                Ok(Err(why)) => reply.send(super::ReattachVerdict::Refused(why)),
                Err(error) => {
                    tracing::warn!(%index, sink = %self.engine.name, %error, "the reattach failed; the lane stays detached: ask again");
                    reply.send(super::ReattachVerdict::Failed(error.to_string()));
                }
            }
        }
        Ok(())
    }

    /// [`grant`](Self::grant), once the records are read since the slot last
    /// opened (O29). The slot can open again across any await of a turn,
    /// and what a `fill` took may have been published after: nothing is
    /// written before the read (review of step 4, S5).
    async fn grant_once_read(&mut self) -> Result<()> {
        if self.reads_pending() {
            self.read_again().await?;
        }
        self.grant().await
    }

    /// Whether a read again is due or under way: only then can a lane count
    /// as unread while the slot is held.
    fn reads_pending(&self) -> bool {
        self.reading_again.is_some() || self.engine.reread_due()
    }

    /// Whether `lane`'s own read under the opening held now is still to
    /// land while a read again is due or under way: nothing of the lane
    /// starts before it, a write, a seed, a detach, a clear, a reattach or a
    /// rebuild (#502, the review of #504, m3).
    fn waits_for_its_read(&self, lane: usize) -> bool {
        self.reads_pending() && self.unread(lane)
    }

    /// Whether `lane` waits for its records to be read: under the opening
    /// held now (O29), or by a read again still to land for it, even once
    /// the stream ended meanwhile, since that read may find another
    /// process's change. Nothing of it is written before.
    fn unread(&self, lane: usize) -> bool {
        self.lanes.get(lane).is_some_and(|run| {
            self.lane_reading(lane)
                || self
                    .reading_again
                    .as_ref()
                    .is_some_and(|again| again.due.contains(&lane))
                || (self.engine.rereads.may_erase_records()
                    && !self.engine.rereads.current(&run.key))
        })
    }

    /// Read every index's detach records again: the slot opened since they
    /// were last read (O29). Every lane still to read is read in one batch
    /// (`start_reads`, `Records::detachments`), each decided when its own
    /// answer lands (`read_landed`): one index's slow or failed read holds
    /// only its own lane, nothing of a lane is written before its own read
    /// (#502), and a sink with hundreds of indexes opens one request at a
    /// time, with one wait for its store, not one per index (the second
    /// review of #504). A read still out for an earlier opening is given up,
    /// its answer counting for nothing now. A lane restaging is
    /// read by its restage path (#471); one that opens unread while the
    /// reads are out is read in the same go. Run with no slot held too: what
    /// the records ask that may erase waits for it (`Acted::Unheld`).
    async fn read_again(&mut self) -> Result<()> {
        // With no slot held no pass begins: it is due again once an opening
        // returns (the cut of 2026-11-27). One begun while it was held still
        // reads its due lanes, each of which waits for its own read (`unread`):
        // a lane held back by its own record write is read once that write
        // lands, and decided as a read that lands after the stream ended.
        if !self.engine.rereads.may_erase_records() {
            if self.reading_again.is_some() {
                self.start_reads().await?;
                return self.read_again_done();
            }
            return Ok(());
        }
        let read_at = self.engine.rereads.read_begins();
        let same = self
            .reading_again
            .as_ref()
            .is_some_and(|again| again.read_at == read_at);
        if !same && self.engine.reread_due() {
            self.engine.settling_gaps();
            self.give_up_reads_before(read_at);
            let due = (0..self.lanes.len())
                .filter(|lane| !self.lane_restaging(*lane))
                .collect();
            self.reading_again = Some(ReadAgain {
                read_at,
                due,
                failed: Vec::new(),
                given_up: Vec::new(),
                read: false,
            });
        } else if same {
            let opened: Vec<usize> = (0..self.lanes.len())
                .filter(|lane| self.unread_and_untaken(*lane, read_at))
                .collect();
            if let Some(again) = self.reading_again.as_mut() {
                again.due.extend(opened);
            }
            self.engine.unread_taken_in();
        }
        self.start_reads().await?;
        self.read_again_done()
    }

    /// Whether `lane` is unread under `read_at` and not in its read again:
    /// not due, not being read, not failed or given up there, and not
    /// restaging (its restage reads).
    fn unread_and_untaken(&self, lane: usize, read_at: u64) -> bool {
        let Some(again) = self.reading_again.as_ref() else {
            return false;
        };
        !self.lane_restaging(lane)
            && !again.due.contains(&lane)
            && !again.given_up.contains(&lane)
            && !again.failed.iter().any(|(at, ..)| *at == lane)
            && !self
                .reading
                .iter()
                .any(|(_, at, under)| *at == lane && *under == read_at)
            && self
                .lanes
                .get(lane)
                .is_some_and(|run| !self.engine.rereads.current(&run.key))
    }

    /// Give up every read out for an opening before `read_at`: what it
    /// finds counts for nothing now, and the lane is read again under the
    /// new one at once. Nothing is left behind: a read changes nothing until
    /// its answer is decided.
    fn give_up_reads_before(&mut self, read_at: u64) {
        let (stale, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.reading)
            .into_iter()
            .partition(|(_, _, under)| *under < read_at);
        self.reading = kept;
        self.abandoned
            .extend(stale.into_iter().map(|(flight, ..)| flight));
        let (stale, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.read_batches)
            .into_iter()
            .partition(|(_, under, _)| *under < read_at);
        self.read_batches = kept;
        for (flight, _, abort) in stale {
            abort.abort();
            self.abandoned.push(flight);
        }
    }

    /// Start the records read of every lane still to read, in one batch
    /// (`Records::detachments`): one flight drives the request and hands each
    /// lane its answer as it is decided, and each lane waits for its own
    /// answer in a flight of its own, so one index's slow or failing records
    /// hold only its lane. A lane waits while a write of its records is out;
    /// one restaging meanwhile is left to its restage path.
    async fn start_reads(&mut self) -> Result<()> {
        let Some(again) = self.reading_again.as_ref() else {
            return Ok(());
        };
        let read_at = again.read_at;
        let left: Vec<usize> = again
            .due
            .iter()
            .copied()
            .filter(|lane| !self.lane_restaging(*lane))
            .collect();
        let (now, later): (Vec<usize>, Vec<usize>) = left
            .into_iter()
            .partition(|lane| !self.lane_reading(*lane) && !self.records_in_flight(*lane));
        if let Some(again) = self.reading_again.as_mut() {
            again.due = later;
        }
        let reads: Vec<(usize, kernel::IndexMapping)> = now
            .into_iter()
            .filter_map(|lane| {
                let run = self.lanes.get(lane)?;
                let mapping = self
                    .engine
                    .mappings
                    .iter()
                    .find(|mapping| mapping.index == run.key.index)?;
                Some((lane, mapping.clone()))
            })
            .collect();
        if reads.is_empty() {
            return Ok(());
        }
        let engine = self.engine;
        let mut answers = Vec::with_capacity(reads.len());
        let mut waiting = Vec::with_capacity(reads.len());
        for (lane, _) in &reads {
            let (answer, waits) = futures::channel::oneshot::channel();
            let flight = self.next_flight;
            self.next_flight += 1;
            self.reading.push((flight, *lane, read_at));
            answers.push(Some(answer));
            waiting.push(
                async move {
                    let started = Instant::now();
                    let outcome = match waits.await {
                        Ok(found) => Outcome::Read(found),
                        Err(futures::channel::oneshot::Canceled) => Outcome::GaveUp,
                    };
                    Landed {
                        flight,
                        outcome,
                        took: started.elapsed(),
                    }
                }
                .boxed(),
            );
        }
        let batch = self.next_flight;
        self.next_flight += 1;
        let mappings = reads.into_iter().map(|(_, mapping)| mapping).collect();
        let (mut found, abort) = futures::stream::abortable(engine.read_records_many(mappings));
        self.read_batches.push((batch, read_at, abort));
        let drive = async move {
            let started = Instant::now();
            while let Some((at, answer)) = futures::StreamExt::next(&mut found).await {
                if let Some(to) = answers.get_mut(at).and_then(Option::take) {
                    let _ = to.send(answer);
                }
            }
            Landed {
                flight: batch,
                outcome: Outcome::BatchDone,
                took: started.elapsed(),
            }
        };
        for waits in waiting {
            if let Some(landed) = self.flights.start(waits) {
                Box::pin(self.landed(landed)).await?;
            }
        }
        if let Some(landed) = self.flights.start(drive.boxed()) {
            Box::pin(self.landed(landed)).await?;
        }
        Ok(())
    }

    /// The read again is done once every lane it took in was read, failed
    /// or left out: the run needn't read again until the next opening. When
    /// no lane's read got through and one failed, it is the sink's failure,
    /// not the lanes' (the destination down, a refused login): the run
    /// fails, so the daemon's backoff and its error say so, naming the sink
    /// and how many indexes failed. A one-index sink so fails its run on any
    /// read failure after a reopen. Otherwise each failed lane is staged
    /// again on its own.
    fn read_again_done(&mut self) -> Result<()> {
        let Some(again) = self.reading_again.as_ref() else {
            return Ok(());
        };
        if !again.due.is_empty()
            || self
                .reading
                .iter()
                .any(|(_, _, under)| *under == again.read_at)
        {
            return Ok(());
        }
        let Some(again) = self.reading_again.take() else {
            return Ok(());
        };
        if !again.read && !again.failed.is_empty() {
            let count = again.failed.len();
            let of = count + again.given_up.len();
            let mut failed = again.failed.into_iter();
            let Some((_, index, error)) = failed.next() else {
                return Ok(());
            };
            let why = format!(
                "no index's records could be read again once the slot was held ({count} of {of} \
                 failed; the first, {index}: {error})"
            );
            tracing::warn!(sink = %self.engine.name, "{why}: the sink's run fails, and is started again after its backoff");
            return Err(sink::SinkError::Read(format!("sink {}: {why}", self.engine.name)).into());
        }
        for (lane, _, error) in &again.failed {
            self.left_unread(*lane, error);
        }
        self.engine.records_read(again.read_at);
        let unread = (0..self.lanes.len()).any(|lane| {
            !self.lane_restaging(lane)
                && !again.given_up.contains(&lane)
                && self
                    .lanes
                    .get(lane)
                    .is_some_and(|run| !self.engine.rereads.current(&run.key))
        });
        if !unread {
            self.engine.unread_taken_in();
        }
        Ok(())
    }

    /// A lane's records read returned: decided, then the read again goes on.
    async fn read_returned(
        &mut self,
        flight: u64,
        found: sink::Result<sink::Detachment>,
    ) -> Result<()> {
        let Some(at) = self.reading.iter().position(|(id, ..)| *id == flight) else {
            return Ok(());
        };
        let (_, lane, read_at) = self.reading.swap_remove(at);
        let mapping = self.lanes.get(lane).and_then(|run| {
            self.engine
                .mappings
                .iter()
                .find(|mapping| mapping.index == run.key.index)
        });
        let found = match mapping {
            Some(mapping) => self.engine.judged(mapping, found, read_at),
            None => found,
        };
        self.read_landed(lane, read_at, found).await?;
        self.read_again_done()
    }

    /// Decide `lane` from its records, read for `read_at`. A lane they say is
    /// detached is taken as detached before anything of it is written; one
    /// rebuilding by another process is first put back to detached in the
    /// records (B-2), and a failed demotion fails the run. A reattach's gap
    /// is heard, and completed when it is still open. A failed read is noted
    /// for the end of the read again (`read_again_done`); on a detached lane
    /// it leaves the lane detached and unread. A lane failed or restaging
    /// since its read began is not decided from it.
    async fn read_landed(
        &mut self,
        lane: usize,
        read_at: u64,
        found: sink::Result<sink::Detachment>,
    ) -> Result<()> {
        if self.failure.is_some() || self.lane_restaging(lane) {
            return Ok(());
        }
        let Some(run) = self.lanes.get(lane) else {
            return Ok(());
        };
        let key = run.key.clone();
        let detached = run.health.health.is_detached();
        let index = run.key.index.clone();
        let Some(mapping) = self.engine.mappings.iter().find(|m| m.index == index) else {
            return Ok(());
        };
        let failed = |error| super::staging_failed(&index, error);
        let found = match found {
            Ok(found) => found,
            Err(error) => {
                // Another process changed the records: the deployment stops.
                if let Some(foreign) = self.engine.foreign_error() {
                    return Err(foreign);
                }
                // A detached lane writes nothing: its read failing leaves it
                // unread (answering nothing, opened by no attach).
                let again = self
                    .reading_again
                    .as_mut()
                    .filter(|again| again.read_at == read_at);
                if detached {
                    tracing::warn!(%index, sink = %self.engine.name, %error, "read again once the slot is held, the records of a detached index can't be read: it stays detached and unread");
                    if let Some(again) = again {
                        again.given_up.push(lane);
                    }
                } else if let Some(again) = again {
                    again.failed.push((lane, index.clone(), error));
                } else {
                    self.left_unread(lane, &error);
                }
                return Ok(());
            }
        };
        if let Some(again) = self
            .reading_again
            .as_mut()
            .filter(|again| again.read_at == read_at)
        {
            again.read = true;
        }
        // The one decision staging takes too (`act_on_records`), from
        // records this process knows to be its own or unchanged.
        let acted = self.engine.act_on_records(mapping, found, false).await;
        if let Some(foreign) = self.engine.foreign_error() {
            return Err(foreign);
        }
        match acted.map_err(failed)? {
            super::Acted::AsBefore { gaps } => {
                if !detached {
                    self.engine
                        .known_gaps(mapping, gaps, true)
                        .await
                        .map_err(failed)?;
                    self.engine.heard_rebuild(&index);
                }
            }
            super::Acted::Detached { why, through } => {
                // A detach of this lane whose outcome was unknown is settled
                // by this read, as staging settles it: a record found is that
                // detach having landed (another process's would have stopped
                // the deployment). Taking the lane detached starts its state
                // anew (`LaneState::detach`), so its clear has nothing left
                // to do (the review of round 10, m-8).
                tracing::warn!(%index, sink = %self.engine.name, %why, "read again once the slot is held, the records say the index is detached: taken as detached before anything of it is written (O29)");
                self.detached(lane, why, through).await?;
            }
            super::Acted::KeepDetached => {}
            // The slot went while reading: nothing decided, the read not
            // counted; due again at the next opening.
            super::Acted::Unheld { .. } => return Ok(()),
            super::Acted::Ours | super::Acted::TookOver(_) => {}
        }
        // Decided with the slot held: a lane a start took as detached
        // undecided is decided now.
        self.engine.decided(&key);
        if let Some(run) = self.lanes.get_mut(lane) {
            run.health.undecided = false;
        }
        // The lane's state now follows its records: its read counts.
        self.engine.rereads.read(&key, read_at);
        Ok(())
    }

    /// `lane`'s records could not be read again once the slot was held: the
    /// lane is staged again on its own, with ensure's rules (#471), whose
    /// step reads them first; nothing of it is written meanwhile, and the
    /// sink's other lanes go on (#502).
    fn left_unread(&mut self, lane: usize, error: &sink::SinkError) {
        let now = Instant::now();
        let Some(run) = self.lanes.get_mut(lane) else {
            return;
        };
        let reason = format!("could not be read again once the slot was held: {error}");
        let was_open = run.health.is_open();
        if run.health.restage(reason.clone(), now) {
            run.health.unensured = true;
            // A parked lane was counted when it parked (`hold`).
            if was_open {
                self.unhealthy += 1;
            }
            tracing::warn!(lane = %run.key, %reason, "the index's records can't be read: its lane is staged again on its own while the sink's other indexes go on");
        } else {
            run.health.left_out_again(reason);
        }
        self.engine.store_lane(&run.key, &run.health, true);
    }

    /// Ask `index`'s builder to attach its detached lane again, under a new
    /// attempt (R8). A lane not detached, or already waiting for an attach,
    /// is left as it is.
    fn ask_attach(&mut self, index: &IndexName) {
        let Some(lane) = self.lanes.iter().position(|run| run.key.index == *index) else {
            return;
        };
        let Some(run) = self.lanes.get_mut(lane) else {
            return;
        };
        if !run.health.health.is_detached() || run.health.attaching.is_some() {
            return;
        }
        let attempt = self.engine.attempts.fetch_add(1, Ordering::Relaxed) + 1;
        run.health.attaching = Some(attempt);
        tracing::info!(lane = %run.key, attempt, "asking for the lane to be attached again");
        self.engine.store_lane(&run.key, &run.health, false);
        if !self.to_attach.contains(&lane) {
            self.to_attach.push(lane);
        }
    }

    /// Send each attach request still to send. Offered, never waited for,
    /// as a fresh build's: one not taken is sent again on the next turn.
    fn send_attaches(&mut self) -> Result<()> {
        let producer = self.engine.stream.requests()?.producer;
        let mut left = Vec::new();
        for lane in std::mem::take(&mut self.to_attach) {
            let Some(run) = self.lanes.get(lane) else {
                continue;
            };
            let Some(attempt) = run.health.attaching else {
                continue;
            };
            let request = Request::Attach {
                index: run.key.index.clone(),
                sink: run.key.sink.clone(),
                attempt,
            };
            match producer.publish(request).now_or_never() {
                Some(published) => published?,
                None => left.push(lane),
            }
        }
        self.to_attach = left;
        Ok(())
    }

    /// Each `Attached` held at its lane's front takes effect (R6, H3): the
    /// lane opens, and the `Attached` is acknowledged, here in the run loop.
    ///
    /// R6 wants nothing of the lane unacknowledged first. That holds by
    /// construction, and is asserted: `advance` acknowledged every discard
    /// and every settled held item just before; a detached lane's items never
    /// enter the window or the held items, and its settling entries went at
    /// the detach; nothing of it is in flight once detached.
    async fn take_attached(&mut self) -> Result<()> {
        // One whose lane's records are to be read, or being read, after an
        // opening waits for that read: the lane is decided from it first
        // (#502), and the attach's end, a gated gap write, stands on it.
        let (reading, taking): (Vec<_>, Vec<_>) = std::mem::take(&mut self.attached)
            .into_iter()
            .partition(|(lane, ..)| self.waits_for_its_read(*lane));
        self.attached = reading;
        for (lane, seq, handle) in taking {
            debug_assert!(
                !self.discards.iter().any(|(_, of, _)| *of == lane)
                    && !self.window.iter().any(|queued| queued.lane == lane)
                    && self.lanes.get(lane).is_none_or(|run| run.held.is_empty())
                    && !self
                        .unacknowledged_held
                        .iter()
                        .any(|(_, of, _, _)| *of == lane)
                    && !self.settling.keys().any(|(of, _)| *of == lane)
                    && !self.lane_in_flight(lane),
                "R6: an Attached takes effect with nothing of its lane unacknowledged"
            );
            let mut rebuild = None;
            let mut reattached = None;
            // S3: the fence hears the gap a reattach accepted before the lane
            // opens, so it never vouches inside it. `to` is where the lane
            // stands now: attached, and nothing of it landed since.
            if let Some(run) = self.lanes.get_mut(lane)
                && run.health.health.is_detached()
                && let Some(mut gaps) = run.health.reattach.take()
            {
                if let Some(last) = gaps.last_mut() {
                    last.to = self.engine.place(&run.key);
                }
                self.engine.observer.on_lane_gaps(&run.key, &gaps);
                reattached = gaps
                    .last()
                    .cloned()
                    .map(|last| (run.key.clone(), last, gaps));
            }
            if let Some(run) = self.lanes.get_mut(lane)
                && let Some(down) = run.health.attached(Instant::now())
            {
                self.detached = self.detached.saturating_sub(1);
                tracing::info!(lane = %run.key, after = ?down, rebuilding = run.health.rebuilding.is_some(), "the lane is attached again: written as usual from here");
                self.engine.store_lane(&run.key, &run.health, true);
                rebuild = Some((
                    run.key.index.clone(),
                    run.health.rebuilding.is_some(),
                    run.health.rebuild_target.clone(),
                ));
            }
            self.acknowledged(handle, lane, Some(seq), false).await?;
            if let Some((key, last, gaps)) = reattached {
                self.engine.record_reattached(&key, &last).await?;
                self.engine.flag_unsettled(&gaps);
            }
            match rebuild {
                // r3: every page of the rebuild is read after the attach.
                Some((index, true, target)) => {
                    // Not known here to be a target this attach's rebuild
                    // created: its walk builds every key.
                    self.engine
                        .request_backfill(vec![(index, None, target, false)])
                        .await?;
                }
                // An attach with no backfill (m5): the cut entry the detach
                // left would make a later reindex look outstanding.
                Some((index, false, _)) => {
                    self.engine.forget_cut(&index);
                    self.engine.attached_without_backfill(&index).await?;
                }
                None => {}
            }
        }
        Ok(())
    }

    /// Detach `index`'s lane at its next probe the destination refuses, or
    /// its next staging (R3). A detached lane, or one already asked, is left
    /// as it is.
    fn ask_detach(&mut self, index: &IndexName) {
        let Some(run) = self.lanes.iter_mut().find(|run| run.key.index == *index) else {
            return;
        };
        if run.health.health.is_detached() || run.health.detach_asked {
            return;
        }
        run.health.detach_asked = true;
        tracing::info!(lane = %run.key, "a detach is asked for: it happens at the lane's next refused probe or its next staging");
        self.engine.store_lane(&run.key, &run.health, false);
    }

    /// Whether `lane` is detached.
    fn lane_detached(&self, lane: usize) -> bool {
        self.lanes
            .get(lane)
            .is_some_and(|run| run.health.health.is_detached())
    }

    /// Start the detach of each lane one is due on, once nothing of it is in
    /// flight (the barrier, R6), as a flight holding no write slot: the
    /// sink records it, marker first (R4). Not once stopping: the lane keeps
    /// its ask for the next start.
    async fn start_detaches(&mut self) -> Result<()> {
        if self.engine.stop.is_requested() {
            return Ok(());
        }
        let due: Vec<usize> = (0..self.lanes.len())
            .filter(|lane| {
                self.lanes
                    .get(*lane)
                    .is_some_and(|run| run.detach_due.is_some())
            })
            .filter(|lane| !self.lane_in_flight(*lane) && !self.waits_for_its_read(*lane))
            .collect();
        for lane in due {
            let keys = self
                .window
                .iter()
                .find(|queued| queued.lane == lane)
                .and_then(|queued| match &queued.item {
                    Queue::Batch { batch, .. } => keys_of(batch),
                    Queue::Complete { .. } => None,
                })
                .unwrap_or_default();
            let Some(key) = self.lanes.get(lane).map(|run| run.key.clone()) else {
                continue;
            };
            let through = self.engine.detach_place(&key);
            let Some(run) = self.lanes.get(lane) else {
                continue;
            };
            let Some(mapping) = self
                .engine
                .mappings
                .iter()
                .find(|mapping| mapping.index == run.key.index)
            else {
                continue;
            };
            let detach = sink::Detach::new(run.detach_due.clone().unwrap_or_default())
                .refused_keys(keys)
                .live_only(!self.engine.options.backfill)
                .through(through.clone());
            if let Some(run) = self.lanes.get_mut(lane) {
                run.detach_through = through;
            }
            let Some(run) = self.lanes.get(lane) else {
                continue;
            };
            tracing::info!(lane = %run.key, why = %detach.why, "detaching the lane: recording it first");
            let flight = self.next_flight;
            self.next_flight += 1;
            self.detaching.push((flight, lane));
            let erasing = self.engine.erasing();
            let record = async move {
                let started = Instant::now();
                let result = erasing.detach(mapping, &detach).await;
                Landed {
                    flight,
                    outcome: Outcome::Detach(result),
                    took: started.elapsed(),
                }
            };
            if let Some(landed) = self.flights.start(record.boxed()) {
                Box::pin(self.landed(landed)).await?;
            }
        }
        Ok(())
    }

    /// A detach returned. Recorded, the lane detaches (R5, R6). Not kept by
    /// the sink, it never will: the ask is dropped and the lane stays as it
    /// was. Failed, it stays as it was and keeps the ask: the next refused
    /// probe, or the next staging after the staging backoff, tries again.
    async fn detach_returned(
        &mut self,
        flight: u64,
        result: std::result::Result<sink::Result<sink::Recorded>, super::slot::NotHeld>,
    ) -> Result<()> {
        let Some(at) = self.detaching.iter().position(|(id, _)| *id == flight) else {
            return Ok(());
        };
        let (_, lane) = self.detaching.swap_remove(at);
        let Some(run) = self.lanes.get_mut(lane) else {
            return Ok(());
        };
        let why = run.detach_due.take().unwrap_or_default();
        let through = run.detach_through.take();
        // O29: a detach deletes every generation but the serving one, which
        // may be another process's rebuild: with no slot held nothing was
        // sent, and the lane stays as it was, detaching at its next refused
        // probe or staging once the slot is held.
        let Ok(result) = result else {
            if matches!(run.health.health, LaneHealth::Restaging { .. }) {
                run.health.restage_failed(Instant::now());
            }
            tracing::warn!(lane = %run.key, "this process holds no slot: the detach waits; the lane stays as it was");
            self.engine.store_lane(&run.key, &run.health, false);
            return Ok(());
        };
        match result {
            Ok(sink::Recorded::Kept) => return self.detached(lane, why, through).await,
            Ok(_) => {
                run.health.detach_asked = false;
                tracing::info!(lane = %run.key, "the sink keeps no detach records, so the lane doesn't detach; it stays as it was");
                self.engine.store_lane(&run.key, &run.health, false);
            }
            Err(error) => {
                if matches!(run.health.health, LaneHealth::Restaging { .. }) {
                    run.health.restage_failed(Instant::now());
                }
                run.health.detach_unsure = true;
                tracing::warn!(lane = %run.key, %error, "could not record the detach; the lane stays as it was and detaches at its next refused probe or staging");
                self.engine.store_lane(&run.key, &run.health, false);
            }
        }
        Ok(())
    }

    /// `lane` is detached, its detach recorded or found by a staging. In
    /// order (R5, R6): its health becomes detached, which freezes its fence
    /// (the observers hear it first); it leaves the slot's minimum; what the
    /// engine kept of it goes; and everything of it in the window or held is
    /// acknowledged unwritten, before anything more of it is taken.
    async fn detached(&mut self, lane: usize, why: String, through: Option<String>) -> Result<()> {
        let now = Instant::now();
        let Some(run) = self.lanes.get_mut(lane) else {
            return Ok(());
        };
        let was_unhealthy = run.health.is_unhealthy();
        let held = !run.health.held_for_seed.is_empty();
        let superseding = !run.health.superseded.is_empty();
        if !run.health.detach(why.clone(), through, now) {
            if run.health.detached_for(why) {
                self.engine.store_lane(&run.key, &run.health, true);
            }
            return Ok(());
        }
        run.detach_due = None;
        run.walked.reset();
        run.account = None;
        run.newest = None;
        run.barrier = false;
        let key = run.key.clone();
        let held_items = std::mem::take(&mut run.held);
        self.unhealthy = self.unhealthy.saturating_sub(usize::from(was_unhealthy));
        self.detached += 1;
        self.holding = self.holding.saturating_sub(usize::from(held));
        self.superseding = self.superseding.saturating_sub(usize::from(superseding));
        self.engine.store_lane(&key, &run.health, true);
        self.engine.progress.detach(&key);
        self.engine.forget_detached(&key);
        self.next_due = self.engine.lock_fences().next_due();
        self.settling.retain(|(at, _), _| *at != lane);
        let mut at = 0;
        while at < self.window.len() {
            if self
                .window
                .get(at)
                .is_some_and(|queued| queued.lane == lane)
            {
                if let Some(queued) = self.take_from_window(at) {
                    self.discards.push((queued.handle, lane, queued.seq));
                }
            } else {
                at += 1;
            }
        }
        self.discards.extend(
            held_items
                .into_iter()
                .map(|queued| (queued.handle, lane, queued.seq)),
        );
        tracing::warn!(
            index = %key.index,
            sink = %key.sink,
            %why,
            "the lane is detached: nothing more of it is written, and reads of the index are frozen at the detach; the other indexes go on"
        );
        self.acknowledge_discards().await
    }

    /// Before the probe of each parked lane whose detach record failed and
    /// may have landed, delete a record found and put the marker back, as a
    /// flight holding no slot: the probe waits for it, so a lane that opens
    /// leaves nothing for the next staging to detach (§5).
    ///
    /// The delete waits for the slot (O29). So a stop while no slot is held
    /// (a reconnect that keeps failing) can't clear such a lane, which stays
    /// parked: the drain waits on it until the stop's deadline, and the
    /// process exits 1 naming the sink. The next start reads the record and
    /// detaches the lane, or finds none (the detach never landed) and opens
    /// it (the sixth re-check, m-5).
    async fn start_clears(&mut self) -> Result<()> {
        let now = Instant::now();
        let due: Vec<usize> = (0..self.lanes.len())
            .filter(|lane| {
                self.lanes.get(*lane).is_some_and(|run| {
                    run.health.detach_unsure
                        && run.detach_due.is_none()
                        && matches!(run.health.health, LaneHealth::Parked { .. })
                        && run.health.due <= now
                })
            })
            .filter(|lane| !self.lane_in_flight(*lane) && !self.waits_for_its_read(*lane))
            .collect();
        for lane in due {
            let Some(index) = self.lanes.get(lane).map(|run| run.key.index.clone()) else {
                continue;
            };
            let flight = self.next_flight;
            self.next_flight += 1;
            self.clearing.push((flight, lane));
            let engine = self.engine;
            let clear = async move {
                let started = Instant::now();
                Landed {
                    flight,
                    outcome: Outcome::Clear(engine.clear_failed_detach(&index).await),
                    took: started.elapsed(),
                }
            };
            if let Some(landed) = self.flights.start(clear.boxed()) {
                Box::pin(self.landed(landed)).await?;
            }
        }
        Ok(())
    }

    /// A clear returned: done, the lane's probe goes next; failed, the lane
    /// stays parked and tries again after its backoff, doubled.
    fn clear_returned(&mut self, flight: u64, result: Result<()>) {
        let Some(at) = self.clearing.iter().position(|(id, _)| *id == flight) else {
            return;
        };
        let (_, lane) = self.clearing.swap_remove(at);
        let Some(run) = self.lanes.get_mut(lane) else {
            return;
        };
        match result {
            Ok(()) => run.health.detach_unsure = false,
            Err(error) => {
                if let LaneHealth::Parked { reason, .. } = &run.health.health {
                    let reason = reason.clone();
                    run.health.park(reason, true, Instant::now());
                }
                tracing::warn!(lane = %run.key, %error, "could not delete the record a failed detach may have left; trying again before the next probe");
            }
        }
        self.engine.store_lane(&run.key, &run.health, false);
    }

    /// `index`'s rebuild began (r1, r2): its lane waits for its attach, under
    /// a new attempt, and asks its backfill once attached (r3).
    fn rebuilding(&mut self, index: &IndexName, attempts: u64, target: Option<sink::TargetId>) {
        let Some(lane) = self.lanes.iter().position(|run| run.key.index == *index) else {
            return;
        };
        let attempt = self.engine.attempts.fetch_add(1, Ordering::Relaxed) + 1;
        let Some(run) = self.lanes.get_mut(lane) else {
            return;
        };
        run.health.rebuilding = Some(attempts);
        run.health.rebuild_target = target;
        run.health.rebuild_owed = false;
        run.health.attaching = Some(attempt);
        tracing::info!(lane = %run.key, attempts, attempt, "rebuilding: asking for the lane to be attached");
        self.engine.store_lane(&run.key, &run.health, false);
        if !self.to_attach.contains(&lane) {
            self.to_attach.push(lane);
        }
    }

    /// `index`'s rebuild could not begin: owed, tried again on the staging
    /// backoff (§6a item 2), the lane's reason saying why.
    fn owe_rebuild(&mut self, index: &IndexName, why: &str) {
        let Some(run) = self.lanes.iter_mut().find(|run| run.key.index == *index) else {
            return;
        };
        if run.health.rebuild_failed(why, Instant::now()) {
            tracing::warn!(lane = %run.key, %why, "the rebuild could not begin; the index stays detached and it is tried again on the staging backoff");
            self.rebuilds_owed = true;
            self.engine.store_lane(&run.key, &run.health, true);
        }
    }

    /// Begin each owed rebuild that came due (§6a item 2), as a reindex
    /// would: between batches, nothing of the lane in flight (it is
    /// detached). Not while stopping: the next start's reindex asks again.
    async fn retry_rebuilds(&mut self) -> Result<()> {
        // O29: `begin_rebuild` is refused at the slot while this process
        // holds none. Tried anyway, each refusal would double the staging
        // backoff, and the rebuild would begin up to a minute late once the
        // slot is back (`an_owed_rebuild_begins_at_once_when_the_slot_comes_back`).
        if !self.rebuilds_owed
            || self.engine.stop.is_requested()
            || !self.engine.rereads.may_erase_records()
        {
            return Ok(());
        }
        let now = Instant::now();
        let due: Vec<IndexName> = self
            .lanes
            .iter()
            .filter(|run| {
                run.health.rebuild_owed
                    && run.health.due <= now
                    && run.health.attaching.is_none()
                    && run.health.health.is_detached()
            })
            .map(|run| run.key.index.clone())
            .filter(|index| {
                !self
                    .lanes
                    .iter()
                    .position(|run| run.key.index == *index)
                    .is_some_and(|lane| self.waits_for_its_read(lane))
            })
            .collect();
        for index in due {
            let Some(mapping) = self.engine.mappings.iter().find(|m| m.index == index) else {
                continue;
            };
            match self.engine.rebuild(mapping).await {
                Ok((attempts, target)) => {
                    if let Some(run) = self.lanes.iter_mut().find(|run| run.key.index == index) {
                        run.health.rebuild_owed = false;
                    }
                    self.rebuilding(&index, attempts, target);
                }
                Err(error) => self.owe_rebuild(&index, &error.to_string()),
            }
        }
        self.rebuilds_owed = self.lanes.iter().any(|run| run.health.rebuild_owed);
        Ok(())
    }

    /// O20(c): each rebuild parked or restaging starts again now. The lane
    /// is detached again (the barrier holds: a reindex stages with nothing in
    /// flight), then the rebuild begins at once, bypassing the schedule.
    async fn restart_rebuilds(&mut self, indexes: Vec<IndexName>) -> Result<()> {
        for index in indexes {
            let Some(lane) = self.lanes.iter().position(|run| run.key.index == index) else {
                continue;
            };
            let Some(mapping) = self.engine.mappings.iter().find(|m| m.index == index) else {
                continue;
            };
            let why = "a reindex restarts the rebuild, which was parked or restaging (O20)";
            let detach = sink::Detach::new(why).live_only(!self.engine.options.backfill);
            match self.engine.erasing().detach(mapping, &detach).await {
                Err(refused) => {
                    tracing::warn!(%index, %refused, "the rebuild is not restarted; it goes on as it was");
                    continue;
                }
                Ok(Ok(sink::Recorded::Kept)) => self.detached(lane, why.to_owned(), None).await?,
                Ok(Ok(_)) => continue,
                Ok(Err(error)) => {
                    // The record may have landed: as for a probe's detach,
                    // nothing of the lane is written until the clear has
                    // read and deleted what it left.
                    if let Some(run) = self.lanes.get_mut(lane) {
                        if matches!(run.health.health, LaneHealth::Restaging { .. }) {
                            run.health.restage_failed(Instant::now());
                        }
                        run.health.detach_unsure = true;
                        self.engine.store_lane(&run.key, &run.health, false);
                    }
                    tracing::warn!(%index, %error, "could not detach the rebuild to restart it; it goes on as it was once what the detach may have left is cleared");
                    continue;
                }
            }
            match self.engine.rebuild(mapping).await {
                Ok((attempts, target)) => self.rebuilding(&index, attempts, target),
                Err(error) => self.owe_rebuild(&index, &error.to_string()),
            }
        }
        Ok(())
    }

    /// Take `lane` as detached: a staging during the run found it so.
    async fn adopt_detached(&mut self, lane: usize) -> Result<()> {
        let Some(run) = self.lanes.get(lane) else {
            return Ok(());
        };
        let (reason, through) = match self.engine.lane_health(&run.key) {
            LaneHealth::Detached {
                reason, through, ..
            } => (reason, through),
            _ => ("a staging found the index detached".to_owned(), None),
        };
        self.detached(lane, reason, through).await
    }

    /// Acknowledge, unwritten, the items of detached lanes taken so far, in
    /// the order they were taken.
    async fn acknowledge_discards(&mut self) -> Result<()> {
        for (handle, lane, seq) in std::mem::take(&mut self.discards) {
            self.acknowledged(handle, lane, Some(seq), false).await?;
        }
        Ok(())
    }

    /// `parts` go back unlanded: their walks' marks move no further.
    fn hold_walks(&mut self, parts: &[Part]) {
        for part in parts {
            if let Some(run) = self.lanes.get_mut(part.lane) {
                run.walked.hold(part.seq);
            }
        }
    }

    /// Record how far `lane`'s backfill got, when a record is due, as a
    /// flight beside the writes, holding no slot. Like a write, it starts now,
    /// and one that completes on its first poll is handed back.
    fn record_walked(&mut self, lane: usize) -> Option<Landed> {
        let engine = self.engine;
        let run = self.lanes.get_mut(lane)?;
        // A mark is recorded only for the backfill it belongs to (walked.rs).
        run.walked
            .discard_unless(|ticket| engine.answers(&run.key.index, ticket));
        let mark = run.walked.due(Instant::now())?;
        let index = run.key.index.clone();
        let flight = self.next_flight;
        self.next_flight += 1;
        self.recording.push((flight, lane));
        let sink = &self.engine.sink;
        let record = async move {
            let started = Instant::now();
            let result = sink.record_walked(&index, mark.as_str()).await;
            Landed {
                flight,
                outcome: Outcome::Record(result),
                took: started.elapsed(),
            }
        };
        self.flights.start(record.boxed())
    }

    /// A checkpoint returned. A failed one costs only redone work after a
    /// restart: it is logged and tried again when the next is due.
    fn record_returned(&mut self, flight: u64, result: sink::Result<()>) {
        let Some(at) = self.recording.iter().position(|(id, _)| *id == flight) else {
            return;
        };
        let (_, lane) = self.recording.swap_remove(at);
        let Some(run) = self.lanes.get_mut(lane) else {
            return;
        };
        run.walked.record_returned(result.is_ok());
        match result {
            Ok(()) => self.engine.observer.on_walk_recorded(&run.key),
            Err(error) => {
                tracing::warn!(lane = %run.key, %error, "could not record how far the backfill got; it is tried again in a while")
            }
        }
    }

    /// Record the run's first failure, blamed on `lanes` when they caused it
    /// (none: a failure no lane caused): the next run puts a barrier on those
    /// lanes only.
    fn fail(&mut self, error: EngineError, lanes: &[usize]) {
        if self.failure.is_none() {
            let names: Vec<String> = lanes
                .iter()
                .filter_map(|lane| self.lanes.get(*lane))
                .map(|lane| lane.key.to_string())
                .collect();
            tracing::error!(%error, lanes = ?names, writes_in_flight = self.flights.len(), "the sink engine's run failed; waiting for the writes in flight");
            self.failure = Some(error);
            self.failed_lanes = lanes.to_vec();
        }
    }

    /// Acknowledge an item. A lane it leaves quiet with a written position not
    /// yet searchable gets an empty caught-up write first, so the last writes
    /// of a burst don't wait out the refresh interval (or, with automatic
    /// refresh off, for traffic that may not come); the acknowledgement waits
    /// for it, so a drain does too.
    ///
    /// `oldest`: the item was the oldest unfinished one in lane order, so the
    /// sink moved forward (the supervisor's measure of progress), unless the
    /// run has already failed.
    ///
    /// `wants`: whether a caught-up write is wanted, when the caller already
    /// read it from the fences.
    async fn acknowledge(
        &mut self,
        handle: Box<dyn AckHandle>,
        lane: usize,
        seq: u64,
        build: Option<u64>,
        oldest: bool,
        wants: Option<bool>,
    ) -> Result<()> {
        let item = Unacknowledged {
            handle,
            lane,
            seq,
            build,
            documents: None,
        };
        self.acknowledge_item(item, oldest, wants).await
    }

    /// [`acknowledge`](Self::acknowledge) for a part that was written: while
    /// its acknowledgement waits for a caught-up write, its documents still
    /// count as unfinished for admission.
    async fn acknowledge_written(
        &mut self,
        part: Part,
        oldest: bool,
        wants: Option<bool>,
    ) -> Result<()> {
        let item = Unacknowledged {
            handle: part.handle,
            lane: part.lane,
            seq: part.seq,
            build: part.batch.build,
            documents: Some(part.documents),
        };
        // Let go of the batch before acknowledging it, so the lane frees it as
        // the acknowledgement lands.
        drop(part.batch);
        self.acknowledge_item(item, oldest, wants).await
    }

    async fn acknowledge_item(
        &mut self,
        item: Unacknowledged,
        oldest: bool,
        wants: Option<bool>,
    ) -> Result<()> {
        let Unacknowledged {
            handle,
            lane,
            seq,
            build,
            documents,
        } = item;
        if self.detached > 0 && self.lane_detached(lane) {
            drop(documents);
            return self.acknowledged(handle, lane, Some(seq), false).await;
        }
        if let Some(key) = self.owed_refresh(lane, wants) {
            let waiting = Refreshing {
                handle: Some(handle),
                lane,
                seq: Some(seq),
                build,
                documents,
                oldest,
                covers_below: 0,
                again: false,
            };
            return self.start_refresh(vec![(waiting, key)]).await;
        }
        drop(documents);
        // A caught-up write of the lane already out may not cover what just
        // landed: the lane is checked again when it returns.
        if self.failure.is_none() {
            for (_, refreshing) in &mut self.refreshing {
                if refreshing.lane == lane {
                    refreshing.again = true;
                }
            }
        }
        self.acknowledged(handle, lane, Some(seq), oldest).await
    }

    /// What a backfill item of `lane` that is done with passes as `wants`:
    /// the fences' `owed_behind_backfill`.
    fn owed_behind_backfill(&self, lane: usize) -> Option<bool> {
        let run = self.lanes.get(lane)?;
        Some(
            self.engine
                .lock_fences()
                .owed_behind_backfill(&run.key, Instant::now()),
        )
    }

    /// The lane's key, if it is quiet (nothing of it waiting, in flight or on
    /// the lane, the run not failed) with a written position a caught-up write
    /// would make searchable. `wants` short-cuts the fences when known.
    fn owed_refresh(&self, lane: usize, wants: Option<bool>) -> Option<LaneKey> {
        let run = self.lanes.get(lane)?;
        let quiet = self.failure.is_none()
            && !self.window.iter().any(|queued| queued.lane == lane)
            && !self.lane_in_flight(lane)
            && run.consumer.is_empty();
        let wanted = quiet
            && wants.unwrap_or_else(|| {
                self.engine
                    .lock_fences()
                    .wants_a_caught_up_write(&run.key, Instant::now())
            });
        wanted.then(|| run.key.clone())
    }

    /// At the start of a run, one empty caught-up write over every quiet lane
    /// with a written position not yet searchable: the run before may have
    /// ended before sending it (a failure stops them), and nothing else would
    /// until new traffic. A new process has no such position; the sink's own
    /// start covers what an earlier process left.
    async fn owe_opening_refreshes(&mut self) -> Result<()> {
        let owed: Vec<(Refreshing, LaneKey)> = (0..self.lanes.len())
            .filter_map(|lane| {
                let key = self.owed_refresh(lane, None)?;
                Some((
                    Refreshing {
                        handle: None,
                        lane,
                        seq: None,
                        build: None,
                        documents: None,
                        oldest: false,
                        covers_below: 0,
                        again: false,
                    },
                    key,
                ))
            })
            .collect();
        if owed.is_empty() {
            return Ok(());
        }
        self.start_refresh(owed).await
    }

    /// Start one empty caught-up write covering the lanes of `waiting`, as a
    /// flight, not awaited here: another lane's caught-up write may hold the
    /// sink's one refresh, and only this loop drives it.
    async fn start_refresh(&mut self, waiting: Vec<(Refreshing, LaneKey)>) -> Result<()> {
        let covers_below = self.engine.lock_fences().returned();
        let flight = self.next_flight;
        self.next_flight += 1;
        let mut indexes: Vec<IndexName> = Vec::with_capacity(waiting.len());
        for (mut refreshing, key) in waiting {
            refreshing.covers_below = covers_below;
            if !indexes.contains(&key.index) {
                indexes.push(key.index);
            }
            self.refreshing.push((flight, refreshing));
        }
        let sink = &self.engine.sink;
        let refresh = async move {
            let started = Instant::now();
            let result = sink.write_parts(&[], CaughtUp::Indexes(&indexes)).await;
            Landed {
                flight,
                outcome: Outcome::Refresh(result),
                took: started.elapsed(),
            }
        };
        if let Some(landed) = self.flights.start(refresh.boxed()) {
            Box::pin(self.landed(landed)).await?;
        }
        Ok(())
    }

    /// Acknowledge an item; a landing at the front of its lane is progress.
    async fn acknowledged(
        &mut self,
        handle: Box<dyn AckHandle>,
        lane: usize,
        seq: Option<u64>,
        oldest: bool,
    ) -> Result<()> {
        handle.ack().await?;
        if self.holding > 0
            && let Some(seq) = seq
        {
            self.held_acknowledged(lane, seq);
        }
        // Acknowledged: the item leaves its lane's F9 account (14.10), the
        // one place it does.
        if self.superseding > 0
            && let Some(seq) = seq
            && let Some(account) = self
                .lanes
                .get_mut(lane)
                .and_then(|run| run.account.as_mut())
        {
            account.remove(&seq);
            self.prune_superseded(lane);
        }
        if oldest && self.failure.is_none() && self.lanes.get(lane).is_some_and(|run| run.counts) {
            self.engine.advanced.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }

    /// An empty caught-up write returned: its lanes' written positions before
    /// it are searchable, and the items that waited for it are acknowledged. A
    /// lane on which something landed meanwhile is checked again: a write that
    /// returned after this one started is not covered, and may now be its
    /// lane's last (it would wait forever under `Deferred`). A failed one
    /// fails the run; the items come back.
    async fn refresh_returned(
        &mut self,
        flight: u64,
        result: sink::Result<WriteReport>,
        took: Duration,
    ) -> Result<()> {
        let mut waiting: Vec<Refreshing> = Vec::new();
        let mut at = 0;
        while at < self.refreshing.len() {
            if self.refreshing.get(at).is_some_and(|(id, _)| *id == flight) {
                waiting.push(self.refreshing.swap_remove(at).1);
            } else {
                at += 1;
            }
        }
        let Some(covers_below) = waiting.first().map(|refreshing| refreshing.covers_below) else {
            return Ok(());
        };
        let report = match result {
            Ok(report) => report,
            Err(error) => {
                self.fail(error.into(), &[]);
                return Ok(());
            }
        };
        self.engine.observer.on_stage(
            StageTiming::new(Stage::Write, took)
                .work(Work::Live)
                .sink(&self.engine.name),
        );
        if report.refreshes > 0 {
            self.engine
                .observer
                .on_refreshes(&self.engine.name, report.refreshes);
        }
        let keys: Vec<LaneKey> = waiting
            .iter()
            .filter_map(|refreshing| self.lanes.get(refreshing.lane))
            .map(|run| run.key.clone())
            .collect();
        let returned =
            self.engine
                .write_returned(&[], report.visibility, Some((covers_below, &keys)));
        self.next_due = returned.next_due;
        for refreshing in waiting {
            if refreshing.again
                && let Some(key) = self.owed_refresh(refreshing.lane, None)
            {
                let again = Refreshing {
                    again: false,
                    ..refreshing
                };
                self.start_refresh(vec![(again, key)]).await?;
                continue;
            }
            if let Some(handle) = refreshing.handle {
                self.acknowledged(handle, refreshing.lane, refreshing.seq, refreshing.oldest)
                    .await?;
            }
        }
        Ok(())
    }

    fn refresh_due(&mut self) {
        self.next_due = self.engine.lock_fences().next_due();
    }

    /// Remove the window item at `index`, keeping the counts of what waits.
    fn take_from_window(&mut self, index: usize) -> Option<Queued> {
        let queued = self.window.remove(index)?;
        self.count(queued.lane, &queued.item, -1);
        Some(queued)
    }

    fn count(&mut self, lane: usize, item: &Queue, by: isize) {
        let live = match item {
            Queue::Batch { batch, .. } => batch.position.is_some(),
            Queue::Complete { .. } => return,
        };
        let (total, per_lane) = match (live, self.lanes.get_mut(lane)) {
            (true, Some(run)) => (&mut self.live_waiting, Some(&mut run.live_waiting)),
            (false, Some(run)) => (&mut self.backfill_waiting, Some(&mut run.backfill_waiting)),
            (true, None) => (&mut self.live_waiting, None),
            (false, None) => (&mut self.backfill_waiting, None),
        };
        *total = total.saturating_add_signed(by);
        if let Some(per_lane) = per_lane {
            *per_lane = per_lane.saturating_add_signed(by);
        }
    }

    /// Whether nothing still unfinished (waiting or in flight) on `lane` came
    /// before the item at `seq`.
    fn is_oldest(&self, lane: usize, seq: u64) -> bool {
        self.window
            .iter()
            .filter(|queued| queued.lane == lane)
            .all(|queued| queued.seq > seq)
            && self.parts_in_flight(lane).all(|part| part.seq > seq)
            && self
                .lanes
                .get(lane)
                .is_none_or(|run| run.held.iter().all(|held| held.seq > seq))
            && self
                .seeding
                .iter()
                .filter(|(_, seeding)| seeding.lane == lane)
                .all(|(_, seeding)| seeding.seq > seq)
            && self
                .refreshing
                .iter()
                .filter(|(_, refreshing)| refreshing.lane == lane)
                .all(|(_, refreshing)| refreshing.seq.is_none_or(|waiting| waiting > seq))
    }
}

impl SinkEngine {
    /// The indexes `report` holds back, by name, with why: missing, else
    /// blocked, else refused under a `stop` policy (with the refused ids, a
    /// few). Their parts stay unacknowledged; a `skip` rejection is not held.
    fn held_indexes(&self, report: &WriteReport) -> BTreeMap<String, Held> {
        let mut held: BTreeMap<String, Held> = BTreeMap::new();
        for doc in &report.rejected {
            if self.failure_policies.resolve(&doc.index) != FailurePolicy::Stop {
                continue;
            }
            match held
                .entry(doc.index.clone())
                .or_insert_with(|| Held::Refused {
                    ids: Vec::new(),
                    reason: doc.reason.clone(),
                }) {
                Held::Refused { ids, .. } if ids.len() < SHOWN_IDS => {
                    ids.push(shown_id(&doc.id).into_owned());
                }
                _ => {}
            }
        }
        for blocked in &report.blocked {
            held.insert(
                blocked.index.to_string(),
                Held::Blocked(blocked.reason.clone()),
            );
        }
        for missing in &report.missing {
            held.insert(
                missing.index.to_string(),
                Held::Missing(missing.reason.clone()),
            );
        }
        held
    }

    /// Quarantine the rejections of the indexes `landed` accepts (the parts
    /// acknowledged), under their `skip` policy.
    fn quarantine(&self, report: &WriteReport, landed: impl Fn(&str) -> bool) {
        for doc in report.rejected.iter().filter(|doc| landed(&doc.index)) {
            tracing::warn!(
                index = %doc.index,
                id = %shown_id(&doc.id),
                reason = %doc.reason,
                "document rejected by sink; quarantining and continuing",
            );
            self.observer
                .on_document_quarantined(&self.name, &doc.index, &doc.id, &doc.reason);
        }
    }

    /// A write returned: record it, raise each written lane's marks in the
    /// progress (before the caller acknowledges it, so a fence never waits on
    /// an acknowledgement), and tell observers what became applied and
    /// searchable, applied first. One fences lock, and an atomic per mark
    /// that moved.
    fn write_returned(
        &self,
        written: &[(LaneKey, ItemKey)],
        visibility: Visibility,
        caught_up: Option<(u64, &[LaneKey])>,
    ) -> Returned {
        let now = Instant::now();
        let (applied, searchable, returned) = {
            let mut fences = self.lock_fences();
            fences.write_returned(written, visibility, caught_up, now);
            let mut applied: Vec<(LaneKey, ItemKey, Position)> = Vec::new();
            for (lane, _) in written {
                if applied.iter().any(|(seen, _, _)| seen == lane) {
                    continue;
                }
                if let Some((key, position)) = fences.advance_applied(lane) {
                    applied.push((lane.clone(), key, position));
                }
            }
            let searchable = fences.advance_searchable(now);
            let returned = Returned {
                next_due: fences.next_due(),
                wanting: written
                    .iter()
                    .map(|(lane, _)| lane)
                    .filter(|lane| fences.wants_a_caught_up_write(lane, now))
                    .cloned()
                    .collect(),
            };
            (applied, searchable, returned)
        };
        for (lane, key, position) in &applied {
            self.progress.applied(lane, *key);
            self.observer.on_position_applied(lane, *position);
        }
        self.report(&searchable);
        returned
    }

    /// Report the last positions whose time to be searchable has come.
    pub(super) fn report_searchable(&self) {
        let reached = self.lock_fences().advance_searchable(Instant::now());
        self.report(&reached);
    }

    /// Tell the progress and observers which lanes became searchable how
    /// far.
    fn report(&self, searchable: &[(LaneKey, ItemKey, Position)]) {
        for (lane, key, position) in searchable {
            self.progress.searchable(lane, *key);
            self.observer.on_position_searchable(lane, *position);
        }
    }

    /// Whether a `SnapshotComplete` of `index` naming `ticket` would seed it
    /// were it run now: no stop cut its backfill short and it answers the
    /// request outstanding. Logs nothing: asked at every backfill pick.
    fn seeds(&self, index: &IndexName, ticket: Ticket) -> bool {
        !self.lock_skipped().contains(index) && self.answers(index, Some(ticket))
    }

    /// Whether a stop cut `index`'s backfill short: its `SnapshotComplete`
    /// then seeds nothing, and the index is backfilled on the next start.
    fn cut_short(&self, index: &IndexName) -> bool {
        let cut = self.lock_skipped().contains(index);
        if cut {
            tracing::info!(%index, "stopping: its backfill was cut short, so it stays unseeded and is backfilled on the next start");
        }
        cut
    }

    /// Whether a `SnapshotComplete` of `index` naming `ticket` answers an
    /// older request than the one its seed waits for: its backfill was cut
    /// short by a new target, and seeds nothing.
    fn superseded(&self, index: &IndexName, ticket: Ticket) -> bool {
        let superseded = !self.answers(index, Some(ticket));
        if superseded {
            tracing::info!(%index, sink = %self.name, %ticket, "a backfill cut short by a new target completed; it seeds nothing, the fresh one does");
        }
        superseded
    }

    /// Record that `index`'s seed, answering `ticket`, returned: it is
    /// seeded, and no longer waits for its backfill.
    fn seeded(&self, index: &IndexName, ticket: Ticket, took: Duration) {
        self.observer.on_stage(
            StageTiming::new(Stage::Seed, took)
                .work(Work::Backfill)
                .sink(&self.name)
                .index(index),
        );
        self.rebuild_over(index);
        self.observer.on_index_seeded(&self.name, index);
        self.settle(index, ticket);
        tracing::info!(%index, "backfill complete");
    }
}

/// The most refused ids a parked lane names.
const SHOWN_IDS: usize = 5;

/// Why a part of a returned write is held back.
#[derive(Debug, Clone)]
enum Held {
    /// Its index's target is gone.
    Missing(String),
    /// Its index refuses writes for now.
    Blocked(String),
    /// Its seed can't retire the generation reads see, which is blocked.
    SeedBlocked(String),
    /// Documents of it were refused, and its index's `on_error` is `stop`.
    Refused { ids: Vec<String>, reason: String },
}

impl std::fmt::Display for Held {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Held::Missing(reason) => write!(f, "missing: {reason}"),
            Held::Blocked(reason) | Held::SeedBlocked(reason) => write!(f, "blocked: {reason}"),
            Held::Refused { ids, reason } => ParkReason::Refused {
                ids: ids.clone(),
                reason: reason.clone(),
            }
            .fmt(f),
        }
    }
}

/// What a returned write left in the fences.
struct Returned {
    /// When the oldest position comes due, if that is a matter of time.
    next_due: Option<Instant>,
    /// The written lanes that want an empty caught-up write once quiet.
    wanting: Vec<LaneKey>,
}

/// `batch` without the documents `left_out` names; the batch itself when it
/// holds none of them.
fn without(batch: Batch, left_out: impl Fn(&str) -> bool) -> Batch {
    if !batch
        .envelopes
        .iter()
        .any(|envelope| left_out(&envelope.id))
    {
        return batch;
    }
    let envelopes: Vec<Envelope> = batch
        .envelopes
        .iter()
        .filter(|envelope| !left_out(&envelope.id))
        .cloned()
        .collect();
    Batch {
        envelopes: envelopes.into(),
        ..batch
    }
}

/// The ids `report` refused of `lane`'s index.
fn run_rejected(report: &WriteReport, lane: usize, lanes: &[LaneRun]) -> Vec<String> {
    let Some(run) = lanes.get(lane) else {
        return Vec::new();
    };
    report
        .rejected
        .iter()
        .filter(|doc| doc.index == run.key.index.as_ref())
        .map(|doc| doc.id.clone())
        .collect()
}

/// The root keys of `batch`'s documents, in envelope order, matched by index
/// and rendered id against the build's ids the item carries (a superset:
/// documents left out as failed or by F9's `without`; one index's, since each
/// index has its own builder, with the index checked as a guard);
/// `None` when the item carries none, an envelope has no match, or two keys
/// of its index render as its id, and then the probe writes the item itself
/// (F2): never a wrong key.
fn keys_of(batch: &Batch) -> Option<Vec<kernel::RowKey>> {
    let ids = batch.ids.as_ref()?;
    if batch.envelopes.is_empty() {
        return None;
    }
    let mut by_id: HashMap<String, Vec<&kernel::DocumentId>> = HashMap::new();
    for id in ids.iter() {
        by_id.entry(id.rendered()).or_default().push(id);
    }
    batch
        .envelopes
        .iter()
        .map(|envelope| {
            let mut own = by_id
                .get(&envelope.id)?
                .iter()
                .filter(|id| id.index == envelope.index);
            let key = &own.next()?.key;
            // Two keys of one index rendering alike: the envelope can't say
            // which it is, so no keys at all rather than a wrong one.
            own.all(|other| other.key == *key).then(|| key.clone())
        })
        .collect()
}

/// A parked or restaging lane's due time (`None`), or the next delivery of
/// the substitute lane while a lane `awaits` one: one branch of the run's
/// loop for both, so a sink with every lane open polls what `main` polled.
async fn lane_event(
    wake: Option<Instant>,
    substitutes: &mut Option<Box<dyn Consumer<Substitute>>>,
    awaits: bool,
) -> Option<Option<stream::Result<Option<Delivery<Substitute>>>>> {
    match substitutes {
        Some(consumer) if awaits => tokio::select! {
            () = until(wake) => None,
            delivery = consumer.recv() => Some(Some(delivery)),
        },
        _ => {
            until(wake).await;
            None
        }
    }
}

/// Live changes carry a position; a backfill batch has none.
fn work_of(position: Option<Position>) -> Work {
    if position.is_some() {
        Work::Live
    } else {
        Work::Backfill
    }
}

/// Whether two sorted lists of document hashes share none.
fn disjoint(a: &[u64], b: &[u64]) -> bool {
    let (mut a, mut b) = (a.iter().peekable(), b.iter().peekable());
    while let (Some(x), Some(y)) = (a.peek(), b.peek()) {
        match x.cmp(y) {
            Order::Less => {
                a.next();
            }
            Order::Greater => {
                b.next();
            }
            Order::Equal => return false,
        }
    }
    true
}

/// The next delivery of any lane that wants more, with its lane. The `recv`
/// futures (boxed by the port's `async_trait`) are made only when this is
/// first polled, so a `select!` branch disabled for want of room builds
/// nothing on that turn; one is made per wanting lane, and dropping the
/// others loses nothing (a channel receive is cancel-safe).
async fn next_delivery<'a>(
    lanes: &'a mut [LaneRun],
    wanting: &[bool],
) -> (usize, stream::Result<Option<Delivery<LaneItem>>>) {
    let mut receives: Vec<(usize, BoxFuture<'a, _>)> = lanes
        .iter_mut()
        .enumerate()
        .filter(|(lane, _)| wanting.get(*lane).copied().unwrap_or(false))
        .map(|(lane, run)| (lane, run.consumer.recv()))
        .collect();
    std::future::poll_fn(|cx| {
        for (lane, receive) in &mut receives {
            if let std::task::Poll::Ready(delivery) = receive.as_mut().poll(cx) {
                return std::task::Poll::Ready((*lane, delivery));
            }
        }
        std::task::Poll::Pending
    })
    .await
}

/// A document's admission key: a hash of its index and id.
fn document_hash(envelope: &Envelope) -> u64 {
    let mut hasher = DefaultHasher::new();
    envelope.index.as_ref().hash(&mut hasher);
    envelope.id.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn id(index: &str, key: i64) -> kernel::DocumentId {
        kernel::DocumentId {
            index: IndexName::try_new(index).unwrap(),
            key: kernel::RowKey(vec![(
                kernel::ColumnName::try_new("id").unwrap(),
                kernel::GenericValue::BigInt(key),
            )]),
        }
    }

    fn envelope(index: &str, key: i64) -> Envelope {
        Envelope::delete(
            IndexName::try_new(index).unwrap(),
            key.to_string(),
            None,
            chrono::Utc::now(),
        )
    }

    /// Stage 9 (the item carries its build's ids): the keys a fresh build asks
    /// for are matched by rendered id, in envelope order, against a superset
    /// (documents left out have no envelope); an envelope with no match, an
    /// id of another index, or an item with no ids gives none, and the probe
    /// writes the item itself (F2).
    #[test]
    fn a_parked_items_keys_come_from_its_builds_ids_by_rendered_id() {
        let ids = Arc::new(vec![id("orders", 1), id("orders", 2), id("orders", 3)]);
        let batch = |envelopes: Vec<Envelope>, ids: Option<Arc<Vec<kernel::DocumentId>>>| Batch {
            envelopes: envelopes.into(),
            ids,
            ..Batch::default()
        };
        assert_eq!(
            keys_of(&batch(
                vec![envelope("orders", 3), envelope("orders", 1)],
                Some(Arc::clone(&ids))
            )),
            Some(vec![id("orders", 3).key, id("orders", 1).key]),
            "a superset, matched in envelope order"
        );
        assert_eq!(
            keys_of(&batch(vec![envelope("orders", 4)], Some(Arc::clone(&ids)))),
            None,
            "an envelope with no id"
        );
        assert_eq!(
            keys_of(&batch(vec![envelope("users", 1)], Some(Arc::clone(&ids)))),
            None,
            "an id of another index"
        );
        assert_eq!(
            keys_of(&batch(vec![envelope("orders", 1)], None)),
            None,
            "no ids"
        );
    }

    /// Review of `main` at `9b70cd6e`, 1: the guard. A build's ids hold one
    /// index (each index has its own builder); should a list ever hold two
    /// whose ids render alike (`orders` 1 and `users` 1), each index still
    /// finds its own key.
    #[test]
    fn a_rendered_id_shared_by_two_indexes_still_finds_its_key() {
        // Keyed by different columns, so the two keys differ though both
        // render `1`: only the index tells them apart.
        let users = kernel::DocumentId {
            index: IndexName::try_new("users").unwrap(),
            key: kernel::RowKey(vec![(
                kernel::ColumnName::try_new("uid").unwrap(),
                kernel::GenericValue::BigInt(1),
            )]),
        };
        let ids = Arc::new(vec![id("orders", 1), users.clone()]);
        for (index, key) in [
            ("orders", id("orders", 1).key),
            ("users", users.key.clone()),
        ] {
            let batch = Batch {
                envelopes: vec![envelope(index, 1)].into(),
                ids: Some(Arc::clone(&ids)),
                ..Batch::default()
            };
            assert_eq!(keys_of(&batch), Some(vec![key]), "{index}");
        }
    }

    /// Review of `main` at `9b70cd6e`, 3: two keys of one index that render
    /// alike (`a:b`+`c` and `a`+`b:c`) cannot be told apart by the envelope:
    /// no keys, and the probe writes the item itself (F2).
    #[test]
    fn two_keys_rendering_alike_in_one_index_give_no_keys() {
        let composite = |a: &str, b: &str| kernel::DocumentId {
            index: IndexName::try_new("orders").unwrap(),
            key: kernel::RowKey(vec![
                (
                    kernel::ColumnName::try_new("x").unwrap(),
                    kernel::GenericValue::String(a.to_owned()),
                ),
                (
                    kernel::ColumnName::try_new("y").unwrap(),
                    kernel::GenericValue::String(b.to_owned()),
                ),
            ]),
        };
        let first = composite("a:b", "c");
        let second = composite("a", "b:c");
        assert_eq!(first.rendered(), second.rendered());
        let delete = |id: &kernel::DocumentId| {
            Envelope::delete(id.index.clone(), id.rendered(), None, chrono::Utc::now())
        };
        let batch = Batch {
            envelopes: vec![delete(&first)].into(),
            ids: Some(Arc::new(vec![first.clone(), second.clone()])),
            ..Batch::default()
        };
        assert_eq!(keys_of(&batch), None, "ambiguous: probe the item itself");
        let repeated = Batch {
            envelopes: vec![delete(&first)].into(),
            ids: Some(Arc::new(vec![first.clone(), first.clone()])),
            ..Batch::default()
        };
        assert_eq!(
            keys_of(&repeated),
            Some(vec![first.key.clone()]),
            "one key listed twice is not ambiguous"
        );
    }

    /// Stage 9: an item stripped of superseded documents (F9) keeps its
    /// build's id vector as it was, shared, not copied, and its remaining
    /// envelopes still find their keys in it.
    #[test]
    fn a_stripped_item_shares_its_ids_and_still_finds_its_keys() {
        let ids = Arc::new(vec![id("orders", 1), id("orders", 2), id("orders", 3)]);
        let item = Batch {
            envelopes: vec![
                envelope("orders", 1),
                envelope("orders", 2),
                envelope("orders", 3),
            ]
            .into(),
            ids: Some(Arc::clone(&ids)),
            ..Batch::default()
        };
        let stripped = without(item, |id| id == "2");
        assert!(
            stripped
                .ids
                .as_ref()
                .is_some_and(|kept| Arc::ptr_eq(kept, &ids)),
            "the same vector"
        );
        assert_eq!(
            keys_of(&stripped),
            Some(vec![id("orders", 1).key, id("orders", 3).key])
        );
    }

    fn documents(index: &str, keys: std::ops::Range<i64>) -> Documents {
        let envelopes: Arc<[Envelope]> = keys.map(|key| envelope(index, key)).collect();
        Documents::new(&envelopes)
    }

    #[test]
    fn two_sets_are_walked_once_and_answer_as_the_walk_does() {
        let item = documents("users", 0..40);
        let apart = documents("users", 40..80);
        let sharing = documents("users", 39..60);
        let mut compared = Compared::default();
        for _ in 0..3 {
            assert!(item.shares_none_with(&mut compared, &apart));
            assert!(!item.shares_none_with(&mut compared, &sharing));
        }
        assert_eq!(compared.len(), 2);
        assert_eq!(compared.get(&apart.identity), Some(&true));
        assert_eq!(compared.get(&sharing.identity), Some(&false));
    }

    #[test]
    fn an_items_changed_documents_are_compared_afresh() {
        let item = documents("users", 0..40);
        let sharing = documents("users", 39..60);
        let mut compared = Compared::default();
        assert!(!item.shares_none_with(&mut compared, &sharing));
        // The same item written without the shared document: another set.
        let stripped = documents("users", 40..60);
        assert_ne!(stripped.identity, sharing.identity);
        assert!(item.shares_none_with(&mut compared, &stripped));
    }

    #[test]
    fn small_sets_keep_no_answer() {
        let item = documents("users", 0..2);
        let other = documents("users", 1..3);
        let mut compared = Compared::default();
        assert!(!item.shares_none_with(&mut compared, &other));
        assert!(compared.is_empty());
    }

    #[test]
    fn a_document_is_keyed_by_its_index_and_id() {
        let at = |index: &str, id: &str| {
            document_hash(&Envelope::delete(
                IndexName::try_new(index).unwrap(),
                id,
                None,
                chrono::Utc::now(),
            ))
        };
        assert_eq!(at("users", "1"), at("users", "1"));
        assert_ne!(at("users", "1"), at("orders", "1"));
        assert_ne!(at("users", "1"), at("users", "2"));
    }
}
