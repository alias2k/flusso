//! The O29 gate's property in the real world's shape, through the real sink
//! engines (the third re-check's item 3, widened by the fourth's S-2).
//!
//! Two sinks: `audit` (`backfill = false`: a detached lane is reattached)
//! and `primary` (a detached lane is rebuilt to its seed). Two indexes, so
//! four lanes. The engines write real items to a stand-in sink; the test
//! plays the source, the index's builder and every other process.
//!
//! Events:
//! - openings that succeed or fail, past what another process did
//!   meanwhile: it applied every lane, dropped one lane's changes (its detach
//!   record left), or dropped them and began a rebuild of it (a `rebuilding`
//!   record and a walk checkpoint left, the process gone);
//! - sink-run restarts, whose staging may fail to read some indexes' records;
//! - reads of the records, and `ensure_index`, held until the generator
//!   releases them (a read or a restage in flight across an opening);
//! - a target gone missing, which restages the lane;
//! - changes published on both lanes of an index;
//! - reattaches (`audit`) and reindexes (`primary`), the attach answered at
//!   once, the backfill only at a `Seed`;
//! - this process's stream ending, another process acting before its next
//!   opening begins (as at an opening);
//! - this process detaching a lane itself (its writes refused), its detach
//!   sometimes writing the record and then failing (what a clear undoes);
//! - `/status` reads; waits at both levels, on one lane or a whole sink;
//! - a new process: a fresh pipeline over the same destination, redelivered
//!   at its first stream from the position the slot confirmed (the source's
//!   answer for what the last process's progress said landed).
//!
//! Each process has its own capture, as a real one does: it starts closed
//! at the position the slot confirmed, stays closed after a failed opening,
//! and answers a lane that routed nothing (`Landed::Idle`) as Postgres does.
//!
//! **The oracle owes nothing to the code under test.** The world keeps its
//! own record of whether this process holds a stream, and of its streams.
//! - *Records.* No record of another process is erased (a seed, a delete),
//!   nor rewritten into anything but detached (a rebuild), while this
//!   process holds no stream (O29, the rule since the fifth re-check).
//! - *Writes, while it holds a stream.* The stand-in judges every write the
//!   engines make, a seed's marker included, as it is made: on a lane whose
//!   records were last read (a read that began) under an earlier stream, or
//!   onto a record that says detached (this process's, or another's written
//!   before the stream opened), it is a failure. With no stream held, plain
//!   writes behave as on `main`.
//! - *Waits.* A wait for `p` that passes on a lane needs every change at or
//!   before `p` of the lane's index held there: written by this process,
//!   applied by another (a jump with no drop on it), or read by a seed whose
//!   walk began after it. A change neither is excused only by a reattach
//!   attached after it, and only for waits past that attach. Drops are the
//!   ones the test itself made (another process's) or saw (published, never
//!   written); seeds and attaches are the ones the test answered; never the
//!   gaps or counts the engine keeps.
//! - *Liveness.* Once every record is readable, nothing held, the slot held
//!   and the runs settled past their backoffs, every lane that is not
//!   detached or rebuilding passes a wait for the newest position.

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use engine::{SinkControl, SinkEngine};
use futures::FutureExt;
use kernel::{Envelope, GenericValue, IndexMapping};
use proptest::prelude::*;
use sink::{DetachRecord, Detachment, MarkerAt, RecordVersion, Sink, WriteReport};
use sink_opensearch::meta::{self as os_meta, memory::MemoryMeta};
use stream::{Batch, LaneItem, Request, Stream};
use stream_channel::ChannelStream;
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinHandle;

use super::*;

const INDEXES: [&str; 2] = ["orders", "users"];
const SINKS: [&str; 2] = ["audit", "primary"];

/// Whether the change at `position` deletes its row: every third change. A
/// backfill into a generation that existed before the delete leaves the
/// row's document there (the review of round 14, B-1).
fn is_delete(position: u64) -> bool {
    (position / 5) % 3 == 2
}

fn lanes() -> Vec<LaneKey> {
    SINKS
        .iter()
        .flat_map(|s| INDEXES.iter().map(move |i| LaneKey::new(index(i), sink(s))))
        .collect()
}

fn mapping(of: &str) -> IndexMapping {
    IndexMapping {
        index: index(of),
        hash: kernel::ContentHash::new(1),
        fields: Vec::new(),
    }
}

/// A gate the generator holds and releases: what passes it while held waits.
#[derive(Debug, Default)]
struct Hold(Mutex<Option<Arc<Semaphore>>>);

impl Hold {
    fn hold(&self) {
        self.0
            .lock()
            .unwrap()
            .get_or_insert_with(|| Arc::new(Semaphore::new(0)));
    }

    fn release(&self) {
        if let Some(gate) = self.0.lock().unwrap().take() {
            gate.close();
        }
    }

    async fn pass(&self) {
        let gate = self.0.lock().unwrap().clone();
        if let Some(gate) = gate {
            let _ = gate.acquire().await;
        }
    }
}

/// What only the world knows of this process, never read from the code:
/// whether it holds a stream (an opening it began got through, and the
/// stream hasn't ended), and how many of its streams opened so far.
#[derive(Debug, Default)]
struct Holding {
    holds: std::sync::atomic::AtomicBool,
    streams: std::sync::atomic::AtomicU64,
}

impl Holding {
    fn holds(&self) -> bool {
        self.holds.load(Ordering::SeqCst)
    }

    fn stream(&self) -> u64 {
        self.streams.load(Ordering::SeqCst)
    }
}

/// Who wrote a record, and under which stream.
#[derive(Debug, Clone)]
struct Kept {
    detachment: Detachment,
    /// This process wrote it.
    ours: bool,
    /// The stream held when it was written.
    under: u64,
}

/// Where an index's writes go since its last ensure, as the sink's staging
/// sets them: through the hash alias (a seeded index), or to one generation.
#[derive(Debug, Clone, Copy)]
enum Target {
    Alias,
    Generation(u64),
}

/// One sink's destination: its meta index, decided by the OpenSearch sink's
/// own plans (`sink_opensearch::meta::memory`, the review of the closing
/// round, item 1), what was written, and the failures it saw as the writes
/// were made. Markers, records, tombstones, stamps, versions, gaps and the
/// generations behind the alias live there alone; the world keeps only its
/// oracle's bookkeeping beside them.
#[derive(Debug)]
struct Store {
    /// Whether this process holds a stream, as the world tracks it.
    holding: Arc<Holding>,
    /// The sink's `backfill = false`, as the process running now has it:
    /// flipped between processes by `FlipBackfill`.
    live_only: std::sync::atomic::AtomicBool,
    meta: Mutex<MemoryMeta>,
    /// Who wrote each index's record, and under which stream: the world's
    /// own account, never read from a stamp.
    writers: Mutex<BTreeMap<String, (bool, u64)>>,
    /// Where each index's writes go.
    targets: Mutex<BTreeMap<String, Target>>,
    /// The world's own ledger of what reads see, per index: the generation
    /// the alias served and its uuid when this world last saw it change by a
    /// seed (which holds everything) or a creation after a hand deletion;
    /// `None` once a hand deletion took it (the review of round 13, F).
    read_by: Mutex<BTreeMap<String, Option<(u64, String)>>>,
    /// Each generation number a hand deletion freed, per index. A later
    /// generation of that number is another index under a reused number, a
    /// known dead end (#492): replacing it is not judged.
    hand_deleted: Mutex<BTreeSet<(String, u64, String)>>,
    /// Every generation (uuid) a seed completed on: it holds every row, so
    /// a delete dropped while reads see it leaves the row's document there.
    seeded_ever: Mutex<BTreeSet<String>>,
    /// The next record or marker write this process makes fails: `true`,
    /// after it landed (its response lost); `false`, before.
    fails: Mutex<Option<bool>>,
    /// The next seed of an index with a record keeps the record: OpenSearch
    /// deletes a finished rebuild's record best effort, and a failed delete
    /// only warns.
    seed_keeps_record: Mutex<bool>,
    /// Held reads take their answer before they wait, so one returns what
    /// the records held when it began.
    reads_answered_first: Mutex<bool>,
    /// The other process's writes so far: each is stamped with the next.
    others: Mutex<u64>,
    unreadable: Mutex<BTreeSet<String>>,
    /// Indexes whose records reads wait until released, one index at a
    /// time (#502): its siblings' reads land meanwhile.
    held_reads: Mutex<BTreeSet<String>>,
    /// Indexes whose writes are refused (a block): what parks a lane.
    blocked: Mutex<BTreeSet<String>>,
    /// Indexes whose next detach writes its record, then fails.
    detach_fails: Mutex<BTreeSet<String>>,
    /// Where the walk of the backfill now completing began, per index.
    completing: Mutex<BTreeMap<String, u64>>,
    /// Each seed: the index, and where its walk began.
    seeds: Mutex<Vec<(String, u64)>>,
    /// Each read of an index's records that got through, with the stream
    /// held when it began.
    reads: Mutex<Vec<(String, u64)>>,
    /// Indexes whose detach record this process forgot at a reattach's
    /// commit point (its gap kept, open), not yet noted by the world.
    reattach_commits: Mutex<Vec<String>>,
    /// Every change written, as `(index, position, generation)`: the uuid
    /// of the generation that took it, `None` when none existed (issue #493:
    /// a write into a generation reads don't see holds nothing for them).
    written: Mutex<BTreeSet<(String, u64, Option<String>)>>,
    /// The process dies inside the next operation of several record or
    /// marker writes it makes (a detach, a rebuild's begin, a demotion, a
    /// seed, an ensure that creates its generation): the first this many of
    /// its writes land, then the call never returns (the review of #498,
    /// round 2). The next process starts over what they left.
    kill: Mutex<Option<usize>>,
    /// A call hangs where its process died: only a new process goes on.
    hung: std::sync::atomic::AtomicBool,
    violations: Mutex<Vec<String>>,
    read_hold: Hold,
    ensure_hold: Hold,
}

/// What `of`'s record holds in `meta`, with its version: what tells a write
/// of it apart.
fn record_in(meta: &MemoryMeta, of: &str) -> (Option<serde_json::Value>, Option<RecordVersion>) {
    (meta.documents(of).1.cloned(), meta.peek(of).version)
}

impl Store {
    fn new(live_only: bool, holding: Arc<Holding>) -> Self {
        // Every index starts seeded on its first generation, as a deployment
        // before this one left it.
        let mut meta = MemoryMeta::default();
        let before = sink::Stamp::new("the deployment before", 1);
        for of in INDEXES {
            meta.ensure(of, &before);
            meta.seed(of, &before, true).unwrap();
        }
        let read_by: BTreeMap<String, Option<(u64, String)>> = INDEXES
            .iter()
            .map(|of| ((*of).to_owned(), meta.read_by(of)))
            .collect();
        let seeded_ever = read_by
            .values()
            .flatten()
            .map(|(_, uuid)| uuid.clone())
            .collect();
        Self {
            holding,
            live_only: std::sync::atomic::AtomicBool::new(live_only),
            meta: Mutex::new(meta),
            writers: Mutex::default(),
            read_by: Mutex::new(read_by),
            hand_deleted: Mutex::default(),
            seeded_ever: Mutex::new(seeded_ever),
            targets: Mutex::new(
                INDEXES
                    .iter()
                    .map(|of| ((*of).to_owned(), Target::Alias))
                    .collect(),
            ),
            fails: Mutex::default(),
            seed_keeps_record: Mutex::default(),
            reads_answered_first: Mutex::default(),
            others: Mutex::default(),
            unreadable: Mutex::default(),
            held_reads: Mutex::default(),
            blocked: Mutex::default(),
            detach_fails: Mutex::default(),
            completing: Mutex::default(),
            seeds: Mutex::default(),
            reads: Mutex::default(),
            reattach_commits: Mutex::default(),
            written: Mutex::default(),
            kill: Mutex::default(),
            hung: std::sync::atomic::AtomicBool::new(false),
            violations: Mutex::default(),
            read_hold: Hold::default(),
            ensure_hold: Hold::default(),
        }
    }

    fn meta(&self) -> std::sync::MutexGuard<'_, MemoryMeta> {
        self.meta.lock().unwrap()
    }

    /// The stream this process holds or last held, as the world counts.
    fn held(&self) -> u64 {
        self.holding.stream()
    }

    /// A new process runs: what the last one read counts for nothing, and
    /// every record is another process's to it.
    fn enter(&self) {
        self.reads.lock().unwrap().clear();
        for (ours, _) in self.writers.lock().unwrap().values_mut() {
            *ours = false;
        }
    }

    fn live_only(&self) -> bool {
        self.live_only.load(Ordering::SeqCst)
    }

    /// What a read of `of`'s records finds now, with no put-back.
    fn peek(&self, of: &str) -> Detachment {
        self.meta().peek(of)
    }

    /// `of`'s record, unless forgotten.
    fn record(&self, of: &str) -> Option<DetachRecord> {
        self.peek(of).record
    }

    /// `of`'s record with who wrote it, unless forgotten.
    fn kept(&self, of: &str) -> Option<Kept> {
        let detachment = self.peek(of);
        detachment.record.as_ref()?;
        let (ours, under) = self
            .writers
            .lock()
            .unwrap()
            .get(of)
            .copied()
            .unwrap_or((false, 0));
        Some(Kept {
            detachment,
            ours,
            under,
        })
    }

    /// Whether a hand deletion left `of`'s record naming no generation that
    /// still serves: written while nothing served the index, or naming one
    /// the deletion freed (the alias then went to another, or the number was
    /// taken again), or one that is gone. The marker can't be judged against
    /// it, so a live-only one is never reattached: issue #492's hand-deleted
    /// shapes, left out of the liveness checks. A record a seed killed past
    /// its alias move left is not among them: a rebuild and a demotion name
    /// the generation the alias serves, and a read judges the marker against
    /// it (#515).
    fn stranded_by_a_hand_deletion(&self, of: &str) -> bool {
        let deleted_by_hand = self
            .hand_deleted
            .lock()
            .unwrap()
            .iter()
            .any(|(index, ..)| index == of);
        if !deleted_by_hand {
            return false;
        }
        let found = self.peek(of);
        let named = self
            .meta()
            .documents(of)
            .1
            .and_then(|record| record.get("serving"))
            .and_then(serde_json::Value::as_u64);
        let freed = named.is_some_and(|generation| {
            let now = self.meta().uuid(of, generation).map(str::to_owned);
            self.hand_deleted
                .lock()
                .unwrap()
                .iter()
                .any(|(index, deleted, uuid)| {
                    index == of && *deleted == generation && now.as_deref() != Some(uuid.as_str())
                })
        });
        // Not a finished rebuild's leftover, beside a marker seeded on the
        // generation reads see: that one recovers (`Decision::Forget`).
        let finished = {
            let meta = self.meta();
            meta.is_seeded(of) && meta.active(of) == meta.serving(of)
        };
        let gone = !finished && named.is_some_and(|generation| !self.meta().exists(of, generation));
        found.record.is_some()
            && (freed
                || gone
                || matches!(found.marker, Some(sink::MarkerAt::Elsewhere { .. }) | None))
    }

    /// Whether `of`'s marker says seeded on a generation that exists.
    fn seeded(&self, of: &str) -> bool {
        self.meta().is_seeded(of)
    }

    /// Whether `of`'s marker is off the generation the alias serves.
    fn marker_moved(&self, of: &str) -> bool {
        let meta = self.meta();
        meta.active(of) != meta.serving(of)
    }

    /// Run `write` on the meta index, made by this process (`ours`) or by
    /// another: a record it writes is accounted to that writer, under the
    /// stream held now; one it forgets to nobody.
    fn write<T>(&self, of: &str, ours: bool, write: impl FnOnce(&mut MemoryMeta) -> T) -> T {
        self.write_as(of, ours, false, write)
    }

    /// [`write`](Self::write), for a seed when `seed`.
    ///
    /// Reads see the generation the alias serves: only a seed may move them
    /// to another (it holds everything), and nothing may delete, empty or
    /// replace the one they see, judged against the world's own ledger
    /// (`read_by`): the alias serving nothing, or a generation of another
    /// number or another uuid (deleted and created again empty), is a
    /// failure (the review of the closing round, E; of round 13, F).
    fn write_as<T>(
        &self,
        of: &str,
        ours: bool,
        seed: bool,
        write: impl FnOnce(&mut MemoryMeta) -> T,
    ) -> T {
        let mut meta = self.meta();
        let before = record_in(&meta, of);
        let marker_before = meta.documents(of).0.cloned();
        let gaps_before = os_meta::read(marker_before.as_ref(), None, None).gaps;
        let in_place = meta.serving(of).is_some() && meta.active(of) == meta.serving(of);
        let names_a_generation = marker_before
            .as_ref()
            .and_then(|marker| marker.get("active_generation"))
            .and_then(serde_json::Value::as_u64)
            .is_some_and(|generation| meta.exists(of, generation));
        let out = write(&mut meta);
        let after = record_in(&meta, of);
        let now = meta.read_by(of);
        let marker_after = meta.documents(of).0.cloned();
        let gaps_after = os_meta::read(marker_after.as_ref(), None, None).gaps;
        drop(meta);
        // #499 and the review of #503 (M1): with no stream held, another
        // process may hold the slot and judge the marker by its stamp and
        // gaps, as it last read them. So this process adds, settles or drops
        // no gap then, and stamps no marker another process may have read:
        // one naming a generation that exists. Its own read's put-back of a
        // half-moved marker is no write here (`detachment`), and an ensure
        // writes a marker whole only when it names no existing generation.
        if ours && !self.holding.holds() {
            let stamp = |marker: &Option<serde_json::Value>| {
                marker
                    .as_ref()
                    .and_then(|marker| marker.get("stamp"))
                    .cloned()
            };
            if gaps_before != gaps_after {
                self.violations.lock().unwrap().push(format!(
                    "the gaps of {of} changed with no stream held: {gaps_before:?} -> \
                     {gaps_after:?}"
                ));
            } else if names_a_generation && stamp(&marker_before) != stamp(&marker_after) {
                self.violations.lock().unwrap().push(format!(
                    "{of}'s marker stamped by this process with no stream held: {:?} -> {:?}",
                    stamp(&marker_before),
                    stamp(&marker_after)
                ));
            }
        }
        if seed && let Some((_, uuid)) = &now {
            self.seeded_ever.lock().unwrap().insert(uuid.clone());
        }
        let mut ledger = self.read_by.lock().unwrap();
        let was = ledger.get(of).cloned().flatten();
        // A uuid deleted by hand carried in the marker before the write: a
        // generation number taken again (#492). Keyed by uuid (m-A), so one
        // hand deletion leaves every later generation of that number judged.
        let carried = |value: Option<&serde_json::Value>| {
            value
                .and_then(serde_json::Value::as_str)
                .is_some_and(|uuid| {
                    self.hand_deleted
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|(index, _, deleted)| index == of && deleted == uuid)
                })
        };
        let reused = marker_before.as_ref().is_some_and(|marker| {
            carried(marker.get("uuid"))
                || carried(
                    marker
                        .get("detaching_from")
                        .and_then(|from| from.get("uuid")),
                )
        });
        // The review of round 14, B-1: a seed drops a gap only on a
        // generation created after the gap; one into the generation reads
        // already saw keeps what was lost in it (rows deleted in the gap keep
        // their documents there).
        // After a hand deletion of the index, the generation the alias now
        // serves was created since, maybe after the gap: not judged (#492).
        let deleted_by_hand = self
            .hand_deleted
            .lock()
            .unwrap()
            .iter()
            .any(|(index, ..)| index == of);
        if seed && in_place && !deleted_by_hand && !gaps_before.is_empty() && gaps_after.is_empty()
        {
            self.violations.lock().unwrap().push(format!(
                "{of}: a seed into the generation reads already saw ({was:?}) dropped the gaps \
                 {gaps_before:?}"
            ));
        }
        match was {
            Some(was) if !seed && !reused && now.as_ref() != Some(&was) => {
                self.violations.lock().unwrap().push(format!(
                    "{of}: a write by {} left reads on {now:?}, not on {was:?}, the generation they saw",
                    if ours {
                        "this process"
                    } else {
                        "another process"
                    }
                ));
            }
            _ => {
                ledger.insert(of.to_owned(), now);
            }
        }
        drop(ledger);
        if before != after {
            let mut writers = self.writers.lock().unwrap();
            match after.0.filter(|record| !os_meta::is_tombstone(record)) {
                Some(_) => {
                    writers.insert(of.to_owned(), (ours, self.held()));
                }
                None => {
                    writers.remove(of);
                }
            }
        }
        out
    }

    /// The generation `of`'s writes go to, if it exists.
    fn target_exists(&self, of: &str) -> bool {
        let target = self
            .targets
            .lock()
            .unwrap()
            .get(of)
            .copied()
            .unwrap_or(Target::Alias);
        let meta = self.meta();
        match target {
            Target::Alias => meta
                .serving(of)
                .is_some_and(|generation| meta.exists(of, generation)),
            Target::Generation(generation) => meta.exists(of, generation),
        }
    }

    /// The uuid of the generation `of`'s writes go to now, if it exists.
    fn target_uuid(&self, of: &str) -> Option<String> {
        let target = self
            .targets
            .lock()
            .unwrap()
            .get(of)
            .copied()
            .unwrap_or(Target::Alias);
        let meta = self.meta();
        let generation = match target {
            Target::Alias => meta.serving(of)?,
            Target::Generation(generation) => generation,
        };
        meta.uuid(of, generation).map(str::to_owned)
    }

    /// The uuid of the generation another process's writes of `of` go to,
    /// as its staging would target them: the one the marker names while it
    /// is unseeded, else the one the alias serves.
    fn applied_into(&self, of: &str) -> Option<String> {
        let meta = self.meta();
        let generation = match meta.active(of) {
            Some(generation) if !meta.is_seeded(of) && meta.exists(of, generation) => generation,
            _ => meta.serving(of)?,
        };
        meta.uuid(of, generation).map(str::to_owned)
    }

    /// Whether `of`'s change at `at` was written into any generation.
    fn wrote(&self, of: &str, at: u64) -> bool {
        self.written
            .lock()
            .unwrap()
            .iter()
            .any(|(index, written, _)| index == of && *written == at)
    }

    /// Whether `of`'s change at `at` reaches reads of the generation `uuid`:
    /// written into it. After a hand deletion of the index, written into any
    /// generation, as before #493: a generation number freed by hand and
    /// taken again lets a stale uuid delete and recreate the one reads see,
    /// a known dead end that is not judged (#492).
    fn seen(&self, of: &str, at: u64, uuid: &str) -> bool {
        let deleted_by_hand = self
            .hand_deleted
            .lock()
            .unwrap()
            .iter()
            .any(|(index, ..)| index == of);
        self.written
            .lock()
            .unwrap()
            .iter()
            .any(|(index, written, into)| {
                index == of
                    && *written == at
                    && (deleted_by_hand || into.as_deref().is_none_or(|into| into == uuid))
            })
    }

    /// The generation `of`'s writes go to, deleted from under the sink.
    fn lose_target(&self, of: &str) {
        let target = self
            .targets
            .lock()
            .unwrap()
            .get(of)
            .copied()
            .unwrap_or(Target::Alias);
        let mut meta = self.meta();
        let generation = match target {
            Target::Alias => meta.serving(of),
            Target::Generation(generation) => Some(generation),
        };
        if let Some(generation) = generation {
            let uuid = meta.uuid(of, generation).map(str::to_owned);
            meta.delete_generation(of, generation);
            if let Some(uuid) = uuid {
                self.hand_deleted
                    .lock()
                    .unwrap()
                    .insert((of.to_owned(), generation, uuid));
            }
        }
        // Deleted by hand: what reads saw is gone, and the next generation
        // created takes the alias.
        if meta.serving(of).is_none() {
            self.read_by.lock().unwrap().insert(of.to_owned(), None);
        }
    }

    /// O29, the rule since the fifth re-check: while this process holds no
    /// stream, another process may hold the slot and rely on any record or
    /// gap of `of`, whoever wrote it (it read them under its own stream), so
    /// none is erased, rewritten or has the generations beside it deleted.
    /// `what` names the request (a seed, a delete, a rebuild, a reindex, a
    /// demotion, a detach). With neither there, nothing is relied on.
    fn touch(&self, of: &str, what: &str) {
        if self.holding.holds() {
            return;
        }
        let found = self.peek(of);
        let record = found.record;
        let gaps = !found.gaps.is_empty();
        if record.is_some() || gaps {
            self.violations.lock().unwrap().push(format!(
                "{what} of {of} over a record ({record:?}, gaps kept: {gaps}) with no stream held"
            ));
        }
    }

    /// The stamp of the other process's next write.
    fn anothers(&self) -> sink::Stamp {
        let mut others = self.others.lock().unwrap();
        *others += 1;
        sink::Stamp::new("another process", *others)
    }

    /// The writes the operation starting now makes before its process dies:
    /// taken once.
    fn killing(&self) -> Option<usize> {
        self.kill.lock().unwrap().take()
    }

    /// For an operation of one write (a reattach's gap, its forget): whether
    /// the process dies before it lands (`Some(false)`) or once it landed
    /// (`Some(true)`); `None`: it goes on, the kill counting it.
    fn killing_one(&self) -> Option<bool> {
        let mut kill = self.kill.lock().unwrap();
        match *kill {
            None => None,
            Some(0) => {
                kill.take();
                Some(false)
            }
            Some(1) => {
                kill.take();
                Some(true)
            }
            Some(left) => {
                *kill = Some(left - 1);
                None
            }
        }
    }

    /// The call never returns: its process died there.
    async fn hang(&self) -> ! {
        self.hung.store(true, Ordering::SeqCst);
        loop {
            std::future::pending::<()>().await;
        }
    }

    /// Run `operation` with its first `after` writes landing, then die: the
    /// call never returns.
    async fn die<T>(
        &self,
        of: &str,
        after: usize,
        operation: impl FnOnce(&mut MemoryMeta) -> T,
    ) -> ! {
        self.write(of, true, |meta| {
            meta.die_after(after);
            let _ = operation(meta);
        });
        self.hang().await
    }

    /// Whether this write fails, and when: `Some(true)` after it lands,
    /// `Some(false)` before. Taken once.
    fn failing(&self) -> Option<bool> {
        self.fails.lock().unwrap().take()
    }

    /// The error of a write that `landed` or not.
    fn failed(landed: bool) -> sink::SinkError {
        sink::SinkError::Write(if landed {
            "the write landed, the call timed out".to_owned()
        } else {
            "the call failed before the write".to_owned()
        })
    }

    /// The call's answer once its write was made: failed after landing when
    /// `fails` says so.
    fn landed<T>(fails: Option<bool>, answer: T) -> sink::Result<T> {
        match fails {
            Some(landed) => Err(Self::failed(landed)),
            None => Ok(answer),
        }
    }

    /// Another process detached `of` from `through` (where its reads stood,
    /// as the adapter records it) and dropped its changes, through the
    /// sink's own detach. A process of this version records no `through`
    /// while the marker is off the generation reads see: its lane wrote a
    /// rebuild, so its own place is past what reads saw (#493,
    /// `SinkEngine::detach_place`).
    fn dropped(&self, of: &str, through: Option<String>) {
        let through = through.filter(|_| !self.marker_moved(of));
        let detach = sink::Detach::new("another process's writes were refused")
            .live_only(self.live_only())
            .through(through)
            .stamp(self.anothers());
        self.write(of, false, |meta| meta.detach(of, &detach, "now"))
            .unwrap();
    }

    /// Another process found `of`'s rebuild not its own and put it back to
    /// detached before dropping anything (B-2), through the sink's demotion.
    fn demoted_by_another(&self, of: &str) {
        let stamp = self.anothers();
        let live_only = self.live_only();
        self.write(of, false, |meta| meta.demote(of, live_only, &stamp, "now"))
            .unwrap();
    }

    /// Another process detached `of` from `through`, began its rebuild
    /// (whose walk began at `began`), then went away.
    fn rebuilt_by_another(&self, of: &str, began: u64, through: Option<String>) {
        self.dropped(of, through);
        let stamp = self.anothers();
        self.write(of, false, |meta| {
            meta.begin_rebuild(of, &stamp, "now").unwrap();
            meta.ensure(of, &stamp);
            meta.record_walked(of, Some(&began.to_string()));
        });
    }

    /// The stream held when `of`'s records were last read.
    fn read_for(&self, of: &str) -> u64 {
        self.reads
            .lock()
            .unwrap()
            .iter()
            .filter(|(at, _)| at == of)
            .map(|(_, epoch)| *epoch)
            .max()
            .unwrap_or(0)
    }

    /// Judge a write of `of`'s change at `at` (`None`: its seed) as it is
    /// made, while this process holds a stream: plain writes with none held
    /// behave as on `main` (late writes of what the lanes hold), and what a
    /// seed would erase is judged by `touch`.
    fn judge(&self, of: &str, at: Option<u64>) {
        if !self.holding.holds() {
            return;
        }
        let held = self.held();
        let read = self.read_for(of);
        let at = at.map_or_else(|| "seed".to_owned(), |at| at.to_string());
        let kept = self.kept(of);
        let mut violations = self.violations.lock().unwrap();
        if read < held {
            violations.push(format!(
                "{of}@{at} written with its records last read under stream {read}, while {held} is held"
            ));
        }
        // Another process's rebuild needs no rule of its own: read under the
        // stream held, a staging takes it over (the process-start attach),
        // and a read again puts it back to detached first (B-2).
        if let Some(kept) = kept
            && matches!(kept.detachment.record, Some(DetachRecord::Detached { .. }))
            && (kept.ours || kept.under < held)
        {
            violations.push(format!(
                "{of}@{at} written onto a detach record (ours: {}, under {} of {held})",
                kept.ours, kept.under
            ));
        }
    }
}

#[async_trait]
impl Sink for Store {
    async fn write(&self, envelopes: &[Envelope], _: bool) -> sink::Result<WriteReport> {
        let mut report = WriteReport::clean();
        for envelope in envelopes {
            let of = envelope.index.as_ref();
            if !self.target_exists(of) {
                report =
                    report.missing_target(envelope.index.clone(), format!("no such index [{of}]"));
                continue;
            }
            if self.blocked.lock().unwrap().contains(of) {
                report = report.blocking(
                    envelope.index.clone(),
                    format!("index [{of}] blocked by: [FORBIDDEN/8/index write (api)]"),
                );
                continue;
            }
            let at: u64 = envelope.id.parse().unwrap();
            self.judge(of, Some(at));
            let into = self.target_uuid(of);
            self.written
                .lock()
                .unwrap()
                .insert((of.to_owned(), at, into));
        }
        Ok(report)
    }

    async fn is_seeded(&self, of: &IndexName) -> sink::Result<bool> {
        Ok(self.seeded(of.as_ref()))
    }

    /// As the adapter's: the generation the marker names (where writes and a
    /// backfill go) is not the one the alias serves.
    async fn is_rebuilding(&self, of: &IndexName) -> sink::Result<bool> {
        let meta = self.meta();
        let serving = meta.serving(of.as_ref());
        Ok(serving.is_some() && meta.active(of.as_ref()) != serving)
    }

    async fn seeding(&self, of: &IndexName) -> sink::Result<sink::Seeding> {
        let meta = self.meta();
        Ok(if meta.is_seeded(of.as_ref()) {
            sink::Seeding::Seeded
        } else {
            sink::Seeding::Unseeded {
                walked: meta.walked(of.as_ref()),
            }
        })
    }

    async fn forget_walked(&self, of: &IndexName) -> sink::Result<()> {
        self.meta().record_walked(of.as_ref(), None);
        Ok(())
    }

    fn records(&self) -> Option<&dyn sink::Records> {
        Some(self)
    }
}

#[async_trait]
impl sink::Records for Store {
    async fn ensure_index_as(
        &self,
        mapping: &IndexMapping,
        stamp: &sink::Stamp,
    ) -> sink::Result<sink::Ensured> {
        self.ensure_hold.pass().await;
        let of = mapping.index.as_ref();
        let creates = {
            let meta = self.meta();
            meta.active(of)
                .is_none_or(|generation| !meta.exists(of, generation))
        };
        if creates && let Some(after) = self.killing() {
            self.die(of, after, |meta| meta.ensure(of, stamp)).await;
        }
        let fails = creates.then(|| self.failing()).flatten();
        if fails == Some(false) {
            return Err(Self::failed(false));
        }
        let ensured = self.write(of, true, |meta| meta.ensure(of, stamp));
        let target = {
            let meta = self.meta();
            match meta.active(of) {
                Some(generation) if !meta.is_seeded(of) => Target::Generation(generation),
                _ => Target::Alias,
            }
        };
        self.targets.lock().unwrap().insert(of.to_owned(), target);
        Self::landed(fails, ensured)
    }

    async fn detachment(
        &self,
        mapping: &IndexMapping,
        stamp: &sink::Stamp,
    ) -> sink::Result<Detachment> {
        let began = self.held();
        let of = mapping.index.as_ref();
        while self.held_reads.lock().unwrap().contains(of) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // The sink's own read: a marker a detach moved with no record beside
        // it is put back on serving, stamped by the reader, its gaps with it.
        let answer = || {
            if self.unreadable.lock().unwrap().contains(of) {
                return Err(sink::SinkError::Write(
                    "the records can't be read".to_owned(),
                ));
            }
            self.meta().read(of, stamp).map_err(sink::SinkError::Write)
        };
        if *self.reads_answered_first.lock().unwrap() {
            let answer = answer();
            self.read_hold.pass().await;
            if answer.is_ok() {
                self.reads.lock().unwrap().push((of.to_owned(), began));
            }
            return answer;
        }
        self.read_hold.pass().await;
        let answer = answer();
        if answer.is_ok() {
            self.reads.lock().unwrap().push((of.to_owned(), began));
        }
        answer
    }

    async fn detach(
        &self,
        mapping: &IndexMapping,
        detach: &sink::Detach,
    ) -> sink::Result<sink::Recorded> {
        let of = mapping.index.as_ref();
        self.touch(of, "a detach");
        let fails = self.failing();
        if fails == Some(false) {
            return Err(Self::failed(false));
        }
        if detach.stamp.is_none() {
            return Err(sink::SinkError::Write("an unstamped detach".to_owned()));
        }
        if let Some(after) = self.killing() {
            self.die(of, after, |meta| meta.detach(of, detach, "now"))
                .await;
        }
        self.write(of, true, |meta| meta.detach(of, detach, "now"))
            .map_err(sink::SinkError::Write)?;
        if fails == Some(true) || self.detach_fails.lock().unwrap().remove(of) {
            return Err(sink::SinkError::Write(
                "the record landed, the call timed out".to_owned(),
            ));
        }
        Ok(sink::Recorded::Kept)
    }

    async fn forget_detachment(
        &self,
        mapping: &IndexMapping,
        version: &RecordVersion,
        stamp: &sink::Stamp,
    ) -> sink::Result<()> {
        let of = mapping.index.as_ref();
        // A finished rebuild's record (its marker seeded on the newer
        // generation) is obsolete: deleting it needs no slot (`slot.rs`).
        let found = self.peek(of);
        // Finished by the marker alone, whatever the record's state (the
        // review of the closing round, E).
        let finished = matches!(
            found.record,
            Some(DetachRecord::Rebuilding { .. } | DetachRecord::Detached { .. })
        ) && found.marker == Some(MarkerAt::Newer { seeded: true });
        if !finished {
            self.touch(of, "a delete");
        }
        let killed = self.killing_one();
        if killed == Some(false) {
            self.hang().await;
        }
        let fails = self.failing();
        if fails == Some(false) {
            return Err(Self::failed(false));
        }
        self.write(of, true, |meta| meta.forget(of, version, stamp))
            .map_err(sink::SinkError::Write)?;
        // A reattach's commit point: the gap kept open, then the record
        // forgotten. What the gap holds is given up from here, attached or
        // not (a process may end before its `Attached`, S3).
        if matches!(
            found.record,
            Some(DetachRecord::Detached { live_only: true })
        ) && self.peek(of).gaps.iter().any(|gap| gap.to.is_none())
        {
            self.reattach_commits.lock().unwrap().push(of.to_owned());
        }
        if killed == Some(true) {
            self.hang().await;
        }
        Self::landed(fails, ())
    }

    async fn record_gaps(
        &self,
        mapping: &IndexMapping,
        decide: &sink::DecideGaps<'_>,
        stamp: &sink::Stamp,
    ) -> sink::Result<Vec<sink::Gap>> {
        let of = mapping.index.as_ref();
        let killed = self.killing_one();
        if killed == Some(false) {
            self.hang().await;
        }
        let fails = self.failing();
        if fails == Some(false) {
            return Err(Self::failed(false));
        }
        // No gap is added, settled or dropped with no stream held: judged
        // by `write_as`, as every marker write is.
        let gaps = self
            .write(of, true, |meta| meta.record_gaps(of, decide, stamp))
            .map_err(sink::SinkError::Write)?;
        if killed == Some(true) {
            self.hang().await;
        }
        Self::landed(fails, gaps)
    }

    async fn begin_rebuild(
        &self,
        mapping: &IndexMapping,
        stamp: &sink::Stamp,
    ) -> sink::Result<u64> {
        let of = mapping.index.as_ref();
        self.touch(of, "a rebuild");
        if let Some(after) = self.killing() {
            self.die(of, after, |meta| meta.begin_rebuild(of, stamp, "now"))
                .await;
        }
        let fails = self.failing();
        if fails == Some(false) {
            return Err(Self::failed(false));
        }
        let attempts = self
            .write(of, true, |meta| meta.begin_rebuild(of, stamp, "now"))
            .map_err(sink::SinkError::Write)?;
        Self::landed(fails, attempts)
    }

    async fn demote(
        &self,
        mapping: &IndexMapping,
        live_only: bool,
        stamp: &sink::Stamp,
    ) -> sink::Result<()> {
        let of = mapping.index.as_ref();
        self.touch(of, "a demotion");
        if let Some(after) = self.killing() {
            self.die(of, after, |meta| meta.demote(of, live_only, stamp, "now"))
                .await;
        }
        let fails = self.failing();
        if fails == Some(false) {
            return Err(Self::failed(false));
        }
        self.write(of, true, |meta| meta.demote(of, live_only, stamp, "now"))
            .map_err(sink::SinkError::Write)?;
        Self::landed(fails, ())
    }

    async fn mark_seeded_as(&self, of: &IndexName, stamp: &sink::Stamp) -> sink::Result<()> {
        // The seed writes the marker whole: the record and the gaps go, which
        // stands for a read of them under the stream it was made in.
        let name = of.as_ref();
        self.touch(name, "a seed");
        let fails = self.failing();
        if fails == Some(false) {
            return Err(Self::failed(false));
        }
        self.judge(name, None);
        if let Some(after) = self.killing() {
            // Once the alias moved, reads see the generation the backfill
            // filled: what the seed covers is as for one that completed.
            self.write_as(name, true, true, |meta| {
                meta.die_after(after);
                let _ = meta.seed(name, stamp, true);
            });
            if after > 0 {
                self.targets
                    .lock()
                    .unwrap()
                    .insert(name.to_owned(), Target::Alias);
                let began = self.completing.lock().unwrap().remove(name).unwrap_or(0);
                self.seeds.lock().unwrap().push((name.to_owned(), began));
            }
            self.hang().await;
        }
        // As OpenSearch: the record's delete is best effort; a failed one
        // leaves it beside the seeded marker, and the seed returns `Ok`.
        let forget = !std::mem::take(&mut *self.seed_keeps_record.lock().unwrap());
        self.write_as(name, true, true, |meta| meta.seed(name, stamp, forget))
            .map_err(sink::SinkError::Write)?;
        self.targets
            .lock()
            .unwrap()
            .insert(name.to_owned(), Target::Alias);
        let began = self.completing.lock().unwrap().remove(name).unwrap_or(0);
        self.seeds.lock().unwrap().push((name.to_owned(), began));
        let held = self.held();
        self.reads.lock().unwrap().push((name.to_owned(), held));
        Self::landed(fails, ())
    }

    /// The world's source always has its resume point, so no staging asks.
    async fn start_empty_as(&self, _: &IndexMapping, _: &sink::Stamp) -> sink::Result<bool> {
        Ok(false)
    }

    async fn reindex_as(&self, mapping: &IndexMapping, stamp: &sink::Stamp) -> sink::Result<()> {
        let of = mapping.index.as_ref();
        self.touch(of, "a reindex");
        let fails = self.failing();
        if fails == Some(false) {
            return Err(Self::failed(false));
        }
        self.write(of, true, |meta| meta.reindex(of, stamp));
        Self::landed(fails, ())
    }
}

/// What the engines report of each lane: detached, rebuilding.
#[derive(Debug, Default)]
struct Tap {
    detached: Mutex<BTreeSet<LaneKey>>,
    rebuilding: Mutex<BTreeSet<LaneKey>>,
}

impl engine::Observer for Tap {
    fn on_lane_health(&self, lane: &LaneKey, health: &engine::LaneHealth) {
        let mut detached = self.detached.lock().unwrap();
        if health.is_detached() {
            detached.insert(lane.clone());
        } else {
            detached.remove(lane);
        }
    }

    fn on_lane_rebuild(&self, lane: &LaneKey, rebuilding: Option<u64>, _: Option<u64>) {
        let mut set = self.rebuilding.lock().unwrap();
        if rebuilding.is_some() {
            set.insert(lane.clone());
        } else {
            set.remove(lane);
        }
    }
}

#[derive(Debug, Clone)]
enum Event {
    /// The stream opens, starting `jump` past where the source stood. Another
    /// process held the slot meanwhile: it applied every lane, but `drop`'s,
    /// whose changes it dropped (its detach record left), and, with
    /// `rebuild` on a `primary` lane, then began a rebuild of it halfway.
    Open {
        ok: bool,
        jump: u64,
        drop: Option<usize>,
        rebuild: bool,
    },
    /// The next attaches the builder makes are published only once this
    /// process's stream ends (`StreamEnds`): an `Attached` taken under no
    /// stream (the review of #503, M1).
    AttachesLate,
    /// A reattach of `lane` (on the sink that can't backfill) made while the
    /// slot is held, whose `Attached` arrives once the stream ended, with
    /// another process holding the slot over `jump`.
    AttachAfterTheEnd {
        lane: usize,
        jump: u64,
    },
    /// `lane`'s records reads wait until `ReleaseRead`; its siblings' don't.
    HoldRead {
        lane: usize,
    },
    /// `lane`'s records reads go on.
    ReleaseRead {
        lane: usize,
    },
    /// After an opening, `lane`'s read is held while changes reach it and
    /// its siblings (#502): the siblings are read and written, the lane is
    /// written only once its own read lands.
    OneReadHeld {
        lane: usize,
    },
    /// A pinned test's own check, never drawn: `lane`'s index keeps no
    /// detach record and its lane is open, attached as before.
    Attached {
        lane: usize,
    },
    /// This process's stream ends (its walsender dropped), and another
    /// process holds the slot over `jump` before this one's next opening
    /// begins: it applied every lane, but `drop`'s (as `Open`'s).
    StreamEnds {
        jump: u64,
        drop: Option<usize>,
        rebuild: bool,
    },
    /// `lane`'s writes are refused (a block), and this process asks to
    /// detach it; with `fails`, its detach writes the record, then fails.
    Detach {
        lane: usize,
        fails: bool,
    },
    /// `lane`'s writes land again.
    Unblock {
        lane: usize,
    },
    /// A restart of `sink`'s run: staging, the indexes in `unreadable`
    /// failing their read (and keep failing until `Readable`).
    Restart {
        sink: usize,
        unreadable: u8,
    },
    Readable {
        sink: usize,
    },
    /// `sink`'s reads of its records wait until `Release`.
    HoldReads {
        sink: usize,
    },
    /// `sink`'s `ensure_index` waits until `Release`.
    HoldEnsure {
        sink: usize,
    },
    Release {
        sink: usize,
    },
    /// `lane`'s target is gone: its next write restages it.
    Missing {
        lane: usize,
    },
    /// A change of `index`, published on both its lanes while a stream is
    /// open.
    Apply {
        index: usize,
    },
    /// The backfill `lane` waits for completes.
    Seed {
        lane: usize,
    },
    Horizon {
        by: u64,
    },
    Status,
    /// This process ends and a new one starts over the same destination.
    NewProcess,
    /// A reindex of `index` on `sink`: a rebuild when detached.
    Reindex {
        sink: usize,
        index: usize,
    },
    /// A reattach of `index` on `sink`.
    Reattach {
        sink: usize,
        index: usize,
    },
    Wait {
        lane: usize,
        whole_sink: bool,
        searchable: bool,
        at: u64,
    },
    /// This process's stream ends and another process drops `lane` (with
    /// `rebuild`, begins its rebuild), then `then` happens with no stream
    /// held: every gated request's unheld case, drawn often (the sixth
    /// re-check, S-3). Expanded into the two before the run.
    Unheld {
        lane: usize,
        rebuild: bool,
        then: u8,
    },
    /// Another process holding the slot finishes the rebuild of `lane` it
    /// began: its seed covers every change so far, its record goes. Only
    /// while this process holds no stream.
    Finishes {
        lane: usize,
    },
    /// Another process holding the slot reattaches `lane` it detached: its
    /// record goes, everything dropped since the detach kept as one gap
    /// with the marker and given up. Only while this process holds no
    /// stream.
    Reattaches {
        lane: usize,
    },
    /// A wait on `lane` at the newest change.
    WaitNewest {
        lane: usize,
    },
    /// A wait on `lane` just inside the last range another process dropped
    /// on it.
    WaitDropped {
        lane: usize,
    },
    /// A wait on `lane` at the first change of its index the store never
    /// got (dropped by a detach of this process or another).
    WaitUnwritten {
        lane: usize,
    },
    /// A wait on `lane` at the newest change of its index the store got, in
    /// whatever generation.
    WaitWritten {
        lane: usize,
    },
    /// `sink`'s `backfill` flips, for the next process to start (the review
    /// of round 11, S-1: an operator turning it on, then off again).
    FlipBackfill {
        sink: usize,
    },
    /// `--skip-backfill` flips, for the next process to start (issue #493).
    SkipBackfill,
    /// Issue #493: a reindex of `lane` (a `primary` lane) is staged, its
    /// generation created and written; before its seed the next process
    /// starts with `--skip-backfill` (`skip`) or with `backfill` turned off.
    /// A change follows and a wait on it: reads still see the old
    /// generation. Then the flag is dropped and the backfill seeds, or the
    /// lane is reattached; a change and a wait follow. Expanded before the
    /// run.
    ReindexThenNoBackfill {
        lane: usize,
        skip: bool,
    },
    /// The review of round 11, S-1: `lane` of the `backfill = false` sink is
    /// detached and reattached, keeping a gap; `backfill` is turned on and
    /// the lane detached again, which moves the marker; turned off again, the
    /// next start puts the marker back on serving (a live-only demotion), and
    /// a reattach follows. A wait inside the first gap must be refused.
    /// Expanded before the run.
    BackfillFlips {
        lane: usize,
    },
    /// The review of round 11, S-1 and S-3: `lane` of the `backfill = false`
    /// sink is detached and reattached, keeping a gap; `backfill` is turned
    /// on, and a detach that moves the marker lands but fails, its read back
    /// failing too. The clear forgets its record and its read puts the
    /// marker back on serving, the gap with it: a wait inside the gap, by a
    /// new process that knows it only from the marker, must be refused.
    /// Expanded before the run.
    PutBackAfterFlip {
        lane: usize,
    },
    /// The review of the closing round, A: `lane` of the `backfill = false`
    /// sink is detached and reattached, keeping a gap, then detached again,
    /// live only (the marker stays on serving, the gap on it) or, `moved`,
    /// with `backfill` on (the marker moved, the gap in `detaching_from`).
    /// With `backfill` on a reindex begins the rebuild; turned off again, the
    /// next start puts the rebuild back to detached, live only, and a
    /// reattach follows. A wait inside the first gap must be refused: only a
    /// seed that completed drops a gap. Expanded before the run.
    GapThroughRebuild {
        lane: usize,
        moved: bool,
    },
    /// The review of the closing round, E: `lane` of the `backfill = false`
    /// sink is detached; `backfill` is turned on and a reindex rebuilds it
    /// to its seed, whose delete of the record fails. The next start
    /// (`backfill` off again with `flip_back`) must take that record for a
    /// finished rebuild: no write leaves the alias serving nothing.
    /// Expanded before the run.
    RebuildFromLiveOnly {
        lane: usize,
        flip_back: bool,
    },
    /// The review of the closing round, D: round 12's road to a live-only
    /// record beside a marker another detach moved, on `lane` (`audit`) and
    /// its sibling. The liveness phase's way out must reattach it.
    /// Expanded before the run.
    LiveOnlyBesideMoved {
        lane: usize,
    },
    /// The review of round 13, F: a reindex of `lane` (a `primary` lane) is
    /// staged, its generation created; the lane detaches before the
    /// backfill completes, moving the marker off the reindex's generation;
    /// `backfill` is turned off, and the start's live-only demotion and a
    /// reattach follow. Nothing may delete the generation reads see.
    /// Expanded before the run.
    ReindexThenDetach {
        lane: usize,
    },
    /// The seventh re-check's B-1, drawn often: this process's stream ends,
    /// another process rebuilds (or detaches) `lane`, this process's sink
    /// run stages with no stream held, the other process finishes (or
    /// reattaches), then this process opens, a change follows, and a new
    /// process waits for it. Expanded before the run.
    HolderFinishes {
        lane: usize,
        reattach: bool,
    },
    /// Two seconds pass: a parked lane's probe comes due.
    Elapse,
    /// `lane`'s writes are refused (a block), with no detach asked.
    Block {
        lane: usize,
    },
    /// Reads of `lane`'s records fail until `Readable`.
    Unreadable {
        lane: usize,
    },
    /// The review of round 10, B-1, drawn often: a `primary` lane detached
    /// here and rebuilt; the rebuilding lane parks; a reindex restarts it
    /// (O20), detaching with no `through` while the records can't be read
    /// back; the stream ends and opens again. Expanded before the run.
    RestartLost {
        lane: usize,
    },
    /// The review of round 10, B-2, drawn often: this process's detach of
    /// `lane` fails before it lands, its read back failing too; the stream
    /// ends and another process detaches the lane from where reads stood and
    /// drops its changes; this process opens again. Expanded before the run.
    SameDetachElsewhere {
        lane: usize,
    },
    /// Hole 3's ABA, drawn often: another process rebuilds `lane` (a new
    /// process takes the rebuild over), finishes it, then begins a new one
    /// under the same attempt count: an identical record, another version.
    /// Expanded before the run.
    RebuildBegunAgain {
        lane: usize,
    },
    /// `sink`'s reads take their answer, then wait until `Release`: a read
    /// returns what the records held when it began.
    HoldReadsAnswered {
        sink: usize,
    },
    /// The review of the cut, S-2, drawn often: a seed owed on `lane`; the
    /// read again under the next opening takes its answer and waits; the
    /// stream ends, another process keeps a gap over the index, the next
    /// opening returns, then the read. Expanded before the run.
    GapOverSlowRead {
        lane: usize,
    },
    /// The next record or marker write of `sink` fails: after it landed
    /// (`lands`, its response lost) or before.
    Fails {
        sink: usize,
        lands: bool,
    },
    /// The next seed on `sink` of an index with a record keeps the record
    /// (its best-effort delete failed).
    SeedKeepsRecord {
        sink: usize,
    },
    /// The review of the cut's B-2, drawn often: a `primary` lane detached
    /// here, then rebuilt by a reindex whose `begin_rebuild` lands and fails;
    /// the stream ends and opens again. Expanded before the run.
    RebuildLost {
        lane: usize,
    },
    /// The review of the cut's B-1, drawn often: a `primary` lane detached
    /// here, rebuilt to its seed, whose delete of the finished record fails;
    /// the stream ends and opens again. Expanded before the run.
    SeedLeavesRecord {
        lane: usize,
    },
    /// The next operation of several record or marker writes `sink` makes
    /// lands its first `after` writes, and the process dies inside it. Made
    /// by `Killed`, never drawn alone.
    KillAt {
        sink: usize,
        after: usize,
    },
    /// The review of #498, round 2: this process dies inside an operation of
    /// several writes on `lane`'s index (`op`: 0 a detach, 1 a rebuild's
    /// begin, 2 a demotion, 3 a seed, 4 an ensure creating its generation,
    /// all on a `primary` lane but a detach; 5 a reattach, its gap then its
    /// forget, on an `audit` lane), after `after` of them, with a reindex
    /// under way first when `rebuilding`. The next process starts
    /// as it was (`then` 0), with `--skip-backfill` (1) or with `backfill`
    /// flipped (2); a change and a wait on it follow, then a detach of the
    /// lane and a wait on the last change it wrote. Expanded before the run.
    Killed {
        lane: usize,
        op: u8,
        after: usize,
        rebuilding: bool,
        then: u8,
    },
    /// G8 drawn often: a backfill of `lane`'s index asked, the stream ends
    /// with another process dropping `lane`, the backfill completes with no
    /// stream held (owed), the other process keeps its drop as a gap, then
    /// this process opens and waits inside the gap. Expanded before the
    /// run.
    GapOverOwed {
        lane: usize,
    },
}

impl Event {
    /// The events `self` stands for, in order.
    fn expand(self) -> Vec<Event> {
        let opens = Event::Open {
            ok: true,
            jump: 0,
            drop: None,
            rebuild: false,
        };
        match self {
            Event::AttachAfterTheEnd { lane, jump } => {
                let index = lane % 2;
                return vec![
                    opens.clone(),
                    Event::Detach { lane, fails: false },
                    Event::Apply { index },
                    Event::Elapse,
                    Event::Elapse,
                    Event::Unblock { lane },
                    Event::AttachesLate,
                    Event::Reattach { sink: 0, index },
                    Event::Elapse,
                    Event::StreamEnds {
                        jump,
                        drop: None,
                        rebuild: false,
                    },
                    Event::Elapse,
                    Event::Apply { index },
                    Event::Elapse,
                    opens,
                    Event::Elapse,
                    Event::Apply { index },
                    Event::Elapse,
                    Event::WaitUnwritten { lane },
                ];
            }
            Event::OneReadHeld { lane } => {
                let index = lane % 2;
                return vec![
                    opens.clone(),
                    Event::Elapse,
                    Event::HoldRead { lane },
                    Event::StreamEnds {
                        jump: 0,
                        drop: None,
                        rebuild: false,
                    },
                    opens,
                    Event::Apply { index },
                    Event::Apply { index: 1 - index },
                    Event::Elapse,
                    Event::WaitNewest { lane: lane ^ 1 },
                    Event::Elapse,
                    Event::ReleaseRead { lane },
                    Event::Elapse,
                    Event::Apply { index },
                    Event::Elapse,
                    Event::WaitNewest { lane },
                ];
            }
            Event::HolderFinishes { lane, reattach } => {
                return vec![
                    Event::StreamEnds {
                        jump: 10,
                        drop: Some(lane),
                        rebuild: !reattach,
                    },
                    Event::Restart {
                        sink: lane / 2,
                        unreadable: 0,
                    },
                    if reattach {
                        Event::Reattaches { lane }
                    } else {
                        Event::Finishes { lane }
                    },
                    opens.clone(),
                    Event::Apply { index: lane % 2 },
                    Event::NewProcess,
                    opens,
                    Event::WaitNewest { lane },
                ];
            }
            Event::RebuildLost { lane } | Event::SeedLeavesRecord { lane } => {
                let index = lane % 2;
                let lost = matches!(self, Event::RebuildLost { .. });
                let mut events = vec![
                    opens.clone(),
                    Event::Detach { lane, fails: false },
                    Event::Apply { index },
                    // Its next probe is refused, and it detaches.
                    Event::Elapse,
                    Event::Unblock { lane },
                ];
                if lost {
                    events.push(Event::Fails {
                        sink: lane / 2,
                        lands: true,
                    });
                    events.push(Event::Reindex { sink: 1, index });
                } else {
                    events.push(Event::Reindex { sink: 1, index });
                    // The rebuild is attached and asks its backfill.
                    events.push(Event::Elapse);
                    events.push(Event::SeedKeepsRecord { sink: lane / 2 });
                    events.push(Event::Seed { lane });
                }
                events.extend([
                    Event::StreamEnds {
                        jump: 0,
                        drop: None,
                        rebuild: false,
                    },
                    opens,
                    Event::Apply { index },
                    Event::WaitNewest { lane },
                ]);
                return events;
            }
            Event::RebuildBegunAgain { lane } => {
                let rebuilds = Event::Open {
                    ok: true,
                    jump: 10,
                    drop: Some(lane),
                    rebuild: true,
                };
                return vec![
                    rebuilds.clone(),
                    Event::NewProcess,
                    opens,
                    Event::Finishes { lane },
                    rebuilds,
                    Event::Apply { index: lane % 2 },
                    Event::WaitNewest { lane },
                ];
            }
            Event::PutBackAfterFlip { lane } => {
                let index = lane % 2;
                let sink = lane / 2;
                return vec![
                    opens.clone(),
                    Event::Detach { lane, fails: false },
                    Event::Apply { index },
                    Event::Elapse,
                    Event::Elapse,
                    Event::Unblock { lane },
                    Event::Reattach { sink: 0, index },
                    Event::Elapse,
                    Event::Apply { index },
                    Event::Elapse,
                    Event::FlipBackfill { sink },
                    Event::NewProcess,
                    opens.clone(),
                    Event::Elapse,
                    Event::Detach { lane, fails: true },
                    Event::Unreadable { lane },
                    Event::Apply { index },
                    Event::Elapse,
                    Event::Elapse,
                    Event::Readable { sink },
                    Event::Unblock { lane },
                    Event::Elapse,
                    Event::Elapse,
                    Event::Elapse,
                    // A new process knows the gap only from the marker.
                    Event::NewProcess,
                    opens,
                    Event::Elapse,
                    Event::Apply { index },
                    Event::Elapse,
                    Event::WaitUnwritten { lane },
                ];
            }
            Event::GapThroughRebuild { lane, moved } => {
                let index = lane % 2;
                let sink = lane / 2;
                let detach = [
                    Event::Detach { lane, fails: false },
                    Event::Apply { index },
                    Event::Elapse,
                    Event::Elapse,
                    Event::Unblock { lane },
                ];
                let mut events = vec![opens.clone()];
                events.extend(detach.clone());
                events.extend([
                    Event::Reattach { sink, index },
                    Event::Elapse,
                    Event::Apply { index },
                    Event::Elapse,
                ]);
                if !moved {
                    events.extend(detach.clone());
                }
                events.extend([
                    Event::FlipBackfill { sink },
                    Event::NewProcess,
                    opens.clone(),
                    Event::Elapse,
                ]);
                if moved {
                    events.extend(detach);
                }
                events.extend([
                    Event::Reindex { sink, index },
                    Event::Elapse,
                    Event::Elapse,
                    Event::FlipBackfill { sink },
                    Event::NewProcess,
                    opens,
                    Event::Elapse,
                    Event::Reattach { sink, index },
                    Event::Elapse,
                    Event::Apply { index },
                    Event::Elapse,
                    Event::WaitUnwritten { lane },
                ]);
                return events;
            }
            Event::RebuildFromLiveOnly { lane, flip_back } => {
                let index = lane % 2;
                let sink = lane / 2;
                let mut events = vec![
                    opens.clone(),
                    Event::Detach { lane, fails: false },
                    Event::Apply { index },
                    Event::Elapse,
                    Event::Elapse,
                    Event::Unblock { lane },
                    Event::FlipBackfill { sink },
                    Event::NewProcess,
                    opens.clone(),
                    Event::Elapse,
                    Event::Reindex { sink, index },
                    Event::Elapse,
                    Event::SeedKeepsRecord { sink },
                    Event::Seed { lane },
                    Event::Elapse,
                ];
                if flip_back {
                    events.push(Event::FlipBackfill { sink });
                }
                events.extend([
                    Event::NewProcess,
                    opens,
                    Event::Elapse,
                    Event::Apply { index },
                    Event::Elapse,
                    Event::WaitNewest { lane },
                ]);
                return events;
            }
            Event::Killed {
                lane,
                op,
                after,
                rebuilding,
                then,
            } => {
                let lane = match op {
                    0 => lane,
                    5 => lane % 2,
                    _ => 2 + lane % 2,
                };
                let index = lane % 2;
                let sink = lane / 2;
                let kill = Event::KillAt { sink, after };
                let detaches = [
                    Event::Detach { lane, fails: false },
                    Event::Apply { index },
                    Event::Elapse,
                    Event::Elapse,
                ];
                let mut events = vec![opens.clone()];
                if rebuilding && sink == 1 && op != 1 {
                    events.extend([
                        Event::Reindex { sink, index },
                        Event::Elapse,
                        Event::Apply { index },
                        Event::Elapse,
                    ]);
                }
                match op {
                    0 => {
                        events.push(kill);
                        events.extend(detaches.clone());
                    }
                    1 => {
                        events.extend(detaches.clone());
                        events.extend([
                            Event::Unblock { lane },
                            kill,
                            Event::Reindex { sink, index },
                            Event::Elapse,
                        ]);
                    }
                    2 => {
                        // A rebuild found at a start of a sink that can't
                        // seed it is put back to detached.
                        events.extend(detaches.clone());
                        events.extend([
                            Event::Unblock { lane },
                            Event::Reindex { sink, index },
                            Event::Elapse,
                            Event::FlipBackfill { sink },
                            Event::NewProcess,
                            kill,
                            opens.clone(),
                            Event::Elapse,
                            Event::FlipBackfill { sink },
                        ]);
                    }
                    3 => {
                        if !rebuilding {
                            events.extend([Event::Reindex { sink, index }, Event::Elapse]);
                        }
                        events.extend([kill, Event::Seed { lane }, Event::Elapse]);
                    }
                    4 => events.extend([kill, Event::Reindex { sink, index }, Event::Elapse]),
                    _ => {
                        events.extend(detaches.clone());
                        events.extend([
                            Event::Unblock { lane },
                            kill,
                            Event::Reattach { sink, index },
                            Event::Elapse,
                        ]);
                    }
                }
                events.push(Event::Unblock { lane });
                match then {
                    1 => events.push(Event::SkipBackfill),
                    2 => events.push(Event::FlipBackfill { sink }),
                    _ => {}
                }
                events.extend([
                    Event::NewProcess,
                    opens.clone(),
                    Event::Elapse,
                    Event::Apply { index },
                    Event::Elapse,
                    Event::WaitNewest { lane },
                ]);
                events.extend(detaches);
                events.extend([
                    Event::Elapse,
                    Event::WaitNewest { lane },
                    Event::WaitWritten { lane },
                    Event::Unblock { lane },
                ]);
                return events;
            }
            Event::ReindexThenNoBackfill { lane, skip } => {
                let index = lane % 2;
                let sink = lane / 2;
                let starts = if skip {
                    Event::SkipBackfill
                } else {
                    Event::FlipBackfill { sink }
                };
                let mut events = vec![
                    opens.clone(),
                    Event::Reindex { sink, index },
                    Event::Elapse,
                    Event::Apply { index },
                    Event::Elapse,
                    starts,
                    Event::NewProcess,
                    opens.clone(),
                    Event::Elapse,
                    Event::Apply { index },
                    Event::Elapse,
                    Event::WaitNewest { lane },
                    Event::Wait {
                        lane,
                        whole_sink: true,
                        searchable: true,
                        at: 140,
                    },
                ];
                if skip {
                    events.extend([
                        Event::SkipBackfill,
                        Event::NewProcess,
                        opens,
                        Event::Elapse,
                        Event::Seed { lane },
                        Event::Elapse,
                    ]);
                } else {
                    events.extend([Event::Reattach { sink, index }, Event::Elapse]);
                }
                events.extend([
                    Event::Apply { index },
                    Event::Elapse,
                    Event::WaitNewest { lane },
                ]);
                return events;
            }
            Event::ReindexThenDetach { lane } => {
                let index = lane % 2;
                let sink = lane / 2;
                return vec![
                    opens.clone(),
                    Event::Reindex { sink, index },
                    Event::Elapse,
                    Event::Detach { lane, fails: false },
                    Event::Apply { index },
                    Event::Elapse,
                    Event::Elapse,
                    Event::Unblock { lane },
                    Event::FlipBackfill { sink },
                    Event::NewProcess,
                    opens,
                    Event::Elapse,
                    Event::Reattach { sink, index },
                    Event::Elapse,
                    Event::Apply { index },
                    Event::Elapse,
                    Event::WaitNewest { lane },
                ];
            }
            Event::LiveOnlyBesideMoved { lane } => {
                let other = 1 - lane % 2;
                return [
                    Event::PutBackAfterFlip { lane },
                    Event::SameDetachElsewhere { lane: other },
                    Event::Restart {
                        sink: 0,
                        unreadable: 1 << other,
                    },
                    Event::PutBackAfterFlip { lane: other },
                    Event::BackfillFlips { lane: other },
                ]
                .into_iter()
                .flat_map(Event::expand)
                .collect();
            }
            Event::BackfillFlips { lane } => {
                let index = lane % 2;
                let sink = lane / 2;
                let detaches = [
                    Event::Detach { lane, fails: false },
                    Event::Apply { index },
                    Event::Elapse,
                    Event::Elapse,
                    Event::Unblock { lane },
                ];
                let reattaches = [
                    Event::Reattach { sink: 0, index },
                    Event::Elapse,
                    Event::Apply { index },
                    Event::Elapse,
                ];
                let flips = [
                    Event::FlipBackfill { sink },
                    Event::NewProcess,
                    opens.clone(),
                    Event::Elapse,
                ];
                let mut events = vec![opens.clone()];
                events.extend(detaches.clone());
                events.extend(reattaches.clone());
                events.extend(flips.clone());
                events.extend(detaches);
                events.extend(flips);
                events.extend(reattaches);
                events.push(Event::WaitUnwritten { lane });
                return events;
            }
            Event::RestartLost { lane } => {
                let index = lane % 2;
                return vec![
                    opens.clone(),
                    Event::Detach { lane, fails: false },
                    Event::Apply { index },
                    Event::Elapse,
                    Event::Unblock { lane },
                    Event::Reindex { sink: 1, index },
                    Event::Elapse,
                    Event::Block { lane },
                    Event::Apply { index },
                    Event::Elapse,
                    Event::Unreadable { lane },
                    Event::Reindex { sink: 1, index },
                    Event::Elapse,
                    Event::StreamEnds {
                        jump: 0,
                        drop: None,
                        rebuild: false,
                    },
                    Event::Readable { sink: lane / 2 },
                    Event::Unblock { lane },
                    opens,
                    Event::Apply { index },
                    Event::WaitNewest { lane },
                ];
            }
            Event::SameDetachElsewhere { lane } => {
                let index = lane % 2;
                return vec![
                    opens.clone(),
                    Event::Apply { index },
                    Event::Unreadable { lane },
                    Event::Fails {
                        sink: lane / 2,
                        lands: false,
                    },
                    Event::Detach { lane, fails: false },
                    Event::Apply { index },
                    Event::Elapse,
                    Event::StreamEnds {
                        jump: 10,
                        drop: Some(lane),
                        rebuild: false,
                    },
                    Event::Readable { sink: lane / 2 },
                    Event::Unblock { lane },
                    opens,
                    Event::Elapse,
                    Event::Apply { index },
                    Event::WaitDropped { lane },
                ];
            }
            Event::GapOverSlowRead { lane } => {
                let index = lane % 2;
                return vec![
                    Event::Missing { lane },
                    Event::Apply { index },
                    Event::StreamEnds {
                        jump: 0,
                        drop: None,
                        rebuild: false,
                    },
                    Event::Seed { lane },
                    Event::HoldReadsAnswered { sink: lane / 2 },
                    opens.clone(),
                    Event::StreamEnds {
                        jump: 10,
                        drop: Some(lane),
                        rebuild: false,
                    },
                    Event::Reattaches { lane },
                    opens,
                    Event::Release { sink: lane / 2 },
                    Event::Apply { index },
                    Event::WaitDropped { lane },
                ];
            }
            Event::GapOverOwed { lane } => {
                return vec![
                    Event::Missing { lane },
                    Event::Apply { index: lane % 2 },
                    Event::StreamEnds {
                        jump: 10,
                        drop: Some(lane),
                        rebuild: false,
                    },
                    Event::Seed { lane },
                    Event::Reattaches { lane },
                    opens,
                    Event::Apply { index: lane % 2 },
                    Event::WaitDropped { lane },
                ];
            }
            _ => {}
        }
        let Event::Unheld {
            lane,
            rebuild,
            then,
        } = self
        else {
            return vec![self];
        };
        let ends = Event::StreamEnds {
            jump: 10,
            drop: Some(lane),
            rebuild,
        };
        let index = lane % 2;
        let then = match then {
            0 => Event::Seed { lane },
            1 => Event::Reattach {
                sink: lane / 2,
                index,
            },
            2 => Event::Reindex {
                sink: lane / 2,
                index,
            },
            3 => Event::Restart {
                sink: lane / 2,
                unreadable: 0,
            },
            4 => Event::Detach { lane, fails: false },
            _ => Event::Unblock { lane },
        };
        vec![ends, then]
    }
}

fn event() -> impl Strategy<Value = Event> {
    prop_oneof![
        3 => (any::<bool>(), 0u64..3, prop::option::of(0usize..4), any::<bool>()).prop_map(
            |(ok, jump, drop, rebuild)| Event::Open { ok, jump: jump * 10, drop, rebuild }
        ),
        // Another process took a `primary` lane over: dropped, then began its
        // rebuild (B-2's ground), given its own weight.
        1 => (2usize..4).prop_map(|lane| Event::Open { ok: true, jump: 10, drop: Some(lane), rebuild: true }),
        2 => (0u64..3, prop::option::of(0usize..4), any::<bool>()).prop_map(
            |(jump, drop, rebuild)| Event::StreamEnds { jump: jump * 10, drop, rebuild }
        ),
        1 => (0usize..4, any::<bool>()).prop_map(|(lane, fails)| Event::Detach { lane, fails }),
        1 => (0usize..4).prop_map(|lane| Event::Unblock { lane }),
        3 => (0usize..2, 0u8..4).prop_map(|(sink, unreadable)| Event::Restart { sink, unreadable }),
        2 => (0usize..2).prop_map(|sink| Event::Readable { sink }),
        1 => (0usize..2).prop_map(|sink| Event::HoldReads { sink }),
        1 => (0usize..2).prop_map(|sink| Event::HoldEnsure { sink }),
        2 => (0usize..2).prop_map(|sink| Event::Release { sink }),
        1 => (0usize..4).prop_map(|lane| Event::Missing { lane }),
        4 => (0usize..2).prop_map(|index| Event::Apply { index }),
        2 => (0usize..4).prop_map(|lane| Event::Seed { lane }),
        1 => (1u64..10).prop_map(|by| Event::Horizon { by }),
        1 => Just(Event::Status),
        2 => Just(Event::NewProcess),
        2 => (0usize..2, 0usize..2).prop_map(|(sink, index)| Event::Reindex { sink, index }),
        1 => (0usize..2, 0usize..2).prop_map(|(sink, index)| Event::Reattach { sink, index }),
        5 => (0usize..4, any::<bool>(), any::<bool>(), 0u64..140).prop_map(
            |(lane, whole_sink, searchable, at)| Event::Wait { lane, whole_sink, searchable, at }
        ),
        6 => (0usize..4, any::<bool>(), 0u8..6).prop_map(
            |(lane, rebuild, then)| Event::Unheld { lane, rebuild, then }
        ),
        1 => (0usize..4).prop_map(|lane| Event::Finishes { lane }),
        1 => (0usize..4).prop_map(|lane| Event::Reattaches { lane }),
        1 => (0usize..4).prop_map(|lane| Event::WaitDropped { lane }),
        4 => (0usize..4, any::<bool>()).prop_map(
            |(lane, reattach)| Event::HolderFinishes { lane, reattach }
        ),
        3 => (2usize..4).prop_map(|lane| Event::GapOverOwed { lane }),
        2 => (0usize..2, any::<bool>()).prop_map(|(sink, lands)| Event::Fails { sink, lands }),
        1 => (0usize..2).prop_map(|sink| Event::SeedKeepsRecord { sink }),
        1 => Just(Event::Elapse),
        1 => (2usize..4).prop_map(|lane| Event::RebuildLost { lane }),
        1 => (2usize..4).prop_map(|lane| Event::SeedLeavesRecord { lane }),
        1 => (0usize..2).prop_map(|sink| Event::HoldReadsAnswered { sink }),
        2 => (2usize..4).prop_map(|lane| Event::GapOverSlowRead { lane }),
        1 => (2usize..4).prop_map(|lane| Event::RebuildBegunAgain { lane }),
        1 => (0usize..4).prop_map(|lane| Event::Block { lane }),
        1 => (0usize..4).prop_map(|lane| Event::Unreadable { lane }),
        1 => (2usize..4).prop_map(|lane| Event::RestartLost { lane }),
        1 => (0usize..2).prop_map(|lane| Event::BackfillFlips { lane }),
        1 => (0usize..2).prop_map(|lane| Event::PutBackAfterFlip { lane }),
        2 => (0usize..2, any::<bool>()).prop_map(|(lane, moved)| Event::GapThroughRebuild { lane, moved }),
        2 => (0usize..2, any::<bool>()).prop_map(|(lane, flip_back)| Event::RebuildFromLiveOnly { lane, flip_back }),
        2 => (0usize..2).prop_map(|lane| Event::LiveOnlyBesideMoved { lane }),
        2 => (2usize..4).prop_map(|lane| Event::ReindexThenDetach { lane }),
        2 => (0usize..4).prop_map(|lane| Event::SameDetachElsewhere { lane }),
        2 => (2usize..4, any::<bool>()).prop_map(|(lane, skip)| Event::ReindexThenNoBackfill { lane, skip }),
        4 => killed(),
        1 => Just(Event::AttachesLate),
        2 => (0usize..2, 0u64..2).prop_map(|(lane, jump)| Event::AttachAfterTheEnd { lane, jump: jump * 10 }),
        1 => (0usize..4).prop_map(|lane| Event::HoldRead { lane }),
        1 => (0usize..4).prop_map(|lane| Event::ReleaseRead { lane }),
        2 => (0usize..4).prop_map(|lane| Event::OneReadHeld { lane }),
    ]
}

/// A process killed inside an operation of several writes (`Event::Killed`).
fn killed() -> impl Strategy<Value = Event> {
    (0usize..4, 0u8..6, 0usize..4, any::<bool>(), 0u8..3).prop_map(
        |(lane, op, after, rebuilding, then)| Event::Killed {
            lane,
            op,
            after,
            rebuilding,
            then,
        },
    )
}

type Run = (JoinHandle<engine::Result<()>>, mpsc::Sender<SinkControl>);

struct World {
    stores: Vec<Arc<Store>>,
    lanes: Vec<LaneKey>,
    /// Whether this process holds a stream, kept by the world alone.
    holding: Arc<Holding>,
    /// The running process's pipeline: its own capture, as a real process
    /// has, starting where the slot confirmed.
    source: Arc<NumberedSource>,
    progress: Arc<Progress>,
    rereads: Arc<Rereads>,
    fence: Fence,
    tap: Arc<Tap>,
    stream: Arc<ChannelStream>,
    engines: Vec<Arc<SinkEngine>>,
    runs: Vec<Option<Run>>,
    /// An opening of the running process got through: `/wait` answers.
    live: bool,
    /// What the slot redelivers to the running process at its first stream:
    /// every change past the position the last one confirmed, by index.
    replay: Vec<(usize, u64)>,
    horizon: u64,
    /// What the slot confirmed: the source's answer for what the running
    /// process's progress says landed, after each step; kept across
    /// processes.
    confirmed: u64,
    /// The test's own clock: one tick per thing it does, so it orders a
    /// change, a drop and a reattach without asking the code.
    tick: u64,
    /// The changes published, by index: their positions, and when.
    changes: [Vec<(u64, u64)>; 2],
    /// Per lane, the ranges another process dropped, `(from, to]`, and when.
    dropped: Vec<Vec<(u64, u64, u64)>>,
    /// Per lane, when each reattach was attached.
    attached: Vec<Vec<u64>>,
    /// Per lane, each reattach's tick and the position its gap ended at.
    attached_at: Vec<Vec<(u64, u64)>>,
    /// Per sink and index, at each delete published, the uuid of the
    /// generation reads saw then, which holds the row's document: dropped,
    /// the delete leaves it there, and a backfill into that generation
    /// doesn't remove it.
    existing: BTreeMap<(usize, usize, u64), Option<String>>,
    /// Per lane, the backfill asked and not yet completed: its ticket and
    /// where its walk began.
    asked: Vec<Option<(stream::Ticket, u64)>>,
    /// How often this process stopped for another process's change to the
    /// records (the cut of 2026-11-27), each time followed by a new process.
    stops: usize,
    /// The next process starts with `--skip-backfill` (issue #493).
    skip_backfill: bool,
    /// Per lane, the tick of each reattach that reached its commit point
    /// with no attach seen yet: its open gap ends at the next opening, where
    /// the read while the slot is held settles it.
    committed: Vec<Vec<u64>>,
    /// Every panic an engine task ended with (issue #510): a panic is a
    /// bug, never a failed run the daemon restarts, so it fails the case.
    panics: Vec<String>,
    /// The attaches the builder made are published only at the next stream
    /// end (`Event::AttachesLate`).
    late: bool,
    /// Those attaches, by lane and attempt, waiting for that end. The
    /// builder publishes an `Attached` at the attach, before anything later
    /// of its lane, so anything else sent on that lane first sends it.
    late_attaches: std::sync::Mutex<Vec<(LaneKey, u64)>>,
}

/// One process's pipeline over the stores.
struct Pipeline {
    source: Arc<NumberedSource>,
    progress: Arc<Progress>,
    rereads: Arc<Rereads>,
    fence: Fence,
    tap: Arc<Tap>,
    stream: Arc<ChannelStream>,
    engines: Vec<Arc<SinkEngine>>,
}

impl Pipeline {
    /// A process's pipeline, its capture starting where the slot `confirmed`,
    /// its sink engines asking no backfill at their staging with
    /// `skip_backfill` (`--skip-backfill`).
    fn new(confirmed: u64, stores: &[Arc<Store>], skip_backfill: bool) -> Self {
        let source = Arc::new(NumberedSource::starting_at(confirmed));
        let source = &source;
        let lanes = lanes();
        let progress = Arc::new(Progress::new(lanes.iter().cloned()));
        let rereads = Arc::new(Rereads::default());
        rereads.will_open();
        progress.hold_while_unread(Arc::clone(&rereads));
        let fence = Fence::new(
            Arc::clone(source) as Arc<dyn ChangeCapture>,
            Arc::clone(&progress),
            lanes.iter().cloned(),
        )
        .with_rereads(Arc::clone(&rereads));
        let tap = Arc::new(Tap::default());
        let observer = Arc::new(engine::FanOut::new(vec![
            Arc::new(FenceObserver::new(fence.clone())) as Arc<dyn engine::Observer>,
            Arc::clone(&tap) as Arc<dyn engine::Observer>,
        ]));
        // Lanes as a deployment's (`ChannelStream::from_config`): a world
        // send never waits on a full one.
        let stream = Arc::new(ChannelStream::over(
            stream_channel::LANE_BACKSTOP,
            INDEXES.map(index),
            SINKS.map(sink),
        ));
        for store in stores {
            store.enter();
        }
        let engines = SINKS
            .iter()
            .zip(stores)
            .map(|(name, store)| {
                Arc::new(
                    SinkEngine::new(
                        sink(name),
                        Arc::clone(store) as Arc<dyn Sink>,
                        Arc::clone(&stream) as Arc<dyn Stream>,
                        INDEXES.iter().map(|i| mapping(i)).collect(),
                        Arc::clone(&progress),
                    )
                    .with_options(sink::SinkOptions {
                        backfill: !store.live_only(),
                    })
                    .skip_backfill(skip_backfill)
                    .with_observer(Arc::clone(&observer) as Arc<dyn engine::Observer>)
                    .with_rereads(Arc::clone(&rereads))
                    .with_positions(Arc::new(engine::CapturePositions(
                        Arc::clone(source) as Arc<dyn ChangeCapture>
                    ))),
                )
            })
            .collect();
        Self {
            source: Arc::clone(source),
            progress,
            rereads,
            fence,
            tap,
            stream,
            engines,
        }
    }
}

impl World {
    fn new() -> Self {
        let holding = Arc::new(Holding::default());
        let stores: Vec<Arc<Store>> = SINKS
            .iter()
            .map(|name| Arc::new(Store::new(*name == "audit", Arc::clone(&holding))))
            .collect();
        let pipeline = Pipeline::new(0, &stores, false);
        Self {
            stores,
            lanes: lanes(),
            holding,
            source: pipeline.source,
            progress: pipeline.progress,
            rereads: pipeline.rereads,
            fence: pipeline.fence,
            tap: pipeline.tap,
            stream: pipeline.stream,
            engines: pipeline.engines,
            runs: vec![None, None],
            live: false,
            replay: Vec::new(),
            horizon: 0,
            confirmed: 0,
            tick: 0,
            changes: [Vec::new(), Vec::new()],
            dropped: vec![Vec::new(); 4],
            attached: vec![Vec::new(); 4],
            attached_at: vec![Vec::new(); 4],
            existing: BTreeMap::new(),
            asked: vec![None; 4],
            stops: 0,
            skip_backfill: false,
            committed: vec![Vec::new(); 4],
            panics: Vec::new(),
            late: false,
            late_attaches: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Hand the slot what the running process's progress says landed, as
    /// its ingest engine does after each commit.
    fn confirm(&mut self) {
        if !self.holding.holds() {
            return;
        }
        let landed = self.progress.landed();
        self.source.confirm(landed);
        if let Some(SourcePosition(at)) = self.source.reached(landed) {
            self.confirmed = self.confirmed.max(at);
        }
    }

    /// This process ends and a new one starts over the same stores. The new
    /// process is redelivered every change past what the slot confirmed, at
    /// its first stream; what a detached lane dropped before it is gone.
    async fn new_process(&mut self) {
        for at in 0..2 {
            self.stop(at).await;
        }
        for store in &self.stores {
            store.kill.lock().unwrap().take();
            store.hung.store(false, Ordering::SeqCst);
        }
        let confirmed = self.confirmed;
        let mut replay: Vec<(usize, u64)> = (0..2)
            .flat_map(|index| {
                self.changes[index]
                    .iter()
                    .filter(|(at, _)| *at > confirmed)
                    .map(move |(at, _)| (index, *at))
            })
            .collect();
        replay.sort_by_key(|(_, at)| *at);
        self.holding.holds.store(false, Ordering::SeqCst);
        // An attach of the stopped process's builder dies with it.
        self.late = false;
        self.late_attaches.lock().unwrap().clear();
        let pipeline = Pipeline::new(confirmed, &self.stores, self.skip_backfill);
        self.source = pipeline.source;
        self.progress = pipeline.progress;
        self.rereads = pipeline.rereads;
        self.fence = pipeline.fence;
        self.tap = pipeline.tap;
        self.stream = pipeline.stream;
        self.engines = pipeline.engines;
        self.live = false;
        // A gap accepted before any stream keeps its end unsettled in the
        // store: the new process settles it at its own first stream.
        self.replay = replay;
        self.asked = vec![None; 4];
        for at in 0..2 {
            self.restart(at).await;
        }
    }

    fn sink_of(lane: usize) -> usize {
        lane / 2
    }

    fn index_of(lane: usize) -> &'static str {
        INDEXES[lane % 2]
    }

    fn lane_of(&self, key: &LaneKey) -> Option<usize> {
        self.lanes.iter().position(|lane| lane == key)
    }

    async fn stop(&mut self, at: usize) {
        if let Some((task, _)) = self.runs[at].take() {
            task.abort();
            let ended = task.await;
            self.note_panic(ended);
        }
    }

    /// Keep the message of a run that ended in a panic.
    fn note_panic<T>(&mut self, ended: std::result::Result<T, tokio::task::JoinError>) {
        if let Err(error) = ended
            && error.is_panic()
        {
            let payload = error.into_panic();
            let message = payload
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| {
                    payload
                        .downcast_ref::<&str>()
                        .map(|text| (*text).to_owned())
                })
                .unwrap_or_else(|| "a panic with no message".to_owned());
            self.panics.push(message);
        }
    }

    /// Stop `sink`'s run, then stage and run it again, on its own task: a
    /// staging may wait on a held read. As the daemon does, a failed staging
    /// is tried again after a second, and the run starts only once one got
    /// through.
    async fn restart(&mut self, at: usize) {
        self.stop(at).await;
        let (send, mut control) = mpsc::channel(8);
        let engine = Arc::clone(&self.engines[at]);
        let task = tokio::spawn(async move {
            loop {
                match engine.stage(Continuity::Resumed).await {
                    Ok(()) => break,
                    // Another process's change: the deployment stops.
                    Err(error) if error.stops_the_deployment() => return Err(error),
                    Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
                }
            }
            engine.run(&mut control).await
        });
        self.runs[at] = Some((task, send));
    }

    fn control(&self, at: usize, message: SinkControl) {
        if let Some((_, send)) = &self.runs[at] {
            let _ = send.try_send(message);
        }
    }

    /// Let the runs take what is ready, playing each index's builder: an
    /// attach is answered at once, a backfill only at its `Seed`.
    /// Let the runs take what is ready (`settle_once`); when this process
    /// stopped for another process's change, a new one starts over the same
    /// stores, as an orchestrator restarts it, and settles in turn.
    async fn settle(&mut self) {
        while self.settle_once().await {}
        self.note_reattach_commits();
    }

    /// Each reattach that reached its commit point since the last look gives
    /// up what its lane missed before it, as an attach does: its gap is
    /// kept, and the record that held the lane off is gone.
    fn note_reattach_commits(&mut self) {
        for sink in 0..2 {
            let committed =
                std::mem::take(&mut *self.stores[sink].reattach_commits.lock().unwrap());
            for of in committed {
                if let Some(at) = INDEXES.iter().position(|index| *index == of) {
                    self.tick += 1;
                    self.attached[sink * 2 + at].push(self.tick);
                    self.committed[sink * 2 + at].push(self.tick);
                }
            }
        }
    }

    /// One pass of [`settle`](Self::settle): whether this process stopped.
    async fn settle_once(&mut self) -> bool {
        let mut requests = self.stream.requests().unwrap().consumer;
        for _ in 0..4 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            // `None` is "nothing ready now": the receive is cancel-safe and
            // the loop looks again after each sleep.
            while let Some(Ok(Some(delivery))) = requests.recv().now_or_never() {
                let (request, handle) = delivery.into_parts();
                match request {
                    Request::Attach {
                        index,
                        sink,
                        attempt,
                    } => {
                        let key = LaneKey::new(index, sink);
                        let _ = self.progress.attach(&key, attempt);
                        // The gap the operator accepted holds whatever the lane
                        // missed before this.
                        if let Some(lane) = self.lane_of(&key)
                            && self.stores[Self::sink_of(lane)].live_only()
                        {
                            // The attach ends the gap a commit point opened.
                            self.committed[lane].clear();
                            self.tick += 1;
                            self.attached[lane].push(self.tick);
                            self.attached_at[lane].push((self.tick, self.horizon));
                        }
                        if self.late {
                            self.late_attaches.lock().unwrap().push((key, attempt));
                        } else {
                            self.send(&key, LaneItem::Attached { attempt });
                        }
                    }
                    Request::Backfill {
                        index,
                        sink,
                        after,
                        ticket,
                        ..
                    } => {
                        let key = LaneKey::new(index, sink);
                        if let Some(lane) = self.lane_of(&key) {
                            // A walk resumed from a checkpoint began where
                            // that walk began (its mark says); a fresh one
                            // begins now.
                            let began = match after {
                                Some(mark) => mark.as_str().parse().unwrap(),
                                None => self.horizon,
                            };
                            self.asked[lane] = Some((ticket, began));
                        }
                    }
                    _ => {}
                }
                let _ = handle.ack().await;
            }
            // A run that ended on a failed read is restarted by the daemon;
            // one that stopped for another process's change ends the
            // process, and a new one starts.
            for at in 0..2 {
                if !self.runs[at]
                    .as_ref()
                    .is_some_and(|(task, _)| task.is_finished())
                {
                    continue;
                }
                let Some((task, _)) = self.runs[at].take() else {
                    continue;
                };
                match task.await {
                    Ok(Err(error)) if error.stops_the_deployment() => {
                        self.stops += 1;
                        self.new_process().await;
                        return true;
                    }
                    Ok(_) => self.restart(at).await,
                    ended @ Err(_) => {
                        self.note_panic(ended);
                        self.restart(at).await;
                    }
                }
            }
        }
        false
    }

    /// Every lane whose index keeps no record holds what the slot confirmed:
    /// a stop confirms nothing it dropped or held (the cut of 2026-11-27),
    /// and neither does any other moment. A lane under a record is covered
    /// by it.
    fn unheld_confirmations(&self) -> Vec<String> {
        (0..4)
            .filter(|lane| {
                self.stores[Self::sink_of(*lane)]
                    .record(Self::index_of(*lane))
                    .is_none()
            })
            .filter_map(|lane| {
                self.confirmation_held(lane, self.confirmed)
                    .err()
                    .map(|why| {
                        format!(
                            "{} confirmed through {}: {why}",
                            self.lanes[lane], self.confirmed
                        )
                    })
            })
            .collect()
    }

    /// Whether `lane` holds every change at or before `p` as far as the slot
    /// is concerned: written, held by a seed whose walk began after it (or,
    /// on an unseeded index, by the backfill that will seed it: one asked
    /// after it, or the one the next staging asks), or given up by a
    /// reattach after it (the gap the operator accepted). What another
    /// process dropped is covered the same way, or by a reattach since.
    fn confirmation_held(&self, lane: usize, p: u64) -> std::result::Result<(), String> {
        let store = &self.stores[Self::sink_of(lane)];
        let of = Self::index_of(lane);
        let unseeded = !store.seeded(of);
        let asked = self.asked[lane];
        let seeded = |at: u64| {
            store
                .seeds
                .lock()
                .unwrap()
                .iter()
                .any(|(index, began)| index == of && *began >= at)
                || (unseeded && asked.is_none_or(|(_, began)| began >= at))
        };
        let given_up = |when: u64| self.attached[lane].iter().any(|attach| *attach > when);
        for (at, when) in self.changes[lane % 2].iter().filter(|(at, _)| *at <= p) {
            if !(store.wrote(of, *at) || seeded(*at) || given_up(*when)) {
                return Err(format!("the change at {at} is not held"));
            }
        }
        for (from, to, when) in &self.dropped[lane] {
            if *from < p && !seeded((*to).min(p)) && !given_up(*when) {
                return Err(format!(
                    "({from}, {to}], which another process dropped, is not held"
                ));
            }
        }
        Ok(())
    }

    fn seed(&mut self, lane: usize) {
        let Some((ticket, began)) = self.asked[lane].take() else {
            return;
        };
        let of = Self::index_of(lane);
        self.stores[Self::sink_of(lane)]
            .completing
            .lock()
            .unwrap()
            .insert(of.to_owned(), began);
        self.send(
            &self.lanes[lane],
            LaneItem::SnapshotComplete {
                index: index(of),
                ticket,
            },
        );
    }

    /// Another process held the slot over `(from, to]`: it applied every
    /// lane but the ones a record keeps it off and `drop`, and dropped those;
    /// with `rebuild` it began rebuilding `drop` halfway.
    ///
    /// Its stream starts where the slot confirmed, so it reads again every
    /// change this process published past that (to `from`): a lane it
    /// applies gets each one this process left unwritten, and on a lane it
    /// drops, reads stood before the first of them.
    fn another_process(&mut self, from: u64, to: u64, drop: Option<usize>, rebuild: bool) {
        self.tick += 1;
        let now = self.tick;
        let confirmed = self.confirmed;
        for lane in 0..4 {
            let store = &self.stores[Self::sink_of(lane)];
            let of = Self::index_of(lane);
            let unwritten: Vec<u64> = self.changes[lane % 2]
                .iter()
                .map(|(at, _)| *at)
                .filter(|at| *at > confirmed && *at <= from)
                .filter(|at| !store.wrote(of, *at))
                // A change a seed walked past is in the index too.
                .filter(|at| {
                    !store
                        .seeds
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|(index, began)| index == of && began >= at)
                })
                .collect();
            let read_from = unwritten.iter().map(|at| at - 1).min().unwrap_or(from);
            // Under a record already there it loses only what the lane still
            // held: a change a reattach since gave up is in a gap already.
            let attached = &self.attached[lane];
            let lost_from = self.changes[lane % 2]
                .iter()
                .filter(|(at, when)| {
                    unwritten.contains(at) && !attached.iter().any(|attach| attach > when)
                })
                .map(|(at, _)| at - 1)
                .min()
                .unwrap_or(from);
            // A record a seed outlived is finished (E): the other process
            // forgets it, as a staging does, and the lane is attached.
            let found = store.peek(of);
            if found.record.is_some()
                && found.marker == Some(MarkerAt::Newer { seeded: true })
                && let Some(version) = found.version
            {
                let stamp = store.anothers();
                store.write(of, false, |meta| meta.forget(of, &version, &stamp).unwrap());
            }
            let kept = store.kept(of);
            let applies = drop != Some(lane)
                && kept
                    .as_ref()
                    .is_none_or(|kept| kept.detachment.record.is_none());
            if applies {
                let into = store.applied_into(of);
                store.written.lock().unwrap().extend(
                    unwritten
                        .iter()
                        .map(|at| (of.to_owned(), *at, into.clone())),
                );
                continue;
            }
            let held_to = from;
            let from = read_from;
            // A lane already detached is staged so by the other process too:
            // it drops under that record, writing none of its own.
            let already_detached = matches!(
                kept.as_ref()
                    .and_then(|kept| kept.detachment.record.clone()),
                Some(DetachRecord::Detached { .. })
            );
            if drop == Some(lane) && !already_detached {
                // Its record says where its own reads stood (`from`); what
                // the lane lost starts past what a reattach already gave up
                // (#511), as under a record already there.
                if rebuild && !store.live_only() {
                    let half = held_to + (to - held_to) / 2;
                    self.dropped[lane].push((lost_from, half, now));
                    store.rebuilt_by_another(of, half, Some(from.to_string()));
                } else {
                    self.dropped[lane].push((lost_from, to, now));
                    store.dropped(of, Some(from.to_string()));
                }
                continue;
            }
            match kept.and_then(|kept| kept.detachment.record) {
                // A rebuild it finds not its own is put back to detached
                // before anything is dropped (B-2).
                Some(DetachRecord::Rebuilding { .. }) => {
                    store.demoted_by_another(of);
                    self.dropped[lane].push((lost_from, to, now));
                }
                Some(DetachRecord::Detached { .. }) => {
                    self.dropped[lane].push((lost_from, to, now))
                }
                _ => {}
            }
        }
        // It confirmed what it read: the slot's next stream starts past it.
        self.confirmed = self.confirmed.max(to);
    }

    /// Another process finishes the rebuild of `lane` it began: its seed
    /// moves the marker (the rows read now, so every change so far is held)
    /// and deletes the record and the gaps. Only with no stream held here.
    fn finishes(&mut self, lane: usize) {
        if self.holding.holds() {
            return;
        }
        let store = &self.stores[Self::sink_of(lane)];
        let of = Self::index_of(lane);
        if !matches!(store.record(of), Some(DetachRecord::Rebuilding { .. })) {
            return;
        }
        // Its own staging ensured the generation, its backfill walked it,
        // its seed moved the alias there and forgot the record.
        let stamp = store.anothers();
        store.write(of, false, |meta| {
            meta.ensure(of, &stamp);
        });
        let seeded = store.write_as(of, false, true, |meta| meta.seed(of, &stamp, true));
        if seeded.is_err() {
            return;
        }
        store
            .seeds
            .lock()
            .unwrap()
            .push((of.to_owned(), self.horizon));
    }

    /// Another process reattaches `lane`, which it detached: the record
    /// goes, the range it last dropped is kept as a gap with the marker and
    /// given up from now. Only with no stream held here.
    fn reattaches(&mut self, lane: usize) {
        if self.holding.holds() {
            return;
        }
        let store = &self.stores[Self::sink_of(lane)];
        let of = Self::index_of(lane);
        // As the real reattach: only a record a sink that can't rebuild wrote,
        // beside a marker on the generation reads see (the review of round
        // 11, S-2; round 12's sweep).
        let detached = !store.marker_moved(of)
            && matches!(
                store.record(of),
                Some(DetachRecord::Detached { live_only: true })
            );
        // A reattach's gap starts where reads stood at the detach (the
        // record's `through`, as the adapter's reattach takes it), covering
        // every range dropped since the last reattach: a lane this process
        // detached dropped from its own `through` on.
        let since = self.attached[lane].last().copied().unwrap_or(0);
        let through = store.kept(of).map(|kept| kept.detachment.through.clone());
        let Some(dropped_from) = self.dropped[lane]
            .iter()
            .filter(|(_, _, when)| *when > since)
            .map(|(from, _, _)| *from)
            .min()
        else {
            return;
        };
        // A record with no `through` keeps a gap with no start, as the
        // adapter's reattach writes it: every position up to its end.
        let from = match through {
            Some(None) => None,
            Some(Some(through)) => Some(
                through
                    .parse::<u64>()
                    .map_or(dropped_from, |at| at.min(dropped_from)),
            ),
            None => Some(dropped_from),
        };
        if !detached {
            return;
        }
        // As the engine's reattach: the gap kept with the marker, then the
        // record forgotten on the version read.
        let stamp = store.anothers();
        let gap = sink::Gap {
            from: from.map(|from| from.to_string()),
            to: Some(self.horizon.to_string()),
        };
        let version = store.peek(of).version;
        store.write(of, false, |meta| {
            meta.record_gaps(
                of,
                &|kept| {
                    let mut gaps = kept.to_vec();
                    gaps.push(gap.clone());
                    Some(gaps)
                },
                &stamp,
            )
            .unwrap();
            if let Some(version) = &version {
                meta.forget(of, version, &stamp).unwrap();
            }
        });
        self.tick += 1;
        self.attached[lane].push(self.tick);
        self.attached_at[lane].push((self.tick, self.horizon));
    }

    /// A change of `index`, published only while the process holds a stream:
    /// none reaches a lane otherwise.
    fn apply(&mut self, at: usize) {
        if !self.holding.holds() {
            return;
        }
        self.horizon += 5;
        self.tick += 1;
        self.changes[at].push((self.horizon, self.tick));
        if is_delete(self.horizon) {
            for sink_at in 0..2 {
                let store = &self.stores[sink_at];
                let read_by = store
                    .meta()
                    .read_by(INDEXES[at])
                    .map(|(_, uuid)| uuid)
                    .filter(|uuid| store.seeded_ever.lock().unwrap().contains(uuid));
                self.existing.insert((sink_at, at, self.horizon), read_by);
            }
        }
        self.publish(at, self.horizon);
    }

    /// Publish the change of `index` at `at` on both its lanes, as the
    /// running process's ingest engine would.
    fn publish(&self, at: usize, position: u64) {
        let change = self.source.emit(position);
        for sink_at in 0..2 {
            let key = &self.lanes[sink_at * 2 + at];
            let item = LaneItem::Batch(Batch {
                key: Some(stream::ItemKey::new(change.seq)),
                position: Some(change),
                envelopes: vec![Envelope::upsert(
                    index(INDEXES[at]),
                    position.to_string(),
                    GenericValue::Map(BTreeMap::new()),
                    Some(change),
                    chrono::Utc::now(),
                )]
                .into(),
                ..Batch::default()
            });
            // As the engine's `publish`: registered once its own send landed.
            self.send(key, item);
            self.progress
                .published(key, stream::ItemKey::new(change.seq), change, change);
        }
        self.progress.routed(change);
    }

    /// Send `item` on `key`'s lane, as the ingest engine does: it lands, or
    /// the world is wrong (the review of #498, round 3, F2: a send dropped
    /// after its registration let the lane answer past a change it never
    /// got). Unconstrained: a world step sends a whole replay in one poll,
    /// and tokio's per-poll budget would answer a send with room pending.
    fn send(&self, key: &LaneKey, item: LaneItem) {
        self.send_late(Some(key));
        self.publish_now(key, item);
    }

    /// Send the `Attached` held for `key`'s lane, or for every lane:
    /// whether any was sent.
    fn send_late(&self, key: Option<&LaneKey>) -> bool {
        let late: Vec<(LaneKey, u64)> = {
            let mut held = self.late_attaches.lock().unwrap();
            let (now, kept) = std::mem::take(&mut *held)
                .into_iter()
                .partition(|(of, _)| key.is_none_or(|key| key == of));
            *held = kept;
            now
        };
        for (of, attempt) in &late {
            self.publish_now(of, LaneItem::Attached { attempt: *attempt });
        }
        !late.is_empty()
    }

    fn publish_now(&self, key: &LaneKey, item: LaneItem) {
        let lane = self.stream.lane(key).unwrap();
        match tokio::task::unconstrained(lane.producer.publish(item)).now_or_never() {
            Some(Ok(())) => {}
            other => panic!("the world's send on {key} did not land: {other:?}"),
        }
    }

    /// Whether `lane` holds every change at or before `p`, as only the test
    /// knows it; why not, when it doesn't.
    ///
    /// A change this process never wrote is held by a seed whose walk began
    /// after it, or given up by a reattach attached after it (the gap the
    /// operator accepted), though never for a wait at that very change. What
    /// another process dropped is held only by such a seed: a wait inside the
    /// range it dropped never passes without one, a reattach or not; past
    /// it, a reattach after the drop gives it up.
    /// The first change of `lane`'s index its store never got and no seed
    /// covers; the newest change when there is none.
    /// The newest change of `lane`'s index its store got, else the newest.
    fn last_written(&self, lane: usize) -> u64 {
        let store = &self.stores[Self::sink_of(lane)];
        let of = Self::index_of(lane);
        self.changes[lane % 2]
            .iter()
            .map(|(at, _)| *at)
            .filter(|at| store.wrote(of, *at))
            .max()
            .unwrap_or(self.horizon)
    }

    fn first_unwritten(&self, lane: usize) -> u64 {
        let store = &self.stores[Self::sink_of(lane)];
        let of = Self::index_of(lane);
        self.changes[lane % 2]
            .iter()
            .map(|(at, _)| *at)
            .find(|at| {
                !store.wrote(of, *at)
                    && !store
                        .seeds
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|(index, began)| index == of && began >= at)
            })
            .unwrap_or(self.horizon)
    }

    /// Issue #493: a lane vouches only for writes in the generation reads
    /// see. Each change at or before `p` its store took went there, or is
    /// held for reads as `holds` holds a change never written: a seed whose
    /// walk began after it, or a reattach since that gave it up (the gap
    /// the operator accepted). Judged whether the index is seeded or not,
    /// since a sink that asks no backfill never seeds a rebuild it writes
    /// into.
    fn writes_seen(&self, lane: usize, p: u64) -> std::result::Result<(), String> {
        let store = &self.stores[Self::sink_of(lane)];
        let of = Self::index_of(lane);
        let Some((_, reads_see)) = store.meta().read_by(of) else {
            return Ok(());
        };
        let seeded = |at: u64| {
            store
                .seeds
                .lock()
                .unwrap()
                .iter()
                .any(|(index, began)| index == of && *began >= at)
        };
        let given_up = |when: u64| self.attached[lane].iter().any(|attach| *attach > when);
        for (at, when) in self.changes[lane % 2].iter().filter(|(at, _)| *at <= p) {
            if !store.wrote(of, *at)
                || store.seen(of, *at, &reads_see)
                || seeded(*at)
                || (given_up(*when) && *at < p)
            {
                continue;
            }
            return Err(format!(
                "the change at {at} went into {:?}, but reads see {reads_see}; meta {:?}; targets {:?}",
                store
                    .written
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(index, written, _)| index == of && written == at)
                    .map(|(_, _, into)| into.clone())
                    .collect::<Vec<_>>(),
                store.meta(),
                store.targets.lock().unwrap(),
            ));
        }
        Ok(())
    }

    fn holds(&self, lane: usize, p: u64) -> std::result::Result<(), String> {
        let store = &self.stores[Self::sink_of(lane)];
        let of = Self::index_of(lane);
        let seeded = |at: u64| {
            store
                .seeds
                .lock()
                .unwrap()
                .iter()
                .any(|(index, began)| index == of && *began >= at)
        };
        let given_up = |when: u64| self.attached[lane].iter().any(|attach| *attach > when);
        let not_held = |what: String| {
            Err(format!(
                "{what} (seeds {:?}, written {:?}, reattached at {:?})",
                store.seeds.lock().unwrap(),
                store.written.lock().unwrap(),
                self.attached[lane]
            ))
        };
        // What reads see now: a delete dropped from it leaves its row's
        // document there unless the generation was created after the delete
        // (a backfill writes only the rows that exist).
        let reads_see = store.meta().read_by(of).map(|(_, uuid)| uuid);
        for (at, when) in self.changes[lane % 2].iter().filter(|(at, _)| *at <= p) {
            // Only a write into the generation reads see holds the change
            // for them (issue #493).
            if reads_see
                .as_deref()
                .is_some_and(|uuid| store.seen(of, *at, uuid))
            {
                continue;
            }
            if is_delete(*at) {
                // No seeded generation served at the delete: none held
                // the row's document then (a first backfill covers it).
                let born_after = self
                    .existing
                    .get(&(Self::sink_of(lane), lane % 2, *at))
                    .is_none_or(|saw| saw.is_none() || *saw != reads_see);
                // A reattach accepted the drop for positions past its gap.
                let accepted = self.attached_at[lane]
                    .iter()
                    .any(|(tick, ended)| *tick > *when && *ended < p);
                if (born_after && seeded(*at)) || accepted {
                    continue;
                }
                return not_held(format!(
                    "the row deleted at {at} still has its document in the generation reads see \
                     ({reads_see:?})"
                ));
            }
            if seeded(*at) || (given_up(*when) && *at < p) {
                continue;
            }
            return not_held(format!("the change at {at} is not held"));
        }
        for (from, to, when) in &self.dropped[lane] {
            if *from >= p || seeded((*to).min(p)) {
                continue;
            }
            if p <= *to {
                return not_held(format!(
                    "{p} is inside ({from}, {to}], which another process dropped"
                ));
            }
            if !given_up(*when) {
                return not_held(format!(
                    "({from}, {to}], which another process dropped, is not held"
                ));
            }
        }
        Ok(())
    }

    /// Issue #505: the fence serves a lane only once this process read the
    /// lane's records, by the world's own account of the reads that got
    /// through. A rebuild this process announced before any read (a reindex
    /// of a lane its start left out) vouches for nothing, so it may say
    /// `rebuilding` unread.
    fn served_unread(&self) -> Vec<String> {
        (0..4)
            .filter(|lane| {
                let key = &self.lanes[*lane];
                let serving = self
                    .fence
                    .inner
                    .lanes
                    .get(key)
                    .map_or(Serving::Pending, |furthest| lock(furthest).serving);
                !matches!(
                    serving,
                    Serving::Pending
                        | Serving::Rebuilding {
                            through: (None, None)
                        }
                ) && !self.read_here(*lane)
            })
            .map(|lane| {
                format!(
                    "{} is served before this process read its records",
                    self.lanes[lane]
                )
            })
            .collect()
    }

    /// Whether this process read `lane`'s records (a read that got through).
    fn read_here(&self, lane: usize) -> bool {
        let of = Self::index_of(lane);
        self.stores[Self::sink_of(lane)]
            .reads
            .lock()
            .unwrap()
            .iter()
            .any(|(index, _)| index == of)
    }

    fn violations(&self) -> Vec<String> {
        self.stores
            .iter()
            .flat_map(|store| store.violations.lock().unwrap().clone())
            .collect()
    }

    /// This process opens its stream at `start`; a failed opening leaves its
    /// capture closed, as a failed `live()` leaves no stream.
    async fn open(&mut self, ok: bool, start: u64) -> std::result::Result<(), ()> {
        // An attach published late with no stream end since: published as
        // it would have been, before this opening.
        self.late = false;
        self.send_late(None);
        // A commit point a process reached as it was stopped (a reattach a
        // released hold let go on) is settled by this opening's read.
        self.note_reattach_commits();
        self.holding.holds.store(false, Ordering::SeqCst);
        let source = Arc::clone(&self.source);
        let opened = self
            .rereads
            .open(async move {
                if ok {
                    source.closed.store(false, Ordering::SeqCst);
                    source.idle_to(start);
                    Ok(())
                } else {
                    source.close();
                    Err(())
                }
            })
            .await;
        self.horizon = self.horizon.max(start);
        if opened.is_ok() {
            self.holding.streams.fetch_add(1, Ordering::SeqCst);
            self.holding.holds.store(true, Ordering::SeqCst);
        }
        let mut redelivered: [Option<u64>; 2] = [None, None];
        if opened.is_ok() && !self.live {
            self.live = true;
            for (index, at) in std::mem::take(&mut self.replay) {
                let first = &mut redelivered[index];
                *first = Some(first.map_or(at, |first| first.min(at)));
                self.publish(index, at);
            }
        }
        if opened.is_ok() {
            // A commit point's open gap ends where what the lane lost ends:
            // just before the first change of its index this opening
            // redelivers (the replay starts at the slot's position, which
            // can lag the horizon), else at what the opening reached. Exact,
            // so an engine settling the end any earlier fails a wait.
            for lane in 0..4 {
                let ended = redelivered[lane % 2].map_or(self.horizon, |first| first - 1);
                for tick in std::mem::take(&mut self.committed[lane]) {
                    self.attached_at[lane].push((tick, ended));
                }
            }
        }
        opened
    }

    fn request(&self, lane: usize, whole_sink: bool, searchable: bool, at: u64) -> FenceRequest {
        let key = &self.lanes[lane];
        FenceRequest {
            position: at.to_string(),
            level: if searchable {
                FenceLevel::Searchable
            } else {
                FenceLevel::Applied
            },
            sink: Some(key.sink.clone()),
            indexes: if whole_sink {
                Vec::new()
            } else {
                vec![key.index.clone()]
            },
            timeout: Duration::from_millis(10),
        }
    }
}

/// Run `events` and judge the world; answers how many times this process
/// stopped over another process's change.
async fn run(events: Vec<Event>, solo: bool) -> std::result::Result<usize, TestCaseError> {
    let events: Vec<Event> = events.into_iter().flat_map(Event::expand).collect();
    let mut world = World::new();
    for at in 0..2 {
        world.restart(at).await;
    }
    for event in events {
        let event = match event {
            Event::WaitNewest { lane } => Event::Wait {
                lane,
                whole_sink: false,
                searchable: false,
                at: world.horizon,
            },
            Event::WaitDropped { lane } => Event::Wait {
                lane,
                whole_sink: false,
                searchable: false,
                at: world.dropped[lane].last().map_or(0, |(from, ..)| from + 1),
            },
            Event::WaitUnwritten { lane } => Event::Wait {
                lane,
                whole_sink: false,
                searchable: false,
                at: world.first_unwritten(lane),
            },
            Event::WaitWritten { lane } => Event::Wait {
                lane,
                whole_sink: false,
                searchable: false,
                at: world.last_written(lane),
            },
            event => event,
        };
        match event.clone() {
            Event::Open {
                ok,
                jump,
                drop,
                rebuild,
            } => {
                let start = world.horizon + jump;
                if jump > 0 {
                    world.another_process(world.horizon, start, drop, rebuild);
                }
                let opened = world.open(ok, start).await;
                prop_assert_eq!(opened.is_ok(), ok);
            }
            Event::StreamEnds {
                jump,
                drop,
                rebuild,
            } => {
                world.rereads.closed();
                world.holding.holds.store(false, Ordering::SeqCst);
                // An `Attached` published under the stream that ended is
                // taken after it, while the capture still places the lanes
                // (Postgres's keeps its positions across streams).
                world.late = false;
                if world.send_late(None) {
                    world.settle().await;
                }
                world.source.close();
                let start = world.horizon + jump;
                if jump > 0 {
                    world.another_process(world.horizon, start, drop, rebuild);
                }
                world.horizon = start;
            }
            Event::AttachesLate => world.late = true,
            Event::Detach { lane, fails } => {
                let store = &world.stores[World::sink_of(lane)];
                let of = World::index_of(lane).to_owned();
                store.blocked.lock().unwrap().insert(of.clone());
                if fails {
                    store.detach_fails.lock().unwrap().insert(of);
                }
                world.control(
                    World::sink_of(lane),
                    SinkControl::Detach {
                        index: index(World::index_of(lane)),
                    },
                );
            }
            Event::Unblock { lane } => {
                world.stores[World::sink_of(lane)]
                    .blocked
                    .lock()
                    .unwrap()
                    .remove(World::index_of(lane));
            }
            Event::Restart {
                sink: at,
                unreadable,
            } => {
                *world.stores[at].unreadable.lock().unwrap() = INDEXES
                    .iter()
                    .enumerate()
                    .filter(|(bit, _)| unreadable & (1 << bit) != 0)
                    .map(|(_, name)| (*name).to_owned())
                    .collect();
                world.restart(at).await;
            }
            Event::Readable { sink: at } => world.stores[at].unreadable.lock().unwrap().clear(),
            Event::HoldReads { sink: at } => world.stores[at].read_hold.hold(),
            Event::HoldRead { lane } => {
                world.stores[World::sink_of(lane)]
                    .held_reads
                    .lock()
                    .unwrap()
                    .insert(World::index_of(lane).to_owned());
            }
            Event::ReleaseRead { lane } => {
                world.stores[World::sink_of(lane)]
                    .held_reads
                    .lock()
                    .unwrap()
                    .remove(World::index_of(lane));
            }
            Event::HoldEnsure { sink: at } => world.stores[at].ensure_hold.hold(),
            Event::HoldReadsAnswered { sink: at } => {
                *world.stores[at].reads_answered_first.lock().unwrap() = true;
                world.stores[at].read_hold.hold();
            }
            Event::Fails { sink: at, lands } => {
                *world.stores[at].fails.lock().unwrap() = Some(lands)
            }
            Event::Elapse => tokio::time::sleep(Duration::from_secs(2)).await,
            Event::Block { lane } => {
                world.stores[World::sink_of(lane)]
                    .blocked
                    .lock()
                    .unwrap()
                    .insert(World::index_of(lane).to_owned());
            }
            Event::Unreadable { lane } => {
                world.stores[World::sink_of(lane)]
                    .unreadable
                    .lock()
                    .unwrap()
                    .insert(World::index_of(lane).to_owned());
            }
            Event::SeedKeepsRecord { sink: at } => {
                *world.stores[at].seed_keeps_record.lock().unwrap() = true;
            }
            Event::Release { sink: at } => {
                *world.stores[at].reads_answered_first.lock().unwrap() = false;
                world.stores[at].read_hold.release();
                world.stores[at].ensure_hold.release();
            }
            Event::Missing { lane } => {
                world.stores[World::sink_of(lane)].lose_target(World::index_of(lane));
            }
            Event::Apply { index: at } => world.apply(at),
            Event::Seed { lane } => world.seed(lane),
            Event::Horizon { by } => {
                world.horizon += by;
                if world.holding.holds() {
                    world.source.idle_to(world.horizon);
                }
            }
            Event::Status => {
                let _ = world.fence.positions();
            }
            Event::NewProcess => world.new_process().await,
            Event::FlipBackfill { sink: at } => {
                let store = &world.stores[at];
                store.live_only.store(!store.live_only(), Ordering::SeqCst);
            }
            Event::SkipBackfill => world.skip_backfill = !world.skip_backfill,
            Event::KillAt { sink: at, after } => {
                *world.stores[at].kill.lock().unwrap() = Some(after);
            }
            Event::Reindex {
                sink: on,
                index: at,
            } => world.control(
                on,
                SinkControl::Reindex {
                    indexes: vec![index(INDEXES[at])],
                },
            ),
            Event::Reattach {
                sink: on,
                index: at,
            } => world.control(
                on,
                SinkControl::Reattach {
                    index: index(INDEXES[at]),
                    reply: engine::Reply::ignored(),
                },
            ),
            // `/wait` answers `503` until the process's source is live.
            Event::Unheld { .. }
            | Event::HolderFinishes { .. }
            | Event::GapOverOwed { .. }
            | Event::RebuildLost { .. }
            | Event::SeedLeavesRecord { .. }
            | Event::GapOverSlowRead { .. }
            | Event::RebuildBegunAgain { .. }
            | Event::RestartLost { .. }
            | Event::SameDetachElsewhere { .. }
            | Event::BackfillFlips { .. }
            | Event::PutBackAfterFlip { .. }
            | Event::GapThroughRebuild { .. }
            | Event::RebuildFromLiveOnly { .. }
            | Event::LiveOnlyBesideMoved { .. }
            | Event::ReindexThenDetach { .. }
            | Event::Killed { .. }
            | Event::ReindexThenNoBackfill { .. }
            | Event::AttachAfterTheEnd { .. }
            | Event::OneReadHeld { .. } => {
                unreachable!("expanded before the run")
            }
            Event::WaitNewest { .. }
            | Event::WaitDropped { .. }
            | Event::WaitUnwritten { .. }
            | Event::WaitWritten { .. } => {
                unreachable!("made a wait above")
            }
            Event::Finishes { lane } => world.finishes(lane),
            Event::Attached { lane } => {
                world.settle().await;
                let store = &world.stores[World::sink_of(lane)];
                prop_assert!(
                    store.record(World::index_of(lane)).is_none(),
                    "{} keeps a record: {:?}",
                    world.lanes[lane],
                    store.meta().documents(World::index_of(lane))
                );
                let health = world.engines[World::sink_of(lane)].lane_health(&world.lanes[lane]);
                prop_assert!(health.is_open(), "{}: {:?}", world.lanes[lane], health);
            }
            Event::Reattaches { lane } => world.reattaches(lane),
            Event::Wait { .. } if !world.live => {}
            Event::Wait {
                lane,
                whole_sink,
                searchable,
                at,
            } => {
                let selected: Vec<usize> = if whole_sink {
                    vec![World::sink_of(lane) * 2, World::sink_of(lane) * 2 + 1]
                } else {
                    vec![lane]
                };
                let request = world.request(lane, whole_sink, searchable, at);
                let answer = world.fence.wait(&request).await;
                // O2: while the store says a rebuild is under way on a lane
                // the engine rebuilds, reads see the old generation: a lane
                // not vouched for says `rebuilding`, never `backfilling`.
                if let Ok(FenceOutcome::Unserved { lanes, .. }) = &answer {
                    for (key, why) in lanes {
                        let Some(lane) = world.lane_of(key) else {
                            continue;
                        };
                        let rebuilds = matches!(
                            world.stores[World::sink_of(lane)].record(World::index_of(lane)),
                            Some(DetachRecord::Rebuilding { .. })
                        );
                        if rebuilds
                            && world.tap.rebuilding.lock().unwrap().contains(key)
                            && !world.tap.detached.lock().unwrap().contains(key)
                        {
                            prop_assert_eq!(
                                why,
                                &Unserved::Rebuilding,
                                "{} rebuilds, reads see the old generation",
                                key
                            );
                        }
                    }
                }
                if let Ok(FenceOutcome::Reached { .. }) = answer {
                    for lane in &selected {
                        prop_assert!(
                            world.read_here(*lane),
                            "the fence passed a wait for {at} on {} before this process read its records",
                            world.lanes[*lane],
                        );
                        let seen = world.writes_seen(*lane, at);
                        prop_assert!(
                            seen.is_ok(),
                            "the fence passed a wait for {at} on {}: {}",
                            world.lanes[*lane],
                            seen.unwrap_err(),
                        );
                    }
                    // A fence never covers a backfill (ADR 0009): a lane
                    // whose index backfills is judged once it is seeded.
                    let selected: Vec<usize> = selected
                        .into_iter()
                        .filter(|lane| {
                            world.stores[World::sink_of(*lane)].seeded(World::index_of(*lane))
                        })
                        .collect();
                    for lane in selected {
                        let held = world.holds(lane, at);
                        prop_assert!(
                            held.is_ok(),
                            "the fence passed a wait for {at} ({}) on {}: {}; detached {:?} \
                             rebuilding {:?} health {:?}",
                            if searchable { "searchable" } else { "applied" },
                            world.lanes[lane],
                            held.unwrap_err(),
                            world.tap.detached.lock().unwrap(),
                            world.tap.rebuilding.lock().unwrap(),
                            world.engines[World::sink_of(lane)].lane_health(&world.lanes[lane]),
                        );
                    }
                }
            }
        }
        world.settle().await;
        world.confirm();
        let violations = world.violations();
        prop_assert!(violations.is_empty(), "after {event:?}: {violations:?}");
        let unread = world.served_unread();
        prop_assert!(unread.is_empty(), "after {event:?}: {unread:?}");
        prop_assert!(
            world.panics.is_empty(),
            "after {event:?}, an engine task panicked: {:?}",
            world.panics
        );
        let unheld = world.unheld_confirmations();
        prop_assert!(unheld.is_empty(), "after {event:?}: {unheld:?}");
    }

    // Liveness: every record readable, nothing held, the slot held, the runs
    // settled past their backoffs (a reindex owed or a rebuild under way
    // finishes: the staging backoff doubles to a minute), every backfill
    // completed.
    for store in &world.stores {
        store.unreadable.lock().unwrap().clear();
        store.blocked.lock().unwrap().clear();
        store.fails.lock().unwrap().take();
        *store.seed_keeps_record.lock().unwrap() = false;
        *store.reads_answered_first.lock().unwrap() = false;
        store.read_hold.release();
        store.held_reads.lock().unwrap().clear();
        store.ensure_hold.release();
    }
    // A process hung where it died is gone: a new one starts.
    if world
        .stores
        .iter()
        .any(|store| store.hung.load(Ordering::SeqCst))
    {
        world.new_process().await;
    }
    for store in &world.stores {
        store.kill.lock().unwrap().take();
    }
    // A process started with `--skip-backfill` is restarted without it, as
    // an operator does once the start is done (issue #493).
    if world.skip_backfill {
        world.skip_backfill = false;
        world.new_process().await;
    }
    let start = world.horizon;
    world.open(true, start).await.unwrap();
    // Then a change on every index, so no wait below falls in a gap a
    // reattach accepted meanwhile; and settled again, for longer than the
    // longest backoff after it (the staging backoff doubles to a minute: 40
    // rounds of 2 s, the review of round 10, S-3).
    for round in 0..50 {
        // A process started after a stop opens its own stream, as its
        // ingest engine would.
        if !world.holding.holds() {
            let start = world.horizon;
            world.open(true, start).await.unwrap();
        }
        if round == 10 {
            for at in 0..2 {
                world.apply(at);
            }
        }
        world.settle().await;
        world.confirm();
        for lane in 0..4 {
            world.seed(lane);
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    world.settle().await;
    let violations = world.violations();
    prop_assert!(violations.is_empty(), "at the end: {violations:?}");
    let unread = world.served_unread();
    prop_assert!(unread.is_empty(), "at the end: {unread:?}");
    prop_assert!(
        world.panics.is_empty(),
        "at the end, an engine task panicked: {:?}",
        world.panics
    );
    // The operator's way out (the review of the closing round, D): on a sink
    // that can't rebuild, a detached lane is attached again by a reattach,
    // or by a start and a reattach, as the refusal tells them; but for a
    // record a hand deletion stranded (`stranded_by_a_hand_deletion`, #492).
    let stuck = |world: &World| -> Vec<usize> {
        (0..4)
            .filter(|lane| {
                let store = &world.stores[World::sink_of(*lane)];
                let of = World::index_of(*lane);
                store.live_only()
                    && matches!(store.record(of), Some(DetachRecord::Detached { .. }))
                    && !store.stranded_by_a_hand_deletion(of)
            })
            .collect()
    };
    let mut verdicts = Vec::new();
    for restart in [false, true] {
        if stuck(&world).is_empty() {
            break;
        }
        if restart {
            world.new_process().await;
        }
        for lane in stuck(&world) {
            let (reply, verdict) = engine::Reply::new();
            world.control(
                World::sink_of(lane),
                SinkControl::Reattach {
                    index: index(World::index_of(lane)),
                    reply,
                },
            );
            verdicts.push((lane, restart, verdict));
        }
        for _ in 0..10 {
            if !world.holding.holds() {
                let start = world.horizon;
                world.open(true, start).await.unwrap();
            }
            world.settle().await;
            world.confirm();
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
    let stuck = stuck(&world);
    let verdicts: Vec<String> = verdicts
        .into_iter()
        .map(|(lane, restart, mut verdict)| {
            format!(
                "{} (after a start: {restart}): {:?}",
                world.lanes[lane],
                verdict.try_recv()
            )
        })
        .collect();
    prop_assert!(
        stuck.is_empty(),
        "detached on a sink that can't rebuild after a reattach, a start and a reattach \
         ({verdicts:?}): {:?}",
        stuck
            .iter()
            .map(|lane| (
                world.lanes[*lane].clone(),
                world.stores[World::sink_of(*lane)]
                    .meta()
                    .documents(World::index_of(*lane))
                    .0
                    .cloned()
            ))
            .collect::<Vec<_>>()
    );
    // A change past every gap a reattach accepted there, settled.
    for at in 0..2 {
        world.apply(at);
    }
    for _ in 0..10 {
        world.settle().await;
        world.confirm();
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let violations = world.violations();
    prop_assert!(violations.is_empty(), "after the way out: {violations:?}");
    let newest = world.horizon;
    for lane in 0..4 {
        let key = world.lanes[lane].clone();
        let answer = world
            .fence
            .wait(&world.request(lane, false, false, newest))
            .await;
        let reached = matches!(answer, Ok(FenceOutcome::Reached { .. }));
        if reached {
            let seen = world.writes_seen(lane, newest);
            prop_assert!(
                seen.is_ok(),
                "{key} vouched for {newest}: {}",
                seen.unwrap_err()
            );
            let held = world.holds(lane, newest);
            prop_assert!(
                held.is_ok(),
                "{key} vouched for {newest}: {}",
                held.unwrap_err()
            );
        }
        // Liveness from the world's own records, not the engine's reports
        // (the eighth re-check's review): an index its records say is
        // attached and seeded must be served at the newest change. Only one
        // they say is detached, or rebuilding into a generation not yet
        // seeded, is not; a finished rebuild's record left beside a seeded
        // marker is judged (the review of the cut, S-3).
        let store = &world.stores[World::sink_of(lane)];
        let of = World::index_of(lane);
        let unserved = match store.record(of) {
            _ if store.stranded_by_a_hand_deletion(of) => true,
            Some(DetachRecord::Detached { .. }) => true,
            Some(DetachRecord::Rebuilding { .. }) => !store.seeded(of),
            _ => false,
        };
        if unserved {
            continue;
        }
        prop_assert!(
            reached,
            "{key}: readable, the slot held and settled, yet a wait for {newest} answered \
             {answer:?}; health {:?}; documents {:?}; rereads {:?}; reads {:?}; run finished {:?}",
            world.engines[World::sink_of(lane)].lane_health(&key),
            world.stores[World::sink_of(lane)].meta().documents(of),
            world.rereads,
            world.stores[World::sink_of(lane)].reads.lock().unwrap(),
            world.runs[World::sink_of(lane)]
                .as_ref()
                .map(|(task, _)| task.is_finished()),
        );
    }
    // A world with no other process never stops: nothing but this process
    // changes the records (the cut of 2026-11-27).
    if solo {
        prop_assert_eq!(world.stops, 0, "a single process stopped");
    }
    for at in 0..2 {
        world.stop(at).await;
    }
    prop_assert!(
        world.panics.is_empty(),
        "an engine task panicked: {:?}",
        world.panics
    );
    Ok(world.stops)
}

/// The events of a world with no other process: no stream end or opening
/// over another process's holding, no record another process writes.
fn solo_event() -> impl Strategy<Value = Event> {
    prop_oneof![
        3 => any::<bool>().prop_map(|ok| Event::Open { ok, jump: 0, drop: None, rebuild: false }),
        2 => Just(Event::StreamEnds { jump: 0, drop: None, rebuild: false }),
        2 => (0usize..4, any::<bool>()).prop_map(|(lane, fails)| Event::Detach { lane, fails }),
        1 => (0usize..4).prop_map(|lane| Event::Unblock { lane }),
        3 => (0usize..2, 0u8..4).prop_map(|(sink, unreadable)| Event::Restart { sink, unreadable }),
        2 => (0usize..2).prop_map(|sink| Event::Readable { sink }),
        1 => (0usize..2).prop_map(|sink| Event::HoldReads { sink }),
        1 => (0usize..2).prop_map(|sink| Event::HoldEnsure { sink }),
        2 => (0usize..2).prop_map(|sink| Event::Release { sink }),
        1 => (0usize..4).prop_map(|lane| Event::Missing { lane }),
        4 => (0usize..2).prop_map(|index| Event::Apply { index }),
        2 => (0usize..4).prop_map(|lane| Event::Seed { lane }),
        1 => (1u64..10).prop_map(|by| Event::Horizon { by }),
        1 => Just(Event::Status),
        2 => Just(Event::NewProcess),
        2 => (0usize..2, 0usize..2).prop_map(|(sink, index)| Event::Reindex { sink, index }),
        2 => (0usize..2, 0usize..2).prop_map(|(sink, index)| Event::Reattach { sink, index }),
        4 => (0usize..4, any::<bool>(), any::<bool>(), 0u64..140).prop_map(
            |(lane, whole_sink, searchable, at)| Event::Wait { lane, whole_sink, searchable, at }
        ),
        3 => (0usize..2, any::<bool>()).prop_map(|(sink, lands)| Event::Fails { sink, lands }),
        1 => (0usize..2).prop_map(|sink| Event::SeedKeepsRecord { sink }),
        1 => Just(Event::Elapse),
        2 => (2usize..4).prop_map(|lane| Event::RebuildLost { lane }),
        2 => (2usize..4).prop_map(|lane| Event::SeedLeavesRecord { lane }),
        1 => (0usize..4).prop_map(|lane| Event::Block { lane }),
        1 => (0usize..4).prop_map(|lane| Event::Unreadable { lane }),
        2 => (2usize..4).prop_map(|lane| Event::RestartLost { lane }),
        1 => (0usize..2).prop_map(|lane| Event::BackfillFlips { lane }),
        1 => (0usize..2).prop_map(|lane| Event::PutBackAfterFlip { lane }),
        2 => (0usize..2, any::<bool>()).prop_map(|(lane, moved)| Event::GapThroughRebuild { lane, moved }),
        2 => (0usize..2, any::<bool>()).prop_map(|(lane, flip_back)| Event::RebuildFromLiveOnly { lane, flip_back }),
        2 => (2usize..4).prop_map(|lane| Event::ReindexThenDetach { lane }),
        2 => (2usize..4, any::<bool>()).prop_map(|(lane, skip)| Event::ReindexThenNoBackfill { lane, skip }),
        4 => killed(),
        1 => Just(Event::AttachesLate),
        2 => (0usize..2).prop_map(|lane| Event::AttachAfterTheEnd { lane, jump: 0 }),
        1 => (0usize..4).prop_map(|lane| Event::HoldRead { lane }),
        1 => (0usize..4).prop_map(|lane| Event::ReleaseRead { lane }),
        2 => (0usize..4).prop_map(|lane| Event::OneReadHeld { lane }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: super::proptest_cases(1024), ..ProptestConfig::default() })]

    #[test]
    fn every_lane_vouches_only_for_what_it_holds(
        events in prop::collection::vec(event(), 1..40)
    ) {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(run(events, false))?;
    }

    /// The cut of 2026-11-27: with no other process, this one never stops.
    #[test]
    fn a_single_process_never_stops(
        events in prop::collection::vec(solo_event(), 1..40)
    ) {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap()
            .block_on(run(events, true))?;
    }
}

/// Replay `events`, judged; answers how many times this process stopped.
/// The closing round's final sweep, seed `17611438872220405175` of
/// `gate_world` at 50,000 cases, shrunk: a hole. The serving generation was
/// deleted from under a detached lane, and the rebuild's generation took its
/// number. The marker, still carrying `detaching_from`, read as on serving.
/// A reattach added its gap beside it, and the next read's put-back wrote the
/// marker back from `detaching_from` without that gap. A moved marker now
/// never reads as on serving, and every gap comes back with it.
#[test]
fn a_gap_kept_beside_a_moved_marker_on_a_reused_generation_survives() {
    replay(vec![
        Event::Unreadable { lane: 0 },
        Event::Open {
            ok: false,
            jump: 0,
            drop: None,
            rebuild: false,
        },
        Event::Open {
            ok: false,
            jump: 0,
            drop: None,
            rebuild: false,
        },
        Event::LiveOnlyBesideMoved { lane: 0 },
        Event::Open {
            ok: false,
            jump: 0,
            drop: None,
            rebuild: false,
        },
        Event::HolderFinishes {
            lane: 1,
            reattach: false,
        },
        Event::Missing { lane: 1 },
        Event::Release { sink: 0 },
        Event::SameDetachElsewhere { lane: 0 },
        Event::GapThroughRebuild {
            lane: 1,
            moved: false,
        },
    ]);
}

fn replay(events: Vec<Event>) -> usize {
    replay_as(events, false)
}

/// [`replay`] with no other process, as `a_single_process_never_stops`
/// runs.
fn replay_solo(events: Vec<Event>) -> usize {
    replay_as(events, true)
}

fn replay_as(events: Vec<Event>, solo: bool) -> usize {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
        .block_on(run(events, solo))
        .unwrap()
}

/// The review of the closing round, A: a gap kept on a `backfill = false`
/// sink survives a rebuild begun after `backfill` was turned on, over a
/// live-only detach (the marker on serving, the gap on it) and over a detach
/// that moved the marker (the gap in `detaching_from`, the rebuild's
/// generation then created), and the live-only demotion after `backfill` was
/// turned off again: only a seed that completed drops a gap.
#[test]
fn a_gap_survives_a_rebuild_put_back_live_only() {
    for moved in [false, true] {
        assert_eq!(
            replay_solo(vec![Event::GapThroughRebuild { lane: 0, moved }]),
            0,
            "moved: {moved}"
        );
    }
}

/// The review of the closing round, E: a rebuild begun from a live-only
/// record, its seed's delete of the record failing, is taken for finished at
/// the next start, with `backfill` on or off: nothing deletes the generation
/// the alias serves.
#[test]
fn a_rebuild_from_a_live_only_record_finishes_at_its_seed() {
    for flip_back in [false, true] {
        assert_eq!(
            replay_solo(vec![Event::RebuildFromLiveOnly { lane: 0, flip_back }]),
            0,
            "flip back: {flip_back}"
        );
    }
}

/// The closing round's sweep, seed `2409886620174256796` of
/// `a_single_process_never_stops` at 10,000 cases, shrunk: a hole. A detach
/// over a `rebuilding` record (its lane parked, detached again) took the
/// later `through`; the live-only demotion and the reattach after it then
/// kept a gap starting there, and a wait inside the first drop passed. The
/// adapter now keeps the record's `through` over any record.
#[test]
fn a_detach_over_a_rebuilding_record_keeps_where_the_drop_began() {
    assert_eq!(
        replay_solo(vec![
            Event::RebuildFromLiveOnly {
                lane: 0,
                flip_back: false,
            },
            Event::GapThroughRebuild {
                lane: 1,
                moved: false,
            },
            Event::Reindex { sink: 0, index: 1 },
            Event::PutBackAfterFlip { lane: 1 },
            Event::BackfillFlips { lane: 1 },
        ]),
        0
    );
}

/// Round 15's final sweep, seeds `12095008603050522105` and
/// `1530149881736458195` of `gate_world` at 50,000 cases, shrunk: model
/// errors. The world's other process demoted a rebuild its seed had finished
/// (the record left beside the seeded newer marker), where a real one takes
/// it for finished and forgets it (E); and the world held a finished
/// record's forget with no slot to the `rebuilding` state alone.
#[test]
fn another_process_forgets_a_record_a_seed_outlived() {
    replay(vec![
        Event::Readable { sink: 0 },
        Event::Unheld {
            lane: 3,
            rebuild: true,
            then: 0,
        },
        Event::Fails {
            sink: 1,
            lands: true,
        },
        Event::SeedLeavesRecord { lane: 3 },
        Event::Unheld {
            lane: 0,
            rebuild: false,
            then: 0,
        },
        Event::ReindexThenDetach { lane: 2 },
    ]);
    replay(vec![
        Event::Fails {
            sink: 1,
            lands: true,
        },
        Event::Open {
            ok: false,
            jump: 10,
            drop: Some(3),
            rebuild: true,
        },
        Event::SeedLeavesRecord { lane: 3 },
        Event::HoldReadsAnswered { sink: 1 },
        Event::ReindexThenDetach { lane: 2 },
        Event::GapOverSlowRead { lane: 2 },
    ]);
}

/// The review of round 14, B-1: a reattach keeps a gap on the generation
/// reads see; `backfill` turned back on, the start backfills. Rows deleted
/// in the gap keep their documents in that generation, so it is rebuilt into
/// a new one, and the gap stays until that seed.
#[test]
fn a_backfill_turned_back_on_over_a_gap_rebuilds_into_a_new_generation() {
    assert_eq!(
        replay_solo(vec![
            Event::ReindexThenDetach { lane: 3 },
            Event::ReindexThenDetach { lane: 2 },
        ]),
        0
    );
}

/// The review of #498, round 3, F2: the audit sink's reads held for the whole
/// run, so the slot stays where it was and the new process replays every
/// change in one step. The world's stand-in for the ingest engine dropped the
/// sends past tokio's per-poll budget after registering them, and the lane
/// answered past a change it never got. Its sends now land, then register.
/// The world on `main` had this too.
#[test]
fn a_replay_past_the_per_poll_budget_reaches_every_lane() {
    let opens = Event::Open {
        ok: true,
        jump: 0,
        drop: None,
        rebuild: false,
    };
    let mut events = vec![Event::HoldReads { sink: 0 }, opens];
    events.extend(std::iter::repeat_n(Event::Apply { index: 0 }, 66));
    events.push(Event::NewProcess);
    assert_eq!(replay_solo(events), 0);
}

/// The review of #498, round 2, B1 (its probe `probe_killed_then_skip_backfill`):
/// during a reindex, this process dies inside a detach of the lane, after
/// the marker moved and before the record; the next start, with
/// `--skip-backfill` (or as it was, or with `backfill` turned off), puts the
/// marker back on the rebuild's generation. No wait may pass on what the
/// lane writes there, and a detach of it records no place reads never saw.
#[test]
fn a_detach_killed_mid_rebuild_leaves_no_start_vouching_for_what_reads_miss() {
    for then in [1, 0, 2] {
        for after in 0..3 {
            for lane in [2, 3] {
                let killed = Event::Killed {
                    lane,
                    op: 0,
                    after,
                    rebuilding: true,
                    then,
                };
                assert_eq!(replay_solo(vec![killed]), 0);
            }
        }
    }
}

/// The review of #498, round 2, B1's second half: in the start that put the
/// marker back on the rebuild's generation, the lane writes there, then
/// detaches. Its record names no place where reads stood: once `backfill`
/// is off, a new process reattaches it, and the gap covers what it wrote
/// into the rebuild, so no wait passes on it.
#[test]
fn a_detach_after_a_kill_mid_rebuild_records_no_place_reads_never_saw() {
    let opens = Event::Open {
        ok: true,
        jump: 0,
        drop: None,
        rebuild: false,
    };
    let mut events = Event::Killed {
        lane: 2,
        op: 0,
        after: 1,
        rebuilding: true,
        then: 1,
    }
    .expand();
    events.extend([
        Event::SkipBackfill,
        Event::FlipBackfill { sink: 1 },
        Event::NewProcess,
        opens,
        Event::Elapse,
        Event::Reattach { sink: 1, index: 0 },
        Event::Elapse,
        Event::Apply { index: 0 },
        Event::Elapse,
        // The last change the lane wrote into the rebuild, before its detach.
        Event::Wait {
            lane: 2,
            whole_sink: false,
            searchable: false,
            at: 15,
        },
        Event::WaitNewest { lane: 2 },
    ]);
    assert_eq!(replay_solo(events), 0);
}

/// The review of #498, round 2: a process killed after each write of each
/// operation of several writes, a reindex under way or not, and a new one
/// started as it was, with `--skip-backfill` or with `backfill` flipped:
/// every lane still vouches only for what it holds, and a single process
/// never stops.
#[test]
fn a_process_killed_inside_any_operation_vouches_for_nothing_it_lost() {
    for op in 0..6 {
        // A detach on both sinks, so also during a rebuild on `primary`.
        let lanes: &[usize] = if op == 0 { &[0, 2, 3] } else { &[2] };
        for &lane in lanes {
            for after in 0..4 {
                for rebuilding in [true, false] {
                    for then in 0..3 {
                        let killed = Event::Killed {
                            lane,
                            op,
                            after,
                            rebuilding,
                            then,
                        };
                        assert_eq!(
                            replay_solo(vec![killed]),
                            0,
                            "{op} {lane} {after} {rebuilding} {then}"
                        );
                    }
                }
            }
        }
    }
}

/// Issue #493: a start in the middle of a reindex that asks no backfill
/// (`--skip-backfill`, or `backfill` turned off) writes into a generation
/// reads don't see. No wait may pass on what it writes there, and the index
/// is served again once the backfill seeds it, or once it is reattached.
#[test]
fn a_start_mid_rebuild_with_no_backfill_vouches_for_nothing_reads_miss() {
    for lane in [2, 3] {
        for skip in [true, false] {
            assert_eq!(
                replay_solo(vec![Event::ReindexThenNoBackfill { lane, skip }]),
                0
            );
        }
    }
}

/// The review of round 13, F: a detach during a reindex, then `backfill`
/// turned off: the start's live-only demotion and the reattach keep the
/// generation reads see.
#[test]
fn a_detach_during_a_reindex_never_deletes_the_generation_reads_see() {
    for lane in [2, 3] {
        assert_eq!(replay_solo(vec![Event::ReindexThenDetach { lane }]), 0);
    }
}

/// The review of the closing round, D: a live-only record beside a marker
/// another detach moved, on a `backfill = false` sink, reattaches after a
/// start, as the refusal says.
#[test]
fn a_live_only_record_beside_a_moved_marker_reattaches_after_a_start() {
    for lane in [0, 1] {
        replay(vec![Event::LiveOnlyBesideMoved { lane }]);
    }
}

/// Round 11's sweep, seed `15942218590030476190` of `gate_world` at
/// 50,000 cases, shrunk, re-pinned under the real rules (the review of
/// round 11, S-2): the other process's detach of a rebuildable sink carries
/// the gaps in `detaching_from` as OpenSearch does, and its reattach of
/// that record is refused as the real reattach refuses it. Nothing is
/// vouched for inside a drop.
#[test]
fn another_process_s_detach_of_a_rebuildable_sink_carries_the_gaps() {
    replay(vec![
        Event::HolderFinishes {
            lane: 0,
            reattach: false,
        },
        Event::RebuildBegunAgain { lane: 3 },
        Event::GapOverSlowRead { lane: 3 },
        Event::Open {
            ok: false,
            jump: 20,
            drop: None,
            rebuild: false,
        },
        Event::Unheld {
            lane: 0,
            rebuild: false,
            then: 0,
        },
        Event::Unheld {
            lane: 0,
            rebuild: false,
            then: 0,
        },
        Event::HolderFinishes {
            lane: 2,
            reattach: true,
        },
        Event::HolderFinishes {
            lane: 2,
            reattach: true,
        },
        Event::Wait {
            lane: 2,
            whole_sink: false,
            searchable: false,
            at: 86,
        },
    ]);
}

/// The review of round 11, S-1: a gap kept while the sink was
/// `backfill = false` survives the sink's `backfill` turned on (a detach
/// that moves the marker) and off again (a live-only demotion that puts it
/// back on serving): a wait inside it is refused.
#[test]
fn a_gap_survives_a_backfill_flipped_on_and_off_again() {
    for lane in 0..2 {
        assert_eq!(replay_solo(vec![Event::BackfillFlips { lane }]), 0);
    }
}

/// The same gap survives a failed detach's clear on the sink with
/// `backfill` turned on: the read after the clear puts the moved marker back
/// on serving, the gap with it (the review of round 11, S-3).
#[test]
fn a_gap_survives_a_failed_detach_s_clear_and_the_put_back() {
    for lane in 0..2 {
        assert_eq!(replay_solo(vec![Event::PutBackAfterFlip { lane }]), 0);
    }
}

/// Round 12's sweep, seed `5729423447252134060` of `gate_world` at 50,000
/// cases, shrunk: another process detached `orders/audit` live only from
/// 10; this process, its staging failing on unreadable records, detached
/// the lane again from 39 when asked. The record must keep 10, or the
/// reattach's gap misses what was dropped from 10 to 39.
#[test]
fn a_detach_over_a_detached_record_keeps_where_the_drop_began() {
    replay(vec![
        Event::GapOverSlowRead { lane: 2 },
        Event::Unheld {
            lane: 0,
            rebuild: false,
            then: 0,
        },
        Event::RebuildLost { lane: 2 },
        Event::Unheld {
            lane: 1,
            rebuild: false,
            then: 0,
        },
        Event::Restart {
            sink: 0,
            unreadable: 1,
        },
        Event::Readable { sink: 0 },
        Event::BackfillFlips { lane: 0 },
    ]);
}

/// Round 12's sweep, seed `935851008211566009` of `gate_world` at 50,000
/// cases, shrunk: a model error. A live-only detach over a marker another
/// detach had moved took the marker as on serving, so a reattach the real
/// one refuses went through, and the read's put-back dropped its gap. The
/// world now keeps the marker where it is.
#[test]
fn a_live_only_detach_over_a_moved_marker_leaves_it_moved() {
    replay(vec![
        Event::PutBackAfterFlip { lane: 0 },
        Event::SameDetachElsewhere { lane: 1 },
        Event::Restart {
            sink: 0,
            unreadable: 2,
        },
        Event::PutBackAfterFlip { lane: 1 },
        Event::BackfillFlips { lane: 1 },
    ]);
}

/// Round 12's sweep, seed `5275283102389846757` of `gate_world` at 50,000
/// cases, shrunk: a model error. The other process reattached a live-only
/// record beside a marker an earlier detach had moved, which the real
/// reattach refuses, and the read's put-back then dropped that gap.
#[test]
fn another_process_never_reattaches_beside_a_moved_marker() {
    replay(vec![
        Event::Restart {
            sink: 0,
            unreadable: 1,
        },
        Event::PutBackAfterFlip { lane: 0 },
        Event::Unreadable { lane: 0 },
        Event::PutBackAfterFlip { lane: 0 },
        Event::HolderFinishes {
            lane: 0,
            reattach: true,
        },
    ]);
}

/// The review of round 10, S-3: seed `14283768201718162447` of
/// `a_single_process_never_stops` at 50,000 cases, shrunk. A lane restaging
/// on a backoff doubled to a minute is judged only once its last change had
/// that long to land: the liveness phase applies it early enough.
#[test]
fn a_lane_restaging_on_its_longest_backoff_is_served_by_the_end() {
    assert_eq!(
        replay_solo(vec![
            Event::Restart {
                sink: 0,
                unreadable: 2,
            },
            Event::SeedLeavesRecord { lane: 2 },
            Event::SeedLeavesRecord { lane: 2 },
            Event::Elapse,
            Event::RebuildLost { lane: 2 },
            Event::Restart {
                sink: 0,
                unreadable: 0,
            },
            Event::Missing { lane: 1 },
        ]),
        0
    );
}

/// The sixth re-check, B-1, the reviewer's first seed, as its shrunk events:
/// the seed in the regression file replays another list once the strategy
/// changes. A reattach waits in `ensure_index` while the stream ends; its
/// delete of another process's record is refused.
#[test]
fn a_reattach_waiting_in_ensure_as_the_stream_ends_deletes_no_record() {
    replay(vec![
        Event::StreamEnds {
            jump: 10,
            drop: Some(1),
            rebuild: false,
        },
        Event::Open {
            ok: true,
            jump: 0,
            drop: None,
            rebuild: false,
        },
        Event::HoldEnsure { sink: 0 },
        Event::Reattach { sink: 0, index: 1 },
        Event::StreamEnds {
            jump: 0,
            drop: None,
            rebuild: false,
        },
        Event::Release { sink: 0 },
    ]);
}

/// The sixth re-check, B-1, the reviewer's second seed: the same, the
/// reattach waiting in its read of the records instead.
#[test]
fn a_reattach_waiting_in_its_read_as_the_stream_ends_deletes_no_record() {
    replay(vec![
        Event::StreamEnds {
            jump: 10,
            drop: Some(1),
            rebuild: false,
        },
        Event::Open {
            ok: true,
            jump: 0,
            drop: None,
            rebuild: false,
        },
        Event::HoldReads { sink: 0 },
        Event::Reattach { sink: 0, index: 1 },
        Event::StreamEnds {
            jump: 0,
            drop: None,
            rebuild: false,
        },
        Event::Release { sink: 0 },
    ]);
}

/// An earlier round's seed, as its shrunk events: another process's rebuild
/// found by a new process, then a reindex.
#[test]
fn a_reindex_after_a_new_process_found_anothers_rebuild() {
    replay(vec![
        Event::Open {
            ok: true,
            jump: 10,
            drop: Some(2),
            rebuild: true,
        },
        Event::NewProcess,
        Event::Reindex { sink: 1, index: 0 },
    ]);
}

/// Found by the world in the seventh re-check: a backfill asked, then
/// another process's drop kept as a gap while this process holds no slot.
/// Under the cut the read once held finds the gap foreign and stops: nothing
/// seeds over it.
#[test]
fn a_gap_kept_while_unheld_over_an_asked_backfill_ends_in_a_stop() {
    let stops = replay(vec![
        Event::Open {
            ok: true,
            jump: 0,
            drop: None,
            rebuild: false,
        },
        Event::Reindex { sink: 1, index: 0 },
        Event::GapOverOwed { lane: 2 },
    ]);
    assert_ne!(stops, 0, "ends in a stop");
}

/// Found by the world in the seventh re-check: a rebuild taken over at a
/// start whose record another process removed, then another process's new
/// rebuild under the same attempt count. Never taken for this process's
/// own: the record changed since this process read it, so it stops.
#[test]
fn a_later_rebuild_under_the_same_attempts_is_not_taken_for_ours() {
    let stops = replay(vec![
        Event::Unheld {
            lane: 3,
            rebuild: true,
            then: 0,
        },
        Event::GapOverOwed { lane: 3 },
        Event::Open {
            ok: true,
            jump: 10,
            drop: Some(3),
            rebuild: true,
        },
        Event::StreamEnds {
            jump: 0,
            drop: None,
            rebuild: false,
        },
    ]);
    assert_ne!(stops, 0, "ends in a stop");
}

/// The seventh re-check's B-1 as the world draws it: another process
/// finishes the rebuild this process met with no slot held, then this
/// process opens: it stops at the read, and drops nothing no record covers.
#[test]
fn a_rebuild_the_holder_finished_drops_nothing_unrecorded() {
    let stops = replay(
        Event::HolderFinishes {
            lane: 3,
            reattach: false,
        }
        .expand(),
    );
    assert_ne!(stops, 0, "ends in a stop");
}

/// B-1's other half as the world draws it: another process reattaches a
/// lane this process holds detached under that process's record. This
/// process stops at the read, and drops nothing no record covers.
#[test]
fn a_lane_the_holder_reattached_drops_nothing_unrecorded() {
    let stops = replay(
        Event::HolderFinishes {
            lane: 0,
            reattach: true,
        }
        .expand(),
    );
    assert_ne!(stops, 0, "ends in a stop");
}

/// Found by the world in the seventh re-check: this process's rebuild
/// begins while it holds the slot, then waits in `ensure_index` while its
/// stream ends and another process drops the lane and reattaches it. Read
/// once held, the records changed since this process wrote them: it stops,
/// and its attach opens nothing.
#[test]
fn a_rebuild_whose_record_was_replaced_meanwhile_ends_in_a_stop() {
    let stops = replay(vec![
        Event::HolderFinishes {
            lane: 2,
            reattach: true,
        },
        Event::Unheld {
            lane: 0,
            rebuild: false,
            then: 0,
        },
        Event::Reindex { sink: 1, index: 0 },
        Event::GapOverOwed { lane: 2 },
        Event::HoldEnsure { sink: 1 },
        Event::Open {
            ok: true,
            jump: 0,
            drop: None,
            rebuild: false,
        },
        Event::GapOverOwed { lane: 2 },
        Event::Release { sink: 1 },
        Event::Open {
            ok: true,
            jump: 10,
            drop: Some(2),
            rebuild: true,
        },
        Event::Readable { sink: 0 },
    ]);
    assert_ne!(stops, 0, "ends in a stop");
}

/// Found by the world in the seventh re-check: this process takes over a
/// rebuild at its first staging (no slot held yet); then the record is
/// removed and another process begins a new rebuild, its attempts
/// restarting at the same count. Read once held, the records differ from
/// what this process read: it stops, never taking the new rebuild for its
/// own.
#[test]
fn a_rebuild_begun_again_under_the_same_attempts_ends_in_a_stop() {
    let stops = replay(vec![
        Event::Reindex { sink: 1, index: 1 },
        Event::Unheld {
            lane: 0,
            rebuild: false,
            then: 0,
        },
        Event::Unheld {
            lane: 3,
            rebuild: true,
            then: 3,
        },
        Event::GapOverOwed { lane: 3 },
        Event::Unheld {
            lane: 3,
            rebuild: true,
            then: 1,
        },
    ]);
    assert_ne!(stops, 0, "ends in a stop");
}

/// Found by the world at 20,000 cases in the seventh re-check: a gap
/// another process kept over a backfill this process asked, while the slot
/// was away. The read once held stops; the next process asks its own
/// backfill, so the index never stays backfilling.
#[test]
fn a_gap_kept_while_the_slot_is_away_ends_in_a_stop() {
    let stops = replay(vec![
        Event::Unheld {
            lane: 3,
            rebuild: true,
            then: 0,
        },
        Event::Finishes { lane: 3 },
        Event::GapOverOwed { lane: 3 },
    ]);
    assert_ne!(stops, 0, "ends in a stop");
}

/// Found by the world at 20,000 cases in the seventh re-check: a backfill
/// resumed from a walk checkpoint (here another process's, from the rebuild
/// it began before its drop) whose pages predate a drop the records keep as
/// a gap. The gap is another process's: this process stops, and the next
/// one, finding the gap at its start, walks from the first key.
#[test]
fn a_walk_over_anothers_gap_ends_in_a_stop() {
    let stops = replay(vec![
        Event::Release { sink: 0 },
        Event::Unheld {
            lane: 3,
            rebuild: true,
            then: 5,
        },
        Event::GapOverOwed { lane: 3 },
        Event::Seed { lane: 3 },
        Event::Detach {
            lane: 0,
            fails: false,
        },
        Event::WaitDropped { lane: 3 },
    ]);
    assert_ne!(stops, 0, "ends in a stop");
}

/// The same with this process's own failed opening first and a whole-sink
/// wait.
#[test]
fn a_walk_over_anothers_gap_ends_in_a_stop_after_a_failed_opening() {
    let stops = replay(vec![
        Event::Open {
            ok: false,
            jump: 10,
            drop: None,
            rebuild: false,
        },
        Event::Unheld {
            lane: 3,
            rebuild: true,
            then: 0,
        },
        Event::GapOverOwed { lane: 3 },
        Event::Apply { index: 0 },
        Event::Seed { lane: 3 },
        Event::Wait {
            lane: 2,
            whole_sink: true,
            searchable: false,
            at: 21,
        },
    ]);
    assert_ne!(stops, 0, "ends in a stop");
}

/// The same after two drops another process finished on `audit`.
#[test]
fn a_walk_over_anothers_gap_ends_in_a_stop_after_other_drops() {
    let stops = replay(vec![
        Event::HolderFinishes {
            lane: 0,
            reattach: false,
        },
        Event::HolderFinishes {
            lane: 0,
            reattach: false,
        },
        Event::Unheld {
            lane: 0,
            rebuild: false,
            then: 0,
        },
        Event::Open {
            ok: false,
            jump: 20,
            drop: Some(3),
            rebuild: true,
        },
        Event::GapOverOwed { lane: 3 },
        Event::Seed { lane: 3 },
        Event::Wait {
            lane: 3,
            whole_sink: false,
            searchable: false,
            at: 61,
        },
    ]);
    assert_ne!(stops, 0, "ends in a stop");
}

/// A gap heard before the index was created again is forgotten at the next
/// read: the created generation keeps no gap, and the lane vouches again.
#[test]
fn a_gap_heard_before_the_index_was_created_again_is_forgotten() {
    let stops = replay(vec![
        Event::Unheld {
            lane: 0,
            rebuild: false,
            then: 0,
        },
        Event::Reattach { sink: 0, index: 0 },
        Event::GapOverOwed { lane: 2 },
        Event::Reattaches { lane: 0 },
        Event::StreamEnds {
            jump: 0,
            drop: None,
            rebuild: false,
        },
        Event::Missing { lane: 0 },
    ]);
    assert_ne!(stops, 0, "ends in a stop");
}

/// The eighth re-check, B-1: an owed seed lands only once its lane's
/// records were read under the stream now held. Here another process wrote
/// a gap while a read waited across two openings: the deployment stops at
/// that read, and no seed writes the marker over the gap.
#[test]
fn an_owed_seed_waits_for_a_read_under_the_stream_now_held() {
    let stops = replay(vec![
        Event::Unheld {
            lane: 0,
            rebuild: false,
            then: 2,
        },
        Event::Release { sink: 0 },
        Event::Reattach { sink: 0, index: 0 },
        Event::Readable { sink: 0 },
        Event::GapOverOwed { lane: 3 },
        Event::Finishes { lane: 0 },
        Event::Open {
            ok: false,
            jump: 0,
            drop: None,
            rebuild: false,
        },
        Event::Seed { lane: 2 },
        Event::HoldReads { sink: 1 },
        Event::GapOverOwed { lane: 3 },
    ]);
    assert_ne!(stops, 0, "ends in a stop");
}

/// The eighth re-check, B-2: another process reattached a lane this one
/// holds detached, then detached it again; a reattach asked here meanwhile
/// stops the deployment instead of taking the missing record for its own,
/// so nothing is written onto the second record.
#[test]
fn a_reattach_over_anothers_reattach_writes_nothing_onto_its_next_record() {
    let stops = replay(vec![
        Event::Unheld {
            lane: 0,
            rebuild: false,
            then: 0,
        },
        Event::HoldEnsure { sink: 0 },
        Event::Reattaches { lane: 0 },
        Event::Reattach { sink: 0, index: 0 },
        Event::Unheld {
            lane: 0,
            rebuild: false,
            then: 0,
        },
    ]);
    assert_ne!(stops, 0, "ends in a stop");
}

/// The eighth re-check, B-2, on the other index, with a reindex staged in
/// between.
#[test]
fn a_reattach_over_anothers_reattach_writes_nothing_after_a_reindex() {
    let stops = replay(vec![
        Event::Unheld {
            lane: 1,
            rebuild: false,
            then: 2,
        },
        Event::HoldEnsure { sink: 0 },
        Event::Reindex { sink: 1, index: 0 },
        Event::Reattaches { lane: 1 },
        Event::Reattach { sink: 0, index: 1 },
        Event::Unheld {
            lane: 1,
            rebuild: false,
            then: 0,
        },
    ]);
    assert_ne!(stops, 0, "ends in a stop");
}

/// The eighth re-check, B-4a: a reindex whose new generation another
/// process rebuilt and seeded while this one held no slot stops the
/// deployment at the staging that finds it; the next process serves the
/// index, so the fence is never left rebuilding over an open lane.
#[test]
fn a_reindex_whose_generation_another_process_seeded_ends_in_a_stop() {
    let stops = replay(vec![
        Event::HolderFinishes {
            lane: 0,
            reattach: false,
        },
        Event::Reindex { sink: 1, index: 0 },
        Event::Open {
            ok: false,
            jump: 10,
            drop: Some(2),
            rebuild: true,
        },
        Event::Finishes { lane: 2 },
        Event::Restart {
            sink: 1,
            unreadable: 1,
        },
    ]);
    assert_ne!(stops, 0, "ends in a stop");
}

/// The eighth re-check, B-4b: a rebuild another process finished while this
/// one held no slot stops the deployment instead of being dropped unheard,
/// so the fence is never left detached over an open lane.
#[test]
fn a_rebuild_another_process_finished_ends_in_a_stop() {
    let stops = replay(vec![
        Event::Unheld {
            lane: 3,
            rebuild: false,
            then: 0,
        },
        Event::Unheld {
            lane: 2,
            rebuild: false,
            then: 0,
        },
        Event::Restart {
            sink: 1,
            unreadable: 0,
        },
        Event::HoldEnsure { sink: 1 },
        Event::HolderFinishes {
            lane: 0,
            reattach: false,
        },
        Event::Reindex { sink: 1, index: 1 },
        Event::NewProcess,
        Event::Finishes { lane: 3 },
        Event::Restart {
            sink: 1,
            unreadable: 0,
        },
    ]);
    assert_ne!(stops, 0, "ends in a stop");
}

/// Found at 50,000 cases: another process finishes the rebuild this process
/// took over, then begins a new one under the same attempt count, while
/// this process creates the missing generation. The record's version tells
/// the new rebuild apart: the deployment stops, and nothing seeds over the
/// drop.
#[test]
fn a_rebuild_begun_again_while_a_generation_is_created_here_ends_in_a_stop() {
    let stops = replay(vec![
        Event::Open {
            ok: false,
            jump: 0,
            drop: None,
            rebuild: false,
        },
        Event::Missing { lane: 2 },
        Event::Open {
            ok: true,
            jump: 10,
            drop: Some(2),
            rebuild: true,
        },
        Event::Finishes { lane: 2 },
        Event::Unheld {
            lane: 2,
            rebuild: true,
            then: 0,
        },
    ]);
    assert_ne!(stops, 0, "ends in a stop");
}

/// The same as an identical record deleted and written again: another
/// process finishes the rebuild this process took over, then begins its
/// own under the same attempt count. Told apart by the record's version.
#[test]
fn a_rebuild_finished_and_begun_again_under_the_same_attempts_ends_in_a_stop() {
    let stops = replay(vec![
        Event::Finishes { lane: 0 },
        Event::Open {
            ok: true,
            jump: 10,
            drop: Some(2),
            rebuild: true,
        },
        Event::Finishes { lane: 2 },
        Event::Open {
            ok: true,
            jump: 10,
            drop: Some(2),
            rebuild: true,
        },
    ]);
    assert_ne!(stops, 0, "ends in a stop");
}

/// A lane this process detached before any read of its records succeeded
/// (they couldn't be read), which another process then reattached: its own
/// detach is what it knows, so the reattach stops the deployment.
#[test]
fn a_lane_detached_here_before_any_read_ends_in_a_stop_once_reattached_elsewhere() {
    let stops = replay(vec![
        Event::Restart {
            sink: 1,
            unreadable: 1,
        },
        Event::HolderFinishes {
            lane: 0,
            reattach: false,
        },
        Event::Detach {
            lane: 2,
            fails: false,
        },
        Event::Unblock { lane: 0 },
        Event::Reattach { sink: 0, index: 0 },
        Event::Readable { sink: 0 },
        Event::Detach {
            lane: 0,
            fails: false,
        },
        Event::Reattach { sink: 0, index: 0 },
        Event::Reindex { sink: 1, index: 1 },
        Event::Finishes { lane: 0 },
        Event::GapOverOwed { lane: 2 },
    ]);
    assert_ne!(stops, 0, "ends in a stop");
}

/// The review of the cut, B-2: a lone process whose `begin_rebuild` landed
/// but whose call failed, then whose stream ends and opens again, never
/// stops: the rebuild it may have begun is its own.
#[test]
fn a_rebuild_whose_response_was_lost_never_stops_a_single_process() {
    assert_eq!(replay(vec![Event::RebuildLost { lane: 2 }]), 0);
}

/// The review of the cut, B-1: a lone process whose rebuild's seed left the
/// finished record (the best-effort delete failed), then whose stream ends
/// and opens again, never stops, and the record goes.
#[test]
fn a_seed_that_left_its_record_never_stops_a_single_process() {
    assert_eq!(replay(vec![Event::SeedLeavesRecord { lane: 3 }]), 0);
}

/// Each own record or marker write landing and failing, or failing before
/// it lands, on a lone process: it never stops.
#[test]
fn an_own_write_of_unknown_outcome_never_stops_a_single_process() {
    for lands in [true, false] {
        for lane in [2, 3] {
            let index = lane % 2;
            let opens = Event::Open {
                ok: true,
                jump: 0,
                drop: None,
                rebuild: false,
            };
            let ends = Event::StreamEnds {
                jump: 0,
                drop: None,
                rebuild: false,
            };
            let fails = Event::Fails { sink: 1, lands };
            let cases = [
                // The detach.
                vec![
                    fails.clone(),
                    Event::Detach { lane, fails: false },
                    Event::Apply { index },
                ],
                // The rebuild.
                vec![
                    Event::Detach { lane, fails: false },
                    Event::Apply { index },
                    Event::Elapse,
                    Event::Unblock { lane },
                    fails.clone(),
                    Event::Reindex { sink: 1, index },
                ],
                // A reindex, and the ensure that creates its generation.
                vec![fails.clone(), Event::Reindex { sink: 1, index }],
                vec![
                    Event::Reindex { sink: 1, index },
                    fails.clone(),
                    Event::Apply { index },
                ],
                // The seed.
                vec![
                    Event::Detach { lane, fails: false },
                    Event::Apply { index },
                    Event::Elapse,
                    Event::Unblock { lane },
                    Event::Reindex { sink: 1, index },
                    Event::Elapse,
                    fails.clone(),
                    Event::Seed { lane },
                ],
            ];
            for case in cases {
                let mut events = vec![opens.clone()];
                events.extend(case);
                events.extend([ends.clone(), opens.clone(), Event::Apply { index }]);
                let stops = replay(events.clone());
                assert_eq!(stops, 0, "{events:?}");
            }
        }
    }
}

/// The review of the cut, S-2: an owed seed whose read again under one
/// opening returns only once the next opened, over a gap another process
/// kept meanwhile, never lands: its lane's records must be read under the
/// stream now held (`rereads.current`).
#[test]
fn an_owed_seed_never_lands_on_a_read_answered_under_an_earlier_stream() {
    let stops = replay(vec![Event::GapOverSlowRead { lane: 2 }]);
    assert_ne!(stops, 0, "ends in a stop");
}

/// Found at 50,000 cases after the review of the cut: a read again that took
/// its answer under one opening and returned under the next, after another
/// process detached and reattached the lane, never demotes on that stale
/// answer: a decision that rewrites the records waits for a read under the
/// stream now held, which finds the change and stops.
#[test]
fn a_demotion_never_stands_on_records_read_under_an_earlier_stream() {
    replay(vec![
        Event::Open {
            ok: false,
            jump: 10,
            drop: Some(2),
            rebuild: true,
        },
        Event::Fails {
            sink: 0,
            lands: false,
        },
        Event::GapOverSlowRead { lane: 2 },
    ]);
}

/// Found at 50,000 cases after the review of the cut: an owed rebuild
/// retried as the slot came back, before the read again, on records read
/// under an earlier stream while another process had reattached the lane
/// meanwhile. A gated write reads stale records first: here it finds the
/// change, and the deployment stops instead of writing.
#[test]
fn a_retried_rebuild_reads_records_from_an_earlier_stream_first() {
    let stops = replay(vec![
        Event::Unblock { lane: 0 },
        Event::Unheld {
            lane: 3,
            rebuild: false,
            then: 0,
        },
        Event::RebuildLost { lane: 3 },
        Event::Reattach { sink: 0, index: 0 },
        Event::HoldEnsure { sink: 0 },
        Event::Fails {
            sink: 1,
            lands: false,
        },
        Event::GapOverOwed { lane: 3 },
    ]);
    assert_ne!(stops, 0, "ends in a stop");
}

/// The same with a restaging lane whose own detach waits: the gate's read
/// finds another process's change, which stops the deployment wherever it
/// is found (never retried forever).
#[test]
fn a_change_found_by_a_gated_write_s_read_stops_the_deployment() {
    let stops = replay(vec![
        Event::HoldEnsure { sink: 0 },
        Event::Unheld {
            lane: 2,
            rebuild: false,
            then: 4,
        },
        Event::Restart {
            sink: 1,
            unreadable: 1,
        },
        Event::GapOverOwed { lane: 2 },
    ]);
    assert_ne!(stops, 0, "ends in a stop");
}

/// Found at 50,000 cases after the review of the cut: a restage whose read
/// took its answer (another process's detach record) under an earlier
/// stream, and returned after the next opening, took the lane as detached
/// after that opening's read again had run. The lane is read again: the
/// other process's reattach meanwhile is found, and the deployment stops
/// rather than leaving the lane detached for good.
#[test]
fn a_lane_taken_detached_on_a_read_from_an_earlier_stream_is_read_again() {
    replay(vec![
        Event::Restart {
            sink: 0,
            unreadable: 1,
        },
        Event::Restart {
            sink: 1,
            unreadable: 1,
        },
        Event::GapOverOwed { lane: 3 },
        Event::HoldReadsAnswered { sink: 1 },
        Event::Readable { sink: 1 },
        Event::Reattach { sink: 0, index: 0 },
        Event::Unheld {
            lane: 0,
            rebuild: false,
            then: 3,
        },
        Event::Reattach { sink: 0, index: 0 },
        Event::GapOverOwed { lane: 2 },
    ]);
}

/// The other process's reattach of a lane this process detached starts its
/// gap where this process's record says reads stood (no start when it says
/// nothing), as the adapter's reattach does.
#[test]
fn a_reattach_elsewhere_keeps_the_gap_from_this_process_s_detach() {
    replay(vec![
        Event::Detach {
            lane: 1,
            fails: false,
        },
        Event::SeedLeavesRecord { lane: 3 },
        Event::HolderFinishes {
            lane: 1,
            reattach: true,
        },
        Event::Wait {
            lane: 0,
            whole_sink: true,
            searchable: false,
            at: 5,
        },
    ]);
}

/// The review of round 10, B-1, in the world: a rebuild restart's detach
/// with no `through` (the adapter keeps the record's) whose read back is
/// lost; the stream ends and opens again. A lone process never stops.
#[test]
fn a_rebuild_restart_whose_read_back_is_lost_never_stops_a_single_process() {
    assert_eq!(replay(vec![Event::RestartLost { lane: 2 }]), 0);
}

/// The review of round 10, B-2, in the world: this process's detach fails
/// before it lands, and another process detaches the lane from the same
/// place and drops its changes. Never taken for this process's own: the
/// deployment stops, and nothing vouches inside the drop.
#[test]
fn anothers_detach_from_the_same_place_ends_in_a_stop() {
    let stops = replay(vec![Event::SameDetachElsewhere { lane: 2 }]);
    assert_ne!(stops, 0, "ends in a stop");
}

/// Round 15's final sweep, seed `3160628139778553297` of `gate_world` at
/// 50,000 cases, shrunk: a model error. Another process staging a lane this
/// one had detached at 134 dropped under that record; the world dated the
/// drop from the slot's confirmed position, 124, counting the change at 125
/// a reattach had already given up (the marker's gap) as lost again, and
/// refused a wait at 126 the lane holds.
#[test]
fn a_drop_under_a_kept_record_loses_only_what_the_lane_still_held() {
    replay(vec![
        Event::RestartLost { lane: 2 },
        Event::StreamEnds {
            jump: 20,
            drop: Some(3),
            rebuild: false,
        },
        Event::RebuildBegunAgain { lane: 2 },
        Event::HolderFinishes {
            lane: 0,
            reattach: false,
        },
        Event::HolderFinishes {
            lane: 0,
            reattach: false,
        },
        Event::RebuildFromLiveOnly {
            lane: 0,
            flip_back: false,
        },
        Event::Restart {
            sink: 0,
            unreadable: 2,
        },
        Event::GapOverSlowRead { lane: 2 },
        Event::ReindexThenDetach { lane: 3 },
        Event::RestartLost { lane: 3 },
        Event::Unheld {
            lane: 0,
            rebuild: false,
            then: 0,
        },
        Event::Wait {
            lane: 3,
            whole_sink: false,
            searchable: false,
            at: 126,
        },
    ]);
}

/// Issue #493, found by the sweep (seeds `18326897525979228589` and
/// `17614123550157451709` of `a_single_process_never_stops` at 50,000 cases,
/// shrunk): a start with `backfill` off takes a lane detached to put back a
/// reindex's rebuild once the slot is held; the generation reads see is
/// deleted by hand before then. The read once the slot is held must still
/// put it back, from the records alone, and not leave the lane detached
/// with nothing recorded.
#[test]
fn a_put_back_waiting_for_the_slot_is_decided_from_the_records_alone() {
    for (first, lane) in [
        (Event::Readable { sink: 0 }, 3),
        (Event::Release { sink: 0 }, 2),
    ] {
        assert_eq!(
            replay_solo(vec![
                first,
                Event::HoldEnsure { sink: 1 },
                Event::ReindexThenDetach { lane },
                Event::Missing { lane },
            ]),
            0
        );
    }
}

/// Issue #493, found by this round's runs (seed `3781419970520853500` of
/// `a_single_process_never_stops` at 50,000 cases, and a default run of
/// `gate_world`, shrunk): a lane detached during a reindex, before its seed,
/// recorded where it stood, past what reads saw. Once `backfill` was off its
/// rebuild was put back, and a reattach's gap, starting there, left the
/// changes between the reindex and the detach out: a wait inside them
/// passed. A detach during a rebuild now records no place.
#[test]
fn a_detach_during_a_rebuild_records_no_place_reads_never_saw() {
    assert_eq!(
        replay_solo(vec![
            Event::Unreadable { lane: 2 },
            Event::ReindexThenNoBackfill {
                lane: 2,
                skip: true,
            },
            Event::RestartLost { lane: 2 },
            Event::ReindexThenDetach { lane: 2 },
            Event::Wait {
                lane: 2,
                whole_sink: false,
                searchable: false,
                at: 25,
            },
        ]),
        0
    );
    replay(vec![
        Event::Reindex { sink: 1, index: 1 },
        Event::Open {
            ok: true,
            jump: 0,
            drop: None,
            rebuild: false,
        },
        Event::Apply { index: 1 },
        Event::Apply { index: 1 },
        Event::StreamEnds {
            jump: 10,
            drop: Some(1),
            rebuild: true,
        },
        Event::Open {
            ok: true,
            jump: 0,
            drop: None,
            rebuild: false,
        },
        Event::Apply { index: 1 },
        Event::Detach {
            lane: 3,
            fails: false,
        },
        Event::Apply { index: 1 },
        Event::Elapse,
        Event::FlipBackfill { sink: 1 },
        Event::NewProcess,
        Event::Open {
            ok: true,
            jump: 0,
            drop: None,
            rebuild: false,
        },
        Event::StreamEnds {
            jump: 10,
            drop: Some(3),
            rebuild: false,
        },
        Event::Reattaches { lane: 3 },
        Event::Open {
            ok: true,
            jump: 0,
            drop: None,
            rebuild: false,
        },
        Event::Wait {
            lane: 2,
            whole_sink: true,
            searchable: false,
            at: 95,
        },
    ]);
}

/// Found by the final sweep (seed `9111572300668652237` of `gate_world` at
/// 50,000 cases, shrunk), a model case: a generation deleted by hand, its
/// number taken again, and a marker carrying the deleted one's uuid made an
/// ensure delete and recreate the generation reads saw (#492). The world
/// does not judge writes into an index a hand deletion touched.
#[test]
fn a_write_lost_to_a_reused_generation_number_is_not_judged() {
    replay(vec![
        Event::GapOverOwed { lane: 2 },
        Event::Missing { lane: 2 },
        Event::RebuildLost { lane: 2 },
        Event::ReindexThenDetach { lane: 3 },
        Event::HoldReads { sink: 1 },
        Event::HolderFinishes {
            lane: 2,
            reattach: true,
        },
        Event::HolderFinishes {
            lane: 0,
            reattach: false,
        },
        Event::Block { lane: 0 },
    ]);
}

/// Found by the final sweep (seed `3087972380560706234` of `gate_world` at
/// 50,000 cases, shrunk), a model case: a reattach waiting on unreadable
/// records reached its commit point (the gap kept open, the record deleted)
/// just before the process was replaced, so no `Attached` came. The gap holds
/// what the lane missed; the world now counts the commit point as giving it
/// up, as an attach does.
#[test]
fn a_reattach_that_committed_gives_up_its_gap_before_any_attach() {
    replay(vec![
        Event::Open {
            ok: true,
            jump: 10,
            drop: Some(2),
            rebuild: true,
        },
        Event::Restart {
            sink: 1,
            unreadable: 3,
        },
        Event::HoldReadsAnswered { sink: 0 },
        Event::ReindexThenNoBackfill {
            lane: 2,
            skip: false,
        },
        Event::RestartLost { lane: 2 },
        Event::Missing { lane: 0 },
        Event::HolderFinishes {
            lane: 0,
            reattach: false,
        },
    ]);
}

/// Found by the fix round's sweep (seed `3105793137239102906` of `gate_world`
/// at 50,000 cases, shrunk), a model case: another process dropped a lane
/// while its marker stood on a rebuild's generation and recorded where the
/// lane stood, as `main` did. A process of this version records nothing
/// there (`detach_place`); the world's other process now does as it does.
#[test]
fn another_process_mid_rebuild_records_no_place_where_reads_stood() {
    replay(vec![
        Event::BackfillFlips { lane: 0 },
        Event::RebuildLost { lane: 2 },
        Event::Horizon { by: 1 },
        Event::HolderFinishes {
            lane: 2,
            reattach: true,
        },
        Event::Reindex { sink: 1, index: 1 },
        Event::GapThroughRebuild {
            lane: 1,
            moved: false,
        },
        Event::HolderFinishes {
            lane: 3,
            reattach: true,
        },
        Event::ReindexThenDetach { lane: 3 },
        Event::Wait {
            lane: 3,
            whole_sink: false,
            searchable: false,
            at: 66,
        },
    ]);
}

/// The review of #498, round 2, found by the kill events: a seed killed
/// after its alias moved (dropping the old generation) and before its marker,
/// beside a rebuild's record. A start with `--skip-backfill`, then one with
/// `backfill` off, demotes the rebuild. The records name the generation the
/// alias serves (#515), so the reattach applies and the lane is attached
/// again, with no hand step: the dead end of issue #492's kill-reached shape
/// is gone.
#[test]
fn a_seed_killed_after_its_alias_moved_beside_a_rebuild_record_is_reattached() {
    let killed = |op, after, then| Event::Killed {
        lane: 2,
        op,
        after,
        rebuilding: false,
        then,
    };
    assert_eq!(
        replay_solo(vec![
            killed(0, 0, 1),
            killed(3, 1, 0),
            Event::ReindexThenNoBackfill {
                lane: 2,
                skip: false
            },
            Event::Attached { lane: 2 },
        ]),
        0
    );
}

/// Issue #515: a rebuild's seed killed past its alias move leaves the
/// record naming the generation the seed dropped. A start with
/// `--skip-backfill` demotes the rebuild, a delete is dropped while the lane
/// is detached, a reindex begins another rebuild, a start with `backfill`
/// off is killed inside its live-only demotion after it put the marker back
/// on the generation reads see. The next start must not take that
/// generation, which holds the deleted row's document, for a rebuild's own
/// and seed it in place.
#[test]
fn a_rebuild_is_never_backfilled_into_the_generation_reads_saw_while_it_dropped_changes() {
    assert_eq!(
        replay_solo(vec![
            Event::RestartLost { lane: 2 },
            Event::Killed {
                lane: 0,
                op: 3,
                after: 1,
                rebuilding: false,
                then: 1,
            },
            Event::Reindex { sink: 1, index: 0 },
            Event::Killed {
                lane: 1,
                op: 2,
                after: 2,
                rebuilding: false,
                then: 1,
            },
        ]),
        0
    );
}

/// Issue #515 as the sweep found it (seed `4732375028986136423`).
#[test]
fn a_rebuild_over_a_killed_seed_and_a_killed_demotion_vouches_for_no_deleted_row() {
    assert_eq!(
        replay_solo(vec![
            Event::Killed {
                lane: 0,
                op: 1,
                after: 0,
                rebuilding: false,
                then: 2,
            },
            Event::ReindexThenDetach { lane: 2 },
            Event::Seed { lane: 0 },
            Event::RestartLost { lane: 2 },
            Event::Killed {
                lane: 0,
                op: 3,
                after: 1,
                rebuilding: true,
                then: 1,
            },
            Event::Reindex { sink: 1, index: 0 },
            Event::Killed {
                lane: 1,
                op: 2,
                after: 2,
                rebuilding: false,
                then: 1,
            },
        ]),
        0
    );
}

/// The review of #498, round 3, m6: the same lane, reattached, on a sink
/// turned back to `backfill = true`: a start rebuilds the index over the
/// reattach's gap into a new generation, with no reindex and no hand step,
/// and the lane is attached and served at the end.
#[test]
fn a_seed_killed_after_its_alias_moved_is_rebuilt_once_backfill_is_on_again() {
    let killed = |op, after, then| Event::Killed {
        lane: 2,
        op,
        after,
        rebuilding: false,
        then,
    };
    let opens = Event::Open {
        ok: true,
        jump: 0,
        drop: None,
        rebuild: false,
    };
    let mut events = vec![
        killed(0, 0, 1),
        killed(3, 1, 0),
        Event::ReindexThenNoBackfill {
            lane: 2,
            skip: false,
        },
        Event::FlipBackfill { sink: 1 },
        Event::NewProcess,
        opens,
    ];
    events.extend(std::iter::repeat_n(Event::Elapse, 6));
    events.extend([
        Event::Apply { index: 0 },
        Event::Elapse,
        Event::Elapse,
        Event::WaitNewest { lane: 2 },
        Event::Attached { lane: 2 },
    ]);
    assert_eq!(replay_solo(events), 0);
}

/// The review of #498, round 2, found by the kill events: a reattach held
/// at its ensure reaches its commit point as the liveness phase lets the
/// hold go, while its process is being stopped. The next process's opening
/// settles its gap: what the lane missed before it is given up from there.
#[test]
fn a_reattach_committed_as_its_process_stops_gives_up_its_gap() {
    assert_eq!(
        replay(vec![
            Event::Killed {
                lane: 3,
                op: 0,
                after: 0,
                rebuilding: false,
                then: 1,
            },
            Event::HoldEnsure { sink: 1 },
            Event::ReindexThenDetach { lane: 2 },
        ]),
        0
    );
}

/// The review of #498, round 2, found by the kill events: a detach deleted
/// an unserved generation, a rebuild took its number again, and the seed was
/// killed after its alias moved there and before its marker, which kept the
/// old generation's uuid in `detaching_from`. A live-only demotion put the
/// marker back with that uuid, and the next ensure took the generation reads
/// see for an auto-created impostor and deleted it. The ensure keeps the
/// generation the alias serves and records its uuid.
#[test]
fn an_ensure_never_deletes_the_generation_reads_see_under_a_number_taken_again() {
    let killed = |lane, op, after| Event::Killed {
        lane,
        op,
        after,
        rebuilding: false,
        then: 1,
    };
    assert_eq!(
        replay_solo(vec![
            Event::Reindex { sink: 1, index: 0 },
            Event::SeedLeavesRecord { lane: 3 },
            killed(0, 1, 0),
            killed(2, 3, 1),
            Event::ReindexThenDetach { lane: 2 },
        ]),
        0
    );
}

/// The review of #498, round 3, F1: the served generation deleted by hand,
/// a rebuild taking its number again, its seed killed after the alias move,
/// then a start with `backfill` off. The live-only demotion once put the
/// marker back seeded under the deleted generation's uuid, the read after it
/// forgot the record, and the lane, taken detached at the start, kept
/// dropping with no record while the slot confirmed. The demotion now takes
/// nothing a number alone names, and a lane is never left dropping with no
/// record.
#[test]
fn a_demotion_over_a_number_taken_again_drops_nothing_unrecorded() {
    replay(vec![
        Event::SeedLeavesRecord { lane: 2 },
        Event::Open {
            ok: false,
            jump: 0,
            drop: None,
            rebuild: false,
        },
        Event::GapOverOwed { lane: 2 },
        Event::RestartLost { lane: 2 },
        Event::Killed {
            lane: 0,
            op: 3,
            after: 1,
            rebuilding: false,
            then: 2,
        },
    ]);
}

/// Issue #505, `a_single_process_never_stops` at 50,000 cases, seed
/// `2718281828`, shrunk: a rebuild over a gap, then a process started while
/// the index's records couldn't be read. Its staging left the lane out, and
/// the sink's end of staging served it all the same: once its records read,
/// the rebuild froze the fence at the new stream's start, past changes the
/// earlier process wrote into the rebuild's generation. A lane a staging
/// left out is now served only once it opens.
#[test]
fn a_lane_its_start_left_out_vouches_for_nothing_written_into_a_rebuild() {
    assert_eq!(
        replay_solo(vec![
            Event::SeedLeavesRecord { lane: 2 },
            Event::ReindexThenDetach { lane: 2 },
            Event::ReindexThenNoBackfill {
                lane: 2,
                skip: false,
            },
            Event::BackfillFlips { lane: 0 },
            Event::Unreadable { lane: 2 },
            Event::Killed {
                lane: 0,
                op: 0,
                after: 0,
                rebuilding: false,
                then: 0,
            },
            Event::Restart {
                sink: 1,
                unreadable: 2,
            },
            Event::Wait {
                lane: 2,
                whole_sink: false,
                searchable: false,
                at: 30,
            },
        ]),
        0
    );
}

/// Issue #505 in its plainest form: a reindex writes into its new
/// generation, and the next process starts while the index's records can't
/// be read. Whether the lane's own restage or a restart of its sink's run
/// reads them, a wait on a change written before the restart is never
/// vouched for while reads see the old generation.
#[test]
fn a_reindex_restarted_with_its_records_unreadable_vouches_for_nothing_it_wrote() {
    let opens = Event::Open {
        ok: true,
        jump: 0,
        drop: None,
        rebuild: false,
    };
    let readable = [
        vec![Event::Restart {
            sink: 1,
            unreadable: 0,
        }],
        vec![
            Event::Readable { sink: 1 },
            Event::Elapse,
            Event::Elapse,
            Event::Elapse,
        ],
    ];
    for readable in readable {
        let mut events = vec![
            opens.clone(),
            Event::Reindex { sink: 1, index: 0 },
            Event::Elapse,
            Event::Apply { index: 0 },
            Event::Elapse,
            Event::Unreadable { lane: 2 },
            Event::NewProcess,
            opens.clone(),
            Event::Elapse,
        ];
        events.extend(readable);
        events.push(Event::WaitWritten { lane: 2 });
        assert_eq!(replay_solo(events), 0);
    }
}

/// Issue #508, `a_single_process_never_stops` at 50,000 cases, seed
/// `5499263349576069899`, shrunk: a reattach of the `backfill = false` lane
/// killed after its commit point, while another lane held the slot behind
/// the horizon. The next process replays everything past the slot's
/// position, so the lane lost only what came before it, and the engine
/// settles the gap there. The world ended the gap at the horizon, so a wait
/// past the real gap read as covering a delete the reattach had accepted.
#[test]
fn a_gap_settled_under_a_replay_ends_where_the_replay_begins() {
    replay_solo(settled_under_a_replay(25));
}

/// The same gap, waited on inside it: the fence refuses it, and an engine
/// settling the gap's end before what the lane lost (a mutation, by hand)
/// vouches for it, which the world reports.
#[test]
fn a_wait_inside_a_gap_settled_under_a_replay_vouches_for_nothing_it_lost() {
    replay_solo(settled_under_a_replay(15));
}

/// Issue #508's events, the wait at `at` on the `backfill = false` lane.
fn settled_under_a_replay(at: u64) -> Vec<Event> {
    vec![
        Event::Killed {
            lane: 0,
            op: 5,
            after: 0,
            rebuilding: false,
            then: 0,
        },
        Event::HoldReads { sink: 1 },
        Event::Horizon { by: 5 },
        Event::ReindexThenNoBackfill {
            lane: 2,
            skip: false,
        },
        Event::RestartLost { lane: 2 },
        Event::Killed {
            lane: 2,
            op: 5,
            after: 2,
            rebuilding: false,
            then: 0,
        },
        Event::Wait {
            lane: 0,
            whole_sink: false,
            searchable: false,
            at,
        },
    ]
}

/// Issue #510, `every_lane_vouches_only_for_what_it_holds` shrunk once a
/// panic in an engine task fails the case: a reattach of the `backfill =
/// false` lane is killed after its commit point while another lane holds
/// the slot behind where reads stood at the detach. The next process replays
/// everything past the slot's position, so the lane lost nothing, and its
/// read settled the open end where the lane stands, below the gap's start.
/// The settle now ends it at its start: an empty gap.
#[test]
fn a_commit_point_gap_settled_behind_where_reads_stood_ends_at_its_start() {
    replay(vec![
        Event::Restart {
            sink: 1,
            unreadable: 2,
        },
        Event::GapThroughRebuild {
            lane: 1,
            moved: false,
        },
        Event::Killed {
            lane: 1,
            op: 5,
            after: 2,
            rebuilding: false,
            then: 0,
        },
    ]);
}

/// Issue #510, `a_single_process_never_stops` shrunk the same way: the slot
/// held behind by a lane restaging a missing target.
#[test]
fn a_commit_point_gap_settled_behind_a_restaging_lane_ends_at_its_start() {
    assert_eq!(
        replay_solo(vec![
            Event::HoldEnsure { sink: 1 },
            Event::RestartLost { lane: 3 },
            Event::Killed {
                lane: 1,
                op: 5,
                after: 2,
                rebuilding: false,
                then: 0,
            },
        ]),
        0
    );
}

/// Issue #511, `every_lane_vouches_only_for_what_it_holds` at 50,000 cases,
/// seed `6481029531395605213`, shrunk: this process applied `orders/primary`
/// to 115, its stream ended, and another process took the slot from 109 and
/// dropped the lane's 110 to 125. The wait at 111, before this process opens
/// again, is right: everything of `orders` at or below 111 is written where
/// reads see it, or is 110, which this process's own reattach gap already
/// accepted as lost. The world started the dropped range at 109, counting
/// that change; it starts it past what a reattach gave up, as it does for a
/// lane already under a record.
#[test]
fn another_process_dropping_a_change_a_reattach_gave_up_takes_nothing_more() {
    replay(vec![
        Event::LiveOnlyBesideMoved { lane: 0 },
        Event::GapOverOwed { lane: 3 },
        Event::Restart {
            sink: 0,
            unreadable: 1,
        },
        Event::Open {
            ok: true,
            jump: 10,
            drop: Some(2),
            rebuild: true,
        },
        Event::ReindexThenDetach { lane: 2 },
        Event::Unheld {
            lane: 2,
            rebuild: false,
            then: 0,
        },
        Event::Wait {
            lane: 2,
            whole_sink: false,
            searchable: false,
            at: 111,
        },
    ]);
}

/// #499, the world's rule since: an operation refused for the slot changes
/// no document. Shrunk from the first run of the rule, seed
/// `169277795980681971` at 5,000 cases: a reattach asked while no stream is
/// held wrote its gap on the marker before its record's delete was refused.
#[test]
fn a_reattach_refused_for_the_slot_writes_no_gap() {
    replay(vec![
        Event::Release { sink: 0 },
        Event::Unheld {
            lane: 1,
            rebuild: false,
            then: 0,
        },
        Event::LiveOnlyBesideMoved { lane: 1 },
    ]);
}

/// The review of #503, M1: a reattach made while the slot is held, its
/// `Attached` taken once the stream ended. The attach writes no gap end with
/// no stream held; the next read while the slot is held settles it.
#[test]
fn an_attached_taken_after_the_stream_ended_writes_no_gap_end() {
    for jump in [0, 10] {
        replay(vec![Event::AttachAfterTheEnd { lane: 0, jump }]);
    }
    replay_solo(vec![Event::AttachAfterTheEnd { lane: 0, jump: 0 }]);
}

/// The world's own model of a late `Attached`: a change published on the lane
/// after the attach comes after its `Attached`, as the builder publishes
/// them. Shrunk from seed `3714444360106556370` at 50,000 cases, which a world
/// that sent a later change first failed (a change after the attach
/// discarded as the detached lane's).
#[test]
fn a_late_attached_comes_before_anything_later_of_its_lane() {
    replay(vec![
        Event::Unheld {
            lane: 0,
            rebuild: false,
            then: 0,
        },
        Event::ReindexThenNoBackfill {
            lane: 2,
            skip: false,
        },
        Event::AttachesLate,
        Event::Reattach { sink: 0, index: 0 },
        Event::Apply { index: 0 },
    ]);
}

/// #502: after an opening, one lane's read is held while changes reach it
/// and its sibling on the same sink: the sibling is read, written and
/// vouched for; the lane is written only once its own read lands.
/// Shrunk, with `Run::unread` made always false, from the first run of
/// `a_single_process_never_stops` (seed 11 at 2,000 cases): "users@15 written
/// with its records last read under stream 3, while 4 is held".
#[test]
fn one_lanes_held_read_holds_only_that_lane() {
    for lane in 0..4 {
        replay(vec![Event::OneReadHeld { lane }]);
        replay_solo(vec![Event::OneReadHeld { lane }]);
    }
    let shrunk = vec![
        Event::ReindexThenDetach { lane: 3 },
        Event::OneReadHeld { lane: 1 },
    ];
    replay(shrunk.clone());
    replay_solo(shrunk);
}

/// #499 and #502 together: a reattach made while the slot is held, its
/// `Attached` taken once the stream ended, then the lane's read held at the
/// next opening while changes reach it and its sibling. No gap changes and
/// no marker is stamped with no stream held, no lane is served unread, and
/// nothing of the lane is written before its own read lands.
#[test]
fn a_late_attached_and_a_held_read_hold_every_rule_at_once() {
    let opens = Event::Open {
        ok: true,
        jump: 0,
        drop: None,
        rebuild: false,
    };
    for jump in [0, 10] {
        let events = vec![
            opens.clone(),
            Event::Detach {
                lane: 0,
                fails: false,
            },
            Event::Apply { index: 0 },
            Event::Elapse,
            Event::Elapse,
            Event::Unblock { lane: 0 },
            Event::AttachesLate,
            Event::Reattach { sink: 0, index: 0 },
            Event::Elapse,
            Event::StreamEnds {
                jump,
                drop: None,
                rebuild: false,
            },
            Event::Elapse,
            Event::HoldRead { lane: 0 },
            opens.clone(),
            Event::Apply { index: 0 },
            Event::Apply { index: 1 },
            Event::Elapse,
            Event::WaitNewest { lane: 1 },
            Event::ReleaseRead { lane: 0 },
            Event::Elapse,
            Event::Apply { index: 0 },
            Event::Elapse,
            Event::WaitUnwritten { lane: 0 },
            Event::WaitNewest { lane: 0 },
        ];
        replay(events.clone());
        if jump == 0 {
            replay_solo(events);
        }
    }
}

/// F1 of the second review of #503 against the world's exact gap ends
/// (#508): an `Attached` taken once the stream ended leaves the end open;
/// the same process's next read while the slot is held writes the attach's
/// place, and a later process, which never heard the attach, settles it
/// where its lane stands. Either way no wait is vouched inside what the lane
/// lost, and nothing past the end is refused for good.
#[test]
fn a_late_attach_end_is_settled_as_the_world_says_in_either_process() {
    let opens = Event::Open {
        ok: true,
        jump: 0,
        drop: None,
        rebuild: false,
    };
    for later in [false, true] {
        for jump in [0, 10] {
            let mut events = vec![
                opens.clone(),
                Event::Detach {
                    lane: 0,
                    fails: false,
                },
                Event::Apply { index: 0 },
                Event::Elapse,
                Event::Elapse,
                Event::Unblock { lane: 0 },
                Event::AttachesLate,
                Event::Reattach { sink: 0, index: 0 },
                Event::Elapse,
                Event::StreamEnds {
                    jump,
                    drop: None,
                    rebuild: false,
                },
                Event::Elapse,
                Event::Apply { index: 0 },
                Event::Elapse,
            ];
            if later {
                events.push(Event::NewProcess);
            }
            events.extend([
                opens.clone(),
                Event::Elapse,
                Event::Apply { index: 0 },
                Event::Elapse,
                Event::WaitUnwritten { lane: 0 },
                Event::WaitNewest { lane: 0 },
            ]);
            replay(events.clone());
            if jump == 0 {
                replay_solo(events);
            }
        }
    }
}

/// The combined #503/#504 sweep, seed `1516809286298032478` of
/// `every_lane_vouches_only_for_what_it_holds` at 50,000 cases, shrunk:
/// another process rebuilds `audit`'s lane into a new generation while this
/// one's stream ends during the lane's read again. The lane's writes wait
/// for that read, which finds the other process's change, as `main`'s read
/// did: none goes into the generation the rebuild leaves behind.
#[test]
fn a_lanes_writes_wait_for_its_read_once_the_stream_ends() {
    assert_eq!(
        replay(vec![
            Event::RebuildFromLiveOnly {
                lane: 0,
                flip_back: false,
            },
            Event::ReindexThenDetach { lane: 2 },
            Event::HoldReads { sink: 0 },
            Event::Unheld {
                lane: 0,
                rebuild: true,
                then: 5,
            },
            Event::RestartLost { lane: 2 },
        ]),
        1
    );
}
