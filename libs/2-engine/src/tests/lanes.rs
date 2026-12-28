//! One lane per `(index, sink)`: each lane's progress is its own, a batch is
//! split by index at publish, and a sink engine reads all its lanes, keeping
//! each lane's order while lanes take turns and never wait on each other.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use kernel::{ColumnName, Envelope, GenericValue, IndexMapping, IndexName, Position, TableName};
use sink::{Sink, WriteReport};
use source::RowKey;
use source::cdc::ChangeEvent;
use source::cdc::{ChangeCapture, Landed};
use source::document::{Document, DocumentBuilder, DocumentId};
use stream::{Batch, LaneItem, LaneKey, Stream};
use stream_channel::ChannelStream;
use tokio::sync::mpsc;

use super::{
    MockDocuments, MockSource, RecordingSink, mapping, sink_name, upsert, users, wait_for,
};
use crate::{BatchPolicy, IngestEngine, Level, SinkControl, SinkEngine};

/// A sink whose writes never return.
#[derive(Debug)]
struct Stalled;

#[async_trait]
impl Sink for Stalled {
    async fn write(&self, _: &[Envelope], _: bool) -> sink::Result<WriteReport> {
        std::future::pending().await
    }

    async fn is_seeded(&self, _: &IndexName) -> sink::Result<bool> {
        Ok(true)
    }
}

/// The seq just past what `landed` says is landed.
fn bound(landed: Landed) -> u64 {
    match landed {
        Landed::Before(oldest) => oldest.seq,
        Landed::Through(last) => last.seq + 1,
        Landed::Idle => 0,
        Landed::Free => u64::MAX,
    }
}

/// Lanes hold one item, `stalled` never writes: the ingest engine blocks
/// publishing to it while `healthy` goes on writing what it already took.
/// Everything `healthy` wrote must be what its lane reaches.
#[tokio::test]
async fn a_healthy_lane_reaches_what_it_landed_while_a_sibling_lane_is_full() {
    let (healthy, stalled) = (sink_name("healthy"), sink_name("stalled"));
    let stream = Arc::new(ChannelStream::over(
        1,
        [users()],
        [healthy.clone(), stalled.clone()],
    ));
    let source = Arc::new(MockSource::new((0..60).map(upsert).collect()));
    let ingest = IngestEngine::new(
        Arc::clone(&source) as Arc<dyn ChangeCapture>,
        Arc::new(MockDocuments::default()) as Arc<dyn DocumentBuilder>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![healthy.clone(), stalled.clone()],
        Arc::new(crate::Progress::of(
            [users()],
            [healthy.clone(), stalled.clone()],
        )),
    )
    .with_budget(std::sync::Arc::new(crate::Budget::new(usize::MAX / 4)))
    .with_batch(BatchPolicy {
        max_changes: 1,
        max_delay: Duration::from_millis(1),
    });
    let progress = ingest.progress();
    let recording = Arc::new(RecordingSink::seeded(true));
    let ops = Arc::clone(&recording.ops);
    let mut tasks = Vec::new();
    for (name, sink) in [
        (healthy.clone(), recording as Arc<dyn Sink>),
        (stalled.clone(), Arc::new(Stalled) as Arc<dyn Sink>),
    ] {
        let engine = SinkEngine::new(
            name,
            sink,
            Arc::clone(&stream) as Arc<dyn Stream>,
            vec![mapping()],
            Arc::clone(&progress),
        );
        engine
            .stage(source::cdc::Continuity::Resumed)
            .await
            .unwrap();
        tasks.push(tokio::spawn(async move {
            let (_keep, mut control) = mpsc::channel::<SinkControl>(1);
            engine.run(&mut control).await
        }));
    }
    let run = tokio::spawn(async move { ingest.run().await });

    wait_for(|| ops.lock().unwrap().len() >= 3).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let written = ops.lock().unwrap().len() as u64;
    let reached = progress
        .lane(&LaneKey::new(users(), healthy.clone()), Level::Applied)
        .unwrap();
    assert!(
        bound(reached) >= written,
        "the healthy sink wrote positions 0..{written}, its lane says {reached:?}"
    );
    assert_eq!(
        progress.lane(&LaneKey::new(users(), stalled.clone()), Level::Applied),
        Some(Landed::Before(Position::new(0))),
        "the stalled lane still pins at its first item"
    );
    assert_eq!(progress.landed(), Landed::Before(Position::new(0)));

    run.abort();
    for task in tasks {
        task.abort();
    }
}

fn orders() -> IndexName {
    IndexName::try_new("orders").unwrap()
}

fn row(id: i64) -> RowKey {
    RowKey(vec![(
        ColumnName::try_new("id").unwrap(),
        GenericValue::BigInt(id),
    )])
}

/// A change to `table` (`users` or `orders`), whose document is the row in
/// the index of the same name.
fn change(table: &str, id: i64) -> ChangeEvent {
    ChangeEvent::Upsert {
        table: TableName::try_new(table).unwrap(),
        key: row(id),
        before: None,
        after: None,
    }
}

fn index_mapping(index: IndexName) -> IndexMapping {
    IndexMapping {
        index,
        hash: kernel::ContentHash::new(1),
        fields: Vec::new(),
    }
}

/// Two indexes, each rooted at the table of its name.
#[derive(Debug)]
struct TwoIndexes;

#[async_trait]
impl DocumentBuilder for TwoIndexes {
    async fn resolve(
        &self,
        table: &TableName,
        key: &RowKey,
        _: Option<&source::RowImage>,
        _: Option<&source::RowImage>,
    ) -> source::Result<Vec<DocumentId>> {
        Ok(vec![DocumentId {
            index: IndexName::try_new(table.as_ref()).unwrap(),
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
        vec![orders(), users()]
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
        Ok(vec![index_mapping(orders()), index_mapping(users())])
    }
}

/// Records each write as the index of its envelopes and their ids, and
/// holds every write of `held` until released.
#[derive(Debug, Default)]
struct ByIndex {
    writes: Mutex<Vec<(String, Vec<String>)>>,
    held: Option<IndexName>,
    seeded: Mutex<Vec<String>>,
}

impl ByIndex {
    fn holding(index: IndexName) -> Self {
        Self {
            held: Some(index),
            ..Self::default()
        }
    }

    fn writes(&self) -> Vec<(String, Vec<String>)> {
        self.writes.lock().unwrap().clone()
    }
}

#[async_trait]
impl Sink for ByIndex {
    async fn write(&self, envelopes: &[Envelope], _: bool) -> sink::Result<WriteReport> {
        let Some(first) = envelopes.first() else {
            return Ok(WriteReport::clean());
        };
        assert!(
            envelopes.iter().all(|e| e.index == first.index),
            "an item holds one index's documents"
        );
        if self.held.as_ref() == Some(&first.index) {
            std::future::pending::<()>().await;
        }
        self.writes.lock().unwrap().push((
            first.index.to_string(),
            envelopes.iter().map(|e| e.id.clone()).collect(),
        ));
        Ok(WriteReport::clean())
    }

    async fn is_seeded(&self, _: &IndexName) -> sink::Result<bool> {
        Ok(true)
    }

    async fn mark_seeded(&self, index: &IndexName) -> sink::Result<()> {
        self.seeded.lock().unwrap().push(index.to_string());
        Ok(())
    }
}

/// The ingest engine over two indexes and one sink, run until its live
/// stream ends.
async fn run_two_indexes(
    changes: Vec<ChangeEvent>,
    max_changes: usize,
    sink: Arc<ByIndex>,
) -> Arc<crate::Progress> {
    let primary = sink_name("primary");
    let indexes = [orders(), users()];
    let stream = Arc::new(ChannelStream::over(64, indexes.clone(), [primary.clone()]));
    let progress = Arc::new(crate::Progress::of(indexes, [primary.clone()]));
    let engine = SinkEngine::new(
        primary.clone(),
        sink as Arc<dyn Sink>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![index_mapping(orders()), index_mapping(users())],
        Arc::clone(&progress),
    );
    engine
        .stage(source::cdc::Continuity::Resumed)
        .await
        .unwrap();
    let task = tokio::spawn(async move {
        let (_keep, mut control) = mpsc::channel::<SinkControl>(1);
        engine.run(&mut control).await
    });
    IngestEngine::new(
        Arc::new(MockSource::new(changes)) as Arc<dyn ChangeCapture>,
        Arc::new(TwoIndexes) as Arc<dyn DocumentBuilder>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![primary],
        Arc::clone(&progress),
    )
    .with_budget(std::sync::Arc::new(crate::Budget::new(usize::MAX / 4)))
    .with_batch(BatchPolicy {
        max_changes,
        max_delay: Duration::from_secs(5),
    })
    .run()
    .await
    .unwrap();
    wait_for(|| stream.is_idle()).await;
    task.abort();
    progress
}

/// Each index is built by its own builder (ADR 0012 stage 8a, 6b-1c): its
/// lane gets that index's documents alone, `users`' two changes in one batch
/// of its own, and the quiet `orders` lane pins nothing: with nothing
/// outstanding it answers through what the reader routed.
#[tokio::test]
async fn a_batch_is_split_by_index_and_a_quiet_index_pins_nothing() {
    let sink = Arc::new(ByIndex::default());
    let progress = run_two_indexes(
        vec![change("users", 1), change("orders", 2), change("users", 3)],
        2,
        Arc::clone(&sink),
    )
    .await;

    let mut writes = sink.writes();
    writes.sort();
    assert_eq!(
        writes,
        [
            ("orders".to_owned(), vec!["2".to_owned()]),
            ("users".to_owned(), vec!["1".to_owned(), "3".to_owned()]),
        ],
        "one item per batch of each index"
    );
    let lane = |index| LaneKey::new(index, sink_name("primary"));
    assert_eq!(
        progress.lane(&lane(orders()), Level::Applied),
        Some(Landed::Through(Position::new(2))),
        "orders has nothing outstanding: its lane is through the run's last change"
    );
    assert_eq!(progress.landed(), Landed::Through(Position::new(2)));
}

/// One index's writes never return; the other index's lane goes on writing,
/// its progress moves, and only confirmation waits on the stalled lane.
#[tokio::test]
async fn a_stalled_index_holds_back_neither_its_siblings_writes_nor_its_progress() {
    let sink = Arc::new(ByIndex::holding(orders()));
    let primary = sink_name("primary");
    let indexes = [orders(), users()];
    let stream = Arc::new(ChannelStream::over(64, indexes.clone(), [primary.clone()]));
    let progress = Arc::new(crate::Progress::of(indexes, [primary.clone()]));
    let engine = SinkEngine::new(
        primary.clone(),
        Arc::clone(&sink) as Arc<dyn Sink>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![index_mapping(orders()), index_mapping(users())],
        Arc::clone(&progress),
    )
    .with_writes(4);
    engine
        .stage(source::cdc::Continuity::Resumed)
        .await
        .unwrap();
    let task = tokio::spawn(async move {
        let (_keep, mut control) = mpsc::channel::<SinkControl>(1);
        engine.run(&mut control).await
    });
    let ingest = IngestEngine::new(
        Arc::new(MockSource::new(
            (1..=6)
                .map(|id| change(if id % 2 == 0 { "orders" } else { "users" }, id))
                .collect(),
        )) as Arc<dyn ChangeCapture>,
        Arc::new(TwoIndexes) as Arc<dyn DocumentBuilder>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![primary.clone()],
        Arc::clone(&progress),
    )
    .with_budget(std::sync::Arc::new(crate::Budget::new(usize::MAX / 4)))
    .with_batch(BatchPolicy {
        max_changes: 1,
        max_delay: Duration::from_millis(1),
    });
    let run = tokio::spawn(async move { ingest.run().await });

    wait_for(|| sink.writes().len() == 3).await;
    assert_eq!(
        sink.writes()
            .iter()
            .map(|(_, ids)| ids.join(","))
            .collect::<Vec<_>>(),
        ["1", "3", "5"],
        "every users item is written, orders 2 is still in flight"
    );
    let users_lane = LaneKey::new(users(), primary.clone());
    wait_for(|| {
        progress.lane(&users_lane, Level::Applied) == Some(Landed::Through(Position::new(5)))
    })
    .await;
    assert_eq!(
        progress.lane(&LaneKey::new(orders(), primary), Level::Applied),
        Some(Landed::Before(Position::new(1))),
        "orders 2 is the oldest item it hasn't landed"
    );
    assert_eq!(progress.landed(), Landed::Before(Position::new(1)));
    run.abort();
    task.abort();
}

/// Lanes take turns: with one write at a time and a backlog on one index,
/// the other index's item is not left behind the backlog.
#[tokio::test]
async fn lanes_take_turns_so_a_backlog_on_one_index_does_not_starve_another() {
    let sink = Arc::new(ByIndex::default());
    let primary = sink_name("primary");
    let indexes = [orders(), users()];
    let stream = Arc::new(ChannelStream::over(64, indexes.clone(), [primary.clone()]));
    let progress = Arc::new(crate::Progress::of(indexes, [primary.clone()]));
    let item = |index: IndexName, position: u64| {
        LaneItem::Batch(Batch {
            key: Some(stream::ItemKey::new(position)),
            position: Some(Position::new(position)),
            envelopes: vec![Envelope::upsert(
                index,
                position.to_string(),
                GenericValue::Map(BTreeMap::new()),
                Some(Position::new(position)),
                chrono::Utc::now(),
            )]
            .into(),
            hold: Default::default(),
            walked: None,
            ticket: None,
            ..Default::default()
        })
    };
    let orders_lane = stream
        .lane(&LaneKey::new(orders(), primary.clone()))
        .unwrap()
        .producer;
    let users_lane = stream
        .lane(&LaneKey::new(users(), primary.clone()))
        .unwrap()
        .producer;
    for position in 0..10 {
        orders_lane.publish(item(orders(), position)).await.unwrap();
    }
    users_lane.publish(item(users(), 10)).await.unwrap();

    // Past its first landings: a fresh engine writes each lane's front alone
    // until it lands, which alternates the lanes by itself. One item per
    // write, so the order of writes is the order of grants.
    let engine = SinkEngine::new(
        primary,
        Arc::clone(&sink) as Arc<dyn Sink>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![index_mapping(orders()), index_mapping(users())],
        progress,
    )
    .with_write_documents(1);
    engine.set_blame(crate::sink_engine::Blame::Nobody);
    let task = tokio::spawn(async move {
        let (_keep, mut control) = mpsc::channel::<SinkControl>(1);
        engine.run(&mut control).await
    });
    wait_for(|| sink.writes().len() == 11).await;
    task.abort();
    let at = sink
        .writes()
        .iter()
        .position(|(index, _)| index == "users")
        .unwrap();
    assert!(
        at <= 2,
        "the users item waited behind {at} orders items: {:?}",
        sink.writes()
    );
    let orders_ids: Vec<String> = sink
        .writes()
        .into_iter()
        .filter(|(index, _)| index == "orders")
        .flat_map(|(_, ids)| ids)
        .collect();
    assert_eq!(
        orders_ids,
        (0..10).map(|p| p.to_string()).collect::<Vec<_>>(),
        "a lane keeps its order"
    );
}

/// A `SnapshotComplete` is a barrier on its own lane: it waits for the
/// backfill before it on that lane, and another lane's items and snapshot go
/// on meanwhile.
#[tokio::test]
async fn a_snapshot_complete_waits_only_for_its_own_lane() {
    let sink = Arc::new(ByIndex::holding(orders()));
    let primary = sink_name("primary");
    let indexes = [orders(), users()];
    let stream = Arc::new(ChannelStream::over(64, indexes.clone(), [primary.clone()]));
    let progress = Arc::new(crate::Progress::of(indexes, [primary.clone()]));
    let backfill = |index: IndexName, id: &str| {
        LaneItem::Batch(Batch {
            key: None,
            position: None,
            envelopes: vec![Envelope::upsert(
                index,
                id,
                GenericValue::Map(BTreeMap::new()),
                None,
                chrono::Utc::now(),
            )]
            .into(),
            hold: Default::default(),
            walked: None,
            ticket: None,
            ..Default::default()
        })
    };
    let lane = |index: IndexName| {
        stream
            .lane(&LaneKey::new(index, primary.clone()))
            .unwrap()
            .producer
    };
    let (orders_lane, users_lane) = (lane(orders()), lane(users()));
    orders_lane.publish(backfill(orders(), "o")).await.unwrap();
    orders_lane
        .publish(LaneItem::SnapshotComplete {
            index: orders(),
            ticket: stream::Ticket::new(1),
        })
        .await
        .unwrap();
    users_lane.publish(backfill(users(), "u")).await.unwrap();
    users_lane
        .publish(LaneItem::SnapshotComplete {
            index: users(),
            ticket: stream::Ticket::new(1),
        })
        .await
        .unwrap();

    let engine = SinkEngine::new(
        primary,
        Arc::clone(&sink) as Arc<dyn Sink>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![index_mapping(orders()), index_mapping(users())],
        progress,
    )
    .with_writes(4);
    let task = tokio::spawn(async move {
        let (_keep, mut control) = mpsc::channel::<SinkControl>(1);
        engine.run(&mut control).await
    });
    wait_for(|| sink.seeded.lock().unwrap().len() == 1).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(*sink.seeded.lock().unwrap(), ["users"]);
    assert_eq!(sink.writes(), [("users".to_owned(), vec!["u".to_owned()])]);
    task.abort();
}

/// A sink whose every write takes a few milliseconds.
#[derive(Debug, Default)]
struct Slow {
    writes: Mutex<Vec<(String, Vec<String>)>>,
}

#[async_trait]
impl Sink for Slow {
    async fn write(&self, envelopes: &[Envelope], _: bool) -> sink::Result<WriteReport> {
        tokio::time::sleep(Duration::from_millis(10)).await;
        if let Some(first) = envelopes.first() {
            self.writes.lock().unwrap().push((
                first.index.to_string(),
                envelopes.iter().map(|e| e.id.clone()).collect(),
            ));
        }
        Ok(WriteReport::clean())
    }

    async fn is_seeded(&self, _: &IndexName) -> sink::Result<bool> {
        Ok(true)
    }
}

/// A live item arriving on a quiet lane while another lane has a
/// backlog in the window is written within a write or two, not after the
/// backlog's whole look-ahead.
async fn a_late_live_item_on_a_quiet_lane(backlog_live: bool) -> usize {
    let sink = Arc::new(Slow::default());
    let primary = sink_name("primary");
    let indexes = [orders(), users()];
    let stream = Arc::new(ChannelStream::over(256, indexes.clone(), [primary.clone()]));
    let progress = Arc::new(crate::Progress::of(indexes, [primary.clone()]));
    let item = |index: IndexName, id: u64, position: Option<u64>| {
        LaneItem::Batch(Batch {
            key: position.map(stream::ItemKey::new),
            position: position.map(Position::new),
            envelopes: vec![Envelope::upsert(
                index,
                id.to_string(),
                GenericValue::Map(BTreeMap::new()),
                position.map(Position::new),
                chrono::Utc::now(),
            )]
            .into(),
            hold: Default::default(),
            walked: None,
            ticket: None,
            ..Default::default()
        })
    };
    let orders_lane = stream
        .lane(&LaneKey::new(orders(), primary.clone()))
        .unwrap()
        .producer;
    let users_lane = stream
        .lane(&LaneKey::new(users(), primary.clone()))
        .unwrap()
        .producer;
    users_lane
        .publish(item(users(), 500, Some(500)))
        .await
        .unwrap();
    for id in 0..60 {
        orders_lane
            .publish(item(orders(), id, backlog_live.then_some(id)))
            .await
            .unwrap();
    }
    let engine = SinkEngine::new(
        primary,
        Arc::clone(&sink) as Arc<dyn Sink>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![index_mapping(orders()), index_mapping(users())],
        progress,
    )
    .with_write_documents(1);
    let task = tokio::spawn(async move {
        let (_keep, mut control) = mpsc::channel::<SinkControl>(1);
        engine.run(&mut control).await
    });
    wait_for(|| sink.writes.lock().unwrap().len() >= 3).await;
    assert!(
        sink.writes
            .lock()
            .unwrap()
            .iter()
            .any(|(i, _)| i == "users"),
        "users landed once"
    );
    let before = sink.writes.lock().unwrap().len();
    users_lane
        .publish(item(users(), 1000, Some(1000)))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !sink
            .writes
            .lock()
            .unwrap()
            .iter()
            .any(|(_, ids)| ids == &["1000".to_owned()])
        {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
    task.abort();
    let at = sink
        .writes
        .lock()
        .unwrap()
        .iter()
        .position(|(_, ids)| ids == &["1000".to_owned()])
        .unwrap();
    at - before
}

#[tokio::test]
async fn a_late_live_item_is_not_left_behind_another_lanes_backfill() {
    let waited = a_late_live_item_on_a_quiet_lane(false).await;
    assert!(
        waited <= 2,
        "the live users item waited behind {waited} orders backfill writes"
    );
}

#[tokio::test]
async fn a_late_live_item_is_not_left_behind_another_lanes_live_backlog() {
    let waited = a_late_live_item_on_a_quiet_lane(true).await;
    assert!(
        waited <= 2,
        "the live users item waited behind {waited} orders live writes"
    );
}

/// Orders' first write lands (the fresh engine's barrier opens),
/// every later orders write never returns.
#[derive(Debug, Default)]
struct StallsAfterFirst {
    writes: Mutex<Vec<(String, Vec<String>)>>,
}

impl StallsAfterFirst {
    fn writes(&self) -> Vec<(String, Vec<String>)> {
        self.writes.lock().unwrap().clone()
    }
}

#[async_trait]
impl Sink for StallsAfterFirst {
    async fn write(&self, envelopes: &[Envelope], _: bool) -> sink::Result<WriteReport> {
        let Some(first) = envelopes.first() else {
            return Ok(WriteReport::clean());
        };
        if first.index == orders() && first.id != "0" {
            std::future::pending::<()>().await;
        }
        self.writes.lock().unwrap().push((
            first.index.to_string(),
            envelopes.iter().map(|e| e.id.clone()).collect(),
        ));
        Ok(WriteReport::clean())
    }

    async fn is_seeded(&self, _: &IndexName) -> sink::Result<bool> {
        Ok(true)
    }
}

/// An index whose writes never return, with more items than the
/// sink has write slots, must still leave its sibling index a slot.
#[tokio::test]
async fn a_stalled_index_with_a_backlog_leaves_its_sibling_a_slot() {
    let sink = Arc::new(StallsAfterFirst::default());
    let primary = sink_name("primary");
    let indexes = [orders(), users()];
    let stream = Arc::new(ChannelStream::over(64, indexes.clone(), [primary.clone()]));
    let progress = Arc::new(crate::Progress::of(indexes, [primary.clone()]));
    let item = |index: IndexName, position: u64| {
        LaneItem::Batch(Batch {
            key: Some(stream::ItemKey::new(position)),
            position: Some(Position::new(position)),
            envelopes: vec![Envelope::upsert(
                index,
                position.to_string(),
                GenericValue::Map(BTreeMap::new()),
                Some(Position::new(position)),
                chrono::Utc::now(),
            )]
            .into(),
            hold: Default::default(),
            walked: None,
            ticket: None,
            ..Default::default()
        })
    };
    let lane = |index: IndexName| {
        stream
            .lane(&LaneKey::new(index, primary.clone()))
            .unwrap()
            .producer
    };
    let (orders_lane, users_lane) = (lane(orders()), lane(users()));
    for position in 0..6 {
        orders_lane.publish(item(orders(), position)).await.unwrap();
    }
    let engine = SinkEngine::new(
        primary.clone(),
        Arc::clone(&sink) as Arc<dyn Sink>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![index_mapping(orders()), index_mapping(users())],
        progress,
    )
    .with_writes(4)
    .with_write_documents(1);
    let task = tokio::spawn(async move {
        let (_keep, mut control) = mpsc::channel::<SinkControl>(1);
        engine.run(&mut control).await
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    users_lane.publish(item(users(), 10)).await.unwrap();
    wait_for(|| sink.writes().iter().any(|(index, _)| index == "users")).await;
    task.abort();
}

/// An engine whose stream has a lane its `Progress` doesn't keep refuses to
/// run: what it routed there could never hold confirmation back.
#[tokio::test]
async fn a_lane_missing_from_the_progress_is_refused() {
    let primary = sink_name("primary");
    let stream = Arc::new(ChannelStream::over(
        64,
        [orders(), users()],
        [primary.clone()],
    ));
    let progress = Arc::new(crate::Progress::of([users()], [primary.clone()]));
    let ingest = IngestEngine::new(
        Arc::new(MockSource::new(Vec::new())) as Arc<dyn ChangeCapture>,
        Arc::new(TwoIndexes) as Arc<dyn DocumentBuilder>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![primary.clone()],
        Arc::clone(&progress),
    );
    assert!(matches!(
        ingest.run().await,
        Err(crate::EngineError::LaneNotInProgress(lane)) if lane == "orders/primary"
    ));
    let sink = SinkEngine::new(
        primary,
        Arc::new(ByIndex::default()) as Arc<dyn Sink>,
        stream as Arc<dyn Stream>,
        vec![index_mapping(orders()), index_mapping(users())],
        progress,
    );
    let (_keep, mut control) = mpsc::channel::<SinkControl>(1);
    assert!(matches!(
        sink.run(&mut control).await,
        Err(crate::EngineError::LaneNotInProgress(_))
    ));
}

/// An ordered sink (stdout) whose writes wait for a release, recording each
/// write's index and position.
#[derive(Debug)]
struct OrderedGate {
    open: tokio::sync::Semaphore,
    writes: Mutex<Vec<(String, u64)>>,
}

#[async_trait]
impl Sink for OrderedGate {
    async fn write(&self, envelopes: &[Envelope], _: bool) -> sink::Result<WriteReport> {
        let Some(first) = envelopes.first() else {
            return Ok(WriteReport::clean());
        };
        self.open.acquire().await.unwrap().forget();
        self.writes.lock().unwrap().push((
            first.index.to_string(),
            first.position.map_or(u64::MAX, |position| position.seq),
        ));
        Ok(WriteReport::clean())
    }

    async fn is_seeded(&self, _: &IndexName) -> sink::Result<bool> {
        Ok(true)
    }

    fn ordered(&self) -> bool {
        true
    }
}

/// An ordered sink gets live changes across indexes in position order: an
/// item queued on a lane whose write was in flight is not passed by a later
/// item another lane delivered meanwhile.
#[tokio::test]
async fn an_ordered_sink_writes_live_items_across_lanes_in_position_order() {
    let sink = Arc::new(OrderedGate {
        open: tokio::sync::Semaphore::new(0),
        writes: Mutex::default(),
    });
    let primary = sink_name("primary");
    let indexes = [orders(), users()];
    let stream = Arc::new(ChannelStream::over(64, indexes.clone(), [primary.clone()]));
    let progress = Arc::new(crate::Progress::of(indexes, [primary.clone()]));
    let item = |index: IndexName, position: u64| {
        LaneItem::Batch(Batch {
            key: Some(stream::ItemKey::new(position)),
            position: Some(Position::new(position)),
            envelopes: vec![Envelope::upsert(
                index,
                position.to_string(),
                GenericValue::Map(BTreeMap::new()),
                Some(Position::new(position)),
                chrono::Utc::now(),
            )]
            .into(),
            hold: Default::default(),
            walked: None,
            ticket: None,
            ..Default::default()
        })
    };
    let lane = |index: IndexName| {
        stream
            .lane(&LaneKey::new(index, primary.clone()))
            .unwrap()
            .producer
    };
    let (orders_lane, users_lane) = (lane(orders()), lane(users()));
    let engine = SinkEngine::new(
        primary,
        Arc::clone(&sink) as Arc<dyn Sink>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![index_mapping(orders()), index_mapping(users())],
        progress,
    );
    engine.set_blame(crate::sink_engine::Blame::Nobody);
    let task = tokio::spawn(async move {
        let (_keep, mut control) = mpsc::channel::<SinkControl>(1);
        engine.run(&mut control).await
    });
    // orders 0 is being written; orders 1 waits behind it on its lane, and
    // users 2 arrives on a lane with nothing in flight.
    orders_lane.publish(item(orders(), 0)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    orders_lane.publish(item(orders(), 1)).await.unwrap();
    users_lane.publish(item(users(), 2)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    sink.open.add_permits(3);
    wait_for(|| sink.writes.lock().unwrap().len() == 3).await;
    task.abort();
    let positions: Vec<u64> = sink
        .writes
        .lock()
        .unwrap()
        .iter()
        .map(|(_, position)| *position)
        .collect();
    assert_eq!(positions, [0, 1, 2]);
}

/// A sink with refresh off (`refresh_interval = "-1"`): a write that isn't
/// caught up is searchable only once a later caught-up write covers it.
/// `orders` writes never return; `users` write `1` returns after write `2`.
#[derive(Debug, Default)]
struct DeferredRefresh {
    caught_up: Mutex<Vec<bool>>,
}

#[async_trait]
impl Sink for DeferredRefresh {
    async fn write(&self, envelopes: &[Envelope], caught_up: bool) -> sink::Result<WriteReport> {
        self.caught_up.lock().unwrap().push(caught_up);
        if let Some(first) = envelopes.first() {
            if first.index == orders() {
                std::future::pending::<()>().await;
            }
            if first.id == "1" {
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        }
        Ok(WriteReport::clean().visible(if caught_up {
            sink::Visibility::Immediate
        } else {
            sink::Visibility::Deferred
        }))
    }

    async fn is_seeded(&self, _: &IndexName) -> sink::Result<bool> {
        Ok(true)
    }
}

/// A lane that goes quiet makes its own last writes searchable, even while
/// another lane's write never returns: write `1` of users came back after
/// the caught-up write `2` was granted, so only a caught-up write after it
/// covers it.
#[tokio::test]
async fn a_quiet_lane_makes_its_last_writes_searchable_beside_a_stalled_lane() {
    let sink = Arc::new(DeferredRefresh::default());
    let primary = sink_name("primary");
    let indexes = [orders(), users()];
    let stream = Arc::new(ChannelStream::over(64, indexes.clone(), [primary.clone()]));
    let progress = Arc::new(crate::Progress::of(indexes, [primary.clone()]));
    let item = |index: IndexName, position: u64| {
        LaneItem::Batch(Batch {
            key: Some(stream::ItemKey::new(position)),
            position: Some(Position::new(position)),
            envelopes: vec![Envelope::upsert(
                index,
                position.to_string(),
                GenericValue::Map(BTreeMap::new()),
                Some(Position::new(position)),
                chrono::Utc::now(),
            )]
            .into(),
            hold: Default::default(),
            walked: None,
            ticket: None,
            ..Default::default()
        })
    };
    let publish = |index: IndexName, position: u64| {
        let stream = Arc::clone(&stream);
        let progress = Arc::clone(&progress);
        let primary = primary.clone();
        async move {
            let lane = LaneKey::new(index.clone(), primary);
            stream
                .lane(&lane)
                .unwrap()
                .producer
                .publish(item(index, position))
                .await
                .unwrap();
            progress.published(
                &lane,
                stream::ItemKey::new(position),
                Position::new(position),
                Position::new(position),
            );
        }
    };
    publish(orders(), 0).await;
    publish(users(), 1).await;
    publish(users(), 2).await;
    let engine = SinkEngine::new(
        primary.clone(),
        Arc::clone(&sink) as Arc<dyn Sink>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![index_mapping(orders()), index_mapping(users())],
        Arc::clone(&progress),
    )
    .with_writes(4)
    .with_write_documents(1);
    engine.set_blame(crate::sink_engine::Blame::Nobody);
    let task = tokio::spawn(async move {
        let (_keep, mut control) = mpsc::channel::<SinkControl>(1);
        engine.run(&mut control).await
    });
    let users_lane = LaneKey::new(users(), primary);
    wait_for(|| {
        progress.lane(&users_lane, Level::Searchable) == Some(Landed::Through(Position::new(2)))
    })
    .await;
    task.abort();
}

/// Records each write's parts' indexes and the indexes it was caught up for.
#[derive(Debug, Default)]
struct Scopes {
    writes: Mutex<Vec<(Vec<String>, Vec<String>)>>,
}

#[async_trait]
impl Sink for Scopes {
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
        caught_up: sink::CaughtUp<'_>,
    ) -> sink::Result<WriteReport> {
        tokio::time::sleep(Duration::from_millis(5)).await;
        let indexes = parts
            .iter()
            .filter_map(|part| part.first())
            .map(|envelope| envelope.index.to_string())
            .collect();
        let scope = match caught_up {
            sink::CaughtUp::No => Vec::new(),
            sink::CaughtUp::Indexes(indexes) => indexes.iter().map(ToString::to_string).collect(),
            sink::CaughtUp::All => vec!["*".to_owned()],
        };
        self.writes.lock().unwrap().push((indexes, scope));
        Ok(WriteReport::clean())
    }

    async fn is_seeded(&self, _: &IndexName) -> sink::Result<bool> {
        Ok(true)
    }
}

/// A trickle on one index while another drains a backlog: the trickle's
/// writes are caught up for their own index only, so they refresh nothing
/// of the backlog's index, and no write is caught up for the whole sink.
#[tokio::test]
async fn a_caught_up_write_names_only_its_own_quiet_lanes() {
    let sink = Arc::new(Scopes::default());
    let primary = sink_name("primary");
    let indexes = [orders(), users()];
    let stream = Arc::new(ChannelStream::over(256, indexes.clone(), [primary.clone()]));
    let progress = Arc::new(crate::Progress::of(indexes, [primary.clone()]));
    let item = |index: IndexName, position: u64| {
        LaneItem::Batch(Batch {
            key: Some(stream::ItemKey::new(position)),
            position: Some(Position::new(position)),
            envelopes: vec![Envelope::upsert(
                index,
                position.to_string(),
                GenericValue::Map(BTreeMap::new()),
                Some(Position::new(position)),
                chrono::Utc::now(),
            )]
            .into(),
            hold: Default::default(),
            walked: None,
            ticket: None,
            ..Default::default()
        })
    };
    let lane = |index: IndexName| {
        stream
            .lane(&LaneKey::new(index, primary.clone()))
            .unwrap()
            .producer
    };
    let (orders_lane, users_lane) = (lane(orders()), lane(users()));
    for position in 0..40 {
        orders_lane.publish(item(orders(), position)).await.unwrap();
    }
    let engine = SinkEngine::new(
        primary,
        Arc::clone(&sink) as Arc<dyn Sink>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![index_mapping(orders()), index_mapping(users())],
        progress,
    )
    .with_writes(2)
    .with_write_documents(1);
    engine.set_blame(crate::sink_engine::Blame::Nobody);
    let task = tokio::spawn(async move {
        let (_keep, mut control) = mpsc::channel::<SinkControl>(1);
        engine.run(&mut control).await
    });
    for position in 100..103 {
        tokio::time::sleep(Duration::from_millis(15)).await;
        users_lane.publish(item(users(), position)).await.unwrap();
    }
    wait_for(|| stream.is_idle()).await;
    task.abort();
    let writes = sink.writes.lock().unwrap().clone();
    let users_writes: Vec<_> = writes
        .iter()
        .filter(|(indexes, _)| indexes == &["users".to_owned()])
        .collect();
    assert_eq!(users_writes.len(), 3, "{writes:?}");
    for (_, scope) in &users_writes {
        assert_eq!(scope, &["users".to_owned()], "{writes:?}");
    }
    assert!(
        writes
            .iter()
            .all(|(_, scope)| !scope.contains(&"*".to_owned())),
        "{writes:?}"
    );
}

/// Resolves every change to nothing: a builder the reader must not resolve
/// with once it has a resolver of its own.
#[derive(Debug)]
struct ResolvesNothing;

#[async_trait]
impl DocumentBuilder for ResolvesNothing {
    async fn resolve(
        &self,
        _: &TableName,
        _: &RowKey,
        _: Option<&source::RowImage>,
        _: Option<&source::RowImage>,
    ) -> source::Result<Vec<DocumentId>> {
        Ok(Vec::new())
    }

    async fn build(&self, id: &DocumentId) -> source::Result<Document> {
        TwoIndexes.build(id).await
    }

    fn backfill_indexes(&self) -> Vec<IndexName> {
        TwoIndexes.backfill_indexes()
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

/// Changes are resolved by the resolver (its own connection), documents
/// built by the document builder.
#[tokio::test]
async fn changes_are_resolved_by_the_resolver() {
    let sink = Arc::new(ByIndex::default());
    let primary = sink_name("primary");
    let indexes = [orders(), users()];
    let stream = Arc::new(ChannelStream::over(64, indexes.clone(), [primary.clone()]));
    let progress = Arc::new(crate::Progress::of(indexes, [primary.clone()]));
    let engine = SinkEngine::new(
        primary.clone(),
        Arc::clone(&sink) as Arc<dyn Sink>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![index_mapping(orders()), index_mapping(users())],
        Arc::clone(&progress),
    );
    engine
        .stage(source::cdc::Continuity::Resumed)
        .await
        .unwrap();
    let task = tokio::spawn(async move {
        let (_keep, mut control) = mpsc::channel::<SinkControl>(1);
        engine.run(&mut control).await
    });
    IngestEngine::new(
        Arc::new(MockSource::new(vec![change("users", 1)])) as Arc<dyn ChangeCapture>,
        Arc::new(ResolvesNothing) as Arc<dyn DocumentBuilder>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![primary],
        progress,
    )
    .with_resolver(Some(Arc::new(TwoIndexes) as Arc<dyn DocumentBuilder>))
    .run()
    .await
    .unwrap();
    wait_for(|| stream.is_idle()).await;
    task.abort();
    assert_eq!(sink.writes(), [("users".to_owned(), vec!["1".to_owned()])]);
}

/// A lane whose live item is still waiting for room is not answered past
/// it: only a lane the batch has nothing for is told it was skipped, and a
/// lane with an item registers as its own send returns; until then its
/// index's pending build holds it before the batch's change. (Calling `skipped`
/// for every lane would let a fence on this lane pass, and the source
/// confirm, past a batch not written.)
#[tokio::test]
async fn a_lane_whose_live_item_is_blocked_answers_no_further_than_before() {
    let primary = sink_name("primary");
    let indexes = [orders(), users()];
    let stream = Arc::new(ChannelStream::over(2, indexes.clone(), [primary.clone()]));
    let progress = Arc::new(crate::Progress::of(indexes, [primary.clone()]));
    let users_lane = LaneKey::new(users(), primary.clone());
    // The users lane holds one item and nothing reads it: the live batch's
    // send waits for room.
    stream
        .lane(&users_lane)
        .unwrap()
        .producer
        .publish(LaneItem::Batch(Batch {
            key: None,
            position: None,
            envelopes: Vec::new().into(),
            hold: Default::default(),
            walked: None,
            ticket: None,
            ..Default::default()
        }))
        .await
        .unwrap();
    let before = progress.lane(&users_lane, Level::Applied);
    let ingest = IngestEngine::new(
        Arc::new(MockSource::new(vec![change("users", 1)])) as Arc<dyn ChangeCapture>,
        Arc::new(TwoIndexes) as Arc<dyn DocumentBuilder>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![primary.clone()],
        Arc::clone(&progress),
    );
    let run = tokio::spawn(async move { ingest.run().await });
    // The orders lane is told it was skipped once the batch is built: wait
    // for that, so the users lane's send is the one still waiting.
    let orders_lane = LaneKey::new(orders(), primary);
    wait_for(|| {
        matches!(
            progress.lane(&orders_lane, Level::Applied),
            Some(Landed::Through(_))
        )
    })
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!run.is_finished(), "the users lane's send waits for room");
    assert_eq!(before, Some(Landed::Idle));
    assert_eq!(
        progress.lane(&users_lane, Level::Applied),
        Some(Landed::Before(Position::new(0))),
        "the blocked lane is held before the batch's change: its index's build isn't \
         registered on it"
    );
    assert!(
        !matches!(progress.landed(), Landed::Through(_)),
        "confirmation doesn't pass the blocked batch: {:?}",
        progress.landed()
    );
    run.abort();
}

/// Like the OpenSearch sink, one caught-up refresh at a time: a caught-up
/// write over `orders` (slow) or an empty one takes `refreshing` for its
/// whole length. Every write that carries documents is searchable only after
/// a caught-up write, so a lane going quiet sends one.
#[derive(Debug, Default)]
struct OneRefreshAtATime {
    refreshing: tokio::sync::Mutex<()>,
}

#[async_trait]
impl Sink for OneRefreshAtATime {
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
        caught_up: sink::CaughtUp<'_>,
    ) -> sink::Result<WriteReport> {
        let empty = parts.iter().all(|part| part.is_empty());
        let orders_part = parts
            .iter()
            .any(|part| part.first().is_some_and(|e| e.index == orders()));
        if caught_up.is_caught_up() && (empty || orders_part) {
            let _refreshing = self.refreshing.lock().await;
            if orders_part {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        Ok(WriteReport::clean().visible(if empty {
            sink::Visibility::Immediate
        } else {
            sink::Visibility::Deferred
        }))
    }

    async fn is_seeded(&self, _: &IndexName) -> sink::Result<bool> {
        Ok(true)
    }
}

/// A lane going quiet while another lane's caught-up write holds the sink's
/// one refresh: the quiet lane's caught-up write waits for it without
/// stopping the engine from driving the write that holds it.
#[tokio::test]
async fn a_quiet_lanes_caught_up_write_waits_beside_another_lanes_refresh() {
    let sink = Arc::new(OneRefreshAtATime::default());
    let primary = sink_name("primary");
    let indexes = [orders(), users()];
    let stream = Arc::new(ChannelStream::over(64, indexes.clone(), [primary.clone()]));
    let progress = Arc::new(crate::Progress::of(indexes, [primary.clone()]));
    for (index, position) in [(orders(), 0), (users(), 1)] {
        stream
            .lane(&LaneKey::new(index.clone(), primary.clone()))
            .unwrap()
            .producer
            .publish(LaneItem::Batch(Batch {
                key: Some(stream::ItemKey::new(position)),
                position: Some(Position::new(position)),
                envelopes: vec![Envelope::upsert(
                    index,
                    position.to_string(),
                    GenericValue::Map(BTreeMap::new()),
                    Some(Position::new(position)),
                    chrono::Utc::now(),
                )]
                .into(),
                hold: Default::default(),
                walked: None,
                ticket: None,
                ..Default::default()
            }))
            .await
            .unwrap();
    }
    let engine = SinkEngine::new(
        primary,
        Arc::clone(&sink) as Arc<dyn Sink>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![index_mapping(orders()), index_mapping(users())],
        progress,
    )
    .with_writes(2)
    .with_write_documents(1);
    engine.set_blame(crate::sink_engine::Blame::Nobody);
    let task = tokio::spawn(async move {
        let (_keep, mut control) = mpsc::channel::<SinkControl>(1);
        engine.run(&mut control).await
    });
    let drained = tokio::time::timeout(Duration::from_secs(5), async {
        while !stream.is_idle() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    task.abort();
    assert!(
        drained.is_ok(),
        "the engine stopped driving the write holding the refresh"
    );
}

/// The batches waiting on `lane`, in lane order.
async fn batches_on(stream: &ChannelStream, lane: &LaneKey) -> Vec<Batch> {
    let mut consumer = stream.lane(lane).unwrap().consumer;
    let mut batches = Vec::new();
    // Kept unacknowledged until every item is read: a handle dropped sooner
    // puts its item back on the lane.
    let mut handles = Vec::new();
    while !consumer.is_empty() {
        let (item, handle) = consumer.recv().await.unwrap().unwrap().into_parts();
        handles.push(handle);
        if let LaneItem::Batch(batch) = item {
            batches.push(batch);
        }
    }
    batches
}

/// What a sink engine sizes a merged backfill write by (issue #665): every
/// published item names the bytes of built documents its index's budget
/// charge counts, live and backfill, with one index (the hold is the charge)
/// and with several (the hold also keeps the index's outstanding record).
#[tokio::test]
async fn a_published_item_carries_its_index_charges_bytes() {
    let primary = sink_name("primary");

    let stream = Arc::new(ChannelStream::over(64, [users()], [primary.clone()]));
    let source = MockSource::new(vec![upsert(1)]).with_snapshot(vec![upsert(10), upsert(11)]);
    let documents = MockDocuments::paging(&source);
    let budget = Arc::new(crate::Budget::new(usize::MAX / 4));
    stream
        .requests()
        .unwrap()
        .producer
        .publish(stream::Request::Backfill {
            index: users(),
            sink: primary.clone(),
            after: None,
            ticket: stream::Ticket::default(),
            from_empty: false,
        })
        .await
        .unwrap();
    IngestEngine::new(
        Arc::new(source) as Arc<dyn ChangeCapture>,
        Arc::new(documents) as Arc<dyn DocumentBuilder>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![primary.clone()],
        Arc::new(crate::Progress::of([users()], [primary.clone()])),
    )
    .with_budget(Arc::clone(&budget))
    .run()
    .await
    .unwrap();
    let batches = batches_on(&stream, &LaneKey::new(users(), primary.clone())).await;
    let sized = |live: bool| -> usize {
        batches
            .iter()
            .filter(|batch| batch.position.is_some() == live)
            .map(|batch| batch.hold.bytes().expect("every item says its size"))
            .sum()
    };
    assert!(
        batches.iter().any(|batch| batch.position.is_some())
            && batches.iter().any(|batch| batch.position.is_none()),
        "a live item and a backfill item were published: {batches:?}"
    );
    let held = budget.held();
    assert_eq!(sized(false), held.backfill, "the backfill charge's bytes");
    assert_eq!(sized(true), held.total - held.backfill, "the live one's");
    assert!(sized(true) > 0 && sized(false) > 0);

    let indexes = [orders(), users()];
    let stream = Arc::new(ChannelStream::over(64, indexes.clone(), [primary.clone()]));
    let budget = Arc::new(crate::Budget::new(usize::MAX / 4));
    IngestEngine::new(
        Arc::new(MockSource::new(vec![
            change("users", 1),
            change("orders", 2),
        ])) as Arc<dyn ChangeCapture>,
        Arc::new(TwoIndexes) as Arc<dyn DocumentBuilder>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![primary.clone()],
        Arc::new(crate::Progress::of(indexes.clone(), [primary.clone()])),
    )
    .with_budget(Arc::clone(&budget))
    .run()
    .await
    .unwrap();
    let mut counted = 0;
    for index in indexes {
        let batches = batches_on(&stream, &LaneKey::new(index.clone(), primary.clone())).await;
        assert_eq!(batches.len(), 1, "one item of {index}");
        for batch in &batches {
            let bytes = batch.hold.bytes().expect("every item says its size");
            assert_eq!(bytes, budget.held_by(&index), "{index}'s charge");
            counted += bytes;
        }
    }
    assert_eq!(counted, budget.held().total);
}
