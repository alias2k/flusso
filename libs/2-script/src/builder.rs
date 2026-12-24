//! [`ScriptedBuilder`]: any [`DocumentBuilder`] with the deployment's scripts run over what it
//! builds.
//!
//! It sits between the source's builder and the engine, so every document is finished once,
//! before it is published to any sink. Resolution and everything else pass straight through: a
//! script reads only the built document, so it adds no dependency on any table.
//!
//! A script that fails turns the upsert into [`Document::Failed`]; the engine's failure policy
//! for the index decides what happens next. A tombstone is passed through untouched.
//!
//! ```
//! use std::sync::Arc;
//! use script::{ScriptedBuilder, Scripts};
//! use source::document::DocumentBuilder;
//!
//! fn wrap(inner: Arc<dyn DocumentBuilder>, scripts: Scripts) -> Arc<dyn DocumentBuilder> {
//!     ScriptedBuilder::wrap(inner, scripts)
//! }
//! ```

use std::sync::Arc;

use async_trait::async_trait;
use kernel::{IndexMapping, IndexName, TableName};
use source::document::{Document, DocumentBuilder, DocumentId, ResolveScope};
use source::{Result, RowImage, RowKey};

use crate::Scripts;

/// A [`DocumentBuilder`] that runs scripts over each document `inner` builds.
#[derive(Debug)]
pub struct ScriptedBuilder {
    inner: Arc<dyn DocumentBuilder>,
    scripts: Scripts,
}

impl ScriptedBuilder {
    /// Wrap `inner`, or hand it back unchanged when no index has a script or an
    /// input-only field.
    pub fn wrap(inner: Arc<dyn DocumentBuilder>, scripts: Scripts) -> Arc<dyn DocumentBuilder> {
        if scripts.is_empty() {
            inner
        } else {
            Arc::new(Self { inner, scripts })
        }
    }

    fn finish(&self, document: Document) -> Document {
        let Document::Upsert { id, mut body } = document else {
            return document;
        };
        // The document may hold personal data, so it is only kept for the
        // `debug` log, and only copied when that log is on.
        let built =
            tracing::enabled!(target: "script", tracing::Level::DEBUG).then(|| body.clone());
        match self
            .scripts
            .apply_document(&id.index, &id.rendered(), &mut body)
        {
            Ok(()) => Document::Upsert { id, body },
            Err(failure) => {
                if let Some(built) = built {
                    tracing::debug!(
                        target: "script",
                        index = %id.index,
                        id = %id.rendered(),
                        field = %failure.field,
                        document = ?built,
                        "the document a script failed on, as built"
                    );
                }
                Document::Failed { id, failure }
            }
        }
    }
}

#[async_trait]
impl DocumentBuilder for ScriptedBuilder {
    async fn resolve(
        &self,
        table: &TableName,
        key: &RowKey,
        before: Option<&RowImage>,
        after: Option<&RowImage>,
    ) -> Result<Vec<DocumentId>> {
        self.inner.resolve(table, key, before, after).await
    }

    async fn resolve_scope(
        &self,
        scope: ResolveScope,
        table: &TableName,
        key: &RowKey,
        before: Option<&RowImage>,
        after: Option<&RowImage>,
    ) -> Result<Vec<DocumentId>> {
        self.inner
            .resolve_scope(scope, table, key, before, after)
            .await
    }

    async fn build(&self, id: &DocumentId) -> Result<Document> {
        Ok(self.finish(self.inner.build(id).await?))
    }

    async fn build_many(&self, ids: &[DocumentId]) -> Result<Vec<Document>> {
        let documents = self.inner.build_many(ids).await?;
        let scripting = std::time::Instant::now();
        let finished = documents.into_iter().map(|d| self.finish(d)).collect();
        kernel::profile::add_units(
            "ingest.build.scripts",
            ids.first().map_or("", |id| id.index.as_ref()),
            scripting.elapsed(),
            ids.len() as u64,
        );
        Ok(finished)
    }

    fn backfill_indexes(&self) -> Vec<IndexName> {
        self.inner.backfill_indexes()
    }

    fn root_tables(&self) -> Vec<(IndexName, TableName)> {
        self.inner.root_tables()
    }

    async fn last_key(&self, index: &IndexName) -> Result<Option<RowKey>> {
        self.inner.last_key(index).await
    }

    async fn estimated_keys(&self, index: &IndexName) -> Result<Option<u64>> {
        self.inner.estimated_keys(index).await
    }

    async fn keys(
        &self,
        index: &IndexName,
        after: Option<&RowKey>,
        through: &RowKey,
        limit: usize,
        scope: source::document::KeyScope,
    ) -> Result<source::document::KeyPage> {
        self.inner.keys(index, after, through, limit, scope).await
    }

    async fn walk_mark(&self, index: &IndexName, key: &RowKey) -> Result<Option<String>> {
        self.inner.walk_mark(index, key).await
    }

    async fn resume_after(&self, index: &IndexName, mark: &str) -> Result<Option<RowKey>> {
        self.inner.resume_after(index, mark).await
    }

    async fn compare_keys(
        &self,
        index: &IndexName,
        a: &RowKey,
        b: &RowKey,
    ) -> Result<Option<std::cmp::Ordering>> {
        self.inner.compare_keys(index, a, b).await
    }

    async fn index_mappings(&self) -> Result<Vec<IndexMapping>> {
        self.inner.index_mappings().await
    }
}

#[cfg(test)]
mod tests;
