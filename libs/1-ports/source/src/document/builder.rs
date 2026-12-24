use async_trait::async_trait;
use kernel::{GenericValue, IndexMapping, IndexName, TableName};

use crate::{Result, RowImage, RowKey};

pub use kernel::DocumentId;

/// The result of assembling a document: a body to upsert into the index, a
/// tombstone when the root row is gone (or soft-deleted), or a document that
/// could not be finished (a script failed on it, its row holds JSON that can't
/// be read, or an `array: true` column held an object).
#[derive(Debug, Clone)]
pub enum Document {
    /// Upsert the assembled body under [`id`](Self::Upsert::id).
    Upsert { id: DocumentId, body: GenericValue },
    /// Remove the document from the index.
    Delete { id: DocumentId },
    /// The document could not be finished. The engine's failure policy decides
    /// whether this stops it or skips the document (leaving the indexed version
    /// as it was).
    Failed {
        id: DocumentId,
        failure: BuildFailure,
    },
}

impl Document {
    /// The id this outcome addresses, whichever variant it is.
    pub fn id(&self) -> &DocumentId {
        match self {
            Document::Upsert { id, .. } | Document::Delete { id } | Document::Failed { id, .. } => {
                id
            }
        }
    }
}

/// Which of an index's root keys a backfill's pages hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyScope {
    /// Every root key. A key whose row is no document builds a delete, which
    /// removes what the walk's target may hold of it.
    Every,
    /// The keys whose rows are documents; the source may leave the others
    /// out. Only for a walk whose target was empty when the walk was asked
    /// for and has received every change since: it holds no document a
    /// delete would have to remove.
    Documents,
}

/// One page of a backfill's key walk ([`DocumentBuilder::keys`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KeyPage {
    /// The keys to build, in walk order.
    pub keys: Vec<RowKey>,
    /// How far the page read: every key of the index at or before it that
    /// the walk is to build is in `keys` or in an earlier page. The next
    /// page follows it. `None` when the page read no key.
    pub read_through: Option<RowKey>,
    /// The walk has no key after this page.
    pub ended: bool,
}

impl KeyPage {
    /// The page of a source that reads exactly `limit` keys a page while
    /// more follow: read through its last key, ended when shorter.
    pub fn of(keys: Vec<RowKey>, limit: usize) -> Self {
        Self {
            read_through: keys.last().cloned(),
            ended: keys.len() < limit,
            keys,
        }
    }

    /// The page of a walk with nothing to read.
    pub fn ended() -> Self {
        Self {
            keys: Vec::new(),
            read_through: None,
            ended: true,
        }
    }
}

/// Why a document could not be finished: which field failed, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildFailure {
    /// The failing field's path in the document, e.g. `variants[2].grossPrice`.
    pub field: String,
    /// What went wrong, in one line.
    pub message: String,
    /// The position in the field's script, when the failure has one.
    pub position: Option<ScriptPosition>,
}

impl std::error::Error for BuildFailure {}

/// A 1-based line and column in a script, with that line's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptPosition {
    /// 1-based line in the script.
    pub line: usize,
    /// 1-based column in that line, in characters.
    pub column: usize,
    /// The script line the position points into.
    pub excerpt: String,
}

impl std::fmt::Display for BuildFailure {
    /// `field: message`, then the excerpt with a caret under the position.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "`{}`: {}", self.field, self.message)?;
        if let Some(position) = &self.position {
            let gutter = position.line.to_string();
            write!(
                f,
                "\n  --> line {}, column {}\n{} | {}\n{} | {}^",
                position.line,
                position.column,
                gutter,
                position.excerpt,
                " ".repeat(gutter.len()),
                " ".repeat(position.column.saturating_sub(1)),
            )?;
        }
        Ok(())
    }
}

/// Which indexes' documents a [`DocumentBuilder::resolve_scope`] call answers
/// for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResolveScope {
    /// The indexes whose root table is the changed table.
    Roots,
    /// Every other index.
    Rest,
}

/// Turns changed rows into target documents — the read half of a source.
///
/// Used in two steps so the engine can deduplicate between them:
///
/// 1. [`resolve`](Self::resolve) maps a changed row — given only its `table`
///    and `key` — to the ids of every document it affects. A change on a
///    document's own root table resolves to that one id; a change on a
///    *related* table (one folded in by a join or aggregate) is a reverse
///    lookup whose result size is not known until queried. A root table that
///    is also related to itself (a self-join) is both.
/// 2. [`build`](Self::build) assembles one document by id — the root row plus
///    its joins and aggregates — or reports it deleted.
///
/// The engine resolves every change in a batch, deduplicates the ids (the same
/// document is often touched by several changes in one transaction), and builds
/// each unique id once.
///
/// Note that `resolve` takes the table, key, and row images as plain values
/// rather than a capture event: document construction is independent of how the change was
/// captured.
#[async_trait]
pub trait DocumentBuilder: std::fmt::Debug + Send + Sync {
    /// The documents the changed row affects. Empty if it touches nothing any
    /// index cares about.
    ///
    /// `before` is the row's pre-image, when the change carried one: resolve
    /// must also return the documents that embedded the row's old version, so
    /// a deleted or re-parented child leaves its old parent.
    ///
    /// `after` is an update's post-image. With both images, resolve may leave
    /// out the documents that read none of the columns the update changed;
    /// with either missing it must not.
    async fn resolve(
        &self,
        table: &TableName,
        key: &RowKey,
        before: Option<&RowImage>,
        after: Option<&RowImage>,
    ) -> Result<Vec<DocumentId>>;

    /// One part of [`resolve`](Self::resolve)'s answer, so the documents a
    /// writer reads back can be known before the rest are looked up.
    ///
    /// [`Roots`](ResolveScope::Roots) is every document of the indexes whose
    /// root table is `table`: complete for those indexes, the row's own
    /// document and any other document of theirs that reads the row.
    /// [`Rest`](ResolveScope::Rest) is every document of every other index.
    /// The two never name the same index, and together they are what
    /// `resolve` answers, under the same rules for `before` and `after`.
    ///
    /// The default answers nothing for `Roots` and everything for `Rest`,
    /// so a source that doesn't split behaves as one `resolve`. A source
    /// that does split must name the tables in
    /// [`root_tables`](Self::root_tables): the engine asks for `Roots` only
    /// on a change to one of them. A decorator forwards it.
    async fn resolve_scope(
        &self,
        scope: ResolveScope,
        table: &TableName,
        key: &RowKey,
        before: Option<&RowImage>,
        after: Option<&RowImage>,
    ) -> Result<Vec<DocumentId>> {
        match scope {
            ResolveScope::Roots => Ok(Vec::new()),
            ResolveScope::Rest => self.resolve(table, key, before, after).await,
        }
    }

    /// Assemble one document, or report it deleted if its root row is absent.
    async fn build(&self, id: &DocumentId) -> Result<Document>;

    /// Assemble many documents at once. Returns one [`Document`] per requested
    /// id — an `Upsert`, or a `Delete` tombstone when the root row is absent —
    /// in any order; callers match results back by [`Document::id`].
    ///
    /// The default builds each id independently, so it matches [`build`] one
    /// for one. Sources that can assemble a set in fewer round-trips (e.g. one
    /// `WHERE pk IN (…)` query per index) should override it; the engine builds
    /// a whole batch's deduplicated ids through this in a single call.
    ///
    /// [`build`]: Self::build
    async fn build_many(&self, ids: &[DocumentId]) -> Result<Vec<Document>> {
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            out.push(self.build(id).await?);
        }
        Ok(out)
    }

    /// The enabled indexes this builder serves, each seeded by a backfill of
    /// its root rows ([`keys`](Self::keys)).
    ///
    /// Required, like `keys`: a decorator that forgot it would seed every
    /// index with nothing.
    fn backfill_indexes(&self) -> Vec<IndexName>;

    /// Each index's root table: the table whose rows are its documents.
    ///
    /// The engine reads it once per run. A change to an index's root table
    /// is what a writer reads back from that index, so its documents are
    /// built ahead of the documents of the indexes that only embed the row.
    /// The default names none, and nothing is built ahead; a decorator
    /// forwards it.
    fn root_tables(&self) -> Vec<(IndexName, TableName)> {
        Vec::new()
    }

    /// The greatest of `index`'s root keys now, in the order the pages walk;
    /// `None` when it has none, or the source can't walk it.
    ///
    /// A walk reads it once, at its start, and ends there
    /// ([`keys`](Self::keys)' `through`). That bounds it: a row whose key
    /// is past it got that key after the walk started, which is after the
    /// source's resume point existed, so the live stream delivers it. Without
    /// a bound, writers adding keys ahead of the cursor keep the walk going,
    /// and every such row is built twice.
    async fn last_key(&self, index: &IndexName) -> Result<Option<RowKey>>;

    /// About how many root keys `index` has, when the source can say without
    /// counting them (a figure it keeps already); `None` when it can't.
    ///
    /// With several indexes backfilling at once, the engine builds the one
    /// with the fewest keys left first, so each is seeded as early as it can
    /// be; it asks once per walk, as the walk starts. The figure only orders
    /// builds: a wrong one costs order, never a document, and an index with
    /// none is ordered by how far its walk has read. The default says
    /// nothing; a decorator forwards it.
    async fn estimated_keys(&self, _index: &IndexName) -> Result<Option<u64>> {
        Ok(None)
    }

    /// One page of `index`'s root keys for a backfill: up to `limit` keys,
    /// each the key of one document of `index`, from the start with `after`
    /// `None`, else the keys that follow `after` (the
    /// [`read_through`](KeyPage::read_through) of the page before), never
    /// past `through` (the walk's [`last_key`](Self::last_key)), in the
    /// order the pages walk.
    ///
    /// The engine builds each key as its own document, with no
    /// [`resolve`](Self::resolve). A key is read when its page is: a row that
    /// gets a key behind the walk later is the live stream's to deliver, so a
    /// backfill needs no snapshot shared across pages.
    ///
    /// Under [`KeyScope::Documents`] a source may leave out the keys it
    /// knows build no document (a row the index filters out): a backfill
    /// then writes nothing for them. It must not under [`KeyScope::Every`],
    /// where the walk's target may hold a document of such a row, which
    /// only the delete its build answers removes.
    ///
    /// A page does a bounded amount of work: a source that leaves keys out
    /// answers with fewer than `limit` keys, even none, once it has read
    /// far enough, and says where it got to. Only
    /// [`ended`](KeyPage::ended) ends the walk.
    ///
    /// An index the source can't walk answers an ended, empty page.
    async fn keys(
        &self,
        index: &IndexName,
        after: Option<&RowKey>,
        through: &RowKey,
        limit: usize,
        scope: KeyScope,
    ) -> Result<KeyPage>;

    /// The text a sink keeps for how far a walk of `index` got: `key`, and
    /// what the order it was walked in depends on, so a later
    /// [`resume_after`](Self::resume_after) can tell whether it still holds.
    /// `None`: this source can't resume a walk (the default), and every
    /// backfill starts from the first key.
    async fn walk_mark(&self, _index: &IndexName, _key: &RowKey) -> Result<Option<String>> {
        Ok(None)
    }

    /// The key a walk of `index` resumes after, from a mark
    /// [`walk_mark`](Self::walk_mark) wrote; `None` when the mark no longer
    /// fits the index (its key column, type or order changed, or the text is
    /// not this source's), and the walk starts from the first key. The
    /// default resumes nothing.
    async fn resume_after(&self, _index: &IndexName, _mark: &str) -> Result<Option<RowKey>> {
        Ok(None)
    }

    /// How `a` compares with `b` in the order a walk of `index` reads its keys;
    /// `None` when unknown (the default), and a lane whose point can't be
    /// placed among the others' is then served from the first key.
    async fn compare_keys(
        &self,
        _index: &IndexName,
        _a: &RowKey,
        _b: &RowKey,
    ) -> Result<Option<std::cmp::Ordering>> {
        Ok(None)
    }

    /// The resolved mapping of every index this builder serves: each field
    /// typed from the schema's explicit `mapping` where one is given, and from
    /// the source's own column types otherwise. Sinks that own their index use
    /// this to create it up front. The default is empty — a builder that leaves
    /// index creation to whatever the sink does on first write.
    async fn index_mappings(&self) -> Result<Vec<IndexMapping>> {
        Ok(Vec::new())
    }
}
