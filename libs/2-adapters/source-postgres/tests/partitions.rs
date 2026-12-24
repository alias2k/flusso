//! Partitioned-table e2e (issue #143): a range-partitioned table as an index
//! root and as a `has_many` child, against a real Postgres 16.
//!
//! Starting from a publication that streams the partitions under their own
//! names, `prepare` reroutes it via the partition root, so every change on a leaf
//! arrives under the partitioned table's name and resolves to its document.
//! `prepare` sets `REPLICA IDENTITY FULL` across the child's partition tree, so
//! a deleted child row still reaches its old parent through the pre-image.
//! Backfill pages the partitions through the parent, in key order.
//! A batched build over a hash-partitioned root runs without a JIT
//! compilation (issue #335).
//! A partition whose identity index leaves out the primary key (issue #224) is
//! set to `FULL` alone, or, unmanaged, reported: its delete arrives under a
//! null key that addresses no document, while a child's old row still rebuilds
//! its parent when the partitioned table is `FULL`.
//! A batch of ids keyed by several columns reads a large unpartitioned root
//! through its primary key index under a generic plan, and a partitioned one
//! by a probe per key of the key's own partition (issue #633), as is a root
//! partitioned by its one key column from eight ids, or a quarter of its
//! partitions, on (issue #641); a
//! partitioned root keyed by one column it isn't partitioned by keeps the
//! joined form.
//! A reverse lookup over several keys is pruned to their partitions on a table
//! partitioned by the column it compares, under a generic plan (issue #623).
//!
//! Requires Docker. Ignored by default; run with:
//!
//! ```text
//! cargo nextest run -p flusso-source-postgres --test partitions --run-ignored all
//! ```

#![allow(clippy::unwrap_used, unused_crate_dependencies)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use config::yaml::SchemaYaml;
use futures::StreamExt;
use kernel::{
    Column, ColumnName, DatabaseSchema, Field, FieldName, FieldSource, FlussoType, GenericValue,
    IndexName, IndexSchema, Join, JoinKind, ParseFrom, Relation, TableName,
};
use source::cdc::{ChangeCapture, ChangeEvent};
use source::document::{DocumentBuilder, DocumentId};
use source::{CaptureProvisioning, RowKey, SourceSpec};
use source_postgres::{PgDocumentBuilder, ReplicationConfig, WalChangeCapture};
use test_postgres::sql::{self, Pool, PoolOptions};
use testcontainers_modules::testcontainers::ImageExt;
use testcontainers_modules::testcontainers::runners::AsyncRunner;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn changes_on_partitions_resolve_to_the_partitioned_tables_documents() {
    let container = test_postgres::image()
        .with_cmd(["postgres", "-c", "wal_level=logical"])
        .start()
        .await
        .unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE events (id bigint PRIMARY KEY, name text) PARTITION BY RANGE (id)",
        "CREATE TABLE events_low PARTITION OF events FOR VALUES FROM (0) TO (1000)",
        "CREATE TABLE events_high PARTITION OF events FOR VALUES FROM (1000) TO (2000)",
        "CREATE TABLE users (id bigint PRIMARY KEY, email text)",
        "CREATE TABLE orders (id bigint PRIMARY KEY, user_id bigint NOT NULL) \
         PARTITION BY RANGE (id)",
        "CREATE TABLE orders_low PARTITION OF orders FOR VALUES FROM (0) TO (1000)",
        "CREATE TABLE orders_high PARTITION OF orders FOR VALUES FROM (1000) TO (2000)",
        "INSERT INTO events VALUES (1, 'low'), (1500, 'high')",
        "INSERT INTO users VALUES (1, 'ada@x.io')",
        "INSERT INTO orders VALUES (10, 1)",
        // A publication someone else made: it streams the partitions under
        // their own names.
        "CREATE PUBLICATION flusso FOR TABLE events, users, orders",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }

    let spec = Arc::new(spec());
    let capture = WalChangeCapture::new(
        ReplicationConfig::new(
            "127.0.0.1",
            "postgres",
            "postgres",
            "postgres",
            "flusso",
            "flusso",
        )
        .with_port(port),
        url.clone(),
    )
    .with_publication_management(spec.all_tables(), true)
    .with_pre_image_management(spec.pre_image_columns(), true);

    let report = capture.inspect_coverage(&spec.all_tables()).await.unwrap();
    assert!(!report.satisfied);
    assert!(report.missing.is_empty(), "the partitions are published");
    let misrouted: Vec<String> = report.misrouted.iter().map(ToString::to_string).collect();
    assert_eq!(misrouted, ["public.events", "public.orders"]);
    assert_eq!(
        report.remediation,
        ["ALTER PUBLICATION \"flusso\" SET (publish_via_partition_root = true);"]
    );

    capture.prepare().await.unwrap();
    assert!(
        capture
            .inspect_coverage(&spec.all_tables())
            .await
            .unwrap()
            .satisfied,
        "prepare reroutes the publication via the partition root, before the slot",
    );
    assert_eq!(
        identities(&pool, "orders%").await,
        [
            ("orders".to_owned(), "f".to_owned()),
            ("orders_high".to_owned(), "f".to_owned()),
            ("orders_low".to_owned(), "f".to_owned()),
        ],
        "the child's whole partition tree logs its parent link",
    );

    // Backfill pages every partition through the parent, in key order.
    let builder = PgDocumentBuilder::connect(&url, Arc::clone(&spec))
        .await
        .unwrap();
    let through = builder
        .last_key(&index_name("events"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(through, row_key(1500), "the greatest key across partitions");
    let scope = source::document::KeyScope::Documents;
    let first = builder
        .keys(&index_name("events"), None, &through, 1, scope)
        .await
        .unwrap();
    let rest = builder
        .keys(
            &index_name("events"),
            first.read_through.as_ref(),
            &through,
            1024,
            scope,
        )
        .await
        .unwrap();
    assert_eq!(first.keys, [row_key(1)]);
    assert_eq!(rest.keys, [row_key(1500)]);
    assert!(rest.ended);

    let mut stream = capture.live().await.unwrap();

    for statement in [
        "INSERT INTO events VALUES (2, 'new')",
        "UPDATE events SET name = 'renamed' WHERE id = 1500",
        "DELETE FROM events WHERE id = 1",
        "INSERT INTO orders VALUES (1001, 1)",
        "DELETE FROM orders WHERE id = 10",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }

    let mut changes = Vec::new();
    while changes.len() < 5 {
        let (_, change) = tokio::time::timeout(Duration::from_secs(30), stream.next())
            .await
            .expect("timed out waiting for a change")
            .unwrap()
            .unwrap();
        changes.push(change);
    }
    let named: Vec<(String, RowKey, bool)> = changes
        .iter()
        .map(|change| {
            (
                change.table().to_string(),
                change.key().clone(),
                matches!(change, ChangeEvent::Delete { .. }),
            )
        })
        .collect();
    assert_eq!(
        named,
        [
            ("events".to_owned(), row_key(2), false),
            ("events".to_owned(), row_key(1500), false),
            ("events".to_owned(), row_key(1), true),
            ("orders".to_owned(), row_key(1001), false),
            ("orders".to_owned(), row_key(10), true),
        ],
        "every change arrives under the partitioned table's name",
    );

    for (change, expected) in changes.iter().zip([
        document_id("events", 2),
        document_id("events", 1500),
        document_id("events", 1),
        document_id("users", 1),
        // Order 10 is gone: only its pre-image names user 1.
        document_id("users", 1),
    ]) {
        let resolved = builder
            .resolve(
                change.table(),
                change.key(),
                change.before(),
                change.after(),
            )
            .await
            .unwrap();
        assert_eq!(resolved, [expected], "{change:?}");
    }

    // A change under a partition's own name is what no index reads.
    let dropped = builder
        .resolve(&table("events_low"), &row_key(2), None, None)
        .await
        .unwrap();
    assert!(dropped.is_empty());
}

/// Issue #224: a partition whose replica identity is an index without the
/// primary key logs an old tuple without the key. Its changes arrive under the
/// parent's relation, which flags the parent's primary key, so the key reads
/// as null. `prepare` sets that partition (and only it) to `FULL`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_partition_whose_identity_leaves_out_the_primary_key_is_set_to_full() {
    let (_container, pool, url, port) = keyless_partition_database().await;
    let spec = Arc::new(logs_spec());
    let capture = keyless_capture(&spec, &url, port, true);

    let report = capture.inspect_pre_image(&spec.pre_images()).await.unwrap();
    assert!(report.partial.is_empty(), "{report:?}");
    let [gap] = report.gaps.as_slice() else {
        panic!("the partitioned table is a correctness gap: {report:?}");
    };
    assert_eq!(gap.table.to_string(), "public.logs");
    assert!(gap.missing.is_empty(), "no parent link is missing");
    assert_eq!(gap.missing_key, [column("id")]);
    assert_eq!(
        gap.remediation, "ALTER TABLE \"public\".\"logs_low\" REPLICA IDENTITY FULL;",
        "only the partition that leaves out the key is named",
    );
    assert!(gap.will_manage(true));

    capture.prepare().await.unwrap();
    assert_eq!(
        identities(&pool, "logs%").await,
        [
            ("logs".to_owned(), "d".to_owned()),
            ("logs_high".to_owned(), "d".to_owned()),
            ("logs_low".to_owned(), "f".to_owned()),
        ],
        "only the partition whose identity leaves out the key is set",
    );
    assert!(
        capture
            .inspect_pre_image(&spec.pre_images())
            .await
            .unwrap()
            .complete(),
        "a partitioned table logging its key everywhere is left alone",
    );

    let changes = keyless_partition_changes(&capture, &pool).await;
    assert_eq!(
        changes,
        [
            ("upsert", row_key(1)),
            ("delete", row_key(2)),
            ("upsert", row_key(1500)),
        ],
        "the update and the delete in the partition land on their own ids",
    );
}

/// The same partition with `manage_replica_identity = false`: the report names
/// it as a correctness gap. Its delete arrives under a null key, which
/// resolves to no document rather than to one rendered as `"null"`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn an_unmanaged_partition_without_the_key_is_reported_and_its_null_key_delete_addresses_nothing()
 {
    let (_container, pool, url, port) = keyless_partition_database().await;
    let spec = Arc::new(logs_spec());
    let capture = keyless_capture(&spec, &url, port, false);

    capture.prepare().await.unwrap();
    assert_eq!(
        identities(&pool, "logs_low").await,
        [("logs_low".to_owned(), "i".to_owned())],
        "nothing is altered when management is off",
    );
    let report = capture.inspect_pre_image(&spec.pre_images()).await.unwrap();
    let [gap] = report.gaps.as_slice() else {
        panic!("the partitioned table is a correctness gap: {report:?}");
    };
    assert_eq!(gap.missing_key, [column("id")]);
    assert!(!gap.will_manage(false));

    let changes = keyless_partition_changes(&capture, &pool).await;
    let null_key = RowKey(vec![(column("id"), GenericValue::Null)]);
    assert_eq!(
        changes,
        [
            ("upsert", row_key(1)),
            ("delete", null_key.clone()),
            ("upsert", row_key(1500)),
        ],
        "the update stays an upsert of its row; the delete can't name its row",
    );
    let builder = PgDocumentBuilder::connect(&url, Arc::clone(&spec))
        .await
        .unwrap();
    let resolved = builder
        .resolve(&table("logs"), &null_key, None, None)
        .await
        .unwrap();
    assert!(resolved.is_empty(), "{resolved:?}");
}

/// A partitioned `has_many` child whose partitioned table is `FULL` and one
/// partition on an identity index holding the link but not the primary key,
/// with management off. The partition's old row reaches the stream under the
/// parent's relation, every column flagged: the key reads null, but the link
/// is there, so a deleted child and a re-parented one still rebuild the parent
/// they left.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_keyless_child_partition_under_a_full_parent_still_rebuilds_the_parent_it_left() {
    let container = test_postgres::image()
        .with_cmd(["postgres", "-c", "wal_level=logical"])
        .start()
        .await
        .unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE users (id bigint PRIMARY KEY, email text)",
        "CREATE TABLE orders (id bigint PRIMARY KEY, user_id bigint NOT NULL, \
         code text NOT NULL) PARTITION BY RANGE (id)",
        "ALTER TABLE orders REPLICA IDENTITY FULL",
        "CREATE TABLE orders_low PARTITION OF orders FOR VALUES FROM (0) TO (1000)",
        "CREATE TABLE orders_high PARTITION OF orders FOR VALUES FROM (1000) TO (2000)",
        "CREATE UNIQUE INDEX orders_low_link ON orders_low (user_id, code)",
        "ALTER TABLE orders_low REPLICA IDENTITY USING INDEX orders_low_link",
        "INSERT INTO users VALUES (77, 'ada@x.io'), (78, 'bob@x.io')",
        "INSERT INTO orders VALUES (1, 77, 'a'), (2, 77, 'b')",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    let spec = Arc::new(users_spec());
    let capture = keyless_capture(&spec, &url, port, false);
    capture.prepare().await.unwrap();
    assert_eq!(
        identities(&pool, "orders%").await,
        [
            ("orders".to_owned(), "f".to_owned()),
            ("orders_high".to_owned(), "d".to_owned()),
            ("orders_low".to_owned(), "i".to_owned()),
        ],
        "nothing is altered when management is off",
    );
    let report = capture.inspect_pre_image(&spec.pre_images()).await.unwrap();
    let [gap] = report.gaps.as_slice() else {
        panic!("the child is a correctness gap: {report:?}");
    };
    assert_eq!(gap.missing_key, [column("id")]);
    assert!(!gap.will_manage(false));

    let mut stream = capture.live().await.unwrap();
    for statement in [
        "DELETE FROM orders WHERE id = 2",
        "UPDATE orders SET user_id = 78 WHERE id = 1",
        "INSERT INTO orders VALUES (1500, 78, 'sentinel')",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    let mut changes = Vec::new();
    while changes.len() < 3 {
        let (_, change) = tokio::time::timeout(Duration::from_secs(30), stream.next())
            .await
            .expect("timed out waiting for a change")
            .unwrap()
            .unwrap();
        changes.push(change);
    }
    let [delete, reparent, _sentinel] = changes.as_slice() else {
        unreachable!()
    };
    assert!(
        matches!(delete, ChangeEvent::Delete { .. }),
        "the delete is emitted, not skipped: {delete:?}"
    );
    assert_eq!(
        delete.key(),
        &RowKey(vec![(column("id"), GenericValue::Null)])
    );
    assert!(
        matches!(reparent, ChangeEvent::Upsert { .. }),
        "{reparent:?}"
    );
    assert_eq!(reparent.key(), &row_key(1));

    let builder = PgDocumentBuilder::connect(&url, Arc::clone(&spec))
        .await
        .unwrap();
    let resolve = async |change: &ChangeEvent| {
        let mut ids = builder
            .resolve(
                change.table(),
                change.key(),
                change.before(),
                change.after(),
            )
            .await
            .unwrap();
        ids.sort_by_key(DocumentId::rendered);
        ids
    };
    assert_eq!(
        resolve(delete).await,
        [document_id("users", 77)],
        "the deleted child's old row names its parent",
    );
    assert_eq!(
        resolve(reparent).await,
        [document_id("users", 77), document_id("users", 78)],
        "the re-parented child rebuilds the parent it left and the one it joined",
    );

    let source::document::Document::Upsert { body, .. } =
        builder.build(&document_id("users", 77)).await.unwrap()
    else {
        panic!("user 77 is still there");
    };
    let GenericValue::Map(body) = body else {
        panic!("a document is an object: {body:?}");
    };
    assert!(
        matches!(body.get("orders"), Some(GenericValue::Array(orders)) if orders.is_empty())
            || matches!(body.get("orders"), None | Some(GenericValue::Null)),
        "user 77 is rebuilt without its deleted and re-parented orders: {body:?}",
    );
}

/// [`spec`]'s `users` index alone: `orders` as its partitioned `has_many`.
fn users_spec() -> SourceSpec {
    let users = spec().schema(&index_name("users")).unwrap().clone();
    SourceSpec::new(BTreeMap::from([(index_name("users"), users)]))
}

/// `logs`, range-partitioned on `id` (the primary key), with one partition on
/// `REPLICA IDENTITY USING INDEX (code)`: legal, since a partition is an
/// ordinary table and its own unique index need not hold the partition key.
async fn keyless_partition_database() -> (test_postgres::Container, Pool, String, u16) {
    let container = test_postgres::image()
        .with_cmd(["postgres", "-c", "wal_level=logical"])
        .start()
        .await
        .unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE logs (id bigint PRIMARY KEY, code text NOT NULL) PARTITION BY RANGE (id)",
        "CREATE TABLE logs_low PARTITION OF logs FOR VALUES FROM (0) TO (1000)",
        "CREATE TABLE logs_high PARTITION OF logs FOR VALUES FROM (1000) TO (2000)",
        "CREATE UNIQUE INDEX logs_low_code ON logs_low (code)",
        "ALTER TABLE logs_low REPLICA IDENTITY USING INDEX logs_low_code",
        "INSERT INTO logs VALUES (1, 'a'), (2, 'b')",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    (container, pool, url, port)
}

fn keyless_capture(spec: &SourceSpec, url: &str, port: u16, manage: bool) -> WalChangeCapture {
    WalChangeCapture::new(
        ReplicationConfig::new(
            "127.0.0.1",
            "postgres",
            "postgres",
            "postgres",
            "flusso",
            "flusso",
        )
        .with_port(port),
        url.to_owned(),
    )
    .with_publication_management(spec.all_tables(), true)
    .with_pre_image_management(spec.pre_images(), manage)
}

/// Update row 1's identity column and delete row 2, both in the keyless
/// partition, then insert a sentinel (1500) in the other one; every change
/// read up to the sentinel, as `(op, key)`.
async fn keyless_partition_changes(
    capture: &WalChangeCapture,
    pool: &Pool,
) -> Vec<(&'static str, RowKey)> {
    let mut stream = capture.live().await.unwrap();
    for statement in [
        "UPDATE logs SET code = 'renamed' WHERE id = 1",
        "DELETE FROM logs WHERE id = 2",
        "INSERT INTO logs VALUES (1500, 'sentinel')",
    ] {
        sql::query(statement).execute(pool).await.unwrap();
    }
    let mut changes = Vec::new();
    loop {
        let (_, change) = tokio::time::timeout(Duration::from_secs(30), stream.next())
            .await
            .expect("timed out waiting for a change")
            .unwrap()
            .unwrap();
        let op = match change {
            ChangeEvent::Delete { .. } => "delete",
            _ => "upsert",
        };
        let key = change.key().clone();
        let sentinel = key == row_key(1500);
        changes.push((op, key));
        if sentinel {
            return changes;
        }
    }
}

fn logs_spec() -> SourceSpec {
    let logs = IndexSchema {
        version: 1,
        table: table("logs"),
        db_schema: DatabaseSchema::try_new("public").unwrap(),
        primary_key: Some(column("id")),
        doc_id: None,
        soft_delete: None,
        filters: None,
        fields: vec![column_field("id"), column_field("code")],
    };
    SourceSpec::new(BTreeMap::from([(index_name("logs"), logs)]))
}

/// Each relation matching `pattern` with its `relreplident`, sorted by name.
async fn identities(pool: &Pool, pattern: &str) -> Vec<(String, String)> {
    sql::query_as(
        "SELECT relname::text, relreplident::text FROM pg_class \
         WHERE relname LIKE $1 AND relkind IN ('r', 'p') ORDER BY relname",
    )
    .bind(pattern)
    .fetch_all(pool)
    .await
    .unwrap()
}

fn spec() -> SourceSpec {
    let events = IndexSchema {
        version: 1,
        table: table("events"),
        db_schema: DatabaseSchema::try_new("public").unwrap(),
        primary_key: Some(column("id")),
        doc_id: None,
        soft_delete: None,
        filters: None,
        fields: vec![column_field("id"), column_field("name")],
    };
    let orders = Field {
        field: FieldName::try_new("orders").unwrap(),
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
            fields: vec![column_field("id")],
            indexed: true,
            on: vec![],
        })),
    };
    let users = IndexSchema {
        version: 1,
        table: table("users"),
        db_schema: DatabaseSchema::try_new("public").unwrap(),
        primary_key: Some(column("id")),
        doc_id: None,
        soft_delete: None,
        filters: None,
        fields: vec![column_field("id"), column_field("email"), orders],
    };
    SourceSpec::new(BTreeMap::from([
        (index_name("events"), events),
        (index_name("users"), users),
    ]))
}

fn column_field(name: &str) -> Field {
    Field {
        field: FieldName::try_new(name).unwrap(),
        options: Default::default(),
        emit: true,
        source: FieldSource::Column(Column {
            column: column(name),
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

fn document_id(index: &str, id: i64) -> DocumentId {
    DocumentId {
        index: index_name(index),
        key: row_key(id),
    }
}

fn row_key(id: i64) -> RowKey {
    RowKey(vec![(column("id"), GenericValue::BigInt(id))])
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

/// The batched build over a hash-partitioned root is never JIT-compiled
/// (issue #335). Over 16 partitions its estimate passes `jit_above_cost` at a
/// few hundred keys: the root's index is planned once per partition, and
/// every relation subquery with it. A JIT compilation then costs more than
/// the lookup it compiles, on every execution. The builder's sessions run
/// with `jit = off`.
///
/// `auto_explain` logs the executed statement's `EXPLAIN (ANALYZE, FORMAT
/// JSON)`, which has a `JIT` entry when it was compiled.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_batched_build_on_a_partitioned_root_is_not_jit_compiled() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    let (jit_available,): (bool,) = sql::query_as("SELECT pg_jit_available()")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(
        jit_available,
        "the image compiles with JIT, or the test proves nothing"
    );
    for statement in [
        "CREATE TABLE accounts (id int PRIMARY KEY, name text, status text NOT NULL, \
         deleted boolean NOT NULL DEFAULT false) PARTITION BY HASH (id)",
        "DO $$ BEGIN FOR i IN 0..15 LOOP EXECUTE format('CREATE TABLE accounts_%s \
         PARTITION OF accounts FOR VALUES WITH (MODULUS 16, REMAINDER %s)', i, i); \
         END LOOP; END $$",
        "CREATE TABLE orders (id int PRIMARY KEY, account_id int NOT NULL, label text)",
        "CREATE TABLE notes (id int PRIMARY KEY, account_id int NOT NULL, body text)",
        "CREATE INDEX ON orders (account_id)",
        "CREATE INDEX ON notes (account_id)",
        "INSERT INTO accounts SELECT g, 'account ' || g, \
         CASE WHEN g % 10 = 0 THEN 'archived' ELSE 'active' END, g % 17 = 0 \
         FROM generate_series(1, 200000) g",
        "INSERT INTO orders SELECT g, g % 200000 + 1, 'order ' || g \
         FROM generate_series(1, 400000) g",
        "INSERT INTO notes SELECT g, g % 200000 + 1, 'note ' || g \
         FROM generate_series(1, 400000) g",
        "ANALYZE",
        // Every connection opened from here on, the builder's, logs the plan
        // of each statement it runs.
        "ALTER DATABASE postgres SET session_preload_libraries = 'auto_explain'",
        "ALTER DATABASE postgres SET auto_explain.log_min_duration = 0",
        "ALTER DATABASE postgres SET auto_explain.log_analyze = on",
        "ALTER DATABASE postgres SET auto_explain.log_format = 'json'",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }

    let yaml = "
version: 1
table: accounts
primary_key: id
soft_delete:
  column: deleted
filters:
  - { column: status, op: eq, value: active }
fields:
  - keyword: name
    required: false
  - has_many: orders
    table: orders
    foreign_key: account_id
    primary_key: id
    fields:
      - keyword: label
        required: false
  - has_many: notes
    table: notes
    foreign_key: account_id
    primary_key: id
    fields:
      - text: body
        required: false
";
    let schema = IndexSchema::try_from(SchemaYaml::try_parse(yaml).unwrap()).unwrap();
    let spec = SourceSpec::new(BTreeMap::from([(index_name("accounts"), schema)]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();
    let ids: Vec<DocumentId> = (0..256)
        .map(|n| DocumentId {
            index: index_name("accounts"),
            key: RowKey(vec![(column("id"), GenericValue::Int(n * 781 + 1))]),
        })
        .collect();
    let built = builder.build_many(&ids).await.unwrap();
    assert_eq!(built.len(), ids.len());

    let plans = logged_plans(&container, 1, |text| {
        text.contains("\"public\".\"accounts\"") && text.contains("LATERAL")
    })
    .await;
    let [plan] = plans.as_slice() else {
        panic!("expected the one batched statement's plan, got {plans:#?}");
    };
    let (jit_above_cost,): (String,) = sql::query_as("SHOW jit_above_cost")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(
        plan["Plan"]["Total Cost"].as_f64().unwrap() > jit_above_cost.parse::<f64>().unwrap(),
        "an estimate of {} would not be JIT-compiled anyway, so the test proves nothing",
        plan["Plan"]["Total Cost"],
    );
    assert!(
        plan.get("JIT").is_none(),
        "the batched build was JIT-compiled (estimated cost {}): {:#}",
        plan["Plan"]["Total Cost"],
        plan["JIT"],
    );
}

/// A batch over a root partitioned by its key reads only the partitions its
/// keys live in, under a generic plan too (issues #335, #641). The builder's
/// sessions are forced to generic plans and `auto_explain` logs each executed
/// plan.
///
/// - A batch under eight ids, or under a quarter of the root's partitions,
///   is joined: Postgres prunes at run time for a key list it can see
///   element by element, so the plan reports the partitions it left out.
///   One, three and seven ids on roots of ten and eight partitions, 15 on
///   one of 64.
/// - From there on each id is looked up per key: a nested loop from the keys
///   into the partitions' primary key indexes, one probe per id, the
///   partitions no key names never executed. Eight ids are written as a
///   constructor, 16 and 24 as array parameters (three distinct keys, so
///   most partitions hold none).
///
/// Each batch is sent as keys of the column's kind and of another.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_batch_is_pruned_to_its_keys_partitions_under_a_generic_plan() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE ranged (id int PRIMARY KEY, name text) PARTITION BY RANGE (id)",
        "DO $$ BEGIN FOR i IN 0..9 LOOP EXECUTE format('CREATE TABLE ranged_%s PARTITION OF \
         ranged FOR VALUES FROM (%s) TO (%s)', i, i * 3000, (i + 1) * 3000); END LOOP; END $$",
        "CREATE TABLE hashed (id int PRIMARY KEY, name text) PARTITION BY HASH (id)",
        "DO $$ BEGIN FOR i IN 0..7 LOOP EXECUTE format('CREATE TABLE hashed_%s PARTITION OF \
         hashed FOR VALUES WITH (MODULUS 8, REMAINDER %s)', i, i); END LOOP; END $$",
        "INSERT INTO ranged SELECT g, 'n' || g FROM generate_series(0, 29999) g",
        "INSERT INTO hashed SELECT g, 'n' || g FROM generate_series(0, 29999) g",
        "CREATE TABLE wide (id int PRIMARY KEY, name text) PARTITION BY HASH (id)",
        "DO $$ BEGIN FOR i IN 0..63 LOOP EXECUTE format('CREATE TABLE wide_%s PARTITION OF \
         wide FOR VALUES WITH (MODULUS 64, REMAINDER %s)', i, i); END LOOP; END $$",
        "INSERT INTO wide SELECT g, 'n' || g FROM generate_series(0, 199999) g",
        "ANALYZE",
        "ALTER DATABASE postgres SET plan_cache_mode = force_generic_plan",
        "ALTER DATABASE postgres SET session_preload_libraries = 'auto_explain'",
        "ALTER DATABASE postgres SET auto_explain.log_min_duration = 0",
        "ALTER DATABASE postgres SET auto_explain.log_analyze = on",
        "ALTER DATABASE postgres SET auto_explain.log_format = 'json'",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    let schema = |table: &str| {
        IndexSchema::try_from(
            SchemaYaml::try_parse(
                format!(
                    "version: 1\ntable: {table}\nprimary_key: id\nfields:\n  - keyword: name\n    required: false\n"
                )
                .as_str(),
            )
            .unwrap(),
        )
        .unwrap()
    };
    let spec = SourceSpec::new(BTreeMap::from([
        (index_name("ranged"), schema("ranged")),
        (index_name("hashed"), schema("hashed")),
        (index_name("wide"), schema("wide")),
    ]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();
    let one = [5];
    let small = [3, 5, 8];
    let seven: Vec<i32> = (1..=7).collect();
    let fifteen: Vec<i32> = (1..=15).collect();
    let repeated = |ids: usize| -> Vec<i32> { small.iter().copied().cycle().take(ids).collect() };
    let (eight, sixteen, large) = (repeated(8), repeated(16), repeated(24));
    let int = |key: i32| GenericValue::Int(key);
    let bigint = |key: i32| GenericValue::BigInt(i64::from(key));
    let kinds: [fn(i32) -> GenericValue; 2] = [int, bigint];
    // Each table's partitions, the batches joined on it and the ones looked
    // up per key.
    let tables: [(&str, usize, Vec<&[i32]>, Vec<&[i32]>); 3] = [
        (
            "ranged",
            10,
            vec![&one, &small, &seven],
            vec![&eight, &large],
        ),
        (
            "hashed",
            8,
            vec![&one, &small, &seven],
            vec![&eight, &large],
        ),
        ("wide", 64, vec![&one, &fifteen], vec![&sixteen, &large]),
    ];
    // Each batch's table, partitions, ids, and the most partitions its keys
    // live in when it is looked up per key.
    let mut expected = Vec::new();
    for (table, partitions, joined, per_key) in &tables {
        let batches = joined
            .iter()
            .map(|keys| (*keys, None))
            .chain(per_key.iter().map(|keys| (*keys, Some(small.len()))));
        for (keys, holding) in batches {
            for kind in kinds {
                let ids: Vec<DocumentId> = keys
                    .iter()
                    .map(|key| DocumentId {
                        index: index_name(table),
                        key: RowKey(vec![(column("id"), kind(*key))]),
                    })
                    .collect();
                for _ in 0..3 {
                    let built = builder.build_many(&ids).await.unwrap();
                    assert_eq!(built.len(), ids.len());
                    for (document, key) in built.iter().zip(keys) {
                        let source::document::Document::Upsert { body, .. } = document else {
                            panic!("{table}: id {key} names a row: {document:?}");
                        };
                        assert!(
                            format!("{body:?}").contains(&format!("\"n{key}\"")),
                            "{table}: id {key} builds its row: {body:?}"
                        );
                    }
                    expected.push((*table, *partitions, ids.len(), holding));
                }
            }
        }
    }

    let plans = logged_plans(&container, expected.len(), |text| {
        text.contains("json_build_object")
    })
    .await;
    assert_eq!(
        plans.len(),
        expected.len(),
        "every batch's plan: {plans:#?}"
    );
    fn removed(plan: &serde_json::Value) -> i64 {
        plan["Subplans Removed"].as_i64().unwrap_or(0)
            + plan["Plans"]
                .as_array()
                .into_iter()
                .flatten()
                .map(removed)
                .sum::<i64>()
    }
    for (plan, (table, partitions, ids, holding)) in plans.iter().zip(expected) {
        let text = plan["Query Text"].as_str().unwrap();
        let case = format!("{table}, {ids} ids");
        assert!(
            text.contains(&format!("\"public\".\"{table}\"")),
            "{case}: not the batch's statement: {text}"
        );
        let Some(holding) = holding else {
            assert!(
                text.contains("= ANY(ARRAY[") && !text.contains("LATERAL"),
                "{case}: a batch this small is joined: {text}"
            );
            assert!(
                removed(&plan["Plan"]) > 0,
                "{case}: no partition pruned: {:#}",
                plan["Plan"]
            );
            continue;
        };
        assert_looked_up_per_key(plan, table, ids, (holding, partitions), &case);
    }
}

/// Asserts `plan` looks each of `ids` keys up on its own in `table`'s
/// partitions: a statement with a lateral, run as a nested loop and no hash
/// or merge join, every partition it executed read through its primary key
/// index, one probe per id, at most `read` of the `of` partitions executed
/// and the others never.
fn assert_looked_up_per_key(
    plan: &serde_json::Value,
    table: &str,
    ids: usize,
    (read, of): (usize, usize),
    case: &str,
) {
    fn nodes<'p>(plan: &'p serde_json::Value, found: &mut Vec<&'p serde_json::Value>) {
        found.push(plan);
        for child in plan["Plans"].as_array().into_iter().flatten() {
            nodes(child, found);
        }
    }
    let text = plan["Query Text"].as_str().unwrap();
    assert!(
        text.contains(&format!("\"public\".\"{table}\"")) && text.contains("LATERAL"),
        "{case}: not the batch's statement: {text}"
    );
    let mut all = Vec::new();
    nodes(&plan["Plan"], &mut all);
    assert!(
        all.iter().any(|node| node["Node Type"] == "Nested Loop")
            && !all
                .iter()
                .any(|node| matches!(node["Node Type"].as_str(), Some("Hash Join" | "Merge Join"))),
        "{case}: not a nested loop from the keys: {:#}",
        plan["Plan"]
    );
    let loops = |scan: &serde_json::Value| scan["Actual Loops"].as_u64().unwrap();
    let (executed, never): (Vec<&serde_json::Value>, Vec<&serde_json::Value>) = all
        .iter()
        .copied()
        .filter(|node| {
            node["Relation Name"]
                .as_str()
                .is_some_and(|name| name.starts_with(table))
        })
        .partition(|scan| loops(scan) > 0);
    for scan in &executed {
        let through_the_key = scan["Node Type"] == "Index Scan"
            && scan["Index Name"]
                .as_str()
                .is_some_and(|name| name.ends_with("_pkey"));
        assert!(
            through_the_key,
            "{case}: a partition read past its primary key: {scan:#}"
        );
    }
    assert_eq!(
        executed.iter().map(|scan| loops(scan)).sum::<u64>(),
        u64::try_from(ids).unwrap(),
        "{case}: one probe per id: {:#}",
        plan["Plan"]
    );
    assert!(
        executed.len() <= read && never.len() >= of - read,
        "{case}: {} partitions read, {} never executed: {:#}",
        executed.len(),
        never.len(),
        plan["Plan"]
    );
}

/// A batch on a root partitioned by its one key column stays a probe per id
/// when Postgres plans it for its keys (issue #641): under `auto` a
/// statement's first plans are custom ones, which see how many keys the
/// array holds. With 512 keys against 30,000 rows the planner would rather
/// read every partition once and hash it against the keys; the lateral's
/// `OFFSET 0` is what stops it, and for one key column this is the guard
/// that fails without it (the generic-plan guards above don't: a generic
/// plan takes an array for ten keys and probes either way).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_large_batch_of_one_column_is_a_probe_per_key_under_a_custom_plan() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE ranged (id int PRIMARY KEY, name text) PARTITION BY RANGE (id)",
        "DO $$ BEGIN FOR i IN 0..9 LOOP EXECUTE format('CREATE TABLE ranged_%s PARTITION OF \
         ranged FOR VALUES FROM (%s) TO (%s)', i, i * 3000, (i + 1) * 3000); END LOOP; END $$",
        "CREATE TABLE hashed (id int PRIMARY KEY, name text) PARTITION BY HASH (id)",
        "DO $$ BEGIN FOR i IN 0..7 LOOP EXECUTE format('CREATE TABLE hashed_%s PARTITION OF \
         hashed FOR VALUES WITH (MODULUS 8, REMAINDER %s)', i, i); END LOOP; END $$",
        "INSERT INTO ranged SELECT g, 'n' || g FROM generate_series(0, 29999) g",
        "INSERT INTO hashed SELECT g, 'n' || g FROM generate_series(0, 29999) g",
        "ANALYZE",
        "ALTER DATABASE postgres SET plan_cache_mode = auto",
        "ALTER DATABASE postgres SET session_preload_libraries = 'auto_explain'",
        "ALTER DATABASE postgres SET auto_explain.log_min_duration = 0",
        "ALTER DATABASE postgres SET auto_explain.log_analyze = on",
        "ALTER DATABASE postgres SET auto_explain.log_format = 'json'",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    let schema = |table: &str| {
        IndexSchema::try_from(
            SchemaYaml::try_parse(
                format!(
                    "version: 1\ntable: {table}\nprimary_key: id\nfields:\n  - keyword: name\n    required: false\n"
                )
                .as_str(),
            )
            .unwrap(),
        )
        .unwrap()
    };
    let spec = SourceSpec::new(BTreeMap::from([
        (index_name("ranged"), schema("ranged")),
        (index_name("hashed"), schema("hashed")),
    ]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();
    let mut expected = Vec::new();
    for (table, partitions) in [("ranged", 10), ("hashed", 8)] {
        for size in [64, 512] {
            // Spread over the whole key range, so over every partition.
            let keys: Vec<i32> = (0..size).map(|n| n * (30_000 / size)).collect();
            let ids: Vec<DocumentId> = keys
                .iter()
                .map(|key| DocumentId {
                    index: index_name(table),
                    key: RowKey(vec![(column("id"), GenericValue::Int(*key))]),
                })
                .collect();
            let built = builder.build_many(&ids).await.unwrap();
            assert_eq!(built.len(), ids.len());
            for (document, key) in built.iter().zip(&keys) {
                let source::document::Document::Upsert { body, .. } = document else {
                    panic!("{table}: id {key} names a row: {document:?}");
                };
                assert!(
                    format!("{body:?}").contains(&format!("\"n{key}\"")),
                    "{table}: id {key} builds its row: {body:?}"
                );
            }
            expected.push((table, partitions, ids.len()));
        }
    }

    let plans = logged_plans(&container, expected.len(), |text| {
        text.contains("json_build_object")
    })
    .await;
    assert_eq!(
        plans.len(),
        expected.len(),
        "every batch's plan: {plans:#?}"
    );
    for (plan, (table, partitions, ids)) in plans.iter().zip(expected) {
        let case = format!("{table}, {ids} ids, a custom plan");
        assert_looked_up_per_key(plan, table, ids, (partitions, partitions), &case);
    }
}

/// A database for the one-column guards below: its sessions forced to
/// generic plans, `auto_explain` logging each executed plan as JSON.
async fn explained(setup: &[&str]) -> (test_postgres::Container, String) {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    let settings = [
        "ALTER DATABASE postgres SET plan_cache_mode = force_generic_plan",
        "ALTER DATABASE postgres SET session_preload_libraries = 'auto_explain'",
        "ALTER DATABASE postgres SET auto_explain.log_min_duration = 0",
        "ALTER DATABASE postgres SET auto_explain.log_analyze = on",
        "ALTER DATABASE postgres SET auto_explain.log_format = 'json'",
    ];
    for statement in setup.iter().chain(&settings) {
        sql::query(*statement).execute(&pool).await.unwrap();
    }
    (container, url)
}

/// A builder over `table`, keyed by `id`, reading `name`.
async fn named_builder(url: &str, table: &str) -> PgDocumentBuilder {
    let schema = IndexSchema::try_from(
        SchemaYaml::try_parse(
            format!(
                "version: 1\ntable: {table}\nprimary_key: id\nfields:\n  - keyword: name\n    required: false\n"
            )
            .as_str(),
        )
        .unwrap(),
    )
    .unwrap();
    let spec = SourceSpec::new(BTreeMap::from([(index_name(table), schema)]));
    PgDocumentBuilder::connect(url, Arc::new(spec))
        .await
        .unwrap()
}

/// Builds `keys` of `table` as one batch and asserts each document is the
/// one a single build of its id gives.
async fn build_as_alone(builder: &PgDocumentBuilder, table: &str, keys: &[i32]) {
    let ids: Vec<DocumentId> = keys
        .iter()
        .map(|key| DocumentId {
            index: index_name(table),
            key: RowKey(vec![(column("id"), GenericValue::Int(*key))]),
        })
        .collect();
    let batch = builder.build_many(&ids).await.unwrap();
    assert_eq!(batch.len(), ids.len());
    for (id, built) in ids.iter().zip(&batch) {
        let single = builder.build(id).await.unwrap();
        assert!(
            matches!(built, source::document::Document::Upsert { .. }),
            "{id:?} names a row: {built:?}"
        );
        assert_eq!(format!("{built:?}"), format!("{single:?}"), "{id:?}");
    }
}

/// The batched statements over `table` the server logged, in order: the
/// single builds beside them compare the key with one placeholder.
async fn batch_plans(
    container: &test_postgres::Container,
    table: &str,
    expected: usize,
) -> Vec<serde_json::Value> {
    let plans = logged_plans(container, expected, |text| {
        text.contains(&format!("\"public\".\"{table}\""))
            && ["= ANY(", "LATERAL"].iter().any(|part| text.contains(part))
    })
    .await;
    assert_eq!(plans.len(), expected, "a statement a batch: {plans:#?}");
    plans
}

fn is_joined(plan: &serde_json::Value) -> bool {
    let text = plan["Query Text"].as_str().unwrap();
    text.contains("= ANY(ARRAY[") && !text.contains("LATERAL")
}

/// A root whose partitions hold a few pages is joined at every size (issue
/// #641): a probe of a partition that small is planned as a sequential scan
/// of it, so a lookup per key would filter the whole partition for every id.
/// A builder keeps a root's partitions and their size for an interval: the
/// builder that found the root small keeps joining it after it has grown and
/// been analysed, and looks the same batch up per key once it reads the size
/// again, as a builder started then does. One handle of the builder never
/// reads the size again here and another always does, both over one cache.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_root_of_small_partitions_is_joined_until_its_size_is_read_again() {
    let (container, url) = explained(&[
        "CREATE TABLE small (id int PRIMARY KEY, name text) PARTITION BY HASH (id)",
        "DO $$ BEGIN FOR i IN 0..3 LOOP EXECUTE format('CREATE TABLE small_%s PARTITION OF \
         small FOR VALUES WITH (MODULUS 4, REMAINDER %s)', i, i); END LOOP; END $$",
        "INSERT INTO small SELECT g, 'n' || g FROM generate_series(0, 999) g",
        "ANALYZE",
    ])
    .await;
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    // 64 ids: past the eight from which four partitions are looked up per key.
    let keys: Vec<i32> = (0..64).map(|n| n * 15).collect();

    let early = named_builder(&url, "small")
        .await
        .with_root_size_refresh(std::time::Duration::from_secs(86_400));
    build_as_alone(&early, "small", &keys).await;
    for statement in [
        "INSERT INTO small SELECT g, 'n' || g FROM generate_series(1000, 39999) g",
        "ANALYZE",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    build_as_alone(&early, "small", &keys).await;
    let late = named_builder(&url, "small").await;
    build_as_alone(&late, "small", &keys).await;
    let rereading = early
        .clone()
        .with_root_size_refresh(std::time::Duration::ZERO);
    build_as_alone(&rereading, "small", &keys).await;
    build_as_alone(&early, "small", &keys).await;

    let plans = batch_plans(&container, "small", 5).await;
    for (plan, case) in plans.iter().zip(["while small", "grown, the same builder"]) {
        assert!(is_joined(plan), "{case}: {}", plan["Query Text"]);
    }
    for (plan, case) in plans[2..].iter().zip([
        "grown, a new builder",
        "grown, its size read again",
        "grown, the first builder after that read",
    ]) {
        assert_looked_up_per_key(plan, "small", keys.len(), (4, 4), case);
    }
}

/// A root partitioned on two levels counts its leaves (issue #641): two
/// ranges of twenty hash partitions each are forty partitions, so a batch is
/// looked up per key from ten ids. Counted as its two ranges it would be
/// from eight, and with the two ranges beside the leaves from eleven.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_root_partitioned_on_two_levels_is_cut_by_its_leaves() {
    let (container, url) = explained(&[
        "CREATE TABLE nested (id int PRIMARY KEY, name text) PARTITION BY RANGE (id)",
        "DO $$ BEGIN FOR r IN 0..1 LOOP \
         EXECUTE format('CREATE TABLE nested_%s PARTITION OF nested FOR VALUES FROM (%s) TO (%s) \
         PARTITION BY HASH (id)', r, r * 60000, (r + 1) * 60000); \
         FOR h IN 0..19 LOOP EXECUTE format('CREATE TABLE nested_%s_%s PARTITION OF nested_%s \
         FOR VALUES WITH (MODULUS 20, REMAINDER %s)', r, h, r, h); END LOOP; \
         END LOOP; END $$",
        "INSERT INTO nested SELECT g, 'n' || g FROM generate_series(0, 119999) g",
        "ANALYZE",
    ])
    .await;
    let builder = named_builder(&url, "nested").await;
    // Ids of both ranges.
    let keys = |ids: i32| -> Vec<i32> { (0..ids).map(|n| n * 12_347).collect() };
    for ids in [9, 10] {
        build_as_alone(&builder, "nested", &keys(ids)).await;
    }

    let plans = batch_plans(&container, "nested", 2).await;
    assert!(is_joined(&plans[0]), "9 ids: {}", plans[0]["Query Text"]);
    assert_looked_up_per_key(&plans[1], "nested", 10, (10, 40), "10 ids");
}

/// A partitioned root keyed by one column it isn't partitioned by keeps the
/// joined form at every size (issue #641): no key names a partition, so a
/// lookup per key would probe every partition once per key. Its batches are
/// one `= ANY(…)` over the root, the row of a key several rows share picked
/// by `DISTINCT ON`, and build what a single build of each id builds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_shared_key_of_one_column_on_a_partitioned_root_is_joined() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE regional (id int, region int, name text, PRIMARY KEY (id, region)) \
         PARTITION BY HASH (region)",
        "DO $$ BEGIN FOR i IN 0..7 LOOP EXECUTE format('CREATE TABLE regional_%s PARTITION OF \
         regional FOR VALUES WITH (MODULUS 8, REMAINDER %s)', i, i); END LOOP; END $$",
        "INSERT INTO regional SELECT g, g % 50, 'n' || g || 'r' || g % 50 \
         FROM generate_series(0, 19999) g",
        // Ids below 100 live in a second region too: of the rows sharing an
        // id, the one of the lower region builds.
        "INSERT INTO regional SELECT g, g % 50 + 50, 'n' || g || 'r' || g % 50 + 50 \
         FROM generate_series(0, 99) g",
        "ANALYZE",
        "ALTER DATABASE postgres SET session_preload_libraries = 'auto_explain'",
        "ALTER DATABASE postgres SET auto_explain.log_min_duration = 0",
        "ALTER DATABASE postgres SET auto_explain.log_analyze = on",
        "ALTER DATABASE postgres SET auto_explain.log_format = 'json'",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    let schema = IndexSchema::try_from(
        SchemaYaml::try_parse(
            "version: 1\ntable: regional\nprimary_key: id\nfields:\n  - keyword: name\n    required: false\n",
        )
        .unwrap(),
    )
    .unwrap();
    let spec = SourceSpec::new(BTreeMap::from([(index_name("regional"), schema)]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();

    let sizes = [2usize, 15, 16, 40];
    for size in sizes {
        let ids: Vec<DocumentId> = (0..size)
            .map(|n| {
                // Shared ids, unshared ones, and one no row has.
                let key = match n % 3 {
                    0 => i32::try_from(n).unwrap(),
                    1 => 5_000 + i32::try_from(n).unwrap() * 37,
                    _ => 1_000_000 + i32::try_from(n).unwrap(),
                };
                DocumentId {
                    index: index_name("regional"),
                    key: RowKey(vec![(column("id"), GenericValue::Int(key))]),
                }
            })
            .collect();
        let batch = builder.build_many(&ids).await.unwrap();
        assert_eq!(batch.len(), ids.len());
        for (id, built) in ids.iter().zip(&batch) {
            let single = builder.build(id).await.unwrap();
            assert_eq!(
                format!("{built:?}"),
                format!("{single:?}"),
                "a batch of {size}: {id:?}"
            );
        }
        let source::document::Document::Upsert { body, .. } = &batch[0] else {
            panic!("id 0 names a row: {:?}", batch[0]);
        };
        assert!(
            format!("{body:?}").contains("\"n0r0\""),
            "the row of the lower region builds: {body:?}"
        );
    }

    let plans = logged_plans(&container, sizes.len(), |text| {
        text.contains("\"public\".\"regional\"")
            && ["ANY(", "unnest", "LATERAL"]
                .iter()
                .any(|part| text.contains(part))
    })
    .await;
    assert_eq!(plans.len(), sizes.len(), "a statement a batch: {plans:#?}");
    for plan in &plans {
        let text = plan["Query Text"].as_str().unwrap();
        assert!(
            text.contains("SELECT DISTINCT ON (\"root\".\"id\")")
                && text.contains("\"root\".\"id\" = ANY(ARRAY[")
                && !text.contains("LATERAL"),
            "a shared key is joined: {text}"
        );
    }
}

/// A hop of several keys on a table partitioned by the column it compares
/// writes them as placeholders, and its plan, generic too, reads only the
/// partitions they fall in; on a table partitioned by another column the
/// placeholders prune nothing, so it takes one array parameter (issue #623).
/// A color in three fars reaches the junction with three far keys: `by_far`
/// partitions it by `far`, `by_parent` by `parent`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_hop_of_several_keys_is_pruned_where_its_table_is_partitioned_by_them() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE parents (id int PRIMARY KEY)",
        "CREATE TABLE colors (id int PRIMARY KEY)",
        "CREATE TABLE fars (id int PRIMARY KEY, color int NOT NULL)",
        "CREATE TABLE by_far (parent int, far int, PRIMARY KEY (parent, far)) \
         PARTITION BY HASH (far)",
        "CREATE TABLE by_parent (parent int, far int, PRIMARY KEY (parent, far)) \
         PARTITION BY HASH (parent)",
        "DO $$ BEGIN FOR i IN 0..7 LOOP \
           EXECUTE format('CREATE TABLE by_far_%s PARTITION OF by_far \
             FOR VALUES WITH (MODULUS 8, REMAINDER %s)', i, i); \
           EXECUTE format('CREATE TABLE by_parent_%s PARTITION OF by_parent \
             FOR VALUES WITH (MODULUS 8, REMAINDER %s)', i, i); \
         END LOOP; END $$",
        "INSERT INTO parents SELECT g FROM generate_series(1, 20) g",
        "INSERT INTO colors SELECT g FROM generate_series(0, 9) g",
        "INSERT INTO fars SELECT g, g % 10 FROM generate_series(1, 30) g",
        "INSERT INTO by_far SELECT g % 20 + 1, g FROM generate_series(1, 30) g",
        "INSERT INTO by_parent SELECT g % 20 + 1, g FROM generate_series(1, 30) g",
        "ANALYZE",
        "ALTER DATABASE postgres SET plan_cache_mode = force_generic_plan",
        "ALTER DATABASE postgres SET session_preload_libraries = 'auto_explain'",
        "ALTER DATABASE postgres SET auto_explain.log_min_duration = 0",
        "ALTER DATABASE postgres SET auto_explain.log_analyze = on",
        "ALTER DATABASE postgres SET auto_explain.log_format = 'json'",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    let schema = |junction: &str| {
        IndexSchema::try_from(
            SchemaYaml::try_parse(&format!(
                "
version: 1
table: parents
primary_key: id
fields:
  - integer: id
    required: true
  - many_to_many: fars
    table: fars
    through:
      table: {junction}
      left_key: parent
      right_key: far
    primary_key: id
    fields:
      - belongs_to: color
        table: colors
        column: color
        primary_key: id
        fields:
          - integer: id
            required: false
"
            ))
            .unwrap(),
        )
        .unwrap()
    };
    let spec = SourceSpec::new(BTreeMap::from([
        (index_name("by_far"), schema("by_far")),
        (index_name("by_parent"), schema("by_parent")),
    ]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();
    let mut resolved = builder
        .resolve(
            &table("colors"),
            &RowKey(vec![(column("id"), GenericValue::Int(1))]),
            None,
            None,
        )
        .await
        .unwrap();
    resolved.sort_by_key(|id| format!("{id:?}"));
    let parents = |index: &str| -> Vec<DocumentId> {
        [2, 12]
            .into_iter()
            .map(|key| DocumentId {
                index: index_name(index),
                key: RowKey(vec![(column("id"), GenericValue::Int(key))]),
            })
            .collect()
    };
    let mut expected = [parents("by_far"), parents("by_parent")].concat();
    expected.sort_by_key(|id| format!("{id:?}"));
    assert_eq!(
        resolved, expected,
        "fars 1, 11 and 21 link parents 2 and 12"
    );

    let plans = logged_plans(&container, 2, |text| {
        text.contains("= ANY(") && (text.contains("\"by_far\"") || text.contains("\"by_parent\""))
    })
    .await;
    let plan = |junction: &str| {
        plans
            .iter()
            .find(|plan| {
                plan["Query Text"]
                    .as_str()
                    .is_some_and(|text| text.contains(&format!("\"{junction}\"")))
            })
            .unwrap_or_else(|| panic!("no plan of a lookup on {junction}: {plans:#?}"))
    };
    fn removed(plan: &serde_json::Value) -> i64 {
        plan["Subplans Removed"].as_i64().unwrap_or(0)
            + plan["Plans"]
                .as_array()
                .into_iter()
                .flatten()
                .map(removed)
                .sum::<i64>()
    }
    let by_far = plan("by_far");
    assert!(
        by_far["Query Text"].as_str().unwrap().contains("ARRAY["),
        "placeholders on a table partitioned by the column compared: {by_far:#}"
    );
    assert!(
        removed(&by_far["Plan"]) >= 5,
        "three keys read at most three of eight partitions: {:#}",
        by_far["Plan"]
    );
    let by_parent = plan("by_parent");
    assert!(
        !by_parent["Query Text"].as_str().unwrap().contains("ARRAY["),
        "one array parameter on a table partitioned by another column: {by_parent:#}"
    );
}

/// Ids keyed by several columns over a root partitioned on one of them are
/// built in one statement per chunk that looks each key up on its own
/// (issue #633): a nested loop from the requested keys into the partitions'
/// primary key indexes, one probe per id, the partitions no key names never
/// executed. Under custom plans (`auto`, each statement text run once) and
/// generic ones alike, with the keys as a constructor (15 ids) and as array
/// parameters, of one kind and of two, from many tenants and from four, on a
/// root whose key is unique and on one whose rows share it.
///
/// The roots hold about 3,000 rows a partition: on partitions of a few pages
/// the planner reads some sequentially, in a single build too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn ids_of_several_columns_on_a_partitioned_root_are_pruned_under_a_generic_plan() {
    const PARTITIONS: usize = 64;
    const TENANTS: i32 = 500;
    let container = test_postgres::image()
        .with_cmd([
            "postgres",
            "-c",
            "shared_preload_libraries=pg_stat_statements,auto_explain",
        ])
        .start()
        .await
        .unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE EXTENSION pg_stat_statements",
        "CREATE TABLE tenanted (tenant int, id int, name text, PRIMARY KEY (tenant, id)) \
         PARTITION BY HASH (tenant)",
        "CREATE TABLE versioned (tenant int, id int, seq int, name text, \
         PRIMARY KEY (tenant, id, seq)) PARTITION BY HASH (tenant)",
        "DO $$ BEGIN FOR i IN 0..63 LOOP \
         EXECUTE format('CREATE TABLE tenanted_%s PARTITION OF tenanted \
         FOR VALUES WITH (MODULUS 64, REMAINDER %s)', i, i); \
         EXECUTE format('CREATE TABLE versioned_%s PARTITION OF versioned \
         FOR VALUES WITH (MODULUS 64, REMAINDER %s)', i, i); \
         END LOOP; END $$",
        "INSERT INTO tenanted SELECT g % 500, g, 'n' || g || 's0' \
         FROM generate_series(0, 199999) g",
        "INSERT INTO versioned SELECT g % 500, g, seq, 'n' || g || 's' || seq \
         FROM generate_series(0, 99999) g, generate_series(0, 1) seq",
        "ANALYZE",
        "ALTER DATABASE postgres SET auto_explain.log_min_duration = 0",
        "ALTER DATABASE postgres SET auto_explain.log_analyze = on",
        "ALTER DATABASE postgres SET auto_explain.log_format = 'json'",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }

    struct Batch {
        name: &'static str,
        keys: Vec<(GenericValue, i32)>,
        /// The most partitions its tenants live in.
        partitions: usize,
    }
    let of = |g: i32| (GenericValue::Int(g % TENANTS), g);
    let two_kinds = |g: i32| match g % 2 {
        0 => of(g),
        _ => (GenericValue::BigInt(i64::from(g % TENANTS)), g),
    };
    let batches = [
        Batch {
            name: "15 ids of two kinds, as a constructor",
            keys: (0..15).map(|n| two_kinds(n * 1_237)).collect(),
            partitions: 15,
        },
        Batch {
            name: "16 ids, as parameters",
            keys: (0..16).map(|n| of(n * 1_237)).collect(),
            partitions: 16,
        },
        Batch {
            name: "40 ids of two kinds, as parameters",
            keys: (0..40).map(|n| two_kinds(n * 1_237)).collect(),
            partitions: 40,
        },
        Batch {
            name: "512 ids of many tenants",
            keys: (0..512).map(|n| of(n * 193)).collect(),
            partitions: PARTITIONS,
        },
        Batch {
            name: "512 ids of four tenants",
            keys: (0..512).map(|n| of(n % 4 + TENANTS * (n / 4))).collect(),
            partitions: 4,
        },
    ];

    let schema = |table: &str| {
        IndexSchema::try_from(
            SchemaYaml::try_parse(&format!(
                "version: 1\ntable: {table}\nprimary_key: id\nfields:\n  - keyword: name\n    required: false\n"
            ))
            .unwrap(),
        )
        .unwrap()
    };
    let tables = ["tenanted", "versioned"];
    let spec = Arc::new(SourceSpec::new(
        tables
            .iter()
            .map(|table| (index_name(table), schema(table)))
            .collect::<BTreeMap<_, _>>(),
    ));

    let mut expected = Vec::new();
    for mode in ["auto", "force_generic_plan"] {
        sql::query(format!(
            "ALTER DATABASE postgres SET plan_cache_mode = {mode}"
        ))
        .execute(&pool)
        .await
        .unwrap();
        let builder = PgDocumentBuilder::connect(&url, Arc::clone(&spec))
            .await
            .unwrap();
        for table in tables {
            for batch in &batches {
                let ids: Vec<DocumentId> = batch
                    .keys
                    .iter()
                    .map(|(tenant, id)| DocumentId {
                        index: index_name(table),
                        key: RowKey(vec![
                            (column("tenant"), tenant.clone()),
                            (column("id"), GenericValue::Int(*id)),
                        ]),
                    })
                    .collect();
                sql::query("SELECT pg_stat_statements_reset()")
                    .execute(&pool)
                    .await
                    .unwrap();

                let built = builder.build_many(&ids).await.unwrap();

                let case = format!("{table}, {mode}, {}", batch.name);
                assert_eq!(built.len(), ids.len(), "{case}");
                for (document, (_, id)) in built.iter().zip(&batch.keys) {
                    let source::document::Document::Upsert { body, .. } = document else {
                        panic!("{case}: id {id} names a row: {document:?}");
                    };
                    assert!(
                        format!("{body:?}").contains(&format!("\"n{id}s0\"")),
                        "{case}: id {id} builds its first row: {body:?}"
                    );
                }
                let statements: i64 = sql::query_scalar(format!(
                    "SELECT coalesce(sum(calls), 0)::int8 FROM pg_stat_statements \
                     WHERE query LIKE '%\"public\".\"{table}\"%' \
                     AND query LIKE '%json_build_object%'"
                ))
                .fetch_one(&pool)
                .await
                .unwrap();
                assert_eq!(statements, 1, "{case}: one statement for the chunk");
                expected.push((case, table, ids.len(), batch.partitions));
            }
        }
    }

    let plans = logged_plans(&container, expected.len(), |text| {
        text.contains("json_build_object")
    })
    .await;
    assert_eq!(plans.len(), expected.len(), "a plan for each batch");
    for (plan, (case, table, ids, partitions)) in plans.iter().zip(expected) {
        assert_looked_up_per_key(plan, table, ids, (partitions, PARTITIONS), &case);
    }
}

/// A small batch looked up per key on a partitioned root keeps its plan under
/// `plan_cache_mode = auto`: two or three ids keyed by several columns (issue
/// #633), eight or twelve keyed by the one column the root is partitioned by
/// (issue #641; a smaller one is joined there). Postgres plans
/// a statement about five times, then keeps a generic plan only if it looks
/// no costlier than those: with the keys written as they are, a small batch
/// always looked cheaper planned for its values, so every call planned over
/// every partition. Each kind of keys is padded to eight instead.
///
/// The builder gets one connection, so every call runs on the session that
/// holds the plan. `pg_stat_statements` counts plans and calls, summed over
/// the entries, which Postgres 18 groups differently.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_small_batch_looked_up_per_key_reuses_its_plan() {
    const CALLS: i32 = 20;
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
        "CREATE TABLE tenanted (tenant int, id int, name text, PRIMARY KEY (tenant, id)) \
         PARTITION BY HASH (tenant)",
        "DO $$ BEGIN FOR i IN 0..63 LOOP EXECUTE format('CREATE TABLE tenanted_%s PARTITION OF \
         tenanted FOR VALUES WITH (MODULUS 64, REMAINDER %s)', i, i); END LOOP; END $$",
        "INSERT INTO tenanted SELECT g % 500, g, 'n' || g FROM generate_series(0, 199999) g",
        "CREATE TABLE hashed (id int PRIMARY KEY, name text) PARTITION BY HASH (id)",
        "DO $$ BEGIN FOR i IN 0..31 LOOP EXECUTE format('CREATE TABLE hashed_%s PARTITION OF \
         hashed FOR VALUES WITH (MODULUS 32, REMAINDER %s)', i, i); END LOOP; END $$",
        "INSERT INTO hashed SELECT g, 'n' || g FROM generate_series(0, 199999) g",
        "ANALYZE",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    let (track_planning, plan_cache_mode): (String, String) = sql::query_as(
        "SELECT current_setting('pg_stat_statements.track_planning'), \
         current_setting('plan_cache_mode')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(track_planning, "on", "without it every plan count reads 0");
    assert_eq!(plan_cache_mode, "auto");
    let schema = |table: &str| {
        IndexSchema::try_from(
            SchemaYaml::try_parse(&format!(
                "version: 1\ntable: {table}\nprimary_key: id\nfields:\n  - keyword: name\n    required: false\n"
            ))
            .unwrap(),
        )
        .unwrap()
    };
    let tables = ["tenanted", "hashed"];
    let spec = SourceSpec::new(
        tables
            .iter()
            .map(|table| (index_name(table), schema(table)))
            .collect::<BTreeMap<_, _>>(),
    );
    let builder = PgDocumentBuilder::connect_with_max_connections(&url, Arc::new(spec), 1)
        .await
        .unwrap();

    let int = |key: i32| GenericValue::Int(key);
    let bigint = |key: i32| GenericValue::BigInt(key.into());
    let cases: [(&str, Vec<fn(i32) -> GenericValue>); 3] = [
        ("2 ids", vec![int, int]),
        ("3 ids", vec![int, int, int]),
        ("2 ids of two kinds", vec![int, bigint]),
    ];
    for table in tables {
        // One key column is looked up per key from eight ids: each case four
        // times over.
        let times = if table == "hashed" { 4 } else { 1 };
        for (case, kinds) in &cases {
            let case = format!("{case}, {times} times over");
            let kinds: Vec<_> = kinds.iter().cycle().take(kinds.len() * times).collect();
            sql::query("SELECT pg_stat_statements_reset()")
                .execute(&pool)
                .await
                .unwrap();

            for call in 0..CALLS {
                let ids: Vec<DocumentId> = kinds
                    .iter()
                    .zip(0..)
                    .map(|(kind, n)| {
                        let g = call * 1_237 + n * 389;
                        let key = match table {
                            "tenanted" => vec![
                                (column("tenant"), kind(g % 500)),
                                (column("id"), GenericValue::Int(g)),
                            ],
                            _ => vec![(column("id"), kind(g))],
                        };
                        DocumentId {
                            index: index_name(table),
                            key: RowKey(key),
                        }
                    })
                    .collect();
                let built = builder.build_many(&ids).await.unwrap();
                assert!(
                    built.iter().all(|document| matches!(
                        document,
                        source::document::Document::Upsert { .. }
                    )),
                    "{table}, {case}: every id names a row: {built:?}"
                );
            }

            let (plans, calls): (i64, i64) = sql::query_as(format!(
                "SELECT coalesce(sum(plans), 0)::int8, coalesce(sum(calls), 0)::int8 \
                 FROM pg_stat_statements \
                 WHERE query LIKE '%\"{table}\"%' AND query LIKE '%LATERAL%'"
            ))
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(
                calls,
                i64::from(CALLS),
                "{table}, {case}: one statement a batch, looked up per key"
            );
            assert!(
                plans * 2 <= calls,
                "{table}, {case}: planned {plans} times in {calls} calls"
            );
        }
    }
}

/// Ids keyed by several columns of mixed types on a large unpartitioned root,
/// in batches of 10 (keys written as a constructor) and 100 (keys bound as
/// arrays), are read through the root's primary key index under a generic
/// plan: never a scan of the whole table. On a root of a
/// thousand rows a sequential scan is the planner's right choice, so the
/// cases benches can't tell; 200,000 rows can.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_batch_of_composite_ids_on_a_large_root_reads_it_through_its_primary_key() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PoolOptions::new().connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE ledger (tenant int, code text, name text, PRIMARY KEY (tenant, code))",
        "INSERT INTO ledger SELECT g % 1000, 'c' || g, 'n' || g \
         FROM generate_series(0, 199999) g",
        "ANALYZE",
        "ALTER DATABASE postgres SET plan_cache_mode = force_generic_plan",
        "ALTER DATABASE postgres SET session_preload_libraries = 'auto_explain'",
        "ALTER DATABASE postgres SET auto_explain.log_min_duration = 0",
        "ALTER DATABASE postgres SET auto_explain.log_analyze = on",
        "ALTER DATABASE postgres SET auto_explain.log_format = 'json'",
    ] {
        sql::query(statement).execute(&pool).await.unwrap();
    }
    let schema = IndexSchema::try_from(
        SchemaYaml::try_parse(
            "version: 1\ntable: ledger\nprimary_key: code\nfields:\n  - keyword: name\n    required: false\n",
        )
        .unwrap(),
    )
    .unwrap();
    let index = index_name("ledger");
    let spec = SourceSpec::new(BTreeMap::from([(index.clone(), schema)]));
    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec))
        .await
        .unwrap();
    for count in [10, 100] {
        let ids: Vec<DocumentId> = (0..count)
            .map(|n: i32| {
                let g = n * 1_999;
                DocumentId {
                    index: index.clone(),
                    key: RowKey(vec![
                        (column("tenant"), GenericValue::Int(g % 1000)),
                        (column("code"), GenericValue::String(format!("c{g}"))),
                    ]),
                }
            })
            .collect();
        let built = builder.build_many(&ids).await.unwrap();
        assert_eq!(built.len(), ids.len());
        assert!(
            built
                .iter()
                .all(|document| matches!(document, source::document::Document::Upsert { .. })),
            "every id names a row: {built:#?}"
        );
    }

    let plans = logged_plans(&container, 2, |text| {
        text.contains("ledger") && text.contains("json_build_object")
    })
    .await;
    let forms: std::collections::BTreeSet<_> = plans
        .iter()
        .filter_map(|plan| plan["Query Text"].as_str())
        .collect();
    assert_eq!(forms.len(), 2, "a plan of each key form: {plans:#?}");
    // A bitmap heap scan reads through the index its bitmap index scans name.
    fn reads_the_primary_key(scan: &serde_json::Value) -> bool {
        fn bitmap_uses_the_primary_key(node: &serde_json::Value) -> bool {
            node["Index Name"] == "ledger_pkey"
                || node["Plans"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(bitmap_uses_the_primary_key)
        }
        match scan["Node Type"].as_str() {
            Some("Index Scan" | "Index Only Scan") => scan["Index Name"] == "ledger_pkey",
            Some("Bitmap Heap Scan") => bitmap_uses_the_primary_key(scan),
            _ => false,
        }
    }
    fn root_scans(plan: &serde_json::Value, found: &mut Vec<serde_json::Value>) {
        if plan["Relation Name"] == "ledger" {
            found.push(plan.clone());
        }
        for child in plan["Plans"].as_array().into_iter().flatten() {
            root_scans(child, found);
        }
    }
    for plan in &plans {
        let mut scans = Vec::new();
        root_scans(&plan["Plan"], &mut scans);
        assert!(!scans.is_empty(), "no scan of the root: {:#}", plan["Plan"]);
        for scan in scans {
            assert!(
                reads_the_primary_key(&scan),
                "the root is not read through its primary key: {:#}",
                plan["Plan"]
            );
        }
    }
}

/// The executed plans `auto_explain` wrote to the server's log for statements
/// whose text `matches`, read until `expected` are there: the server writes an
/// entry after the statement's result has reached the client.
async fn logged_plans(
    container: &test_postgres::Container,
    expected: usize,
    matches: impl Fn(&str) -> bool,
) -> Vec<serde_json::Value> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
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
            .filter(|plan| plan["Query Text"].as_str().is_some_and(&matches))
            .collect();
        if plans.len() >= expected || std::time::Instant::now() >= deadline {
            return plans;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}
