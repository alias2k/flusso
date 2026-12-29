//! A sink engine writes several lane items at once (ADR 0012 stage 2), and
//! keeps every guarantee it had writing one at a time:
//!
//! - **per document**: never two writes of one document at once, and the
//!   versions written never go down (a later build lands after an earlier one);
//! - **per lane**: confirmation and the fence never pass an earlier item that
//!   is still being written, whatever finishes first;
//! - **selection**: live items before backfill, except every fourth contested
//!   grant; `SnapshotComplete` and a reindex are barriers;
//! - **failure and stop**: the writes in flight finish before the run ends.
//!
//! Each test drives one engine over a real channel lane, publishing items by
//! hand, on paused time. The randomized test replays with
//! `FLUSSO_SCHEDULE_SEED=<seed>`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::FutureExt;
use kernel::{Envelope, GenericValue, IndexMapping, IndexName, Position, SinkName};
use sink::{Sink, Visibility, WriteReport};
use stream::{Batch, LaneItem, Producer, Stream};
use stream_channel::ChannelStream;
use tokio::sync::Notify;

use super::{PositionObserver, mapping, sink_name, users};
use crate::{
    FailurePolicies, FailurePolicy, Observer, Progress, Result, SinkControl, SinkEngine, Stop,
};
use stream::LaneKey;

/// A small deterministic generator, so a schedule replays from its seed.
#[derive(Debug)]
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// A sink that records everything a test asks about: each write's start and
/// end, two writes of one document at once, versions going down, how many
/// writes ran at once. A write can be held until released, delayed at random,
/// or failed once.
#[derive(Debug)]
struct Probe {
    log: Mutex<Vec<String>>,
    writing: Mutex<HashSet<String>>,
    overlapped: AtomicBool,
    versions: Mutex<HashMap<String, i64>>,
    regressed: AtomicBool,
    now: AtomicUsize,
    most: AtomicUsize,
    /// The live writes running, and the most that ran at once.
    live_now: AtomicUsize,
    live_most: AtomicUsize,
    /// The empty caught-up writes out, counted from the call, before the
    /// refresh lock; the most out at once; and how many were sent.
    refreshes_now: AtomicUsize,
    refreshes_most: AtomicUsize,
    refreshes_total: AtomicUsize,
    /// What the sink suggests for its backfill writes, and how often it was
    /// asked.
    suggests: Mutex<Option<usize>>,
    /// The bytes in flight it names beside them.
    suggests_bytes: Mutex<Option<u64>>,
    asked: AtomicUsize,
    /// Never answer what is asked about backfill writes.
    silent: AtomicBool,
    held: Mutex<HashSet<String>>,
    released: Notify,
    fail_once: Mutex<HashSet<String>>,
    /// A write holding one of these reports the destination busy, every
    /// time, and still lands.
    busy: Mutex<HashSet<String>>,
    /// A write holding one of these fails once as refused busy.
    busy_fail_once: Mutex<HashSet<String>>,
    /// One write in four reports the destination busy, from the delays'
    /// generator.
    busy_at_random: AtomicBool,
    /// Up to this many writes fail at random (one in eight), from the delays'
    /// generator, so a seed replays them.
    random_failures: AtomicUsize,
    rejects: Mutex<HashSet<String>>,
    delays: Option<Mutex<Rng>>,
    caught_up: Mutex<Vec<bool>>,
    visibility: fn(bool) -> Visibility,
    ordered: bool,
    /// Held across every caught-up write, as the OpenSearch sink holds its
    /// one refresh: a caught-up write waits for the one before it.
    refresh_lock: Option<tokio::sync::Mutex<()>>,
}

impl Probe {
    fn new() -> Self {
        Self {
            log: Mutex::default(),
            writing: Mutex::default(),
            overlapped: AtomicBool::new(false),
            versions: Mutex::default(),
            regressed: AtomicBool::new(false),
            now: AtomicUsize::new(0),
            most: AtomicUsize::new(0),
            live_now: AtomicUsize::new(0),
            live_most: AtomicUsize::new(0),
            refreshes_now: AtomicUsize::new(0),
            refreshes_most: AtomicUsize::new(0),
            refreshes_total: AtomicUsize::new(0),
            suggests: Mutex::default(),
            suggests_bytes: Mutex::default(),
            asked: AtomicUsize::new(0),
            silent: AtomicBool::new(false),
            held: Mutex::default(),
            released: Notify::new(),
            fail_once: Mutex::default(),
            busy: Mutex::default(),
            busy_fail_once: Mutex::default(),
            busy_at_random: AtomicBool::new(false),
            random_failures: AtomicUsize::new(0),
            rejects: Mutex::default(),
            delays: None,
            caught_up: Mutex::default(),
            visibility: |_| Visibility::Immediate,
            ordered: false,
            refresh_lock: None,
        }
    }

    /// Suggest this many backfill writes when asked.
    fn suggesting(self, writes: usize) -> Self {
        *self.suggests.lock().unwrap() = Some(writes);
        self
    }

    /// Name this many bytes in flight beside the suggested writes.
    fn suggesting_bytes(self, bytes: u64) -> Self {
        *self.suggests_bytes.lock().unwrap() = Some(bytes);
        self
    }

    fn most_live_at_once(&self) -> usize {
        self.live_most.load(Ordering::SeqCst)
    }

    fn with_delays(mut self, seed: u64) -> Self {
        self.delays = Some(Mutex::new(Rng(seed.max(1))));
        self
    }

    fn holding(self, ids: &[&str]) -> Self {
        self.held
            .lock()
            .unwrap()
            .extend(ids.iter().map(|id| (*id).to_owned()));
        self
    }

    fn failing_once(self, ids: &[&str]) -> Self {
        self.fail_once
            .lock()
            .unwrap()
            .extend(ids.iter().map(|id| (*id).to_owned()));
        self
    }

    /// Report the destination busy from every write holding one of `ids`.
    fn busy_on(self, ids: &[&str]) -> Self {
        self.busy
            .lock()
            .unwrap()
            .extend(ids.iter().map(|id| (*id).to_owned()));
        self
    }

    /// Fail the first write of each of `ids` as refused busy.
    fn refusing_busy_once(self, ids: &[&str]) -> Self {
        self.busy_fail_once
            .lock()
            .unwrap()
            .extend(ids.iter().map(|id| (*id).to_owned()));
        self
    }

    fn busy_at_random(self) -> Self {
        self.busy_at_random.store(true, Ordering::SeqCst);
        self
    }

    fn failing_at_random(self, writes: usize) -> Self {
        self.random_failures.store(writes, Ordering::SeqCst);
        self
    }

    /// Reject these documents item by item, on every write: the engine's
    /// failure policy decides them.
    fn rejecting(self, ids: &[&str]) -> Self {
        self.rejects
            .lock()
            .unwrap()
            .extend(ids.iter().map(|id| (*id).to_owned()));
        self
    }

    /// A sink whose readers consume its output in order.
    fn ordered(mut self) -> Self {
        self.ordered = true;
        self
    }

    /// Caught-up writes one at a time behind a lock, each refreshing for a
    /// random time; an unforced write is `Deferred`, so a position is
    /// searchable only once a caught-up write covers it.
    fn locking_refreshes(mut self) -> Self {
        self.refresh_lock = Some(tokio::sync::Mutex::new(()));
        self.visibility = |caught_up| {
            if caught_up {
                Visibility::Immediate
            } else {
                Visibility::Deferred
            }
        };
        self
    }

    fn visible(mut self, visibility: fn(bool) -> Visibility) -> Self {
        self.visibility = visibility;
        self
    }

    fn release(&self, id: &str) {
        self.held.lock().unwrap().remove(id);
        self.released.notify_waiters();
    }

    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    /// The order writes started in, by their documents.
    fn starts(&self) -> Vec<String> {
        self.log()
            .into_iter()
            .filter_map(|line| line.strip_prefix("start ").map(str::to_owned))
            .collect()
    }

    fn most_at_once(&self) -> usize {
        self.most.load(Ordering::SeqCst)
    }

    fn most_refreshes_at_once(&self) -> usize {
        self.refreshes_most.load(Ordering::SeqCst)
    }

    async fn wait_while_held(&self, ids: &[String]) {
        loop {
            let released = self.released.notified();
            let held = {
                let held = self.held.lock().unwrap();
                ids.iter().any(|id| held.contains(id))
            };
            if !held {
                return;
            }
            released.await;
        }
    }
}

/// One empty caught-up write out, until it returns or its run drops it.
struct RefreshOut<'a>(&'a AtomicUsize);

impl Drop for RefreshOut<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl Sink for Probe {
    async fn write(&self, envelopes: &[Envelope], caught_up: bool) -> sink::Result<WriteReport> {
        let ids: Vec<String> = envelopes.iter().map(|e| e.id.clone()).collect();
        let label = ids.join(",");
        {
            let mut writing = self.writing.lock().unwrap();
            for id in &ids {
                if !writing.insert(id.clone()) {
                    self.overlapped.store(true, Ordering::SeqCst);
                }
            }
        }
        // A quiet lane's empty caught-up write holds a write slot only on an
        // ordered sink; it is counted on its own everywhere.
        let slot = !envelopes.is_empty() || self.ordered;
        let _refresh_out = envelopes.is_empty().then(|| {
            self.refreshes_total.fetch_add(1, Ordering::SeqCst);
            let out = self.refreshes_now.fetch_add(1, Ordering::SeqCst) + 1;
            self.refreshes_most.fetch_max(out, Ordering::SeqCst);
            RefreshOut(&self.refreshes_now)
        });
        if slot {
            let now = self.now.fetch_add(1, Ordering::SeqCst) + 1;
            self.most.fetch_max(now, Ordering::SeqCst);
        }
        let live = envelopes.first().is_some_and(|e| e.position.is_some());
        if live {
            let live_now = self.live_now.fetch_add(1, Ordering::SeqCst) + 1;
            self.live_most.fetch_max(live_now, Ordering::SeqCst);
        }
        self.caught_up.lock().unwrap().push(caught_up);
        self.log.lock().unwrap().push(format!("start {label}"));

        self.wait_while_held(&ids).await;
        let delay = self.delays.as_ref().map(|rng| rng.lock().unwrap().below(8));
        if let Some(delay) = delay {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        let _refreshing = match (&self.refresh_lock, caught_up) {
            (Some(lock), true) => {
                let guard = lock.lock().await;
                let refresh = self.delays.as_ref().map(|rng| rng.lock().unwrap().below(8));
                tokio::time::sleep(Duration::from_millis(refresh.unwrap_or(1))).await;
                Some(guard)
            }
            _ => None,
        };
        let failed = {
            let mut fail_once = self.fail_once.lock().unwrap();
            ids.iter().any(|id| fail_once.remove(id))
        } || (self.random_failures.load(Ordering::SeqCst) > 0
            && self
                .delays
                .as_ref()
                .is_some_and(|rng| rng.lock().unwrap().below(8) == 0)
            && self
                .random_failures
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                    left.checked_sub(1)
                })
                .is_ok());

        let refused_busy = !failed && {
            let mut once = self.busy_fail_once.lock().unwrap();
            ids.iter().any(|id| once.remove(id))
        };
        let busy = {
            let busy = self.busy.lock().unwrap();
            ids.iter().any(|id| busy.contains(id))
        } || (!envelopes.is_empty()
            && self.busy_at_random.load(Ordering::SeqCst)
            && self
                .delays
                .as_ref()
                .is_some_and(|rng| rng.lock().unwrap().below(4) == 0));
        let failed = failed || refused_busy;

        if !failed {
            let mut versions = self.versions.lock().unwrap();
            for envelope in envelopes {
                let version = match &envelope.document {
                    Some(GenericValue::Map(fields)) => match fields.get("v") {
                        Some(GenericValue::BigInt(v)) => *v,
                        _ => 0,
                    },
                    _ => 0,
                };
                let last = versions.entry(envelope.id.clone()).or_insert(version);
                if version < *last {
                    self.regressed.store(true, Ordering::SeqCst);
                }
                *last = version;
            }
        }
        {
            let mut writing = self.writing.lock().unwrap();
            for id in &ids {
                writing.remove(id);
            }
        }
        if slot {
            self.now.fetch_sub(1, Ordering::SeqCst);
        }
        if live {
            self.live_now.fetch_sub(1, Ordering::SeqCst);
        }
        self.log
            .lock()
            .unwrap()
            .push(format!("{} {label}", if failed { "failed" } else { "end" }));
        if refused_busy {
            return Err(sink::SinkError::Busy(format!("{label} refused as busy")));
        }
        if failed {
            return Err(sink::SinkError::Write(format!("{label} failed")));
        }
        let rejected: Vec<sink::RejectedDocument> = {
            let rejects = self.rejects.lock().unwrap();
            envelopes
                .iter()
                .filter(|e| rejects.contains(&e.id))
                .map(|e| sink::RejectedDocument {
                    index: e.index.to_string(),
                    id: e.id.clone(),
                    reason: "simulated rejection".to_owned(),
                })
                .collect()
        };
        Ok(WriteReport::clean()
            .rejecting(rejected)
            .busy(u32::from(busy))
            .visible((self.visibility)(caught_up)))
    }

    async fn is_seeded(&self, _: &IndexName) -> sink::Result<bool> {
        Ok(true)
    }

    async fn mark_seeded(&self, index: &IndexName) -> sink::Result<()> {
        self.log.lock().unwrap().push(format!("seeded {index}"));
        Ok(())
    }

    fn ordered(&self) -> bool {
        self.ordered
    }

    async fn backfill_capacity(&self) -> Option<sink::BackfillCapacity> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        if self.silent.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        let writes = self
            .suggests
            .lock()
            .unwrap()
            .and_then(std::num::NonZeroUsize::new)?;
        let bytes = self
            .suggests_bytes
            .lock()
            .unwrap()
            .and_then(std::num::NonZeroU64::new);
        Some(sink::BackfillCapacity::of(writes).with_bytes_in_flight(bytes))
    }

    async fn reindex(&self, mapping: &IndexMapping) -> sink::Result<()> {
        self.log
            .lock()
            .unwrap()
            .push(format!("reindex {}", mapping.index));
        Ok(())
    }
}

/// One sink engine over a channel lane, its observer, and the lane's
/// producing end, so a test publishes items by hand.
struct Rig {
    probe: Arc<Probe>,
    /// One engine for the whole test: a restart runs it again, as the daemon
    /// does, so what it keeps across runs (fences, a failed run) carries over.
    sink_engine: Arc<SinkEngine>,
    stream: Arc<ChannelStream>,
    progress: Arc<Progress>,
    name: SinkName,
    observer: Arc<PositionObserver>,
    lane: Box<dyn Producer<LaneItem>>,
    /// With a second index (`orders`), its lane: ids `d`, `e`, `f` and
    /// `orders-*` go there, every other to `users`.
    orders: Option<Box<dyn Producer<LaneItem>>>,
    /// With a third index (`items`), its lane: ids `items-*` go there.
    items: Option<Box<dyn Producer<LaneItem>>>,
    control: tokio::sync::mpsc::Sender<SinkControl>,
    engine: Option<tokio::task::JoinHandle<Result<()>>>,
    stop: Stop,
    version: i64,
    /// The version each id was last published at.
    published: HashMap<String, i64>,
    /// The last live position published on each index's lane.
    last_live: HashMap<IndexName, u64>,
    /// The bytes each backfill page says it holds (`None`: it names none).
    page_bytes: Option<usize>,
}

/// How a [`Rig`]'s engine is set up beside its writes.
struct Shape {
    write_documents: usize,
    two: bool,
    /// A third index, `items`, beside the two.
    three: bool,
    apart: bool,
    backfill: Option<usize>,
    /// Whether the sink is ever backfilled (`backfill = false` when not).
    takes_backfill: bool,
    /// Whether `writes` was set for the deployment, not defaulted.
    writes_set: bool,
    /// The bytes set for one backfill write (`None`: the sink is asked).
    bulk: Option<usize>,
}

impl Rig {
    /// One lane item per write: what these tests were written for. Merging
    /// ready items is `tests::merge`'s, and the schedule test runs both.
    fn new(probe: Probe, writes: usize) -> Self {
        Self::with_policies(probe, writes, FailurePolicies::default())
    }

    fn with_policies(probe: Probe, writes: usize, policies: FailurePolicies) -> Self {
        Self::built(probe, writes, policies, 1)
    }

    /// Ready items merged into one write, up to the default limit.
    fn merging(probe: Probe, writes: usize) -> Self {
        Self::built(
            probe,
            writes,
            FailurePolicies::default(),
            crate::BatchPolicy::default().max_changes,
        )
    }

    /// Over two indexes, `users` and `orders`, merging when `merge`.
    fn two_indexes(probe: Probe, writes: usize, merge: bool) -> Self {
        Self::over(
            probe,
            writes,
            FailurePolicies::default(),
            if merge {
                crate::BatchPolicy::default().max_changes
            } else {
                1
            },
            true,
        )
    }

    fn built(
        probe: Probe,
        writes: usize,
        policies: FailurePolicies,
        write_documents: usize,
    ) -> Self {
        Self::over(probe, writes, policies, write_documents, false)
    }

    fn over(
        probe: Probe,
        writes: usize,
        policies: FailurePolicies,
        write_documents: usize,
        two: bool,
    ) -> Self {
        Self::over_with(probe, writes, policies, write_documents, two, false)
    }

    /// One item per write, with `backfill` writes at once set for backfill
    /// (`None`: the sink is asked at a staging), over two indexes when `two`.
    fn backfilling(probe: Probe, writes: usize, backfill: Option<usize>, two: bool) -> Self {
        Self::assembled(
            probe,
            writes,
            FailurePolicies::default(),
            Shape {
                write_documents: 1,
                two,
                three: false,
                apart: false,
                backfill,
                takes_backfill: true,
                writes_set: false,
                bulk: None,
            },
        )
    }

    /// As [`over`](Self::over), with every write on a task of its own when
    /// `apart`, as a write of many documents runs.
    fn apart(probe: Probe, writes: usize, merge: bool, two: bool) -> Self {
        let write_documents = if merge {
            crate::BatchPolicy::default().max_changes
        } else {
            1
        };
        Self::over_with(
            probe,
            writes,
            FailurePolicies::default(),
            write_documents,
            two,
            true,
        )
    }

    fn over_with(
        probe: Probe,
        writes: usize,
        policies: FailurePolicies,
        write_documents: usize,
        two: bool,
        apart: bool,
    ) -> Self {
        Self::assembled(
            probe,
            writes,
            policies,
            Shape {
                write_documents,
                two,
                three: false,
                apart,
                backfill: None,
                takes_backfill: true,
                writes_set: false,
                bulk: None,
            },
        )
    }

    fn assembled(probe: Probe, writes: usize, policies: FailurePolicies, shape: Shape) -> Self {
        let Shape {
            write_documents,
            two,
            three,
            apart,
            backfill,
            takes_backfill,
            writes_set,
            bulk,
        } = shape;
        let name = sink_name("primary");
        let indexes: Vec<IndexName> = match (two, three) {
            (_, true) => vec![items(), orders(), users()],
            (true, false) => vec![orders(), users()],
            (false, false) => vec![users()],
        };
        let two = two || three;
        let stream = Arc::new(ChannelStream::over(1024, indexes.clone(), [name.clone()]));
        let lane = stream
            .lane(&LaneKey::new(users(), name.clone()))
            .unwrap()
            .producer;
        let orders_lane = two.then(|| {
            stream
                .lane(&LaneKey::new(orders(), name.clone()))
                .unwrap()
                .producer
        });
        let items_lane = three.then(|| {
            stream
                .lane(&LaneKey::new(items(), name.clone()))
                .unwrap()
                .producer
        });
        let (control, _) = tokio::sync::mpsc::channel(4);
        let probe = Arc::new(probe);
        let observer = Arc::new(PositionObserver::default());
        let stop = Stop::new();
        let progress = Arc::new(Progress::of(indexes.clone(), [name.clone()]));
        let mappings = indexes
            .iter()
            .map(|index| IndexMapping {
                index: index.clone(),
                ..mapping()
            })
            .collect();
        let sink_engine = SinkEngine::new(
            name.clone(),
            Arc::clone(&probe) as Arc<dyn Sink>,
            Arc::clone(&stream) as Arc<dyn Stream>,
            mappings,
            Arc::clone(&progress),
        )
        .with_writes(writes)
        .with_writes_set(writes_set)
        .with_backfill_writes(backfill)
        .with_backfill_write_bytes(bulk)
        .with_options(sink::SinkOptions {
            backfill: takes_backfill,
        })
        .with_write_documents(write_documents)
        .with_failure_policies(policies)
        .with_stop(stop.clone())
        .with_observer(Arc::clone(&observer) as Arc<dyn Observer>);
        let sink_engine = Arc::new(if apart {
            sink_engine.with_every_write_on_a_task()
        } else {
            sink_engine
        });
        Self {
            probe,
            sink_engine,
            stream,
            progress,
            name,
            observer,
            lane,
            orders: orders_lane,
            items: items_lane,
            control,
            engine: None,
            stop,
            version: 0,
            published: HashMap::new(),
            last_live: HashMap::new(),
            page_bytes: None,
        }
    }

    fn start(mut self) -> Self {
        let engine = Arc::clone(&self.sink_engine);
        let (control, mut rx) = tokio::sync::mpsc::channel(4);
        self.control = control;
        self.engine = Some(tokio::spawn(async move { engine.run(&mut rx).await }));
        self
    }

    /// Start, and land one write at position 0 before the test's own items:
    /// a fresh engine writes its first item alone (a previous process may
    /// have stopped on it), so a test of several writes at once starts after
    /// one has landed. The warm-up leaves no trace in the logs.
    async fn warm(self) -> Self {
        let mut rig = self.start();
        rig.live(0, &["warm"]).await;
        until("the warm-up write", || {
            super::covered(&rig.progress) == Some(Position::new(0))
        })
        .await;
        rig.probe.log.lock().unwrap().clear();
        rig.observer.forget();
        rig
    }

    /// Over two indexes: land one write on each lane before the test's own
    /// items, as [`warm`](Self::warm) does for one, at position 1.
    async fn warm_two(self) -> Self {
        let mut rig = self.start();
        rig.live(1, &["warm", "orders-warm"]).await;
        until("the warm-up writes", || {
            super::covered(&rig.progress) == Some(Position::new(1))
        })
        .await;
        rig.probe.log.lock().unwrap().clear();
        rig.observer.forget();
        rig
    }

    /// Whether an item of `index`'s lane waits there, not taken by the
    /// engine.
    fn queued(&self, index: &IndexName) -> bool {
        !self
            .stream
            .lane(&LaneKey::new(index.clone(), self.name.clone()))
            .unwrap()
            .consumer
            .is_empty()
    }

    /// The outcome of the running engine, once it ends.
    async fn ended(&mut self) -> Result<()> {
        self.engine.take().unwrap().await.unwrap()
    }

    /// The index an id belongs to.
    fn index_of(&self, id: &str) -> IndexName {
        if self.items.is_some() && id.starts_with("items-") {
            items()
        } else if self.orders.is_some()
            && (matches!(id, "d" | "e" | "f") || id.starts_with("orders-"))
        {
            orders()
        } else {
            users()
        }
    }

    /// The ids of each index, users first; an index with none is left out.
    fn split<'a>(&self, ids: &[&'a str]) -> Vec<(IndexName, Vec<&'a str>)> {
        let mut parts: Vec<(IndexName, Vec<&str>)> = Vec::new();
        for index in [users(), orders(), items()] {
            let mine: Vec<&str> = ids
                .iter()
                .copied()
                .filter(|id| self.index_of(id) == index)
                .collect();
            if !mine.is_empty() {
                parts.push((index, mine));
            }
        }
        parts
    }

    fn producer(&self, index: &IndexName) -> &dyn Producer<LaneItem> {
        match (&self.orders, &self.items) {
            (_, Some(items_lane)) if *index == items() => items_lane.as_ref(),
            (Some(orders_lane), _) if *index == orders() => orders_lane.as_ref(),
            _ => self.lane.as_ref(),
        }
    }

    fn envelopes(&mut self, ids: &[&str], position: Option<Position>) -> Arc<[Envelope]> {
        self.version += 1;
        let version = self.version;
        for id in ids {
            self.published.insert((*id).to_owned(), version);
        }
        ids.iter()
            .map(|id| {
                Envelope::upsert(
                    self.index_of(id),
                    *id,
                    GenericValue::Map(BTreeMap::from([(
                        "v".to_owned(),
                        GenericValue::BigInt(version),
                    )])),
                    position,
                    chrono::Utc::now(),
                )
            })
            .collect::<Vec<_>>()
            .into()
    }

    /// Publish a live batch, one item per index it touches, then register
    /// each as the ingest engine does (a lane it has nothing for, skipped).
    async fn live(&mut self, position: u64, ids: &[&str]) {
        let position = Position::new(position);
        let parts = self.split(ids);
        for (index, mine) in &parts {
            self.last_live.insert(index.clone(), position.seq);
            let envelopes = self.envelopes(mine, Some(position));
            self.producer(index)
                .publish(LaneItem::Batch(Batch {
                    key: Some(stream::ItemKey::new(position.seq)),
                    position: Some(position),
                    envelopes,
                    hold: Default::default(),
                    walked: None,
                    ticket: None,
                    ..Default::default()
                }))
                .await
                .unwrap();
            self.progress.published(
                &LaneKey::new(index.clone(), self.name.clone()),
                stream::ItemKey::new(position.seq),
                position,
                position,
            );
        }
        if self.orders.is_some() {
            let third = self.items.is_some().then(items);
            for index in [users(), orders()].into_iter().chain(third) {
                if !parts.iter().any(|(touched, _)| *touched == index) {
                    self.progress
                        .skipped(&LaneKey::new(index, self.name.clone()), position);
                }
            }
        }
    }

    async fn backfill(&mut self, ids: &[&str]) {
        for (index, mine) in self.split(ids) {
            let envelopes = self.envelopes(&mine, None);
            let hold = match self.page_bytes {
                Some(bytes) => stream::Hold::sized(Arc::new(()), bytes),
                None => stream::Hold::default(),
            };
            self.producer(&index)
                .publish(LaneItem::Batch(Batch {
                    key: None,
                    position: None,
                    envelopes,
                    hold,
                    walked: None,
                    ticket: None,
                    ..Default::default()
                }))
                .await
                .unwrap();
        }
    }

    async fn complete(&self) {
        self.lane
            .publish(LaneItem::SnapshotComplete {
                index: users(),
                ticket: stream::Ticket::new(1),
            })
            .await
            .unwrap();
    }

    fn applied(&self) -> Vec<String> {
        self.observer
            .events()
            .into_iter()
            .filter(|e| e.starts_with("applied"))
            .collect()
    }

    fn searchable(&self) -> Vec<String> {
        self.observer
            .events()
            .into_iter()
            .filter(|e| e.starts_with("searchable"))
            .collect()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some(engine) = self.engine.take() {
            engine.abort();
        }
    }
}

/// Wait (in paused time) until `condition` holds, failing after a minute.
async fn until(what: &str, mut condition: impl FnMut() -> bool) {
    for _ in 0..60_000 {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    panic!("timed out waiting for {what}");
}

/// Let the engine run what it can without the clock moving.
async fn settle() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
}

fn seeds() -> Vec<u64> {
    match std::env::var("FLUSSO_SCHEDULE_SEED") {
        Ok(seed) => vec![seed.parse().expect("FLUSSO_SCHEDULE_SEED is a number")],
        Err(_) => (1..=200).collect(),
    }
}

/// Random lane traffic over a few documents: live batches and backfill pages
/// in any mix, each holding a random set of ids, every write taking a random
/// time, and up to three writes failing at random: each failure ends the run
/// and the engine restarts, as the daemon restarts it, so an earlier item
/// fails while later ones sharing its documents wait. Builds are numbered in
/// lane order (the version), as the one ingest task builds them. Whatever the
/// schedule, no document is written twice at once, its versions never go
/// down, every document ends at its last version, the lane drains with the
/// confirmation at the last position, and each lane's last live position ends
/// searchable with no new traffic. Every schedule also runs over a sink that
/// holds one lock across its caught-up writes (as the OpenSearch sink holds
/// its refresh) and leaves unforced writes `Deferred`. The merging schedules
/// run with the default merge wait, so items ready while a write is out wait
/// for it (bounded) before going out merged. The schedules of four writes
/// run again with every write on a task of its own, and two more sets run
/// with more backfill writes than live ones (4 beside 2, 8 beside 4): the
/// writes at once stay within the backfill setting and the live ones within
/// `writes`. The same two sets run once more with a size for a backfill
/// write that four pages fill, so ready pages of a lane go out merged, over
/// a sink that answers busy to one write in four, so the backfill writes in
/// use are cut and come back while the schedule runs.
mod a_document_is_never_written_twice_at_once_and_its_versions_never_go_down {
    use super::{EVERY_SETTING, MERGED_AND_BUSY};

    #[test]
    fn on_one_index() {
        super::every_schedule_holds(false, false, &EVERY_SETTING);
    }

    #[test]
    fn on_two_indexes() {
        super::every_schedule_holds(false, true, &EVERY_SETTING);
    }

    #[test]
    fn on_one_index_behind_a_refresh_lock() {
        super::every_schedule_holds(true, false, &EVERY_SETTING);
    }

    #[test]
    fn on_two_indexes_behind_a_refresh_lock() {
        super::every_schedule_holds(true, true, &EVERY_SETTING);
    }

    #[test]
    fn on_one_index_with_merged_backfill_writes_and_a_busy_destination() {
        super::every_schedule_holds(false, false, &MERGED_AND_BUSY);
    }

    #[test]
    fn on_two_indexes_with_merged_backfill_writes_and_a_busy_destination() {
        super::every_schedule_holds(false, true, &MERGED_AND_BUSY);
    }
}

/// One setting of a schedule: the live writes, every write on a task of its
/// own, the backfill writes set, and whether backfill writes are merged up
/// to a size over a sink that answers busy.
type Setting = (usize, bool, Option<usize>, bool);

const EVERY_SETTING: [Setting; 6] = [
    (1, false, None, false),
    (2, false, None, false),
    (4, false, None, false),
    (4, true, None, false),
    (2, false, Some(4), false),
    (4, true, Some(8), false),
];

const MERGED_AND_BUSY: [Setting; 2] = [(2, false, Some(4), true), (4, true, Some(8), true)];

/// The bytes a backfill page of the schedules names, and the size of a
/// backfill write where they merge.
const PAGE_BYTES: usize = 1_000;
const BULK_BYTES: usize = 4 * PAGE_BYTES;

/// A quarter of the schedules described above: every seed over every setting
/// of the writes, with merging off and on, for one sink (`locked`: it holds
/// one lock across its caught-up writes) and one or `two` indexes. Four tests
/// share the schedules because together they run longer than the three
/// minutes an engine unit test may take on a loaded runner.
fn every_schedule_holds(locked: bool, two: bool, settings: &[Setting]) {
    let mut concurrent = false;
    let mut restarted = false;
    for merge in [false, true] {
        for (writes, apart, backfill, bulk) in settings.iter().copied() {
            for seed in seeds() {
                let (at_once, failed) = super::paused_runtime().block_on(one_schedule(
                    seed, writes, merge, two, locked, apart, backfill, bulk,
                ));
                concurrent |= at_once;
                restarted |= failed;
            }
        }
    }
    assert!(concurrent, "some schedule wrote several items at once");
    assert!(restarted, "some schedule failed a write and restarted");
}

/// One schedule of the tests above, on its own runtime so a seed replays
/// alone: whether it wrote several items at once, and whether it restarted.
async fn one_schedule(
    seed: u64,
    writes: usize,
    merge: bool,
    two: bool,
    locked: bool,
    apart: bool,
    backfill: Option<usize>,
    bulk: bool,
) -> (bool, bool) {
    const IDS: [&str; 6] = ["a", "b", "c", "d", "e", "f"];
    let mut restarted = false;
    let mut rng = Rng(seed * 7919 + writes as u64);
    let probe = Probe::new().with_delays(seed).failing_at_random(3);
    let probe = if locked {
        probe.locking_refreshes()
    } else {
        probe
    };
    let probe = if bulk { probe.busy_at_random() } else { probe };
    let mut rig = if backfill.is_some() {
        let write_documents = if merge {
            crate::BatchPolicy::default().max_changes
        } else {
            1
        };
        Rig::assembled(
            probe,
            writes,
            FailurePolicies::default(),
            Shape {
                write_documents,
                two,
                three: false,
                apart,
                backfill,
                takes_backfill: true,
                writes_set: false,
                bulk: bulk.then_some(BULK_BYTES),
            },
        )
    } else if apart {
        Rig::apart(probe, writes, merge, two)
    } else if two {
        Rig::two_indexes(probe, writes, merge)
    } else if merge {
        Rig::merging(probe, writes)
    } else {
        Rig::new(probe, writes)
    }
    .start();
    rig.page_bytes = bulk.then_some(PAGE_BYTES);
    let mut last: HashMap<&str, i64> = HashMap::new();
    let mut position = 0;
    for _ in 0..60 {
        let mut ids: Vec<&str> = IDS.iter().copied().filter(|_| rng.below(3) == 0).collect();
        if ids.is_empty() {
            ids.push(IDS[rng.below(IDS.len() as u64) as usize]);
        }
        if rng.below(3) == 0 {
            rig.backfill(&ids).await;
        } else {
            position += 1;
            rig.live(position, &ids).await;
        }
        for id in &ids {
            last.insert(id, rig.published[*id]);
        }
        if rng.below(4) == 0 {
            tokio::time::sleep(Duration::from_millis(rng.below(5))).await;
        }
    }
    for _ in 0..60_000 {
        if rig.stream.is_idle() {
            break;
        }
        if rig.engine.as_ref().is_some_and(|run| run.is_finished()) {
            assert!(rig.ended().await.is_err(), "only a failure ends the run");
            restarted = true;
            let page_bytes = rig.page_bytes;
            rig = rig.start();
            rig.page_bytes = page_bytes;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert!(
        rig.stream.is_idle(),
        "seed {seed}, writes {writes}, merge {merge}, two indexes {two}, apart {apart}: the lane drains"
    );

    let probe = &rig.probe;
    assert!(
        !probe.overlapped.load(Ordering::SeqCst),
        "seed {seed}, writes {writes}, merge {merge}, two indexes {two}, apart {apart}: a document was written twice at once"
    );
    assert!(
        !probe.regressed.load(Ordering::SeqCst),
        "seed {seed}, writes {writes}, merge {merge}, two indexes {two}, apart {apart}: a document's version went down"
    );
    let written = probe.versions.lock().unwrap().clone();
    for (id, version) in &last {
        assert_eq!(
            written.get(*id),
            Some(version),
            "seed {seed}, writes {writes}, merge {merge}, two indexes {two}, apart {apart}: {id} ends at its last version"
        );
    }
    assert_eq!(super::covered(&rig.progress), Some(Position::new(position)));
    assert!(
        probe.most_at_once() <= backfill.unwrap_or(writes),
        "seed {seed}, writes {writes}, backfill writes {backfill:?}: no more writes at once than the setting"
    );
    assert!(
        probe.most_live_at_once() <= writes,
        "seed {seed}, writes {writes}, backfill writes {backfill:?}: live writes keep `writes`"
    );
    let lanes = if two { 2 } else { 1 };
    assert!(
        probe.most_refreshes_at_once() <= lanes,
        "seed {seed}, writes {writes}, merge {merge}, two indexes {two}, locked {locked}, apart {apart}: \
         {} empty caught-up writes were out at once over {lanes} lanes, of {} sent; a lane has one \
         out at a time",
        probe.most_refreshes_at_once(),
        probe.refreshes_total.load(Ordering::SeqCst),
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    for (index, last) in &rig.last_live {
        assert!(
            rig.observer.searchable_on(index).contains(last),
            "seed {seed}, writes {writes}, merge {merge}, two indexes {two}, locked {locked}, apart {apart}: \
             {index}'s last live position {last} ends searchable with no new traffic"
        );
    }
    (probe.most_at_once() > 1, restarted)
}

#[tokio::test(start_paused = true)]
async fn writes_run_at_once_up_to_the_setting() {
    let rig_probe = Probe::new().holding(&["a", "b", "c", "d"]);
    let mut rig = Rig::new(rig_probe, 3).warm().await;
    for (position, id) in ["a", "b", "c", "d"].into_iter().enumerate() {
        rig.live(position as u64 + 1, &[id]).await;
    }
    settle().await;
    assert_eq!(
        rig.probe.starts(),
        ["a", "b", "c"],
        "three at once, no more"
    );

    rig.probe.release("b");
    settle().await;
    assert_eq!(
        rig.probe.starts(),
        ["a", "b", "c", "d"],
        "a freed slot is taken"
    );
    assert_eq!(rig.probe.most_at_once(), 3);
}

/// An item holding a document an earlier, unfinished item holds waits for
/// it, while items holding other documents go ahead.
#[tokio::test(start_paused = true)]
async fn an_item_waits_for_an_earlier_one_sharing_a_document() {
    let mut rig = Rig::new(Probe::new().holding(&["a"]), 4).warm().await;
    rig.live(1, &["a", "b"]).await;
    rig.live(2, &["a"]).await;
    rig.live(3, &["c"]).await;
    settle().await;
    assert_eq!(rig.probe.starts(), ["a,b", "c"]);

    rig.probe.release("a");
    until("the second write of a", || rig.probe.starts().len() == 3).await;
    assert_eq!(rig.probe.starts(), ["a,b", "c", "a"]);
}

/// Item 3 and 2 finish while item 1 is still being written: the lane's
/// confirmation and the sink's applied fence stay before 1, then move to 3 once
/// it lands.
#[tokio::test(start_paused = true)]
async fn a_later_write_finishing_first_moves_neither_confirmation_nor_the_fence() {
    let mut rig = Rig::new(Probe::new().holding(&["a"]), 4).warm().await;
    rig.live(1, &["a"]).await;
    rig.live(2, &["b"]).await;
    rig.live(3, &["c"]).await;
    until("2 and 3 to be written", || {
        rig.probe
            .log()
            .iter()
            .filter(|l| l.starts_with("end"))
            .count()
            == 2
    })
    .await;
    settle().await;
    assert_eq!(
        super::covered(&rig.progress),
        Some(Position::new(0)),
        "1 is still being written"
    );
    assert!(rig.applied().is_empty(), "{:?}", rig.applied());

    rig.probe.release("a");
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert_eq!(super::covered(&rig.progress), Some(Position::new(3)));
    assert_eq!(rig.applied(), ["applied primary 3"]);
}

/// With writes = 1, live items go before backfill items queued ahead of them,
/// except every fourth grant both could take, which goes to the oldest
/// backfill item. Once one kind runs out the other takes every grant. Held
/// gate writes fill every slot while the items queue, so the engine sees them
/// all before it grants any.
#[tokio::test(start_paused = true)]
async fn live_goes_first_except_every_fourth_contested_grant() {
    for writes in [1, 2] {
        let gates: Vec<String> = (0..writes).map(|n| format!("gate{n}")).collect();
        let gates: Vec<&str> = gates.iter().map(String::as_str).collect();
        let mut rig = Rig::new(Probe::new().holding(&gates), writes).warm().await;
        for (n, gate) in gates.iter().enumerate() {
            rig.live(n as u64 + 1, &[gate]).await;
        }
        until("the gates to be written", || {
            rig.probe.starts().len() == writes
        })
        .await;
        for page in 0..8 {
            rig.backfill(&[&format!("b{page}")]).await;
        }
        for position in 0..8 {
            rig.live(position + 10, &[&format!("l{position}")]).await;
        }
        settle().await;
        for gate in &gates {
            rig.probe.release(gate);
        }
        until("the lane to drain", || rig.stream.is_idle()).await;
        let kinds: String = rig
            .probe
            .starts()
            .iter()
            .filter(|ids| !ids.starts_with("gate"))
            .map(|ids| if ids.starts_with('b') { 'B' } else { 'L' })
            .collect();
        assert_eq!(kinds, "LLLBLLLBLLBBBBBB", "writes = {writes}");
    }
}

/// `SnapshotComplete` starts only once everything before it is written, and
/// nothing after it starts before it is done, live items included.
#[tokio::test(start_paused = true)]
async fn a_snapshot_complete_is_a_barrier() {
    let mut rig = Rig::new(Probe::new().holding(&["b1"]), 4).start();
    rig.backfill(&["b1"]).await;
    rig.backfill(&["b2"]).await;
    rig.complete().await;
    rig.live(1, &["l1"]).await;
    settle().await;
    assert!(!rig.probe.log().contains(&"seeded users".to_owned()));
    assert!(!rig.probe.starts().contains(&"l1".to_owned()));

    rig.probe.release("b1");
    until("the lane to drain", || rig.stream.is_idle()).await;
    let log = rig.probe.log();
    let at = |line: &str| log.iter().position(|l| l == line).unwrap();
    assert!(at("seeded users") > at("end b1"));
    assert!(at("seeded users") > at("end b2"));
    assert!(at("start l1") > at("seeded users"));
}

/// A reindex arriving while writes are in flight is staged only once they
/// have returned.
#[tokio::test(start_paused = true)]
async fn a_reindex_waits_for_the_writes_in_flight() {
    let mut rig = Rig::new(Probe::new().holding(&["a"]), 4).start();
    rig.live(1, &["a"]).await;
    rig.live(2, &["b"]).await;
    settle().await;
    rig.control
        .send(SinkControl::Reindex {
            indexes: vec![users()],
        })
        .await
        .unwrap();
    settle().await;
    assert!(!rig.probe.log().contains(&"reindex users".to_owned()));

    rig.probe.release("a");
    until("the reindex", || {
        rig.probe.log().contains(&"reindex users".to_owned())
    })
    .await;
    let log = rig.probe.log();
    let at = |line: &str| log.iter().position(|l| l == line).unwrap();
    assert!(at("reindex users") > at("end a"));
}

/// Item 1's write fails while 2 and 3 are being written: they finish and are
/// acknowledged, the run ends with 1's error, and the restarted engine
/// rewrites 1 alone.
#[tokio::test(start_paused = true)]
async fn a_failed_write_lets_the_others_finish_and_comes_back_alone() {
    let mut rig = Rig::new(Probe::new().holding(&["a"]).failing_once(&["a"]), 4)
        .warm()
        .await;
    rig.live(1, &["a"]).await;
    rig.live(2, &["b"]).await;
    rig.live(3, &["c"]).await;
    until("2 and 3 to be written", || {
        rig.probe
            .log()
            .iter()
            .filter(|l| l.starts_with("end"))
            .count()
            == 2
    })
    .await;
    rig.probe.release("a");
    assert!(rig.ended().await.is_err(), "the failed write ends the run");
    assert_eq!(
        super::covered(&rig.progress),
        Some(Position::new(0)),
        "1 is not written"
    );

    let rig = rig.start();
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert_eq!(rig.probe.starts(), ["a", "b", "c", "a"]);
    assert_eq!(super::covered(&rig.progress), Some(Position::new(3)));
}

/// After a run that ended in a failed write, the restarted engine writes the
/// oldest redelivered item alone, as a barrier: a write that fails every time
/// (a `stop` rejection, a destination refusing it) then halts the sink, as
/// with one write at a time, instead of letting later items land beside it on
/// every restart. Once that item lands, writes run at once again.
#[tokio::test(start_paused = true)]
async fn after_a_failed_run_the_oldest_item_is_written_alone_until_it_lands() {
    let mut rig = Rig::new(Probe::new().holding(&["a"]).failing_once(&["a"]), 4)
        .warm()
        .await;
    rig.live(1, &["a"]).await;
    rig.live(2, &["b"]).await;
    until("b to be written", || {
        rig.probe.log().iter().any(|l| l == "end b")
    })
    .await;
    rig.probe.release("a");
    assert!(rig.ended().await.is_err(), "the failed write ends the run");

    rig.probe
        .held
        .lock()
        .unwrap()
        .extend(["a".to_owned(), "c".to_owned()]);
    let mut rig = rig.start();
    rig.live(3, &["c"]).await;
    rig.live(4, &["d"]).await;
    settle().await;
    assert_eq!(
        rig.probe.starts(),
        ["a", "b", "a"],
        "nothing starts beside the redelivered item until it lands"
    );

    rig.probe.release("a");
    until("d to be written", || {
        rig.probe.log().iter().any(|l| l == "end d")
    })
    .await;
    assert_eq!(rig.probe.starts(), ["a", "b", "a", "c", "d"]);
    assert!(
        !rig.probe.log().contains(&"end c".to_owned()),
        "once the barrier landed, d was written while c was still held"
    );
    rig.probe.release("c");
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert_eq!(super::covered(&rig.progress), Some(Position::new(4)));
}

/// A stop lets the live writes in flight land and skips the backfill still
/// waiting: its index isn't marked seeded.
#[tokio::test(start_paused = true)]
async fn a_stop_finishes_the_writes_in_flight_and_skips_waiting_backfill() {
    let mut rig = Rig::new(Probe::new().holding(&["a", "b"]), 2).warm().await;
    rig.live(1, &["a"]).await;
    rig.live(2, &["b"]).await;
    rig.backfill(&["p"]).await;
    rig.complete().await;
    settle().await;
    assert_eq!(rig.probe.starts(), ["a", "b"]);

    rig.stop.request();
    rig.probe.release("a");
    rig.probe.release("b");
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert_eq!(
        rig.probe.starts(),
        ["a", "b"],
        "the backfill page is skipped"
    );
    assert!(!rig.probe.log().contains(&"seeded users".to_owned()));
    assert_eq!(super::covered(&rig.progress), Some(Position::new(2)));
}

/// A stop requested while the run waits on its only write, with nothing
/// waiting and no room (the narrow wait, which doesn't watch the stop): the
/// write lands, and backfill arriving meanwhile is acknowledged unwritten,
/// its index left unseeded.
#[tokio::test(start_paused = true)]
async fn a_stop_during_the_only_write_still_skips_the_backfill_behind_it() {
    let mut rig = Rig::new(Probe::new().holding(&["a"]), 1).warm().await;
    rig.live(1, &["a"]).await;
    until("a to be written", || rig.probe.starts() == ["a"]).await;
    rig.stop.request();
    rig.backfill(&["p"]).await;
    rig.complete().await;
    settle().await;
    rig.probe.release("a");
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert_eq!(rig.probe.starts(), ["a"], "the backfill page is skipped");
    assert!(!rig.probe.log().contains(&"seeded users".to_owned()));
    assert_eq!(super::covered(&rig.progress), Some(Position::new(1)));
}

/// Three writes in flight; the last one granted is caught up and returns
/// first, so its refresh can't cover the two that return after it. Once the
/// engine is idle it sends an empty caught-up write, and every position is
/// searchable without waiting out the refresh interval.
#[tokio::test(start_paused = true)]
async fn an_idle_engine_makes_its_last_writes_searchable() {
    let probe = Probe::new().holding(&["a", "b"]).visible(|caught_up| {
        if caught_up {
            Visibility::Immediate
        } else {
            Visibility::Within(Duration::from_secs(10))
        }
    });
    let mut rig = Rig::new(probe, 4).warm().await;
    rig.live(1, &["a"]).await;
    rig.live(2, &["b"]).await;
    rig.live(3, &["c"]).await;
    until("3 to be written", || {
        rig.probe.log().contains(&"end c".to_owned())
    })
    .await;
    rig.probe.release("a");
    rig.probe.release("b");
    until("the lane to drain", || rig.stream.is_idle()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    settle().await;

    assert_eq!(
        rig.searchable().last().map(String::as_str),
        Some("searchable primary 3")
    );
    assert_eq!(
        rig.probe.caught_up.lock().unwrap().last(),
        Some(&true),
        "the idle write is caught up"
    );
}

/// A stream over a channel whose acknowledgement of any item holding
/// document `fail` errs, as a broker might.
#[derive(Debug)]
pub(super) struct FailingAcks {
    pub(super) inner: Arc<ChannelStream>,
    pub(super) fail: &'static str,
}

impl Stream for FailingAcks {
    fn lane(&self, key: &LaneKey) -> stream::Result<stream::Lane> {
        let lane = self.inner.lane(key)?;
        Ok(stream::Lane {
            producer: lane.producer,
            consumer: Box::new(FailingConsumer {
                inner: lane.consumer,
                fail: self.fail,
            }),
        })
    }

    fn lanes(&self, sink: &kernel::SinkName) -> Vec<LaneKey> {
        self.inner.lanes(sink)
    }

    fn requests(&self) -> stream::Result<stream::RequestLane> {
        self.inner.requests()
    }

    fn is_idle(&self) -> bool {
        self.inner.is_idle()
    }
}

#[derive(Debug)]
struct FailingConsumer {
    inner: Box<dyn stream::Consumer<LaneItem>>,
    fail: &'static str,
}

#[async_trait]
impl stream::Consumer<LaneItem> for FailingConsumer {
    async fn recv(&mut self) -> stream::Result<Option<stream::Delivery<LaneItem>>> {
        let Some(delivery) = self.inner.recv().await? else {
            return Ok(None);
        };
        let fails = matches!(
            delivery.item(),
            LaneItem::Batch(batch) if batch.envelopes.iter().any(|e| e.id == self.fail)
        );
        if !fails {
            return Ok(Some(delivery));
        }
        let (item, handle) = delivery.into_parts();
        Ok(Some(stream::Delivery::new(
            item,
            Box::new(FailingAck(handle)),
        )))
    }

    fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }
}

#[derive(Debug)]
struct FailingAck(Box<dyn stream::AckHandle>);

#[async_trait]
impl stream::AckHandle for FailingAck {
    async fn ack(self: Box<Self>) -> stream::Result<()> {
        Err(stream::QueueError::Consume(
            "simulated acknowledgement failure".to_owned(),
        ))
    }

    async fn nack(self: Box<Self>) -> stream::Result<()> {
        self.0.nack().await
    }
}

/// An acknowledgement that errs ends the run like a failed write: the writes
/// in flight beside it are awaited first, so none is abandoned mid-request
/// for any stream adapter.
#[tokio::test(start_paused = true)]
async fn a_failed_acknowledgement_still_waits_for_the_writes_in_flight() {
    let name = sink_name("primary");
    let channel = Arc::new(ChannelStream::over(1024, [users()], [name.clone()]));
    let stream = Arc::new(FailingAcks {
        inner: Arc::clone(&channel),
        fail: "b",
    });
    let probe = Arc::new(Probe::new().holding(&["a"]));
    let engine = SinkEngine::new(
        name.clone(),
        Arc::clone(&probe) as Arc<dyn Sink>,
        stream as Arc<dyn Stream>,
        vec![mapping()],
        Arc::new(crate::Progress::of([users()], [name.clone()])),
    )
    .with_writes(4);
    let lane = channel
        .lane(&LaneKey::new(users(), name.clone()))
        .unwrap()
        .producer;
    let run = tokio::spawn(async move {
        let (_control, mut rx) = tokio::sync::mpsc::channel(1);
        engine.run(&mut rx).await
    });
    for (position, id) in [(0, "warm"), (1, "a"), (2, "b")] {
        let envelopes: Arc<[Envelope]> = vec![Envelope::upsert(
            users(),
            id,
            GenericValue::Map(BTreeMap::new()),
            Some(Position::new(position)),
            chrono::Utc::now(),
        )]
        .into();
        lane.publish(LaneItem::Batch(Batch {
            key: Some(stream::ItemKey::new(position)),
            position: Some(Position::new(position)),
            envelopes,
            hold: Default::default(),
            walked: None,
            ticket: None,
            ..Default::default()
        }))
        .await
        .unwrap();
    }
    until("b to be written", || {
        probe.log().contains(&"end b".to_owned())
    })
    .await;
    settle().await;
    assert!(
        !run.is_finished(),
        "the run ended with a's write still in flight"
    );

    probe.release("a");
    assert!(
        run.await.unwrap().is_err(),
        "the failed acknowledgement ends the run"
    );
    assert!(probe.log().contains(&"end a".to_owned()));
}

/// Lands `z` first: a fresh engine writes its first item alone (a previous
/// process may have stopped on it), so a test of several writes at once
/// starts after one has landed.
async fn warm_up(rig: &mut Rig) {
    rig.live(1, &["z"]).await;
    until("the warm-up write", || {
        rig.probe.log().contains(&"end z".to_owned())
    })
    .await;
}

/// Under `stop`, a rejection the sink reports at its write's first poll
/// parks the lane at once: nothing of the lane granted after it starts, the
/// write still in flight beside it (`a`) lands, and the confirmation stops
/// before the rejected item. The run goes on, and the lane writes `b` again
/// alone once its backoff is due. The probe answers `b` on its first poll:
/// that is the precondition of "nothing after it starts".
#[tokio::test(start_paused = true)]
async fn a_stop_rejection_seen_at_its_first_poll_starts_nothing_after_it() {
    let mut rig = Rig::new(Probe::new().holding(&["a"]).rejecting(&["b"]), 4).start();
    warm_up(&mut rig).await;
    rig.live(2, &["a"]).await;
    rig.live(3, &["b"]).await;
    rig.live(4, &["c"]).await;
    until("b to be written", || {
        rig.probe.log().contains(&"end b".to_owned())
    })
    .await;
    settle().await;
    assert!(
        !rig.probe.starts().contains(&"c".to_owned()),
        "nothing of the lane starts once the rejection parked it"
    );
    rig.probe.release("a");
    settle().await;
    assert_eq!(
        super::covered(&rig.progress),
        Some(Position::new(2)),
        "a landed; b is unacknowledged, so the lane confirms nothing past 2"
    );
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let starts = rig.probe.starts();
    assert_eq!(
        starts.iter().filter(|id| *id == "b").count(),
        2,
        "the parked lane writes b again, alone: {starts:?}"
    );
    assert!(!starts.contains(&"c".to_owned()), "{starts:?}");
    assert!(rig.engine.as_ref().is_some_and(|run| !run.is_finished()));
    assert_eq!(super::covered(&rig.progress), Some(Position::new(2)));
}

/// Under `stop`, while the rejected write is still in flight the run doesn't
/// know yet: disjoint items behind it start and land. What is promised is
/// that the lane's confirmation stays before the rejected item, and the lane,
/// parked once it returns, writes it again alone (its probe).
#[tokio::test(start_paused = true)]
async fn a_stop_rejection_still_in_flight_lets_disjoint_writes_land_but_holds_confirmation() {
    let mut rig = Rig::new(Probe::new().holding(&["b"]).rejecting(&["b"]), 4).start();
    warm_up(&mut rig).await;
    rig.live(2, &["b"]).await;
    rig.live(3, &["c"]).await;
    until("c to be written while b is in flight", || {
        rig.probe.log().contains(&"end c".to_owned())
    })
    .await;
    assert_eq!(
        super::covered(&rig.progress),
        Some(Position::new(1)),
        "c landed, but b before it is still unacknowledged"
    );
    rig.probe.release("b");
    settle().await;
    assert_eq!(super::covered(&rig.progress), Some(Position::new(1)));
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    assert_eq!(
        rig.probe.starts(),
        ["z", "b", "c", "b"],
        "the parked lane writes b alone, and nothing behind it"
    );
    assert!(rig.engine.as_ref().is_some_and(|run| !run.is_finished()));
}

/// A fresh engine writes its first item alone: a sink that stopped the
/// previous process on a `stop` rejection writes nothing past it on the next
/// start either, even while the rejected write is still in flight (it awaits
/// here, so the rejection isn't known when the next grant could start). Once
/// it returns the lane parks, and only its probes write it again.
#[tokio::test(start_paused = true)]
async fn a_fresh_engine_writes_nothing_past_a_persistent_stop_rejection() {
    let mut rig = Rig::new(Probe::new().holding(&["a"]).rejecting(&["a"]), 4);
    rig.live(1, &["a"]).await;
    rig.live(2, &["b"]).await;
    rig.live(3, &["c"]).await;
    let rig = rig.start();
    settle().await;
    assert_eq!(rig.probe.starts(), ["a"], "nothing starts beside a");
    rig.probe.release("a");
    tokio::time::sleep(Duration::from_millis(3_500)).await;
    assert_eq!(
        rig.probe.starts(),
        ["a", "a", "a"],
        "nothing past the rejected item: it is probed at 1 and 3 s"
    );
    assert_eq!(
        rig.progress.landed(),
        source::cdc::Landed::Before(Position::new(1))
    );
    assert!(rig.engine.as_ref().is_some_and(|run| !run.is_finished()));
}

/// The oldest item fails first and a later one lands after it: the later one
/// landing is no progress, since the failed item comes back first.
#[tokio::test(start_paused = true)]
async fn a_write_landing_after_an_older_one_failed_is_no_progress() {
    let mut rig = Rig::new(Probe::new().holding(&["a", "b"]).failing_once(&["a"]), 4).start();
    warm_up(&mut rig).await;
    let before = rig.sink_engine.advanced();
    rig.live(2, &["a"]).await;
    rig.live(3, &["b"]).await;
    until("a and b in flight", || {
        let starts = rig.probe.starts();
        starts.contains(&"a".to_owned()) && starts.contains(&"b".to_owned())
    })
    .await;
    rig.probe.release("a");
    until("a to fail", || {
        rig.probe.log().contains(&"failed a".to_owned())
    })
    .await;
    rig.probe.release("b");
    assert!(rig.ended().await.is_err());
    assert_eq!(
        rig.sink_engine.advanced(),
        before,
        "b landing behind a failure is no progress"
    );
}

/// A write that fails at its first poll, with a later item sharing its
/// document waiting: the later item never starts before the failed one is
/// written again, so the document's version never goes down.
#[tokio::test(start_paused = true)]
async fn a_write_failing_at_its_first_poll_holds_back_a_later_item_sharing_its_document() {
    let mut rig = Rig::new(Probe::new().failing_once(&["x"]), 4).start();
    warm_up(&mut rig).await;
    rig.live(2, &["x"]).await;
    rig.live(3, &["x"]).await;
    assert!(rig.ended().await.is_err());
    assert_eq!(
        rig.probe.starts(),
        ["z", "x"],
        "the later x waits for the failed one"
    );

    let rig = rig.start();
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert_eq!(rig.probe.starts(), ["z", "x", "x", "x"]);
    assert!(!rig.probe.regressed.load(Ordering::SeqCst));
    assert_eq!(super::covered(&rig.progress), Some(Position::new(3)));
}

/// A stop with backfill still on the lane and every write slot busy: the
/// writes in flight land, the backfill is acknowledged unwritten as it is
/// taken, and its index isn't marked seeded.
#[tokio::test(start_paused = true)]
async fn a_stop_with_backfill_on_the_lane_and_every_slot_busy_writes_none_of_it() {
    let mut rig = Rig::new(Probe::new().holding(&["a", "b"]), 2).start();
    warm_up(&mut rig).await;
    rig.live(2, &["a"]).await;
    rig.live(3, &["b"]).await;
    rig.backfill(&["p"]).await;
    rig.backfill(&["q"]).await;
    rig.complete().await;
    settle().await;
    assert_eq!(rig.probe.starts(), ["z", "a", "b"]);

    rig.stop.request();
    rig.probe.release("a");
    rig.probe.release("b");
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert_eq!(
        rig.probe.starts(),
        ["z", "a", "b"],
        "no backfill page is written"
    );
    assert!(!rig.probe.log().contains(&"seeded users".to_owned()));
    assert_eq!(super::covered(&rig.progress), Some(Position::new(3)));
}

/// Under `skip`, a rejected document is quarantined and its write
/// acknowledged while other writes run beside it: the run goes on and the
/// lane drains.
#[tokio::test(start_paused = true)]
async fn a_skip_rejection_beside_writes_in_flight_is_quarantined_and_the_run_goes_on() {
    let mut rig = Rig::with_policies(
        Probe::new().holding(&["a"]).rejecting(&["b"]),
        4,
        FailurePolicies::new(FailurePolicy::Skip),
    )
    .warm()
    .await;
    rig.live(1, &["a"]).await;
    rig.live(2, &["b"]).await;
    rig.live(3, &["c"]).await;
    until("b and c to be written", || {
        let log = rig.probe.log();
        log.contains(&"end b".to_owned()) && log.contains(&"end c".to_owned())
    })
    .await;
    assert_eq!(
        super::covered(&rig.progress),
        Some(Position::new(0)),
        "a is still being written, so nothing is confirmed yet"
    );
    rig.probe.release("a");
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert_eq!(super::covered(&rig.progress), Some(Position::new(3)));
    assert!(
        rig.engine.as_ref().is_some_and(|run| !run.is_finished()),
        "a skipped rejection does not end the run"
    );
}

/// A reindex taken off the control channel while a write is in flight
/// survives that write failing: the restarted engine stages it and requests
/// its backfill exactly once. (A reindex still pending when a stop ends the
/// deployment is dropped with it: the daemon refuses reindexes once stopping.)
#[tokio::test(start_paused = true)]
async fn a_reindex_taken_before_a_failed_write_is_staged_after_the_restart() {
    let mut rig = Rig::new(Probe::new().holding(&["a"]).failing_once(&["a"]), 4).start();
    rig.live(1, &["a"]).await;
    settle().await;
    rig.control
        .send(SinkControl::Reindex {
            indexes: vec![users()],
        })
        .await
        .unwrap();
    settle().await;
    rig.probe.release("a");
    assert!(rig.ended().await.is_err(), "the failed write ends the run");

    let rig = rig.start();
    until("the reindex", || {
        rig.probe.log().contains(&"reindex users".to_owned())
    })
    .await;
    until("the lane to drain", || rig.stream.is_idle()).await;
    settle().await;
    let reindexes = rig
        .probe
        .log()
        .iter()
        .filter(|line| *line == "reindex users")
        .count();
    assert_eq!(reindexes, 1, "staged once");
    let mut requests = rig.stream.requests().unwrap().consumer;
    // Held, not dropped: a dropped delivery is redelivered.
    let mut asked = Vec::new();
    while let Some(Ok(Some(request))) = requests.recv().now_or_never() {
        asked.push(request);
    }
    assert_eq!(asked.len(), 1, "its backfill is requested once");
}

/// The supervisor resets its restart backoff after a run that made progress.
/// Progress is the sink's oldest unfinished item landing, not any
/// acknowledgement: a later item landing beside an older one that then fails
/// leaves the sink where it was, so that run made none.
#[tokio::test(start_paused = true)]
async fn only_the_oldest_unfinished_item_landing_counts_as_progress() {
    let mut rig = Rig::new(Probe::new().holding(&["a"]).failing_once(&["a"]), 4)
        .warm()
        .await;
    let warmed = rig.sink_engine.advanced();
    rig.live(1, &["a"]).await;
    rig.live(2, &["b"]).await;
    until("b to be written", || {
        rig.probe.log().contains(&"end b".to_owned())
    })
    .await;
    rig.probe.release("a");
    assert!(rig.ended().await.is_err());
    assert_eq!(
        rig.sink_engine.advanced(),
        warmed,
        "b landed behind a, which failed: no progress"
    );

    let rig = rig.start();
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert!(rig.sink_engine.advanced() > warmed, "a landing is progress");
}

/// An ordered sink (an emitting one, such as stdout) gets its items in exact
/// lane order, one at a time, whatever `writes` says: no later disjoint item
/// starts beside a held one, and no live item overtakes an earlier backfill
/// page.
#[tokio::test(start_paused = true)]
async fn an_ordered_sink_gets_its_items_in_lane_order_one_at_a_time() {
    let mut rig = Rig::new(Probe::new().ordered().holding(&["a"]), 4).start();
    rig.live(1, &["a"]).await;
    rig.backfill(&["p"]).await;
    rig.live(2, &["c"]).await;
    rig.live(3, &["d"]).await;
    settle().await;
    assert_eq!(
        rig.probe.starts(),
        ["a"],
        "nothing starts beside the held item"
    );

    rig.probe.release("a");
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert_eq!(rig.probe.starts(), ["a", "p", "c", "d"], "exact lane order");
    assert_eq!(rig.probe.most_at_once(), 1);
}

fn orders() -> IndexName {
    IndexName::try_new("orders").unwrap()
}

fn items() -> IndexName {
    IndexName::try_new("items").unwrap()
}

/// With backfill writes set above `writes`, backfill items are written up
/// to that many at once, and live writes still never pass `writes`: a freed
/// slot goes to a live item while fewer than `writes` live writes are out,
/// then to backfill.
#[tokio::test(start_paused = true)]
async fn backfill_writes_run_at_once_up_to_their_setting_and_live_keeps_writes() {
    let held = ["b0", "b1", "b2", "b3", "b4", "b5", "l1", "l2", "l3"];
    let mut rig = Rig::backfilling(Probe::new().holding(&held), 2, Some(4), false)
        .warm()
        .await;
    for page in 0..6 {
        rig.backfill(&[&format!("b{page}")]).await;
    }
    settle().await;
    assert_eq!(
        rig.probe.starts(),
        ["b0", "b1", "b2", "b3"],
        "four backfill writes at once, no more"
    );

    for position in 1..=3 {
        rig.live(position, &[&format!("l{position}")]).await;
    }
    settle().await;
    assert_eq!(rig.probe.starts().len(), 4, "every slot is taken");

    rig.probe.release("b0");
    settle().await;
    rig.probe.release("b1");
    settle().await;
    assert_eq!(
        rig.probe.starts()[4..],
        ["l1", "l2"],
        "a freed slot goes to a live item first"
    );

    rig.probe.release("b2");
    settle().await;
    assert_eq!(
        rig.probe.starts()[6..],
        ["b4"],
        "with `writes` live writes out, the next slot is backfill's"
    );

    for id in held {
        rig.probe.release(id);
    }
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert_eq!(rig.probe.most_at_once(), 4);
    assert_eq!(rig.probe.most_live_at_once(), 2);
    assert_eq!(super::covered(&rig.progress), Some(Position::new(3)));
}

/// Live items alone never use the slots past `writes`, whatever is set for
/// backfill.
#[tokio::test(start_paused = true)]
async fn live_writes_alone_never_pass_writes_whatever_backfill_may_run() {
    let held = ["a", "b", "c", "d"];
    let mut rig = Rig::backfilling(Probe::new().holding(&held), 2, Some(8), false)
        .warm()
        .await;
    for (position, id) in held.into_iter().enumerate() {
        rig.live(position as u64 + 1, &[id]).await;
    }
    settle().await;
    assert_eq!(rig.probe.starts(), ["a", "b"], "two live writes, no more");
    for id in held {
        rig.probe.release(id);
    }
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert_eq!(rig.probe.most_at_once(), 2);
}

/// With nothing set and a sink with no opinion, backfill items are written
/// `writes` at once, as live ones are.
#[tokio::test(start_paused = true)]
async fn without_a_setting_or_a_suggestion_backfill_runs_writes_at_once() {
    let held = ["b0", "b1", "b2", "b3"];
    let rig = Rig::backfilling(Probe::new().holding(&held), 2, None, false);
    rig.sink_engine
        .stage(source::cdc::Continuity::Resumed)
        .await
        .unwrap();
    assert_eq!(rig.probe.asked.load(Ordering::SeqCst), 1);
    let writes = rig.sink_engine.backfill_writes();
    assert_eq!(
        (writes.limit, writes.source),
        (2, crate::BackfillWritesSource::Writes)
    );
    let mut rig = rig.warm().await;
    for id in held {
        rig.backfill(&[id]).await;
    }
    settle().await;
    assert_eq!(rig.probe.starts(), ["b0", "b1"]);
    for id in held {
        rig.probe.release(id);
    }
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert_eq!(rig.probe.most_at_once(), 2);
}

/// The sink is asked at each staging and its suggestion followed within
/// [`writes`, 16]; a staging that gets no answer keeps the last one.
#[tokio::test(start_paused = true)]
async fn a_staging_follows_the_sinks_suggestion_within_its_bounds() {
    use crate::BackfillWritesSource::{Suggested, Writes};
    let in_force = |rig: &Rig| {
        let writes = rig.sink_engine.backfill_writes();
        (writes.limit, writes.source)
    };
    let rig = Rig::backfilling(Probe::new().suggesting(8), 4, None, false);
    assert_eq!(
        in_force(&rig),
        (4, Writes),
        "nothing is asked before a staging"
    );
    for (suggests, expected, why) in [
        (Some(8), 8, "the suggestion"),
        (Some(2), 4, "never below the live writes"),
        (Some(64), 16, "never past the ceiling"),
        (None, 16, "no answer keeps the last one"),
    ] {
        *rig.probe.suggests.lock().unwrap() = suggests;
        rig.sink_engine
            .stage(source::cdc::Continuity::Resumed)
            .await
            .unwrap();
        assert_eq!(in_force(&rig), (expected, Suggested), "{why}");
    }
    assert_eq!(rig.probe.asked.load(Ordering::SeqCst), 4);
    assert_eq!(
        rig.observer.backfill_writes(),
        [
            (8, Suggested),
            (4, Suggested),
            (16, Suggested),
            (16, Suggested)
        ],
        "each staging reports what is in force"
    );
}

/// A suggestion read at a staging is what the run writes backfill by.
#[tokio::test(start_paused = true)]
async fn a_run_writes_backfill_by_the_suggestion_its_staging_read() {
    let held = ["b0", "b1", "b2", "b3", "b4", "b5", "b6"];
    let rig = Rig::backfilling(Probe::new().holding(&held).suggesting(3), 1, None, false);
    rig.sink_engine
        .stage(source::cdc::Continuity::Resumed)
        .await
        .unwrap();
    let mut rig = rig.warm().await;
    for id in held {
        rig.backfill(&[id]).await;
    }
    settle().await;
    assert_eq!(rig.probe.starts(), ["b0", "b1", "b2"]);
    for id in held {
        rig.probe.release(id);
    }
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert_eq!(rig.probe.most_at_once(), 3);
}

/// A number set for the deployment wins over the sink's suggestion: the
/// sink is asked only for how large a backfill write may be.
#[tokio::test(start_paused = true)]
async fn a_set_number_of_backfill_writes_wins_over_the_sinks_suggestion() {
    let held = ["b0", "b1", "b2", "b3", "b4", "b5", "b6"];
    let rig = Rig::backfilling(Probe::new().holding(&held).suggesting(8), 2, Some(5), false);
    rig.sink_engine
        .stage(source::cdc::Continuity::Resumed)
        .await
        .unwrap();
    assert_eq!(rig.probe.asked.load(Ordering::SeqCst), 1);
    assert_eq!(
        rig.observer.backfill_writes(),
        [(5, crate::BackfillWritesSource::Set)]
    );
    let mut rig = rig.warm().await;
    for id in held {
        rig.backfill(&[id]).await;
    }
    settle().await;
    assert_eq!(rig.probe.starts().len(), 5);
    for id in held {
        rig.probe.release(id);
    }
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert_eq!(rig.probe.most_at_once(), 5);
}

/// An ordered sink writes one item at a time whatever is set, and is not
/// asked.
#[tokio::test(start_paused = true)]
async fn an_ordered_sink_takes_no_backfill_writes() {
    let rig = Rig::backfilling(Probe::new().ordered().suggesting(8), 4, None, false);
    rig.sink_engine
        .stage(source::cdc::Continuity::Resumed)
        .await
        .unwrap();
    assert_eq!(rig.probe.asked.load(Ordering::SeqCst), 0);
    assert_eq!(
        rig.observer.backfill_writes(),
        [(1, crate::BackfillWritesSource::Ordered)]
    );

    let probe = Probe::new().ordered().holding(&["b0"]);
    let rig = Rig::backfilling(probe, 4, Some(8), false);
    rig.sink_engine
        .stage(source::cdc::Continuity::Resumed)
        .await
        .unwrap();
    assert_eq!(
        rig.observer.backfill_writes(),
        [(1, crate::BackfillWritesSource::Ordered)],
        "a set number is not what an ordered sink runs, so it is not what is reported"
    );
    let mut rig = rig.start();
    rig.backfill(&["b0"]).await;
    rig.backfill(&["b1"]).await;
    settle().await;
    assert_eq!(rig.probe.starts(), ["b0"]);
    rig.probe.release("b0");
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert_eq!(rig.probe.most_at_once(), 1);
}

/// More backfill writes change no barrier: a fresh engine still writes its
/// oldest item alone until it lands, a `SnapshotComplete` still waits for
/// everything before it on its lane, and nothing behind it starts until its
/// seed returned.
#[tokio::test(start_paused = true)]
async fn more_backfill_writes_keep_the_fresh_engines_barrier_and_the_seeds() {
    let probe = Probe::new().holding(&["b0", "b3"]);
    let mut rig = Rig::backfilling(probe, 2, Some(8), false).start();
    for page in 0..4 {
        rig.backfill(&[&format!("b{page}")]).await;
    }
    rig.complete().await;
    rig.backfill(&["b9"]).await;
    rig.live(1, &["l1"]).await;
    settle().await;
    assert_eq!(
        rig.probe.starts(),
        ["b0"],
        "a fresh engine writes its oldest item alone"
    );

    rig.probe.release("b0");
    until("b3 to start", || rig.probe.starts().len() == 4).await;
    settle().await;
    assert_eq!(rig.probe.starts(), ["b0", "b1", "b2", "b3"]);
    assert!(
        !rig.probe.log().contains(&"seeded users".to_owned()),
        "the completion waits for b3"
    );

    rig.probe.release("b3");
    until("the lane to drain", || rig.stream.is_idle()).await;
    let log = rig.probe.log();
    let at = |line: &str| log.iter().position(|l| l == line).unwrap();
    assert!(at("seeded users") > at("end b3"));
    assert!(at("start b9") > at("seeded users"));
    assert!(at("start l1") > at("seeded users"));
}

/// After a run that a backfill write failed, the redelivered item is written
/// alone whatever backfill may run at once, then the others at once again.
#[tokio::test(start_paused = true)]
async fn more_backfill_writes_still_write_a_failed_runs_item_alone() {
    let probe = Probe::new().holding(&["b0"]).failing_once(&["b0"]);
    let mut rig = Rig::backfilling(probe, 2, Some(8), false).warm().await;
    rig.backfill(&["b0"]).await;
    until("b0 to start", || rig.probe.starts().len() == 1).await;
    rig.probe.release("b0");
    assert!(rig.ended().await.is_err(), "the failed write ends the run");

    rig.probe
        .held
        .lock()
        .unwrap()
        .extend(["b0", "b1", "b2", "b3"].map(str::to_owned));
    let mut rig = rig.start();
    for page in 1..4 {
        rig.backfill(&[&format!("b{page}")]).await;
    }
    settle().await;
    assert_eq!(
        rig.probe.starts(),
        ["b0", "b0"],
        "nothing starts beside the redelivered item"
    );
    rig.probe.release("b0");
    until("the rest to start", || rig.probe.starts().len() == 5).await;
    assert_eq!(rig.probe.most_at_once(), 3);
    for id in ["b1", "b2", "b3"] {
        rig.probe.release(id);
    }
    until("the lane to drain", || rig.stream.is_idle()).await;
}

/// With two lanes, one lane's backfill takes every slot but one, so a
/// sibling index always has a slot to start in.
#[tokio::test(start_paused = true)]
async fn one_lane_backfilling_leaves_a_slot_for_its_sibling() {
    let held = ["b0", "b1", "b2", "b3", "b4", "d"];
    let mut rig = Rig::backfilling(Probe::new().holding(&held), 2, Some(4), true).start();
    // A fresh engine writes each lane's first item alone: open both lanes.
    rig.live(1, &["warm", "orders-warm"]).await;
    until("the warm-up writes", || {
        rig.probe
            .log()
            .iter()
            .filter(|l| l.starts_with("end"))
            .count()
            == 2
    })
    .await;
    rig.probe.log.lock().unwrap().clear();

    for page in 0..5 {
        rig.backfill(&[&format!("b{page}")]).await;
    }
    settle().await;
    assert_eq!(
        rig.probe.starts(),
        ["b0", "b1", "b2"],
        "one lane holds every slot but one"
    );
    rig.live(2, &["d"]).await;
    settle().await;
    assert_eq!(rig.probe.starts()[3..], ["d"], "the sibling takes the last");
    for id in held {
        rig.probe.release(id);
    }
    until("the lanes to drain", || rig.stream.is_idle()).await;
}

/// With slots past `writes`, one lane takes only its share of the live
/// writes (all but one of `writes`), so a sibling's live item has a live
/// write to start in: the lane's own cap is over every slot by then, and
/// would let it take them all.
#[tokio::test(start_paused = true)]
async fn a_lane_takes_only_its_share_of_the_live_writes_beside_backfill_slots() {
    let held = ["a", "b", "c", "d"];
    let mut rig = Rig::backfilling(Probe::new().holding(&held), 3, Some(6), true)
        .warm_two()
        .await;
    for (position, id) in [(2, "a"), (3, "b"), (4, "c")] {
        rig.live(position, &[id]).await;
    }
    settle().await;
    assert_eq!(
        rig.probe.starts(),
        ["a", "b"],
        "two of the three live writes are one lane's share"
    );
    rig.live(5, &["d"]).await;
    settle().await;
    assert_eq!(
        rig.probe.starts()[2..],
        ["d"],
        "the sibling's live item starts at once"
    );
    for id in held {
        rig.probe.release(id);
    }
    until("the lanes to drain", || rig.stream.is_idle()).await;
    assert_eq!(rig.probe.most_live_at_once(), 3);
}

/// With `writes` live writes out and slots free past them, a backfill page
/// starts at once and a further live item does not, on a lane that still
/// has its share of the live writes to give; it takes the next live write
/// to return.
#[tokio::test(start_paused = true)]
async fn a_live_item_waits_for_a_live_write_while_backfill_slots_are_free() {
    let held = ["a", "b", "d", "e", "orders-page"];
    let mut rig = Rig::backfilling(Probe::new().holding(&held), 3, Some(6), true)
        .warm_two()
        .await;
    for (position, id) in [(2, "a"), (3, "b"), (4, "d")] {
        rig.live(position, &[id]).await;
        settle().await;
    }
    assert_eq!(rig.probe.starts(), ["a", "b", "d"]);

    rig.backfill(&["orders-page"]).await;
    settle().await;
    assert_eq!(
        rig.probe.starts()[3..],
        ["orders-page"],
        "a slot past `writes` is a backfill page's"
    );
    rig.live(5, &["e"]).await;
    settle().await;
    assert_eq!(
        rig.probe.starts().len(),
        4,
        "three live writes are out: `e` waits, though its lane has one out of two and two \
         slots are free"
    );
    rig.probe.release("a");
    settle().await;
    assert_eq!(rig.probe.starts()[4..], ["e"]);
    for id in held {
        rig.probe.release(id);
    }
    until("the lanes to drain", || rig.stream.is_idle()).await;
    assert_eq!(rig.probe.most_live_at_once(), 3);
}

/// A sink that takes no backfill is not asked how many backfill writes suit
/// its destination, and neither is any sink by a staging under a requested
/// stop, which reports nothing either.
#[tokio::test(start_paused = true)]
async fn a_sink_that_takes_no_backfill_and_a_staging_under_a_stop_ask_nothing() {
    let shape = |takes_backfill| Shape {
        write_documents: 1,
        two: false,
        three: false,
        apart: false,
        backfill: None,
        takes_backfill,
        writes_set: false,
        bulk: None,
    };
    let live_only = Rig::assembled(
        Probe::new().suggesting(8),
        2,
        FailurePolicies::default(),
        shape(false),
    );
    live_only
        .sink_engine
        .stage(source::cdc::Continuity::Resumed)
        .await
        .unwrap();
    assert_eq!(live_only.probe.asked.load(Ordering::SeqCst), 0);
    assert_eq!(
        live_only.observer.backfill_writes(),
        [(2, crate::BackfillWritesSource::Writes)]
    );

    let stopping = Rig::assembled(
        Probe::new().suggesting(8),
        2,
        FailurePolicies::default(),
        shape(true),
    );
    stopping.stop.request();
    stopping
        .sink_engine
        .stage(source::cdc::Continuity::Resumed)
        .await
        .unwrap();
    assert_eq!(stopping.probe.asked.load(Ordering::SeqCst), 0);
    assert_eq!(stopping.observer.backfill_writes(), []);
}

/// Under live traffic alone, a one-lane sink with slots past `writes` takes
/// one item more than it writes, to learn its kind, and no further one
/// while that live item waits; with the two numbers equal it takes none.
#[tokio::test(start_paused = true)]
async fn live_traffic_alone_holds_one_item_more_where_backfill_has_its_own_slots() {
    let held = ["l1", "l2", "l3", "l4"];
    for (backfill, beyond) in [(Some(4), true), (None, false)] {
        let mut rig = Rig::backfilling(Probe::new().holding(&held), 2, backfill, false)
            .warm()
            .await;
        // One at a time: a lane with a slot free is read ahead of its grants.
        for position in 1..=3 {
            rig.live(position, &[&format!("l{position}")]).await;
            settle().await;
        }
        assert_eq!(rig.probe.starts(), ["l1", "l2"]);
        assert_eq!(
            rig.queued(&users()),
            !beyond,
            "backfill writes {backfill:?}: the third item is taken only for a backfill slot"
        );
        rig.live(4, &["l4"]).await;
        settle().await;
        assert!(
            rig.queued(&users()),
            "backfill writes {backfill:?}: with a live item waiting, the lane is read no further"
        );
        for id in held {
            rig.probe.release(id);
        }
        until("the lane to drain", || rig.stream.is_idle()).await;
    }
}

/// A live item of a lane whose backfill is being written starts at once
/// when the lane's next page is behind it: the lane is read on for the free
/// backfill slot, and a waiting page ends the live item's merge wait. The
/// clock never moves here, so a live item held for the writes out would not
/// start.
#[tokio::test(start_paused = true)]
async fn a_live_item_behind_which_a_backfill_page_waits_sits_out_no_merge_wait() {
    let held = ["b0", "b1", "b2", "l1"];
    let mut rig = Rig::assembled(
        Probe::new().holding(&held),
        2,
        FailurePolicies::default(),
        Shape {
            write_documents: crate::BatchPolicy::default().max_changes,
            two: true,
            three: false,
            apart: false,
            backfill: Some(4),
            takes_backfill: true,
            writes_set: false,
            bulk: None,
        },
    )
    .warm_two()
    .await;
    for page in ["b0", "b1"] {
        rig.backfill(&[page]).await;
        settle().await;
    }
    assert_eq!(rig.probe.starts(), ["b0", "b1"]);

    rig.live(2, &["l1"]).await;
    rig.backfill(&["b2"]).await;
    settle().await;
    assert_eq!(
        rig.probe.starts()[2..],
        ["l1"],
        "the live item starts with no wait; its lane then holds all slots but one"
    );
    for id in held {
        rig.probe.release(id);
    }
    until("the lanes to drain", || rig.stream.is_idle()).await;
}

/// A deployment that set `writes` and no backfill number writes backfill
/// `writes` at once, whatever its sink would suggest: the sink is asked (for
/// how large a backfill write may be) and its writes are not taken. With
/// both set, the backfill number is the one set.
#[tokio::test(start_paused = true)]
async fn set_writes_are_the_backfill_writes_and_the_sinks_writes_are_not_taken() {
    use crate::BackfillWritesSource::{Set, WritesSet};
    let shape = |backfill| Shape {
        write_documents: 1,
        two: false,
        three: false,
        apart: false,
        backfill,
        takes_backfill: true,
        writes_set: true,
        bulk: None,
    };
    let held = ["b0", "b1", "b2", "b3"];
    let rig = Rig::assembled(
        Probe::new().holding(&held).suggesting(16),
        2,
        FailurePolicies::default(),
        shape(None),
    );
    rig.sink_engine
        .stage(source::cdc::Continuity::Resumed)
        .await
        .unwrap();
    assert_eq!(rig.probe.asked.load(Ordering::SeqCst), 1);
    assert_eq!(rig.observer.backfill_writes(), [(2, WritesSet)]);
    let mut rig = rig.warm().await;
    for id in held {
        rig.backfill(&[id]).await;
    }
    settle().await;
    assert_eq!(
        rig.probe.starts(),
        ["b0", "b1"],
        "`writes` at once, no more"
    );
    for id in held {
        rig.probe.release(id);
    }
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert_eq!(rig.probe.most_at_once(), 2);

    let both = Rig::assembled(
        Probe::new().suggesting(16),
        2,
        FailurePolicies::default(),
        shape(Some(5)),
    );
    both.sink_engine
        .stage(source::cdc::Continuity::Resumed)
        .await
        .unwrap();
    assert_eq!(both.probe.asked.load(Ordering::SeqCst), 1);
    assert_eq!(both.observer.backfill_writes(), [(5, Set)]);
}

/// A stop requested while the sink is asked ends the wait: the staging goes
/// on, taking no answer, and reports nothing.
#[tokio::test(start_paused = true)]
async fn a_stop_cuts_the_question_a_sink_has_not_answered() {
    let rig = Rig::backfilling(Probe::new().suggesting(8), 2, None, false);
    rig.probe.silent.store(true, Ordering::SeqCst);
    let engine = Arc::clone(&rig.sink_engine);
    let staging = tokio::spawn(async move { engine.stage(source::cdc::Continuity::Resumed).await });
    settle().await;
    assert_eq!(rig.probe.asked.load(Ordering::SeqCst), 1);
    assert!(!staging.is_finished(), "the staging waits for the sink");
    rig.stop.request();
    settle().await;
    assert!(staging.is_finished(), "the stop ended the wait");
    staging.await.unwrap().unwrap();
    assert_eq!(rig.observer.backfill_writes(), []);
}

const MIB: usize = 1 << 20;

fn sized(backfill: Option<usize>, writes_set: bool, bulk: Option<usize>) -> Shape {
    Shape {
        write_documents: 1,
        two: false,
        three: false,
        apart: false,
        backfill,
        takes_backfill: true,
        writes_set,
        bulk,
    }
}

async fn staged(probe: Probe, writes: usize, shape: Shape) -> Rig {
    let rig = Rig::assembled(probe, writes, FailurePolicies::default(), shape);
    rig.sink_engine
        .stage(source::cdc::Continuity::Resumed)
        .await
        .unwrap();
    rig
}

/// One question per staging answers both numbers. The sink's writes are
/// taken only while the writes follow the sink; its bytes in flight size a
/// backfill write whenever no size is set, shared by the backfill writes in
/// force and held within 1 MiB and 8 MiB.
#[tokio::test(start_paused = true)]
async fn a_staging_asks_once_and_takes_the_writes_only_when_they_follow_the_sink() {
    use crate::BackfillBulkSource::Suggested as Sized;
    use crate::BackfillWritesSource::{Set, Suggested, WritesSet};
    let probe = || Probe::new().suggesting(8).suggesting_bytes(16 * MIB as u64);
    for (shape, writes, bytes, why) in [
        (
            sized(None, false, None),
            (8, Suggested),
            2 * MIB,
            "the writes follow the sink",
        ),
        (
            sized(None, true, None),
            (2, WritesSet),
            8 * MIB,
            "`writes` was set: the sink's writes are not taken, its bytes are",
        ),
        (
            sized(Some(5), false, None),
            (5, Set),
            16 * MIB / 5,
            "the backfill writes were set: the same",
        ),
    ] {
        let rig = staged(probe(), 2, shape).await;
        assert_eq!(rig.probe.asked.load(Ordering::SeqCst), 1, "{why}");
        assert_eq!(rig.observer.backfill_writes(), [writes], "{why}");
        let bulk = rig.sink_engine.backfill_bulk();
        assert_eq!((bulk.bytes, bulk.source), (Some(bytes), Sized), "{why}");
        assert_eq!(rig.observer.backfill_bulks(), [bulk], "{why}");
    }
}

/// With a size set for a backfill write, the sink is asked only while its
/// writes are followed; with both numbers set it is asked nothing. A size of
/// 0 sizes a backfill write as a live one.
#[tokio::test(start_paused = true)]
async fn a_deployment_that_set_both_numbers_asks_the_sink_nothing() {
    use crate::BackfillBulkSource::Set;
    let probe = || Probe::new().suggesting(8).suggesting_bytes(16 * MIB as u64);
    for (shape, asked, bytes, why) in [
        (
            sized(Some(5), false, Some(3 * MIB)),
            0,
            Some(3 * MIB),
            "both",
        ),
        (
            sized(None, true, Some(3 * MIB)),
            0,
            Some(3 * MIB),
            "`writes`",
        ),
        (sized(Some(5), false, Some(0)), 0, None, "as a live write"),
        (
            sized(None, false, Some(64 * MIB)),
            1,
            Some(64 * MIB),
            "the writes follow the sink; a set size is not held to the suggestion's bounds",
        ),
    ] {
        let rig = staged(probe(), 2, shape).await;
        assert_eq!(rig.probe.asked.load(Ordering::SeqCst), asked, "{why}");
        let bulk = rig.sink_engine.backfill_bulk();
        assert_eq!((bulk.bytes, bulk.source), (bytes, Set), "{why}");
    }
}

/// A sink that names no bytes leaves backfill writes sized as live ones; one
/// that named them keeps its last answer when a later one names none; an
/// ordered sink merges nothing and is not asked.
#[tokio::test(start_paused = true)]
async fn a_sink_that_names_no_bytes_leaves_backfill_writes_sized_as_live_ones() {
    use crate::BackfillBulkSource::{Batch, Ordered, Suggested};
    let rig = staged(Probe::new().suggesting(8), 2, sized(None, false, None)).await;
    let bulk = rig.sink_engine.backfill_bulk();
    assert_eq!((bulk.bytes, bulk.source), (None, Batch));

    *rig.probe.suggests_bytes.lock().unwrap() = Some(64 * MIB as u64);
    rig.sink_engine
        .stage(source::cdc::Continuity::Resumed)
        .await
        .unwrap();
    let bulk = rig.sink_engine.backfill_bulk();
    assert_eq!((bulk.bytes, bulk.source), (Some(8 * MIB), Suggested));
    *rig.probe.suggests_bytes.lock().unwrap() = None;
    rig.sink_engine
        .stage(source::cdc::Continuity::Resumed)
        .await
        .unwrap();
    assert_eq!(rig.sink_engine.backfill_bulk(), bulk, "the last answer");

    let ordered = Probe::new()
        .ordered()
        .suggesting(8)
        .suggesting_bytes(1 << 30);
    let rig = staged(ordered, 2, sized(None, false, Some(4 * MIB))).await;
    let bulk = rig.sink_engine.backfill_bulk();
    assert_eq!((bulk.bytes, bulk.source), (None, Ordered));
    assert_eq!(rig.probe.asked.load(Ordering::SeqCst), 0);
}

fn in_use(rig: &Rig) -> usize {
    rig.sink_engine.backfill_writes().in_use
}

fn pages(prefix: &str, count: usize) -> Vec<String> {
    (0..count).map(|page| format!("{prefix}{page}")).collect()
}

/// A rig of 2 live writes and 8 backfill writes, warm, with `count` pages
/// `b0..` published, each held, of which `busy` report the destination busy.
async fn eased_rig(count: usize, busy: &[&str], two: bool) -> Rig {
    let held = pages("b", count);
    let held: Vec<&str> = held.iter().map(String::as_str).collect();
    let probe = Probe::new().holding(&held).busy_on(busy);
    let rig = Rig::backfilling(probe, 2, Some(8), two);
    let mut rig = if two {
        rig.warm_two().await
    } else {
        rig.warm().await
    };
    for id in held {
        rig.backfill(&[id]).await;
    }
    settle().await;
    rig
}

/// A backfill write that returns with the destination busy halves the
/// backfill writes in use: no further page starts until fewer writes are out
/// than that.
#[tokio::test(start_paused = true)]
async fn a_busy_backfill_write_halves_the_backfill_writes_in_use() {
    let rig = eased_rig(12, &["b0"], false).await;
    assert_eq!(rig.probe.starts().len(), 8, "every backfill write is out");
    assert_eq!(in_use(&rig), 8);

    rig.probe.release("b0");
    settle().await;
    assert_eq!(in_use(&rig), 4, "the busy answer halved them");
    assert_eq!(rig.probe.starts().len(), 8, "7 are out: nothing starts");
    for id in ["b1", "b2", "b3"] {
        rig.probe.release(id);
    }
    settle().await;
    assert_eq!(rig.probe.starts().len(), 8, "4 are out: nothing starts");
    rig.probe.release("b4");
    settle().await;
    assert_eq!(rig.probe.starts().len(), 9, "3 are out: one page starts");
    assert_eq!(rig.observer.backfill_in_use(), [4]);
    let writes = rig.sink_engine.backfill_writes();
    assert_eq!(
        (writes.limit, writes.source),
        (8, crate::BackfillWritesSource::Set),
        "the limit and its source stay"
    );
    for id in pages("b", 12) {
        rig.probe.release(&id);
    }
    until("the lane to drain", || rig.stream.is_idle()).await;
}

/// A write sent before the last cut tells nothing of the number in use since:
/// returning busy it cuts nothing more. One sent after it does, and the
/// number never goes below the live writes.
#[tokio::test(start_paused = true)]
async fn only_a_write_sent_after_the_last_cut_cuts_again() {
    let mut rig = eased_rig(8, &["b0", "b1", "c0", "c1", "c2"], false).await;
    rig.probe.release("b0");
    settle().await;
    assert_eq!(in_use(&rig), 4);
    rig.probe.release("b1");
    settle().await;
    assert_eq!(in_use(&rig), 4, "b1 was sent before the cut");

    for id in pages("b", 8) {
        rig.probe.release(&id);
    }
    until("the lane to drain", || rig.stream.is_idle()).await;
    for (page, expected) in [("c0", 2), ("c1", 2), ("c2", 2)] {
        rig.backfill(&[page]).await;
        until("the lane to drain", || rig.stream.is_idle()).await;
        assert_eq!(in_use(&rig), expected, "after {page}: never below `writes`");
    }
    assert_eq!(rig.observer.backfill_in_use(), [4, 2]);
}

/// The writes come back one for every ten seconds without a busy answer,
/// when a write returns, up to the limit.
#[tokio::test(start_paused = true)]
async fn the_backfill_writes_come_back_one_every_ten_seconds_without_a_busy_answer() {
    let mut rig = eased_rig(1, &["b0"], false).await;
    rig.probe.release("b0");
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert_eq!(in_use(&rig), 4);
    for (wait, page, expected) in [
        (9, "c0", 4),
        (1, "c1", 5),
        (25, "c2", 7),
        (5, "c3", 8),
        (60, "c4", 8),
    ] {
        tokio::time::sleep(Duration::from_secs(wait)).await;
        rig.backfill(&[page]).await;
        until("the lane to drain", || rig.stream.is_idle()).await;
        settle().await;
        assert_eq!(in_use(&rig), expected, "after {page}");
    }
    assert_eq!(rig.observer.backfill_in_use(), [4, 5, 7, 8]);
}

/// Any busy return restarts the come-back clock, one that cuts nothing
/// included.
#[tokio::test(start_paused = true)]
async fn a_busy_answer_restarts_the_come_back_clock() {
    let mut rig = eased_rig(2, &["b0", "b1"], false).await;
    rig.probe.release("b0");
    settle().await;
    assert_eq!(in_use(&rig), 4);
    tokio::time::sleep(Duration::from_secs(8)).await;
    rig.probe.release("b1");
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert_eq!(in_use(&rig), 4, "sent before the cut: no further cut");

    tokio::time::sleep(Duration::from_secs(4)).await;
    rig.backfill(&["c0"]).await;
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert_eq!(
        in_use(&rig),
        4,
        "12 s after the cut, 4 s after the last busy answer"
    );
    tokio::time::sleep(Duration::from_secs(6)).await;
    rig.backfill(&["c1"]).await;
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert_eq!(in_use(&rig), 5);
}

/// A write the sink gave up on as busy cuts before its run fails, and the
/// restarted run writes backfill by the cut number.
#[tokio::test(start_paused = true)]
async fn a_write_refused_as_busy_cuts_and_the_next_run_keeps_the_cut() {
    let held = pages("b", 8);
    let held: Vec<&str> = held.iter().map(String::as_str).collect();
    let probe = Probe::new().holding(&held).refusing_busy_once(&["b0"]);
    let mut rig = Rig::backfilling(probe, 2, Some(8), false).warm().await;
    for id in &held {
        rig.backfill(&[id]).await;
    }
    settle().await;
    for id in &held {
        rig.probe.release(id);
    }
    let error = rig.ended().await.unwrap_err();
    assert!(error.to_string().contains("refused as busy"), "{error}");
    assert_eq!(in_use(&rig), 4, "cut before the failure ended the run");

    let later = pages("c", 6);
    rig.probe.held.lock().unwrap().extend(later.iter().cloned());
    rig.probe.log.lock().unwrap().clear();
    let mut rig = rig.start();
    for id in &later {
        rig.backfill(&[id]).await;
    }
    until("the redelivered page and four more", || {
        rig.probe.starts().len() == 5
    })
    .await;
    settle().await;
    assert_eq!(
        rig.probe.starts(),
        ["b0", "c0", "c1", "c2", "c3"],
        "the redelivered page alone, then four at once, no more"
    );
    for id in &later {
        rig.probe.release(id);
    }
    until("the lane to drain", || rig.stream.is_idle()).await;
}

/// Easing holds backfill only: with the backfill writes cut to `writes` and
/// that many backfill writes out, a live item starts at once and a further
/// page does not.
#[tokio::test(start_paused = true)]
async fn live_writes_are_not_held_while_backfill_is_eased() {
    let held = ["b0", "b1", "b2", "b3", "b4", "l1"];
    let probe = Probe::new().holding(&held).busy_on(&["b0"]);
    let mut rig = Rig::backfilling(probe, 2, Some(4), false).warm().await;
    for id in &held[..4] {
        rig.backfill(&[id]).await;
    }
    settle().await;
    rig.probe.release("b0");
    settle().await;
    assert_eq!(in_use(&rig), 2);

    rig.backfill(&["b4"]).await;
    rig.live(1, &["l1"]).await;
    settle().await;
    assert_eq!(
        rig.probe.starts(),
        ["b0", "b1", "b2", "b3", "l1"],
        "three backfill writes are out of two in use: the page waits, the live item does not"
    );
    for id in held {
        rig.probe.release(id);
    }
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert_eq!(super::covered(&rig.progress), Some(Position::new(1)));
}

/// A live write that returns busy eases the backfill writes too: the
/// destination is one.
#[tokio::test(start_paused = true)]
async fn a_busy_live_write_eases_the_backfill_writes() {
    let probe = Probe::new().busy_on(&["l1"]);
    let mut rig = Rig::backfilling(probe, 2, Some(8), false).warm().await;
    rig.live(1, &["l1"]).await;
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert_eq!(in_use(&rig), 4);
}

/// With no backfill write past `writes` there is nothing to ease: a busy
/// answer changes nothing and reports nothing.
#[tokio::test(start_paused = true)]
async fn with_no_backfill_writes_past_writes_a_busy_answer_eases_nothing() {
    let probe = Probe::new().busy_on(&["b0"]);
    let mut rig = Rig::backfilling(probe, 2, None, false).warm().await;
    rig.backfill(&["b0"]).await;
    until("the lane to drain", || rig.stream.is_idle()).await;
    let writes = rig.sink_engine.backfill_writes();
    assert_eq!((writes.limit, writes.in_use), (2, 2));
    assert_eq!(rig.observer.backfill_in_use(), [] as [usize; 0]);
}

/// While eased, one lane holds all but one of the backfill writes in use, so
/// a sibling index still has one to start in.
#[tokio::test(start_paused = true)]
async fn while_eased_one_lane_leaves_a_backfill_write_for_its_sibling() {
    let mut rig = eased_rig(9, &["b0"], true).await;
    assert_eq!(rig.probe.starts().len(), 7, "all but one of eight");
    rig.probe.release("b0");
    settle().await;
    assert_eq!(in_use(&rig), 4);
    for id in ["b1", "b2", "b3"] {
        rig.probe.release(id);
    }
    settle().await;
    assert_eq!(
        rig.probe.starts().len(),
        7,
        "three of the lane's writes are out, all but one of four"
    );
    rig.probe
        .held
        .lock()
        .unwrap()
        .insert("orders-page".to_owned());
    rig.backfill(&["orders-page"]).await;
    settle().await;
    assert_eq!(rig.probe.starts()[7..], ["orders-page"]);
    rig.probe.release("b4");
    settle().await;
    assert_eq!(rig.probe.starts()[8..], ["b7"], "the lane has two out");
    rig.probe.release("orders-page");
    settle().await;
    assert_eq!(
        rig.probe.starts().len(),
        9,
        "three are out of four in use, all the lane's: its next page waits"
    );
    for id in pages("b", 9) {
        rig.probe.release(&id);
    }
    until("the lanes to drain", || rig.stream.is_idle()).await;
}

/// A staging holds the writes in use within the limit it settles, and a
/// limit at or below them ends the easing.
#[tokio::test(start_paused = true)]
async fn a_staging_holds_the_writes_in_use_within_its_limit() {
    let probe = Probe::new().suggesting(16).busy_on(&["b0"]);
    let rig = staged(probe, 2, sized(None, false, None)).await;
    let mut rig = rig.warm().await;
    rig.backfill(&["b0"]).await;
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert_eq!(in_use(&rig), 8);
    rig.engine.take().unwrap().abort();

    for (suggests, expected, why) in [
        (12, (12, 8), "a limit above the cut keeps it"),
        (4, (4, 4), "a limit below the cut ends the easing"),
        (16, (16, 16), "which a larger limit does not bring back"),
    ] {
        *rig.probe.suggests.lock().unwrap() = Some(suggests);
        rig.sink_engine
            .stage(source::cdc::Continuity::Resumed)
            .await
            .unwrap();
        let writes = rig.sink_engine.backfill_writes();
        assert_eq!((writes.limit, writes.in_use), expected, "{why}");
    }
}

/// Once a stop is requested nothing more starts, so nothing is eased: a busy
/// answer then leaves the number for the next start as it was.
#[tokio::test(start_paused = true)]
async fn a_busy_answer_after_a_stop_eases_nothing() {
    let rig = eased_rig(2, &["b0"], false).await;
    rig.stop.request();
    settle().await;
    for id in ["b0", "b1"] {
        rig.probe.release(id);
    }
    until("the lane to drain", || rig.stream.is_idle()).await;
    assert_eq!(in_use(&rig), 8);
    assert_eq!(rig.observer.backfill_in_use(), [] as [usize; 0]);
}

/// The number in use is the sink's, over every lane: after a cut no backfill
/// write starts until fewer writes than that are out, whichever lane has
/// room under its own cap.
#[tokio::test(start_paused = true)]
async fn after_a_cut_no_backfill_write_starts_until_fewer_than_the_eased_number_are_out() {
    let users_pages = pages("b", 6);
    let orders_pages = pages("orders-", 6);
    let held: Vec<&str> = users_pages
        .iter()
        .chain(&orders_pages)
        .map(String::as_str)
        .collect();
    let probe = Probe::new().holding(&held).busy_on(&["b0"]);
    let mut rig = Rig::backfilling(probe, 2, Some(8), true).warm_two().await;
    for (user, order) in users_pages.iter().zip(&orders_pages) {
        rig.backfill(&[user]).await;
        rig.backfill(&[order]).await;
    }
    settle().await;
    let started = rig.probe.starts();
    assert_eq!(started.len(), 8, "every backfill write is out");
    assert!(started.contains(&"b0".to_owned()), "{started:?}");
    let mut out: Vec<Vec<String>> = vec![Vec::new(), Vec::new()];
    for id in started.iter().filter(|id| *id != "b0") {
        out[usize::from(id.starts_with("orders-"))].push(id.clone());
    }
    assert!(
        out.iter().all(|lane| lane.len() >= 3),
        "both lanes have pages out and pages waiting: {started:?}"
    );

    rig.probe.release("b0");
    settle().await;
    assert_eq!(in_use(&rig), 4, "the busy answer halved them");
    // Return the writes of the lane with the most out, so the other lane
    // always has room under its own cap of three.
    let release_one = |out: &mut Vec<Vec<String>>| {
        let lane = usize::from(out[1].len() > out[0].len());
        let id = out[lane].pop().unwrap();
        rig.probe.release(&id);
    };
    while out.iter().map(Vec::len).sum::<usize>() > 4 {
        release_one(&mut out);
        settle().await;
        assert_eq!(
            rig.probe.starts().len(),
            8,
            "{} writes are out of four in use, a lane with {} of them has pages waiting: \
             nothing starts",
            out.iter().map(Vec::len).sum::<usize>(),
            out.iter().map(Vec::len).min().unwrap(),
        );
    }
    assert!(
        out.iter().any(|lane| lane.len() < 3),
        "a lane was under its own cap all along: {out:?}"
    );
    release_one(&mut out);
    settle().await;
    assert_eq!(
        rig.probe.starts().len(),
        9,
        "three are out: one page starts"
    );
    for id in held {
        rig.probe.release(id);
    }
    until("the lanes to drain", || rig.stream.is_idle()).await;
}

/// An item in lane order starts whatever the eased number: with as many
/// writes out as backfill has in use and every live write taken, a parked
/// lane's probe (as a failed run's barrier item, granted the same way) still
/// takes a free slot, so a sibling's backfill never holds a lane's recovery.
#[tokio::test(start_paused = true)]
async fn a_parked_lanes_probe_starts_whatever_the_eased_number() {
    let held = ["u0", "orders-b0", "orders-b1", "orders-live", "items-live"];
    let probe = Probe::new()
        .holding(&held)
        .rejecting(&["u0"])
        .busy_on(&["u0"]);
    let rig = Rig::assembled(
        probe,
        2,
        FailurePolicies::new(FailurePolicy::Stop),
        Shape {
            three: true,
            ..sized(Some(8), false, None)
        },
    );
    let mut rig = rig.start();
    rig.live(1, &["warm", "orders-warm", "items-warm"]).await;
    until("the warm-up writes", || {
        super::covered(&rig.progress) == Some(Position::new(1))
    })
    .await;
    rig.probe.log.lock().unwrap().clear();

    rig.backfill(&["u0"]).await;
    rig.backfill(&["orders-b0"]).await;
    rig.backfill(&["orders-b1"]).await;
    rig.live(2, &["orders-live", "items-live"]).await;
    settle().await;
    assert_eq!(rig.probe.starts().len(), 5, "{:?}", rig.probe.starts());

    rig.probe.release("u0");
    settle().await;
    assert_eq!(in_use(&rig), 4, "the busy answer halved the eight");
    let users_lane = LaneKey::new(users(), rig.name.clone());
    assert!(
        !rig.sink_engine.lane_health(&users_lane).is_open(),
        "the refused page parked its lane"
    );
    assert_eq!(
        rig.probe.most_live_at_once(),
        2,
        "every live write is taken"
    );

    // Four writes are out of four in use and both live writes are taken:
    // neither kind may start, and the probe does once its backoff is over.
    until("the parked lane's probe", || {
        rig.probe.starts().iter().filter(|id| *id == "u0").count() == 2
    })
    .await;
    assert_eq!(
        rig.probe.starts().len(),
        6,
        "the probe alone started: {:?}",
        rig.probe.starts()
    );
}

/// A run starts from the number its engine eased to, before any of its
/// writes returned: after a run that failed on a busy refusal, the lanes it
/// did not blame start no more backfill writes than are in use.
#[tokio::test(start_paused = true)]
async fn a_run_after_a_cut_starts_no_more_backfill_writes_than_are_in_use() {
    let probe = Probe::new().holding(&["b0"]).refusing_busy_once(&["b0"]);
    let mut rig = Rig::backfilling(probe, 2, Some(8), true).warm_two().await;
    rig.backfill(&["b0"]).await;
    settle().await;
    rig.probe.release("b0");
    let error = rig.ended().await.unwrap_err();
    assert!(error.to_string().contains("refused as busy"), "{error}");
    assert_eq!(in_use(&rig), 4, "cut before the failure ended the run");

    let later = pages("orders-", 8);
    {
        let mut held = rig.probe.held.lock().unwrap();
        held.insert("b0".to_owned());
        held.extend(later.iter().cloned());
    }
    rig.probe.log.lock().unwrap().clear();
    let mut rig = rig.start();
    for id in &later {
        rig.backfill(&[id]).await;
    }
    settle().await;
    let started = rig.probe.starts();
    assert_eq!(
        started.len(),
        4,
        "the redelivered page and three of its sibling's, with no write returned yet: \
         {started:?}"
    );
    assert_eq!(in_use(&rig), 4);
    rig.probe.release("b0");
    for id in &later {
        rig.probe.release(id);
    }
    until("the lanes to drain", || rig.stream.is_idle()).await;
}
