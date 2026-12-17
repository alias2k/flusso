//! Reverse resolution: given a changed row, find the keys of the root documents
//! it affects by walking relation paths back up to the root.
//!
//! A path is a list of [`Step`]s: one per relation, plus one per table of an
//! aggregate's `via`, each a plain foreign-key hop to the table before it.
//!
//! Every hop reads the **current** database, except one input to the first: when
//! the changed row itself holds the link to its parent (a `has_one`/`has_many`
//! child's or a `via` table's `foreign_key`, a junction's `left_key`), the parent is also read from
//! the change's pre-image. That is how a deleted child — whose row is gone — and
//! a re-parented one — whose row names the new parent — still rebuild the
//! document they used to sit in. Without a pre-image (a table whose replica
//! identity doesn't carry the link column) only the current parent is found.
//!
//! When the changed row's key itself carries that link column, the parent is
//! read straight from the key, with no query: the value a reverse query would
//! return for that row, and still there once the row is deleted. That is how
//! a table without a primary key resolves: under `REPLICA IDENTITY FULL` its
//! change is keyed by every column, so its link is in the key, and a null in
//! another column is ordinary row data. A null link links no parent.
//!
//! A hop's `on` pairs are not applied: the key alone finds every parent a row
//! is linked to, a superset of the ones it joins, and each rebuild evaluates
//! the pairs. A row that only changes a `related` column keeps its key, so the
//! parent it left is still found.
//!
//! A change sends each distinct request once (issue #617). One table is often
//! reached by several paths, of one index or several (a `has_many` and the
//! aggregates over the same table), and each path's hop asks the same
//! statement with the same values. [`Lookups`] keeps every answer for the
//! rest of the `resolve` or `resolve_scope` call, so a repeat costs no round
//! trip; the root-key read-back goes through it too, so indexes sharing a
//! root and a link column read the key back once. The pre-image's old parent
//! is added after it, per path.
//!
//! A hop looks all its keys up at once (issue #623). Past a reversed
//! `belongs_to` or `many_to_many` a change fans out: one `products` row in
//! 240 order items gives the next hop 240 keys. They are sent as one
//! `column = ANY(…)` per [`LOOKUP_KEYS`] keys, each key cast as its lookup
//! alone casts it, so the rows found are the same. A hop of one key, the
//! first hop always, sends the single-key statement it always did. On a
//! table partitioned by the column compared, the keys are an array of
//! placeholders, so Postgres prunes the partitions by them; any other
//! table takes one array parameter.
//!
//! ```text
//! products 7 → order_items: SELECT "id" … WHERE "product_id" = $1::int8::pg_catalog.int8
//!            → orders:      SELECT "order_id" … WHERE "id" = ANY($1::int8[]::pg_catalog.int8[])
//! ```

use std::collections::{HashMap, HashSet};

use kernel::{
    ColumnName, DatabaseSchema, GenericValue, IndexName, IndexSchema, Relation, RelationKey,
    TableName,
};
use source::document::DocumentId;
use source::{Result, RowImage, RowKey, SourceError};

use crate::source_health::Purpose;

use super::fields::Step;
use super::reads::PathReads;
use super::{PgDocumentBuilder, query, value};

impl PgDocumentBuilder {
    /// Resolve one path (root → … → changed table) back to root key values, by
    /// walking the relations from the changed table up to the root. `before`
    /// feeds only the first hop: rows further up are matched by their current
    /// state. A key carrying the hop's link column names the parent itself; a
    /// key with a null part and no link in it matches no stored row, so its
    /// hop reads only `before` (see [`reverse_hop`]).
    ///
    /// Each hop sends its lookups together ([`look_up`](Self::look_up)): one
    /// request for all the keys that need one, not one per key.
    pub(super) async fn resolve_path(
        &self,
        schema: &IndexSchema,
        changed_table: &TableName,
        change_key: &RowKey,
        before: Option<&RowImage>,
        path: &[Step<'_>],
        lookups: &mut Lookups,
    ) -> LookupResult<Vec<GenericValue>> {
        let mut current_keys = vec![change_key.clone()];
        let mut current_table = changed_table.clone();
        let mut origin: Option<(TableName, ColumnName)> = None;

        for depth in (0..path.len()).rev() {
            let step = *path
                .get(depth)
                .ok_or_else(|| SourceError::Query("internal: path index".into()))?;

            let parent_table = if depth == 0 {
                schema.table.clone()
            } else {
                let prev = *path
                    .get(depth - 1)
                    .ok_or_else(|| SourceError::Query("internal: path index".into()))?;
                prev.table().clone()
            };
            let parent_pk = if depth == 0 {
                schema.primary_key.clone().ok_or_else(|| {
                    SourceError::Unsupported(
                        "index without primary_key cannot resolve relations".into(),
                    )
                })?
            } else {
                self.table_primary_key(&schema.db_schema, &parent_table)
                    .await?
            };

            let old_link = before
                .filter(|_| depth + 1 == path.len())
                .zip(link_on_row(step, &current_table));
            let mut next = Vec::new();
            let mut seen = HashSet::new();
            let mut add = |parents: Vec<GenericValue>| {
                let parents = match old_link {
                    Some((image, link)) => with_old_parent(parents, image, link),
                    None => parents,
                };
                for value in parents {
                    if seen.insert(value.clone()) {
                        next.push(RowKey(vec![(parent_pk.clone(), value)]));
                    }
                }
            };
            let mut probes = Vec::new();
            for key in &current_keys {
                match reverse_hop(
                    step,
                    &current_table,
                    (&parent_table, &parent_pk),
                    key,
                    origin.as_ref(),
                )? {
                    Hop::Found(parents) => add(parents),
                    Hop::Probe(probe) => probes.push(probe),
                }
            }
            for parents in self.look_up(&schema.db_schema, probes, lookups).await? {
                add(parents);
            }
            current_keys = next;
            current_table = parent_table;
            origin = step
                .row_link()
                .map(|(table, column)| (table.clone(), column.clone()));
        }

        Ok(current_keys
            .into_iter()
            .filter_map(|key| key.0.into_iter().next().map(|(_, value)| value))
            .collect())
    }

    /// The parents a hop's `probes` find, a list per request sent: one
    /// [`reverse_query`](query::reverse_query) per probe, or, for several
    /// probes of one key column (every hop past the first, whose keys are the
    /// previous hop's parents), one
    /// [`reverse_many_query`](query::reverse_many_query) per
    /// [`LOOKUP_KEYS`] keys (issue #623). Each element is cast as its single
    /// lookup casts it, so both find the same rows.
    async fn look_up(
        &self,
        schema: &DatabaseSchema,
        probes: Vec<Probe<'_>>,
        lookups: &mut Lookups,
    ) -> LookupResult<Vec<Vec<GenericValue>>> {
        let mut found = Vec::new();
        let Some(column) = Probe::shared_column(&probes) else {
            for probe in probes {
                let lookup = self.single_lookup(schema, probe).await?;
                found.push(self.run_reverse(lookup, lookups).await?);
            }
            return Ok(found);
        };
        let Some(first) = probes.first() else {
            return Ok(found);
        };
        let (table, selects) = (first.table, first.selects);
        let (from_table, from_column) = &column.cast_from;
        let key_type = self.key_type(schema, from_table, from_column).await?;
        let base = self.column_meta(schema, table, selects).await?;
        let compared = self.column_meta(schema, table, &column.name).await?;
        let form = if compared.in_partition_key {
            query::KeyForm::Constructor
        } else {
            query::KeyForm::Parameters
        };
        let keys: Vec<GenericValue> = probes
            .into_iter()
            .filter_map(|probe| probe.key.into_iter().next().map(|(_, value)| value))
            .collect();
        for chunk in keys.chunks(LOOKUP_KEYS) {
            let (sql, params) = query::reverse_many_query(
                schema,
                table,
                (selects, &base.key_type, &base.base_name),
                (&column.name, &key_type),
                chunk,
                form,
            )?;
            let lookup = Lookup::new(sql, params, (table, selects));
            found.push(self.run_reverse(lookup, lookups).await?);
        }
        Ok(found)
    }

    /// The lookup one probe sends alone: `= $n::<bound>::<type>` per key
    /// column, each cast to the type of the column its value was read from.
    async fn single_lookup<'a>(
        &self,
        schema: &DatabaseSchema,
        probe: Probe<'a>,
    ) -> LookupResult<Lookup<'a>> {
        let col_types = self
            .cast_types(schema, probe.table, &probe.key, |column| {
                probe
                    .key
                    .iter()
                    .zip(&probe.cast_from)
                    .find(|((key_column, _), _)| key_column == column)
                    .map_or_else(
                        || (probe.table.clone(), column.clone()),
                        |(_, from)| from.clone(),
                    )
            })
            .await?;
        let base = self.column_meta(schema, probe.table, probe.selects).await?;
        let (sql, params) = query::reverse_query(
            schema,
            probe.table,
            (probe.selects, &base.key_type, &base.base_name),
            &probe.key,
            &col_types,
        )?;
        Ok(Lookup::new(sql, params, (probe.table, probe.selects)))
    }

    /// The type each key value on `table` is cast to (`= $n::<type>`): the
    /// catalog type of the column the value was read from, `source(column)`,
    /// so the comparison is the one the document query's join makes between
    /// the two columns (a `char(n)` link against a `text` key compares as
    /// `text`, padding trimmed). A value read from the column it is compared
    /// with is cast to that column's own type.
    pub(super) async fn cast_types(
        &self,
        db: &DatabaseSchema,
        table: &TableName,
        key: &[(ColumnName, GenericValue)],
        source: impl Fn(&ColumnName) -> (TableName, ColumnName),
    ) -> Result<HashMap<(String, String), String>> {
        let mut types = HashMap::new();
        for (column, _) in key {
            let entry = (table.to_string(), column.to_string());
            if types.contains_key(&entry) {
                continue;
            }
            let (from_table, from_column) = source(column);
            types.insert(entry, self.key_type(db, &from_table, &from_column).await?);
        }
        Ok(types)
    }

    /// The distinct, non-null values `lookup` selects, answered from
    /// `lookups` when the change already sent the same request.
    async fn run_reverse(
        &self,
        Lookup {
            request,
            selects: (table, column),
        }: Lookup<'_>,
        lookups: &mut Lookups,
    ) -> LookupResult<Vec<GenericValue>> {
        lookups
            .answer(request, async |(sql, params): &Request| {
                self.query_reverse(sql, params, (table, column)).await
            })
            .await
    }

    /// Run a reverse query and collect the distinct, non-null values of its
    /// single selected `column` of `table`.
    async fn query_reverse(
        &self,
        sql: &query::SqlString,
        params: &[GenericValue],
        (table, column): (&TableName, &ColumnName),
    ) -> LookupResult<Vec<GenericValue>> {
        let params = query::params(params)?;
        let rows = self
            .pool
            .query(
                Purpose::Reached(table.clone()),
                sql.as_str(),
                &query::binds(&params),
            )
            .await
            .map_err(|error| LookupError::Query(Box::new(error)))?;

        let mut seen = HashSet::new();
        let mut roots = Vec::new();
        for row in &rows {
            let value = value::decode_key(row, column.as_ref());
            if !matches!(value, GenericValue::Null) && seen.insert(value.clone()) {
                roots.push(value);
            }
        }
        Ok(roots)
    }
}

/// What resolving one change gathers on the way: the links read back at its
/// end, and the lookups already answered.
#[derive(Debug, Default)]
pub(super) struct Resolution {
    pub(super) links: RootLinks,
    pub(super) lookups: Lookups,
}

/// A lookup's statement and the values it binds: everything that decides
/// its answer. The text names the table, the selected column, every key
/// column and each cast.
pub(super) type Request = (query::SqlString, Vec<GenericValue>);

/// One reverse lookup or root-key read-back: its request, and the column it
/// selects (with its table) to read the answer from.
pub(super) struct Lookup<'a> {
    request: Request,
    selects: (&'a TableName, &'a ColumnName),
}

impl<'a> Lookup<'a> {
    fn new(
        sql: query::SqlString,
        params: Vec<GenericValue>,
        selects: (&'a TableName, &'a ColumnName),
    ) -> Self {
        Self {
            request: (sql, params),
            selects,
        }
    }
}

/// A hop's parents for one key: found without a query, or the probe that
/// looks them up.
enum Hop<'a> {
    Found(Vec<GenericValue>),
    Probe(Probe<'a>),
}

/// Most keys one reverse lookup over several keys sends (issue #623): a hop
/// with more is looked up in requests of this many.
const LOOKUP_KEYS: usize = 1024;

/// One key's reverse lookup, before it is sent: the table it reads, the
/// column it selects, the key columns it matches with their values, and the
/// column each value was read from, whose type it is cast to (see
/// [`cast_types`](PgDocumentBuilder::cast_types)).
struct Probe<'a> {
    table: &'a TableName,
    selects: &'a ColumnName,
    key: Vec<(ColumnName, GenericValue)>,
    cast_from: Vec<(TableName, ColumnName)>,
}

/// The one key column several probes share, with the column its values were
/// read from.
struct SharedColumn {
    name: ColumnName,
    cast_from: (TableName, ColumnName),
}

impl Probe<'_> {
    /// The column every probe matches alone, read from the same column,
    /// when there are several probes on one table and column: what one
    /// `= ANY(…)` lookup can send for all of them. `None` for one probe, which
    /// is sent as it always was.
    fn shared_column(probes: &[Self]) -> Option<SharedColumn> {
        let [first, _, ..] = probes else {
            return None;
        };
        fn single<'p>(
            probe: &'p Probe<'_>,
        ) -> Option<(&'p ColumnName, &'p (TableName, ColumnName))> {
            match (probe.key.as_slice(), probe.cast_from.as_slice()) {
                ([(name, _)], [from]) => Some((name, from)),
                _ => None,
            }
        }
        let (name, cast_from) = single(first)?;
        probes
            .iter()
            .all(|probe| {
                probe.table == first.table
                    && probe.selects == first.selects
                    && single(probe) == Some((name, cast_from))
            })
            .then(|| SharedColumn {
                name: name.clone(),
                cast_from: cast_from.clone(),
            })
    }
}

/// One reverse hop: from a key in `current_table`, the parent key values
/// via `step`, or the probe that finds them. `parent` (table and key column)
/// names the hop's parent side — a `belongs_to` stores its key *there*, so
/// its reverse query runs against the parent table rather than the changed
/// one.
///
/// A key that carries the hop's link column (see [`link_on_row`]) answers
/// without a query. Otherwise a key with a null part runs none: it matches
/// no stored row, and binding the null would fail the query. Only a table
/// with a primary key reaches that, when its old row left the key out (a
/// partition decoded under its partitioned parent); its parent comes from
/// `before` alone, since such an update carries no post-image. A table
/// without one never does on an index that builds: under `FULL` its key is
/// every column, so a link on its row is in the key, and any other relation
/// over it fails every document build first ("has no primary key").
fn reverse_hop<'a>(
    step: Step<'a>,
    current_table: &'a TableName,
    (parent_table, parent_pk): (&'a TableName, &'a ColumnName),
    key: &RowKey,
    origin: Origin<'_>,
) -> Result<Hop<'a>> {
    if let Some(link) = link_on_row(step, current_table)
        && let Some((_, value)) = key.0.iter().find(|(column, _)| column == link)
    {
        return Ok(Hop::Found(match value {
            GenericValue::Null => Vec::new(),
            value => vec![value.clone()],
        }));
    }
    if key.has_null() {
        return Ok(Hop::Found(Vec::new()));
    }
    let read_from = |fallback: (TableName, ColumnName)| origin.cloned().unwrap_or(fallback);
    let probe = match step.key() {
        // Many-to-many, change on the junction itself, keyed without
        // `left_key` (a surrogate key): `left_key` looked up by the junction
        // key. A key that carries it never gets here.
        RelationKey::Through(through) if *current_table == through.table => Probe {
            table: &through.table,
            selects: &through.left_key,
            cast_from: own_columns(&through.table, key, read_from),
            key: key.0.clone(),
        },
        // Direct foreign key: the child row holds the parent key in
        // `foreign_key`. A child *delete* finds nothing here, its row being
        // gone; the old parent comes from the pre-image (see
        // [`with_old_parent`]).
        RelationKey::Direct(foreign_key) => Probe {
            table: step.table(),
            selects: foreign_key,
            cast_from: own_columns(step.table(), key, read_from),
            key: key.0.clone(),
        },
        // `belongs_to`: the **parent** rows hold the changed row's key in
        // `column`, so the referrers are found on the parent table itself.
        // A deleted *target* still resolves: the parent rows pointing at it
        // are alive and rebuild with a null object.
        RelationKey::Local(column) => {
            let Step::Relation(relation) = step else {
                return Err(SourceError::Query(
                    "internal: a `via` hop is never local".into(),
                ));
            };
            let (target_column, value) = local_target_value(relation, key)?;
            Probe {
                table: parent_table,
                selects: parent_pk,
                key: vec![(column.clone(), value.clone())],
                cast_from: vec![read_from((current_table.clone(), target_column.clone()))],
            }
        }
        // Many-to-many, key in the far table: it matches `right_key` in the
        // junction, and the parents are the junction's `left_key` values.
        RelationKey::Through(through) => {
            let (far_column, far_pk) = single_far_key(key)?;
            Probe {
                table: &through.table,
                selects: &through.left_key,
                key: vec![(through.right_key.clone(), far_pk.clone())],
                cast_from: vec![read_from((current_table.clone(), far_column.clone()))],
            }
        }
    };
    Ok(Hop::Probe(probe))
}

/// Where each column of `key`, read on `table`, was read from: `read_from`
/// given the column itself.
fn own_columns(
    table: &TableName,
    key: &RowKey,
    read_from: impl Fn((TableName, ColumnName)) -> (TableName, ColumnName),
) -> Vec<(TableName, ColumnName)> {
    key.0
        .iter()
        .map(|(column, _)| read_from((table.clone(), column.clone())))
        .collect()
}

/// The answers one change's lookups got, by request (issue #617).
///
/// A change reaching one table by several paths, of one index or several,
/// sends the same request once per path; each after the first is answered
/// from here. Values compare as [`GenericValue`] does, the equality `seen`
/// and [`RootLinks`] merge by. A failed lookup is not kept: the change fails
/// with it. Lives for one `resolve` or `resolve_scope` call, so the two
/// scopes of a root-table change look up apart (#547). The map is made on
/// the first answer kept: a change that sends no request seeds no hasher.
#[derive(Debug, Default)]
pub(super) struct Lookups(Option<HashMap<Request, Vec<GenericValue>>>);

impl Lookups {
    /// The answer to `request`: the one kept, else `run`'s, kept when it
    /// succeeds.
    pub(super) async fn answer(
        &mut self,
        request: Request,
        run: impl AsyncFnOnce(&Request) -> LookupResult<Vec<GenericValue>>,
    ) -> LookupResult<Vec<GenericValue>> {
        if let Some(answer) = self.0.as_ref().and_then(|kept| kept.get(&request)) {
            return Ok(answer.clone());
        }
        let answer = run(&request).await?;
        self.0
            .get_or_insert_with(HashMap::new)
            .insert(request, answer.clone());
        Ok(answer)
    }
}

/// The link values a change's paths ended on, per index and link column:
/// each is read back as the root row's own key by
/// [`read_root_links`](PgDocumentBuilder::read_root_links), one request per
/// index and link column for the change, and indexes sharing a root and a
/// link column send it once ([`Lookups`]).
#[derive(Debug, Default)]
pub(super) struct RootLinks(HashMap<(IndexName, Link), (Vec<GenericValue>, HashSet<GenericValue>)>);

/// A link column: the table that holds it, and its name.
pub(super) type Link = (TableName, ColumnName);

impl RootLinks {
    /// Whether no path ended on a link, so no root key needs reading back.
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn add(&mut self, index: &IndexName, link: Link, links: Vec<GenericValue>) {
        let (ordered, seen) = self.0.entry((index.clone(), link)).or_default();
        for link in links {
            if seen.insert(link.clone()) {
                ordered.push(link);
            }
        }
    }
}

impl PgDocumentBuilder {
    /// The documents `links` name: per index, the root rows' own keys.
    pub(super) async fn read_root_links(
        &self,
        links: RootLinks,
        lookups: &mut Lookups,
    ) -> Result<Vec<DocumentId>> {
        let mut ids = Vec::new();
        for ((index, link), (links, _)) in links.0 {
            let Some(schema) = self.spec.schema(&index) else {
                continue;
            };
            let Some(pk) = schema.primary_key.as_ref() else {
                continue;
            };
            let roots = match self.root_keys(schema, pk, &link, &links, lookups).await {
                Ok(roots) => roots,
                Err(error) => return Err(self.failed_lookup(&index, schema, error)),
            };
            for root in roots {
                ids.push(DocumentId {
                    index: index.clone(),
                    key: RowKey(vec![(pk.clone(), root)]),
                });
            }
        }
        Ok(ids)
    }

    /// The link column `path` ends on, when the root keys it resolves to
    /// are that column's values rather than the root row's own key and may be
    /// spelled differently: a key whose equal values render differently (see
    /// `ColumnMeta::equal_is_identical`), or a link column of another type
    /// than the key. Those go through [`root_keys`](Self::root_keys). A
    /// `belongs_to` from the root reads the root's own key: never.
    ///
    /// The answer depends on the two columns' types alone, so it is kept on
    /// the path until the column-type cache drops an entry.
    pub(super) async fn reads_root_from_a_link(
        &self,
        schema: &IndexSchema,
        pk: &ColumnName,
        path: &PathReads,
        steps: &[Step<'_>],
    ) -> Result<Option<Link>> {
        let generation = self.col_type_cache.generation();
        if let Some(link) = path.root_link(generation) {
            return Ok(link);
        }
        let link = match steps.first().and_then(|step| step.row_link()) {
            None => None,
            Some((table, column)) => {
                let root = self
                    .column_meta(&schema.db_schema, &schema.table, pk)
                    .await?;
                let link = self.column_meta(&schema.db_schema, table, column).await?;
                (!root.equal_is_identical() || link.sql_type != root.sql_type)
                    .then(|| (table.clone(), column.clone()))
            }
        };
        path.know_root_link(generation, link.clone());
        Ok(link)
    }

    /// The root rows' own keys for `links`, values read from the `link` column
    /// that compare equal to them as the document query's join compares that
    /// column with the key: the document ids they name, spelled as the backfill
    /// and the root's own changes spell them. A link no root row equals names
    /// no document.
    pub(super) async fn root_keys(
        &self,
        schema: &IndexSchema,
        pk: &ColumnName,
        (link_table, link_column): &Link,
        links: &[GenericValue],
        lookups: &mut Lookups,
    ) -> LookupResult<Vec<GenericValue>> {
        if links.is_empty() {
            return Ok(Vec::new());
        }
        let sql_type = self
            .key_type(&schema.db_schema, link_table, link_column)
            .await?;
        let base = self
            .column_meta(&schema.db_schema, &schema.table, pk)
            .await?;
        let (sql, params) = query::root_keys_query(
            &schema.db_schema,
            &schema.table,
            (pk, &base.key_type, &base.base_name),
            links,
            &sql_type,
        )?;
        let lookup = Lookup::new(sql, params, (&schema.table, pk));
        self.run_reverse(lookup, lookups).await
    }
}

/// Why a reverse lookup failed: the source's own error, or the query's,
/// kept typed so the caller can name the index and forget its cached types
/// (see `PgDocumentBuilder::failed_lookup`) on its error path alone.
#[derive(Debug)]
pub(super) enum LookupError {
    Source(SourceError),
    /// Boxed, so a lookup's `Result` is no larger than a `SourceError` one.
    Query(Box<crate::sql::SqlError>),
}

impl From<SourceError> for LookupError {
    fn from(error: SourceError) -> Self {
        Self::Source(error)
    }
}

pub(super) type LookupResult<T> = std::result::Result<T, LookupError>;

/// The column a hop's key values were read from, when not the key's own:
/// the previous hop's link column.
type Origin<'a> = Option<&'a (TableName, ColumnName)>;

/// The column on `row_table` that names its parent across `step`, when the
/// link lives on that row: a direct child's or `via` table's `foreign_key`, or
/// a junction's `left_key` when the junction itself changed. Read from the
/// pre-image on the first hop, and from the key on any hop that carries it.
fn link_on_row<'a>(step: Step<'a>, row_table: &TableName) -> Option<&'a ColumnName> {
    step.row_link()
        .filter(|(table, _)| *table == row_table)
        .map(|(_, column)| column)
}

/// The parents found in the current database, plus the one the pre-image's
/// `link` column named, if it carried a non-null one not already found.
fn with_old_parent(
    mut parents: Vec<GenericValue>,
    before: &RowImage,
    link: &ColumnName,
) -> Vec<GenericValue> {
    if let Some(old) = before.get(link)
        && !matches!(old, GenericValue::Null)
        && !parents.contains(old)
    {
        parents.push(old.clone());
    }
    parents
}

/// The changed target row's primary-key value, for matching a `belongs_to`
/// parent's `column`. Prefer the entry named by the join's declared
/// `primary_key`; a single-column key is used as-is.
fn local_target_value<'a>(
    relation: &Relation,
    key: &'a RowKey,
) -> Result<(&'a ColumnName, &'a GenericValue)> {
    if let Relation::Join(join) = relation
        && let Some((column, value)) = key.0.iter().find(|(column, _)| *column == join.primary_key)
    {
        return Ok((column, value));
    }
    match key.0.as_slice() {
        [(column, value)] => Ok((column, value)),
        _ => Err(SourceError::Unsupported(
            "belongs_to relations require the changed row's key to carry its primary key".into(),
        )),
    }
}

/// The single value of a far/junction row's key, for matching a junction's
/// `right_key`. Through relations require a single-column key on the far side.
fn single_far_key(key: &RowKey) -> Result<(&ColumnName, &GenericValue)> {
    match key.0.as_slice() {
        [(column, value)] => Ok((column, value)),
        _ => Err(SourceError::Unsupported(
            "many-to-many relations require a single-column key on the far/junction table".into(),
        )),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
