//! The live operational state a transport reads: one ingest side, one entry per
//! sink, serialized as the `/status` document.
//!
//! Counters are atomics and the small enums sit behind mutexes, so the
//! observer's sync callbacks never block the engines and a reader always gets a
//! consistent-enough snapshot. Per-sink state is what makes a stalled or
//! failing sink visible without stopping the others.

use engine::{Budget, ExemptionState, HeldBy, IndexStates, Progress};

use crate::stall::{LaneStall, Stalls};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use kernel::{IndexName, SinkName};
use serde::Serialize;
use source::cdc::ChangeCapture;
use source::document::BuildFailure;

use crate::fence::{Fence, FencePositions, SinkPositions};

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Where the deployment as a whole is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Phase {
    /// Engines are being staged; nothing follows the source yet.
    Starting,
    /// Live, and at least one sink is still seeding an index.
    Backfilling,
    /// Every engine is following its feed.
    Live,
    /// A stop was requested: nothing new is read, what is in flight lands.
    /// Not ready.
    Stopping,
    /// The ingest engine has stopped; the deployment is no longer syncing.
    Stopped,
}

/// Where one sink engine is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SinkPhase {
    /// Not yet staged.
    Starting,
    /// Following its lanes while a backfill of at least one index is in
    /// flight on an attached lane.
    Backfilling,
    /// Following its lanes with no backfill in flight. Its indexes need not
    /// all be seeded: one may be unseeded, live only, detached, rebuilding
    /// with no backfill asked, or `pending` while its lane is staged again.
    Live,
    /// Stopped on an error; the daemon is restarting it with backoff.
    Failed,
    /// Its lane closed; it will not run again this process.
    Stopped,
}

/// Where one index is, on one sink.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IndexState {
    /// Its sink has not said what it found of it: the sink has not finished
    /// its first staging, or the index's lane is staged again on its own
    /// (it reads `restaging`: set aside by a staging, its target gone
    /// mid-run) and that staging has not reported, or its rebuild was put
    /// back and its lane not attached since.
    Pending,
    /// A snapshot is in flight for it.
    Backfilling,
    /// The sink holds a complete snapshot.
    Seeded,
    /// The sink writes a new copy that reads don't see yet, and no backfill
    /// of it runs: a rebuild under way at a start with `--skip-backfill`, or
    /// one whose staging is retried. Reads stay on the old copy (#493).
    Rebuilding,
    /// The sink holds no complete snapshot and no backfill of it is asked:
    /// `--skip-backfill`, or a rebuild that waits. It holds what was written
    /// to it so far.
    Unseeded,
    /// The sink takes no backfill (`backfill = false`): flusso never asks it
    /// whether it holds a snapshot, and it gets the changes from now on.
    LiveOnly,
    /// Its lane on the sink is detached: nothing of the index is written
    /// there until it is rebuilt or reattached.
    Detached,
    /// The config disables it (`enabled = false`): no sink maintains it.
    /// Only in the deployment's `indexes`, never in a sink's.
    Disabled,
}

/// The live status of one deployment.
#[derive(Debug)]
pub struct Status {
    started_at: Instant,
    phase: Mutex<Phase>,
    ingest_live: AtomicBool,
    changes_captured: AtomicU64,
    documents_built: AtomicU64,
    slot_lag_bytes: AtomicU64,
    slot_lag_known: AtomicBool,
    errors: AtomicU64,
    last_error: Mutex<Option<String>>,
    script_failures: Mutex<BTreeMap<IndexName, ScriptFailures>>,
    sinks: BTreeMap<SinkName, SinkStatus>,
    indexes: Vec<IndexName>,
    /// The indexes the ingest side builds (enabled ones): `ingest.indexes`,
    /// the per-index routes and metrics. `indexes` until set.
    ingest: Vec<IndexName>,
    /// Where each sink's committed count comes from; `None` reports none.
    progress: Option<Arc<Progress>>,
    /// Where the fence positions come from; `None` reports none.
    fence: Option<Fence>,
    /// Where the visibility wait comes from; `None` reports none.
    source: Option<Arc<dyn ChangeCapture>>,
    budget: Option<Arc<Budget>>,
    /// Where each lane's stall comes from; `None` reports none.
    stalls: Option<Arc<Stalls>>,
    /// The lanes that are not open (refused, blocked, restaging); an open
    /// lane has no entry.
    lane_health: Mutex<BTreeMap<stream::LaneKey, LaneHealthView>>,
    /// Each lane's rebuild after a detach, when one is under way or an
    /// attach is awaited: the rebuilds its record counts, and the attempt.
    lane_rebuild: Mutex<BTreeMap<stream::LaneKey, LaneRebuild>>,
    /// The gap a reattach accepted on each lane, until a seed rebuilds it.
    lane_gap: Mutex<BTreeMap<stream::LaneKey, Vec<LaneGap>>>,
    /// What the ingest engine knows of each index (slice 7), attached once
    /// the engine exists; until then the section shows nothing held.
    index_states: OnceLock<Arc<IndexStates>>,
    /// Each index's failures and restarts (slice 8-2), from the engine's
    /// events.
    index_failures: Mutex<BTreeMap<IndexName, IndexFailures>>,
}

/// One index's failures and restarts, as `/status` shows them (slice 8-2).
#[derive(Debug, Default)]
struct IndexFailures {
    /// Its live work failed and its builder hasn't restarted.
    down_since: Option<chrono::DateTime<chrono::Utc>>,
    /// Its walk failed and its retry hasn't started.
    retry_at: Option<chrono::DateTime<chrono::Utc>>,
    /// A walk was running when its live work failed: its requests wait for
    /// the builder's restart (review of #457, B3).
    walk_waiting: bool,
    last_error: IndexErrors,
    restarts: IndexRestarts,
}

/// A lane's health in `/status`. Its name ([`name`](Self::name)) is the
/// one `/status`, the `why` label of `flusso.lane.parked` and the stop's
/// deadline message all say.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LaneHealthState {
    /// Written as usual.
    #[default]
    Open,
    /// Parked on a refusal: an item was refused under `on_error = "stop"`;
    /// its front item is probed with a backoff.
    Refused,
    /// Parked on a block: the destination refuses writes to the index for now
    /// (a write block, a role without write permission); probed with a
    /// backoff.
    Blocked,
    /// Its target was gone: the index is being staged again.
    Restaging,
    /// Detached from the slot's minimum (ADR 0012 stage 10): nothing of it
    /// is written, and reads of its index are frozen at the detach.
    Detached,
}

impl LaneHealthState {
    /// `open`, `refused`, `blocked`, `restaging` or `detached`.
    pub fn name(self) -> &'static str {
        match self {
            LaneHealthState::Open => "open",
            LaneHealthState::Refused => "refused",
            LaneHealthState::Blocked => "blocked",
            LaneHealthState::Restaging => "restaging",
            LaneHealthState::Detached => "detached",
        }
    }
}

impl Serialize for LaneHealthState {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

/// A lane that is not open, as `/status` and the metrics read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaneHealthView {
    /// Refused, blocked or restaging (never open: an open lane has no view).
    pub state: LaneHealthState,
    /// When it stopped being written (UTC).
    pub since: chrono::DateTime<chrono::Utc>,
    /// When its front item is next written alone (UTC), while parked.
    pub next_probe: Option<chrono::DateTime<chrono::Utc>>,
    /// Why, in the destination's words (the refused ids for a refusal).
    pub reason: String,
    /// Parked on its seed: the new generation is built, and the generation
    /// reads see can't be retired while the destination blocks it (#479).
    pub seed_blocked: bool,
}

impl LaneHealthView {
    /// The view of an engine's `health`, its instants read against now; `None`
    /// for an open lane.
    fn of(health: &engine::LaneHealth) -> Option<Self> {
        let now = tokio::time::Instant::now();
        let wall = chrono::Utc::now();
        let at = |instant: tokio::time::Instant| {
            wall_clock(
                wall,
                now.saturating_duration_since(instant),
                instant.saturating_duration_since(now),
            )
        };
        match health {
            engine::LaneHealth::Parked {
                reason,
                since,
                next_probe,
            } => Some(Self {
                state: match reason {
                    engine::ParkReason::Blocked { .. } | engine::ParkReason::SeedBlocked { .. } => {
                        LaneHealthState::Blocked
                    }
                    _ => LaneHealthState::Refused,
                },
                since: at(*since),
                next_probe: Some(at(*next_probe)),
                reason: reason.to_string(),
                seed_blocked: matches!(reason, engine::ParkReason::SeedBlocked { .. }),
            }),
            engine::LaneHealth::Restaging { since, reason } => Some(Self {
                state: LaneHealthState::Restaging,
                since: at(*since),
                next_probe: None,
                reason: reason.clone(),
                seed_blocked: false,
            }),
            engine::LaneHealth::Detached { since, reason, .. } => Some(Self {
                state: LaneHealthState::Detached,
                since: at(*since),
                next_probe: None,
                reason: reason.clone(),
                seed_blocked: false,
            }),
            _ => None,
        }
    }

    /// The `why` label of `flusso.lane.parked`: `refused`, `blocked` or
    /// `restaging`, the [name](LaneHealthState::name) `/status` gives.
    pub fn why(&self) -> &'static str {
        self.state.name()
    }
}

/// `wall` moved back by `ago` and forward by `ahead`, held at the earliest
/// or latest date a `DateTime` holds instead of overflowing: a backoff may
/// put a probe further ahead than any date.
fn wall_clock(
    wall: chrono::DateTime<chrono::Utc>,
    ago: std::time::Duration,
    ahead: std::time::Duration,
) -> chrono::DateTime<chrono::Utc> {
    let delta =
        |by: std::time::Duration| chrono::TimeDelta::from_std(by).unwrap_or(chrono::TimeDelta::MAX);
    let back = wall
        .checked_sub_signed(delta(ago))
        .unwrap_or(chrono::DateTime::<chrono::Utc>::MIN_UTC);
    back.checked_add_signed(delta(ahead))
        .unwrap_or(chrono::DateTime::<chrono::Utc>::MAX_UTC)
}

/// The live status of one sink engine.
#[derive(Debug)]
pub struct SinkStatus {
    phase: Mutex<SinkPhase>,
    /// Whether the sink is ever backfilled (`SinkOptions::backfill`).
    backfill: bool,
    /// The indexes this sink maintains, each as the sink last reported it.
    indexes: Mutex<BTreeMap<IndexName, IndexState>>,
    envelopes_applied: AtomicU64,
    batches: AtomicU64,
    documents_quarantined: AtomicU64,
    last_flush_micros: AtomicU64,
    /// Backfill checkpoints recorded this run, per index.
    checkpoints: Mutex<BTreeMap<IndexName, u64>>,
    /// The backfill writes the sink's engine last settled on, once it staged.
    backfill_writes: Mutex<Option<engine::BackfillWrites>>,
    /// The backfill write size the sink's engine last settled on.
    backfill_write: Mutex<Option<engine::BackfillBulk>>,
}

impl SinkStatus {
    fn new(indexes: &[IndexName]) -> Self {
        Self {
            phase: Mutex::new(SinkPhase::Starting),
            backfill: true,
            indexes: Mutex::new(
                indexes
                    .iter()
                    .map(|index| (index.clone(), IndexState::Pending))
                    .collect(),
            ),
            envelopes_applied: AtomicU64::new(0),
            batches: AtomicU64::new(0),
            documents_quarantined: AtomicU64::new(0),
            last_flush_micros: AtomicU64::new(0),
            checkpoints: Mutex::new(BTreeMap::new()),
            backfill_writes: Mutex::new(None),
            backfill_write: Mutex::new(None),
        }
    }

    fn snapshot(&self, captured: u64, committed: u64, positions: SinkPositions) -> SinkSnapshot {
        let checkpoints = lock(&self.checkpoints).clone();
        SinkSnapshot {
            backfill: self.backfill,
            backfill_writes: lock(&self.backfill_writes).map(|writes| BackfillWritesSnapshot {
                limit: writes.limit,
                source: writes.source.as_str(),
                in_use: writes.in_use,
            }),
            backfill_write: lock(&self.backfill_write).map(|bulk| BackfillWriteSnapshot {
                bytes: bulk.bytes,
                source: bulk.source.as_str(),
            }),
            applied_position: positions.applied,
            searchable_position: positions.searchable,
            lanes: positions
                .indexes
                .into_iter()
                .map(|(index, lane)| {
                    let backfill_checkpoints = checkpoints.get(&index).copied().unwrap_or(0);
                    (
                        index.as_ref().to_owned(),
                        LaneSnapshot {
                            applied_position: lane.applied,
                            searchable_position: lane.searchable,
                            outstanding: lane.outstanding,
                            stall_seconds: None,
                            wal_behind_bytes: None,
                            backfill_checkpoints,
                            health: LaneHealthState::Open,
                            parked_since: None,
                            next_probe: None,
                            reason: None,
                            rebuilding: None,
                            attaching: false,
                            seed_blocked: false,
                            gaps: Vec::new(),
                        },
                    )
                })
                .collect(),
            phase: *lock(&self.phase),
            indexes: lock(&self.indexes)
                .iter()
                .map(|(name, state)| (name.as_ref().to_owned(), *state))
                .collect(),
            changes_committed: committed,
            changes_in_flight: captured.saturating_sub(committed),
            envelopes_applied: self.envelopes_applied.load(Ordering::Relaxed),
            batches: self.batches.load(Ordering::Relaxed),
            documents_quarantined: self.documents_quarantined.load(Ordering::Relaxed),
            last_flush_micros: self.last_flush_micros.load(Ordering::Relaxed),
            detached_lanes: Vec::new(),
        }
    }
}

impl Status {
    /// A status for `indexes` maintained on `sinks`, everything pending.
    pub fn new(
        indexes: impl IntoIterator<Item = IndexName>,
        sinks: impl IntoIterator<Item = SinkName>,
        now: Instant,
    ) -> Self {
        let indexes: Vec<IndexName> = indexes.into_iter().collect();
        Self {
            started_at: now,
            phase: Mutex::new(Phase::Starting),
            ingest_live: AtomicBool::new(false),
            changes_captured: AtomicU64::new(0),
            documents_built: AtomicU64::new(0),
            slot_lag_bytes: AtomicU64::new(0),
            slot_lag_known: AtomicBool::new(false),
            errors: AtomicU64::new(0),
            last_error: Mutex::new(None),
            script_failures: Mutex::new(BTreeMap::new()),
            sinks: sinks
                .into_iter()
                .map(|sink| (sink, SinkStatus::new(&indexes)))
                .collect(),
            ingest: indexes.clone(),
            indexes,
            progress: None,
            fence: None,
            source: None,
            budget: None,
            stalls: None,
            lane_health: Mutex::new(BTreeMap::new()),
            lane_rebuild: Mutex::new(BTreeMap::new()),
            lane_gap: Mutex::new(BTreeMap::new()),
            index_states: OnceLock::new(),
            index_failures: Mutex::new(BTreeMap::new()),
        }
    }

    /// Mark `sinks` as never backfilled (`backfill = false`): `/status`
    /// shows each with `backfill: false`.
    pub fn with_live_only(mut self, sinks: &[SinkName]) -> Self {
        for (name, sink) in &mut self.sinks {
            sink.backfill = !sinks.contains(name);
        }
        self
    }

    /// The indexes the deployment maintains: the enabled ones. Every sink
    /// tracks exactly these, and the ingest side builds them (slice 7). A
    /// disabled index keeps its `indexes.<name>` entry, which reads
    /// `disabled`, and has no entry in a sink's states or `ingest.indexes`,
    /// no per-index route or metric.
    pub fn with_ingest_indexes(mut self, indexes: impl IntoIterator<Item = IndexName>) -> Self {
        self.ingest = indexes.into_iter().collect();
        for sink in self.sinks.values() {
            *lock(&sink.indexes) = self
                .ingest
                .iter()
                .map(|index| (index.clone(), IndexState::Pending))
                .collect();
        }
        self
    }

    /// Read each index's exemption, holds, walk and whether it works from
    /// the ingest engine's `states` (ADR 0012 stage 8a, slice 7). Attached
    /// once; a second call is ignored.
    pub fn attach_index_states(&self, states: Arc<IndexStates>) {
        let _ = self.index_states.set(states);
    }

    /// `index`'s `ingest.indexes.<name>` entry; `None` for an index this
    /// status doesn't track (unknown or disabled). Read live.
    pub fn index_ingest(&self, index: &IndexName) -> Option<IndexIngestSnapshot> {
        self.tracks(index).then(|| self.ingest_of(index))
    }

    /// Whether `index` is one the ingest side builds (enabled).
    pub fn tracks(&self, index: &IndexName) -> bool {
        self.ingest.contains(index)
    }

    /// The indexes the ingest side builds (enabled), by name.
    pub fn index_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .ingest
            .iter()
            .map(|index| index.as_ref().to_owned())
            .collect();
        names.sort();
        names
    }

    /// Whether items of `index` wait on a lane and none was acknowledged for
    /// [`engine::STUCK_AFTER`]: the engine's record when it keeps one (two or
    /// more indexes), else the index's lanes' stall ages as last sampled
    /// (live items only: one index keeps no record of its backfill items).
    fn stuck(&self, index: &IndexName, recorded: Option<bool>) -> bool {
        recorded.unwrap_or_else(|| {
            self.stalls.as_ref().is_some_and(|stalls| {
                stalls.lanes().into_iter().any(|(lane, stall)| {
                    &lane.index == index && stall.stalled_for >= engine::STUCK_AFTER
                })
            })
        })
    }

    fn ingest_of(&self, index: &IndexName) -> IndexIngestSnapshot {
        let view = self
            .index_states
            .get()
            .and_then(|states| states.view(index));
        let documents_waiting = self
            .progress
            .as_ref()
            .map_or(0, |progress| progress.waiting_on(index) as u64);
        // Nothing is read while no engine run follows the source (staging,
        // a long start, a restart's backoff, a source down): no backlog grows
        // then, whatever the last run left to build.
        let backlog_seconds = if self.ingest_live.load(Ordering::Relaxed) {
            self.stalls
                .as_ref()
                .map_or(0.0, |stalls| stalls.backlog(index).as_secs_f64())
        } else {
            0.0
        };
        let now = tokio::time::Instant::now();
        let wall = chrono::Utc::now();
        let at = |instant: tokio::time::Instant| {
            rfc3339(wall_clock(
                wall,
                now.saturating_duration_since(instant),
                Duration::ZERO,
            ))
        };
        let (down_since, retry_at, walk_waiting, last_error, restarts) =
            lock(&self.index_failures).get(index).map_or(
                (
                    None,
                    None,
                    false,
                    IndexErrors::default(),
                    IndexRestarts::default(),
                ),
                |failures| {
                    (
                        failures.down_since,
                        failures.retry_at,
                        failures.walk_waiting,
                        failures.last_error.clone(),
                        failures.restarts,
                    )
                },
            );
        let state = if down_since.is_some() {
            IngestState::Down
        } else {
            IngestState::Running
        };
        let retrying = retry_at
            .map(|at| BackfillSnapshot {
                state: BackfillState::Retrying,
                sinks: None,
                retry_at: Some(rfc3339(at)),
            })
            .or_else(|| {
                (walk_waiting && down_since.is_some()).then_some(BackfillSnapshot {
                    state: BackfillState::Waiting,
                    sinks: None,
                    retry_at: None,
                })
            });
        let Some(view) = view else {
            return IndexIngestSnapshot {
                documents_waiting,
                backlog_seconds,
                state,
                down_since: down_since.map(rfc3339),
                last_error,
                restarts,
                exemption: Exemption::None,
                exemption_since: None,
                working: state == IngestState::Running && !self.stuck(index, None),
                held_by: None,
                held_sinks: None,
                held_since: None,
                backfill: retrying,
                pacing_reader: false,
            };
        };
        IndexIngestSnapshot {
            documents_waiting,
            backlog_seconds,
            state,
            down_since: down_since.map(rfc3339),
            last_error,
            restarts,
            exemption: match view.exemption {
                ExemptionState::Exempt => Exemption::Exempt,
                ExemptionState::Frozen => Exemption::Frozen,
                _ => Exemption::None,
            },
            exemption_since: view.exemption_since.map(at),
            working: state == IngestState::Running && !self.stuck(index, view.stuck),
            held_by: view.held.as_ref().map(|held| match held {
                HeldBy::Lanes(_) => IndexHold::Lane,
                _ => IndexHold::Budget,
            }),
            held_sinks: match &view.held {
                Some(HeldBy::Lanes(sinks)) => {
                    Some(sinks.iter().map(|sink| sink.as_ref().to_owned()).collect())
                }
                _ => None,
            },
            held_since: view.held_since.map(at),
            backfill: view
                .backfill
                .map(|sinks| BackfillSnapshot {
                    state: BackfillState::Walking,
                    sinks: Some(sinks.iter().map(|sink| sink.as_ref().to_owned()).collect()),
                    retry_at: None,
                })
                .or(retrying),
            pacing_reader: view.pacing_reader,
        }
    }

    /// Every index's `ingest.indexes` entry, by name: what the per-index
    /// gauges read at collection.
    pub fn ingest_indexes(&self) -> Vec<(IndexName, IndexIngestSnapshot)> {
        self.ingest
            .iter()
            .map(|index| (index.clone(), self.ingest_of(index)))
            .collect()
    }

    /// Record `lane`'s health, as the sink engine reported it.
    pub(crate) fn set_lane_health(&self, lane: &stream::LaneKey, health: &engine::LaneHealth) {
        {
            let mut lanes = lock(&self.lane_health);
            match LaneHealthView::of(health) {
                Some(view) => {
                    lanes.insert(lane.clone(), view);
                }
                None => {
                    lanes.remove(lane);
                }
            }
        }
        if matches!(health, engine::LaneHealth::Restaging { .. })
            && let Some(status) = self.sink(&lane.sink)
        {
            Self::set_aside(status, &lane.index);
        }
        self.follow(&lane.sink);
    }

    /// Whether `index`'s lane on `sink` is detached.
    fn is_detached(&self, sink: &SinkName, index: &IndexName) -> bool {
        lock(&self.lane_health)
            .get(&stream::LaneKey::new(index.clone(), sink.clone()))
            .is_some_and(|view| view.state == LaneHealthState::Detached)
    }

    /// The phase of a sink engine that follows its lanes: `backfilling`
    /// while a backfill of one of its indexes is in flight on an attached
    /// lane, else `live`.
    fn following(&self, sink: &SinkName, status: &SinkStatus) -> SinkPhase {
        let backfilling: Vec<IndexName> = lock(&status.indexes)
            .iter()
            .filter(|(_, state)| **state == IndexState::Backfilling)
            .map(|(index, _)| index.clone())
            .collect();
        if backfilling
            .iter()
            .any(|index| !self.is_detached(sink, index))
        {
            SinkPhase::Backfilling
        } else {
            SinkPhase::Live
        }
    }

    /// Bring a running sink's phase up to date with its indexes. One that is
    /// starting, failed or stopped keeps its phase. The indexes are read
    /// under the phase's lock, so of two reports at once the phase stored
    /// last was computed last.
    fn follow(&self, sink: &SinkName) {
        if let Some(status) = self.sink(sink) {
            let mut now = lock(&status.phase);
            if matches!(*now, SinkPhase::Backfilling | SinkPhase::Live) {
                *now = self.following(sink, status);
            }
        }
        self.recompute_phase();
    }

    /// `index`'s lane is staged again on its own, so nothing a staging found
    /// of it is known any more: it reads `pending`. A rebuild stays
    /// `rebuilding`, since the engine reports where one begins and ends.
    fn set_aside(status: &SinkStatus, index: &IndexName) {
        if let Some(shown) = lock(&status.indexes).get_mut(index)
            && *shown != IndexState::Rebuilding
        {
            *shown = IndexState::Pending;
        }
    }

    /// Record a lane's rebuild after a detach (ADR 0012 stage 10).
    pub(crate) fn set_lane_rebuild(
        &self,
        lane: &stream::LaneKey,
        rebuilding: Option<u64>,
        attaching: Option<u64>,
    ) {
        let mut lanes = lock(&self.lane_rebuild);
        if rebuilding.is_none() && attaching.is_none() {
            lanes.remove(lane);
        } else {
            lanes.insert(lane.clone(), (rebuilding, attaching));
        }
    }

    /// Record the gaps reattaches accepted on `lane` (O16, S3); none once a
    /// seed rebuilt the index.
    pub(crate) fn set_lane_gaps(&self, lane: &stream::LaneKey, gaps: &[sink::Gap]) {
        let mut lanes = lock(&self.lane_gap);
        if gaps.is_empty() {
            lanes.remove(lane);
        } else {
            lanes.insert(
                lane.clone(),
                gaps.iter()
                    .map(|gap| LaneGap {
                        from: gap.from.clone(),
                        to: gap.to.clone(),
                        settling: gap.to.is_none(),
                    })
                    .collect(),
            );
        }
    }

    /// Why a reattach of `lane` is refused (O16, §6a): it is not detached,
    /// or its attach is under way. `None` when a reattach applies.
    pub fn reattach_refusal(&self, lane: &stream::LaneKey) -> Option<&'static str> {
        let detached = lock(&self.lane_health)
            .get(lane)
            .is_some_and(|view| view.state == LaneHealthState::Detached);
        if !detached {
            return Some("the lane is not detached");
        }
        let attaching = lock(&self.lane_rebuild)
            .get(lane)
            .is_some_and(|(_, attaching)| attaching.is_some());
        attaching.then_some("the lane is being attached already")
    }

    /// Why a reindex of `lane` is not taken now (O20): its rebuild is
    /// starting (waiting for its attach), running with the lane open, or
    /// waiting with its complete generation for a block on the serving one
    /// (O28: a restart would delete it and meet the same block). `None`
    /// when a reindex applies, a rebuild parked or restaging otherwise
    /// included (it starts again).
    pub fn reindex_refusal(&self, lane: &stream::LaneKey) -> Option<String> {
        let (rebuilding, attaching) = lock(&self.lane_rebuild).get(lane).copied()?;
        if attaching.is_some() {
            return Some("the index is being rebuilt (starting)".to_owned());
        }
        rebuilding?;
        match lock(&self.lane_health).get(lane) {
            None => Some("the index is being rebuilt".to_owned()),
            Some(view) if view.seed_blocked => Some(format!(
                "the rebuild waits for the block on the serving generation: {}",
                view.reason
            )),
            Some(_) => None,
        }
    }

    /// Every lane detached from the slot's minimum (ADR 0012 stage 10).
    pub fn detached_lanes(&self) -> Vec<stream::LaneKey> {
        lock(&self.lane_health)
            .iter()
            .filter(|(_, view)| view.state == LaneHealthState::Detached)
            .map(|(lane, _)| lane.clone())
            .collect()
    }

    /// Every lane that is not open: parked, blocked, being staged again, or
    /// detached.
    /// What `flusso.lane.parked` and the stop's deadline message read.
    pub fn unhealthy_lanes(&self) -> Vec<(stream::LaneKey, LaneHealthView)> {
        lock(&self.lane_health)
            .iter()
            .map(|(lane, view)| (lane.clone(), view.clone()))
            .collect()
    }

    /// Report each lane's stall and the lane that pins the slot.
    pub fn with_stalls(mut self, stalls: Arc<Stalls>) -> Self {
        self.stalls = Some(stalls);
        self
    }

    /// The last slot lag sampled, if any.
    pub fn slot_lag(&self) -> Option<u64> {
        self.slot_lag_known
            .load(Ordering::Relaxed)
            .then(|| self.slot_lag_bytes.load(Ordering::Relaxed))
    }

    /// Every lane's stall as of the last sample, and the lane pinning the
    /// slot: what the binary's gauges read.
    pub fn stalls(&self) -> (Vec<(stream::LaneKey, LaneStall)>, Option<engine::Pin>) {
        self.stalls
            .as_ref()
            .map(|stalls| (stalls.lanes(), stalls.pinned_by()))
            .unwrap_or_default()
    }

    /// Report the memory budget's holding at each snapshot.
    pub fn with_budget(mut self, budget: Arc<Budget>) -> Self {
        self.budget = Some(budget);
        self
    }

    /// Read how long the source has held a change it can't read back yet
    /// ([`ChangeCapture::readable_wait`]) at each snapshot.
    pub fn with_source(mut self, source: Arc<dyn ChangeCapture>) -> Self {
        self.source = Some(source);
        self
    }

    /// How long the source has held a committed change that can't be read back
    /// yet; `None` while nothing waits. Read live, not sampled.
    pub fn visibility_wait(&self) -> Option<Duration> {
        self.source
            .as_ref()
            .and_then(|source| source.readable_wait())
    }

    /// The source query running longest, once it is too long to be healthy.
    /// Read live, not sampled.
    pub fn slow_query(&self) -> Option<source::cdc::SlowQuery> {
        self.source.as_ref().and_then(|source| source.slow_query())
    }

    /// What each pool of the source's prepared-statement caches did; empty
    /// without a source or for one that keeps no statements. Read live, not
    /// sampled.
    pub fn statements(&self) -> Vec<source::cdc::PoolStatements> {
        self.source
            .as_ref()
            .map(|source| source.statements())
            .unwrap_or_default()
    }

    /// Each `(index, sink)` lane and the items routed to it it hasn't
    /// landed; empty without a fence. Read live, not sampled.
    pub fn lanes_outstanding(&self) -> Vec<(stream::LaneKey, usize)> {
        self.fence
            .as_ref()
            .map(Fence::outstanding)
            .unwrap_or_default()
    }

    /// Report the fence's positions in the snapshot.
    pub fn with_fence(mut self, fence: Fence) -> Self {
        self.fence = Some(fence);
        self
    }

    fn sink(&self, sink: &SinkName) -> Option<&SinkStatus> {
        self.sinks.get(sink)
    }

    /// Set the phase. `stopping` gives way only to `stopped`, so an engine
    /// event during the drain can't make the deployment look ready again.
    pub(crate) fn set_phase(&self, phase: Phase) {
        let mut current = lock(&self.phase);
        if *current != Phase::Stopping || phase == Phase::Stopped {
            *current = phase;
        }
    }

    /// The overall phase: `stopped` is final; otherwise `starting` until the
    /// ingest engine follows the source and every sink engine has staged, then
    /// `backfilling` while any sink still seeds, else `live`. A failed sink
    /// leaves the phase alone (the deployment keeps running) but is not ready.
    fn recompute_phase(&self) {
        let mut phase = lock(&self.phase);
        if matches!(*phase, Phase::Stopping | Phase::Stopped) {
            return;
        }
        if !self.ingest_live.load(Ordering::Relaxed) {
            *phase = Phase::Starting;
            return;
        }
        let sink_phases: Vec<SinkPhase> = self.sinks.values().map(|s| *lock(&s.phase)).collect();
        if sink_phases.contains(&SinkPhase::Starting) {
            *phase = Phase::Starting;
            return;
        }
        *phase = if sink_phases.contains(&SinkPhase::Backfilling) {
            Phase::Backfilling
        } else {
            Phase::Live
        };
    }

    pub(crate) fn mark_ingest_live(&self) {
        self.ingest_live.store(true, Ordering::Relaxed);
        self.forget_backlog();
        self.forget_index_runs();
        self.recompute_phase();
    }

    /// `index`'s work of `kind` failed and is tried again in `retry_in`
    /// (slice 8-2): live, the index is down; backfill, its walk waits to
    /// retry.
    pub(crate) fn index_failed(
        &self,
        index: &IndexName,
        kind: engine::Work,
        error: &str,
        retry_in: Duration,
    ) {
        let now = chrono::Utc::now();
        // Read before the failures' lock: a walk in progress as its live
        // work fails is cut, its requests kept for the restart.
        let walking = kind == engine::Work::Live
            && self
                .index_states
                .get()
                .and_then(|states| states.view(index))
                .is_some_and(|view| view.backfill.is_some());
        let mut failures = lock(&self.index_failures);
        let failures = failures.entry(index.clone()).or_default();
        let failure = Some(IndexFailure {
            message: cut_error(error),
            at: rfc3339(now),
        });
        match kind {
            engine::Work::Live => {
                failures.down_since.get_or_insert(now);
                failures.walk_waiting |= walking;
                failures.last_error.live = failure;
            }
            engine::Work::Backfill => {
                failures.retry_at = Some(wall_clock(now, Duration::ZERO, retry_in));
                failures.last_error.backfill = failure;
            }
        }
    }

    /// `index`'s work of `kind` started again (slice 8-2).
    pub(crate) fn index_restarted(&self, index: &IndexName, kind: engine::Work) {
        let mut failures = lock(&self.index_failures);
        let failures = failures.entry(index.clone()).or_default();
        match kind {
            engine::Work::Live => {
                failures.down_since = None;
                failures.walk_waiting = false;
                failures.restarts.live += 1;
            }
            engine::Work::Backfill => {
                failures.retry_at = None;
                failures.restarts.backfill += 1;
            }
        }
    }

    /// A run started or ended: every builder and walk of it ended with it,
    /// so no index is down nor waits to retry; what failed before and how
    /// often each restarted is kept.
    fn forget_index_runs(&self) {
        for failures in lock(&self.index_failures).values_mut() {
            failures.down_since = None;
            failures.retry_at = None;
            failures.walk_waiting = false;
        }
    }

    /// The ingest engine stopped without an error.
    pub(crate) fn mark_ingest_stopped(&self) {
        self.forget_index_runs();
        self.set_phase(Phase::Stopped);
    }

    /// A run started or ended: its backlog ages from before are no one's
    /// (the next run forgets what the last left, then reads anew).
    fn forget_backlog(&self) {
        if let Some(stalls) = &self.stalls {
            stalls.forget_backlog();
        }
    }

    /// The ingest engine stopped on an error and the daemon is restarting it:
    /// not ready until it follows the source again.
    pub(crate) fn mark_ingest_failed(&self) {
        self.ingest_live.store(false, Ordering::Relaxed);
        self.forget_backlog();
        self.forget_index_runs();
        self.recompute_phase();
    }

    /// `sink` finished staging and follows its lanes: each index reads what
    /// `staging` found of it (issue #574).
    pub(crate) fn mark_sink_started(&self, sink: &SinkName, staging: &engine::SinkStaging) {
        if let Some(status) = self.sink(sink) {
            for (index, found) in staging.iter() {
                Self::staged(status, index, found);
            }
            let mut phase = lock(&status.phase);
            *phase = self.following(sink, status);
        }
        self.recompute_phase();
    }

    /// `sink`'s engine settled its backfill writes at a staging, or moved
    /// how many of them are in use.
    pub(crate) fn set_backfill_writes(&self, sink: &SinkName, writes: engine::BackfillWrites) {
        if let Some(status) = self.sink(sink) {
            *lock(&status.backfill_writes) = Some(writes);
        }
    }

    /// `sink`'s engine settled how large a backfill write may be.
    pub(crate) fn set_backfill_write(&self, sink: &SinkName, bulk: engine::BackfillBulk) {
        if let Some(status) = self.sink(sink) {
            *lock(&status.backfill_write) = Some(bulk);
        }
    }

    /// One index of `sink` was staged on its own and reads what was `found`.
    pub(crate) fn mark_index_staged(
        &self,
        sink: &SinkName,
        index: &IndexName,
        found: engine::IndexStaging,
    ) {
        if let Some(status) = self.sink(sink) {
            Self::staged(status, index, found);
        }
        self.follow(sink);
    }

    /// Show what a staging `found` of `index`. A detached index is shown by
    /// its lane's health, and a staging that learned nothing changes nothing.
    fn staged(status: &SinkStatus, index: &IndexName, found: engine::IndexStaging) {
        use engine::IndexStaging as Found;
        let state = match found {
            Found::Seeded => IndexState::Seeded,
            Found::Backfilling => IndexState::Backfilling,
            Found::Rebuilding => IndexState::Rebuilding,
            Found::Unseeded => IndexState::Unseeded,
            Found::LiveOnly => IndexState::LiveOnly,
            Found::SetAside => return Self::set_aside(status, index),
            Found::Detached | Found::NotStaged => return,
        };
        if let Some(shown) = lock(&status.indexes).get_mut(index) {
            *shown = state;
        }
    }

    /// `index`'s lane on `sink` writes a copy reads don't see: it reads
    /// `rebuilding` until a backfill of it is asked, its seed, or its rebuild
    /// is put back ([`rebuilding_over`](Self::rebuilding_over)). A backfill
    /// already asked of it stays `backfilling`.
    pub(crate) fn mark_rebuilding(&self, sink: &SinkName, index: &IndexName) {
        if let Some(status) = self.sink(sink)
            && let Some(shown) = lock(&status.indexes).get_mut(index)
            && *shown != IndexState::Backfilling
        {
            *shown = IndexState::Rebuilding;
        }
        self.follow(sink);
    }

    /// `index`'s lane on `sink` writes what reads see again. With a seed,
    /// the seed's own report follows. Without one the rebuild was put back
    /// and the lane is taken detached: the sink says nothing more of the
    /// index until the lane is attached again, so one that read `rebuilding`
    /// reads `pending` under its lane's `detached`.
    pub(crate) fn rebuilding_over(&self, sink: &SinkName, index: &IndexName) {
        if let Some(status) = self.sink(sink)
            && let Some(shown) = lock(&status.indexes).get_mut(index)
            && *shown == IndexState::Rebuilding
        {
            *shown = IndexState::Pending;
        }
        self.follow(sink);
    }

    /// A backfill of `indexes` was asked of the ingest side for `sink`.
    pub(crate) fn mark_backfilling(&self, sink: &SinkName, indexes: &[IndexName]) {
        if let Some(status) = self.sink(sink) {
            let mut map = lock(&status.indexes);
            for index in indexes {
                if let Some(shown) = map.get_mut(index) {
                    *shown = IndexState::Backfilling;
                }
            }
        }
        self.follow(sink);
    }

    pub(crate) fn walk_recorded(&self, sink: &SinkName, index: &IndexName) {
        if let Some(status) = self.sink(sink) {
            *lock(&status.checkpoints).entry(index.clone()).or_insert(0) += 1;
        }
    }

    pub(crate) fn mark_seeded(&self, sink: &SinkName, index: &IndexName) {
        if let Some(status) = self.sink(sink)
            && let Some(shown) = lock(&status.indexes).get_mut(index)
        {
            *shown = IndexState::Seeded;
        }
        self.follow(sink);
    }

    pub(crate) fn mark_sink_failed(&self, sink: &SinkName) {
        if let Some(status) = self.sink(sink) {
            *lock(&status.phase) = SinkPhase::Failed;
        }
    }

    pub(crate) fn mark_sink_stopped(&self, sink: &SinkName) {
        if let Some(status) = self.sink(sink) {
            *lock(&status.phase) = SinkPhase::Stopped;
        }
    }

    pub(crate) fn record_capture(&self) {
        self.changes_captured.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_build(&self, documents: u64) {
        self.documents_built.fetch_add(documents, Ordering::Relaxed);
    }

    pub(crate) fn record_commit(&self, sink: &SinkName, envelopes: u64, flush_micros: u64) {
        if let Some(status) = self.sink(sink) {
            status
                .envelopes_applied
                .fetch_add(envelopes, Ordering::Relaxed);
            status.batches.fetch_add(1, Ordering::Relaxed);
            status
                .last_flush_micros
                .store(flush_micros, Ordering::Relaxed);
        }
    }

    pub(crate) fn record_quarantine(&self, sink: &SinkName) {
        if let Some(status) = self.sink(sink) {
            status.documents_quarantined.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn record_script_failure(
        &self,
        index: &IndexName,
        id: &str,
        failure: &BuildFailure,
    ) {
        let mut failures = lock(&self.script_failures);
        let entry = failures.entry(index.clone()).or_default();
        entry.count += 1;
        entry.last = Some(LastScriptFailure {
            id: id.to_owned(),
            field: failure.field.clone(),
            message: failure.message.clone(),
            line: failure.position.as_ref().map(|at| at.line),
            column: failure.position.as_ref().map(|at| at.column),
            at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        });
    }

    pub(crate) fn record_lag(&self, bytes: u64) {
        self.slot_lag_bytes.store(bytes, Ordering::Relaxed);
        self.slot_lag_known.store(true, Ordering::Relaxed);
    }

    pub(crate) fn record_error(&self, error: &str) {
        self.errors.fetch_add(1, Ordering::Relaxed);
        *lock(&self.last_error) = Some(error.to_owned());
    }

    /// Read each sink's committed count from `progress`: a change counts
    /// for a sink once every lane of the sink has landed it, or had nothing
    /// for it ([`Progress::committed`]).
    pub fn with_progress(mut self, progress: Arc<Progress>) -> Self {
        self.progress = Some(progress);
        self
    }

    /// The live changes `sink` has committed; `0` without a progress.
    /// Computed when read: nothing waits on it.
    pub fn committed(&self, sink: &SinkName) -> u64 {
        self.progress
            .as_ref()
            .map_or(0, |progress| progress.committed(sink))
    }

    /// Each index with documents read and not yet built, and how many,
    /// oldest waiting first: what a stop cut short by its deadline leaves
    /// for the restart (ADR 0012 stage 8a, O3). Empty without a progress.
    pub fn waiting_by_index(&self) -> Vec<(IndexName, usize)> {
        self.progress
            .as_ref()
            .map_or_else(Vec::new, |progress| progress.waiting_by_index())
    }

    /// Changes captured but not yet committed by the slowest sink.
    pub fn in_flight(&self) -> u64 {
        // Committed first: a change read in between only adds to captured,
        // so committed never reads past it.
        let slowest = self.sinks.keys().map(|sink| self.committed(sink)).min();
        let captured = self.changes_captured.load(Ordering::Relaxed);
        captured.saturating_sub(slowest.unwrap_or(captured))
    }

    /// Changes captured but not yet committed by `sink`.
    pub fn in_flight_for(&self, sink: &SinkName) -> u64 {
        if self.sink(sink).is_none() {
            return 0;
        }
        let committed = self.committed(sink);
        self.changes_captured
            .load(Ordering::Relaxed)
            .saturating_sub(committed)
    }

    /// The sinks this status tracks.
    pub fn sinks(&self) -> impl Iterator<Item = &SinkName> {
        self.sinks.keys()
    }

    /// Whether every engine is ready: the ingest engine is live and every sink
    /// engine is live or backfilling.
    pub fn is_ready(&self) -> bool {
        let phase = *lock(&self.phase);
        matches!(phase, Phase::Live | Phase::Backfilling)
            && self
                .sinks
                .values()
                .all(|s| matches!(*lock(&s.phase), SinkPhase::Live | SinkPhase::Backfilling))
    }

    /// A point-in-time copy for serialization.
    pub fn snapshot(&self) -> StatusSnapshot {
        // Committed before captured, as in `in_flight`.
        let committed: BTreeMap<&SinkName, u64> = self
            .sinks
            .keys()
            .map(|sink| (sink, self.committed(sink)))
            .collect();
        let captured = self.changes_captured.load(Ordering::Relaxed);
        let mut positions: FencePositions = self
            .fence
            .as_ref()
            .map(Fence::positions)
            .unwrap_or_default();
        let sinks: BTreeMap<String, SinkSnapshot> = self
            .sinks
            .iter()
            .map(|(name, status)| {
                let positions = positions.sinks.remove(name).unwrap_or_default();
                let committed = committed.get(name).copied().unwrap_or(0);
                let mut snapshot = status.snapshot(captured, committed, positions);
                for (lane, view) in lock(&self.lane_health)
                    .iter()
                    .filter(|(lane, _)| &lane.sink == name)
                {
                    if let Some(entry) = snapshot.lanes.get_mut(lane.index.as_ref()) {
                        entry.health = view.state;
                        entry.parked_since = Some(rfc3339(view.since));
                        entry.next_probe = view.next_probe.map(rfc3339);
                        entry.reason = Some(view.reason.clone());
                        entry.seed_blocked = view.seed_blocked;
                    }
                    if view.state == LaneHealthState::Detached {
                        snapshot.detached_lanes.push(lane.index.as_ref().to_owned());
                        if let Some(state) = snapshot.indexes.get_mut(lane.index.as_ref()) {
                            *state = IndexState::Detached;
                        }
                    }
                }
                for (lane, (rebuilding, attaching)) in lock(&self.lane_rebuild)
                    .iter()
                    .filter(|(lane, _)| &lane.sink == name)
                {
                    if let Some(entry) = snapshot.lanes.get_mut(lane.index.as_ref()) {
                        entry.rebuilding = *rebuilding;
                        entry.attaching = attaching.is_some();
                    }
                }
                for (lane, gaps) in lock(&self.lane_gap)
                    .iter()
                    .filter(|(lane, _)| &lane.sink == name)
                {
                    if let Some(entry) = snapshot.lanes.get_mut(lane.index.as_ref()) {
                        entry.gaps = gaps.clone();
                    }
                }
                if let Some(stalls) = &self.stalls {
                    for (index, lane) in &mut snapshot.lanes {
                        let Ok(index) = IndexName::try_new(index.as_str()) else {
                            continue;
                        };
                        let stall = stalls.lane(&stream::LaneKey::new(index, name.clone()));
                        lane.stall_seconds = Some(stall.stalled_for.as_secs_f64());
                        lane.wal_behind_bytes = stall.wal_behind;
                    }
                }
                (name.as_ref().to_owned(), snapshot)
            })
            .collect();
        let indexes = self
            .indexes
            .iter()
            .map(|index| {
                let states: Vec<IndexState> = sinks
                    .values()
                    .filter_map(|sink| sink.indexes.get(index.as_ref()).copied())
                    .collect();
                let state = [
                    IndexState::Backfilling,
                    IndexState::Rebuilding,
                    IndexState::Detached,
                    IndexState::Unseeded,
                    IndexState::Pending,
                    IndexState::Seeded,
                    IndexState::LiveOnly,
                ]
                .into_iter()
                .find(|state| states.contains(state))
                .unwrap_or(if self.tracks(index) {
                    IndexState::Pending
                } else {
                    IndexState::Disabled
                });
                (index.as_ref().to_owned(), state)
            })
            .collect();
        let ingest = IngestSnapshot {
            indexes: self
                .ingest_indexes()
                .into_iter()
                .map(|(index, entry)| (index.as_ref().to_owned(), entry))
                .collect(),
        };
        StatusSnapshot {
            phase: *lock(&self.phase),
            ingest,
            uptime_seconds: self.started_at.elapsed().as_secs(),
            indexes,
            changes_captured: captured,
            changes_in_flight: captured
                .saturating_sub(committed.values().copied().min().unwrap_or(captured)),
            documents_built: self.documents_built.load(Ordering::Relaxed),
            slot_lag_bytes: self
                .slot_lag_known
                .load(Ordering::Relaxed)
                .then(|| self.slot_lag_bytes.load(Ordering::Relaxed)),
            visibility_wait_seconds: self.visibility_wait().map(|waited| waited.as_secs_f64()),
            slow_query: self.slow_query().map(|slow| SlowQueryState {
                seconds: slow.running.as_secs_f64(),
                purpose: slow.purpose,
            }),
            statements: self
                .statements()
                .into_iter()
                .map(|pool| (pool.pool, StatementsState::from(pool.counts)))
                .collect(),
            applied_position: positions.applied,
            searchable_position: positions.searchable,
            detached: self
                .detached_lanes()
                .into_iter()
                .map(|lane| DetachedLane {
                    index: lane.index.as_ref().to_owned(),
                    sink: lane.sink.as_ref().to_owned(),
                })
                .collect(),
            errors: self.errors.load(Ordering::Relaxed),
            last_error: lock(&self.last_error).clone(),
            script_failures: lock(&self.script_failures)
                .iter()
                .map(|(index, failures)| (index.as_ref().to_owned(), failures.clone()))
                .collect(),
            pinned_by: self
                .stalls
                .as_ref()
                .and_then(|stalls| stalls.pinned_by())
                .map(|pin| match pin {
                    engine::Pin::Lane(lane) => PinnedBy {
                        index: lane.index.as_ref().to_owned(),
                        sink: Some(lane.sink.as_ref().to_owned()),
                    },
                    engine::Pin::Backlog(index) => PinnedBy {
                        index: index.as_ref().to_owned(),
                        sink: None,
                    },
                }),
            memory: self.budget.as_ref().map(|budget| {
                let held = budget.held();
                MemorySnapshot {
                    limit_bytes: budget.limit(),
                    built_bytes: held.total,
                    backfill_bytes: held.backfill,
                }
            }),
            sinks,
        }
    }
}

/// The memory budget for built documents, in `/status`.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct MemorySnapshot {
    /// `[concurrency] max_built_mib`, in bytes.
    pub limit_bytes: usize,
    /// Bytes of built documents not yet acknowledged by every sink,
    /// reservations of builds in flight included.
    pub built_bytes: usize,
    /// Backfill's share of `built_bytes`: at most half the limit, plus one
    /// batch when backfill held nothing, plus what builds in flight settle
    /// past their estimates.
    pub backfill_bytes: usize,
}

/// `/status`'s `ingest`: what the ingest side knows of each index (ADR 0012
/// stage 8a, slice 7).
#[derive(Debug, Clone, Serialize)]
pub struct IngestSnapshot {
    /// Each enabled index's entry, by name.
    pub indexes: BTreeMap<String, IndexIngestSnapshot>,
}

/// One index's ingest state: which index is behind or stuck, and why. Also
/// `GET /indexes/<name>/status`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IndexIngestSnapshot {
    /// Documents read and not yet taken by a build.
    pub documents_waiting: u64,
    /// How long ago its oldest change not built yet (waiting, or in a build
    /// not yet sent to a lane) was read, in seconds; 0 when none, and while
    /// no engine run follows the source. Sampled each second, at most an hour.
    ///
    /// Grows only while the index is stuck or exempt: reading stops at an
    /// index's cap, so one that paces the reader stays within its read-ahead
    /// (seconds) however far it falls behind the source. That lag is its
    /// lanes' WAL behind and the slot lag. A build blocked at its publish
    /// with nothing else waiting reads 0 while its lane is full.
    pub backlog_seconds: f64,
    /// `running`, or `down` from a failure of its live work until its
    /// builder restarted (slice 8-2). Always `running` with one index: a
    /// failure there ends the run.
    pub state: IngestState,
    /// When it went down (RFC 3339, UTC); absent while running.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub down_since: Option<String>,
    /// Its last failure of each kind, kept after it recovered: `live` and
    /// `backfill`, each null before any. One kind never hides the other: a
    /// walk failing as the index goes down keeps the live error beside it.
    pub last_error: IndexErrors,
    /// How often its builder restarted after a live failure, and its walk
    /// started again after a walk failure, since the process started.
    pub restarts: IndexRestarts,
    /// Its place in the exemption: `none`, `exempt` (held at its cap while
    /// another index works: the reading goes on for the others) or `frozen`
    /// (exempt, may drain but not grow). Always `none` with one index.
    pub exemption: Exemption,
    /// When it entered that state (RFC 3339, UTC); absent while `none`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exemption_since: Option<String>,
    /// Whether it makes progress: false while items of it wait on a lane and
    /// none was acknowledged for 5 s (with one index, while a lane of it has
    /// landed nothing for 5 s), and while it is down (it builds nothing).
    /// About progress, not holds: an index held by the budget whose sink
    /// keeps acknowledging works.
    ///
    /// The two rules differ on backfill: with two or more indexes the
    /// engine's record counts backfill items too; with one, the lanes' stall
    /// ages count live items only, so a backfill nothing acknowledges still
    /// reads as working there (`FlussoLaneParked` covers a refused page).
    pub working: bool,
    /// What holds its builder: `budget` (its live batch refused by the memory
    /// budget) or `lane` (a publish blocked on a full lane); null while
    /// nothing does, a down builder included (`state` says why it builds
    /// nothing).
    pub held_by: Option<IndexHold>,
    /// With `lane`, the sinks whose lanes are full.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held_sinks: Option<Vec<String>>,
    /// When the hold began (RFC 3339, UTC); absent while not held.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held_since: Option<String>,
    /// Its backfill: `walking` (with the sinks it serves), `retrying` (a
    /// failed walk waits for its retry, with when), `waiting` (a walk its
    /// live work's failure cut, walked again once the builder restarts), or
    /// null while none.
    pub backfill: Option<BackfillSnapshot>,
    /// The reader waits at this index's bound now (`max_waiting_per_index`,
    /// or the count a frozen index froze at): it is the one pacing the
    /// reading.
    pub pacing_reader: bool,
}

/// An index's place in the exemption, in `/status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Exemption {
    /// Not exempt: it paces the reading at `max_waiting_per_index`.
    None,
    /// Held at its cap while another index works: its documents count only
    /// toward `max_pending_documents`, and the reading goes on for the others.
    Exempt,
    /// Exempt, but its hold ended or no other index works: it may drain, not
    /// grow.
    Frozen,
}

/// What holds an index's builder, in `/status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IndexHold {
    /// Its live batch is refused by the memory budget.
    Budget,
    /// A publish of it is blocked on a full lane (`held_sinks` names it).
    Lane,
}

/// An index's walk in progress.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BackfillSnapshot {
    /// `walking`, or `retrying` after a failure.
    pub state: BackfillState,
    /// While walking, the sinks it serves.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sinks: Option<Vec<String>>,
    /// While retrying, when the walk is due to start again (RFC 3339,
    /// UTC). It can be in the past: the walk starts at the builder's next
    /// look once no other walk runs, so a builder busy publishing to a full
    /// lane, or down, starts it later.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<String>,
}

/// Where an index's backfill is, in `/status` (slice 8-2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum BackfillState {
    /// Its walk runs.
    Walking,
    /// Its walk failed and waits for its retry.
    Retrying,
    /// A walk its live work's failure cut: its requests are kept and it is
    /// walked again once the builder restarts.
    Waiting,
}

/// Whether an index's builder runs, in `/status` (slice 8-2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum IngestState {
    /// Its builder runs (its walk may be retrying).
    Running,
    /// Its live work failed: its builder waits to restart.
    Down,
}

/// An index's last failure of each kind, in `/status` (slice 8-2).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct IndexErrors {
    /// Its live work's: a live build or document. Null before any.
    pub live: Option<IndexFailure>,
    /// Its walk's: a key read, a backfill build or document. Null before
    /// any.
    pub backfill: Option<IndexFailure>,
}

/// One failure of an index's work, in `/status` (slice 8-2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IndexFailure {
    /// The error, cut at [`INDEX_ERROR_BYTES`].
    pub message: String,
    /// When (RFC 3339, UTC).
    pub at: String,
}

/// How often an index's work restarted after a failure, by kind (slice 8-2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct IndexRestarts {
    /// Its builder, after a live failure.
    pub live: u64,
    /// Its walk, after a walk failure.
    pub backfill: u64,
}

/// A source query taking long to answer ([`StatusSnapshot::slow_query`]).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SlowQueryState {
    /// How long it has been running.
    pub seconds: f64,
    /// What it is for, in words: naming the index or table where there is one.
    pub purpose: String,
}

/// What one pool's prepared-statement caches did since the process started
/// ([`StatusSnapshot::statements`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct StatementsState {
    /// Statements found prepared.
    pub hits: u64,
    /// Statements prepared: a `Parse` round trip each.
    pub prepares: u64,
    /// Statements dropped to make room.
    pub evictions: u64,
    /// Times the server reported a statement it no longer had.
    pub stale_missing: u64,
    /// Times the server reported a statement whose result type changed.
    pub stale_result_type: u64,
}

impl From<source::cdc::StatementCounts> for StatementsState {
    fn from(counts: source::cdc::StatementCounts) -> Self {
        Self {
            hits: counts.hits,
            prepares: counts.prepares,
            evictions: counts.evictions,
            stale_missing: counts.stale_missing,
            stale_result_type: counts.stale_result_type,
        }
    }
}

/// The `/status` document.
#[derive(Debug, Clone, Serialize)]
pub struct StatusSnapshot {
    /// Where the deployment as a whole is.
    pub phase: Phase,
    /// What the ingest side knows of each index (slice 7).
    pub ingest: IngestSnapshot,
    /// Seconds since the daemon started.
    pub uptime_seconds: u64,
    /// Each index's state across sinks: backfilling if any sink is seeding it,
    /// seeded when every sink holds it.
    pub indexes: BTreeMap<String, IndexState>,
    /// Changes the ingest engine pulled from the source.
    pub changes_captured: u64,
    /// Captured but not yet committed by the slowest sink.
    /// Captured minus committed by the slowest sink (per sink: by that sink).
    pub changes_in_flight: u64,
    /// Documents the ingest engine built, once for every sink.
    pub documents_built: u64,
    /// Bytes the confirmed position trails the source head by; `None` until sampled.
    pub slot_lag_bytes: Option<u64>,
    /// Seconds the source has held a committed change it can't read back yet
    /// (a transaction not visible: a synchronous standby that does not
    /// answer); every later change waits behind it. `None` while nothing waits.
    pub visibility_wait_seconds: Option<f64>,
    /// The source query running longest, once that is too long to be
    /// healthy; `None` while every query answers in good time. It is left
    /// running.
    pub slow_query: Option<SlowQueryState>,
    /// Per pool of the source's connections (`builder`, `resolver`, `admin`,
    /// `visibility`), what its prepared-statement caches did. Absent for a
    /// source that keeps no statements.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub statements: BTreeMap<String, StatementsState>,
    /// The source position every sink has applied, in the source's own text
    /// form: a fetch by id sees every commit at or before it. `None` until the
    /// source follows live changes.
    pub applied_position: Option<String>,
    /// The source position every sink can search: a search sees every commit
    /// at or before it.
    pub searchable_position: Option<String>,
    /// Every lane detached from the slot's minimum (ADR 0012 stage 10, §9):
    /// reads of its index on its sink are frozen. Absent while none is.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub detached: Vec<DetachedLane>,
    /// Engine errors, ingest and sink.
    pub errors: u64,
    /// The most recent engine error.
    pub last_error: Option<String>,
    /// Per index, the documents that failed to build (a script failed, a row holds
    /// JSON that can't be read, or an `array: true` column held an object),
    /// under either policy. Only indexes with a failure appear.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub script_failures: BTreeMap<String, ScriptFailures>,
    /// What holds the replication slot back the most: the lane with the
    /// oldest outstanding change, or an index whose documents with an older
    /// change are pending and on no lane yet. `None` while nothing is
    /// outstanding.
    pub pinned_by: Option<PinnedBy>,
    /// The memory budget for built documents; `None` when the deployment
    /// counts none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<MemorySnapshot>,
    pub sinks: BTreeMap<String, SinkSnapshot>,
}

/// Build failures on one index since the daemon started: a script's, or an
/// `array: true` column's.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ScriptFailures {
    /// Documents that failed to build (a `stop` index counts each retry).
    pub count: u64,
    /// The most recent one.
    pub last: Option<LastScriptFailure>,
}

/// The most recent build failure on an index.
#[derive(Debug, Clone, Serialize)]
pub struct LastScriptFailure {
    /// The document id.
    pub id: String,
    /// The failing field's path, e.g. `variants[2].grossPrice`.
    pub field: String,
    /// What went wrong, in one line.
    pub message: String,
    /// The line in the field's script, when the failure has a position.
    pub line: Option<usize>,
    /// The column in that line.
    pub column: Option<usize>,
    /// When it happened (RFC 3339, UTC).
    pub at: String,
}

/// A sink's backfill writes in `/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BackfillWritesSnapshot {
    /// Writes at once at most while backfill pages are written; live changes
    /// never take more than `[concurrency] writes` of them.
    pub limit: usize,
    /// `set` (`[concurrency] backfill_writes`), `suggested` (by the sink,
    /// for its destination), `writes` (nothing set, no suggestion: the
    /// live writes), `writes_set` (`[concurrency] writes` was set and this
    /// was not: the same number, whatever the sink suggests; it is still
    /// asked how large a backfill write may be unless that is set too) or
    /// `ordered` (the sink writes one item at a time).
    pub source: &'static str,
    /// How many of them are in use: fewer than `limit` for a while after
    /// the destination answered busy, never fewer than the live writes.
    pub in_use: usize,
}

/// How large one of a sink's backfill writes may be, in `/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BackfillWriteSnapshot {
    /// The bytes of built documents one backfill write holds at most: ready
    /// backfill pages of one index are merged up to it. `null`: a backfill
    /// write is sized as a live one.
    pub bytes: Option<usize>,
    /// `set` (`[concurrency] backfill_write_mib`), `suggested` (by the sink,
    /// for its destination), `batch` (nothing set, no suggestion) or
    /// `ordered` (the sink writes one item at a time).
    pub source: &'static str,
}

/// One sink's slice of the `/status` document.
#[derive(Debug, Clone, Serialize)]
pub struct SinkSnapshot {
    /// Where this sink engine is.
    pub phase: SinkPhase,
    /// Whether the sink is ever backfilled: `false` for a `backfill = false`
    /// sink, which takes live changes only.
    pub backfill: bool,
    /// How many writes the sink runs at once while it writes backfill, and
    /// where the number came from. Absent until the sink's first staging.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backfill_writes: Option<BackfillWritesSnapshot>,
    /// How large one backfill write may be, and where the number came from.
    /// Absent until the sink's first staging.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backfill_write: Option<BackfillWriteSnapshot>,
    pub indexes: BTreeMap<String, IndexState>,
    /// Live changes this sink has landed: each read counts once every lane
    /// of the sink has landed it, or had nothing for it, with every change
    /// read before it.
    pub changes_committed: u64,
    /// Captured minus committed by the slowest sink (per sink: by that sink).
    pub changes_in_flight: u64,
    /// Documents written to this sink.
    pub envelopes_applied: u64,
    /// Batches this sink flushed.
    pub batches: u64,
    /// Documents this sink rejected and its engine skipped.
    pub documents_quarantined: u64,
    /// Duration of the most recent flush, in microseconds.
    pub last_flush_micros: u64,
    /// The source position this sink has applied.
    pub applied_position: Option<String>,
    /// The source position this sink can search.
    pub searchable_position: Option<String>,
    /// Each of this sink's `(index, sink)` lanes, by index: how far it has
    /// applied and can search, and what it holds outstanding. Empty when the
    /// status has no fence.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub lanes: BTreeMap<String, LaneSnapshot>,
    /// The indexes whose lanes are detached: `changes_committed` counts
    /// without them (O21).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub detached_lanes: Vec<String>,
}

/// A lane's rebuild after a detach: the rebuilds its record counts, and the
/// attach attempt it waits for.
type LaneRebuild = (Option<u64>, Option<u64>);

/// A detached lane in `/status`'s top-level list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DetachedLane {
    pub index: String,
    pub sink: String,
}

/// One `(index, sink)` lane in `/status`.
#[derive(Debug, Clone, Serialize)]
pub struct LaneSnapshot {
    /// The source position this lane has applied.
    pub applied_position: Option<String>,
    /// The source position this lane can search.
    pub searchable_position: Option<String>,
    /// Items routed to this lane and not landed yet.
    pub outstanding: usize,
    /// How long the lane's oldest outstanding item has stayed its oldest:
    /// the lane has landed nothing for that long. 0 while nothing is
    /// outstanding; absent when the deployment tracks no stalls.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stall_seconds: Option<f64>,
    /// Bytes of WAL the replication slot holds because of this lane; absent
    /// while nothing is outstanding or before the first lag sample.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wal_behind_bytes: Option<u64>,
    /// How many times this run recorded how far the lane's backfill got, so a
    /// restart resumes after it: rising while a long backfill runs. Absent
    /// while 0.
    #[serde(skip_serializing_if = "is_zero")]
    pub backfill_checkpoints: u64,
    /// Whether the lane is written: `open`, `parked` (a refusal under
    /// `on_error = "stop"`), `blocked` (the index refuses writes for now) or
    /// `restaging` (its target was gone).
    pub health: LaneHealthState,
    /// When it stopped being written (RFC 3339, UTC); absent while open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parked_since: Option<String>,
    /// When its front item is next written alone (RFC 3339, UTC); absent
    /// unless parked or blocked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_probe: Option<String>,
    /// Why it is not written, in the destination's words; absent while open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// A rebuild after a detach is under way (ADR 0012 stage 10): the
    /// rebuilds its record counts as started. Absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rebuilding: Option<u64>,
    /// The lane waits for its attach (a rebuild starting, or a reattach).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub attaching: bool,
    /// The lane is parked on its seed: the new generation is built and the
    /// old one can't leave the aliases. Always written.
    pub seed_blocked: bool,
    /// The changes each reattach accepted as missing (O16), oldest first: a
    /// fence refuses a position inside any of them. Absent while none, and
    /// once a reindex rebuilt the index.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gaps: Vec<LaneGap>,
}

/// The changes a reattach accepted as missing on a lane, in the source's own
/// text: none after `from` and through `to` reached its index. `null` is an
/// end not known.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LaneGap {
    /// Where reads of the index stood at the detach.
    pub from: Option<String>,
    /// Where the lane was attached again.
    pub to: Option<String>,
    /// The end is unknown (a reattach cut short, or an entry that can't be
    /// read): flusso settles it by itself at its next read while it holds
    /// the slot, to where the lane stands, refusing only the past from
    /// there; a detached lane keeps it until it is attached. Meanwhile every
    /// position after `from` is refused. Absent once settled.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub settling: bool,
}

/// The most bytes of an error a per-index `last_error` keeps (slice 8-2):
/// a failure's text can carry a whole document.
pub const INDEX_ERROR_BYTES: usize = 4096;

/// `error` cut to [`INDEX_ERROR_BYTES`] at a char boundary, marked when cut.
fn cut_error(error: &str) -> String {
    if error.len() <= INDEX_ERROR_BYTES {
        return error.to_owned();
    }
    let mut end = INDEX_ERROR_BYTES;
    while !error.is_char_boundary(end) {
        end -= 1;
    }
    format!("{} … (cut)", error.get(..end).unwrap_or_default())
}

fn rfc3339(at: chrono::DateTime<chrono::Utc>) -> String {
    at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// `/status`'s `pinned_by`: a lane, or an index alone (`sink` null) while
/// its pending documents, on no lane yet, are what holds the slot back.
#[derive(Debug, Clone, Serialize)]
pub struct PinnedBy {
    pub index: String,
    pub sink: Option<String>,
}

fn is_zero(count: &u64) -> bool {
    *count == 0
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::time::Duration;

    use engine::IndexStaging;

    use super::*;

    fn parked_until(ahead: Duration) -> engine::LaneHealth {
        let since = tokio::time::Instant::now();
        engine::LaneHealth::Parked {
            reason: engine::ParkReason::Blocked {
                reason: "index write (api)".to_owned(),
            },
            since,
            next_probe: since + ahead,
        }
    }

    fn users() -> IndexName {
        IndexName::try_new("users").unwrap()
    }

    fn orders() -> IndexName {
        IndexName::try_new("orders").unwrap()
    }

    fn sink(name: &str) -> SinkName {
        SinkName::try_new(name).unwrap()
    }

    /// A status over `users` and `orders` into `primary` and `audit`, with
    /// the engine's states and a progress and stalls to read.
    fn ingest_status() -> (Status, Arc<IndexStates>, Arc<Progress>, Arc<Stalls>) {
        let lanes: Vec<stream::LaneKey> = [users(), orders()]
            .into_iter()
            .flat_map(|index| {
                [sink("primary"), sink("audit")]
                    .into_iter()
                    .map(move |sink| stream::LaneKey::new(index.clone(), sink))
            })
            .collect();
        let progress = Arc::new(Progress::new(lanes.clone()));
        let stalls = Arc::new(Stalls::new(lanes));
        let states = Arc::new(IndexStates::new([users(), orders()]));
        let status = Status::new(
            [users(), orders()],
            [sink("primary"), sink("audit")],
            Instant::now(),
        )
        .with_progress(Arc::clone(&progress))
        .with_stalls(Arc::clone(&stalls));
        status.attach_index_states(Arc::clone(&states));
        (status, states, progress, stalls)
    }

    /// A sink says whether it is ever backfilled: `true` unless the
    /// deployment marked it live only.
    #[test]
    fn each_sink_says_whether_it_is_backfilled() {
        let status = Status::new([users()], [sink("primary"), sink("audit")], Instant::now())
            .with_live_only(&[sink("audit")]);
        let json = serde_json::to_value(status.snapshot()).unwrap();
        assert_eq!(
            json["sinks"]["primary"]["backfill"],
            serde_json::json!(true)
        );
        assert_eq!(json["sinks"]["audit"]["backfill"], serde_json::json!(false));
    }

    /// Slice 7: every enabled index has an entry; with nothing happening it
    /// waits on nothing, works, and is neither exempt, held nor walking.
    #[test]
    fn every_index_has_an_ingest_entry_with_nothing_happening() {
        let (status, _, _, _) = ingest_status();
        let snapshot = status.snapshot();
        assert_eq!(
            snapshot.ingest.indexes.keys().collect::<Vec<_>>(),
            ["orders", "users"]
        );
        assert_eq!(
            snapshot.ingest.indexes["users"],
            IndexIngestSnapshot {
                documents_waiting: 0,
                backlog_seconds: 0.0,
                exemption: Exemption::None,
                exemption_since: None,
                working: true,
                held_by: None,
                held_sinks: None,
                held_since: None,
                backfill: None,
                pacing_reader: false,
                state: IngestState::Running,
                down_since: None,
                last_error: IndexErrors::default(),
                restarts: IndexRestarts::default(),
            }
        );
        let json = serde_json::to_value(&snapshot.ingest.indexes["users"]).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "documents_waiting": 0,
                "backlog_seconds": 0.0,
                "state": "running",
                "last_error": {"live": null, "backfill": null},
                "restarts": {"live": 0, "backfill": 0},
                "exemption": "none",
                "working": true,
                "held_by": null,
                "backfill": null,
                "pacing_reader": false,
            })
        );
    }

    /// `documents_waiting` from the progress, `backlog_seconds` from the
    /// stalls' sample: a document waiting since the first sample, sampled
    /// again 42 s later.
    #[test]
    fn documents_waiting_and_the_backlog_age_are_read_per_index() {
        let (status, _, progress, stalls) = ingest_status();
        status.mark_ingest_live();
        progress.mark([(
            source::document::DocumentId {
                index: orders(),
                key: source::RowKey(Vec::new()),
            },
            kernel::Position::new(1),
        )]);
        progress.read_changes(1);
        let start = tokio::time::Instant::now();
        stalls.sample(start, &progress, &NoSource, None);
        stalls.sample(start + Duration::from_secs(42), &progress, &NoSource, None);
        let orders = status.index_ingest(&orders()).unwrap();
        assert_eq!(orders.documents_waiting, 1);
        assert_eq!(orders.backlog_seconds, 42.0, "read 42 s ago, not built");
        assert_eq!(status.index_ingest(&users()).unwrap().documents_waiting, 0);
        status.mark_ingest_failed();
        assert_eq!(
            status
                .index_ingest(&self::orders())
                .unwrap()
                .backlog_seconds,
            0.0,
            "no engine run follows the source: no backlog"
        );
    }

    /// Review round 2 of #454, item 5: a run fails with a change of `orders`
    /// unbuilt; the sampler goes on through the backoff (the old run's pending
    /// is forgotten only once the next run starts reading). When the next run
    /// goes live (`on_live_started` comes before `forget_all`), no backlog
    /// from before it is shown.
    #[test]
    fn a_restarted_run_shows_no_backlog_from_before_it() {
        let (status, _, progress, stalls) = ingest_status();
        status.mark_ingest_live();
        progress.mark([(
            source::document::DocumentId {
                index: orders(),
                key: source::RowKey(Vec::new()),
            },
            kernel::Position::new(1),
        )]);
        progress.read_changes(1);
        let start = tokio::time::Instant::now();
        stalls.sample(start, &progress, &NoSource, None);
        status.mark_ingest_failed();
        stalls.sample(start + Duration::from_secs(90), &progress, &NoSource, None);
        status.mark_ingest_live();
        assert_eq!(
            status.index_ingest(&orders()).unwrap().backlog_seconds,
            0.0,
            "the new run has read nothing yet"
        );
    }

    /// Review of #454, item 1, with one index (the engine keeps no record):
    /// an index works until a lane of it has landed nothing for 5 s, as the
    /// stalls last sampled it.
    #[test]
    fn an_index_whose_lane_lands_nothing_for_five_seconds_does_not_work() {
        let (status, _, progress, stalls) = ingest_status();
        let lane = stream::LaneKey::new(users(), sink("primary"));
        progress.published(
            &lane,
            stream::ItemKey::new(1),
            kernel::Position::new(1),
            kernel::Position::new(1),
        );
        let start = tokio::time::Instant::now();
        stalls.sample(start, &progress, &NoSource, None);
        stalls.sample(start + Duration::from_secs(4), &progress, &NoSource, None);
        assert!(
            status.index_ingest(&users()).unwrap().working,
            "4 s: still working"
        );
        stalls.sample(start + Duration::from_secs(5), &progress, &NoSource, None);
        assert!(
            !status.index_ingest(&users()).unwrap().working,
            "5 s: not working"
        );
        assert!(
            status.index_ingest(&orders()).unwrap().working,
            "another index's lane stalls none of orders'"
        );
    }

    /// An exempt index held by a full lane: its state and since, the lane's
    /// sink, the hold's start, not working; its JSON names them all.
    #[tokio::test(start_paused = true)]
    async fn an_exempt_index_held_by_a_full_lane_is_shown_with_since() {
        let (status, states, _, _) = ingest_status();
        states.set_exemption(&orders(), ExemptionState::Exempt);
        let _full = states.lane_full(&orders(), &sink("audit"));
        let orders = status.index_ingest(&orders()).unwrap();
        assert_eq!(orders.exemption, Exemption::Exempt);
        assert!(orders.exemption_since.is_some());
        assert_eq!(orders.held_by, Some(IndexHold::Lane));
        assert_eq!(orders.held_sinks, Some(vec!["audit".to_owned()]));
        assert!(orders.held_since.is_some());
        assert!(orders.working, "held is information: nothing is stuck");
        let json = serde_json::to_value(&orders).unwrap();
        assert_eq!(json["exemption"], "exempt");
        assert_eq!(json["held_by"], "lane");
        assert_eq!(json["held_sinks"], serde_json::json!(["audit"]));
        states.set_exemption(&self::orders(), ExemptionState::Frozen);
        assert_eq!(
            status.index_ingest(&self::orders()).unwrap().exemption,
            Exemption::Frozen
        );
    }

    /// Held by the budget (no sinks named), and a walk with the sinks it
    /// serves.
    #[tokio::test(start_paused = true)]
    async fn a_budget_hold_and_a_walk_are_shown() {
        let (status, states, _, _) = ingest_status();
        states.budget(&users(), true);
        let _walking = states.walking([(
            users(),
            std::collections::BTreeSet::from([sink("primary"), sink("audit")]),
        )]);
        let users = status.index_ingest(&users()).unwrap();
        assert_eq!(users.held_by, Some(IndexHold::Budget));
        assert_eq!(users.held_sinks, None);
        assert!(
            users.working,
            "held by the budget, its sink acknowledging: working"
        );
        assert_eq!(
            users.backfill,
            Some(BackfillSnapshot {
                state: BackfillState::Walking,
                sinks: Some(vec!["audit".to_owned(), "primary".to_owned()]),
                retry_at: None,
            })
        );
        assert_eq!(
            serde_json::to_value(&users).unwrap()["backfill"],
            serde_json::json!({"state": "walking", "sinks": ["audit", "primary"]})
        );
    }

    /// Slice 8-2 (S1, S2, S5): a failure of `orders`' live work shows it
    /// down, since then, with the error, not working and held by nothing;
    /// `users` runs on. Its restart shows it running again, counted, the
    /// error kept.
    #[test]
    fn a_live_failure_shows_the_index_down_until_it_restarts() {
        use engine::Observer;
        let (status, _, _, _) = ingest_status();
        let status = Arc::new(status);
        let observer = crate::observer::StatusObserver::new(Arc::clone(&status));
        observer.on_index_failed(
            &orders(),
            engine::Work::Live,
            "the build failed",
            Duration::from_secs(2),
        );
        let down = status.index_ingest(&orders()).unwrap();
        assert_eq!(down.state, IngestState::Down);
        assert!(down.down_since.is_some());
        assert!(!down.working, "a down index makes no progress");
        assert_eq!(down.held_by, None, "a down builder holds nothing");
        assert_eq!(
            down.last_error
                .live
                .as_ref()
                .map(|error| error.message.as_str()),
            Some("the build failed")
        );
        assert_eq!(down.last_error.backfill, None);
        let json = serde_json::to_value(&down).unwrap();
        assert_eq!(json["state"], "down");
        assert!(json["down_since"].is_string());
        assert_eq!(json["last_error"]["live"]["message"], "the build failed");
        assert!(json["last_error"]["live"]["at"].is_string());
        assert_eq!(json["last_error"]["backfill"], serde_json::Value::Null);
        assert_eq!(
            status.index_ingest(&users()).unwrap().state,
            IngestState::Running
        );
        observer.on_index_restarted(&orders(), engine::Work::Live);
        let up = status.index_ingest(&orders()).unwrap();
        assert_eq!(up.state, IngestState::Running);
        assert_eq!(up.down_since, None);
        assert!(up.working);
        assert_eq!(
            up.restarts,
            IndexRestarts {
                live: 1,
                backfill: 0
            }
        );
        assert!(up.last_error.live.is_some(), "the last error is kept");
        let json = serde_json::to_value(&up).unwrap();
        assert_eq!(
            json["restarts"],
            serde_json::json!({"live": 1, "backfill": 0})
        );
        assert!(json.get("down_since").is_none());
    }

    /// Slice 8-2 (S3): a walk's failure leaves the index running and
    /// working; its backfill shows retrying, with when, until the retry
    /// starts, which is counted; walking again, it shows walking.
    #[tokio::test(start_paused = true)]
    async fn a_walk_failure_shows_the_backfill_retrying_until_it_walks_again() {
        use engine::Observer;
        let (status, states, _, _) = ingest_status();
        let status = Arc::new(status);
        let observer = crate::observer::StatusObserver::new(Arc::clone(&status));
        observer.on_index_failed(
            &orders(),
            engine::Work::Backfill,
            "the key read failed",
            Duration::from_secs(8),
        );
        let retrying = status.index_ingest(&orders()).unwrap();
        assert_eq!(retrying.state, IngestState::Running);
        assert!(retrying.working);
        assert_eq!(
            retrying.backfill.as_ref().map(|backfill| backfill.state),
            Some(BackfillState::Retrying)
        );
        let json = serde_json::to_value(&retrying).unwrap();
        assert_eq!(json["backfill"]["state"], "retrying");
        assert!(json["backfill"]["retry_at"].is_string());
        assert!(json["backfill"].get("sinks").is_none());
        assert_eq!(
            json["last_error"]["backfill"]["message"],
            "the key read failed"
        );
        assert_eq!(json["last_error"]["live"], serde_json::Value::Null);
        observer.on_index_restarted(&orders(), engine::Work::Backfill);
        let _walking =
            states.walking([(orders(), std::collections::BTreeSet::from([sink("audit")]))]);
        let walking = status.index_ingest(&orders()).unwrap();
        assert_eq!(
            walking.backfill,
            Some(BackfillSnapshot {
                state: BackfillState::Walking,
                sinks: Some(vec!["audit".to_owned()]),
                retry_at: None,
            })
        );
        assert_eq!(
            walking.restarts,
            IndexRestarts {
                live: 0,
                backfill: 1
            }
        );
        drop(_walking);
        assert_eq!(status.index_ingest(&orders()).unwrap().backfill, None);
    }

    /// Slice 8-2 (S4): a whole run failing, starting, or stopping ends
    /// every builder and walk: down and retrying are cleared; the last error
    /// and the restarts are the process's history, kept.
    #[test]
    fn a_run_restart_clears_down_and_retrying_and_keeps_the_history() {
        use engine::Observer;
        for end in 0..3 {
            let (status, _, _, _) = ingest_status();
            let status = Arc::new(status);
            let observer = crate::observer::StatusObserver::new(Arc::clone(&status));
            observer.on_index_failed(
                &orders(),
                engine::Work::Live,
                "live",
                Duration::from_secs(1),
            );
            observer.on_index_failed(
                &users(),
                engine::Work::Backfill,
                "walk",
                Duration::from_secs(1),
            );
            observer.on_index_restarted(&users(), engine::Work::Live);
            match end {
                0 => observer.on_engine_error(&engine::EngineId::Ingest, "the run failed"),
                1 => observer.on_live_started(),
                _ => observer.on_engine_stopped(&engine::EngineId::Ingest),
            }
            let orders = status.index_ingest(&orders()).unwrap();
            let users = status.index_ingest(&users()).unwrap();
            assert_eq!(orders.state, IngestState::Running, "end {end}");
            assert_eq!(users.backfill, None, "end {end}");
            assert!(orders.last_error.live.is_some() && users.last_error.backfill.is_some());
            assert_eq!(users.restarts.live, 1, "end {end}");
        }
    }

    /// B3 (review of #457): a live failure in the middle of a walk keeps
    /// its requests for the restart: its backfill shows `waiting` while the
    /// index is down, and no longer once it restarted. A walk already
    /// waiting to retry stays `retrying`.
    #[tokio::test(start_paused = true)]
    async fn a_walk_cut_by_a_live_failure_shows_waiting_until_the_restart() {
        use engine::Observer;
        let (status, states, _, _) = ingest_status();
        let status = Arc::new(status);
        let observer = crate::observer::StatusObserver::new(Arc::clone(&status));
        let walking =
            states.walking([(orders(), std::collections::BTreeSet::from([sink("audit")]))]);
        observer.on_index_failed(
            &orders(),
            engine::Work::Live,
            "live",
            Duration::from_secs(1),
        );
        drop(walking);
        let down = status.index_ingest(&orders()).unwrap();
        assert_eq!(
            down.backfill,
            Some(BackfillSnapshot {
                state: BackfillState::Waiting,
                sinks: None,
                retry_at: None,
            })
        );
        assert_eq!(
            serde_json::to_value(&down).unwrap()["backfill"],
            serde_json::json!({"state": "waiting"})
        );
        observer.on_index_restarted(&orders(), engine::Work::Live);
        assert_eq!(status.index_ingest(&orders()).unwrap().backfill, None);
        observer.on_index_failed(
            &users(),
            engine::Work::Backfill,
            "walk",
            Duration::from_secs(9),
        );
        observer.on_index_failed(&users(), engine::Work::Live, "live", Duration::from_secs(1));
        assert_eq!(
            status
                .index_ingest(&users())
                .unwrap()
                .backfill
                .map(|backfill| backfill.state),
            Some(BackfillState::Retrying)
        );
    }

    /// B4 (review of #457): a long error is cut, at a char boundary, with a
    /// marker, in the per-index `last_error`.
    #[test]
    fn a_long_index_error_is_cut_at_a_char_boundary() {
        use engine::Observer;
        let (status, _, _, _) = ingest_status();
        let status = Arc::new(status);
        let observer = crate::observer::StatusObserver::new(Arc::clone(&status));
        let long = "é".repeat(10_000);
        observer.on_index_failed(&orders(), engine::Work::Live, &long, Duration::from_secs(1));
        let message = status
            .index_ingest(&orders())
            .unwrap()
            .last_error
            .live
            .unwrap()
            .message;
        assert!(
            message.len() <= INDEX_ERROR_BYTES + 32,
            "{} bytes",
            message.len()
        );
        assert!(
            message.ends_with(" … (cut)"),
            "{}",
            &message[message.len() - 20..]
        );
        assert!(message.starts_with("éé"));
        let short = "the build failed";
        observer.on_index_failed(&orders(), engine::Work::Live, short, Duration::from_secs(1));
        assert_eq!(
            status
                .index_ingest(&orders())
                .unwrap()
                .last_error
                .live
                .unwrap()
                .message,
            short
        );
    }

    /// Review of #456 (final): a live failure and then the walk's, in one
    /// pass (the A2 path). The index is down for the live error, and
    /// `last_error` still names it beside the walk's.
    #[test]
    fn a_down_index_keeps_the_live_error_that_took_it_down() {
        use engine::Observer;
        let (status, _, _, _) = ingest_status();
        let status = Arc::new(status);
        let observer = crate::observer::StatusObserver::new(Arc::clone(&status));
        observer.on_index_failed(
            &orders(),
            engine::Work::Live,
            "the live build failed",
            Duration::from_secs(1),
        );
        observer.on_index_failed(
            &orders(),
            engine::Work::Backfill,
            "the walk's batch failed",
            Duration::from_secs(2),
        );
        let entry = status.index_ingest(&orders()).unwrap();
        assert_eq!(entry.state, IngestState::Down);
        let message = |failure: Option<IndexFailure>| failure.map(|failure| failure.message);
        assert_eq!(
            message(entry.last_error.live),
            Some("the live build failed".to_owned()),
            "down, and its live error is still there"
        );
        assert_eq!(
            message(entry.last_error.backfill),
            Some("the walk's batch failed".to_owned())
        );
    }

    /// An index the status doesn't track (unknown, or disabled) has no entry.
    #[test]
    fn an_unknown_index_has_no_ingest_entry() {
        let (status, _, _, _) = ingest_status();
        assert_eq!(
            status.index_ingest(&IndexName::try_new("items").unwrap()),
            None
        );
    }

    #[derive(Debug)]
    struct NoSource;

    #[async_trait::async_trait]
    impl ChangeCapture for NoSource {
        async fn continuity(&self) -> source::Result<source::cdc::Continuity> {
            Ok(source::cdc::Continuity::Resumed)
        }
        async fn prepare(&self) -> source::Result<()> {
            Ok(())
        }
        async fn live(
            &self,
        ) -> source::Result<
            futures::stream::BoxStream<'static, source::Result<source::cdc::LiveChange>>,
        > {
            Ok(Box::pin(futures::stream::empty()))
        }
        fn confirm(&self, _: source::cdc::Landed) {}
    }

    /// A probe further ahead than a date can say reads as the latest date,
    /// never a panic (a `[backoff]` of 10^16 ms, or of `u64::MAX` ms).
    #[tokio::test(start_paused = true)]
    async fn a_probe_past_every_date_reads_as_the_latest() {
        for ms in [10_000_000_000_000_000, u64::MAX] {
            let view = LaneHealthView::of(&parked_until(Duration::from_millis(ms))).unwrap();
            assert_eq!(
                view.next_probe,
                Some(chrono::DateTime::<chrono::Utc>::MAX_UTC),
                "{ms}"
            );
            assert!(view.since <= chrono::Utc::now());
        }
    }

    /// `/status`, the metric's `why` and the stop message read one name.
    #[test]
    fn a_lane_health_has_one_name_everywhere() {
        for (state, name) in [
            (LaneHealthState::Open, "open"),
            (LaneHealthState::Refused, "refused"),
            (LaneHealthState::Blocked, "blocked"),
            (LaneHealthState::Restaging, "restaging"),
        ] {
            assert_eq!(serde_json::to_value(state).unwrap(), name);
            assert_eq!(state.name(), name);
            let view = LaneHealthView {
                state,
                since: chrono::Utc::now(),
                next_probe: None,
                reason: String::new(),
                seed_blocked: false,
            };
            assert_eq!(view.why(), name);
        }
    }

    /// A lane parked further back than a date can say reads as the earliest.
    #[test]
    fn a_wall_clock_reading_saturates_both_ways() {
        let wall = chrono::Utc::now();
        assert_eq!(
            wall_clock(wall, Duration::MAX, Duration::ZERO),
            chrono::DateTime::<chrono::Utc>::MIN_UTC
        );
        assert_eq!(
            wall_clock(wall, Duration::ZERO, Duration::MAX),
            chrono::DateTime::<chrono::Utc>::MAX_UTC
        );
        assert_eq!(
            wall_clock(wall, Duration::from_secs(4), Duration::ZERO),
            wall - chrono::Duration::seconds(4)
        );
    }

    /// `primary`'s phase and its states of `users` and `orders`.
    fn primary_reads(status: &Status) -> (SinkPhase, IndexState, IndexState) {
        let snapshot = status.snapshot();
        let primary = &snapshot.sinks["primary"];
        (
            primary.phase,
            primary.indexes["users"],
            primary.indexes["orders"],
        )
    }

    fn observed() -> (Arc<Status>, crate::observer::StatusObserver) {
        let status = Arc::new(ingest_status().0);
        let observer = crate::observer::StatusObserver::new(Arc::clone(&status));
        (status, observer)
    }

    /// What a staging of a sink over `users` and `orders` reports.
    fn found(users_found: IndexStaging, orders_found: IndexStaging) -> engine::SinkStaging {
        engine::SinkStaging::of([&users(), &orders()], |index| {
            if index == &users() {
                users_found
            } else {
                orders_found
            }
        })
    }

    fn detached() -> engine::LaneHealth {
        engine::LaneHealth::Detached {
            since: tokio::time::Instant::now(),
            reason: "blocked".to_owned(),
            through: None,
        }
    }

    /// Issue #574: `orders` was seeded by an earlier process and `users`
    /// needs a backfill. `orders` reads `seeded` as soon as the sink has
    /// staged, and the sink is `live` once `users` seeds.
    #[test]
    fn an_index_found_seeded_at_start_reads_seeded_while_another_backfills() {
        use engine::Observer;
        let (status, observer) = observed();
        let primary = sink("primary");
        assert_eq!(
            primary_reads(&status),
            (
                SinkPhase::Starting,
                IndexState::Pending,
                IndexState::Pending
            )
        );
        observer.on_backfill_requested(&primary, &[users()]);
        observer.on_sink_started(
            &primary,
            &found(IndexStaging::Backfilling, IndexStaging::Seeded),
        );
        assert_eq!(
            primary_reads(&status),
            (
                SinkPhase::Backfilling,
                IndexState::Backfilling,
                IndexState::Seeded
            )
        );
        observer.on_index_seeded(&primary, &users());
        assert_eq!(
            primary_reads(&status),
            (SinkPhase::Live, IndexState::Seeded, IndexState::Seeded)
        );
        assert_eq!(
            status.snapshot().sinks["audit"].indexes["orders"],
            IndexState::Pending,
            "a sink that has not staged keeps its indexes pending"
        );
    }

    /// Each outcome a staging reports reads as itself, beside a seeded
    /// index, and only a backfill makes the sink `backfilling`.
    #[test]
    fn each_staging_outcome_reads_as_what_the_sink_found() {
        use engine::Observer;
        let cases = [
            (IndexStaging::Seeded, IndexState::Seeded, SinkPhase::Live),
            (
                IndexStaging::Backfilling,
                IndexState::Backfilling,
                SinkPhase::Backfilling,
            ),
            (
                IndexStaging::Rebuilding,
                IndexState::Rebuilding,
                SinkPhase::Live,
            ),
            (
                IndexStaging::Unseeded,
                IndexState::Unseeded,
                SinkPhase::Live,
            ),
            (
                IndexStaging::LiveOnly,
                IndexState::LiveOnly,
                SinkPhase::Live,
            ),
            (IndexStaging::SetAside, IndexState::Pending, SinkPhase::Live),
            (
                IndexStaging::NotStaged,
                IndexState::Pending,
                SinkPhase::Live,
            ),
        ];
        for (users_found, reads, phase) in cases {
            let (status, observer) = observed();
            observer.on_sink_started(&sink("primary"), &found(users_found, IndexStaging::Seeded));
            assert_eq!(
                primary_reads(&status),
                (phase, reads, IndexState::Seeded),
                "{users_found:?}"
            );
        }
    }

    /// Nothing is concluded from what a staging did not say: an index it
    /// learned nothing of stays `pending`, whatever its siblings read, and
    /// one it found unseeded never reads `seeded`.
    #[test]
    fn an_index_reads_seeded_only_when_the_sink_found_it_seeded() {
        use engine::Observer;
        let (status, observer) = observed();
        let primary = sink("primary");
        observer.on_sink_started(
            &primary,
            &found(IndexStaging::NotStaged, IndexStaging::NotStaged),
        );
        assert_eq!(
            primary_reads(&status),
            (SinkPhase::Live, IndexState::Pending, IndexState::Pending)
        );
        observer.on_sink_started(
            &primary,
            &found(IndexStaging::Unseeded, IndexStaging::Seeded),
        );
        assert_eq!(
            primary_reads(&status),
            (SinkPhase::Live, IndexState::Unseeded, IndexState::Seeded)
        );
        let json = serde_json::to_value(status.snapshot()).unwrap();
        assert_eq!(json["sinks"]["primary"]["indexes"]["users"], "unseeded");
        assert_eq!(json["indexes"]["users"], "unseeded", "{json}");
    }

    #[test]
    fn a_start_with_no_index_seeded_is_live_once_the_last_one_seeds() {
        use engine::Observer;
        let (status, observer) = observed();
        let primary = sink("primary");
        observer.on_backfill_requested(&primary, &[users(), orders()]);
        observer.on_sink_started(
            &primary,
            &found(IndexStaging::Backfilling, IndexStaging::Backfilling),
        );
        assert_eq!(
            primary_reads(&status),
            (
                SinkPhase::Backfilling,
                IndexState::Backfilling,
                IndexState::Backfilling
            )
        );
        observer.on_index_seeded(&primary, &orders());
        assert_eq!(
            primary_reads(&status),
            (
                SinkPhase::Backfilling,
                IndexState::Backfilling,
                IndexState::Seeded
            )
        );
        observer.on_index_seeded(&primary, &users());
        assert_eq!(
            primary_reads(&status),
            (SinkPhase::Live, IndexState::Seeded, IndexState::Seeded)
        );
    }

    /// A sink engine restarted in the middle of a partial backfill stages
    /// again without asking again, and reports the backfill still
    /// outstanding: it reads `backfilling`, the seeded index `seeded`.
    #[test]
    fn a_restaged_sink_keeps_its_outstanding_backfill_and_its_seeded_index() {
        use engine::Observer;
        let (status, observer) = observed();
        let primary = sink("primary");
        let staging = found(IndexStaging::Backfilling, IndexStaging::Seeded);
        observer.on_backfill_requested(&primary, &[users()]);
        observer.on_sink_started(&primary, &staging);
        observer.on_engine_error(&engine::EngineId::Sink(primary.clone()), "flush failed");
        assert_eq!(primary_reads(&status).0, SinkPhase::Failed);
        observer.on_sink_started(&primary, &staging);
        assert_eq!(
            primary_reads(&status),
            (
                SinkPhase::Backfilling,
                IndexState::Backfilling,
                IndexState::Seeded
            )
        );
        observer.on_index_seeded(&primary, &users());
        assert_eq!(
            primary_reads(&status),
            (SinkPhase::Live, IndexState::Seeded, IndexState::Seeded)
        );
    }

    /// A staging under the stop ensures and asks nothing: what each index
    /// read before it stays.
    #[test]
    fn a_staging_that_learned_nothing_keeps_what_each_index_read() {
        use engine::Observer;
        let (status, observer) = observed();
        let primary = sink("primary");
        observer.on_sink_started(
            &primary,
            &found(IndexStaging::Backfilling, IndexStaging::Seeded),
        );
        observer.on_engine_error(&engine::EngineId::Sink(primary.clone()), "flush failed");
        observer.on_sink_started(
            &primary,
            &found(IndexStaging::NotStaged, IndexStaging::NotStaged),
        );
        assert_eq!(
            primary_reads(&status),
            (
                SinkPhase::Backfilling,
                IndexState::Backfilling,
                IndexState::Seeded
            )
        );
    }

    #[test]
    fn a_reindex_of_a_live_sink_backfills_that_index_alone() {
        use engine::Observer;
        let (status, observer) = observed();
        let primary = sink("primary");
        observer.on_sink_started(&primary, &found(IndexStaging::Seeded, IndexStaging::Seeded));
        observer.on_backfill_requested(&primary, &[orders()]);
        assert_eq!(
            primary_reads(&status),
            (
                SinkPhase::Backfilling,
                IndexState::Seeded,
                IndexState::Backfilling
            )
        );
        observer.on_index_seeded(&primary, &orders());
        assert_eq!(
            primary_reads(&status),
            (SinkPhase::Live, IndexState::Seeded, IndexState::Seeded)
        );
    }

    /// An index a staging set aside is `pending` until its lane's own
    /// staging reports what it found, which also moves the sink's phase.
    #[test]
    fn an_index_set_aside_reads_what_its_own_staging_finds() {
        use engine::Observer;
        let (status, observer) = observed();
        let primary = sink("primary");
        observer.on_sink_started(
            &primary,
            &found(IndexStaging::SetAside, IndexStaging::Seeded),
        );
        assert_eq!(
            primary_reads(&status),
            (SinkPhase::Live, IndexState::Pending, IndexState::Seeded)
        );
        observer.on_index_staged(&primary, &users(), IndexStaging::Backfilling);
        assert_eq!(
            primary_reads(&status),
            (
                SinkPhase::Backfilling,
                IndexState::Backfilling,
                IndexState::Seeded
            )
        );
        observer.on_index_seeded(&primary, &users());
        observer.on_index_staged(&primary, &orders(), IndexStaging::Seeded);
        assert_eq!(
            primary_reads(&status),
            (SinkPhase::Live, IndexState::Seeded, IndexState::Seeded)
        );
    }

    /// A detached index reads `detached` from its lane's health, whatever it
    /// read before, and its cut backfill no longer makes the sink
    /// `backfilling`; reattached on a sink that takes no backfill, it reads
    /// `live_only`.
    #[test]
    fn a_detached_index_reads_detached_until_it_is_attached_again() {
        use engine::Observer;
        let (status, observer) = observed();
        let primary = sink("primary");
        let lane = stream::LaneKey::new(users(), primary.clone());
        observer.on_lane_health(&lane, &detached());
        observer.on_sink_started(
            &primary,
            &found(IndexStaging::Detached, IndexStaging::LiveOnly),
        );
        assert_eq!(
            primary_reads(&status),
            (SinkPhase::Live, IndexState::Detached, IndexState::LiveOnly)
        );
        let json = serde_json::to_value(status.snapshot()).unwrap();
        assert_eq!(json["sinks"]["primary"]["indexes"]["users"], "detached");
        assert_eq!(json["sinks"]["primary"]["indexes"]["orders"], "live_only");

        observer.on_lane_health(&lane, &engine::LaneHealth::Open);
        observer.on_index_staged(&primary, &users(), IndexStaging::LiveOnly);
        assert_eq!(
            primary_reads(&status),
            (SinkPhase::Live, IndexState::LiveOnly, IndexState::LiveOnly)
        );

        let orders_lane = stream::LaneKey::new(orders(), primary.clone());
        observer.on_backfill_requested(&primary, &[orders()]);
        assert_eq!(primary_reads(&status).0, SinkPhase::Backfilling);
        observer.on_lane_health(&orders_lane, &detached());
        assert_eq!(
            primary_reads(&status),
            (SinkPhase::Live, IndexState::LiveOnly, IndexState::Detached)
        );
    }

    /// Across sinks an index reads the state that most needs attention:
    /// `seeded` beside a sink that takes no backfill, `unseeded` as soon as
    /// one sink holds it unseeded.
    #[test]
    fn across_sinks_an_index_reads_seeded_only_when_no_sink_says_otherwise() {
        use engine::Observer;
        let (status, observer) = observed();
        observer.on_sink_started(
            &sink("audit"),
            &found(IndexStaging::LiveOnly, IndexStaging::LiveOnly),
        );
        assert_eq!(status.snapshot().indexes["users"], IndexState::Pending);
        observer.on_sink_started(
            &sink("primary"),
            &found(IndexStaging::Seeded, IndexStaging::Unseeded),
        );
        let snapshot = status.snapshot();
        assert_eq!(snapshot.indexes["users"], IndexState::Seeded);
        assert_eq!(snapshot.indexes["orders"], IndexState::Unseeded);
    }

    /// A rebuild left by a start with `--skip-backfill` stays `rebuilding`
    /// beside a seeded index, and neither holds the other index's state.
    #[test]
    fn a_rebuild_found_at_start_stays_rebuilding_beside_a_seeded_index() {
        use engine::Observer;
        let (status, observer) = observed();
        let primary = sink("primary");
        observer.on_index_writes_unseen(&primary, &users());
        observer.on_sink_started(
            &primary,
            &found(IndexStaging::Rebuilding, IndexStaging::Seeded),
        );
        assert_eq!(
            primary_reads(&status),
            (SinkPhase::Live, IndexState::Rebuilding, IndexState::Seeded)
        );
    }
    fn restaging() -> engine::LaneHealth {
        engine::LaneHealth::Restaging {
            since: tokio::time::Instant::now(),
            reason: "the index is gone".to_owned(),
        }
    }

    /// The review of #575, 1: a disabled index is no sink's. It reads
    /// `disabled`, a fact of the config, in the deployment's `indexes` and
    /// has no entry in a sink's, where nothing would ever report it.
    #[test]
    fn a_disabled_index_reads_disabled_and_no_sink_tracks_it() {
        use engine::Observer;
        let archive = IndexName::try_new("archive").unwrap();
        let status = Arc::new(
            Status::new(
                [archive.clone(), orders(), users()],
                [sink("primary")],
                Instant::now(),
            )
            .with_ingest_indexes([orders(), users()]),
        );
        let observer = crate::observer::StatusObserver::new(Arc::clone(&status));
        let before = status.snapshot();
        assert_eq!(before.indexes["archive"], IndexState::Disabled);
        assert_eq!(before.indexes["users"], IndexState::Pending);
        assert!(!before.sinks["primary"].indexes.contains_key("archive"));

        observer.on_sink_started(
            &sink("primary"),
            &found(IndexStaging::Seeded, IndexStaging::Seeded),
        );
        observer.on_index_seeded(&sink("primary"), &archive);
        observer.on_backfill_requested(&sink("primary"), std::slice::from_ref(&archive));
        let after = status.snapshot();
        assert_eq!(after.sinks["primary"].phase, SinkPhase::Live);
        assert!(
            !after.sinks["primary"]
                .indexes
                .values()
                .any(|state| *state == IndexState::Pending),
            "a staged sink holds no index nobody reported: {:?}",
            after.sinks["primary"].indexes
        );
        assert!(!after.sinks["primary"].indexes.contains_key("archive"));
        let json = serde_json::to_value(after).unwrap();
        assert_eq!(json["indexes"]["archive"], "disabled");
        assert_eq!(json["indexes"]["users"], "seeded");
    }

    /// The review of #575, 2: a lane staged again on its own (its target
    /// went missing mid-run) says nothing of its index until that staging
    /// reports. A backfill it cut no longer reads `backfilling`, nor holds
    /// the sink's phase; a seeded index whose target is gone no longer reads
    /// `seeded`.
    #[test]
    fn an_index_whose_lane_is_staged_again_reads_pending_until_that_staging_reports() {
        use engine::Observer;
        let (status, observer) = observed();
        let primary = sink("primary");
        observer.on_sink_started(
            &primary,
            &found(IndexStaging::Backfilling, IndexStaging::Seeded),
        );
        assert_eq!(primary_reads(&status).0, SinkPhase::Backfilling);

        let users_lane = stream::LaneKey::new(users(), primary.clone());
        observer.on_lane_health(&users_lane, &restaging());
        assert_eq!(
            primary_reads(&status),
            (SinkPhase::Live, IndexState::Pending, IndexState::Seeded)
        );
        observer.on_lane_health(&users_lane, &engine::LaneHealth::Open);
        assert_eq!(
            primary_reads(&status),
            (SinkPhase::Live, IndexState::Pending, IndexState::Seeded),
            "a lane that opened without a report tells nothing of its index"
        );
        observer.on_backfill_requested(&primary, &[users()]);
        observer.on_index_staged(&primary, &users(), IndexStaging::Backfilling);
        assert_eq!(
            primary_reads(&status),
            (
                SinkPhase::Backfilling,
                IndexState::Backfilling,
                IndexState::Seeded
            )
        );

        let orders_lane = stream::LaneKey::new(orders(), primary.clone());
        observer.on_lane_health(&orders_lane, &restaging());
        assert_eq!(primary_reads(&status).2, IndexState::Pending);
        observer.on_index_staged(&primary, &orders(), IndexStaging::Seeded);
        assert_eq!(primary_reads(&status).2, IndexState::Seeded);

        observer.on_index_writes_unseen(&primary, &orders());
        observer.on_lane_health(&orders_lane, &restaging());
        assert_eq!(
            primary_reads(&status).2,
            IndexState::Rebuilding,
            "the engine says where a rebuild ends, a lane staged again does not"
        );
    }

    /// The review of #575, 4: nothing is remembered to show later. A staging
    /// that finds a rebuild where a backfill was shown reads `rebuilding`,
    /// and the rebuild put back reads `pending` with the sink `live`, never
    /// the `backfilling` the staging said is no longer asked.
    #[test]
    fn a_rebuild_put_back_never_reads_a_state_shown_before_it() {
        use engine::Observer;
        let (status, observer) = observed();
        let primary = sink("primary");
        observer.on_sink_started(
            &primary,
            &found(IndexStaging::Backfilling, IndexStaging::Seeded),
        );
        observer.on_sink_started(
            &primary,
            &found(IndexStaging::Rebuilding, IndexStaging::Seeded),
        );
        assert_eq!(
            primary_reads(&status),
            (SinkPhase::Live, IndexState::Rebuilding, IndexState::Seeded)
        );
        observer.on_index_writes_seen(&primary, &users());
        assert_eq!(
            primary_reads(&status),
            (SinkPhase::Live, IndexState::Pending, IndexState::Seeded)
        );
        observer.on_lane_health(&stream::LaneKey::new(users(), primary.clone()), &detached());
        assert_eq!(primary_reads(&status).1, IndexState::Detached);
    }

    /// The second review of #575, 2: a staging that sets an index aside
    /// learned nothing of it, exactly as its lane's `restaging` report says.
    /// It reads `pending`, and a rebuild the engine reported under way stays
    /// `rebuilding`, whichever of the two reports comes.
    #[test]
    fn an_index_set_aside_reads_as_its_restaging_lane_does() {
        use engine::Observer;
        let (status, observer) = observed();
        let primary = sink("primary");
        observer.on_sink_started(&primary, &found(IndexStaging::Seeded, IndexStaging::Seeded));
        observer.on_sink_started(
            &primary,
            &found(IndexStaging::SetAside, IndexStaging::Seeded),
        );
        assert_eq!(primary_reads(&status).1, IndexState::Pending);

        observer.on_index_writes_unseen(&primary, &users());
        observer.on_lane_health(
            &stream::LaneKey::new(users(), primary.clone()),
            &restaging(),
        );
        assert_eq!(primary_reads(&status).1, IndexState::Rebuilding);
        observer.on_sink_started(
            &primary,
            &found(IndexStaging::SetAside, IndexStaging::Seeded),
        );
        assert_eq!(primary_reads(&status).1, IndexState::Rebuilding);
    }

    /// A backfill asked while the sink still stages changes the index, not
    /// the sink's phase: the sink follows its lanes only once it has staged.
    #[test]
    fn a_backfill_asked_during_a_staging_does_not_start_the_sink() {
        use engine::Observer;
        let (status, observer) = observed();
        let primary = sink("primary");
        observer.on_backfill_requested(&primary, &[users()]);
        assert_eq!(
            primary_reads(&status),
            (
                SinkPhase::Starting,
                IndexState::Backfilling,
                IndexState::Pending
            )
        );
        observer.on_sink_started(
            &primary,
            &found(IndexStaging::Backfilling, IndexStaging::Seeded),
        );
        assert_eq!(primary_reads(&status).0, SinkPhase::Backfilling);
        observer.on_engine_error(&engine::EngineId::Sink(primary.clone()), "down");
        observer.on_index_seeded(&primary, &users());
        assert_eq!(
            primary_reads(&status).0,
            SinkPhase::Failed,
            "a seed reported by a failed sink does not start it"
        );
    }
}
