//! The [`Observer`] that keeps a [`Status`] current: the daemon's own view of
//! every engine event, serialized by the binary at `/status`.

use std::sync::Arc;

use std::time::Duration;

use engine::{BuildStats, CommitStats, EngineId, Observer, Work};
use kernel::{IndexName, SinkName};
use source::document::BuildFailure;

use crate::status::Status;

/// Updates a shared [`Status`] from the engines' events.
#[derive(Debug)]
pub struct StatusObserver {
    status: Arc<Status>,
}

impl StatusObserver {
    pub fn new(status: Arc<Status>) -> Self {
        Self { status }
    }
}

impl Observer for StatusObserver {
    fn on_live_started(&self) {
        self.status.mark_ingest_live();
    }

    fn on_change_captured(&self) {
        self.status.record_capture();
    }

    fn on_batch_built(&self, stats: BuildStats) {
        self.status.record_build(stats.documents as u64);
    }

    fn on_backfill_requested(&self, sink: &SinkName, indexes: &[IndexName]) {
        self.status.mark_backfilling(sink, indexes);
    }

    fn on_index_writes_unseen(&self, sink: &SinkName, index: &IndexName) {
        self.status.mark_rebuilding(sink, index);
    }

    fn on_index_writes_seen(&self, sink: &SinkName, index: &IndexName) {
        self.status.rebuilding_over(sink, index);
    }

    fn on_index_seeded(&self, sink: &SinkName, index: &IndexName) {
        self.status.mark_seeded(sink, index);
        self.status
            .set_lane_gaps(&stream::LaneKey::new(index.clone(), sink.clone()), &[]);
    }

    fn on_walk_recorded(&self, lane: &stream::LaneKey) {
        self.status.walk_recorded(&lane.sink, &lane.index);
    }

    fn on_sink_started(&self, sink: &SinkName, staging: &engine::SinkStaging) {
        self.status.mark_sink_started(sink, staging);
    }

    fn on_backfill_writes(&self, sink: &SinkName, writes: engine::BackfillWrites) {
        self.status.set_backfill_writes(sink, writes);
    }

    fn on_backfill_bulk(&self, sink: &SinkName, bulk: engine::BackfillBulk) {
        self.status.set_backfill_write(sink, bulk);
    }

    fn on_index_staged(&self, sink: &SinkName, index: &IndexName, found: engine::IndexStaging) {
        self.status.mark_index_staged(sink, index, found);
    }

    fn on_batch_committed(&self, sink: &SinkName, stats: CommitStats) {
        self.status
            .record_commit(sink, stats.envelopes as u64, stats.flush.as_micros() as u64);
    }

    fn on_document_quarantined(&self, sink: &SinkName, _index: &str, _id: &str, _reason: &str) {
        self.status.record_quarantine(sink);
    }

    fn on_document_failed(
        &self,
        index: &IndexName,
        id: &str,
        failure: &BuildFailure,
        _policy: engine::FailurePolicy,
    ) {
        self.status.record_script_failure(index, id, failure);
    }

    fn on_slot_lag(&self, bytes: u64) {
        self.status.record_lag(bytes);
    }

    fn on_lane_health(&self, lane: &stream::LaneKey, health: &engine::LaneHealth) {
        self.status.set_lane_health(lane, health);
    }

    fn on_lane_gaps(&self, lane: &stream::LaneKey, gaps: &[sink::Gap]) {
        self.status.set_lane_gaps(lane, gaps);
    }

    fn on_lane_rebuild(
        &self,
        lane: &stream::LaneKey,
        rebuilding: Option<u64>,
        attaching: Option<u64>,
    ) {
        self.status.set_lane_rebuild(lane, rebuilding, attaching);
    }

    fn on_engine_error(&self, engine: &EngineId, error: &str) {
        self.status.record_error(error);
        match engine {
            EngineId::Ingest => self.status.mark_ingest_failed(),
            EngineId::Sink(sink) => self.status.mark_sink_failed(sink),
        }
    }

    fn on_index_failed(&self, index: &IndexName, kind: Work, error: &str, retry_in: Duration) {
        self.status.index_failed(index, kind, error, retry_in);
    }

    fn on_index_restarted(&self, index: &IndexName, kind: Work) {
        self.status.index_restarted(index, kind);
    }

    fn on_engine_stopped(&self, engine: &EngineId) {
        match engine {
            EngineId::Ingest => self.status.mark_ingest_stopped(),
            EngineId::Sink(sink) => self.status.mark_sink_stopped(sink),
        }
    }
}
