//! A start where some indexes are seeded and others need a backfill (issue
//! #574): `/status` reads an index found seeded as `seeded`, never `pending`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use kernel::{Envelope, IndexMapping, IndexName, TableName};
use sink::{Sink, SinkOptions, WriteReport};
use source::document::{Document, DocumentBuilder, DocumentId};
use source::{RowImage, RowKey};

use super::{ScriptedDocuments, ScriptedSource, backendless_config, backends_with, primary, users};
use crate::Daemon;
use crate::status::IndexState;

fn orders() -> IndexName {
    IndexName::try_new("orders").unwrap()
}

/// `ScriptedDocuments` over two indexes: `users` and `orders`.
#[derive(Debug, Default)]
struct TwoIndexes {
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
    ) -> source::Result<Vec<RowKey>> {
        self.inner.keys(index, after, through, limit).await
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

/// `orders` was seeded by an earlier process; `users` is new.
#[derive(Debug, Default)]
struct PartlySeeded {
    users_seeded: AtomicBool,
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
        self.marked.lock().unwrap().push(index.as_ref().to_owned());
        self.users_seeded.store(true, Ordering::SeqCst);
        Ok(())
    }
    async fn reindex(&self, _: &IndexMapping) -> sink::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn an_index_found_seeded_at_start_reads_seeded_beside_a_backfilled_one() {
    let sink = Arc::new(PartlySeeded::default());
    let mut config = backendless_config();
    let users_index = config.indexes[&users()].clone();
    config.indexes.insert(orders(), users_index);
    let backends = backends_with(
        Arc::new(ScriptedSource::new(Vec::new())),
        Arc::new(TwoIndexes::default()),
        vec![(
            primary(),
            Arc::clone(&sink) as Arc<dyn Sink>,
            SinkOptions::default(),
        )],
    );
    let running = Daemon::new(config, backends).start().await.unwrap();
    let status = running.status();
    running.run(std::future::pending::<()>()).await.unwrap();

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
    let snapshot = status.snapshot();
    let indexes = &snapshot.sinks["primary"].indexes;
    assert_eq!(
        indexes.get("orders"),
        Some(&IndexState::Seeded),
        "orders was seeded before this process started: {indexes:?}"
    );
    assert_eq!(indexes.get("users"), Some(&IndexState::Seeded));
}
