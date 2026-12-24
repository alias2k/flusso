//! Seeded random schedules over a root table's two resolve steps (review of
//! #557): root-table and relation changes, lone and in bursts, with lookups
//! that fail (the ingest engine's run restarts), builds of one index that
//! fail (that builder restarts alone), writes that fail (the sink engine's
//! run restarts) and stops (a new process over the same source and sink).
//!
//! The source replays from what it was confirmed, each change under the
//! position it had. A change reaches the database when the stream emits it:
//! a document built then carries the newest change emitted that touches it,
//! never one still to come, so the checks are exact at every change, not
//! only at a document's first write:
//!
//! - nothing is confirmed past a change one of whose documents was not
//!   written since;
//! - no lane answers for a change one of its index's documents was not
//!   written since, at either level, so no fence passes early;
//! - the sink's committed count covers no change one of whose documents was
//!   not written since;
//! - while a stream is read, the read count covers only changes resolved
//!   whole;
//! - a document's written versions never go down;
//! - at the end every document holds its newest change, and every change
//!   read is committed.
//!
//! A failure prints its seed; `FLUSSO_ROOTS_SEED=<seed>` replays it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::stream::BoxStream;
use kernel::{Envelope, GenericValue, IndexName, Position, TableName};
use sink::{Sink, WriteReport};
use source::RowKey;
use source::cdc::{ChangeCapture, ChangeEvent, Continuity, Landed, LiveChange};
use source::document::{Document, DocumentBuilder, DocumentId, ResolveScope};
use stream::{LaneKey, Stream};
use stream_channel::ChannelStream;
use tokio::sync::mpsc;

use super::super::builders::{change, index_mapping, primary, row};
use super::index;
use crate::{BatchPolicy, IngestEngine, Level, SinkControl, SinkEngine, Stop};

const INDEXES: [&str; 4] = ["accounts", "orders", "teams", "users"];
const LOOKUP: usize = 0;
const BUILD: usize = 1;
const WRITE: usize = 2;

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

fn document(index_name: &str, key: i64) -> DocumentId {
    DocumentId {
        index: index(index_name),
        key: row(key),
    }
}

/// What a change to row `k` of `table` touches. `users` and `teams` are
/// root tables whose rows two other indexes embed; `profiles` reaches the
/// `users` index through a relation; `items` only the embedding indexes.
fn touched(table: &str, k: i64) -> Vec<DocumentId> {
    match table {
        "users" => vec![
            document("users", k),
            document("accounts", k * 10),
            document("accounts", k * 10 + 1),
            document("orders", k * 10),
        ],
        "teams" => vec![document("teams", k), document("orders", k * 10 + 1)],
        "profiles" => vec![document("users", k), document("accounts", k * 10)],
        _ => vec![
            document("orders", k * 10),
            document("orders", k * 10 + 1),
            document("accounts", k * 10 + 1),
        ],
    }
}

fn key_of(key: &RowKey) -> i64 {
    match key.0.first() {
        Some((_, GenericValue::BigInt(k))) => *k,
        _ => 0,
    }
}

/// The source, the documents and the sink of one schedule.
#[derive(Debug)]
struct World {
    seed: u64,
    /// Each change with the pause before it is emitted.
    script: Vec<(ChangeEvent, u64)>,
    rng: Mutex<Rng>,
    /// Lookups, builds and writes fail now and then.
    faults: AtomicBool,
    /// How many lookups, builds and writes failed.
    failed: [AtomicUsize; 3],
    /// How many changes a stop gave up with their own document already
    /// written.
    given_up_ahead: AtomicUsize,
    /// Per document, the newest change emitted that touches it, from one.
    stored: Arc<Mutex<HashMap<DocumentId, u64>>>,
    /// The stream being read, and the progress of the process reading it.
    reading: Arc<Mutex<Reading>>,
    progress: Mutex<Option<Arc<crate::Progress>>>,
    /// Per document, the version last written.
    written: Mutex<HashMap<(String, String), u64>>,
    /// The newest change confirmed.
    confirmed: Mutex<Option<u64>>,
    violations: Mutex<Vec<String>>,
}

/// One opened stream, in the read numbers of its process.
#[derive(Debug, Default)]
struct Reading {
    /// The read count when the stream was opened.
    base: u64,
    /// The first change the stream emits.
    start: u64,
    /// How many changes it emitted, and how many were resolved whole.
    emitted: u64,
    whole: u64,
    /// The run reading it was cut (a failed lookup, a stop): the changes it
    /// read count as read and never marked from then on.
    cut: bool,
    /// The changes whose own document was written before they were resolved
    /// whole.
    ahead: Vec<u64>,
}

impl World {
    fn draw(&self, n: u64) -> u64 {
        self.rng.lock().unwrap().below(n)
    }

    fn fails(&self, what: usize, one_in: u64) -> bool {
        let fails = self.faults.load(Ordering::Relaxed) && self.draw(one_in) == 0;
        if fails {
            self.failed[what].fetch_add(1, Ordering::Relaxed);
        }
        fails
    }

    fn version_written(&self, id: &DocumentId) -> u64 {
        let key = (id.index.to_string(), key_of(&id.key).to_string());
        self.written.lock().unwrap().get(&key).copied().unwrap_or(0)
    }

    /// The changes through `seq` whose document of `only` (any index when
    /// `None`) was not written since.
    fn unwritten(&self, seq: u64, only: Option<&IndexName>) -> Option<String> {
        for (at, (event, _)) in self.script.iter().enumerate().take(seq as usize + 1) {
            for id in touched(event.table().as_ref(), key_of(event.key())) {
                if only.is_some_and(|only| *only != id.index) {
                    continue;
                }
                let written = self.version_written(&id);
                if written < at as u64 + 1 {
                    return Some(format!(
                        "change {at} on {}: {} {} is at version {written}",
                        event.table(),
                        id.index,
                        key_of(&id.key)
                    ));
                }
            }
        }
        None
    }

    fn violation(&self, what: String) {
        self.violations.lock().unwrap().push(what);
    }

    /// The sink's committed count and the read count cover no change still
    /// to be written, or to be resolved whole.
    fn check_counts(&self, progress: &crate::Progress) {
        let reading = self.reading.lock().unwrap();
        let read = progress.changes_read();
        if !reading.cut && read > reading.base + reading.whole {
            self.violation(format!(
                "{} changes are counted read, {} resolved whole",
                read - reading.base,
                reading.whole
            ));
        }
        let committed = progress.committed(&primary());
        if committed > read {
            self.violation(format!("{committed} changes committed of {read} read"));
        }
        let Some(through) = committed
            .checked_sub(reading.base + 1)
            .map(|past| (reading.start + past).min(self.script.len() as u64 - 1))
        else {
            return;
        };
        if let Some(missing) = self.unwritten(through, None) {
            self.violation(format!("committed through {through}: {missing}"));
        }
    }

    /// No lane of `progress` answers for a change its index does not hold.
    fn check_lanes(&self, progress: &crate::Progress) {
        self.check_counts(progress);
        for name in INDEXES {
            let index = index(name);
            let lane = LaneKey::new(index.clone(), primary());
            for level in [Level::Applied, Level::Searchable] {
                let through = match progress.lane(&lane, level) {
                    Some(Landed::Through(last)) => Some(last.seq),
                    Some(Landed::Before(oldest)) => oldest.seq.checked_sub(1),
                    _ => None,
                };
                if let Some(missing) = through.and_then(|seq| self.unwritten(seq, Some(&index))) {
                    self.violation(format!(
                        "a {level:?} fence on {name} passes {through:?}: {missing}"
                    ));
                }
            }
        }
    }
}

#[async_trait]
impl ChangeCapture for World {
    async fn continuity(&self) -> source::Result<Continuity> {
        Ok(Continuity::Resumed)
    }

    async fn prepare(&self) -> source::Result<()> {
        Ok(())
    }

    async fn live(&self) -> source::Result<BoxStream<'static, source::Result<LiveChange>>> {
        let start = self.confirmed.lock().unwrap().map_or(0, |seq| seq + 1) as usize;
        let base = self
            .progress
            .lock()
            .unwrap()
            .as_ref()
            .map_or(0, |progress| progress.changes_read());
        *self.reading.lock().unwrap() = Reading {
            base,
            start: start as u64,
            ..Reading::default()
        };
        let stored = Arc::clone(&self.stored);
        let reading = Arc::clone(&self.reading);
        let script: Vec<(usize, ChangeEvent, u64)> = self
            .script
            .iter()
            .enumerate()
            .skip(start)
            .map(|(at, (event, pause))| (at, event.clone(), *pause))
            .collect();
        Ok(Box::pin(futures::stream::unfold(
            script.into_iter(),
            move |mut script| {
                let stored = Arc::clone(&stored);
                let reading = Arc::clone(&reading);
                async move {
                    let Some((at, event, pause)) = script.next() else {
                        return std::future::pending().await;
                    };
                    if pause > 0 {
                        tokio::time::sleep(Duration::from_millis(pause)).await;
                    }
                    // The change is in the database once it is emitted.
                    let mut stored = stored.lock().unwrap();
                    for id in touched(event.table().as_ref(), key_of(event.key())) {
                        let version = stored.entry(id).or_default();
                        *version = (*version).max(at as u64 + 1);
                    }
                    drop(stored);
                    reading.lock().unwrap().emitted += 1;
                    Some((Ok((Position::new(at as u64), event)), script))
                }
            },
        )))
    }

    fn confirm(&self, landed: Landed) {
        let Some(seq) = landed.covered_seq() else {
            return;
        };
        let seq = seq.min(self.script.len() as u64 - 1);
        if let Some(missing) = self.unwritten(seq, None) {
            self.violation(format!("confirmed through {seq}: {missing}"));
        }
        let mut confirmed = self.confirmed.lock().unwrap();
        *confirmed = Some(confirmed.map_or(seq, |before| before.max(seq)));
    }
}

/// The documents of one process: the world's, building each document at the
/// newest change the stream has emitted for it.
#[derive(Debug)]
struct Documents(Arc<World>);

impl Documents {
    /// A change's last lookup answered: it is resolved whole.
    fn resolved_whole(&self) {
        self.0.reading.lock().unwrap().whole += 1;
    }

    /// A lookup failed: the run reading the stream is cut.
    fn cut(&self) {
        self.0.reading.lock().unwrap().cut = true;
    }
}

#[async_trait]
impl DocumentBuilder for Documents {
    async fn resolve(
        &self,
        table: &TableName,
        key: &RowKey,
        _: Option<&source::RowImage>,
        _: Option<&source::RowImage>,
    ) -> source::Result<Vec<DocumentId>> {
        self.resolved_whole();
        Ok(touched(table.as_ref(), key_of(key)))
    }

    async fn resolve_scope(
        &self,
        scope: ResolveScope,
        table: &TableName,
        key: &RowKey,
        _: Option<&source::RowImage>,
        _: Option<&source::RowImage>,
    ) -> source::Result<Vec<DocumentId>> {
        let mut ids = touched(table.as_ref(), key_of(key));
        let is_root = |id: &DocumentId| id.index.as_ref() == table.as_ref();
        match scope {
            ResolveScope::Roots => ids.retain(is_root),
            ResolveScope::Rest => {
                let pause = self.0.draw(25);
                tokio::time::sleep(Duration::from_millis(pause)).await;
                if self.0.fails(LOOKUP, 14) {
                    self.cut();
                    return Err(source::SourceError::Query("the lookup failed".to_owned()));
                }
                self.resolved_whole();
                ids.retain(|id| !is_root(id));
            }
        }
        Ok(ids)
    }

    async fn build(&self, id: &DocumentId) -> source::Result<Document> {
        let version = self.0.stored.lock().unwrap().get(id).copied().unwrap_or(0);
        Ok(Document::Upsert {
            id: id.clone(),
            body: GenericValue::BigInt(version as i64),
        })
    }

    async fn build_many(&self, ids: &[DocumentId]) -> source::Result<Vec<Document>> {
        let pause = self.0.draw(6);
        tokio::time::sleep(Duration::from_millis(pause)).await;
        let embedding = ids
            .first()
            .is_some_and(|id| matches!(id.index.as_ref(), "accounts" | "orders"));
        if embedding && self.0.fails(BUILD, 12) {
            return Err(source::SourceError::Query("the build failed".to_owned()));
        }
        let mut documents = Vec::with_capacity(ids.len());
        for id in ids {
            documents.push(self.build(id).await?);
        }
        Ok(documents)
    }

    fn backfill_indexes(&self) -> Vec<IndexName> {
        Vec::new()
    }

    fn root_tables(&self) -> Vec<(IndexName, TableName)> {
        INDEXES
            .iter()
            .map(|name| (index(name), TableName::try_new(*name).unwrap()))
            .collect()
    }

    async fn last_key(&self, _: &IndexName) -> source::Result<Option<RowKey>> {
        Ok(None)
    }

    async fn keys(
        &self,
        _: &IndexName,
        _: Option<&RowKey>,
        _: &RowKey,
        limit: usize,
        _scope: source::document::KeyScope,
    ) -> source::Result<source::document::KeyPage> {
        let keys: source::Result<Vec<RowKey>> = async { Ok(Vec::new()) }.await;
        Ok(source::document::KeyPage::of(keys?, limit))
    }
}

#[derive(Debug)]
struct Written(Arc<World>);

#[async_trait]
impl Sink for Written {
    async fn write(&self, envelopes: &[Envelope], _: bool) -> sink::Result<WriteReport> {
        let pause = self.0.draw(6);
        tokio::time::sleep(Duration::from_millis(pause)).await;
        if !envelopes.is_empty() && self.0.fails(WRITE, 16) {
            return Err(sink::SinkError::Write("the write failed".to_owned()));
        }
        let mut written = self.0.written.lock().unwrap();
        let mut own_documents = Vec::new();
        for envelope in envelopes {
            let version = match &envelope.document {
                Some(GenericValue::BigInt(version)) => *version as u64,
                _ => 0,
            };
            let before = written
                .entry((envelope.index.to_string(), envelope.id.clone()))
                .or_default();
            if version < *before {
                self.0.violation(format!(
                    "{} {} went from version {before} back to {version}",
                    envelope.index, envelope.id
                ));
            }
            *before = version;
            let own = version
                .checked_sub(1)
                .and_then(|at| Some((at, self.0.script.get(at as usize)?)))
                .filter(|(_, (event, _))| event.table().as_ref() == envelope.index.as_ref());
            own_documents.extend(own.map(|(at, _)| at));
        }
        drop(written);
        let mut reading = self.0.reading.lock().unwrap();
        for at in own_documents {
            if at >= reading.start + reading.whole && !reading.ahead.contains(&at) {
                reading.ahead.push(at);
            }
        }
        Ok(WriteReport::clean())
    }

    async fn is_seeded(&self, _: &IndexName) -> sink::Result<bool> {
        Ok(true)
    }
}

fn world(seed: u64) -> Arc<World> {
    let mut rng = Rng(seed.max(1).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let changes = 30 + rng.below(40);
    let mut script = Vec::new();
    for _ in 0..changes {
        let table = match rng.below(10) {
            0..=4 => "users",
            5..=6 => "teams",
            7 => "profiles",
            _ => "items",
        };
        // Mostly bursts: no pause before most changes.
        let pause = match rng.below(6) {
            0 => 1 + rng.below(60),
            _ => 0,
        };
        script.push((change(table, 1 + rng.below(4) as i64), pause));
    }
    Arc::new(World {
        seed,
        script,
        rng: Mutex::new(rng),
        faults: AtomicBool::new(true),
        failed: Default::default(),
        given_up_ahead: AtomicUsize::new(0),
        stored: Arc::default(),
        reading: Arc::default(),
        progress: Mutex::new(None),
        written: Mutex::default(),
        confirmed: Mutex::new(None),
        violations: Mutex::default(),
    })
}

/// One process over the world: its own stream, progress and engines. It
/// runs until `stop`; a failed ingest or sink run is started again, as the
/// daemon does. Returns whether the stop drained cleanly.
async fn process(world: &Arc<World>, stop: Stop, until: impl Future<Output = ()>) -> bool {
    let indexes: Vec<IndexName> = INDEXES.iter().map(|name| index(name)).collect();
    let stream = Arc::new(ChannelStream::over(64, indexes.clone(), [primary()]));
    let progress = Arc::new(crate::Progress::of(indexes.clone(), [primary()]));
    *world.progress.lock().unwrap() = Some(Arc::clone(&progress));
    let engine = SinkEngine::new(
        primary(),
        Arc::new(Written(Arc::clone(world))) as Arc<dyn Sink>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        indexes.iter().cloned().map(index_mapping).collect(),
        Arc::clone(&progress),
    )
    .with_writes(3)
    .with_stop(stop.clone());
    engine.stage(Continuity::Resumed).await.unwrap();
    let sink = tokio::spawn(async move {
        let (_keep, mut control) = mpsc::channel::<SinkControl>(1);
        while engine.run(&mut control).await.is_err() {
            tokio::time::sleep(Duration::from_millis(20)).await;
            while engine.stage(Continuity::Resumed).await.is_err() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    });
    let ingest = IngestEngine::new(
        Arc::clone(world) as Arc<dyn ChangeCapture>,
        Arc::new(Documents(Arc::clone(world))) as Arc<dyn DocumentBuilder>,
        stream as Arc<dyn Stream>,
        vec![primary()],
        Arc::clone(&progress),
    )
    .with_batch(BatchPolicy {
        max_changes: 8,
        max_delay: Duration::from_millis(10),
    })
    .with_builds(3)
    .with_stop(stop.clone());
    let stopping = stop.clone();
    let mut run = tokio::spawn(async move {
        loop {
            match ingest.run().await {
                Ok(()) => return true,
                Err(_) if stopping.is_requested() => return false,
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    });
    let watched = Arc::clone(world);
    let watching = Arc::clone(&progress);
    let watch = tokio::spawn(async move {
        loop {
            watched.check_lanes(&watching);
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    });
    until.await;
    world.check_lanes(&progress);
    if *world.confirmed.lock().unwrap() == Some(world.script.len() as u64 - 1) {
        let reading = world.reading.lock().unwrap();
        assert_eq!(
            progress.changes_read(),
            reading.base + reading.emitted,
            "seed {}: every change emitted is counted read",
            world.seed
        );
        assert_eq!(
            progress.committed(&primary()),
            progress.changes_read(),
            "seed {}: every change read is committed once all are confirmed",
            world.seed
        );
    }
    // A stop gives up the changes owed a lookup: they count read from here.
    world.reading.lock().unwrap().cut = true;
    stop.request();
    let clean = tokio::time::timeout(Duration::from_secs(600), &mut run)
        .await
        .unwrap_or_else(|_| panic!("seed {}: the stop did not end", world.seed))
        .unwrap();
    world.check_lanes(&progress);
    {
        let reading = world.reading.lock().unwrap();
        let whole = reading.start + reading.whole;
        let given_up = reading.ahead.iter().filter(|at| **at >= whole).count();
        world.given_up_ahead.fetch_add(given_up, Ordering::Relaxed);
    }
    watch.abort();
    sink.abort();
    clean
}

/// One schedule; how many lookups, builds and writes failed in it, how many
/// processes were stopped before the last, and how many changes a stop gave
/// up with their own document already written.
async fn one_schedule(seed: u64) -> [usize; 5] {
    let world = world(seed);
    let last = world.script.len() as u64 - 1;
    let processes = world.draw(3);
    for _ in 0..processes {
        let after = 20 + world.draw(400);
        process(
            &world,
            Stop::new(),
            tokio::time::sleep(Duration::from_millis(after)),
        )
        .await;
    }
    // The last process heals after a while and runs to the script's end.
    let heal = 50 + world.draw(300);
    let healing = Arc::clone(&world);
    let done = Arc::clone(&world);
    let clean = process(&world, Stop::new(), async move {
        tokio::time::sleep(Duration::from_millis(heal)).await;
        healing.faults.store(false, Ordering::Relaxed);
        tokio::time::timeout(Duration::from_secs(600), async {
            while *done.confirmed.lock().unwrap() != Some(last) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "seed {}: confirmed {:?} of {last}",
                done.seed,
                done.confirmed.lock().unwrap()
            )
        });
    })
    .await;
    assert!(clean, "seed {seed}: the last stop did not drain");

    let violations = world.violations.lock().unwrap();
    assert!(
        violations.is_empty(),
        "seed {seed} (FLUSSO_ROOTS_SEED={seed} replays it): {:#?}",
        &violations[..violations.len().min(5)]
    );
    let stored = world.stored.lock().unwrap();
    for (at, (event, _)) in world.script.iter().enumerate() {
        for id in touched(event.table().as_ref(), key_of(event.key())) {
            let newest = stored.get(&id).copied().unwrap_or(0);
            assert!(newest > at as u64, "seed {seed}: {id:?} was never stored");
            assert_eq!(
                world.version_written(&id),
                newest,
                "seed {seed} (FLUSSO_ROOTS_SEED={seed} replays it): {} {} ends behind the source",
                id.index,
                key_of(&id.key)
            );
        }
    }
    let failed = |what: usize| world.failed[what].load(Ordering::Relaxed);
    [
        failed(LOOKUP),
        failed(BUILD),
        failed(WRITE),
        processes as usize,
        world.given_up_ahead.load(Ordering::Relaxed),
    ]
}

fn seeds() -> Vec<u64> {
    match std::env::var("FLUSSO_ROOTS_SEED") {
        Ok(seed) => vec![seed.parse().expect("FLUSSO_ROOTS_SEED is a number")],
        Err(_) => (1..=40).collect(),
    }
}

/// See the module docs.
#[test]
fn random_schedules_over_the_two_resolve_steps_confirm_and_fence_nothing_early() {
    let seeds = seeds();
    let mut happened = [0; 5];
    for seed in &seeds {
        let counts = super::super::paused_runtime().block_on(one_schedule(*seed));
        for (total, count) in happened.iter_mut().zip(counts) {
            *total += count;
        }
    }
    if seeds.len() > 1 {
        assert!(
            happened.iter().all(|count| *count > 0),
            "failed lookups, builds, writes, stops, and changes a stop gave up with their own \
             document written: {happened:?}"
        );
    }
}
