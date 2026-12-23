//! The document-assembly query builder.
//!
//! [`Builder`] walks an [`IndexSchema`]'s field tree and emits the nested
//! `json_build_object` expression that assembles a whole document server-side:
//! relations become correlated subqueries (`json_agg` for to-many, a scalar
//! subquery for to-one and aggregates), filters and soft-delete fold into the
//! `WHERE`. It accumulates the bound parameters and the unique relation aliases
//! as it goes. The entry queries in [`super`] drive it; the SQL-text fragments it
//! stitches together live in [`super::sql`].

use std::collections::HashMap;

use kernel::{
    Aggregate, AggregateKey, AggregateOp, Column, ColumnName, ColumnPair, DatabaseSchema,
    Expression, Field, FieldSource, Filter, FilterOp, FilterValue, GenericValue, IndexSchema, Join,
    JoinKind, NullOp, Relation, SoftDelete, TableName, ValueOpFilter, ViaHop,
};
use source::{Result, SourceError};
use tokio_postgres::types::Type;

use super::sql::{
    agg_function, arithmetic, column_value, element_transformed, exact_arithmetic, geo_value,
    hex_array, hex_text, ids_agg, json_agg_subquery, json_key, limit_clause, literal_or_null,
    order_clause, qcol, qident, qtable,
};
use super::{Bytes, ROOT, ValueColumns};

/// Most `(key, value)` field pairs one `json_build_object` can hold: Postgres
/// caps a function call at 100 arguments and each pair spends two.
const MAX_PAIRS_PER_OBJECT: usize = 50;

/// Most columns a row can have, so most fields `row_to_json` can write: a
/// select list takes 1664, and a table 1600.
const MAX_COLUMNS_PER_ROW: usize = 1600;

/// The keys of one kind as one array parameter ([`Builder::key_array`]).
pub(super) struct KeyArray {
    /// `$n::<bound>[]::<key type>[]`.
    pub(super) sql: String,
    /// The type the key column is compared as ([`sql::compared_as`]), when
    /// the key type is another type than the keys are bound as, so that the
    /// cast makes a new array.
    ///
    /// [`sql::compared_as`]: super::sql::compared_as
    pub(super) converted: Option<String>,
}

/// Accumulates parameters and unique aliases while building a document query.
pub(super) struct Builder<'a> {
    pub(super) db: &'a DatabaseSchema,
    pub(super) pks: &'a HashMap<String, ColumnName>,
    /// `(table, column)` → the unsized type a filter operand or key is cast
    /// to.
    pub(super) col_types: &'a HashMap<(String, String), String>,
    pub(super) values: &'a ValueColumns,
    pub(super) params: Vec<GenericValue>,
    pub(super) seq: usize,
}

impl Builder<'_> {
    pub(super) fn placeholder(&mut self, value: GenericValue) -> Result<String> {
        if !value.is_bindable_scalar() {
            return Err(SourceError::Query(
                "cannot bind null, array, or map as a parameter".into(),
            ));
        }
        self.params.push(value);
        Ok(format!("${}", self.params.len()))
    }

    fn alias(&mut self) -> String {
        self.seq += 1;
        format!("rel{}", self.seq)
    }

    fn pk_of(&self, table: &TableName) -> Result<ColumnName> {
        self.pks.get(&table.to_string()).cloned().ok_or_else(|| {
            SourceError::Query(format!("internal: missing primary key for `{table}`"))
        })
    }

    /// `json_build_object('field', <expr>, …)` over a set of fields, where
    /// `parent_alias` is the row in scope and `parent_pk` keys its relations.
    ///
    /// Postgres caps a function call at 100 arguments, and each field spends two
    /// (its key and value), so a single `json_build_object` holds at most 50
    /// fields. Past that the object is a one-row subquery's row, which
    /// `row_to_json` writes the same way. Past what a row holds it is built in
    /// chunks stitched together with `jsonb`'s `||` (`json` has none), which
    /// alone fails the query over a `json` value `jsonb` can't hold. The row is
    /// named `flusso_row.*`, which no column of that name can shadow.
    pub(super) fn object(
        &mut self,
        fields: &[Field],
        table: &TableName,
        parent_alias: &str,
        parent_pk: Option<&ColumnName>,
    ) -> Result<String> {
        let mut values = Vec::with_capacity(fields.len());
        for field in fields {
            let value = self.field_value(field, table, parent_alias, parent_pk)?;
            values.push((field.field.as_ref(), value));
        }
        let pairs = |values: &[(&str, String)]| {
            let pairs: Vec<String> = values
                .iter()
                .map(|(name, value)| format!("{}, {value}", json_key(name)))
                .collect();
            pairs.join(", ")
        };
        if values.len() <= MAX_PAIRS_PER_OBJECT {
            return Ok(format!("json_build_object({})", pairs(&values)));
        }
        if values.len() <= MAX_COLUMNS_PER_ROW {
            let columns: Vec<String> = values
                .iter()
                .map(|(name, value)| format!("{value} AS {}", qident(name)))
                .collect();
            return Ok(format!(
                "(SELECT row_to_json(flusso_row.*) FROM (SELECT {}) AS flusso_row)",
                columns.join(", ")
            ));
        }
        let chunks: Vec<String> = values
            .chunks(MAX_PAIRS_PER_OBJECT)
            .map(|chunk| format!("jsonb_build_object({})", pairs(chunk)))
            .collect();
        Ok(format!("({})::json", chunks.join(" || ")))
    }

    /// The root row's `document`: its object, unless a column whose type
    /// shaped the query ([`ValueColumns::numbers`]) has another type by now.
    /// Then it is a JSON `null`, which no object is, so the caller reads the
    /// types again. Never an SQL `NULL`, which the batched query drops as a
    /// key with no row.
    pub(super) fn document(&mut self, schema: &IndexSchema) -> Result<String> {
        let object = self.object(
            &schema.fields,
            &schema.table,
            ROOT,
            schema.primary_key.as_ref(),
        )?;
        if self.values.numbers.is_empty() {
            return Ok(object);
        }
        let current: Vec<String> = self
            .values
            .numbers
            .iter()
            .map(|((table, column), number)| {
                format!(
                    "pg_typeof((NULL::{}.{}).{})::oid = {}",
                    qident(self.db.as_ref()),
                    qident(table),
                    qident(column),
                    number.type_oid
                )
            })
            .collect();
        Ok(format!(
            "CASE WHEN (SELECT {}) THEN {object} ELSE 'null'::json END",
            current.join(" AND ")
        ))
    }

    fn field_value(
        &mut self,
        field: &Field,
        table: &TableName,
        parent_alias: &str,
        parent_pk: Option<&ColumnName>,
    ) -> Result<String> {
        match &field.source {
            FieldSource::Relation(Relation::Join(join)) => {
                self.join_value(join, parent_alias, parent_pk)
            }
            FieldSource::Relation(Relation::Aggregate(aggregate)) => {
                self.aggregate_value(aggregate, parent_alias, parent_pk)
            }
            FieldSource::Column(column) => Ok(self.column_value(column, table, parent_alias)),
            FieldSource::Group(nested) => self.object(nested, table, parent_alias, parent_pk),
            FieldSource::Geo(geo) => Ok(geo_value(geo, parent_alias)),
            FieldSource::Constant(value) => Ok(literal_or_null(value)),
            FieldSource::Script(_) => Ok("NULL".to_owned()),
        }
    }

    fn join_value(
        &mut self,
        join: &Join,
        parent_alias: &str,
        parent_pk: Option<&ColumnName>,
    ) -> Result<String> {
        match &join.kind {
            // The parent row points at the target: correlate the target's
            // primary key with the parent's own column. No parent pk needed.
            JoinKind::BelongsTo { column } => {
                let target = &join.table;
                let target_pk = self.pk_of(target)?;
                let alias = self.alias();
                let object = self.object(&join.fields, target, &alias, Some(&target_pk))?;
                let filters = self.filters(join.filters.as_deref(), &alias, target)?;
                Ok(format!(
                    "(SELECT {object} FROM {} AS {} WHERE {} = {}{}{filters} LIMIT 1)",
                    qtable(self.db, target),
                    qident(&alias),
                    qcol(&alias, &target_pk),
                    qcol(parent_alias, column),
                    on_clause(&join.on, &alias, parent_alias),
                ))
            }
            JoinKind::HasOne { foreign_key } => {
                let parent_pk = require_pk(parent_pk)?;
                let child = &join.table;
                let child_pk = self.pk_of(child)?;
                let alias = self.alias();
                let object = self.object(&join.fields, child, &alias, Some(&child_pk))?;
                let filters = self.filters(join.filters.as_deref(), &alias, child)?;
                let order = order_clause(join.order_by.as_deref(), &alias);
                Ok(format!(
                    "(SELECT {object} FROM {} AS {} WHERE {} = {}{}{filters}{order} LIMIT 1)",
                    qtable(self.db, child),
                    qident(&alias),
                    qcol(&alias, foreign_key),
                    qcol(parent_alias, parent_pk),
                    on_clause(&join.on, &alias, parent_alias),
                ))
            }
            JoinKind::HasMany { foreign_key } => {
                let parent_pk = require_pk(parent_pk)?;
                let child = &join.table;
                let child_pk = self.pk_of(child)?;
                let derived = self.alias();
                let object = self.object(&join.fields, child, &derived, Some(&child_pk))?;
                let inner = self.alias();
                let filters = self.filters(join.filters.as_deref(), &inner, child)?;
                let inner_sql = format!(
                    "SELECT {ia}.* FROM {} AS {ia} WHERE {} = {}{}{filters}{}{}",
                    qtable(self.db, child),
                    qcol(&inner, foreign_key),
                    qcol(parent_alias, parent_pk),
                    on_clause(&join.on, &inner, parent_alias),
                    order_clause(join.order_by.as_deref(), &inner),
                    limit_clause(join.limit),
                    ia = qident(&inner),
                );
                Ok(json_agg_subquery(
                    &object,
                    &inner_sql,
                    &derived,
                    order_clause(join.order_by.as_deref(), &derived),
                ))
            }
            JoinKind::ManyToMany { through } => {
                let parent_pk = require_pk(parent_pk)?;
                let far = &join.table;
                let far_pk = self.pk_of(far)?;
                let derived = self.alias();
                let object = self.object(&join.fields, far, &derived, Some(&far_pk))?;
                let far_alias = self.alias();
                let junction_alias = self.alias();
                let filters = self.filters(join.filters.as_deref(), &far_alias, far)?;
                let junction_filters =
                    self.filters(through.filters.as_deref(), &junction_alias, &through.table)?;
                let inner_sql = format!(
                    "SELECT {fa}.* FROM {} AS {fa} JOIN {} AS {ja} ON {} = {} WHERE {} = {}{filters}{junction_filters}{}{}",
                    qtable(self.db, far),
                    qtable(self.db, &through.table),
                    qcol(&junction_alias, &through.right_key),
                    qcol(&far_alias, &far_pk),
                    qcol(&junction_alias, &through.left_key),
                    qcol(parent_alias, parent_pk),
                    order_clause(join.order_by.as_deref(), &far_alias),
                    limit_clause(join.limit),
                    fa = qident(&far_alias),
                    ja = qident(&junction_alias),
                );
                Ok(json_agg_subquery(
                    &object,
                    &inner_sql,
                    &derived,
                    order_clause(join.order_by.as_deref(), &derived),
                ))
            }
        }
    }

    /// A scalar subquery reducing the related rows. The rows are tied to the
    /// parent by `<key> = parent.pk` (plus the `on` pairs), or, across `via`,
    /// by `<key> IN (<the last hop's keys>)` (see
    /// [`parent_match`](Self::parent_match)). `exists` wraps the same rows in
    /// `EXISTS`.
    fn aggregate_value(
        &mut self,
        aggregate: &Aggregate,
        parent_alias: &str,
        parent_pk: Option<&ColumnName>,
    ) -> Result<String> {
        let parent_pk = require_pk(parent_pk)?;
        let parent = self.parent_match(&aggregate.via, parent_alias, parent_pk)?;
        let rows = match &aggregate.key {
            AggregateKey::Direct(foreign_key) => {
                let alias = self.alias();
                let function = self.aggregate_function(aggregate, &alias)?;
                let filters =
                    self.filters(aggregate.filters.as_deref(), &alias, &aggregate.table)?;
                format!(
                    "(SELECT {function} FROM {} AS {} WHERE {}{filters})",
                    qtable(self.db, &aggregate.table),
                    qident(&alias),
                    parent.link(&alias, foreign_key, &aggregate.on),
                )
            }
            AggregateKey::Through(through) => {
                let far_pk = self.pk_of(&aggregate.table)?;
                let alias = self.alias();
                let junction_alias = self.alias();
                let function = self.aggregate_function(aggregate, &alias)?;
                let junction_filters =
                    self.filters(through.filters.as_deref(), &junction_alias, &through.table)?;
                let filters =
                    self.filters(aggregate.filters.as_deref(), &alias, &aggregate.table)?;
                let far = qtable(self.db, &aggregate.table);
                let junction = qtable(self.db, &through.table);
                let right_key = qcol(&junction_alias, &through.right_key);
                let linked = parent.link(&junction_alias, &through.left_key, &[]);
                let far_key = qcol(&alias, &far_pk);
                let fa = qident(&alias);
                let ja = qident(&junction_alias);
                if aggregate.distinct {
                    format!(
                        "(SELECT {function} FROM {far} AS {fa} WHERE {far_key} IN (SELECT {right_key} FROM {junction} AS {ja} WHERE {linked}{junction_filters}){filters})"
                    )
                } else {
                    format!(
                        "(SELECT {function} FROM {far} AS {fa} JOIN {junction} AS {ja} ON {right_key} = {far_key} WHERE {linked}{filters}{junction_filters})"
                    )
                }
            }
        };
        Ok(if matches!(aggregate.op, AggregateOp::Exists) {
            format!("(EXISTS {rows})")
        } else {
            rows
        })
    }

    /// What an aggregate selects over its rows aliased `alias`. A `bytea` it
    /// returns is rendered as hex text ([`hex_text`]): `min`/`max` over a
    /// `bytea` column, and each key of an `ids` over a `bytea` key.
    fn aggregate_function(&self, aggregate: &Aggregate, alias: &str) -> Result<String> {
        let table = &aggregate.table;
        if let AggregateOp::Ids { .. } = aggregate.op {
            let pk = self.pk_of(table)?;
            let key = qcol(alias, &pk);
            return Ok(ids_agg(&match self.bytes_of(table, &pk) {
                Some(Bytes::Scalar) => hex_text(&key),
                _ => key,
            }));
        }
        let function = agg_function(&aggregate.op, |input| {
            self.aggregate_input(input, table, alias)
        });
        Ok(match &aggregate.op {
            AggregateOp::Min(Expression::Column(column))
            | AggregateOp::Max(Expression::Column(column))
                if self.bytes_of(table, column) == Some(Bytes::Scalar) =>
            {
                hex_text(&function)
            }
            _ => function,
        })
    }

    /// What an aggregate over `table` folds. An expression over an integer
    /// column is computed in `numeric`, so it can't overflow, unless another of
    /// its columns isn't a number.
    fn aggregate_input(&self, input: &Expression, table: &TableName, alias: &str) -> String {
        let number = |column: &ColumnName| {
            self.values
                .numbers
                .get(&(table.to_string(), column.to_string()))
        };
        let is_integer = |column: &ColumnName| number(column).is_some_and(|number| number.integer);
        let columns = input.columns();
        let exact = input.as_column().is_none()
            && columns.iter().all(|column| number(column).is_some())
            && columns.iter().any(|column| is_integer(column));
        if exact {
            exact_arithmetic(input, alias, &is_integer)
        } else {
            arithmetic(input, alias)
        }
    }

    /// A column's value. A `bytea` (or `bytea[]`) one is rendered as the hex
    /// text `bytea_output = hex` gives, in the query itself: a session setting
    /// may not reach this query through a transaction-mode pooler. No transform
    /// takes a `bytea`, so a scalar one with transforms is left to fail as before.
    fn column_value(&self, column: &Column, table: &TableName, alias: &str) -> String {
        let plain = || {
            column_value(
                &column.column,
                &column.transforms,
                column.default.as_ref(),
                column.array,
                alias,
            )
        };
        let Some(bytes) = self.bytes_of(table, &column.column) else {
            return plain();
        };
        if !column.array && !column.transforms.is_empty() {
            return plain();
        }
        let value = column_value(
            &column.column,
            &[],
            column.default.as_ref(),
            column.array,
            alias,
        );
        let hex = match bytes {
            Bytes::Scalar => hex_text(&value),
            Bytes::Array => hex_array(&value),
        };
        if column.array {
            element_transformed(hex, &column.transforms)
        } else {
            hex
        }
    }

    fn bytes_of(&self, table: &TableName, column: &ColumnName) -> Option<Bytes> {
        self.values
            .bytes
            .get(&(table.to_string(), column.to_string()))
            .copied()
    }

    /// What ties an aggregate's rows to its parent row: the parent itself for
    /// a one-hop aggregate. Each `via` hop wraps it in one more level, a
    /// subquery over the hop's rows tied to the level before it, so the key
    /// ends up matching the last hop's rows. A row of a foreign-key chain has
    /// one parent, so no level repeats a row.
    fn parent_match(
        &mut self,
        via: &[ViaHop],
        parent_alias: &str,
        parent_pk: &ColumnName,
    ) -> Result<ParentMatch> {
        let mut parent = ParentMatch::Row {
            alias: parent_alias.to_owned(),
            pk: parent_pk.clone(),
        };
        for hop in via {
            let pk = self.pk_of(&hop.table)?;
            let alias = self.alias();
            let filters = self.filters(hop.filters.as_deref(), &alias, &hop.table)?;
            let link = parent.link(&alias, &hop.foreign_key, &hop.on);
            parent = ParentMatch::Hop {
                rows: format!(
                    "FROM {} AS {} WHERE {link}{filters}",
                    qtable(self.db, &hop.table),
                    qident(&alias),
                ),
                alias,
                pk,
            };
        }
        Ok(parent)
    }

    /// `… AND (cond)` for each filter, qualified to `alias`; `table` names the
    /// relation being filtered, so operands cast to their column's real type.
    pub(super) fn filters(
        &mut self,
        filters: Option<&[Filter]>,
        alias: &str,
        table: &TableName,
    ) -> Result<String> {
        let mut out = String::new();
        if let Some(filters) = filters {
            for filter in filters {
                let condition = self.filter(filter, alias, table)?;
                out.push_str(" AND (");
                out.push_str(&condition);
                out.push(')');
            }
        }
        Ok(out)
    }

    fn filter(&mut self, filter: &Filter, alias: &str, table: &TableName) -> Result<String> {
        match filter {
            Filter::Raw(raw) => Ok(raw.raw.as_ref().to_owned()),
            Filter::NullCheck(check) => Ok(format!(
                "{} IS {}",
                qcol(alias, &check.column),
                match check.op {
                    NullOp::IsNull => "NULL",
                    NullOp::IsNotNull => "NOT NULL",
                },
            )),
            Filter::ValueOp(op) => self.value_op(op, alias, table),
        }
    }

    fn value_op(
        &mut self,
        filter: &ValueOpFilter,
        alias: &str,
        table: &TableName,
    ) -> Result<String> {
        let column = qcol(alias, &filter.column);
        let target = &filter.column;
        let expr = match (&filter.op, &filter.value) {
            (FilterOp::Eq, FilterValue::Single(v)) => {
                format!("{column} = {}", self.typed_param(v, table, target)?)
            }
            (FilterOp::Neq, FilterValue::Single(v)) => {
                format!("{column} <> {}", self.typed_param(v, table, target)?)
            }
            (FilterOp::Lt, FilterValue::Single(v)) => {
                format!("{column} < {}", self.typed_param(v, table, target)?)
            }
            (FilterOp::Lte, FilterValue::Single(v)) => {
                format!("{column} <= {}", self.typed_param(v, table, target)?)
            }
            (FilterOp::Gt, FilterValue::Single(v)) => {
                format!("{column} > {}", self.typed_param(v, table, target)?)
            }
            (FilterOp::Gte, FilterValue::Single(v)) => {
                format!("{column} >= {}", self.typed_param(v, table, target)?)
            }
            (FilterOp::Like, FilterValue::Single(v)) => {
                format!("{column} LIKE {}", self.typed_param(v, table, target)?)
            }
            (FilterOp::Ilike, FilterValue::Single(v)) => {
                format!("{column} ILIKE {}", self.typed_param(v, table, target)?)
            }
            (FilterOp::In, FilterValue::List(vs)) => {
                format!("{column} IN ({})", self.typed_params(vs, table, target)?)
            }
            (FilterOp::NotIn, FilterValue::List(vs)) => {
                format!(
                    "{column} NOT IN ({})",
                    self.typed_params(vs, table, target)?
                )
            }
            (FilterOp::Between, FilterValue::Range(lo, hi)) => format!(
                "{column} BETWEEN {} AND {}",
                self.typed_param(lo, table, target)?,
                self.typed_param(hi, table, target)?,
            ),
            (op, _) => {
                return Err(SourceError::Query(format!(
                    "filter operator {op:?} does not match its value's arity"
                )));
            }
        };
        Ok(expr)
    }

    /// A bound value cast to its column's catalog SQL type — `$n::<type>`.
    ///
    /// Every value re-injected into a predicate — filter operands *and* the
    /// keys/foreign keys that drive document lookup — goes through here, so a
    /// non-`text` column compares against its own type (`uuid = uuid`,
    /// `date = date`) instead of degrading to `text` and tripping
    /// `operator does not exist: uuid = text`. The type carries no size (see
    /// [`PgDocumentBuilder::key_type`](crate::document::PgDocumentBuilder::key_type)),
    /// so the cast never changes the value: one past the column's size
    /// compares as written and matches no row it does not equal.
    /// A missing type is an internal error, not a silent bare bind: that is what
    /// keeps the cast mandatory.
    pub(super) fn typed_placeholder(
        &mut self,
        value: GenericValue,
        table: &TableName,
        column: &ColumnName,
    ) -> Result<String> {
        let sql_type = self
            .col_types
            .get(&(table.to_string(), column.to_string()))
            .ok_or_else(|| {
                SourceError::Query(format!("internal: missing type for `{table}.{column}`"))
            })?
            .clone();
        let placeholder = self.placeholder(value)?;
        Ok(format!("{placeholder}::{sql_type}"))
    }

    /// The keys of one kind as one array parameter, cast element by element
    /// from the type they are bound as (`bound`, [`sql::bound_type`]) to the
    /// key column's type: `$n::<bound>[]::<key type>[]`, the cast
    /// [`key_placeholder`](Self::key_placeholder) gives one key.
    ///
    /// [`sql::bound_type`]: super::sql::bound_type
    pub(super) fn key_array(
        &mut self,
        keys: Vec<GenericValue>,
        bound: &Type,
        table: &TableName,
        column: &ColumnName,
    ) -> Result<KeyArray> {
        let key_type = self
            .col_types
            .get(&(table.to_string(), column.to_string()))
            .ok_or_else(|| {
                SourceError::Query(format!("internal: missing type for `{table}.{column}`"))
            })?
            .clone();
        self.params.push(GenericValue::Array(keys));
        Ok(KeyArray {
            sql: format!("${}::{}[]::{key_type}[]", self.params.len(), bound.name()),
            converted: (!super::sql::is_bound_as(bound, &key_type))
                .then(|| super::sql::compared_as(&key_type).to_owned()),
        })
    }

    /// Positions as one `bigint[]` parameter.
    pub(super) fn positions(&mut self, positions: Vec<i64>) -> String {
        self.params.push(GenericValue::Array(
            positions.into_iter().map(GenericValue::BigInt).collect(),
        ));
        format!("${}::int8[]", self.params.len())
    }

    /// [`typed_placeholder`](Self::typed_placeholder) for a key, whose value
    /// is typed, or the text a type's value stays when it can't be (see
    /// [`key_cast`](super::sql::key_cast)).
    pub(super) fn key_placeholder(
        &mut self,
        value: GenericValue,
        table: &TableName,
        column: &ColumnName,
    ) -> Result<String> {
        let sql_type = self
            .col_types
            .get(&(table.to_string(), column.to_string()))
            .ok_or_else(|| {
                SourceError::Query(format!("internal: missing type for `{table}.{column}`"))
            })?
            .clone();
        let cast = super::sql::key_cast(&value, &sql_type).ok_or_else(|| {
            SourceError::Query("cannot bind null, array, or map as a parameter".into())
        })?;
        let placeholder = self.placeholder(value)?;
        Ok(format!("{placeholder}{cast}"))
    }

    /// [`typed_placeholder`](Self::typed_placeholder) for a filter operand, whose
    /// value is carried as a raw string.
    fn typed_param(
        &mut self,
        value: &str,
        table: &TableName,
        column: &ColumnName,
    ) -> Result<String> {
        self.typed_placeholder(GenericValue::String(value.to_owned()), table, column)
    }

    fn typed_params(
        &mut self,
        values: &[String],
        table: &TableName,
        column: &ColumnName,
    ) -> Result<String> {
        let mut placeholders = Vec::with_capacity(values.len());
        for value in values {
            placeholders.push(self.typed_param(value, table, column)?);
        }
        Ok(placeholders.join(", "))
    }

    /// A boolean SQL expression that is true when the root row is soft-deleted:
    /// the marker is truthy (true boolean or any present value) and the optional
    /// `when` filters match. Generic over the marker's type via `pg_typeof`.
    pub(super) fn soft_delete_predicate(&mut self, schema: &IndexSchema) -> Result<Option<String>> {
        let when = match &schema.soft_delete {
            None => return Ok(None),
            Some(SoftDelete::Column(c)) => c.when.as_deref(),
            Some(SoftDelete::Field(f)) => f.when.as_deref(),
        };
        let Some(column) = source::soft_delete_column(schema).cloned() else {
            return Ok(None);
        };
        let marker = qcol(ROOT, &column);
        // The cast goes through `text` so the expression plans for any marker
        // type (timestamp, text, …); Postgres type-checks every CASE branch up
        // front, and a direct `{marker}::boolean` would be rejected at plan
        // time for a non-boolean column even though the guard makes that branch
        // unreachable at runtime.
        let truthy = format!(
            "CASE WHEN {marker} IS NULL THEN false \
             WHEN pg_typeof({marker}) = 'boolean'::regtype THEN {marker}::text::boolean \
             ELSE true END"
        );
        let when_sql = self.filters(when, ROOT, &schema.table)?;
        Ok(Some(format!("({truthy}){when_sql}")))
    }
}

/// The rows an aggregate level is tied to: the parent row in scope, or the
/// rows of the last `via` hop, selected in a subquery.
enum ParentMatch {
    Row {
        alias: String,
        pk: ColumnName,
    },
    Hop {
        alias: String,
        pk: ColumnName,
        /// `FROM … WHERE …` over the hop's rows, already tied to the level
        /// before it.
        rows: String,
    },
}

impl ParentMatch {
    /// The condition tying `alias` (a row keyed by `key` and `on`) to these
    /// rows. Against a hop, the `on` pairs turn the `IN` into a row-value
    /// `IN`, so their `local` columns are selected where the hop's alias is in
    /// scope; a row value holding a null matches nothing, like `=`.
    fn link(&self, alias: &str, key: &ColumnName, on: &[ColumnPair]) -> String {
        match self {
            ParentMatch::Row { alias: parent, pk } => format!(
                "{} = {}{}",
                qcol(alias, key),
                qcol(parent, pk),
                on_clause(on, alias, parent),
            ),
            ParentMatch::Hop {
                alias: hop,
                pk,
                rows,
            } if on.is_empty() => {
                format!("{} IN (SELECT {} {rows})", qcol(alias, key), qcol(hop, pk))
            }
            ParentMatch::Hop {
                alias: hop,
                pk,
                rows,
            } => {
                let (related, local): (Vec<String>, Vec<String>) = on
                    .iter()
                    .map(|pair| (qcol(alias, &pair.related), qcol(hop, &pair.local)))
                    .unzip();
                format!(
                    "({}, {}) IN (SELECT {}, {} {rows})",
                    qcol(alias, key),
                    related.join(", "),
                    qcol(hop, pk),
                    local.join(", "),
                )
            }
        }
    }
}

/// ` AND related = parent.local` for each `on` pair: `alias` is the hop's row,
/// `parent_alias` the row before it.
fn on_clause(on: &[ColumnPair], alias: &str, parent_alias: &str) -> String {
    on.iter()
        .map(|pair| {
            format!(
                " AND {} = {}",
                qcol(alias, &pair.related),
                qcol(parent_alias, &pair.local)
            )
        })
        .collect()
}

fn require_pk(parent_pk: Option<&ColumnName>) -> Result<&ColumnName> {
    parent_pk.ok_or_else(|| {
        SourceError::Unsupported(
            "relations require the parent table to declare a primary key".into(),
        )
    })
}
