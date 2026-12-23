//! A backfill's key pages: an index's root keys, `limit` at a time, in the
//! order the root's primary key index sorts them, up to the greatest key the
//! walk found when it started (issue #386 stage 3).
//!
//! Two statements, on the builder's pool, outside any transaction. At the
//! start of the walk, its bound:
//!
//! ```text
//! SELECT <key text> AS "key", "id"::<key type> AS "key:typed"
//! FROM "public"."users" ORDER BY "id" USING OPERATOR(pg_catalog.>) LIMIT 1
//! ```
//!
//! Then one statement per page:
//!
//! ```text
//! SELECT <key text> AS "key", "id"::<key type> AS "key:typed",
//!        ("id" OPERATOR(pg_catalog.<=) $2::<bound>::<key type>) AS "within"
//! FROM "public"."users"
//! WHERE "id" OPERATOR(pg_catalog.>) $1::<bound>::<key type>   -- every page but the first
//! ORDER BY "id" USING OPERATOR(pg_catalog.<)
//! LIMIT 1024
//! ```
//!
//! An index with root filters or a soft delete reads one more column, and
//! names its table `"root"` as the document query does:
//!
//! ```text
//! SELECT …, (<within>) AS "within",
//!        ((NOT (<soft delete>) AND <root filters>) IS TRUE) AS "kept"
//! FROM "public"."users" AS "root" WHERE … ORDER BY … LIMIT 1024
//! ```
//!
//! - **A page is the keys whose rows are documents** (issue #667). `kept` is
//!   the document query's own soft-delete predicate and root filters, raw
//!   ones included, so a row it leaves out is a row a build would answer
//!   with no document. Such a key is not handed to the walk: nothing is
//!   built for it and no delete is written. That is safe because a backfill
//!   writes into a target that holds nothing the stream won't correct: see
//!   `Sink::start_empty`.
//! - **The condition is in the select list, not the `WHERE`.** In the `WHERE`
//!   a filter Postgres thinks selective is planned as a scan of the whole
//!   table and a sort, on every page. Here the statement is the unfiltered
//!   page's, an index-order scan, and the rows left out are dropped as they
//!   are read.
//! - **A page is read in windows.** One statement reads `limit` keys; while
//!   the page holds fewer than `limit` kept keys and the walk hasn't ended,
//!   the next window follows the last key read. A window that kept nothing
//!   doubles the next one, up to [`WIDEST_WINDOW`] pages, so a filter that
//!   keeps almost nothing costs few statements. Kept keys past `limit` are
//!   left for the next page, which reads them again. An index with no
//!   filter reads one window per page, the statement above.
//! - **No snapshot across pages.** The slot exists before any backfill
//!   (#120), so a row that gets a key behind the walk is in the WAL and built
//!   live. A page holds no lock and no `xmin` past its own statement.
//! - **The walk is bounded.** It ends at the greatest key it read when it
//!   started. A row whose key is past the bound got that key after the walk
//!   started, which is after the slot existed, so the live stream delivers
//!   it: an insert, or a key changed to above the bound. A row at or below it
//!   is paged or, changed later, delivered live too. The bound is compared by
//!   value, so a walk ends when the bound's row is deleted mid-walk. Without
//!   a bound, writers adding greater keys keep the walk going, and every row
//!   they add is built twice.
//! - **The bound is in the select list, not the `WHERE`.** A page past the
//!   bound drops those rows and is short, which ends the walk. As a second
//!   range condition, a generic plan would take `key > $1 AND key <= $2` for
//!   a small range and sort it on every page.
//! - **The cursor is the last key, read back and bound again.** It is read
//!   with [`value::key_select`] and bound with `sql::key_cast`, as every
//!   key a build binds: the bound value is `=` to the stored key, so `>` is
//!   "after that row". The bound is read and bound the same way.
//! - **The key index's own operators.** `<`, `>` and `<=` are the primary key
//!   index's btree operators, read from its opclass and written
//!   schema-qualified, so the index serves the order whatever the search
//!   path (a `citext` in a schema off it compared as `text` would skip
//!   rows). A role that may not use the operators' schema gets the bare
//!   names, resolved through the search path, `USING <` keeping order and
//!   comparison one operator: correct, but every page then sorts the rest
//!   of the table, which is warned once per index.
//! - **Which roots.** Only a root whose single-column catalog primary key is
//!   the declared key (or no key is declared): the pages then partition the
//!   key space and each document is one row. Any other root answers no
//!   bound, with a warning, so its walk ends at once (#391).
//! - **A type changed under a page** (`0A000`) forgets the root's column
//!   types and operators and reads the page once more, as a batched build
//!   does.
//! - **A resumable mark** (ADR 0012 stage 8b) is JSON: the key (a float as
//!   its bits, since JSON has no `NaN` or infinity), and the
//!   order it was walked in: the key column's type (a domain by its own
//!   name), the key index's operator class and its collation, and the `<`
//!   the pages compare with: the qualified operator, or bare with the search
//!   path it resolved through. A walk resumes after a mark only while all of
//!   it is what the walk would use now: a key walked in another order would
//!   leave rows neither walk read. Two marks
//!   compare with the walk's own `<`, so their order is Postgres's
//!   (`citext`, a collation), never Rust's.
//!
//! ```text
//! {"v":1,"key":[["id",{"Value":{"BigInt":42}}]],"order":"bigint|pg_catalog.int8_ops||OPERATOR(pg_catalog.<)"}
//! ```

use std::cmp::Ordering;

use kernel::{ColumnName, GenericValue, IndexName, IndexSchema};
use source::{Result, RowKey, SourceError};

use crate::source_health::Purpose;
use crate::sql::{self, SqlError, Type};

use super::query::{WalkKey, WalkOperators};
use super::{PgDocumentBuilder, changed_result_type, query, refused_for_privilege, value};

/// The most pages' worth of root keys one window of a filtered walk reads.
const WIDEST_WINDOW: usize = 64;

/// What one statement of a key walk read.
struct Window {
    /// The keys whose rows are documents, in key order.
    kept: Vec<GenericValue>,
    /// The last key read, to read the next window after; `None` when the
    /// walk ends here (the root has no key after this window, or the window
    /// passed the walk's bound).
    last: Option<GenericValue>,
}

impl PgDocumentBuilder {
    /// `index`'s greatest root key, by its walk's order; `None` when it has
    /// none or can't be walked.
    pub(super) async fn greatest_key(&self, index: &IndexName) -> Result<Option<RowKey>> {
        let schema = self.schema_of(index)?;
        let Some(key) = self.walked_key(index, schema).await? else {
            return Ok(None);
        };
        let read = |key: ColumnName| async move {
            let meta = self
                .column_meta(&schema.db_schema, &schema.table, &key)
                .await?;
            let operators = self.walk_operators(index, schema, &key).await?;
            let walk = WalkKey {
                column: &key,
                key_type: &meta.key_type,
                base_name: &meta.base_name,
                operators: &operators,
            };
            let text = query::last_key_query(schema, walk);
            let row = self
                .pool
                .query_first(Purpose::Keys(index.clone()), text.as_str(), &[])
                .await;
            Ok::<_, SourceError>(row.map(|row| {
                row.map(|row| {
                    RowKey(vec![(
                        key.clone(),
                        value::decode_key(&row, query::KEY_PAGE_KEY),
                    )])
                })
            }))
        };
        match read(key.clone()).await? {
            Err(error) if changed_result_type(&error) => {
                self.forget_walk(schema);
                read(key)
                    .await?
                    .map_err(|error| self.failed_walk(index, schema, error))
            }
            Err(error) => Err(self.failed_walk(index, schema, error)),
            Ok(last) => Ok(last),
        }
    }

    /// Up to `limit` of the keys of `index`'s documents after `after`, at
    /// most `through`, in key order; fewer only at the walk's end.
    ///
    /// Read in windows of the root's keys, each row saying whether it is a
    /// document: one window where the index keeps every row. Where it
    /// doesn't, windows are read until `limit` kept keys are found, each
    /// after the last key the one before it read, and a window that kept
    /// nothing is followed by one twice as long, up to [`WIDEST_WINDOW`]
    /// pages, so a long stretch of rows left out costs few statements.
    pub(super) async fn key_page(
        &self,
        index: &IndexName,
        after: Option<&RowKey>,
        through: &RowKey,
        limit: usize,
    ) -> Result<Vec<RowKey>> {
        let schema = self.schema_of(index)?;
        let Some(key) = self.walked_key(index, schema).await? else {
            return Ok(Vec::new());
        };
        let through = walked_value(through, &key)?;
        let mut cursor = match after {
            None => None,
            Some(after) => Some(walked_value(after, &key)?.clone()),
        };
        let mut page = Vec::new();
        let mut rows = limit;
        loop {
            let window = self
                .window(index, schema, &key, cursor.as_ref(), through, rows)
                .await?;
            let kept_none = window.kept.is_empty();
            page.extend(
                window
                    .kept
                    .into_iter()
                    .map(|value| RowKey(vec![(key.clone(), value)])),
            );
            if page.len() >= limit {
                // Keys read past the page are read again by the next one.
                page.truncate(limit);
                return Ok(page);
            }
            let Some(last) = window.last else {
                return Ok(page);
            };
            cursor = Some(last);
            if kept_none {
                rows = rows
                    .saturating_mul(2)
                    .min(limit.saturating_mul(WIDEST_WINDOW));
            }
        }
    }

    /// One window, read again once with the column types read afresh when
    /// one changed under it.
    async fn window(
        &self,
        index: &IndexName,
        schema: &IndexSchema,
        key: &ColumnName,
        after: Option<&GenericValue>,
        through: &GenericValue,
        rows: usize,
    ) -> Result<Window> {
        match self
            .read_window(index, schema, key, after, through, rows)
            .await?
        {
            Err(error) if changed_result_type(&error) => {
                tracing::debug!(%index, "reading a key page again with the column types read afresh");
                self.forget_walk(schema);
                self.read_window(index, schema, key, after, through, rows)
                    .await?
                    .map_err(|error| self.failed_walk(index, schema, error))
            }
            Err(error) => Err(self.failed_walk(index, schema, error)),
            Ok(window) => Ok(window),
        }
    }

    /// One window: an outer error is the builder's own, an inner one the
    /// statement's, which the caller may retry.
    async fn read_window(
        &self,
        index: &IndexName,
        schema: &IndexSchema,
        key: &ColumnName,
        after: Option<&GenericValue>,
        through: &GenericValue,
        rows: usize,
    ) -> Result<std::result::Result<Window, SqlError>> {
        let meta = self
            .column_meta(&schema.db_schema, &schema.table, key)
            .await?;
        let operators = self.walk_operators(index, schema, key).await?;
        let walk = WalkKey {
            column: key,
            key_type: &meta.key_type,
            base_name: &meta.base_name,
            operators: &operators,
        };
        let col_types = self.filter_column_types(schema).await?;
        let statement = query::key_page_query(schema, walk, &col_types, after, through, rows)?;
        let mut params = query::params(&statement.filters)?;
        if let Some(after) = after {
            params.push(query::param(after)?);
        }
        params.push(query::param(through)?);
        let read = match self
            .pool
            .query(
                Purpose::Keys(index.clone()),
                statement.sql.as_str(),
                &query::binds(&params),
            )
            .await
        {
            Ok(read) => read,
            Err(error) => return Ok(Err(error)),
        };
        let mut window = Window {
            kept: Vec::with_capacity(read.len()),
            last: None,
        };
        for row in &read {
            let within: bool = sql::get(row, query::KEY_PAGE_WITHIN).map_err(super::query_err)?;
            if !within {
                return Ok(Ok(Window {
                    last: None,
                    ..window
                }));
            }
            let value = value::decode_key(row, query::KEY_PAGE_KEY);
            // A condition that is null keeps no row, as in a `WHERE`.
            let kept = !statement.filtered
                || sql::get::<Option<bool>>(row, query::KEY_PAGE_KEPT)
                    .map_err(super::query_err)?
                    .unwrap_or(false);
            if kept {
                window.kept.push(value.clone());
            }
            window.last = Some(value);
        }
        if read.len() < rows {
            window.last = None;
        }
        Ok(Ok(window))
    }

    /// The mark a sink keeps for a walk of `index` that got to `key`.
    pub(super) async fn mark_of(&self, index: &IndexName, key: &RowKey) -> Result<Option<String>> {
        let schema = self.schema_of(index)?;
        let Some(column) = self.walked_key(index, schema).await? else {
            return Ok(None);
        };
        walked_value(key, &column)?;
        let Some(order) = self.walk_order_of(index, schema, &column).await? else {
            return Ok(None);
        };
        serde_json::to_string(&Mark::new(key, order.text))
            .map(Some)
            .map_err(|error| SourceError::Query(format!("writing a walk mark: {error}")))
    }

    /// The key a walk of `index` resumes after, when `text` is a mark of
    /// this index's key walked in the order its key index has now.
    pub(super) async fn resumed_key(
        &self,
        index: &IndexName,
        text: &str,
    ) -> Result<Option<RowKey>> {
        let schema = self.schema_of(index)?;
        let discard = |reason: &str| {
            tracing::warn!(%index, reason, "the recorded backfill checkpoint doesn't fit this index any more; its backfill starts again from the first key");
            Ok(None)
        };
        let Ok(mark) = serde_json::from_str::<Mark>(text) else {
            return discard("it is not a mark this version wrote");
        };
        if mark.v != MARK_VERSION {
            return discard("it is of another mark version");
        }
        let Some(column) = self.walked_key(index, schema).await? else {
            return discard("the index's root can't be walked");
        };
        let order = mark.order.clone();
        let key = mark.key();
        if walked_value(&key, &column).is_err() {
            return discard("its key column is not the root's key any more");
        }
        match self.walk_order_of(index, schema, &column).await? {
            Some(now) if now.text == order => Ok(Some(key)),
            _ => discard("the key's type, operator class or collation changed"),
        }
    }

    /// How `a` compares with `b` by `index`'s walk operators.
    pub(super) async fn walk_order(
        &self,
        index: &IndexName,
        a: &RowKey,
        b: &RowKey,
    ) -> Result<Option<Ordering>> {
        let schema = self.schema_of(index)?;
        let Some(column) = self.walked_key(index, schema).await? else {
            return Ok(None);
        };
        let (a, b) = (walked_value(a, &column)?, walked_value(b, &column)?);
        let meta = self
            .column_meta(&schema.db_schema, &schema.table, &column)
            .await?;
        let operators = self.walk_operators(index, schema, &column).await?;
        let Some(order) = self.walk_order_of(index, schema, &column).await? else {
            return Ok(None);
        };
        let walk = WalkKey {
            column: &column,
            key_type: &meta.key_type,
            base_name: &meta.base_name,
            operators: &operators,
        };
        let text = query::compare_keys_query(walk, order.collation.as_deref(), a, b)?;
        let params = [query::param(a)?, query::param(b)?];
        let row = self
            .pool
            .query_one(
                Purpose::Keys(index.clone()),
                text.as_str(),
                &query::binds(&params),
            )
            .await
            .map_err(|error| self.failed_walk(index, schema, error))?;
        let before: Option<bool> = sql::get(&row, "before").map_err(super::query_err)?;
        let after: Option<bool> = sql::get(&row, "after").map_err(super::query_err)?;
        Ok(match (before, after) {
            (Some(true), _) => Some(Ordering::Less),
            (_, Some(true)) => Some(Ordering::Greater),
            (Some(false), Some(false)) => Some(Ordering::Equal),
            _ => None,
        })
    }

    /// What the walk order of `schema`'s root key depends on (cached per
    /// root table): `None` when the root has no single-column primary key
    /// index.
    async fn walk_order_of(
        &self,
        index: &IndexName,
        schema: &IndexSchema,
        key: &ColumnName,
    ) -> Result<Option<WalkOrder>> {
        let cache_key = (schema.db_schema.to_string(), schema.table.to_string());
        if let Some(found) = self.lock_walk_orders().get(&cache_key) {
            return Ok(Some(found.clone()));
        }
        let table = format!("{}.{}", schema.db_schema, schema.table);
        let column = key.as_ref();
        let row = self
            .pool
            .query_first(
                Purpose::CATALOG,
                WALK_ORDER_SQL,
                &[(&table, Type::TEXT), (&column, Type::TEXT)],
            )
            .await
            .map_err(super::query_err)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let catalog: String = sql::get(&row, 0).map_err(super::query_err)?;
        let search_path: String = sql::get(&row, 2).map_err(super::query_err)?;
        // The operators the pages compare with decide the order as much as
        // the opclass: bare ones resolve through the search path, and a
        // grant of USAGE on their schema switches the walk to the
        // qualified ones, which can order differently (`citext` against
        // `text`).
        let operators = self.walk_operators(index, schema, key).await?;
        let used = if operators == query::WalkOperators::bare() {
            format!("bare<search_path={search_path}>")
        } else {
            operators.less.clone()
        };
        let order = WalkOrder {
            text: format!("{catalog}|{used}"),
            collation: sql::get(&row, 1).map_err(super::query_err)?,
        };
        self.lock_walk_orders().insert(cache_key, order.clone());
        Ok(Some(order))
    }

    fn lock_walk_orders(
        &self,
    ) -> std::sync::MutexGuard<'_, std::collections::HashMap<(String, String), WalkOrder>> {
        self.walk_orders
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn schema_of(&self, index: &IndexName) -> Result<&IndexSchema> {
        self.spec
            .schema(index)
            .ok_or_else(|| SourceError::Query(format!("unknown index `{index}`")))
    }

    /// The operators `index`'s walk orders and compares by (cached per root
    /// table): its primary key index's btree `<`, `>` and `<=`, written
    /// schema-qualified when the role may use their schema, else bare.
    async fn walk_operators(
        &self,
        index: &IndexName,
        schema: &IndexSchema,
        key: &ColumnName,
    ) -> Result<WalkOperators> {
        let cache_key = (schema.db_schema.to_string(), schema.table.to_string());
        if let Some(found) = self.lock_walk_operators().get(&cache_key) {
            return Ok(found.clone());
        }
        let table = format!("{}.{}", schema.db_schema, schema.table);
        let column = key.as_ref();
        let binds: [sql::Bind<'_>; 2] = [(&table, Type::TEXT), (&column, Type::TEXT)];
        let fetch = |text: &'static str| self.pool.query_first(Purpose::CATALOG, text, &binds);
        let row = match fetch(WALK_OPERATORS_SQL).await {
            Err(error) if refused_for_privilege(&error) => fetch(WALK_OPERATORS_SQL_UNPROBED).await,
            other => other,
        }
        .map_err(super::query_err)?;
        let operators = match row {
            Some(row) => {
                let schema_name: String = sql::get(&row, 0).map_err(super::query_err)?;
                let usable: bool = sql::get(&row, 1).map_err(super::query_err)?;
                if usable {
                    WalkOperators::qualified(&schema_name)
                } else {
                    self.warn_sorting(index, &schema_name);
                    WalkOperators::bare()
                }
            }
            None => WalkOperators::bare(),
        };
        self.lock_walk_operators()
            .insert(cache_key, operators.clone());
        Ok(operators)
    }

    fn warn_sorting(&self, index: &IndexName, operator_schema: &str) {
        let first = self
            .sorting_warned
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(index.clone());
        if first {
            tracing::warn!(
                %index,
                operator_schema,
                remediation = %format!("GRANT USAGE ON SCHEMA {operator_schema} TO <flusso's role>"),
                "the backfill of this index can't name its key's ordering operators, which live in \
                 a schema this role may not use: each page sorts the rest of the table instead of \
                 reading the primary key index in order",
            );
        }
    }

    fn lock_walk_operators(
        &self,
    ) -> std::sync::MutexGuard<'_, std::collections::HashMap<(String, String), WalkOperators>> {
        self.walk_operators
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Forget what a walk of `schema`'s root read from the catalog.
    fn forget_walk(&self, schema: &IndexSchema) {
        self.forget_tables_of(schema);
        let table = (schema.db_schema.to_string(), schema.table.to_string());
        self.lock_walk_operators().remove(&table);
        self.lock_walk_orders().remove(&table);
    }

    fn failed_walk(&self, index: &IndexName, schema: &IndexSchema, error: SqlError) -> SourceError {
        self.forget_walk(schema);
        self.failed_query(index, schema, error)
    }

    /// The column `index`'s pages walk: its root's single-column primary
    /// key, when the declared key is that column or unset. `None` (warned
    /// once per index) for any other root.
    async fn walked_key(
        &self,
        index: &IndexName,
        schema: &IndexSchema,
    ) -> Result<Option<ColumnName>> {
        let primary_key = self.root_table(schema).await?.primary_key;
        let skipped = match (primary_key.as_ref(), schema.primary_key.as_ref()) {
            ([single], None) => return Ok(Some(single.clone())),
            ([single], Some(declared)) if single == declared => return Ok(Some(single.clone())),
            ([], _) => "its root table has no primary key",
            ([_], Some(_)) => "its declared primary_key is not its root table's primary key",
            _ => "its root table's primary key is composite",
        };
        let first = self
            .unwalked_warned
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(index.clone());
        if first {
            tracing::warn!(
                %index,
                table = %schema.table,
                reason = skipped,
                "skipping the backfill of this index: {skipped}",
            );
        }
        Ok(None)
    }
}

/// The schema of the root's primary key index's btree `<` (and with it `>`
/// and `<=`, of the same operator family), and whether the role may name it
/// (`$usable`). `$1` is the root table, `$2` its key column.
macro_rules! walk_operators_sql {
    ($usable:literal) => {
        concat!(
            "SELECT quote_ident(n.nspname), ",
            $usable,
            " FROM pg_index i \
             JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = i.indkey[0] \
             JOIN pg_opclass c ON c.oid = i.indclass[0] \
             JOIN pg_amop o ON o.amopfamily = c.opcfamily AND o.amopmethod = c.opcmethod \
               AND o.amoplefttype = c.opcintype AND o.amoprighttype = c.opcintype \
               AND o.amopstrategy = 1 \
             JOIN pg_operator op ON op.oid = o.amopopr \
             JOIN pg_namespace n ON n.oid = op.oprnamespace \
             WHERE i.indrelid = $1::regclass AND i.indisprimary AND i.indnatts = 1 \
               AND a.attname = $2"
        )
    };
}

const WALK_OPERATORS_SQL: &str =
    walk_operators_sql!("n.nspname = 'pg_catalog' OR has_schema_privilege(n.oid, 'USAGE')");

/// [`WALK_OPERATORS_SQL`] for a role that may not run
/// `has_schema_privilege`: only `pg_catalog`, which every role may use.
const WALK_OPERATORS_SQL_UNPROBED: &str = walk_operators_sql!("n.nspname = 'pg_catalog'");

/// What a root's walk order depends on: [`WALK_ORDER_SQL`]'s text, and the
/// key index's collation to compare two keys under (`None` for a type with
/// none).
#[derive(Debug, Clone)]
pub(super) struct WalkOrder {
    text: String,
    collation: Option<String>,
}

/// The version of [`Mark`]'s layout: a mark of another is not resumed.
const MARK_VERSION: u32 = 1;

/// A resumable walk mark, as the sink keeps it.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Mark {
    v: u32,
    key: Vec<(ColumnName, MarkValue)>,
    /// [`WALK_ORDER_SQL`]'s answer when the mark was written.
    order: String,
}

/// A key value as a mark holds it. JSON has no `NaN` or infinity, so a
/// float key is kept as its bits; every other value as its own serde form.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
enum MarkValue {
    Float(u32),
    Double(u64),
    Value(GenericValue),
}

impl Mark {
    fn new(key: &RowKey, order: String) -> Self {
        let key = key
            .0
            .iter()
            .map(|(column, value)| {
                let value = match value {
                    GenericValue::Float(float) => MarkValue::Float(float.to_bits()),
                    GenericValue::Double(double) => MarkValue::Double(double.to_bits()),
                    other => MarkValue::Value(other.clone()),
                };
                (column.clone(), value)
            })
            .collect();
        Self {
            v: MARK_VERSION,
            key,
            order,
        }
    }

    fn key(self) -> RowKey {
        RowKey(
            self.key
                .into_iter()
                .map(|(column, value)| {
                    let value = match value {
                        MarkValue::Float(bits) => GenericValue::Float(f32::from_bits(bits)),
                        MarkValue::Double(bits) => GenericValue::Double(f64::from_bits(bits)),
                        MarkValue::Value(value) => value,
                    };
                    (column, value)
                })
                .collect(),
        )
    }
}

/// What the order of the root's primary key index depends on in the
/// catalog: the key column's type (a domain by its own name), the index's
/// operator class and its collation, as one text; then the collation to
/// compare under and the session's search path, which bare operators
/// resolve through. `$1` is the root table, `$2` its key column.
const WALK_ORDER_SQL: &str = "SELECT format_type(a.atttypid, NULL) || '|' || \
     quote_ident(cn.nspname) || '.' || quote_ident(c.opcname) || '|' || \
     coalesce(quote_ident(kn.nspname) || '.' || quote_ident(k.collname), ''), \
     quote_ident(kn.nspname) || '.' || quote_ident(k.collname), \
     current_setting('search_path') \
     FROM pg_index i \
     JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = i.indkey[0] \
     JOIN pg_opclass c ON c.oid = i.indclass[0] \
     JOIN pg_namespace cn ON cn.oid = c.opcnamespace \
     LEFT JOIN pg_collation k ON k.oid = i.indcollation[0] \
     LEFT JOIN pg_namespace kn ON kn.oid = k.collnamespace \
     WHERE i.indrelid = $1::regclass AND i.indisprimary AND i.indnatts = 1 \
       AND a.attname = $2";

/// A key's value of the walked column. A key the pages didn't hand out
/// (another column, a null) is a caller's mistake, not a page.
fn walked_value<'a>(walked: &'a RowKey, key: &ColumnName) -> Result<&'a GenericValue> {
    match walked.0.as_slice() {
        [(column, value)] if column == key && !matches!(value, GenericValue::Null) => Ok(value),
        _ => Err(SourceError::Query(format!(
            "a backfill page can only follow a key of `{key}` it handed out"
        ))),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use kernel::GenericValue;

    use super::*;

    /// JSON holds no `NaN` or infinity: a mark keeps a float key's bits, so
    /// every float reads back as itself, `-0` and `NaN` included.
    #[test]
    fn a_mark_keeps_every_float_key_exactly() {
        let id = ColumnName::try_new("id").unwrap();
        let values = [
            GenericValue::Float(f32::NEG_INFINITY),
            GenericValue::Float(f32::NAN),
            GenericValue::Float(-0.0),
            GenericValue::Double(f64::INFINITY),
            GenericValue::Double(f64::NAN),
            GenericValue::Double(0.1),
            GenericValue::BigInt(i64::MIN),
            GenericValue::String("é".to_owned()),
        ];
        for value in values {
            let key = RowKey(vec![(id.clone(), value)]);
            let text = serde_json::to_string(&Mark::new(&key, "o".to_owned())).unwrap();
            let read = serde_json::from_str::<Mark>(&text).unwrap().key();
            assert_eq!(format!("{read:?}"), format!("{key:?}"), "{text}");
            match (&read.0[0].1, &key.0[0].1) {
                (GenericValue::Float(a), GenericValue::Float(b)) => {
                    assert_eq!(a.to_bits(), b.to_bits())
                }
                (GenericValue::Double(a), GenericValue::Double(b)) => {
                    assert_eq!(a.to_bits(), b.to_bits())
                }
                (a, b) => assert_eq!(a, b),
            }
        }
    }

    #[test]
    fn a_page_follows_only_a_key_it_handed_out() {
        let id = ColumnName::try_new("id").unwrap();
        let other = ColumnName::try_new("other").unwrap();
        let key = |column: &ColumnName, value| RowKey(vec![(column.clone(), value)]);
        assert!(walked_value(&key(&id, GenericValue::BigInt(1)), &id).is_ok());
        assert!(walked_value(&key(&other, GenericValue::BigInt(1)), &id).is_err());
        assert!(walked_value(&key(&id, GenericValue::Null), &id).is_err());
        assert!(walked_value(&RowKey(vec![]), &id).is_err());
    }
}
