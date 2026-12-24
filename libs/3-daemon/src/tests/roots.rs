//! Fences while a root table's change is resolved in two steps (issue
//! #547): the changed row's own document is written before the indexes
//! that embed the row are looked up, and only a fence on the row's own
//! index may pass on that.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use kernel::{ColumnName, DatabaseSchema, IndexMapping, IndexName, Position, TableName};
use sink::{Sink, SinkOptions};
use source::document::{Document, DocumentBuilder, DocumentId, ResolveScope};
use source::{RowImage, RowKey};
use tokio::sync::Semaphore;

use super::lanes::Placed;
use super::{
    FedSource, RecordingSink, ScriptedSource, backendless_config, backends_with, row_event, users,
};
use crate::{Daemon, FenceLevel, FenceOutcome, FenceRequest};

fn orders() -> IndexName {
    IndexName::try_new("orders").unwrap()
}

/// A change to `users` row `k` is the `users` document `k` and, embedded,
/// the `orders` document `k`. The lookup of the embedding index waits for a
/// permit.
#[derive(Debug)]
struct Embedded {
    lookups: Semaphore,
}

impl Embedded {
    fn document(index: IndexName, key: &RowKey) -> DocumentId {
        DocumentId {
            index,
            key: key.clone(),
        }
    }
}

#[async_trait]
impl DocumentBuilder for Embedded {
    async fn resolve(
        &self,
        _: &TableName,
        key: &RowKey,
        _: Option<&RowImage>,
        _: Option<&RowImage>,
    ) -> source::Result<Vec<DocumentId>> {
        Ok(vec![
            Self::document(orders(), key),
            Self::document(users(), key),
        ])
    }

    async fn resolve_scope(
        &self,
        scope: ResolveScope,
        _: &TableName,
        key: &RowKey,
        _: Option<&RowImage>,
        _: Option<&RowImage>,
    ) -> source::Result<Vec<DocumentId>> {
        match scope {
            ResolveScope::Roots => Ok(vec![Self::document(users(), key)]),
            ResolveScope::Rest => {
                self.lookups
                    .acquire()
                    .await
                    .map_err(|_| source::SourceError::Connection("closed".to_owned()))?
                    .forget();
                Ok(vec![Self::document(orders(), key)])
            }
        }
    }

    async fn build(&self, id: &DocumentId) -> source::Result<Document> {
        Ok(Document::Upsert {
            id: id.clone(),
            body: kernel::GenericValue::Map(Default::default()),
        })
    }

    fn backfill_indexes(&self) -> Vec<IndexName> {
        vec![orders(), users()]
    }

    fn root_tables(&self) -> Vec<(IndexName, TableName)> {
        [orders(), users()]
            .into_iter()
            .map(|index| {
                let table = TableName::try_new(index.as_ref()).unwrap();
                (index, table)
            })
            .collect()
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
        Ok([orders(), users()]
            .into_iter()
            .map(|index| IndexMapping {
                index,
                hash: kernel::ContentHash::new(1),
                fields: Vec::new(),
            })
            .collect())
    }
}

/// An earlier change is searchable everywhere; then two `users` rows change
/// and the lookups for `orders` are held. A fence on `users` passes the new
/// changes at both levels. A fence on `orders`, and one on every index,
/// stay at the earlier change, and nothing past it is confirmed, until the
/// lookups answer and `orders` holds the changes too.
#[tokio::test]
async fn only_a_fence_on_the_changed_rows_own_index_passes_before_the_rest_is_looked_up() {
    let source = ScriptedSource::new(Vec::new());
    let confirmed = Arc::clone(&source.confirmed);
    let (capture, feed) = FedSource::new(Placed(source));
    let documents = Arc::new(Embedded {
        lookups: Semaphore::new(1),
    });
    let sink = Arc::new(RecordingSink::seeded());
    let backends = backends_with(
        Arc::new(capture),
        Arc::clone(&documents) as Arc<dyn DocumentBuilder>,
        vec![(
            super::primary(),
            sink as Arc<dyn Sink>,
            SinkOptions::default(),
        )],
    );
    let mut config = backendless_config();
    let mut embedding = config.indexes[&users()].clone();
    embedding.schema = kernel::IndexSchema {
        version: 1,
        table: TableName::try_new("orders").unwrap(),
        db_schema: DatabaseSchema::try_new("public").unwrap(),
        primary_key: Some(ColumnName::try_new("id").unwrap()),
        doc_id: None,
        soft_delete: None,
        filters: None,
        fields: Vec::new(),
    };
    config.indexes.insert(orders(), embedding);
    let running = Daemon::new(config, backends).start().await.unwrap();
    let fence = running.fence();
    let run = tokio::spawn(running.run(std::future::pending::<()>()));
    let wait = |position: u64, level: FenceLevel, indexes: Vec<IndexName>, timeout: u64| {
        let fence = fence.clone();
        async move {
            fence
                .wait(&FenceRequest {
                    position: position.to_string(),
                    level,
                    sink: Some(super::primary()),
                    indexes,
                    timeout: Duration::from_millis(timeout),
                })
                .await
        }
    };
    let levels = [FenceLevel::Applied, FenceLevel::Searchable];

    feed.send(row_event(false, 1)).await.unwrap();
    for level in levels {
        let outcome = wait(1, level, Vec::new(), 5_000).await;
        assert!(
            matches!(outcome, Ok(FenceOutcome::Reached { .. })),
            "the first change everywhere, {level:?}: {outcome:?}"
        );
    }

    feed.send(row_event(false, 2)).await.unwrap();
    feed.send(row_event(false, 3)).await.unwrap();
    for level in levels {
        let outcome = wait(3, level, vec![users()], 5_000).await;
        assert!(
            matches!(outcome, Ok(FenceOutcome::Reached { .. })),
            "the rows' own index holds them, {level:?}: {outcome:?}"
        );
        for indexes in [vec![orders()], Vec::new(), vec![orders(), users()]] {
            for position in [2, 3] {
                let outcome = wait(position, level, indexes.clone(), 300).await;
                assert_eq!(
                    outcome.as_ref().ok(),
                    Some(&FenceOutcome::TimedOut {
                        position: "1".to_owned()
                    }),
                    "a {level:?} fence on {indexes:?} for {position} passed changes \
                     orders was never looked up for: {outcome:?}"
                );
            }
        }
    }
    assert_eq!(
        *confirmed.lock().unwrap(),
        [Position::new(0)],
        "nothing past the earlier change is confirmed"
    );

    documents.lookups.add_permits(2);
    for level in levels {
        let outcome = wait(3, level, Vec::new(), 5_000).await;
        assert!(
            matches!(outcome, Ok(FenceOutcome::Reached { .. })),
            "everywhere once looked up, {level:?}: {outcome:?}"
        );
    }
    super::wait_until("the last change to be confirmed", || {
        confirmed.lock().unwrap().last() == Some(&Position::new(2))
    })
    .await;
    run.abort();
}
