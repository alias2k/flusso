//! SQL generation.
//!
//! The document query assembles a whole nested document **server-side** in one
//! round-trip: `json_build_object` for each level, relations as correlated
//! subqueries (`json_agg` for to-many, a scalar subquery for to-one and
//! aggregates), so nested relations never trigger extra queries. Existence and
//! soft-delete fold into the `WHERE`. Reverse-resolution queries (one selected
//! column, filtered by a key) live here too.
//!
//! Identifiers come from `nutype`-validated schema types (so quoting them is
//! injection-safe); every data value is a bound `$n` parameter.
//!
//! This module is split into:
//!
//! - this file — the [`SqlString`] safety wrapper and the entry queries
//!   ([`document_query`], [`documents_query`], [`reverse_query`],
//!   [`reverse_many_query`]).
//! - [`params`](mod@params) — the values bound to them, each declared as the
//!   type its text names.
//! - [`builder`] — the [`Builder`] that assembles the nested
//!   `json_build_object` for a document's field tree.
//! - [`sql`] — the pure SQL-string fragments (quoting, value expressions,
//!   `ORDER BY`/`LIMIT`/aggregate helpers).

use std::collections::{BTreeMap, HashMap};

use kernel::{
    ColumnName, DatabaseSchema, Filter, GenericValue, IndexSchema, SoftDelete, TableName, Transform,
};
use source::document::KeyScope;
use source::{Result, SourceError};
use tokio_postgres::types::Type;

use builder::Builder;
use sql::{qcol, qident, qtable};

pub(super) use sql::UNDECODABLE;

mod builder;
mod params;
mod sql;

pub(super) use params::{binds, param, params};

#[cfg(test)]
mod proptests;
#[cfg(test)]
mod tests;

const ROOT: &str = "root";

/// The column the batched build selects, beside each document, the 1-based
/// position (a `bigint`) of the requested key the row matched.
pub(super) const DOC_POSITION: &str = "doc_position";

/// The column a batched build paired by key selects beside each document:
/// the row's key, as [`key_select`](super::value::key_select) renders it.
pub(super) const DOC_KEY: &str = "doc_key";

/// The batched build's names one level out from the root: the built rows,
/// the rows paired with positions, the numbered list of requested keys, and
/// its columns. The document and its raw filters are built a level in, where
/// the root table is the only `FROM` item, so no name here can meet one of
/// the user's: a batch looking each key up ([`Pairing::PerKey`]) has the
/// requested keys in scope there too, behind the root's own names.
const BUILT: &str = "flusso_built";
const PAIRED: &str = "flusso_paired";
const NUMBERED: &str = "flusso_numbered";
const KEYS: &str = "flusso_requested";
const KEY: &str = "flusso_key";
const POSITION: &str = "flusso_position";
/// The alias of the requested keys a root key of several columns is looked
/// up in.
const MEMBERS: &str = "flusso_keys";
/// The one column of [`MEMBERS`] where a semi-join reads it ([`member_of`]).
const MEMBER: &str = "flusso_member";

/// Whether the declared root key is the root table's whole primary key, so a
/// key matches at most one row. A root without one (no primary key, a
/// composite one, a partitioned table keyed with its partition column, a
/// view) still starts, with a warning; a key several of its rows share builds
/// the row its [`TieBreak`] orders first, in a batched and a single build
/// alike.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RootKey {
    Unique,
    Shared(TieBreak),
}

/// How a batch writes its keys, decided per chunk from facts known when the
/// statement is built ([`KeyForm::for_batch`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyForm {
    /// Placeholders in an array constructor, padded to a power of two
    /// ([`key_constructor`]). Postgres sees every key: it knows the batch's
    /// length, so a generic plan of a small batch is cached, and it prunes
    /// a root partitioned by its key under a generic plan too.
    Constructor,
    /// One array parameter per kind group and key column ([`key_arrays`]):
    /// a short statement bound in one go, which costs a large batch less
    /// than placeholders do. Postgres takes such an array for ten elements
    /// and can't prune partitions by it at run time, so a partitioned root
    /// gets it only where each key is looked up on its own
    /// ([`Pairing::PerKey`]), which prunes by the key's values.
    Parameters,
}

/// How a batched statement finds each requested key's row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pairing {
    /// The root is read once for every key, then joined to the keys numbered
    /// by position ([`documents_query`]'s two levels), or paired by value
    /// ([`documents_by_key_query`]).
    Join,
    /// Each requested key is looked up on its own, in a lateral subquery
    /// ([`per_key`]): a probe of the key's index pruned to the key's
    /// partition. Joined, a partitioned root is read worse: a row-value `IN`
    /// scans every partition, and `= ANY(…)` probes every partition a key
    /// lives in with the whole list, so its cost grows with the keys times
    /// the partitions they reach.
    PerKey,
    /// [`Join`](Self::Join), with the root restricted to the keys by a
    /// semi-join over them unnested ([`member_of`]) where `Join` filters it
    /// by `= ANY(…)` ([`among`]): Postgres hashes the keys once and reads
    /// the root once, however many keys the batch holds. Only for a root of
    /// a few pages ([`RootLayout::hashed`]): on a larger one the semi-join
    /// is an index probe per key, where `= ANY(…)` is one index condition.
    Hashed,
}

impl Pairing {
    /// The fewest keys a constructor's kind group is padded to.
    fn least_group(self) -> usize {
        match self {
            Self::Join | Self::Hashed => 1,
            Self::PerKey => PER_KEY_LEAST,
        }
    }

    /// The most placeholders a constructor writes per key and column: a
    /// group of one key padded to [`least_group`](Self::least_group), or any
    /// group doubled by its padding to a power of two.
    fn most_pad(self) -> usize {
        self.least_group().max(2)
    }
}

/// Below this many keys a batch writes them as a constructor: Postgres takes
/// an array parameter for ten elements, so a smaller batch would look cheaper
/// planned afresh every call.
const SMALL_BATCH: usize = 16;

/// The fewest keys a kind group of a constructor holds, pads included, where
/// each key is looked up on its own ([`Pairing::PerKey`]). Postgres keeps a
/// statement's plan only once a generic one looks no costlier than the plans
/// made for the values sent, and it takes the positions' array parameter for
/// ten elements: with fewer than eight it expects fewer probes from the
/// values, so it plans the statement over every partition on every call.
const PER_KEY_LEAST: usize = 8;

/// The fewest ids of one key column a batch looks up per key
/// ([`Pairing::PerKey`]), whatever the root's partitions. Below it the
/// statement's fixed cost (it opens and locks every partition, and each of
/// its plans covers them all) outweighs what the probes save: measured on
/// Postgres 16 and 18 over 4 and 16 partitions, a batch of 8 ids is where
/// per key first ties or wins.
const PER_KEY_FLOOR: usize = 8;

/// How many partitions one id of a batch pays for: a batch of one key column
/// is looked up per key from a quarter as many ids as the root has
/// partitions. The fixed cost above grows with the partitions; measured on
/// Postgres 16 and 18, per key first ties or wins at 16 ids over 64
/// partitions and at 128 over 512.
const PER_KEY_PARTITIONS_PER_ID: usize = 4;

/// How many pages the average leaf partition must exceed for a batch of one
/// key column to be looked up per key ([`Pairing::PerKey`]). A probe of a
/// smaller partition is planned as a sequential scan of it, so every id
/// filters the whole partition where the join reads it once. With default
/// cost settings Postgres 14, 16 and 18 alike take the index from about 450
/// rows in 3 pages (narrow rows) to 8 pages (rows of a quarter page, where a
/// scan filters under forty rows), so past 8 pages a narrow-row leaf is three
/// times the size where the choice flips. A root never analysed or vacuumed
/// has no pages on record and stays joined.
const PER_KEY_LEAF_PAGES: u64 = 8;

/// The most pages an unpartitioned root holds for a batch of one key column
/// to restrict it by a semi-join ([`Pairing::Hashed`]). Postgres before
/// [`INDEXED_SMALL_ROOTS_FROM`] reads a root this small in full with the key
/// list as a row filter, which a kept plan searches key by key for every
/// row. Within 16 pages the semi-join is one scan of the root joined to the
/// keys hashed once; from about 20 pages of narrow rows the planner turns it
/// into an index probe per key, where `= ANY(…)` is one index condition.
const SMALL_ROOT_PAGES: u64 = 16;

/// The first `server_version_num` whose planner reads a root of a few pages
/// by its key index for `= ANY(…)` (Postgres 17): from it the semi-join has
/// nothing to fix, and reading the whole root to hash it costs more than the
/// index does, so every batch keeps `= ANY(…)` there.
const INDEXED_SMALL_ROOTS_FROM: u32 = 170_000;

/// A partitioned root's leaf partitions, as the catalog had them when the
/// root was last read: partitions added and rows written since only shift
/// where [`RootLayout::per_key_from`] cuts, never which rows a batch finds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Leaves {
    /// How many there are, through every level of sub-partitioning.
    pub(super) count: usize,
    /// Their pages together (`pg_class.relpages`, so as of the last
    /// `VACUUM` or `ANALYZE`; 0 before any).
    pub(super) pages: u64,
}

/// How a batch's root table is laid out, as far as the form of a batch
/// depends on it ([`KeyForm::for_batch`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RootLayout {
    /// The root table's leaf partitions, `None` for a table that isn't
    /// partitioned.
    pub(super) partitions: Option<Leaves>,
    /// Whether the batch's key columns are the root's whole primary key
    /// ([`RootKey::Unique`]). On a partitioned root they then hold every
    /// column it is partitioned by, at every level: Postgres takes no other
    /// primary key there.
    pub(super) unique_key: bool,
    /// The root table's own pages (`pg_class.relpages`, so as of the last
    /// `VACUUM` or `ANALYZE`; 0 before any, and for a partitioned table,
    /// which stores no rows itself).
    pub(super) pages: u64,
    /// The server's `server_version_num` (160004 for 16.4).
    pub(super) server_version: u32,
}

impl RootLayout {
    pub(super) fn new(
        partitions: Option<Leaves>,
        (pages, server_version): (u64, u32),
        root_key: &RootKey,
    ) -> Self {
        Self {
            partitions,
            unique_key: *root_key == RootKey::Unique,
            pages,
            server_version,
        }
    }

    /// Whether a batch of `keys` ids of one key column restricts this root
    /// by a semi-join ([`Pairing::Hashed`]): [`SMALL_BATCH`] keys or more, on
    /// a server before [`INDEXED_SMALL_ROOTS_FROM`], on an unpartitioned root
    /// of 1 to [`SMALL_ROOT_PAGES`] pages whose whole primary key the column
    /// is.
    ///
    /// Fewer keys keep `= ANY(…)`: reading the whole root for a handful of
    /// keys costs more than the index a kept plan may take for them (ten
    /// `citext` keys of a 1,000-row root took a fifth longer semi-joined). A
    /// root with no pages on record may be of any size and keeps it too, as
    /// does one whose key several rows share.
    fn hashed(self, keys: usize) -> bool {
        keys >= SMALL_BATCH
            && self.server_version < INDEXED_SMALL_ROOTS_FROM
            && self.partitions.is_none()
            && self.unique_key
            && (1..=SMALL_ROOT_PAGES).contains(&self.pages)
    }

    fn partitioned(self) -> bool {
        self.partitions.is_some()
    }

    /// The fewest ids of one key column this root looks up per key, `None`
    /// where it never does: an unpartitioned root, one whose key several
    /// rows share (no key names a partition, so a lookup per key would probe
    /// every partition once per key), or one whose average leaf is within
    /// [`PER_KEY_LEAF_PAGES`].
    fn per_key_from(self) -> Option<usize> {
        let leaves = self.partitions.filter(|_| self.unique_key)?;
        let count = u64::try_from(leaves.count).unwrap_or(u64::MAX);
        if leaves.pages <= PER_KEY_LEAF_PAGES.saturating_mul(count) {
            return None;
        }
        Some(PER_KEY_FLOOR.max(leaves.count.div_ceil(PER_KEY_PARTITIONS_PER_ID)))
    }
}

/// The most parameters one statement binds: the protocol counts them in an
/// unsigned 16-bit field.
pub(super) const MAX_PARAMS: usize = 65_535;

impl KeyForm {
    /// How a batch of `keys` ids keyed by `columns` columns writes them and
    /// finds their rows, or `None` where each id builds alone, as cheaply as
    /// the batch would plan.
    ///
    /// - One column, on a partitioned root whose whole primary key it is
    ///   (so the root is partitioned by it) and whose average leaf is past
    ///   [`PER_KEY_LEAF_PAGES`], from [`RootLayout::per_key_from`] ids (8,
    ///   or a quarter of the root's partitions where that is more): looked
    ///   up per key, a constructor
    ///   under [`SMALL_BATCH`] keys and parameters from there on.
    /// - One column, [`SMALL_BATCH`] keys or more, on a server before
    ///   Postgres 17, on an unpartitioned root of 1 to [`SMALL_ROOT_PAGES`]
    ///   pages whose whole primary key it is: parameters, joined, the root
    ///   restricted by a semi-join ([`Pairing::Hashed`]).
    /// - One column otherwise: joined; a constructor for a partitioned root
    ///   (pruning reads its keys one by one) and for fewer than
    ///   [`SMALL_BATCH`] keys, parameters otherwise. A partitioned root
    ///   keyed by a column it isn't partitioned by stays here at every
    ///   size.
    /// - Several columns: one id builds alone, its plan pruned to one
    ///   partition when it is planned. More are a constructor under
    ///   [`SMALL_BATCH`] keys and parameters from there on: joined on an
    ///   unpartitioned root, looked up per key on a partitioned one, where
    ///   the join's row-value `IN` would scan every partition.
    pub(super) fn for_batch(
        root: RootLayout,
        keys: usize,
        columns: usize,
    ) -> Option<(Self, Pairing)> {
        if columns <= 1 {
            if root.per_key_from().is_some_and(|from| keys >= from) {
                let form = if keys < SMALL_BATCH {
                    Self::Constructor
                } else {
                    Self::Parameters
                };
                return Some((form, Pairing::PerKey));
            }
            let form = if root.partitioned() || keys < SMALL_BATCH {
                Self::Constructor
            } else {
                Self::Parameters
            };
            let pairing = if root.hashed(keys) {
                Pairing::Hashed
            } else {
                Pairing::Join
            };
            return Some((form, pairing));
        }
        if keys < 2 {
            return None;
        }
        let form = if keys < SMALL_BATCH {
            Self::Constructor
        } else {
            Self::Parameters
        };
        let pairing = if root.partitioned() {
            Pairing::PerKey
        } else {
            Pairing::Join
        };
        Some((form, pairing))
    }

    /// The most parameters a batch of `keys` ids of `columns` key columns
    /// binds for its keys in this form. A constructor binds at most two
    /// placeholders per key and column (each kind group padded to a power of
    /// two), or [`PER_KEY_LEAST`] where every key is a kind group of its own
    /// padded to that many, and one array of positions; parameters bind one
    /// array per kind group and column, and one of positions per group when
    /// there are several, so at worst a group per key.
    fn key_params(self, pairing: Pairing, keys: usize, columns: usize) -> usize {
        let columns = columns.max(1);
        match self {
            Self::Constructor => pairing.most_pad() * keys * columns + 1,
            Self::Parameters => keys * (columns + 1),
        }
    }
}

/// The most ids of `columns` key columns one batched statement takes on a
/// root laid out as `root`, given the `fixed` parameters its
/// document and filters bind: the largest power of two up to `most` whose
/// keys fit in [`MAX_PARAMS`] in the form a chunk of that many takes, and in
/// the constructor a remainder under [`SMALL_BATCH`] takes.
pub(super) fn chunk_len(most: usize, root: RootLayout, columns: usize, fixed: usize) -> usize {
    let within = |keys: usize| {
        KeyForm::for_batch(root, keys, columns).is_none_or(|(form, pairing)| {
            form.key_params(pairing, keys, columns) + fixed <= MAX_PARAMS
        })
    };
    let fits = |keys: usize| within(keys) && within(keys.min(SMALL_BATCH) - 1);
    let mut keys = most.max(1).next_power_of_two();
    if keys > most {
        keys /= 2;
    }
    while keys > 1 && !fits(keys) {
        keys /= 2;
    }
    keys.max(1)
}

/// What a batched statement is built for: whether its root key is unique,
/// how it writes its keys, and how it finds their rows.
#[derive(Debug, Clone, Copy)]
pub(super) struct Shape<'a> {
    pub(super) root_key: &'a RootKey,
    pub(super) form: KeyForm,
    pub(super) pairing: Pairing,
}

/// How the rows sharing a key are ordered to pick the one that builds: an
/// `ORDER BY` list over the root row. It reads no column the document
/// doesn't read, so a wide column the document leaves alone is never fetched:
///
/// - [`primary_key`](Self::primary_key): the table's own primary key, which is
///   unique, so the order is total.
/// - [`read_columns`](Self::read_columns), for a root without one (a keyless
///   table, a view): the text of every root column the document reads, the
///   declared key included (rows sharing it may spell it differently).
///   Rows that tie there build the same document.
/// - [`whole_row`](Self::whole_row): the whole row's text, only where the
///   columns read are unknown (a raw filter).
///
/// When there is nothing to order by (the document reads no root column but
/// the key, which every competing row shares), any row answers: no term is
/// rendered, so no caller can write an empty `ORDER BY`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TieBreak(Option<String>);

impl TieBreak {
    pub(super) fn primary_key(columns: &[ColumnName]) -> Self {
        Self::of(columns.iter().map(|column| qcol(ROOT, column)))
    }

    /// Each text is compared under `"C"`: a text column keeps its own
    /// collation through the cast, and a nondeterministic one (`Ab` and `ab`
    /// equal) would leave rows that differ tied.
    pub(super) fn read_columns<'a>(columns: impl IntoIterator<Item = &'a ColumnName>) -> Self {
        let mut columns: Vec<&ColumnName> = columns.into_iter().collect();
        columns.sort_by(|a, b| a.as_ref().cmp(b.as_ref()));
        Self::of(
            columns
                .into_iter()
                .map(|column| format!("{}::text COLLATE \"C\"", qcol(ROOT, column))),
        )
    }

    pub(super) fn whole_row() -> Self {
        Self(Some(format!("ROW({}.*)::text COLLATE \"C\"", qident(ROOT))))
    }

    /// The terms in order; none (the document reads no root column but the
    /// key) means every row sharing a key builds the same document, so any
    /// one answers and nothing is ordered.
    fn of(terms: impl Iterator<Item = String>) -> Self {
        let terms: Vec<String> = terms.collect();
        Self((!terms.is_empty()).then(|| terms.join(", ")))
    }

    /// `ORDER BY` terms after the key, each led by a comma; empty for any row.
    fn after_key(&self) -> String {
        self.0
            .as_ref()
            .map_or_else(String::new, |terms| format!(", {terms}"))
    }

    /// The `ORDER BY` terms; `None` when any row answers.
    fn terms(&self) -> Option<&str> {
        self.0.as_deref()
    }
}

/// A single build's query (from [`document_query`]) reading the row a shared
/// key picks: the one `tie_break` orders first, or as it is when any row
/// answers.
pub(super) fn first_row(query: SqlString, tie_break: &TieBreak) -> SqlString {
    match &tie_break.0 {
        Some(terms) => SqlString::new(format!("{} ORDER BY {terms} LIMIT 1", query.0)),
        None => query,
    }
}

/// The columns whose type shapes how the document query reads their value, by
/// `(table, column)`.
#[derive(Debug, Clone, Default)]
pub(super) struct ValueColumns {
    /// The columns whose base type is `bytea` or `bytea[]`. The query renders
    /// them as hex text itself, so what a document holds never depends on the
    /// session's `bytea_output`.
    pub(super) bytes: HashMap<(String, String), Bytes>,
    /// Every column of an aggregate expression over numbers, at least
    /// one an integer. Ordered, so a statement's text is the same every time.
    pub(super) numbers: BTreeMap<(String, String), Number>,
}

/// A column of an aggregate expression computed in `numeric`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Number {
    /// Whether Postgres computes over it in integers.
    pub(super) integer: bool,
    /// Its own type, which the query checks it still has.
    pub(super) type_oid: u32,
}

/// Which `bytea` a [`ValueColumns`] column holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Bytes {
    Scalar,
    Array,
}

/// SQL assembled by this module's query builder, ready to hand to the pool as
/// [`as_str`](Self::as_str).
///
/// Everything built here is dynamic, so this type is the single audit point:
/// a value of `SqlString` asserts that the SQL was assembled the safe way —
/// identifiers come from `nutype`-validated schema types (so quoting them is
/// injection-safe) and every data value is a bound `$n` parameter, never
/// formatted into the string. Construct it only from query-builder output.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct SqlString(String);

impl SqlString {
    fn new(sql: String) -> Self {
        Self(sql)
    }

    pub(super) fn as_str(&self) -> &str {
        &self.0
    }

    /// Any text, for tests that need a statement without building one.
    #[cfg(test)]
    pub(in crate::document) fn of(sql: &str) -> Self {
        Self(sql.to_owned())
    }
}

/// The alias a backfill page selects each key under.
pub(super) const KEY_PAGE_KEY: &str = "key";

/// The alias of a page's "at or before the walk's bound" flag.
pub(super) const KEY_PAGE_WITHIN: &str = "within";
/// The result column saying whether a key's row is a document of the index:
/// not soft-deleted, and kept by the root filters.
pub(super) const KEY_PAGE_KEPT: &str = "kept";

/// A [`key_page_query`] statement.
#[derive(Debug)]
pub(super) struct KeyWindow {
    pub(super) sql: SqlString,
    /// What the filters bind, before the cursor and the bound.
    pub(super) filters: Vec<GenericValue>,
    /// Whether the index leaves rows out, so each row carries
    /// [`KEY_PAGE_KEPT`].
    pub(super) filtered: bool,
}

/// The operators a backfill walk orders and compares its keys by, as SQL:
/// the root key's btree operators written schema-qualified
/// (`OPERATOR(ext.<)`), or bare (`<`) when the role may not name them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WalkOperators {
    pub(super) less: String,
    pub(super) greater: String,
    pub(super) at_most: String,
}

impl WalkOperators {
    /// The operators the search path finds, for a key whose own the role
    /// may not name.
    pub(super) fn bare() -> Self {
        Self {
            less: "<".to_owned(),
            greater: ">".to_owned(),
            at_most: "<=".to_owned(),
        }
    }

    /// The btree operators of `schema` (quoted already): `<`, `>`, `<=`.
    pub(super) fn qualified(schema: &str) -> Self {
        let named = |op: &str| format!("OPERATOR({schema}.{op})");
        Self {
            less: named("<"),
            greater: named(">"),
            at_most: named("<="),
        }
    }
}

/// How a key is read and compared in a walk: its type to cast to, its base
/// type's name (for its text), and the walk's operators.
#[derive(Debug, Clone, Copy)]
pub(super) struct WalkKey<'a> {
    pub(super) column: &'a ColumnName,
    pub(super) key_type: &'a str,
    pub(super) base_name: &'a str,
    pub(super) operators: &'a WalkOperators,
}

/// A window of a backfill's key walk (see `keys.rs`): up to `limit` of the
/// root's keys after `after`, in key order, each with whether it is at or
/// before `through` and, when the index leaves rows out, whether its row is
/// a document ([`KEY_PAGE_KEPT`]). `after` (when there is one) then `through`
/// are the two parameters after the filters' ([`KeyWindow::filters`]).
/// Under [`KeyScope::Every`] no row is left out, whatever the index filters:
/// the statement is the one an index with no filter reads. So it is for an
/// index that leaves rows out by raw SQL ([`leaves_out_by_raw_sql`]).
///
/// Which rows are documents is [`document_query`]'s own condition, the same
/// fragments over the same `root` alias: the soft-delete predicate and the
/// root filters. A key is kept exactly when its build would find a row.
///
/// Both the bound and that condition are in the select list, not the
/// `WHERE`. The bound: as a second range condition a generic plan would
/// take the range for a small one and sort it, every page. The condition:
/// in the `WHERE`, a filter Postgres expects few rows of makes every page a
/// scan of the table and a sort of what matched, so an estimate that is far
/// off costs a scan of the table per page. Here the statement is planned as
/// the unfiltered one, whatever the filters are. Only identifiers, the key
/// type (from the catalog), the operators (from the catalog), raw filters
/// (from the schema) and the limit are written into the text; every value
/// is a parameter.
/// Whether the index's root filters or soft-delete condition hold raw SQL.
///
/// Raw SQL can change its answer with no change the index resolves
/// (`root.expires_at > now()`, a table the index doesn't read). A live
/// upsert written before the walk reaches its row is then corrected only by
/// the walk building that row and finding no document, so such an index's
/// walk reads every key.
pub(super) fn leaves_out_by_raw_sql(schema: &IndexSchema) -> bool {
    let raw = |filters: Option<&[Filter]>| {
        filters
            .unwrap_or_default()
            .iter()
            .any(|filter| matches!(filter, Filter::Raw(_)))
    };
    let when = match &schema.soft_delete {
        Some(SoftDelete::Field(marker)) => marker.when.as_deref(),
        Some(SoftDelete::Column(marker)) => marker.when.as_deref(),
        None => None,
    };
    raw(schema.filters.as_deref()) || raw(when)
}

pub(super) fn key_page_query(
    schema: &IndexSchema,
    key: WalkKey<'_>,
    col_types: &HashMap<(String, String), String>,
    after: Option<&GenericValue>,
    through: &GenericValue,
    limit: usize,
    scope: KeyScope,
) -> Result<KeyWindow> {
    let cast = |value: &GenericValue| {
        sql::key_cast(value, key.key_type).ok_or_else(|| {
            SourceError::Query(format!("a backfill page can't bind the key {value:?}"))
        })
    };
    let (pks, values) = (HashMap::new(), ValueColumns::default());
    let mut builder = Builder {
        db: &schema.db_schema,
        pks: &pks,
        col_types,
        values: &values,
        params: Vec::new(),
        seq: 0,
    };
    let (soft_deleted, root_filters) = match scope {
        KeyScope::Every => (None, String::new()),
        KeyScope::Documents if leaves_out_by_raw_sql(schema) => (None, String::new()),
        KeyScope::Documents => (
            builder.soft_delete_predicate(schema)?,
            builder.filters(schema.filters.as_deref(), ROOT, &schema.table)?,
        ),
    };
    let filter_params = builder.params;
    let kept = match (soft_deleted, root_filters.is_empty()) {
        (None, true) => String::new(),
        (Some(predicate), _) => {
            format!(", ((NOT ({predicate}){root_filters}) IS TRUE) AS \"{KEY_PAGE_KEPT}\"")
        }
        (None, false) => format!(", ((true{root_filters}) IS TRUE) AS \"{KEY_PAGE_KEPT}\""),
    };
    let column = qident(key.column.as_ref());
    let select = super::value::key_select(&column, KEY_PAGE_KEY, key.key_type, key.base_name);
    let table = qtable(&schema.db_schema, &schema.table);
    // The alias the filters name, only where there are filters.
    let (alias, ordered) = if kept.is_empty() {
        (String::new(), walk_order_column(&table, &column))
    } else {
        (
            format!(" AS \"{ROOT}\""),
            walk_order_column(&qident(ROOT), &column),
        )
    };
    let ops = key.operators;
    let mut next = filter_params.len();
    let bound = match after {
        None => String::new(),
        Some(after) => {
            next += 1;
            format!(" WHERE {column} {} ${next}{}", ops.greater, cast(after)?)
        }
    };
    let through_param = next + 1;
    let sql = SqlString::new(format!(
        "SELECT {select}, ({column} {} ${through_param}{}) AS \"{KEY_PAGE_WITHIN}\"{kept} \
         FROM {table}{alias}{bound} ORDER BY {ordered} USING {} LIMIT {limit}",
        ops.at_most,
        cast(through)?,
        ops.less,
    ));
    Ok(KeyWindow {
        sql,
        filters: filter_params,
        filtered: !kept.is_empty(),
    })
}

/// Whether `$1` comes before `$2`, and `$2` before `$1`, in the walk's own
/// order (see `keys.rs`): neither is equal.
pub(super) fn compare_keys_query(
    key: WalkKey<'_>,
    collation: Option<&str>,
    a: &GenericValue,
    b: &GenericValue,
) -> Result<SqlString> {
    let cast = |value: &GenericValue| {
        sql::key_cast(value, key.key_type)
            .ok_or_else(|| SourceError::Query(format!("a backfill can't bind the key {value:?}")))
    };
    // Compared under the key index's collation, as the pages compare the
    // column: a bare cast would take the database's default.
    let collate = collation
        .map(|name| format!(" COLLATE {name}"))
        .unwrap_or_default();
    let (a, b) = (
        format!("{}{collate}", cast(a)?),
        format!("{}{collate}", cast(b)?),
    );
    let less = &key.operators.less;
    Ok(SqlString::new(format!(
        "SELECT ($1{a} {less} $2{b}) AS \"before\", ($2{b} {less} $1{a}) AS \"after\""
    )))
}

/// The root's greatest key, by the walk's own order (see `keys.rs`).
pub(super) fn last_key_query(schema: &IndexSchema, key: WalkKey<'_>) -> SqlString {
    let column = qident(key.column.as_ref());
    let select = super::value::key_select(&column, KEY_PAGE_KEY, key.key_type, key.base_name);
    let table = qtable(&schema.db_schema, &schema.table);
    let ordered = walk_order_column(&table, &column);
    SqlString::new(format!(
        "SELECT {select} FROM {table} ORDER BY {ordered} USING {} LIMIT 1",
        key.operators.greater
    ))
}

/// The key column as a walk's `ORDER BY` names it: qualified by its
/// relation. A bare name there is taken for an output column of the same
/// name first, and the statements select `key`, `within` and `kept`: a root
/// keyed by a column of one of those names would be ordered by that output,
/// and its walk would skip rows.
fn walk_order_column(relation: &str, column: &str) -> String {
    format!("{relation}.{column}")
}

/// A query that applies `transforms` to a `NULL` of `sql_type` (a column's
/// `format_type`) exactly as a document query applies them to the column.
/// Postgres resolves the functions the same way, so it fails where a transform
/// does not take the type. It reads no table, so it takes no lock.
pub(super) fn transform_probe(sql_type: &str, transforms: &[Transform]) -> SqlString {
    SqlString::new(format!(
        "SELECT {}",
        sql::transformed(format!("NULL::{sql_type}"), transforms)
    ))
}

/// A query that compares a `NULL` of `link_type` with a `NULL` of
/// `key_type` (each a column's `format_type`) exactly as a document query
/// joins a link column to its key. Postgres resolves the `=` the same way, so
/// it fails where the two types don't compare. It reads no table, so it takes
/// no lock.
pub(super) fn comparison_probe(link_type: &str, key_type: &str) -> SqlString {
    SqlString::new(format!("SELECT NULL::{link_type} = NULL::{key_type}"))
}

/// Build the single query that assembles one document, given its key. Returns
/// the SQL (selecting one `json` column named `document`) and its bound params.
pub(super) fn document_query(
    schema: &IndexSchema,
    key: &[(ColumnName, GenericValue)],
    pks: &HashMap<String, ColumnName>,
    col_types: &HashMap<(String, String), String>,
    values: &ValueColumns,
) -> Result<(SqlString, Vec<GenericValue>)> {
    let mut builder = Builder {
        db: &schema.db_schema,
        pks,
        col_types,
        values,
        params: Vec::new(),
        seq: 0,
    };

    let object = builder.document(schema)?;

    let mut conditions = Vec::new();
    for (column, value) in key {
        let placeholder = builder.key_placeholder(value.clone(), &schema.table, column)?;
        conditions.push(format!("{} = {placeholder}", qcol(ROOT, column)));
    }
    if let Some(predicate) = builder.soft_delete_predicate(schema)? {
        conditions.push(format!("NOT ({predicate})"));
    }
    if conditions.is_empty() {
        conditions.push("true".to_owned());
    }
    // Root filters scope which rows are documents at all; a row outside the
    // set returns nothing → a tombstone, exactly like soft-delete.
    let root_filters = builder.filters(schema.filters.as_deref(), ROOT, &schema.table)?;

    let sql = format!(
        "SELECT {object} AS \"document\" FROM {} AS \"{ROOT}\" WHERE {}{root_filters}",
        qtable(&schema.db_schema, &schema.table),
        conditions.join(" AND "),
    );
    Ok((SqlString::new(sql), builder.params))
}

/// Build a single query that assembles every document whose root key is one
/// of `keys`. `keys` holds `columns.len()` values per requested id, in the
/// order of `columns` (the id's own key columns), one id after the other.
/// Each row carries, under [`DOC_POSITION`], the 1-based position of the id
/// it matched; an id no root row matches simply doesn't come back, which the
/// caller reads as a tombstone.
///
/// Two levels:
///
/// - **Inside**, the root rows are read as [`document_query`] reads one,
///   with soft delete and root filters: one column is
///   `root.pk = ANY(ARRAY[$n::<bound>::<key type>, …])`, one scan of the
///   primary key index, rows in key order, or on a root of a few pages
///   ([`Pairing::Hashed`]) `root.pk IN (SELECT … FROM unnest(<that array>))`,
///   one scan of the root hash-joined to the keys; several are
///   `(root.a, root.b) IN (SELECT * FROM unnest(<one array per column>))`,
///   each value cast as a single build casts it. The document is built here,
///   where the root table is the only relation in scope, so a raw filter's
///   unqualified name resolves as in a single build.
/// - **One level out**, the same keys, unnested beside their positions, are
///   joined to the built rows on the same `=` per column. Postgres decides
///   which row answers which id, with no Rust mirror of its casts, and a row
///   answering several positions (the same key read as `int4` and as `int8`)
///   comes back once per position. The root is scanned once.
///
/// The join is a `FULL JOIN`, which Postgres runs only as a hash or merge
/// join. As an inner or left join the planner may pick a nested loop: over a
/// materialized batch of wide documents rescanned per requested key (it sizes
/// a document at a few bytes, so the loop looks free while it spills to disk
/// and reads the batch back per key), or over the key list rebuilt per row.
/// A requested key no row answers is dropped one level further out, whose
/// `OFFSET 0` keeps the planner from reading the `IS NOT NULL` back into the
/// join, which would make it a `LEFT JOIN` again.
///
/// [`RootKey::Shared`]: the inner level keeps one row per key, the one its
/// [`TieBreak`] orders first, as [`first_row`] does for a single build. A key
/// Postgres refuses to cast fails the statement, so the whole batch, as a
/// single build of it fails.
///
/// The pairing costs a light document about a quarter of its build, so a
/// batch whose keys pair by value (`matching::pairs_by_key`) runs the inner
/// level alone instead: [`documents_by_key_query`].
///
/// The first key column is `flusso_key`/`doc_key`; the second and later are
/// numbered (`flusso_key_2`, `doc_key_2`).
///
/// A shape of [`Pairing::PerKey`] is one level instead ([`per_key`]), with
/// the same result columns.
pub(super) fn documents_query(
    schema: &IndexSchema,
    columns: &[ColumnName],
    keys: &[GenericValue],
    pks: &HashMap<String, ColumnName>,
    col_types: &HashMap<(String, String), String>,
    values: &ValueColumns,
    shape: Shape<'_>,
) -> Result<(SqlString, Vec<GenericValue>)> {
    batched(schema, columns, keys, (pks, col_types, values), shape, None)
}

/// How a key column a batch pairs by value is read back: its key type and
/// its base type's name ([`key_select`](super::value::key_select)).
pub(super) type ReadBack<'a> = (&'a str, &'a str);

/// The batched build of [`documents_query`] when every requested key pairs
/// with its row by value: each column's `=` is identity (`key_type`'s base
/// `base_name`, a deterministic collation) and every value is of the kind
/// its column reads back as. Main's own query: the inner level alone,
/// selecting each key column under [`doc_key_alias`] beside the document,
/// with no join.
pub(super) fn documents_by_key_query(
    schema: &IndexSchema,
    columns: &[ColumnName],
    keys: &[GenericValue],
    pks: &HashMap<String, ColumnName>,
    col_types: &HashMap<(String, String), String>,
    values: &ValueColumns,
    (shape, read_back): (Shape<'_>, &[ReadBack<'_>]),
) -> Result<(SqlString, Vec<GenericValue>)> {
    batched(
        schema,
        columns,
        keys,
        (pks, col_types, values),
        shape,
        Some(read_back),
    )
}

/// The alias a batch paired by key selects its `at`th key column under:
/// [`DOC_KEY`], then `doc_key_2`, `doc_key_3`, ….
pub(super) fn doc_key_alias(at: usize) -> std::borrow::Cow<'static, str> {
    numbered(DOC_KEY, at)
}

/// `name` for the first column, `name_<n>` (1-based) for the others.
fn numbered(name: &'static str, at: usize) -> std::borrow::Cow<'static, str> {
    match at {
        0 => std::borrow::Cow::Borrowed(name),
        _ => std::borrow::Cow::Owned(format!("{name}_{}", at + 1)),
    }
}

/// What the catalog says that a document query needs: relation keys, column
/// types, and the columns whose type shapes how they are read.
type Catalog<'a> = (
    &'a HashMap<String, ColumnName>,
    &'a HashMap<(String, String), String>,
    &'a ValueColumns,
);

/// [`documents_query`] (`by_key` `None`) or [`documents_by_key_query`].
fn batched(
    schema: &IndexSchema,
    columns: &[ColumnName],
    keys: &[GenericValue],
    (pks, col_types, values): Catalog<'_>,
    Shape {
        root_key,
        form,
        pairing,
    }: Shape<'_>,
    by_key: Option<&[ReadBack<'_>]>,
) -> Result<(SqlString, Vec<GenericValue>)> {
    if pairing == Pairing::PerKey && by_key.is_some() {
        return Err(SourceError::Query(
            "internal: a batch looked up per key is never paired by value".into(),
        ));
    }
    if columns.is_empty() || keys.is_empty() || !keys.len().is_multiple_of(columns.len()) {
        return Err(SourceError::Query(
            "internal: a batch's keys don't fill its key columns".into(),
        ));
    }
    let mut builder = Builder {
        db: &schema.db_schema,
        pks,
        col_types,
        values,
        params: Vec::new(),
        seq: 0,
    };

    // Build the object first: its filters push the leading `$n` params, exactly
    // as `document_query` does, so the key placeholders that follow come after.
    let object = builder.document(schema)?;

    let with_positions = by_key.is_none();
    let groups = KindGroup::of(keys, columns.len())?;
    let requested = match form {
        KeyForm::Constructor => {
            let padding = (pairing.least_group(), with_positions);
            key_constructor(&mut builder, groups, &schema.table, columns, padding)?
        }
        KeyForm::Parameters => {
            key_arrays(&mut builder, groups, &schema.table, columns, with_positions)?
        }
    };
    let root_columns: Vec<String> = columns.iter().map(|column| qcol(ROOT, column)).collect();
    let root_key_list = root_columns.join(", ");
    let mut predicate = match (pairing, root_columns.as_slice()) {
        (Pairing::PerKey, _) => root_columns
            .iter()
            .enumerate()
            .map(|(at, root_column)| {
                format!("{root_column} = \"{KEYS}\".\"{}\"", numbered(KEY, at))
            })
            .collect::<Vec<_>>()
            .join(" AND "),
        (Pairing::Join, [root_pk]) => {
            among(root_pk, &requested.member, requested.converted.as_deref())
        }
        (Pairing::Hashed, [root_pk]) => member_of(root_pk, &requested.member),
        (Pairing::Join | Pairing::Hashed, _) => {
            format!("({root_key_list}) IN ({})", requested.member)
        }
    };
    if let Some(soft_delete) = builder.soft_delete_predicate(schema)? {
        predicate = format!("{predicate} AND NOT ({soft_delete})");
    }
    // Root filters: a requested key outside the set comes back as no row,
    // which the caller reads as a tombstone.
    let root_filters = builder.filters(schema.filters.as_deref(), ROOT, &schema.table)?;
    predicate.push_str(&root_filters);

    let table = qtable(&schema.db_schema, &schema.table);
    if pairing == Pairing::PerKey {
        within_a_statement(&builder.params)?;
        let rows = requested
            .rows
            .ok_or_else(|| SourceError::Query("internal: positions not built".into()))?;
        let read =
            format!("SELECT {object} AS \"document\" FROM {table} AS \"{ROOT}\" WHERE {predicate}");
        let sql = per_key(&rows, columns.len(), &read, root_key);
        return Ok((SqlString::new(sql), builder.params));
    }
    let key_out = match by_key {
        Some(read_back) => {
            if read_back.len() != columns.len() {
                return Err(SourceError::Query(
                    "internal: a key column without its read-back type".into(),
                ));
            }
            root_columns
                .iter()
                .zip(read_back)
                .enumerate()
                .map(|(at, (root_column, (key_type, base_name)))| {
                    super::value::key_select(root_column, &doc_key_alias(at), key_type, base_name)
                })
                .collect::<Vec<_>>()
                .join(", ")
        }
        None => root_columns
            .iter()
            .enumerate()
            .map(|(at, root_column)| format!("{root_column} AS \"{}\"", numbered(KEY, at)))
            .collect::<Vec<_>>()
            .join(", "),
    };
    let built = match (root_key, by_key) {
        (RootKey::Unique, Some(_)) => format!(
            "SELECT {key_out}, {object} AS \"document\" FROM {table} AS \"{ROOT}\" WHERE {predicate}"
        ),
        // `OFFSET 0` keeps the level a scan of its own: pulled up into the
        // join, the planner may probe the root once per requested key.
        (RootKey::Unique, None) => format!(
            "SELECT {key_out}, {object} AS \"document\" \
             FROM {table} AS \"{ROOT}\" WHERE {predicate} OFFSET 0"
        ),
        (RootKey::Shared(tie_break), _) => format!(
            "SELECT DISTINCT ON ({root_key_list}) {key_out}, {object} AS \"document\" \
             FROM {table} AS \"{ROOT}\" WHERE {predicate} ORDER BY {root_key_list}{}",
            tie_break.after_key()
        ),
    };
    within_a_statement(&builder.params)?;
    if by_key.is_some() {
        return Ok((SqlString::new(built), builder.params));
    }
    let key_names: Vec<String> = (0..columns.len())
        .map(|at| format!("\"{}\"", numbered(KEY, at)))
        .collect();
    let matched = key_names
        .iter()
        .map(|name| format!("\"{BUILT}\".{name} = \"{KEYS}\".{name}"))
        .collect::<Vec<_>>()
        .join(" AND ");
    let paired = format!(
        "SELECT \"{KEYS}\".\"{POSITION}\" AS \"{DOC_POSITION}\", \"{BUILT}\".\"document\" \
         FROM ({built}) AS \"{BUILT}\" \
         FULL JOIN {rows} AS \"{KEYS}\"({}, \"{POSITION}\") \
         ON {matched} OFFSET 0",
        key_columns(columns.len()),
        rows = requested
            .rows
            .ok_or_else(|| SourceError::Query("internal: positions not built".into()))?,
    );
    let sql = format!(
        "SELECT \"{DOC_POSITION}\", \"document\" FROM ({paired}) AS \"{PAIRED}\" \
         WHERE \"{PAIRED}\".\"document\" IS NOT NULL"
    );
    Ok((SqlString::new(sql), builder.params))
}

/// Refuses a statement binding more than [`MAX_PARAMS`] parameters.
fn within_a_statement(params: &[GenericValue]) -> Result<()> {
    if params.len() > MAX_PARAMS {
        return Err(SourceError::Query(format!(
            "internal: a batch binds {} parameters, past the {MAX_PARAMS} a statement takes",
            params.len()
        )));
    }
    Ok(())
}

/// The batched statement of [`Pairing::PerKey`]: the requested keys (`rows`,
/// `columns` key columns and the position) joined laterally to `read`, the
/// single build's query with each root key column compared with the
/// requested row's. An id no row answers gives no row, which the caller reads
/// as a tombstone.
///
/// Postgres runs it as a nested loop over the keys into the root's key index,
/// pruned to each key's partition as the loop reaches it: what a single build
/// of each id reads, in one statement. The document is built inside the
/// lateral, where the root table is the only `FROM` item, so its names are
/// found before the requested keys' own.
///
/// [`RootKey::Shared`]: of the rows sharing a key, the one its [`TieBreak`]
/// orders first, as [`first_row`] picks for a single build.
fn per_key(rows: &str, columns: usize, read: &str, root_key: &RootKey) -> String {
    // HAZARD: the `OFFSET 0` and the `LIMIT 1` are what keep this a probe per
    // key. Without one of them Postgres pulls the subquery up into a hash
    // join that scans every partition of the root.
    let fence = match root_key {
        RootKey::Unique => " OFFSET 0".to_owned(),
        RootKey::Shared(tie_break) => match tie_break.terms() {
            Some(terms) => format!(" ORDER BY {terms} LIMIT 1"),
            None => " LIMIT 1".to_owned(),
        },
    };
    format!(
        "SELECT \"{KEYS}\".\"{POSITION}\" AS \"{DOC_POSITION}\", \"{BUILT}\".\"document\" \
         FROM {rows} AS \"{KEYS}\"({}, \"{POSITION}\") \
         CROSS JOIN LATERAL ({read}{fence}) AS \"{BUILT}\"",
        key_columns(columns),
    )
}

/// A batch's requested keys as SQL: `member`, what the root's key is looked
/// up in (the array [`among`] reads for one column, the rows a row-value
/// `IN (…)` reads for several), `rows`, a `FROM` item of the key columns
/// and the position, and `converted`: where `member` holds an array
/// parameter cast to another type than it is bound as, the type the key
/// column is compared as.
#[derive(Debug)]
struct KeyList {
    member: String,
    rows: Option<String>,
    converted: Option<String>,
}

/// The condition that `column` equals one of the keys of `member`, an array:
/// `= ANY(…)`, which Postgres takes as an index condition or as a filter of
/// the rows it scans.
///
/// A filter is evaluated whole for each row, and in a plan kept for every
/// call nothing over a parameter is folded. So an array parameter cast to
/// another element type is cast again per row, a copy of the array even
/// between types stored alike (`text` to `varchar`). Postgres filters a table
/// of a few pages that way, taking the array for ten elements.
///
/// `converted` names the type the column is compared as when `member` holds
/// such a cast. The array is then read through a sub-select,
/// `= ANY((SELECT (member)::<type>[])::<type>[])`: Postgres runs it once per
/// statement and hands the scan its result, already of the type the
/// comparison reads, so no cast is left on the row's side. The outer cast
/// only makes the sub-select an expression (a bare `ANY((SELECT …))`
/// compares with the sub-select's rows). It is still one array condition, so
/// a table worth its index is searched through it as before, and Postgres
/// 18 still finds neighbouring keys in one index search.
///
/// An array bound as the column's own type has no cast to repeat and is
/// `= ANY(member)`. Where the key type is a domain (written only for a role
/// that may not use its base type's schema) Postgres still relabels the
/// array for the base type's comparison per row.
fn among(column: &str, member: &str, converted: Option<&str>) -> String {
    match converted {
        Some(compared) => {
            format!("{column} = ANY((SELECT ({member})::{compared}[])::{compared}[])")
        }
        None => format!("{column} = ANY({member})"),
    }
}

/// The condition that `column` equals one of the keys of `member`, an array,
/// as a semi-join over the array unnested: Postgres unnests it once per
/// statement, hashes the keys and joins the rows it scans to them, where
/// [`among`]'s filter searches the array for every row. The comparison is
/// [`among`]'s own: the column's `=` against a key cast to the column's key
/// type.
///
/// For a table of a few pages only: on a larger one Postgres runs it as an
/// index probe per key, and never as the one index condition `= ANY(…)` is.
fn member_of(column: &str, member: &str) -> String {
    format!(
        "{column} IN (SELECT \"{MEMBER}\" FROM unnest({member}) AS \"{MEMBERS}\"(\"{MEMBER}\"))"
    )
}

/// The ids of a batch whose key parts are all bound as the same types, in a
/// fixed order of those types: each id's values (one per key column) and the
/// 1-based position it was requested at.
#[derive(Debug)]
struct KindGroup<'k> {
    kinds: Vec<Type>,
    keys: Vec<&'k [GenericValue]>,
    positions: Vec<i64>,
}

impl<'k> KindGroup<'k> {
    /// `keys` (`columns` values per id) grouped by the types each id's values
    /// are bound as, the groups ordered by those types' names.
    fn of(keys: &'k [GenericValue], columns: usize) -> Result<Vec<Self>> {
        let mut groups: Vec<Self> = Vec::new();
        for (at, key) in keys.chunks_exact(columns).enumerate() {
            let kinds = key
                .iter()
                .map(|value| {
                    sql::bound_type(value).ok_or_else(|| {
                        SourceError::Query("cannot bind null, array, or map as a key".into())
                    })
                })
                .collect::<Result<Vec<Type>>>()?;
            let position = i64::try_from(at + 1)
                .map_err(|_| SourceError::Query("too many keys in one batch".into()))?;
            match groups.iter_mut().find(|group| group.kinds == kinds) {
                Some(group) => {
                    group.keys.push(key);
                    group.positions.push(position);
                }
                None => groups.push(Self {
                    kinds,
                    keys: vec![key],
                    positions: vec![position],
                }),
            }
        }
        groups.sort_by(|a, b| {
            a.kinds
                .iter()
                .map(Type::name)
                .cmp(b.kinds.iter().map(Type::name))
        });
        Ok(groups)
    }
}

/// The keys as one array constructor of placeholders per key column, each
/// cast from the type it is bound as to the column's key type
/// (`$n::<bound>::<key type>`), so Postgres sees the list element by
/// element: it knows how many keys a batch holds, so a generic plan costs
/// what a custom one does and is cached, and it prunes the partitions of a
/// root partitioned by its key under either plan.
///
/// The ids are grouped by the types their values are bound as
/// ([`KindGroup`]), and each group is padded to the next power of two, and to
/// at least `least` ids, by repeating its last id. A statement's text so depends on the kinds of keys
/// and on at most ten sizes per kind, never on the exact count, and every
/// placeholder keeps its type from one batch to the next (a prepared
/// statement keeps the types of its first use). A repeated key changes
/// nothing the lookup reads. The position form unnests the same constructors
/// beside one `bigint[]` parameter of the position each id was requested at,
/// `0` for a pad, and drops the pads before the join. Placeholders are
/// numbered id by id, column by column.
fn key_constructor(
    builder: &mut Builder<'_>,
    groups: Vec<KindGroup<'_>>,
    table: &TableName,
    columns: &[ColumnName],
    (least, with_positions): (usize, bool),
) -> Result<KeyList> {
    let mut placeholders: Vec<Vec<String>> = vec![Vec::new(); columns.len()];
    let mut positions = Vec::new();
    for group in groups {
        let last = group
            .keys
            .last()
            .copied()
            .ok_or_else(|| SourceError::Query("internal: an empty key group".into()))?;
        let padded = group.keys.len().next_power_of_two().max(least);
        let pads = std::iter::repeat_n((last, 0), padded - group.keys.len());
        for (key, position) in group.keys.into_iter().zip(group.positions).chain(pads) {
            for ((value, column), column_placeholders) in
                key.iter().zip(columns).zip(&mut placeholders)
            {
                column_placeholders.push(builder.key_placeholder(value.clone(), table, column)?);
            }
            positions.push(position);
        }
    }
    let arrays: Vec<String> = placeholders
        .iter()
        .map(|column| format!("ARRAY[{}]", column.join(", ")))
        .collect();
    let arrays = arrays.join(", ");
    let member = match columns {
        [_] => arrays.clone(),
        _ => format!("SELECT * FROM unnest({arrays}) AS \"{MEMBERS}\""),
    };
    if !with_positions {
        return Ok(KeyList {
            member,
            rows: None,
            converted: None,
        });
    }
    let positions = builder.positions(positions);
    let names = key_columns(columns.len());
    Ok(KeyList {
        member,
        converted: None,
        rows: Some(format!(
            "(SELECT * FROM unnest({arrays}, {positions}) AS \"{NUMBERED}\"({names}, \"{POSITION}\") \
             WHERE \"{NUMBERED}\".\"{POSITION}\" > 0)"
        )),
    })
}

/// The quoted names of the key columns of a list of requested keys.
fn key_columns(columns: usize) -> String {
    (0..columns)
        .map(|at| format!("\"{}\"", numbered(KEY, at)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The keys as one array parameter per kind group ([`KindGroup`]) and key
/// column, each cast element by element to the column's key type
/// ([`Builder::key_array`]), in a fixed order of the groups: one statement
/// text per mix of kinds, however many keys. A group bound as another type
/// than its column's key type makes the list `converted` ([`among`]). The
/// ids of one group keep their order, so `unnest … WITH ORDINALITY` numbers
/// them; ids of several groups are unnested beside a `bigint[]` of their
/// positions, one `unnest` per group.
fn key_arrays(
    builder: &mut Builder<'_>,
    groups: Vec<KindGroup<'_>>,
    table: &TableName,
    columns: &[ColumnName],
    with_positions: bool,
) -> Result<KeyList> {
    let several_groups = groups.len() > 1;
    let mut members = Vec::with_capacity(groups.len());
    let mut unnests = Vec::with_capacity(groups.len());
    let mut only_rows = None;
    let mut converted = None;
    for group in groups {
        let mut arrays = Vec::with_capacity(columns.len());
        for (at, (column, bound)) in columns.iter().zip(&group.kinds).enumerate() {
            let values = group
                .keys
                .iter()
                .map(|key| key.get(at).cloned().unwrap_or(GenericValue::Null))
                .collect();
            let array = builder.key_array(values, bound, table, column)?;
            converted = converted.or(array.converted);
            arrays.push(array.sql);
        }
        let arrays = arrays.join(", ");
        members.push(match columns {
            [_] => arrays.clone(),
            _ => format!("SELECT * FROM unnest({arrays}) AS \"{MEMBERS}\""),
        });
        if !with_positions {
            continue;
        }
        if several_groups {
            let positions = builder.positions(group.positions);
            unnests.push(format!("SELECT * FROM unnest({arrays}, {positions})"));
        } else {
            only_rows = Some(format!("unnest({arrays}) WITH ORDINALITY"));
        }
    }
    let member = match columns {
        [_] => members.join(" || "),
        _ => members.join(" UNION ALL "),
    };
    let rows = match only_rows {
        Some(rows) => Some(rows),
        None => with_positions.then(|| format!("({})", unnests.join(" UNION ALL "))),
    };
    Ok(KeyList {
        member,
        rows,
        converted,
    })
}

/// Build the query that reads back the root rows whose key equals one of
/// `links`, selecting each row's own key: the document ids those links name.
///
/// Each link is cast from the type it is bound as to its link column's,
/// `sql_type` (`$n::<bound>::<sql_type>`), so the key compares with it as the
/// document query's join compares the two columns, and the statement text
/// names every parameter's type: links bound as different types never share a
/// prepared statement.
pub(super) fn root_keys_query(
    db: &DatabaseSchema,
    table: &TableName,
    (pk, pk_type, pk_base): (&ColumnName, &str, &str),
    links: &[GenericValue],
    sql_type: &str,
) -> Result<(SqlString, Vec<GenericValue>)> {
    let mut placeholders = Vec::with_capacity(links.len());
    for (n, link) in links.iter().enumerate() {
        let bound = sql::bound_type(link)
            .ok_or_else(|| SourceError::Query("cannot bind null, array, or map as a key".into()))?;
        placeholders.push(format!("${}::{}::{sql_type}", n + 1, bound.name()));
    }
    let column = qident(pk.as_ref());
    let sql = format!(
        "SELECT {} FROM {} WHERE {column} IN ({})",
        super::value::key_select(&column, pk.as_ref(), pk_type, pk_base),
        qtable(db, table),
        placeholders.join(", "),
    );
    Ok((SqlString::new(sql), links.to_vec()))
}

/// Build a reverse-resolution query: one column from a table, filtered by a key.
///
/// Each key column is matched with its operand cast to the column's catalog SQL
/// type (`= $n::<type>`), so a `uuid`/`date`/… foreign key compares against its
/// own type rather than `text`. `col_types` must carry every key column's type.
pub(super) fn reverse_query(
    db: &DatabaseSchema,
    table: &TableName,
    (select_column, select_type, select_base): (&ColumnName, &str, &str),
    key: &[(ColumnName, GenericValue)],
    col_types: &HashMap<(String, String), String>,
) -> Result<(SqlString, Vec<GenericValue>)> {
    let mut params = Vec::new();
    let mut conditions = Vec::new();
    for (column, value) in key {
        let unbindable = || SourceError::Query("cannot bind null, array, or map as a key".into());
        if !value.is_bindable_scalar() {
            return Err(unbindable());
        }
        let sql_type = col_types
            .get(&(table.to_string(), column.to_string()))
            .ok_or_else(|| {
                SourceError::Query(format!("internal: missing type for `{table}.{column}`"))
            })?;
        params.push(value.clone());
        conditions.push(format!(
            "{} = ${}{}",
            qident(column.as_ref()),
            params.len(),
            sql::key_cast(value, sql_type).ok_or_else(unbindable)?,
        ));
    }
    if conditions.is_empty() {
        conditions.push("true".to_owned());
    }
    let sql = format!(
        "SELECT {} FROM {} WHERE {}",
        super::value::key_select(
            &qident(select_column.as_ref()),
            select_column.as_ref(),
            select_type,
            select_base,
        ),
        qtable(db, table),
        conditions.join(" AND "),
    );
    Ok((SqlString::new(sql), params))
}

/// Build a reverse-resolution query over several keys of one column: the
/// [`reverse_query`] of each, in one statement, `column` [`among`] the keys
/// (issue #623).
///
/// The keys are grouped by the type each is bound as ([`KindGroup`]), so a
/// key carried as text (`NaN`, `infinity`) is cast from text as it is alone,
/// and every key is cast to `key_type`, the type a single lookup casts it to:
/// each element compares as that lookup's `=` does. `form` writes them as
/// the root's batched build does:
///
/// - [`KeyForm::Parameters`]: one array parameter per group,
///   `$n::<bound>[]::<key type>[]`, joined by `||`. One statement text per
///   mix of kinds, however many keys; Postgres takes the array for ten
///   elements, which keeps the lookup on the column's index. Keys bound as
///   another type than `key_type` are read through a sub-select, so their
///   cast runs once ([`among`]).
/// - [`KeyForm::Constructor`]: an array of placeholders, each group padded
///   to a power of two by repeating its last key, for a table partitioned by `column`:
///   Postgres prunes its partitions by the keys only when it sees each one.
pub(super) fn reverse_many_query(
    db: &DatabaseSchema,
    table: &TableName,
    (select_column, select_type, select_base): (&ColumnName, &str, &str),
    (column, key_type): (&ColumnName, &str),
    keys: &[GenericValue],
    form: KeyForm,
) -> Result<(SqlString, Vec<GenericValue>)> {
    if keys.is_empty() {
        return Err(SourceError::Query(
            "internal: a reverse lookup with no key".into(),
        ));
    }
    let mut params = Vec::new();
    let mut parts = Vec::new();
    let mut converted = None;
    for group in KindGroup::of(keys, 1)? {
        let kind = group
            .kinds
            .first()
            .ok_or_else(|| SourceError::Query("internal: a key group with no kind".into()))?;
        let bound = kind.name().to_owned();
        let values: Vec<GenericValue> = group.keys.iter().flat_map(|key| key.to_vec()).collect();
        match form {
            KeyForm::Parameters => {
                params.push(GenericValue::Array(values));
                parts.push(format!("${}::{bound}[]::{key_type}[]", params.len()));
                if !sql::is_bound_as(kind, key_type) {
                    converted = Some(sql::compared_as(key_type));
                }
            }
            KeyForm::Constructor => {
                let last = values
                    .last()
                    .cloned()
                    .ok_or_else(|| SourceError::Query("internal: an empty key group".into()))?;
                let pads = values.len().next_power_of_two() - values.len();
                for value in values.into_iter().chain(std::iter::repeat_n(last, pads)) {
                    params.push(value);
                    parts.push(format!("${}::{bound}::{key_type}", params.len()));
                }
            }
        }
    }
    let member = match form {
        KeyForm::Parameters => parts.join(" || "),
        KeyForm::Constructor => format!("ARRAY[{}]", parts.join(", ")),
    };
    let sql = format!(
        "SELECT {} FROM {} WHERE {}",
        super::value::key_select(
            &qident(select_column.as_ref()),
            select_column.as_ref(),
            select_type,
            select_base,
        ),
        qtable(db, table),
        among(&qident(column.as_ref()), &member, converted),
    );
    Ok((SqlString::new(sql), params))
}
