use super::*;

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use engine::{BuildStats, CommitStats, IndexStaging};
use futures::StreamExt;
use futures::stream::{self, BoxStream};
use kernel::{
    ColumnName, DatabaseSchema, Envelope, GenericValue, IndexMapping, PortEntry, Position,
    TableName,
};
use sink::{Sink, SinkError, SinkOptions, WriteReport};
use source::cdc::{ChangeEvent, LiveChange, PoolStatements, SlowQuery, StatementCounts};
use source::document::{Document, DocumentBuilder, DocumentId};
use source::{RowImage, RowKey};
use stream_channel::ChannelStream;
use tokio::sync::{Notify, oneshot};

use crate::observer::StatusObserver;
use crate::status::{IndexState, Phase, SinkPhase};

fn users() -> IndexName {
    IndexName::try_new("users").unwrap()
}

fn primary() -> SinkName {
    SinkName::try_new("primary").unwrap()
}

/// What a staging of a sink over `users` alone reports when it found `users`.
fn found(users_found: IndexStaging) -> engine::SinkStaging {
    engine::SinkStaging::of([&users()], |_| users_found)
}

fn commit(envelopes: usize) -> CommitStats {
    CommitStats::new(envelopes, Duration::from_millis(5), crate::Work::Live)
}

/// A status over `users` on `sinks` that reads each sink's committed count
/// from the progress it returns.
fn status_over(sinks: &[SinkName]) -> (Arc<Status>, Arc<engine::Progress>) {
    let progress = Arc::new(engine::Progress::of([users()], sinks.iter().cloned()));
    let status = Status::new([users()], sinks.iter().cloned(), Instant::now())
        .with_progress(Arc::clone(&progress));
    (Arc::new(status), progress)
}

/// `changes` live changes read, as the ingest engine reports and counts
/// them, granted as one step and routed to `lane` as one item: its key.
fn read_and_route(
    observer: &StatusObserver,
    progress: &engine::Progress,
    lanes: &[::stream::LaneKey],
    changes: u64,
) -> ::stream::ItemKey {
    for _ in 0..changes {
        observer.on_change_captured();
        progress.change_read();
    }
    let step = progress.close_step();
    let key = progress.next_key(&users()).unwrap();
    for lane in lanes {
        progress.published_step(lane, key, Position::new(1), Position::new(changes), step);
    }
    key
}

/// The docs pass of the closing round: readiness is the deployment's and
/// each sink engine's phase alone. A detached lane, or one whose index keeps
/// a gap, leaves `/readyz` ready: the lane is reported on `/status`, and the
/// fence refuses what it doesn't hold.
#[test]
fn a_detached_lane_or_a_gap_leaves_the_deployment_ready() {
    let (status, _progress) = status_over(&[primary()]);
    let observer = StatusObserver::new(Arc::clone(&status));
    observer.on_indexes_ensured(&primary(), 1);
    observer.on_sink_started(&primary(), &found(IndexStaging::Seeded));
    observer.on_live_started();
    assert!(status.is_ready());
    let lane = ::stream::LaneKey::new(users(), primary());
    observer.on_lane_health(
        &lane,
        &engine::LaneHealth::Detached {
            since: tokio::time::Instant::now(),
            reason: "blocked".to_owned(),
            through: Some("10".to_owned()),
        },
    );
    assert!(status.is_ready(), "a detached lane");
    observer.on_lane_gaps(
        &lane,
        &[sink::Gap {
            from: Some("10".to_owned()),
            to: Some("20".to_owned()),
        }],
    );
    assert!(status.is_ready(), "a detached lane with a gap");
    observer.on_lane_health(&lane, &engine::LaneHealth::Open);
    assert!(status.is_ready(), "an attached lane with a gap");
}

/// The review of #498, m5: an index whose writes go unseen with no backfill
/// asked (a start with `--skip-backfill` mid-rebuild) reads `rebuilding` on
/// its sink and in `indexes`, and the deployment is live; a backfill asked
/// makes it `backfilling`, its seed `seeded`.
#[test]
fn an_index_rebuilt_with_no_backfill_reads_rebuilding() {
    let (status, _) = status_over(&[primary()]);
    let observer = StatusObserver::new(Arc::clone(&status));
    observer.on_indexes_ensured(&primary(), 1);
    observer.on_index_rebuilding(&primary(), &users());
    assert_eq!(
        status.snapshot().indexes.get("users"),
        Some(&IndexState::Pending),
        "the fence alone hears a rebuild announced before the marker moved"
    );
    observer.on_index_writes_unseen(&primary(), &users());
    observer.on_sink_started(&primary(), &found(IndexStaging::Rebuilding));
    observer.on_live_started();
    let snap = status.snapshot();
    assert_eq!(snap.indexes.get("users"), Some(&IndexState::Rebuilding));
    assert_eq!(
        snap.sinks["primary"].indexes.get("users"),
        Some(&IndexState::Rebuilding)
    );
    assert_eq!(snap.sinks["primary"].phase, SinkPhase::Live);
    assert_eq!(snap.phase, Phase::Live);
    assert!(status.is_ready());
    let json = serde_json::to_value(&snap).unwrap();
    assert_eq!(json["indexes"]["users"], "rebuilding", "{json}");

    observer.on_backfill_requested(&primary(), &[users()]);
    assert_eq!(
        status.snapshot().indexes.get("users"),
        Some(&IndexState::Backfilling)
    );
    observer.on_index_seeded(&primary(), &users());
    assert_eq!(
        status.snapshot().indexes.get("users"),
        Some(&IndexState::Seeded)
    );
}

/// The review of #498, round 2, m2: an index whose backfill was asked stays
/// `backfilling` when its writes go unseen (a reindex during its first
/// backfill).
#[test]
fn a_backfilling_index_stays_backfilling_when_its_writes_go_unseen() {
    let (status, _) = status_over(&[primary()]);
    let observer = StatusObserver::new(Arc::clone(&status));
    observer.on_indexes_ensured(&primary(), 1);
    observer.on_backfill_requested(&primary(), &[users()]);
    observer.on_index_rebuilding(&primary(), &users());
    observer.on_index_writes_unseen(&primary(), &users());
    assert_eq!(
        status.snapshot().indexes.get("users"),
        Some(&IndexState::Backfilling)
    );
}

/// A rebuild put back to detached (its lane writes what reads see again,
/// with no seed) reads no state remembered from before it read `rebuilding`
/// (the review of #575, 4): the sink says nothing more of the index, and its
/// lane's health shows it detached.
#[test]
fn a_rebuild_put_back_reads_detached_not_what_it_read_before() {
    let (status, _) = status_over(&[primary()]);
    let observer = StatusObserver::new(Arc::clone(&status));
    observer.on_indexes_ensured(&primary(), 1);
    observer.on_index_seeded(&primary(), &users());
    observer.on_index_writes_unseen(&primary(), &users());
    assert_eq!(
        status.snapshot().indexes.get("users"),
        Some(&IndexState::Rebuilding)
    );
    observer.on_index_writes_seen(&primary(), &users());
    assert_eq!(
        status.snapshot().indexes.get("users"),
        Some(&IndexState::Pending)
    );
    observer.on_lane_health(
        &::stream::LaneKey::new(users(), primary()),
        &engine::LaneHealth::Detached {
            since: tokio::time::Instant::now(),
            reason: "put back".to_owned(),
            through: None,
        },
    );
    assert_eq!(
        status.snapshot().indexes.get("users"),
        Some(&IndexState::Detached)
    );
}

/// The observer drives the status surface through a full lifecycle — one
/// ingest side, one sink — and the snapshot serializes to the `/status` shape.
#[test]
fn observer_drives_status_through_its_lifecycle() {
    let (status, progress) = status_over(&[primary()]);
    let observer = StatusObserver::new(Arc::clone(&status));

    let snap = status.snapshot();
    assert_eq!(snap.phase, Phase::Starting);
    assert_eq!(snap.indexes.get("users"), Some(&IndexState::Pending));
    assert!(!status.is_ready());

    // The sink engine stages: ensures its index, requests a backfill, follows.
    observer.on_indexes_ensured(&primary(), 1);
    observer.on_backfill_requested(&primary(), &[users()]);
    observer.on_sink_started(&primary(), &found(IndexStaging::Backfilling));
    observer.on_live_started();
    let snap = status.snapshot();
    assert_eq!(snap.phase, Phase::Backfilling);
    assert_eq!(snap.indexes.get("users"), Some(&IndexState::Backfilling));
    assert_eq!(snap.sinks["primary"].phase, SinkPhase::Backfilling);
    assert!(status.is_ready(), "backfilling counts as ready");

    // The snapshot lands and the sink records the seed.
    observer.on_index_seeded(&primary(), &users());
    let snap = status.snapshot();
    assert_eq!(snap.phase, Phase::Live);
    assert_eq!(snap.sinks["primary"].phase, SinkPhase::Live);

    // Three changes captured, two distinct documents built, one commit.
    let lane = ::stream::LaneKey::new(users(), primary());
    let key = read_and_route(&observer, &progress, std::slice::from_ref(&lane), 3);
    observer.on_batch_built(BuildStats {
        changes: 3,
        documents: 2,
        documents_by_index: vec![(users(), 2)],
        build: Duration::from_millis(1),
    });
    assert_eq!(
        status.in_flight(),
        3,
        "built but not yet committed by the sink"
    );
    observer.on_batch_committed(&primary(), commit(2));
    progress.applied(&lane, key);
    observer.on_slot_lag(4096);

    let snap = status.snapshot();
    assert_eq!(snap.indexes.get("users"), Some(&IndexState::Seeded));
    assert_eq!(snap.changes_captured, 3);
    assert_eq!(snap.changes_in_flight, 0);
    assert_eq!(snap.documents_built, 2);
    assert_eq!(snap.slot_lag_bytes, Some(4096));
    assert_eq!(snap.errors, 0);
    let sink = &snap.sinks["primary"];
    assert_eq!(sink.changes_committed, 3);
    assert_eq!(sink.envelopes_applied, 2);
    assert_eq!(sink.batches, 1);
    assert_eq!(sink.indexes.get("users"), Some(&IndexState::Seeded));

    let json = serde_json::to_value(&snap).unwrap();
    assert_eq!(json["phase"], "live");
    assert_eq!(json["indexes"]["users"], "seeded");
    assert_eq!(json["changes_in_flight"], 0);
    assert_eq!(json["slot_lag_bytes"], 4096);
    assert_eq!(json["sinks"]["primary"]["phase"], "live");
    assert_eq!(json["sinks"]["primary"]["indexes"]["users"], "seeded");
    assert_eq!(json["sinks"]["primary"]["changes_committed"], 3);
}

/// A capture holding a change it can't read back yet (issue #343).
#[derive(Debug)]
struct Holding(Option<Duration>);

#[async_trait]
impl ChangeCapture for Holding {
    async fn continuity(&self) -> source::Result<Continuity> {
        Ok(Continuity::Resumed)
    }

    async fn prepare(&self) -> source::Result<()> {
        Ok(())
    }

    async fn live(&self) -> source::Result<BoxStream<'static, source::Result<LiveChange>>> {
        Ok(Box::pin(stream::empty()))
    }

    fn confirm(&self, _: source::cdc::Landed) {}

    fn readable_wait(&self) -> Option<Duration> {
        self.0
    }
}

#[test]
fn status_reports_how_long_the_source_holds_a_change_it_cannot_read_back() {
    let status = |waiting: Option<Duration>| {
        Status::new([users()], [primary()], Instant::now())
            .with_source(Arc::new(Holding(waiting)))
            .snapshot()
    };
    let held = status(Some(Duration::from_millis(7_500)));
    assert_eq!(held.visibility_wait_seconds, Some(7.5));
    let json = serde_json::to_value(&held).unwrap();
    assert_eq!(json["visibility_wait_seconds"], 7.5);
    let json = serde_json::to_value(status(None)).unwrap();
    assert!(json["visibility_wait_seconds"].is_null());
}

#[test]
fn status_reports_the_sources_slow_query() {
    #[derive(Debug)]
    struct Querying(Option<SlowQuery>);

    #[async_trait]
    impl ChangeCapture for Querying {
        async fn continuity(&self) -> source::Result<Continuity> {
            Ok(Continuity::Resumed)
        }

        async fn prepare(&self) -> source::Result<()> {
            Ok(())
        }

        async fn live(&self) -> source::Result<BoxStream<'static, source::Result<LiveChange>>> {
            Ok(Box::pin(stream::empty()))
        }

        fn confirm(&self, _: source::cdc::Landed) {}

        fn slow_query(&self) -> Option<SlowQuery> {
            self.0.clone()
        }
    }
    let slow_query = |slow: Option<SlowQuery>| {
        let status = Status::new([users()], [primary()], Instant::now())
            .with_source(Arc::new(Querying(slow)))
            .snapshot();
        serde_json::to_value(status).unwrap()["slow_query"].clone()
    };

    let slow = slow_query(Some(SlowQuery {
        running: Duration::from_millis(42_500),
        purpose: "building documents of index `users`".to_owned(),
    }));

    assert_eq!(
        slow,
        serde_json::json!({
            "seconds": 42.5,
            "purpose": "building documents of index `users`",
        })
    );
    assert!(slow_query(None).is_null());
}

#[test]
fn status_reports_each_source_pools_statement_counts() {
    #[derive(Debug)]
    struct Preparing(Vec<PoolStatements>);

    #[async_trait]
    impl ChangeCapture for Preparing {
        async fn continuity(&self) -> source::Result<Continuity> {
            Ok(Continuity::Resumed)
        }

        async fn prepare(&self) -> source::Result<()> {
            Ok(())
        }

        async fn live(&self) -> source::Result<BoxStream<'static, source::Result<LiveChange>>> {
            Ok(Box::pin(stream::empty()))
        }

        fn confirm(&self, _: source::cdc::Landed) {}

        fn statements(&self) -> Vec<PoolStatements> {
            self.0.clone()
        }
    }
    let statements = |pools: Vec<PoolStatements>| {
        let status = Status::new([users()], [primary()], Instant::now())
            .with_source(Arc::new(Preparing(pools)))
            .snapshot();
        serde_json::to_value(status)
            .unwrap()
            .get("statements")
            .cloned()
    };

    let reported = statements(vec![PoolStatements {
        pool: "builder".to_owned(),
        counts: StatementCounts {
            hits: 40,
            prepares: 6,
            evictions: 2,
            stale_missing: 1,
            stale_result_type: 0,
        },
    }]);

    assert_eq!(
        reported,
        Some(serde_json::json!({
            "builder": {
                "hits": 40,
                "prepares": 6,
                "evictions": 2,
                "stale_missing": 1,
                "stale_result_type": 0,
            },
        }))
    );
    assert_eq!(statements(Vec::new()), None);
}

/// A parked, blocked or restaging lane shows on `/status` under its sink's
/// lane, with when, the next probe and why; open again, the fields go.
#[tokio::test(start_paused = true)]
async fn status_reports_each_lanes_health() {
    let lane = ::stream::LaneKey::new(users(), primary());
    let progress = Arc::new(Progress::of([users()], [primary()]));
    let fence = Fence::new(Arc::new(Holding(None)), progress, [lane.clone()]);
    let status = Arc::new(Status::new([users()], [primary()], Instant::now()).with_fence(fence));
    let observer = StatusObserver::new(Arc::clone(&status));
    let health = |status: &Status| {
        serde_json::to_value(status.snapshot()).unwrap()["sinks"]["primary"]["lanes"]["users"]
            .clone()
    };
    assert_eq!(health(&status)["health"], "open");
    assert_eq!(health(&status)["seed_blocked"], false);
    assert!(health(&status)["parked_since"].is_null());

    let since = tokio::time::Instant::now();
    observer.on_lane_health(
        &lane,
        &engine::LaneHealth::Parked {
            reason: engine::ParkReason::Blocked {
                reason: "index [users] blocked by: [FORBIDDEN/8/index write (api)]".to_owned(),
            },
            since,
            next_probe: since + Duration::from_secs(4),
        },
    );
    let lane_json = health(&status);
    assert_eq!(lane_json["health"], "blocked");
    assert_eq!(
        lane_json["seed_blocked"], false,
        "a write block is not a seed's"
    );
    assert!(
        lane_json["reason"]
            .as_str()
            .unwrap()
            .contains("FORBIDDEN/8")
    );
    let parked =
        chrono::DateTime::parse_from_rfc3339(lane_json["parked_since"].as_str().unwrap()).unwrap();
    let probe =
        chrono::DateTime::parse_from_rfc3339(lane_json["next_probe"].as_str().unwrap()).unwrap();
    assert_eq!((probe - parked).num_seconds(), 4);
    assert_eq!(status.unhealthy_lanes().len(), 1);
    assert_eq!(status.unhealthy_lanes()[0].1.why(), "blocked");

    observer.on_lane_health(
        &lane,
        &engine::LaneHealth::Parked {
            reason: engine::ParkReason::Refused {
                ids: vec!["42".to_owned()],
                reason: "mapper_parsing_exception".to_owned(),
            },
            since,
            next_probe: since + Duration::from_secs(1),
        },
    );
    let lane_json = health(&status);
    assert_eq!(
        lane_json["health"], "refused",
        "/status names a refusal as the metric's `why` does"
    );
    assert!(lane_json["reason"].as_str().unwrap().contains("id 42"));
    assert_eq!(status.unhealthy_lanes()[0].1.why(), "refused");

    observer.on_lane_health(&lane, &engine::LaneHealth::Open);
    let lane_json = health(&status);
    assert_eq!(lane_json["health"], "open");
    assert_eq!(lane_json["seed_blocked"], false);
    assert!(lane_json["reason"].is_null() && lane_json["next_probe"].is_null());
    assert!(status.unhealthy_lanes().is_empty());
}

/// A script failure the `skip` policy left out shows on `/status` under its
/// index, with a count and the last failure; an index without one is absent.
#[test]
fn status_reports_script_failures_per_index() {
    let status = Arc::new(Status::new([users()], [primary()], Instant::now()));
    let observer = StatusObserver::new(Arc::clone(&status));
    assert!(
        serde_json::to_value(status.snapshot()).unwrap()["script_failures"].is_null(),
        "absent until a script fails"
    );

    let failure = source::document::BuildFailure {
        field: "label".to_owned(),
        message: "boom".to_owned(),
        position: None,
    };
    observer.on_document_failed(&users(), "7", &failure, engine::FailurePolicy::Skip);
    observer.on_document_failed(&users(), "9", &failure, engine::FailurePolicy::Stop);

    let json = serde_json::to_value(status.snapshot()).unwrap();
    let users = &json["script_failures"]["users"];
    assert_eq!(users["count"], 2);
    assert_eq!(users["last"]["id"], "9");
    assert_eq!(users["last"]["field"], "label");
    assert_eq!(users["last"]["message"], "boom");
}

/// With two sinks, the deployment is `backfilling` while either sink still
/// seeds, in-flight is measured against the slowest sink, and a failing sink
/// is visible on its own without stopping the deployment.
#[test]
fn status_tracks_each_sink_separately() {
    let audit = SinkName::try_new("audit").unwrap();
    let (status, progress) = status_over(&[primary(), audit.clone()]);
    let observer = StatusObserver::new(Arc::clone(&status));

    // `audit` never backfills (`backfill = false`); `primary` seeds.
    observer.on_sink_started(&audit, &found(IndexStaging::LiveOnly));
    observer.on_backfill_requested(&primary(), &[users()]);
    observer.on_sink_started(&primary(), &found(IndexStaging::Backfilling));
    observer.on_live_started();
    let snap = status.snapshot();
    assert_eq!(snap.phase, Phase::Backfilling);
    assert_eq!(snap.sinks["audit"].phase, SinkPhase::Live);
    assert_eq!(
        snap.sinks["audit"].indexes.get("users"),
        Some(&IndexState::LiveOnly)
    );
    assert_eq!(snap.indexes.get("users"), Some(&IndexState::Backfilling));

    observer.on_index_seeded(&primary(), &users());
    assert_eq!(status.snapshot().phase, Phase::Live);

    let on_audit = ::stream::LaneKey::new(users(), audit.clone());
    let lanes = [::stream::LaneKey::new(users(), primary()), on_audit.clone()];
    let key = read_and_route(&observer, &progress, &lanes, 2);
    observer.on_batch_committed(&audit, commit(2));
    progress.applied(&on_audit, key);
    assert_eq!(
        status.in_flight(),
        2,
        "the slowest sink has committed nothing"
    );
    assert_eq!(status.in_flight_for(&audit), 0);
    assert_eq!(status.in_flight_for(&primary()), 2);

    observer.on_engine_error(&EngineId::Sink(primary()), "flush failed");
    let snap = status.snapshot();
    assert_eq!(snap.sinks["primary"].phase, SinkPhase::Failed);
    assert_eq!(snap.phase, Phase::Live, "the deployment keeps running");
    assert_eq!(snap.errors, 1);
    assert_eq!(snap.last_error.as_deref(), Some("flush failed"));
    assert!(!status.is_ready(), "a failed sink engine is not ready");

    observer.on_engine_error(&EngineId::Ingest, "source gone");
    let snap = status.snapshot();
    assert_eq!(
        snap.phase,
        Phase::Starting,
        "the daemon is restarting the ingest engine"
    );
    assert_eq!(snap.errors, 2);
    assert!(!status.is_ready());

    observer.on_live_started();
    assert_eq!(
        status.snapshot().phase,
        Phase::Live,
        "recovered; not stuck on the error"
    );
    assert!(
        !status.is_ready(),
        "the failed sink still holds readiness back"
    );
    observer.on_sink_started(&primary(), &found(IndexStaging::NotStaged));
    assert!(status.is_ready());

    observer.on_engine_stopped(&EngineId::Ingest);
    assert_eq!(
        status.snapshot().phase,
        Phase::Stopped,
        "a clean end is final"
    );
    observer.on_live_started();
    assert_eq!(status.snapshot().phase, Phase::Stopped);
}

/// A source that reports a fixed lag and an empty live stream.
#[derive(Debug)]
struct LaggySource(Option<u64>);

#[async_trait]
impl ChangeCapture for LaggySource {
    async fn continuity(&self) -> source::Result<Continuity> {
        Ok(Continuity::Resumed)
    }

    async fn prepare(&self) -> source::Result<()> {
        Ok(())
    }

    async fn live(&self) -> source::Result<BoxStream<'static, source::Result<LiveChange>>> {
        Ok(Box::pin(stream::empty()))
    }

    fn confirm(&self, _: source::cdc::Landed) {}

    async fn lag(&self) -> source::Result<Option<u64>> {
        Ok(self.0)
    }
}

/// Records the slot lag it's told and signals each report, so the poller
/// test can await a real report instead of sleeping a fixed duration.
#[derive(Debug, Default)]
struct LagObserver {
    last: Mutex<Option<u64>>,
    reported: Notify,
}

impl Observer for LagObserver {
    fn on_slot_lag(&self, bytes: u64) {
        *self.last.lock().unwrap() = Some(bytes);
        self.reported.notify_one();
    }
}

/// The lag poller samples the source and reports each known value to the
/// observer. Deterministic: it awaits an actual report (the poller's first
/// interval tick fires immediately), with a generous timeout as a backstop.
#[tokio::test]
async fn lag_poller_reports_each_sampled_value() {
    let observer = Arc::new(LagObserver::default());
    let source: Arc<dyn ChangeCapture> = Arc::new(LaggySource(Some(8192)));

    let handle = tokio::spawn(lag::poll(
        source,
        Arc::clone(&observer) as Arc<dyn Observer>,
        Duration::from_millis(5),
    ));
    tokio::time::timeout(Duration::from_secs(5), observer.reported.notified())
        .await
        .expect("the poller should report a lag sample");
    handle.abort();

    assert_eq!(*observer.last.lock().unwrap(), Some(8192));
}

// --- The daemon driven end-to-end over injected backends -----------------
//
// These exercise `Daemon::start`/`run` with no Postgres/OpenSearch by
// supplying a `Backends` that hands back test doubles — the seam the daemon
// exists to keep adapter-free.

/// A `Backends` that returns pre-built test doubles, ignoring the `Config`.
/// Counts how often each edge was asked for, to prove the daemon builds its
/// adapters *through* the seam rather than naming any concrete one.
#[derive(Debug)]
struct MockBackends {
    capture: Arc<dyn ChangeCapture>,
    documents: Arc<dyn DocumentBuilder>,
    sinks: Vec<(SinkName, Arc<dyn Sink>, SinkOptions)>,
    built: Arc<Mutex<Vec<&'static str>>>,
}

#[async_trait]
impl Backends for MockBackends {
    fn validate(&self, _config: &Config) -> anyhow::Result<()> {
        self.built.lock().unwrap().push("validate");
        Ok(())
    }

    async fn source(
        &self,
        _config: Arc<Config>,
        _options: &DaemonOptions,
    ) -> anyhow::Result<SourceParts> {
        self.built.lock().unwrap().push("source");
        Ok(SourceParts {
            capture: Arc::clone(&self.capture),
            documents: Arc::clone(&self.documents),
            resolver: None,
        })
    }

    fn stream(
        &self,
        _config: &Config,
        lanes: &[::stream::LaneKey],
    ) -> anyhow::Result<Arc<dyn Stream>> {
        self.built.lock().unwrap().push("stream");
        Ok(Arc::new(ChannelStream::new(64, lanes.iter().cloned())))
    }

    async fn sinks(&self, _config: &Config) -> anyhow::Result<Vec<SinkParts>> {
        self.built.lock().unwrap().push("sinks");
        Ok(self
            .sinks
            .iter()
            .map(|(name, sink, options)| SinkParts {
                name: name.clone(),
                sink: Arc::clone(sink),
                options: *options,
            })
            .collect())
    }
}

/// Replays a fixed list of changes on the live stream (positions `0..n`),
/// then either ends (so the run completes on its own) or stays open until
/// `end` fires. Records what was confirmed.
#[derive(Debug)]
struct ScriptedSource {
    changes: Mutex<Option<Vec<ChangeEvent>>>,
    end: Mutex<Option<oneshot::Receiver<()>>>,
    continuity: Continuity,
    /// Shared with the sinks in a test, so the order of `prepare`/`snapshot`
    /// against the sinks' staging can be asserted.
    events: Arc<Mutex<Vec<String>>>,
    confirmed: Arc<Mutex<Vec<Position>>>,
}

impl ScriptedSource {
    fn new(changes: Vec<ChangeEvent>) -> Self {
        Self {
            changes: Mutex::new(Some(changes)),
            end: Mutex::new(None),
            continuity: Continuity::Resumed,
            events: Arc::new(Mutex::new(Vec::new())),
            confirmed: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Keep the live stream open after the scripted changes until the returned
    /// sender fires (or is dropped).
    fn held_open(mut self) -> (Self, oneshot::Sender<()>) {
        let (tx, rx) = oneshot::channel();
        self.end = Mutex::new(Some(rx));
        (self, tx)
    }

    fn with_continuity(mut self, continuity: Continuity) -> Self {
        self.continuity = continuity;
        self
    }
}

#[async_trait]
impl ChangeCapture for ScriptedSource {
    async fn continuity(&self) -> source::Result<Continuity> {
        Ok(self.continuity)
    }

    async fn prepare(&self) -> source::Result<()> {
        self.events.lock().unwrap().push("prepare".to_owned());
        Ok(())
    }

    async fn live(&self) -> source::Result<BoxStream<'static, source::Result<LiveChange>>> {
        let changes = self.changes.lock().unwrap().take().unwrap_or_default();
        let scripted = stream::iter(
            changes
                .into_iter()
                .enumerate()
                .map(|(i, event)| Ok((Position::new(i as u64), event))),
        );
        let end = self.end.lock().unwrap().take();
        let tail = stream::unfold(end, |end| async move {
            if let Some(rx) = end {
                let _ = rx.await;
            }
            None
        });
        Ok(Box::pin(scripted.chain(tail)))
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

/// A source whose first live stream yields one change and then fails. The
/// reopened stream behaves as the Postgres adapter does: the unconfirmed change
/// is redelivered under a *new* position (numbering continues across streams),
/// then the next change follows and the stream ends. Records what was confirmed.
#[derive(Debug)]
struct FlakySource {
    opened: AtomicU64,
    confirmed: Arc<Mutex<Vec<source::cdc::Landed>>>,
}

#[async_trait]
impl ChangeCapture for FlakySource {
    async fn continuity(&self) -> source::Result<Continuity> {
        Ok(Continuity::Resumed)
    }

    async fn prepare(&self) -> source::Result<()> {
        Ok(())
    }

    async fn live(&self) -> source::Result<BoxStream<'static, source::Result<LiveChange>>> {
        let opened = self.opened.fetch_add(1, Ordering::SeqCst);
        Ok(if opened == 0 {
            Box::pin(stream::iter([
                Ok((Position::new(0), row_event(false, 1))),
                Err(source::SourceError::Connection("simulated drop".to_owned())),
            ]))
        } else {
            Box::pin(stream::iter([
                Ok((Position::new(1), row_event(false, 1))),
                Ok((Position::new(2), row_event(false, 3))),
            ]))
        })
    }

    fn confirm(&self, landed: source::cdc::Landed) {
        self.confirmed.lock().unwrap().push(landed);
    }
}

/// Resolves each change to one `users` document; key value `2` is a delete.
/// A backfill reads rows 10 and 11, recording `keys users` into `events`.
#[derive(Debug, Default)]
struct ScriptedDocuments {
    events: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl DocumentBuilder for ScriptedDocuments {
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
        let deleted = matches!(id.key.0.first(), Some((_, GenericValue::BigInt(2))));
        Ok(if deleted {
            Document::Delete { id: id.clone() }
        } else {
            Document::Upsert {
                id: id.clone(),
                body: GenericValue::Map(Default::default()),
            }
        })
    }

    fn backfill_indexes(&self) -> Vec<IndexName> {
        vec![users()]
    }

    async fn last_key(&self, _: &IndexName) -> source::Result<Option<RowKey>> {
        Ok(Some(row_event(false, 11).key().clone()))
    }

    async fn keys(
        &self,
        _: &IndexName,
        after: Option<&RowKey>,
        _: &RowKey,
        limit: usize,
        _scope: source::document::KeyScope,
    ) -> source::Result<source::document::KeyPage> {
        let keys: source::Result<Vec<RowKey>> = async {
            if after.is_some() {
                return Ok(Vec::new());
            }
            self.events.lock().unwrap().push("keys users".to_owned());
            Ok([10, 11]
                .map(|id| row_event(false, id).key().clone())
                .to_vec())
        }
        .await;
        Ok(source::document::KeyPage::of(keys?, limit))
    }

    async fn index_mappings(&self) -> source::Result<Vec<IndexMapping>> {
        Ok(vec![IndexMapping {
            index: users(),
            hash: kernel::ContentHash::new(1),
            fields: Vec::new(),
        }])
    }
}

/// Records the envelopes it receives as `"<op> <index> <id>"`, the seed hooks,
/// and fails the first `failing_flushes` flushes with a flush-wide error.
#[derive(Debug, Default)]
struct RecordingSink {
    ops: Arc<Mutex<Vec<String>>>,
    seeded: AtomicBool,
    marked: Arc<Mutex<Vec<String>>>,
    reindexed: Arc<Mutex<Vec<String>>>,
    events: Arc<Mutex<Vec<String>>>,
    failing_flushes: AtomicU64,
    /// How often an index was ensured: a staging ran.
    ensured: Arc<AtomicU64>,
}

impl RecordingSink {
    fn seeded() -> Self {
        let sink = Self::default();
        sink.seeded.store(true, Ordering::SeqCst);
        sink
    }

    fn with_events(mut self, events: &Arc<Mutex<Vec<String>>>) -> Self {
        self.events = Arc::clone(events);
        self
    }
}

#[async_trait]
impl Sink for RecordingSink {
    async fn ensure_index(&self, _mapping: &IndexMapping) -> sink::Result<sink::Ensured> {
        self.ensured.fetch_add(1, Ordering::SeqCst);
        Ok(sink::Ensured::default())
    }

    async fn write(&self, envelopes: &[Envelope], _caught_up: bool) -> sink::Result<WriteReport> {
        for envelope in envelopes {
            self.ops.lock().unwrap().push(format!(
                "{} {} {}",
                envelope.op,
                envelope.index.as_ref(),
                envelope.id
            ));
        }
        let remaining = self.failing_flushes.load(Ordering::SeqCst);
        if remaining > 0 {
            self.failing_flushes.store(remaining - 1, Ordering::SeqCst);
            return Err(SinkError::Write("simulated outage".to_owned()));
        }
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

    async fn reindex(&self, mapping: &IndexMapping) -> sink::Result<()> {
        let index = mapping.index.as_ref().to_owned();
        self.events.lock().unwrap().push(format!("reindex {index}"));
        self.reindexed.lock().unwrap().push(index);
        self.seeded.store(false, Ordering::SeqCst);
        Ok(())
    }
}

fn row_event(delete: bool, id: i64) -> ChangeEvent {
    let table = TableName::try_new("users").unwrap();
    let key = RowKey(vec![(
        ColumnName::try_new("id").unwrap(),
        GenericValue::BigInt(id),
    )]);
    if delete {
        ChangeEvent::Delete {
            table,
            key,
            before: None,
        }
    } else {
        ChangeEvent::Upsert {
            table,
            key,
            before: None,
            after: None,
        }
    }
}

/// A config the `MockBackends` ignores — the daemon reads only `indexes` (for
/// the status surface) and the entries' kinds (for its startup log).
fn backendless_config() -> Config {
    let schema = kernel::IndexSchema {
        version: 1,
        table: TableName::try_new("users").unwrap(),
        db_schema: DatabaseSchema::try_new("public").unwrap(),
        primary_key: Some(ColumnName::try_new("id").unwrap()),
        doc_id: None,
        soft_delete: None,
        filters: None,
        fields: Vec::new(),
    };
    Config {
        source: PortEntry::new("mock"),
        stream: PortEntry::new(config::DEFAULT_STREAM_KIND),
        sinks: BTreeMap::new(),
        indexes: BTreeMap::from([(
            users(),
            config::Index {
                enabled: true,
                schema,
                on_error: None,
                sinks: BTreeMap::new(),
            },
        )]),
        on_error: Default::default(),
        batch: Default::default(),
        concurrency: Default::default(),
        backoff: Default::default(),
        server: Default::default(),
        prefix: String::new(),
    }
}

fn backends(
    source: ScriptedSource,
    sinks: Vec<(SinkName, Arc<dyn Sink>, SinkOptions)>,
) -> Arc<MockBackends> {
    let documents = Arc::new(ScriptedDocuments {
        events: Arc::clone(&source.events),
    });
    Arc::new(MockBackends {
        capture: Arc::new(source),
        documents,
        sinks,
        built: Arc::new(Mutex::new(Vec::new())),
    })
}

/// A config whose restarts wait 10 ms each.
fn fast_restarts() -> config::Config {
    restarting_every(10)
}

/// `ms`, as if `flusso.toml`'s `[backoff]` set it.
fn in_file(ms: u64) -> Option<config::BackoffValue> {
    std::num::NonZeroU64::new(ms).map(config::BackoffValue::from_file)
}

fn restarting_every(ms: u64) -> config::Config {
    let mut config = backendless_config();
    config.backoff.initial_ms = in_file(ms);
    config.backoff.max_ms = in_file(ms);
    config
}

async fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// `Daemon::start` builds every edge **through** the injected `Backends`, in
/// order (validate, source, sinks, stream), never naming a concrete adapter;
/// a run over an empty live stream returns cleanly with the status `Stopped`.
#[tokio::test]
async fn start_builds_backends_through_the_seam() {
    let sink = Arc::new(RecordingSink::seeded());
    let backends = backends(
        ScriptedSource::new(Vec::new()),
        vec![(primary(), sink, SinkOptions::default())],
    );
    let built = Arc::clone(&backends.built);

    let running = Daemon::new(backendless_config(), backends)
        .start()
        .await
        .unwrap();
    let status = running.status();
    assert_eq!(
        *built.lock().unwrap(),
        vec!["validate", "source", "sinks", "stream"]
    );
    assert_eq!(status.sinks().collect::<Vec<_>>(), vec![&primary()]);
    assert_eq!(
        running.control().sinks().collect::<Vec<_>>(),
        vec![&primary()]
    );

    running.run(std::future::pending::<()>()).await.unwrap();

    let snap = status.snapshot();
    assert_eq!(snap.phase, Phase::Stopped);
    assert_eq!(snap.changes_captured, 0);
}

/// A run over a non-empty live stream drives changes through the injected
/// builder to **every** sink — capture, build once, publish, apply, flush, ack
/// — confirms what landed to the source, and the status reflects it.
#[tokio::test]
async fn drives_changes_through_injected_backends() {
    let primary_sink = Arc::new(RecordingSink::seeded());
    let audit_sink = Arc::new(RecordingSink::default());
    let audit = SinkName::try_new("audit").unwrap();
    let source = ScriptedSource::new(vec![row_event(false, 1), row_event(true, 2)]);
    let confirmed = Arc::clone(&source.confirmed);
    let backends = backends(
        source,
        vec![
            (
                primary(),
                Arc::clone(&primary_sink) as Arc<dyn Sink>,
                SinkOptions::default(),
            ),
            (
                audit.clone(),
                Arc::clone(&audit_sink) as Arc<dyn Sink>,
                SinkOptions { backfill: false },
            ),
        ],
    );

    let running = Daemon::new(backendless_config(), backends)
        .start()
        .await
        .unwrap();
    let status = running.status();
    running.run(std::future::pending::<()>()).await.unwrap();

    let expected = vec!["upsert users 1".to_owned(), "delete users 2".to_owned()];
    assert_eq!(*primary_sink.ops.lock().unwrap(), expected);
    assert_eq!(*audit_sink.ops.lock().unwrap(), expected);
    assert!(
        audit_sink.marked.lock().unwrap().is_empty(),
        "backfill = false: the sink is never seeded"
    );
    assert_eq!(
        confirmed.lock().unwrap().last(),
        Some(&Position::new(1)),
        "the last position reaches the source once every lane acked it"
    );

    let snap = status.snapshot();
    assert_eq!(snap.phase, Phase::Stopped);
    assert_eq!(snap.changes_captured, 2);
    assert_eq!(snap.changes_in_flight, 0);
    for name in ["primary", "audit"] {
        assert_eq!(snap.sinks[name].changes_committed, 2, "{name}");
        assert_eq!(snap.sinks[name].envelopes_applied, 2, "{name}");
    }
    assert!(snap.sinks["primary"].backfill);
    assert!(
        !snap.sinks["audit"].backfill,
        "/status says which sink is never backfilled"
    );
}

/// An unseeded sink gets its backfill served: the sink engine requests it
/// before the ingest engine prepares the source, the snapshot rows land only on
/// that sink, and the seed is recorded — while a seeded sibling sees nothing.
#[tokio::test]
async fn unseeded_sink_is_backfilled_without_touching_its_sibling() {
    let fresh = Arc::new(RecordingSink::default());
    let seeded = Arc::new(RecordingSink::seeded());
    let audit = SinkName::try_new("audit").unwrap();
    let backends = backends(
        ScriptedSource::new(Vec::new()),
        vec![
            (
                primary(),
                Arc::clone(&fresh) as Arc<dyn Sink>,
                SinkOptions::default(),
            ),
            (
                audit,
                Arc::clone(&seeded) as Arc<dyn Sink>,
                SinkOptions::default(),
            ),
        ],
    );

    let running = Daemon::new(backendless_config(), backends)
        .start()
        .await
        .unwrap();
    let status = running.status();
    running.run(std::future::pending::<()>()).await.unwrap();

    assert_eq!(
        *fresh.ops.lock().unwrap(),
        vec!["upsert users 10".to_owned(), "upsert users 11".to_owned()]
    );
    assert_eq!(*fresh.marked.lock().unwrap(), vec!["users".to_owned()]);
    assert!(seeded.ops.lock().unwrap().is_empty());
    assert!(seeded.marked.lock().unwrap().is_empty());
    assert_eq!(
        status.snapshot().sinks["primary"].indexes.get("users"),
        Some(&IndexState::Seeded)
    );
}

/// A `Fresh` source retires every seed: the seeded sink is rebuilt — its
/// `reindex` staged **before** the source is prepared, and the snapshot taken
/// **after** — then refilled and re-recorded as seeded (the #120 ordering).
#[tokio::test]
async fn fresh_source_rebuilds_seeded_sinks_before_preparing() {
    let source = ScriptedSource::new(Vec::new()).with_continuity(Continuity::Fresh);
    let events = Arc::clone(&source.events);
    let sink = Arc::new(RecordingSink::seeded().with_events(&events));
    let backends = backends(
        source,
        vec![(
            primary(),
            Arc::clone(&sink) as Arc<dyn Sink>,
            SinkOptions::default(),
        )],
    );

    let running = Daemon::new(backendless_config(), backends)
        .start()
        .await
        .unwrap();
    running.run(std::future::pending::<()>()).await.unwrap();

    assert_eq!(
        *events.lock().unwrap(),
        vec![
            "reindex users".to_owned(),
            "prepare".to_owned(),
            "keys users".to_owned()
        ]
    );
    assert_eq!(
        *sink.ops.lock().unwrap(),
        vec!["upsert users 10".to_owned(), "upsert users 11".to_owned()]
    );
    assert_eq!(*sink.marked.lock().unwrap(), vec!["users".to_owned()]);
}

/// A reindex operation reaches the targeted sink engine while it runs: the sink
/// stages a fresh generation, requests its snapshot, and re-records the seed.
/// The sibling sink is untouched.
#[tokio::test]
async fn reindex_operation_targets_one_sink() {
    let primary_sink = Arc::new(RecordingSink::seeded());
    let audit_sink = Arc::new(RecordingSink::seeded());
    let audit = SinkName::try_new("audit").unwrap();
    let (source, end) = ScriptedSource::new(Vec::new()).held_open();
    let backends = backends(
        source,
        vec![
            (
                primary(),
                Arc::clone(&primary_sink) as Arc<dyn Sink>,
                SinkOptions::default(),
            ),
            (
                audit.clone(),
                Arc::clone(&audit_sink) as Arc<dyn Sink>,
                SinkOptions::default(),
            ),
        ],
    );

    let running = Daemon::new(backendless_config(), backends)
        .start()
        .await
        .unwrap();
    let status = running.status();
    let control = running.control();
    let run = tokio::spawn(running.run(std::future::pending::<()>()));

    wait_until("the deployment to be live", || status.is_ready()).await;
    assert!(matches!(
        control.reindex(users(), Some(&SinkName::try_new("nope").unwrap())),
        Err(ControlError::UnknownSink(_))
    ));
    control.reindex(users(), Some(&primary())).unwrap();

    wait_until("the reindex to complete", || {
        primary_sink.marked.lock().unwrap().len() == 1
    })
    .await;
    assert_eq!(
        *primary_sink.reindexed.lock().unwrap(),
        vec!["users".to_owned()]
    );
    assert_eq!(
        *primary_sink.ops.lock().unwrap(),
        vec!["upsert users 10".to_owned(), "upsert users 11".to_owned()]
    );
    assert!(audit_sink.reindexed.lock().unwrap().is_empty());
    assert!(audit_sink.ops.lock().unwrap().is_empty());
    assert_eq!(
        status.snapshot().sinks["primary"].indexes.get("users"),
        Some(&IndexState::Seeded)
    );

    let _ = end.send(());
    run.await.unwrap().unwrap();
}

/// A sink engine that stops on a flush-wide error is restarted with backoff and
/// redelivered the batch it left unacknowledged, while the deployment keeps
/// running; the error is counted and the sink recovers to `Live`.
#[tokio::test]
async fn failed_sink_engine_restarts_and_redelivers() {
    let sink = Arc::new(RecordingSink::seeded());
    sink.failing_flushes.store(1, Ordering::SeqCst);
    let source = ScriptedSource::new(vec![row_event(false, 1)]);
    let confirmed = Arc::clone(&source.confirmed);
    let backends = backends(
        source,
        vec![(
            primary(),
            Arc::clone(&sink) as Arc<dyn Sink>,
            SinkOptions::default(),
        )],
    );

    let running = Daemon::new(fast_restarts(), backends)
        .start()
        .await
        .unwrap();
    let status = running.status();
    running.run(std::future::pending::<()>()).await.unwrap();

    assert_eq!(
        *sink.ops.lock().unwrap(),
        vec!["upsert users 1".to_owned(), "upsert users 1".to_owned()],
        "the batch is applied again after the restart"
    );
    assert_eq!(confirmed.lock().unwrap().last(), Some(&Position::new(0)));
    let snap = status.snapshot();
    assert_eq!(snap.errors, 1);
    assert_eq!(snap.sinks["primary"].changes_committed, 1);
    assert_eq!(snap.sinks["primary"].batches, 1);
}

/// A sink engine failing and restarting with backoff over
/// the item it never lands keeps the lane's stall age: the age is the
/// lane's, read off the deployment's `Progress`, not the engine run's. Once
/// the sink writes again the lane lands and the age clears.
#[tokio::test(start_paused = true)]
async fn a_restarting_sink_engine_keeps_its_lanes_stall_age() {
    let sink = Arc::new(RecordingSink::seeded());
    sink.failing_flushes.store(u64::MAX, Ordering::SeqCst);
    let (source, _end) = ScriptedSource::new(vec![row_event(false, 1)]).held_open();
    let backends = backends(
        source,
        vec![(
            primary(),
            Arc::clone(&sink) as Arc<dyn Sink>,
            SinkOptions::default(),
        )],
    );
    let running = Daemon::new(restarting_every(500), backends)
        .start()
        .await
        .unwrap();
    let status = running.status();
    let run = tokio::spawn(running.run(std::future::pending::<()>()));
    let lane = |status: &Status| {
        let snapshot = serde_json::to_value(status.snapshot()).unwrap();
        (
            snapshot["sinks"]["primary"]["lanes"]["users"]["stall_seconds"].as_f64(),
            snapshot["errors"].as_u64().unwrap_or(0),
        )
    };

    tokio::time::sleep(Duration::from_secs(10)).await;
    let (early, errors_early) = lane(&status);
    tokio::time::sleep(Duration::from_secs(20)).await;
    let (late, errors_late) = lane(&status);
    let (early, late) = (early.unwrap(), late.unwrap());
    assert!(
        errors_late > errors_early && errors_early >= 2,
        "the sink engine kept failing and restarting: {errors_early} then {errors_late}"
    );
    assert!(early >= 8.0, "the lane aged across restarts: {early}");
    assert!(
        late >= early + 19.0,
        "and kept aging through every restart: {early} then {late}"
    );

    sink.failing_flushes.store(0, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(lane(&status).0, Some(0.0), "the item landed: no age");
    run.abort();
}

/// The caller's shutdown future stops the run even while the source stream is
/// open.
#[tokio::test]
async fn shutdown_future_stops_an_open_run() {
    let sink = Arc::new(RecordingSink::seeded());
    let (source, _end) = ScriptedSource::new(Vec::new()).held_open();
    let backends = backends(source, vec![(primary(), sink, SinkOptions::default())]);

    let running = Daemon::new(backendless_config(), backends)
        .start()
        .await
        .unwrap();
    let status = running.status();
    let (shutdown, shutdown_rx) = oneshot::channel::<()>();
    let run = tokio::spawn(running.run(async move {
        let _ = shutdown_rx.await;
    }));

    wait_until("the deployment to be live", || status.is_ready()).await;
    shutdown.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .expect("the run stops on shutdown")
        .unwrap()
        .unwrap();
    assert_eq!(status.snapshot().phase, Phase::Stopped);
}

/// The ingest engine is restarted with backoff when its live stream fails: the
/// change the failed stream never committed is redelivered and reaches the sink
/// with the change after it, the error is counted, and the source is confirmed
/// only positions the sink acked.
#[tokio::test]
async fn failed_ingest_engine_restarts_and_resumes_the_stream() {
    let sink = Arc::new(RecordingSink::seeded());
    let confirmed = Arc::new(Mutex::new(Vec::new()));
    let backends = Arc::new(MockBackends {
        capture: Arc::new(FlakySource {
            opened: AtomicU64::new(0),
            confirmed: Arc::clone(&confirmed),
        }),
        documents: Arc::new(ScriptedDocuments::default()),
        sinks: vec![(
            primary(),
            Arc::clone(&sink) as Arc<dyn Sink>,
            SinkOptions::default(),
        )],
        built: Arc::new(Mutex::new(Vec::new())),
    });

    let running = Daemon::new(fast_restarts(), backends)
        .start()
        .await
        .unwrap();
    let status = running.status();
    running.run(std::future::pending::<()>()).await.unwrap();

    assert_eq!(
        *sink.ops.lock().unwrap(),
        vec!["upsert users 1".to_owned(), "upsert users 3".to_owned()]
    );
    let confirmed = confirmed.lock().unwrap();
    assert_eq!(
        confirmed.last(),
        Some(&source::cdc::Landed::Through(Position::new(2)))
    );
    assert!(
        !confirmed.iter().any(|landed| matches!(
            landed,
            source::cdc::Landed::Through(p) if p.seq == 0
        )),
        "the change the failed stream never committed is not confirmed: it was never routed"
    );
    let snap = status.snapshot();
    assert_eq!(snap.errors, 1);
    // The failed run's read and its replay are two reads: both count once
    // the replay landed, so nothing is left in flight.
    assert_eq!(snap.changes_captured, 3);
    assert_eq!(snap.sinks["primary"].changes_committed, 3);
    assert_eq!(snap.changes_in_flight, 0);
    assert_eq!(snap.phase, Phase::Stopped);
}

#[test]
fn writes_default_to_four_unless_the_config_sets_them() {
    let mut config = backendless_config();
    assert_eq!(writes(&config), DEFAULT_WRITES);
    assert_eq!(DEFAULT_WRITES, 4);
    config.concurrency.writes = std::num::NonZeroUsize::new(1);
    assert_eq!(writes(&config), 1);
}

#[test]
fn the_budget_defaults_to_512_mib_unless_the_config_sets_it() {
    let mut config = backendless_config();
    assert_eq!(max_built_bytes(&config), 512 * 1024 * 1024);
    config.concurrency.max_built_mib = std::num::NonZeroUsize::new(64);
    assert_eq!(max_built_bytes(&config), 64 * 1024 * 1024);
}

#[test]
fn builds_default_to_four_unless_the_config_sets_them() {
    let mut config = backendless_config();
    assert_eq!(builds(&config), DEFAULT_BUILDS);
    assert_eq!(DEFAULT_BUILDS, 4);
    config.concurrency.builds = std::num::NonZeroUsize::new(1);
    assert_eq!(builds(&config), 1);
}

#[test]
fn batch_policy_lays_the_config_over_the_engine_defaults() {
    let defaults = engine::BatchPolicy::default();
    let mut config = backendless_config();
    assert_eq!(batch_policy(&config).max_changes, defaults.max_changes);
    assert_eq!(batch_policy(&config).max_delay, defaults.max_delay);

    config.batch.max_changes = std::num::NonZeroUsize::new(64);
    let policy = batch_policy(&config);
    assert_eq!(policy.max_changes, 64);
    assert_eq!(
        policy.max_delay, defaults.max_delay,
        "unset keys keep the default"
    );

    config.batch.max_delay_ms = Some(10);
    assert_eq!(batch_policy(&config).max_delay, Duration::from_millis(10));
}

mod backfill_writes;
mod backoff;
mod budget;
mod committed;
mod lanes;
mod partly_seeded;
mod restaged;
mod roots;
mod seed_blocked;
mod staging;
mod stop;

/// `inner`, with a live stream that is whatever is sent on the returned
/// channel (positions from 0), open until the sender is dropped.
#[derive(Debug)]
struct FedSource<C> {
    inner: C,
    feed: Mutex<Option<tokio::sync::mpsc::Receiver<ChangeEvent>>>,
}

impl<C> FedSource<C> {
    fn new(inner: C) -> (Self, tokio::sync::mpsc::Sender<ChangeEvent>) {
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        (
            Self {
                inner,
                feed: Mutex::new(Some(rx)),
            },
            tx,
        )
    }
}

#[async_trait]
impl<C: ChangeCapture> ChangeCapture for FedSource<C> {
    async fn continuity(&self) -> source::Result<Continuity> {
        self.inner.continuity().await
    }

    async fn prepare(&self) -> source::Result<()> {
        self.inner.prepare().await
    }

    async fn live(&self) -> source::Result<BoxStream<'static, source::Result<LiveChange>>> {
        let Some(feed) = self.feed.lock().unwrap().take() else {
            return Ok(Box::pin(stream::pending()));
        };
        Ok(Box::pin(stream::unfold(
            (feed, 0u64),
            |(mut feed, next)| async move {
                let event = feed.recv().await?;
                Some((Ok((Position::new(next), event)), (feed, next + 1)))
            },
        )))
    }

    fn confirm(&self, landed: source::cdc::Landed) {
        self.inner.confirm(landed);
    }

    fn parse_position(&self, text: &str) -> source::Result<source::cdc::SourcePosition> {
        self.inner.parse_position(text)
    }

    fn reached(&self, landed: source::cdc::Landed) -> Option<source::cdc::SourcePosition> {
        self.inner.reached(landed)
    }
}

/// [`backends`] over any capture.
fn backends_for(
    capture: Arc<dyn ChangeCapture>,
    sinks: Vec<(SinkName, Arc<dyn Sink>, SinkOptions)>,
) -> Arc<MockBackends> {
    backends_with(capture, Arc::new(ScriptedDocuments::default()), sinks)
}

fn backends_with(
    capture: Arc<dyn ChangeCapture>,
    documents: Arc<dyn DocumentBuilder>,
    sinks: Vec<(SinkName, Arc<dyn Sink>, SinkOptions)>,
) -> Arc<MockBackends> {
    Arc::new(MockBackends {
        capture,
        documents,
        sinks,
        built: Arc::new(Mutex::new(Vec::new())),
    })
}

/// Builds that panic: `at_once` before anything is awaited (in the ingest
/// task's own poll), else after a yield (on the build's own task).
#[derive(Debug)]
struct PanickingDocuments {
    at_once: bool,
}

#[async_trait]
impl DocumentBuilder for PanickingDocuments {
    async fn resolve(
        &self,
        table: &TableName,
        key: &RowKey,
        before: Option<&RowImage>,
        after: Option<&RowImage>,
    ) -> source::Result<Vec<DocumentId>> {
        ScriptedDocuments::default()
            .resolve(table, key, before, after)
            .await
    }

    #[allow(clippy::panic)]
    async fn build(&self, _: &DocumentId) -> source::Result<Document> {
        if !self.at_once {
            tokio::task::yield_now().await;
        }
        panic!("a build that panics");
    }

    fn backfill_indexes(&self) -> Vec<IndexName> {
        vec![users()]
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
        ScriptedDocuments::default().index_mappings().await
    }
}

/// A build that panics never hangs the deployment. Whether it panicked on
/// its own task (it awaited first) or in the ingest task's own first poll of
/// it (it panicked before awaiting anything; caught since slice 8 of ADR
/// 0012 stage 8a), it is a failed build: with one index an engine error, so
/// the ingest engine fails and the daemon restarts it, and the deployment
/// runs on until the stop, which ends it `Ok`. Its index is never shown
/// down (slice 8-2): one index's failure is the run's.
#[tokio::test]
async fn a_panicking_build_restarts_the_ingest_engine_and_never_hangs() {
    for at_once in [false, true] {
        let sink = Arc::new(RecordingSink::seeded());
        let backends = backends_with(
            Arc::new(ScriptedSource::new(vec![row_event(false, 1)])),
            Arc::new(PanickingDocuments { at_once }),
            vec![(primary(), sink as Arc<dyn Sink>, SinkOptions::default())],
        );
        let running = Daemon::new(fast_restarts(), backends)
            .start()
            .await
            .unwrap();
        let status = running.status();
        let run = tokio::spawn(running.run(tokio::time::sleep(Duration::from_millis(500))));
        let ended = tokio::time::timeout(Duration::from_secs(20), run)
            .await
            .unwrap_or_else(|_| panic!("at_once {at_once}: the deployment hung"))
            .unwrap();
        assert!(
            ended.is_ok(),
            "at_once {at_once}: the deployment didn't end on the panic; the stop ended it \
             cleanly: {ended:?}"
        );
        assert!(
            status.snapshot().errors >= 1,
            "at_once {at_once}: the failed build is an engine error"
        );
        // Slice 8-2 (S6): one index is never down, its failure the run's.
        for (name, entry) in status.snapshot().ingest.indexes {
            assert_eq!(entry.state, crate::IngestState::Running, "{name}");
            assert_eq!(entry.restarts, crate::IndexRestarts::default(), "{name}");
            assert_eq!(entry.last_error, crate::IndexErrors::default(), "{name}");
        }
    }
}

/// Slice 8-2 (S6): with one index, a build that fails restarts the whole
/// ingest engine, never that index alone: the engine fails and is
/// restarted, and the index's entry, sampled throughout and at the end,
/// shows it running, with no restart and no error of its own (no per-index
/// event is ever reported).
#[tokio::test]
async fn one_index_is_never_down() {
    let sink = Arc::new(RecordingSink::seeded());
    let backends = backends_with(
        Arc::new(ScriptedSource::new(vec![row_event(false, 1)])),
        Arc::new(PanickingDocuments { at_once: false }),
        vec![(primary(), sink as Arc<dyn Sink>, SinkOptions::default())],
    );
    let running = Daemon::new(fast_restarts(), backends)
        .start()
        .await
        .unwrap();
    let status = running.status();
    let run = tokio::spawn(running.run(tokio::time::sleep(Duration::from_millis(800))));
    let never_down = || {
        for (name, entry) in status.snapshot().ingest.indexes {
            assert_eq!(entry.state, crate::IngestState::Running, "{name}");
            assert_eq!(entry.restarts, crate::IndexRestarts::default(), "{name}");
            assert_eq!(entry.last_error, crate::IndexErrors::default(), "{name}");
        }
    };
    while !run.is_finished() {
        never_down();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::timeout(Duration::from_secs(20), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        status.snapshot().errors >= 1,
        "the engine failed and restarted"
    );
    never_down();
}

/// `ScriptedDocuments` whose bound read waits until released: a walk that
/// stays in progress.
#[derive(Debug, Default)]
struct HeldWalk {
    inner: ScriptedDocuments,
    released: tokio::sync::Notify,
}

#[async_trait]
impl DocumentBuilder for HeldWalk {
    async fn resolve(
        &self,
        table: &TableName,
        key: &RowKey,
        before: Option<&RowImage>,
        after: Option<&RowImage>,
    ) -> source::Result<Vec<DocumentId>> {
        self.inner.resolve(table, key, before, after).await
    }

    async fn build(&self, id: &DocumentId) -> source::Result<Document> {
        self.inner.build(id).await
    }

    fn backfill_indexes(&self) -> Vec<IndexName> {
        self.inner.backfill_indexes()
    }

    async fn last_key(&self, index: &IndexName) -> source::Result<Option<RowKey>> {
        self.released.notified().await;
        self.inner.last_key(index).await
    }

    async fn keys(
        &self,
        index: &IndexName,
        after: Option<&RowKey>,
        through: &RowKey,
        limit: usize,
        scope: source::document::KeyScope,
    ) -> source::Result<source::document::KeyPage> {
        self.inner.keys(index, after, through, limit, scope).await
    }

    async fn index_mappings(&self) -> source::Result<Vec<IndexMapping>> {
        self.inner.index_mappings().await
    }
}

/// Slice 7: the daemon hands the ingest engine's per-index states to its
/// `Status`. A walk held at its bound read shows in `ingest.indexes.users`
/// with the sink it serves; released, it completes and shows no more.
#[tokio::test]
async fn the_status_reads_each_index_from_the_ingest_engine() {
    let documents = Arc::new(HeldWalk::default());
    let sink = Arc::new(RecordingSink::default());
    let backends = backends_with(
        Arc::new(ScriptedSource::new(Vec::new())),
        Arc::clone(&documents) as Arc<dyn DocumentBuilder>,
        vec![(
            primary(),
            Arc::clone(&sink) as Arc<dyn Sink>,
            SinkOptions::default(),
        )],
    );
    let running = Daemon::new(backendless_config(), backends)
        .start()
        .await
        .unwrap();
    let status = running.status();
    let run = tokio::spawn(running.run(std::future::pending::<()>()));
    let walking = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(backfill) = status
                .index_ingest(&users())
                .and_then(|entry| entry.backfill)
            {
                return backfill;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the walk shows in the status");
    assert_eq!(walking.sinks, Some(vec!["primary".to_owned()]));
    documents.released.notify_one();
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(status.index_ingest(&users()).unwrap().backfill, None);
}

/// Review round 2 of #454, item 2: a disabled index is no index of the
/// deployment's ingest: no `ingest.indexes` entry, no `GET
/// /indexes/<name>/status` (which answers 404 for what `index_ingest` returns
/// `None`), no reindex. The older `indexes.<name>` section keeps listing it,
/// as `disabled`, and no sink lists it (the review of #575, 1).
#[tokio::test]
async fn a_disabled_index_has_no_ingest_entry() {
    let sink = Arc::new(RecordingSink::seeded());
    let backends = backends(
        ScriptedSource::new(Vec::new()),
        vec![(primary(), sink, SinkOptions::default())],
    );
    let mut config = backendless_config();
    let archive = IndexName::try_new("archive").unwrap();
    let mut disabled = config.indexes.get(&users()).unwrap().clone();
    disabled.enabled = false;
    config.indexes.insert(archive.clone(), disabled);
    let running = Daemon::new(config, backends).start().await.unwrap();
    let status = running.status();
    let entries: Vec<String> = status
        .snapshot()
        .ingest
        .indexes
        .keys()
        .map(|name| name.to_string())
        .collect();
    assert!(
        status.index_ingest(&archive).is_none() && !status.tracks(&archive),
        "a disabled index is tracked: entries {entries:?}, names {:?}",
        status.index_names()
    );
    assert_eq!(entries, ["users"]);
    assert_eq!(status.index_names(), ["users"]);
    let snapshot = status.snapshot();
    assert_eq!(
        snapshot.indexes.get("archive"),
        Some(&IndexState::Disabled),
        "the older indexes.<name> section lists it, as what the config says"
    );
    assert!(
        !snapshot.sinks["primary"].indexes.contains_key("archive"),
        "no sink maintains it, so none lists it"
    );
}

/// A sink whose detach records another process changes after this one's
/// first read: from the second read on, `users` reads detached.
#[derive(Debug, Default)]
struct ChangedAfterTheFirstRead {
    reads: AtomicU64,
    ops: Mutex<Vec<String>>,
}

#[async_trait]
impl Sink for ChangedAfterTheFirstRead {
    async fn write(&self, envelopes: &[Envelope], _caught_up: bool) -> sink::Result<WriteReport> {
        for envelope in envelopes {
            self.ops.lock().unwrap().push(envelope.id.clone());
        }
        Ok(WriteReport::clean())
    }

    async fn is_seeded(&self, _: &IndexName) -> sink::Result<bool> {
        Ok(true)
    }

    fn records(&self) -> Option<&dyn sink::Records> {
        Some(self)
    }
}

#[async_trait]
impl sink::Records for ChangedAfterTheFirstRead {
    async fn ensure_index_as(
        &self,
        mapping: &IndexMapping,
        _: &sink::Stamp,
    ) -> sink::Result<sink::Ensured> {
        sink::Sink::ensure_index(self, mapping).await
    }

    async fn detachment(
        &self,
        _: &IndexMapping,
        _: &sink::Stamp,
    ) -> sink::Result<sink::Detachment> {
        if self.reads.fetch_add(1, Ordering::SeqCst) == 0 {
            return Ok(sink::Detachment::default());
        }
        Ok(sink::Detachment::recorded(
            sink::DetachRecord::Detached { live_only: false },
            Some(sink::MarkerAt::Newer { seeded: false }),
            Some(sink::RecordVersion::new("1:1")),
        ))
    }

    async fn detach(&self, _: &IndexMapping, _: &sink::Detach) -> sink::Result<sink::Recorded> {
        Ok(sink::Recorded::NotKept)
    }

    async fn forget_detachment(
        &self,
        _: &IndexMapping,
        _: &sink::RecordVersion,
        _: &sink::Stamp,
    ) -> sink::Result<()> {
        Ok(())
    }

    async fn record_gaps(
        &self,
        _: &IndexMapping,
        _: &sink::DecideGaps<'_>,
        _: &sink::Stamp,
    ) -> sink::Result<Vec<sink::Gap>> {
        Ok(Vec::new())
    }

    async fn begin_rebuild(&self, mapping: &IndexMapping, _: &sink::Stamp) -> sink::Result<u64> {
        Err(sink::SinkError::Write(format!(
            "{}: no records to rebuild from",
            mapping.index
        )))
    }

    async fn demote(&self, _: &IndexMapping, _: bool, _: &sink::Stamp) -> sink::Result<()> {
        Ok(())
    }

    async fn mark_seeded_as(&self, index: &IndexName, _: &sink::Stamp) -> sink::Result<()> {
        sink::Sink::mark_seeded(self, index).await
    }

    async fn reindex_as(&self, mapping: &IndexMapping, _: &sink::Stamp) -> sink::Result<()> {
        sink::Sink::reindex(self, mapping).await
    }

    async fn start_empty_as(&self, mapping: &IndexMapping, _: &sink::Stamp) -> sink::Result<bool> {
        sink::Sink::start_empty(self, mapping).await
    }
}

/// The cut of 2026-11-27: a read that finds another process changed the
/// records stops the whole deployment. `run` returns the error naming the
/// index, the sink and what was found; the sink engine is not restarted
/// (staged and read again), nothing of the lane is written, and nothing is
/// confirmed past the stream's start.
#[tokio::test]
async fn a_change_by_another_process_stops_the_deployment() {
    let sink = Arc::new(ChangedAfterTheFirstRead::default());
    let (source, _end) = ScriptedSource::new(vec![row_event(false, 1)]).held_open();
    let confirmed = Arc::clone(&source.confirmed);
    let backends = backends(
        source,
        vec![(
            primary(),
            Arc::clone(&sink) as Arc<dyn Sink>,
            SinkOptions::default(),
        )],
    );
    let running = Daemon::new(fast_restarts(), backends)
        .start()
        .await
        .unwrap();
    let status = running.status();
    let ended = tokio::time::timeout(
        Duration::from_secs(10),
        running.run(std::future::pending::<()>()),
    )
    .await
    .expect("the deployment stops at once");
    let error = format!("{:#}", ended.unwrap_err());
    assert!(
        error.contains("another flusso process changed")
            && error.contains("users")
            && error.contains("primary")
            && error.contains("No change of this index was confirmed past what they cover"),
        "{error}"
    );
    assert_eq!(sink.reads.load(Ordering::SeqCst), 2, "not restaged");
    assert!(sink.ops.lock().unwrap().is_empty(), "nothing written");
    assert!(confirmed.lock().unwrap().is_empty(), "nothing confirmed");
    assert!(
        status.snapshot().errors >= 1,
        "the error reaches the status"
    );
}
