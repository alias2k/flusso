//! End-to-end tests for the Postgres document builder against a real database
//! in a container. These exercise the server-side document SQL and reverse
//! resolution that unit tests can only check by generated-string assertion.
//!
//! Requires Docker. Ignored by default; run with:
//!
//! ```text
//! cargo test -p sources-postgres --test integration -- --ignored
//! ```

#![allow(clippy::unwrap_used, unused_crate_dependencies)]

use std::collections::BTreeMap;
use std::sync::Arc;

use config::yaml::SchemaYaml;
use kernel::{
    Aggregate, AggregateKey, AggregateOp, Column, ColumnName, DatabaseSchema, Field, FieldName,
    FieldSource, FlussoType, GenericValue, IndexName, IndexSchema, Join, JoinKind, ParseFrom,
    Relation, SoftDelete, SoftDeleteColumn, TableName, Through,
};
use source::document::{Document, DocumentBuilder, DocumentId};
use source::{RowImage, RowKey, SourceSpec};
use source_postgres::PgDocumentBuilder;
use test_postgres::sql::{self, Pool, PoolOptions};
use testcontainers_modules::testcontainers::core::IntoContainerPort;
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use testcontainers_modules::testcontainers::{GenericImage, ImageExt};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn assembles_documents_resolves_and_tombstones() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");

    // Seed schema + data.
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE users (id bigint PRIMARY KEY, email text, deleted boolean NOT NULL DEFAULT false)",
        "CREATE TABLE orders (id bigint PRIMARY KEY, user_id bigint NOT NULL, total numeric NOT NULL)",
        "INSERT INTO users (id, email) VALUES (1, 'ada@x.io')",
        "INSERT INTO orders (id, user_id, total) VALUES (10, 1, 19.99), (11, 1, 5.00)",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }

    let builder = PgDocumentBuilder::connect(&url, Arc::new(users_spec()))
        .await
        .unwrap();

    // build: the root row plus its nested one-to-many orders.
    let document = builder.build(&document_id(1)).await.unwrap();
    let Document::Upsert { body, .. } = document else {
        panic!("expected an upsert");
    };
    let GenericValue::Map(map) = body else {
        panic!("expected a document object");
    };
    assert_eq!(
        map.get("email"),
        Some(&GenericValue::String("ada@x.io".into()))
    );
    let Some(GenericValue::Array(orders)) = map.get("orders") else {
        panic!("expected an orders array");
    };
    assert_eq!(orders.len(), 2, "both orders should be nested in");

    // resolve: a change to an order reverse-resolves to its user document.
    let affected = builder
        .resolve(&table("orders"), &row_key(10), None, None)
        .await
        .unwrap();
    assert_eq!(affected, vec![document_id(1)]);

    // soft-delete: the document becomes a tombstone.
    sql::query("UPDATE users SET deleted = true WHERE id = 1")
        .execute(&pool)
        .await
        .unwrap();
    let document = builder.build(&document_id(1)).await.unwrap();
    assert!(
        matches!(document, Document::Delete { .. }),
        "a soft-deleted root yields a tombstone",
    );

    // a missing root row is also a tombstone.
    let missing = builder.build(&document_id(999)).await.unwrap();
    assert!(matches!(missing, Document::Delete { .. }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn build_many_assembles_a_set_and_tombstones_absent_keys() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");

    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE users (id bigint PRIMARY KEY, email text, deleted boolean NOT NULL DEFAULT false)",
        "CREATE TABLE orders (id bigint PRIMARY KEY, user_id bigint NOT NULL, total numeric NOT NULL)",
        "INSERT INTO users (id, email) VALUES (1, 'ada@x.io'), (2, 'bob@x.io'), (3, 'cy@x.io')",
        "INSERT INTO orders (id, user_id, total) VALUES (10, 1, 19.99), (11, 1, 5.00), (20, 2, 7.50)",
        // User 3 is soft-deleted, so it must come back as a tombstone.
        "UPDATE users SET deleted = true WHERE id = 3",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }

    let builder = PgDocumentBuilder::connect(&url, Arc::new(users_spec()))
        .await
        .unwrap();

    // A mix: two live rows, one soft-deleted (3), one absent (999).
    let ids = vec![
        document_id(1),
        document_id(2),
        document_id(3),
        document_id(999),
    ];
    let documents = builder.build_many(&ids).await.unwrap();

    // One outcome per requested id; index by the document's key value to assert
    // regardless of the order rows came back in.
    assert_eq!(documents.len(), 4);
    let by_key = |target: i64| {
        documents
            .iter()
            .find(|d| d.id().key == row_key(target))
            .unwrap_or_else(|| panic!("no outcome for id {target}"))
    };

    // User 1: upsert with both orders nested in.
    let Document::Upsert { body, .. } = by_key(1) else {
        panic!("expected user 1 to upsert");
    };
    let GenericValue::Map(map) = body else {
        panic!("expected an object");
    };
    assert_eq!(
        map.get("email"),
        Some(&GenericValue::String("ada@x.io".into()))
    );
    let Some(GenericValue::Array(orders)) = map.get("orders") else {
        panic!("expected an orders array");
    };
    assert_eq!(orders.len(), 2, "user 1's two orders nest in");

    // User 2: upsert with its single order.
    assert!(matches!(by_key(2), Document::Upsert { .. }));

    // Soft-deleted and absent rows are tombstones.
    assert!(
        matches!(by_key(3), Document::Delete { .. }),
        "a soft-deleted root yields a tombstone",
    );
    assert!(
        matches!(by_key(999), Document::Delete { .. }),
        "an absent root yields a tombstone",
    );
}

/// Regression for `operator does not exist: uuid = text`: a `uuid` primary key
/// (and a `uuid` foreign key) must round-trip through every keyed path —
/// `build` (`id = $1::uuid`), `build_many` (`IN ($1::uuid, …)`), and `resolve`
/// (reverse `user_id`/`id = $1::uuid`) — not just integer keys.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn uuid_keys_round_trip_through_build_build_many_and_resolve() {
    const U1: &str = "11111111-1111-1111-1111-111111111111";
    const U2: &str = "22222222-2222-2222-2222-222222222222";
    const O1: &str = "aaaaaaaa-0000-0000-0000-000000000001";

    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");

    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE users (id uuid PRIMARY KEY, email text, deleted boolean NOT NULL DEFAULT false)",
        "CREATE TABLE orders (id uuid PRIMARY KEY, user_id uuid NOT NULL, total numeric NOT NULL)",
        "INSERT INTO users (id, email) VALUES \
         ('11111111-1111-1111-1111-111111111111', 'ada@x.io'), \
         ('22222222-2222-2222-2222-222222222222', 'bob@x.io')",
        "INSERT INTO orders (id, user_id, total) VALUES \
         ('aaaaaaaa-0000-0000-0000-000000000001', '11111111-1111-1111-1111-111111111111', 19.99), \
         ('aaaaaaaa-0000-0000-0000-000000000002', '11111111-1111-1111-1111-111111111111', 5.00)",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }

    let builder = PgDocumentBuilder::connect(&url, Arc::new(users_spec()))
        .await
        .unwrap();

    // build: single uuid key (`WHERE id = $1::uuid`).
    let Document::Upsert { body, .. } = builder.build(&uuid_document_id(U1)).await.unwrap() else {
        panic!("expected an upsert for the uuid-keyed root");
    };
    let GenericValue::Map(map) = body else {
        panic!("expected a document object");
    };
    let Some(GenericValue::Array(orders)) = map.get("orders") else {
        panic!("expected an orders array");
    };
    assert_eq!(orders.len(), 2, "both uuid-keyed orders nest in");

    // build_many: batched `IN ($1::uuid, $2::uuid)` plus an absent key.
    let documents = builder
        .build_many(&[
            uuid_document_id(U1),
            uuid_document_id(U2),
            uuid_document_id("33333333-3333-3333-3333-333333333333"),
        ])
        .await
        .unwrap();
    assert_eq!(documents.len(), 3);
    let upserts = documents
        .iter()
        .filter(|d| matches!(d, Document::Upsert { .. }))
        .count();
    assert_eq!(
        upserts, 2,
        "both present uuid roots upsert; the absent one tombstones"
    );

    // resolve: a change to an order reverse-resolves to its user via the uuid FK
    // (`SELECT user_id FROM orders WHERE id = $1::uuid`).
    let affected = builder
        .resolve(&table("orders"), &uuid_row_key(O1), None, None)
        .await
        .unwrap();
    assert_eq!(affected, vec![uuid_document_id(U1)]);
}

/// The document body — assembled server-side as JSON, then coerced by each
/// field's declared type — reaches the engine as **typed** canonical values, not
/// strings: a `uuid` is a `Uuid`, a `date` a `Date`, a `timestamptz` a
/// `TimestampTz`, a `bigint` a `BigInt`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn typed_columns_coerce_to_canonical_variants_in_the_body() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");

    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE events (id uuid PRIMARY KEY, name text, born date, seen timestamptz, n bigint)",
        "INSERT INTO events (id, name, born, seen, n) VALUES \
         ('11111111-1111-1111-1111-111111111111', 'launch', '2024-01-02', \
          '2024-01-02T03:04:05Z', 9000000000)",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }

    let typed_field = |name: &str, ty: FlussoType| Field {
        field: field(name),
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
    let schema = IndexSchema {
        version: 1,
        table: table("events"),
        db_schema: DatabaseSchema::try_new("public").unwrap(),
        primary_key: Some(column("id")),
        doc_id: None,
        soft_delete: None,
        filters: None,
        fields: vec![
            typed_field("id", FlussoType::Uuid),
            typed_field("name", FlussoType::Keyword),
            typed_field("born", FlussoType::Date),
            typed_field("seen", FlussoType::Timestamp),
            typed_field("n", FlussoType::Long),
        ],
    };
    let spec = SourceSpec::new(BTreeMap::from([(index_name("events"), schema)]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();

    let id = DocumentId {
        index: index_name("events"),
        key: uuid_row_key("11111111-1111-1111-1111-111111111111"),
    };
    let Document::Upsert { body, .. } = builder.build(&id).await.unwrap() else {
        panic!("expected an upsert");
    };
    let GenericValue::Map(map) = body else {
        panic!("expected a document object");
    };
    assert!(
        matches!(map.get("id"), Some(GenericValue::Uuid(_))),
        "{map:?}"
    );
    assert!(
        matches!(map.get("born"), Some(GenericValue::Date(_))),
        "{map:?}"
    );
    assert!(
        matches!(map.get("seen"), Some(GenericValue::TimestampTz(_))),
        "{map:?}"
    );
    assert_eq!(map.get("n"), Some(&GenericValue::BigInt(9_000_000_000)));
    assert_eq!(
        map.get("name"),
        Some(&GenericValue::String("launch".to_owned()))
    );
}

/// A `binary` field and every kind of `constant`, built by `build` and
/// `build_many` against a real database: the bytes come back as
/// [`GenericValue::Bytes`] (the sink base64-encodes them), and a constant is
/// exactly the value the schema holds, an object or a list included.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn binary_columns_and_constants_build_the_values_they_hold() {
    binary_columns_and_constants_build_under(&[]).await;
}

/// A database set to `bytea_output = 'escape'` still builds a `binary` field
/// as its bytes: the document builder reads every row in hex.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_database_set_to_escape_bytea_output_still_builds_the_bytes() {
    binary_columns_and_constants_build_under(&[
        "ALTER DATABASE postgres SET bytea_output = 'escape'",
        "ALTER ROLE postgres SET bytea_output = 'escape'",
    ])
    .await;
}

async fn binary_columns_and_constants_build_under(settings: &[&'static str]) {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in settings {
        sql::query(*statement).execute(&pool).await.unwrap();
    }
    let fresh = PoolOptions::new().connect(&url).await.unwrap();
    let output: String = sql::query_scalar("SHOW bytea_output")
        .fetch_one(&fresh)
        .await
        .unwrap();
    let expected = if settings.is_empty() { "hex" } else { "escape" };
    assert_eq!(
        output, expected,
        "a fresh session reads bytea as {expected}"
    );
    for statement in [
        "CREATE TABLE blobs (id bigint PRIMARY KEY, blob bytea, blobs bytea[])",
        "INSERT INTO blobs VALUES (1, '\\x00ff7f80', ARRAY['\\x01'::bytea, '\\x0203'::bytea]), \
         (2, '\\x', NULL)",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    let binary = |name: &str, array: bool| Field {
        field: field(name),
        options: Default::default(),
        emit: true,
        source: FieldSource::Column(Column {
            column: column(name),
            ty: FlussoType::Binary,
            nullable: true,
            transforms: Vec::new(),
            default: None,
            enum_order: Vec::new(),
            subfields: true,
            indexed: true,
            array,
        }),
    };
    let object = GenericValue::Map(BTreeMap::from([
        ("a".to_owned(), GenericValue::BigInt(1)),
        (
            "b".to_owned(),
            GenericValue::Map(BTreeMap::from([(
                "c".to_owned(),
                GenericValue::String("x".to_owned()),
            )])),
        ),
    ]));
    let constants = [
        ("text", GenericValue::String("crm".to_owned())),
        ("number", GenericValue::BigInt(5)),
        ("fraction", GenericValue::Decimal("1.5".parse().unwrap())),
        ("flag", GenericValue::Bool(true)),
        ("object", object),
        (
            "list",
            GenericValue::Array(vec![GenericValue::BigInt(1), GenericValue::BigInt(2)]),
        ),
        (
            "mixed",
            GenericValue::Array(vec![
                GenericValue::BigInt(1),
                GenericValue::String("n/a".to_owned()),
            ]),
        ),
        ("nothing", GenericValue::Null),
    ];
    let mut fields = vec![
        column_field("id", "id"),
        binary("blob", false),
        binary("blobs", true),
    ];
    fields.extend(constants.iter().map(|(name, value)| Field {
        field: field(name),
        options: Default::default(),
        emit: true,
        source: FieldSource::Constant(value.clone()),
    }));
    let schema = IndexSchema {
        version: 1,
        table: table("blobs"),
        db_schema: DatabaseSchema::try_new("public").unwrap(),
        primary_key: Some(column("id")),
        doc_id: None,
        soft_delete: None,
        filters: None,
        fields,
    };
    let spec = SourceSpec::new(BTreeMap::from([(index_name("blobs"), schema)]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();
    let id = |n: i64| DocumentId {
        index: index_name("blobs"),
        key: row_key(n),
    };

    let one = builder.build(&id(1)).await.unwrap();
    let many = builder.build_many(&[id(1), id(2)]).await.unwrap();
    let bodies: Vec<(&str, &GenericValue)> = [("build", &one)]
        .into_iter()
        .chain(many.iter().map(|doc| ("build_many", doc)))
        .map(|(how, doc)| match doc {
            Document::Upsert { body, .. } => (how, body),
            other => panic!("{how}: expected an upsert, got {other:?}"),
        })
        .collect();
    for (how, body) in bodies {
        let GenericValue::Map(map) = body else {
            panic!("{how}: expected a document object");
        };
        let first = map.get("id") == Some(&GenericValue::BigInt(1));
        let (blob, blobs) = if first {
            (
                GenericValue::Bytes(vec![0x00, 0xff, 0x7f, 0x80]),
                GenericValue::Array(vec![
                    GenericValue::Bytes(vec![0x01]),
                    GenericValue::Bytes(vec![0x02, 0x03]),
                ]),
            )
        } else {
            (GenericValue::Bytes(Vec::new()), GenericValue::Null)
        };
        assert_eq!(map.get("blob"), Some(&blob), "{how}: {map:?}");
        assert_eq!(map.get("blobs"), Some(&blobs), "{how}: {map:?}");
        for (name, value) in &constants {
            assert_eq!(map.get(*name), Some(value), "{how}: `{name}` in {map:?}");
        }
    }
}

/// A row whose document fails to build (a scalar `array: true` field over a
/// `jsonb` column holding an object) is reported as that failure, with its
/// field path, by `document_by_id` and `sample_document`, not as a missing row.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_document_that_fails_to_build_is_reported_as_the_failure() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE things (id bigint PRIMARY KEY, tags jsonb)",
        "INSERT INTO things VALUES (1, '[\"a\", {\"b\": 1}]')",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    let mut tags = column_field("tags", "tags");
    if let FieldSource::Column(column) = &mut tags.source {
        column.array = true;
    }
    let schema = IndexSchema {
        version: 1,
        table: table("things"),
        db_schema: DatabaseSchema::try_new("public").unwrap(),
        primary_key: Some(column("id")),
        doc_id: None,
        soft_delete: None,
        filters: None,
        fields: vec![column_field("id", "id"), tags],
    };
    let spec = SourceSpec::new(BTreeMap::from([(index_name("things"), schema)]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();

    for (how, built) in [
        (
            "document_by_id",
            builder
                .document_by_id(&index_name("things"), "1")
                .await
                .unwrap(),
        ),
        (
            "sample_document",
            builder
                .sample_document(&index_name("things"))
                .await
                .unwrap(),
        ),
    ] {
        match built {
            Some(Err(failure)) => {
                assert_eq!(failure.field, "tags", "{how}");
                assert!(failure.message.contains("at [1]"), "{how}: {failure}");
            }
            other => panic!("{how}: expected the build failure, got {other:?}"),
        }
    }
    assert!(
        builder
            .document_by_id(&index_name("things"), "2")
            .await
            .unwrap()
            .is_none(),
        "a missing row is still `None`"
    );
}

/// `items` is a tree: 1 is the root, 2 its child, 3 its grandchild, 4 a second
/// root with no children.
async fn items_tree(statements: &[&'static str]) -> (impl Drop, String) {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE items (id bigint PRIMARY KEY, parent_id bigint REFERENCES items (id), name text)",
        "INSERT INTO items (id, parent_id, name) VALUES (1, NULL, 'root'), (2, 1, 'child'), (3, 2, 'grandchild'), (4, NULL, 'other')",
    ]
    .iter()
    .chain(statements)
    .copied()
    {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    (container, url)
}

async fn items_builder(url: &str, relation: Field) -> PgDocumentBuilder {
    PgDocumentBuilder::connect(url, Arc::new(items_spec(vec![relation])))
        .await
        .unwrap()
}

/// The `items` keys a change on `items.<id>` resolves to, sorted; fails on a
/// duplicate.
async fn resolved_keys(
    builder: &PgDocumentBuilder,
    id: i64,
    parent_before: Option<i64>,
) -> Vec<i64> {
    let before = parent_before.map(|parent| {
        RowImage(vec![
            (column("id"), GenericValue::BigInt(id)),
            (column("parent_id"), GenericValue::BigInt(parent)),
        ])
    });
    let ids = builder
        .resolve(&table("items"), &row_key(id), before.as_ref(), None)
        .await
        .unwrap();
    let mut keys: Vec<i64> = ids
        .iter()
        .map(|document| {
            assert_eq!(document.index, index_name("items"));
            match document.key.0.as_slice() {
                [(_, GenericValue::BigInt(key))] => *key,
                other => panic!("unexpected key {other:?}"),
            }
        })
        .collect();
    keys.sort_unstable();
    let distinct = keys.len();
    keys.dedup();
    assert_eq!(keys.len(), distinct, "duplicate document ids: {ids:?}");
    keys
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_self_referencing_has_many_resolves_the_parent() {
    let (_container, url) = items_tree(&[]).await;
    let builder = items_builder(&url, children(vec![])).await;

    assert_eq!(
        resolved_keys(&builder, 2, None).await,
        [1, 2],
        "a child rebuilds its parent"
    );
    assert_eq!(
        resolved_keys(&builder, 3, None).await,
        [2, 3],
        "one declared level, one parent"
    );
    assert_eq!(
        resolved_keys(&builder, 4, None).await,
        [4],
        "a root rebuilds only itself"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_deleted_or_reparented_self_referencing_child_rebuilds_its_old_parent() {
    let (_container, url) = items_tree(&[
        "DELETE FROM items WHERE id = 3",
        "UPDATE items SET parent_id = 4 WHERE id = 2",
    ])
    .await;
    let builder = items_builder(&url, children(vec![])).await;

    assert_eq!(resolved_keys(&builder, 3, Some(2)).await, [2, 3], "deleted");
    assert_eq!(
        resolved_keys(&builder, 2, Some(1)).await,
        [1, 2, 4],
        "re-parented"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_two_level_self_join_rebuilds_the_grandparent() {
    let (_container, url) = items_tree(&["DELETE FROM items WHERE id = 3"]).await;
    let builder = items_builder(&url, children(vec![children(vec![])])).await;

    assert_eq!(resolved_keys(&builder, 2, None).await, [1, 2]);
    assert_eq!(
        resolved_keys(&builder, 3, Some(2)).await,
        [1, 2, 3],
        "a deleted grandchild rebuilds its parent and grandparent",
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_row_that_is_its_own_parent_resolves_once() {
    let (_container, url) = items_tree(&[
        "INSERT INTO items (id, parent_id, name) VALUES (7, NULL, 'self')",
        "UPDATE items SET parent_id = 7 WHERE id = 7",
    ])
    .await;
    let builder = items_builder(&url, children(vec![children(vec![])])).await;

    assert_eq!(resolved_keys(&builder, 7, None).await, [7]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_parent_cycle_in_the_data_terminates() {
    let (_container, url) = items_tree(&[
        "INSERT INTO items (id, parent_id, name) VALUES (5, NULL, 'a'), (6, 5, 'b')",
        "UPDATE items SET parent_id = 6 WHERE id = 5",
    ])
    .await;
    let builder = items_builder(&url, children(vec![children(vec![])])).await;

    assert_eq!(resolved_keys(&builder, 5, None).await, [5, 6]);
    assert_eq!(resolved_keys(&builder, 6, None).await, [5, 6]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_belongs_to_back_at_the_root_rebuilds_its_referrers() {
    let (_container, url) = items_tree(&[]).await;
    let parent = join_field(
        "parent",
        "items",
        JoinKind::BelongsTo {
            column: column("parent_id"),
        },
    );
    let builder = items_builder(&url, parent).await;

    assert_eq!(resolved_keys(&builder, 1, None).await, [1, 2]);
    assert_eq!(resolved_keys(&builder, 3, None).await, [3]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_has_one_back_at_the_root_rebuilds_the_parent() {
    let (_container, url) = items_tree(&[]).await;
    let first_child = join_field(
        "firstChild",
        "items",
        JoinKind::HasOne {
            foreign_key: column("parent_id"),
        },
    );
    let builder = items_builder(&url, first_child).await;

    assert_eq!(resolved_keys(&builder, 2, None).await, [1, 2]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_many_to_many_back_at_the_root_rebuilds_the_linking_side() {
    let (_container, url) = items_tree(&[
        "CREATE TABLE item_links (from_id bigint NOT NULL, to_id bigint NOT NULL, PRIMARY KEY (from_id, to_id))",
        "INSERT INTO item_links (from_id, to_id) VALUES (4, 3)",
    ])
    .await;
    let related = join_field(
        "related",
        "items",
        JoinKind::ManyToMany {
            through: Through {
                table: table("item_links"),
                left_key: column("from_id"),
                right_key: column("to_id"),
                filters: None,
            },
        },
    );
    let builder = items_builder(&url, related).await;

    assert_eq!(resolved_keys(&builder, 3, None).await, [3, 4]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn an_aggregate_over_the_root_table_rebuilds_the_parent() {
    let (_container, url) = items_tree(&["DELETE FROM items WHERE id = 3"]).await;
    let child_count = Field {
        field: field("childCount"),
        options: Default::default(),
        emit: true,
        source: FieldSource::Relation(Relation::Aggregate(Aggregate {
            table: table("items"),
            op: AggregateOp::Count,
            key: AggregateKey::Direct(column("parent_id")),
            value_type: None,
            filters: None,
            distinct: false,
            via: Vec::new(),
            on: vec![],
        })),
    };
    let builder = items_builder(&url, child_count).await;

    assert_eq!(resolved_keys(&builder, 2, None).await, [1, 2]);
    assert_eq!(resolved_keys(&builder, 3, Some(2)).await, [2, 3], "deleted");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_root_change_without_a_self_join_resolves_only_its_own_document() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let builder = PgDocumentBuilder::connect(&url, Arc::new(users_spec()))
        .await
        .unwrap();

    let affected = builder
        .resolve(&table("users"), &row_key(1), None, None)
        .await
        .unwrap();

    assert_eq!(affected, vec![document_id(1)]);
}

/// `items` (`id`, `name`) plus one extra field.
fn items_spec(extra: Vec<Field>) -> SourceSpec {
    let mut fields = vec![column_field("id", "id"), column_field("name", "name")];
    fields.extend(extra);
    let schema = IndexSchema {
        version: 1,
        table: table("items"),
        db_schema: DatabaseSchema::try_new("public").unwrap(),
        primary_key: Some(column("id")),
        doc_id: None,
        soft_delete: None,
        filters: None,
        fields,
    };
    SourceSpec::new(BTreeMap::from([(index_name("items"), schema)]))
}

/// `children`: a `has_many` from `items` back at `items` over `parent_id`,
/// projecting `id`, `name`, and `nested`.
fn children(nested: Vec<Field>) -> Field {
    let mut field = join_field(
        "children",
        "items",
        JoinKind::HasMany {
            foreign_key: column("parent_id"),
        },
    );
    if let FieldSource::Relation(Relation::Join(join)) = &mut field.source {
        join.fields.extend(nested);
    }
    field
}

fn join_field(name: &str, on: &str, kind: JoinKind) -> Field {
    Field {
        field: field(name),
        options: Default::default(),
        emit: true,
        source: FieldSource::Relation(Relation::Join(Join {
            table: table(on),
            primary_key: column("id"),
            nullable: true,
            kind,
            filters: None,
            order_by: None,
            limit: None,
            fields: vec![column_field("id", "id"), column_field("name", "name")],
            indexed: true,
            on: vec![],
        })),
    }
}

fn users_spec() -> SourceSpec {
    let orders = Field {
        field: field("orders"),
        options: Default::default(),
        emit: true,
        source: FieldSource::Relation(Relation::Join(Join {
            table: table("orders"),
            primary_key: column("id"),
            nullable: false,
            kind: JoinKind::HasMany {
                foreign_key: column("user_id"),
            },
            filters: None,
            order_by: None,
            limit: None,
            fields: vec![column_field("id", "id"), column_field("total", "total")],
            indexed: true,
            on: vec![],
        })),
    };
    let schema = IndexSchema {
        version: 1,
        table: table("users"),
        db_schema: DatabaseSchema::try_new("public").unwrap(),
        primary_key: Some(column("id")),
        doc_id: None,
        soft_delete: Some(SoftDelete::Column(SoftDeleteColumn {
            column: column("deleted"),
            when: None,
        })),
        filters: None,
        fields: vec![
            column_field("id", "id"),
            column_field("email", "email"),
            orders,
        ],
    };
    SourceSpec::new(BTreeMap::from([(index_name("users"), schema)]))
}

fn column_field(name: &str, col: &str) -> Field {
    Field {
        field: field(name),
        options: Default::default(),
        emit: true,
        source: FieldSource::Column(Column {
            column: column(col),
            ty: FlussoType::Keyword,
            nullable: true,
            transforms: Vec::new(),
            default: None,
            enum_order: Vec::new(),
            subfields: true,
            indexed: true,
            array: false,
        }),
    }
}

fn document_id(id: i64) -> DocumentId {
    DocumentId {
        index: index_name("users"),
        key: row_key(id),
    }
}

fn row_key(id: i64) -> RowKey {
    RowKey(vec![(column("id"), GenericValue::BigInt(id))])
}

fn uuid_document_id(id: &str) -> DocumentId {
    DocumentId {
        index: index_name("users"),
        key: uuid_row_key(id),
    }
}

fn uuid_row_key(id: &str) -> RowKey {
    // A uuid column decodes to a typed `Uuid` value (not a string), so both the
    // change key and the reverse-resolved root key carry that variant.
    let parsed = uuid::Uuid::parse_str(id).expect("valid uuid");
    RowKey(vec![(column("id"), GenericValue::Uuid(parsed))])
}

fn field(name: &str) -> FieldName {
    FieldName::try_new(name).unwrap()
}
fn column(name: &str) -> ColumnName {
    ColumnName::try_new(name).unwrap()
}
fn table(name: &str) -> TableName {
    TableName::try_new(name).unwrap()
}
fn index_name(name: &str) -> IndexName {
    IndexName::try_new(name).unwrap()
}

/// The batched build names its own columns so no table's can meet them
/// (issue #335). A raw filter on a relation is pasted into a subquery
/// correlated with the root row, so an unqualified name it doesn't find on the
/// relation's table resolves outward: to the root row's column, as in a single
/// build, never to the batched query's numbering. A root table carrying every
/// name the batched query uses builds alike both ways, and a name no table has
/// fails both ways.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_raw_filter_reads_the_root_rows_columns_in_a_batched_build() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE items (id int PRIMARY KEY, k int NOT NULL, n int NOT NULL, \
         document text, doc_position int, root text, requested text)",
        "CREATE TABLE plain (id int PRIMARY KEY)",
        "CREATE TABLE notes (id int PRIMARY KEY, item_id int NOT NULL, rank int NOT NULL)",
        "INSERT INTO items VALUES (1, 7, 1, 'a', 70, 'r', 'q'), (2, 8, 2, 'b', 80, 's', 't'), \
         (3, 9, 0, 'c', 90, 'u', 'v')",
        "INSERT INTO plain VALUES (1), (2), (3)",
        "INSERT INTO notes SELECT g, g % 3 + 1, g % 4 FROM generate_series(1, 24) g",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }

    let schema = |table: &str| {
        let yaml = format!(
            "
version: 1
table: {table}
primary_key: id
fields:
  - integer: id
    required: true
  - has_many: notes
    table: notes
    foreign_key: item_id
    primary_key: id
    filters:
      - {{ raw: \"rank <= n AND k IS NOT NULL\" }}
    order_by:
      - {{ column: id, direction: asc }}
    fields:
      - integer: rank
        required: true
"
        );
        IndexSchema::try_from(SchemaYaml::try_parse(yaml.as_str()).unwrap()).unwrap()
    };
    let spec = SourceSpec::new(BTreeMap::from([
        (index_name("items"), schema("items")),
        (index_name("plain"), schema("plain")),
    ]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();

    let ids = |name: &str| -> Vec<DocumentId> {
        (1..=3)
            .map(|id| DocumentId {
                index: index_name(name),
                key: RowKey(vec![(column("id"), GenericValue::Int(id))]),
            })
            .collect()
    };

    let items = ids("items");
    let batched = builder.build_many(&items).await.unwrap();
    let mut single = Vec::new();
    for id in &items {
        single.push(builder.build(id).await.unwrap());
    }
    assert_eq!(format!("{batched:?}"), format!("{single:?}"));
    let ranks: Vec<usize> = single
        .iter()
        .map(|document| match document {
            Document::Upsert { body, .. } => match body {
                GenericValue::Map(fields) => match &fields["notes"] {
                    GenericValue::Array(notes) => notes.len(),
                    other => panic!("notes is not an array: {other:?}"),
                },
                other => panic!("not an object: {other:?}"),
            },
            other => panic!("not built: {other:?}"),
        })
        .collect();
    assert_eq!(
        ranks,
        [4, 6, 2],
        "each root row's own `n` filters its notes"
    );

    let plain = ids("plain");
    let error = builder.build(&plain[0]).await.unwrap_err();
    assert!(
        error.to_string().contains("\"n\" does not exist"),
        "{error}"
    );
    let batched = builder.build_many(&plain).await;
    assert!(
        batched.is_err(),
        "a name no table has fails the batched build too, got {batched:?}"
    );
}

fn schema_from(yaml: &str) -> IndexSchema {
    IndexSchema::try_from(SchemaYaml::try_parse(yaml).unwrap()).unwrap()
}

fn int_ids(index: &str, keys: impl IntoIterator<Item = i32>) -> Vec<DocumentId> {
    keys.into_iter()
        .map(|key| DocumentId {
            index: index_name(index),
            key: RowKey(vec![(column("id"), GenericValue::Int(key))]),
        })
        .collect()
}

/// Ids keyed by `bigint`s, as a change read before an `int` key's type
/// change carries them: a batch of them pairs rows by position.
fn bigint_ids(index: &str, keys: impl IntoIterator<Item = i64>) -> Vec<DocumentId> {
    keys.into_iter()
        .map(|key| DocumentId {
            index: index_name(index),
            key: RowKey(vec![(column("id"), GenericValue::BigInt(key))]),
        })
        .collect()
}

/// Ids keyed by `(id, sub)`, `sub` being `id % 2`, each part written by
/// `kind`.
fn pair_ids(
    index: &str,
    keys: impl IntoIterator<Item = i32>,
    kind: impl Fn(i32) -> GenericValue,
) -> Vec<DocumentId> {
    keys.into_iter()
        .map(|key| DocumentId {
            index: index_name(index),
            key: RowKey(vec![
                (column("id"), kind(key)),
                (column("sub"), kind(key % 2)),
            ]),
        })
        .collect()
}

/// `build_many` over `ids` gives, id by id, what `build` gives.
async fn assert_both_builds_agree(
    builder: &PgDocumentBuilder,
    ids: &[DocumentId],
) -> Vec<Document> {
    let batched = builder.build_many(ids).await.unwrap();
    let mut single = Vec::new();
    for id in ids {
        single.push(builder.build(id).await.unwrap());
    }
    assert_eq!(format!("{batched:?}"), format!("{single:?}"));
    single
}

/// A schema over `table` whose raw filters, on the root, a `has_many` and a
/// `count`, are `root_filter`, `notes_filter` and `count_filter`.
fn scoped_schema(table: &str, root_filter: &str, notes_filter: &str, count_filter: &str) -> String {
    format!(
        "
version: 1
table: {table}
primary_key: id
filters:
  - {{ raw: '{root_filter}' }}
fields:
  - integer: id
    required: true
  - has_many: notes
    table: notes
    foreign_key: item_id
    primary_key: id
    filters:
      - {{ raw: '{notes_filter}' }}
    order_by:
      - {{ column: id, direction: asc }}
    fields:
      - integer: rank
        required: true
  - count: lowNotes
    table: notes
    foreign_key: item_id
    filters:
      - {{ raw: '{count_filter}' }}
"
    )
}

/// A raw filter's unqualified name resolves to the root row's column in a
/// batched build, whatever the batched query names its own relations and
/// columns (issue #335). The names are read off the batched statements
/// themselves, one pairing rows by key and one by position (`bigint` ids for
/// an `int` key), for a key of one column and of two, and one looking each
/// key up in a lateral subquery (a partitioned root keyed by two columns,
/// where the requested keys' names are in scope beside the root's): first
/// roots build once each way and `pg_stat_statements` gives the statements,
/// then a second root, keyed by two columns, and its partitioned twin carry a
/// column named after every quoted identifier in them. Raw filters on the
/// root, a `has_many` and a `count` name all of them unqualified, and
/// `build_many` must give what `build` gives, both ways, by one key column
/// and by both.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_raw_filter_names_the_root_rows_columns_whatever_the_batched_query_names() {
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
        "CREATE TABLE plain (id int PRIMARY KEY)",
        "CREATE TABLE pair (id int, sub int, PRIMARY KEY (id, sub))",
        "CREATE TABLE parted (id int, sub int, PRIMARY KEY (id, sub)) PARTITION BY HASH (id)",
        "CREATE TABLE parted_0 PARTITION OF parted FOR VALUES WITH (MODULUS 2, REMAINDER 0)",
        "CREATE TABLE parted_1 PARTITION OF parted FOR VALUES WITH (MODULUS 2, REMAINDER 1)",
        "CREATE TABLE notes (id int PRIMARY KEY, item_id int NOT NULL, rank int NOT NULL)",
        "INSERT INTO plain VALUES (1), (2)",
        "INSERT INTO pair VALUES (1, 1), (2, 0)",
        "INSERT INTO parted VALUES (1, 1), (2, 0)",
        "INSERT INTO notes SELECT g, g % 6 + 1, g % 5 FROM generate_series(1, 60) g",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }

    let spec = SourceSpec::new(BTreeMap::from([
        (
            index_name("plain"),
            schema_from(&scoped_schema("plain", "true", "true", "true")),
        ),
        (
            index_name("pair"),
            schema_from(&scoped_schema("pair", "true", "true", "true")),
        ),
        (
            index_name("parted"),
            schema_from(&scoped_schema("parted", "true", "true", "true")),
        ),
    ]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();
    builder.build_many(&int_ids("plain", [1, 2])).await.unwrap();
    builder
        .build_many(&bigint_ids("plain", [1, 2]))
        .await
        .unwrap();
    builder
        .build_many(&pair_ids("pair", [1, 2], GenericValue::Int))
        .await
        .unwrap();
    builder
        .build_many(&pair_ids("pair", [1, 2], |key| {
            GenericValue::BigInt(key.into())
        }))
        .await
        .unwrap();
    for kind in [GenericValue::Int, |key: i32| {
        GenericValue::BigInt(key.into())
    }] {
        builder
            .build_many(&pair_ids("parted", [1, 2], kind))
            .await
            .unwrap();
    }
    let statements: Vec<(String,)> = sql::query_as(
        "SELECT query FROM pg_stat_statements \
         WHERE (query LIKE '%\"plain\"%' OR query LIKE '%\"pair\"%' OR query LIKE '%\"parted\"%') \
         AND query NOT LIKE '%pg_stat_statements%'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let mut names: Vec<String> = statements
        .iter()
        .flat_map(|(text,)| text.split('"').skip(1).step_by(2).map(str::to_owned))
        .filter(|name| name != "id" && name != "sub")
        .collect();
    names.sort();
    names.dedup();
    assert!(names.len() > 5, "the batched statement's names: {names:?}");
    for name in ["flusso_key_2", "flusso_keys", "doc_key_2"] {
        assert!(
            names.iter().any(|named| named == name),
            "{name} in {names:?}"
        );
    }
    assert!(
        statements
            .iter()
            .any(|(text,)| text.contains("\"parted\"") && text.contains("LATERAL")),
        "a statement looking each key up: {statements:?}"
    );

    let columns: Vec<String> = names
        .iter()
        .map(|name| format!("\"{name}\" int NOT NULL"))
        .collect();
    sql::raw_sql(format!(
        "CREATE TABLE items (id int, sub int, {columns}, PRIMARY KEY (id, sub)); \
         CREATE TABLE parted_items (id int, sub int, {columns}, PRIMARY KEY (id, sub)) \
         PARTITION BY HASH (id); \
         CREATE TABLE parted_items_0 PARTITION OF parted_items \
         FOR VALUES WITH (MODULUS 2, REMAINDER 0); \
         CREATE TABLE parted_items_1 PARTITION OF parted_items \
         FOR VALUES WITH (MODULUS 2, REMAINDER 1)",
        columns = columns.join(", ")
    ))
    .execute(&pool)
    .await
    .unwrap();
    for row in 1..=6 {
        let values: Vec<String> = (0..names.len())
            .map(|position| ((row * 7 + position * 3) % 11).to_string())
            .collect();
        for table in ["items", "parted_items"] {
            sql::raw_sql(format!(
                "INSERT INTO {table} VALUES ({row}, {row} % 2, {})",
                values.join(", ")
            ))
            .execute(&pool)
            .await
            .unwrap();
        }
    }

    let sum = names
        .iter()
        .map(|name| format!("\"{name}\""))
        .collect::<Vec<_>>()
        .join(" + ");
    let schema = |table: &str| {
        schema_from(&scoped_schema(
            table,
            &format!("({sum}) % 3 <> 0"),
            &format!("rank <= ({sum}) % 5"),
            &format!("rank > ({sum}) % 5"),
        ))
    };
    let spec = SourceSpec::new(BTreeMap::from([
        (index_name("items"), schema("items")),
        (index_name("parted_items"), schema("parted_items")),
    ]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();
    assert_both_builds_agree(&builder, &bigint_ids("items", 1..=6)).await;
    assert_both_builds_agree(&builder, &int_ids("items", 1..=6)).await;
    assert_both_builds_agree(
        &builder,
        &pair_ids("items", 1..=6, |key| GenericValue::BigInt(key.into())),
    )
    .await;
    let built =
        assert_both_builds_agree(&builder, &pair_ids("items", 1..=6, GenericValue::Int)).await;
    let upserts = |built: &[Document]| {
        built
            .iter()
            .filter(|document| matches!(document, Document::Upsert { .. }))
            .count()
    };
    assert!(
        (1..6).contains(&upserts(&built)),
        "the root filter keeps some rows and drops others: {built:?}"
    );

    sql::query("SELECT pg_stat_statements_reset()")
        .execute(&pool)
        .await
        .unwrap();
    assert_both_builds_agree(
        &builder,
        &pair_ids("parted_items", 1..=6, |key| {
            GenericValue::BigInt(key.into())
        }),
    )
    .await;
    let per_key = assert_both_builds_agree(
        &builder,
        &pair_ids("parted_items", 1..=6, GenericValue::Int),
    )
    .await;
    assert_eq!(
        upserts(&per_key),
        upserts(&built),
        "the partitioned twin keeps the rows its twin keeps: {per_key:?}"
    );
    let (lateral,): (i64,) = sql::query_as(
        "SELECT coalesce(sum(calls), 0)::int8 FROM pg_stat_statements \
         WHERE query LIKE '%\"parted_items\"%' AND query LIKE '%LATERAL%'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(lateral, 2, "each batch on the twin looked its keys up");
}

/// The builder's own sessions run with `jit = off` (issue #335): flusso's
/// document queries are short lookups that a JIT compilation only slows. A
/// root raw filter reads the setting on the session that builds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn the_builders_sessions_run_without_jit() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE plain (id int PRIMARY KEY)",
        "CREATE TABLE notes (id int PRIMARY KEY, item_id int NOT NULL, rank int NOT NULL)",
        "INSERT INTO plain VALUES (1), (2)",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    let (default,): (String,) = sql::query_as("SHOW jit").fetch_one(&pool).await.unwrap();
    assert_eq!(default, "on", "the server's own default");

    let jit_off = "current_setting(''jit'') = ''off''";
    let spec = SourceSpec::new(BTreeMap::from([(
        index_name("plain"),
        schema_from(&scoped_schema("plain", jit_off, "true", "true")),
    )]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();
    let built = assert_both_builds_agree(&builder, &int_ids("plain", [1, 2])).await;
    assert!(
        built
            .iter()
            .all(|document| matches!(document, Document::Upsert { .. })),
        "every build ran with jit off: {built:?}"
    );
}

/// Where the declared key is not unique (a root without a primary key, one
/// whose key is composite, a partitioned root keyed with its partition
/// column), the batched and the single build pick the same row for a key: the
/// one whose row text sorts first, alone or beside other keys, in any order.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_key_several_rows_share_builds_the_same_row_both_ways() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE keyless (id int, name text)",
        "CREATE TABLE composite (id int, sub int, name text, PRIMARY KEY (id, sub))",
        "CREATE TABLE ranged (id int, created date, name text, PRIMARY KEY (id, created)) \
         PARTITION BY RANGE (created)",
        "CREATE TABLE ranged_old PARTITION OF ranged FOR VALUES FROM ('2000-01-01') TO ('2020-01-01')",
        "CREATE TABLE ranged_new PARTITION OF ranged FOR VALUES FROM ('2020-01-01') TO ('2040-01-01')",
        "INSERT INTO keyless VALUES (1, 'b'), (1, 'a'), (2, 'c'), (3, 'e'), (3, 'd'), (3, 'f')",
        "CREATE TABLE kids (id int PRIMARY KEY, keyless_id int NOT NULL)",
        "INSERT INTO kids VALUES (1, 1), (2, 1), (3, 3)",
        "INSERT INTO composite VALUES (1, 2, 'b'), (1, 1, 'a'), (2, 1, 'c'), (3, 3, 'e'), \
         (3, 2, 'd'), (3, 1, 'f')",
        "INSERT INTO ranged VALUES (1, '2030-01-01', 'b'), (1, '2010-01-01', 'a'), \
         (2, '2010-01-01', 'c'), (3, '2030-06-01', 'e'), (3, '2010-06-01', 'd')",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    let schema = |table: &str| {
        schema_from(&format!(
            "
version: 1
table: {table}
primary_key: id
fields:
  - integer: id
    required: true
  - keyword: name
    required: false
"
        ))
    };
    let spec = SourceSpec::new(BTreeMap::from([
        (index_name("keyless"), schema("keyless")),
        (index_name("composite"), schema("composite")),
        (index_name("ranged"), schema("ranged")),
        (
            index_name("counted"),
            schema_from(
                "
version: 1
table: keyless
primary_key: id
fields:
  - integer: id
    required: true
  - count: kidCount
    table: kids
    foreign_key: keyless_id
",
            ),
        ),
    ]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();

    for (index, expected) in [
        ("keyless", ["a", "c", "d"]),
        ("composite", ["a", "c", "f"]),
        ("ranged", ["a", "c", "d"]),
    ] {
        let forward = assert_both_builds_agree(&builder, &int_ids(index, [1, 2, 3, 4])).await;
        let backward = assert_both_builds_agree(&builder, &int_ids(index, [4, 3, 3, 2, 1])).await;
        for key in 1..=3 {
            assert_both_builds_agree(&builder, &int_ids(index, [key])).await;
        }
        let names: Vec<String> = forward
            .iter()
            .filter_map(|document| match document {
                Document::Upsert {
                    body: GenericValue::Map(fields),
                    ..
                } => match &fields["name"] {
                    GenericValue::String(name) => Some(name.clone()),
                    other => Some(format!("{other:?}")),
                },
                _ => None,
            })
            .collect();
        assert_eq!(
            names, expected,
            "{index}: the row its tie-break orders first"
        );
        assert!(matches!(forward[3], Document::Delete { .. }));
        assert_eq!(format!("{:?}", backward[4]), format!("{:?}", forward[0]));
    }

    // A document that reads no root column but its key: every row sharing
    // the key builds the same document, so any of them answers.
    let counted = assert_both_builds_agree(&builder, &int_ids("counted", [1, 2, 3, 4])).await;
    let bodies: Vec<String> = counted
        .iter()
        .map(|document| match document {
            Document::Upsert { body, .. } => format!("{}", sink::to_json(body)),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(
        bodies[..3],
        [
            r#"{"id":1,"kidCount":2}"#,
            r#"{"id":2,"kidCount":0}"#,
            r#"{"id":3,"kidCount":1}"#
        ]
    );
    assert_both_builds_agree(&builder, &int_ids("counted", [3, 1, 1])).await;
}

/// The batched build pairs rows with positions in a hash or merge join, never
/// a nested loop (issue #335). The planner sizes a document at a few bytes,
/// so as an inner join it would loop over the requested keys, rescanning the
/// materialized batch of built documents for each: wide documents spill and
/// are read back once per key. The keys are `bigint`s for an `int` key, as a
/// change read before a type change carries them, so the batch pairs by
/// position. `auto_explain` logs the executed statement's plan.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_batched_build_pairs_positions_without_a_nested_loop() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE plain (id int PRIMARY KEY)",
        "CREATE TABLE notes (id int PRIMARY KEY, item_id int NOT NULL, rank int NOT NULL)",
        "CREATE INDEX ON notes (item_id)",
        "INSERT INTO plain SELECT g FROM generate_series(1, 2000) g",
        "INSERT INTO notes SELECT g, g % 2000 + 1, g % 5 FROM generate_series(1, 100000) g",
        "ANALYZE",
        "ALTER DATABASE postgres SET session_preload_libraries = 'auto_explain'",
        "ALTER DATABASE postgres SET auto_explain.log_min_duration = 0",
        "ALTER DATABASE postgres SET auto_explain.log_format = 'json'",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    let spec = SourceSpec::new(BTreeMap::from([(
        index_name("plain"),
        schema_from(&scoped_schema("plain", "true", "true", "true")),
    )]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();
    for keys in [16_i64, 256] {
        let ids: Vec<DocumentId> = (0..keys)
            .map(|n| DocumentId {
                index: index_name("plain"),
                key: RowKey(vec![(column("id"), GenericValue::BigInt(n * 7 + 1))]),
            })
            .collect();
        let built = builder.build_many(&ids).await.unwrap();
        assert_eq!(built.len(), ids.len());
        assert!(
            built
                .iter()
                .all(|document| matches!(document, Document::Upsert { .. }))
        );
    }

    let log = String::from_utf8(container.stderr_to_vec().await.unwrap()).unwrap();
    let plans: Vec<serde_json::Value> = log
        .split("plan:\n")
        .skip(1)
        .filter_map(|entry| {
            serde_json::Deserializer::from_str(entry)
                .into_iter::<serde_json::Value>()
                .next()
                .and_then(Result::ok)
        })
        .filter(|plan| {
            plan["Query Text"]
                .as_str()
                .is_some_and(|text| text.contains("unnest("))
        })
        .collect();
    assert_eq!(plans.len(), 2, "one plan per batch: {plans:#?}");
    fn nodes<'a>(plan: &'a serde_json::Value, out: &mut Vec<&'a str>) {
        out.extend(plan["Node Type"].as_str());
        for child in plan["Plans"].as_array().into_iter().flatten() {
            nodes(child, out);
        }
    }
    for plan in &plans {
        let mut found = Vec::new();
        nodes(&plan["Plan"], &mut found);
        let joins: Vec<&&str> = found
            .iter()
            .filter(|node| ["Nested Loop", "Hash Join", "Merge Join"].contains(node))
            .collect();
        assert!(
            joins.iter().all(|join| **join != "Nested Loop") && !joins.is_empty(),
            "the pairing join is a hash or merge join: {found:?}"
        );
    }
}

/// A batch pairing rows by key with a stale column-type cache still builds
/// what a single build does (issue #335). The cache learns of a type change
/// from the change stream's `Relation` message; until that arrives the key
/// is read back cast to the old type. `int4` → `numeric(10,2)` reads a row's
/// key back as `2.00`, which equals no `int4` key in Rust, so every row went
/// unclaimed and its id was written as a Delete while the row was live.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_batch_by_key_with_a_stale_type_cache_still_finds_its_rows() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE drift (id int PRIMARY KEY, name text)",
        "INSERT INTO drift VALUES (1, 'a'), (2, 'b'), (3, 'c')",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    let schema = schema_from(
        "
version: 1
table: drift
primary_key: id
fields:
  - keyword: name
    required: false
",
    );
    let spec = SourceSpec::new(BTreeMap::from([(index_name("drift"), schema)]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();
    let before = assert_both_builds_agree(&builder, &int_ids("drift", [1, 2, 3])).await;
    assert!(
        before
            .iter()
            .all(|document| matches!(document, Document::Upsert { .. }))
    );

    sql::query("ALTER TABLE drift ALTER COLUMN id TYPE numeric(10,2)")
        .execute(&pool)
        .await
        .unwrap();
    let after = assert_both_builds_agree(&builder, &int_ids("drift", [2, 3, 4])).await;
    let kinds: Vec<&str> = after
        .iter()
        .map(|document| match document {
            Document::Upsert { .. } => "upsert",
            Document::Delete { .. } => "delete",
            Document::Failed { .. } => "failed",
        })
        .collect();
    assert_eq!(kinds, ["upsert", "upsert", "delete"]);
}

/// Choosing the row a shared key builds reads no column the document does not
/// read (issue #335). A root whose declared key is not its whole primary key
/// orders a key's rows to pick one; ordering by the whole row's text read
/// every column, a megabyte one the document never reads included (64 keys:
/// 0.3 ms on main, 350 ms). Here the view's `big` raises when it is read: both
/// builds must still agree and build the row the read columns order first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn choosing_a_shared_keys_row_reads_no_column_the_document_does_not_read() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE wide (k int, d int, v text, PRIMARY KEY (k, d))",
        "INSERT INTO wide VALUES (1, 2, 'b'), (1, 1, 'a'), (2, 1, 'c')",
        "CREATE FUNCTION boom() RETURNS text LANGUAGE plpgsql STABLE AS \
         $$ BEGIN RAISE EXCEPTION 'read a column the document does not read'; END $$",
        "CREATE VIEW wide_view AS SELECT k, d, v, boom() AS big FROM wide",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    let schema = |table: &str| {
        schema_from(&format!(
            "
version: 1
table: {table}
primary_key: k
fields:
  - keyword: v
    required: false
"
        ))
    };
    let spec = SourceSpec::new(BTreeMap::from([(
        index_name("wide_view"),
        schema("wide_view"),
    )]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();
    for keys in [vec![1, 2, 3], vec![2, 1, 1]] {
        let ids: Vec<DocumentId> = keys
            .iter()
            .map(|key| DocumentId {
                index: index_name("wide_view"),
                key: RowKey(vec![(column("k"), GenericValue::Int(*key))]),
            })
            .collect();
        let built = assert_both_builds_agree(&builder, &ids).await;
        let first = built
            .iter()
            .zip(&keys)
            .find(|(_, key)| **key == 1)
            .map(|(document, _)| format!("{document:?}"))
            .unwrap();
        assert!(first.contains(r#"String("a")"#), "{first}");
    }
}

/// A server that refuses `SET jit = off` still serves the builder (issue
/// #335): Postgres 10 has no `jit` parameter, so the `SET` after connect
/// fails; that is a warning, the connection keeps the server's setting and
/// the pool opens.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_server_that_refuses_the_jit_setting_still_connects() {
    let container = test_postgres::pinned(test_postgres::Pinned::NoJitParameter)
        .start()
        .await
        .unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    let refused = sql::query("SET jit = off").execute(&pool).await;
    assert!(refused.is_err(), "Postgres 10 has no jit parameter");
    sql::query("CREATE TABLE plain (id int PRIMARY KEY)")
        .execute(&pool)
        .await
        .unwrap();
    let spec = SourceSpec::new(BTreeMap::from([(
        index_name("plain"),
        schema_from(
            "version: 1\ntable: plain\nprimary_key: id\nfields:\n  - integer: id\n    required: true\n",
        ),
    )]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec)).await;
    assert!(builder.is_ok(), "{:?}", builder.err());
}

/// A batch's plan is cached however few keys it holds (issue #335). Postgres
/// plans a prepared statement afresh until a generic plan looks no costlier
/// than the custom ones; for a key list it can't size (an array parameter,
/// which it takes for ten elements) a batch of fewer keys always looked
/// cheaper planned afresh, so the live trickle (a lone change commits a batch
/// of one) planned every call. `pg_stat_statements` counts plans and calls.
///
/// A connection plans a statement up to five times before trying a generic
/// plan, and a pool opens connections as scheduling lets it (a connection is
/// returned from a spawned task, so the next query may open another). The
/// builder gets one connection, so the warm-up reaches every statement on it:
/// after a reset the same calls must plan nothing. The old array-parameter
/// form planned every call (601 plans in 600 calls).
///
/// The counts are summed over every matching entry, since how
/// `pg_stat_statements` groups the statements differs by major: up to 17 a
/// statement per size and kind, 18 merges `ARRAY[…]` lists of different
/// lengths into one entry per kind (issue #348).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_small_batch_reuses_its_plan() {
    const CALLS: i32 = 200;
    let container = test_postgres::image()
        .with_cmd([
            "postgres",
            "-c",
            "shared_preload_libraries=pg_stat_statements",
            "-c",
            "pg_stat_statements.track_planning=on",
        ])
        .start()
        .await
        .unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE EXTENSION pg_stat_statements",
        "CREATE TABLE plain (id int PRIMARY KEY)",
        "CREATE TABLE notes (id int PRIMARY KEY, item_id int NOT NULL, rank int NOT NULL)",
        "CREATE INDEX ON notes (item_id)",
        "INSERT INTO plain SELECT g FROM generate_series(1, 1000) g",
        "INSERT INTO notes SELECT g, g % 1000 + 1, g % 5 FROM generate_series(1, 10000) g",
        "ANALYZE",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    let (track_planning,): (String,) = sql::query_as("SHOW pg_stat_statements.track_planning")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(track_planning, "on", "without it every plan count reads 0");
    let spec = SourceSpec::new(BTreeMap::from([(
        index_name("plain"),
        schema_from(&scoped_schema("plain", "true", "true", "true")),
    )]));
    let builder = PgDocumentBuilder::connect_with_max_connections(&url, Arc::new(spec), 1)
        .await
        .unwrap();
    const SIZES: [i32; 3] = [1, 4, 8];
    /// One per size and key kind (`int` and `bigint` ids).
    const STATEMENTS: i64 = 6;
    let run_every_statement = || async {
        for size in SIZES {
            for call in 0..CALLS {
                let first = (call * size) % 900 + 1;
                builder
                    .build_many(&int_ids("plain", first..first + size))
                    .await
                    .unwrap();
                builder
                    .build_many(&bigint_ids("plain", (first..first + size).map(i64::from)))
                    .await
                    .unwrap();
            }
        }
    };
    run_every_statement().await;
    sql::query("SELECT pg_stat_statements_reset()")
        .execute(&pool)
        .await
        .unwrap();
    run_every_statement().await;
    let (plans, calls): (i64, i64) = sql::query_as(
        "SELECT coalesce(sum(plans), 0)::int8, coalesce(sum(calls), 0)::int8 \
         FROM pg_stat_statements \
         WHERE query LIKE '%\"plain\"%' AND query LIKE '%ANY%'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        calls,
        STATEMENTS * i64::from(CALLS),
        "every warmed-up call is counted"
    );
    assert_eq!(plans, 0, "planned {plans} times in {calls} warmed-up calls");
}

/// A root whose keys reach the statement as another type than its key
/// column's, for [`a_batch_whose_keys_are_cast_reads_them_once_per_statement`].
struct CastKeys {
    table: &'static str,
    sql_type: &'static str,
    /// The key of row `g`.
    stored: &'static str,
    /// The key of row `n` as a change carries it.
    key: fn(i64) -> GenericValue,
}

const CAST_KEYS: &[CastKeys] = &[
    CastKeys {
        table: "c_varchar",
        sql_type: "varchar(40)",
        stored: "'key-' || g",
        key: |n| GenericValue::String(format!("key-{n}")),
    },
    CastKeys {
        table: "c_char",
        sql_type: "char(12)",
        stored: "lpad(g::text, 12, 'k')",
        key: |n| GenericValue::String(format!("{n:k>12}")),
    },
    CastKeys {
        table: "c_citext",
        sql_type: "citext",
        stored: "'Key-' || g",
        key: |n| GenericValue::String(format!("Key-{n}")),
    },
    CastKeys {
        table: "c_name",
        sql_type: "name",
        stored: "('key-' || g)::name",
        key: |n| GenericValue::String(format!("key-{n}")),
    },
    // A change read before an `int` key's type change carries `bigint`s.
    CastKeys {
        table: "c_int",
        sql_type: "int",
        stored: "g",
        key: GenericValue::BigInt,
    },
    // A `numeric` the decoder can't hold stays text.
    CastKeys {
        table: "c_numeric",
        sql_type: "numeric",
        stored: "g + 0.25",
        key: |n| GenericValue::String(format!("{n}.25")),
    },
];

/// The plans `auto_explain` logged for statements reading `table` with a
/// key list (an array parameter, or an array constructor), oldest first.
fn logged_plans(log: &str, table: &str) -> Vec<serde_json::Value> {
    let reads = format!("\"{table}\"");
    log.split("plan:\n")
        .skip(1)
        .filter_map(|entry| {
            serde_json::Deserializer::from_str(entry)
                .into_iter::<serde_json::Value>()
                .next()
                .and_then(Result::ok)
        })
        .filter(|plan| {
            plan["Query Text"].as_str().is_some_and(|text| {
                text.contains(&reads) && (text.contains("[]") || text.contains("ARRAY["))
            })
        })
        .collect()
}

/// [`logged_plans`] of the log past byte `from`, read once it holds `least`
/// of them, and where that log ends. The server's log reaches the
/// container's output a moment after a statement returns; after five seconds
/// the plans found so far are returned.
async fn plans_once_logged(
    container: &test_postgres::Container,
    from: usize,
    table: &str,
    least: usize,
) -> (Vec<serde_json::Value>, usize) {
    let mut waited = 0;
    loop {
        let log = String::from_utf8(container.stderr_to_vec().await.unwrap()).unwrap();
        let plans = logged_plans(&log[from..], table);
        if plans.len() >= least || waited == 100 {
            return (plans, log.len());
        }
        waited += 1;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// Whether `plan` filters a scan of `table` by an array it casts: a filter
/// is evaluated for each row the scan reads, the cast with it.
fn casts_an_array_per_row(plan: &serde_json::Value, table: &str) -> bool {
    let mut scans = Vec::new();
    scans_of(plan, table, &mut scans);
    scans.iter().any(|scan| {
        scan["Filter"]
            .as_str()
            .is_some_and(|filter| filter.contains("[]"))
    })
}

/// Whether some node of `plan` searches an index for a whole key list at
/// once (`= ANY (…)` as its index condition).
fn searches_an_index_for_the_list(plan: &serde_json::Value) -> bool {
    plan["Index Cond"]
        .as_str()
        .is_some_and(|condition| condition.contains("= ANY ("))
        || plan["Plans"]
            .as_array()
            .into_iter()
            .flatten()
            .any(searches_an_index_for_the_list)
}

/// Every node of `plan` that scans `table`.
fn scans_of<'a>(plan: &'a serde_json::Value, table: &str, out: &mut Vec<&'a serde_json::Value>) {
    if plan["Relation Name"].as_str() == Some(table) {
        out.push(plan);
    }
    for child in plan["Plans"].as_array().into_iter().flatten() {
        scans_of(child, table, out);
    }
}

/// A batch of sixteen keys or more, bound as another type than the key
/// column's, has Postgres cast its key list once per statement (issue #643).
///
/// The keys are one array parameter cast element by element to the key type.
/// Written straight into the root's `= ANY(…)`, a plan kept for every call
/// that filters a small root row by row casts the array again for each row
/// (a copy of it per row for `text` to `varchar`). Read through a sub-select
/// the array reaches the filter already cast, and a large root is still
/// searched through its key index for the whole list at once. `auto_explain`
/// logs each executed plan; a builder of one connection runs each statement
/// often enough for Postgres to keep its plan.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_batch_whose_keys_are_cast_reads_them_once_per_statement() {
    const SMALL: i64 = 1_000;
    const LARGE: i64 = 20_000;
    const CALLS: usize = 7;
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    run(&pool, "CREATE EXTENSION citext").await;
    let mut indexes = BTreeMap::new();
    for root in CAST_KEYS {
        for (suffix, rows) in [("small", SMALL), ("large", LARGE)] {
            let (table, sql_type, stored) = (
                format!("{}_{suffix}", root.table),
                root.sql_type,
                root.stored,
            );
            run(
                &pool,
                &format!("CREATE TABLE {table} (id {sql_type} PRIMARY KEY, name text NOT NULL)"),
            )
            .await;
            run(
                &pool,
                &format!(
                    "INSERT INTO {table} SELECT {stored}, 'name ' || g \
                     FROM generate_series(1, {rows}) g"
                ),
            )
            .await;
            let schema = format!(
                "
version: 1
table: {table}
primary_key: id
fields:
  - keyword: name
    required: true
"
            );
            indexes.insert(index_name(&table), schema_from(&schema));
        }
    }
    // Before Postgres 17 a root with pages on record within the semi-join's
    // cut takes that form (issue #647), so the small roots are read as
    // tables never vacuumed are, their statistics kept: the joined form is
    // what this test reads.
    for statement in [
        "VACUUM ANALYZE",
        "UPDATE pg_class SET relpages = 0 WHERE relkind = 'r' AND relname LIKE 'c\\_%\\_small'",
        "ALTER DATABASE postgres SET session_preload_libraries = 'auto_explain'",
        "ALTER DATABASE postgres SET auto_explain.log_min_duration = 0",
        "ALTER DATABASE postgres SET auto_explain.log_format = 'json'",
    ] {
        run(&pool, statement).await;
    }
    let spec = Arc::new(SourceSpec::new(indexes));

    let mut read = 0;
    for mode in ["force_generic_plan", "auto"] {
        run(
            &pool,
            &format!("ALTER DATABASE postgres SET plan_cache_mode = '{mode}'"),
        )
        .await;
        let builder = PgDocumentBuilder::connect_with_max_connections(&url, spec.clone(), 1)
            .await
            .unwrap();
        for root in CAST_KEYS {
            for (suffix, rows) in [("small", SMALL), ("large", LARGE)] {
                let table = format!("{}_{suffix}", root.table);
                for keys in [16_i64, 64, 512] {
                    let step = rows / keys;
                    for call in 0..CALLS {
                        let ids: Vec<DocumentId> = (0..keys)
                            .map(|n| DocumentId {
                                index: index_name(&table),
                                key: RowKey(vec![(
                                    column("id"),
                                    (root.key)(n * step + 1 + call as i64 % step),
                                )]),
                            })
                            .collect();
                        let built = builder.build_many(&ids).await.unwrap();
                        assert!(
                            built.len() == ids.len()
                                && built
                                    .iter()
                                    .all(|document| matches!(document, Document::Upsert { .. })),
                            "`{table}`, {keys} keys under {mode}: every id is a row"
                        );
                    }
                    let (plans, end) = plans_once_logged(&container, read, &table, CALLS).await;
                    read = end;
                    assert_eq!(
                        plans.len(),
                        CALLS,
                        "`{table}`, {keys} keys under {mode}: a statement per call"
                    );
                    for plan in &plans {
                        let mut scans = Vec::new();
                        scans_of(&plan["Plan"], &table, &mut scans);
                        assert!(!scans.is_empty(), "the root is read: {plan:#}");
                        assert!(
                            !casts_an_array_per_row(&plan["Plan"], &table),
                            "`{table}`, {keys} keys under {mode}: the key list is cast for \
                             every row of the root: {plan:#}"
                        );
                        assert!(
                            suffix == "small" || searches_an_index_for_the_list(&plan["Plan"]),
                            "`{table}`, {keys} keys under {mode}: the large root's key index \
                             is searched for the whole list: {plan:#}"
                        );
                    }
                }
            }
        }
    }
}

/// A root of a few pages keyed by its whole primary key, one column.
struct SmallRoot {
    table: &'static str,
    sql_type: &'static str,
    /// The SQL expression of row `g`'s key.
    stored: &'static str,
    /// The key of row `n` as a change carries it.
    key: fn(i64) -> GenericValue,
}

const SMALL_ROOTS: &[SmallRoot] = &[
    SmallRoot {
        table: "s_varchar",
        sql_type: "varchar(40)",
        stored: "'key-' || g",
        key: |n| GenericValue::String(format!("key-{n}")),
    },
    SmallRoot {
        table: "s_uuid",
        sql_type: "uuid",
        stored: "('00000000-0000-4000-8000-' || lpad(g::text, 12, '0'))::uuid",
        key: |n| GenericValue::String(format!("00000000-0000-4000-8000-{n:012}")),
    },
    SmallRoot {
        table: "s_citext",
        sql_type: "citext",
        stored: "'Key-' || g",
        key: |n| GenericValue::String(format!("Key-{n}")),
    },
    SmallRoot {
        table: "s_int",
        sql_type: "int",
        stored: "g",
        key: |n| GenericValue::Int(i32::try_from(n).unwrap()),
    },
];

/// Whether some node of `plan` is a hash join.
fn joins_by_hash(plan: &serde_json::Value) -> bool {
    plan["Node Type"]
        .as_str()
        .is_some_and(|node| node.starts_with("Hash") && node.ends_with("Join"))
        || plan["Plans"]
            .as_array()
            .into_iter()
            .flatten()
            .any(joins_by_hash)
}

/// The pages `pg_class` records for `table`.
async fn pages_on_record(pool: &Pool, table: &str) -> i32 {
    sql::query_scalar(format!(
        "SELECT relpages FROM pg_class WHERE oid = '{table}'::regclass"
    ))
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Whether the server is one whose batches are semi-joined on a root of a
/// few pages: before Postgres 17, which reads such a root by its key index.
async fn scans_small_roots(pool: &Pool) -> bool {
    let version: i32 = sql::query_scalar("SELECT current_setting('server_version_num')::int4")
        .fetch_one(pool)
        .await
        .unwrap();
    version < 170_000
}

/// How often statements reading `table` whose text holds `part` were called.
async fn calls_holding(pool: &Pool, table: &str, part: &str) -> i64 {
    sql::query_scalar(format!(
        "SELECT coalesce(sum(calls), 0)::int8 FROM pg_stat_statements \
         WHERE query LIKE '%\"{table}\"%' AND query LIKE '%{part}%'"
    ))
    .fetch_one(pool)
    .await
    .unwrap()
}

/// A batch of sixteen keys or more on a root of a few pages reads the root
/// once and hashes its keys once (issue #647).
///
/// Postgres 14 to 16 read a root that small in full. With the key list as
/// the scan's filter, a kept plan searches the list key by key for every
/// row. Semi-joined to its keys unnested, the root is scanned once with no
/// key list in its filter and joined by hash to the keys, under `auto` and
/// under a plan kept from the first call, and the plan is kept. A batch of
/// fewer keys keeps `= ANY(…)`, and so does every batch from Postgres 17,
/// which reads such a root by its key index. `auto_explain` logs each
/// executed plan with its loops, timing off; `pg_stat_statements` counts
/// plans and calls; a builder of one connection runs every call on the
/// session that holds the plan.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_batch_on_a_root_of_a_few_pages_scans_it_once_and_hashes_its_keys() {
    const ROWS: i64 = 1_000;
    const CALLS: usize = 20;
    let container = test_postgres::image()
        .with_cmd([
            "postgres",
            "-c",
            "shared_preload_libraries=pg_stat_statements",
            "-c",
            "pg_stat_statements.track_planning=on",
        ])
        .start()
        .await
        .unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    run(&pool, "CREATE EXTENSION citext").await;
    run(&pool, "CREATE EXTENSION pg_stat_statements").await;
    let mut indexes = BTreeMap::new();
    for root in SMALL_ROOTS {
        let (table, sql_type, stored) = (root.table, root.sql_type, root.stored);
        run(
            &pool,
            &format!("CREATE TABLE {table} (id {sql_type} PRIMARY KEY, name text NOT NULL)"),
        )
        .await;
        run(
            &pool,
            &format!(
                "INSERT INTO {table} SELECT {stored}, 'name ' || g \
                 FROM generate_series(1, {ROWS}) g"
            ),
        )
        .await;
        let schema = format!(
            "
version: 1
table: {table}
primary_key: id
fields:
  - keyword: name
    required: true
"
        );
        indexes.insert(index_name(table), schema_from(&schema));
    }
    for statement in [
        "VACUUM ANALYZE",
        "ALTER DATABASE postgres SET session_preload_libraries = 'auto_explain'",
        "ALTER DATABASE postgres SET auto_explain.log_min_duration = 0",
        "ALTER DATABASE postgres SET auto_explain.log_format = 'json'",
        "ALTER DATABASE postgres SET auto_explain.log_analyze = on",
        "ALTER DATABASE postgres SET auto_explain.log_timing = off",
    ] {
        run(&pool, statement).await;
    }
    for root in SMALL_ROOTS {
        let pages = pages_on_record(&pool, root.table).await;
        assert!(
            (1..=16).contains(&pages),
            "`{}` holds {pages} pages: not a root of a few pages",
            root.table
        );
    }
    let spec = Arc::new(SourceSpec::new(indexes));
    let semi_joined = scans_small_roots(&pool).await;

    let mut read = 0;
    for mode in ["force_generic_plan", "auto"] {
        run(
            &pool,
            &format!("ALTER DATABASE postgres SET plan_cache_mode = '{mode}'"),
        )
        .await;
        let builder = PgDocumentBuilder::connect_with_max_connections(&url, spec.clone(), 1)
            .await
            .unwrap();
        for root in SMALL_ROOTS {
            let table = root.table;
            for keys in [10_i64, 16, 64] {
                run(&pool, "SELECT pg_stat_statements_reset()").await;
                let step = ROWS / keys;
                for call in 0..CALLS {
                    let ids: Vec<DocumentId> = (0..keys)
                        .map(|n| DocumentId {
                            index: index_name(table),
                            key: RowKey(vec![(
                                column("id"),
                                (root.key)(n * step + 1 + call as i64 % step),
                            )]),
                        })
                        .collect();
                    let built = builder.build_many(&ids).await.unwrap();
                    assert!(
                        built.len() == ids.len()
                            && built
                                .iter()
                                .all(|document| matches!(document, Document::Upsert { .. })),
                        "`{table}`, {keys} keys under {mode}: every id is a row"
                    );
                }
                let (plans, end) = plans_once_logged(&container, read, table, CALLS).await;
                read = end;
                assert_eq!(
                    plans.len(),
                    CALLS,
                    "`{table}`, {keys} keys under {mode}: a statement per call"
                );
                if !semi_joined || keys < 16 {
                    assert_eq!(
                        calls_holding(&pool, table, "flusso_member").await,
                        0,
                        "`{table}`, {keys} keys under {mode}: the batch keeps `= ANY`"
                    );
                    assert_eq!(
                        calls_holding(&pool, table, "= ANY(").await,
                        CALLS as i64,
                        "`{table}`, {keys} keys under {mode}: one statement a batch"
                    );
                    continue;
                }
                for plan in &plans {
                    let mut scans = Vec::new();
                    scans_of(&plan["Plan"], table, &mut scans);
                    let [scan] = scans.as_slice() else {
                        panic!(
                            "`{table}`, {keys} keys under {mode}: one scan of the root: {plan:#}"
                        );
                    };
                    assert_eq!(
                        scan["Actual Loops"].as_u64(),
                        Some(1),
                        "`{table}`, {keys} keys under {mode}: the root is scanned once: {plan:#}"
                    );
                    assert!(
                        scan["Filter"].is_null(),
                        "`{table}`, {keys} keys under {mode}: every row of the root is \
                         compared with the key list: {plan:#}"
                    );
                    assert!(
                        joins_by_hash(&plan["Plan"]),
                        "`{table}`, {keys} keys under {mode}: the keys are hashed: {plan:#}"
                    );
                }
                let (planned, called): (i64, i64) = sql::query_as(format!(
                    "SELECT coalesce(sum(plans), 0)::int8, coalesce(sum(calls), 0)::int8 \
                     FROM pg_stat_statements \
                     WHERE query LIKE '%\"{table}\"%' AND query LIKE '%flusso_member%'"
                ))
                .fetch_one(&pool)
                .await
                .unwrap();
                assert_eq!(
                    called, CALLS as i64,
                    "`{table}`, {keys} keys under {mode}: one semi-joined statement a batch"
                );
                assert!(
                    planned * 2 <= called,
                    "`{table}`, {keys} keys under {mode}: planned {planned} times in \
                     {called} calls"
                );
            }
        }
    }
}

/// A root that outgrows a few pages is read through its key index again once
/// its size is read again (issue #647): the semi-join is for a root Postgres
/// scans in full, and on a larger one it is an index probe per key. A builder
/// keeps a root's size for an interval; here one handle of the builder never
/// reads it again and another always does, both over one cache. From
/// Postgres 17 no batch is semi-joined, whatever the root's size.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_root_grown_past_a_few_pages_is_joined_once_its_size_is_read_again() {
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
        "CREATE TABLE growing (id varchar(40) PRIMARY KEY, name text NOT NULL)",
        "INSERT INTO growing SELECT 'key-' || g, 'name ' || g FROM generate_series(1, 500) g",
        "CREATE TABLE unsized (id varchar(40) PRIMARY KEY, name text NOT NULL)",
        "INSERT INTO unsized SELECT 'key-' || g, 'name ' || g FROM generate_series(1, 500) g",
        "VACUUM ANALYZE growing",
    ] {
        run(&pool, statement).await;
    }
    assert!((1..=16).contains(&pages_on_record(&pool, "growing").await));
    assert_eq!(pages_on_record(&pool, "unsized").await, 0);
    let schema = |table: &str| {
        schema_from(&format!(
            "
version: 1
table: {table}
primary_key: id
fields:
  - keyword: name
    required: true
"
        ))
    };
    let spec = SourceSpec::new(BTreeMap::from([
        (index_name("growing"), schema("growing")),
        (index_name("unsized"), schema("unsized")),
    ]));
    let keeping = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap()
        .with_root_size_refresh(std::time::Duration::from_secs(86_400));
    let rereading = keeping
        .clone()
        .with_root_size_refresh(std::time::Duration::ZERO);
    let ids = |table: &str, keys: i64| -> Vec<DocumentId> {
        (1..=keys)
            .map(|n| DocumentId {
                index: index_name(table),
                key: RowKey(vec![(
                    column("id"),
                    GenericValue::String(format!("key-{}", n * 7)),
                )]),
            })
            .collect()
    };
    // Each step builds two batches of sixteen keys or more and counts the
    // statements of each form.
    let forms = |builder: &PgDocumentBuilder, table: &'static str| {
        let (builder, pool, ids) = (builder.clone(), pool.clone(), &ids);
        async move {
            run(&pool, "SELECT pg_stat_statements_reset()").await;
            for keys in [16, 40] {
                assert_both_builds_agree(&builder, &ids(table, keys)).await;
            }
            (
                calls_holding(&pool, table, "flusso_member").await,
                calls_holding(&pool, table, "= ANY(").await,
            )
        }
    };

    let while_small = if scans_small_roots(&pool).await {
        (2, 0)
    } else {
        (0, 2)
    };
    assert_eq!(
        forms(&keeping, "growing").await,
        while_small,
        "a root of a few pages is semi-joined before Postgres 17"
    );
    assert_eq!(
        forms(&keeping, "unsized").await,
        (0, 2),
        "a root with no pages on record keeps `= ANY`"
    );

    for statement in [
        "INSERT INTO growing SELECT 'key-' || g, 'name ' || g \
         FROM generate_series(501, 20000) g",
        "VACUUM ANALYZE growing",
    ] {
        run(&pool, statement).await;
    }
    assert!(pages_on_record(&pool, "growing").await > 16);
    assert_eq!(
        forms(&keeping, "growing").await,
        while_small,
        "the size read before still decides within its interval"
    );
    assert_eq!(
        forms(&rereading, "growing").await,
        (0, 2),
        "read again, the root is past the cut"
    );
    assert_eq!(
        forms(&keeping, "growing").await,
        (0, 2),
        "every handle of the builder shares the size read again"
    );
}

/// A semi-joined batch keeps a root's soft-delete marker and filters: on a
/// root of a few pages, ids of live rows, soft-deleted rows, rows the filter
/// leaves out and rows that don't exist build as each builds alone, paired
/// by key and by position, on both sides of the sixteen keys from which a
/// batch is semi-joined before Postgres 17.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_semi_joined_batch_keeps_the_roots_soft_delete_and_filters() {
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
        "CREATE TABLE things (id int PRIMARY KEY, name text NOT NULL, \
         deleted boolean NOT NULL, tier text NOT NULL)",
        "INSERT INTO things SELECT g, 'name ' || g, g % 5 = 0, \
         CASE WHEN g % 3 = 0 THEN 'hidden' ELSE 'shown' END \
         FROM generate_series(1, 600) g",
        "VACUUM ANALYZE",
    ] {
        run(&pool, statement).await;
    }
    assert!((1..=16).contains(&pages_on_record(&pool, "things").await));
    let schema = schema_from(
        "
version: 1
table: things
primary_key: id
soft_delete:
  column: deleted
filters:
  - { column: tier, op: eq, value: shown }
  - { raw: 'name <> id::text' }
fields:
  - keyword: name
    required: true
",
    );
    let spec = SourceSpec::new(BTreeMap::from([(index_name("things"), schema)]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();

    const SIZES: [i32; 6] = [1, 2, 10, 12, 13, 40];
    for keys in SIZES {
        // Rows 1.., then ids past the table's last row.
        let rows = (1..=keys).map(|n| n * 13).chain(601..=603);
        let by_key = assert_both_builds_agree(&builder, &int_ids("things", rows.clone())).await;
        let by_position =
            assert_both_builds_agree(&builder, &bigint_ids("things", rows.map(i64::from))).await;
        let kept = |documents: &[Document]| -> Vec<bool> {
            documents
                .iter()
                .map(|document| matches!(document, Document::Upsert { .. }))
                .collect()
        };
        assert_eq!(kept(&by_key), kept(&by_position), "{keys} keys");
        let upserts = by_key
            .iter()
            .filter(|document| matches!(document, Document::Upsert { .. }))
            .count();
        assert!(
            keys < 10 || (1..by_key.len() - 3).contains(&upserts),
            "{keys} keys: some rows are kept and some are not: {by_key:?}"
        );
    }
    // Each size is two batches of three ids more: 13 and 40 are sixteen ids
    // or more.
    let semi_joined = if scans_small_roots(&pool).await { 4 } else { 0 };
    assert_eq!(
        calls_holding(&pool, "things", "flusso_member").await,
        semi_joined,
        "batches of sixteen ids or more are semi-joined before Postgres 17"
    );
    assert_eq!(
        calls_holding(&pool, "things", "= ANY(").await,
        2 * SIZES.len() as i64 - semi_joined
    );
}

/// A hop's keys bound as another type than the one they are cast to are read
/// once per lookup, as a batch's are (issue #643): a `varchar` link's values
/// are text. The parents of 64 links are looked up in one statement on a
/// table small enough for Postgres to scan; a kept plan must not cast the
/// list for each row it filters.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_hop_whose_keys_are_cast_reads_them_once_per_lookup() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE groups (id int PRIMARY KEY)",
        "CREATE TABLE parents (id varchar(40) PRIMARY KEY, grp int NOT NULL)",
        "CREATE TABLE fars (id int PRIMARY KEY)",
        "CREATE TABLE links (parent varchar(40), far int, PRIMARY KEY (parent, far))",
        "INSERT INTO groups SELECT g FROM generate_series(1, 8) g",
        "INSERT INTO fars VALUES (1)",
        "INSERT INTO parents SELECT 'key-' || g, g % 8 + 1 FROM generate_series(1, 1000) g",
        "INSERT INTO links SELECT 'key-' || g * 15, 1 FROM generate_series(1, 64) g",
        "VACUUM ANALYZE",
        "ALTER DATABASE postgres SET session_preload_libraries = 'auto_explain'",
        "ALTER DATABASE postgres SET auto_explain.log_min_duration = 0",
        "ALTER DATABASE postgres SET auto_explain.log_format = 'json'",
        "ALTER DATABASE postgres SET plan_cache_mode = 'force_generic_plan'",
    ] {
        run(&pool, statement).await;
    }
    let schema = schema_from(
        "
version: 1
table: groups
primary_key: id
fields:
  - integer: id
    required: true
  - has_many: parents
    table: parents
    foreign_key: grp
    primary_key: id
    fields:
      - many_to_many: fars
        table: fars
        through:
          table: links
          left_key: parent
          right_key: far
        primary_key: id
        fields:
          - integer: id
            required: false
",
    );
    let spec = SourceSpec::new(BTreeMap::from([(index_name("groups"), schema)]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();
    let resolved = builder
        .resolve(
            &table("fars"),
            &RowKey(vec![(column("id"), GenericValue::Int(1))]),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        sorted(resolved),
        ids_of("groups", &[1, 2, 3, 4, 5, 6, 7, 8])
    );

    let (plans, _) = plans_once_logged(&container, 0, "parents", 1).await;
    assert_eq!(
        plans.len(),
        1,
        "the parents are looked up together: {plans:#?}"
    );
    for plan in &plans {
        assert!(
            !casts_an_array_per_row(&plan["Plan"], "parents"),
            "the key list is cast for every row of the table: {plan:#}"
        );
    }
}

/// A batch over a key column changed from `text` to `name`, the cache still
/// stale, succeeds on its first try (issue #335). The statement prepared under
/// `text` now compares under `name`'s collation, and Postgres refuses to run
/// a cached plan whose result type changed; the connection prepares it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_batch_survives_its_key_column_changing_from_text_to_name() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    batch_survives_its_key_changing_from_text_to_name(&url, &url).await;
}

/// PgBouncer in transaction mode answers a statement prepared again under a
/// text it knows with the plan it kept, so the connection's second try is
/// refused too: the batch forgets its types and runs again as another
/// statement.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_batch_survives_its_key_column_changing_behind_a_transaction_pooler() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let address = container.get_bridge_ip_address().await.unwrap();
    let pooler = GenericImage::new("edoburu/pgbouncer", "v1.26.1-p0")
        .with_exposed_port(5432.tcp())
        .with_env_var("DB_HOST", address.to_string())
        .with_env_var("DB_PORT", "5432")
        .with_env_var("DB_USER", "postgres")
        .with_env_var("DB_PASSWORD", "postgres")
        .with_env_var("AUTH_TYPE", "scram-sha-256")
        .with_env_var("POOL_MODE", "transaction")
        .start()
        .await
        .unwrap();
    let port = pooler.get_host_port_ipv4(5432.tcp()).await.unwrap();
    let pooled = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while PoolOptions::new().connect(&pooled).await.is_err() {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("PgBouncer accepts a connection");
    batch_survives_its_key_changing_from_text_to_name(&url, &pooled).await;
}

/// The table's key changes over `url`, the builder reads over `builder_url`.
async fn batch_survives_its_key_changing_from_text_to_name(url: &str, builder_url: &str) {
    let pool = PoolOptions::new().connect(url).await.unwrap();
    for statement in [
        "CREATE TABLE named (id text PRIMARY KEY, label text)",
        "INSERT INTO named VALUES ('a', 'first'), ('b', 'second')",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    let spec = SourceSpec::new(BTreeMap::from([(
        index_name("named"),
        schema_from(
            "version: 1\ntable: named\nprimary_key: id\nfields:\n  - keyword: label\n    required: false\n",
        ),
    )]));
    let builder = PgDocumentBuilder::connect(builder_url, Arc::new(spec))
        .await
        .unwrap();
    let ids = |keys: &[&str]| -> Vec<DocumentId> {
        keys.iter()
            .map(|key| DocumentId {
                index: index_name("named"),
                key: RowKey(vec![(
                    column("id"),
                    GenericValue::String((*key).to_owned()),
                )]),
            })
            .collect()
    };
    for _ in 0..10 {
        builder.build_many(&ids(&["a", "b"])).await.unwrap();
        builder.build(&ids(&["a"])[0]).await.unwrap();
    }
    sql::query("ALTER TABLE named ALTER COLUMN id TYPE name")
        .execute(&pool)
        .await
        .unwrap();
    // The same number of keys as before, so the same statement text, which
    // the pooled connection has prepared under `text`.
    let built = builder.build_many(&ids(&["b", "c"])).await;
    let built = built.unwrap_or_else(|error| panic!("the batch failed: {error}"));
    let kinds: Vec<bool> = built
        .iter()
        .map(|document| matches!(document, Document::Upsert { .. }))
        .collect();
    assert_eq!(kinds, [true, false]);
}

/// The two scopes of a change's resolution are its single resolution, cut
/// by index (issue #547): `Roots` answers exactly for the indexes whose root
/// table changed, `Rest` for every other index, neither names a document
/// twice, and together they are what `resolve` answers. Every table of a
/// store whose tables are roots of some indexes and relations of others
/// (one table the root of two, a self-referencing `has_many`, a junction, a
/// two-level nesting, an aggregate reaching a table through a `via` hop, a
/// partitioned root), with every shape of row images: none, an old row
/// that named another parent, an update of a column no document reads, an
/// update of a read column, a key with a null.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn the_two_scopes_of_a_resolve_are_the_whole_resolve() {
    use source::document::ResolveScope;

    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE teams (id bigint PRIMARY KEY, name text, motto text)",
        "CREATE TABLE users (id bigint PRIMARY KEY, email text, last_seen bigint, team_id bigint)",
        "CREATE TABLE orders (id bigint PRIMARY KEY, user_id bigint, total bigint, note text)",
        "CREATE TABLE items (id bigint PRIMARY KEY, order_id bigint, parent_id bigint, sku text, \
         shelf text)",
        "CREATE TABLE tags (id bigint PRIMARY KEY, label text, colour text) PARTITION BY HASH (id)",
        "CREATE TABLE tags_0 PARTITION OF tags FOR VALUES WITH (MODULUS 2, REMAINDER 0)",
        "CREATE TABLE tags_1 PARTITION OF tags FOR VALUES WITH (MODULUS 2, REMAINDER 1)",
        "CREATE TABLE user_tags (user_id bigint, tag_id bigint, PRIMARY KEY (user_id, tag_id))",
        "INSERT INTO teams VALUES (1, 'red', 'a'), (2, 'blue', 'b')",
        "INSERT INTO users VALUES (1, 'a@x.io', 0, 1), (2, 'b@x.io', 0, 1), (3, 'c@x.io', 0, 2), \
         (4, 'd@x.io', 0, NULL)",
        "INSERT INTO orders VALUES (1, 1, 10, 'n'), (2, 1, 20, 'n'), (3, 2, 30, 'n'), \
         (4, NULL, 40, 'n')",
        "INSERT INTO items VALUES (1, 1, NULL, 's1', 'x'), (2, 1, 1, 's2', 'x'), \
         (3, 2, 2, 's3', 'x'), (4, 3, NULL, 's4', 'x')",
        "INSERT INTO tags VALUES (1, 'new', 'r'), (2, 'vip', 'g')",
        "INSERT INTO user_tags VALUES (1, 1), (1, 2), (2, 1), (3, 2)",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }

    let users = "
version: 1
table: users
primary_key: id
fields:
  - keyword: email
    required: false
  - belongs_to: team
    table: teams
    column: team_id
    primary_key: id
    fields:
      - keyword: name
        required: false
  - has_many: orders
    table: orders
    foreign_key: user_id
    primary_key: id
    fields:
      - long: total
        required: false
      - has_many: items
        table: items
        foreign_key: order_id
        primary_key: id
        fields:
          - keyword: sku
            required: false
  - many_to_many: tags
    table: tags
    through:
      table: user_tags
      left_key: user_id
      right_key: tag_id
    primary_key: id
    fields:
      - keyword: label
        required: false
  - count: orderCount
    table: orders
    foreign_key: user_id
";
    let people = "
version: 1
table: users
primary_key: id
fields:
  - keyword: email
    required: false
";
    let orders = "
version: 1
table: orders
primary_key: id
fields:
  - long: total
    required: false
  - belongs_to: user
    table: users
    column: user_id
    primary_key: id
    fields:
      - keyword: email
        required: false
  - has_many: items
    table: items
    foreign_key: order_id
    primary_key: id
    fields:
      - keyword: sku
        required: false
";
    let items = "
version: 1
table: items
primary_key: id
fields:
  - keyword: sku
    required: false
  - has_many: children
    table: items
    foreign_key: parent_id
    primary_key: id
    fields:
      - keyword: sku
        required: false
  - belongs_to: order
    table: orders
    column: order_id
    primary_key: id
    fields:
      - long: total
        required: false
";
    let teams = "
version: 1
table: teams
primary_key: id
fields:
  - keyword: name
    required: false
  - has_many: members
    table: users
    foreign_key: team_id
    primary_key: id
    fields:
      - keyword: email
        required: false
  - count: memberOrders
    table: orders
    foreign_key: user_id
    via:
      - table: users
        foreign_key: team_id
";
    let tags = "
version: 1
table: tags
primary_key: id
fields:
  - keyword: label
    required: false
  - many_to_many: users
    table: users
    through:
      table: user_tags
      left_key: tag_id
      right_key: user_id
    primary_key: id
    fields:
      - keyword: email
        required: false
";
    let roots: BTreeMap<IndexName, TableName> = [
        ("users", "users"),
        ("people", "users"),
        ("orders", "orders"),
        ("items", "items"),
        ("teams", "teams"),
        ("tags", "tags"),
    ]
    .into_iter()
    .map(|(index, root)| (index_name(index), table(root)))
    .collect();
    let spec = SourceSpec::new(BTreeMap::from([
        (index_name("users"), schema_from(users)),
        (index_name("people"), schema_from(people)),
        (index_name("orders"), schema_from(orders)),
        (index_name("items"), schema_from(items)),
        (index_name("teams"), schema_from(teams)),
        (index_name("tags"), schema_from(tags)),
    ]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();
    assert_eq!(
        builder
            .root_tables()
            .into_iter()
            .collect::<BTreeMap<_, _>>(),
        roots
    );

    let big = GenericValue::BigInt;
    let text = |value: &str| GenericValue::String(value.into());
    let row = |cells: &[(&str, GenericValue)]| {
        RowImage(
            cells
                .iter()
                .map(|(name, value)| (column(name), value.clone()))
                .collect(),
        )
    };
    // Per table: its rows' keys, and for row 1 the old row that named
    // another parent, the row as stored, the row with an unread column
    // changed and with a read column changed.
    let single = |id: i64| RowKey(vec![(column("id"), big(id))]);
    let null = || RowKey(vec![(column("id"), GenericValue::Null)]);
    let pair = |user: i64, tag: i64| {
        RowKey(vec![
            (column("user_id"), big(user)),
            (column("tag_id"), big(tag)),
        ])
    };
    type Images = Vec<(Option<RowImage>, Option<RowImage>)>;
    let shapes = |stored: RowImage, moved: RowImage, unread: RowImage, read: RowImage| -> Images {
        vec![
            (None, None),
            (Some(moved.clone()), None),
            (Some(moved), Some(stored.clone())),
            (Some(stored.clone()), Some(unread)),
            (Some(stored.clone()), Some(read)),
            (None, Some(stored)),
        ]
    };
    let cases: Vec<(&str, Vec<RowKey>, Images)> = vec![
        (
            "teams",
            vec![single(1), single(2), single(9), null()],
            shapes(
                row(&[("id", big(1)), ("name", text("red")), ("motto", text("a"))]),
                row(&[("id", big(1)), ("name", text("red")), ("motto", text("a"))]),
                row(&[("id", big(1)), ("name", text("red")), ("motto", text("z"))]),
                row(&[("id", big(1)), ("name", text("ruby")), ("motto", text("a"))]),
            ),
        ),
        (
            "users",
            vec![
                single(1),
                single(2),
                single(3),
                single(4),
                single(9),
                null(),
            ],
            {
                let user = |email: &str, seen: i64, team: i64| {
                    row(&[
                        ("id", big(1)),
                        ("email", text(email)),
                        ("last_seen", big(seen)),
                        ("team_id", big(team)),
                    ])
                };
                shapes(
                    user("a@x.io", 0, 1),
                    user("a@x.io", 0, 2),
                    user("a@x.io", 7, 1),
                    user("z@x.io", 0, 1),
                )
            },
        ),
        (
            "orders",
            vec![
                single(1),
                single(2),
                single(3),
                single(4),
                single(9),
                null(),
            ],
            {
                let order = |user: i64, total: i64, note: &str| {
                    row(&[
                        ("id", big(1)),
                        ("user_id", big(user)),
                        ("total", big(total)),
                        ("note", text(note)),
                    ])
                };
                shapes(
                    order(1, 10, "n"),
                    order(3, 10, "n"),
                    order(1, 10, "m"),
                    order(1, 11, "n"),
                )
            },
        ),
        (
            "items",
            vec![
                single(1),
                single(2),
                single(3),
                single(4),
                single(9),
                null(),
            ],
            {
                let item = |order: i64, parent: GenericValue, sku: &str, shelf: &str| {
                    row(&[
                        ("id", big(2)),
                        ("order_id", big(order)),
                        ("parent_id", parent),
                        ("sku", text(sku)),
                        ("shelf", text(shelf)),
                    ])
                };
                shapes(
                    item(1, big(1), "s2", "x"),
                    item(3, big(4), "s2", "x"),
                    item(1, big(1), "s2", "y"),
                    item(1, big(1), "s9", "x"),
                )
            },
        ),
        (
            "tags",
            vec![single(1), single(2), single(9), null()],
            shapes(
                row(&[
                    ("id", big(1)),
                    ("label", text("new")),
                    ("colour", text("r")),
                ]),
                row(&[
                    ("id", big(1)),
                    ("label", text("new")),
                    ("colour", text("r")),
                ]),
                row(&[
                    ("id", big(1)),
                    ("label", text("new")),
                    ("colour", text("b")),
                ]),
                row(&[
                    ("id", big(1)),
                    ("label", text("old")),
                    ("colour", text("r")),
                ]),
            ),
        ),
        (
            "user_tags",
            vec![pair(1, 1), pair(1, 2), pair(3, 2), pair(4, 1), pair(9, 9)],
            {
                let link =
                    |user: i64, tag: i64| row(&[("user_id", big(user)), ("tag_id", big(tag))]);
                shapes(link(1, 1), link(2, 2), link(1, 1), link(1, 1))
            },
        ),
        // A table no index reads.
        ("audit", vec![single(1)], vec![(None, None)]),
    ];

    let sorted = |mut ids: Vec<DocumentId>| {
        ids.sort_by_key(|id| format!("{}/{:?}", id.index, id.key));
        ids
    };
    let mut compared = 0;
    let mut both_scopes = 0;
    for (name, keys, images) in &cases {
        let changed = table(name);
        for key in keys {
            for (before, after) in images {
                let case = format!("{name} {key:?} before {before:?} after {after:?}");
                let whole = builder
                    .resolve(&changed, key, before.as_ref(), after.as_ref())
                    .await
                    .unwrap();
                let mut parts = Vec::new();
                for scope in [ResolveScope::Roots, ResolveScope::Rest] {
                    let part = builder
                        .resolve_scope(scope, &changed, key, before.as_ref(), after.as_ref())
                        .await
                        .unwrap();
                    for id in &part {
                        let own = roots.get(&id.index) == Some(&changed);
                        assert_eq!(
                            own,
                            scope == ResolveScope::Roots,
                            "{case}: {scope:?} named {id:?}"
                        );
                    }
                    parts.push(part);
                }
                both_scopes += usize::from(parts.iter().all(|part| !part.is_empty()));
                let union = sorted(parts.concat());
                let mut distinct = union.clone();
                distinct.dedup();
                assert_eq!(
                    distinct.len(),
                    union.len(),
                    "{case}: a document named twice"
                );
                assert_eq!(union, sorted(whole), "{case}");
                compared += 1;
            }
        }
    }
    assert!(compared > 150, "only {compared} changes compared");
    assert!(
        both_scopes > 30,
        "only {both_scopes} changes had documents in both scopes"
    );
}

/// A row holding JSON nested past what flusso reads fails its own document,
/// naming the field, and no other: in a single build and in a batch of either
/// form, beside rows that build.
// Regression: #600.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_row_holding_json_flusso_cannot_read_fails_its_own_document_alone() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE things (id int PRIMARY KEY, doc jsonb)",
        "CREATE TABLE parts (id int PRIMARY KEY, thing_id int, payload jsonb)",
        "INSERT INTO things SELECT g, '{\"a\": [1]}' FROM generate_series(1, 40) g",
        "INSERT INTO parts SELECT g, g, '{}' FROM generate_series(1, 40) g",
        "UPDATE things SET doc = (repeat('[', 200) || repeat(']', 200))::jsonb WHERE id = 2",
        "INSERT INTO parts VALUES (102, 4, (repeat('[', 200) || repeat(']', 200))::jsonb)",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    let schema = schema_from(
        "
version: 1
table: things
primary_key: id
fields:
  - object: inner
    fields:
      - json: doc
        required: false
  - has_many: parts
    table: parts
    foreign_key: thing_id
    primary_key: id
    order_by: [{ column: id }]
    fields:
      - json: payload
        required: false
",
    );
    let spec = SourceSpec::new(BTreeMap::from([(index_name("things"), schema)]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();

    for ids in [int_ids("things", 1..=40), bigint_ids("things", 1..=40)] {
        let built = assert_both_builds_agree(&builder, &ids).await;
        let failed: Vec<(&DocumentId, &str)> = built
            .iter()
            .filter_map(|document| match document {
                Document::Failed { id, failure } => Some((id, failure.field.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            failed,
            [(&ids[1], "inner.doc"), (&ids[3], "parts[1].payload")],
            "{built:?}"
        );
        let upserts = built
            .iter()
            .filter(|document| matches!(document, Document::Upsert { .. }))
            .count();
        assert_eq!(upserts, 38, "{built:?}");
    }

    match builder.document_by_id(&index_name("things"), "2").await {
        Ok(Some(Err(failure))) => assert_eq!(failure.field, "inner.doc"),
        other => panic!("expected the build failure, got {other:?}"),
    }
}

/// A database of `statements`, and a builder of the index `things` over it.
async fn things(
    statements: &[&str],
    schema: &str,
) -> (test_postgres::Container, Pool, PgDocumentBuilder) {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in statements {
        run(&pool, statement).await;
    }
    let spec = SourceSpec::new(BTreeMap::from([(
        index_name("things"),
        schema_from(schema),
    )]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();
    (container, pool, builder)
}

async fn run(pool: &Pool, statement: &str) {
    sql::query(statement.to_owned())
        .execute(pool)
        .await
        .unwrap();
}

/// The text a built document holds for `field`.
fn text_of(document: &Document, field: &str) -> Option<String> {
    let Document::Upsert {
        body: GenericValue::Map(body),
        ..
    } = document
    else {
        panic!("expected an upsert, got {document:?}");
    };
    match body.get(field).unwrap() {
        GenericValue::Null => None,
        GenericValue::BigDecimal(number) => Some(number.as_str().to_owned()),
        other => panic!("expected a decimal, got {other:?}"),
    }
}

/// A `things` schema with one `decimal` aggregate of `lines` per entry, named
/// `f0`, `f1`, ….
fn aggregates_schema(aggregates: &[(&str, String)]) -> String {
    let mut schema = "version: 1\ntable: things\nprimary_key: id\nfields:\n".to_owned();
    for (index, (op, column)) in aggregates.iter().enumerate() {
        schema.push_str(&format!(
            "  - {op}: f{index}\n    table: lines\n    foreign_key: thing_id\n    \
             column: \"{column}\"\n"
        ));
        if *op != "avg" {
            schema.push_str("    value_type: decimal\n");
        }
    }
    schema
}

/// An aggregate over integers past their type is its true value.
// Regression: #606.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn an_integer_overflow_in_an_aggregate_is_indexed_as_its_true_value() {
    let aggregates = [
        ("sum", "a * b".to_owned()),
        ("min", "a * b / 7".to_owned()),
        ("max", "big * big".to_owned()),
        ("sum", "small * small * price".to_owned()),
        ("sum", "a + 2147483647".to_owned()),
    ];
    let (_container, _pool, builder) = things(
        &[
            "CREATE DOMAIN qty AS int",
            "CREATE TABLE things (id int PRIMARY KEY)",
            "CREATE TABLE lines (id int PRIMARY KEY, thing_id int, a int, b qty, big bigint, \
             small smallint, price numeric(10, 2))",
            "INSERT INTO things SELECT generate_series(1, 20)",
            "INSERT INTO lines SELECT g, g, 1, 2, 3, 4, 1.50 FROM generate_series(1, 20) g",
            "INSERT INTO lines VALUES (100, 3, 2000000000, 3, 9223372036854775807, 32767, 0.25)",
        ],
        &aggregates_schema(&aggregates),
    )
    .await;

    let built = assert_both_builds_agree(&builder, &int_ids("things", 1..=20)).await;

    let values: Vec<Option<String>> = (0..5)
        .map(|index| text_of(&built[2], &format!("f{index}")))
        .collect();
    let expected = [
        "6000000002",
        "0",
        "85070591730234615847396907784232501249",
        "268419096.25",
        "6294967295",
    ];
    for (value, expected) in values.iter().zip(expected) {
        assert_eq!(value.as_deref(), Some(expected), "{values:?}");
    }
    assert_eq!(text_of(&built[0], "f0").as_deref(), Some("2"));
}

/// An expression no integer overflows in builds what Postgres computes for
/// it as written, digit for digit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn an_aggregate_expression_builds_what_postgres_computes_natively() {
    let columns = ["s", "i", "b", "d", "n", "r", "f"];
    let mut inputs = Vec::new();
    for left in columns {
        for right in columns.into_iter().chain(["3", "2.5"]) {
            for op in ["+", "-", "*", "/"] {
                inputs.push(format!("{left} {op} {right}"));
            }
        }
        inputs.push(format!("-{left} / 2 * 3"));
        inputs.push(format!("({left} + 1) / (i - 2) / 2"));
        inputs.push(format!("i / 2 * {left}"));
    }
    inputs.extend(
        [
            "day - i - since",
            "(day - since + i) / 7",
            "(day - since) / i",
        ]
        .map(str::to_owned),
    );
    let aggregates: Vec<(&str, String)> = inputs
        .iter()
        .zip(["sum", "min", "avg"].into_iter().cycle())
        .map(|(input, op)| (op, input.clone()))
        .collect();
    let (_container, pool, builder) = things(
        &[
            "CREATE DOMAIN qty AS int",
            "CREATE TABLE things (id int PRIMARY KEY)",
            "CREATE TABLE lines (id int PRIMARY KEY, thing_id int, s smallint, i int, b bigint, \
             d qty, n numeric, r real, f double precision, day date DEFAULT '2026-01-20', \
             since date DEFAULT '2026-01-01')",
            "INSERT INTO things VALUES (1), (2)",
            "INSERT INTO lines (id, thing_id, s, i, b, d, n, r, f) VALUES \
             (1, 1, 7, -7, 1234567890, 5, 19.99, 1.1, 0.1), \
             (2, 1, -3, 2, -8, 0, -0.005, -2.5, 1e-9), \
             (3, 1, 1, 40001, 2147483648, NULL, 3, 0.3, 12345.678)",
        ],
        &aggregates_schema(&aggregates),
    )
    .await;

    let built = assert_both_builds_agree(&builder, &int_ids("things", 1..=2)).await;

    for (index, (op, input)) in aggregates.iter().enumerate() {
        // A divisor is wrapped as flusso wraps it.
        let mut native = input.clone();
        for divisor in ["(i - 2)", "2.5", "2", "3"].into_iter().chain(columns) {
            native = native.replace(&format!("/ {divisor}"), &format!("/ NULLIF({divisor}, 0)"));
        }
        let expected: Option<String> = sql::query_scalar(format!(
            "SELECT to_json({op}({native}))::text FROM lines WHERE thing_id = 1"
        ))
        .fetch_one(&pool)
        .await
        .unwrap();
        let field = format!("f{index}");
        if *op == "avg" {
            let Document::Upsert { body, .. } = &built[0] else {
                panic!("expected an upsert");
            };
            let expected = expected.map(|text| text.parse::<f64>().unwrap());
            assert_eq!(
                sink::to_json(body)[&field].as_f64(),
                expected,
                "avg({native})"
            );
        } else {
            assert_eq!(text_of(&built[0], &field), expected, "{op}({native})");
        }
    }
}

/// A column of an aggregate expression that changes type under a running
/// builder is computed as its new type by the next build.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn an_expression_column_changing_type_is_computed_as_its_new_type_at_once() {
    let aggregates = [("sum", "a / b".to_owned()), ("max", "a * 1".to_owned())];
    let (_container, pool, builder) = things(
        &[
            "CREATE TABLE things (id int PRIMARY KEY)",
            "CREATE TABLE lines (id int PRIMARY KEY, thing_id int, a int, b int)",
            "INSERT INTO things SELECT generate_series(1, 20)",
            "INSERT INTO lines SELECT g, g, 7, 2 FROM generate_series(1, 20) g",
        ],
        &aggregates_schema(&aggregates),
    )
    .await;
    let ids = int_ids("things", 1..=20);

    for (change, quotient) in [
        (None, "3"),
        (Some("a TYPE double precision"), "3.5"),
        (Some("a TYPE int"), "3"),
        (Some("b TYPE real"), "3.5"),
        (Some("a TYPE numeric"), "3.5"),
        (Some("b TYPE bigint"), "3.5000000000000000"),
        (Some("a TYPE smallint"), "3"),
    ] {
        if let Some(change) = change {
            run(&pool, &format!("ALTER TABLE lines ALTER COLUMN {change}")).await;
        }
        let batch = builder.build_many(&ids).await.unwrap();
        assert_eq!(batch.len(), 20);
        for document in &batch {
            assert_eq!(
                text_of(document, "f0").as_deref(),
                Some(quotient),
                "{change:?}"
            );
        }
        assert_both_builds_agree(&builder, &ids).await;
    }

    // The single build meets the change first.
    run(
        &pool,
        "ALTER TABLE lines ALTER COLUMN b TYPE double precision",
    )
    .await;
    let document = builder.build(&ids[0]).await.unwrap();
    assert_eq!(text_of(&document, "f0").as_deref(), Some("3.5"));
}

/// A level past 50 fields holds a `json` value `jsonb` refuses, at the
/// root and in a list, and one flusso can't read fails its document alone.
// Regression: #606.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_wide_level_holds_json_that_jsonb_refuses() {
    let wide = |indent: &str, json: &str| {
        let mut fields: String = (0..60)
            .map(|n| {
                format!("{indent}- integer: n{n}\n{indent}  column: n\n{indent}  required: false\n")
            })
            .collect();
        fields.push_str(&format!(
            "{indent}- json: {json}\n{indent}  required: false\n"
        ));
        fields
    };
    let schema = format!(
        "version: 1\ntable: things\nprimary_key: id\nfields:\n{}  - has_many: parts\n    \
         table: parts\n    foreign_key: thing_id\n    primary_key: id\n    fields:\n{}",
        wide("  ", "doc") + "  - integer: flusso_row\n    required: false\n",
        wide("      ", "payload"),
    );
    let (_container, _pool, builder) = things(
        &[
            "CREATE TABLE things (id int PRIMARY KEY, n int, doc json, flusso_row int)",
            "CREATE TABLE parts (id int PRIMARY KEY, thing_id int, n int, payload json)",
            "INSERT INTO things SELECT g, g, '{\"a\": 1}' FROM generate_series(1, 20) g",
            "INSERT INTO parts SELECT g, g, g, '[2]' FROM generate_series(1, 20) g",
            r#"UPDATE things SET doc = '{"a": "x\u0000y"}' WHERE id = 2"#,
            r#"UPDATE parts SET payload = '["\u0000"]' WHERE id = 3"#,
            r#"UPDATE things SET doc = '["\ud800"]' WHERE id = 4"#,
            r#"UPDATE parts SET payload = '[1e400]' WHERE id = 5"#,
        ],
        &schema,
    )
    .await;

    let built = assert_both_builds_agree(&builder, &int_ids("things", 1..=20)).await;

    let rendered = |at: usize| match &built[at] {
        Document::Upsert { body, .. } => sink::to_json(body),
        other => panic!("expected an upsert, got {other:?}"),
    };
    assert_eq!(rendered(0)["n59"], 1);
    assert_eq!(rendered(1)["doc"]["a"], "x\0y");
    assert_eq!(rendered(2)["parts"][0]["payload"][0], "\0");
    let failed: Vec<(usize, &str)> = built
        .iter()
        .enumerate()
        .filter_map(|(at, document)| match document {
            Document::Failed { failure, .. } => Some((at, failure.field.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(failed, [(3, "doc"), (4, "parts[0].payload")]);
}

/// A string an array column's `transforms` can't take fails its own
/// document; one that only looks like it is transformed.
// Regression: #606.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn an_array_element_postgres_cannot_decode_fails_its_own_document() {
    let bad = [
        r#"["A", "b\u0000"]"#,
        r#"["\ud83d"]"#,
        r#"["\uDE00 A"]"#,
        r#"["\ude00\ud83d"]"#,
        r#"["\ud83d\\\ude00"]"#,
        r#"["\\\u0000"]"#,
        r#"["😀\ud83d"]"#,
        r#""lone\u0000""#,
    ];
    let good = [
        (r#"[" A\\u0000 "]"#, r#"["a\\u0000"]"#),
        (r#"["😀 A"]"#, r#"["😀 a"]"#),
        (r#"["\\\\ud800"]"#, r#"["\\\\ud800"]"#),
        (r#"["\\ud800"]"#, r#"["\\ud800"]"#),
        (r#"["éA", null, 1.50]"#, r#"["éa", 1.5]"#),
        (r#""ONE""#, r#"["one"]"#),
        ("[]", "[]"),
    ];
    let schema = "version: 1\ntable: things\nprimary_key: id\nfields:\n  - keyword: tags\n    \
                  array: true\n    required: false\n    transforms: [lowercase, trim]\n";
    let (_container, pool, builder) = things(
        &["CREATE TABLE things (id int PRIMARY KEY, tags json)"],
        schema,
    )
    .await;
    let values = bad
        .iter()
        .copied()
        .chain(good.iter().map(|(json, _)| *json));
    for (index, json) in values.enumerate() {
        sql::query("INSERT INTO things VALUES ($1, $2::json)")
            .bind(i32::try_from(index + 1).unwrap())
            .bind(json)
            .execute(&pool)
            .await
            .unwrap();
    }
    let count = i32::try_from(bad.len() + good.len()).unwrap();

    let built = assert_both_builds_agree(&builder, &int_ids("things", 1..=count)).await;

    let (failed, upserted) = built.split_at(bad.len());
    for (document, json) in failed.iter().zip(bad) {
        let Document::Failed { failure, .. } = document else {
            panic!("{json}: {document:?}");
        };
        assert_eq!(failure.field, "tags", "{json}");
        assert!(failure.message.contains("transforms"), "{failure:?}");
    }
    for (document, (json, expected)) in upserted.iter().zip(good) {
        let Document::Upsert { body, .. } = document else {
            panic!("{json}: {document:?}");
        };
        let expected: serde_json::Value = serde_json::from_str(expected).unwrap();
        assert_eq!(sink::to_json(body)["tags"], expected, "{json}");
    }
}

/// A value a raw filter refuses fails the whole query, which says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_query_postgres_refuses_over_a_value_names_the_index() {
    let schema = "version: 1\ntable: things\nprimary_key: id\nfilters:\n  - raw: '10 / n > 0'\n\
                  fields:\n  - integer: n\n    required: true\n";
    let (_container, _pool, builder) = things(
        &[
            "CREATE TABLE things (id int PRIMARY KEY, n int NOT NULL)",
            "INSERT INTO things VALUES (1, 1), (2, 0)",
        ],
        schema,
    )
    .await;

    let error = builder
        .build_many(&int_ids("things", 1..=2))
        .await
        .unwrap_err()
        .to_string();

    assert!(error.contains("division by zero"), "{error}");
    assert!(
        error.contains("index `things`") && error.contains("on_error"),
        "{error}"
    );
}

/// Keys and documents read through PgBouncer in transaction mode equal a direct
/// builder's, though the database and the role set other `DateStyle`s and
/// `TimeZone`s and another client on the pool sets its own between flusso's
/// statements: the builder's session `SET`s are reported parameters, which
/// PgBouncer replays on every server link it hands a statement to. With and
/// without `server_reset_query_always`. A `float8` keeps its shortest exact
/// text on a database at `extra_float_digits = 0` once the role sets `2`,
/// since PgBouncer does not replay a session's `extra_float_digits`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn keys_and_documents_read_through_a_transaction_pooler_equal_a_direct_builders() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "ALTER DATABASE postgres SET DateStyle = 'SQL, DMY'",
        "ALTER DATABASE postgres SET TimeZone = 'America/New_York'",
        "ALTER DATABASE postgres SET extra_float_digits = 0",
        "ALTER ROLE postgres SET TimeZone = 'Asia/Kolkata'",
        "ALTER ROLE postgres SET extra_float_digits = 2",
        "CREATE EXTENSION citext",
        "CREATE TABLE days (day date PRIMARY KEY, at timestamptz, ratio float8)",
        "INSERT INTO days VALUES \
         ('2024-03-01', '2024-03-01 12:00:00+00', 0.1::float8 + 0.2::float8), \
         ('2024-12-31', '2024-12-31 23:30:00+00', 1.0 / 3), \
         ('0044-03-15 BC', '0044-03-15 06:00:00+00 BC', NULL), \
         ('12345-06-07', NULL, NULL)",
        "CREATE TABLE names (name citext PRIMARY KEY, label text)",
        "INSERT INTO names VALUES ('Ada', 'first'), ('bob', 'second')",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    let address = container.get_bridge_ip_address().await.unwrap();
    let spec = Arc::new(SourceSpec::new(BTreeMap::from([
        (
            index_name("days"),
            schema_from(
                "version: 1\ntable: days\nprimary_key: day\nfields:\n  - timestamp: at\n    required: false\n  - double: ratio\n    required: false\n",
            ),
        ),
        (
            index_name("names"),
            schema_from(
                "version: 1\ntable: names\nprimary_key: name\nfields:\n  - keyword: label\n    required: false\n",
            ),
        ),
    ])));
    let direct = PgDocumentBuilder::connect(&url, Arc::clone(&spec))
        .await
        .unwrap();
    let read = async |builder: &PgDocumentBuilder, index: &str, table_name: &str| -> String {
        let index = index_name(index);
        let last = builder.last_key(&index).await.unwrap().unwrap();
        let keys = builder
            .keys(
                &index,
                None,
                &last,
                100,
                source::document::KeyScope::Documents,
            )
            .await
            .unwrap()
            .keys;
        let ids: Vec<DocumentId> = keys
            .iter()
            .map(|key| DocumentId {
                index: index.clone(),
                key: key.clone(),
            })
            .collect();
        let documents = builder.build_many(&ids).await.unwrap();
        let rendered: Vec<String> = documents
            .iter()
            .map(|document| match document {
                Document::Upsert { body, .. } => sink::to_json(body).to_string(),
                other => format!("{other:?}"),
            })
            .collect();
        let mut resolved = Vec::new();
        for key in &keys {
            resolved.push(
                builder
                    .resolve(&table(table_name), key, None, None)
                    .await
                    .unwrap(),
            );
        }
        format!("{last:?}\n{keys:?}\n{documents:?}\n{rendered:?}\n{resolved:?}")
    };
    let expected_days = read(&direct, "days", "days").await;
    let expected_names = read(&direct, "names", "names").await;
    assert!(
        expected_days.contains("Date(2024-03-01)")
            && expected_days.contains("TimestampTz(")
            && expected_days.contains("0.30000000000000004"),
        "{expected_days}"
    );

    for reset_always in ["0", "1"] {
        let pooler = GenericImage::new("edoburu/pgbouncer", "v1.26.1-p0")
            .with_exposed_port(5432.tcp())
            .with_env_var("DB_HOST", address.to_string())
            .with_env_var("DB_PORT", "5432")
            .with_env_var("DB_USER", "postgres")
            .with_env_var("DB_PASSWORD", "postgres")
            .with_env_var("AUTH_TYPE", "scram-sha-256")
            .with_env_var("POOL_MODE", "transaction")
            .with_env_var("DEFAULT_POOL_SIZE", "2")
            .with_env_var("SERVER_RESET_QUERY_ALWAYS", reset_always)
            .start()
            .await
            .unwrap();
        let pooled_port = pooler.get_host_port_ipv4(5432.tcp()).await.unwrap();
        let pooled = format!("postgres://postgres:postgres@127.0.0.1:{pooled_port}/postgres");
        let other_client = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                match PoolOptions::new().max_connections(1).connect(&pooled).await {
                    Ok(pool) => return pool,
                    Err(_) => tokio::time::sleep(std::time::Duration::from_millis(200)).await,
                }
            }
        })
        .await
        .expect("PgBouncer accepts a connection");
        let through_pooler =
            PgDocumentBuilder::connect_with_max_connections(&pooled, Arc::clone(&spec), 4)
                .await
                .unwrap();

        for round in 0..20 {
            sql::raw_sql("SET TimeZone = 'Asia/Kolkata'; SET DateStyle = 'SQL, DMY'")
                .execute(&other_client)
                .await
                .unwrap();
            let (days, names) = tokio::join!(
                read(&through_pooler, "days", "days"),
                read(&through_pooler, "names", "names"),
            );
            assert_eq!(
                days, expected_days,
                "reset_always = {reset_always}, round {round}"
            );
            assert_eq!(
                names, expected_names,
                "reset_always = {reset_always}, round {round}"
            );
        }
    }
}

/// A Postgres with `pg_stat_statements` and `statements` run.
async fn counting_postgres(statements: &[&str]) -> (impl Drop + use<>, String, Pool) {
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
    sql::query("CREATE EXTENSION pg_stat_statements")
        .execute(&pool)
        .await
        .unwrap();
    for statement in statements {
        sql::raw_sql(*statement).execute(&pool).await.unwrap();
    }
    (container, url, pool)
}

/// The calls of each statement reading a `public` table since the last
/// reset: the reverse lookups and root-key read-backs, as nothing else
/// these tests run reads one.
async fn lookup_calls(pool: &Pool) -> BTreeMap<String, i64> {
    let calls: Vec<(String, i64)> = sql::query_as(
        "SELECT query, calls FROM pg_stat_statements \
         WHERE query LIKE '%FROM \"public\".%' AND query NOT LIKE '%pg_stat_statements%'",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    calls.into_iter().collect()
}

async fn reset_calls(pool: &Pool) {
    sql::query("SELECT pg_stat_statements_reset()")
        .execute(pool)
        .await
        .unwrap();
}

fn ids_of(index: &str, keys: &[i32]) -> Vec<DocumentId> {
    let mut ids = int_ids(index, keys.iter().copied());
    ids.sort_by_key(|id| format!("{id:?}"));
    ids
}

fn sorted(mut ids: Vec<DocumentId>) -> Vec<DocumentId> {
    ids.sort_by_key(|id| format!("{id:?}"));
    ids
}

/// A change reaching a table by several paths, of one index and of two,
/// sends each lookup once (issue #617): `orders` is reached four ways from
/// `users` (a `has_many`, a `count`, a `max`, the `via` hop of a `count`),
/// `order_items` two ways from `users` (nested under the `has_many`, that
/// `count`) and once from `orders`. Each distinct request is sent once,
/// through `resolve` and through its two scopes alike, the documents
/// unchanged, the old parent of a deleted item included.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_change_reaching_a_table_by_several_paths_looks_it_up_once() {
    use source::document::ResolveScope;

    let (_container, url, pool) = counting_postgres(&[
        "CREATE TABLE users (id int PRIMARY KEY)",
        "CREATE TABLE orders (id int PRIMARY KEY, user_id int NOT NULL)",
        "CREATE TABLE order_items (id int PRIMARY KEY, order_id int NOT NULL, qty int)",
        "INSERT INTO users VALUES (1), (2)",
        "INSERT INTO orders VALUES (10, 1), (11, 2)",
        "INSERT INTO order_items VALUES (100, 10, 1)",
    ])
    .await;
    let users = "
version: 1
table: users
primary_key: id
fields:
  - integer: id
    required: true
  - has_many: orders
    table: orders
    foreign_key: user_id
    primary_key: id
    fields:
      - integer: id
        required: false
      - has_many: items
        table: order_items
        foreign_key: order_id
        primary_key: id
        fields:
          - integer: qty
            required: false
  - count: orderCount
    table: orders
    foreign_key: user_id
  - max: lastOrder
    table: orders
    column: id
    value_type: integer
    foreign_key: user_id
  - count: itemCount
    table: order_items
    foreign_key: order_id
    via:
      - table: orders
        foreign_key: user_id
";
    let orders = "
version: 1
table: orders
primary_key: id
fields:
  - integer: id
    required: true
  - has_many: items
    table: order_items
    foreign_key: order_id
    primary_key: id
    fields:
      - integer: qty
        required: false
";
    let spec = SourceSpec::new(BTreeMap::from([
        (index_name("users"), schema_from(users)),
        (index_name("orders"), schema_from(orders)),
    ]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();

    let int_key = |id: i32| RowKey(vec![(column("id"), GenericValue::Int(id))]);
    let item_100 = RowImage(vec![
        (column("id"), GenericValue::Int(100)),
        (column("order_id"), GenericValue::Int(10)),
        (column("qty"), GenericValue::Int(1)),
    ]);
    sql::raw_sql(
        "INSERT INTO orders VALUES (12, 1); \
         INSERT INTO order_items VALUES (101, 11, 2); \
         DELETE FROM order_items WHERE id = 100",
    )
    .execute(&pool)
    .await
    .unwrap();
    let changes = [
        (
            "an order inserted",
            table("orders"),
            int_key(12),
            None,
            [ids_of("orders", &[12]), ids_of("users", &[1])].concat(),
            1,
        ),
        (
            "an item inserted",
            table("order_items"),
            int_key(101),
            None,
            [ids_of("orders", &[11]), ids_of("users", &[2])].concat(),
            2,
        ),
        (
            "an item deleted",
            table("order_items"),
            int_key(100),
            Some(item_100),
            [ids_of("orders", &[10]), ids_of("users", &[1])].concat(),
            2,
        ),
    ];
    // Warm the column-type cache, so only the lookups reach the counts.
    for (_, changed, key, before, _, _) in &changes {
        builder
            .resolve(changed, key, before.as_ref(), None)
            .await
            .unwrap();
    }

    for (change, changed, key, before, expected, requests) in &changes {
        reset_calls(&pool).await;
        let resolved = builder
            .resolve(changed, key, before.as_ref(), None)
            .await
            .unwrap();
        let calls = lookup_calls(&pool).await;
        assert_eq!(sorted(resolved), sorted(expected.clone()), "{change}");
        assert_eq!(calls.len(), *requests, "{change}: {calls:#?}");
        assert!(
            calls.values().all(|calls| *calls == 1),
            "{change}: {calls:#?}"
        );

        reset_calls(&pool).await;
        let mut scoped = Vec::new();
        for scope in [ResolveScope::Roots, ResolveScope::Rest] {
            scoped.extend(
                builder
                    .resolve_scope(scope, changed, key, before.as_ref(), None)
                    .await
                    .unwrap(),
            );
        }
        let calls = lookup_calls(&pool).await;
        assert_eq!(sorted(scoped), sorted(expected.clone()), "{change}, scoped");
        assert_eq!(calls.len(), *requests, "{change}, scoped: {calls:#?}");
        assert!(
            calls.values().all(|calls| *calls == 1),
            "{change}, scoped: {calls:#?}"
        );
    }
}

/// Two indexes on one `numeric`-keyed root, each reaching `kids` through
/// its `parent` link, read the root key back once per change (issue #617):
/// the read-back is one request, sent for the first index and answered from
/// the memo for the second.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn indexes_sharing_a_root_and_a_link_read_its_key_back_once() {
    let (_container, url, pool) = counting_postgres(&[
        "CREATE TABLE parents (id numeric PRIMARY KEY)",
        "CREATE TABLE kids (id int PRIMARY KEY, parent numeric NOT NULL)",
        "INSERT INTO parents VALUES (1.5)",
        "INSERT INTO kids VALUES (1, 1.50)",
    ])
    .await;
    let listed = "
version: 1
table: parents
primary_key: id
fields:
  - has_many: kids
    table: kids
    foreign_key: parent
    primary_key: id
    fields:
      - integer: id
        required: false
";
    let counted = "
version: 1
table: parents
primary_key: id
fields:
  - count: kidCount
    table: kids
    foreign_key: parent
";
    let spec = SourceSpec::new(BTreeMap::from([
        (index_name("listed"), schema_from(listed)),
        (index_name("counted"), schema_from(counted)),
    ]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();
    let kid = RowKey(vec![(column("id"), GenericValue::Int(1))]);
    builder
        .resolve(&table("kids"), &kid, None, None)
        .await
        .unwrap();

    reset_calls(&pool).await;
    let resolved = builder
        .resolve(&table("kids"), &kid, None, None)
        .await
        .unwrap();
    let calls = lookup_calls(&pool).await;

    let mut indexes: Vec<&str> = resolved.iter().map(|id| id.index.as_ref()).collect();
    indexes.sort_unstable();
    assert_eq!(indexes, ["counted", "listed"], "{resolved:?}");
    assert!(
        resolved.iter().all(|id| id.key == resolved[0].key),
        "one root row: {resolved:?}"
    );
    let read_back: Vec<_> = calls
        .iter()
        .filter(|(text, _)| text.contains("FROM \"public\".\"parents\""))
        .collect();
    assert_eq!(read_back.len(), 1, "{calls:#?}");
    assert_eq!(
        calls.len(),
        2,
        "the link lookup and the read-back: {calls:#?}"
    );
    assert!(calls.values().all(|calls| *calls == 1), "{calls:#?}");
}

/// Rows sharing a key that is equal under `=` but spelled differently
/// (`0.3`, `0.300`, `0.30000`) build the row whose key text sorts first,
/// alone, by the declared key and by the whole row, single or batched: the
/// declared key is part of the tie-break when the document reads it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn rows_sharing_a_key_spelled_differently_build_the_first_spelling() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE spelled (price numeric, name text)",
        "INSERT INTO spelled VALUES (0.30000, 'a'), (0.300, 'a'), (0.3, 'a'), (2, 'b')",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    let schema = "
version: 1
table: spelled
primary_key: price
fields:
  - decimal: price
    required: false
  - keyword: name
    required: false
";
    let spec = SourceSpec::new(BTreeMap::from([(
        index_name("spelled"),
        schema_from(schema),
    )]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();
    let price = |text: &str| GenericValue::String(text.to_owned());
    let by_price = |text: &str| DocumentId {
        index: index_name("spelled"),
        key: RowKey(vec![(column("price"), price(text))]),
    };
    let by_row = |text: &str, name: &str| DocumentId {
        index: index_name("spelled"),
        key: RowKey(vec![
            (column("price"), price(text)),
            (column("name"), GenericValue::String(name.to_owned())),
        ]),
    };
    let ids = [
        by_price("0.300"),
        by_price("2"),
        by_row("0.30000", "a"),
        by_row("0.3", "a"),
        by_row("2", "b"),
    ];

    let built = assert_both_builds_agree(&builder, &ids).await;

    for document in [&built[0], &built[2], &built[3]] {
        let Document::Upsert { body, .. } = document else {
            panic!("{document:?} is no upsert");
        };
        let written = serde_json::to_string(&sink::Json(body)).unwrap();
        assert!(written.contains(r#""price":0.3}"#), "{written}");
    }
}

/// Validating and building an index over a table of thirty columns reads the
/// table's catalog once, not once per column (issue #624): one query fills
/// the column-type cache for every column, and asking whether the table
/// exists reads that cache.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_tables_columns_are_read_from_the_catalog_in_one_query() {
    const COLUMNS: usize = 30;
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
    let names: Vec<String> = (1..COLUMNS).map(|n| format!("c{n}")).collect();
    let create = format!(
        "CREATE TABLE wide (id int PRIMARY KEY, {})",
        names
            .iter()
            .map(|name| format!("{name} int NOT NULL"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let insert = format!(
        "INSERT INTO wide VALUES (1, {})",
        vec!["7"; names.len()].join(", ")
    );
    for statement in ["CREATE EXTENSION pg_stat_statements", &create, &insert] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    let fields: String = names
        .iter()
        .map(|name| format!("  - integer: {name}\n    required: true\n"))
        .collect();
    let schema = schema_from(&format!(
        "version: 1\ntable: wide\nprimary_key: id\nfilters:\n  - {{ column: c1, op: eq, value: 7 }}\nfields:\n  - integer: id\n    required: true\n{fields}"
    ));
    let spec = Arc::new(SourceSpec::new(BTreeMap::from([(
        index_name("wide"),
        schema,
    )])));
    let builder = PgDocumentBuilder::connect(&url, Arc::clone(&spec))
        .await
        .unwrap();
    sql::query("SELECT pg_stat_statements_reset()")
        .execute(&pool)
        .await
        .unwrap();

    let found = source::validate_indexes(&spec, &builder).await.unwrap();
    let built = builder.build(&int_ids("wide", [1])[0]).await.unwrap();

    assert!(found.is_empty(), "{found:?}");
    assert!(matches!(built, Document::Upsert { .. }), "{built:?}");
    let (catalog_reads,): (i64,) = sql::query_as(
        "SELECT coalesce(sum(calls), 0)::int8 FROM pg_stat_statements \
         WHERE query LIKE '%base_usable%'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let (existence_checks,): (i64,) = sql::query_as(
        "SELECT coalesce(sum(calls), 0)::int8 FROM pg_stat_statements \
         WHERE query LIKE '%to_regclass($1) IS NOT NULL%'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(catalog_reads, 1, "one catalog read for the whole table");
    assert_eq!(
        existence_checks, 0,
        "the table is known to exist from its columns"
    );
}

/// A column dropped then added back while the builder runs is found again
/// (issue #624's review): a table read whole answers a column it lacks by
/// reading the table again, never from the cache alone, so a deployment
/// stuck on the dropped column resumes once it is back, with no restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_column_dropped_then_added_back_is_found_again() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE notes (id int PRIMARY KEY, note text)",
        "INSERT INTO notes VALUES (1, 'kept')",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    let schema = schema_from(
        "
version: 1
table: notes
primary_key: id
fields:
  - keyword: note
    required: false
",
    );
    let spec = SourceSpec::new(BTreeMap::from([(index_name("notes"), schema)]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();
    let ids = int_ids("notes", [1]);
    assert!(matches!(
        builder.build(&ids[0]).await.unwrap(),
        Document::Upsert { .. }
    ));

    sql::query("ALTER TABLE notes DROP COLUMN note")
        .execute(&pool)
        .await
        .unwrap();
    assert!(builder.build(&ids[0]).await.is_err(), "the query fails");
    assert!(builder.build(&ids[0]).await.is_err(), "the column is gone");

    for statement in [
        "ALTER TABLE notes ADD COLUMN note text",
        "UPDATE notes SET note = 'back'",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    let built = builder.build(&ids[0]).await;

    assert!(matches!(built, Ok(Document::Upsert { .. })), "{built:?}");
}

/// A table with no columns exists: a column read from it is unknown, not its
/// table, and a table that isn't there is unknown (issue #624: an empty
/// catalog answer asks whether the table exists).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_table_with_no_columns_exists_and_a_missing_one_does_not() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    sql::query("CREATE TABLE bare ()")
        .execute(&pool)
        .await
        .unwrap();
    let index = |table: &str| {
        schema_from(&format!(
            "version: 1\ntable: {table}\nprimary_key: id\nfields:\n  - integer: id\n    required: true\n"
        ))
    };
    let spec = Arc::new(SourceSpec::new(BTreeMap::from([
        (index_name("bare"), index("bare")),
        (index_name("nowhere"), index("nowhere")),
    ])));
    let builder = PgDocumentBuilder::connect(&url, Arc::clone(&spec))
        .await
        .unwrap();
    let public = DatabaseSchema::try_new("public").unwrap();

    let bare_column =
        source::Catalog::column(&builder, &public, &table("bare"), &column("id")).await;
    let missing_column =
        source::Catalog::column(&builder, &public, &table("nowhere"), &column("id")).await;
    let found = source::validate_indexes(&spec, &builder).await.unwrap();

    assert!(
        matches!(bare_column, Err(source::SourceError::UnknownColumn(_))),
        "{bare_column:?}"
    );
    assert!(
        matches!(missing_column, Err(source::SourceError::UnknownTable(_))),
        "{missing_column:?}"
    );
    assert!(
        source::Catalog::has_table(&builder, &public, &table("bare"))
            .await
            .unwrap()
    );
    assert!(
        !source::Catalog::has_table(&builder, &public, &table("nowhere"))
            .await
            .unwrap()
    );
    let kinds_of = |index: &str| -> Vec<source::DiagnosticKind> {
        found
            .iter()
            .filter(|found| found.index.as_ref() == index)
            .map(|found| found.kind)
            .collect()
    };
    assert!(
        !kinds_of("bare").contains(&source::DiagnosticKind::UnknownTable),
        "{found:?}"
    );
    assert_eq!(
        kinds_of("nowhere"),
        [source::DiagnosticKind::UnknownTable],
        "{found:?}"
    );
}

/// A `users` index (`orders` → `order_items` → a `belongs_to` product) and an
/// `orders` index (`order_items` → the product), over `order_items` plain or
/// hash-partitioned.
const FANNED_OUT_USERS: &str = "
version: 1
table: users
primary_key: id
fields:
  - integer: id
    required: true
  - has_many: orders
    table: orders
    foreign_key: user_id
    primary_key: id
    fields:
      - has_many: items
        table: order_items
        foreign_key: order_id
        primary_key: id
        fields:
          - belongs_to: product
            table: products
            column: product_id
            primary_key: id
            fields:
              - keyword: name
                required: false
";

const FANNED_OUT_ORDERS: &str = "
version: 1
table: orders
primary_key: id
fields:
  - integer: id
    required: true
  - has_many: items
    table: order_items
    foreign_key: order_id
    primary_key: id
    fields:
      - belongs_to: product
        table: products
        column: product_id
        primary_key: id
        fields:
          - keyword: name
            required: false
";

/// A product in 1,500 order items fans out through its reversed
/// `belongs_to` (issue #623): each hop past it is looked up for all its keys
/// at once, in requests of 1,024 keys, where it was one request per key
/// (1 + 1,500 + 100 lookups). It resolves the documents a join over the same
/// tables names, on a plain `order_items` (one array parameter) and on
/// one partitioned by `id`, the column its items are looked up by
/// (placeholders, which Postgres prunes by).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_hop_fanned_out_by_a_belongs_to_looks_its_keys_up_together() {
    for partitioned in [false, true] {
        hop_fanned_out(partitioned).await;
    }
}

async fn hop_fanned_out(partitioned: bool) {
    let items = if partitioned {
        "CREATE TABLE order_items (id int PRIMARY KEY, order_id int NOT NULL, \
         product_id int NOT NULL) PARTITION BY HASH (id); \
         CREATE TABLE order_items_0 PARTITION OF order_items \
           FOR VALUES WITH (MODULUS 4, REMAINDER 0); \
         CREATE TABLE order_items_1 PARTITION OF order_items \
           FOR VALUES WITH (MODULUS 4, REMAINDER 1); \
         CREATE TABLE order_items_2 PARTITION OF order_items \
           FOR VALUES WITH (MODULUS 4, REMAINDER 2); \
         CREATE TABLE order_items_3 PARTITION OF order_items \
           FOR VALUES WITH (MODULUS 4, REMAINDER 3)"
    } else {
        "CREATE TABLE order_items (id int PRIMARY KEY, order_id int NOT NULL, \
         product_id int NOT NULL)"
    };
    let (_container, url, pool) = counting_postgres(&[
        "CREATE TABLE users (id int PRIMARY KEY)",
        "CREATE TABLE orders (id int PRIMARY KEY, user_id int NOT NULL)",
        items,
        "CREATE TABLE products (id int PRIMARY KEY, name text)",
        "INSERT INTO users SELECT g FROM generate_series(1, 20) g",
        "INSERT INTO orders SELECT g, g % 20 + 1 FROM generate_series(1, 200) g",
        "INSERT INTO products VALUES (1, 'one'), (2, 'two'), (3, 'three')",
        "INSERT INTO order_items SELECT g, g % 200 + 1, g % 2 + 1 \
         FROM generate_series(1, 3000) g",
        "CREATE INDEX ON order_items (product_id)",
    ])
    .await;
    let spec = SourceSpec::new(BTreeMap::from([
        (index_name("users"), schema_from(FANNED_OUT_USERS)),
        (index_name("orders"), schema_from(FANNED_OUT_ORDERS)),
    ]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();
    let joined = |statement: &'static str| {
        let pool = pool.clone();
        async move {
            let keys: Vec<(i32,)> = sql::query_as(statement).fetch_all(&pool).await.unwrap();
            keys.into_iter().map(|(key,)| key).collect::<Vec<_>>()
        }
    };
    let expected = sorted(
        [
            ids_of(
                "orders",
                &joined("SELECT DISTINCT order_id FROM order_items WHERE product_id = 2").await,
            ),
            ids_of(
                "users",
                &joined(
                    "SELECT DISTINCT o.user_id FROM order_items i \
                     JOIN orders o ON o.id = i.order_id WHERE i.product_id = 2",
                )
                .await,
            ),
        ]
        .concat(),
    );
    assert_eq!(expected.len(), 100 + 10, "partitioned = {partitioned}");

    let product = RowKey(vec![(column("id"), GenericValue::Int(2))]);
    builder
        .resolve(&table("products"), &product, None, None)
        .await
        .unwrap();
    reset_calls(&pool).await;
    let resolved = builder
        .resolve(&table("products"), &product, None, None)
        .await
        .unwrap();
    let calls = lookup_calls(&pool).await;

    assert_eq!(sorted(resolved), expected, "partitioned = {partitioned}");
    assert_eq!(
        calls.values().sum::<i64>(),
        1 + 2 + 1,
        "the items of the product, its 1,500 items' orders in two requests, \
         the orders' users; partitioned = {partitioned}: {calls:#?}"
    );
    let together: Vec<&String> = calls.keys().filter(|text| text.contains("ANY(")).collect();
    assert!(!together.is_empty(), "{calls:#?}");
    for text in together {
        assert_eq!(
            text.contains("ARRAY["),
            partitioned && text.contains("FROM \"public\".\"order_items\""),
            "placeholders exactly on a partitioned table: {text}"
        );
    }
}

/// A hop whose keys are bound as different kinds (a `numeric` key holding
/// `NaN` and values past `rust_decimal`'s range, carried as text) casts each
/// from the kind it is bound as, as its lookup alone casts it, and finds the
/// same parents (issue #623).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_hop_over_keys_of_several_kinds_finds_what_each_alone_finds() {
    let (_container, url, pool) = counting_postgres(&[
        "CREATE TABLE parents (id int PRIMARY KEY)",
        "CREATE TABLE colors (id int PRIMARY KEY)",
        "CREATE TABLE kids (id numeric PRIMARY KEY, parent int NOT NULL, color int NOT NULL)",
        "INSERT INTO parents SELECT g FROM generate_series(1, 9) g",
        "INSERT INTO colors VALUES (1), (2)",
        "INSERT INTO kids VALUES (1.5, 1, 1), ('NaN', 2, 1), \
         (123456789012345678901234567890123456789, 3, 1), (-0.000000000000000000000000000001, 4, 1), \
         (2, 5, 1), (3.25, 6, 2), (4, 7, 2)",
    ])
    .await;
    let schema = "
version: 1
table: parents
primary_key: id
fields:
  - integer: id
    required: true
  - has_many: kids
    table: kids
    foreign_key: parent
    primary_key: id
    fields:
      - belongs_to: color
        table: colors
        column: color
        primary_key: id
        fields:
          - integer: id
            required: false
";
    let spec = SourceSpec::new(BTreeMap::from([(
        index_name("parents"),
        schema_from(schema),
    )]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();
    let color = RowKey(vec![(column("id"), GenericValue::Int(1))]);
    builder
        .resolve(&table("colors"), &color, None, None)
        .await
        .unwrap();
    reset_calls(&pool).await;
    let resolved = builder
        .resolve(&table("colors"), &color, None, None)
        .await
        .unwrap();
    let calls = lookup_calls(&pool).await;

    assert_eq!(sorted(resolved), ids_of("parents", &[1, 2, 3, 4, 5]));
    assert_eq!(calls.values().sum::<i64>(), 2, "{calls:#?}");
    assert!(
        calls.keys().any(|text| text.contains("::text[]::")),
        "the keys carried as text go as text: {calls:#?}"
    );
}

/// One case of [`a_hop_of_several_keys_compares_each_as_the_join_does`]: the
/// type of `parents.id` and of the junction's `parent`, each parent's key
/// with its group, the junction's `parent` values (all linked to far 1), and
/// the groups a join names.
struct LinkCase {
    key: &'static str,
    link: &'static str,
    parents: &'static [(&'static str, i32)],
    links: &'static [&'static str],
    groups: &'static [i32],
}

/// A hop of several keys casts each to the type of the column it was read
/// from, as its lookup alone does (issue #623): the junction's `parent`
/// values of a far reach `parents` in one request over every one, compared
/// with `parents.id` as the document query's join compares the two columns.
/// Where the link's type differs from the key's, a cast to the key's type
/// would find other parents (a `char` link padded where the `text` key is
/// not, a `numeric` 1.5 rounded to the `int` 2, a `citext` match the `text`
/// link doesn't make); every other type sends its keys through its array
/// cast. Each case's groups are what a join over the same rows names.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_hop_of_several_keys_compares_each_as_the_join_does() {
    let cases = [
        LinkCase {
            key: "char(5)",
            link: "text",
            parents: &[("'ab'", 1), ("'cd'", 2)],
            links: &["'ab'", "'cd '"],
            groups: &[1],
        },
        LinkCase {
            key: "text",
            link: "char(5)",
            parents: &[("'ab'", 1), ("'cd   '", 2)],
            links: &["'ab'", "'cd'"],
            groups: &[1],
        },
        LinkCase {
            key: "citext",
            link: "text",
            parents: &[("'Ab'", 1), ("'cd'", 2)],
            links: &["'Ab'", "'CD'"],
            groups: &[1],
        },
        LinkCase {
            key: "int",
            link: "numeric",
            parents: &[("1", 1), ("2", 2)],
            links: &["1", "1.5"],
            groups: &[1],
        },
        LinkCase {
            key: "citext",
            link: "citext",
            parents: &[("'Ab'", 1), ("'cd'", 2)],
            links: &["'AB'", "'CD'"],
            groups: &[1, 2],
        },
        LinkCase {
            key: "char(3)",
            link: "char(3)",
            parents: &[("'ab'", 1), ("'cd'", 2)],
            links: &["'ab'", "'cd'"],
            groups: &[1, 2],
        },
        LinkCase {
            key: "positive",
            link: "positive",
            parents: &[("1", 1), ("2", 2)],
            links: &["1", "2"],
            groups: &[1, 2],
        },
        LinkCase {
            key: "bytea",
            link: "bytea",
            parents: &[("'\\x01ab'", 1), ("'\\x02cd'", 2)],
            links: &["'\\x01ab'", "'\\x02cd'"],
            groups: &[1, 2],
        },
        LinkCase {
            key: "uuid",
            link: "uuid",
            parents: &[
                ("'00000000-0000-0000-0000-00000000000a'", 1),
                ("'00000000-0000-0000-0000-00000000000b'", 2),
            ],
            links: &[
                "'00000000-0000-0000-0000-00000000000a'",
                "'00000000-0000-0000-0000-00000000000b'",
            ],
            groups: &[1, 2],
        },
        LinkCase {
            key: "timestamp",
            link: "timestamp",
            parents: &[("'2024-01-01 10:00:00'", 1), ("'infinity'", 2)],
            links: &["'2024-01-01 10:00:00'", "'infinity'"],
            groups: &[1, 2],
        },
        LinkCase {
            key: "timestamptz",
            link: "timestamptz",
            parents: &[
                ("'2024-01-01 10:00:00+00'", 1),
                ("'10000-01-01 00:00:00+00'", 2),
            ],
            links: &["'2024-01-01 12:00:00+02'", "'10000-01-01 00:00:00+00'"],
            groups: &[1, 2],
        },
        LinkCase {
            key: "float8",
            link: "float8",
            parents: &[("0.1", 1), ("'-0'", 2)],
            links: &["0.1", "0"],
            groups: &[1, 2],
        },
        LinkCase {
            key: "numeric",
            link: "numeric",
            parents: &[("1.5", 1), ("'NaN'", 2)],
            links: &["1.50", "'NaN'"],
            groups: &[1, 2],
        },
    ];
    let (_container, url, pool) = counting_postgres(&[
        "CREATE EXTENSION citext",
        "CREATE DOMAIN positive AS int CHECK (VALUE > 0)",
    ])
    .await;
    let schema = schema_from(
        "
version: 1
table: groups
primary_key: id
fields:
  - integer: id
    required: true
  - has_many: parents
    table: parents
    foreign_key: grp
    primary_key: id
    fields:
      - many_to_many: fars
        table: fars
        through:
          table: links
          left_key: parent
          right_key: far
        primary_key: id
        fields:
          - integer: id
            required: false
",
    );
    for case in cases {
        let what = format!("a {} key linked by a {}", case.key, case.link);
        let parents: Vec<String> = case
            .parents
            .iter()
            .map(|(key, group)| format!("({key}, {group})"))
            .collect();
        let links: Vec<String> = case
            .links
            .iter()
            .map(|link| format!("({link}, 1)"))
            .collect();
        for statement in [
            "DROP TABLE IF EXISTS groups, parents, links, fars".to_owned(),
            "CREATE TABLE groups (id int PRIMARY KEY)".to_owned(),
            format!(
                "CREATE TABLE parents (id {} PRIMARY KEY, grp int NOT NULL)",
                case.key
            ),
            "CREATE TABLE fars (id int PRIMARY KEY)".to_owned(),
            format!(
                "CREATE TABLE links (parent {}, far int, PRIMARY KEY (parent, far))",
                case.link
            ),
            "INSERT INTO groups VALUES (1), (2)".to_owned(),
            "INSERT INTO fars VALUES (1)".to_owned(),
            format!("INSERT INTO parents VALUES {}", parents.join(", ")),
            format!("INSERT INTO links VALUES {}", links.join(", ")),
        ] {
            sql::raw_sql(statement).execute(&pool).await.unwrap();
        }
        let joined: Vec<i32> = sql::query_scalar(
            "SELECT DISTINCT p.grp FROM links l JOIN parents p ON p.id = l.parent \
             WHERE l.far = 1 ORDER BY 1",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(joined, case.groups, "the join, {what}");

        let spec = SourceSpec::new(BTreeMap::from([(index_name("groups"), schema.clone())]));
        let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
            .await
            .unwrap();
        reset_calls(&pool).await;
        let resolved = builder
            .resolve(
                &table("fars"),
                &RowKey(vec![(column("id"), GenericValue::Int(1))]),
                None,
                None,
            )
            .await
            .unwrap();
        let calls = lookup_calls(&pool).await;

        assert_eq!(sorted(resolved), ids_of("groups", case.groups), "{what}");
        assert!(
            calls
                .keys()
                .any(|text| text.contains("FROM \"public\".\"parents\" WHERE \"id\" = ANY(")),
            "the parents looked up together, {what}: {calls:#?}"
        );
    }
}
