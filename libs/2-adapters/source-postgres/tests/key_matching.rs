//! The batched build serves exactly the ids a single-document build serves
//! (issue #335), for any key against any stored row: a key decoded as one
//! kind (a change read before an `ALTER … TYPE`) against a row stored as
//! another, and every spelling Postgres reads or writes.
//!
//! A generated differential: every requested key (each `GenericValue` kind,
//! with the edge values Postgres's input and output functions treat
//! specially) against a table of each key type holding every stored text it
//! accepts. For each pair, `build_many` alone, in a batch that also asks for
//! every stored row (the row's other spellings), and in a batch of
//! [`PARAMETERS`] keys of the requested kind (the others of that kind a single
//! build accepts, then the key again) must give what `build` gives: the
//! same upsert, tombstone or error, and the same document body. The batches
//! reach both ways a batch sends its keys: a batch under sixteen keys is
//! written as an array constructor, one of [`PARAMETERS`] passes them as
//! array parameters. A hash-partitioned twin of every table (four
//! partitions) is built by two builders: one that read it as the few-row
//! table it is and so joins its batches at every size, and one that read its
//! leaves as 64 pages each and so looks eight keys or more up one by one.
//! Their batches of 2, 7, 8, 15, 16 and [`PARAMETERS`] keys of one kind reach
//! the joined constructor at every size and the lookup per key with a
//! constructor and with parameters.
//! The database's own `TimeZone` is not UTC, so a `timestamp` ↔
//! `timestamptz` cast shows the builder's session zone.
//!
//! A second differential does the same for ids keyed by several columns:
//! `(a, b)` on a table keyed so (of every key type above and a text under a
//! nondeterministic collation), and on a table with no primary key the whole
//! row `(a, b, name)` or `a` alone, where several rows may share a key: rows
//! equal under `=` but spelled differently (`1.5` and `1.50`, `Ab` and `ab`,
//! `-0` and `0`) and exact duplicates. The document reads `a` as its type, so
//! the row that builds shows. Every table has twins hash-partitioned on `a`,
//! and on `b` for a few types; every index declares `a` as its key or no key.
//! Each id is built alone, in batches of eight, among seventeen of its kinds,
//! and beside every other id; on a partitioned twin, where a batch looks each
//! key up on its own, also in batches of 2, 15, 16 and 17.
//!
//! Requires Docker. Ignored by default; run with:
//!
//! ```text
//! cargo nextest run -p flusso-source-postgres --test key_matching --run-ignored all
//! ```

#![allow(clippy::unwrap_used, unused_crate_dependencies)]

use std::collections::BTreeMap;
use std::str::FromStr;
use std::sync::Arc;

use chrono::{NaiveDate, NaiveTime, TimeZone, Utc};
use kernel::{
    Column, ColumnName, DatabaseSchema, Field, FieldName, FieldSource, FlussoType, GenericValue,
    IndexName, IndexSchema, TableName,
};
use rust_decimal::Decimal;
use source::document::{Document, DocumentBuilder, DocumentId};
use source::{RowKey, SourceSpec};
use source_postgres::PgDocumentBuilder;
use test_postgres::sql::{self, Pool, PoolOptions};
use testcontainers_modules::testcontainers::ImageExt;
use testcontainers_modules::testcontainers::runners::AsyncRunner;

/// The key column types, one table each.
const KEY_TYPES: &[&str] = &[
    "int2",
    "int4",
    "int8",
    "numeric",
    "numeric(10,2)",
    "real",
    "float8",
    "bool",
    "text",
    "varchar(20)",
    "char(5)",
    "citext",
    "date",
    "time",
    "timestamp",
    "timestamptz",
    "uuid",
    "bytea",
    "name",
];

/// A batch this large on an unpartitioned root passes its keys as array
/// parameters (`query::KeyForm`).
const PARAMETERS: usize = 17;

/// The batch sizes a partitioned twin is also built in, besides one key and
/// [`PARAMETERS`]: both sides of the size from which its keys are looked up
/// one by one, and of the size from which they are passed as array
/// parameters.
const PER_KEY_SIZES: &[usize] = &[2, 7, 8, 15, 16];

/// Past `name`'s 63 bytes: a cast to `name` cuts it.
const LONG: &str = "abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyzabcdefghijklmnopqr";

const UUID: &str = "0b7f2d4e-1c2a-4d5e-8f90-1a2b3c4d5e6f";

/// Two more `uuid` rows, so keys of a batch name different rows there too.
const UUID_2: &str = "1c8e3f5a-2d3b-4e6f-9a01-2b3c4d5e6f70";
const UUID_3: &str = "2d9f4a6b-3e4c-4f70-8b12-3c4d5e6f7081";

/// Texts inserted into every table; each keeps those its key type accepts.
const STORED: &[&str] = &[
    "0",
    "1",
    "-1",
    "2",
    "01",
    "1.5",
    "1.50",
    "2.5",
    "-0",
    "1e+20",
    "100000000000000000000",
    "1e-05",
    "0.00001",
    "Infinity",
    "-Infinity",
    "NaN",
    "100000",
    "3000000000",
    "123456789012345678901234567890.5",
    "true",
    "false",
    "abc",
    "ABC",
    "a",
    "2020-01-02",
    "2020-01-03",
    "2020-01-02 00:00:00",
    "2020-01-02 10:00:00",
    "2020-01-02 10:00:00.5",
    "2020-01-02 10:00:00+00",
    "0044-03-15 BC",
    "infinity",
    "10:00:00",
    "10:00:00.5",
    "24:00:00",
    UUID,
    UUID_2,
    UUID_3,
    "\\x0102",
    LONG,
];

/// Keys as the WAL decoder hands them over, every kind, with edge values.
fn requested() -> Vec<GenericValue> {
    use GenericValue as V;
    let decimal = |text: &str| V::Decimal(Decimal::from_str(text).unwrap());
    let day = NaiveDate::from_ymd_opt(2020, 1, 2).unwrap();
    let time =
        |h: u32, m: u32, s: u32, micro: u32| NaiveTime::from_hms_micro_opt(h, m, s, micro).unwrap();
    let at = |t: NaiveTime| day.and_time(t);
    let mut keys = vec![
        V::SmallInt(0),
        V::SmallInt(1),
        V::SmallInt(-1),
        V::SmallInt(2),
        V::SmallInt(i16::MAX),
        V::Int(0),
        V::Int(1),
        V::Int(-1),
        V::Int(2),
        V::Int(100000),
        V::Int(i32::MAX),
        V::BigInt(1),
        V::BigInt(3_000_000_000),
        V::BigInt(9_210_000_000_000_000_000),
        V::BigInt(i64::MAX),
        decimal("0"),
        decimal("1"),
        decimal("1.00"),
        decimal("1.5"),
        decimal("1.50"),
        decimal("2.5"),
        decimal("-1.5"),
        decimal("0.5"),
        decimal("1.234567"),
        decimal("99999999.99"),
        decimal("100000000000000000000"),
        decimal("0.00001"),
        V::Double(0.0),
        V::Double(-0.0),
        V::Double(1.0),
        V::Double(1.5),
        V::Double(2.5),
        V::Double(0.5),
        V::Double(0.1),
        V::Double(1e15),
        V::Double(1e20),
        V::Double(1e-5),
        V::Double(9.21e18),
        V::Double(f64::INFINITY),
        V::Double(f64::NEG_INFINITY),
        V::Double(f64::NAN),
        V::Float(1.5),
        V::Float(0.1),
        V::Float(-0.0),
        V::Float(f32::INFINITY),
        V::Bool(true),
        V::Bool(false),
        V::Date(day),
        V::Date(NaiveDate::from_ymd_opt(-43, 3, 15).unwrap()),
        V::Time(time(10, 0, 0, 0)),
        V::Time(time(10, 0, 0, 500_000)),
        V::Timestamp(at(time(0, 0, 0, 0))),
        V::Timestamp(at(time(10, 0, 0, 0))),
        V::Timestamp(at(time(10, 0, 0, 500_000))),
        V::TimestampTz(Utc.from_utc_datetime(&at(time(0, 0, 0, 0)))),
        V::TimestampTz(Utc.from_utc_datetime(&at(time(10, 0, 0, 0)))),
        V::Uuid(uuid::Uuid::parse_str(UUID).unwrap()),
        V::Uuid(uuid::Uuid::parse_str(UUID_2).unwrap()),
        V::Uuid(uuid::Uuid::parse_str(UUID_3).unwrap()),
        V::Bytes(vec![1, 2]),
        V::Bytes(b"abc".to_vec()),
    ];
    for text in [
        "0",
        "1",
        " 1",
        "1 ",
        "+1",
        "01",
        "-1",
        "2",
        "1_000",
        "1e3",
        "1.5",
        "1.50",
        "2.5",
        "-0",
        "1e+20",
        "100000000000000000000",
        "1e-05",
        "infinity",
        "Infinity",
        "-Infinity",
        "NaN",
        "3000000000",
        "123456789012345678901234567890.5",
        "t",
        "tru",
        "true",
        "TRUE",
        "yes",
        "on",
        "off",
        "abc",
        "ABC",
        "a",
        "a    ",
        "2020-01-02",
        "2020-01-02 10:00:00",
        "2020-01-02 10:00:00+00",
        "2020-01-02T10:00:00Z",
        "2020-01-02 10:00:00.5",
        "2020-01-02 10:00:00.500",
        "epoch",
        "Jan 2 2020",
        "20200102",
        "0044-03-15 BC",
        "10:00",
        "10:00:00",
        "10:00:00.5",
        "10:00:00.500",
        "24:00:00",
        UUID,
        UUID_2,
        UUID_3,
        "0B7F2D4E-1C2A-4D5E-8F90-1A2B3C4D5E6F",
        "{0b7f2d4e-1c2a-4d5e-8f90-1a2b3c4d5e6f}",
        "0b7f2d4e1c2a4d5e8f901a2b3c4d5e6f",
        "\\x0102",
        LONG,
        &LONG[..64],
        &LONG[..63],
    ] {
        keys.push(V::String(text.into()));
    }
    keys
}

/// The SQL type a key is bound as: `sql::bound_type`.
fn bound_type(value: &GenericValue) -> &'static str {
    match value {
        GenericValue::SmallInt(_) => "int2",
        GenericValue::Int(_) => "int4",
        GenericValue::BigInt(_) => "int8",
        GenericValue::Decimal(_) => "numeric",
        GenericValue::Float(_) => "float4",
        GenericValue::Double(_) => "float8",
        GenericValue::Bool(_) => "bool",
        GenericValue::String(_) => "text",
        GenericValue::Uuid(_) => "uuid",
        GenericValue::Date(_) => "date",
        GenericValue::Time(_) => "time",
        GenericValue::Timestamp(_) => "timestamp",
        GenericValue::TimestampTz(_) => "timestamptz",
        GenericValue::Bytes(_) => "bytea",
        other => panic!("no requested key of {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn the_batched_build_serves_the_ids_a_single_build_serves() {
    let container = test_postgres::image()
        .with_cmd([
            "postgres",
            "-c",
            "shared_preload_libraries=pg_stat_statements",
            "-c",
            "pg_stat_statements.max=20000",
        ])
        .start()
        .await
        .unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "ALTER DATABASE postgres SET timezone = 'Asia/Tokyo'",
        "CREATE EXTENSION citext",
        "CREATE EXTENSION pg_stat_statements",
    ] {
        execute(&pool, statement).await.unwrap();
    }

    let mut schemas = BTreeMap::new();
    let mut stored_keys = BTreeMap::new();
    for (table, key_type) in tables() {
        let partitioned = table.starts_with('p');
        let create = format!("CREATE TABLE {table} (id {key_type} PRIMARY KEY, name text)");
        if partitioned {
            execute(&pool, &format!("{create} PARTITION BY HASH (id)"))
                .await
                .unwrap();
            for remainder in 0..4 {
                execute(
                    &pool,
                    &format!(
                        "CREATE TABLE {table}_{remainder} PARTITION OF {table} \
                         FOR VALUES WITH (MODULUS 4, REMAINDER {remainder})"
                    ),
                )
                .await
                .unwrap();
            }
        } else {
            execute(&pool, &create).await.unwrap();
        }
        for text in STORED {
            let quoted = text.replace('\'', "''");
            let _ = execute(
                &pool,
                &format!(
                    "INSERT INTO {table} VALUES ('{quoted}', '{quoted}') ON CONFLICT DO NOTHING"
                ),
            )
            .await;
        }
        let keys: Vec<String> = sql::query_scalar(format!("SELECT format('%s', id) FROM {table}"))
            .fetch_all(&pool)
            .await
            .unwrap();
        stored_keys.insert(table.clone(), keys);
        schemas.insert(index_name(&table), schema(&table));
    }
    let spec = Arc::new(SourceSpec::new(schemas));
    let builder = PgDocumentBuilder::connect(&url, Arc::clone(&spec))
        .await
        .unwrap();
    // A builder keeps a root's size for ten minutes. `builder` reads every
    // table here: the twins as the few-row tables they are, so it joins their
    // batches at every size, and the unpartitioned tables with no pages on
    // record, so it reads them with `= ANY`. `sized` reads the twins once
    // their leaves are on record as 64 pages each, so it looks a batch of
    // eight keys or more up one by one, and the unpartitioned tables once
    // analysed, a page each, so before Postgres 17 it semi-joins a batch of
    // sixteen keys or more to its keys. The twins'
    // catalog is written directly: only the recorded size matters to the form
    // a batch takes, and rows of every key type to fill real pages would add
    // nothing the differential reads.
    for (table, _) in tables() {
        let any = id(&table, GenericValue::String(stored_keys[&table][0].clone()));
        let _ = builder.build(&any).await;
        let _ = builder.build_many(&[any.clone(), any]).await;
        if !table.starts_with('p') {
            execute(&pool, &format!("ANALYZE {table}")).await.unwrap();
            let pages: i32 = sql::query_scalar(format!(
                "SELECT relpages FROM pg_class WHERE oid = '{table}'::regclass"
            ))
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(pages, 1, "{table} is a root of a few pages");
            continue;
        }
        execute(
            &pool,
            &format!(
                "UPDATE pg_class SET relpages = 64 WHERE oid IN \
                 (SELECT relid FROM pg_partition_tree('{table}') WHERE isleaf)"
            ),
        )
        .await
        .unwrap();
    }
    let sized = PgDocumentBuilder::connect(&url, spec).await.unwrap();

    let mut disagreements = Vec::new();
    let mut pairs = 0;
    let requested = requested();
    for (table, key_type) in tables() {
        let others: Vec<DocumentId> = stored_keys[&table]
            .iter()
            .map(|text| id(&table, GenericValue::String(text.clone())))
            .collect();
        let mut singles = Vec::with_capacity(requested.len());
        for key in &requested {
            let id = id(&table, key.clone());
            singles.push(outcome(builder.build(&id).await, &id));
        }
        for (key, single) in requested.iter().zip(&singles) {
            let key = key.clone();
            let single = single.clone();
            pairs += 1;
            let id = id(&table, key.clone());
            let alone = outcome(
                builder
                    .build_many(std::slice::from_ref(&id))
                    .await
                    .map(|mut documents| documents.remove(0)),
                &id,
            );
            let mut batch = vec![id.clone()];
            batch.extend(others.iter().cloned());
            let mixed = outcome(
                builder
                    .build_many(&batch)
                    .await
                    .map(|mut documents| documents.remove(0)),
                &id,
            );
            let mut same_kind = vec![id.clone()];
            same_kind.extend(
                requested
                    .iter()
                    .zip(&singles)
                    .filter(|(other, built)| {
                        **other != key
                            && *built != "error"
                            && std::mem::discriminant(*other) == std::mem::discriminant(&key)
                    })
                    .map(|(other, _)| self::id(&table, other.clone())),
            );
            while same_kind.len() < PARAMETERS {
                same_kind.push(id.clone());
            }
            let wide = match builder.build_many(&same_kind).await {
                Ok(documents) => documents
                    .into_iter()
                    .zip(&same_kind)
                    .filter(|(_, requested)| **requested == id)
                    .map(|(document, _)| outcome(Ok(document), &id))
                    .find(|got| *got != single)
                    .unwrap_or_else(|| single.clone()),
                Err(error) => outcome(Err(error), &id),
            };
            if single != alone || single != mixed || single != wide {
                disagreements.push(format!(
                    "{key:?} ({}) against a {key_type} key in {table}: build {single}, \
                     alone {alone}, beside every stored row {mixed}, among {} keys of \
                     its kind {wide}",
                    bound_type(&key),
                    same_kind.len()
                ));
            }
            let (as_read, once_sized) = if table.starts_with('p') {
                ("joined", "per key from eight")
            } else {
                ("with no pages on record", "semi-joined from sixteen")
            };
            let beside = outcome(
                sized
                    .build_many(&batch)
                    .await
                    .map(|mut documents| documents.remove(0)),
                &id,
            );
            if single != beside {
                disagreements.push(format!(
                    "{key:?} ({}) against a {key_type} key in {table}: build {single}, \
                     beside every stored row ({once_sized}) {beside}",
                    bound_type(&key),
                ));
            }
            let sizes = [1]
                .iter()
                .chain(PER_KEY_SIZES)
                .chain(std::iter::once(&PARAMETERS));
            for (size, (form, builder)) in
                sizes.flat_map(|size| [(size, (as_read, &builder)), (size, (once_sized, &sized))])
            {
                let batch = same_kind.get(..*size).unwrap();
                let among = match builder.build_many(batch).await {
                    Ok(documents) => documents
                        .into_iter()
                        .zip(batch)
                        .filter(|(_, requested)| **requested == id)
                        .map(|(document, _)| outcome(Ok(document), &id))
                        .find(|got| *got != single)
                        .unwrap_or_else(|| single.clone()),
                    Err(error) => outcome(Err(error), &id),
                };
                if single != among {
                    disagreements.push(format!(
                        "{key:?} ({}) against a {key_type} key in {table}: build {single}, \
                         among {size} keys of its kind ({form}) {among}",
                        bound_type(&key),
                    ));
                }
            }
        }
    }
    assert!(pairs >= 4000, "{pairs} pairs");
    let server_version: i32 =
        sql::query_scalar("SELECT current_setting('server_version_num')::int4")
            .fetch_one(&pool)
            .await
            .unwrap();
    let scans_small_roots = server_version < 170_000;
    for (table, _) in tables().filter(|(table, _)| !table.starts_with('p')) {
        let (semi_joined, joined): (i64, i64) = sql::query_as(format!(
            "SELECT coalesce(sum(calls) FILTER (WHERE query LIKE '%flusso_member%'), 0)::int8, \
             coalesce(sum(calls) FILTER (WHERE query LIKE '%= ANY(%'), 0)::int8 \
             FROM pg_stat_statements WHERE query LIKE '%\"{table}\"%'"
        ))
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(
            (semi_joined > 0) == scans_small_roots && joined > 0,
            "{table}: {semi_joined} batches semi-joined, {joined} joined"
        );
    }
    assert!(
        disagreements.is_empty(),
        "{} of {pairs} pairs disagree:\n{}",
        disagreements.len(),
        disagreements.join("\n")
    );
}

/// Every key type's table, `k<n>`, and its hash-partitioned twin, `p<n>`.
fn tables() -> impl Iterator<Item = (String, &'static str)> {
    KEY_TYPES
        .iter()
        .enumerate()
        .flat_map(|(n, key_type)| [(format!("k{n}"), *key_type), (format!("p{n}"), *key_type)])
}

/// What a build gives one id: the upsert's body, a tombstone, a failure or
/// an error. An upsert or tombstone must be under the requested id.
fn outcome(document: source::Result<Document>, id: &DocumentId) -> String {
    match document {
        Ok(Document::Upsert { id: built, body }) => {
            assert_eq!(&built, id);
            format!("upsert {}", sink::to_json(&body))
        }
        Ok(Document::Delete { id: built }) => {
            assert_eq!(&built, id);
            "delete".to_owned()
        }
        Ok(Document::Failed { .. }) => "failed".to_owned(),
        Err(_) => "error".to_owned(),
    }
}

fn id(table: &str, key: GenericValue) -> DocumentId {
    DocumentId {
        index: index_name(table),
        key: RowKey(vec![(column("id"), key)]),
    }
}

async fn execute(pool: &Pool, sql: &str) -> Result<(), sql::Error> {
    sql::raw_sql(sql.to_owned()).execute(pool).await
}

fn schema(table: &str) -> IndexSchema {
    IndexSchema {
        version: 1,
        table: TableName::try_new(table).unwrap(),
        db_schema: DatabaseSchema::try_new("public").unwrap(),
        primary_key: Some(column("id")),
        doc_id: None,
        soft_delete: None,
        filters: None,
        fields: vec![Field {
            field: FieldName::try_new("name").unwrap(),
            options: Default::default(),
            emit: true,
            source: FieldSource::Column(Column {
                column: column("name"),
                ty: FlussoType::Keyword,
                nullable: true,
                transforms: Vec::new(),
                default: None,
                enum_order: Vec::new(),
                subfields: true,
                indexed: true,
                array: false,
            }),
        }],
    }
}

fn column(name: &str) -> ColumnName {
    ColumnName::try_new(name).unwrap()
}

fn index_name(name: &str) -> IndexName {
    IndexName::try_new(name).unwrap()
}

/// The key types of the tables keyed by several columns: every one of
/// [`KEY_TYPES`], and a text under a nondeterministic collation.
const SEVERAL_KEY_TYPES: &[&str] = &[
    "int2",
    "int4",
    "int8",
    "numeric",
    "numeric(10,2)",
    "real",
    "float8",
    "bool",
    "text",
    "varchar(20)",
    "char(5)",
    "citext",
    "date",
    "time",
    "timestamp",
    "timestamptz",
    "uuid",
    "bytea",
    "name",
    "text COLLATE flusso_ci",
];

/// The key types whose twins are also hash-partitioned on `b`, the second
/// key column.
const PARTITIONED_ON_B: &[&str] = &["int4", "text", "uuid"];

/// A batch this small writes its keys as an array constructor.
const CONSTRUCTOR: usize = 8;

/// A table keyed by several columns: `a` of `key_type`, `b int4`, `name
/// text`, keyed by `(a, b)` or by no primary key at all.
#[derive(Debug, Clone)]
struct SeveralTable {
    name: String,
    key_type: &'static str,
    keyless: bool,
    partition_on: Option<&'static str>,
}

/// Every table of the several-column differential: per key type, one keyed
/// by `(a, b)` (`c<n>`), one with no primary key (`l<n>`), their twins
/// hash-partitioned on `a` (`pc<n>`, `pl<n>`; none for the nondeterministic
/// collation), and for [`PARTITIONED_ON_B`] twins partitioned on `b`
/// (`qc<n>`, `ql<n>`).
fn several_tables() -> Vec<SeveralTable> {
    let mut tables = Vec::new();
    for (n, key_type) in SEVERAL_KEY_TYPES.iter().copied().enumerate() {
        for keyless in [false, true] {
            let kind = if keyless { 'l' } else { 'c' };
            let table = |prefix: &str, partition_on| SeveralTable {
                name: format!("{prefix}{kind}{n}"),
                key_type,
                keyless,
                partition_on,
            };
            tables.push(table("", None));
            if !key_type.contains("COLLATE") {
                tables.push(table("p", Some("a")));
            }
            if PARTITIONED_ON_B.contains(&key_type) {
                tables.push(table("q", Some("b")));
            }
        }
    }
    tables
}

/// The type a document reads `a` as, so rows whose keys are equal but
/// spelled differently build different documents.
fn read_as(key_type: &str) -> FlussoType {
    match key_type {
        "int2" => FlussoType::Short,
        "int4" => FlussoType::Integer,
        "int8" => FlussoType::Long,
        "numeric" | "numeric(10,2)" => FlussoType::Decimal,
        "real" => FlussoType::Float,
        "float8" => FlussoType::Double,
        "bool" => FlussoType::Boolean,
        "date" => FlussoType::Date,
        "time" | "timestamp" | "timestamptz" => FlussoType::Timestamp,
        "uuid" => FlussoType::Uuid,
        "bytea" => FlussoType::Binary,
        _ => FlussoType::Keyword,
    }
}

/// An index over `table` reading `a` and `name`, declaring `a` as its key
/// (`<table>_k`) or no key at all (`<table>_n`).
fn several_schema(table: &SeveralTable, declares_a: bool) -> IndexSchema {
    let field = |name: &str, ty: FlussoType| Field {
        field: FieldName::try_new(name).unwrap(),
        options: Default::default(),
        emit: true,
        source: FieldSource::Column(Column {
            column: column(name),
            ty,
            nullable: true,
            transforms: Vec::new(),
            default: None,
            enum_order: Vec::new(),
            subfields: true,
            indexed: true,
            array: false,
        }),
    };
    IndexSchema {
        version: 1,
        table: TableName::try_new(&table.name).unwrap(),
        db_schema: DatabaseSchema::try_new("public").unwrap(),
        primary_key: declares_a.then(|| column("a")),
        doc_id: None,
        soft_delete: None,
        filters: None,
        fields: vec![
            field("a", read_as(table.key_type)),
            field("name", FlussoType::Keyword),
        ],
    }
}

fn several_index(table: &SeveralTable, declares_a: bool) -> IndexName {
    index_name(&format!(
        "{}_{}",
        table.name,
        if declares_a { 'k' } else { 'n' }
    ))
}

async fn create_several(pool: &Pool, table: &SeveralTable) {
    let SeveralTable {
        name,
        key_type,
        keyless,
        partition_on,
    } = table;
    let key = if *keyless { "" } else { ", PRIMARY KEY (a, b)" };
    let create = format!("CREATE TABLE {name} (a {key_type}, b int4, name text{key})");
    match partition_on {
        Some(column) => {
            execute(pool, &format!("{create} PARTITION BY HASH ({column})"))
                .await
                .unwrap();
            for remainder in 0..4 {
                execute(
                    pool,
                    &format!(
                        "CREATE TABLE {name}_{remainder} PARTITION OF {name} \
                         FOR VALUES WITH (MODULUS 4, REMAINDER {remainder})"
                    ),
                )
                .await
                .unwrap();
            }
        }
        None => {
            execute(pool, &create).await.unwrap();
            if *keyless {
                execute(pool, &format!("ALTER TABLE {name} REPLICA IDENTITY FULL"))
                    .await
                    .unwrap();
            }
        }
    }
    for text in STORED {
        let quoted = text.replace('\'', "''");
        let duplicate = if *keyless {
            format!(", ('{quoted}', 1, '{quoted}')")
        } else {
            String::new()
        };
        let _ = execute(
            pool,
            &format!(
                "INSERT INTO {name} VALUES ('{quoted}', 1, '{quoted}'), \
                 ('{quoted}', 2, 'dup'){duplicate} ON CONFLICT DO NOTHING"
            ),
        )
        .await;
    }
}

/// An id of `index` keyed by `parts`, in order.
fn keyed(index: &IndexName, parts: Vec<(&str, GenericValue)>) -> DocumentId {
    DocumentId {
        index: index.clone(),
        key: RowKey(
            parts
                .into_iter()
                .map(|(name, value)| (column(name), value))
                .collect(),
        ),
    }
}

/// What an id is keyed by: `(a, b)` on a table keyed so, `(a, b, name)` (the
/// whole row) on a keyless one, or `a` alone there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyedBy {
    Pair,
    WholeRow,
    A,
}

/// Every id the differential asks for of `index`: each requested key as `a`
/// (with `b` written as each kind in turn, and `name` `dup`, so keyless rows
/// equal under `=` but spelled differently compete), then every stored row
/// as Postgres writes it.
fn several_ids(
    index: &IndexName,
    keyed_by: KeyedBy,
    stored: &[(String, i32, String)],
) -> Vec<DocumentId> {
    let b_kinds = [
        GenericValue::Int(2),
        GenericValue::BigInt(2),
        GenericValue::String("2".into()),
    ];
    let mut ids = Vec::new();
    for (n, key) in requested().into_iter().enumerate() {
        let b = b_kinds[n % b_kinds.len()].clone();
        ids.push(match keyed_by {
            KeyedBy::Pair => keyed(index, vec![("a", key), ("b", b)]),
            KeyedBy::WholeRow => keyed(
                index,
                vec![
                    ("a", key),
                    ("b", b),
                    ("name", GenericValue::String("dup".into())),
                ],
            ),
            KeyedBy::A => keyed(index, vec![("a", key)]),
        });
    }
    ids.extend(stored_ids(index, keyed_by, stored));
    ids
}

/// The stored rows' ids, keyed as `keyed_by` says.
fn stored_ids(
    index: &IndexName,
    keyed_by: KeyedBy,
    stored: &[(String, i32, String)],
) -> Vec<DocumentId> {
    stored
        .iter()
        .map(|(a, b, name)| {
            let a = ("a", GenericValue::String(a.clone()));
            let b = ("b", GenericValue::Int(*b));
            match keyed_by {
                KeyedBy::Pair => keyed(index, vec![a, b]),
                KeyedBy::WholeRow => keyed(
                    index,
                    vec![a, b, ("name", GenericValue::String(name.clone()))],
                ),
                KeyedBy::A => keyed(index, vec![a]),
            }
        })
        .collect()
}

/// The kinds an id's key parts are bound as.
fn kinds(id: &DocumentId) -> Vec<std::mem::Discriminant<GenericValue>> {
    id.key
        .0
        .iter()
        .map(|(_, value)| std::mem::discriminant(value))
        .collect()
}

/// Compare what `build_many` gives each id of `batch` with what `build`
/// gave it. `build_many` may answer in any order.
async fn compare_batch(
    builder: &PgDocumentBuilder,
    batch: &[DocumentId],
    form: &str,
    singles: &BTreeMap<String, String>,
    disagreements: &mut Vec<String>,
) {
    let built = match builder.build_many(batch).await {
        Ok(documents) => documents,
        Err(error) => {
            for id in batch {
                let single = &singles[&format!("{id:?}")];
                if single != "error" {
                    disagreements.push(format!(
                        "{id:?} {form}: build {single}, batched error: {error}"
                    ));
                }
            }
            return;
        }
    };
    assert_eq!(built.len(), batch.len(), "{form}: one document per id");
    for document in built {
        let id = match &document {
            Document::Upsert { id, .. } | Document::Delete { id } | Document::Failed { id, .. } => {
                id.clone()
            }
        };
        assert!(batch.contains(&id), "{form}: {id:?} was not asked for");
        let got = outcome(Ok(document), &id);
        let single = &singles[&format!("{id:?}")];
        if got != *single {
            disagreements.push(format!("{id:?} {form}: build {single}, batched {got}"));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn the_batched_build_serves_composite_and_keyless_ids_a_single_build_serves() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "ALTER DATABASE postgres SET timezone = 'Asia/Tokyo'",
        "CREATE EXTENSION citext",
        "CREATE COLLATION flusso_ci (provider = icu, locale = 'und-u-ks-level2', \
         deterministic = false)",
    ] {
        execute(&pool, statement).await.unwrap();
    }

    let tables = several_tables();
    let mut schemas = BTreeMap::new();
    let mut stored = BTreeMap::new();
    for table in &tables {
        create_several(&pool, table).await;
        let rows: Vec<(String, i32, String)> = sql::query_as(format!(
            "SELECT format('%s', a), b, name FROM {}",
            table.name
        ))
        .fetch_all(&pool)
        .await
        .unwrap();
        assert!(!rows.is_empty(), "{} holds no row", table.name);
        stored.insert(table.name.clone(), rows);
        for declares_a in [true, false] {
            schemas.insert(
                several_index(table, declares_a),
                several_schema(table, declares_a),
            );
        }
    }
    let builder = PgDocumentBuilder::connect(&url, Arc::new(SourceSpec::new(schemas)))
        .await
        .unwrap();

    let mut disagreements = Vec::new();
    let mut pairs = 0;
    for table in &tables {
        let stored = &stored[&table.name];
        let shapes: &[KeyedBy] = if table.keyless {
            &[KeyedBy::WholeRow, KeyedBy::A]
        } else {
            &[KeyedBy::Pair]
        };
        for declares_a in [true, false] {
            let index = several_index(table, declares_a);
            for &keyed_by in shapes {
                let ids = several_ids(&index, keyed_by, stored);
                let others = stored_ids(&index, keyed_by, stored);
                let mut singles = BTreeMap::new();
                for id in &ids {
                    singles.insert(format!("{id:?}"), outcome(builder.build(id).await, id));
                }
                pairs += ids.len();
                let form = |name: &str| format!("{} by {keyed_by:?}, {name}", index);

                for id in &ids {
                    compare_batch(
                        &builder,
                        std::slice::from_ref(id),
                        &form("alone"),
                        &singles,
                        &mut disagreements,
                    )
                    .await;
                }
                // A batch fails as a whole on a key Postgres refuses to
                // cast, as a single build of it does: one refused key is
                // asked for beside a few stored rows, never beside the
                // other ids.
                let (built, refused): (Vec<&DocumentId>, Vec<&DocumentId>) = ids
                    .iter()
                    .partition(|id| singles[&format!("{id:?}")] != "error");
                for id in refused {
                    let mut batch = vec![id.clone()];
                    batch.extend(others.iter().take(CONSTRUCTOR - 1).cloned());
                    let got = match builder.build_many(&batch).await {
                        Ok(_) => "built".to_owned(),
                        Err(_) => "error".to_owned(),
                    };
                    if got != "error" {
                        disagreements.push(format!(
                            "{id:?} {}: build error, batched {got}",
                            form("refused beside stored rows")
                        ));
                    }
                }
                let built: Vec<DocumentId> = built.into_iter().cloned().collect();
                for batch in built.chunks(CONSTRUCTOR) {
                    compare_batch(
                        &builder,
                        batch,
                        &form("in a batch of 8"),
                        &singles,
                        &mut disagreements,
                    )
                    .await;
                }
                // A partitioned root looks each key of a batch up on its own:
                // at two ids, and on either side of the size its keys turn
                // from a constructor into array parameters at.
                let per_key_sizes: &[usize] = match table.partition_on {
                    Some(_) => &[2, 15, 16, 17],
                    None => &[],
                };
                for &size in per_key_sizes {
                    for batch in built.chunks(size) {
                        compare_batch(
                            &builder,
                            batch,
                            &form(&format!("in a batch of {size}")),
                            &singles,
                            &mut disagreements,
                        )
                        .await;
                    }
                }
                let mut by_kinds: Vec<(Vec<_>, Vec<DocumentId>)> = Vec::new();
                for id in &built {
                    let kinds = kinds(id);
                    match by_kinds.iter_mut().find(|(group, _)| *group == kinds) {
                        Some((_, group)) => group.push(id.clone()),
                        None => by_kinds.push((kinds, vec![id.clone()])),
                    }
                }
                for (_, group) in by_kinds {
                    for batch in group.chunks(PARAMETERS) {
                        let mut batch = batch.to_vec();
                        while batch.len() < PARAMETERS {
                            batch.push(batch[0].clone());
                        }
                        compare_batch(
                            &builder,
                            &batch,
                            &form("among 17 of one kind"),
                            &singles,
                            &mut disagreements,
                        )
                        .await;
                    }
                }
                compare_batch(
                    &builder,
                    &built,
                    &form("beside every other id"),
                    &singles,
                    &mut disagreements,
                )
                .await;
            }
        }
    }
    assert!(pairs >= 4000, "{pairs} pairs");
    assert!(
        disagreements.is_empty(),
        "{} disagreements over {pairs} pairs:\n{}",
        disagreements.len(),
        disagreements.join("\n")
    );
}

/// How many document statements `build_many` of `ids` runs on `table`, by
/// `pg_stat_statements`.
async fn document_statements(
    pool: &Pool,
    builder: &PgDocumentBuilder,
    table: &str,
    ids: &[DocumentId],
) -> i64 {
    execute(pool, "SELECT pg_stat_statements_reset()")
        .await
        .unwrap();
    let built = builder.build_many(ids).await.unwrap();
    assert_eq!(built.len(), ids.len());
    assert!(
        built
            .iter()
            .all(|document| matches!(document, Document::Upsert { .. })),
        "every id of {table} builds its row"
    );
    sql::query_scalar(format!(
        "SELECT coalesce(sum(calls), 0)::int8 FROM pg_stat_statements \
         WHERE query LIKE '%\"public\".\"{table}\"%' AND query LIKE '%json_build_object%'"
    ))
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Ids keyed by several columns are batched: a statement per chunk of 512 on
/// a table keyed by `(a, b)` and on ones with no primary key, keyed by their
/// whole row (of `int4` columns, and of `numeric`, `uuid` and `timestamptz`
/// ones), and on a partitioned root too, where each key of the statement is
/// looked up on its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_batch_of_ids_keyed_by_several_columns_takes_a_statement_per_chunk() {
    let container = test_postgres::image()
        .with_cmd([
            "postgres",
            "-c",
            "shared_preload_libraries=pg_stat_statements",
        ])
        .start()
        .await
        .unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE EXTENSION pg_stat_statements",
        "CREATE TABLE bulk_c (a int4, b int4, name text, PRIMARY KEY (a, b))",
        "CREATE TABLE bulk_l (a int4, b int4, name text)",
        "CREATE TABLE bulk_p (a int4, b int4, name text, PRIMARY KEY (a, b)) \
         PARTITION BY HASH (a)",
        "CREATE TABLE bulk_p_0 PARTITION OF bulk_p FOR VALUES WITH (MODULUS 2, REMAINDER 0)",
        "CREATE TABLE bulk_p_1 PARTITION OF bulk_p FOR VALUES WITH (MODULUS 2, REMAINDER 1)",
        "INSERT INTO bulk_c SELECT g, g % 7, 'n' || g FROM generate_series(1, 1000) g",
        "INSERT INTO bulk_l SELECT g, g % 7, 'n' || g FROM generate_series(1, 1000) g",
        "INSERT INTO bulk_p SELECT g, g % 7, 'n' || g FROM generate_series(1, 1000) g",
        "CREATE TABLE bulk_t (a numeric, b uuid, c timestamptz, name text)",
        "INSERT INTO bulk_t SELECT g, ('00000000-0000-0000-0000-' || lpad(to_hex(g), 12, '0'))::uuid, \
         to_timestamp(g), 'n' || g FROM generate_series(1, 1000) g",
    ] {
        execute(&pool, statement).await.unwrap();
    }
    let table = |name: &str, keyless| SeveralTable {
        name: name.to_owned(),
        key_type: "int4",
        keyless,
        partition_on: None,
    };
    let tables = [
        table("bulk_c", false),
        table("bulk_l", true),
        table("bulk_p", false),
        SeveralTable {
            key_type: "numeric",
            ..table("bulk_t", true)
        },
    ];
    let schemas = tables
        .iter()
        .map(|table| (several_index(table, true), several_schema(table, true)))
        .collect();
    let builder = PgDocumentBuilder::connect(&url, Arc::new(SourceSpec::new(schemas)))
        .await
        .unwrap();
    let ids = |table: &SeveralTable, rows: i32, whole_row: bool| -> Vec<DocumentId> {
        let index = several_index(table, true);
        (1..=rows)
            .map(|g| {
                let mut parts = vec![("a", GenericValue::Int(g)), ("b", GenericValue::Int(g % 7))];
                if whole_row {
                    parts.push(("name", GenericValue::String(format!("n{g}"))));
                }
                keyed(&index, parts)
            })
            .collect()
    };

    let cases = [
        (&tables[0], 1000, false, 2, "1,000 ids keyed by (a, b)"),
        (
            &tables[1],
            1000,
            true,
            2,
            "1,000 ids keyed by the whole row",
        ),
        (&tables[2], 10, false, 1, "10 ids on a partitioned root"),
        (&tables[2], 100, false, 1, "100 ids on a partitioned root"),
        (
            &tables[2],
            1000,
            false,
            2,
            "1,000 ids on a partitioned root",
        ),
    ];
    for (table, rows, whole_row, statements, case) in cases {
        let ids = ids(table, rows, whole_row);

        let ran = document_statements(&pool, &builder, &table.name, &ids).await;

        assert_eq!(ran, statements, "{case}");
    }

    let index = several_index(&tables[3], true);
    let ids: Vec<DocumentId> = (1..=1000_u32)
        .map(|g| {
            keyed(
                &index,
                vec![
                    ("a", GenericValue::Decimal(Decimal::from(g))),
                    (
                        "b",
                        GenericValue::Uuid(uuid::Uuid::from_u128(u128::from(g))),
                    ),
                    (
                        "c",
                        GenericValue::TimestampTz(
                            Utc.timestamp_opt(i64::from(g), 0).single().unwrap(),
                        ),
                    ),
                    ("name", GenericValue::String(format!("n{g}"))),
                ],
            )
        })
        .collect();

    let ran = document_statements(&pool, &builder, "bulk_t", &ids).await;

    assert_eq!(
        ran, 2,
        "1,000 ids keyed by numeric, uuid and timestamptz columns"
    );
}

/// A keyless root whose declared key names no column looks that column up
/// once: the next builds read no catalog for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_declared_key_naming_no_column_is_looked_up_once() {
    let container = test_postgres::image()
        .with_cmd([
            "postgres",
            "-c",
            "shared_preload_libraries=pg_stat_statements",
        ])
        .start()
        .await
        .unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE EXTENSION pg_stat_statements",
        "CREATE TABLE nokey (a int4, b int4, name text)",
        "INSERT INTO nokey SELECT g, g % 7, 'n' || g FROM generate_series(1, 10) g",
    ] {
        execute(&pool, statement).await.unwrap();
    }
    let table = SeveralTable {
        name: "nokey".to_owned(),
        key_type: "int4",
        keyless: true,
        partition_on: None,
    };
    let index = several_index(&table, true);
    let schema = IndexSchema {
        primary_key: Some(column("id")),
        ..several_schema(&table, true)
    };
    let builder = PgDocumentBuilder::connect(
        &url,
        Arc::new(SourceSpec::new(BTreeMap::from([(index.clone(), schema)]))),
    )
    .await
    .unwrap();
    let id = |g: i32| {
        keyed(
            &index,
            vec![
                ("a", GenericValue::Int(g)),
                ("b", GenericValue::Int(g % 7)),
                ("name", GenericValue::String(format!("n{g}"))),
            ],
        )
    };
    let first = builder.build(&id(1)).await.unwrap();
    assert!(matches!(first, Document::Upsert { .. }), "{first:?}");
    execute(&pool, "SELECT pg_stat_statements_reset()")
        .await
        .unwrap();

    for g in 2..=4 {
        let built = builder.build(&id(g)).await.unwrap();
        assert!(matches!(built, Document::Upsert { .. }), "{built:?}");
    }

    let catalog: i64 = sql::query_scalar(
        "SELECT coalesce(sum(calls), 0)::int8 FROM pg_stat_statements \
         WHERE query LIKE '%to_regclass%' OR query LIKE '%pg_attribute%'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(catalog, 0, "catalog statements after the first build");
}
