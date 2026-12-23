//! Pure SQL-string helpers: identifier/table quoting, value expressions
//! (columns with transforms/defaults, geo points), `json_agg` wrapping, and the
//! `ORDER BY` / `LIMIT` / aggregate-function fragments. All take already-validated
//! schema types and produce SQL text; the [`Builder`](super::builder::Builder)
//! and the entry queries assemble them.

use kernel::{
    AggregateOp, BinaryOp, ColumnName, DatabaseSchema, Direction, Expression, GenericValue, Geo,
    OrderBy, TableName, Transform,
};
use tokio_postgres::types::Type;

/// Wrap a per-row `object` over a filtered/ordered/limited `inner` subquery in a
/// `json_agg`, aliasing the derived rows as `derived` (which `object` and its
/// nested subqueries reference).
pub(super) fn json_agg_subquery(
    object: &str,
    inner: &str,
    derived: &str,
    agg_order: String,
) -> String {
    format!(
        "(SELECT coalesce(json_agg({object}{agg_order}), '[]'::json) FROM ({inner}) AS {})",
        qident(derived),
    )
}

/// A column value expression: the qualified column, wrapped by transforms and a
/// default. Defaults render as unknown-typed literals so Postgres adapts them
/// to the column's type.
///
/// An array column applies its transforms to each element instead
/// ([`element_transformed`]) and leaves its default to the decoder, which
/// writes the list when the value is null.
pub(super) fn column_value(
    column: &ColumnName,
    transforms: &[Transform],
    default: Option<&GenericValue>,
    array: bool,
    alias: &str,
) -> String {
    if array {
        return element_transformed(qcol(alias, column), transforms);
    }
    let mut expr = transformed(qcol(alias, column), transforms);
    if let Some(literal) = default.and_then(scalar_literal) {
        expr = format!("coalesce({expr}, {literal})");
    }
    expr
}

/// `expr` wrapped by `transforms`, in order.
pub(super) fn transformed(expr: String, transforms: &[Transform]) -> String {
    transforms
        .iter()
        .fold(expr, |expr, transform| match transform {
            Transform::Lowercase => format!("lower({expr})"),
            Transform::Trim => format!("trim({expr})"),
        })
}

/// The key of the object [`element_transformed`] writes in place of a string
/// element Postgres can't decode; the reader fails the document on it.
pub(in crate::document) const UNDECODABLE: &str = "flusso:undecodable";

/// An array column's value with `transforms` applied to each string element,
/// in order, as `json`. With no transforms, the column as it is.
///
/// - Read through `to_json`, so a `[]` column and a `json`/`jsonb` one share
///   this path. `jsonb` would refuse, with the whole query, a `json` value
///   holding what its own text can't (`\u0000`).
/// - A value that is not an array is wrapped first: `json_array_elements`
///   fails on a scalar.
/// - A non-string element passes through, for the decoder to judge.
/// - A string Postgres can't decode, which no transform takes, becomes
///   `{"flusso:undecodable": null}`, which fails the document.
/// - SQL `NULL` and a JSON `null` stay null; an empty array stays empty.
pub(super) fn element_transformed(column: String, transforms: &[Transform]) -> String {
    if transforms.is_empty() {
        return column;
    }
    let value = format!("to_json({column})");
    let element = transformed("e.v #>> '{}'".to_owned(), transforms);
    let undecodable = undecodable("e.v::text");
    format!(
        "CASE WHEN coalesce(json_typeof({value}), 'null') = 'null' THEN NULL ELSE coalesce((\
         SELECT json_agg(CASE WHEN json_typeof(e.v) <> 'string' THEN e.v \
         WHEN {undecodable} THEN json_build_object('{UNDECODABLE}', NULL) \
         ELSE to_json({element}) END ORDER BY e.o) \
         FROM json_array_elements(CASE json_typeof({value}) WHEN 'array' THEN {value} \
         ELSE json_build_array({value}) END) WITH ORDINALITY AS e(v, o)\
         ), '[]'::json) END"
    )
}

/// Whether the JSON string `text` holds an escape Postgres can't turn into
/// text: `\u0000`, or one half of a surrogate pair. An escaped backslash is
/// blanked out first, then every whole pair, so neither reads as one.
fn undecodable(text: &str) -> String {
    let escapes = format!(r"replace({text}, E'\\\\', ' ')");
    let unpaired = format!(
        r"regexp_replace({escapes}, E'\\\\u[dD][89abAB][0-9a-fA-F]{{2}}\\\\u[dD][c-fC-F][0-9a-fA-F]{{2}}', ' ', 'g')"
    );
    format!(r"(position(E'\\u' IN {text}) > 0 AND {unpaired} ~ E'\\\\u(0000|[dD][89a-fA-F])')")
}

/// A `geo_point` value: `{ "lat": …, "lon": … }`, or SQL `NULL` when either
/// coordinate is null — so a missing point is absent rather than an invalid
/// `{lat: null, lon: null}` OpenSearch would reject.
pub(super) fn geo_value(geo: &Geo, alias: &str) -> String {
    let lat = qcol(alias, &geo.lat);
    let lon = qcol(alias, &geo.lon);
    format!(
        "CASE WHEN {lat} IS NULL OR {lon} IS NULL THEN NULL \
         ELSE json_build_object('lat', {lat}, 'lon', {lon}) END"
    )
}

fn scalar_literal(value: &GenericValue) -> Option<String> {
    let text = match value {
        GenericValue::Bool(b) => b.to_string(),
        GenericValue::SmallInt(i) => i.to_string(),
        GenericValue::Int(i) => i.to_string(),
        GenericValue::BigInt(i) => i.to_string(),
        GenericValue::Float(f) => f.to_string(),
        GenericValue::Double(f) => f.to_string(),
        GenericValue::Decimal(d) => d.to_string(),
        GenericValue::BigDecimal(d) => d.as_str().to_owned(),
        GenericValue::String(s) => s.clone(),
        GenericValue::Uuid(u) => u.to_string(),
        GenericValue::Date(d) => d.to_string(),
        GenericValue::Time(t) => t.to_string(),
        GenericValue::Timestamp(ts) => ts.to_string(),
        GenericValue::TimestampTz(ts) => ts.to_rfc3339(),
        GenericValue::Bytes(_)
        | GenericValue::Null
        | GenericValue::Array(_)
        | GenericValue::Map(_) => return None,
    };
    Some(sql_string(&text))
}

/// A scalar value as a SQL literal, or `null` for a null or non-scalar value.
pub(super) fn literal_or_null(value: &GenericValue) -> String {
    scalar_literal(value).unwrap_or_else(|| "null".to_owned())
}

pub(super) fn json_key(name: &str) -> String {
    sql_string(name)
}

fn sql_string(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// The cast a bound key takes: `::<bound>::<key_type>`, where `key_type` is
/// the column's base type with no modifier (`PgDocumentBuilder::key_type`:
/// a cast to a size truncates or rounds a key) and `bound` is the
/// type the value is sent as ([`bound_type`]), `text` for a key carried as
/// text (a value its type's parser can't represent, like `infinity`), so the
/// database parses it as it rendered it.
///
/// The bound type is spelled out so a statement's text names every
/// parameter's type: the connection keys its prepared statements by text and
/// declared types, PgBouncer and `pg_stat_statements` by text alone, and a
/// text bound with another type than it was prepared with would read its
/// value in the wrong binary format. Postgres casts from the bound type
/// either way, so the spelling changes nothing else. `None` for a value that
/// can't be bound.
pub(super) fn key_cast(value: &GenericValue, key_type: &str) -> Option<String> {
    bound_type(value).map(|bound| format!("::{}::{key_type}", bound.name()))
}

/// Whether `key_type` is the type `bound` itself, so a value bound as it is
/// cast to its own type. A key type is schema-qualified, its name quoted
/// where Postgres quotes it (`pg_catalog."numeric"`); every type a value is
/// bound as lives in `pg_catalog`.
pub(super) fn is_bound_as(bound: &Type, key_type: &str) -> bool {
    key_type
        .strip_prefix("pg_catalog.")
        .is_some_and(|name| name.trim_matches('"') == bound.name())
}

/// The type Postgres compares a column of `key_type` as: the type itself, or
/// `text` for a `varchar`, which has no `=` of its own and is read as `text`
/// on both sides.
pub(super) fn compared_as(key_type: &str) -> &str {
    let varchar = key_type
        .strip_prefix("pg_catalog.")
        .is_some_and(|name| name.trim_matches('"') == "varchar");
    if varchar { "pg_catalog.text" } else { key_type }
}

/// The SQL type a value is bound as, declared with that type and spelled by
/// its [`name`](Type::name) in a statement's text; `None` for one that can't
/// be bound.
pub(super) fn bound_type(value: &GenericValue) -> Option<Type> {
    Some(match value {
        GenericValue::Bool(_) => Type::BOOL,
        GenericValue::SmallInt(_) => Type::INT2,
        GenericValue::Int(_) => Type::INT4,
        GenericValue::BigInt(_) => Type::INT8,
        GenericValue::Float(_) => Type::FLOAT4,
        GenericValue::Double(_) => Type::FLOAT8,
        GenericValue::Decimal(_) => Type::NUMERIC,
        GenericValue::String(_) | GenericValue::BigDecimal(_) => Type::TEXT,
        GenericValue::Uuid(_) => Type::UUID,
        GenericValue::Date(_) => Type::DATE,
        GenericValue::Time(_) => Type::TIME,
        GenericValue::Timestamp(_) => Type::TIMESTAMP,
        GenericValue::TimestampTz(_) => Type::TIMESTAMPTZ,
        GenericValue::Bytes(_) => Type::BYTEA,
        GenericValue::Null | GenericValue::Array(_) | GenericValue::Map(_) => return None,
    })
}

/// Each type [`bound_type`] names, with the type of an array of it.
const ARRAYS: [(Type, Type); 14] = [
    (Type::BOOL, Type::BOOL_ARRAY),
    (Type::INT2, Type::INT2_ARRAY),
    (Type::INT4, Type::INT4_ARRAY),
    (Type::INT8, Type::INT8_ARRAY),
    (Type::FLOAT4, Type::FLOAT4_ARRAY),
    (Type::FLOAT8, Type::FLOAT8_ARRAY),
    (Type::NUMERIC, Type::NUMERIC_ARRAY),
    (Type::TEXT, Type::TEXT_ARRAY),
    (Type::UUID, Type::UUID_ARRAY),
    (Type::DATE, Type::DATE_ARRAY),
    (Type::TIME, Type::TIME_ARRAY),
    (Type::TIMESTAMP, Type::TIMESTAMP_ARRAY),
    (Type::TIMESTAMPTZ, Type::TIMESTAMPTZ_ARRAY),
    (Type::BYTEA, Type::BYTEA_ARRAY),
];

/// The array of `element`, one of the types [`bound_type`] names;
/// [`Type::UNKNOWN`] for any other, which no parameter is declared as.
pub(super) fn array_of(element: &Type) -> Type {
    ARRAYS
        .iter()
        .find(|(scalar, _)| scalar == element)
        .map_or(Type::UNKNOWN, |(_, array)| array.clone())
}

pub(super) fn qident(ident: &str) -> String {
    format!("\"{ident}\"")
}

pub(super) fn qcol(alias: &str, column: &ColumnName) -> String {
    format!("\"{alias}\".\"{column}\"")
}

pub(super) fn qtable(db: &DatabaseSchema, table: &TableName) -> String {
    format!("\"{db}\".\"{table}\"")
}

pub(super) fn order_clause(order_by: Option<&[OrderBy]>, alias: &str) -> String {
    let Some(order_by) = order_by else {
        return String::new();
    };
    if order_by.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = order_by
        .iter()
        .map(|ob| format!("{} {}", qcol(alias, &ob.column), direction(ob.direction)))
        .collect();
    format!(" ORDER BY {}", parts.join(", "))
}

fn direction(direction: Option<Direction>) -> &'static str {
    match direction {
        Some(Direction::Desc) => "DESC",
        _ => "ASC",
    }
}

pub(super) fn limit_clause(limit: Option<u64>) -> String {
    limit.map(|n| format!(" LIMIT {n}")).unwrap_or_default()
}

/// The scalar aggregate expression for `op` over rows aliased `alias`, with
/// `input` rendering what it folds. `ids` is handled separately ([`ids_agg`])
/// because its emitted SQL shape varies by key (direct vs through) — only the
/// column-folding ops flow through here.
pub(super) fn agg_function(op: &AggregateOp, input: impl Fn(&Expression) -> String) -> String {
    match op {
        AggregateOp::Count => "count(*)".to_owned(),
        // The builder wraps the subquery in `EXISTS`; the selected value is unread.
        AggregateOp::Exists => "1".to_owned(),
        AggregateOp::Sum(expression) => format!("sum({})", input(expression)),
        AggregateOp::Avg(expression) => format!("avg({})", input(expression)),
        AggregateOp::Min(expression) => format!("min({})", input(expression)),
        AggregateOp::Max(expression) => format!("max({})", input(expression)),
        // The `ids` arms emit through `ids_agg`; reaching here is a builder bug.
        AggregateOp::Ids { .. } => "null".to_owned(),
    }
}

/// An aggregate input over rows aliased `alias`: each column qualified and
/// quoted, each literal as its validated digits, and every operation in its
/// own parentheses so Postgres evaluates the tree as parsed. A plain column is
/// the bare qualified column. A divisor is wrapped in `NULLIF(…, 0)`: a zero
/// divisor makes that row's value null, which the aggregate skips, instead of
/// failing the whole document query.
pub(super) fn arithmetic(expression: &Expression, alias: &str) -> String {
    match expression {
        Expression::Column(column) => qcol(alias, column),
        Expression::Number(number) => number.as_str().to_owned(),
        Expression::Negate(inner) => format!("(-{})", arithmetic(inner, alias)),
        Expression::Binary {
            op: BinaryOp::Divide,
            left,
            right,
        } => format!(
            "({} / NULLIF({}, 0))",
            arithmetic(left, alias),
            arithmetic(right, alias)
        ),
        Expression::Binary { op, left, right } => format!(
            "({} {} {})",
            arithmetic(left, alias),
            op.symbol(),
            arithmetic(right, alias)
        ),
    }
}

/// [`arithmetic`] with every integer in it carried as `numeric`, so no step
/// overflows an integer type. Dividing an integer by an integer still
/// truncates (`div`), and the result has the digits integers would give.
pub(super) fn exact_arithmetic(
    expression: &Expression,
    alias: &str,
    is_integer: &impl Fn(&ColumnName) -> bool,
) -> String {
    exact(expression, alias, is_integer).0
}

/// An expression's SQL, and whether Postgres computes it in integers when no
/// column is cast.
fn exact(
    expression: &Expression,
    alias: &str,
    is_integer: &impl Fn(&ColumnName) -> bool,
) -> (String, bool) {
    match expression {
        Expression::Column(column) if is_integer(column) => {
            (format!("{}::numeric", qcol(alias, column)), true)
        }
        Expression::Column(column) => (qcol(alias, column), false),
        // A literal past `bigint` is a `numeric` to Postgres.
        Expression::Number(number) if number.as_str().parse::<i64>().is_ok() => {
            (format!("{}::numeric", number.as_str()), true)
        }
        Expression::Number(number) => (number.as_str().to_owned(), false),
        Expression::Negate(inner) => {
            let (inner, integer) = exact(inner, alias, is_integer);
            (format!("(-({inner}))"), integer)
        }
        Expression::Binary { op, left, right } => {
            let (left, left_integer) = exact(left, alias, is_integer);
            let (right, right_integer) = exact(right, alias, is_integer);
            let integer = left_integer && right_integer;
            let sql = match op {
                BinaryOp::Divide if integer => format!("div({left}, NULLIF({right}, 0))"),
                BinaryOp::Divide => format!("({left} / NULLIF({right}, 0))"),
                _ => format!("({left} {} {right})", op.symbol()),
            };
            (sql, integer)
        }
    }
}

/// `coalesce(json_agg(<key>), '[]'::json)` — the flat array of a related
/// table's keys an `ids` aggregate collects, never null for an empty relation.
pub(super) fn ids_agg(key: &str) -> String {
    format!("coalesce(json_agg({key}), '[]'::json)")
}

/// A `bytea` expression as the text `bytea_output = hex` renders it (`\x0aff`),
/// whatever the session's `bytea_output`; null stays null. The prefix is an
/// escape string, so `standard_conforming_strings` can't change it either.
pub(super) fn hex_text(bytes: &str) -> String {
    format!("(E'\\\\x' || encode({bytes}, 'hex'))")
}

/// A `bytea[]` expression as JSON, each element as [`hex_text`] renders it, in
/// order, a null element kept. Anything but a one-dimensional array (null,
/// empty, nested) reads as it did, through `to_json`: an empty one is `[]`, and
/// a nested one fails the document either way.
pub(super) fn hex_array(bytes: &str) -> String {
    format!(
        "CASE WHEN array_ndims({bytes}) = 1 THEN (SELECT json_agg({} ORDER BY flusso_bytes.n) \
         FROM unnest({bytes}) WITH ORDINALITY AS flusso_bytes(b, n)) ELSE to_json({bytes}) END",
        hex_text("flusso_bytes.b"),
    )
}
