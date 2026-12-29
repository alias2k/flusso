//! Items ready at once go out as one write (ADR 0012 stage 7, #397's
//! revisit): across lanes, and several small items of one lane, up to the
//! merge limit. Merging takes what is ready; the bounded wait for a write
//! that is out is `tests::wait`'s.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use kernel::{ColumnName, Envelope, GenericValue, IndexMapping, IndexName, Position, TableName};
use sink::{RejectedDocument, Sink, WriteReport};
use source::RowKey;
use source::cdc::{ChangeCapture, ChangeEvent};
use source::document::{Document, DocumentBuilder, DocumentId};
use stream::{Batch, LaneItem, LaneKey, Stream};
use stream_channel::ChannelStream;
use tokio::sync::mpsc;

use super::{MockSource, sink_name, wait_for};
use crate::sink_engine::Blame;
use crate::{
    BatchPolicy, FailurePolicies, FailurePolicy, IngestEngine, Progress, SinkControl, SinkEngine,
};

const TABLES: [&str; 3] = ["orders", "products", "users"];

fn index(name: &str) -> IndexName {
    IndexName::try_new(name).unwrap()
}

fn mapping(name: &str) -> IndexMapping {
    IndexMapping {
        index: index(name),
        hash: kernel::ContentHash::new(1),
        fields: Vec::new(),
    }
}

fn mappings() -> Vec<IndexMapping> {
    TABLES.iter().map(|name| mapping(name)).collect()
}

fn row(id: i64) -> RowKey {
    RowKey(vec![(
        ColumnName::try_new("id").unwrap(),
        GenericValue::BigInt(id),
    )])
}

fn change(table: &str, id: i64) -> ChangeEvent {
    ChangeEvent::Upsert {
        table: TableName::try_new(table).unwrap(),
        key: row(id),
        before: None,
        after: None,
    }
}

/// Three indexes, each rooted at the table of its name.
#[derive(Debug)]
struct ThreeIndexes;

#[async_trait]
impl DocumentBuilder for ThreeIndexes {
    async fn resolve(
        &self,
        table: &TableName,
        key: &RowKey,
        _: Option<&source::RowImage>,
        _: Option<&source::RowImage>,
    ) -> source::Result<Vec<DocumentId>> {
        Ok(vec![DocumentId {
            index: index(table.as_ref()),
            key: key.clone(),
        }])
    }

    async fn build(&self, id: &DocumentId) -> source::Result<Document> {
        Ok(Document::Upsert {
            id: id.clone(),
            body: GenericValue::Null,
        })
    }

    fn backfill_indexes(&self) -> Vec<IndexName> {
        TABLES.iter().map(|name| index(name)).collect()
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

    async fn index_mappings(&self) -> source::Result<Vec<IndexMapping>> {
        Ok(mappings())
    }
}

/// One write as the sink got it: each part's index and ids.
type Write = Vec<(String, Vec<String>)>;

/// Records every write, as parts; takes `delay` per write; rejects every
/// document of `rejects`.
#[derive(Debug, Default)]
struct Parts {
    writes: Mutex<Vec<Write>>,
    delay: Duration,
    rejects: Option<IndexName>,
    /// Reject the one document with this id, wherever it is written.
    rejects_id: Option<String>,
    /// The most documents the sink takes in one write, as its own limit.
    limit: Option<usize>,
    /// Fail the first write, whole.
    fail_first: std::sync::atomic::AtomicBool,
}

impl Parts {
    fn writes(&self) -> Vec<Write> {
        self.writes.lock().unwrap().clone()
    }

    fn documents_per_write(&self) -> Vec<usize> {
        self.writes()
            .iter()
            .map(|write| write.iter().map(|(_, ids)| ids.len()).sum())
            .collect()
    }
}

#[async_trait]
impl Sink for Parts {
    async fn write(&self, envelopes: &[Envelope], caught_up: bool) -> sink::Result<WriteReport> {
        let caught_up = if caught_up {
            sink::CaughtUp::All
        } else {
            sink::CaughtUp::No
        };
        self.write_parts(&[envelopes], caught_up).await
    }

    async fn write_parts(
        &self,
        parts: &[&[Envelope]],
        _: sink::CaughtUp<'_>,
    ) -> sink::Result<WriteReport> {
        if parts.iter().all(|part| part.is_empty()) {
            return Ok(WriteReport::clean());
        }
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        if self
            .fail_first
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(sink::SinkError::Write("the first write fails".to_owned()));
        }
        let mut rejected = Vec::new();
        let mut write = Vec::new();
        for part in parts {
            let Some(first) = part.first() else { continue };
            assert!(
                part.iter().all(|e| e.index == first.index),
                "a part is one lane item: one index"
            );
            if self.rejects.as_ref() == Some(&first.index) {
                rejected.extend(part.iter().map(|e| RejectedDocument {
                    index: e.index.to_string(),
                    id: e.id.clone(),
                    reason: "refused".to_owned(),
                }));
            }
            rejected.extend(
                part.iter()
                    .filter(|e| self.rejects_id.as_ref() == Some(&e.id))
                    .map(|e| RejectedDocument {
                        index: e.index.to_string(),
                        id: e.id.clone(),
                        reason: "refused".to_owned(),
                    }),
            );
            write.push((
                first.index.to_string(),
                part.iter().map(|e| e.id.clone()).collect(),
            ));
        }
        self.writes.lock().unwrap().push(write);
        Ok(WriteReport::clean().rejecting(rejected))
    }

    async fn is_seeded(&self, _: &IndexName) -> sink::Result<bool> {
        Ok(true)
    }

    fn write_limit(&self) -> Option<usize> {
        self.limit
    }
}

fn item(index_name: &str, ids: std::ops::Range<i64>, position: Option<u64>) -> LaneItem {
    LaneItem::Batch(Batch {
        key: position.map(stream::ItemKey::new),
        position: position.map(Position::new),
        envelopes: ids
            .map(|id| {
                Envelope::upsert(
                    index(index_name),
                    id.to_string(),
                    GenericValue::Map(BTreeMap::new()),
                    position.map(Position::new),
                    chrono::Utc::now(),
                )
            })
            .collect::<Vec<_>>()
            .into(),
        hold: Default::default(),
        walked: None,
        ticket: None,
        ..Default::default()
    })
}

struct Rig {
    stream: Arc<ChannelStream>,
    progress: Arc<Progress>,
}

impl Rig {
    fn new() -> Self {
        let primary = sink_name("primary");
        let indexes: Vec<IndexName> = TABLES.iter().map(|name| index(name)).collect();
        Self {
            stream: Arc::new(ChannelStream::over(
                1024,
                indexes.clone(),
                [primary.clone()],
            )),
            progress: Arc::new(Progress::of(indexes, [primary])),
        }
    }

    async fn publish(&self, index_name: &str, item: LaneItem) {
        self.stream
            .lane(&LaneKey::new(index(index_name), sink_name("primary")))
            .unwrap()
            .producer
            .publish(item)
            .await
            .unwrap();
    }

    /// An engine past its first landing: a fresh one writes each lane's
    /// first item alone (a previous process may have stopped on it).
    fn engine(&self, sink: Arc<Parts>) -> SinkEngine {
        let engine = SinkEngine::new(
            sink_name("primary"),
            sink as Arc<dyn Sink>,
            Arc::clone(&self.stream) as Arc<dyn Stream>,
            mappings(),
            Arc::clone(&self.progress),
        );
        engine.set_blame(Blame::Nobody);
        engine
    }
}

fn spawn(engine: SinkEngine) -> tokio::task::JoinHandle<crate::Result<()>> {
    tokio::spawn(async move {
        let (_keep, mut control) = mpsc::channel::<SinkControl>(1);
        engine.run(&mut control).await
    })
}

/// A burst over three indexes is written in writes of about a batch, not one
/// write per index.
#[tokio::test]
async fn a_burst_over_three_indexes_is_written_in_writes_of_about_a_batch() {
    for writes in [1, 4] {
        let sink = Arc::new(Parts {
            delay: Duration::from_millis(2),
            ..Parts::default()
        });
        let rig = Rig::new();
        let primary = sink_name("primary");
        let engine = rig.engine(Arc::clone(&sink)).with_writes(writes);
        engine
            .stage(source::cdc::Continuity::Resumed)
            .await
            .unwrap();
        let task = spawn(engine);
        let changes: Vec<ChangeEvent> = (0..1536)
            .map(|id| change(TABLES[(id % 3) as usize], id))
            .collect();
        IngestEngine::new(
            Arc::new(MockSource::new(changes)) as Arc<dyn ChangeCapture>,
            Arc::new(ThreeIndexes) as Arc<dyn DocumentBuilder>,
            Arc::clone(&rig.stream) as Arc<dyn Stream>,
            vec![primary],
            Arc::clone(&rig.progress),
        )
        .with_batch(BatchPolicy {
            max_changes: 256,
            max_delay: Duration::from_secs(5),
        })
        .run()
        .await
        .unwrap();
        wait_for(|| rig.stream.is_idle()).await;
        task.abort();

        let sizes = sink.documents_per_write();
        assert_eq!(sizes.iter().sum::<usize>(), 1536, "writes = {writes}");
        assert!(
            sizes.iter().all(|size| *size <= 256),
            "a merged write holds at most max_changes documents: {sizes:?}"
        );
        let mean = sizes.iter().sum::<usize>() / sizes.len();
        assert!(
            mean >= 150,
            "writes = {writes}: {} writes, {mean} documents each on average: {sizes:?}",
            sizes.len()
        );
    }
}

/// Small items of one lane, ready at once, go out together too.
#[tokio::test]
async fn small_items_of_one_lane_are_merged() {
    let rig = Rig::new();
    for n in 0..8 {
        rig.publish("users", item("users", n * 4..n * 4 + 4, Some(n as u64)))
            .await;
    }
    let sink = Arc::new(Parts::default());
    let task = spawn(rig.engine(Arc::clone(&sink)).with_writes(1));
    wait_for(|| rig.stream.is_idle()).await;
    task.abort();
    assert_eq!(sink.documents_per_write(), [32], "{:?}", sink.writes());
}

/// A lone item on a quiet engine is written at once, alone, with no timer
/// involved.
#[tokio::test(start_paused = true)]
async fn a_lone_item_is_written_at_once() {
    let rig = Rig::new();
    let sink = Arc::new(Parts::default());
    let task = spawn(rig.engine(Arc::clone(&sink)));
    rig.publish("users", item("users", 0..1, Some(0))).await;
    // Yielding never lets the paused clock move: a write that waited on a
    // timer would never come.
    for _ in 0..10_000 {
        if !sink.writes().is_empty() {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(sink.documents_per_write(), [1]);
    task.abort();
}

/// Items past the limit together are not merged, and an item larger than the
/// limit on its own is written alone, whole.
#[tokio::test]
async fn a_merged_write_stays_within_the_limit() {
    let rig = Rig::new();
    rig.publish("orders", item("orders", 0..200, Some(0))).await;
    rig.publish("products", item("products", 0..200, Some(1)))
        .await;
    rig.publish("users", item("users", 0..300, Some(2))).await;
    rig.publish("users", item("users", 300..356, Some(3))).await;
    let sink = Arc::new(Parts::default());
    let task = spawn(rig.engine(Arc::clone(&sink)).with_writes(1));
    wait_for(|| rig.stream.is_idle()).await;
    task.abort();
    let mut sizes = sink.documents_per_write();
    sizes.sort_unstable();
    assert_eq!(sizes.iter().sum::<usize>(), 756);
    assert!(
        sizes
            .iter()
            .filter(|size| **size > 256)
            .all(|size| *size == 300),
        "only the 300-document item exceeds the limit, alone: {:?}",
        sink.writes()
    );
}

/// A document written twice is never in one write twice, nor in two writes at
/// once: the later item of its lane waits for the earlier, merged or not.
#[tokio::test]
async fn a_document_is_never_merged_with_its_own_later_build() {
    let rig = Rig::new();
    rig.publish("users", item("users", 0..4, Some(0))).await;
    rig.publish("users", item("users", 2..6, Some(1))).await;
    rig.publish("orders", item("orders", 0..4, Some(2))).await;
    let sink = Arc::new(Parts::default());
    let task = spawn(rig.engine(Arc::clone(&sink)).with_writes(4));
    wait_for(|| rig.stream.is_idle()).await;
    task.abort();
    let writes = sink.writes();
    for write in &writes {
        let users: Vec<&String> = write
            .iter()
            .filter(|(index, _)| index == "users")
            .flat_map(|(_, ids)| ids)
            .collect();
        let mut distinct = users.clone();
        distinct.sort();
        distinct.dedup();
        assert_eq!(users.len(), distinct.len(), "{writes:?}");
    }
    let first_users = writes
        .iter()
        .position(|write| write.iter().any(|(_, ids)| ids.contains(&"0".to_owned())))
        .unwrap();
    let second_users = writes
        .iter()
        .position(|write| write.iter().any(|(_, ids)| ids.contains(&"5".to_owned())))
        .unwrap();
    assert!(first_users < second_users, "{writes:?}");
}

/// A `stop` rejection in a merged write is its own index's: only that lane's
/// item stays unacknowledged and only that lane parks; the other parts landed
/// and are acknowledged, and the run goes on.
#[tokio::test]
async fn a_stop_rejection_in_a_merged_write_parks_only_its_own_lane() {
    let rig = Rig::new();
    rig.publish("users", item("users", 0..4, Some(0))).await;
    rig.publish("orders", item("orders", 0..4, Some(1))).await;
    let sink = Arc::new(Parts {
        rejects: Some(index("orders")),
        ..Parts::default()
    });
    let engine = Arc::new(
        rig.engine(Arc::clone(&sink))
            .with_writes(1)
            .with_failure_policies(FailurePolicies::new(FailurePolicy::Stop)),
    );
    let running = Arc::clone(&engine);
    let task = tokio::spawn(async move {
        let (_keep, mut control) = mpsc::channel::<SinkControl>(1);
        running.run(&mut control).await
    });
    let orders_lane = LaneKey::new(index("orders"), sink_name("primary"));
    wait_for(|| !engine.lane_health(&orders_lane).is_open()).await;
    assert_eq!(sink.documents_per_write()[0], 8, "one merged write");
    assert!(
        !task.is_finished(),
        "the orders rejection parks its lane only"
    );
    assert!(
        engine
            .lane_health(&LaneKey::new(index("users"), sink_name("primary")))
            .is_open()
    );
    task.abort();
    let _ = task.await;

    // The next run gets back only what wasn't acknowledged: the orders item.
    let again = Arc::new(Parts::default());
    let task = spawn(rig.engine(Arc::clone(&again)).with_writes(1));
    wait_for(|| rig.stream.is_idle()).await;
    task.abort();
    assert_eq!(
        again.writes(),
        [vec![(
            "orders".to_owned(),
            (0..4).map(|id| id.to_string()).collect::<Vec<_>>()
        )]],
        "the users part landed and was acknowledged"
    );
}

/// Under `skip` the rejected part's documents are quarantined and every part
/// is acknowledged.
#[tokio::test]
async fn a_skip_rejection_in_a_merged_write_acknowledges_every_part() {
    let rig = Rig::new();
    rig.publish("users", item("users", 0..4, Some(0))).await;
    rig.publish("orders", item("orders", 0..4, Some(1))).await;
    let sink = Arc::new(Parts {
        rejects: Some(index("orders")),
        ..Parts::default()
    });
    let engine = rig
        .engine(Arc::clone(&sink))
        .with_writes(1)
        .with_failure_policies(
            FailurePolicies::new(FailurePolicy::Stop).with_override("orders", FailurePolicy::Skip),
        );
    let task = spawn(engine);
    wait_for(|| rig.stream.is_idle()).await;
    task.abort();
    assert_eq!(sink.documents_per_write(), [8]);
}

/// `item` carrying a memory charge of `bytes`, as the ingest engine publishes it.
fn charged(item: LaneItem, budget: &Arc<crate::Budget>, bytes: usize) -> LaneItem {
    let LaneItem::Batch(mut batch) = item else {
        unreachable!("item builds a batch")
    };
    let charge = budget
        .try_reserve(crate::Work::Live, bytes)
        .unwrap()
        .settle(bytes);
    batch.hold = stream::Hold::new(Arc::new(charge));
    LaneItem::Batch(batch)
}

/// Each part of a merged write gives its memory back at its own
/// acknowledgement, once: a part a `stop` rejection holds back keeps its bytes
/// while the part that landed has returned its, and they come back when the
/// held part lands on the next run.
#[tokio::test]
async fn each_part_of_a_merged_write_gives_its_bytes_back_at_its_own_ack() {
    const KIB: usize = 1024;
    let budget = Arc::new(crate::Budget::new(1 << 20));
    let rig = Rig::new();
    rig.publish(
        "users",
        charged(item("users", 0..4, Some(0)), &budget, 4 * KIB),
    )
    .await;
    rig.publish(
        "orders",
        charged(item("orders", 0..4, Some(1)), &budget, 8 * KIB),
    )
    .await;
    assert_eq!(budget.held().total, 12 * KIB);

    let sink = Arc::new(Parts {
        rejects: Some(index("orders")),
        ..Parts::default()
    });
    let engine = rig
        .engine(Arc::clone(&sink))
        .with_writes(1)
        .with_failure_policies(FailurePolicies::new(FailurePolicy::Stop));
    let task = spawn(engine);
    wait_for(|| budget.held().total == 8 * KIB).await;
    assert_eq!(sink.documents_per_write()[0], 8, "one merged write");
    task.abort();
    let _ = task.await;

    let again = Arc::new(Parts::default());
    let task = spawn(rig.engine(Arc::clone(&again)).with_writes(1));
    wait_for(|| rig.stream.is_idle()).await;
    task.abort();
    let _ = task.await;
    wait_for(|| budget.held() == crate::Held::default()).await;
}

/// Refuses every document of `orders` and reports what it wrote searchable
/// only later; the empty caught-up write that follows fails.
#[derive(Debug, Default)]
struct RefusesThenFailsToRefresh;

#[async_trait]
impl Sink for RefusesThenFailsToRefresh {
    async fn write(&self, envelopes: &[Envelope], caught_up: bool) -> sink::Result<WriteReport> {
        let scope = if caught_up {
            sink::CaughtUp::All
        } else {
            sink::CaughtUp::No
        };
        self.write_parts(&[envelopes], scope).await
    }

    async fn write_parts(
        &self,
        parts: &[&[Envelope]],
        _: sink::CaughtUp<'_>,
    ) -> sink::Result<WriteReport> {
        if parts.iter().all(|part| part.is_empty()) {
            return Err(sink::SinkError::Write("the refresh failed".to_owned()));
        }
        let rejected = parts
            .iter()
            .flat_map(|part| part.iter())
            .filter(|e| e.index == index("orders"))
            .map(|e| RejectedDocument {
                index: e.index.to_string(),
                id: e.id.clone(),
                reason: "refused".to_owned(),
            })
            .collect::<Vec<_>>();
        Ok(WriteReport::clean()
            .rejecting(rejected)
            .visible(sink::Visibility::Deferred))
    }

    async fn is_seeded(&self, _: &IndexName) -> sink::Result<bool> {
        Ok(true)
    }
}

/// A `stop` rejection in a merged write parks its own lane; when
/// acknowledging the other part then fails (here, the lane refuses the
/// `users` part's acknowledgement) the run fails, as a failure no lane caused,
/// and the parked lane stays parked for the next run.
#[tokio::test]
async fn a_parked_lane_stays_parked_when_an_acknowledgement_fails() {
    let rig = Rig::new();
    rig.publish("users", item("users", 10..14, Some(0))).await;
    rig.publish("orders", item("orders", 0..4, Some(1))).await;
    let stream = Arc::new(super::concurrent::FailingAcks {
        inner: Arc::clone(&rig.stream),
        fail: "10",
    });
    let engine = SinkEngine::new(
        sink_name("primary"),
        Arc::new(RefusesThenFailsToRefresh) as Arc<dyn Sink>,
        stream as Arc<dyn Stream>,
        mappings(),
        Arc::clone(&rig.progress),
    )
    .with_writes(1)
    .with_failure_policies(FailurePolicies::new(FailurePolicy::Stop));
    engine.set_blame(Blame::Nobody);
    let (_keep, mut control) = mpsc::channel::<SinkControl>(1);
    assert!(engine.run(&mut control).await.is_err());
    assert_eq!(engine.blame(), Blame::Everyone);
    assert_eq!(
        engine
            .lane_health(&LaneKey::new(index("orders"), sink_name("primary")))
            .kind(),
        "refused"
    );
}

/// A stream whose acknowledgements record what the budget holds once the
/// lane let the acknowledged item go.
#[derive(Debug)]
struct RecordsAtAck {
    inner: Arc<ChannelStream>,
    budget: Arc<crate::Budget>,
    held: Arc<Mutex<Vec<usize>>>,
}

impl Stream for RecordsAtAck {
    fn lane(&self, key: &LaneKey) -> stream::Result<stream::Lane> {
        let lane = self.inner.lane(key)?;
        Ok(stream::Lane {
            producer: lane.producer,
            consumer: Box::new(RecordingConsumer {
                inner: lane.consumer,
                budget: Arc::clone(&self.budget),
                held: Arc::clone(&self.held),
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
struct RecordingConsumer {
    inner: Box<dyn stream::Consumer<LaneItem>>,
    budget: Arc<crate::Budget>,
    held: Arc<Mutex<Vec<usize>>>,
}

#[async_trait]
impl stream::Consumer<LaneItem> for RecordingConsumer {
    async fn recv(&mut self) -> stream::Result<Option<stream::Delivery<LaneItem>>> {
        let Some(delivery) = self.inner.recv().await? else {
            return Ok(None);
        };
        let (item, handle) = delivery.into_parts();
        Ok(Some(stream::Delivery::new(
            item,
            Box::new(RecordingAck {
                inner: handle,
                budget: Arc::clone(&self.budget),
                held: Arc::clone(&self.held),
            }),
        )))
    }

    fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }
}

#[derive(Debug)]
struct RecordingAck {
    inner: Box<dyn stream::AckHandle>,
    budget: Arc<crate::Budget>,
    held: Arc<Mutex<Vec<usize>>>,
}

#[async_trait]
impl stream::AckHandle for RecordingAck {
    async fn ack(self: Box<Self>) -> stream::Result<()> {
        self.inner.ack().await?;
        self.held.lock().unwrap().push(self.budget.held().total);
        Ok(())
    }

    async fn nack(self: Box<Self>) -> stream::Result<()> {
        self.inner.nack().await
    }
}

/// The engine lets go of a part's batch before acknowledging it: once the
/// lane released its copy at the acknowledgement, the part's bytes are back
/// in the budget, with nothing of the engine still holding them.
#[tokio::test]
async fn a_parts_bytes_are_back_when_its_acknowledgement_returns() {
    const KIB: usize = 1024;
    let budget = Arc::new(crate::Budget::new(1 << 20));
    let rig = Rig::new();
    rig.publish(
        "users",
        charged(item("users", 0..4, Some(0)), &budget, 4 * KIB),
    )
    .await;
    rig.publish(
        "orders",
        charged(item("orders", 0..4, Some(1)), &budget, 8 * KIB),
    )
    .await;
    let held = Arc::new(Mutex::new(Vec::new()));
    let stream = Arc::new(RecordsAtAck {
        inner: Arc::clone(&rig.stream),
        budget: Arc::clone(&budget),
        held: Arc::clone(&held),
    });
    let engine = SinkEngine::new(
        sink_name("primary"),
        Arc::new(Parts::default()) as Arc<dyn Sink>,
        stream as Arc<dyn Stream>,
        mappings(),
        Arc::clone(&rig.progress),
    )
    .with_writes(1);
    engine.set_blame(Blame::Nobody);
    let task = spawn(engine);
    wait_for(|| held.lock().unwrap().len() == 2).await;
    task.abort();
    let held = held.lock().unwrap().clone();
    assert!(
        matches!(held.as_slice(), [first, 0] if *first == 4 * KIB || *first == 8 * KIB),
        "each acknowledgement finds its part's bytes already returned, only the other part's \
         left: {held:?}"
    );
}

/// A backfill page of `index_name` saying it holds `bytes` of built
/// documents (`None`: it names no size), as the ingest engine publishes it.
fn page(index_name: &str, ids: std::ops::Range<i64>, bytes: Option<usize>) -> LaneItem {
    let LaneItem::Batch(mut batch) = item(index_name, ids, None) else {
        unreachable!("item builds a batch")
    };
    if let Some(bytes) = bytes {
        batch.hold = stream::Hold::sized(Arc::new(()), bytes);
    }
    LaneItem::Batch(batch)
}

/// The documents of a page: more than a live write merges, so no two pages
/// share a write unless backfill writes are sized apart.
const PAGE: i64 = 300;
const PAGE_BYTES: usize = 1_000;

/// `pages` pages of `index_name`, each of [`PAGE`] documents of its own.
async fn publish_pages(rig: &Rig, index_name: &str, pages: i64, bytes: Option<usize>) {
    for n in 0..pages {
        rig.publish(
            index_name,
            page(index_name, n * PAGE..(n + 1) * PAGE, bytes),
        )
        .await;
    }
}

/// Ready pages of one lane go out in one write up to the size set for a
/// backfill write, in lane order, each page a part of its own.
#[tokio::test]
async fn ready_backfill_pages_of_one_lane_go_out_in_one_write_up_to_the_size() {
    let rig = Rig::new();
    publish_pages(&rig, "users", 8, Some(PAGE_BYTES)).await;
    let sink = Arc::new(Parts::default());
    let engine = rig
        .engine(Arc::clone(&sink))
        .with_writes(1)
        .with_backfill_write_bytes(Some(4 * PAGE_BYTES));
    let task = spawn(engine);
    wait_for(|| rig.stream.is_idle()).await;
    task.abort();
    assert_eq!(sink.documents_per_write(), [1200, 1200]);
    let firsts: Vec<Vec<String>> = sink
        .writes()
        .iter()
        .map(|write| write.iter().map(|(_, ids)| ids[0].clone()).collect())
        .collect();
    assert_eq!(
        firsts,
        [["0", "300", "600", "900"], ["1200", "1500", "1800", "2100"]],
        "four pages a write, each a part, in lane order"
    );
}

/// With no size in force, and with one set to 0, a backfill write is sized
/// as a live one: a page a write here.
#[tokio::test]
async fn with_no_size_in_force_a_backfill_write_is_sized_as_a_live_one() {
    for bytes in [None, Some(0)] {
        let rig = Rig::new();
        publish_pages(&rig, "users", 4, Some(PAGE_BYTES)).await;
        let sink = Arc::new(Parts::default());
        let engine = rig
            .engine(Arc::clone(&sink))
            .with_writes(1)
            .with_backfill_write_bytes(bytes);
        let task = spawn(engine);
        wait_for(|| rig.stream.is_idle()).await;
        task.abort();
        assert_eq!(sink.documents_per_write(), [300; 4], "set to {bytes:?}");
    }
}

/// A page that names no size is never merged past the live limit, nor is
/// anything behind it: the write ends there.
#[tokio::test]
async fn a_page_that_names_no_size_ends_the_write() {
    let rig = Rig::new();
    publish_pages(&rig, "users", 2, Some(PAGE_BYTES)).await;
    rig.publish("users", page("users", 600..900, None)).await;
    rig.publish("users", page("users", 900..1200, Some(PAGE_BYTES)))
        .await;
    let sink = Arc::new(Parts::default());
    let engine = rig
        .engine(Arc::clone(&sink))
        .with_writes(1)
        .with_backfill_write_bytes(Some(64 * PAGE_BYTES));
    let task = spawn(engine);
    wait_for(|| rig.stream.is_idle()).await;
    task.abort();
    assert_eq!(sink.documents_per_write(), [600, 300, 300]);
}

/// A merged backfill write holds no more documents than the sink takes in
/// one write.
#[tokio::test]
async fn a_merged_backfill_write_holds_no_more_documents_than_the_sink_takes() {
    let rig = Rig::new();
    publish_pages(&rig, "users", 8, Some(PAGE_BYTES)).await;
    let sink = Arc::new(Parts {
        limit: Some(700),
        ..Parts::default()
    });
    let engine = rig
        .engine(Arc::clone(&sink))
        .with_writes(1)
        .with_write_documents(1024)
        .with_backfill_write_bytes(Some(64 * PAGE_BYTES));
    let task = spawn(engine);
    wait_for(|| rig.stream.is_idle()).await;
    task.abort();
    assert_eq!(sink.documents_per_write(), [600; 4]);
}

/// Pages merge only when more are ready than writes could take one each: as
/// many writes start as with a page a write, and the ready pages are shared
/// among them.
#[tokio::test(start_paused = true)]
async fn as_many_backfill_writes_start_as_with_a_page_a_write() {
    for (pages, expected) in [
        (3, vec![300; 3]),
        (6, vec![600; 3]),
        (7, vec![900, 600, 600]),
    ] {
        let rig = Rig::new();
        publish_pages(&rig, "users", pages, Some(PAGE_BYTES)).await;
        let sink = Arc::new(Parts {
            delay: Duration::from_millis(5),
            ..Parts::default()
        });
        let engine = rig
            .engine(Arc::clone(&sink))
            .with_writes(1)
            .with_backfill_writes(Some(4))
            .with_backfill_write_bytes(Some(64 * PAGE_BYTES));
        let task = spawn(engine);
        wait_for(|| rig.stream.is_idle()).await;
        task.abort();
        assert_eq!(
            sink.documents_per_write(),
            expected,
            "{pages} pages over the three writes one lane of several may hold"
        );
    }
}

/// Pages of several lanes share a write only within the live limit: the
/// size of a backfill write is for one lane's pages, so lanes keep their
/// turns and their own failures.
#[tokio::test]
async fn pages_of_several_lanes_share_a_write_only_within_the_live_limit() {
    let rig = Rig::new();
    for n in 0..4 {
        for name in ["users", "orders"] {
            rig.publish(name, page(name, n * 100..(n + 1) * 100, Some(PAGE_BYTES)))
                .await;
        }
    }
    let sink = Arc::new(Parts::default());
    let engine = rig
        .engine(Arc::clone(&sink))
        .with_writes(1)
        .with_backfill_write_bytes(Some(64 * PAGE_BYTES));
    let task = spawn(engine);
    wait_for(|| rig.stream.is_idle()).await;
    task.abort();
    let writes = sink.writes();
    for write in &writes {
        let lanes: std::collections::BTreeSet<&String> =
            write.iter().map(|(index, _)| index).collect();
        let documents: usize = write.iter().map(|(_, ids)| ids.len()).sum();
        assert!(
            lanes.len() == 1 || documents <= 256,
            "a write of two lanes stays within the live limit: {writes:?}"
        );
    }
    assert_eq!(sink.documents_per_write().iter().sum::<usize>(), 800);
}

/// A backfill write that merged another lane's page within the live limit
/// takes nothing more: only a write of one lane alone grows up to the size,
/// so a failed write never blames two lanes for more than a live write holds.
#[tokio::test]
async fn a_backfill_write_that_merged_another_lanes_item_takes_nothing_more() {
    let rig = Rig::new();
    for n in 0..4 {
        for name in ["users", "orders"] {
            rig.publish(name, page(name, n * 80..(n + 1) * 80, Some(PAGE_BYTES)))
                .await;
        }
    }
    let sink = Arc::new(Parts::default());
    let engine = rig
        .engine(Arc::clone(&sink))
        .with_writes(1)
        .with_backfill_write_bytes(Some(64 * PAGE_BYTES));
    let task = spawn(engine);
    wait_for(|| rig.stream.is_idle()).await;
    task.abort();
    let writes = sink.writes();
    let lanes_of = |write: &Write| -> std::collections::BTreeSet<String> {
        write.iter().map(|(index, _)| index.clone()).collect()
    };
    assert!(
        writes.iter().any(|write| lanes_of(write).len() == 2),
        "pages of 80 documents share a write across lanes within the live limit: {writes:?}"
    );
    for write in &writes {
        let documents: usize = write.iter().map(|(_, ids)| ids.len()).sum();
        assert!(
            lanes_of(write).len() == 1 || documents <= 256,
            "a write of two lanes stays within the live limit: {writes:?}"
        );
    }
    assert_eq!(sink.documents_per_write().iter().sum::<usize>(), 640);
}

/// Live items keep the live limit whatever is set for backfill writes.
#[tokio::test]
async fn live_items_are_never_merged_past_the_live_limit() {
    let rig = Rig::new();
    for n in 0..4 {
        let LaneItem::Batch(mut batch) = item("users", n * PAGE..(n + 1) * PAGE, Some(n as u64))
        else {
            unreachable!("item builds a batch")
        };
        batch.hold = stream::Hold::sized(Arc::new(()), PAGE_BYTES);
        rig.publish("users", LaneItem::Batch(batch)).await;
    }
    let sink = Arc::new(Parts::default());
    let engine = rig
        .engine(Arc::clone(&sink))
        .with_writes(1)
        .with_backfill_write_bytes(Some(64 * PAGE_BYTES));
    let task = spawn(engine);
    wait_for(|| rig.stream.is_idle()).await;
    task.abort();
    assert_eq!(sink.documents_per_write(), [300; 4]);
}

/// A lane's `SnapshotComplete` ends what a write merges: pages behind it go
/// out only after it.
#[tokio::test]
async fn a_snapshot_complete_ends_what_a_backfill_write_merges() {
    let rig = Rig::new();
    publish_pages(&rig, "users", 2, Some(PAGE_BYTES)).await;
    rig.publish(
        "users",
        LaneItem::SnapshotComplete {
            index: index("users"),
            ticket: stream::Ticket::new(1),
        },
    )
    .await;
    for n in 2..4 {
        rig.publish(
            "users",
            page("users", n * PAGE..(n + 1) * PAGE, Some(PAGE_BYTES)),
        )
        .await;
    }
    let sink = Arc::new(Parts::default());
    let engine = rig
        .engine(Arc::clone(&sink))
        .with_writes(1)
        .with_backfill_write_bytes(Some(64 * PAGE_BYTES));
    let task = spawn(engine);
    wait_for(|| rig.stream.is_idle()).await;
    task.abort();
    assert_eq!(sink.documents_per_write(), [600, 600]);
}

/// A page holding a document an earlier page of its lane holds is never in
/// that page's write: admission decides what is ready, before any merging.
#[tokio::test]
async fn a_page_is_never_merged_with_an_earlier_build_of_its_documents() {
    let rig = Rig::new();
    rig.publish("users", page("users", 0..PAGE, Some(PAGE_BYTES)))
        .await;
    rig.publish("users", page("users", 0..PAGE, Some(PAGE_BYTES)))
        .await;
    rig.publish("users", page("users", PAGE..2 * PAGE, Some(PAGE_BYTES)))
        .await;
    let sink = Arc::new(Parts::default());
    let engine = rig
        .engine(Arc::clone(&sink))
        .with_writes(1)
        .with_backfill_write_bytes(Some(64 * PAGE_BYTES));
    let task = spawn(engine);
    wait_for(|| rig.stream.is_idle()).await;
    task.abort();
    let writes = sink.writes();
    for write in &writes {
        let ids: Vec<&String> = write.iter().flat_map(|(_, ids)| ids).collect();
        let mut distinct = ids.clone();
        distinct.sort();
        distinct.dedup();
        assert_eq!(ids.len(), distinct.len(), "{writes:?}");
    }
    assert_eq!(sink.documents_per_write().iter().sum::<usize>(), 900);
}

/// A `stop` rejection in a merged backfill write is its lane's: the lane
/// parks with every part of the write unacknowledged (a refusal is placed by
/// index), the run goes on, and a later run gets every page back.
#[tokio::test]
async fn a_stop_rejection_in_a_merged_backfill_write_parks_its_lane_with_its_parts_unacknowledged()
{
    let rig = Rig::new();
    publish_pages(&rig, "users", 4, Some(PAGE_BYTES)).await;
    rig.publish("orders", page("orders", 0..PAGE, Some(PAGE_BYTES)))
        .await;
    let sink = Arc::new(Parts {
        rejects: Some(index("users")),
        ..Parts::default()
    });
    let engine = Arc::new(
        rig.engine(Arc::clone(&sink))
            .with_writes(1)
            .with_backfill_write_bytes(Some(2 * PAGE_BYTES))
            .with_failure_policies(FailurePolicies::new(FailurePolicy::Stop)),
    );
    let running = Arc::clone(&engine);
    let task = tokio::spawn(async move {
        let (_keep, mut control) = mpsc::channel::<SinkControl>(1);
        running.run(&mut control).await
    });
    let users_lane = LaneKey::new(index("users"), sink_name("primary"));
    wait_for(|| !engine.lane_health(&users_lane).is_open()).await;
    wait_for(|| sink.documents_per_write().contains(&300)).await;
    assert!(!task.is_finished(), "the rejection parks its lane only");
    let mut sizes = sink.documents_per_write();
    sizes.sort_unstable();
    assert_eq!(
        sizes,
        [300, 600],
        "the lane's one merged write, and its sibling's page"
    );
    task.abort();
    let _ = task.await;

    let again = Arc::new(Parts::default());
    let engine = rig
        .engine(Arc::clone(&again))
        .with_writes(1)
        .with_backfill_write_bytes(Some(2 * PAGE_BYTES));
    let task = spawn(engine);
    wait_for(|| rig.stream.is_idle()).await;
    task.abort();
    let users: usize = again
        .writes()
        .iter()
        .flatten()
        .filter(|(index, _)| index == "users")
        .map(|(_, ids)| ids.len())
        .sum();
    assert_eq!(users, 1200, "every page of the parked lane comes back");
    assert!(
        again
            .writes()
            .iter()
            .flatten()
            .all(|(index, _)| index == "users"),
        "the other lane's page landed and was acknowledged"
    );
}

/// After a `stop` rejection in a merged backfill write, the lane gets back
/// to the refused page a probe at a time: each page ahead of it lands alone
/// as the lane's probe, which opens the lane, and the merged write of what
/// is left parks it again, until the refused page is the front and is the
/// only thing probed. A page ahead of it is written twice, never more.
#[tokio::test(start_paused = true)]
async fn a_lane_parked_on_a_merged_backfill_write_probes_its_way_to_the_refused_page() {
    let rig = Rig::new();
    publish_pages(&rig, "users", 4, Some(PAGE_BYTES)).await;
    let sink = Arc::new(Parts {
        rejects_id: Some((2 * PAGE).to_string()),
        ..Parts::default()
    });
    let engine = rig
        .engine(Arc::clone(&sink))
        .with_writes(1)
        .with_backfill_write_bytes(Some(64 * PAGE_BYTES))
        .with_failure_policies(FailurePolicies::new(FailurePolicy::Stop));
    let task = spawn(engine);
    wait_for(|| sink.writes().len() >= 6).await;
    assert!(!task.is_finished(), "a rejection parks its lane only");
    task.abort();
    let firsts: Vec<Vec<String>> = sink
        .writes()
        .iter()
        .map(|write| write.iter().map(|(_, ids)| ids[0].clone()).collect())
        .collect();
    assert_eq!(
        firsts[..6],
        [
            vec!["0", "300", "600", "900"],
            vec!["0"],
            vec!["300", "600", "900"],
            vec!["300"],
            vec!["600", "900"],
            vec!["600"],
        ],
        "the merged write, then a landing probe and what is left, down to the refused page"
    );
    assert!(
        firsts[6..].iter().all(|write| write == &["600"]),
        "from then on only the refused page is probed: {firsts:?}"
    );
}

/// A merged backfill write that fails acknowledges none of its pages: the
/// run ends, and the next one writes them all.
#[tokio::test]
async fn a_failed_merged_backfill_write_is_redelivered_whole() {
    let rig = Rig::new();
    publish_pages(&rig, "users", 4, Some(PAGE_BYTES)).await;
    let sink = Arc::new(Parts {
        fail_first: std::sync::atomic::AtomicBool::new(true),
        ..Parts::default()
    });
    let engine = rig
        .engine(Arc::clone(&sink))
        .with_writes(1)
        .with_backfill_write_bytes(Some(64 * PAGE_BYTES));
    let outcome = spawn(engine).await.unwrap();
    assert!(outcome.is_err(), "the failed write ends the run");
    assert!(sink.writes().is_empty(), "nothing landed");

    let again = Arc::new(Parts::default());
    let engine = rig
        .engine(Arc::clone(&again))
        .with_writes(1)
        .with_backfill_write_bytes(Some(64 * PAGE_BYTES));
    let task = spawn(engine);
    wait_for(|| rig.stream.is_idle()).await;
    task.abort();
    assert_eq!(again.documents_per_write(), [1200]);
}
