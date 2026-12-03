//! A small lane's writes don't depend on another index's bulk (#548).
//!
//! A lane with few documents waiting is written apart from the lanes with
//! many: its items go out with other small lanes' only, are not held for a
//! large write that is out, and go before a large lane's next slice. One
//! write start in four that both wanted still goes to a large lane, so a
//! backlog keeps draining under a steady stream of small items.
//!
//! Each test drives one engine over real channel lanes on paused time.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use kernel::{Envelope, GenericValue, IndexMapping, IndexName, Position, SinkName};
use sink::{CaughtUp, Sink, WriteReport};
use stream::{Batch, LaneItem, LaneKey, Stream};
use stream_channel::ChannelStream;
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::{mapping, sink_name};
use crate::sink_engine::Blame;
use crate::{Observer, Progress, Result, SinkControl, SinkEngine};

fn index(name: &str) -> IndexName {
    IndexName::try_new(name).unwrap()
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// One lane item of `index`: the documents `prefix-<n>` for `ids`, live at
/// `position`.
fn item(index_name: &str, prefix: &str, ids: std::ops::Range<u32>, position: u64) -> LaneItem {
    LaneItem::Batch(Batch {
        key: Some(stream::ItemKey::new(position)),
        position: Some(Position::new(position)),
        envelopes: ids
            .map(|id| {
                Envelope::upsert(
                    index(index_name),
                    format!("{prefix}-{id}"),
                    GenericValue::Map(BTreeMap::new()),
                    Some(Position::new(position)),
                    chrono::Utc::now(),
                )
            })
            .collect::<Vec<_>>()
            .into(),
        ..Default::default()
    })
}

/// One write as the sink got it: when it started, and each part's index and
/// ids.
#[derive(Debug, Clone)]
struct Write {
    started: Duration,
    parts: Vec<(String, Vec<String>)>,
}

impl Write {
    fn indexes(&self) -> Vec<&str> {
        self.parts.iter().map(|(index, _)| index.as_str()).collect()
    }

    fn holds(&self, index: &str) -> bool {
        self.parts.iter().any(|(name, _)| name == index)
    }
}

/// What a write of one of `Recorder::feed` publishes: the stream, and how
/// many items each fed lane still gets.
#[derive(Debug)]
struct Feed {
    stream: Arc<ChannelStream>,
    left: Mutex<BTreeMap<String, u64>>,
}

/// Records every write. One holding an id that starts with `stuck` never
/// returns, with `slow` takes 30 ms, any other `delay`. A write of a fed lane
/// publishes that lane's next one-document item before it returns.
#[derive(Debug, Default)]
struct Recorder {
    began: OnceLock<Instant>,
    writes: Mutex<Vec<Write>>,
    delay: Duration,
    feed: OnceLock<Feed>,
}

impl Recorder {
    fn taking(delay: Duration) -> Self {
        Self {
            delay,
            ..Self::default()
        }
    }

    fn writes(&self) -> Vec<Write> {
        self.writes.lock().unwrap().clone()
    }

    /// The first write holding a part of `index`.
    fn first_of(&self, index: &str) -> Option<Write> {
        self.writes().into_iter().find(|write| write.holds(index))
    }
}

#[async_trait]
impl Sink for Recorder {
    async fn write(&self, envelopes: &[Envelope], caught_up: bool) -> sink::Result<WriteReport> {
        let scope = if caught_up {
            CaughtUp::All
        } else {
            CaughtUp::No
        };
        self.write_parts(&[envelopes], scope).await
    }

    async fn write_parts(
        &self,
        parts: &[&[Envelope]],
        _: CaughtUp<'_>,
    ) -> sink::Result<WriteReport> {
        let parts: Vec<(String, Vec<String>)> = parts
            .iter()
            .filter_map(|part| {
                let first = part.first()?;
                Some((
                    first.index.to_string(),
                    part.iter().map(|e| e.id.clone()).collect(),
                ))
            })
            .collect();
        if parts.is_empty() {
            return Ok(WriteReport::clean());
        }
        let ids = || parts.iter().flat_map(|(_, ids)| ids.iter());
        let stuck = ids().any(|id| id.starts_with("stuck"));
        let slow = ids().any(|id| id.starts_with("slow"));
        let started = self.began.get().map_or(Duration::ZERO, Instant::elapsed);
        self.writes.lock().unwrap().push(Write {
            started,
            parts: parts.clone(),
        });
        if let Some(feed) = self.feed.get() {
            for (name, _) in &parts {
                let next = {
                    let mut left = feed.left.lock().unwrap();
                    left.get_mut(name).filter(|left| **left > 0).map(|left| {
                        *left -= 1;
                        *left
                    })
                };
                if let Some(next) = next {
                    let lane = LaneKey::new(index(name), sink_name("primary"));
                    feed.stream
                        .lane(&lane)
                        .unwrap()
                        .producer
                        .publish(item(name, "fed", 0..1, 1_000_000 - next))
                        .await
                        .unwrap();
                }
            }
        }
        if stuck {
            std::future::pending::<()>().await;
        }
        tokio::time::sleep(if slow { ms(30) } else { self.delay }).await;
        Ok(WriteReport::clean())
    }

    async fn is_seeded(&self, _: &IndexName) -> sink::Result<bool> {
        Ok(true)
    }
}

/// Every position reported applied, by index, in the order reported.
#[derive(Debug, Default)]
struct Applied {
    seen: Mutex<Vec<(String, u64)>>,
}

impl Applied {
    fn of(&self, index: &str) -> Vec<u64> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(name, _)| name == index)
            .map(|(_, position)| *position)
            .collect()
    }
}

impl Observer for Applied {
    fn on_position_applied(&self, lane: &LaneKey, position: Position) {
        self.seen
            .lock()
            .unwrap()
            .push((lane.index.to_string(), position.seq));
    }
}

/// One sink engine over the lanes of `indexes`, with the default merge wait
/// and merge limit.
struct Rig {
    sink: Arc<Recorder>,
    stream: Arc<ChannelStream>,
    applied: Arc<Applied>,
    engine: Option<SinkEngine>,
    running: Option<tokio::task::JoinHandle<Result<()>>>,
}

impl Rig {
    fn new(sink: Recorder, writes: usize, indexes: &[&str]) -> Self {
        let name: SinkName = sink_name("primary");
        let indexes: Vec<IndexName> = indexes.iter().map(|name| index(name)).collect();
        let stream = Arc::new(ChannelStream::over(1024, indexes.clone(), [name.clone()]));
        sink.began.set(Instant::now()).unwrap();
        let sink = Arc::new(sink);
        let applied = Arc::new(Applied::default());
        let engine = SinkEngine::new(
            name.clone(),
            Arc::clone(&sink) as Arc<dyn Sink>,
            Arc::clone(&stream) as Arc<dyn Stream>,
            indexes
                .iter()
                .map(|index| IndexMapping {
                    index: index.clone(),
                    ..mapping()
                })
                .collect(),
            Arc::new(Progress::of(indexes, [name])),
        )
        .with_writes(writes)
        .with_observer(Arc::clone(&applied) as Arc<dyn Observer>);
        engine.set_blame(Blame::Nobody);
        Self {
            sink,
            stream,
            applied,
            engine: Some(engine),
            running: None,
        }
    }

    /// Each write of one of `lanes` publishes that lane's next one-document
    /// item, `items` times a lane.
    fn feeding(self, lanes: &[&str], items: u64) -> Self {
        self.sink
            .feed
            .set(Feed {
                stream: Arc::clone(&self.stream),
                left: Mutex::new(
                    lanes
                        .iter()
                        .map(|lane| ((*lane).to_owned(), items))
                        .collect(),
                ),
            })
            .unwrap();
        self
    }

    fn start(&mut self) {
        let engine = self.engine.take().unwrap();
        self.running = Some(tokio::spawn(async move {
            let (_keep, mut control) = mpsc::channel::<SinkControl>(1);
            engine.run(&mut control).await
        }));
    }

    async fn publish(&self, item: LaneItem) {
        let LaneItem::Batch(batch) = &item else {
            panic!("a batch");
        };
        let lane = LaneKey::new(batch.envelopes[0].index.clone(), sink_name("primary"));
        self.stream
            .lane(&lane)
            .unwrap()
            .producer
            .publish(item)
            .await
            .unwrap();
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some(running) = self.running.take() {
            running.abort();
        }
    }
}

/// One fan-out batch reaches a 200-document lane whose write never returns
/// and a one-document lane. The one document is written in its own write,
/// lands, and is reported applied while the large write is still out.
#[tokio::test(start_paused = true)]
async fn a_one_document_lane_lands_while_a_large_lanes_write_is_out() {
    let mut rig = Rig::new(Recorder::default(), 4, &["orders", "users"]);
    rig.publish(item("orders", "stuck", 0..200, 1)).await;
    rig.publish(item("users", "u", 0..1, 1)).await;
    rig.start();
    tokio::time::sleep(ms(200)).await;

    let write = rig.sink.first_of("users").expect("users was written");
    assert_eq!(
        write.indexes(),
        ["users"],
        "the small lane rides no other index's bulk: {:?}",
        rig.sink.writes()
    );
    assert_eq!(write.started, ms(0), "and waits for nothing");
    assert_eq!(rig.applied.of("users"), [1]);
    assert!(
        rig.applied.of("orders").is_empty(),
        "the large write is still out"
    );
}

/// A one-document item that becomes ready while a large lane's write is out
/// starts at once: the merge wait holds it only for another small write.
#[tokio::test(start_paused = true)]
async fn a_small_item_is_not_held_for_a_large_write_that_is_out() {
    let mut rig = Rig::new(Recorder::default(), 4, &["orders", "users"]);
    rig.start();
    rig.publish(item("orders", "slow", 0..200, 1)).await;
    tokio::time::sleep(ms(5)).await;
    rig.publish(item("users", "u", 0..1, 2)).await;
    tokio::time::sleep(ms(200)).await;

    let write = rig.sink.first_of("users").expect("users was written");
    assert_eq!(write.started, ms(5), "{:?}", rig.sink.writes());
    assert_eq!(rig.applied.of("users"), [2]);
    assert_eq!(rig.applied.of("orders"), [1]);
}

/// Small lanes ready together share one write, the large lanes another: a
/// burst over many indexes is not one request per index.
#[tokio::test(start_paused = true)]
async fn small_lanes_are_written_together_apart_from_the_large_ones() {
    let mut rig = Rig::new(
        Recorder::default(),
        4,
        &["orders", "products", "tags", "users"],
    );
    rig.publish(item("orders", "o", 0..100, 1)).await;
    rig.publish(item("products", "p", 0..100, 1)).await;
    rig.publish(item("tags", "t", 0..3, 1)).await;
    rig.publish(item("users", "u", 0..1, 1)).await;
    rig.start();
    tokio::time::sleep(ms(200)).await;

    assert!(rig.stream.is_idle());
    let mut writes: Vec<Vec<&str>> = Vec::new();
    let recorded = rig.sink.writes();
    for write in &recorded {
        let mut indexes = write.indexes();
        indexes.sort_unstable();
        writes.push(indexes);
    }
    writes.sort();
    assert_eq!(writes, [vec!["orders", "products"], vec!["tags", "users"]]);
}

/// With one write at a time and a backlog on three lanes, a one-document item
/// goes before any lane's next slice, not after the lanes before it in turn.
#[tokio::test(start_paused = true)]
async fn a_small_lanes_item_goes_before_a_large_lanes_next_slice() {
    let mut rig = Rig::new(
        Recorder::taking(ms(10)),
        1,
        &["accounts", "invoices", "orders", "users"],
    );
    for (n, lane) in ["accounts", "invoices", "orders"].into_iter().enumerate() {
        for slice in 0..3u64 {
            rig.publish(item(lane, "d", 0..256, 10 * slice + n as u64))
                .await;
        }
    }
    rig.start();
    tokio::time::sleep(ms(1)).await;
    assert_eq!(rig.sink.writes().len(), 1, "the first slice is out");
    rig.publish(item("users", "u", 0..1, 100)).await;
    tokio::time::sleep(ms(500)).await;

    assert!(rig.stream.is_idle());
    let writes = rig.sink.writes();
    assert_eq!(
        writes[1].indexes(),
        ["users"],
        "{:?}",
        writes.iter().map(Write::indexes).collect::<Vec<_>>()
    );
    assert_eq!(writes[1].started, ms(10));
}

/// One write at a time, a backlog of eight slices on one lane, and two small
/// lanes that each have a new item ready whenever a write returns. One write
/// start in four goes to the large lane: its slice `k` is among the first
/// `4·k` writes, and the small lanes get the rest.
#[tokio::test(start_paused = true)]
async fn a_large_lane_keeps_draining_under_a_steady_stream_of_small_items() {
    let mut rig = Rig::new(Recorder::taking(ms(10)), 1, &["orders", "tags", "users"])
        .feeding(&["tags", "users"], 60);
    for slice in 0..8u64 {
        rig.publish(item("orders", &format!("s{slice}"), 0..256, slice))
            .await;
    }
    rig.publish(item("tags", "t", 0..1, 100)).await;
    rig.publish(item("users", "u", 0..1, 100)).await;
    rig.start();
    tokio::time::sleep(ms(5_000)).await;

    assert!(rig.stream.is_idle());
    let writes = rig.sink.writes();
    let large: Vec<usize> = writes
        .iter()
        .enumerate()
        .filter(|(_, write)| write.holds("orders"))
        .map(|(at, _)| at)
        .collect();
    assert_eq!(large.len(), 8, "every slice was written");
    for (slice, at) in large.iter().enumerate() {
        assert!(
            *at < 4 * (slice + 1),
            "slice {slice} was write {at}: {large:?}"
        );
    }
    assert!(
        large.iter().all(|at| writes[*at].indexes() == ["orders"]),
        "a slice carries no small lane"
    );
    let small_before_the_last = writes[..large[7]]
        .iter()
        .filter(|write| !write.holds("orders"))
        .count();
    assert!(
        small_before_the_last >= 20,
        "the small lanes kept arriving while the backlog drained: {small_before_the_last}"
    );
    assert_eq!(rig.applied.of("orders"), (0..8).collect::<Vec<u64>>());
}

/// A lane's items land in lane order whatever is picked first: a one-document
/// item rebuilding a document of its lane's large write still out waits for
/// that write, while another lane's small item goes at once.
#[tokio::test(start_paused = true)]
async fn a_small_item_never_passes_an_earlier_build_of_its_own_documents() {
    let mut rig = Rig::new(Recorder::default(), 4, &["orders", "users"]);
    rig.start();
    rig.publish(item("orders", "slow", 0..200, 1)).await;
    tokio::time::sleep(ms(5)).await;
    rig.publish(item("orders", "slow", 7..8, 2)).await;
    rig.publish(item("orders", "o", 0..1, 3)).await;
    rig.publish(item("users", "u", 0..1, 3)).await;
    tokio::time::sleep(ms(300)).await;

    assert!(rig.stream.is_idle());
    let writes = rig.sink.writes();
    assert_eq!(
        rig.sink.first_of("users").unwrap().started,
        ms(5),
        "another lane's small item waits for nothing: {writes:?}"
    );
    let rebuilt = writes
        .iter()
        .filter(|write| {
            write
                .parts
                .iter()
                .any(|(_, ids)| ids.iter().any(|id| id == "slow-7"))
        })
        .map(|write| write.started)
        .collect::<Vec<_>>();
    assert_eq!(rebuilt.len(), 2, "{writes:?}");
    assert!(
        rebuilt[1] >= ms(30),
        "the rebuild waited for the write holding its document: {rebuilt:?}"
    );
    let applied = rig.applied.of("orders");
    assert!(applied.is_sorted(), "{applied:?}");
    assert_eq!(applied.last(), Some(&3));
}
