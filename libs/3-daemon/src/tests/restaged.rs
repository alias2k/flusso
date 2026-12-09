//! An index whose target goes missing mid-run is staged again on its own
//! (issue #574, the second review of #575): from the lane's `restaging`
//! report until that staging reports, `/status` reads the index `pending`,
//! never what an earlier staging found of it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use kernel::{Envelope, IndexMapping, IndexName};
use sink::{Sink, SinkOptions, WriteReport};

use super::partly_seeded::{TwoIndexes, orders};
use super::{
    ScriptedSource, backendless_config, backends_with, primary, row_event, users, wait_until,
};
use crate::Daemon;
use crate::status::{IndexState, LaneHealthState, SinkPhase};

/// Both indexes were seeded by an earlier process. The first live write to
/// `users` finds its target gone; staging it again and seeding it each wait
/// until the test lets them through.
#[derive(Debug, Default)]
struct Vanishing {
    gone: AtomicBool,
    reseeded: AtomicBool,
    ensure: tokio::sync::Notify,
    seed: tokio::sync::Notify,
}

#[async_trait]
impl Sink for Vanishing {
    async fn ensure_index(&self, mapping: &IndexMapping) -> sink::Result<sink::Ensured> {
        if mapping.index == users() && self.gone.load(Ordering::SeqCst) {
            self.ensure.notified().await;
            return Ok(sink::Ensured::created(None));
        }
        Ok(sink::Ensured::default())
    }
    async fn write(&self, envelopes: &[Envelope], _: bool) -> sink::Result<WriteReport> {
        let to_users = envelopes.iter().any(|envelope| envelope.index == users());
        if to_users && !self.gone.swap(true, Ordering::SeqCst) {
            return Ok(WriteReport::clean().missing_target(users(), "the index is gone"));
        }
        Ok(WriteReport::clean())
    }
    async fn is_seeded(&self, index: &IndexName) -> sink::Result<bool> {
        Ok(*index == orders()
            || !self.gone.load(Ordering::SeqCst)
            || self.reseeded.load(Ordering::SeqCst))
    }
    async fn mark_seeded(&self, _: &IndexName) -> sink::Result<()> {
        self.seed.notified().await;
        self.reseeded.store(true, Ordering::SeqCst);
        Ok(())
    }
    async fn reindex(&self, _: &IndexMapping) -> sink::Result<()> {
        Ok(())
    }
}

/// What `/status` reads of `primary`: its phase, the health of the `users`
/// lane, and `users` and `orders` on the sink.
fn reads(status: &crate::Status) -> (SinkPhase, LaneHealthState, IndexState, IndexState) {
    let snapshot = status.snapshot();
    let primary = &snapshot.sinks["primary"];
    (
        primary.phase,
        primary.lanes["users"].health,
        primary.indexes["users"],
        primary.indexes["orders"],
    )
}

#[tokio::test]
async fn an_index_whose_target_goes_missing_reads_pending_until_it_is_staged_again() {
    let sink = Arc::new(Vanishing::default());
    let mut config = backendless_config();
    let users_index = config.indexes[&users()].clone();
    config.indexes.insert(orders(), users_index);
    let (source, end) = ScriptedSource::new(vec![row_event(false, 1)]).held_open();
    let backends = backends_with(
        Arc::new(source),
        Arc::new(TwoIndexes::default()),
        vec![(
            primary(),
            Arc::clone(&sink) as Arc<dyn Sink>,
            SinkOptions::default(),
        )],
    );
    let running = Daemon::new(config, backends).start().await.unwrap();
    let status = running.status();
    let run = tokio::spawn(running.run(std::future::pending::<()>()));

    wait_until("the users lane to be staged again", || {
        reads(&status).1 == LaneHealthState::Restaging
    })
    .await;
    assert_eq!(
        reads(&status),
        (
            SinkPhase::Live,
            LaneHealthState::Restaging,
            IndexState::Pending,
            IndexState::Seeded
        ),
        "while its lane is staged again nothing is known of users"
    );
    assert!(
        status.is_ready(),
        "a sink with no backfill in flight is ready"
    );

    sink.ensure.notify_one();
    wait_until("the backfill of users to be asked", || {
        reads(&status).2 == IndexState::Backfilling
    })
    .await;
    wait_until("the users lane to open", || {
        reads(&status).1 == LaneHealthState::Open
    })
    .await;
    assert_eq!(
        reads(&status),
        (
            SinkPhase::Backfilling,
            LaneHealthState::Open,
            IndexState::Backfilling,
            IndexState::Seeded
        ),
        "its own staging found it unseeded and asked its backfill"
    );

    sink.seed.notify_one();
    wait_until("users to be seeded", || {
        reads(&status).2 == IndexState::Seeded
    })
    .await;
    assert_eq!(
        reads(&status),
        (
            SinkPhase::Live,
            LaneHealthState::Open,
            IndexState::Seeded,
            IndexState::Seeded
        )
    );

    drop(end);
    run.await.unwrap().unwrap();
}
