//! The layer against a real Postgres. Requires Docker.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use source::cdc::StatementCounts;
use testcontainers_modules::testcontainers::core::{CopyDataSource, IntoContainerPort};
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use testcontainers_modules::testcontainers::{ContainerAsync, GenericImage, ImageExt};
use tokio::time::{Instant, sleep};
use tokio_postgres::error::SqlState;

use crate::source_health::{Purpose, SourceHealth};
use crate::sql::connection::{Returned, State, on_return};
use crate::sql::pool::Lent;
use crate::sql::row::raw;
use crate::sql::{
    ConnectSpec, Connection, Ending, Pool, PoolOptions, Session, SqlError, Type, get, position,
};

const TEST: Purpose = Purpose::Other("a test");

async fn postgres() -> (test_postgres::Container, String) {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres?sslmode=disable");
    (container, url)
}

async fn open(url: &str, session: Session) -> Connection {
    let spec = Arc::new(ConnectSpec::parse(url).unwrap());
    Connection::open(&spec, session).await.unwrap()
}

async fn pool(url: &str, options: PoolOptions) -> Pool {
    Pool::connect(url, options, SourceHealth::default())
        .await
        .unwrap()
}

async fn pid(pool: &Pool) -> i32 {
    pool.run(TEST, |lent| Box::pin(async move { Ok(lent.backend_pid()) }))
        .await
        .unwrap()
        .unwrap()
}

async fn count(connection: &mut Connection, sql: &str) -> i64 {
    get(&connection.query_one(sql, &[]).await.unwrap(), 0).unwrap()
}

/// Whether `pid` still runs a query, as `observer` sees.
async fn busy(observer: &mut Connection, pid: i32) -> bool {
    let row = observer
        .query_one(
            "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE pid = $1 AND state = 'active')",
            &[(&pid, Type::INT4)],
        )
        .await
        .unwrap();
    get(&row, 0).unwrap()
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_connection_silenced_alone_mid_query_fails_within_thirty_seconds() {
    use test_postgres::route::Route;

    let (container, url_a) = postgres().await;
    let route = Route::open(container.id()).unwrap();
    let url_b = format!(
        "postgres://postgres:postgres@{}:5432/postgres?sslmode=disable",
        route.address()
    );
    let health = SourceHealth::default();
    health.watch(&url_a).unwrap();
    let pool = Pool::connect(&url_b, PoolOptions::new(1, Session::Plain), health.clone())
        .await
        .unwrap();
    let mut observer = open(&url_a, Session::Plain).await;
    let sleeper = pid(&pool).await;

    let t0 = Instant::now();
    let query = tokio::spawn(async move {
        pool.query_one(Purpose::Other("sleeping"), "SELECT pg_sleep(600)", &[])
            .await
    });
    while !busy(&mut observer, sleeper).await {
        sleep(Duration::from_millis(50)).await;
    }
    route.silence().unwrap();
    assert!(
        t0.elapsed() < Duration::from_secs(5),
        "setup: the silence landed late"
    );

    let answer = tokio::time::timeout_at(t0 + Duration::from_secs(35), query)
        .await
        .expect("the query was still waiting 35 s after its route went silent")
        .unwrap();
    let elapsed = t0.elapsed();
    let slow = health.slow_query();
    let error = answer.unwrap_err();
    let text = error.to_string();
    assert!(
        elapsed > Duration::from_secs(10) && elapsed < Duration::from_secs(30),
        "{elapsed:?} {text}"
    );
    assert!(silence_class(&error), "{error:?}");
    assert!(text.contains("connection closed: "), "{text}");
    assert!(slow.is_none(), "{slow:?}");
}

/// Whether `error` is a connection the socket declared dead because the peer
/// stopped answering. When keepalive or `TCP_USER_TIMEOUT` ends it, Linux
/// reports the last soft error the socket recorded (`EHOSTUNREACH` once
/// resolving the next hop for a probe or retransmission failed, as on a
/// detached Docker network), else `ETIMEDOUT`.
fn silence_class(error: &SqlError) -> bool {
    use std::io::ErrorKind::{HostUnreachable, NetworkUnreachable, TimedOut};

    matches!(
        error,
        SqlError::Closed {
            ending: Some(Ending::Io {
                kind: TimedOut | HostUnreachable | NetworkUnreachable,
                ..
            })
        }
    )
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn an_idle_connection_on_a_silenced_route_is_not_lent() {
    use test_postgres::route::Route;

    let (container, url_a) = postgres().await;
    let route = Route::open(container.id()).unwrap();
    let url_b = format!(
        "postgres://postgres:postgres@{}:5432/postgres?sslmode=disable",
        route.address()
    );
    let health = SourceHealth::default();
    health.watch(&url_a).unwrap();
    let wait = Duration::from_secs(8);
    let pool = Pool::connect(
        &url_b,
        PoolOptions::new(1, Session::Plain).wait(wait),
        health,
    )
    .await
    .unwrap();
    pid(&pool).await;
    sleep(Duration::from_millis(1100)).await;
    route.silence().unwrap();

    // The replacement times out where the route drops its packets, and fails
    // at once where the host already knows the address is gone.
    let started = Instant::now();
    let lent = pool.lend().await;
    assert!(
        matches!(
            lent,
            Err(SqlError::ConnectTimedOut { .. } | SqlError::Connect { .. })
        ),
        "{lent:?}"
    );
    let waited = started.elapsed();
    assert!(
        waited >= crate::sql::TEST_WITHIN,
        "the lend test was skipped: {waited:?}"
    );
    assert!(waited < wait + Duration::from_secs(1), "{waited:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_connection_whose_query_was_abandoned_is_never_lent_again() {
    let (_container, url) = postgres().await;
    let pool = pool(&url, PoolOptions::new(1, Session::Plain)).await;
    let mut observer = open(&url, Session::Plain).await;
    let abandoned = pid(&pool).await;

    let sleeping = pool.clone();
    let query =
        tokio::spawn(async move { sleeping.query_one(TEST, "SELECT pg_sleep(60)", &[]).await });
    while !busy(&mut observer, abandoned).await {
        sleep(Duration::from_millis(20)).await;
    }
    query.abort();
    let _aborted = query.await;

    assert_ne!(pid(&pool).await, abandoned);
    let cancelled_by = Instant::now() + Duration::from_secs(2);
    while busy(&mut observer, abandoned).await {
        assert!(
            Instant::now() < cancelled_by,
            "the abandoned query still runs"
        );
        sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_statement_abandoned_inside_a_transaction_is_cancelled() {
    let (_container, url) = postgres().await;
    let pool = pool(&url, PoolOptions::new(1, Session::Plain)).await;
    let mut observer = open(&url, Session::Plain).await;
    let abandoned = pid(&pool).await;

    let sleeping = pool.clone();
    let query = tokio::spawn(async move {
        sleeping
            .run(TEST, |lent| {
                Box::pin(async move {
                    let mut transaction = lent.transaction().await?;
                    transaction.execute("SELECT pg_sleep(60)", &[]).await
                })
            })
            .await
    });
    while !busy(&mut observer, abandoned).await {
        sleep(Duration::from_millis(20)).await;
    }
    query.abort();
    let _aborted = query.await;

    assert_ne!(pid(&pool).await, abandoned);
    let cancelled_by = Instant::now() + Duration::from_secs(2);
    while busy(&mut observer, abandoned).await {
        assert!(
            Instant::now() < cancelled_by,
            "the abandoned statement still runs"
        );
        sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_connection_that_died_while_idle_is_replaced_on_lend() {
    let (_container, url) = postgres().await;
    let pool = pool(&url, PoolOptions::new(1, Session::Plain)).await;
    let mut observer = open(&url, Session::Plain).await;
    let first = pid(&pool).await;
    observer
        .query("SELECT pg_terminate_backend($1)", &[(&first, Type::INT4)])
        .await
        .unwrap();
    sleep(Duration::from_millis(1100)).await;

    assert_ne!(pid(&pool).await, first);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_connection_that_died_while_lent_is_not_returned() {
    let (_container, url) = postgres().await;
    let pool = pool(&url, PoolOptions::new(1, Session::Plain)).await;
    let mut observer = open(&url, Session::Plain).await;
    let lent = pool.lend().await.unwrap();
    let first = lent.backend_pid().unwrap();
    observer
        .query("SELECT pg_terminate_backend($1)", &[(&first, Type::INT4)])
        .await
        .unwrap();
    let closed_by = Instant::now() + Duration::from_secs(5);
    while !lent.is_closed() {
        assert!(
            Instant::now() < closed_by,
            "the terminated connection still looks open"
        );
        sleep(Duration::from_millis(20)).await;
    }
    drop(lent);

    let started = Instant::now();
    let next = pool.lend().await.unwrap();
    assert!(
        started.elapsed() < crate::sql::TEST_WITHIN,
        "{:?}",
        started.elapsed()
    );
    assert_ne!(next.backend_pid(), Some(first));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn every_connection_overrides_the_databases_settings() {
    let (_container, url) = postgres().await;
    let mut admin = open(&url, Session::Plain).await;
    admin
        .batch_execute(
            "ALTER DATABASE postgres SET DateStyle = 'SQL, DMY'; \
             ALTER DATABASE postgres SET TimeZone = 'Asia/Kolkata'; \
             ALTER DATABASE postgres SET extra_float_digits = 0; \
             ALTER DATABASE postgres SET bytea_output = 'escape'; \
             ALTER DATABASE postgres SET jit = on",
        )
        .await
        .unwrap();
    let show = async |connection: &mut Connection, setting: &str| -> String {
        let row = connection
            .query_one(&format!("SHOW {setting}"), &[])
            .await
            .unwrap();
        get(&row, 0).unwrap()
    };

    let mut plain = open(&url, Session::Plain).await;
    assert_eq!(show(&mut plain, "DateStyle").await, "ISO, MDY");
    assert_eq!(show(&mut plain, "TimeZone").await, "UTC");
    assert_eq!(show(&mut plain, "extra_float_digits").await, "0");

    let mut builder = open(&url, Session::Builder).await;
    assert_eq!(show(&mut builder, "DateStyle").await, "ISO, MDY");
    assert_eq!(show(&mut builder, "TimeZone").await, "UTC");
    assert_eq!(show(&mut builder, "extra_float_digits").await, "2");
    assert_eq!(show(&mut builder, "bytea_output").await, "hex");
    assert_eq!(show(&mut builder, "jit").await, "off");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_server_that_refuses_the_jit_setting_still_connects() {
    let container = test_postgres::pinned(test_postgres::Pinned::NoJitParameter)
        .start()
        .await
        .unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres?sslmode=disable");
    let mut builder = open(&url, Session::Builder).await;
    let row = builder.query_one("SHOW bytea_output", &[]).await.unwrap();
    assert_eq!(get::<String>(&row, 0).unwrap(), "hex");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_statement_is_prepared_once_per_connection() {
    let (_container, url) = postgres().await;
    let mut connection = open(&url, Session::Plain).await;
    for n in 0..10_i32 {
        let row = connection
            .query_one("SELECT $1 + 0", &[(&n, Type::INT4)])
            .await
            .unwrap();
        assert_eq!(get::<i32>(&row, 0).unwrap(), n);
    }
    let row = connection
        .query_one(
            "SELECT count(*), min(parameter_types::text) FROM pg_prepared_statements \
             WHERE statement = 'SELECT $1 + 0'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(get::<i64>(&row, 0).unwrap(), 1);
    assert_eq!(get::<String>(&row, 1).unwrap(), "{integer}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn the_cache_never_holds_more_than_its_capacity() {
    let (_container, url) = postgres().await;
    let mut connection = open(&format!("{url}&statement-cache-capacity=3"), Session::Plain).await;
    for n in 0..5 {
        connection.query(&format!("SELECT {n}"), &[]).await.unwrap();
    }
    assert_eq!(
        count(
            &mut connection,
            "SELECT count(*) FROM pg_prepared_statements"
        )
        .await,
        3
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_capacity_of_zero_keeps_no_statement() {
    let (_container, url) = postgres().await;
    let mut connection = open(&format!("{url}&statement-cache-capacity=0"), Session::Plain).await;
    for n in 0..5 {
        connection.query(&format!("SELECT {n}"), &[]).await.unwrap();
    }
    let kept = count(
        &mut connection,
        "SELECT count(*) FROM pg_prepared_statements WHERE statement NOT LIKE '%pg_prepared%'",
    )
    .await;
    assert_eq!(kept, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_statement_whose_result_type_changed_is_prepared_again_once() {
    let (_container, url) = postgres().await;
    let mut connection = open(&url, Session::Plain).await;
    connection
        .batch_execute("CREATE TABLE t (v int); INSERT INTO t VALUES (7)")
        .await
        .unwrap();
    let row = connection.query_one("SELECT * FROM t", &[]).await.unwrap();
    assert_eq!(get::<i32>(&row, 0).unwrap(), 7);
    connection
        .batch_execute("ALTER TABLE t ALTER COLUMN v TYPE bigint")
        .await
        .unwrap();
    let row = connection.query_one("SELECT * FROM t", &[]).await.unwrap();
    assert_eq!(get::<i64>(&row, 0).unwrap(), 7);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_statement_the_server_lost_is_prepared_again_once() {
    let (_container, url) = postgres().await;
    let mut connection = open(&url, Session::Plain).await;
    connection.query_one("SELECT 1", &[]).await.unwrap();
    connection.batch_execute("DEALLOCATE ALL").await.unwrap();
    connection.query_one("SELECT 1", &[]).await.unwrap();
    assert_eq!(connection.freshness().state, State::Idle);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_pools_statement_counts_move_as_its_queries_run() {
    let (_container, url) = postgres().await;
    let health = SourceHealth::default();
    let pool = Pool::connect(
        &format!("{url}&statement-cache-capacity=2"),
        PoolOptions::new(1, Session::Plain).named("builder"),
        health.clone(),
    )
    .await
    .unwrap();

    pool.batch_execute(TEST, "CREATE TABLE t (v int); INSERT INTO t VALUES (7)")
        .await
        .unwrap();
    pool.query(TEST, "SELECT 1", &[]).await.unwrap();
    pool.query(TEST, "SELECT 1", &[]).await.unwrap();
    pool.query(TEST, "SELECT 2", &[]).await.unwrap();
    pool.query(TEST, "SELECT * FROM t", &[]).await.unwrap();
    pool.batch_execute(TEST, "DEALLOCATE ALL").await.unwrap();
    pool.query(TEST, "SELECT * FROM t", &[]).await.unwrap();
    pool.batch_execute(TEST, "ALTER TABLE t ALTER COLUMN v TYPE bigint")
        .await
        .unwrap();
    pool.query(TEST, "SELECT * FROM t", &[]).await.unwrap();

    let statements = health.statements();
    assert_eq!(statements.len(), 1, "{statements:?}");
    let builder = statements.first().unwrap();
    assert_eq!(builder.pool, "builder");
    assert_eq!(
        builder.counts,
        StatementCounts {
            hits: 3,
            prepares: 5,
            evictions: 1,
            stale_missing: 1,
            stale_result_type: 1,
        }
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn inside_a_transaction_a_stale_statement_fails_and_is_evicted() {
    let (_container, url) = postgres().await;
    let mut connection = open(&url, Session::Plain).await;
    connection
        .batch_execute("CREATE TABLE t (v int); INSERT INTO t VALUES (7)")
        .await
        .unwrap();
    connection.query_one("SELECT * FROM t", &[]).await.unwrap();
    connection
        .batch_execute("ALTER TABLE t ALTER COLUMN v TYPE bigint")
        .await
        .unwrap();

    let mut transaction = connection.transaction().await.unwrap();
    let error = transaction
        .query_one("SELECT * FROM t", &[])
        .await
        .unwrap_err();
    assert_eq!(
        error.sqlstate(),
        Some(&SqlState::FEATURE_NOT_SUPPORTED),
        "{error}"
    );
    transaction.rollback().await.unwrap();

    let row = connection.query_one("SELECT * FROM t", &[]).await.unwrap();
    assert_eq!(get::<i64>(&row, 0).unwrap(), 7);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn first_row_rules_match_sqlx() {
    let (_container, url) = postgres().await;
    let mut connection = open(&url, Session::Plain).await;
    let series = "SELECT generate_series(1, 3)";
    let first = connection.query_first(series, &[]).await.unwrap().unwrap();
    assert_eq!(get::<i32>(&first, 0).unwrap(), 1);
    let one = connection.query_one(series, &[]).await.unwrap();
    assert_eq!(get::<i32>(&one, 0).unwrap(), 1);
    assert!(
        connection
            .query_first("SELECT 1 WHERE false", &[])
            .await
            .unwrap()
            .is_none()
    );
    let none = connection.query_one("SELECT 1 WHERE false", &[]).await;
    assert!(matches!(none, Err(SqlError::NoRow)), "{none:?}");
    assert_eq!(connection.freshness().state, State::Idle);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn an_error_after_the_first_row_is_the_result() {
    let (_container, url) = postgres().await;
    let mut connection = open(&url, Session::Plain).await;
    let sql = "SELECT 1 / (x - 2) FROM generate_series(1, 3) x";
    for first in [
        connection.query_first(sql, &[]).await.map(|_| ()),
        connection.query_one(sql, &[]).await.map(|_| ()),
    ] {
        let error = first.unwrap_err();
        assert_eq!(
            error.sqlstate(),
            Some(&SqlState::DIVISION_BY_ZERO),
            "{error}"
        );
    }
    assert_eq!(connection.freshness().state, State::Idle);
    connection.query_one("SELECT 1", &[]).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_deferred_constraint_failing_at_commit_is_the_result() {
    let (_container, url) = postgres().await;
    let mut connection = open(&url, Session::Plain).await;
    connection
        .batch_execute(
            "CREATE TABLE parent (id int PRIMARY KEY); \
             CREATE TABLE child (id int, parent int REFERENCES parent DEFERRABLE INITIALLY DEFERRED)",
        )
        .await
        .unwrap();
    let inserted = connection
        .query_first("INSERT INTO child VALUES (1, 99) RETURNING id", &[])
        .await;
    let error = inserted.unwrap_err();
    assert_eq!(
        error.sqlstate(),
        Some(&SqlState::FOREIGN_KEY_VIOLATION),
        "{error}"
    );
    assert_eq!(connection.freshness().state, State::Idle);
    connection.query_one("SELECT 1", &[]).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_lost_typeinfo_statement_breaks_the_connection() {
    let (_container, url) = postgres().await;
    let mut connection = open(&url, Session::Plain).await;
    connection
        .batch_execute(
            "CREATE EXTENSION citext; CREATE TABLE ct (v citext); \
             INSERT INTO ct VALUES ('a'); CREATE TYPE mood AS ENUM ('happy')",
        )
        .await
        .unwrap();
    connection.query("SELECT v FROM ct", &[]).await.unwrap();
    connection.batch_execute("DEALLOCATE ALL").await.unwrap();

    let error = connection
        .query("SELECT 'happy'::mood", &[])
        .await
        .unwrap_err();
    assert_eq!(
        error.sqlstate(),
        Some(&SqlState::INVALID_SQL_STATEMENT_NAME),
        "{error}"
    );
    assert_eq!(connection.freshness().state, State::Broken);
    assert!(matches!(
        on_return(&connection.freshness()),
        Returned::Discard(_)
    ));
    let opened = connection.transaction().await;
    assert!(matches!(opened, Err(SqlError::Setup(_))), "{opened:?}");
    assert_eq!(connection.freshness().state, State::Broken);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_raw_column_is_the_bytes_postgres_sent() {
    let (_container, url) = postgres().await;
    let mut connection = open(&url, Session::Plain).await;
    let row = connection
        .query_one(
            "SELECT '{\"a\":1}'::jsonb, '\\x0102'::bytea, NULL::text",
            &[],
        )
        .await
        .unwrap();
    let (json, json_type) = raw(&row, 0).unwrap();
    assert_eq!(json_type, &Type::JSONB);
    assert_eq!(json.bytes.and_then(|bytes| bytes.first()), Some(&1));
    let (bytes, bytes_type) = raw(&row, 1).unwrap();
    assert_eq!(bytes_type, &Type::BYTEA);
    assert_eq!(bytes.bytes, Some(&[1_u8, 2][..]));
    assert_eq!(raw(&row, 2).unwrap().0.bytes, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_server_error_reads_as_postgres_wrote_it() {
    let (_container, url) = postgres().await;
    let mut connection = open(&url, Session::Plain).await;
    let error = connection.query("SELECT 1/0", &[]).await.unwrap_err();
    assert_eq!(error.sqlstate(), Some(&SqlState::DIVISION_BY_ZERO));
    assert_eq!(error.to_string(), "division by zero");

    let error = connection
        .batch_execute(
            "DO $$ BEGIN RAISE EXCEPTION 'it broke' USING DETAIL = 'the detail', \
             HINT = 'the hint'; END $$",
        )
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "it broke\nDETAIL: the detail\nHINT: the hint"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_connection_ended_by_the_server_says_why() {
    let (_container, url) = postgres().await;
    let mut connection = open(&url, Session::Plain).await;
    connection
        .batch_execute("SET idle_session_timeout = '1s'")
        .await
        .unwrap();
    sleep(Duration::from_secs(2)).await;
    let error = connection.query("SELECT 1", &[]).await.unwrap_err();
    assert!(
        matches!(
            &error,
            SqlError::Closed {
                ending: Some(Ending::Server(_))
            }
        ),
        "{error:?}"
    );
    assert!(
        error.to_string().contains("idle-session timeout"),
        "{error}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_silence_closes_the_lent_connections_and_drops_the_idle_ones() {
    let (_container, url) = postgres().await;
    let health = SourceHealth::default();
    let pool = Pool::connect(&url, PoolOptions::new(2, Session::Plain), health.clone())
        .await
        .unwrap();
    let mut lent = pool.lend().await.unwrap();
    let idle = pool.lend().await.unwrap();
    let pids = [lent.backend_pid(), idle.backend_pid()];
    drop(idle);
    let returned_by = Instant::now() + Duration::from_secs(5);
    while pool.status().available == 0 {
        assert!(
            Instant::now() < returned_by,
            "the idle connection never came back"
        );
        sleep(Duration::from_millis(20)).await;
    }

    health.declare_silent();

    assert_eq!(pool.status().size, 1, "the idle connection is dropped");
    let error = lent.query("SELECT 1", &[]).await.unwrap_err();
    assert!(matches!(error, SqlError::Closed { .. }), "{error:?}");
    drop(lent);
    assert_eq!(pool.status().size, 0);
    let next = pool.lend().await.unwrap();
    assert!(!pids.contains(&next.backend_pid()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_close_cancels_the_running_query_and_sends_nothing_for_an_idle_one() {
    let (_container, url) = postgres().await;
    let health = SourceHealth::default();
    let pool = Pool::connect(&url, PoolOptions::new(2, Session::Plain), health.clone())
        .await
        .unwrap();
    let mut observer = open(&url, Session::Plain).await;
    let idle = pool.lend().await.unwrap();
    let idle_pid = idle.backend_pid();
    let sleeping = pool.clone();
    let query = tokio::spawn(async move {
        sleeping
            .run(TEST, |lent| {
                Box::pin(async move {
                    let pid = lent.backend_pid();
                    let answer = lent.query_one("SELECT pg_sleep(60)", &[]).await;
                    Ok((pid, answer))
                })
            })
            .await
    });
    let sleeper = loop {
        let row = observer
            .query_first(
                "SELECT pid FROM pg_stat_activity WHERE query = 'SELECT pg_sleep(60)' AND state = 'active'",
                &[],
            )
            .await
            .unwrap();
        if let Some(row) = row {
            break get::<i32>(&row, 0).unwrap();
        }
        sleep(Duration::from_millis(20)).await;
    };

    let started = Instant::now();
    let cancelled = health.close(Duration::from_millis(500)).await;

    assert!(started.elapsed() < Duration::from_millis(600));
    assert_eq!(cancelled.running, 1);
    assert_eq!(cancelled.sent, 1);
    let (pid, answer) = tokio::time::timeout(Duration::from_secs(5), query)
        .await
        .expect("the cancelled query still runs")
        .unwrap()
        .unwrap();
    assert_eq!(pid, Some(sleeper));
    let error = answer.unwrap_err();
    assert!(
        matches!(&error, SqlError::Server(server) if *server.code() == SqlState::QUERY_CANCELED),
        "{error:?}"
    );
    assert!(!busy(&mut observer, sleeper).await);
    let idle_session = observer
        .query_one(
            "SELECT state FROM pg_stat_activity WHERE pid = $1",
            &[(&idle_pid.unwrap(), Type::INT4)],
        )
        .await
        .unwrap();
    assert_eq!(get::<String>(&idle_session, 0).unwrap(), "idle");
    drop(idle);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_close_with_nothing_running_sends_nothing() {
    let (_container, url) = postgres().await;
    let health = SourceHealth::default();
    let pool = Pool::connect(&url, PoolOptions::new(2, Session::Plain), health.clone())
        .await
        .unwrap();
    let _idle = pool.lend().await.unwrap();

    let cancelled = health.close(Duration::from_millis(500)).await;

    assert_eq!(cancelled, crate::Cancelled::default());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn after_a_close_no_statement_starts_on_a_lent_connection_or_a_new_lend() {
    let (_container, url) = postgres().await;
    let health = SourceHealth::default();
    let pool = Pool::connect(&url, PoolOptions::new(2, Session::Plain), health.clone())
        .await
        .unwrap();
    let mut observer = open(&url, Session::Plain).await;
    let mut lent = pool.lend().await.unwrap();
    let lent_pid = lent.backend_pid().unwrap();

    let cancelled = health.close(Duration::from_millis(500)).await;

    assert_eq!(cancelled, crate::Cancelled::default());
    let error = lent.query("SELECT pg_sleep(60)", &[]).await.unwrap_err();
    assert!(matches!(error, SqlError::PoolClosed), "{error:?}");
    let error = lent.transaction().await.map(|_| ()).unwrap_err();
    assert!(matches!(error, SqlError::PoolClosed), "{error:?}");
    let error = pool.query_one(TEST, "SELECT 1", &[]).await.unwrap_err();
    assert!(matches!(error, SqlError::PoolClosed), "{error:?}");
    assert!(!busy(&mut observer, lent_pid).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_close_cancels_a_commit_still_running() {
    let (_container, url) = postgres().await;
    let health = SourceHealth::default();
    let pool = Pool::connect(&url, PoolOptions::new(1, Session::Plain), health.clone())
        .await
        .unwrap();
    let mut observer = open(&url, Session::Plain).await;
    pool.batch_execute(
        TEST,
        "CREATE TABLE t (v int);
         CREATE FUNCTION slow() RETURNS trigger LANGUAGE plpgsql AS
           $$ BEGIN PERFORM pg_sleep(60); RETURN NULL; END $$;
         CREATE CONSTRAINT TRIGGER slow AFTER INSERT ON t
           DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION slow();",
    )
    .await
    .unwrap();
    let committer = pid(&pool).await;
    let committing = pool.clone();
    let commit = tokio::spawn(async move {
        committing
            .run(TEST, |lent| {
                Box::pin(async move {
                    let mut transaction = lent.transaction().await?;
                    transaction
                        .batch_execute("INSERT INTO t VALUES (1)")
                        .await?;
                    transaction.commit().await
                })
            })
            .await
    });
    while !busy(&mut observer, committer).await {
        sleep(Duration::from_millis(20)).await;
    }

    let cancelled = health.close(Duration::from_millis(500)).await;

    assert_eq!(cancelled.running, 1);
    assert_eq!(cancelled.sent, 1);
    let committed = tokio::time::timeout(Duration::from_secs(5), commit)
        .await
        .expect("the cancelled commit still runs")
        .unwrap();
    let error = committed.unwrap_err();
    assert!(
        matches!(&error, SqlError::Server(server) if *server.code() == SqlState::QUERY_CANCELED),
        "{error:?}"
    );
    assert!(!busy(&mut observer, committer).await);
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_close_whose_cancel_the_server_never_answers_ends_within_its_bound() {
    use test_postgres::route::Route;

    let (container, url_a) = postgres().await;
    let route = Route::open(container.id()).unwrap();
    let url_b = format!(
        "postgres://postgres:postgres@{}:5432/postgres?sslmode=disable",
        route.address()
    );
    let health = SourceHealth::default();
    let pool = Pool::connect(&url_b, PoolOptions::new(1, Session::Plain), health.clone())
        .await
        .unwrap();
    let mut observer = open(&url_a, Session::Plain).await;
    let sleeper = pid(&pool).await;
    let query =
        tokio::spawn(async move { pool.query_one(TEST, "SELECT pg_sleep(600)", &[]).await });
    while !busy(&mut observer, sleeper).await {
        sleep(Duration::from_millis(20)).await;
    }
    route.silence().unwrap();

    let started = Instant::now();
    let cancelled = health.close(Duration::from_millis(500)).await;

    let took = started.elapsed();
    assert!(took >= Duration::from_millis(500), "{took:?}");
    assert!(took < Duration::from_millis(700), "{took:?}");
    assert_eq!(cancelled.running, 1);
    assert_eq!(cancelled.sent, 0);
    query.abort();
}

/// Wait until every connection `pool` holds is back and idle.
async fn all_returned(pool: &Pool) {
    let returned_by = Instant::now() + Duration::from_secs(5);
    while pool.status().available != pool.status().size {
        assert!(Instant::now() < returned_by, "a connection never came back");
        sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_connection_that_just_answered_is_returned_and_lent_without_a_test() {
    let (_container, url) = postgres().await;
    let pool = pool(&url, PoolOptions::new(1, Session::Plain)).await;
    sleep(Duration::from_millis(500)).await;
    let mut lent = pool.lend().await.unwrap();
    lent.query("SELECT 1", &[]).await.unwrap();
    let tested_on_lend = lent.tests_run();
    drop(lent);
    all_returned(&pool).await;

    let again = pool.lend().await.unwrap();

    assert_eq!(
        again.tests_run(),
        tested_on_lend,
        "no test on return or lend"
    );
    let freshness = again.freshness();
    assert!(
        freshness.idle + Duration::from_millis(400) < freshness.age,
        "the return did not move `returned_at`: {freshness:?}"
    );
    drop(again);
    all_returned(&pool).await;
    sleep(crate::sql::JUST_TESTED + Duration::from_millis(100)).await;

    let later = pool.lend().await.unwrap();

    assert_eq!(later.tests_run(), tested_on_lend + 1, "tested on lend");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_connection_whose_last_statement_failed_is_tested_on_return() {
    let (_container, url) = postgres().await;
    let pool = pool(&url, PoolOptions::new(1, Session::Plain)).await;
    let mut lent = pool.lend().await.unwrap();
    lent.query("SELECT 1", &[]).await.unwrap();
    lent.query("SELECT 1/0", &[]).await.unwrap_err();
    let tested_before = lent.tests_run();
    drop(lent);
    all_returned(&pool).await;

    let again = pool.lend().await.unwrap();

    assert_eq!(
        again.tests_run(),
        tested_before + 1,
        "tested once, on return"
    );
}

/// The level and severity of every server notice logged.
#[derive(Default)]
struct Notices(std::sync::Mutex<Vec<(tracing::Level, String)>>);

struct Severity(Option<String>);

impl tracing::field::Visit for Severity {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "severity" {
            self.0 = Some(value.to_owned());
        }
    }

    fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
}

impl tracing::Subscriber for Notices {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        if event.metadata().target() != crate::sql::NOTICE_TARGET {
            return;
        }
        let mut severity = Severity(None);
        event.record(&mut severity);
        self.0
            .lock()
            .unwrap()
            .push((*event.metadata().level(), severity.0.unwrap_or_default()));
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

// A current-thread runtime: the driving task logs on this thread, where the
// test's subscriber is the default.
#[tokio::test]
#[ignore = "requires docker"]
async fn notices_keep_their_severity() {
    let (_container, url) = postgres().await;
    let notices = Arc::new(Notices::default());
    let _default = tracing::subscriber::set_default(Arc::clone(&notices));
    let mut connection = open(&url, Session::Plain).await;

    connection
        .batch_execute(
            "SET client_min_messages = debug5; \
             DO $$ BEGIN \
               RAISE WARNING 'w'; RAISE NOTICE 'n'; RAISE INFO 'i'; RAISE LOG 'l'; \
               RAISE DEBUG 'd'; \
             END $$",
        )
        .await
        .unwrap();

    let raised = notices.0.lock().unwrap().clone();
    let expected = [
        (tracing::Level::WARN, "WARNING"),
        (tracing::Level::INFO, "NOTICE"),
        (tracing::Level::TRACE, "INFO"),
        (tracing::Level::TRACE, "LOG"),
        (tracing::Level::DEBUG, "DEBUG"),
    ];
    for (level, severity) in expected {
        assert!(
            raised.iter().any(|(l, s)| *l == level && s == severity),
            "{severity} not logged at {level}: {raised:?}"
        );
    }
}

/// Reject every non-SSL TCP connection; the local socket stays open for initdb.
const PG_HBA: &str = "local all all trust\n\
                      hostssl all all 0.0.0.0/0 scram-sha-256\n\
                      hostssl all all ::0/0 scram-sha-256\n";

const BOOT: &str = "chown postgres:postgres /tls/server.key \
                    && chmod 600 /tls/server.key \
                    && exec docker-entrypoint.sh postgres \
                       -c ssl=on \
                       -c ssl_cert_file=/tls/server.crt \
                       -c ssl_key_file=/tls/server.key \
                       -c hba_file=/tls/pg_hba.conf";

async fn ssl_only_postgres() -> (test_postgres::Container, String) {
    let fixture = |name: &str| {
        std::fs::read(format!(
            "{}/tests/fixtures/tls/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    };
    let container = test_postgres::image()
        .with_copy_to(
            "/tls/server.crt",
            CopyDataSource::Data(fixture("rotation-server-a.crt").into()),
        )
        .with_copy_to(
            "/tls/server.key",
            CopyDataSource::Data(fixture("rotation-server-a.key").into()),
        )
        .with_copy_to(
            "/tls/pg_hba.conf",
            CopyDataSource::Data(PG_HBA.as_bytes().to_vec().into()),
        )
        .with_cmd(["sh", "-c", BOOT])
        .start()
        .await
        .unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    (
        container,
        format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres"),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_hostssl_only_server_takes_require_and_refuses_disable() {
    let (_container, url) = ssl_only_postgres().await;
    let mut connection = open(&format!("{url}?sslmode=require"), Session::Plain).await;
    connection.query_one("SELECT 1", &[]).await.unwrap();

    let spec = Arc::new(ConnectSpec::parse(&format!("{url}?sslmode=disable")).unwrap());
    let refused = Connection::open(&spec, Session::Plain).await.unwrap_err();
    assert_eq!(
        refused.sqlstate(),
        Some(&SqlState::INVALID_AUTHORIZATION_SPECIFICATION),
        "{refused}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn verify_full_connects_with_the_ca_and_the_ip_name() {
    let (_container, url) = ssl_only_postgres().await;
    let ca = format!(
        "{}/tests/fixtures/tls/rotation-ca-a.crt",
        env!("CARGO_MANIFEST_DIR")
    );
    let mut connection = open(
        &format!("{url}?sslmode=verify-full&sslrootcert={ca}"),
        Session::Plain,
    )
    .await;
    connection.query_one("SELECT 1", &[]).await.unwrap();

    let spec = Arc::new(ConnectSpec::parse(&format!("{url}?sslmode=verify-full")).unwrap());
    assert!(
        Connection::open(&spec, Session::Plain).await.is_err(),
        "no CA, no trust"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_pool_and_a_transaction_serve_every_kind_of_statement() {
    let (_container, url) = postgres().await;
    let pool = pool(&url, PoolOptions::new(2, Session::Plain)).await;
    pool.batch_execute(TEST, "CREATE TABLE t (v int)")
        .await
        .unwrap();
    let seven = 7_i32;
    let inserted = pool
        .execute(
            TEST,
            "INSERT INTO t VALUES ($1), ($1)",
            &[(&seven, Type::INT4)],
        )
        .await
        .unwrap();
    assert_eq!(inserted, 2);
    let first = pool
        .query_first(TEST, "SELECT v FROM t", &[])
        .await
        .unwrap();
    assert_eq!(get::<i32>(&first.unwrap(), 0).unwrap(), 7);
    assert_eq!(
        pool.query(TEST, "SELECT v FROM t", &[])
            .await
            .unwrap()
            .len(),
        2
    );

    let mut connection = open(&url, Session::Plain).await;
    let mut transaction = connection.transaction().await.unwrap();
    transaction
        .batch_execute("SET LOCAL statement_timeout = '5s'")
        .await
        .unwrap();
    let deleted = transaction
        .execute("DELETE FROM t WHERE v = $1", &[(&seven, Type::INT4)])
        .await
        .unwrap();
    assert_eq!(deleted, 2);
    assert!(
        transaction
            .query("SELECT v FROM t", &[])
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        transaction
            .query_first("SELECT v FROM t", &[])
            .await
            .unwrap()
            .is_none()
    );
    transaction.commit().await.unwrap();
    assert_eq!(connection.freshness().state, State::Idle);
    assert_eq!(count(&mut connection, "SELECT count(*) FROM t").await, 0);
}

async fn backend_pid(lent: &mut Lent) -> Result<i32, SqlError> {
    get(&lent.query_one("SELECT pg_backend_pid()", &[]).await?, 0)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_failed_transaction_is_rolled_back_and_its_connection_kept() {
    let (_container, url) = postgres().await;
    let pool = pool(&url, PoolOptions::new(1, Session::Plain)).await;

    let (before, settled) = pool
        .run(TEST, |lent| {
            Box::pin(async move {
                let pid = backend_pid(lent).await?;
                let mut transaction = lent.transaction().await?;
                let ran = transaction.batch_execute("SELECT 1; SELECT 1/0").await;
                let settled = transaction.settle(ran).await;
                Ok((pid, settled))
            })
        })
        .await
        .unwrap();
    let after = pid(&pool).await;

    let error = settled.unwrap_err();
    assert_eq!(
        error.sqlstate(),
        Some(&SqlState::DIVISION_BY_ZERO),
        "{error}"
    );
    assert_eq!(before, after);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_transaction_whose_commit_fails_is_not_lent_again() {
    let (_container, url) = postgres().await;
    let pool = pool(&url, PoolOptions::new(1, Session::Plain)).await;
    pool.batch_execute(
        TEST,
        "CREATE TABLE once (v int UNIQUE DEFERRABLE INITIALLY DEFERRED)",
    )
    .await
    .unwrap();

    let committed = pool
        .run(TEST, |lent| {
            Box::pin(async move {
                let pid = backend_pid(lent).await?;
                let mut transaction = lent.transaction().await?;
                let ran = transaction
                    .batch_execute("INSERT INTO once VALUES (1); INSERT INTO once VALUES (1)")
                    .await;
                let settled = transaction.settle(ran).await;
                let state = lent.freshness().state;
                let open = !lent.is_closed();
                Ok((pid, settled, state, open))
            })
        })
        .await
        .unwrap();
    let (before, settled, state, open) = committed;
    let after = pid(&pool).await;

    let error = settled.unwrap_err();
    assert_eq!(
        error.sqlstate(),
        Some(&SqlState::UNIQUE_VIOLATION),
        "{error}"
    );
    assert_eq!(state, State::InTransaction);
    assert!(
        open,
        "the connection must stay open for the state to decide"
    );
    assert_ne!(before, after);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_column_is_read_by_the_first_of_its_name() {
    let (_container, url) = postgres().await;
    let mut connection = open(&url, Session::Builder).await;

    let row = connection
        .query_one("SELECT 1 AS a, 2 AS a, 3 AS b", &[])
        .await
        .unwrap();

    assert_eq!(position(&row, "a"), Some(0));
    assert_eq!(position(&row, "b"), Some(2));
    assert_eq!(position(&row, "c"), None);
    assert_eq!(get::<i32>(&row, "a").unwrap(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_result_of_an_extension_type_reads_many_rows_on_a_fresh_connection() {
    let (_container, url) = postgres().await;
    let mut admin = open(&url, Session::Plain).await;
    admin
        .batch_execute(
            "CREATE EXTENSION citext; \
             CREATE TYPE mood AS ENUM ('calm', 'busy')",
        )
        .await
        .unwrap();
    let pool = pool(&url, PoolOptions::new(1, Session::Builder)).await;

    let started = Instant::now();
    let rows = pool
        .query(
            TEST,
            "SELECT i::text::citext AS c, \
                    (CASE WHEN i % 2 = 0 THEN 'calm' ELSE 'busy' END)::mood AS m \
             FROM generate_series(1, 50000) AS i",
            &[],
        )
        .await
        .unwrap();

    assert!(
        started.elapsed() < Duration::from_secs(30),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(rows.len(), 50_000);
    let last = rows.last().unwrap();
    assert_eq!(get::<String>(last, "c").unwrap(), "50000");
    let (mood, ty) = raw(last, 1).unwrap();
    assert_eq!(mood.bytes, Some(&b"calm"[..]));
    assert_eq!(ty.name(), "mood");
}

/// PgBouncer 1.26.1 in transaction mode in front of `postgres`, its links
/// reset after every transaction when `reset_always` is `"1"`.
async fn transaction_pooler(
    postgres: &test_postgres::Container,
    reset_always: &str,
) -> (ContainerAsync<GenericImage>, String) {
    let address = postgres.get_bridge_ip_address().await.unwrap();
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
    let port = pooler.get_host_port_ipv4(5432.tcp()).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres?sslmode=disable");
    (pooler, url)
}

/// A builder session through a pooler that is still starting.
async fn open_when_ready(url: &str) -> Connection {
    let spec = Arc::new(ConnectSpec::parse(url).unwrap());
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match Connection::open(&spec, Session::Builder).await {
            Ok(connection) => return connection,
            Err(error) if Instant::now() < deadline => {
                tracing::debug!(%error, "the pooler is not ready yet");
                sleep(Duration::from_millis(200)).await;
            }
            Err(error) => panic!("the pooler never accepted a connection: {error}"),
        }
    }
}

/// `DateStyle`, `TimeZone` and the server process, read in one statement so
/// all three come from the one link it ran on.
async fn settings_and_link(connection: &mut Connection) -> (String, String, i32) {
    let row = connection
        .query_one(
            "SELECT current_setting('DateStyle'), current_setting('TimeZone'), pg_backend_pid()",
            &[],
        )
        .await
        .unwrap();
    (
        get(&row, 0).unwrap(),
        get(&row, 1).unwrap(),
        get(&row, 2).unwrap(),
    )
}

/// A builder session whose `SET`s changed nothing on its link (another
/// builder session had already set them there, so the server reported no
/// change to the pooler) still reads `ISO, MDY` and `UTC` on a fresh link
/// at the database's and role's other settings, with and without
/// `server_reset_query_always`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_builder_session_keeps_its_settings_on_a_fresh_pooled_link() {
    let (container, url) = postgres().await;
    let mut admin = open(&url, Session::Plain).await;
    admin
        .batch_execute(
            "ALTER DATABASE postgres SET DateStyle = 'SQL, DMY'; \
             ALTER DATABASE postgres SET TimeZone = 'America/New_York'; \
             ALTER ROLE postgres SET TimeZone = 'Asia/Kolkata'",
        )
        .await
        .unwrap();
    let iso_utc = |(date_style, time_zone, _): &(String, String, i32)| {
        (date_style.clone(), time_zone.clone()) == ("ISO, MDY".to_owned(), "UTC".to_owned())
    };

    for reset_always in ["0", "1"] {
        let (_pooler, pooled) = transaction_pooler(&container, reset_always).await;
        let mut first = open_when_ready(&pooled).await;
        let mut second = open_when_ready(&pooled).await;
        let on_first = settings_and_link(&mut first).await;
        let on_second = settings_and_link(&mut second).await;
        let (held, on_fresh_link) = tokio::join!(
            first.query_one("SELECT pg_backend_pid() FROM pg_sleep(1)", &[]),
            async {
                sleep(Duration::from_millis(300)).await;
                settings_and_link(&mut second).await
            },
        );
        let held: i32 = get(&held.unwrap(), 0).unwrap();

        assert_eq!(on_first.2, on_second.2, "both sessions began on one link");
        assert_eq!(held, on_first.2, "the first session held that link");
        assert_ne!(on_fresh_link.2, held, "the second session moved to another");
        for read in [&on_first, &on_second, &on_fresh_link] {
            assert!(iso_utc(read), "reset_always = {reset_always}: {read:?}");
        }
    }
}
