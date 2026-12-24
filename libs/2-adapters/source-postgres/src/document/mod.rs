//! [`PgDocumentBuilder`] — the read half of the Postgres source.
//!
//! Resolves which documents a changed row affects and assembles them from the
//! schema. The work is split across this module:
//!
//! - [`fields`] — pure traversal of the index's field tree.
//! - [`resolve`] — reverse resolution: changed row → affected document keys.
//! - [`query`] — SQL generation (the server-side document query, reverse
//!   queries, parameter binding).
//! - [`value`] — decoding Postgres results into the value tree.
//!
//! ## Assembly happens in Postgres
//!
//! [`build`](PgDocumentBuilder::build) issues **one** query per document: the
//! whole nested document is assembled server-side with `json_build_object` /
//! `json_agg` and correlated subqueries (see [`query`]). Nested relations don't
//! trigger extra round-trips, so there is no N+1. Existence and soft-delete
//! fold into the query's `WHERE`, so a missing or deleted row simply returns no
//! row → a tombstone.
//!
//! ## Coverage
//!
//! - Resolution: root table; direct foreign-key relations (`has_one`/
//!   `has_many`); parent-side-key relations (`belongs_to`, resolved against the
//!   parent table — so a change to, or deletion of, the *target* row re-emits
//!   every document pointing at it); many-to-many (`through`) relations on
//!   either the far or junction table; tables reachable through multiple
//!   hops of nesting, chained back to the root; and self-joins, where a
//!   root-table row is also some other document's related row — it resolves to
//!   its own id plus every document that embeds it, to the declared depth.
//! - Assembly: column fields (transforms, defaults); belongs_to / has_one /
//!   has_many / many_to_many joins (filters, ordering, limit); joins nested
//!   inside joins; aggregates, including over a junction; boolean and timestamp
//!   soft-delete with optional `when` filters.
//!
//! Relation targets are matched on each table's real primary key, looked up
//! from the Postgres catalog and cached (see [`PgDocumentBuilder::table_primary_key`]).
//! The index's own root key comes from its declared `primary_key`.
//!
//! ## Deleted and re-parented children
//!
//! A child row that holds its parent's key (`has_one`/`has_many`, or a junction
//! row) is traced to its *old* parent through the change's pre-image — the
//! current row is gone or names the new parent. That needs the table's replica
//! identity to carry the link column; see [`resolve`].
//!
//! ## Updates that change nothing a document reads
//!
//! An update carries a pre- and post-image when the table's replica identity
//! is `FULL`. Resolution then compares them: the root row's own document is
//! emitted only if a column the index reads from the root changed, and a path
//! back from a related row is walked only if a column that relation reads
//! changed (fields, filters, `order_by`, aggregate input, link; see
//! [`source::relation_columns`]). Without both images every path is walked,
//! and an index with a raw filter anywhere walks every path. The column sets
//! are derived once, when the builder is built.
//!
//! ## Remaining limits
//!
//! Multi-hop reverse resolution issues one query per hop.

mod fields;
mod keys;
mod matching;
mod query;
mod reads;
mod resolve;
use resolve::Resolution;
pub(crate) mod value;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use crate::source_health::{Purpose, SourceHealth};
use crate::sql::{self, Pool, PoolOptions, Session, SqlError, Type};
use async_trait::async_trait;
use kernel::{
    ColumnName, DatabaseSchema, Filter, IndexMapping, IndexName, IndexSchema, SoftDelete,
    TableName, Transform,
};
use source::document::{
    BuildFailure, Document, DocumentBuilder, DocumentId, KeyPage, KeyScope, ResolveScope,
};
use source::{Catalog, ColumnInfo, Result, RowDiff, RowImage, RowKey, SourceError, SourceSpec};
use tokio_postgres::error::SqlState;

use reads::ReadColumns;

/// Each `schema` → `table`'s catalog metadata, nested so a lookup borrows
/// the names instead of building a key.
type ColTypeCache = HashMap<String, HashMap<String, CachedTable>>;

/// The columns of one table known to the cache.
#[derive(Debug, Default)]
struct CachedTable {
    /// Whether `columns` is every column the table had when one catalog
    /// query read it, which says the table exists.
    complete: bool,
    columns: HashMap<String, Arc<ColumnMeta>>,
}

/// The document builder's cache of column types, which shapes every document
/// query it writes. Cheap to clone; clones share it.
///
/// A table's columns are read in one catalog query and cached together.
/// A table's types can change while flusso runs (`ALTER COLUMN … TYPE`), so
/// entries are dropped per table: when a document query fails (its retry
/// looks the types up again), and when the WAL capture this is handed to
/// reads a `Relation` message (sent after a table's definition changes)
/// whose column types differ from the cached ones.
#[derive(Debug, Clone, Default)]
pub struct ColumnTypes(Arc<CachedTypes>);

#[derive(Debug, Default)]
struct CachedTypes {
    columns: Mutex<ColTypeCache>,
    /// Bumped every time a table's entries are dropped.
    generation: AtomicU64,
    /// Bumped every time a table's definition may have changed: its entries
    /// dropped, or a `Relation` met for a table with none. A table read
    /// while this moved may predate the change, so it is not cached whole.
    definitions: AtomicU64,
}

impl ColumnTypes {
    fn get(&self, schema: &str, table: &str, column: &str) -> Option<Arc<ColumnMeta>> {
        self.lock()
            .get(schema)?
            .get(table)?
            .columns
            .get(column)
            .cloned()
    }

    /// Whether every column of `schema.table` is cached, which says the table
    /// exists.
    fn has_table(&self, schema: &str, table: &str) -> bool {
        self.lock()
            .get(schema)
            .and_then(|tables| tables.get(table))
            .is_some_and(|cached| cached.complete)
    }

    /// The count of definition changes so far, read before a table is read.
    fn definitions(&self) -> u64 {
        self.0.definitions.load(Ordering::Acquire)
    }

    /// Cache `columns` as every column `schema.table` has, unless a table's
    /// definition may have changed since `read_at` (the
    /// [`definitions`](Self::definitions) taken before the read).
    fn insert_table(
        &self,
        schema: &str,
        table: &str,
        columns: HashMap<String, Arc<ColumnMeta>>,
        read_at: u64,
    ) {
        let mut tables = self.lock();
        if self.definitions() != read_at {
            return;
        }
        tables.entry(schema.to_owned()).or_default().insert(
            table.to_owned(),
            CachedTable {
                complete: true,
                columns,
            },
        );
    }

    /// Cache one column of `schema.table`, leaving the table's other columns
    /// unread.
    #[cfg(any(test, feature = "bench"))]
    fn insert(&self, schema: &str, table: &str, column: &str, meta: Arc<ColumnMeta>) {
        self.lock()
            .entry(schema.to_owned())
            .or_default()
            .entry(table.to_owned())
            .or_default()
            .columns
            .insert(column.to_owned(), meta);
    }

    /// How many times cached entries were dropped so far. An answer derived
    /// from cached types is current while this has not moved since.
    fn generation(&self) -> u64 {
        self.0.generation.load(Ordering::Acquire)
    }

    /// Forget every cached column of `schema.table`.
    pub(crate) fn forget_table(&self, schema: &str, table: &str) {
        let mut columns = self.lock();
        if let Some(tables) = columns.get_mut(schema) {
            tables.remove(table);
        }
        self.0.generation.fetch_add(1, Ordering::AcqRel);
        self.0.definitions.fetch_add(1, Ordering::AcqRel);
    }

    /// Forget `schema.table`'s cached columns when one of them has another
    /// type or size in `columns` (each name with its type OID and modifier,
    /// as a `Relation` lists them), when a table whose columns are all
    /// cached has a column more (`ADD COLUMN`), so the cache holds no
    /// snapshot from before it, or when its columns were read from another
    /// table than `relation_oid` (the table was dropped and created again,
    /// perhaps partitioned another way). A table whose columns are unchanged
    /// keeps its entries, so a stream's first `Relation` costs no lookup. A
    /// cached column `columns` leaves out is no evidence: pgoutput omits
    /// stored generated columns and columns outside a publication's column
    /// list from every `Relation`.
    pub(crate) fn forget_changed<'a>(
        &self,
        schema: &str,
        table: &str,
        relation_oid: u32,
        columns: impl Iterator<Item = (&'a str, u32, i32)> + Clone,
    ) {
        let tables = self.lock();
        let Some(cached) = tables.get(schema).and_then(|tables| tables.get(table)) else {
            self.0.definitions.fetch_add(1, Ordering::AcqRel);
            return;
        };
        let changed = cached
            .columns
            .values()
            .any(|meta| meta.relation_oid != relation_oid)
            || columns.clone().any(
                |(name, type_oid, type_mod)| match cached.columns.get(name) {
                    Some(meta) => meta.type_oid != type_oid || meta.type_mod != type_mod,
                    None => cached.complete,
                },
            );
        drop(tables);
        if changed {
            self.forget_table(schema, table);
        }
    }

    /// Cache an `integer` column of `schema.table` (the table of OID
    /// [`TEST_RELATION`]) of type `type_oid`, for
    /// tests elsewhere in the crate and the `resolve` bench.
    #[cfg(any(test, feature = "bench"))]
    pub(crate) fn cache(&self, schema: &str, table: &str, column: &str, type_oid: u32) {
        self.insert(
            schema,
            table,
            column,
            Arc::new(ColumnMeta {
                sql_type: "integer".to_owned(),
                type_oid,
                type_mod: -1,
                key_type: "pg_catalog.int4".to_owned(),
                base_type: None,
                base_name: "int4".to_owned(),
                element_name: None,
                deterministic: true,
                nullable: true,
                relation_oid: TEST_RELATION,
                in_partition_key: false,
            }),
        );
    }

    /// Cache `columns`, each an `integer` of its type OID, as every column
    /// `schema.table` has.
    #[cfg(test)]
    pub(crate) fn cache_whole(&self, schema: &str, table: &str, columns: &[(&str, u32)]) {
        for (column, type_oid) in columns {
            self.cache(schema, table, column, *type_oid);
        }
        if let Some(cached) = self
            .lock()
            .get_mut(schema)
            .and_then(|tables| tables.get_mut(table))
        {
            cached.complete = true;
        }
    }

    /// Whether any column of `schema.table` is cached.
    #[cfg(test)]
    pub(crate) fn caches(&self, schema: &str, table: &str) -> bool {
        self.lock()
            .get(schema)
            .and_then(|tables| tables.get(table))
            .is_some_and(|cached| !cached.columns.is_empty())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ColTypeCache> {
        self.0
            .columns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// The table OID the test caches give every column.
#[cfg(any(test, feature = "bench"))]
pub(crate) const TEST_RELATION: u32 = 16385;

/// Most keys per batched `build_many` query. The keys travel as one array
/// parameter per kind, so the statement's text no longer grows with them;
/// this bounds what one round-trip builds and holds. Larger id sets are split
/// across several.
const BUILD_CHUNK: usize = 512;

/// What the Postgres catalog says about a column: its cast-ready SQL type and
/// whether it admits null. Fetched with the rest of its table's columns and
/// cached — both the document query (which needs the type to cast operands)
/// and mapping resolution (which needs the type and nullability) read from
/// the same lookup.
#[derive(Debug, Clone)]
struct ColumnMeta {
    sql_type: String,
    /// `pg_attribute.atttypid`: the type OID a `Relation` message names the
    /// column by.
    type_oid: u32,
    /// `pg_attribute.atttypmod`: the size a `Relation` message names beside
    /// the type (`varchar(5)`, `numeric(10,2)`); `-1` for none.
    type_mod: i32,
    /// The type a key read from this column is cast to, schema-qualified and
    /// never with a modifier (see [`key_type`](PgDocumentBuilder::key_type)).
    key_type: String,
    /// A domain's type resolved through every domain; `None` for no domain.
    base_type: Option<String>,
    /// The `pg_type.typname` of the type, through every domain.
    base_name: String,
    /// For an array, the `pg_type.typname` of its element type, through every
    /// domain; `None` for any other type.
    element_name: Option<String>,
    /// Whether the column's collation compares by identity (always, for a
    /// type without one).
    deterministic: bool,
    nullable: bool,
    /// `pg_attribute.attrelid`: the table the column was read from, which a
    /// `Relation` message names by OID. A table dropped and created again
    /// under the same name has another.
    relation_oid: u32,
    /// Whether the column is one of its table's partition key columns, so a
    /// reverse lookup over several keys compared on it writes them where
    /// Postgres prunes partitions by them.
    in_partition_key: bool,
}

impl ColumnMeta {
    /// Whether two values that compare equal always render the same text, so
    /// one key value has one document id. Not so for a `numeric` (`1.5` and
    /// `1.50`), a float (`0` and `-0`), a `citext` or a nondeterministic
    /// collation (`Ab` and `AB`).
    fn equal_is_identical(&self) -> bool {
        self.deterministic
            && !matches!(
                self.base_name.as_str(),
                "numeric" | "float4" | "float8" | "citext"
            )
    }
}

/// What a batched build reads from the catalog: relation keys, column types,
/// the columns whose type shapes how they are read, whether the root key is
/// unique, and the key columns themselves.
#[derive(Debug)]
struct BatchCatalog {
    pks: HashMap<String, ColumnName>,
    col_types: HashMap<(String, String), String>,
    values: query::ValueColumns,
    root_key: query::RootKey,
    /// Each key column's catalog facts, in the ids' column order.
    keys: Vec<Arc<ColumnMeta>>,
    /// The root's size, as last read.
    size: RootSize,
    /// The parameters the document query binds besides its keys.
    fixed_params: usize,
}

impl BatchCatalog {
    /// Whether every key column reads back as a key
    /// (`value::KEY_TYPES`), the types a batch is proven to pair as a
    /// single build matches. Any other (an array, `json`, an enum, a range),
    /// which only a keyless root keyed by its whole row has, builds per id:
    /// a constructor of arrays would build an array of more dimensions.
    fn batchable(&self) -> bool {
        self.keys
            .iter()
            .all(|key| value::KEY_TYPES.contains(&key.base_name.as_str()))
    }

    /// Whether `chunk`'s keys pair with their rows by value, column by column
    /// ([`matching::pairs_by_key`]).
    fn pairs_by_key(&self, chunk: &[&DocumentId]) -> bool {
        self.keys.iter().enumerate().all(|(at, key)| {
            key.equal_is_identical()
                && matching::pairs_by_key(
                    &key.base_name,
                    chunk
                        .iter()
                        .filter_map(|id| id.key.0.get(at).map(|(_, value)| value)),
                )
        })
    }

    /// Each key column's key type and base type name, as a batch paired by
    /// key reads it back.
    fn read_back(&self) -> Vec<query::ReadBack<'_>> {
        self.keys
            .iter()
            .map(|key| (key.key_type.as_str(), key.base_name.as_str()))
            .collect()
    }
}

/// One chunk of a batched build: the index, its schema, the key columns
/// every id is keyed by, and the ids.
#[derive(Debug)]
struct Chunk<'a> {
    index_name: &'a IndexName,
    schema: &'a IndexSchema,
    columns: &'a [ColumnName],
    ids: &'a [&'a DocumentId],
}

/// The ids of one `build_many` call, grouped by index and by the columns each
/// id is keyed by, in order.
type KeyedGroups<'a> = Vec<((&'a IndexName, &'a RowKey), Vec<&'a DocumentId>)>;

/// `ids` grouped by index and key columns ([`KeyedGroups`]), each group in
/// the order its ids were asked for.
fn keyed_groups(ids: &[DocumentId]) -> KeyedGroups<'_> {
    let mut groups: KeyedGroups<'_> = Vec::new();
    for id in ids {
        let same_columns = |(index, key): &(&IndexName, &RowKey)| {
            **index == id.index
                && key.0.len() == id.key.0.len()
                && key.0.iter().zip(&id.key.0).all(|((a, _), (b, _))| a == b)
        };
        match groups.iter_mut().find(|(group, _)| same_columns(group)) {
            Some((_, group)) => group.push(id),
            None => groups.push(((&id.index, &id.key), vec![id])),
        }
    }
    groups
}

/// The root columns a batch matches `key`'s values on: the declared
/// `primary_key` for a key of one column, whatever column the id names, else
/// the id's own key columns.
///
/// HAZARD: a one-column id names the table's catalog key, which can differ
/// from a declared `primary_key` (`RootPrimaryKeyMismatch`). Matching the
/// declared column writes only tombstones live for such an index, as
/// validation says; matching the id's column would index documents under ids
/// the backfill never writes.
fn batch_columns(schema: &IndexSchema, key: &RowKey) -> Vec<ColumnName> {
    if let ([_], Some(declared)) = (key.0.as_slice(), &schema.primary_key) {
        return vec![declared.clone()];
    }
    key.0.iter().map(|(column, _)| column.clone()).collect()
}

/// Times reading a chunk's rows into documents when dropped: the rows are
/// decoded, paired with their ids and freed by then (profile, #654).
struct Decoding<'a>(&'a str, std::time::Instant, u64);

impl Drop for Decoding<'_> {
    fn drop(&mut self) {
        kernel::profile::add_units("ingest.build.decode", self.0, self.1.elapsed(), self.2);
    }
}

/// Times a whole `build_many` when dropped (profile, #654).
struct SourceBuild<'a>(&'a str, std::time::Instant, u64);

impl Drop for SourceBuild<'_> {
    fn drop(&mut self) {
        kernel::profile::add_units(
            "ingest.build.source_total",
            self.0,
            self.1.elapsed(),
            self.2,
        );
    }
}

/// How a build showed a cached column type stale.
#[derive(Debug, Clone, Copy)]
enum Stale {
    /// A column whose type shaped the query has another one
    /// ([`query::ValueColumns::numbers`]).
    NumberType,
    /// A row equals no requested key once read back.
    RowUnclaimed,
    /// Postgres refused the prepared statement: its result type changed
    /// under it (a key column's type or collation changed).
    ResultType,
}

impl Stale {
    fn reason(self) -> &'static str {
        match self {
            Self::NumberType => "a column of an aggregate expression changed type",
            Self::RowUnclaimed => "a row equals no requested key once read back",
            Self::ResultType => "the prepared statement's result type changed",
        }
    }
}

/// Whether Postgres refused a prepared statement because its result type
/// changed under it (`0A000`, "cached plan must not change result type").
///
/// The connection prepares such a statement again and runs it once more,
/// reading its rows with the new types, so this is a second refusal:
/// PgBouncer in transaction mode keeps the old plan under the statement's
/// text, and the type may have changed again in between. Only another text
/// gets past the first.
fn changed_result_type(error: &SqlError) -> bool {
    error.stale() == Some(sql::Stale::ResultType)
}

/// One root row's document as [`PgDocumentBuilder::document_by_id`] and
/// [`PgDocumentBuilder::sample_document`] build it: the body, or why it could
/// not be finished.
pub type Built = std::result::Result<kernel::GenericValue, BuildFailure>;

/// A built document's body or failure; `None` for a tombstone.
fn built(document: Document) -> Option<Built> {
    match document {
        Document::Upsert { body, .. } => Some(Ok(body)),
        Document::Failed { failure, .. } => Some(Err(failure)),
        Document::Delete { .. } => None,
    }
}

type ComparisonCache = HashMap<(String, String), std::result::Result<bool, String>>;

/// Builds index documents from a Postgres database, driven by a [`SourceSpec`] —
/// the enabled indexes and their schemas, translated from the top-level config
/// by the composition root. Cheap to clone — the pool, spec, and primary-key
/// cache are shared.
#[derive(Debug, Clone)]
pub struct PgDocumentBuilder {
    pool: Pool,
    spec: Arc<SourceSpec>,
    /// The columns each index reads, per part, derived from `spec` once.
    reads: Arc<ReadColumns>,
    /// How each index's document is read, derived from `spec` once.
    plans: Arc<HashMap<IndexName, value::DocumentPlan>>,
    /// Cache of each `(schema, table)`'s single-column primary key.
    pk_cache: Arc<Mutex<HashMap<(String, String), ColumnName>>>,
    /// Cache of each root table's primary key, kept for the builder's life,
    /// and its size (its pages, its leaf partitions and theirs), read again
    /// once older than `root_size_refresh`.
    root_key_cache: Arc<Mutex<RootKeys>>,
    /// How long a root table's size is used before it is read again.
    root_size_refresh: Duration,
    /// Root columns found missing, each with the column-type cache's
    /// generation it was found at: a missing column is never cached as a
    /// type, and is current only while no table's types were forgotten.
    missing_root_columns: Arc<Mutex<MissingColumns>>,
    /// Cache of each table's columns and their SQL types, read a whole table
    /// at a time, used to cast filter operands to the column's real type
    /// rather than comparing as text.
    col_type_cache: ColumnTypes,
    /// Whether each `(link type, key type)` pair compares, probed once: the
    /// verdict, or the reason the database gave for not answering.
    comparison_cache: Arc<Mutex<ComparisonCache>>,
    /// Whether the role was refused `has_schema_privilege`, so the catalog
    /// lookup no longer probes with it.
    privilege_probe_refused: Arc<AtomicBool>,
    /// Tables a change arrived for that no index reads, already warned about.
    unread_warned: Arc<RwLock<HashSet<TableName>>>,
    /// Root tables without a primary key already warned about for a key with
    /// a null part.
    keyless_warned: Arc<Mutex<HashSet<TableName>>>,
    /// Indexes whose backfill was skipped (`keys`), so the warning is logged
    /// once per index.
    unwalked_warned: Arc<Mutex<HashSet<IndexName>>>,
    /// How many root keys the last page of each filtered walk had to read
    /// for a full page (`keys.rs`): where its next page starts.
    walk_windows: Arc<Mutex<HashMap<IndexName, usize>>>,
    /// Each walked root table's key operators (`keys.rs`), cached until a
    /// page fails.
    walk_operators: Arc<Mutex<HashMap<(String, String), query::WalkOperators>>>,
    /// What each root table's walk order depends on (its key's type, the key
    /// index's operator class and collation), as a resumable mark records it.
    walk_orders: Arc<Mutex<HashMap<(String, String), keys::WalkOrder>>>,
    /// Indexes whose walk sorts every page (operators the role may not
    /// name), so the warning is logged once per index.
    sorting_warned: Arc<Mutex<HashSet<IndexName>>>,
}

/// Each root `(schema, table)`'s catalog facts.
type RootKeys = HashMap<(String, String), RootTable>;

/// Each `(schema, table, column)` found missing, with the column-type cache's
/// generation then.
type MissingColumns = HashMap<(String, String, String), u64>;

/// What the catalog says of a root table that shapes its batched build.
#[derive(Debug, Clone)]
struct RootTable {
    /// Its primary key columns, any number of them.
    primary_key: Arc<[ColumnName]>,
    /// Its size: what decides how a batch writes its keys and finds their
    /// rows ([`query::KeyForm::for_batch`]).
    size: RootSize,
    /// When `size` was read, or when a build last set out to read it again.
    sized_at: Instant,
}

/// A root table's size as the catalog has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RootSize {
    /// Its leaf partitions, `None` when it isn't partitioned.
    partitions: Option<query::Leaves>,
    /// Its own pages (`pg_class.relpages`): 0 until its first `VACUUM` or
    /// `ANALYZE`, and for a partitioned table.
    pages: u64,
    /// The server's `server_version_num` when the size was read.
    server_version: u32,
}

/// How long a root table's size, once read from the catalog, decides the
/// form of its batches before a build reads it again. A root that grows or
/// shrinks past a cut between those forms (a root of a few pages, a
/// partitioned root's small leaves) so changes form within this long,
/// without a restart. The size only chooses between forms that find
/// the same rows, so an old one costs speed, never a document.
pub const ROOT_SIZE_REFRESH: Duration = Duration::from_secs(600);

/// How many connections a builder holds when the caller names no number
/// (`flusso check`, `flusso script run` and the designer): enough for their
/// few queries, and a tenth of a server's default `max_connections` of 100.
const DEFAULT_CONNECTIONS: usize = 10;

/// `max_connections` as a pool size; past `usize` (never, on a 32- or 64-bit
/// target) the largest one.
fn connections(max_connections: u32) -> usize {
    usize::try_from(max_connections).unwrap_or(usize::MAX)
}

/// A builder whose pool never connects, for the `resolve` bench and the unit
/// tests.
#[cfg(any(test, feature = "bench"))]
pub(crate) fn offline_builder(spec: Arc<SourceSpec>) -> PgDocumentBuilder {
    PgDocumentBuilder::new(
        Pool::unconnected(PoolOptions::new(1, Session::Builder)),
        spec,
    )
}

impl PgDocumentBuilder {
    /// Over a pool whose sessions read `bytea` as hex text, as
    /// [`connect`](Self::connect)'s do.
    pub(crate) fn new(pool: Pool, spec: Arc<SourceSpec>) -> Self {
        Self {
            pool,
            reads: Arc::new(ReadColumns::new(&spec)),
            plans: Arc::new(
                spec.indexes()
                    .map(|(name, schema)| (name.clone(), value::DocumentPlan::new(&schema.fields)))
                    .collect(),
            ),
            spec,
            pk_cache: Arc::new(Mutex::new(HashMap::new())),
            root_key_cache: Arc::new(Mutex::new(HashMap::new())),
            root_size_refresh: ROOT_SIZE_REFRESH,
            missing_root_columns: Arc::new(Mutex::new(HashMap::new())),
            col_type_cache: ColumnTypes::default(),
            comparison_cache: Arc::new(Mutex::new(HashMap::new())),
            privilege_probe_refused: Arc::new(AtomicBool::new(false)),
            unread_warned: Arc::new(RwLock::new(HashSet::new())),
            keyless_warned: Arc::new(Mutex::new(HashSet::new())),
            unwalked_warned: Arc::new(Mutex::new(HashSet::new())),
            walk_windows: Arc::new(Mutex::new(HashMap::new())),
            walk_operators: Arc::default(),
            walk_orders: Arc::default(),
            sorting_warned: Arc::default(),
        }
    }

    /// How `index`'s document is read.
    fn plan(&self, index: &IndexName) -> Result<&value::DocumentPlan> {
        self.plans
            .get(index)
            .ok_or_else(|| SourceError::Query(format!("unknown index `{index}`")))
    }

    /// Warn, once per table, that a change arrived for a table no index reads —
    /// so a change streamed under an unexpected name (a partition's, say) isn't
    /// dropped silently.
    fn warn_unread(&self, table: &TableName) {
        let warned = self
            .unread_warned
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(table);
        if warned {
            return;
        }
        let first = self
            .unread_warned
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(table.clone());
        if first {
            tracing::warn!(
                table = %table,
                "a change arrived for a table no index reads and was dropped; if it is a \
                 partition, publish its partitioned table via the root \
                 (publish_via_partition_root)",
            );
        }
    }

    /// Warn, once per table, that a root row keyed by something other than the
    /// index's `primary_key` has a null in its key. That is a table without a
    /// primary key: its changes are keyed by the replica identity's columns
    /// (every column under `FULL`), where a null is ordinary row data, and a
    /// key with a null addresses no document. A key that *is* the primary key
    /// with a null in it is a change feed that left it out, which the stream
    /// already warned about.
    fn warn_keyless_root(&self, schema: &IndexSchema, table: &TableName, key: &RowKey) {
        let keyed_by_primary_key = matches!(
            key.0.as_slice(),
            [(column, _)] if Some(column) == schema.primary_key.as_ref()
        );
        if keyed_by_primary_key {
            return;
        }
        let first = self
            .keyless_warned
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(table.clone());
        if first {
            tracing::warn!(
                table = %table,
                remediation = "give the table a primary key",
                "a change on a root table without a primary key has a NULL in a column that \
                 keys it, so it addresses no document; that row's document is not built or \
                 updated",
            );
        }
    }

    /// A builder on a pool of at most ten connections to `connection_url`,
    /// one of them opened now.
    ///
    /// # Errors
    ///
    /// `SourceError::Setup` for a URL flusso cannot read,
    /// `SourceError::Connection` when the first connection fails.
    #[tracing::instrument(name = "pg.connect", skip_all, err)]
    pub async fn connect(connection_url: &str, spec: Arc<SourceSpec>) -> Result<Self> {
        Self::connect_pool(connection_url, spec, DEFAULT_CONNECTIONS).await
    }

    /// [`connect`](Self::connect), with at most `max_connections` connections
    /// in the pool instead of ten.
    ///
    /// # Errors
    ///
    /// As [`connect`](Self::connect).
    #[tracing::instrument(name = "pg.connect", skip_all, err)]
    pub async fn connect_with_max_connections(
        connection_url: &str,
        spec: Arc<SourceSpec>,
        max_connections: u32,
    ) -> Result<Self> {
        Self::connect_pool(connection_url, spec, connections(max_connections)).await
    }

    /// This builder reading a root table's size again once it is older than
    /// `interval`, in place of [`ROOT_SIZE_REFRESH`].
    #[must_use]
    pub fn with_root_size_refresh(mut self, interval: Duration) -> Self {
        self.root_size_refresh = interval;
        self
    }

    /// This builder on a pool of its own of `max_connections`, sharing every
    /// cache (column types, keys, plans): the reader resolves changes on one
    /// connection while builds use the others (ADR 0012 stage 8a), and a
    /// `Relation` message still reaches both.
    ///
    /// # Errors
    ///
    /// As [`connect`](Self::connect).
    #[tracing::instrument(name = "pg.connect", skip_all, err)]
    pub async fn on_own_pool(&self, connection_url: &str, max_connections: u32) -> Result<Self> {
        let pool = Self::open_pool(
            connection_url,
            connections(max_connections),
            self.health(),
            "resolver",
        )
        .await?;
        Ok(Self {
            pool,
            ..self.clone()
        })
    }

    async fn connect_pool(
        connection_url: &str,
        spec: Arc<SourceSpec>,
        max_connections: usize,
    ) -> Result<Self> {
        let pool = Self::open_pool(
            connection_url,
            max_connections,
            SourceHealth::default(),
            "builder",
        )
        .await?;
        tracing::info!(indexes = spec.indexes().count(), "connected to Postgres");
        Ok(Self::new(pool, spec))
    }

    /// A pool of [`Session::Builder`] connections: the document query renders
    /// the `bytea` it can reach itself (see `byte_columns`), and one nested in
    /// a composite, a range or a `json` it builds is rendered by the session's
    /// `bytea_output`, which a direct link keeps and a transaction-mode pooler
    /// may not. JIT is off for the session: flusso's queries are short index
    /// lookups and key reads, and compiling one costs more than running it.
    async fn open_pool(
        connection_url: &str,
        max_connections: usize,
        health: SourceHealth,
        name: &'static str,
    ) -> Result<Pool> {
        Pool::connect(
            connection_url,
            PoolOptions::new(max_connections, Session::Builder).named(name),
            health,
        )
        .await
    }

    /// Build the document of the root row whose primary key reads as `id` (typed
    /// by [`RowKey::from_text`]), through the normal [`build`](DocumentBuilder::build)
    /// path. `Ok(None)` when the row is missing or soft-deleted, `Some(Err(_))`
    /// when the row's document fails to build; an error when the index has no
    /// single-column primary key.
    pub async fn document_by_id(&self, index: &IndexName, id: &str) -> Result<Option<Built>> {
        let primary_key = self
            .spec
            .schema(index)
            .and_then(|schema| schema.primary_key.clone())
            .ok_or_else(|| {
                SourceError::Query(format!("index `{index}` has no single-column primary key"))
            })?;
        let document = DocumentId {
            index: index.clone(),
            key: RowKey::from_text(primary_key, id),
        };
        Ok(built(self.build(&document).await?))
    }

    /// Build a real document for one arbitrary row of an index's root table —
    /// exactly what the sink would write, for previewing a schema against live
    /// data. Picks any row with a non-null primary key, then runs it through the
    /// normal [`build`](DocumentBuilder::build) path. Returns `Ok(None)` when the
    /// index has no single-column primary key or its root table is empty, and
    /// `Some(Err(_))` when the row's document fails to build.
    pub async fn sample_document(&self, index: &IndexName) -> Result<Option<Built>> {
        let schema = self
            .spec
            .schema(index)
            .ok_or_else(|| SourceError::Query(format!("unknown index `{index}`")))?;
        let Some(pk_column) = schema.primary_key.clone() else {
            return Ok(None);
        };
        let pk_meta = self
            .column_meta(&schema.db_schema, &schema.table, &pk_column)
            .await?;
        let sql = format!(
            "SELECT {key} FROM \"{db_schema}\".\"{table}\" WHERE \"{pk}\" IS NOT NULL LIMIT 1",
            key = value::key_select(
                &format!("\"{pk_column}\""),
                "key",
                &pk_meta.key_type,
                &pk_meta.base_name,
            ),
            pk = pk_column,
            db_schema = schema.db_schema,
            table = schema.table,
        );
        let row = self
            .pool
            .query_first(Purpose::Documents(index.clone()), &sql, &[])
            .await
            .map_err(query_err)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let key_value = value::decode_key(&row, "key");
        if matches!(key_value, kernel::GenericValue::Null) {
            return Ok(None);
        }
        let id = DocumentId {
            index: index.clone(),
            key: RowKey(vec![(pk_column, key_value)]),
        };
        Ok(built(self.build(&id).await?))
    }

    /// Build one document. The inner `Err` is a cached column type that proved
    /// stale.
    async fn build_one(
        &self,
        id: &DocumentId,
        schema: &IndexSchema,
    ) -> Result<std::result::Result<Document, Stale>> {
        let pks = self.relation_pks(schema).await?;
        let mut col_types = self.filter_column_types(schema).await?;
        let key_columns: Vec<&ColumnName> = id.key.0.iter().map(|(column, _)| column).collect();
        self.add_key_column_types(schema, &key_columns, &mut col_types)
            .await?;
        let values = self.value_columns(schema, &pks).await?;
        let (mut sql, params) =
            query::document_query(schema, &id.key.0, &pks, &col_types, &values)?;
        if let query::RootKey::Shared(tie_break) = self.root_key(schema, &key_columns).await? {
            sql = query::first_row(sql, &tie_break);
        }

        let params = query::params(&params)?;
        let row = self
            .pool
            .query_first(
                Purpose::Documents(id.index.clone()),
                sql.as_str(),
                &query::binds(&params),
            )
            .await
            .map_err(|error| self.failed_query(&id.index, schema, error))?;

        let id = id.clone();
        // No row means the root is absent or soft-deleted (both folded into the
        // query's WHERE) → the document should not exist.
        let Some(row) = row else {
            return Ok(Ok(Document::Delete { id }));
        };
        let outcome = value::read_document(&row, &schema.fields, self.plan(&id.index)?)?;
        Ok(match outcome {
            None => Err(Stale::NumberType),
            Some(Ok(body)) => Ok(Document::Upsert { id, body }),
            Some(Err(failure)) => Ok(Document::Failed { id, failure }),
        })
    }

    /// What a batched build of `schema` by `columns` needs from the catalog,
    /// read once per [`build_many`](DocumentBuilder::build_many) call
    /// (cached).
    async fn batch_catalog(
        &self,
        schema: &kernel::IndexSchema,
        columns: &[ColumnName],
    ) -> Result<BatchCatalog> {
        let column_refs: Vec<&ColumnName> = columns.iter().collect();
        let pks = self.relation_pks(schema).await?;
        let mut col_types = self.filter_column_types(schema).await?;
        self.add_key_column_types(schema, &column_refs, &mut col_types)
            .await?;
        let values = self.value_columns(schema, &pks).await?;
        let root_key = self.root_key(schema, &column_refs).await?;
        let mut keys = Vec::with_capacity(columns.len());
        for column in columns {
            keys.push(
                self.column_meta(&schema.db_schema, &schema.table, column)
                    .await?,
            );
        }
        let size = self.root_table(schema).await?.size;
        // One column binds two placeholders per key at most in a joined
        // constructor, and eight only for fewer than sixteen keys looked up
        // per key: a chunk of `BUILD_CHUNK` fits beside any document, so
        // its query isn't built twice.
        let fixed_params = match columns {
            [_] => 0,
            _ => query::document_query(schema, &[], &pks, &col_types, &values)?
                .1
                .len(),
        };
        Ok(BatchCatalog {
            pks,
            col_types,
            values,
            root_key,
            keys,
            size,
            fixed_params,
        })
    }

    /// Build one chunk of a batch onto `out`. `by_key`: pair rows by their
    /// key's value ([`query::documents_by_key_query`]). `Some` when a cached
    /// column type proved stale, with `out` maybe partly written, so the caller
    /// can undo it and rerun the chunk by position.
    async fn build_chunk(
        &self,
        Chunk {
            index_name,
            schema,
            columns,
            ids,
        }: &Chunk<'_>,
        catalog: &BatchCatalog,
        (form, pairing, by_key): (query::KeyForm, query::Pairing, bool),
        out: &mut Vec<Document>,
    ) -> Result<Option<Stale>> {
        let label: &str = index_name.as_ref();
        let texting = std::time::Instant::now();
        let keys: Vec<kernel::GenericValue> = ids
            .iter()
            .flat_map(|id| id.key.0.iter().map(|(_, value)| value.clone()))
            .collect();
        let BatchCatalog {
            pks,
            col_types,
            values,
            root_key,
            ..
        } = catalog;
        let shape = query::Shape {
            root_key,
            form,
            pairing,
        };
        let (sql, params) = if by_key {
            query::documents_by_key_query(
                schema,
                columns,
                &keys,
                pks,
                col_types,
                values,
                (shape, &catalog.read_back()),
            )?
        } else {
            query::documents_query(schema, columns, &keys, pks, col_types, values, shape)?
        };

        let params = query::params(&params)?;
        kernel::profile::add("ingest.build.query_text", label, texting.elapsed());
        // Declared before the rows, so it is dropped after them: freeing the
        // rows counts as decoding.
        let _decoding;
        let rows = match self
            .pool
            .query_timed(
                Purpose::Documents((*index_name).clone()),
                sql.as_str(),
                &query::binds(&params),
            )
            .await
        {
            Ok((rows, [lend, statement])) => {
                kernel::profile::add("ingest.build.connection_wait", label, lend);
                kernel::profile::add_units(
                    "ingest.build.document_query",
                    label,
                    statement,
                    rows.len() as u64,
                );
                rows
            }
            Err(error) if changed_result_type(&error) => return Ok(Some(Stale::ResultType)),
            Err(error) => return Err(self.failed_query(index_name, schema, error)),
        };

        let plan = self.plan(index_name)?;
        _decoding = Decoding(label, std::time::Instant::now(), rows.len() as u64);
        if by_key {
            let aliases: Vec<_> = (0..columns.len()).map(query::doc_key_alias).collect();
            let mut found = matching::ByKey::with_capacity(rows.len());
            for row in &rows {
                let Some(outcome) = value::read_document(row, &schema.fields, plan)? else {
                    return Ok(Some(Stale::NumberType));
                };
                let key = match aliases.as_slice() {
                    [alias] => value::decode_key(row, alias),
                    _ => kernel::GenericValue::Array(
                        aliases
                            .iter()
                            .map(|alias| value::decode_key(row, alias))
                            .collect(),
                    ),
                };
                found.insert(key, Ok(outcome));
            }
            return Ok((!matching::match_by_key(found, ids, out)).then_some(Stale::RowUnclaimed));
        }
        let mut found = Vec::with_capacity(rows.len());
        for row in &rows {
            // A built row the join paired with no position (never expected:
            // it was read by the same keys) answers nothing.
            let position: Option<i64> = sql::get(row, query::DOC_POSITION).map_err(query_err)?;
            let Some(position) = position else {
                continue;
            };
            let Some(outcome) = value::read_document(row, &schema.fields, plan)? else {
                return Ok(Some(Stale::NumberType));
            };
            found.push((position, outcome));
        }
        matching::match_rows(found, ids, out);
        Ok(None)
    }

    /// Build every id of `ids` alone onto `out`, as [`build`](DocumentBuilder::build) does.
    async fn build_each(&self, ids: &[&DocumentId], out: &mut Vec<Document>) -> Result<()> {
        for id in ids {
            out.push(self.build(id).await?);
        }
        Ok(())
    }

    /// Build the ids of one index keyed by the same `columns` onto `out`, in
    /// chunks of one statement each where a batch plans as well as single
    /// builds do ([`query::KeyForm::for_batch`]), else one by one.
    async fn build_keyed(
        &self,
        index_name: &IndexName,
        schema: &IndexSchema,
        columns: &[ColumnName],
        ids: &[&DocumentId],
        out: &mut Vec<Document>,
    ) -> Result<()> {
        if columns.is_empty() {
            tracing::debug!(
                index = %index_name,
                reason = "an id carries no key",
                "building each id alone",
            );
            return self.build_each(ids, out).await;
        }
        let cataloguing = std::time::Instant::now();
        let mut catalog = self.batch_catalog(schema, columns).await?;
        kernel::profile::add(
            "ingest.build.catalog",
            index_name.as_ref(),
            cataloguing.elapsed(),
        );
        if !catalog.batchable() {
            tracing::debug!(
                index = %index_name,
                reason = "a key column's type is not a key type",
                "building each id alone",
            );
            return self.build_each(ids, out).await;
        }
        let RootSize {
            partitions,
            pages,
            server_version,
        } = catalog.size;
        let root = query::RootLayout::new(partitions, (pages, server_version), &catalog.root_key);
        let chunk_len = query::chunk_len(BUILD_CHUNK, root, columns.len(), catalog.fixed_params);
        for ids in ids.chunks(chunk_len) {
            let Some((form, pairing)) = query::KeyForm::for_batch(root, ids.len(), columns.len())
            else {
                self.build_each(ids, out).await?;
                continue;
            };
            let start = out.len();
            let by_key = pairing != query::Pairing::PerKey && catalog.pairs_by_key(ids);
            let chunk = Chunk {
                index_name,
                schema,
                columns,
                ids,
            };
            let Some(stale) = self
                .build_chunk(&chunk, &catalog, (form, pairing, by_key), out)
                .await?
            else {
                continue;
            };
            // A cached column type is stale (the change stream's
            // `Relation` message is still to come). Read the types afresh
            // and let Postgres pair the chunk by position, once.
            tracing::debug!(
                index = %index_name,
                reason = stale.reason(),
                "rerunning a batch by position with the column types read again",
            );
            out.truncate(start);
            self.forget_tables_of(schema);
            catalog = self.batch_catalog(schema, columns).await?;
            if let Some(stale) = self
                .build_chunk(&chunk, &catalog, (form, pairing, false), out)
                .await?
            {
                return Err(SourceError::Query(format!(
                    "index `{index_name}`: a batch failed again after its column types \
                     were read afresh: {}",
                    stale.reason()
                )));
            }
        }
        Ok(())
    }

    /// The single-column primary key of a table, from the Postgres catalog
    /// (cached). Relations match against this, so a composite or missing
    /// primary key is an error.
    pub(super) async fn table_primary_key(
        &self,
        schema: &DatabaseSchema,
        table: &TableName,
    ) -> Result<ColumnName> {
        let cache_key = (schema.to_string(), table.to_string());
        {
            let cache = self.pk_cache.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(column) = cache.get(&cache_key) {
                return Ok(column.clone());
            }
        }
        let column = match self.fetch_primary_key(schema, table).await?.as_slice() {
            [single] => single.clone(),
            [] => {
                return Err(SourceError::Query(format!(
                    "table `{schema}.{table}` has no primary key"
                )));
            }
            _ => {
                return Err(SourceError::Unsupported(format!(
                    "table `{schema}.{table}` has a composite primary key; relations require a single-column key"
                )));
            }
        };
        self.pk_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(cache_key, column.clone());
        Ok(column)
    }

    /// What the catalog says of the root table: its primary key columns, any
    /// number of them (cached), and its size, read again once older than
    /// the builder's refresh interval ([`ROOT_SIZE_REFRESH`]).
    ///
    /// The build that finds the size due reads it; builds running meanwhile
    /// use the old one. A read that fails keeps the old size until the next
    /// interval.
    async fn root_table(&self, schema: &kernel::IndexSchema) -> Result<RootTable> {
        let cache_key = (schema.db_schema.to_string(), schema.table.to_string());
        let qualified = format!("{}.{}", schema.db_schema, schema.table);
        let due = {
            let mut cache = self
                .root_key_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            match cache.get_mut(&cache_key) {
                Some(root) if root.sized_at.elapsed() < self.root_size_refresh => {
                    return Ok(root.clone());
                }
                Some(root) => {
                    root.sized_at = Instant::now();
                    Some(root.clone())
                }
                None => None,
            }
        };
        if let Some(mut root) = due {
            match root_size(&self.pool, &qualified).await {
                Ok(size) => {
                    root.size = size;
                    if let Some(cached) = self
                        .root_key_cache
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .get_mut(&cache_key)
                    {
                        cached.size = size;
                    }
                }
                Err(error) => tracing::debug!(
                    table = %qualified,
                    %error,
                    "reading a root table's size again failed; keeping the size read before",
                ),
            }
            return Ok(root);
        }
        let root = RootTable {
            primary_key: self
                .fetch_primary_key(&schema.db_schema, &schema.table)
                .await?
                .into(),
            size: root_size(&self.pool, &qualified).await?,
            sized_at: Instant::now(),
        };
        self.root_key_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(cache_key, root.clone());
        Ok(root)
    }

    /// Whether `key_columns` are the root table's whole primary key, so a key
    /// matches at most one row (the primary key is cached), and if not how
    /// the rows sharing a key are ordered ([`query::TieBreak`]).
    async fn root_key(
        &self,
        schema: &kernel::IndexSchema,
        key_columns: &[&ColumnName],
    ) -> Result<query::RootKey> {
        let primary_key = self.root_table(schema).await?.primary_key;
        if primary_key.iter().eq(key_columns.iter().copied()) {
            return Ok(query::RootKey::Unique);
        }
        if !primary_key.is_empty() {
            return Ok(query::RootKey::Shared(query::TieBreak::primary_key(
                &primary_key,
            )));
        }
        let source::ColumnUse::Columns(columns) = source::root_columns(schema) else {
            return Ok(query::RootKey::Shared(query::TieBreak::whole_row()));
        };
        // The declared key is ordered by too: rows sharing a key are equal
        // under its `=` but may spell it differently (`1.5`, `1.50`), and a
        // document reading it differs by that spelling. It may name no
        // column (a keyless root keyed by its whole row starts with a
        // warning), so it orders only when the root table has it.
        let mut ordered = Vec::with_capacity(columns.len());
        for column in &columns {
            if Some(column) != schema.primary_key.as_ref()
                || key_columns.contains(&column)
                || self.root_has_column(schema, column).await?
            {
                ordered.push(column);
            }
        }
        Ok(query::RootKey::Shared(query::TieBreak::read_columns(
            ordered,
        )))
    }

    /// Whether the root table has `column`: its type cached when it does,
    /// its absence when it doesn't, until a table's types are forgotten.
    async fn root_has_column(&self, schema: &IndexSchema, column: &ColumnName) -> Result<bool> {
        let key = (
            schema.db_schema.to_string(),
            schema.table.to_string(),
            column.to_string(),
        );
        let generation = self.col_type_cache.generation();
        let known_missing = self
            .missing_root_columns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            == Some(&generation);
        if known_missing {
            return Ok(false);
        }
        match self
            .column_meta(&schema.db_schema, &schema.table, column)
            .await
        {
            Ok(_) => Ok(true),
            Err(SourceError::UnknownColumn(_)) => {
                self.missing_root_columns
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(key, generation);
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    async fn fetch_primary_key(
        &self,
        schema: &DatabaseSchema,
        table: &TableName,
    ) -> Result<Vec<ColumnName>> {
        let names = primary_key_column_names(&self.pool, &format!("{schema}.{table}")).await?;
        names
            .into_iter()
            .map(|name| {
                ColumnName::try_new(name)
                    .map_err(|e| SourceError::Query(format!("invalid primary key column: {e}")))
            })
            .collect()
    }

    /// Resolve every relation table's primary key up front (cached), so the
    /// document query can correlate and join through them.
    async fn relation_pks(
        &self,
        schema: &kernel::IndexSchema,
    ) -> Result<HashMap<String, ColumnName>> {
        let mut tables = Vec::new();
        fields::collect_relation_tables(&schema.fields, &mut tables);
        let unique: HashSet<&TableName> = tables.iter().collect();
        let mut pks = HashMap::new();
        for table in unique {
            pks.insert(
                table.to_string(),
                self.table_primary_key(&schema.db_schema, table).await?,
            );
        }
        Ok(pks)
    }

    /// The type a value compared with a column is cast to: a key read from
    /// it (`$n::<bound>::<type>`, `expr::<type>`) and a filter operand
    /// (`$n::<type>`). It is the column's base type, schema-qualified, with
    /// no modifier. An explicit cast to a size truncates or rounds without an
    /// error (`'k12345678'::varchar(5)` is `k1234`, `1.2345::numeric(10,2)`
    /// is `1.23`, `'101'::bit(5)` is `10100`, `'12:00:00.6'::time(0)` is
    /// `12:00:01`), so a key cast to a size its column no longer has would
    /// match no row, and a filter value past its column's size would match a
    /// row holding another value; no comparison needs the size. The
    /// qualified `typname` also keeps `bpchar` apart from `character` and
    /// `"bit"` apart from `bit`, which as casts mean `char(1)` and `bit(1)`.
    ///
    /// It is the base type, through every domain, when the role may use the
    /// base type's schema (always so for `pg_catalog`, even for a role that
    /// may not run `has_schema_privilege`). When it may not (a domain
    /// `app.dcit` over `ext.citext`, no USAGE on `ext`), a cast to the base
    /// type would fail every query, so the key is cast to the column's
    /// declared type instead, as before the base type was used. That gives
    /// up one thing: a cast to a domain checks the domain's constraints, so
    /// a key that breaks them fails the query instead of matching nothing.
    /// The privilege is read by the same catalog query as the type, cached
    /// and refreshed with it.
    pub(super) async fn key_type(
        &self,
        schema: &DatabaseSchema,
        table: &TableName,
        column: &ColumnName,
    ) -> Result<String> {
        Ok(self
            .column_meta(schema, table, column)
            .await?
            .key_type
            .clone())
    }

    /// The Postgres catalog's view of a column — its cast-ready SQL type and
    /// whether it admits null — cached. An unknown column (or table) is an
    /// error: a field or filter naming one that does not exist is a
    /// misconfiguration.
    async fn column_meta(
        &self,
        schema: &DatabaseSchema,
        table: &TableName,
        column: &ColumnName,
    ) -> Result<Arc<ColumnMeta>> {
        #[cfg(test)]
        tests::COLUMN_LOOKUPS.with(|count| count.set(count.get() + 1));
        if let Some(meta) =
            self.col_type_cache
                .get(schema.as_ref(), table.as_ref(), column.as_ref())
        {
            return Ok(meta);
        }
        // A column a wholly cached table lacks is read again too: it may
        // have been added since, and no `Relation` the stream replays need
        // say so.
        let Some(mut columns) = self.read_table(schema, table).await? else {
            return Err(SourceError::UnknownTable(format!("{schema}.{table}")));
        };
        columns
            .remove(column.as_ref())
            .ok_or_else(|| SourceError::UnknownColumn(format!("{schema}.{table}.{column}")))
    }

    /// Read every column of `schema.table` from the catalog in one query and
    /// cache them all, so the table's other columns cost no query. `None`
    /// when no such table exists.
    async fn read_table(
        &self,
        schema: &DatabaseSchema,
        table: &TableName,
    ) -> Result<Option<HashMap<String, Arc<ColumnMeta>>>> {
        #[cfg(test)]
        tests::TABLE_READS.with(|count| count.set(count.get() + 1));
        let read_at = self.col_type_cache.definitions();
        let probe = !self.privilege_probe_refused.load(Ordering::Relaxed);
        let qualified = format!("{schema}.{table}");
        let binds: [sql::Bind<'_>; 1] = [(&qualified, Type::TEXT)];
        let fetch = |text: &'static str| self.pool.query(Purpose::CATALOG, text, &binds);
        let rows = match fetch(if probe {
            COLUMN_META_SQL
        } else {
            COLUMN_META_SQL_UNPROBED
        })
        .await
        {
            Err(error) if probe && refused_for_privilege(&error) => {
                self.privilege_probe_refused.store(true, Ordering::Relaxed);
                fetch(COLUMN_META_SQL_UNPROBED).await
            }
            other => other,
        }
        .map_err(query_err)?;
        // A table may have no columns, so only an empty answer asks whether
        // the table is there.
        if rows.is_empty() && !self.table_exists(schema, table).await? {
            return Ok(None);
        }
        let columns = rows
            .iter()
            .map(|row| {
                let name: String = sql::get(row, "column_name").map_err(query_err)?;
                Ok((name, Arc::new(column_meta_of(row)?)))
            })
            .collect::<Result<HashMap<_, _>>>()?;
        self.col_type_cache
            .insert_table(schema.as_ref(), table.as_ref(), columns.clone(), read_at);
        Ok(Some(columns))
    }

    /// Whether `schema.table` names a relation, resolved the way a column
    /// lookup resolves it.
    async fn table_exists(&self, schema: &DatabaseSchema, table: &TableName) -> Result<bool> {
        let qualified = format!("{schema}.{table}");
        let row = self
            .pool
            .query_one(
                Purpose::CATALOG,
                "SELECT to_regclass($1) IS NOT NULL",
                &[(&qualified, Type::TEXT)],
            )
            .await
            .map_err(query_err)?;
        sql::get(&row, 0).map_err(query_err)
    }

    /// The [`key_type`](Self::key_type) of every column a value filter
    /// compares against, keyed by `(table, column)`, so the document query
    /// casts each operand to its column's type and never to its size. Covers
    /// relation filters at any depth and the root-table columns named by a
    /// soft-delete `when`.
    async fn filter_column_types(
        &self,
        schema: &IndexSchema,
    ) -> Result<HashMap<(String, String), String>> {
        let mut columns = Vec::new();
        fields::collect_filter_columns(&schema.fields, &mut columns);

        // Soft-delete `when` filters and root filters run against the root table.
        let when = match &schema.soft_delete {
            Some(SoftDelete::Column(c)) => c.when.as_deref(),
            Some(SoftDelete::Field(f)) => f.when.as_deref(),
            None => None,
        };
        let root_filters = schema.filters.as_deref().unwrap_or_default();
        for filter in when.unwrap_or_default().iter().chain(root_filters) {
            if let Filter::ValueOp(value_op) = filter {
                columns.push((&schema.table, &value_op.column));
            }
        }

        let mut types = HashMap::new();
        for (table, column) in columns {
            let key = (table.to_string(), column.to_string());
            if types.contains_key(&key) {
                continue;
            }
            let operand_type = self.key_type(&schema.db_schema, table, column).await?;
            types.insert(key, operand_type);
        }
        Ok(types)
    }

    /// The cache of column types this builder writes its queries from, to
    /// hand to the WAL capture so it can drop a table's entries when the table
    /// changes.
    pub fn column_types(&self) -> ColumnTypes {
        self.col_type_cache.clone()
    }

    /// Whether this builder's connections answer and which of its queries is
    /// slow, to hand to the WAL capture, which watches and reports both.
    pub fn health(&self) -> SourceHealth {
        self.pool.health().clone()
    }

    /// A document query of `index` failed: forget the column types of every
    /// table it reads, since a type that changed under the cache fails it the
    /// same way on every retry otherwise, then report the error
    /// ([`query_failed`]).
    #[cold]
    #[inline(never)]
    fn failed_query(
        &self,
        index: &IndexName,
        schema: &IndexSchema,
        error: SqlError,
    ) -> SourceError {
        self.forget_tables_of(schema);
        query_failed(index, error)
    }

    /// A reverse lookup for `index` failed. A query error forgets the column
    /// types of every table the index reads, as a failed document query does,
    /// and is reported the same way ([`query_failed`]).
    #[cold]
    #[inline(never)]
    fn failed_lookup(
        &self,
        index: &IndexName,
        schema: &IndexSchema,
        error: resolve::LookupError,
    ) -> SourceError {
        match error {
            resolve::LookupError::Source(error) => error,
            resolve::LookupError::Query(error) => {
                self.forget_tables_of(schema);
                query_failed(index, *error)
            }
        }
    }

    fn forget_tables_of(&self, schema: &IndexSchema) {
        let mut tables = vec![schema.table.clone()];
        fields::collect_tables(&schema.fields, &mut tables);
        for table in tables {
            self.col_type_cache
                .forget_table(schema.db_schema.as_ref(), table.as_ref());
        }
    }

    /// The columns `schema`'s documents read whose type shapes the query: those
    /// whose base type is `bytea` or `bytea[]`, and those of an aggregate
    /// expression over numbers, one of them an integer. Any other type keeps
    /// Postgres's own operators: a `date` takes an integer but no `numeric`. Each type comes from the cached catalog
    /// lookup validation already made.
    async fn value_columns(
        &self,
        schema: &IndexSchema,
        pks: &HashMap<String, ColumnName>,
    ) -> Result<query::ValueColumns> {
        let mut columns = Vec::new();
        fields::collect_value_columns(&schema.fields, &schema.table, pks, &mut columns);
        let mut values = query::ValueColumns::default();
        for (table, column) in columns {
            let meta = self.column_meta(&schema.db_schema, &table, &column).await?;
            let kind = if meta.base_name == "bytea" {
                query::Bytes::Scalar
            } else if meta.element_name.as_deref() == Some("bytea") {
                query::Bytes::Array
            } else {
                continue;
            };
            values
                .bytes
                .insert((table.to_string(), column.to_string()), kind);
        }

        let mut expressions = Vec::new();
        fields::collect_expressions(&schema.fields, &mut expressions);
        for (table, expression) in expressions {
            let mut numbers = Vec::new();
            let mut all_numbers = true;
            for column in expression.columns() {
                let meta = self.column_meta(&schema.db_schema, table, column).await?;
                all_numbers &= NUMBER_TYPES.contains(&meta.base_name.as_str());
                let number = query::Number {
                    integer: matches!(meta.base_name.as_str(), "int2" | "int4" | "int8"),
                    type_oid: meta.type_oid,
                };
                numbers.push(((table.to_string(), column.to_string()), number));
            }
            if all_numbers && numbers.iter().any(|(_, number)| number.integer) {
                values.numbers.extend(numbers);
            }
        }
        Ok(values)
    }

    /// Set in `types` the [`key_type`](Self::key_type) of each root-table key
    /// column, so the keyed lookup can cast every `$n` to it. The keys come
    /// back from Postgres as values (a `uuid` as a string, say); without the
    /// cast the re-bound `$n` is `text` and `uuid = text` has no operator.
    async fn add_key_column_types(
        &self,
        schema: &IndexSchema,
        columns: &[&ColumnName],
        types: &mut HashMap<(String, String), String>,
    ) -> Result<()> {
        for column in columns {
            let key_type = self
                .key_type(&schema.db_schema, &schema.table, column)
                .await?;
            types.insert((schema.table.to_string(), column.to_string()), key_type);
        }
        Ok(())
    }
}

impl PgDocumentBuilder {
    /// One change's documents, of every index or of one `scope`'s. A path
    /// that ends on a link's value, which may spell the root key
    /// differently, adds it to `links` instead (see
    /// [`reads_root_from_a_link`](Self::reads_root_from_a_link)).
    ///
    /// An index is resolved whole or not at all, by the one loop body, so
    /// the two scopes together are the unscoped answer.
    #[tracing::instrument(
        name = "pg.resolve",
        level = "debug",
        skip_all,
        fields(table = table.as_ref()),
        err,
    )]
    async fn resolve_change(
        &self,
        table: &TableName,
        key: &RowKey,
        before: Option<&RowImage>,
        after: Option<&RowImage>,
        scope: Option<ResolveScope>,
        resolution: &mut Resolution,
    ) -> Result<Vec<DocumentId>> {
        let mut ids = Vec::new();
        // Only `Roots` leaves indexes that may read the table unlooked at.
        let mut read = scope == Some(ResolveScope::Roots);
        let mut skipped = 0_usize;
        let mut unaddressed = 0_usize;
        let diff = RowDiff::new(key, before, after);
        for (name, schema) in self.spec.indexes() {
            let is_root = schema.table == *table;
            read |= is_root;
            if scope.is_some_and(|scope| (scope == ResolveScope::Roots) != is_root) {
                continue;
            }
            let mut own = None;
            if is_root {
                if key.has_null() {
                    unaddressed += 1;
                    self.warn_keyless_root(schema, table, key);
                } else if self.reads.root(name).touched_by(&diff) {
                    ids.push(DocumentId {
                        index: name.clone(),
                        key: key.clone(),
                    });
                    if let (Some(pk_column), [(column, value)]) =
                        (&schema.primary_key, key.0.as_slice())
                        && column == pk_column
                    {
                        own = Some(value);
                    }
                } else {
                    skipped += 1;
                }
            }

            let paths = self.reads.paths(name, table);
            if paths.is_empty() {
                continue;
            }
            read = true;
            let Some(pk_column) = schema.primary_key.as_ref() else {
                tracing::warn!(
                    index = %name, table = %table,
                    "cannot reverse-resolve: index has no primary_key",
                );
                continue;
            };

            // A row that is its own ancestor must not re-emit its own id.
            let mut seen: HashSet<kernel::GenericValue> = own.into_iter().cloned().collect();
            let mut roots = Vec::new();
            for path in paths {
                if !path.columns.touched_by(&diff) {
                    skipped += 1;
                    continue;
                }
                let steps = path.address.steps(&schema.fields).ok_or_else(|| {
                    SourceError::Query("internal: a path's address is not in its index".into())
                })?;
                let found = match self
                    .resolve_path(schema, table, key, before, &steps, &mut resolution.lookups)
                    .await
                {
                    Ok(found) => found,
                    Err(error) => return Err(self.failed_lookup(name, schema, error)),
                };
                if let Some(link) = self
                    .reads_root_from_a_link(schema, pk_column, path, &steps)
                    .await?
                {
                    resolution.links.add(name, link, found);
                } else {
                    roots.extend(found);
                }
            }
            for root in roots {
                if seen.insert(root.clone()) {
                    ids.push(DocumentId {
                        index: name.clone(),
                        key: RowKey(vec![(pk_column.clone(), root)]),
                    });
                }
            }
        }
        if skipped > 0 {
            tracing::trace!(skipped, "update changed no column these documents read");
        }
        if unaddressed > 0 {
            tracing::debug!(
                unaddressed,
                "a change whose key has a null part addresses no document of its own"
            );
        }
        if !read {
            self.warn_unread(table);
        }
        tracing::trace!(documents = ids.len(), "resolved affected documents");
        Ok(ids)
    }

    /// `ids` plus the documents `links` name, read back as the root rows' own
    /// keys, deduplicated. Only for a change with links: `ids` alone are
    /// already unique, one set per index.
    async fn with_root_keys(
        &self,
        ids: Vec<DocumentId>,
        Resolution { links, mut lookups }: Resolution,
    ) -> Result<Vec<DocumentId>> {
        let mut seen = HashSet::new();
        let mut out: Vec<DocumentId> = ids
            .into_iter()
            .filter(|id| seen.insert(id.clone()))
            .collect();
        for id in self.read_root_links(links, &mut lookups).await? {
            if seen.insert(id.clone()) {
                out.push(id);
            }
        }
        Ok(out)
    }
}

/// The Postgres source's view of its own catalog. The index mapping is derived
/// from the self-describing schema in [`kernel`]; this is the one
/// store-specific piece used for *validation* — how Postgres types and
/// constrains a column — so a declared schema can be checked against the live
/// database.
#[async_trait]
impl Catalog for PgDocumentBuilder {
    async fn column(
        &self,
        schema: &DatabaseSchema,
        table: &TableName,
        column: &ColumnName,
    ) -> Result<ColumnInfo> {
        let meta = self.column_meta(schema, table, column).await?;
        Ok(ColumnInfo {
            sql_type: meta.sql_type.clone(),
            base_type: meta.base_type.clone(),
            nullable: meta.nullable,
        })
    }

    async fn has_table(&self, schema: &DatabaseSchema, table: &TableName) -> Result<bool> {
        if self
            .col_type_cache
            .has_table(schema.as_ref(), table.as_ref())
        {
            return Ok(true);
        }
        Ok(self.read_table(schema, table).await?.is_some())
    }

    /// A view's, a materialized view's and a foreign table's columns carry no
    /// enforced `NOT NULL`: Postgres reports them nullable whatever they hold
    /// (a foreign table's declared `NOT NULL` is trusted, not enforced, and
    /// reads as not null, so it never asks).
    async fn tracks_nullability(&self, schema: &DatabaseSchema, table: &TableName) -> Result<bool> {
        let qualified = format!("{schema}.{table}");
        let row = self
            .pool
            .query_first(
                Purpose::CATALOG,
                "SELECT relkind::text FROM pg_class WHERE oid = to_regclass($1)",
                &[(&qualified, Type::TEXT)],
            )
            .await
            .map_err(query_err)?;
        let kind: Option<String> = match row {
            Some(row) => sql::get(&row, 0).map_err(query_err)?,
            None => None,
        };
        Ok(!matches!(kind.as_deref(), Some("v" | "m" | "f")))
    }

    async fn primary_key(
        &self,
        schema: &DatabaseSchema,
        table: &TableName,
    ) -> Result<Option<Vec<ColumnName>>> {
        self.fetch_primary_key(schema, table).await.map(Some)
    }

    async fn reads_key(
        &self,
        schema: &DatabaseSchema,
        table: &TableName,
        column: &ColumnName,
    ) -> Result<bool> {
        let meta = self.column_meta(schema, table, column).await?;
        Ok(value::KEY_TYPES.contains(&meta.base_name.as_str()))
    }

    async fn accepts_transforms(
        &self,
        schema: &DatabaseSchema,
        table: &TableName,
        column: &ColumnName,
        transforms: &[Transform],
        element: bool,
    ) -> Result<bool> {
        let meta = self.column_meta(schema, table, column).await?;
        let sql_type = if element {
            element_type(meta.base_type.as_deref().unwrap_or(&meta.sql_type))
        } else {
            meta.sql_type.clone()
        };
        self.probe(query::transform_probe(&sql_type, transforms))
            .await
    }

    async fn compares(
        &self,
        schema: &DatabaseSchema,
        (link_table, link_column): (&TableName, &ColumnName),
        (key_table, key_column): (&TableName, &ColumnName),
    ) -> Result<bool> {
        let link = self.column_meta(schema, link_table, link_column).await?;
        let key = self.column_meta(schema, key_table, key_column).await?;
        let pair = (link.sql_type.clone(), key.sql_type.clone());
        let cached = self
            .comparison_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&pair)
            .cloned();
        if let Some(answer) = cached {
            return answer.map_err(SourceError::Unchecked);
        }
        let probe = query::comparison_probe(&pair.0, &pair.1);
        let answer = match self.probe(probe).await {
            Ok(compares) => Ok(compares),
            Err(SourceError::Unchecked(reason)) => Err(reason),
            Err(other) => return Err(other),
        };
        self.comparison_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(pair, answer.clone());
        answer.map_err(SourceError::Unchecked)
    }
}

impl PgDocumentBuilder {
    /// Run a table-free `probe`, in one round trip (the simple protocol, no
    /// prepared statement): `false` when Postgres has no function or
    /// operator for it. The probe casts to a column's type, which needs USAGE
    /// on the type's schema; reading the column does not. So only "no such
    /// function" is a verdict, and any other refusal leaves it unknown:
    /// [`SourceError::Unchecked`] with Postgres's message, which validation
    /// reports as a skipped check.
    async fn probe(&self, probe: query::SqlString) -> Result<bool> {
        let error = match self
            .pool
            .batch_execute(Purpose::CATALOG, probe.as_str())
            .await
        {
            Ok(()) => return Ok(true),
            Err(error) => error,
        };
        let Some(server) = error.server() else {
            return Err(query_err(error));
        };
        if [SqlState::UNDEFINED_FUNCTION, SqlState::AMBIGUOUS_FUNCTION].contains(server.code()) {
            return Ok(false);
        }
        Err(SourceError::Unchecked(server.message().to_owned()))
    }
}

/// The base types whose arithmetic takes a `numeric` operand.
const NUMBER_TYPES: [&str; 6] = ["int2", "int4", "int8", "numeric", "float4", "float8"];

/// The SQLSTATEs of a schema the database no longer matches: no such
/// function (`42883`), an expression of another type than its place takes
/// (`42804`), no such column (`42703`) or table (`42P01`).
const SCHEMA_MISMATCHES: [SqlState; 4] = [
    SqlState::UNDEFINED_FUNCTION,
    SqlState::DATATYPE_MISMATCH,
    SqlState::UNDEFINED_COLUMN,
    SqlState::UNDEFINED_TABLE,
];

/// The SQLSTATEs, outside class 22, of Postgres refusing a value: a
/// function's `RAISE EXCEPTION` (`P0001`), a value past one of Postgres's own
/// limits such as 1 GB (`54000`), a value breaking its domain's check
/// (`23514`).
const REFUSED_VALUES: [SqlState; 3] = [
    SqlState::RAISE_EXCEPTION,
    SqlState::PROGRAM_LIMIT_EXCEEDED,
    SqlState::CHECK_VIOLATION,
];

/// Whether Postgres refused `error` for a privilege the role lacks.
pub(crate) fn refused_for_privilege(error: &SqlError) -> bool {
    error.sqlstate() == Some(&SqlState::INSUFFICIENT_PRIVILEGE)
}

/// One table's column metadata, read from a row of `column_meta_sql!`.
fn column_meta_of(row: &tokio_postgres::Row) -> Result<ColumnMeta> {
    let sql_type: String = sql::get(row, "sql_type").map_err(query_err)?;
    let type_oid: i64 = sql::get(row, "type_oid").map_err(query_err)?;
    let base_type: Option<String> = sql::get(row, "base_type").map_err(query_err)?;
    let not_null: bool = sql::get(row, "not_null").map_err(query_err)?;
    let relation_oid: i64 = sql::get(row, "relation_oid").map_err(query_err)?;
    Ok(ColumnMeta {
        base_type: base_type.filter(|base| *base != sql_type),
        base_name: sql::get(row, "base_name").map_err(query_err)?,
        element_name: sql::get(row, "element_name").map_err(query_err)?,
        deterministic: sql::get(row, "deterministic").map_err(query_err)?,
        sql_type,
        type_oid: u32::try_from(type_oid).unwrap_or_default(),
        type_mod: sql::get(row, "type_mod").map_err(query_err)?,
        key_type: sql::get(row, "key_type").map_err(query_err)?,
        nullable: !not_null,
        relation_oid: u32::try_from(relation_oid).unwrap_or_default(),
        in_partition_key: sql::get(row, "in_partition_key").map_err(query_err)?,
    })
}

/// The catalog lookup behind the column-type cache: every column of the
/// table named by `$1`, with `$usable` saying
/// whether the role may use the base type's schema. `format_type` yields a
/// canonical, re-parseable type name, so it can be dropped straight into a
/// `$n::<type>` cast. `attnotnull` is the column's NOT NULL constraint.
/// `base_type` follows a domain through `typbasetype` to the first type that
/// is no domain, and `base_name` names that type. For an array,
/// `element_name` names its element type the same way (`typelem`, then every
/// domain), so an array of a domain over `bytea` reads as one of `bytea`.
/// `collisdeterministic` is read through `to_jsonb` because Postgres before
/// 12 has no such column (and only deterministic collations).
macro_rules! column_meta_sql {
    ($usable:literal) => {
        concat!(
            "SELECT a.attname::text AS column_name, \
                    format_type(a.atttypid, a.atttypmod) AS sql_type, \
                    a.atttypid::int8 AS type_oid, a.atttypmod AS type_mod, \
                    b.base_type, b.base_name, el.element_name, \
                    CASE WHEN b.base_usable THEN b.base_key ELSE ( \
                      SELECT quote_ident(dn.nspname) || '.' || quote_ident(dt.typname) \
                      FROM pg_type dt JOIN pg_namespace dn ON dn.oid = dt.typnamespace \
                      WHERE dt.oid = a.atttypid \
                    ) END AS key_type, \
                    coalesce((SELECT (to_jsonb(c) ->> 'collisdeterministic')::boolean \
                              FROM pg_collation c WHERE c.oid = a.attcollation), \
                             true) AS deterministic, \
                    a.attnotnull AS not_null, a.attrelid::int8 AS relation_oid, \
                    EXISTS (SELECT FROM pg_partitioned_table p \
                            WHERE p.partrelid = a.attrelid \
                              AND a.attnum = ANY (p.partattrs::int2[])) \
                      AS in_partition_key \
             FROM pg_attribute a, LATERAL ( \
                    WITH RECURSIVE d(oid, typmod) AS ( \
                         SELECT a.atttypid, a.atttypmod \
                       UNION ALL \
                         SELECT t.typbasetype, t.typtypmod \
                         FROM pg_type t JOIN d ON t.oid = d.oid WHERE t.typtype = 'd' \
                    ) SELECT format_type(d.oid, d.typmod) AS base_type, \
                             t.typname::text AS base_name, t.oid AS base_oid, \
                             quote_ident(n.nspname) || '.' || quote_ident(t.typname) \
                               AS base_key, ",
            $usable,
            " AS base_usable \
                      FROM d JOIN pg_type t ON t.oid = d.oid \
                      JOIN pg_namespace n ON n.oid = t.typnamespace \
                      WHERE t.typtype <> 'd' \
                  ) b \
             LEFT JOIN LATERAL ( \
                    WITH RECURSIVE e(oid) AS ( \
                         SELECT a.typelem FROM pg_type a \
                         WHERE a.oid = b.base_oid AND a.typelem <> 0 AND a.typlen = -1 \
                       UNION ALL \
                         SELECT t.typbasetype FROM pg_type t JOIN e ON t.oid = e.oid \
                         WHERE t.typtype = 'd' \
                    ) SELECT t.typname::text AS element_name \
                      FROM e JOIN pg_type t ON t.oid = e.oid WHERE t.typtype <> 'd' \
                  ) el ON true \
             WHERE a.attrelid = to_regclass($1) \
               AND a.attnum > 0 AND NOT a.attisdropped"
        )
    };
}

/// `column_meta_sql!` probing the base type's schema with
/// `has_schema_privilege`.
const COLUMN_META_SQL: &str = column_meta_sql!("has_schema_privilege(n.oid, 'USAGE')");

/// `column_meta_sql!` for a role that may not run `has_schema_privilege`
/// (EXECUTE revoked): a key or operand is cast to its declared type, as the
/// cast before the base type was used could be, unless the base type is in
/// `pg_catalog`, which every role may use. A domain over `varchar(5)` keeps
/// its size in its declared type, and the cast to it would cut the value.
const COLUMN_META_SQL_UNPROBED: &str = column_meta_sql!("n.nspname = 'pg_catalog'");

#[async_trait]
impl DocumentBuilder for PgDocumentBuilder {
    async fn resolve(
        &self,
        table: &TableName,
        key: &RowKey,
        before: Option<&RowImage>,
        after: Option<&RowImage>,
    ) -> Result<Vec<DocumentId>> {
        let mut resolution = Resolution::default();
        let ids = self
            .resolve_change(table, key, before, after, None, &mut resolution)
            .await?;
        if resolution.links.is_empty() {
            return Ok(ids);
        }
        self.with_root_keys(ids, resolution).await
    }

    async fn resolve_scope(
        &self,
        scope: ResolveScope,
        table: &TableName,
        key: &RowKey,
        before: Option<&RowImage>,
        after: Option<&RowImage>,
    ) -> Result<Vec<DocumentId>> {
        let mut resolution = Resolution::default();
        let ids = self
            .resolve_change(table, key, before, after, Some(scope), &mut resolution)
            .await?;
        if resolution.links.is_empty() {
            return Ok(ids);
        }
        self.with_root_keys(ids, resolution).await
    }

    #[tracing::instrument(
        name = "pg.build",
        level = "debug",
        skip_all,
        fields(index = id.index.as_ref()),
        err,
    )]
    async fn build(&self, id: &DocumentId) -> Result<Document> {
        let schema = self
            .spec
            .schema(&id.index)
            .ok_or_else(|| SourceError::Query(format!("unknown index `{}`", id.index)))?;

        if let Ok(document) = self.build_one(id, schema).await? {
            return Ok(document);
        }
        self.forget_tables_of(schema);
        self.build_one(id, schema).await?.map_err(|stale| {
            SourceError::Query(format!(
                "index `{}`: a document failed again after its column types were read afresh: {}",
                id.index,
                stale.reason()
            ))
        })
    }

    #[tracing::instrument(name = "pg.build_many", level = "debug", skip_all, fields(ids = ids.len()))]
    async fn build_many(&self, ids: &[DocumentId]) -> Result<Vec<Document>> {
        let _whole = SourceBuild(
            ids.first().map_or("", |id| id.index.as_ref()),
            std::time::Instant::now(),
            ids.len() as u64,
        );
        let mut out = Vec::with_capacity(ids.len());
        for ((index_name, key), group) in keyed_groups(ids) {
            let schema = self
                .spec
                .schema(index_name)
                .ok_or_else(|| SourceError::Query(format!("unknown index `{index_name}`")))?;
            let columns = batch_columns(schema, key);
            self.build_keyed(index_name, schema, &columns, &group, &mut out)
                .await?;
        }
        Ok(out)
    }

    fn backfill_indexes(&self) -> Vec<IndexName> {
        self.spec.indexes().map(|(name, _)| name.clone()).collect()
    }

    fn root_tables(&self) -> Vec<(IndexName, TableName)> {
        self.spec
            .indexes()
            .map(|(name, schema)| (name.clone(), schema.table.clone()))
            .collect()
    }

    #[tracing::instrument(name = "pg.last_key", level = "debug", skip_all, fields(%index))]
    async fn last_key(&self, index: &IndexName) -> Result<Option<RowKey>> {
        self.greatest_key(index).await
    }

    #[tracing::instrument(name = "pg.estimated_keys", level = "debug", skip_all, fields(%index))]
    async fn estimated_keys(&self, index: &IndexName) -> Result<Option<u64>> {
        self.estimated_rows(index).await
    }

    #[tracing::instrument(name = "pg.keys", level = "debug", skip_all, fields(%index, limit))]
    async fn keys(
        &self,
        index: &IndexName,
        after: Option<&RowKey>,
        through: &RowKey,
        limit: usize,
        scope: KeyScope,
    ) -> Result<KeyPage> {
        self.key_page(index, after, through, limit, scope).await
    }

    async fn walk_mark(&self, index: &IndexName, key: &RowKey) -> Result<Option<String>> {
        self.mark_of(index, key).await
    }

    async fn resume_after(&self, index: &IndexName, mark: &str) -> Result<Option<RowKey>> {
        self.resumed_key(index, mark).await
    }

    async fn compare_keys(
        &self,
        index: &IndexName,
        a: &RowKey,
        b: &RowKey,
    ) -> Result<Option<std::cmp::Ordering>> {
        self.walk_order(index, a, b).await
    }

    async fn index_mappings(&self) -> Result<Vec<IndexMapping>> {
        // The schema is self-describing, so the mapping is projected from it
        // without touching the database.
        Ok(self.spec.index_mappings())
    }
}

pub(super) fn query_err(error: SqlError) -> SourceError {
    SourceError::Query(error.to_string())
}

/// A query `index` runs failed. Two kinds of failure name the index and what
/// to do, since no retry fixes them:
///
/// - The database no longer has what the schema reads (a column, a table, an
///   `=` between a link and its key): `flusso check` names the field.
/// - Postgres refused a value it read. The error doesn't say whose: Postgres
///   may run a raw filter or a view on rows no document reads, so no document
///   is blamed and `on_error` isn't asked.
pub(super) fn query_failed(index: &IndexName, error: SqlError) -> SourceError {
    match error.sqlstate() {
        Some(code) if SCHEMA_MISMATCHES.contains(code) => SourceError::Query(format!(
            "{error}: the database no longer matches index `{index}`; `flusso check` names \
             the field"
        )),
        Some(code) if refuses_a_value(code) => SourceError::Query(format!(
            "{error}: Postgres refused a value while reading index `{index}`. The index waits \
             and tries again whatever its `on_error` says, since Postgres doesn't say which \
             document it is. Usual causes: a raw filter, a view or a function that fails on \
             some row"
        )),
        _ => query_err(error),
    }
}

/// Whether the SQLSTATE `code` is Postgres refusing a value: a data exception
/// (class 22), a value past one of its limits, an error a function
/// raises, or a domain's check.
///
/// <https://www.postgresql.org/docs/current/errcodes-appendix.html>
fn refuses_a_value(code: &SqlState) -> bool {
    code.code().starts_with("22") || REFUSED_VALUES.contains(code)
}

/// Primary-key column names of a table, in index order. `$1` binds the
/// qualified `schema.table` (cast to `regclass`).
pub(crate) const PRIMARY_KEY_SQL: &str = "SELECT a.attname AS name \
     FROM pg_index i \
     JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = ANY(i.indkey) \
     WHERE i.indrelid = $1::regclass AND i.indisprimary";

/// Whether a table is partitioned. `$1` binds the qualified `schema.table`
/// (cast to `regclass`).
pub(crate) const IS_PARTITIONED_SQL: &str =
    "SELECT relkind = 'p' FROM pg_class WHERE oid = $1::regclass";

/// A table's size: whether it is partitioned, its own pages, and for a
/// partitioned table its leaf partitions, through every level of
/// sub-partitioning, and the pages they hold together; and the server's
/// version, which decides with them how a batch reads the table. `$1` binds
/// the qualified `schema.table` (cast to `regclass`).
const ROOT_SIZE_SQL: &str = "SELECT c.relkind = 'p', greatest(c.relpages, 0)::int8, \
     count(l.oid), coalesce(sum(greatest(l.relpages, 0)), 0)::int8, \
     current_setting('server_version_num')::int4 \
     FROM pg_class c \
     LEFT JOIN LATERAL pg_partition_tree(c.oid) t ON c.relkind = 'p' AND t.isleaf \
     LEFT JOIN pg_class l ON l.oid = t.relid \
     WHERE c.oid = $1::regclass \
     GROUP BY c.oid";

/// Fetch the raw primary-key column-name strings for the table `qualified`
/// names: `schema.table` as the builder holds it, or `"schema"."table"` as
/// the replication stream quotes it, both read by `::regclass`. Callers apply
/// their own policy for an invalid name, a missing key, or a composite key.
pub(crate) async fn primary_key_column_names(pool: &Pool, qualified: &str) -> Result<Vec<String>> {
    let rows = pool
        .query(
            Purpose::CATALOG,
            PRIMARY_KEY_SQL,
            &[(&qualified, Type::TEXT)],
        )
        .await
        .map_err(query_err)?;
    let mut names = Vec::with_capacity(rows.len());
    for row in &rows {
        names.push(sql::get::<String>(row, "name").map_err(query_err)?);
    }
    Ok(names)
}

/// Whether `qualified` names a partitioned table, in either form
/// [`primary_key_column_names`] reads.
pub(crate) async fn is_partitioned(pool: &Pool, qualified: &str) -> Result<bool> {
    let row = pool
        .query_one(
            Purpose::CATALOG,
            IS_PARTITIONED_SQL,
            &[(&qualified, Type::TEXT)],
        )
        .await
        .map_err(query_err)?;
    sql::get(&row, 0).map_err(query_err)
}

/// The size of the table `qualified` names.
async fn root_size(pool: &Pool, qualified: &str) -> Result<RootSize> {
    let row = pool
        .query_one(Purpose::CATALOG, ROOT_SIZE_SQL, &[(&qualified, Type::TEXT)])
        .await
        .map_err(query_err)?;
    let partitioned: bool = sql::get(&row, 0).map_err(query_err)?;
    let pages: i64 = sql::get(&row, 1).map_err(query_err)?;
    let leaves: i64 = sql::get(&row, 2).map_err(query_err)?;
    let leaf_pages: i64 = sql::get(&row, 3).map_err(query_err)?;
    let server_version: i32 = sql::get(&row, 4).map_err(query_err)?;
    Ok(RootSize {
        partitions: partitioned.then(|| query::Leaves {
            count: usize::try_from(leaves).unwrap_or(0),
            pages: u64::try_from(leaf_pages).unwrap_or(0),
        }),
        pages: u64::try_from(pages).unwrap_or(0),
        server_version: u32::try_from(server_version).unwrap_or(u32::MAX),
    })
}

/// The type of an array column's elements, as a transform probe casts to:
/// the `[]` column's base type, or `text` for a `json`/`jsonb` column, whose
/// string elements a document query transforms as text.
fn element_type(column_type: &str) -> String {
    match column_type.trim().strip_suffix("[]") {
        Some(base) => base.trim().to_owned(),
        None => "text".to_owned(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
