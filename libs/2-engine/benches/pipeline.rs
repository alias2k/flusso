//! Full-pipeline component bench: real Postgres → the engines → real
//! OpenSearch, on the *most complex document the builder supports*.
//!
//! This lives in the `engine` crate because the engine is the one component
//! that legitimately spans both halves of the pipeline (a source crate has no
//! business depending on a specific sink). It stands up a Postgres container
//! (`postgres:16-alpine`, or the tag `FLUSSO_TEST_PG_TAG` names:
//! `dev/test-postgres`) and an OpenSearch 2 container and exercises the real path. Nothing is mocked. It is
//! an attribution bench: the headline numbers come from the `flusso-bench`
//! scenarios (`dev/bench`), which run the real binary; this one says which
//! stage moved.
//!
//! ## The document
//!
//! Each `users` document folds in essentially every assembly feature, so the
//! server-side SQL is a worst-case-shaped query rather than a single join:
//!
//! - a **1:1 join** to `profiles`,
//! - a **1:N join** to `orders` (ordered, newest-first) with a **nested 1:N
//!   join** to `order_items` inside each order — three relation levels deep,
//! - a **M:N join** to `tags` **through** the `user_tags` junction,
//! - **seven aggregates** over the related rows: count, sum, avg, min, max, a
//!   **filtered** count (`status = 'fulfilled'`), and a count **through** the
//!   junction,
//! - a **group** sub-object, a column with **transforms** (`trim` + `lowercase`)
//!   and a **default**, and a **constant** field,
//! - a **soft-delete** column, so the root filter runs too.
//!
//! ## What is measured
//!
//! - `baseline`: the two fixed I/O floors — a Postgres `SELECT 1` round-trip and
//!   a single-document OpenSearch bulk flush — so the figures below can be
//!   attributed rather than taken on faith.
//! - `change`: one `order_items` change propagated end to end. Resolving it is a
//!   **multi-hop reverse lookup** (item → order → user) before the complex
//!   document is reassembled and flushed. Composed by hand because the engines
//!   are run-once daemons (backfill, then follow `live` forever) and do not fit
//!   a per-iteration request/response benchmark.
//! - `change_burst`: the steady-state path under volume. A burst of changes is
//!   drained through the real engines' live loop at different
//!   [`BatchPolicy::max_changes`] values, so the curve shows what the ingest
//!   engine's batching buys: `max_changes = 1` is the old flush-per-change cost,
//!   larger values collapse the burst into ⌈N / max_changes⌉ bulk flushes. This
//!   is where the batching win actually shows up (a single change cannot
//!   benefit from batching — only volume can).
//!
//! Backfill is deliberately *not* measured here: the `flusso-bench` scenarios
//! measure it on the real binary.
//!
//! Requires Docker. `just review-ab` instead hands it a fresh database and an
//! emptied OpenSearch it started for this run, through `REVIEW_AB_PG_URL` and
//! `REVIEW_AB_OS_URL`: variables only that command sets (so `BENCH_PG_URL` /
//! `BENCH_OS_URL`, which `flusso-bench` reads, never reach this bench). Run with:
//!
//! ```text
//! cargo bench -p flusso-engine --bench pipeline
//! ```

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    unused_crate_dependencies,
    missing_debug_implementations
)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use engine::{BatchPolicy, IngestEngine, SinkControl, SinkEngine, document_id};
use futures::stream::{self as fstream, BoxStream};
use kernel::{
    Aggregate, AggregateKey, AggregateOp, Column, ColumnName, DatabaseSchema, Direction, Envelope,
    Field, FieldName, FieldSource, Filter, FilterOp, FilterValue, FlussoType, GenericValue,
    IndexMapping, IndexName, IndexSchema, Join, JoinKind, OrderBy, Position, Relation, Secret,
    SinkName, SoftDelete, SoftDeleteColumn, TableName, Through, Transform, ValueOpFilter,
};
use sink::{Result as SinkResult, Sink};
use sink_opensearch::OpensearchSink;
use source::cdc::{ChangeCapture, ChangeEvent, Continuity, LiveChange};
use source::document::{Document, DocumentBuilder};
use source::{Result as SourceResult, RowKey, SourceSpec};
use source_postgres::PgDocumentBuilder;
use stream::Stream;
use stream_channel::ChannelStream;
use test_postgres::sql::tokio_postgres::types::Type;
use test_postgres::sql::tokio_postgres::{Client, Statement};
use testcontainers_modules::testcontainers::core::wait::HttpWaitStrategy;
use testcontainers_modules::testcontainers::core::{IntoContainerPort, WaitFor};
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use testcontainers_modules::testcontainers::{ContainerAsync, GenericImage, ImageExt};
use tokio::runtime::Runtime;

/// Root documents seeded (one per user).
const USER_COUNT: usize = 200;
/// Orders nested under each user.
const ORDERS_PER_USER: usize = 5;
/// Items nested under each order — the third relation level.
const ITEMS_PER_ORDER: usize = 4;
/// Distinct tags, linked many-to-many through the junction.
const TAG_COUNT: usize = 8;
/// Tags linked to each user.
const TAGS_PER_USER: usize = 4;

/// Changes drained per `change_burst` iteration — one per seeded user, so each
/// resolves to a distinct document (no buffer-collapsing on a shared id).
const BURST: usize = USER_COUNT;

/// An `order_items` row that exists (user 1, first order, first item), used by
/// the `change` bench to drive a multi-hop reverse resolution. Its id follows
/// the seeding scheme below: `order_id * 100 + item_index`, where the first
/// order of user 1 is `1 * 1000 + 0`.
const CHANGED_ITEM_ID: i32 = 1000 * 100;

/// Wraps the real [`OpensearchSink`] but never reads or records seeding, so
/// the burst deployments (which skip backfill) touch no `flusso_meta` state.
/// Writes are forwarded unchanged, so the indexing path is the real one.
#[derive(Debug)]
struct AlwaysUnseeded {
    inner: OpensearchSink,
}

#[async_trait]
impl Sink for AlwaysUnseeded {
    async fn ensure_index(&self, mapping: &IndexMapping) -> SinkResult<sink::Ensured> {
        self.inner.ensure_index(mapping).await
    }
    async fn write(
        &self,
        envelopes: &[Envelope],
        caught_up: bool,
    ) -> SinkResult<sink::WriteReport> {
        self.inner.write(envelopes, caught_up).await
    }
}

/// A capture whose `live` stream yields a fixed burst of `count` upsert changes
/// (one per user, ids `1..=count`) and then ends, so the run drains the burst
/// and returns. This is the steady-state path under volume — exactly where the
/// ingest engine's batching pays off. `snapshot` keeps the default empty
/// stream; the burst bench skips backfill anyway.
#[derive(Debug)]
struct BurstCapture {
    count: usize,
}

#[async_trait]
impl ChangeCapture for BurstCapture {
    async fn continuity(&self) -> SourceResult<Continuity> {
        Ok(Continuity::Resumed)
    }

    async fn prepare(&self) -> SourceResult<()> {
        Ok(())
    }

    async fn live(&self) -> SourceResult<BoxStream<'static, SourceResult<LiveChange>>> {
        let changes: Vec<SourceResult<LiveChange>> = (1..=i32::try_from(self.count).unwrap())
            .map(|id| {
                Ok((
                    Position::new(u64::from(id.unsigned_abs())),
                    ChangeEvent::Upsert {
                        table: table("users"),
                        key: row_key(id),
                        before: None,
                        after: None,
                    },
                ))
            })
            .collect();
        Ok(Box::pin(fstream::iter(changes)))
    }

    /// The burst bench measures throughput, not durability.
    fn confirm(&self, _: source::cdc::Landed) {}
}

/// One live-only deployment the way the daemon runs it: stage the sink engine
/// (backfill skipped), run it beside the ingest engine until the live stream
/// ends, wait for the lane to drain, then stop the sink engine.
async fn run_deployment(
    capture: Arc<dyn ChangeCapture>,
    documents: Arc<dyn DocumentBuilder>,
    sink: Arc<dyn Sink>,
    batch: BatchPolicy,
) {
    let name = SinkName::try_new("bench").unwrap();
    let stream = Arc::new(ChannelStream::over(
        1024,
        documents.backfill_indexes(),
        [name.clone()],
    ));
    let mappings = documents.index_mappings().await.unwrap();
    let progress = Arc::new(engine::Progress::of(
        documents.backfill_indexes(),
        [name.clone()],
    ));
    let sink_engine = SinkEngine::new(
        name.clone(),
        sink,
        Arc::clone(&stream) as Arc<dyn Stream>,
        mappings,
        Arc::clone(&progress),
    )
    .skip_backfill(true);
    sink_engine.stage(Continuity::Resumed).await.unwrap();
    let (_control, mut control_rx) = tokio::sync::mpsc::channel::<SinkControl>(1);
    let sink_task = tokio::spawn(async move { sink_engine.run(&mut control_rx).await });
    IngestEngine::new(
        capture,
        documents,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![name],
        progress,
    )
    .with_batch(batch)
    .run()
    .await
    .unwrap();
    while !stream.is_idle() {
        assert!(!sink_task.is_finished(), "the sink engine stopped early");
        tokio::task::yield_now().await;
    }
    sink_task.abort();
}

/// Everything held alive for the benchmark's duration.
struct Services {
    _postgres: Option<test_postgres::Container>,
    _opensearch: Option<ContainerAsync<GenericImage>>,
    documents: Arc<dyn DocumentBuilder>,
    sink: Arc<dyn Sink>,
    /// Raw client to the same Postgres, for the round-trip baseline.
    client: Client,
    /// `SELECT 1`, prepared once on `client`, as sqlx's statement cache kept it.
    select_1: Statement,
}

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap()
}

async fn start_opensearch() -> (ContainerAsync<GenericImage>, String) {
    let container = GenericImage::new("opensearchproject/opensearch", "2")
        .with_exposed_port(9200.tcp())
        .with_wait_for(WaitFor::http(
            HttpWaitStrategy::new("/_cluster/health")
                .with_port(9200.tcp())
                .with_expected_status_code(200u16)
                .with_poll_interval(Duration::from_secs(1)),
        ))
        .with_env_var("discovery.type", "single-node")
        .with_env_var("DISABLE_SECURITY_PLUGIN", "true")
        .with_env_var("DISABLE_INSTALL_DEMO_CONFIG", "true")
        .with_env_var("OPENSEARCH_JAVA_OPTS", "-Xms512m -Xmx512m")
        .with_startup_timeout(Duration::from_secs(180))
        .start()
        .await
        .expect("opensearch container should start");
    let port = container.get_host_port_ipv4(9200).await.unwrap();
    (container, format!("http://127.0.0.1:{port}"))
}

/// The e-commerce schema + a sizeable dataset, seeded server-side with
/// `generate_series` so setup stays fast even at thousands of rows.
async fn seed(client: &Client) {
    for ddl in [
        "CREATE TABLE users (
            id int PRIMARY KEY, name text, email text, status text NOT NULL,
            bio text, archived boolean NOT NULL DEFAULT false)",
        "CREATE TABLE profiles (id int PRIMARY KEY, user_id int NOT NULL, headline text)",
        "CREATE TABLE orders (
            id int PRIMARY KEY, user_id int NOT NULL, total numeric(10,2) NOT NULL,
            status text NOT NULL, placed_at timestamptz NOT NULL)",
        "CREATE TABLE order_items (
            id int PRIMARY KEY, order_id int NOT NULL, sku text NOT NULL,
            qty int NOT NULL, price numeric(10,2) NOT NULL)",
        "CREATE TABLE tags (id int PRIMARY KEY, label text NOT NULL)",
        "CREATE TABLE user_tags (user_id int NOT NULL, tag_id int NOT NULL,
            PRIMARY KEY (user_id, tag_id))",
        "CREATE INDEX profiles_user_id_idx ON profiles (user_id)",
        "CREATE INDEX orders_user_id_idx ON orders (user_id)",
        "CREATE INDEX order_items_order_id_idx ON order_items (order_id)",
        "CREATE INDEX user_tags_tag_id_idx ON user_tags (tag_id)",
    ] {
        client.batch_execute(ddl).await.unwrap();
    }

    let (users, orders, items, tags, tags_per_user) = (
        USER_COUNT as i32,
        ORDERS_PER_USER as i32,
        ITEMS_PER_ORDER as i32,
        TAG_COUNT as i32,
        TAGS_PER_USER as i32,
    );

    client
        .execute_typed(
            "INSERT INTO users (id, name, email, status, bio, archived)
         SELECT g, 'Customer ' || g, '  USER' || g || '@EXAMPLE.IO  ',
                CASE WHEN g % 3 = 0 THEN 'banned' ELSE 'active' END,
                CASE WHEN g % 2 = 0 THEN NULL ELSE 'bio ' || g END,
                false
         FROM generate_series(1, $1) g",
            &[(&users, Type::INT4)],
        )
        .await
        .unwrap();

    client
        .execute_typed(
            "INSERT INTO profiles (id, user_id, headline)
         SELECT g, g, 'Headline for ' || g FROM generate_series(1, $1) g",
            &[(&users, Type::INT4)],
        )
        .await
        .unwrap();

    client
        .execute_typed(
            "INSERT INTO orders (id, user_id, total, status, placed_at)
         SELECT u * 1000 + n, u, (n + 1) * 10.50,
                CASE WHEN n % 2 = 0 THEN 'fulfilled' ELSE 'pending' END,
                TIMESTAMPTZ '2021-01-01' + (u * $2 + n) * INTERVAL '1 hour'
         FROM generate_series(1, $1) u, generate_series(0, $2 - 1) n",
            &[(&users, Type::INT4), (&orders, Type::INT4)],
        )
        .await
        .unwrap();

    client
        .execute_typed(
            "INSERT INTO order_items (id, order_id, sku, qty, price)
         SELECT (u * 1000 + n) * 100 + k, u * 1000 + n, 'sku-' || k, k + 1, (k + 1) * 2.25
         FROM generate_series(1, $1) u,
              generate_series(0, $2 - 1) n,
              generate_series(0, $3 - 1) k",
            &[
                (&users, Type::INT4),
                (&orders, Type::INT4),
                (&items, Type::INT4),
            ],
        )
        .await
        .unwrap();

    client
        .execute_typed(
            "INSERT INTO tags (id, label) SELECT g, 'tag-' || g FROM generate_series(1, $1) g",
            &[(&tags, Type::INT4)],
        )
        .await
        .unwrap();

    client
        .execute_typed(
            "INSERT INTO user_tags (user_id, tag_id)
         SELECT u, ((u + k) % $1) + 1
         FROM generate_series(1, $2) u, generate_series(0, $3 - 1) k
         ON CONFLICT DO NOTHING",
            &[
                (&tags, Type::INT4),
                (&users, Type::INT4),
                (&tags_per_user, Type::INT4),
            ],
        )
        .await
        .unwrap();
}

/// Bring up both services, seed Postgres, and create the OpenSearch index from
/// the builder's own resolved mapping (the real `ensure_index` path).
async fn setup() -> Services {
    let (postgres, url) = match std::env::var("REVIEW_AB_PG_URL")
        .ok()
        .filter(|url| !url.is_empty())
    {
        Some(url) => (None, url),
        None => {
            let postgres = test_postgres::image().start().await.unwrap();
            let pg_port = postgres.get_host_port_ipv4(5432).await.unwrap();
            let url = format!("postgres://postgres:postgres@127.0.0.1:{pg_port}/postgres");
            (Some(postgres), url)
        }
    };

    let client = test_postgres::sql::connect(&url).await.unwrap();
    seed(&client).await;
    let select_1 = client.prepare("SELECT 1").await.unwrap();

    let builder = PgDocumentBuilder::connect(&url, Arc::new(spec()))
        .await
        .unwrap();
    let documents: Arc<dyn DocumentBuilder> = Arc::new(builder);

    let (opensearch, os_url) = match std::env::var("REVIEW_AB_OS_URL")
        .ok()
        .filter(|url| !url.is_empty())
    {
        Some(url) => (None, url),
        None => {
            let (container, url) = start_opensearch().await;
            (Some(container), url)
        }
    };
    let os_config = sink_opensearch::OpensearchConfig {
        url: Secret::Value(os_url.clone()),
        username: None,
        password: None,
        tls_verify: false,
        ca_file: None,
        batch_size: 1000,
        max_bytes: 10 * 1024 * 1024,
        timeout_secs: 30,
        max_retries: 3,
        pipeline: None,
        number_of_shards: 1,
        number_of_replicas: 1,
        refresh_interval: "10s".to_owned(),
        text_analysis: sink_opensearch::TextAnalysis::Builtin,
        auto_subfields: true,
        backfill_tuning: true,
        index_settings: Default::default(),
    };
    let os_name = SinkName::try_new("bench").unwrap();
    let inner = OpensearchSink::from_config(&os_name, &os_config).unwrap();
    // Create the index from the builder's resolved, fully-typed mapping so the
    // `change` and `baseline` benches (which write before any backfill) land in
    // a real index. The sink engine also calls this — it is idempotent.
    for mapping in documents.index_mappings().await.unwrap() {
        inner.ensure_index(&mapping).await.unwrap();
    }
    let sink: Arc<dyn Sink> = Arc::new(AlwaysUnseeded { inner });

    Services {
        _postgres: postgres,
        _opensearch: opensearch,
        documents,
        sink,
        client,
        select_1,
    }
}

/// Resolve a changed row to its documents, assemble each, and write them to
/// the sink as one caught-up write — the two engines' per-change inner loop,
/// composed by hand.
async fn propagate(services: &Services, table: &TableName, key: &RowKey) {
    let ids = services
        .documents
        .resolve(table, key, None, None)
        .await
        .unwrap();
    let ts = chrono::Utc::now();
    let mut envelopes = Vec::with_capacity(ids.len());
    for id in &ids {
        let envelope = match services.documents.build(id).await.unwrap() {
            Document::Upsert { id, body } => {
                Envelope::upsert(id.index.clone(), document_id(&id), body, None, ts)
            }
            Document::Delete { id } => {
                Envelope::delete(id.index.clone(), document_id(&id), None, ts)
            }
            Document::Failed { failure, .. } => panic!("the bench schema has no script: {failure}"),
        };
        envelopes.push(envelope);
    }
    services.sink.write(&envelopes, true).await.unwrap();
}

/// Every change of the burst builds its user's document: a key of another
/// type than the column's would measure tombstones instead.
async fn assert_the_burst_builds(services: &Services) {
    let mut ids = Vec::with_capacity(BURST);
    for id in 1..=i32::try_from(BURST).unwrap() {
        let resolved = services
            .documents
            .resolve(&table("users"), &row_key(id), None, None)
            .await
            .unwrap();
        ids.extend(resolved);
    }
    let built = services.documents.build_many(&ids).await.unwrap();
    let upserts = built
        .iter()
        .filter(|document| matches!(document, Document::Upsert { .. }))
        .count();
    assert_eq!(upserts, BURST, "every burst change builds its document");
}

fn bench(c: &mut Criterion) {
    let rt = runtime();
    // Keep the runtime entered for the whole scope so the containers' async
    // teardown (testcontainers drops them via the reactor) has one to run on.
    let _guard = rt.enter();
    let services = rt.block_on(setup());
    rt.block_on(assert_the_burst_builds(&services));

    let mut group = c.benchmark_group("baseline");
    group.measurement_time(Duration::from_secs(10));
    // A pooled query's round trips: the ping a sqlx pool sent before lending
    // a connection, then the prepared statement.
    group.bench_function("pg_select_1", |b| {
        b.to_async(&rt).iter(|| async {
            test_postgres::sql::ping(&services.client).await.unwrap();
            services
                .client
                .query_one(&services.select_1, &[])
                .await
                .unwrap();
        });
    });
    group.bench_function("os_flush_1", |b| {
        let index = index_name("users");
        let mut body = BTreeMap::new();
        body.insert("id".to_owned(), GenericValue::BigInt(1));
        let body = GenericValue::Map(body);
        b.to_async(&rt).iter(|| async {
            let envelope = Envelope::upsert(
                index.clone(),
                "baseline",
                body.clone(),
                None,
                chrono::Utc::now(),
            );
            services.sink.write(&[envelope], true).await.unwrap();
        });
    });
    group.finish();

    let mut group = c.benchmark_group("change");
    group.warm_up_time(Duration::from_secs(5));
    group.measurement_time(Duration::from_secs(15));
    group.bench_function("item_update", |b| {
        let key = row_key(CHANGED_ITEM_ID);
        b.to_async(&rt).iter(|| async {
            propagate(&services, &table("order_items"), &key).await;
        });
    });
    group.finish();

    let mut group = c.benchmark_group("change_burst");
    group.sample_size(10);
    group.measurement_time(Duration::from_secs(15));
    group.throughput(Throughput::Elements(BURST as u64));
    for &max_changes in &[1usize, 16, 256] {
        group.bench_with_input(
            BenchmarkId::from_parameter(max_changes),
            &max_changes,
            |b, &max_changes| {
                let documents = Arc::clone(&services.documents);
                let sink = Arc::clone(&services.sink);
                b.to_async(&rt).iter(|| {
                    let documents = Arc::clone(&documents);
                    let sink = Arc::clone(&sink);
                    async move {
                        run_deployment(
                            Arc::new(BurstCapture { count: BURST }),
                            documents,
                            sink,
                            BatchPolicy {
                                max_changes,
                                max_delay: Duration::from_secs(10),
                            },
                        )
                        .await;
                    }
                });
            },
        );
    }
    group.finish();
}

/// The most complex `users` document the builder supports — see the module docs.
fn spec() -> SourceSpec {
    let profile = join_field(
        "profile",
        Join {
            table: table("profiles"),
            primary_key: column("id"),
            nullable: false,
            kind: JoinKind::HasOne {
                foreign_key: column("user_id"),
            },
            filters: None,
            order_by: None,
            limit: None,
            fields: vec![col("headline", "headline")],
            indexed: true,
            on: vec![],
        },
    );

    let orders = join_field(
        "orders",
        Join {
            table: table("orders"),
            primary_key: column("id"),
            nullable: false,
            kind: JoinKind::HasMany {
                foreign_key: column("user_id"),
            },
            filters: None,
            order_by: Some(vec![order_by("placed_at", Direction::Desc)]),
            limit: None,
            fields: vec![
                col("id", "id"),
                col("status", "status"),
                col("total", "total"),
                join_field(
                    "items",
                    Join {
                        table: table("order_items"),
                        primary_key: column("id"),
                        nullable: false,
                        kind: JoinKind::HasMany {
                            foreign_key: column("order_id"),
                        },
                        filters: None,
                        order_by: Some(vec![order_by("sku", Direction::Asc)]),
                        limit: None,
                        fields: vec![col("sku", "sku"), col("qty", "qty"), col("price", "price")],
                        indexed: true,
                        on: vec![],
                    },
                ),
            ],
            indexed: true,
            on: vec![],
        },
    );

    let tags = join_field(
        "tags",
        Join {
            table: table("tags"),
            primary_key: column("id"),
            nullable: false,
            kind: JoinKind::ManyToMany {
                through: Through {
                    table: table("user_tags"),
                    left_key: column("user_id"),
                    right_key: column("tag_id"),
                    filters: None,
                },
            },
            filters: None,
            order_by: Some(vec![order_by("label", Direction::Asc)]),
            limit: None,
            fields: vec![col("label", "label")],
            indexed: true,
            on: vec![],
        },
    );

    let contact = group_field(
        "contact",
        vec![
            col_full(
                "email",
                "email",
                vec![Transform::Trim, Transform::Lowercase],
                None,
            ),
            constant_field("source", GenericValue::String("seed".into())),
        ],
    );

    let fields = vec![
        col("id", "id"),
        col("name", "name"),
        col_full(
            "bio",
            "bio",
            Vec::new(),
            Some(GenericValue::String("(no bio)".into())),
        ),
        contact,
        profile,
        orders,
        tags,
        agg_field("order_count", orders_agg(AggregateOp::Count, None)),
        agg_field(
            "total_spent",
            orders_agg(AggregateOp::Sum(column("total").into()), None),
        ),
        agg_field(
            "avg_order",
            orders_agg(AggregateOp::Avg(column("total").into()), None),
        ),
        agg_field(
            "min_order",
            orders_agg(AggregateOp::Min(column("total").into()), None),
        ),
        agg_field(
            "max_order",
            orders_agg(AggregateOp::Max(column("total").into()), None),
        ),
        agg_field(
            "fulfilled_orders",
            orders_agg(
                AggregateOp::Count,
                Some(vec![Filter::ValueOp(ValueOpFilter {
                    column: column("status"),
                    op: FilterOp::Eq,
                    value: FilterValue::Single("fulfilled".into()),
                })]),
            ),
        ),
        agg_field(
            "tag_count",
            Aggregate {
                table: table("tags"),
                op: AggregateOp::Count,
                key: AggregateKey::Through(Through {
                    table: table("user_tags"),
                    left_key: column("user_id"),
                    right_key: column("tag_id"),
                    filters: None,
                }),
                value_type: None,
                filters: None,
                distinct: false,
                via: Vec::new(),
                on: vec![],
            },
        ),
    ];

    let schema = IndexSchema {
        version: 1,
        table: table("users"),
        db_schema: DatabaseSchema::try_new("public").unwrap(),
        primary_key: Some(column("id")),
        doc_id: None,
        soft_delete: Some(SoftDelete::Column(SoftDeleteColumn {
            column: column("archived"),
            when: None,
        })),
        filters: None,
        fields,
    };
    SourceSpec::new(BTreeMap::from([(index_name("users"), schema)]))
}

fn col(name: &str, source_column: &str) -> Field {
    col_full(name, source_column, Vec::new(), None)
}

fn col_full(
    name: &str,
    source_column: &str,
    transforms: Vec<Transform>,
    default: Option<GenericValue>,
) -> Field {
    Field {
        field: field(name),
        options: Default::default(),
        emit: true,
        source: FieldSource::Column(Column {
            column: column(source_column),
            ty: FlussoType::Keyword,
            nullable: true,
            transforms,
            default,
            enum_order: Vec::new(),
            subfields: true,
            indexed: true,
            array: false,
        }),
    }
}

fn group_field(name: &str, fields: Vec<Field>) -> Field {
    Field {
        field: field(name),
        options: Default::default(),
        emit: true,
        source: FieldSource::Group(fields),
    }
}

fn constant_field(name: &str, value: GenericValue) -> Field {
    Field {
        field: field(name),
        options: Default::default(),
        emit: true,
        source: FieldSource::Constant(value),
    }
}

fn join_field(name: &str, join: Join) -> Field {
    Field {
        field: field(name),
        options: Default::default(),
        emit: true,
        source: FieldSource::Relation(Relation::Join(join)),
    }
}

fn agg_field(name: &str, aggregate: Aggregate) -> Field {
    Field {
        field: field(name),
        options: Default::default(),
        emit: true,
        source: FieldSource::Relation(Relation::Aggregate(aggregate)),
    }
}

fn orders_agg(op: AggregateOp, filters: Option<Vec<Filter>>) -> Aggregate {
    Aggregate {
        table: table("orders"),
        op,
        key: AggregateKey::Direct(column("user_id")),
        value_type: None,
        filters,
        distinct: false,
        via: Vec::new(),
        on: vec![],
    }
}

fn order_by(col: &str, direction: Direction) -> OrderBy {
    OrderBy {
        column: column(col),
        direction: Some(direction),
    }
}

/// A key as the WAL decoder reads one from these tables' `int` columns.
fn row_key(id: i32) -> RowKey {
    RowKey(vec![(column("id"), GenericValue::Int(id))])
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

criterion_group!(benches, bench);
criterion_main!(benches);
