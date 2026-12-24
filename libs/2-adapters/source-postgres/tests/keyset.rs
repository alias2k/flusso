//! A backfill pages an index's root keys (`DocumentBuilder::keys`, issue
//! #386 stage 3): every row exactly once, in the order the primary key's
//! index sorts, for every key type a key may have, on every root shape the
//! review cases cover, at any page size, and with no lock held between pages.
//!
//! The order is checked through the built documents: each row's `name` is the
//! text its key was inserted as, so the names of the documents built from the
//! pages, in page order, must be `SELECT name … ORDER BY id`. That also proves
//! each key read back and bound again finds its own row.
//!
//! Requires Docker. Ignored by default; run with:
//!
//! ```text
//! cargo nextest run -p flusso-source-postgres --test keyset --run-ignored all
//! ```

#![allow(clippy::unwrap_used, clippy::print_stderr, unused_crate_dependencies)]

#[path = "../benches/cases.rs"]
#[allow(dead_code, unreachable_pub, unused_attributes, unused_imports)]
mod cases;

use std::sync::Arc;
use std::time::Duration;

use kernel::{
    Column, ColumnName, DatabaseSchema, Field, FieldName, FieldSource, Filter, FilterOp,
    FilterValue, FlussoType, GenericValue, IndexName, IndexSchema, NullCheckFilter, NullOp,
    RawFilter, RawFilterValue, SoftDelete, SoftDeleteColumn, TableName, ValueOpFilter,
};
use source::document::{Document, DocumentBuilder, DocumentId, KeyPage, KeyScope};
use source::{RowKey, SourceSpec};
use source_postgres::PgDocumentBuilder;
use test_postgres::sql::{self, Pool, PoolOptions};
use testcontainers_modules::testcontainers::ImageExt;
use testcontainers_modules::testcontainers::runners::AsyncRunner;

/// Page sizes every walk is taken at: one key, a few, and the engine's page.
const PAGES: &[usize] = &[1, 2, 7, 1024];

/// Every key type `KEY_TYPES` holds, spelled as a column, plus the shapes a
/// key takes beside its type: a collation, a domain.
const KEY_COLUMNS: &[(&str, &str)] = &[
    ("t_int2", "int2"),
    ("t_int4", "int4"),
    ("t_int8", "int8"),
    ("t_numeric", "numeric"),
    ("t_numeric_scaled", "numeric(10,2)"),
    ("t_real", "real"),
    ("t_float8", "float8"),
    ("t_bool", "bool"),
    ("t_text", "text"),
    ("t_text_c", "text COLLATE \"C\""),
    ("t_text_ci", "text COLLATE ci"),
    ("t_varchar", "varchar(20)"),
    ("t_char", "char(5)"),
    ("t_name", "name"),
    ("t_citext", "citext"),
    ("t_date", "date"),
    ("t_time", "time"),
    ("t_timestamp", "timestamp"),
    ("t_timestamptz", "timestamptz"),
    ("t_uuid", "uuid"),
    ("t_bytea", "bytea"),
    ("t_domain", "big_id"),
];

/// Texts inserted into every table; each keeps those its key type accepts.
const STORED: &[&str] = &[
    "0",
    "1",
    "-1",
    "2",
    "10",
    "1.5",
    "1.50",
    "2.5",
    "-0",
    "1e+20",
    "1e-05",
    "Infinity",
    "-Infinity",
    "NaN",
    "3000000000",
    "123456789012345678901234567890.5",
    "true",
    "false",
    "abc",
    "ABC",
    "aBd",
    "a",
    "B",
    "b ",
    "é",
    "e",
    "",
    "2020-01-02",
    "2020-01-03",
    "2020-01-02 10:00:00",
    "2020-01-02 10:00:00.5",
    "2020-01-02 10:00:00+05",
    "0044-03-15 BC",
    "0044-03-15 10:00:00 BC",
    "10000-01-01",
    "10000-01-01 00:00:00",
    "infinity",
    "-infinity",
    "10:00:00",
    "10:00:00.5",
    "24:00:00",
    "0b7f2d4e-1c2a-4d5e-8f90-1a2b3c4d5e6f",
    "1c8e3f5a-2d3b-4e6f-9a01-2b3c4d5e6f70",
    "\\x",
    "\\x00",
    "\\x0102",
    "\\xff",
];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn every_key_type_is_paged_once_in_key_order() {
    let container = test_postgres::image().start().await.unwrap();
    let url = url(&container).await;
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "ALTER DATABASE postgres SET timezone = 'Asia/Tokyo'",
        "CREATE EXTENSION citext",
        "CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)",
        "CREATE DOMAIN big_id AS int8",
    ] {
        execute(&pool, statement).await.unwrap();
    }

    let mut tables: Vec<(String, String)> = KEY_COLUMNS
        .iter()
        .map(|(table, ty)| ((*table).to_owned(), (*ty).to_owned()))
        .collect();
    for (table, ty) in KEY_COLUMNS {
        tables.push((format!("h{table}"), format!("{ty}|hash")));
    }
    tables.push(("r_int8".to_owned(), "int8|range".to_owned()));
    tables.push(("r_timestamptz".to_owned(), "timestamptz|range".to_owned()));

    for (table, spec) in &tables {
        let (ty, partition) = spec.split_once('|').unwrap_or((spec, ""));
        create_keyed_table(&pool, table, ty, partition).await;
        for text in STORED {
            let quoted = text.replace('\'', "''");
            let _ = execute(
                &pool,
                &format!("INSERT INTO {table} VALUES ('{quoted}', '{quoted}')"),
            )
            .await;
        }
        execute(&pool, &format!("ANALYZE {table}")).await.unwrap();
    }

    let names: Vec<&str> = tables.iter().map(|(table, _)| table.as_str()).collect();
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec(&names)))
        .await
        .unwrap();
    for table in &names {
        let expected: Vec<String> =
            sql::query_scalar(format!("SELECT name FROM {table} ORDER BY id"))
                .fetch_all(&pool)
                .await
                .unwrap();
        assert!(expected.len() > 1, "`{table}` kept {} rows", expected.len());
        for &limit in PAGES {
            let keys = walk(&builder, table, limit).await;
            let read = names_of(&builder, table, &keys).await;
            assert_eq!(
                read, expected,
                "`{table}` paged {limit} at a time read another set or order of rows"
            );
        }
    }
}

/// A `citext` installed in a schema off the search path: `>` between two of
/// its values then means `text`'s, not the index's, so the walk must compare
/// and order by one operator, or it skips rows the index order and the `text`
/// order disagree on. And a domain over it that the role may not resolve:
/// the key is cast to the domain, as the builder casts every key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_key_whose_operators_are_off_the_search_path_is_paged_once() {
    let container = test_postgres::image().start().await.unwrap();
    let url = url(&container).await;
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE SCHEMA ext",
        "CREATE EXTENSION citext SCHEMA ext",
        "CREATE SCHEMA app",
        "CREATE DOMAIN app.dcit AS ext.citext",
        "CREATE TABLE off_path (id ext.citext PRIMARY KEY, name text)",
        "CREATE TABLE off_path_domain (id app.dcit PRIMARY KEY, name text)",
        "CREATE ROLE limited LOGIN PASSWORD 'limited'",
        "GRANT USAGE ON SCHEMA app TO limited",
        "GRANT SELECT ON ALL TABLES IN SCHEMA public TO limited",
    ] {
        execute(&pool, statement).await.unwrap();
    }
    for table in ["off_path", "off_path_domain"] {
        execute(
            &pool,
            &format!(
                "INSERT INTO {table} SELECT k, k FROM unnest(ARRAY['a', 'B', 'c', 'D', 'e', \
                 'F', 'aa', 'AB', 'b1', 'Z', 'z1', '_', '0']) k"
            ),
        )
        .await
        .unwrap();
    }

    // A role may read a column of a type it can't name only through a
    // domain it can: the builder casts a key to the declared type then.
    let limited = url.replace("postgres:postgres@", "limited:limited@");
    let all: &[&str] = &["off_path", "off_path_domain"];
    for (connect, as_whom, tables) in [
        (&url, "the owner", all),
        (&limited, "a role without `ext`", &all[1..]),
    ] {
        let builder = PgDocumentBuilder::connect(connect, Arc::new(spec(tables)))
            .await
            .unwrap();
        for &table in tables {
            let mut expected: Vec<String> = sql::query_scalar(format!("SELECT name FROM {table}"))
                .fetch_all(&pool)
                .await
                .unwrap();
            expected.sort();
            for &limit in PAGES {
                let keys = walk(&builder, table, limit).await;
                let mut read = names_of(&builder, table, &keys).await;
                read.sort();
                assert_eq!(
                    read, expected,
                    "`{table}` paged {limit} at a time as {as_whom} read another set of rows"
                );
            }
        }
    }
}

/// The differential against the cursor the backfill read before: for every
/// root of the review cases, the pages read the keys a change carries (the
/// key's text typed by its column, as the WAL decoder reads it), each once,
/// and every one builds. A root whose declared key isn't its single
/// catalog primary key (composite, keyless) is walked as the cursor walked
/// it: not at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn every_review_root_is_paged_as_the_cursor_read_it() {
    let container = test_postgres::image().start().await.unwrap();
    let url = url(&container).await;
    let client = test_postgres::sql::connect(&url).await.unwrap();
    let roots = cases::roots();
    cases::seed(&client, &roots).await;
    let builder = PgDocumentBuilder::connect(&url, Arc::new(cases::spec(&roots)))
        .await
        .unwrap();
    for root in &roots {
        let expected = if root.wal_key() == ["id"] {
            cases::wal_keys(&client, root).await
        } else {
            Vec::new()
        };
        for &limit in &[7, 1024] {
            // `wal_keys` reads them in the order of their text; the order of
            // the pages is `every_key_type_is_paged_once_in_key_order`'s.
            let keys = sorted(walk(&builder, root.table, limit).await);
            assert_eq!(
                keys,
                sorted(expected.clone()),
                "`{}` paged {limit} at a time read other keys than the cursor did",
                root.table
            );
        }
        let documents = build(&builder, root.table, &expected).await;
        assert!(
            documents
                .iter()
                .all(|document| matches!(document, Document::Upsert { .. })),
            "a key `{}` paged builds no document",
            root.table
        );
    }
}

/// No lock outlives a page: a migration on the root between two pages runs at
/// once. The cursor's transaction held its `ACCESS SHARE` until the whole
/// snapshot ended, so the `ALTER` waited out the backfill.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_migration_between_two_pages_waits_for_nothing() {
    let container = test_postgres::image().start().await.unwrap();
    let url = url(&container).await;
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    execute(
        &pool,
        "CREATE TABLE migrated (id int8 PRIMARY KEY, name text)",
    )
    .await
    .unwrap();
    execute(
        &pool,
        "INSERT INTO migrated SELECT g, g::text FROM generate_series(1, 100) g",
    )
    .await
    .unwrap();
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec(&["migrated"])))
        .await
        .unwrap();
    let index = index_name("migrated");
    let through = builder.last_key(&index).await.unwrap().unwrap();
    let first = builder
        .keys(&index, None, &through, 10, KeyScope::Documents)
        .await
        .unwrap();
    assert_eq!(first.keys.len(), 10);

    let migrate = tokio::time::timeout(Duration::from_secs(5), async {
        execute(
            &pool,
            "SET lock_timeout = '1s'; ALTER TABLE migrated ADD COLUMN note text",
        )
        .await
    })
    .await;
    assert!(
        matches!(migrate, Ok(Ok(()))),
        "the migration waited on the backfill: {migrate:?}"
    );

    let rest = builder
        .keys(
            &index,
            first.read_through.as_ref(),
            &through,
            1024,
            KeyScope::Documents,
        )
        .await
        .unwrap();
    assert_eq!(first.keys.len() + rest.keys.len(), 100);
}

fn sorted(mut keys: Vec<RowKey>) -> Vec<RowKey> {
    keys.sort_by_key(|key| format!("{key:?}"));
    keys
}

/// Every key of `table`'s index, `limit` at a time, as the engine walks
/// them: up to the greatest key when the walk starts.
async fn walk(builder: &PgDocumentBuilder, table: &str, limit: usize) -> Vec<RowKey> {
    walk_while(builder, table, limit, async |_: &[RowKey]| {}).await
}

/// One walk's pages, as the engine reads them: each after where the one
/// before read to, until one says the walk ended.
async fn pages(
    builder: &PgDocumentBuilder,
    index: &IndexName,
    after: Option<RowKey>,
    limit: usize,
    scope: KeyScope,
    mut between: impl AsyncFnMut(&[RowKey]),
) -> (Vec<RowKey>, Vec<KeyPage>) {
    let mut keys: Vec<RowKey> = Vec::new();
    let mut read = Vec::new();
    let Some(through) = builder.last_key(index).await.unwrap() else {
        return (keys, read);
    };
    let mut after = after;
    loop {
        let page = builder
            .keys(index, after.as_ref(), &through, limit, scope)
            .await
            .unwrap();
        assert!(
            page.keys.len() <= limit,
            "a page of {limit} held {}",
            page.keys.len()
        );
        assert!(
            page.ended || page.read_through.is_some(),
            "a page that read nothing must end the walk"
        );
        keys.extend(page.keys.iter().cloned());
        after = page.read_through.clone().or(after);
        let ended = page.ended;
        read.push(page);
        if ended {
            return (keys, read);
        }
        between(&keys).await;
    }
}

/// [`walk`], running `between` after every page with the keys read so far.
async fn walk_while(
    builder: &PgDocumentBuilder,
    table: &str,
    limit: usize,
    mut between: impl AsyncFnMut(&[RowKey]),
) -> Vec<RowKey> {
    pages(
        builder,
        &index_name(table),
        None,
        limit,
        KeyScope::Documents,
        &mut between,
    )
    .await
    .0
}

async fn build(builder: &PgDocumentBuilder, table: &str, keys: &[RowKey]) -> Vec<Document> {
    let index = index_name(table);
    let ids: Vec<DocumentId> = keys
        .iter()
        .map(|key| DocumentId {
            index: index.clone(),
            key: key.clone(),
        })
        .collect();
    let mut documents = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(256) {
        let built = builder.build_many(chunk).await.unwrap();
        // `build_many` answers in any order: put it back in the page's.
        for id in chunk {
            let document = built
                .iter()
                .find(|document| document.id() == id)
                .unwrap_or_else(|| panic!("no document for {id:?}"));
            documents.push(document.clone());
        }
    }
    documents
}

/// The `name` of each key's document, in the keys' order.
async fn names_of(builder: &PgDocumentBuilder, table: &str, keys: &[RowKey]) -> Vec<String> {
    build(builder, table, keys)
        .await
        .into_iter()
        .map(|document| match document {
            Document::Upsert { body, id } => match body {
                GenericValue::Map(fields) => match fields.get("name") {
                    Some(GenericValue::String(name)) => name.clone(),
                    other => panic!("{id:?} has name {other:?}"),
                },
                other => panic!("{id:?} built {other:?}"),
            },
            other => panic!("a paged key built {other:?}"),
        })
        .collect()
}

async fn create_keyed_table(pool: &Pool, table: &str, ty: &str, partition: &str) {
    let create = format!("CREATE TABLE {table} (id {ty} PRIMARY KEY, name text)");
    match partition {
        "hash" => {
            execute(pool, &format!("{create} PARTITION BY HASH (id)"))
                .await
                .unwrap();
            for remainder in 0..4 {
                execute(
                    pool,
                    &format!(
                        "CREATE TABLE {table}_{remainder} PARTITION OF {table} \
                         FOR VALUES WITH (MODULUS 4, REMAINDER {remainder})"
                    ),
                )
                .await
                .unwrap();
            }
        }
        "range" => {
            execute(pool, &format!("{create} PARTITION BY RANGE (id)"))
                .await
                .unwrap();
            let bounds = if ty == "int8" {
                ["MINVALUE", "1", "100", "MAXVALUE"]
            } else {
                ["MINVALUE", "'2000-01-01'", "'2020-01-03'", "MAXVALUE"]
            };
            for (n, pair) in bounds.windows(2).enumerate() {
                execute(
                    pool,
                    &format!(
                        "CREATE TABLE {table}_{n} PARTITION OF {table} \
                         FOR VALUES FROM ({}) TO ({})",
                        pair[0], pair[1]
                    ),
                )
                .await
                .unwrap();
            }
        }
        _ => execute(pool, &create).await.unwrap(),
    }
}

async fn url(container: &test_postgres::Container) -> String {
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres")
}

async fn execute(pool: &Pool, sql: &str) -> Result<(), sql::Error> {
    sql::raw_sql(sql.to_owned()).execute(pool).await
}

/// One index per table, keyed by `id`, holding `name`.
fn spec(tables: &[&str]) -> SourceSpec {
    SourceSpec::new(
        tables
            .iter()
            .map(|table| (index_name(table), schema(table)))
            .collect(),
    )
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

/// A walk's size is estimated from the planner's statistics, with no scan:
/// the rows of an analysed table, summed over a partitioned table's leaves
/// at every level, and nothing for a table never analysed (a count below
/// zero), for a partitioned one with such a leaf or with no partition, and
/// for a root that isn't walked (no primary key: a keyless table, a view).
/// A root is read in its own schema.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_walks_size_is_estimated_from_the_statistics_or_not_at_all() {
    let container = test_postgres::image().start().await.unwrap();
    let url = url(&container).await;
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    execute(
        &pool,
        "CREATE TABLE analysed (id int8 PRIMARY KEY, name text) WITH (autovacuum_enabled = off); \
         INSERT INTO analysed SELECT g, g::text FROM generate_series(1, 3000) g; \
         ANALYZE analysed; \
         CREATE TABLE fresh (id int8 PRIMARY KEY, name text) WITH (autovacuum_enabled = off); \
         INSERT INTO fresh SELECT g, g::text FROM generate_series(1, 3000) g; \
         CREATE TABLE split (id int8 PRIMARY KEY, name text) PARTITION BY HASH (id); \
         CREATE TABLE split_0 PARTITION OF split FOR VALUES WITH (MODULUS 2, REMAINDER 0) \
             WITH (autovacuum_enabled = off); \
         CREATE TABLE split_1 PARTITION OF split FOR VALUES WITH (MODULUS 2, REMAINDER 1) \
             WITH (autovacuum_enabled = off); \
         INSERT INTO split SELECT g, g::text FROM generate_series(1, 2000) g; \
         ANALYZE split_0; \
         CREATE TABLE keyless (id int8, name text); \
         INSERT INTO keyless SELECT g, g::text FROM generate_series(1, 10) g; \
         ANALYZE keyless; \
         CREATE VIEW seen AS SELECT id, name FROM analysed; \
         CREATE TABLE whole (id int8 PRIMARY KEY, name text) PARTITION BY HASH (id); \
         CREATE TABLE whole_0 PARTITION OF whole FOR VALUES WITH (MODULUS 2, REMAINDER 0) \
             WITH (autovacuum_enabled = off); \
         CREATE TABLE whole_1 PARTITION OF whole FOR VALUES WITH (MODULUS 2, REMAINDER 1) \
             WITH (autovacuum_enabled = off); \
         INSERT INTO whole SELECT g, g::text FROM generate_series(1, 1000) g; \
         CREATE TABLE nested (id int8 PRIMARY KEY, name text) PARTITION BY RANGE (id); \
         CREATE TABLE nested_low PARTITION OF nested FOR VALUES FROM (1) TO (501) \
             PARTITION BY HASH (id); \
         CREATE TABLE nested_low_0 PARTITION OF nested_low \
             FOR VALUES WITH (MODULUS 2, REMAINDER 0) WITH (autovacuum_enabled = off); \
         CREATE TABLE nested_low_1 PARTITION OF nested_low \
             FOR VALUES WITH (MODULUS 2, REMAINDER 1) WITH (autovacuum_enabled = off); \
         CREATE TABLE nested_high PARTITION OF nested FOR VALUES FROM (501) TO (2001) \
             WITH (autovacuum_enabled = off); \
         INSERT INTO nested SELECT g, g::text FROM generate_series(1, 1500) g; \
         CREATE TABLE bare (id int8 PRIMARY KEY, name text) PARTITION BY HASH (id); \
         CREATE SCHEMA other; \
         CREATE TABLE other.apart (id int8 PRIMARY KEY, name text) \
             WITH (autovacuum_enabled = off); \
         INSERT INTO other.apart SELECT g, g::text FROM generate_series(1, 500) g; \
         CREATE TABLE public.apart (id int8 PRIMARY KEY, name text) \
             WITH (autovacuum_enabled = off); \
         INSERT INTO public.apart SELECT g, g::text FROM generate_series(1, 7) g; \
         ANALYZE other.apart; ANALYZE public.apart",
    )
    .await
    .unwrap();
    let tables = [
        "analysed", "fresh", "split", "keyless", "seen", "whole", "nested", "bare",
    ];
    let mut indexes: Vec<(IndexName, IndexSchema)> = tables
        .iter()
        .map(|table| (index_name(table), schema(table)))
        .collect();
    indexes.push((
        index_name("apart"),
        IndexSchema {
            db_schema: DatabaseSchema::try_new("other").unwrap(),
            ..schema("apart")
        },
    ));
    let builder = PgDocumentBuilder::connect(
        &url,
        Arc::new(SourceSpec::new(indexes.into_iter().collect())),
    )
    .await
    .unwrap();
    let estimated = async |table: &str| builder.estimated_keys(&index_name(table)).await.unwrap();

    assert_eq!(
        estimated("apart").await,
        Some(500),
        "the root in its own schema, not its namesake on the search path"
    );

    assert_eq!(estimated("analysed").await, Some(3000));
    assert_eq!(estimated("fresh").await, None, "never analysed");
    assert_eq!(estimated("split").await, None, "one leaf never analysed");
    assert_eq!(estimated("keyless").await, None, "not walked");
    assert_eq!(
        estimated("seen").await,
        None,
        "a view has no primary key, so it isn't walked"
    );

    execute(&pool, "ANALYZE split_1").await.unwrap();
    assert_eq!(estimated("split").await, Some(2000));

    // A partitioned root holds no rows itself: its own count is never the
    // estimate, the sum over its leaves is, through every level.
    assert_eq!(estimated("whole").await, None, "no leaf analysed");
    assert_eq!(estimated("nested").await, None, "no leaf analysed");
    assert_eq!(estimated("bare").await, None, "no partition at all");
    execute(&pool, "ANALYZE whole; ANALYZE nested")
        .await
        .unwrap();
    assert_eq!(estimated("whole").await, Some(1000));
    assert_eq!(estimated("nested").await, Some(1500));

    // A count below zero is "never analysed", wherever it stands.
    execute(
        &pool,
        "UPDATE pg_class SET reltuples = -1 WHERE relname IN ('analysed', 'nested_low_1')",
    )
    .await
    .unwrap();
    assert_eq!(estimated("analysed").await, None);
    assert_eq!(estimated("nested").await, None);
    assert_eq!(estimated("whole").await, Some(1000));
}

/// The walk ends at the greatest key it found when it started: a writer
/// adding a page of greater keys after every page read, and the bound's own row deleted mid-walk, both end it where it
/// began, with every row that was there and is still there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_walk_ends_at_the_greatest_key_it_found_when_it_started() {
    let container = test_postgres::image().start().await.unwrap();
    let url = url(&container).await;
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for table in ["grows", "shrinks"] {
        execute(
            &pool,
            &format!(
                "CREATE TABLE {table} (id int8 PRIMARY KEY, name text); \
                 INSERT INTO {table} SELECT g, g::text FROM generate_series(1, 10) g"
            ),
        )
        .await
        .unwrap();
    }
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec(&["grows", "shrinks"])))
        .await
        .unwrap();

    let mut added = 0;
    let keys = walk_while(&builder, "grows", 2, async |_: &[RowKey]| {
        for _ in 0..2 {
            added += 1;
            execute(
                &pool,
                &format!("INSERT INTO grows VALUES ({}, 'new')", 100 + added),
            )
            .await
            .unwrap();
        }
    })
    .await;
    assert_eq!(names_of(&builder, "grows", &keys).await, names(1..=10));
    assert_eq!(
        added, 10,
        "a page of greater keys after each of the five full pages"
    );

    let mut deleted = false;
    let keys = walk_while(&builder, "shrinks", 3, async |_: &[RowKey]| {
        if !deleted {
            deleted = true;
            execute(&pool, "DELETE FROM shrinks WHERE id = 10")
                .await
                .unwrap();
        }
    })
    .await;
    assert_eq!(names_of(&builder, "shrinks", &keys).await, names(1..=9));
}

/// A walk reads the keys of the rows that are documents and no other: for
/// every way an index leaves rows out (a value filter, a null check, a raw
/// filter naming the root with and without its alias, soft delete with and
/// without `when`, all of them, a filter no row passes), on a plain and a
/// hash-partitioned root, at every page size, the keys paged are exactly the
/// keys whose single build is a document, in key order. So a backfill builds
/// no row its index leaves out, and still ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_walk_reads_only_the_keys_whose_rows_are_documents() {
    const ROWS: i64 = 3000;
    let container = test_postgres::image().start().await.unwrap();
    let url = url(&container).await;
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for (table, partition) in [("stock", ""), ("stock_parted", " PARTITION BY HASH (id)")] {
        execute(
            &pool,
            &format!(
                "CREATE TABLE {table} (id int8 PRIMARY KEY, name text, kind text, owner text, \
                 held int, reserved int, deleted_at timestamptz, purged bool){partition}"
            ),
        )
        .await
        .unwrap();
        if !partition.is_empty() {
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
        }
        // Long stretches of one kind, so whole pages hold no document; the
        // greatest keys are left out too, so a walk ends past its last one.
        execute(
            &pool,
            &format!(
                "INSERT INTO {table} SELECT g, g::text, \
                 CASE WHEN g BETWEEN 1200 AND 1260 OR g % 97 = 0 THEN 'tool' \
                      WHEN g % 5 = 0 THEN NULL ELSE 'part' END, \
                 CASE WHEN g % 7 = 0 THEN NULL ELSE 'ada' END, \
                 g % 11, 5, \
                 CASE WHEN g % 13 = 0 THEN now() END, \
                 g % 26 = 0 \
                 FROM generate_series(1, {ROWS}) g; \
                 UPDATE {table} SET kind = 'part' WHERE id > {ROWS} - 40"
            ),
        )
        .await
        .unwrap();
    }

    let value = |column: &str, op: FilterOp, value: &str| {
        Filter::ValueOp(ValueOpFilter {
            column: self::column(column),
            op,
            value: FilterValue::Single(value.into()),
        })
    };
    let raw = |text: &str| {
        Filter::Raw(RawFilter {
            raw: RawFilterValue::try_new(text).unwrap(),
        })
    };
    let soft = |when: Option<Vec<Filter>>| {
        Some(SoftDelete::Column(SoftDeleteColumn {
            column: column("deleted_at"),
            when,
        }))
    };
    let tools = || value("kind", FilterOp::Eq, "tool");
    let owned = || {
        Filter::NullCheck(NullCheckFilter {
            column: column("owner"),
            op: NullOp::IsNotNull,
        })
    };
    type Shape = (&'static str, Option<Vec<Filter>>, Option<SoftDelete>);
    let shapes: Vec<Shape> = vec![
        ("value", Some(vec![tools()]), None),
        (
            "other_value",
            Some(vec![value("kind", FilterOp::Neq, "part")]),
            None,
        ),
        ("null_check", Some(vec![owned()]), None),
        (
            "raw_aliased",
            Some(vec![raw("root.held > root.reserved")]),
            None,
        ),
        (
            "raw_bare",
            Some(vec![raw("held > reserved AND id % 2 = 0")]),
            None,
        ),
        ("soft", None, soft(None)),
        (
            "soft_when",
            None,
            soft(Some(vec![value("purged", FilterOp::Eq, "true")])),
        ),
        ("combined", Some(vec![tools(), owned()]), soft(None)),
        (
            "every",
            Some(vec![tools(), owned(), raw("root.held > reserved")]),
            soft(None),
        ),
        (
            "none",
            Some(vec![value("kind", FilterOp::Eq, "nothing")]),
            None,
        ),
    ];
    let mut indexes = Vec::new();
    for table in ["stock", "stock_parted"] {
        for (shape, filters, soft_delete) in &shapes {
            let mut schema = schema(table);
            schema.filters = filters.clone();
            schema.soft_delete = soft_delete.clone();
            indexes.push((format!("{table}_{shape}"), schema));
        }
    }
    let spec = SourceSpec::new(
        indexes
            .iter()
            .map(|(name, schema)| (index_name(name), schema.clone()))
            .collect(),
    );
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();

    for (index, _) in &indexes {
        let every: Vec<RowKey> = (1..=ROWS)
            .map(|id| RowKey(vec![(column("id"), GenericValue::BigInt(id))]))
            .collect();
        let documents: Vec<RowKey> = build(&builder, index, &every)
            .await
            .into_iter()
            .filter_map(|document| match document {
                Document::Upsert { id, .. } => Some(id.key),
                Document::Delete { .. } => None,
                failed => panic!("{index}: {failed:?}"),
            })
            .collect();
        if index.ends_with("_none") {
            assert!(documents.is_empty(), "{index}");
        } else {
            assert!(
                !documents.is_empty() && documents.len() < every.len(),
                "{index} keeps some rows and leaves some out: {}",
                documents.len()
            );
        }
        // Raw SQL can change its answer with no change the index resolves,
        // so an index filtered by it reads every key.
        let raw = index.contains("_raw_") || index.ends_with("_every");
        let walked = if raw { &every } else { &documents };
        for limit in [1, 7, 64, 1024] {
            assert_eq!(
                &walk(&builder, index, limit).await,
                walked,
                "{index}, pages of {limit}"
            );
        }
        // A walk into a target that may hold documents reads every key,
        // whatever its index leaves out: each row left out builds a delete.
        for limit in [64, 1024] {
            let (all, read) = pages(
                &builder,
                &index_name(index),
                None,
                limit,
                KeyScope::Every,
                async |_: &[RowKey]| {},
            )
            .await;
            assert_eq!(all, every, "{index}, every key, pages of {limit}");
            assert!(
                read.iter()
                    .all(|page| page.ended || page.keys.len() == limit),
                "{index}: a page of every key is full until the walk ends"
            );
        }
    }
}

fn id_of(key: &RowKey) -> i64 {
    match key.0.first() {
        Some((_, GenericValue::BigInt(id))) => *id,
        _ => panic!("not an int8 key: {key:?}"),
    }
}

/// One page of a walk does a bounded read however few rows are documents
/// (the review of #675): past 64 pages' worth of rows it answers with the
/// keys it has and where it read to, so the engine gives the key-read permit
/// back, records the walk's progress, and asks again. And the windows follow
/// the rows: wide through a stretch that keeps one row in five hundred or
/// none, one statement a page; narrow again where every row is a document,
/// reading no more than the page.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_page_of_a_sparse_walk_answers_after_a_bounded_read() {
    const ROWS: i64 = 100_000;
    const LIMIT: usize = 64;
    const MOST: i64 = 64 * 64;
    let container = test_postgres::image()
        .with_cmd([
            "postgres",
            "-c",
            "shared_preload_libraries=pg_stat_statements",
        ])
        .start()
        .await
        .unwrap();
    let url = url(&container).await;
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    // One row in 500 kept, none from 20,000 to 60,000, all of the last
    // 10,000.
    for statement in [
        "CREATE EXTENSION pg_stat_statements".to_owned(),
        "CREATE TABLE sparse (id int8 PRIMARY KEY, name text, kind text)".to_owned(),
        format!(
            "INSERT INTO sparse SELECT g, g::text, \
             CASE WHEN g > {ROWS} - 10000 THEN 'tool' \
                  WHEN g BETWEEN 20000 AND 60000 THEN 'part' \
                  WHEN g % 500 = 0 THEN 'tool' ELSE 'part' END \
             FROM generate_series(1, {ROWS}) g"
        ),
        "ANALYZE sparse".to_owned(),
    ] {
        execute(&pool, &statement).await.unwrap();
    }
    let expected: Vec<i64> =
        sql::query_scalar("SELECT id FROM sparse WHERE kind = 'tool' ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    let mut schema = schema("sparse");
    schema.filters = Some(vec![Filter::ValueOp(ValueOpFilter {
        column: column("kind"),
        op: FilterOp::Eq,
        value: FilterValue::Single("tool".into()),
    })]);
    let builder = PgDocumentBuilder::connect(
        &url,
        Arc::new(SourceSpec::new(
            [(index_name("sparse"), schema)].into_iter().collect(),
        )),
    )
    .await
    .unwrap();
    execute(&pool, "SELECT pg_stat_statements_reset()")
        .await
        .unwrap();

    let (keys, read) = pages(
        &builder,
        &index_name("sparse"),
        None,
        LIMIT,
        KeyScope::Documents,
        async |_: &[RowKey]| {},
    )
    .await;
    assert_eq!(keys.iter().map(id_of).collect::<Vec<_>>(), expected);

    let mut after = 0;
    for page in &read {
        let through = page.read_through.as_ref().map_or(after, id_of);
        assert!(
            through - after <= MOST,
            "a page read {} rows, past the {MOST} one call may",
            through - after
        );
        after = through;
    }
    assert!(
        read.iter().any(|page| page.keys.is_empty() && !page.ended),
        "a page of the stretch that keeps no row answers with none and goes on"
    );

    let (statements, rows): (i64, i64) = sql::query_as(
        "SELECT coalesce(sum(calls), 0)::int8, coalesce(sum(rows), 0)::int8 \
         FROM pg_stat_statements WHERE query LIKE '%AS \"kept\"%' \
         AND query NOT LIKE '%pg_stat_statements%'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let calls = i64::try_from(read.len()).unwrap();
    assert!(
        statements <= calls + 8,
        "{statements} statements for {calls} pages: a page past the first is one window"
    );
    assert!(
        rows <= ROWS + 3 * MOST,
        "{rows} rows read of a table of {ROWS}: the windows narrow where rows are kept"
    );
}

/// `ORDER BY` takes a bare name for an output column before a table's, and
/// a page selects `key`, `within` and `kept`. A root keyed by a column of
/// one of those names is walked in its key's order all the same (the review
/// of #675): ordered by the output, the walk skipped rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_key_column_named_as_a_page_names_its_output_is_walked_whole() {
    const ROWS: i64 = 50;
    let container = test_postgres::image().start().await.unwrap();
    let url = url(&container).await;
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    let mut indexes = Vec::new();
    for key in ["kept", "key", "within"] {
        let table = format!("by_{key}");
        execute(
            &pool,
            &format!(
                "CREATE TABLE {table} (\"{key}\" int8 PRIMARY KEY, name text, kind text); \
                 INSERT INTO {table} SELECT g, g::text, \
                 CASE WHEN g % 2 = 0 THEN 'part' ELSE 'tool' END \
                 FROM generate_series(1, {ROWS}) g"
            ),
        )
        .await
        .unwrap();
        let mut plain = schema(&table);
        plain.primary_key = Some(column(key));
        let mut filtered = plain.clone();
        filtered.filters = Some(vec![Filter::ValueOp(ValueOpFilter {
            column: column("kind"),
            op: FilterOp::Eq,
            value: FilterValue::Single("tool".into()),
        })]);
        indexes.push((
            format!("{table}_all"),
            plain,
            (1..=ROWS).collect::<Vec<_>>(),
        ));
        indexes.push((
            format!("{table}_tools"),
            filtered,
            (1..=ROWS).filter(|id| id % 2 == 1).collect(),
        ));
    }
    let builder = PgDocumentBuilder::connect(
        &url,
        Arc::new(SourceSpec::new(
            indexes
                .iter()
                .map(|(name, schema, _)| (index_name(name), schema.clone()))
                .collect(),
        )),
    )
    .await
    .unwrap();
    for (index, _, expected) in &indexes {
        for limit in [1, 7, 1024] {
            let walked: Vec<i64> = walk(&builder, index, limit)
                .await
                .iter()
                .map(id_of)
                .collect();
            assert_eq!(&walked, expected, "{index}, pages of {limit}");
        }
        let through = builder.last_key(&index_name(index)).await.unwrap().unwrap();
        assert_eq!(id_of(&through), ROWS, "{index}: the walk's bound");
    }
}

fn names(range: std::ops::RangeInclusive<i64>) -> Vec<String> {
    let mut names: Vec<String> = range.map(|n| n.to_string()).collect();
    names.sort_by_key(|name| name.parse::<i64>().unwrap());
    names
}

/// Longer than the 500 ms a backend before Postgres 15 leaves between two
/// reports of its table counters.
const REPORT_INTERVAL: Duration = Duration::from_millis(750);

/// The walk reads a key whose operators sit off the search path through its
/// primary key index, page after page: no page scans the table.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_key_whose_operators_are_off_the_search_path_is_walked_through_its_index() {
    let container = test_postgres::image().start().await.unwrap();
    let url = url(&container).await;
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE SCHEMA ext",
        "CREATE EXTENSION citext SCHEMA ext",
        "CREATE TABLE scanned (id ext.citext PRIMARY KEY, name text)",
        "INSERT INTO scanned SELECT 'k' || g, g::text FROM generate_series(1, 5000) g",
        "ANALYZE scanned",
    ] {
        execute(&pool, statement).await.unwrap();
    }
    // One session, so one more read on it reports every page's counters.
    let builder =
        PgDocumentBuilder::connect_with_max_connections(&url, Arc::new(spec(&["scanned"])), 1)
            .await
            .unwrap();
    let scans = async || -> (i64, i64) {
        sql::query_as(
            "SELECT coalesce(seq_scan, 0), coalesce(idx_scan, 0) FROM pg_stat_user_tables \
             WHERE relname = 'scanned'",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    // The setup's own counters (the primary key's build scans the table
    // once) arrive when its session reports them: wait for its inserts.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let inserted: i64 = sql::query_scalar(
            "SELECT coalesce(n_tup_ins, 0) FROM pg_stat_user_tables WHERE relname = 'scanned'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        if inserted == 5000 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the setup's statistics never arrived"
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let (seq_before, idx_before) = scans().await;
    let keys = walk(&builder, "scanned", 100).await;
    assert_eq!(keys.len(), 5000);
    // Before Postgres 15 a backend reports its table counters only as a
    // transaction ends, at most every 500 ms, and never while idle: a walk
    // shorter than that leaves them unsent. One more read on the walk's
    // session, past that interval, sends them all, seq scans included; its
    // own may wait for the report after, so it isn't counted.
    tokio::time::sleep(REPORT_INTERVAL).await;
    builder
        .last_key(&index_name("scanned"))
        .await
        .unwrap()
        .unwrap();
    let index_reads = 1 + 51;
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let (seq_after, idx_after) = loop {
        let (seq, idx) = scans().await;
        if idx >= idx_before + index_reads || std::time::Instant::now() > deadline {
            break (seq, idx);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    assert!(
        idx_after >= idx_before + index_reads,
        "the bound and every page read the index: {idx_before} → {idx_after}"
    );
    assert_eq!(
        seq_after, seq_before,
        "no page scanned the table (index scans {idx_before} → {idx_after})"
    );
}

/// A walk resumed after its mark (ADR 0012 stage 8b) reads every row past the
/// mark exactly once, in the key index's order: for every key type, a
/// `citext` and a nondeterministic collation among them, so the order a
/// resumed walk follows is Postgres's, not Rust's. And two keys compare as
/// the walk reads them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_walk_resumed_after_its_mark_misses_no_row_and_repeats_none() {
    let container = test_postgres::image().start().await.unwrap();
    let url = url(&container).await;
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE EXTENSION citext",
        "CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false)",
        "CREATE DOMAIN big_id AS int8",
    ] {
        execute(&pool, statement).await.unwrap();
    }
    for (table, ty) in KEY_COLUMNS {
        create_keyed_table(&pool, table, ty, "").await;
        for text in STORED {
            let quoted = text.replace('\'', "''");
            let _ = execute(
                &pool,
                &format!("INSERT INTO {table} VALUES ('{quoted}', '{quoted}')"),
            )
            .await;
        }
    }
    let names: Vec<&str> = KEY_COLUMNS.iter().map(|(table, _)| *table).collect();
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec(&names)))
        .await
        .unwrap();
    for table in &names {
        let index = index_name(table);
        let whole = walk(&builder, table, 1024).await;
        assert!(whole.len() > 1, "`{table}` kept {} rows", whole.len());
        for at in [0, whole.len() / 2, whole.len() - 1] {
            let mark = builder
                .walk_mark(&index, &whole[at])
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("`{table}` wrote no mark"));
            let restarted = PgDocumentBuilder::connect(&url, Arc::new(spec(&names)))
                .await
                .unwrap();
            let after = restarted
                .resume_after(&index, &mark)
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("`{table}` refused its own mark {mark}"));
            let (resumed, _) = pages(
                &restarted,
                &index,
                Some(after),
                7,
                KeyScope::Documents,
                async |_: &[RowKey]| {},
            )
            .await;
            let mut joined = whole[..=at].to_vec();
            joined.extend(resumed);
            assert_eq!(
                names_of(&builder, table, &joined).await,
                names_of(&builder, table, &whole).await,
                "`{table}` resumed after its key #{at} missed or repeated rows"
            );
        }
        for pair in whole.windows(2) {
            assert_eq!(
                builder
                    .compare_keys(&index, &pair[0], &pair[1])
                    .await
                    .unwrap(),
                Some(std::cmp::Ordering::Less),
                "`{table}`: {pair:?}"
            );
            assert_eq!(
                builder
                    .compare_keys(&index, &pair[1], &pair[0])
                    .await
                    .unwrap(),
                Some(std::cmp::Ordering::Greater),
                "`{table}`: {pair:?}"
            );
        }
        assert_eq!(
            builder
                .compare_keys(&index, &whole[0], &whole[0])
                .await
                .unwrap(),
            Some(std::cmp::Ordering::Equal)
        );
    }
}

/// A mark is resumed only while the key index orders as it did when the mark
/// was written: a changed key type or collation, another index's key, and
/// text that is not a mark all start the walk from the first key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_mark_from_another_order_is_never_resumed() {
    let container = test_postgres::image().start().await.unwrap();
    let url = url(&container).await;
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    execute(&pool, "CREATE EXTENSION citext").await.unwrap();
    for (table, ty) in [
        ("m_int", "int8"),
        ("m_citext", "citext"),
        ("m_collate", "text COLLATE \"C\""),
        ("m_other", "int8"),
    ] {
        create_keyed_table(&pool, table, ty, "").await;
        execute(
            &pool,
            &format!(
                "INSERT INTO {table} SELECT g::text::{}, g::text FROM generate_series(1, 20) g",
                ty.split(' ').next().unwrap()
            ),
        )
        .await
        .unwrap();
    }
    let tables = ["m_int", "m_citext", "m_collate", "m_other"];
    let fresh = || async {
        PgDocumentBuilder::connect(&url, Arc::new(spec(&tables)))
            .await
            .unwrap()
    };
    let builder = fresh().await;
    let mut marks = Vec::new();
    for table in tables {
        let index = index_name(table);
        let keys = walk(&builder, table, 1024).await;
        let mark = builder.walk_mark(&index, &keys[5]).await.unwrap().unwrap();
        assert!(
            fresh()
                .await
                .resume_after(&index, &mark)
                .await
                .unwrap()
                .is_some(),
            "`{table}` resumes its own mark"
        );
        marks.push((index, mark));
    }

    let other = index_name("m_int");
    assert_eq!(
        fresh()
            .await
            .resume_after(&other, &marks[3].1)
            .await
            .unwrap(),
        Some(walk(&builder, "m_other", 1024).await[5].clone()),
        "two int8 keys named alike are one order: the mark is the value"
    );
    assert_eq!(
        fresh()
            .await
            .resume_after(&other, "not a mark")
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        fresh()
            .await
            .resume_after(&other, &marks[1].1)
            .await
            .unwrap(),
        None,
        "a citext mark on an int8 key"
    );

    for statement in [
        "ALTER TABLE m_int ALTER COLUMN id TYPE numeric",
        "ALTER TABLE m_citext ALTER COLUMN id TYPE text",
        "ALTER TABLE m_collate ALTER COLUMN id TYPE text COLLATE \"POSIX\"",
    ] {
        execute(&pool, statement).await.unwrap();
    }
    for (index, mark) in &marks[..3] {
        assert_eq!(
            fresh().await.resume_after(index, mark).await.unwrap(),
            None,
            "`{index}`'s key order changed: its mark is not resumed"
        );
    }
}

/// A mark records the `<` the pages compared with (review of #386 stage 8b):
/// a key that is a domain over `ext.citext`, walked by a role without USAGE
/// on `ext`, compares with the bare `<` the search path finds (`text`'s);
/// once the role is granted USAGE the walk compares with `citext`'s own, an
/// order in which rows the first walk passed come after its mark, so the
/// mark is refused and the walk starts from the first key. Without the
/// grant, the same role resumes its mark.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_mark_taken_under_other_comparison_operators_is_never_resumed() {
    let container = test_postgres::image().start().await.unwrap();
    let url = url(&container).await;
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE SCHEMA ext",
        "CREATE EXTENSION citext SCHEMA ext",
        "CREATE SCHEMA app",
        "CREATE DOMAIN app.dcit AS ext.citext",
        "CREATE TABLE off_path_domain (id app.dcit PRIMARY KEY, name text)",
        "INSERT INTO off_path_domain SELECT k, k FROM unnest(ARRAY['a', 'B', 'c', 'D', 'Z', '_', '0']) k",
        "CREATE ROLE limited LOGIN PASSWORD 'limited'",
        "GRANT USAGE ON SCHEMA app TO limited",
        "GRANT SELECT ON ALL TABLES IN SCHEMA public TO limited",
    ] {
        execute(&pool, statement).await.unwrap();
    }
    let limited = url.replace("postgres:postgres@", "limited:limited@");
    let tables = ["off_path_domain"];
    let index = index_name("off_path_domain");
    let connect = || async {
        PgDocumentBuilder::connect(&limited, Arc::new(spec(&tables)))
            .await
            .unwrap()
    };

    let bare = connect().await;
    let keys = walk(&bare, "off_path_domain", 1024).await;
    let mark = bare.walk_mark(&index, &keys[2]).await.unwrap().unwrap();
    assert_eq!(
        connect().await.resume_after(&index, &mark).await.unwrap(),
        Some(keys[2].clone()),
        "the same operators: the mark is resumed"
    );

    execute(&pool, "GRANT USAGE ON SCHEMA ext TO limited")
        .await
        .unwrap();
    let qualified = connect().await;
    assert_eq!(
        qualified.resume_after(&index, &mark).await.unwrap(),
        None,
        "a mark taken with the bare `<` is not resumed with `ext`'s"
    );
    let now = qualified
        .walk_mark(&index, &keys[2])
        .await
        .unwrap()
        .unwrap();
    assert!(mark.contains("bare<search_path="), "{mark}");
    assert!(now.contains("OPERATOR(ext.<)"), "{now}");
}
