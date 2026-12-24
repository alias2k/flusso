//! A small lane's writes don't depend on another index's bulk (#548).
//!
//! A lane with few documents unwritten is written apart from the lanes with
//! many: its items go out with other small lanes' only, and three write
//! starts in four that both wanted go to a small lane, the fourth to a large
//! one, so a backlog keeps draining under a steady stream of small items.
//! Each class is held only for writes of its own and a lane for its own
//! writes whatever their class, a lane with a bulk out is not small, a small
//! item that waited the merge wait goes before fresher ones, and live and
//! backfill count the large lanes' turns apart. Among the large lanes'
//! backfill, a lane whose `SnapshotComplete` is in sight goes before the lane
//! whose turn it is, which keeps every fourth such start (#666).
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
    fn documents(&self) -> usize {
        self.parts.iter().map(|(_, ids)| ids.len()).sum()
    }

    fn indexes(&self) -> Vec<&str> {
        self.parts.iter().map(|(index, _)| index.as_str()).collect()
    }

    fn holds(&self, index: &str) -> bool {
        self.parts.iter().any(|(name, _)| name == index)
    }
}

/// One backfill page of `index`: the documents `prefix-<n>` for `ids`.
fn page(index_name: &str, prefix: &str, ids: std::ops::Range<u32>) -> LaneItem {
    let LaneItem::Batch(batch) = item(index_name, prefix, ids, 0) else {
        unreachable!("an item is a batch");
    };
    LaneItem::Batch(Batch {
        key: None,
        position: None,
        ..batch
    })
}

/// What a write of one of `Recorder::feed` publishes: the stream, and how
/// many items each fed lane still gets.
#[derive(Debug)]
struct Feed {
    stream: Arc<ChannelStream>,
    left: Mutex<BTreeMap<String, u64>>,
}

impl Feed {
    /// Publishes the next one-document item of each fed lane among `lanes`.
    async fn publish(&self, lanes: &[(String, Vec<String>)]) {
        for (name, _) in lanes {
            let next = {
                let mut left = self.left.lock().unwrap();
                left.get_mut(name).filter(|left| **left > 0).map(|left| {
                    *left -= 1;
                    *left
                })
            };
            if let Some(next) = next {
                let lane = LaneKey::new(index(name), sink_name("primary"));
                let id = u32::try_from(next).unwrap();
                self.stream
                    .lane(&lane)
                    .unwrap()
                    .producer
                    .publish(item(name, "fed", id..id + 1, 1_000_000 - next))
                    .await
                    .unwrap();
            }
        }
    }
}

/// Records every write. One holding an id that starts with `stuck` never
/// returns, with `slow` takes 30 ms, any other `delay`. A write of a fed lane
/// publishes that lane's next one-document item. A write holding the index
/// named in `blocked` reports it blocked.
#[derive(Debug, Default)]
struct Recorder {
    began: OnceLock<Instant>,
    writes: Mutex<Vec<Write>>,
    delay: Duration,
    feed: OnceLock<Feed>,
    blocked: Mutex<Option<String>>,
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

    /// Every write holding a part of `index`.
    fn of(&self, index: &str) -> Vec<Write> {
        self.writes()
            .into_iter()
            .filter(|write| write.holds(index))
            .collect()
    }

    fn block(&self, index: Option<&str>) {
        *self.blocked.lock().unwrap() = index.map(str::to_owned);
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
            feed.publish(&parts).await;
        }
        if stuck {
            std::future::pending::<()>().await;
        }
        tokio::time::sleep(if slow { ms(30) } else { self.delay }).await;
        let blocked = self.blocked.lock().unwrap().clone();
        let mut report = WriteReport::clean();
        if let Some(name) = blocked.filter(|name| parts.iter().any(|(index, _)| index == name)) {
            report = report.blocking(index(&name), format!("index [{name}] blocked"));
        }
        Ok(report)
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
        Self::tuned(sink, writes, indexes, |engine| engine)
    }

    /// As [`Rig::new`], with the engine's settings changed by `tune`.
    fn tuned(
        sink: Recorder,
        writes: usize,
        indexes: &[&str],
        tune: impl FnOnce(SinkEngine) -> SinkEngine,
    ) -> Self {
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
        let engine = tune(engine);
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

/// A large lane's item and a one-document item are ready together with slots
/// to spare. The small write takes 30 ms; the large item starts beside it at
/// once, as it did before small lanes were written apart.
#[tokio::test(start_paused = true)]
async fn a_large_item_starts_beside_a_small_write_when_a_slot_is_free() {
    let mut rig = Rig::new(Recorder::default(), 4, &["orders", "users"]);
    rig.publish(item("orders", "o", 0..100, 1)).await;
    rig.publish(item("users", "slow", 0..1, 1)).await;
    rig.start();
    tokio::time::sleep(ms(200)).await;

    let orders = rig.sink.first_of("orders").expect("orders was written");
    assert_eq!(orders.started, ms(0), "{:?}", rig.sink.writes());
    assert_eq!(orders.indexes(), ["orders"]);
}

/// Two small lanes get a new item with every write; a 17-document item, just
/// over the threshold, arrives at 5 ms while their write is out. It starts at
/// once in a free slot: a large lane is never held for a small write.
#[tokio::test(start_paused = true)]
async fn a_large_item_is_not_held_for_small_writes_that_keep_coming() {
    let mut rig = Rig::new(Recorder::taking(ms(10)), 4, &["orders", "tags", "users"])
        .feeding(&["tags", "users"], 30);
    rig.publish(item("tags", "t", 0..1, 1)).await;
    rig.publish(item("users", "u", 0..1, 1)).await;
    rig.start();
    tokio::time::sleep(ms(5)).await;
    rig.publish(item("orders", "o", 0..17, 2)).await;
    tokio::time::sleep(ms(500)).await;

    let orders = rig.sink.first_of("orders").expect("orders was written");
    assert_eq!(orders.started, ms(5), "{:?}", rig.sink.writes());
}

/// One class held, the other free. A small write never returns; a small item
/// arriving at 5 ms is held for it until the merge wait ends, at 50 ms, when
/// nothing but the hold's own timer wakes the run. A large item arriving with
/// it is not held.
#[tokio::test(start_paused = true)]
async fn a_hold_on_the_small_lanes_leaves_the_large_ones_free_and_ends_on_its_timer() {
    let mut rig = Rig::new(Recorder::default(), 4, &["orders", "tags", "users"]);
    rig.publish(item("users", "stuck", 0..1, 1)).await;
    rig.start();
    tokio::time::sleep(ms(5)).await;
    rig.publish(item("tags", "t", 0..1, 2)).await;
    rig.publish(item("orders", "o", 0..100, 2)).await;
    tokio::time::sleep(ms(200)).await;

    assert_eq!(rig.sink.first_of("orders").unwrap().started, ms(5));
    assert_eq!(rig.sink.first_of("tags").unwrap().started, ms(50));
    assert_eq!(rig.applied.of("tags"), [2]);
}

/// A lane with a 200-document write out is not small: a one-document item of
/// it arriving meanwhile goes out when that write returns, not beside it. Its
/// position could not be reported before the earlier write landed anyway.
#[tokio::test(start_paused = true)]
async fn a_lane_with_its_own_bulk_out_is_not_small() {
    let mut rig = Rig::new(Recorder::default(), 4, &["orders", "users"]);
    rig.start();
    rig.publish(item("orders", "slow", 0..200, 1)).await;
    tokio::time::sleep(ms(5)).await;
    rig.publish(item("orders", "o", 0..1, 2)).await;
    tokio::time::sleep(ms(300)).await;

    assert!(rig.stream.is_idle());
    let orders = rig.sink.of("orders");
    assert_eq!(orders.len(), 2, "{orders:?}");
    assert_eq!(orders[1].started, ms(30), "{orders:?}");
    assert_eq!(rig.applied.of("orders"), [1, 2]);
}

/// A slow sink: every write takes twice the merge wait. A small lane has a
/// new one-document item at every write, each held for the lane's own write
/// until the merge wait ends, so the lane keeps two writes out; with a write
/// that never returns they fill the three slots. Another lane's
/// sixteen-document item waits for a slot. Fewest documents first would give
/// every freed slot to the first lane. Once the item has waited the merge
/// wait it goes before every fresher small item.
///
/// An item rebuilding the stuck write's document waits behind it for good:
/// with an item that old waiting, the small lanes are not held as a class.
#[tokio::test(start_paused = true)]
async fn a_small_item_that_waited_the_merge_wait_goes_before_fresher_ones() {
    let lanes = ["queue", "tags", "zones"];
    let mut rig = Rig::new(Recorder::taking(ms(100)), 3, &lanes).feeding(&["tags"], 40);
    rig.publish(item("queue", "stuck", 0..1, 1)).await;
    rig.publish(item("queue", "stuck", 0..1, 2)).await;
    rig.start();
    tokio::time::sleep(ms(60)).await;
    rig.publish(item("tags", "t", 0..1, 3)).await;
    tokio::time::sleep(ms(60)).await;
    rig.publish(item("zones", "z", 0..16, 4)).await;
    tokio::time::sleep(ms(120)).await;

    let writes = rig.sink.writes();
    assert_eq!(
        writes
            .iter()
            .map(|write| (write.started, write.indexes()))
            .collect::<Vec<_>>(),
        [
            (ms(0), vec!["queue"]),
            (ms(60), vec!["tags"]),
            (ms(110), vec!["tags"]),
            (ms(160), vec!["tags"]),
            (ms(210), vec!["zones"]),
        ],
        "{writes:?}"
    );
}

/// Two slots, a backlog on two large lanes, and two small lanes with a new
/// item at every write. Each large lane's slice `k` is among the first
/// `8·k` writes: one start in four that both classes wanted goes to a large
/// lane, and the large lanes take turns.
#[tokio::test(start_paused = true)]
async fn two_large_lanes_keep_draining_beside_small_items_with_several_slots() {
    let mut rig = Rig::new(
        Recorder::taking(ms(10)),
        2,
        &["invoices", "orders", "tags", "users"],
    )
    .feeding(&["tags", "users"], 80);
    for slice in 0..6u64 {
        for lane in ["invoices", "orders"] {
            rig.publish(item(lane, &format!("s{slice}"), 0..256, slice))
                .await;
        }
    }
    rig.publish(item("tags", "t", 0..1, 100)).await;
    rig.publish(item("users", "u", 0..1, 100)).await;
    rig.start();
    tokio::time::sleep(ms(5_000)).await;

    assert!(rig.stream.is_idle());
    let writes = rig.sink.writes();
    for lane in ["invoices", "orders"] {
        let at: Vec<usize> = writes
            .iter()
            .enumerate()
            .filter(|(_, write)| write.holds(lane))
            .map(|(at, _)| at)
            .collect();
        assert_eq!(at.len(), 6, "every slice of {lane} was written");
        for (slice, at) in at.iter().enumerate() {
            assert!(*at < 8 * (slice + 1), "{lane} slice {slice} was write {at}");
        }
        assert_eq!(rig.applied.of(lane), (0..6).collect::<Vec<u64>>());
    }
    assert!(
        writes
            .iter()
            .all(|write| !(write.holds("orders") || write.holds("invoices"))
                || !(write.holds("tags") || write.holds("users"))),
        "no write mixes the classes"
    );
}

/// A lane is judged at each grant. Ten documents unwritten: small, written
/// with another small lane. Thirty: large, written apart, after the small
/// lane. Two again: small, sharing a write once more.
#[tokio::test(start_paused = true)]
async fn a_lane_changes_class_with_what_it_has_unwritten() {
    let mut rig = Rig::new(Recorder::taking(ms(10)), 1, &["orders", "users"]);
    rig.publish(item("orders", "a", 0..10, 1)).await;
    rig.publish(item("users", "a", 0..1, 1)).await;
    rig.start();
    tokio::time::sleep(ms(1)).await;
    rig.publish(item("orders", "b", 0..30, 2)).await;
    rig.publish(item("users", "b", 0..1, 2)).await;
    tokio::time::sleep(ms(24)).await;
    rig.publish(item("orders", "c", 0..2, 5)).await;
    rig.publish(item("users", "c", 0..1, 5)).await;
    tokio::time::sleep(ms(200)).await;

    assert!(rig.stream.is_idle());
    let recorded = rig.sink.writes();
    let writes: Vec<Vec<&str>> = recorded
        .iter()
        .map(|write| {
            let mut indexes = write.indexes();
            indexes.sort_unstable();
            indexes.dedup();
            indexes
        })
        .collect();
    assert_eq!(
        writes,
        [
            vec!["orders", "users"],
            vec!["users"],
            vec!["orders"],
            vec!["orders", "users"]
        ]
    );
}

/// With a merge limit of eight a lane is small up to four documents, half a
/// write. Five small lanes of three documents ready together need three
/// writes, none past the limit, all started at once; a five-document lane is
/// large and written apart.
#[tokio::test(start_paused = true)]
async fn more_small_lanes_than_one_write_holds_go_out_in_several() {
    let lanes = ["a", "b", "c", "d", "e", "orders"];
    let mut rig = Rig::tuned(Recorder::default(), 4, &lanes, |engine| {
        engine.with_write_documents(8)
    });
    for lane in &lanes[..5] {
        rig.publish(item(lane, "d", 0..3, 1)).await;
    }
    rig.publish(item("orders", "o", 0..5, 1)).await;
    rig.start();
    tokio::time::sleep(ms(200)).await;

    assert!(rig.stream.is_idle());
    let writes = rig.sink.writes();
    assert!(writes.iter().all(|write| write.documents() <= 8));
    assert!(writes.iter().all(|write| write.started == ms(0)));
    let orders = rig.sink.first_of("orders").unwrap();
    assert_eq!(orders.indexes(), ["orders"], "{writes:?}");
    let mut small: Vec<usize> = writes
        .iter()
        .filter(|write| !write.holds("orders"))
        .map(|write| write.parts.len())
        .collect();
    small.sort_unstable();
    assert_eq!(small, [1, 2, 2], "{writes:?}");
}

/// Backfill follows the same rule: with one write at a time and pages waiting
/// on a large lane, a small lane's one-document page goes before the large
/// lane's next page, in a write of its own.
#[tokio::test(start_paused = true)]
async fn a_small_lanes_backfill_page_goes_before_a_large_lanes_next_page() {
    let mut rig = Rig::new(Recorder::taking(ms(10)), 1, &["orders", "users"]);
    for slice in 0..3 {
        rig.publish(page("orders", &format!("p{slice}"), 0..256))
            .await;
    }
    rig.start();
    tokio::time::sleep(ms(1)).await;
    rig.publish(page("users", "u", 0..1)).await;
    tokio::time::sleep(ms(200)).await;

    assert!(rig.stream.is_idle());
    let writes = rig.sink.writes();
    assert_eq!(writes[1].indexes(), ["users"], "{writes:?}");
    assert_eq!(writes.len(), 4);
}

/// A backfill page out on a large lane holds no small lane's live item: it
/// starts the moment it arrives.
#[tokio::test(start_paused = true)]
async fn a_small_live_item_is_not_held_for_a_backfill_page_that_is_out() {
    let mut rig = Rig::new(Recorder::default(), 4, &["orders", "users"]);
    rig.publish(page("orders", "stuck", 0..256)).await;
    rig.start();
    tokio::time::sleep(ms(5)).await;
    rig.publish(item("users", "u", 0..1, 1)).await;
    tokio::time::sleep(ms(200)).await;

    assert_eq!(rig.sink.first_of("users").unwrap().started, ms(5));
    assert_eq!(rig.applied.of("users"), [1]);
}

/// A small lane whose index is write-blocked parks alone. The other small
/// lane's items go on at once, held for nothing of the parked lane, and the
/// parked lane's probe is its front item in a write of its own; once the
/// block is lifted it lands and the lane's later item follows.
#[tokio::test(start_paused = true)]
async fn a_parked_small_lane_is_probed_alone_and_holds_no_other_small_lane() {
    let sink = Recorder::taking(ms(10));
    sink.block(Some("users"));
    let mut rig = Rig::new(sink, 4, &["tags", "users"]);
    rig.publish(item("users", "u", 0..1, 1)).await;
    rig.publish(item("tags", "t", 0..1, 1)).await;
    rig.start();
    tokio::time::sleep(ms(100)).await;
    assert_eq!(rig.applied.of("tags"), [1]);
    assert!(rig.applied.of("users").is_empty(), "users is parked");

    rig.publish(item("users", "u", 1..2, 2)).await;
    rig.publish(item("tags", "t", 1..2, 2)).await;
    tokio::time::sleep(ms(100)).await;
    let tags = rig.sink.of("tags");
    assert_eq!(tags[1].started, ms(100), "{tags:?}");
    assert_eq!(tags[1].indexes(), ["tags"]);
    assert_eq!(rig.sink.of("users").len(), 1, "nothing of a parked lane");

    rig.sink.block(None);
    tokio::time::sleep(ms(2_000)).await;
    assert!(rig.stream.is_idle());
    let users = rig.sink.of("users");
    assert_eq!(
        users[1].parts,
        [("users".to_owned(), vec!["u-0".to_owned()])]
    );
    assert_eq!(rig.applied.of("users"), [1, 2]);
}

/// A lane's next item goes out when its write returns, not beside it, also
/// when the lane changed class meanwhile. Ten documents go out as a small
/// lane's write; ten more arrive, the lane now has twenty unwritten and is
/// large, and no large write is out to hold it: its own write does.
#[tokio::test(start_paused = true)]
async fn a_lane_grown_large_waits_for_its_own_small_write() {
    let mut rig = Rig::new(Recorder::default(), 4, &["orders", "users"]);
    rig.start();
    rig.publish(item("orders", "slow", 0..10, 1)).await;
    tokio::time::sleep(ms(5)).await;
    rig.publish(item("orders", "o", 0..10, 2)).await;
    tokio::time::sleep(ms(300)).await;

    assert!(rig.stream.is_idle());
    let orders = rig.sink.of("orders");
    assert_eq!(
        orders.iter().map(|write| write.started).collect::<Vec<_>>(),
        [ms(0), ms(30)],
        "{orders:?}"
    );
    assert_eq!(rig.applied.of("orders"), [1, 2]);
}

/// The other way round: a lane's ten-document write went out while 250 more
/// of its documents were out, so as a large lane's. Those land, one document
/// arrives, the lane has eleven unwritten and is small, no small write is
/// out, and its item still waits for its own write.
#[tokio::test(start_paused = true)]
async fn a_lane_grown_small_waits_for_its_own_large_write() {
    let mut rig = Rig::new(Recorder::taking(ms(60)), 4, &["orders", "users"]);
    rig.publish(item("orders", "a", 0..250, 1)).await;
    rig.publish(item("orders", "slow", 0..10, 2)).await;
    rig.start();
    tokio::time::sleep(ms(70)).await;
    rig.publish(item("orders", "o", 0..1, 3)).await;
    tokio::time::sleep(ms(300)).await;

    assert!(rig.stream.is_idle());
    let orders = rig.sink.of("orders");
    assert_eq!(
        orders
            .iter()
            .map(|write| (write.started, write.documents()))
            .collect::<Vec<_>>(),
        [(ms(0), 250), (ms(50), 10), (ms(80), 1)],
        "{orders:?}"
    );
    assert_eq!(rig.applied.of("orders"), [1, 2, 3]);
}

/// A lane held for its own write holds no other lane, and is held no longer
/// than the merge wait: its write never returns, its next item starts when
/// the wait ends, and another lane's item arriving meanwhile starts at once.
#[tokio::test(start_paused = true)]
async fn a_lane_held_for_its_own_write_holds_no_other_lane_and_ends_on_its_timer() {
    let mut rig = Rig::new(Recorder::default(), 4, &["invoices", "orders"]);
    rig.start();
    rig.publish(item("orders", "stuck", 0..10, 1)).await;
    tokio::time::sleep(ms(5)).await;
    rig.publish(item("orders", "o", 0..10, 2)).await;
    tokio::time::sleep(ms(1)).await;
    rig.publish(item("invoices", "i", 0..100, 3)).await;
    tokio::time::sleep(ms(300)).await;

    assert_eq!(rig.sink.first_of("invoices").unwrap().started, ms(6));
    let orders = rig.sink.of("orders");
    assert_eq!(
        orders.iter().map(|write| write.started).collect::<Vec<_>>(),
        [ms(0), ms(50)],
        "{orders:?}"
    );
    assert_eq!(rig.applied.of("invoices"), [3]);
}

/// Live and backfill each keep their own count of the starts a small and a
/// large lane both wanted. One write at a time; live: a backlog on a large
/// lane and a small lane with a new item at every write; backfill: pages on
/// a large lane and on a small one. Every fourth contested grant is a
/// backfill page, and within each kind every fourth start is the large
/// lane's: with one count for both, the backfill grants would take every
/// large turn and the live backlog would not move.
#[tokio::test(start_paused = true)]
async fn the_large_lanes_turn_is_counted_apart_for_live_and_backfill() {
    let lanes = ["archive", "notes", "orders", "tags"];
    let mut rig = Rig::new(Recorder::taking(ms(10)), 1, &lanes).feeding(&["tags"], 80);
    for slice in 0..8u64 {
        rig.publish(item("orders", &format!("s{slice}"), 0..256, slice))
            .await;
    }
    for slice in 0..3 {
        rig.publish(page("archive", &format!("p{slice}"), 0..256))
            .await;
    }
    for _ in 0..12 {
        rig.publish(page("notes", "n", 0..1)).await;
    }
    rig.publish(item("tags", "t", 0..1, 100)).await;
    rig.start();
    tokio::time::sleep(ms(5_000)).await;

    assert!(rig.stream.is_idle());
    let writes = rig.sink.writes();
    let backfill = |write: &Write| write.holds("archive") || write.holds("notes");
    let turns = |large: &str, of_backfill: bool| -> Vec<usize> {
        writes
            .iter()
            .filter(|write| backfill(write) == of_backfill)
            .enumerate()
            .filter(|(_, write)| write.holds(large))
            .map(|(at, _)| at)
            .collect()
    };
    let live = turns("orders", false);
    assert_eq!(live.len(), 8, "every slice was written");
    for (slice, at) in live.iter().enumerate() {
        assert!(
            *at < 4 * (slice + 1),
            "slice {slice} was live write {at}: {live:?}"
        );
    }
    let pages = turns("archive", true);
    assert_eq!(pages.len(), 3, "every page was written");
    for (page, at) in pages.iter().enumerate() {
        assert!(
            *at < 4 * (page + 1),
            "page {page} was backfill write {at}: {pages:?}"
        );
    }
    assert_eq!(rig.applied.of("orders"), (0..8).collect::<Vec<u64>>());
}

/// An aged small item and the large lane's turn at one grant. Writes take
/// three merge waits, so the small lane with a new item at every write keeps
/// three out and, with a write that never returns, fills the four slots; a
/// large lane has a backlog. The fourth start both classes wanted is the
/// large lane's, although a small item has waited the merge wait; the aged
/// item takes the next start, before the fresher small item with fewer
/// documents, whose lane has writes out and so can't share its write.
#[tokio::test(start_paused = true)]
async fn an_aged_small_item_leaves_the_large_lane_its_turn_then_goes_first() {
    let lanes = ["orders", "queue", "tags", "zones"];
    let mut rig = Rig::new(Recorder::taking(ms(150)), 4, &lanes).feeding(&["tags"], 40);
    rig.publish(item("queue", "stuck", 0..1, 1)).await;
    rig.publish(item("queue", "stuck", 0..1, 2)).await;
    rig.start();
    tokio::time::sleep(ms(60)).await;
    rig.publish(item("tags", "t", 0..1, 3)).await;
    tokio::time::sleep(ms(110)).await;
    for slice in 0..2u64 {
        rig.publish(item("orders", &format!("s{slice}"), 0..256, 10 + slice))
            .await;
    }
    tokio::time::sleep(ms(100)).await;
    rig.publish(item("zones", "z", 0..16, 20)).await;
    tokio::time::sleep(ms(160)).await;

    let writes = rig.sink.writes();
    assert_eq!(
        writes
            .iter()
            .map(|write| (write.started, write.indexes()))
            .collect::<Vec<_>>(),
        [
            (ms(0), vec!["queue"]),
            (ms(60), vec!["tags"]),
            (ms(110), vec!["tags"]),
            (ms(160), vec!["tags"]),
            (ms(210), vec!["tags"]),
            (ms(260), vec!["tags"]),
            (ms(310), vec!["tags"]),
            (ms(360), vec!["orders"]),
            (ms(410), vec!["zones"]),
        ],
        "{writes:?}"
    );
}

impl Rig {
    /// Ends `index`'s backfill on its lane.
    async fn complete(&self, index_name: &str) {
        self.complete_under(index_name, 1).await;
    }

    /// Ends on its lane the backfill of `index` asked under `ticket`.
    async fn complete_under(&self, index_name: &str, ticket: u64) {
        let lane = LaneKey::new(index(index_name), sink_name("primary"));
        self.stream
            .lane(&lane)
            .unwrap()
            .producer
            .publish(LaneItem::SnapshotComplete {
                index: index(index_name),
                ticket: stream::Ticket::new(ticket),
            })
            .await
            .unwrap();
    }

    /// The index each write went to, in order.
    fn order(&self) -> Vec<String> {
        self.sink
            .writes()
            .iter()
            .flat_map(|write| write.indexes().into_iter().map(str::to_owned))
            .collect()
    }
}

/// Two indexes backfill, one write at a time: `archive` has six pages and
/// more to come, `orders` five and its `SnapshotComplete` behind them. The
/// lane whose backfill ends in sight is written first, so its index is
/// seeded after its own pages and not after as many of the other's; the
/// fourth start it would take from the lane whose turn it is goes to that
/// lane. By turns alone the two would alternate.
#[tokio::test(start_paused = true)]
async fn a_backfill_lane_whose_end_is_in_sight_goes_before_the_lane_whose_turn_it_is() {
    let mut rig = Rig::new(Recorder::taking(ms(10)), 1, &["archive", "orders"]);
    for slice in 0..6 {
        rig.publish(page("archive", &format!("a{slice}"), 0..256))
            .await;
    }
    for slice in 0..5 {
        rig.publish(page("orders", &format!("o{slice}"), 0..256))
            .await;
    }
    rig.complete("orders").await;
    rig.start();
    tokio::time::sleep(ms(500)).await;

    assert!(rig.stream.is_idle());
    assert_eq!(
        rig.order(),
        [
            "orders", "orders", "orders", "archive", "orders", "orders", "archive", "archive",
            "archive", "archive", "archive"
        ]
    );
}

/// Of two lanes whose backfill ends in sight, the one with fewer documents
/// left to write goes first, whichever lane's turn it is.
#[tokio::test(start_paused = true)]
async fn of_lanes_ending_in_sight_the_one_with_the_least_left_goes_first() {
    let mut rig = Rig::new(Recorder::taking(ms(10)), 1, &["archive", "orders", "users"]);
    for slice in 0..3 {
        rig.publish(page("archive", &format!("a{slice}"), 0..256))
            .await;
    }
    rig.complete("archive").await;
    for slice in 0..4 {
        rig.publish(page("orders", &format!("o{slice}"), 0..256))
            .await;
    }
    for slice in 0..2 {
        rig.publish(page("users", &format!("u{slice}"), 0..256))
            .await;
    }
    rig.complete("users").await;
    rig.start();
    tokio::time::sleep(ms(500)).await;

    assert!(rig.stream.is_idle());
    let order = rig.order();
    assert_eq!(
        order.get(..2),
        Some(["users".to_owned(), "users".to_owned()].as_slice()),
        "{order:?}"
    );
    let last_archive = order.iter().rposition(|index| index == "archive").unwrap();
    assert!(
        last_archive <= 5,
        "then archive, but for the turn's every fourth start: {order:?}"
    );
}

/// The rule is backfill's: live items of large lanes keep their turns
/// whatever ends in sight behind them.
#[tokio::test(start_paused = true)]
async fn live_items_keep_their_turns_beside_a_backfill_ending_in_sight() {
    let mut rig = Rig::new(Recorder::taking(ms(10)), 1, &["archive", "orders"]);
    for slice in 0..3u64 {
        rig.publish(item("archive", &format!("a{slice}"), 0..256, slice))
            .await;
        rig.publish(item("orders", &format!("o{slice}"), 0..256, 10 + slice))
            .await;
    }
    rig.complete("orders").await;
    rig.start();
    tokio::time::sleep(ms(500)).await;

    assert!(rig.stream.is_idle());
    assert_eq!(
        rig.order(),
        [
            "archive", "orders", "archive", "orders", "archive", "orders"
        ]
    );
}

/// What a lane ending in sight has left is what it writes before its seed:
/// `archive` has two pages before its `SnapshotComplete` and five of a later
/// walk behind it, `orders` three before its own. `archive` is the closer to
/// its seed, whatever it read behind the completion.
#[tokio::test(start_paused = true)]
async fn what_a_lane_read_behind_its_completion_does_not_count_as_left() {
    let mut rig = Rig::new(Recorder::taking(ms(10)), 1, &["archive", "orders"]);
    for slice in 0..2 {
        rig.publish(page("archive", &format!("a{slice}"), 0..256))
            .await;
    }
    rig.complete("archive").await;
    for slice in 2..7 {
        rig.publish(page("archive", &format!("a{slice}"), 0..256))
            .await;
    }
    for slice in 0..3 {
        rig.publish(page("orders", &format!("o{slice}"), 0..256))
            .await;
    }
    rig.complete("orders").await;
    rig.start();
    tokio::time::sleep(ms(500)).await;

    assert!(rig.stream.is_idle());
    let order = rig.order();
    assert_eq!(
        order.get(..2),
        Some(["archive".to_owned(), "archive".to_owned()].as_slice()),
        "{order:?}"
    );
}

/// A `SnapshotComplete` that seeds nothing puts no lane ahead: `orders`'
/// answers a request older than the one its index waits for (a backfill a
/// new target cut), so the two lanes take turns as if it were not there.
#[tokio::test(start_paused = true)]
async fn a_completion_that_seeds_nothing_puts_its_lane_ahead_of_no_turn() {
    let mut rig = Rig::new(Recorder::taking(ms(10)), 1, &["archive", "orders"]);
    rig.engine
        .as_ref()
        .unwrap()
        .asked(&index("orders"), stream::Ticket::new(2));
    for slice in 0..4 {
        rig.publish(page("archive", &format!("a{slice}"), 0..256))
            .await;
    }
    for slice in 0..2 {
        rig.publish(page("orders", &format!("o{slice}"), 0..256))
            .await;
    }
    rig.complete_under("orders", 1).await;
    rig.start();
    tokio::time::sleep(ms(500)).await;

    assert!(rig.stream.is_idle());
    assert_eq!(
        rig.order(),
        [
            "archive", "orders", "archive", "orders", "archive", "archive"
        ]
    );
}

/// The bound beside a lane ending in sight: with `G` large lanes that end
/// nowhere in sight, each starts within `4·G` starts of large lanes, since
/// every fourth start goes by turn and the turn moves only then.
#[tokio::test(start_paused = true)]
async fn beside_a_lane_ending_in_sight_every_large_lane_starts_within_four_starts_a_lane() {
    let waiting = ["archive", "orders", "users"];
    let mut rig = Rig::new(
        Recorder::taking(ms(10)),
        1,
        &["archive", "orders", "users", "ending"],
    );
    for lane in waiting {
        for slice in 0..4 {
            rig.publish(page(lane, &format!("{lane}{slice}"), 0..256))
                .await;
        }
    }
    for slice in 0..20 {
        rig.publish(page("ending", &format!("e{slice}"), 0..256))
            .await;
    }
    rig.complete("ending").await;
    rig.start();
    tokio::time::sleep(ms(1000)).await;

    assert!(rig.stream.is_idle());
    let order = rig.order();
    for lane in waiting {
        let first = order.iter().position(|index| index == lane).unwrap();
        assert!(first < 4 * waiting.len(), "{lane} at {first}: {order:?}");
    }
    assert_eq!(
        order
            .iter()
            .take(12)
            .filter(|index| *index == "ending")
            .count(),
        9,
        "the lane ending in sight takes three starts in four: {order:?}"
    );
}
