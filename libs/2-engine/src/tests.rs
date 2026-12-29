//! Engine unit tests: the two engines over an in-process stream with mock
//! source, builder, and sink, asserting the invariants the crate docs name.
#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::stream::BoxStream;
use kernel::{ColumnName, Envelope, IndexMapping, IndexName, Op, Position, SinkName, TableName};
use sink::{Sink, SinkOptions, WriteReport};
use source::cdc::{ChangeCapture, ChangeEvent, Continuity, LiveChange};
use source::document::{Document, DocumentBuilder, DocumentId};
use source::{RowImage, RowKey};
use stream::Stream;
use stream_channel::ChannelStream;
use tokio::sync::Notify;

use super::*;

/// A runtime of its own on paused time, so a seeded schedule replays alone:
/// nothing a previous schedule left, and no `select!` choice it drew, carries
/// over.
pub(crate) fn paused_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
}

/// Every byte `budget` counted comes back once nothing holds a batch: the
/// lanes drained and every sink acknowledged.
pub(crate) async fn assert_released(budget: &crate::Budget) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while budget.held() != crate::Held::default() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the budget still holds {:?} after the lanes drained",
            budget.held()
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

fn users() -> IndexName {
    IndexName::try_new("users").unwrap()
}

fn sink_name(name: &str) -> SinkName {
    SinkName::try_new(name).unwrap()
}

fn key(id: i64) -> RowKey {
    RowKey(vec![(
        ColumnName::try_new("id").unwrap(),
        kernel::GenericValue::BigInt(id),
    )])
}

fn upsert(id: i64) -> ChangeEvent {
    ChangeEvent::Upsert {
        table: TableName::try_new("users").unwrap(),
        key: key(id),
        before: None,
        after: None,
    }
}

fn delete(id: i64) -> ChangeEvent {
    ChangeEvent::Delete {
        table: TableName::try_new("users").unwrap(),
        key: key(id),
        before: None,
    }
}

fn mapping() -> IndexMapping {
    IndexMapping {
        index: users(),
        hash: kernel::ContentHash::new(1),
        fields: Vec::new(),
    }
}

/// A source that replays live changes (positions 0..n) once, recording what it
/// was asked and what was confirmed. The rows a backfill reads
/// ([`with_snapshot`](Self::with_snapshot)) are handed to the harness's
/// builder, which pages them.
///
/// [`MockSource::fed`] instead hands out a live stream fed through a channel:
/// it stays open and pending while nothing is sent — a *quiet* stream — and
/// ends when the sender is dropped.
#[derive(Debug)]
struct MockSource {
    live: Mutex<Option<Vec<ChangeEvent>>>,
    feed: Mutex<Option<tokio::sync::mpsc::Receiver<ChangeEvent>>>,
    snapshot_rows: Vec<ChangeEvent>,
    continuity: Continuity,
    events: Arc<Mutex<Vec<String>>>,
    confirmed: Arc<Mutex<Vec<Position>>>,
}

impl MockSource {
    fn new(live: Vec<ChangeEvent>) -> Self {
        Self {
            live: Mutex::new(Some(live)),
            feed: Mutex::new(None),
            snapshot_rows: Vec::new(),
            continuity: Continuity::Resumed,
            events: Arc::new(Mutex::new(Vec::new())),
            confirmed: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// A source whose live stream is whatever is sent on the returned channel,
    /// numbered from position 0, ending when the sender is dropped.
    fn fed() -> (Self, tokio::sync::mpsc::Sender<ChangeEvent>) {
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        let mut source = Self::new(Vec::new());
        source.feed = Mutex::new(Some(rx));
        (source, tx)
    }

    fn with_snapshot(mut self, rows: Vec<ChangeEvent>) -> Self {
        self.snapshot_rows = rows;
        self
    }

    fn with_continuity(mut self, continuity: Continuity) -> Self {
        self.continuity = continuity;
        self
    }
}

#[async_trait]
impl ChangeCapture for MockSource {
    async fn continuity(&self) -> source::Result<Continuity> {
        Ok(self.continuity)
    }

    async fn prepare(&self) -> source::Result<()> {
        self.events.lock().unwrap().push("prepare".to_owned());
        Ok(())
    }

    async fn live(&self) -> source::Result<BoxStream<'static, source::Result<LiveChange>>> {
        if let Some(feed) = self.feed.lock().unwrap().take() {
            return Ok(Box::pin(futures::stream::unfold(
                (feed, 0u64),
                |(mut feed, next)| async move {
                    let event = feed.recv().await?;
                    Some((Ok((Position::new(next), event)), (feed, next + 1)))
                },
            )));
        }
        let changes = self.live.lock().unwrap().take().unwrap_or_default();
        Ok(Box::pin(futures::stream::iter(
            changes
                .into_iter()
                .enumerate()
                .map(|(i, event)| Ok((Position::new(i as u64), event))),
        )))
    }

    fn confirm(&self, landed: source::cdc::Landed) {
        let mut confirmed = self.confirmed.lock().unwrap();
        if let Some(seq) = landed.covered_seq()
            && confirmed.last().is_none_or(|last| last.seq != seq)
        {
            confirmed.push(Position::new(seq));
        }
    }
}

/// Resolves every change to one `users` document; a delete builds a tombstone.
/// Counts `build_many` calls and the ids handed to each. Pages the keys of
/// `rows` for a backfill, in order, recording `keys users` for each walk's
/// first page.
#[derive(Debug, Default)]
struct MockDocuments {
    builds: Arc<Mutex<Vec<usize>>>,
    deleted: Mutex<Vec<i64>>,
    failing: Mutex<Vec<i64>>,
    rows: Vec<RowKey>,
    events: Arc<Mutex<Vec<String>>>,
}

impl MockDocuments {
    /// Paging `source`'s snapshot rows, recording into its events.
    fn paging(source: &MockSource) -> Self {
        Self {
            rows: source
                .snapshot_rows
                .iter()
                .map(|row| row.key().clone())
                .collect(),
            events: Arc::clone(&source.events),
            ..Self::default()
        }
    }
}

/// The page of `rows` after `after`, up to and including `through` (by
/// position: `rows` is in walk order).
fn page_of(rows: &[RowKey], after: Option<&RowKey>, through: &RowKey, limit: usize) -> Vec<RowKey> {
    let position = |key: &RowKey| rows.iter().position(|row| row == key);
    let start = after.map_or(0, |after| position(after).map_or(rows.len(), |at| at + 1));
    let end = position(through).map_or(rows.len(), |at| at + 1);
    rows.iter()
        .take(end)
        .skip(start)
        .take(limit)
        .cloned()
        .collect()
}

#[async_trait]
impl DocumentBuilder for MockDocuments {
    async fn resolve(
        &self,
        _table: &TableName,
        key: &RowKey,
        _before: Option<&RowImage>,
        _after: Option<&RowImage>,
    ) -> source::Result<Vec<DocumentId>> {
        Ok(vec![DocumentId {
            index: users(),
            key: key.clone(),
        }])
    }

    async fn build(&self, id: &DocumentId) -> source::Result<Document> {
        let row = match id.key.0.first() {
            Some((_, kernel::GenericValue::BigInt(v))) => *v,
            _ => 0,
        };
        if self.deleted.lock().unwrap().contains(&row) {
            return Ok(Document::Delete { id: id.clone() });
        }
        if self.failing.lock().unwrap().contains(&row) {
            return Ok(Document::Failed {
                id: id.clone(),
                failure: source::document::BuildFailure {
                    field: "label".to_owned(),
                    message: "boom".to_owned(),
                    position: None,
                },
            });
        }
        Ok(Document::Upsert {
            id: id.clone(),
            body: kernel::GenericValue::Map(BTreeMap::new()),
        })
    }

    async fn build_many(&self, ids: &[DocumentId]) -> source::Result<Vec<Document>> {
        self.builds.lock().unwrap().push(ids.len());
        let mut out = Vec::new();
        for id in ids {
            out.push(self.build(id).await?);
        }
        Ok(out)
    }

    fn backfill_indexes(&self) -> Vec<IndexName> {
        vec![users()]
    }

    async fn last_key(&self, _index: &IndexName) -> source::Result<Option<RowKey>> {
        Ok(self.rows.last().cloned())
    }

    async fn keys(
        &self,
        _index: &IndexName,
        after: Option<&RowKey>,
        through: &RowKey,
        limit: usize,
        _scope: source::document::KeyScope,
    ) -> source::Result<source::document::KeyPage> {
        let keys: source::Result<Vec<RowKey>> = async {
            if after.is_none() {
                self.events.lock().unwrap().push("keys users".to_owned());
            }
            Ok(page_of(&self.rows, after, through, limit))
        }
        .await;
        Ok(source::document::KeyPage::of(keys?, limit))
    }

    async fn index_mappings(&self) -> source::Result<Vec<IndexMapping>> {
        Ok(vec![mapping()])
    }
}

/// Records applied envelopes as `"<op> <index> <id>"`, flushes, and the seed
/// hooks; `seeded` is what `is_seeded` answers.
#[derive(Debug, Default)]
struct RecordingSink {
    ops: Arc<Mutex<Vec<String>>>,
    flushes: Arc<Mutex<Vec<(usize, bool)>>>,
    seeded: AtomicBool,
    marked: Arc<Mutex<Vec<String>>>,
    reindexed: Arc<Mutex<Vec<String>>>,
    events: Arc<Mutex<Vec<String>>>,
    pending: AtomicUsize,
    /// Answered by `is_rebuilding`: reads see another copy than the one
    /// written.
    rebuilding: AtomicBool,
}

impl RecordingSink {
    fn seeded(seeded: bool) -> Self {
        let sink = Self::default();
        sink.seeded.store(seeded, Ordering::SeqCst);
        sink
    }

    fn with_events(mut self, events: &Arc<Mutex<Vec<String>>>) -> Self {
        self.events = Arc::clone(events);
        self
    }
}

#[async_trait]
impl Sink for RecordingSink {
    async fn write(&self, envelopes: &[Envelope], caught_up: bool) -> sink::Result<WriteReport> {
        for envelope in envelopes {
            self.ops.lock().unwrap().push(format!(
                "{} {} {}",
                envelope.op,
                envelope.index.as_ref(),
                envelope.id
            ));
            self.pending.fetch_add(1, Ordering::SeqCst);
        }
        let n = self.pending.swap(0, Ordering::SeqCst);
        self.flushes.lock().unwrap().push((n, caught_up));
        Ok(WriteReport::clean())
    }

    async fn is_seeded(&self, _: &IndexName) -> sink::Result<bool> {
        Ok(self.seeded.load(Ordering::SeqCst))
    }

    async fn mark_seeded(&self, index: &IndexName) -> sink::Result<()> {
        self.marked.lock().unwrap().push(index.as_ref().to_owned());
        self.seeded.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn is_rebuilding(&self, _: &IndexName) -> sink::Result<bool> {
        Ok(self.rebuilding.load(Ordering::SeqCst))
    }

    async fn reindex(&self, mapping: &IndexMapping) -> sink::Result<()> {
        let index = mapping.index.as_ref().to_owned();
        self.events.lock().unwrap().push(format!("reindex {index}"));
        self.reindexed.lock().unwrap().push(index);
        self.seeded.store(false, Ordering::SeqCst);
        Ok(())
    }
}

/// The newest position every lane has landed, with all before it.
fn covered(progress: &Progress) -> Option<Position> {
    progress.landed().covered_seq().map(Position::new)
}

/// One deployment in a test: a stream with one lane per sink, the ingest
/// engine, and one sink engine per sink, run the way the daemon runs them.
struct Harness {
    stream: Arc<ChannelStream>,
    source: Arc<MockSource>,
    documents: Arc<MockDocuments>,
    ingest: IngestEngine,
    sinks: Vec<SinkEngine>,
    progress: Arc<Progress>,
    /// Counts what the ingest engine builds, so every test checks it gives
    /// every byte back.
    budget: Arc<crate::Budget>,
}

impl Harness {
    fn new(source: MockSource, sinks: Vec<(SinkName, Arc<dyn Sink>)>) -> Self {
        let documents = Arc::new(MockDocuments::paging(&source));
        let names: Vec<SinkName> = sinks.iter().map(|(n, _)| n.clone()).collect();
        let stream = Arc::new(ChannelStream::over(64, [users()], names.clone()));
        let source = Arc::new(source);
        let ingest = IngestEngine::new(
            Arc::clone(&source) as Arc<dyn ChangeCapture>,
            Arc::clone(&documents) as Arc<dyn DocumentBuilder>,
            Arc::clone(&stream) as Arc<dyn Stream>,
            names.clone(),
            Arc::new(Progress::of([users()], names)),
        );
        let budget = Arc::new(crate::Budget::new(usize::MAX / 4));
        let ingest = ingest.with_budget(Arc::clone(&budget));
        let progress = ingest.progress();
        let sinks = sinks
            .into_iter()
            .map(|(name, sink)| {
                SinkEngine::new(
                    name,
                    sink,
                    Arc::clone(&stream) as Arc<dyn Stream>,
                    vec![mapping()],
                    Arc::clone(&progress),
                )
            })
            .collect();
        Self {
            stream,
            source,
            documents,
            ingest,
            sinks,
            progress,
            budget,
        }
    }

    fn map_sinks(mut self, f: impl Fn(SinkEngine) -> SinkEngine) -> Self {
        self.sinks = self.sinks.into_iter().map(f).collect();
        self
    }

    fn with_batch(mut self, batch: BatchPolicy) -> Self {
        self.ingest = self.ingest.with_batch(batch);
        self
    }

    fn map_ingest(mut self, f: impl FnOnce(IngestEngine) -> IngestEngine) -> Self {
        self.ingest = f(self.ingest);
        self
    }

    /// Stage every sink with `continuity`, run everything until the live
    /// stream ends and the lanes drain, then stop the sink engines. Returns the
    /// sink engines' outcomes (an error stops that sink engine, as it would in
    /// the daemon).
    async fn run(self, continuity: Continuity) -> Vec<Result<()>> {
        for sink in &self.sinks {
            sink.stage(continuity).await.unwrap();
        }
        let stream = Arc::clone(&self.stream);
        let sinks = self.sinks;
        let mut controls = Vec::new();
        let mut tasks = Vec::new();
        for engine in sinks {
            let (tx, mut rx) = tokio::sync::mpsc::channel::<SinkControl>(4);
            controls.push(tx);
            tasks.push(tokio::spawn(async move { engine.run(&mut rx).await }));
        }
        self.ingest.run().await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !stream.is_idle() && tokio::time::Instant::now() < deadline {
            if tasks.iter().all(|t| t.is_finished()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let mut outcomes = Vec::new();
        for task in tasks {
            task.abort();
            outcomes.push(match task.await {
                Ok(result) => result,
                Err(_) => Ok(()),
            });
        }
        self.source.confirm(self.progress.landed());
        drop(controls);
        if stream.is_idle() {
            assert_released(&self.budget).await;
        }
        outcomes
    }
}

#[tokio::test]
async fn drives_live_changes_to_the_sink_and_confirms_what_landed() {
    let sink = Arc::new(RecordingSink::seeded(true));
    let ops = Arc::clone(&sink.ops);
    let harness = Harness::new(
        MockSource::new(vec![upsert(1), delete(2), upsert(3)]),
        vec![(sink_name("primary"), sink)],
    )
    .with_batch(BatchPolicy {
        max_changes: 1,
        max_delay: Duration::from_millis(10),
    });
    let source = Arc::clone(&harness.source);
    harness.run(Continuity::Resumed).await;

    let recorded = ops.lock().unwrap();
    assert!(recorded.contains(&"upsert users 1".to_owned()));
    assert!(recorded.contains(&"upsert users 3".to_owned()));
    assert_eq!(recorded.len(), 3);
    let confirmed = source.confirmed.lock().unwrap();
    assert_eq!(
        confirmed.last(),
        Some(&Position::new(2)),
        "the last change's position reaches the source once every lane acked it"
    );
}

#[tokio::test(start_paused = true)]
async fn a_lone_change_on_a_quiet_stream_commits_without_waiting() {
    let sink = Arc::new(RecordingSink::seeded(true));
    let flushes = Arc::clone(&sink.flushes);
    let (source, feed) = MockSource::fed();
    let max_delay = Duration::from_secs(60);
    let harness =
        Harness::new(source, vec![(sink_name("primary"), sink)]).with_batch(BatchPolicy {
            max_changes: 256,
            max_delay,
        });
    let started = tokio::time::Instant::now();
    let feeder = async {
        feed.send(upsert(1)).await.unwrap();
        let landed = tokio::time::timeout(max_delay / 2, async {
            while flushes.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await;
        let waited = started.elapsed();
        drop(feed);
        (landed, waited)
    };
    let (_, (landed, waited)) = tokio::join!(harness.run(Continuity::Resumed), feeder);

    assert!(
        landed.is_ok(),
        "a lone change on a quiet stream sat out the batching delay ({max_delay:?}) instead of being committed at once"
    );
    assert!(
        waited < Duration::from_secs(1),
        "the lone change took {waited:?} to land"
    );
    assert_eq!(*flushes.lock().unwrap(), vec![(1, true)]);
}

#[tokio::test(start_paused = true)]
async fn max_delay_caps_a_batch_while_changes_keep_arriving() {
    let sink = Arc::new(RecordingSink::seeded(true));
    let flushes = Arc::clone(&sink.flushes);
    let (source, feed) = MockSource::fed();
    for id in 1..=4 {
        feed.send(upsert(id)).await.unwrap();
    }
    drop(feed);
    let harness =
        Harness::new(source, vec![(sink_name("primary"), sink)]).with_batch(BatchPolicy {
            max_changes: 256,
            max_delay: Duration::ZERO,
        });
    harness.run(Continuity::Resumed).await;

    assert_eq!(
        flushes.lock().unwrap().len(),
        4,
        "an already-expired deadline closes the batch after every change even though more are ready"
    );
}

#[tokio::test]
async fn batches_changes_into_a_single_build_and_flush() {
    let sink = Arc::new(RecordingSink::seeded(true));
    let flushes = Arc::clone(&sink.flushes);
    let harness = Harness::new(
        MockSource::new(vec![upsert(1), upsert(2), upsert(3), upsert(4)]),
        vec![(sink_name("primary"), sink)],
    )
    .with_batch(BatchPolicy {
        max_changes: 256,
        max_delay: Duration::from_secs(5),
    });
    let builds = Arc::clone(&harness.documents.builds);
    harness.run(Continuity::Resumed).await;

    assert_eq!(
        *builds.lock().unwrap(),
        vec![4],
        "one build_many for the batch"
    );
    assert_eq!(
        *flushes.lock().unwrap(),
        vec![(4, true)],
        "one flush of four envelopes, caught up"
    );
}

#[tokio::test]
async fn builds_a_repeatedly_touched_document_once_per_batch() {
    let sink = Arc::new(RecordingSink::seeded(true));
    let ops = Arc::clone(&sink.ops);
    let harness = Harness::new(
        MockSource::new(vec![upsert(1), upsert(1), upsert(1), upsert(2)]),
        vec![(sink_name("primary"), sink)],
    )
    .with_batch(BatchPolicy {
        max_changes: 256,
        max_delay: Duration::from_secs(5),
    });
    let builds = Arc::clone(&harness.documents.builds);
    harness.run(Continuity::Resumed).await;

    assert_eq!(
        *builds.lock().unwrap(),
        vec![2],
        "ids are deduplicated before the build"
    );
    assert_eq!(ops.lock().unwrap().len(), 2);
}

/// A sink whose flush blocks until released, so a test can look at the
/// confirmation while a batch is applied-but-not-flushed.
#[derive(Debug)]
struct GatedSink {
    release: Arc<Notify>,
    released: AtomicBool,
}

#[async_trait]
impl Sink for GatedSink {
    async fn write(&self, _envelopes: &[Envelope], _caught_up: bool) -> sink::Result<WriteReport> {
        if !self.released.swap(true, Ordering::SeqCst) {
            self.release.notified().await;
        }
        Ok(WriteReport::clean())
    }

    async fn is_seeded(&self, _: &IndexName) -> sink::Result<bool> {
        Ok(true)
    }
}

#[tokio::test]
async fn confirms_no_position_before_its_flush() {
    let release = Arc::new(Notify::new());
    let sink = Arc::new(GatedSink {
        release: Arc::clone(&release),
        released: AtomicBool::new(false),
    });
    let harness = Harness::new(
        MockSource::new(vec![upsert(1)]),
        vec![(sink_name("primary"), sink)],
    );
    let progress = Arc::clone(&harness.progress);
    let source = Arc::clone(&harness.source);

    let run = tokio::spawn(harness.run(Continuity::Resumed));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        covered(&progress),
        None,
        "the batch is applied but its flush has not returned: nothing is confirmed"
    );
    assert!(source.confirmed.lock().unwrap().is_empty());
    release.notify_one();
    run.await.unwrap();
    assert_eq!(covered(&progress), Some(Position::new(0)));
    assert_eq!(*source.confirmed.lock().unwrap(), vec![Position::new(0)]);
}

#[tokio::test]
async fn an_unseeded_sink_requests_a_snapshot_then_marks_seeded() {
    let sink = Arc::new(RecordingSink::seeded(false));
    let ops = Arc::clone(&sink.ops);
    let marked = Arc::clone(&sink.marked);
    let harness = Harness::new(
        MockSource::new(vec![]).with_snapshot(vec![upsert(10), upsert(11)]),
        vec![(sink_name("primary"), sink)],
    );
    let events = Arc::clone(&harness.source.events);
    harness.run(Continuity::Resumed).await;

    assert_eq!(*events.lock().unwrap(), vec!["prepare", "keys users"]);
    assert_eq!(
        *ops.lock().unwrap(),
        vec!["upsert users 10".to_owned(), "upsert users 11".to_owned()]
    );
    assert_eq!(*marked.lock().unwrap(), vec!["users".to_owned()]);
}

#[tokio::test]
async fn a_seeded_sink_requests_nothing() {
    let sink = Arc::new(RecordingSink::seeded(true));
    let ops = Arc::clone(&sink.ops);
    let harness = Harness::new(
        MockSource::new(vec![]).with_snapshot(vec![upsert(10)]),
        vec![(sink_name("primary"), sink)],
    );
    let events = Arc::clone(&harness.source.events);
    harness.run(Continuity::Resumed).await;
    assert_eq!(*events.lock().unwrap(), vec!["prepare"]);
    assert!(ops.lock().unwrap().is_empty());
}

#[tokio::test]
async fn snapshots_go_only_to_the_requesting_lane() {
    let seeded = Arc::new(RecordingSink::seeded(true));
    let unseeded = Arc::new(RecordingSink::seeded(false));
    let seeded_ops = Arc::clone(&seeded.ops);
    let unseeded_ops = Arc::clone(&unseeded.ops);
    let harness = Harness::new(
        MockSource::new(vec![upsert(1)]).with_snapshot(vec![upsert(10)]),
        vec![(sink_name("warm"), seeded), (sink_name("cold"), unseeded)],
    );
    harness.run(Continuity::Resumed).await;

    assert_eq!(
        *seeded_ops.lock().unwrap(),
        vec!["upsert users 1".to_owned()],
        "the seeded sink sees live changes only"
    );
    let cold = unseeded_ops.lock().unwrap();
    assert!(cold.contains(&"upsert users 10".to_owned()), "{cold:?}");
    assert!(cold.contains(&"upsert users 1".to_owned()), "{cold:?}");
}

#[tokio::test]
async fn concurrent_requests_for_the_same_index_coalesce_into_one_snapshot() {
    let a = Arc::new(RecordingSink::seeded(false));
    let b = Arc::new(RecordingSink::seeded(false));
    let a_marked = Arc::clone(&a.marked);
    let b_marked = Arc::clone(&b.marked);
    let harness = Harness::new(
        MockSource::new(vec![]).with_snapshot(vec![upsert(10)]),
        vec![(sink_name("a"), a), (sink_name("b"), b)],
    );
    let events = Arc::clone(&harness.source.events);
    harness.run(Continuity::Resumed).await;

    assert_eq!(
        *events.lock().unwrap(),
        vec!["prepare", "keys users"],
        "two requests, one pass over the table"
    );
    assert_eq!(*a_marked.lock().unwrap(), vec!["users".to_owned()]);
    assert_eq!(*b_marked.lock().unwrap(), vec!["users".to_owned()]);
}

#[tokio::test(start_paused = true)]
async fn a_backfill_with_every_lane_asking_starts_without_waiting() {
    let sink = Arc::new(RecordingSink::seeded(false));
    let marked = Arc::clone(&sink.marked);
    let harness = Harness::new(
        MockSource::new(vec![]).with_snapshot(vec![upsert(10)]),
        vec![(sink_name("primary"), sink)],
    )
    .with_batch(BatchPolicy {
        max_changes: 256,
        max_delay: Duration::from_secs(60),
    });
    let started = tokio::time::Instant::now();
    harness.run(Continuity::Resumed).await;

    assert!(
        started.elapsed() < Duration::from_secs(60),
        "the snapshot waited {:?} although every lane had already asked",
        started.elapsed()
    );
    assert_eq!(*marked.lock().unwrap(), vec!["users".to_owned()]);
}

#[tokio::test(start_paused = true)]
async fn a_straggling_reindex_request_within_max_delay_joins_the_snapshot() {
    let a = Arc::new(RecordingSink::seeded(true));
    let b = Arc::new(RecordingSink::seeded(true));
    let a_marked = Arc::clone(&a.marked);
    let b_marked = Arc::clone(&b.marked);
    let stream = Arc::new(ChannelStream::over(
        64,
        [users()],
        [sink_name("a"), sink_name("b")],
    ));
    let progress = Arc::new(Progress::of([users()], [sink_name("a"), sink_name("b")]));
    let source = Arc::new(MockSource::new(vec![]).with_snapshot(vec![upsert(10)]));
    let events = Arc::clone(&source.events);
    let mut controls = Vec::new();
    let mut sink_tasks = Vec::new();
    for (name, sink) in [
        (sink_name("a"), a as Arc<dyn Sink>),
        (sink_name("b"), b as Arc<dyn Sink>),
    ] {
        let engine = SinkEngine::new(
            name,
            sink,
            Arc::clone(&stream) as Arc<dyn Stream>,
            vec![mapping()],
            Arc::clone(&progress),
        );
        engine.stage(Continuity::Resumed).await.unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<SinkControl>(1);
        controls.push(tx);
        sink_tasks.push(tokio::spawn(async move { engine.run(&mut rx).await }));
    }
    let reindex = || SinkControl::Reindex {
        indexes: vec![users()],
    };
    // `a` asks before the ingest engine starts (so the engine has a request to
    // serve); `b` asks a second later, inside the straggler window.
    controls[0].send(reindex()).await.unwrap();
    let ingest = IngestEngine::new(
        Arc::clone(&source) as Arc<dyn ChangeCapture>,
        Arc::new(MockDocuments::paging(&source)),
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![sink_name("a"), sink_name("b")],
        Arc::clone(&progress),
    )
    .with_batch(BatchPolicy {
        max_changes: 256,
        max_delay: Duration::from_secs(60),
    });
    let ingest_task = tokio::spawn(async move { ingest.run().await });
    tokio::time::sleep(Duration::from_secs(1)).await;
    controls[1].send(reindex()).await.unwrap();

    tokio::time::timeout(Duration::from_secs(5), async {
        while a_marked.lock().unwrap().is_empty() || b_marked.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    ingest_task.abort();
    for task in sink_tasks {
        task.abort();
    }

    assert_eq!(
        *events.lock().unwrap(),
        vec!["prepare", "keys users"],
        "the straggler joined the first request's snapshot"
    );
    assert_eq!(*a_marked.lock().unwrap(), vec!["users".to_owned()]);
    assert_eq!(*b_marked.lock().unwrap(), vec!["users".to_owned()]);
}

/// ADR 0012 stage 8a, slice 6b-1b: requests are gathered on a deadline
/// beside the live work, not inline. One sink asks for a reindex and the
/// other never does, so the snapshot waits out `max_delay` (60 s here); a
/// live change read meanwhile lands on both sinks at once. On `main` and 6a
/// it waited out the gathering.
#[tokio::test(start_paused = true)]
async fn coalescing_for_one_index_delays_no_live_change_of_it() {
    let a = Arc::new(RecordingSink::seeded(true));
    let b = Arc::new(RecordingSink::seeded(true));
    let (a_ops, b_ops) = (Arc::clone(&a.ops), Arc::clone(&b.ops));
    let a_marked = Arc::clone(&a.marked);
    let stream = Arc::new(ChannelStream::over(
        64,
        [users()],
        [sink_name("a"), sink_name("b")],
    ));
    let progress = Arc::new(Progress::of([users()], [sink_name("a"), sink_name("b")]));
    let (source, feed) = MockSource::fed();
    let source = Arc::new(source.with_snapshot(vec![upsert(10)]));
    let mut controls = Vec::new();
    let mut tasks = Vec::new();
    for (name, sink) in [
        (sink_name("a"), a as Arc<dyn Sink>),
        (sink_name("b"), b as Arc<dyn Sink>),
    ] {
        let engine = SinkEngine::new(
            name,
            sink,
            Arc::clone(&stream) as Arc<dyn Stream>,
            vec![mapping()],
            Arc::clone(&progress),
        );
        engine.stage(Continuity::Resumed).await.unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<SinkControl>(1);
        controls.push(tx);
        tasks.push(tokio::spawn(async move {
            let _ = engine.run(&mut rx).await;
        }));
    }
    controls[0]
        .send(SinkControl::Reindex {
            indexes: vec![users()],
        })
        .await
        .unwrap();
    let ingest = IngestEngine::new(
        Arc::clone(&source) as Arc<dyn ChangeCapture>,
        Arc::new(MockDocuments::paging(&source)),
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![sink_name("a"), sink_name("b")],
        Arc::clone(&progress),
    )
    .with_batch(BatchPolicy {
        max_changes: 256,
        max_delay: Duration::from_secs(60),
    });
    tasks.push(tokio::spawn(async move {
        ingest.run().await.unwrap();
    }));
    tokio::time::sleep(Duration::from_millis(10)).await;
    let sent = tokio::time::Instant::now();
    feed.send(upsert(1)).await.unwrap();
    let landed =
        |ops: &Arc<Mutex<Vec<String>>>| ops.lock().unwrap().contains(&"upsert users 1".to_owned());
    wait_for(|| landed(&a_ops) && landed(&b_ops)).await;
    assert!(
        sent.elapsed() < Duration::from_secs(1),
        "the live change waited {:?} behind the gathering",
        sent.elapsed()
    );
    assert!(
        a_marked.lock().unwrap().is_empty(),
        "the reindex still gathers"
    );
    for task in tasks {
        task.abort();
    }
}

/// ADR 0012 stage 8a, slice 6b-1b: the dispatcher confirms after the future
/// that registered, in the same poll or the next, not at the tick. Change 0
/// lands with no registration after it, so nothing confirms it until the
/// tick (a second); change 1 is routed half a second later, and that
/// registration confirms change 0 at once.
#[tokio::test(start_paused = true)]
async fn the_dispatcher_confirms_after_the_builder_that_registered() {
    let sink = Arc::new(RecordingSink::seeded(true));
    let stream = Arc::new(ChannelStream::over(64, [users()], [sink_name("primary")]));
    let progress = Arc::new(Progress::of([users()], [sink_name("primary")]));
    let (source, feed) = MockSource::fed();
    let source = Arc::new(source);
    let confirmed = Arc::clone(&source.confirmed);
    let engine = SinkEngine::new(
        sink_name("primary"),
        sink as Arc<dyn Sink>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![mapping()],
        Arc::clone(&progress),
    );
    engine.stage(Continuity::Resumed).await.unwrap();
    let (_control, mut rx) = tokio::sync::mpsc::channel::<SinkControl>(1);
    let sink_task = tokio::spawn(async move { engine.run(&mut rx).await });
    let ingest = IngestEngine::new(
        Arc::clone(&source) as Arc<dyn ChangeCapture>,
        Arc::new(MockDocuments::paging(&source)),
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![sink_name("primary")],
        Arc::clone(&progress),
    );
    let ingest_task = tokio::spawn(async move { ingest.run().await });
    let started = tokio::time::Instant::now();
    feed.send(upsert(1)).await.unwrap();
    wait_for(|| progress.landed() == source::cdc::Landed::Through(Position::new(0))).await;
    tokio::time::sleep_until(started + Duration::from_millis(500)).await;
    assert!(
        confirmed.lock().unwrap().is_empty(),
        "no registration since change 0 landed, and no tick yet"
    );
    feed.send(upsert(2)).await.unwrap();
    wait_for(|| !confirmed.lock().unwrap().is_empty()).await;
    assert!(
        started.elapsed() < Duration::from_millis(900),
        "confirmed at {:?}: by the tick, not by change 1's registration",
        started.elapsed()
    );
    assert_eq!(confirmed.lock().unwrap().first(), Some(&Position::new(0)));
    ingest_task.abort();
    sink_task.abort();
}

/// A request lane that publishes one request of its own the first time it
/// is asked whether it is empty: a request reaching the lane just as the
/// dispatcher looks, after the builder reported itself idle.
#[derive(Debug)]
struct LateRequest {
    inner: Arc<ChannelStream>,
    fired: Arc<AtomicBool>,
}

#[derive(Debug)]
struct LateConsumer {
    inner: Box<dyn stream::Consumer<stream::Request>>,
    producer: Box<dyn stream::Producer<stream::Request>>,
    fired: Arc<AtomicBool>,
}

#[async_trait]
impl stream::Consumer<stream::Request> for LateConsumer {
    async fn recv(&mut self) -> stream::Result<Option<stream::Delivery<stream::Request>>> {
        self.inner.recv().await
    }

    fn is_empty(&self) -> bool {
        if !self.fired.swap(true, Ordering::SeqCst) {
            let request = stream::Request::Backfill {
                index: users(),
                sink: sink_name("primary"),
                after: None,
                ticket: stream::Ticket::default(),
                from_empty: false,
            };
            let published = futures::FutureExt::now_or_never(self.producer.publish(request));
            assert!(published.is_some_and(|published| published.is_ok()));
        }
        self.inner.is_empty()
    }
}

impl Stream for LateRequest {
    fn lane(&self, key: &stream::LaneKey) -> stream::Result<stream::Lane> {
        self.inner.lane(key)
    }

    fn lanes(&self, sink: &SinkName) -> Vec<stream::LaneKey> {
        self.inner.lanes(sink)
    }

    fn requests(&self) -> stream::Result<stream::RequestLane> {
        let lane = self.inner.requests()?;
        Ok(stream::RequestLane {
            producer: lane.producer,
            consumer: Box::new(LateConsumer {
                inner: lane.consumer,
                producer: self.inner.requests()?.producer,
                fired: Arc::clone(&self.fired),
            }),
        })
    }

    fn is_idle(&self) -> bool {
        self.inner.is_idle()
    }
}

/// ADR 0012 stage 8a, slice 6b-1b review: the live stream ended and the
/// builder reported itself idle; a request reaches the lane as the
/// dispatcher looks, which forwards it and signals the end in one go. The
/// builder settles only while its inbox is empty too, so the request is
/// served ("a live stream that ends still drains queued requests"). Which
/// of the builder's arms wins is tokio's random pick, so it runs 40 times
/// (without the check about a third of the runs lose the request).
#[tokio::test(start_paused = true)]
async fn a_request_forwarded_after_the_builder_went_idle_is_served() {
    for _ in 0..40 {
        let inner = Arc::new(ChannelStream::over(64, [users()], [sink_name("primary")]));
        let fired = Arc::new(AtomicBool::new(false));
        let stream = Arc::new(LateRequest {
            inner: Arc::clone(&inner),
            fired: Arc::clone(&fired),
        });
        let progress = Arc::new(Progress::of([users()], [sink_name("primary")]));
        let (source, feed) = MockSource::fed();
        let source = Arc::new(source.with_snapshot(vec![upsert(10)]));
        drop(feed);
        let ingest = IngestEngine::new(
            Arc::clone(&source) as Arc<dyn ChangeCapture>,
            Arc::new(MockDocuments::paging(&source)),
            Arc::clone(&stream) as Arc<dyn Stream>,
            vec![sink_name("primary")],
            Arc::clone(&progress),
        );
        tokio::time::timeout(Duration::from_secs(30), ingest.run())
            .await
            .expect("the run ended")
            .unwrap();
        assert!(
            fired.load(Ordering::SeqCst),
            "the dispatcher looked at the lane"
        );
        let mut lane = inner
            .lane(&stream::LaneKey::new(users(), sink_name("primary")))
            .unwrap()
            .consumer;
        let mut completed = false;
        // Unconstrained: forty runs inline spend this task's cooperative
        // budget, and a budgeted `recv` would answer pending with items there.
        while let Some(Ok(Some(delivery))) =
            futures::FutureExt::now_or_never(tokio::task::unconstrained(lane.recv()))
        {
            completed |= matches!(delivery.item(), stream::LaneItem::SnapshotComplete { .. });
            let (_, handle) = delivery.into_parts();
            handle.ack().await.unwrap();
        }
        assert!(
            completed,
            "the request forwarded after the idle report was served"
        );
    }
}

#[tokio::test]
async fn fresh_source_rebuilds_seeded_indexes_before_prepare_then_snapshots() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::new(RecordingSink::seeded(true).with_events(&events));
    let reindexed = Arc::clone(&sink.reindexed);
    let marked = Arc::clone(&sink.marked);
    let mut source = MockSource::new(vec![])
        .with_snapshot(vec![upsert(1)])
        .with_continuity(Continuity::Fresh);
    source.events = Arc::clone(&events);
    let harness = Harness::new(source, vec![(sink_name("primary"), sink)]);
    harness.run(Continuity::Fresh).await;

    assert_eq!(*reindexed.lock().unwrap(), vec!["users".to_owned()]);
    assert_eq!(
        *events.lock().unwrap(),
        vec!["reindex users", "prepare", "keys users"],
        "stage the rebuild, then establish the resume point, then snapshot"
    );
    assert_eq!(*marked.lock().unwrap(), vec!["users".to_owned()]);
}

#[tokio::test]
async fn fresh_source_leaves_an_unseeded_index_to_the_normal_backfill() {
    let sink = Arc::new(RecordingSink::seeded(false));
    let reindexed = Arc::clone(&sink.reindexed);
    let marked = Arc::clone(&sink.marked);
    let harness = Harness::new(
        MockSource::new(vec![])
            .with_snapshot(vec![upsert(1)])
            .with_continuity(Continuity::Fresh),
        vec![(sink_name("primary"), sink)],
    );
    harness.run(Continuity::Fresh).await;
    assert!(reindexed.lock().unwrap().is_empty());
    assert_eq!(*marked.lock().unwrap(), vec!["users".to_owned()]);
}

#[tokio::test]
async fn skip_backfill_with_a_fresh_source_stages_nothing() {
    let sink = Arc::new(RecordingSink::seeded(true));
    let reindexed = Arc::clone(&sink.reindexed);
    let ops = Arc::clone(&sink.ops);
    let harness = Harness::new(
        MockSource::new(vec![])
            .with_snapshot(vec![upsert(1)])
            .with_continuity(Continuity::Fresh),
        vec![(sink_name("primary"), sink)],
    )
    .map_sinks(|engine| engine.skip_backfill(true));
    let events = Arc::clone(&harness.source.events);
    harness.run(Continuity::Fresh).await;
    assert!(reindexed.lock().unwrap().is_empty());
    assert!(ops.lock().unwrap().is_empty());
    assert_eq!(*events.lock().unwrap(), vec!["prepare"]);
}

#[tokio::test]
async fn backfill_false_makes_a_stateless_sink_live_only() {
    let sink = Arc::new(RecordingSink::seeded(false));
    let ops = Arc::clone(&sink.ops);
    let marked = Arc::clone(&sink.marked);
    let harness = Harness::new(
        MockSource::new(vec![upsert(1)]).with_snapshot(vec![upsert(10)]),
        vec![(sink_name("audit"), sink)],
    )
    .map_sinks(|engine| engine.with_options(SinkOptions { backfill: false }));
    let events = Arc::clone(&harness.source.events);
    harness.run(Continuity::Resumed).await;
    assert_eq!(
        *events.lock().unwrap(),
        vec!["prepare"],
        "no snapshot requested"
    );
    assert_eq!(*ops.lock().unwrap(), vec!["upsert users 1".to_owned()]);
    assert!(marked.lock().unwrap().is_empty());
}

/// A sink whose first flush fails, then stores durably; the store survives
/// across sink instances so a redelivered batch can be checked for duplicates.
#[derive(Debug)]
struct CrashSink {
    store: Arc<Mutex<BTreeMap<String, Op>>>,
    staging: Mutex<Vec<(String, Op)>>,
    fail_next_flush: AtomicBool,
}

#[async_trait]
impl Sink for CrashSink {
    async fn write(&self, envelopes: &[Envelope], _caught_up: bool) -> sink::Result<WriteReport> {
        for envelope in envelopes {
            self.staging.lock().unwrap().push((
                format!("{}/{}", envelope.index.as_ref(), envelope.id),
                envelope.op,
            ));
        }
        if self.fail_next_flush.swap(false, Ordering::SeqCst) {
            self.staging.lock().unwrap().clear();
            return Err(sink::SinkError::Write(
                "simulated crash before flush completed".to_owned(),
            ));
        }
        let mut store = self.store.lock().unwrap();
        for (key, op) in self.staging.lock().unwrap().drain(..) {
            store.insert(key, op);
        }
        Ok(WriteReport::clean())
    }

    async fn is_seeded(&self, _: &IndexName) -> sink::Result<bool> {
        Ok(true)
    }
}

#[tokio::test]
async fn redelivers_the_unacked_batch_to_a_restarted_sink_engine() {
    let store: Arc<Mutex<BTreeMap<String, Op>>> = Arc::new(Mutex::new(BTreeMap::new()));
    let crashing = Arc::new(CrashSink {
        store: Arc::clone(&store),
        staging: Mutex::new(Vec::new()),
        fail_next_flush: AtomicBool::new(true),
    });
    let harness = Harness::new(
        MockSource::new(vec![upsert(1), upsert(3)]),
        vec![(sink_name("primary"), Arc::clone(&crashing) as Arc<dyn Sink>)],
    )
    .with_batch(BatchPolicy {
        max_changes: 256,
        max_delay: Duration::from_secs(5),
    });
    let stream = Arc::clone(&harness.stream);
    let progress = Arc::clone(&harness.progress);
    let source = Arc::clone(&harness.source);
    let outcomes = harness.run(Continuity::Resumed).await;

    assert!(
        outcomes[0].is_err(),
        "the crashing flush stops the sink engine"
    );
    assert!(store.lock().unwrap().is_empty());
    assert_eq!(
        covered(&progress),
        None,
        "nothing acknowledged, nothing confirmed"
    );
    assert!(source.confirmed.lock().unwrap().is_empty());

    // The daemon restarts the sink engine over the same lane: the batch it
    // left unacknowledged is redelivered and lands exactly once.
    let restarted = SinkEngine::new(
        sink_name("primary"),
        Arc::clone(&crashing) as Arc<dyn Sink>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![mapping()],
        Arc::clone(&progress),
    );
    let (_tx, mut rx) = tokio::sync::mpsc::channel::<SinkControl>(1);
    let task = tokio::spawn(async move { restarted.run(&mut rx).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !stream.is_idle() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    task.abort();
    assert_eq!(
        store.lock().unwrap().keys().cloned().collect::<Vec<_>>(),
        vec!["users/1".to_owned(), "users/3".to_owned()]
    );
    assert_eq!(covered(&progress), Some(Position::new(1)));
}

#[tokio::test]
async fn caught_up_is_false_while_a_backlog_drains_then_true_on_the_last_batch() {
    let sink = Arc::new(RecordingSink::seeded(true));
    let flushes = Arc::clone(&sink.flushes);
    let harness = Harness::new(
        MockSource::new(vec![upsert(1), upsert(2), upsert(3)]),
        vec![(sink_name("primary"), sink)],
    )
    .with_batch(BatchPolicy {
        max_changes: 1,
        max_delay: Duration::from_millis(5),
    });
    harness.run(Continuity::Resumed).await;
    let flushes = flushes.lock().unwrap();
    assert_eq!(flushes.len(), 3);
    assert!(flushes.last().unwrap().1, "the final flush is caught up");
}

/// A sink that rejects every document at the item level; the flush succeeds.
#[derive(Debug, Default)]
struct RejectingSink {
    staged: Mutex<Vec<(String, String)>>,
}

#[async_trait]
impl Sink for RejectingSink {
    async fn write(&self, envelopes: &[Envelope], _caught_up: bool) -> sink::Result<WriteReport> {
        for envelope in envelopes {
            self.staged
                .lock()
                .unwrap()
                .push((envelope.index.as_ref().to_owned(), envelope.id.clone()));
        }
        let rejected: Vec<_> = self
            .staged
            .lock()
            .unwrap()
            .drain(..)
            .map(|(index, id)| sink::RejectedDocument {
                index,
                id,
                reason: "simulated item-level rejection".to_owned(),
            })
            .collect();
        Ok(WriteReport::clean().rejecting(rejected))
    }

    async fn is_seeded(&self, _: &IndexName) -> sink::Result<bool> {
        Ok(true)
    }
}

#[derive(Debug, Default)]
struct QuarantineObserver {
    quarantined: Mutex<Vec<(String, String, String)>>,
}

impl Observer for QuarantineObserver {
    fn on_document_quarantined(&self, sink: &SinkName, index: &str, id: &str, _reason: &str) {
        self.quarantined
            .lock()
            .unwrap()
            .push((sink.to_string(), index.to_owned(), id.to_owned()));
    }
}

#[test]
fn failure_policies_resolve_override_then_default() {
    let policies =
        FailurePolicies::new(FailurePolicy::Stop).with_override("analytics", FailurePolicy::Skip);
    assert_eq!(policies.resolve("analytics"), FailurePolicy::Skip);
    assert_eq!(policies.resolve("users"), FailurePolicy::Stop);
}

#[tokio::test]
async fn skip_policy_quarantines_rejected_documents_and_acks_the_batch() {
    let observer = Arc::new(QuarantineObserver::default());
    let harness = Harness::new(
        MockSource::new(vec![upsert(1), upsert(3)]),
        vec![(sink_name("primary"), Arc::new(RejectingSink::default()))],
    )
    .with_batch(BatchPolicy {
        max_changes: 256,
        max_delay: Duration::from_secs(5),
    });
    let observer_dyn: Arc<dyn Observer> = Arc::clone(&observer) as Arc<dyn Observer>;
    let harness = harness.map_sinks(move |engine| {
        engine
            .with_observer(Arc::clone(&observer_dyn))
            .with_failure_policies(FailurePolicies::new(FailurePolicy::Skip))
    });
    let progress = Arc::clone(&harness.progress);
    let outcomes = harness.run(Continuity::Resumed).await;
    assert!(outcomes[0].is_ok());
    let quarantined = observer.quarantined.lock().unwrap();
    assert_eq!(quarantined.len(), 2);
    assert!(
        quarantined
            .iter()
            .all(|(sink, index, _)| sink == "primary" && index == "users")
    );
    assert_eq!(
        covered(&progress),
        Some(Position::new(1)),
        "the batch is acked despite rejections"
    );
}

/// Records each lane's health as it changes.
#[derive(Debug, Default)]
struct HealthObserver(Mutex<Vec<(String, &'static str)>>);

impl Observer for HealthObserver {
    fn on_lane_health(&self, lane: &stream::LaneKey, health: &crate::LaneHealth) {
        self.0
            .lock()
            .unwrap()
            .push((lane.index.to_string(), health.kind()));
    }
}

/// A rejection under `stop` parks the lane with the batch unacknowledged; the
/// run goes on (ADR 0012 stage 9).
#[tokio::test(start_paused = true)]
async fn stop_policy_parks_the_lane_and_leaves_the_batch_unacked() {
    let observer = Arc::new(HealthObserver::default());
    let watching = Arc::clone(&observer) as Arc<dyn Observer>;
    let harness = Harness::new(
        MockSource::new(vec![upsert(1)]),
        vec![(sink_name("primary"), Arc::new(RejectingSink::default()))],
    )
    .map_sinks(move |engine| engine.with_observer(Arc::clone(&watching)));
    let progress = Arc::clone(&harness.progress);
    let outcomes = harness.run(Continuity::Resumed).await;
    assert!(outcomes[0].is_ok(), "the run went on: {:?}", outcomes[0]);
    assert_eq!(covered(&progress), None, "nothing acked while parked");
    let mut kinds = observer.0.lock().unwrap().clone();
    kinds.dedup();
    assert_eq!(
        kinds,
        [("users".to_owned(), "refused")],
        "parked, then probed"
    );
}

#[tokio::test(start_paused = true)]
async fn per_index_stop_override_parks_even_when_global_is_skip() {
    let observer = Arc::new(HealthObserver::default());
    let watching = Arc::clone(&observer) as Arc<dyn Observer>;
    let harness = Harness::new(
        MockSource::new(vec![upsert(1)]),
        vec![(sink_name("primary"), Arc::new(RejectingSink::default()))],
    )
    .map_sinks(move |engine| {
        engine
            .with_observer(Arc::clone(&watching))
            .with_failure_policies(
                FailurePolicies::new(FailurePolicy::Skip)
                    .with_override("users", FailurePolicy::Stop),
            )
    });
    let progress = Arc::clone(&harness.progress);
    harness.run(Continuity::Resumed).await;
    assert_eq!(covered(&progress), None);
    let mut kinds = observer.0.lock().unwrap().clone();
    kinds.dedup();
    assert_eq!(
        kinds,
        [("users".to_owned(), "refused")],
        "parked, then probed"
    );
}

#[tokio::test]
async fn reindex_control_stages_and_requests_a_snapshot_without_restarting() {
    let sink = Arc::new(RecordingSink::seeded(true));
    let reindexed = Arc::clone(&sink.reindexed);
    let marked = Arc::clone(&sink.marked);
    let ops = Arc::clone(&sink.ops);
    let stream = Arc::new(ChannelStream::over(64, [users()], [sink_name("primary")]));
    let progress = Arc::new(Progress::of([users()], [sink_name("primary")]));
    let source = Arc::new(MockSource::new(vec![]).with_snapshot(vec![upsert(10)]));
    let documents = Arc::new(MockDocuments::paging(&source));
    let engine = SinkEngine::new(
        sink_name("primary"),
        sink,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![mapping()],
        Arc::clone(&progress),
    );
    engine.stage(Continuity::Resumed).await.unwrap();
    let (control, mut rx) = tokio::sync::mpsc::channel::<SinkControl>(1);
    let sink_task = tokio::spawn(async move { engine.run(&mut rx).await });

    control
        .send(SinkControl::Reindex {
            indexes: vec![users()],
        })
        .await
        .unwrap();
    // A request is now on the request lane; the ingest engine serves it.
    let ingest = IngestEngine::new(
        Arc::clone(&source) as Arc<dyn ChangeCapture>,
        documents,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![sink_name("primary")],
        Arc::clone(&progress),
    );
    let ingest_task = tokio::spawn(async move { ingest.run().await });
    tokio::time::timeout(Duration::from_secs(5), async {
        while marked.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    ingest_task.abort();
    sink_task.abort();

    assert_eq!(*reindexed.lock().unwrap(), vec!["users".to_owned()]);
    assert_eq!(*ops.lock().unwrap(), vec!["upsert users 10".to_owned()]);
    assert_eq!(*marked.lock().unwrap(), vec!["users".to_owned()]);
    let _: HashMap<String, String> = HashMap::new();
}

/// Records the observer events a run emits, so a test can assert the engines
/// report their lifecycle and per-batch progress with the sink dimension.
#[derive(Debug, Default)]
struct RecordingObserver {
    events: Mutex<Vec<String>>,
}

impl Observer for RecordingObserver {
    fn on_live_started(&self) {
        self.events.lock().unwrap().push("live".to_owned());
    }

    fn on_stage(&self, timing: crate::StageTiming<'_>) {
        let mut event = format!("stage {}", timing.stage.as_str());
        if let Some(work) = timing.work {
            event.push_str(&format!(" {}", work.as_str()));
        }
        if let Some(sink) = timing.sink {
            event.push_str(&format!(" {sink}"));
        }
        self.events.lock().unwrap().push(event);
    }

    fn on_startup_step(&self, step: crate::StartupStep, sink: Option<&SinkName>, _: Duration) {
        let mut event = format!("startup {}", step.as_str());
        if let Some(sink) = sink {
            event.push_str(&format!(" {sink}"));
        }
        self.events.lock().unwrap().push(event);
    }

    fn on_batch_built(&self, stats: BuildStats) {
        self.events
            .lock()
            .unwrap()
            .push(format!("built {}", stats.documents));
    }

    fn on_sink_started(&self, sink: &SinkName, _: &crate::SinkStaging) {
        self.events
            .lock()
            .unwrap()
            .push(format!("sink started {sink}"));
    }

    fn on_batch_committed(&self, sink: &SinkName, stats: CommitStats) {
        self.events
            .lock()
            .unwrap()
            .push(format!("committed {sink} {}", stats.envelopes));
    }
}

#[tokio::test]
async fn reports_lifecycle_and_progress_to_the_observer() {
    let observer = Arc::new(RecordingObserver::default());
    let observer_dyn: Arc<dyn Observer> = Arc::clone(&observer) as Arc<dyn Observer>;
    let mut harness = Harness::new(
        MockSource::new(vec![upsert(1), upsert(2)]),
        vec![(sink_name("primary"), Arc::new(RecordingSink::seeded(true)))],
    )
    .with_batch(BatchPolicy {
        max_changes: 256,
        max_delay: Duration::from_secs(5),
    });
    harness.ingest = harness.ingest.with_observer(Arc::clone(&observer_dyn));
    let harness = harness.map_sinks(move |engine| engine.with_observer(Arc::clone(&observer_dyn)));
    harness.run(Continuity::Resumed).await;
    // The confirm tick's first tick is immediate and races the reader's
    // first run to the builder: it may close an idle wait of its own
    // before the first run or after its batch. So the ingest side's idle
    // waits are checked apart: one comes before the first resolve; the
    // rest of the events are `main`'s, in `main`'s order.
    let events = observer.events.lock().unwrap().clone();
    let at = |name: &str| events.iter().position(|event| event == name);
    let (first_resolve, publish) = (at("stage resolve live"), at("stage publish live"));
    let idles: Vec<usize> = events
        .iter()
        .enumerate()
        .filter(|(_, event)| *event == "stage idle")
        .map(|(position, _)| position)
        .collect();
    assert!(
        idles
            .first()
            .is_some_and(|first| Some(*first) < first_resolve),
        "an idle wait before the first resolve: {events:?}"
    );
    assert!(
        idles.len() <= 2
            && idles
                .iter()
                .all(|idle| Some(*idle) < first_resolve || Some(*idle) > publish),
        "at most the wait before the run and the tick's: {events:?}"
    );
    let events: Vec<String> = events
        .into_iter()
        .filter(|event| event != "stage idle")
        .collect();
    assert_eq!(
        events,
        [
            "startup stage primary",
            "sink started primary",
            "startup prepare",
            "startup open_live",
            "live",
            "stage resolve live",
            "stage build live",
            "stage lane_wait live primary",
            "stage publish live",
            "built 2",
            "stage idle primary",
            "stage write live primary",
            "committed primary 2",
        ]
        .map(str::to_owned)
    );
}

/// A sink whose flushes report a scripted visibility, one per flush.
#[derive(Debug)]
struct ScriptedVisibility {
    script: Mutex<std::collections::VecDeque<sink::Visibility>>,
}

impl ScriptedVisibility {
    fn new(script: impl IntoIterator<Item = sink::Visibility>) -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::new(script.into_iter().collect()),
        })
    }
}

#[async_trait]
impl Sink for ScriptedVisibility {
    async fn write(&self, _envelopes: &[Envelope], _caught_up: bool) -> sink::Result<WriteReport> {
        let visibility = self.script.lock().unwrap().pop_front().unwrap_or_default();
        Ok(WriteReport::clean().visible(visibility))
    }

    async fn is_seeded(&self, _: &IndexName) -> sink::Result<bool> {
        Ok(true)
    }
}

/// Records the two fence levels a sink engine reports.
#[derive(Debug, Default)]
struct PositionObserver {
    events: Mutex<Vec<String>>,
    /// The searchable positions with their lane's index.
    searchable: Mutex<Vec<(IndexName, u64)>>,
    /// The backfill writes each staging reported.
    backfill_writes: Mutex<Vec<(usize, crate::BackfillWritesSource)>>,
    /// The backfill writes in use, at each report.
    backfill_in_use: Mutex<Vec<usize>>,
    /// The backfill write size each staging reported.
    backfill_bulks: Mutex<Vec<crate::BackfillBulk>>,
}

impl PositionObserver {
    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }
    fn forget(&self) {
        self.events.lock().unwrap().clear();
        self.searchable.lock().unwrap().clear();
    }

    fn backfill_writes(&self) -> Vec<(usize, crate::BackfillWritesSource)> {
        self.backfill_writes.lock().unwrap().clone()
    }

    fn backfill_in_use(&self) -> Vec<usize> {
        self.backfill_in_use.lock().unwrap().clone()
    }

    fn backfill_bulks(&self) -> Vec<crate::BackfillBulk> {
        self.backfill_bulks.lock().unwrap().clone()
    }

    /// The positions reported searchable on `index`'s lane.
    fn searchable_on(&self, index: &IndexName) -> Vec<u64> {
        self.searchable
            .lock()
            .unwrap()
            .iter()
            .filter(|(at, _)| at == index)
            .map(|(_, seq)| *seq)
            .collect()
    }
}

impl Observer for PositionObserver {
    fn on_backfill_writes(&self, _: &SinkName, writes: crate::BackfillWrites) {
        self.backfill_writes
            .lock()
            .unwrap()
            .push((writes.limit, writes.source));
        self.backfill_in_use.lock().unwrap().push(writes.in_use);
    }

    fn on_backfill_bulk(&self, _: &SinkName, bulk: crate::BackfillBulk) {
        self.backfill_bulks.lock().unwrap().push(bulk);
    }

    fn on_position_applied(&self, lane: &stream::LaneKey, position: Position) {
        self.events
            .lock()
            .unwrap()
            .push(format!("applied {} {}", lane.sink, position.seq));
    }

    fn on_position_searchable(&self, lane: &stream::LaneKey, position: Position) {
        self.searchable
            .lock()
            .unwrap()
            .push((lane.index.clone(), position.seq));
        self.events
            .lock()
            .unwrap()
            .push(format!("searchable {} {}", lane.sink, position.seq));
    }
}

/// A sink engine over `sink` with a [`PositionObserver`], and the producing end
/// of its lane, so a test publishes batches by hand.
struct PositionRig {
    observer: Arc<PositionObserver>,
    lane: Box<dyn stream::Producer<stream::LaneItem>>,
    engine: tokio::task::JoinHandle<Result<()>>,
    _control: tokio::sync::mpsc::Sender<SinkControl>,
}

impl PositionRig {
    fn start(sink: Arc<dyn Sink>) -> Self {
        let name = sink_name("primary");
        let stream: Arc<dyn Stream> = Arc::new(ChannelStream::over(64, [users()], [name.clone()]));
        let observer = Arc::new(PositionObserver::default());
        let engine = SinkEngine::new(
            name.clone(),
            sink,
            Arc::clone(&stream),
            vec![mapping()],
            Arc::new(Progress::of([users()], [name.clone()])),
        )
        .with_observer(Arc::clone(&observer) as Arc<dyn Observer>);
        let lane = stream
            .lane(&stream::LaneKey::new(users(), name.clone()))
            .unwrap()
            .producer;
        let (control, mut rx) = tokio::sync::mpsc::channel::<SinkControl>(1);
        Self {
            observer,
            lane,
            engine: tokio::spawn(async move { engine.run(&mut rx).await }),
            _control: control,
        }
    }

    async fn publish(&self, position: Option<u64>) {
        self.lane
            .publish(stream::LaneItem::Batch(stream::Batch {
                key: position.map(stream::ItemKey::new),
                position: position.map(Position::new),
                envelopes: Vec::new().into(),
                hold: Default::default(),
                walked: None,
                ticket: None,
                ..Default::default()
            }))
            .await
            .unwrap();
    }

    /// Let the engine work through what is published without moving the
    /// (paused) clock.
    async fn settle(&self) {
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
    }
}

impl Drop for PositionRig {
    fn drop(&mut self) {
        self.engine.abort();
    }
}

#[tokio::test(start_paused = true)]
async fn an_immediately_visible_flush_is_applied_then_searchable() {
    let rig = PositionRig::start(ScriptedVisibility::new([]));
    rig.publish(Some(7)).await;
    rig.settle().await;
    assert_eq!(
        rig.observer.events(),
        vec!["applied primary 7", "searchable primary 7"]
    );
}

#[tokio::test(start_paused = true)]
async fn a_position_becomes_searchable_when_its_refresh_interval_passes() {
    use sink::Visibility::Within;
    let within = Within(Duration::from_secs(10));
    let rig = PositionRig::start(ScriptedVisibility::new([within, within, within]));
    rig.publish(Some(1)).await;
    rig.publish(Some(2)).await;
    rig.settle().await;
    assert_eq!(
        rig.observer.events(),
        vec!["applied primary 1", "applied primary 2"],
        "no write, the idle caught-up one included, made them searchable"
    );

    tokio::time::sleep(Duration::from_secs(9)).await;
    rig.settle().await;
    assert_eq!(rig.observer.events().len(), 2);

    tokio::time::sleep(Duration::from_secs(2)).await;
    rig.settle().await;
    assert_eq!(
        rig.observer.events().last().map(String::as_str),
        Some("searchable primary 2"),
        "one report covers both once the older one is due"
    );
}

#[tokio::test(start_paused = true)]
async fn a_deferred_position_waits_for_a_caught_up_immediate_write() {
    use sink::Visibility::{Deferred, Immediate};
    let rig = PositionRig::start(ScriptedVisibility::new([
        Deferred, Deferred, Deferred, Immediate,
    ]));
    rig.publish(Some(1)).await;
    rig.publish(Some(2)).await;
    rig.settle().await;
    tokio::time::sleep(Duration::from_secs(3600)).await;
    rig.settle().await;
    assert_eq!(
        rig.observer.events(),
        vec!["applied primary 1", "applied primary 2"],
        "the idle caught-up write couldn't refresh, and no amount of time makes a deferred \
         position searchable"
    );

    rig.publish(Some(3)).await;
    rig.settle().await;
    assert_eq!(
        rig.observer.events().last().map(String::as_str),
        Some("searchable primary 3")
    );
}

/// A snapshot batch is never caught up, so its write releases no deferred
/// position, whatever it reports; the lane's empty caught-up write after it
/// does.
#[tokio::test(start_paused = true)]
async fn a_snapshot_flush_releases_no_deferred_position_itself() {
    use sink::Visibility::{Deferred, Immediate};
    let rig = PositionRig::start(ScriptedVisibility::new([Deferred, Immediate, Deferred]));
    rig.publish(Some(4)).await;
    rig.publish(None).await;
    rig.settle().await;
    assert_eq!(
        rig.observer.events(),
        vec!["applied primary 4"],
        "the snapshot write covered nothing, and the empty caught-up write after it couldn't \
         refresh"
    );

    let rig = PositionRig::start(ScriptedVisibility::new([Deferred, Immediate, Immediate]));
    rig.publish(Some(4)).await;
    rig.publish(None).await;
    rig.settle().await;
    assert_eq!(
        rig.observer.events(),
        vec!["applied primary 4", "searchable primary 4"],
        "the empty caught-up write the snapshot batch left the lane owed"
    );
}

#[derive(Debug, Default)]
struct FailedObserver {
    failed: Mutex<Vec<(String, String, String)>>,
}

impl Observer for FailedObserver {
    fn on_document_failed(
        &self,
        index: &IndexName,
        id: &str,
        failure: &source::document::BuildFailure,
        policy: FailurePolicy,
    ) {
        assert_eq!(policy, FailurePolicy::Skip);
        self.failed
            .lock()
            .unwrap()
            .push((index.to_string(), id.to_owned(), failure.field.clone()));
    }
}

#[tokio::test]
async fn skip_policy_leaves_a_failed_document_out_and_keeps_going() {
    let sink = Arc::new(RecordingSink::seeded(true));
    let ops = Arc::clone(&sink.ops);
    let observer = Arc::new(FailedObserver::default());
    let observer_dyn = Arc::clone(&observer) as Arc<dyn Observer>;
    let harness = Harness::new(
        MockSource::new(vec![upsert(1), upsert(2), upsert(3)]),
        vec![(sink_name("primary"), sink)],
    )
    .map_ingest(|engine| {
        engine
            .with_observer(observer_dyn)
            .with_failure_policies(FailurePolicies::new(FailurePolicy::Skip))
    });
    harness.documents.failing.lock().unwrap().push(2);
    let source = Arc::clone(&harness.source);
    harness.run(Continuity::Resumed).await;

    let recorded = ops.lock().unwrap();
    assert_eq!(
        recorded.as_slice(),
        ["upsert users 1", "upsert users 3"],
        "the failed document is published to no sink"
    );
    assert_eq!(
        observer.failed.lock().unwrap().as_slice(),
        [("users".to_owned(), "2".to_owned(), "label".to_owned())]
    );
    assert_eq!(
        source.confirmed.lock().unwrap().last(),
        Some(&Position::new(2)),
        "a skipped document does not hold the slot back"
    );
}

#[tokio::test]
async fn stop_policy_fails_the_ingest_engine_on_a_failed_document() {
    let sink = Arc::new(RecordingSink::seeded(true));
    let ops = Arc::clone(&sink.ops);
    let harness = Harness::new(
        MockSource::new(vec![upsert(1), upsert(2)]),
        vec![(sink_name("primary"), sink)],
    )
    .with_batch(BatchPolicy {
        max_changes: 256,
        max_delay: Duration::from_secs(5),
    });
    harness.documents.failing.lock().unwrap().push(2);
    for sink in &harness.sinks {
        sink.stage(Continuity::Resumed).await.unwrap();
    }
    let outcome = harness.ingest.run().await;
    let Err(EngineError::DocumentFailed { index, id, failure }) = outcome else {
        panic!("expected DocumentFailed, got {outcome:?}");
    };
    assert_eq!((index.as_str(), id.as_str()), ("users", "2"));
    assert_eq!(failure.field, "label");
    assert!(
        ops.lock().unwrap().is_empty(),
        "nothing in the failing batch is published"
    );
    assert!(harness.source.confirmed.lock().unwrap().is_empty());
}

mod builders;
mod busy;
mod concurrent;
mod detach;
mod gone;
mod keys;
mod lanes;
mod merge;
mod parking;
mod pending;
mod records;
mod refresh;
mod resume;
mod roots;
mod seeding;
mod small;
mod snapshot;
mod spikes;
mod staging;
mod stop;
mod tasks;
mod timings;
mod wait;

/// Wait (up to five seconds) until `condition` holds.
async fn wait_for(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

/// Logs the rebuild events into the sink's own event list, so their order
/// against `Sink::reindex` shows.
#[derive(Debug)]
struct RebuildEvents(Arc<Mutex<Vec<String>>>);

impl Observer for RebuildEvents {
    fn on_index_rebuilding(&self, _: &SinkName, index: &IndexName) {
        self.0.lock().unwrap().push(format!("rebuilding {index}"));
    }

    fn on_backfill_requested(&self, _: &SinkName, indexes: &[IndexName]) {
        for index in indexes {
            self.0.lock().unwrap().push(format!("requested {index}"));
        }
    }

    fn on_index_seeded(&self, _: &SinkName, index: &IndexName) {
        self.0.lock().unwrap().push(format!("seeded {index}"));
    }
}

/// A fence stops vouching for an index before its writes move to a new
/// generation (#379): the rebuilding event comes before `Sink::reindex`, on a
/// `Fresh` start and on an on-demand reindex alike.
#[tokio::test]
async fn an_index_is_announced_rebuilding_before_the_sink_moves_its_writes() {
    let engine = |events: &Arc<Mutex<Vec<String>>>, stream: &Arc<ChannelStream>| {
        let sink = Arc::new(RecordingSink::seeded(true).with_events(events));
        let marked = Arc::clone(&sink.marked);
        let engine = SinkEngine::new(
            sink_name("primary"),
            sink,
            Arc::clone(stream) as Arc<dyn Stream>,
            vec![mapping()],
            Arc::new(Progress::of([users()], [sink_name("primary")])),
        )
        .with_observer(Arc::new(RebuildEvents(Arc::clone(events))));
        (engine, marked)
    };

    let events = Arc::new(Mutex::new(Vec::new()));
    let stream = Arc::new(ChannelStream::over(64, [users()], [sink_name("primary")]));
    let (fresh, _) = engine(&events, &stream);
    fresh.stage(Continuity::Fresh).await.unwrap();
    assert_eq!(
        *events.lock().unwrap(),
        ["rebuilding users", "reindex users", "requested users"]
    );

    let events = Arc::new(Mutex::new(Vec::new()));
    let stream = Arc::new(ChannelStream::over(64, [users()], [sink_name("primary")]));
    let progress = Arc::new(Progress::of([users()], [sink_name("primary")]));
    let (resumed, marked) = engine(&events, &stream);
    resumed.stage(Continuity::Resumed).await.unwrap();
    let (control, mut rx) = tokio::sync::mpsc::channel::<SinkControl>(1);
    let sink_task = tokio::spawn(async move { resumed.run(&mut rx).await });
    control
        .send(SinkControl::Reindex {
            indexes: vec![users()],
        })
        .await
        .unwrap();
    let source = Arc::new(MockSource::new(vec![]).with_snapshot(vec![upsert(10)]));
    let ingest = IngestEngine::new(
        Arc::clone(&source) as Arc<dyn ChangeCapture>,
        Arc::new(MockDocuments::paging(&source)),
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![sink_name("primary")],
        progress,
    );
    let ingest_task = tokio::spawn(async move { ingest.run().await });
    wait_for(|| !marked.lock().unwrap().is_empty()).await;
    ingest_task.abort();
    sink_task.abort();
    assert_eq!(
        *events.lock().unwrap(),
        [
            "rebuilding users",
            "reindex users",
            "requested users",
            "seeded users"
        ]
    );
}

/// Final review, finding 4: a process that starts in the middle of a rebuild
/// (the sink still serves an older copy while it writes a new one) announces
/// the index as rebuilding before its backfill request, so a fence vouches for
/// nothing there and says `rebuilding`, not `backfilling`.
#[tokio::test]
async fn a_start_in_the_middle_of_a_rebuild_announces_it() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = RecordingSink::seeded(false).with_events(&events);
    sink.rebuilding.store(true, Ordering::SeqCst);
    let stream = Arc::new(ChannelStream::over(64, [users()], [sink_name("primary")]));
    let engine = SinkEngine::new(
        sink_name("primary"),
        Arc::new(sink),
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![mapping()],
        Arc::new(Progress::of([users()], [sink_name("primary")])),
    )
    .with_observer(Arc::new(RebuildEvents(Arc::clone(&events))));
    engine.stage(Continuity::Resumed).await.unwrap();
    assert_eq!(
        *events.lock().unwrap(),
        ["rebuilding users", "requested users"]
    );

    let events = Arc::new(Mutex::new(Vec::new()));
    let stream = Arc::new(ChannelStream::over(64, [users()], [sink_name("primary")]));
    let first_seed = SinkEngine::new(
        sink_name("primary"),
        Arc::new(RecordingSink::seeded(false).with_events(&events)),
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![mapping()],
        Arc::new(Progress::of([users()], [sink_name("primary")])),
    )
    .with_observer(Arc::new(RebuildEvents(Arc::clone(&events))));
    first_seed.stage(Continuity::Resumed).await.unwrap();
    assert_eq!(*events.lock().unwrap(), ["requested users"], "a first seed");
}

/// Issue #493: a sink that asks for no backfill (`backfill = false`, or
/// `--skip-backfill`) staged in the middle of a rebuild writes into a copy
/// reads don't see, so the fence must hear the index is rebuilding: at the
/// first staging, at a restage after a target went missing, and at an
/// ensure again after a staging left the index out.
#[tokio::test]
async fn a_sink_that_asks_no_backfill_still_announces_a_rebuild_it_starts_in() {
    let engine = |events: &Arc<Mutex<Vec<String>>>, backfill: bool, skip: bool| {
        let sink = RecordingSink::seeded(false).with_events(events);
        sink.rebuilding.store(true, Ordering::SeqCst);
        let stream = Arc::new(ChannelStream::over(64, [users()], [sink_name("primary")]));
        SinkEngine::new(
            sink_name("primary"),
            Arc::new(sink),
            stream as Arc<dyn Stream>,
            vec![mapping()],
            Arc::new(Progress::of([users()], [sink_name("primary")])),
        )
        .with_options(sink::SinkOptions { backfill })
        .skip_backfill(skip)
        .with_observer(Arc::new(RebuildEvents(Arc::clone(events))))
    };
    for (backfill, skip) in [(false, false), (true, true), (false, true)] {
        let case = format!("backfill = {backfill}, skip_backfill = {skip}");
        let events = Arc::new(Mutex::new(Vec::new()));
        let staged = engine(&events, backfill, skip);
        staged.stage(Continuity::Resumed).await.unwrap();
        assert_eq!(
            *events.lock().unwrap(),
            ["rebuilding users"],
            "the first staging, {case}"
        );

        let events = Arc::new(Mutex::new(Vec::new()));
        let restaged = engine(&events, backfill, skip);
        restaged.restage(&users()).await.unwrap();
        assert_eq!(
            *events.lock().unwrap(),
            ["rebuilding users"],
            "a restage, {case}"
        );

        let events = Arc::new(Mutex::new(Vec::new()));
        let ensured = engine(&events, backfill, skip);
        ensured.ensure_again(&users()).await.unwrap();
        assert_eq!(
            *events.lock().unwrap(),
            ["rebuilding users"],
            "an ensure again, {case}"
        );
    }
}

/// The review of #498, m5: a start with `--skip-backfill` names each index
/// it finds mid-rebuild and says its reads stay as of the reindex; the
/// others stay unseeded as before.
#[tokio::test]
async fn a_skipped_backfill_names_each_index_mid_rebuild() {
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let lines = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer({
            let lines = lines.clone();
            move || lines.clone()
        })
        .finish();
    let _logging = tracing::subscriber::set_default(subscriber);
    let sink = RecordingSink::seeded(false);
    sink.rebuilding.store(true, Ordering::SeqCst);
    let stream = Arc::new(ChannelStream::over(64, [users()], [sink_name("primary")]));
    let engine = SinkEngine::new(
        sink_name("primary"),
        Arc::new(sink),
        stream as Arc<dyn Stream>,
        vec![mapping()],
        Arc::new(Progress::of([users()], [sink_name("primary")])),
    )
    .skip_backfill(true);
    engine.stage(Continuity::Resumed).await.unwrap();
    let logged = String::from_utf8_lossy(&lines.0.lock().unwrap()).into_owned();
    assert!(
        logged.contains(
            "skipping backfill (skip_backfill set) of users, which is mid-rebuild: its writes go \
             to the new copy, so reads stay as of the reindex until a start without \
             skip_backfill (or `flusso reindex users`) seeds the rebuild index=users \
             sink=primary"
        ),
        "{logged}"
    );
    assert!(!logged.contains("these indexes stay unseeded"), "{logged}");
}

/// Issue #493's control: an index reads see as it is written (never
/// reindexed, never detached) is announced nothing on a sink that asks for
/// no backfill, at any staging, exactly as before.
#[tokio::test]
async fn a_sink_that_asks_no_backfill_announces_nothing_outside_a_rebuild() {
    for (seeded, backfill, skip) in [
        (true, false, false),
        (false, false, false),
        (true, true, true),
        (false, true, true),
    ] {
        let case = format!("seeded {seeded}, backfill = {backfill}, skip_backfill = {skip}");
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::new(RecordingSink::seeded(seeded).with_events(&events));
        let stream = Arc::new(ChannelStream::over(64, [users()], [sink_name("primary")]));
        let engine = SinkEngine::new(
            sink_name("primary"),
            Arc::clone(&sink) as Arc<dyn Sink>,
            stream as Arc<dyn Stream>,
            vec![mapping()],
            Arc::new(Progress::of([users()], [sink_name("primary")])),
        )
        .with_options(sink::SinkOptions { backfill })
        .skip_backfill(skip)
        .with_observer(Arc::new(RebuildEvents(Arc::clone(&events))));
        engine.stage(Continuity::Resumed).await.unwrap();
        engine.restage(&users()).await.unwrap();
        engine.ensure_again(&users()).await.unwrap();
        assert!(events.lock().unwrap().is_empty(), "{case}: {events:?}");
        assert!(sink.reindexed.lock().unwrap().is_empty(), "{case}");
    }
}

/// Review of the second fix round: the slot counts as held from the opening
/// until the ingest run's stream ends, and no longer once the run returned
/// (its `Held` guard), so nothing settles a gap end on a stream gone.
#[tokio::test]
async fn an_ingest_run_that_ends_no_longer_holds_the_slot() {
    let rereads = Arc::new(crate::Rereads::default());
    let sink = Arc::new(RecordingSink::seeded(true));
    let harness = Harness::new(
        MockSource::new(vec![upsert(1)]),
        vec![(sink_name("primary"), sink)],
    )
    .map_ingest(|ingest| ingest.with_rereads(Arc::clone(&rereads)))
    .map_sinks(|sink| sink.with_rereads(Arc::clone(&rereads)));
    harness.run(Continuity::Resumed).await;
    assert_eq!(rereads.read_begins(), 1, "the opening succeeded");
    assert!(!rereads.holding(), "the run ended: the slot isn't held");
}
