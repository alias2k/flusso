//! A start where some indexes are seeded and others need a backfill (issue
//! #574): `/status` reads an index found seeded as `seeded`, never `pending`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use kernel::{Envelope, IndexMapping, IndexName, TableName};
use sink::{Sink, SinkOptions, WriteReport};
use source::document::{Document, DocumentBuilder, DocumentId};
use source::{RowImage, RowKey};

use super::{
    ScriptedDocuments, ScriptedSource, backendless_config, backends_with, primary, users,
    wait_until,
};
use crate::Daemon;
use crate::status::{IndexState, Phase, SinkPhase};

pub(super) fn orders() -> IndexName {
    IndexName::try_new("orders").unwrap()
}

/// `ScriptedDocuments` over two indexes: `users` and `orders`.
#[derive(Debug, Default)]
pub(super) struct TwoIndexes {
    inner: ScriptedDocuments,
}

#[async_trait]
impl DocumentBuilder for TwoIndexes {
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
        vec![users(), orders()]
    }
    async fn last_key(&self, index: &IndexName) -> source::Result<Option<RowKey>> {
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
        Ok([users(), orders()]
            .into_iter()
            .map(|index| IndexMapping {
                index,
                hash: kernel::ContentHash::new(1),
                fields: Vec::new(),
            })
            .collect())
    }
}

/// `orders` was seeded by an earlier process; `users` is new, and its seed
/// waits until the test lets it through.
#[derive(Debug, Default)]
struct PartlySeeded {
    users_seeded: AtomicBool,
    seed: tokio::sync::Notify,
    marked: Mutex<Vec<String>>,
    written: Mutex<Vec<String>>,
}

#[async_trait]
impl Sink for PartlySeeded {
    async fn ensure_index(&self, _: &IndexMapping) -> sink::Result<sink::Ensured> {
        Ok(sink::Ensured::default())
    }
    async fn write(&self, envelopes: &[Envelope], _: bool) -> sink::Result<WriteReport> {
        for envelope in envelopes {
            self.written.lock().unwrap().push(format!(
                "{} {}",
                envelope.index.as_ref(),
                envelope.id
            ));
        }
        Ok(WriteReport::clean())
    }
    async fn is_seeded(&self, index: &IndexName) -> sink::Result<bool> {
        Ok(*index == orders() || self.users_seeded.load(Ordering::SeqCst))
    }
    async fn mark_seeded(&self, index: &IndexName) -> sink::Result<()> {
        self.seed.notified().await;
        self.marked.lock().unwrap().push(index.as_ref().to_owned());
        self.users_seeded.store(true, Ordering::SeqCst);
        Ok(())
    }
    async fn reindex(&self, _: &IndexMapping) -> sink::Result<()> {
        Ok(())
    }
}

/// What `/status` reads of `primary`: the deployment's phase, the sink's,
/// and `orders` and `users` on the sink.
fn reads(status: &crate::Status) -> (Phase, SinkPhase, IndexState, IndexState) {
    let snapshot = status.snapshot();
    let primary = &snapshot.sinks["primary"];
    (
        snapshot.phase,
        primary.phase,
        primary.indexes["orders"],
        primary.indexes["users"],
    )
}

#[tokio::test]
async fn an_index_found_seeded_at_start_reads_seeded_beside_a_backfilled_one() {
    let sink = Arc::new(PartlySeeded::default());
    let mut config = backendless_config();
    let users_index = config.indexes[&users()].clone();
    config.indexes.insert(orders(), users_index.clone());
    let mut archive = users_index;
    archive.enabled = false;
    config
        .indexes
        .insert(IndexName::try_new("archive").unwrap(), archive);
    let (source, end) = ScriptedSource::new(Vec::new()).held_open();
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

    wait_until("the backfill of users to be written", || {
        sink.written.lock().unwrap().len() == 2 && status.is_ready()
    })
    .await;
    assert_eq!(
        reads(&status),
        (
            Phase::Backfilling,
            SinkPhase::Backfilling,
            IndexState::Seeded,
            IndexState::Backfilling
        ),
        "while users backfills, orders reads what the sink found of it"
    );
    let during = status.snapshot();
    assert_eq!(during.indexes["orders"], IndexState::Seeded);
    assert_eq!(during.indexes["users"], IndexState::Backfilling);

    sink.seed.notify_one();
    wait_until("users to be seeded", || {
        sink.marked.lock().unwrap().len() == 1
            && status.snapshot().sinks["primary"].phase == SinkPhase::Live
    })
    .await;
    assert_eq!(
        reads(&status),
        (
            Phase::Live,
            SinkPhase::Live,
            IndexState::Seeded,
            IndexState::Seeded
        ),
        "the sink and the deployment are live once the one backfill seeds"
    );
    let live = status.snapshot();
    assert_eq!(live.indexes["orders"], IndexState::Seeded);
    assert_eq!(live.indexes["users"], IndexState::Seeded);
    assert_eq!(
        live.indexes["archive"],
        IndexState::Disabled,
        "a disabled index reads disabled, the config's own word"
    );
    assert!(
        !live.sinks["primary"].indexes.contains_key("archive")
            && !live.sinks["primary"]
                .indexes
                .values()
                .any(|state| *state == IndexState::Pending),
        "a staged sink lists the indexes it maintains, none of them pending: {:?}",
        live.sinks["primary"].indexes
    );

    drop(end);
    run.await.unwrap().unwrap();
    assert_eq!(
        *sink.marked.lock().unwrap(),
        vec!["users".to_owned()],
        "only users is seeded by this process"
    );
    assert_eq!(
        *sink.written.lock().unwrap(),
        vec!["users 10".to_owned(), "users 11".to_owned()],
        "only users is backfilled"
    );
    assert_eq!(reads(&status).2, IndexState::Seeded);
    assert_eq!(reads(&status).3, IndexState::Seeded);
}
