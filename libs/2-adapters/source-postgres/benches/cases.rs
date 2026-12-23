//! Review cases for the batched document build, against a live Postgres.
//!
//! `build_many` over the ids a reviewer of a source change keeps asking about:
//! how many, how many exist, which key type, which root shape. Each case's
//! ids come from keys read back the way the WAL decoder reads them (the key's
//! text, typed by its column type) and then resolved, so a key whose type the
//! build does not match shows up as tombstones instead of being measured as a
//! hit.
//!
//! | Group | Cases |
//! | --- | --- |
//! | `batch` | 1, 10, 100, 1000, 10000 ids of a plain `int` root |
//! | `hit_ratio` | 0, 50, 100 % of 1000 ids exist |
//! | `key` | `int`, `uuid`, `varchar`, `numeric`, `float8`, `char(n)`, `citext` |
//! | `small_batch` | `<key>_<n>`: `n` ids of a root of `key`, 1,000 rows each, a root of a few pages. 10 ids of `uuid`, `varchar`, `citext` (under the 16 keys from which a batch's keys are an array parameter) and 16 ids of `int`, `uuid`, `varchar`, `citext` |
//! | `root` | hash- and range-partitioned on the key, composite key (also hash-partitioned on `tenant` and range-partitioned on `id`), keyless, wide unread column, wide with a composite key, never analysed (see [`Shape`]); read them against `key/int`, the plain 1,000-row root |
//! | `partitioned_batch` | 512 ids of an `int` root hash-partitioned on its key, built in statements of `<n>` ids over `<p>` partitions (`p<p>_by_<n>`): 4 partitions by 8, 64, 512; 16 by 2, 8, 64, 512; 64 by 2, 4, 8, 16, 64, 512; 512 by 2, 16, 64, 128, 512 |
//!
//! `partitioned_batch` measures what a batch on a partitioned root costs by
//! its size and the root's partitions: each case builds the same 512
//! documents, so its time divides by the statements it took. A partition
//! holds 2,000 rows or more (128,000 rows a root, 1,024,000 over 512
//! partitions). Its roots are created when its first case runs, so after
//! every other group was measured and not at all when a filter leaves the
//! group out, so it shares no table with the groups before it. A case that
//! doesn't build its documents stops the run there, since by then its
//! measurement has begun. Its iterations are long (256 statements at
//! `by_2`), so it takes 10 samples over 3 s.
//!
//! # One builder per case
//!
//! Every case of every group is measured on a builder no other case used
//! ([`warm_builder`]), made when Criterion first runs the case and dropped
//! when the case is done. A connection keeps what it has run: its prepared
//! statements, and under `plan_cache_mode = auto` whether Postgres still
//! plans each of them per call or kept one plan. On a shared builder a
//! case's number depended on which cases ran before it, in which order, and
//! on which of the pool's connections they happened to land.
//!
//! Before a case is sampled its builder opens every connection of its pool,
//! then builds the case until each connection has run the case's statement
//! [`WARM_EXECUTIONS`] times, past the five executions Postgres plans afresh
//! before it decides. So a case's number is its steady state: the cost of a
//! call once every connection holds the statement and the plan it settles
//! on. The first calls on a new connection are not in it.
//!
//! Not part of the PR gate nor the `main` history: `just bench-components` and
//! `just review-ab` run it. Requires Docker; `just review-ab` instead hands it a
//! fresh database through `REVIEW_AB_PG_URL`, a variable only that command sets
//! (the bench creates `citext` in it). Run with:
//!
//! ```text
//! cargo bench -p flusso-source-postgres --bench cases
//! ```
//!
//! The `review` bench target includes this file as a module for its fixtures
//! (`just review-digest`, `just review-plans`), so this file uses no more of
//! the crate than the Criterion bench needs: `just review-ab` lays it over old
//! bases too.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stderr,
    unused_crate_dependencies,
    missing_debug_implementations
)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use kernel::{
    Column, ColumnName, DatabaseSchema, Field, FieldName, FieldSource, FlussoType, GenericValue,
    IndexName, IndexSchema, Join, JoinKind, OrderBy, Relation, TableName,
};
use source::document::{Document, DocumentBuilder, DocumentId};
use source::{RowKey, SourceSpec};
use source_postgres::PgDocumentBuilder;
use test_postgres::sql::tokio_postgres::Client;
use test_postgres::sql::tokio_postgres::types::Type;
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use tokio::runtime::Runtime;

/// Rows in the `plain` root, the largest batch.
const PLAIN_ROWS: i32 = 10_000;
/// Rows in every other root.
const ROWS: i32 = 1_000;
const BATCHES: &[usize] = &[1, 10, 100, 1_000, 10_000];
/// The ids every `partitioned_batch` case builds.
const PARTITIONED_IDS: usize = 512;

/// A `partitioned_batch` root and the ids a statement takes in each of its
/// cases.
struct Partitioned {
    table: &'static str,
    partitions: i32,
    rows: i32,
    statements: &'static [usize],
}

const PARTITIONED: &[Partitioned] = &[
    Partitioned {
        table: "p_hash_4",
        partitions: 4,
        rows: 128_000,
        statements: &[8, 64, 512],
    },
    Partitioned {
        table: "p_hash_16",
        partitions: 16,
        rows: 128_000,
        statements: &[2, 8, 64, 512],
    },
    Partitioned {
        table: "p_hash_64",
        partitions: 64,
        rows: 128_000,
        statements: &[2, 4, 8, 16, 64, 512],
    },
    Partitioned {
        table: "p_hash_512",
        partitions: 512,
        rows: 1_024_000,
        statements: &[2, 16, 64, 128, 512],
    },
];
const HIT_PERCENTS: &[usize] = &[0, 50, 100];
/// The `small_batch` cases: a `key` case's root and the batch sizes built of
/// it, on both sides of the 16 keys from which a batch's keys are an array
/// parameter.
const SMALL_BATCHES: &[(&str, &[usize])] = &[
    ("int", &[16]),
    ("uuid", &[10, 16]),
    ("varchar", &[10, 16]),
    ("citext", &[10, 16]),
];
/// The connections a builder's pool opens at most.
const POOL: usize = 10;
/// The ids one statement of a batched build takes at most.
const STATEMENT_IDS: usize = 512;
/// How often each connection runs a case's statement before the case is
/// sampled. Under `plan_cache_mode = auto` Postgres plans a statement afresh
/// for its first five executions on a connection, then decides whether to
/// keep one plan for the rest.
const WARM_EXECUTIONS: usize = 8;
/// How long a case waits for the sessions of the case before it to end.
const SESSIONS_END_WITHIN: Duration = Duration::from_secs(10);

/// How a root key's text becomes a value, as `text_value::typed_value` does it
/// for the WAL.
#[derive(Clone, Copy)]
pub(crate) enum KeyType {
    Int,
    Uuid,
    Numeric,
    Float8,
    Text,
}

impl KeyType {
    pub(crate) fn value(self, text: &str) -> GenericValue {
        match self {
            Self::Int => GenericValue::Int(text.parse().unwrap()),
            Self::Uuid => GenericValue::Uuid(uuid::Uuid::parse_str(text).unwrap()),
            Self::Numeric => {
                GenericValue::Decimal(rust_decimal::Decimal::from_str_exact(text).unwrap())
            }
            Self::Float8 => GenericValue::Double(text.parse().unwrap()),
            Self::Text => GenericValue::String(text.to_owned()),
        }
    }
}

/// How a root table is laid out.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Shape {
    Plain,
    HashPartitioned,
    RangePartitioned,
    /// `PRIMARY KEY (tenant, id)`. The index declares `primary_key: id`, which
    /// is not the table's key: `run` warns (`RootPrimaryKey`) and starts. That
    /// warned-but-running shape is what is under test.
    Composite,
    /// No primary key, `REPLICA IDENTITY FULL`, so a change's key is every
    /// column. The index declares `primary_key: id`: `run` warns and starts,
    /// and that is the shape under test.
    Keyless,
    /// A ~19 KiB incompressible `payload` per row, TOASTed, that the document
    /// never reads.
    Wide,
    /// [`Shape::Wide`] with [`Shape::Composite`]'s key.
    WideComposite,
    /// [`Shape::Composite`]'s key, hash-partitioned on `tenant`. Its ids,
    /// keyed by two columns, build one at a time.
    HashComposite,
    /// [`Shape::Composite`]'s key, range-partitioned on `id`, built as
    /// [`Shape::HashComposite`] is.
    RangeComposite,
    /// Autovacuum off on the root and its child and never vacuumed or
    /// analysed: the planner has no statistics for either.
    NeverAnalysed,
}

/// One root table and the case it stands for.
pub(crate) struct Root {
    pub(crate) table: &'static str,
    /// `key/<case>` or `root/<case>`; `None` for the `plain` root the `batch`
    /// and `hit_ratio` groups use.
    pub(crate) case: Option<(&'static str, &'static str)>,
    sql_type: &'static str,
    pub(crate) key_type: KeyType,
    /// The `id` of row `g` of `generate_series(1, $1) g`.
    key_expr: &'static str,
    pub(crate) shape: Shape,
    rows: i32,
    /// How many partitions a hash-partitioned root has.
    partitions: i32,
}

const PAYLOAD: &str =
    "(SELECT string_agg(md5(g::text || i::text), '') FROM generate_series(1, 600) i)";

impl Root {
    const fn new(table: &'static str, case: (&'static str, &'static str), shape: Shape) -> Self {
        Self {
            table,
            case: Some(case),
            sql_type: "int",
            key_type: KeyType::Int,
            key_expr: "g",
            shape,
            rows: ROWS,
            partitions: 4,
        }
    }

    const fn keyed(
        table: &'static str,
        case: &'static str,
        sql_type: &'static str,
        key_type: KeyType,
        key_expr: &'static str,
    ) -> Self {
        Self {
            sql_type,
            key_type,
            key_expr,
            ..Self::new(table, ("key", case), Shape::Plain)
        }
    }

    fn composite(&self) -> bool {
        matches!(
            self.shape,
            Shape::Composite | Shape::WideComposite | Shape::HashComposite | Shape::RangeComposite
        )
    }

    fn wide(&self) -> bool {
        matches!(self.shape, Shape::Wide | Shape::WideComposite)
    }

    /// The columns of the key a change carries: the primary key, or every
    /// column of a table without one.
    pub(crate) fn wal_key(&self) -> &'static [&'static str] {
        match self.shape {
            Shape::Composite
            | Shape::WideComposite
            | Shape::HashComposite
            | Shape::RangeComposite => &["tenant", "id"],
            Shape::Keyless => &["id", "name"],
            _ => &["id"],
        }
    }

    /// `WITH (…)` storage options for the root and its child.
    fn options(&self) -> &'static str {
        if self.shape == Shape::NeverAnalysed {
            " WITH (autovacuum_enabled = false)"
        } else {
            ""
        }
    }

    fn ddl(&self) -> Vec<String> {
        let (t, ty) = (self.table, self.sql_type);
        let tenant = if self.composite() { "tenant int, " } else { "" };
        let payload = if self.wide() { ", payload text" } else { "" };
        let key = match self.shape {
            Shape::Keyless => String::new(),
            _ if self.composite() => ", PRIMARY KEY (tenant, id)".to_owned(),
            _ => ", PRIMARY KEY (id)".to_owned(),
        };
        let partition = match self.shape {
            Shape::HashPartitioned => " PARTITION BY HASH (id)",
            Shape::HashComposite => " PARTITION BY HASH (tenant)",
            Shape::RangePartitioned | Shape::RangeComposite => " PARTITION BY RANGE (id)",
            _ => "",
        };
        let mut ddl = vec![format!(
            "CREATE TABLE {t} ({tenant}id {ty} NOT NULL, name text NOT NULL{payload}{key})\
             {partition}{}",
            self.options()
        )];
        for n in 0..self.partitions {
            match self.shape {
                Shape::HashPartitioned | Shape::HashComposite => ddl.push(format!(
                    "CREATE TABLE {t}_{n} PARTITION OF {t} \
                     FOR VALUES WITH (MODULUS {}, REMAINDER {n})",
                    self.partitions
                )),
                Shape::RangePartitioned | Shape::RangeComposite => {
                    let bound = |n: i32| match n {
                        0 => "MINVALUE".to_owned(),
                        4 => "MAXVALUE".to_owned(),
                        n => (n * ROWS / 4 + 1).to_string(),
                    };
                    ddl.push(format!(
                        "CREATE TABLE {t}_{n} PARTITION OF {t} FOR VALUES FROM ({}) TO ({})",
                        bound(n),
                        bound(n + 1)
                    ));
                }
                _ => {}
            }
        }
        if self.shape == Shape::Keyless {
            ddl.push(format!("ALTER TABLE {t} REPLICA IDENTITY FULL"));
        }
        ddl
    }

    fn insert(&self) -> String {
        let (tenant, tenant_value) = if self.composite() {
            ("tenant, ", "g % 7, ")
        } else {
            ("", "")
        };
        let (payload, payload_value) = if self.wide() {
            (", payload", format!(", {PAYLOAD}"))
        } else {
            ("", String::new())
        };
        format!(
            "INSERT INTO {} ({tenant}id, name{payload}) \
             SELECT {tenant_value}{}, 'name ' || g{payload_value} FROM generate_series(1, $1) g",
            self.table, self.key_expr
        )
    }
}

pub(crate) fn roots() -> Vec<Root> {
    use KeyType::{Float8, Int, Numeric, Text, Uuid};
    vec![
        Root {
            case: None,
            rows: PLAIN_ROWS,
            ..Root::new("plain", ("", ""), Shape::Plain)
        },
        // `key/int` is the baseline for the other key types and for the root
        // shapes: a plain `int` root of 1,000 rows, where `batch/1000` reads
        // 1,000 of the 10,000-row `plain` table.
        Root::keyed("k_int", "int", "int", Int, "g"),
        Root::keyed("k_uuid", "uuid", "uuid", Uuid, "md5(g::text)::uuid"),
        Root::keyed("k_varchar", "varchar", "varchar(40)", Text, "'key-' || g"),
        Root::keyed("k_numeric", "numeric", "numeric(12,2)", Numeric, "g + 0.25"),
        Root::keyed("k_float8", "float8", "float8", Float8, "g + 0.5"),
        Root::keyed("k_char", "char", "char(12)", Text, "lpad(g::text, 12, 'k')"),
        Root::keyed("k_citext", "citext", "citext", Text, "'Key-' || g"),
        Root::new(
            "s_hash",
            ("root", "hash_partitioned"),
            Shape::HashPartitioned,
        ),
        Root::new(
            "s_range",
            ("root", "range_partitioned"),
            Shape::RangePartitioned,
        ),
        Root::new("s_composite", ("root", "composite_key"), Shape::Composite),
        Root::new("s_keyless", ("root", "keyless"), Shape::Keyless),
        Root::new("s_wide", ("root", "wide_unread"), Shape::Wide),
        Root::new(
            "s_wide_composite",
            ("root", "wide_composite_key"),
            Shape::WideComposite,
        ),
        Root::new(
            "s_hash_composite",
            ("root", "hash_composite"),
            Shape::HashComposite,
        ),
        Root::new(
            "s_range_composite",
            ("root", "range_composite"),
            Shape::RangeComposite,
        ),
        Root::new(
            "s_unanalysed",
            ("root", "never_analysed"),
            Shape::NeverAnalysed,
        ),
    ]
}

/// The `partitioned_batch` group's roots, apart from [`roots`]: the review
/// modes build every root of that list in full.
fn partitioned_roots() -> Vec<Root> {
    PARTITIONED
        .iter()
        .map(|root| Root {
            case: None,
            rows: root.rows,
            partitions: root.partitions,
            ..Root::new(root.table, ("", ""), Shape::HashPartitioned)
        })
        .collect()
}

pub(crate) fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap()
}

async fn connect() -> (Option<test_postgres::Container>, String) {
    if let Some(url) = std::env::var("REVIEW_AB_PG_URL")
        .ok()
        .filter(|url| !url.is_empty())
    {
        return (None, url);
    }
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    (
        Some(container),
        format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres"),
    )
}

pub(crate) async fn seed(client: &Client, roots: &[Root]) {
    client
        .batch_execute("CREATE EXTENSION IF NOT EXISTS citext")
        .await
        .unwrap();
    for root in roots {
        for ddl in root.ddl() {
            client.batch_execute(&ddl).await.unwrap();
        }
        client
            .execute_typed(&root.insert(), &[(&root.rows, Type::INT4)])
            .await
            .unwrap();
        let (table, items, options) = (root.table, format!("{}_items", root.table), root.options());
        for sql in [
            format!(
                "CREATE TABLE {items} (id serial PRIMARY KEY, parent {} NOT NULL, label text)\
                 {options}",
                root.sql_type
            ),
            format!("CREATE INDEX ON {items} (parent)"),
            format!(
                "INSERT INTO {items} (parent, label) \
                 SELECT id, 'item ' || n FROM {table}, generate_series(1, 2) n"
            ),
        ] {
            client.batch_execute(&sql).await.unwrap();
        }
        if root.shape != Shape::NeverAnalysed {
            for table in [table, &items] {
                client
                    .batch_execute(&format!("VACUUM ANALYZE {table}"))
                    .await
                    .unwrap();
            }
        }
    }
}

/// Every root's change keys, in key order, as the WAL decoder would read them.
pub(crate) async fn wal_keys(client: &Client, root: &Root) -> Vec<RowKey> {
    let columns = root
        .wal_key()
        .iter()
        .map(|c| format!("{c}::text"))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!("SELECT {columns} FROM {} ORDER BY id", root.table);
    let rows = client.query(&sql, &[]).await.unwrap();
    rows.iter()
        .map(|row| {
            RowKey(
                root.wal_key()
                    .iter()
                    .enumerate()
                    .map(|(i, name)| {
                        let text: String = row.get(i);
                        let ty = match *name {
                            "id" => root.key_type,
                            "name" => KeyType::Text,
                            _ => KeyType::Int,
                        };
                        (column(name), ty.value(&text))
                    })
                    .collect(),
            )
        })
        .collect()
}

/// A key no `plain` row has, for the misses.
fn missing_key(n: usize) -> RowKey {
    RowKey(vec![(
        column("id"),
        GenericValue::Int(1_000_000 + i32::try_from(n).unwrap()),
    )])
}

pub(crate) async fn resolve(
    builder: &PgDocumentBuilder,
    table: &str,
    keys: &[RowKey],
) -> Option<Vec<DocumentId>> {
    let mut ids = Vec::with_capacity(keys.len());
    for key in keys {
        match builder.resolve(&self::table(table), key, None, None).await {
            Ok(resolved) => ids.extend(resolved),
            Err(error) => {
                eprintln!("skipping `{table}`: resolving a root key failed: {error}");
                return None;
            }
        }
    }
    Some(ids)
}

struct Case {
    group: &'static str,
    name: String,
    ids: Arc<Vec<DocumentId>>,
}

/// Builds `ids`, `statement` of them per call of `build_many`.
async fn build_by(
    builder: &PgDocumentBuilder,
    ids: &[DocumentId],
    statement: usize,
) -> source::Result<Vec<Document>> {
    let mut documents = Vec::with_capacity(ids.len());
    for batch in ids.chunks(statement) {
        documents.extend(builder.build_many(batch).await?);
    }
    Ok(documents)
}

/// The sessions of the bench's database other than `client`'s own.
async fn other_sessions(client: &Client) -> i64 {
    client
        .query_one(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND pid <> pg_backend_pid() \
             AND backend_type = 'client backend'",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

/// A builder for one case alone, in the state the case is sampled in: every
/// connection of its pool open, each having run the case's statement
/// [`WARM_EXECUTIONS`] times. A build that fails panics.
///
/// It waits for the sessions of the case before it to end first, so the
/// server holds one case's connections at a time.
async fn warm_builder(
    client: &Client,
    url: &str,
    spec: &Arc<SourceSpec>,
    ids: &Arc<Vec<DocumentId>>,
    statement: usize,
) -> Arc<PgDocumentBuilder> {
    let waiting = tokio::time::Instant::now();
    while other_sessions(client).await > 0 {
        if waiting.elapsed() > SESSIONS_END_WITHIN {
            eprintln!("sessions of an earlier case are still open; measuring beside them");
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let builder = Arc::new(PgDocumentBuilder::connect(url, spec.clone()).await.unwrap());
    // The pool opens a connection only when every open one is lent, so the
    // builds that open them run at once. Each builds one id: a full batch on
    // every connection at once would take a 512-partition root's locks ten
    // times over.
    let opening: Vec<_> = (0..POOL)
        .map(|_| {
            let (builder, ids) = (builder.clone(), ids.clone());
            tokio::spawn(async move {
                let one = ids.get(..1.min(ids.len())).unwrap();
                builder.build_many(one).await.unwrap();
            })
        })
        .collect();
    for build in opening {
        build.await.unwrap();
    }
    // The pool lends its idle connections in turn, so builds one after
    // another spread their statements evenly over them.
    let statements = ids.len().div_ceil(statement.min(STATEMENT_IDS)).max(1);
    for _ in 0..(POOL * WARM_EXECUTIONS).div_ceil(statements) {
        build_by(&builder, ids, statement).await.unwrap();
    }
    builder
}

/// Whether the case builds exactly `hits` documents; a case that does not
/// would measure something else.
async fn builds(builder: &PgDocumentBuilder, case: &Case, hits: usize) -> bool {
    match builder.build_many(&case.ids).await {
        Ok(documents) => {
            let upserts = documents
                .iter()
                .filter(|d| matches!(d, Document::Upsert { .. }))
                .count();
            if documents.len() == case.ids.len() && upserts == hits {
                return true;
            }
            eprintln!(
                "skipping `{}/{}`: {} ids built {} documents, {upserts} upserts, expected {hits}",
                case.group,
                case.name,
                case.ids.len(),
                documents.len()
            );
        }
        Err(error) => eprintln!(
            "skipping `{}/{}`: build_many failed: {error}",
            case.group, case.name
        ),
    }
    false
}

/// A `partitioned_batch` case: `ids` built `statement` ids at a time.
struct Chunked {
    name: String,
    ids: Arc<Vec<DocumentId>>,
    statement: usize,
}

impl Chunked {
    fn name(root: &Partitioned, statement: usize) -> String {
        format!("p{}_by_{statement}", root.partitions)
    }

    async fn build(&self, builder: &PgDocumentBuilder) -> source::Result<Vec<Document>> {
        build_by(builder, &self.ids, self.statement).await
    }
}

/// Seeds the `partitioned_batch` roots and plans their cases, checked on a
/// builder dropped before any is measured; a case that doesn't build every
/// id is skipped with a message.
async fn setup_partitioned(client: &Client, url: &str) -> (Arc<SourceSpec>, Vec<Chunked>) {
    let roots = partitioned_roots();
    seed(client, &roots).await;
    let spec = Arc::new(spec(&roots));
    let builder = PgDocumentBuilder::connect(url, spec.clone()).await.unwrap();
    let mut cases = Vec::new();
    for root in PARTITIONED {
        // Evenly spread over the key range, so over the partitions. The keys
        // are 1 to `rows`, as `seed` writes them.
        let step = root.rows as usize / PARTITIONED_IDS;
        let wanted: Vec<RowKey> = (0..PARTITIONED_IDS)
            .map(|n| {
                let id = i32::try_from(n * step + 1).unwrap();
                RowKey(vec![(column("id"), GenericValue::Int(id))])
            })
            .collect();
        let Some(ids) = resolve(&builder, root.table, &wanted).await else {
            continue;
        };
        let ids = Arc::new(ids);
        for &statement in root.statements {
            let case = Chunked {
                name: Chunked::name(root, statement),
                ids: ids.clone(),
                statement,
            };
            match case.build(&builder).await {
                Ok(documents)
                    if documents.len() == PARTITIONED_IDS
                        && documents
                            .iter()
                            .all(|d| matches!(d, Document::Upsert { .. })) =>
                {
                    cases.push(case);
                }
                Ok(documents) => eprintln!(
                    "skipping `partitioned_batch/{}`: built {} documents, expected {PARTITIONED_IDS} upserts",
                    case.name,
                    documents.len()
                ),
                Err(error) => eprintln!(
                    "skipping `partitioned_batch/{}`: build_many failed: {error}",
                    case.name
                ),
            }
        }
    }
    (spec, cases)
}

/// The database, a session of the bench's own, and the cases of every group
/// but `partitioned_batch`: checked on a builder dropped before any is
/// measured, a case that doesn't build what it should skipped with a
/// message.
struct Setup {
    _container: Option<test_postgres::Container>,
    url: String,
    client: Client,
    spec: Arc<SourceSpec>,
    cases: Vec<Case>,
}

async fn setup() -> Setup {
    let (container, url) = connect().await;
    let client = test_postgres::sql::connect(&url).await.unwrap();
    let roots = roots();
    seed(&client, &roots).await;
    let spec = Arc::new(spec(&roots));
    let builder = PgDocumentBuilder::connect(&url, spec.clone())
        .await
        .unwrap();

    let mut keys = BTreeMap::new();
    for root in &roots {
        keys.insert(root.table, wal_keys(&client, root).await);
    }
    let mut planned: Vec<(Case, usize)> = Vec::new();
    let plain = keys.get("plain").unwrap();
    for &n in BATCHES {
        if let Some(ids) = resolve(&builder, "plain", plain.get(..n).unwrap()).await {
            planned.push((
                Case {
                    group: "batch",
                    name: n.to_string(),
                    ids: Arc::new(ids),
                },
                n,
            ));
        }
    }
    for &percent in HIT_PERCENTS {
        let hits = 1_000 * percent / 100;
        let mut mixed: Vec<RowKey> = plain.get(..hits).unwrap().to_vec();
        mixed.extend((hits..1_000).map(missing_key));
        if let Some(ids) = resolve(&builder, "plain", &mixed).await {
            planned.push((
                Case {
                    group: "hit_ratio",
                    name: percent.to_string(),
                    ids: Arc::new(ids),
                },
                hits,
            ));
        }
    }
    for root in &roots {
        let Some((group, name)) = root.case else {
            continue;
        };
        let wanted = keys.get(root.table).unwrap().get(..ROWS as usize).unwrap();
        if let Some(ids) = resolve(&builder, root.table, wanted).await {
            planned.push((
                Case {
                    group,
                    name: name.to_owned(),
                    ids: Arc::new(ids),
                },
                wanted.len(),
            ));
        }
        let sizes = SMALL_BATCHES
            .iter()
            .filter(|(key, _)| group == "key" && *key == name)
            .flat_map(|(_, sizes)| sizes.iter());
        for &size in sizes {
            let wanted = wanted.get(..size).unwrap();
            if let Some(ids) = resolve(&builder, root.table, wanted).await {
                planned.push((
                    Case {
                        group: "small_batch",
                        name: format!("{name}_{size}"),
                        ids: Arc::new(ids),
                    },
                    wanted.len(),
                ));
            }
        }
    }
    let mut cases = Vec::with_capacity(planned.len());
    for (case, hits) in planned {
        if builds(&builder, &case, hits).await {
            cases.push(case);
        }
    }
    Setup {
        _container: container,
        url,
        client,
        spec,
        cases,
    }
}

fn bench(c: &mut Criterion) {
    let rt = runtime();
    // Keep the runtime entered so the container's async teardown has one.
    let _guard = rt.enter();
    let Setup {
        _container,
        url,
        client,
        spec,
        cases,
    } = rt.block_on(setup());

    for group_name in ["batch", "hit_ratio", "key", "small_batch", "root"] {
        let mut group = c.benchmark_group(group_name);
        group.sample_size(20);
        group.warm_up_time(Duration::from_secs(1));
        group.measurement_time(Duration::from_secs(4));
        for case in cases.iter().filter(|case| case.group == group_name) {
            // Made by the first run of the case, so a case the filter leaves
            // out opens no connection.
            let own = std::cell::OnceCell::new();
            group.throughput(Throughput::Elements(case.ids.len() as u64));
            group.bench_with_input(
                BenchmarkId::from_parameter(&case.name),
                &case.ids,
                |b, ids| {
                    let builder: &Arc<PgDocumentBuilder> = own.get_or_init(|| {
                        rt.block_on(warm_builder(&client, &url, &spec, ids, ids.len().max(1)))
                    });
                    b.to_async(&rt)
                        .iter(|| async { builder.build_many(ids).await.unwrap() });
                },
            );
        }
        group.finish();
    }

    // Seeded by the first case Criterion runs: after the groups above were
    // measured, and never when the filter selects none of this group.
    let partitioned = std::cell::OnceCell::new();
    let mut group = c.benchmark_group("partitioned_batch");
    group.sample_size(10);
    group.warm_up_time(Duration::from_secs(1));
    group.measurement_time(Duration::from_secs(3));
    group.throughput(Throughput::Elements(PARTITIONED_IDS as u64));
    for root in PARTITIONED {
        for &statement in root.statements {
            let name = Chunked::name(root, statement);
            let own = std::cell::OnceCell::new();
            group.bench_function(BenchmarkId::from_parameter(&name), |b| {
                let (spec, cases): &(Arc<SourceSpec>, Vec<Chunked>) =
                    partitioned.get_or_init(|| rt.block_on(setup_partitioned(&client, &url)));
                let case = cases
                    .iter()
                    .find(|case| case.name == name)
                    .unwrap_or_else(|| panic!("`partitioned_batch/{name}` was skipped"));
                let builder: &Arc<PgDocumentBuilder> = own.get_or_init(|| {
                    rt.block_on(warm_builder(&client, &url, spec, &case.ids, case.statement))
                });
                b.to_async(&rt)
                    .iter(|| async { case.build(builder).await.unwrap() });
            });
        }
    }
    group.finish();
}

/// One index per root: `id`, `name`, and the `items` it has many of.
pub(crate) fn spec(roots: &[Root]) -> SourceSpec {
    let indexes = roots
        .iter()
        .map(|root| {
            let items = Field {
                field: field("items"),
                options: Default::default(),
                emit: true,
                source: FieldSource::Relation(Relation::Join(Join {
                    table: table(&format!("{}_items", root.table)),
                    primary_key: column("id"),
                    nullable: false,
                    kind: JoinKind::HasMany {
                        foreign_key: column("parent"),
                    },
                    filters: None,
                    // Ordered, so a plan change can't reorder a document's
                    // array: `just review-digest` compares the documents.
                    order_by: Some(vec![OrderBy {
                        column: column("id"),
                        direction: None,
                    }]),
                    limit: None,
                    fields: vec![column_field("id"), column_field("label")],
                    indexed: true,
                    on: vec![],
                })),
            };
            let schema = IndexSchema {
                version: 1,
                table: table(root.table),
                db_schema: DatabaseSchema::try_new("public").unwrap(),
                primary_key: Some(column("id")),
                doc_id: None,
                soft_delete: None,
                filters: None,
                fields: vec![column_field("id"), column_field("name"), items],
            };
            (IndexName::try_new(root.table).unwrap(), schema)
        })
        .collect();
    SourceSpec::new(indexes)
}

fn column_field(name: &str) -> Field {
    Field {
        field: field(name),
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

fn field(name: &str) -> FieldName {
    FieldName::try_new(name).unwrap()
}
pub(crate) fn column(name: &str) -> ColumnName {
    ColumnName::try_new(name).unwrap()
}
pub(crate) fn table(name: &str) -> TableName {
    TableName::try_new(name).unwrap()
}

criterion_group!(benches, bench);
criterion_main!(benches);
