//! Staging a sink with many indexes (issue #398): the indexes are staged
//! concurrently, at most [`STAGE_CONCURRENCY`] at a time, each index's own
//! steps in order; one backfill request names every unseeded index. Under
//! `Fresh` a failure names its index, the indexes in flight finish, and no new
//! one is started; under `Resumed` an index that can't be ensured is left
//! restaging and the rest go on, until a wave's worth fail in a row or the
//! stop is asked (#471).

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use kernel::{ContentHash, Envelope, IndexMapping, IndexName, SinkName};
use sink::{Sink, SinkError, SinkOptions, WriteReport};
use source::cdc::Continuity;
use stream::{Request, Stream};
use stream_channel::ChannelStream;

use super::sink_name;
use crate::sink_engine::STAGE_CONCURRENCY;
use crate::{
    EngineError, IndexStaging, LaneHealth, Observer, SinkControl, SinkEngine, SinkStaging, Stop,
};

const INDEXES: usize = 24;

// A bound of 1 would pass every `peak == STAGE_CONCURRENCY` check below.
const _: () = assert!(STAGE_CONCURRENCY > 1);

/// How long each staging call of [`SlowSink`] takes.
const CALL: Duration = Duration::from_millis(10);

fn name(i: usize) -> String {
    format!("index_{i:02}")
}

fn mappings(n: usize) -> Vec<IndexMapping> {
    (0..n)
        .map(|i| IndexMapping {
            index: IndexName::try_new(name(i)).unwrap(),
            hash: ContentHash::new(1),
            fields: Vec::new(),
        })
        .collect()
}

/// A sink whose staging calls each take [`CALL`]. Records every call as
/// `"<call> <index>"`, how many were in flight at once, and whether two calls
/// for one index ever overlapped.
#[derive(Debug, Default)]
struct SlowSink {
    seeded: Mutex<BTreeSet<String>>,
    failing: BTreeSet<String>,
    healed: AtomicBool,
    rebuilding: BTreeSet<String>,
    /// The unseeded indexes whose target holds documents.
    holding: Mutex<BTreeSet<String>>,
    /// The indexes whose next `ensure_index` creates their target.
    to_create: Mutex<BTreeSet<String>>,
    calls: Mutex<Vec<String>>,
    in_flight: AtomicUsize,
    peak: AtomicUsize,
    busy: Mutex<BTreeSet<String>>,
    one_index_overlapped: AtomicBool,
}

impl SlowSink {
    fn seeded(indexes: impl IntoIterator<Item = String>) -> Self {
        Self {
            seeded: Mutex::new(indexes.into_iter().collect()),
            ..Self::default()
        }
    }

    fn failing(mut self, indexes: impl IntoIterator<Item = String>) -> Self {
        self.failing = indexes.into_iter().collect();
        self
    }

    fn holding(self, indexes: impl IntoIterator<Item = String>) -> Self {
        *self.holding.lock().unwrap() = indexes.into_iter().collect();
        self
    }

    fn creating(self, indexes: impl IntoIterator<Item = String>) -> Self {
        *self.to_create.lock().unwrap() = indexes.into_iter().collect();
        self
    }

    fn rebuilding(mut self, indexes: impl IntoIterator<Item = String>) -> Self {
        self.rebuilding = indexes.into_iter().collect();
        self
    }

    async fn call(&self, call: &str, index: &str) {
        let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        if !self.busy.lock().unwrap().insert(index.to_owned()) {
            self.one_index_overlapped.store(true, Ordering::SeqCst);
        }
        self.calls.lock().unwrap().push(format!("{call} {index}"));
        tokio::time::sleep(CALL).await;
        self.busy.lock().unwrap().remove(index);
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn calls_for(&self, index: &str) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter_map(|call| {
                let (what, of) = call.split_once(' ')?;
                (of == index).then(|| what.to_owned())
            })
            .collect()
    }
}

#[async_trait]
impl Sink for SlowSink {
    async fn ensure_index(&self, mapping: &IndexMapping) -> sink::Result<sink::Ensured> {
        let index = mapping.index.as_ref();
        self.call("ensure", index).await;
        if self.failing.contains(index) && !self.healed.load(Ordering::SeqCst) {
            let attempt = self.calls_for(index).len();
            return Err(SinkError::Write(format!(
                "{index} refused (attempt {attempt})"
            )));
        }
        Ok(if self.to_create.lock().unwrap().remove(index) {
            sink::Ensured::created(None)
        } else {
            sink::Ensured::default()
        })
    }

    async fn start_empty(&self, mapping: &IndexMapping) -> sink::Result<bool> {
        let index = mapping.index.as_ref();
        self.call("empty?", index).await;
        let moved = self.holding.lock().unwrap().remove(index);
        if moved {
            self.to_create.lock().unwrap().insert(index.to_owned());
        }
        Ok(moved)
    }

    async fn write(&self, _: &[Envelope], _: bool) -> sink::Result<WriteReport> {
        Ok(WriteReport::clean())
    }

    async fn is_seeded(&self, index: &IndexName) -> sink::Result<bool> {
        self.call("seeded?", index.as_ref()).await;
        Ok(self.seeded.lock().unwrap().contains(index.as_ref()))
    }

    async fn is_rebuilding(&self, index: &IndexName) -> sink::Result<bool> {
        Ok(self.rebuilding.contains(index.as_ref()))
    }

    async fn reindex(&self, mapping: &IndexMapping) -> sink::Result<()> {
        let index = mapping.index.as_ref();
        self.call("reindex", index).await;
        self.seeded.lock().unwrap().remove(index);
        Ok(())
    }
}

struct Staged {
    sink: Arc<SlowSink>,
    stream: Arc<ChannelStream>,
    engine: SinkEngine,
}

fn staged(sink: SlowSink, indexes: usize) -> Staged {
    staged_over(Arc::new(sink), indexes)
}

/// A new process's engine over a sink an earlier one staged.
fn staged_over(sink: Arc<SlowSink>, indexes: usize) -> Staged {
    let mappings = mappings(indexes);
    let names: Vec<IndexName> = mappings.iter().map(|m| m.index.clone()).collect();
    let stream = Arc::new(ChannelStream::over(
        64,
        names.clone(),
        vec![sink_name("primary")],
    ));
    let engine = SinkEngine::new(
        sink_name("primary"),
        Arc::clone(&sink) as Arc<dyn Sink>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        mappings,
        Arc::new(crate::Progress::of(names, [sink_name("primary")])),
    );
    Staged {
        sink,
        stream,
        engine,
    }
}

impl Staged {
    async fn requests(&self) -> Vec<Vec<String>> {
        requests(&self.stream).await
    }

    /// Every backfill request published so far, by index, with whether it
    /// says its target started empty.
    async fn from_empty(&self) -> Vec<(String, bool)> {
        let mut consumer = self.stream.requests().unwrap().consumer;
        let mut requests = Vec::new();
        while let Ok(Ok(Some(delivery))) =
            tokio::time::timeout(Duration::from_millis(1), consumer.recv()).await
        {
            let (request, handle) = delivery.into_parts();
            handle.ack().await.unwrap();
            let Request::Backfill {
                index, from_empty, ..
            } = request
            else {
                panic!("a backfill request")
            };
            requests.push((index.as_ref().to_owned(), from_empty));
        }
        requests.sort();
        requests
    }
}

/// Every backfill request published so far, as the sorted index names.
async fn requests(stream: &ChannelStream) -> Vec<Vec<String>> {
    {
        let mut consumer = stream.requests().unwrap().consumer;
        let mut requests: Vec<String> = Vec::new();
        while let Ok(Ok(Some(delivery))) =
            tokio::time::timeout(Duration::from_millis(1), consumer.recv()).await
        {
            let (request, handle) = delivery.into_parts();
            handle.ack().await.unwrap();
            let Request::Backfill { index, .. } = request else {
                panic!("a backfill request")
            };
            requests.push(index.as_ref().to_owned());
        }
        // One staging's requests, one per index, read together.
        requests.sort();
        if requests.is_empty() {
            Vec::new()
        } else {
            vec![requests]
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_sinks_indexes_are_staged_concurrently_up_to_the_bound() {
    let staged = staged(SlowSink::default(), INDEXES);
    let started = tokio::time::Instant::now();
    staged.engine.stage(Continuity::Resumed).await.unwrap();

    assert_eq!(
        staged.sink.peak.load(Ordering::SeqCst),
        STAGE_CONCURRENCY,
        "as many indexes in flight as the bound allows, never more"
    );
    // Two calls per index (ensure, is_seeded), 24 indexes, 8 at a time.
    let rounds = (INDEXES * 2).div_ceil(STAGE_CONCURRENCY);
    assert!(
        started.elapsed() <= CALL * u32::try_from(rounds).unwrap(),
        "took {:?}",
        started.elapsed()
    );
}

#[tokio::test(start_paused = true)]
async fn one_indexs_steps_never_overlap_and_keep_their_order() {
    let stale: Vec<String> = (0..INDEXES).step_by(2).map(name).collect();
    let staged = staged(SlowSink::seeded(stale.clone()), INDEXES);
    staged.engine.stage(Continuity::Fresh).await.unwrap();

    assert!(!staged.sink.one_index_overlapped.load(Ordering::SeqCst));
    for i in 0..INDEXES {
        let expected: &[&str] = if stale.contains(&name(i)) {
            &["ensure", "seeded?", "reindex", "ensure", "seeded?"]
        } else {
            &["ensure", "seeded?", "empty?", "ensure", "seeded?"]
        };
        assert_eq!(staged.sink.calls_for(&name(i)), expected, "{}", name(i));
    }
    assert!(
        staged.sink.peak.load(Ordering::SeqCst) > 1,
        "the rebuilds overlap too"
    );
}

/// A source with no resume point lost the changes since an unseeded target
/// was last written, and a backfill writes only rows that exist: a target
/// that may hold documents is asked to start empty before its backfill, then
/// ensured again. Not a target
/// this staging created, not a seeded index (rebuilt as before), not with a
/// resume point, not when no backfill is asked.
#[tokio::test(start_paused = true)]
async fn a_fresh_source_starts_an_unseeded_index_from_an_empty_target() {
    let sink = || {
        SlowSink::seeded([name(0)])
            .holding([name(1)])
            .creating([name(3)])
    };

    let (fresh, stagings) = observed(staged(sink(), 4));
    fresh.engine.stage(Continuity::Fresh).await.unwrap();
    let asked = |i: usize| fresh.sink.calls_for(&name(i));
    assert_eq!(
        asked(0),
        ["ensure", "seeded?", "reindex", "ensure", "seeded?"]
    );
    assert_eq!(
        asked(1),
        ["ensure", "seeded?", "empty?", "ensure", "seeded?"]
    );
    assert_eq!(
        asked(2),
        ["ensure", "seeded?", "empty?", "ensure", "seeded?"]
    );
    assert_eq!(asked(3), ["ensure", "seeded?"]);
    assert_eq!(
        stagings.last(),
        (0..4)
            .map(|i| (name(i), IndexStaging::Backfilling))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        fresh.requests().await,
        vec![(0..4).map(name).collect::<Vec<_>>()]
    );

    let resumed = staged(sink(), 4);
    resumed.engine.stage(Continuity::Resumed).await.unwrap();
    let skipping = staged(sink(), 4);
    let engine = skipping.engine.skip_backfill(true);
    engine.stage(Continuity::Fresh).await.unwrap();
    for sink in [&resumed.sink, &skipping.sink] {
        assert!(
            !sink.calls().iter().any(|call| call.starts_with("empty?")),
            "{:?}",
            sink.calls()
        );
    }
}

/// Issue #667: a walk may leave out the rows that are no document only
/// into a target that holds nothing but what this process's lane writes:
/// one the staging that asks created. Any other unseeded target may hold
/// the document of a row that stopped being one while no change of it
/// reached the lane, which only the walk's delete removes, so its request
/// doesn't say it started empty and its walk builds every key.
#[tokio::test(start_paused = true)]
async fn only_a_target_the_asking_staging_created_is_asked_as_empty() {
    // An index found unseeded as it is, and one created now.
    let resumed = staged(SlowSink::default().creating([name(1)]), 2);
    resumed.engine.stage(Continuity::Resumed).await.unwrap();
    assert_eq!(
        resumed.from_empty().await,
        [(name(0), false), (name(1), true)]
    );

    // With the slot lost: the index holding documents is moved to a new
    // target, created; one holding none stays, and is not known empty.
    let fresh = staged(SlowSink::default().holding([name(1)]), 2);
    fresh.engine.stage(Continuity::Fresh).await.unwrap();
    assert_eq!(
        fresh.from_empty().await,
        [(name(0), false), (name(1), true)]
    );
}

/// The review of #675, (a): the slot is lost while a sink takes no
/// backfill, so nothing empties or rebuilds its unseeded index; a later
/// start with the backfill on finds the slot, and backfills in place. That
/// walk builds every key: the index may hold documents of rows soft-deleted
/// or filtered out while the slot was gone. The same for a start under
/// `skip_backfill` followed by one without.
#[tokio::test(start_paused = true)]
async fn a_backfill_in_place_after_a_start_that_asked_none_is_not_asked_as_empty() {
    for skipping in [false, true] {
        let sink = Arc::new(SlowSink::default().holding([name(0)]));
        let first = staged_over(Arc::clone(&sink), 1);
        let engine = if skipping {
            first.engine.skip_backfill(true)
        } else {
            first.engine.with_options(SinkOptions { backfill: false })
        };
        engine.stage(Continuity::Fresh).await.unwrap();
        assert!(requests(&first.stream).await.is_empty());

        let second = staged_over(sink, 1);
        second.engine.stage(Continuity::Resumed).await.unwrap();
        assert_eq!(second.from_empty().await, [(name(0), false)]);
    }
}

#[tokio::test(start_paused = true)]
async fn one_backfill_request_names_every_unseeded_index() {
    let seeded: Vec<String> = (0..INDEXES).filter(|i| i % 3 == 0).map(name).collect();
    let staged = staged(SlowSink::seeded(seeded.clone()), INDEXES);
    staged.engine.stage(Continuity::Resumed).await.unwrap();

    let unseeded: Vec<String> = (0..INDEXES)
        .map(name)
        .filter(|n| !seeded.contains(n))
        .collect();
    assert_eq!(staged.requests().await, vec![unseeded]);
}

#[tokio::test(start_paused = true)]
async fn a_fresh_source_requests_the_rebuilt_and_the_unseeded_indexes_once() {
    let stale: Vec<String> = (0..INDEXES).filter(|i| i % 4 == 0).map(name).collect();
    let staged = staged(SlowSink::seeded(stale), INDEXES);
    staged.engine.stage(Continuity::Fresh).await.unwrap();

    assert_eq!(
        staged.requests().await,
        vec![(0..INDEXES).map(name).collect::<Vec<_>>()]
    );
}

/// A staging that fails as a whole (a `Fresh` source, where one index not
/// ensured fails it: #471, R4) names every failure it saw, and the chains in
/// flight finish.
#[tokio::test(start_paused = true)]
async fn every_failure_seen_is_named_and_the_chains_in_flight_finish() {
    let failing = [name(3), name(5)];
    let staged = staged(SlowSink::default().failing(failing.clone()), INDEXES);
    let error = staged.engine.stage(Continuity::Fresh).await.unwrap_err();

    let EngineError::Staging(failures) = &error else {
        panic!("expected a staging error, got {error:?}");
    };
    let named: Vec<&str> = failures.iter().map(|(index, _)| index.as_ref()).collect();
    assert_eq!(named, [failing[0].as_str(), failing[1].as_str()]);
    let message = error.to_string();
    for index in &failing {
        assert!(
            message.contains(&format!("`{index}`")),
            "{message:?} names {index}"
        );
        assert!(message.contains(&format!("{index} refused")), "{message:?}");
    }
    for i in 0..STAGE_CONCURRENCY {
        assert!(
            staged.sink.calls().contains(&format!("ensure {}", name(i))),
            "{} was in flight and finished",
            name(i)
        );
        if !failing.contains(&name(i)) {
            assert!(
                staged
                    .sink
                    .calls()
                    .contains(&format!("seeded? {}", name(i))),
                "{} ran its chain to the end",
                name(i)
            );
        }
    }
    assert!(
        staged.requests().await.is_empty(),
        "a failed stage requests nothing; it is retried whole"
    );
}

/// A cluster that takes connections and never answers: every call fails after
/// its timeout. The stage gives up after one wave, not one per eight indexes.
#[tokio::test(start_paused = true)]
async fn after_a_failure_no_new_index_is_started() {
    let staged = staged(SlowSink::default().failing((0..INDEXES).map(name)), INDEXES);
    let started = tokio::time::Instant::now();
    let error = staged.engine.stage(Continuity::Fresh).await.unwrap_err();

    assert!(
        started.elapsed() < CALL * 2,
        "took {:?}, more than one failure's duration",
        started.elapsed()
    );
    let EngineError::Staging(failures) = &error else {
        panic!("expected a staging error, got {error:?}");
    };
    let named: Vec<String> = failures
        .iter()
        .map(|(index, _)| index.to_string())
        .collect();
    let in_flight: Vec<String> = (0..STAGE_CONCURRENCY).map(name).collect();
    assert_eq!(named, in_flight, "only the indexes started are reported");
    for i in STAGE_CONCURRENCY..INDEXES {
        assert!(
            staged.sink.calls_for(&name(i)).is_empty(),
            "{} was never started",
            name(i)
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_stateless_sink_stages_its_indexes_concurrently_and_asks_nothing() {
    let staged = staged(SlowSink::default(), INDEXES);
    let engine = staged.engine.with_options(SinkOptions { backfill: false });
    engine.stage(Continuity::Fresh).await.unwrap();

    assert_eq!(staged.sink.peak.load(Ordering::SeqCst), STAGE_CONCURRENCY);
    assert!(
        staged
            .sink
            .calls()
            .iter()
            .all(|call| call.starts_with("ensure "))
    );
}

#[tokio::test(start_paused = true)]
async fn a_reindex_control_stages_its_indexes_concurrently() {
    let all: Vec<String> = (0..INDEXES).map(name).collect();
    let staged = staged(SlowSink::seeded(all.clone()), INDEXES);
    staged.engine.stage(Continuity::Resumed).await.unwrap();
    assert!(staged.requests().await.is_empty());

    let (control, mut receiver) = tokio::sync::mpsc::channel(1);
    control
        .send(SinkControl::Reindex {
            indexes: mappings(INDEXES).into_iter().map(|m| m.index).collect(),
        })
        .await
        .unwrap();
    drop(control);
    let Staged {
        sink,
        stream,
        engine,
    } = staged;
    let staged = (sink, stream);
    let run = tokio::spawn(async move { engine.run(&mut receiver).await });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while staged.0.calls_for(&name(INDEXES - 1)).len() < 4 && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(CALL).await;
    }
    tokio::time::sleep(CALL).await;
    run.abort();

    assert_eq!(staged.0.peak.load(Ordering::SeqCst), STAGE_CONCURRENCY);
    for index in &all {
        assert_eq!(
            staged.0.calls_for(index),
            ["ensure", "seeded?", "reindex", "ensure"]
        );
    }
    assert_eq!(requests(&staged.1).await, vec![all]);
}

#[tokio::test(start_paused = true)]
async fn a_reindex_naming_an_index_twice_stages_it_once() {
    let all: Vec<String> = (0..2).map(name).collect();
    let staged = staged(SlowSink::seeded(all.clone()), 2);
    staged.engine.stage(Continuity::Resumed).await.unwrap();

    let first = mappings(1).remove(0).index;
    let second = mappings(2).remove(1).index;
    let (control, mut receiver) = tokio::sync::mpsc::channel(1);
    control
        .send(SinkControl::Reindex {
            indexes: vec![first.clone(), second, first],
        })
        .await
        .unwrap();
    drop(control);
    let Staged {
        sink,
        stream,
        engine,
    } = staged;
    let run = tokio::spawn(async move { engine.run(&mut receiver).await });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while sink.calls_for(&name(1)).len() < 4 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(CALL).await;
    }
    tokio::time::sleep(CALL * 4).await;
    run.abort();

    assert!(!sink.one_index_overlapped.load(Ordering::SeqCst));
    for index in &all {
        assert_eq!(
            sink.calls_for(index),
            ["ensure", "seeded?", "reindex", "ensure"]
        );
    }
    assert_eq!(requests(&stream).await, vec![all]);
}

fn restaging(staged: &Staged) -> Vec<String> {
    (0..INDEXES)
        .map(name)
        .filter(|index| {
            staged
                .engine
                .lane_health(&stream::LaneKey::new(
                    IndexName::try_new(index.as_str()).unwrap(),
                    sink_name("primary"),
                ))
                .kind()
                == "restaging"
        })
        .collect()
}

/// Review of #476, 2 and 4: under `Resumed`, one index failing anywhere among
/// many leaves only itself out: once one index was ensured the destination
/// answers, so every other index is still started, at most
/// [`STAGE_CONCURRENCY`] at a time.
#[tokio::test(start_paused = true)]
async fn a_failing_index_anywhere_among_many_leaves_only_itself_out() {
    for failing in [0, INDEXES / 2, INDEXES - 1] {
        let staged = staged(
            SlowSink::seeded((0..INDEXES).map(name)).failing([name(failing)]),
            INDEXES,
        );
        let started = tokio::time::Instant::now();
        staged.engine.stage(Continuity::Resumed).await.unwrap();
        assert_eq!(restaging(&staged), [name(failing)], "failing {failing}");
        // Two calls per index but the failing one's single ensure, eight at a
        // time: the rest are not tried one by one.
        let rounds = (INDEXES * 2).div_ceil(STAGE_CONCURRENCY) + 1;
        assert!(
            started.elapsed() <= CALL * u32::try_from(rounds).unwrap(),
            "failing {failing}: staged concurrently, took {:?}",
            started.elapsed()
        );
        for i in 0..INDEXES {
            assert!(
                staged
                    .sink
                    .calls_for(&name(i))
                    .contains(&"ensure".to_owned()),
                "failing {failing}: {} was tried",
                name(i)
            );
        }
        assert!(staged.sink.peak.load(Ordering::SeqCst) <= STAGE_CONCURRENCY);
    }
}

/// Review of #476, 3: a first wave refused whole with healthy indexes after
/// it: further indexes are tried one at a time; the first that is ensured
/// shows the destination answers, and the rest go on.
#[tokio::test(start_paused = true)]
async fn a_refused_first_wave_with_healthy_indexes_after_it_goes_on() {
    let refused: Vec<String> = (0..STAGE_CONCURRENCY).map(name).collect();
    let staged = staged(
        SlowSink::seeded((0..INDEXES).map(name)).failing(refused.clone()),
        INDEXES,
    );
    staged.engine.stage(Continuity::Resumed).await.unwrap();
    assert_eq!(restaging(&staged), refused);
    assert!(staged.sink.peak.load(Ordering::SeqCst) <= STAGE_CONCURRENCY);
}

/// Review of #476, 3: a destination that refuses everything costs one wave
/// and at most [`STAGE_CONCURRENCY`] more tries, one at a time, then the
/// staging fails as a whole and marks no lane.
#[tokio::test(start_paused = true)]
async fn a_destination_down_is_tried_one_more_wave_one_at_a_time_then_fails() {
    let staged = staged(SlowSink::default().failing((0..INDEXES).map(name)), INDEXES);
    let started = tokio::time::Instant::now();
    assert!(staged.engine.stage(Continuity::Resumed).await.is_err());
    let ensures = staged
        .sink
        .calls()
        .iter()
        .filter(|call| call.starts_with("ensure "))
        .count();
    assert_eq!(
        ensures,
        2 * STAGE_CONCURRENCY,
        "one wave and one more, no more"
    );
    assert!(
        started.elapsed() <= CALL * u32::try_from(STAGE_CONCURRENCY + 1).unwrap(),
        "the extra tries go one at a time: {:?}",
        started.elapsed()
    );
    assert!(restaging(&staged).is_empty(), "no lane marked");
}

/// Review of #476, 2: many lanes due to be staged again at once are staged
/// at most [`STAGE_CONCURRENCY`] at a time, never in one unbounded burst.
#[tokio::test(start_paused = true)]
async fn many_lanes_due_at_once_are_staged_again_at_most_the_bound_at_a_time() {
    let staged = staged(SlowSink::seeded((0..INDEXES).map(name)), INDEXES);
    staged.engine.stage(Continuity::Resumed).await.unwrap();
    let now = tokio::time::Instant::now();
    for i in 0..INDEXES {
        let lane = stream::LaneKey::new(IndexName::try_new(name(i)).unwrap(), sink_name("primary"));
        let mut state = staged.engine.lane_state(&lane);
        assert!(state.restage("gone".to_owned(), now));
        staged.engine.store_lane(&lane, &state, true);
    }
    staged.sink.peak.store(0, Ordering::SeqCst);
    let engine = Arc::new(staged.engine);
    let running = tokio::spawn({
        let engine = Arc::clone(&engine);
        async move {
            let (_control, mut rx) = tokio::sync::mpsc::channel::<SinkControl>(1);
            engine.run(&mut rx).await
        }
    });
    let opened = tokio::time::timeout(Duration::from_secs(60), async {
        while (0..INDEXES).any(|i| {
            !engine
                .lane_health(&stream::LaneKey::new(
                    IndexName::try_new(name(i)).unwrap(),
                    sink_name("primary"),
                ))
                .is_open()
        }) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await;
    assert!(opened.is_ok(), "every lane is staged again and opens");
    assert!(
        staged.sink.peak.load(Ordering::SeqCst) <= STAGE_CONCURRENCY,
        "at most the bound at a time: {}",
        staged.sink.peak.load(Ordering::SeqCst)
    );
    running.abort();
}

fn ensures(sink: &SlowSink) -> usize {
    sink.calls()
        .iter()
        .filter(|call| call.starts_with("ensure "))
        .count()
}

fn lane_of(i: usize) -> stream::LaneKey {
    stream::LaneKey::new(IndexName::try_new(name(i)).unwrap(), sink_name("primary"))
}

/// Second review of #476, 2: a destination that stops answering after one
/// index was ensured. Once [`STAGE_CONCURRENCY`] indexes in a row failed,
/// staging starts no more: a bounded number of ensures and of time, and the
/// indexes not tried are left restaging as not tried, for `start_restages`
/// to stage again under its own bound.
#[tokio::test(start_paused = true)]
async fn a_destination_that_dies_after_one_ensure_stops_the_spread() {
    const MANY: usize = 200;
    let staged = staged(
        SlowSink::seeded((0..MANY).map(name)).failing((1..MANY).map(name)),
        MANY,
    );
    let started = tokio::time::Instant::now();
    staged.engine.stage(Continuity::Resumed).await.unwrap();
    let tried = ensures(&staged.sink);
    // The failures in flight when the eighth in a row arrives still complete:
    // at most three waves, however many indexes the sink has.
    assert!(
        tried <= 1 + 3 * STAGE_CONCURRENCY,
        "{tried} ensures for a destination that died after the first"
    );
    assert!(
        started.elapsed() <= CALL * 4,
        "took {:?}",
        started.elapsed()
    );
    let untried = (0..MANY)
        .rev()
        .find(|i| staged.sink.calls_for(&name(*i)).is_empty())
        .expect("an index was not tried");
    let health = staged.engine.lane_health(&lane_of(untried));
    assert!(
        matches!(&health, crate::LaneHealth::Restaging { reason, .. } if reason.contains("not tried")),
        "{health:?}"
    );
}

/// Second review of #476, 2: a stop asked while a staging spreads over many
/// indexes starts no index after it; the staging returns once what was in
/// flight returned, and the rest is left for the stop to release.
#[tokio::test(start_paused = true)]
async fn a_stop_during_a_spread_staging_starts_no_more_indexes() {
    const MANY: usize = 200;
    let Staged { sink, engine, .. } = staged(SlowSink::seeded((0..MANY).map(name)), MANY);
    let stop = Stop::new();
    let engine = engine.with_stop(stop.clone());
    let started = tokio::time::Instant::now();
    let asked = tokio::spawn({
        let stop = stop.clone();
        let sink = Arc::clone(&sink);
        async move {
            tokio::time::sleep(CALL * 3 + CALL / 2).await;
            stop.request();
            ensures(&sink)
        }
    });
    engine.stage(Continuity::Resumed).await.unwrap();
    let at_the_stop = asked.await.unwrap();
    assert_eq!(
        ensures(&sink),
        at_the_stop,
        "no index started after the stop"
    );
    assert!(
        started.elapsed() <= CALL * 5,
        "returned once what was in flight returned: {:?}",
        started.elapsed()
    );
}

/// Polish of the second review of #476: an index left out again by a later
/// staging shows the latest error as its reason, not the first.
#[tokio::test(start_paused = true)]
async fn an_index_left_out_again_shows_the_latest_error() {
    let staged = staged(
        SlowSink::seeded((0..INDEXES).map(name)).failing([name(0)]),
        INDEXES,
    );
    staged.engine.stage(Continuity::Resumed).await.unwrap();
    staged.engine.stage(Continuity::Resumed).await.unwrap();
    let health = staged.engine.lane_health(&lane_of(0));
    assert!(
        matches!(&health, crate::LaneHealth::Restaging { reason, .. } if reason.contains("attempt 2")),
        "{health:?}"
    );
}

/// Records what each staging reported: a sink's whole staging, and each
/// index staged on its own.
#[derive(Debug, Default)]
struct Stagings {
    sinks: Mutex<Vec<SinkStaging>>,
    alone: Mutex<Vec<(String, IndexStaging)>>,
}

impl Stagings {
    /// The last whole staging, as each index's name and outcome.
    fn last(&self) -> Vec<(String, IndexStaging)> {
        self.sinks
            .lock()
            .unwrap()
            .last()
            .expect("a staging was reported")
            .iter()
            .map(|(index, found)| (index.as_ref().to_owned(), found))
            .collect()
    }

    fn alone(&self) -> Vec<(String, IndexStaging)> {
        self.alone.lock().unwrap().clone()
    }
}

impl Observer for Stagings {
    fn on_sink_started(&self, _: &SinkName, staging: &SinkStaging) {
        self.sinks.lock().unwrap().push(staging.clone());
    }

    fn on_index_staged(&self, _: &SinkName, index: &IndexName, found: IndexStaging) {
        self.alone
            .lock()
            .unwrap()
            .push((index.as_ref().to_owned(), found));
    }
}

/// `staged`, reporting to the observer returned.
fn observed(staged: Staged) -> (Staged, Arc<Stagings>) {
    let stagings = Arc::new(Stagings::default());
    let Staged {
        sink,
        stream,
        engine,
    } = staged;
    let engine = engine.with_observer(Arc::clone(&stagings) as Arc<dyn Observer>);
    (
        Staged {
            sink,
            stream,
            engine,
        },
        stagings,
    )
}

/// Each of the 24 indexes with the outcome `found` gives its number.
fn each(found: impl Fn(usize) -> IndexStaging) -> Vec<(String, IndexStaging)> {
    (0..INDEXES).map(|i| (name(i), found(i))).collect()
}

/// Issue #574: a staging reports one outcome for every index of its sink,
/// whatever it found of each. Every third index is seeded, one can't be
/// ensured, the rest need a backfill: none is left out of the report.
#[tokio::test(start_paused = true)]
async fn a_staging_reports_what_it_found_of_every_index() {
    let seeded = |i: usize| i % 3 == 0;
    let (staged, stagings) = observed(staged(
        SlowSink::seeded((0..INDEXES).filter(|i| seeded(*i)).map(name)).failing([name(7)]),
        INDEXES,
    ));
    staged.engine.stage(Continuity::Resumed).await.unwrap();

    assert_eq!(
        stagings.last(),
        each(|i| match i {
            7 => IndexStaging::SetAside,
            i if seeded(i) => IndexStaging::Seeded,
            _ => IndexStaging::Backfilling,
        })
    );
}

/// Under `--skip-backfill` an unseeded index is reported unseeded, one whose
/// lane writes a copy reads don't see rebuilding, and neither as seeded.
#[tokio::test(start_paused = true)]
async fn a_staging_that_skips_the_backfill_reports_the_unseeded_indexes() {
    let (staged, stagings) = observed(staged(
        SlowSink::seeded((0..INDEXES).step_by(2).map(name)).rebuilding([name(1)]),
        INDEXES,
    ));
    let engine = staged.engine.skip_backfill(true);
    engine.stage(Continuity::Resumed).await.unwrap();

    assert_eq!(
        stagings.last(),
        each(|i| match i {
            1 => IndexStaging::Rebuilding,
            i if i % 2 == 0 => IndexStaging::Seeded,
            _ => IndexStaging::Unseeded,
        })
    );
    assert!(requests(&staged.stream).await.is_empty());
}

/// A sink with `backfill = false` is never asked whether an index is
/// seeded: every index is reported live only, a rebuild as rebuilding.
#[tokio::test(start_paused = true)]
async fn a_sink_that_takes_no_backfill_reports_its_indexes_live_only() {
    let (staged, stagings) = observed(staged(
        SlowSink::seeded((0..INDEXES).map(name)).rebuilding([name(4)]),
        INDEXES,
    ));
    let engine = staged.engine.with_options(SinkOptions { backfill: false });
    engine.stage(Continuity::Resumed).await.unwrap();

    assert_eq!(
        stagings.last(),
        each(|i| match i {
            4 => IndexStaging::Rebuilding,
            _ => IndexStaging::LiveOnly,
        })
    );
}

/// A sink engine staged again after a restart asks for nothing twice, and
/// still reports each backfill outstanding beside the seeded indexes.
#[tokio::test(start_paused = true)]
async fn a_second_staging_reports_the_backfills_still_outstanding() {
    let (staged, stagings) = observed(staged(
        SlowSink::seeded((0..INDEXES).step_by(2).map(name)),
        INDEXES,
    ));
    staged.engine.stage(Continuity::Resumed).await.unwrap();
    let first = stagings.last();
    assert_eq!(staged.requests().await.len(), 1);
    staged.engine.stage(Continuity::Resumed).await.unwrap();

    assert!(staged.requests().await.is_empty(), "asked once");
    assert_eq!(stagings.last(), first);
    assert_eq!(
        first,
        each(|i| if i % 2 == 0 {
            IndexStaging::Seeded
        } else {
            IndexStaging::Backfilling
        })
    );
}

/// A `Fresh` source makes every seed stale: each index is rebuilt and
/// reported as backfilling, none as seeded.
#[tokio::test(start_paused = true)]
async fn a_fresh_staging_reports_every_rebuilt_index_backfilling() {
    let (staged, stagings) = observed(staged(
        SlowSink::seeded((0..INDEXES).step_by(2).map(name)),
        INDEXES,
    ));
    staged.engine.stage(Continuity::Fresh).await.unwrap();

    assert_eq!(stagings.last(), each(|_| IndexStaging::Backfilling));
}

/// A staging under the stop ensures and asks nothing: it reports that it
/// learned nothing of each index, and the one it could not ensure set aside.
#[tokio::test(start_paused = true)]
async fn a_staging_under_the_stop_reports_that_it_learned_nothing() {
    let (staged, stagings) = observed(staged(
        SlowSink::seeded((0..INDEXES).map(name)).failing([name(INDEXES - 1)]),
        INDEXES,
    ));
    let stop = Stop::new();
    stop.request();
    let engine = staged.engine.with_stop(stop);
    engine.stage(Continuity::Resumed).await.unwrap();

    assert_eq!(
        stagings.last(),
        each(|i| if i == INDEXES - 1 {
            IndexStaging::SetAside
        } else {
            IndexStaging::NotStaged
        })
    );
}

/// An index a staging set aside is staged again on its own, which reports
/// what it found: seeded, or its backfill asked.
#[tokio::test(start_paused = true)]
async fn an_index_staged_on_its_own_reports_what_it_found() {
    let (staged, stagings) = observed(staged(
        SlowSink::seeded((0..INDEXES).filter(|i| *i != 9).map(name)).failing([name(8), name(9)]),
        INDEXES,
    ));
    staged.engine.stage(Continuity::Resumed).await.unwrap();
    assert_eq!(
        stagings.last(),
        each(|i| match i {
            8 | 9 => IndexStaging::SetAside,
            _ => IndexStaging::Seeded,
        })
    );
    assert!(stagings.alone().is_empty());

    staged.sink.healed.store(true, Ordering::SeqCst);
    for i in [8, 9] {
        let index = IndexName::try_new(name(i)).unwrap();
        let found = staged.engine.ensure_again(&index).await.unwrap();
        staged
            .engine
            .report_restaged(&index, found, &LaneHealth::Open);
    }
    assert_eq!(
        stagings.alone(),
        [
            (name(8), IndexStaging::Seeded),
            (name(9), IndexStaging::Backfilling)
        ]
    );
}

/// The review of #575, 5: a stop that comes while a staging ensures cuts it
/// short after the sink was asked. It reports what it found of the indexes
/// it reached, seeded or unseeded with no backfill asked, and sets the rest
/// aside; none reads as not staged.
#[tokio::test(start_paused = true)]
async fn a_staging_a_stop_cuts_short_reports_what_it_had_found() {
    let (staged, stagings) = observed(staged(
        SlowSink::seeded((0..INDEXES).filter(|i| *i != 1).map(name)),
        INDEXES,
    ));
    let stop = Stop::new();
    let engine = staged.engine.with_stop(stop.clone());
    let asked = tokio::spawn(async move {
        tokio::time::sleep(CALL / 2).await;
        stop.request();
    });
    engine.stage(Continuity::Resumed).await.unwrap();
    asked.await.unwrap();

    let reached = |i: usize| {
        staged
            .sink
            .calls_for(&name(i))
            .contains(&"seeded?".to_owned())
    };
    assert!(reached(1), "the unseeded index was reached before the stop");
    assert!((0..INDEXES).any(|i| !reached(i)), "the stop cut it short");
    assert_eq!(
        stagings.last(),
        each(|i| match i {
            i if !reached(i) => IndexStaging::SetAside,
            1 => IndexStaging::Unseeded,
            _ => IndexStaging::Seeded,
        })
    );
    assert!(
        requests(&staged.stream).await.is_empty(),
        "no backfill is asked under the stop"
    );
}

/// The second review of #575, 2: a `Fresh` staging the stop cuts short
/// stages no rebuild, so the seeds it found are stale and it says nothing
/// of them; an index it never reached has an open lane no one stages again,
/// so it is not staged rather than set aside. Only what holds whatever the
/// source is, an index with no snapshot and nothing asked, is reported.
#[tokio::test(start_paused = true)]
async fn a_fresh_staging_a_stop_cuts_short_reports_no_stale_seed() {
    let (staged, stagings) = observed(staged(
        SlowSink::seeded((0..INDEXES).filter(|i| *i != 1).map(name)),
        INDEXES,
    ));
    let stop = Stop::new();
    let engine = staged.engine.with_stop(stop.clone());
    let asked = tokio::spawn(async move {
        tokio::time::sleep(CALL / 2).await;
        stop.request();
    });
    engine.stage(Continuity::Fresh).await.unwrap();
    asked.await.unwrap();

    let reached = |i: usize| {
        staged
            .sink
            .calls_for(&name(i))
            .contains(&"seeded?".to_owned())
    };
    assert!(reached(0) && reached(1), "some indexes were reached");
    assert!((0..INDEXES).any(|i| !reached(i)), "the stop cut it short");
    assert_eq!(
        stagings.last(),
        each(|i| match i {
            1 => IndexStaging::Unseeded,
            _ => IndexStaging::NotStaged,
        })
    );
    assert!(
        staged
            .sink
            .calls()
            .iter()
            .all(|call| !call.contains("reindex")),
        "no rebuild is staged under the stop"
    );
}

/// The review of #575, 7: a lane whose target went missing is staged again
/// by `restage`, and what it found is reported once the lane is open: still
/// seeded, a backfill asked for an index found unseeded, a backfill cut and
/// asked again. Under the stop nothing is asked, and the index is reported
/// set aside while its lane is left `restaging`.
#[tokio::test(start_paused = true)]
async fn a_restage_reports_what_it_found_of_its_index() {
    let (staged, stagings) = observed(staged(
        SlowSink::seeded((0..INDEXES).filter(|i| ![3, 4].contains(i)).map(name)),
        INDEXES,
    ));
    let stop = Stop::new();
    let engine = staged.engine.with_stop(stop.clone());
    let index = |i: usize| IndexName::try_new(name(i)).unwrap();
    engine.stage(Continuity::Resumed).await.unwrap();
    assert_eq!(
        requests(&staged.stream).await,
        [vec![name(3), name(4)]],
        "the first staging asks for the two unseeded indexes"
    );

    let reopened = |i: usize, found| engine.report_restaged(&index(i), found, &LaneHealth::Open);
    reopened(0, engine.restage(&index(0)).await.unwrap());
    staged.sink.seeded.lock().unwrap().remove(&name(1));
    reopened(1, engine.restage(&index(1)).await.unwrap());
    assert_eq!(requests(&staged.stream).await, [vec![name(1)]]);
    reopened(3, engine.restage(&index(3)).await.unwrap());
    assert_eq!(
        requests(&staged.stream).await,
        [vec![name(3)]],
        "a restage cuts the backfill asked for the old target and asks again"
    );
    stop.request();
    let found = engine.restage(&index(4)).await.unwrap();
    assert!(requests(&staged.stream).await.is_empty());
    let left_restaging = LaneHealth::Restaging {
        since: tokio::time::Instant::now(),
        reason: "gone".to_owned(),
    };
    engine.report_restaged(&index(4), found, &left_restaging);
    reopened(4, found);

    assert_eq!(
        stagings.alone(),
        [
            (name(0), IndexStaging::Seeded),
            (name(1), IndexStaging::Backfilling),
            (name(3), IndexStaging::Backfilling),
            (name(4), IndexStaging::SetAside),
            (name(4), IndexStaging::Unseeded),
        ]
    );
}
