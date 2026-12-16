//! The setup client against a real Postgres. Requires Docker.

use std::task::Poll;

use testcontainers_modules::testcontainers::runners::AsyncRunner;
use tokio_postgres::types::Type;

use super::*;

async fn postgres() -> (crate::Container, String) {
    let container = crate::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    (container, url)
}

async fn text(client: &Client, sql: &str) -> String {
    client.query_one(sql, &[]).await.unwrap().get(0)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn connect_runs_a_typed_statement_and_reads_it_back() {
    let (_container, url) = postgres().await;
    let client = connect(&url).await.unwrap();
    client
        .batch_execute("CREATE TABLE t (id int, name text)")
        .await
        .unwrap();
    let rows = 3_i32;
    let name = "row";

    let inserted = client
        .execute_typed(
            "INSERT INTO t SELECT g, $2 FROM generate_series(1, $1) g",
            &[(&rows, Type::INT4), (&name, Type::TEXT)],
        )
        .await
        .unwrap();
    let read = client
        .query("SELECT id, name FROM t ORDER BY id", &[])
        .await
        .unwrap();

    assert_eq!(inserted, 3);
    let read: Vec<(i32, String)> = read.iter().map(|row| (row.get(0), row.get(1))).collect();
    assert_eq!(
        read,
        [
            (1, "row".to_owned()),
            (2, "row".to_owned()),
            (3, "row".to_owned())
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn the_session_is_the_one_sqlx_gave_whatever_the_database_sets() {
    let (_container, url) = postgres().await;
    connect(&url)
        .await
        .unwrap()
        .batch_execute(
            "ALTER DATABASE postgres SET TimeZone = 'Asia/Kolkata'; \
             ALTER DATABASE postgres SET DateStyle = 'German'; \
             ALTER DATABASE postgres SET extra_float_digits = 0",
        )
        .await
        .unwrap();

    let client = connect(&url).await.unwrap();

    assert_eq!(text(&client, "SHOW TimeZone").await, "UTC");
    assert_eq!(text(&client, "SHOW DateStyle").await, "ISO, MDY");
    assert_eq!(text(&client, "SHOW extra_float_digits").await, "2");
    assert_eq!(
        text(
            &client,
            "SELECT '2024-01-02 03:04:05+00'::timestamptz::text"
        )
        .await,
        "2024-01-02 03:04:05+00"
    );
    assert_eq!(
        text(&client, "SELECT (0.1::float8 + 0.2::float8)::text").await,
        "0.30000000000000004"
    );
}

async fn pool_of(url: &str, max: usize) -> Pool {
    PoolOptions::new()
        .max_connections(max)
        .connect(url)
        .await
        .unwrap()
}

async fn pid(on: &(impl Executor + ?Sized)) -> i32 {
    query_scalar::<i32>("SELECT pg_backend_pid()")
        .fetch_one(on)
        .await
        .unwrap()
}

/// `LOCK TABLE t` on a session of its own, waiting at most 5 s for it.
async fn takes_the_lock(url: &str) -> Result<(), Error> {
    raw_sql(
        "BEGIN; SET LOCAL lock_timeout = '5s'; \
         LOCK TABLE t IN ACCESS EXCLUSIVE MODE; COMMIT",
    )
    .execute(&pool_of(url, 1).await)
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn each_parameter_is_declared_as_sqlx_declared_it() {
    let (_container, url) = postgres().await;
    let pool = pool_of(&url, 1).await;
    let typeof_ = "SELECT pg_typeof($1)::text";
    let owned = "text".to_owned();

    let declared = [
        query_scalar(typeof_).bind(true).fetch_one(&pool).await,
        query_scalar(typeof_).bind(1_i16).fetch_one(&pool).await,
        query_scalar(typeof_).bind(1_i32).fetch_one(&pool).await,
        query_scalar(typeof_).bind(1_i64).fetch_one(&pool).await,
        query_scalar(typeof_).bind(1_f32).fetch_one(&pool).await,
        query_scalar(typeof_).bind(1_f64).fetch_one(&pool).await,
        query_scalar(typeof_).bind("text").fetch_one(&pool).await,
        query_scalar(typeof_)
            .bind(owned.clone())
            .fetch_one(&pool)
            .await,
        query_scalar(typeof_).bind(&owned).fetch_one(&pool).await,
        query_scalar(typeof_)
            .bind(Box::<str>::from("text"))
            .fetch_one(&pool)
            .await,
        query_scalar(typeof_)
            .bind(vec![1_u8])
            .fetch_one(&pool)
            .await,
        query_scalar(typeof_)
            .bind(&[1_u8][..])
            .fetch_one(&pool)
            .await,
        query_scalar(typeof_)
            .bind(None::<i32>)
            .fetch_one(&pool)
            .await,
    ]
    .map(Result::<String, _>::unwrap);

    assert_eq!(
        declared,
        [
            "boolean",
            "smallint",
            "integer",
            "bigint",
            "real",
            "double precision",
            "text",
            "text",
            "text",
            "text",
            "bytea",
            "bytea",
            "integer"
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn fetch_one_reads_the_first_of_several_rows() {
    let (_container, url) = postgres().await;
    let pool = pool_of(&url, 1).await;
    let three = "SELECT g FROM generate_series(1, 3) g";

    let first = query_scalar::<i32>(three).fetch_one(&pool).await.unwrap();
    let none = query("SELECT 1 WHERE false").fetch_one(&pool).await;
    let optional = query_scalar::<i32>("SELECT 1 WHERE false")
        .fetch_optional(&pool)
        .await
        .unwrap();
    let all = query_scalar::<i32>(three).fetch_all(&pool).await.unwrap();

    assert_eq!(first, 1);
    assert!(matches!(none, Err(Error::NoRow)), "{:?}", none.err());
    assert_eq!(optional, None);
    assert_eq!(all, [1, 2, 3]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_result_of_an_extension_type_reads_through_the_pool() {
    let (_container, url) = postgres().await;
    raw_sql(
        "CREATE EXTENSION citext; CREATE TYPE mood AS ENUM ('calm', 'busy'); \
         CREATE TABLE t (c citext, e mood); \
         INSERT INTO t SELECT 'row ' || g, 'calm' FROM generate_series(1, 50000) g",
    )
    .execute(&pool_of(&url, 1).await)
    .await
    .unwrap();
    let fresh = pool_of(&url, 1).await;

    let rows = tokio::time::timeout(
        Duration::from_secs(30),
        query("SELECT c, e, e::text FROM t").fetch_all(&fresh),
    )
    .await
    .expect("the rows arrive within 30 s")
    .unwrap();

    assert_eq!(rows.len(), 50_000);
    let first = rows.first().unwrap();
    assert!(first.get::<_, String>(0).starts_with("row "));
    assert_eq!(first.get::<_, String>(2), "calm");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn concurrent_leases_are_separate_sessions() {
    let (_container, url) = postgres().await;
    let pool = PoolOptions::new()
        .max_connections(2)
        .acquire_timeout(Duration::from_millis(200))
        .connect(&url)
        .await
        .unwrap();

    let first = pool.lease().await.unwrap();
    let second = pool.lease().await.unwrap();
    let pids = (pid(&first).await, pid(&second).await);
    let third = pool.lease().await;
    drop(first);
    let after_a_return = pool.lease().await;

    assert_ne!(pids.0, pids.1);
    assert!(
        matches!(third, Err(Error::TimedOut(_))),
        "{:?}",
        third.err()
    );
    assert_eq!(pid(&after_a_return.unwrap()).await, pids.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_terminated_session_is_replaced_at_the_next_lend() {
    let (_container, url) = postgres().await;
    let pool = pool_of(&url, 1).await;
    let other = pool_of(&url, 1).await;
    let terminated = pid(&pool).await;

    assert!(
        query_scalar::<bool>("SELECT pg_terminate_backend($1)")
            .bind(terminated)
            .fetch_one(&other)
            .await
            .unwrap()
    );
    let gone = async {
        while query_scalar::<i64>("SELECT count(*) FROM pg_stat_activity WHERE pid = $1")
            .bind(terminated)
            .fetch_one(&other)
            .await
            .unwrap()
            > 0
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), gone)
        .await
        .expect("the terminated backend exits");
    let replacement = pid(&pool).await;

    assert_ne!(replacement, terminated);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_dropped_transaction_releases_its_locks() {
    let (_container, url) = postgres().await;
    let pool = pool_of(&url, 1).await;
    raw_sql("CREATE TABLE t (id int)")
        .execute(&pool)
        .await
        .unwrap();
    let transaction = pool.begin().await.unwrap();
    query("LOCK TABLE t IN ACCESS EXCLUSIVE MODE")
        .execute(&transaction)
        .await
        .unwrap();

    drop(transaction);

    takes_the_lock(&url).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_rolled_back_transaction_keeps_its_session() {
    let (_container, url) = postgres().await;
    let pool = pool_of(&url, 2).await;
    raw_sql("CREATE TABLE t (id int)")
        .execute(&pool)
        .await
        .unwrap();
    let sessions = pool.sessions.status().size;
    let transaction = pool.begin().await.unwrap();
    query("LOCK TABLE t IN ACCESS EXCLUSIVE MODE")
        .execute(&transaction)
        .await
        .unwrap();
    let locked_on = pid(&transaction).await;

    transaction.rollback().await.unwrap();

    assert_eq!(pool.sessions.status().size, sessions);
    assert_eq!(pid(&pool).await, locked_on);
    takes_the_lock(&url).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_detached_session_leaves_the_pool() {
    let (_container, url) = postgres().await;
    let pool = pool_of(&url, 1).await;
    let lease = pool.lease().await.unwrap();
    let detached_pid = pid(&lease).await;

    let detached = lease.detach();

    assert_ne!(pid(&pool).await, detached_pid);
    assert_eq!(pid(&detached).await, detached_pid);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_lend_after_the_server_stopped_answering_times_out() {
    let (container, url) = postgres().await;
    let pool = PoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(1))
        .connect(&url)
        .await
        .unwrap();
    container.pause().await.unwrap();
    let start = std::time::Instant::now();

    let lend = pool.lease().await;

    let took = start.elapsed();
    container.unpause().await.unwrap();
    assert!(matches!(lend, Err(Error::TimedOut(_))), "{:?}", lend.err());
    assert!(
        took < Duration::from_secs(1) + Duration::from_secs(2),
        "{took:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_session_dropped_mid_statement_or_mid_transaction_is_never_lent_again() {
    let (_container, url) = postgres().await;
    let pool = pool_of(&url, 1).await;
    raw_sql("CREATE TABLE t (id int)")
        .execute(&pool)
        .await
        .unwrap();
    let sleeping = pid(&pool).await;

    let cut = tokio::time::timeout(
        Duration::from_millis(200),
        query("SELECT pg_sleep(30)").execute(&pool),
    )
    .await;
    let after_the_statement = tokio::time::timeout(Duration::from_secs(2), pid(&pool))
        .await
        .expect("the next lend answers at once");

    assert!(cut.is_err(), "the sleep is cut");
    assert_ne!(after_the_statement, sleeping);

    let transaction = pool.begin().await.unwrap();
    query("LOCK TABLE t IN ACCESS EXCLUSIVE MODE")
        .execute(&transaction)
        .await
        .unwrap();
    let locked_on = pid(&transaction).await;
    let mut commit = Box::pin(transaction.commit());
    let polled = std::future::poll_fn(|cx| Poll::Ready(commit.as_mut().poll(cx))).await;
    drop(commit);
    let after_the_transaction = pid(&pool).await;
    let state = query_scalar::<String>("SELECT state FROM pg_stat_activity WHERE pid = $1")
        .bind(after_the_transaction)
        .fetch_one(&pool_of(&url, 1).await)
        .await
        .unwrap();

    assert!(polled.is_pending(), "the commit is dropped after one poll");
    assert_ne!(after_the_transaction, locked_on);
    assert_eq!(state, "idle", "outside a transaction");
    takes_the_lock(&url).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_lease_with_one_of_two_statements_dropped_mid_way_is_never_lent_again() {
    let (_container, url) = postgres().await;
    let pool = pool_of(&url, 1).await;
    let lease = pool.lease().await.unwrap();
    let sleeping = pid(&lease).await;

    tokio::select! {
        biased;
        done = query("SELECT 1").execute(&lease) => {
            done.unwrap();
        }
        _ = query("SELECT pg_sleep(30)").execute(&lease) => unreachable!("the sleep is cut"),
    }
    drop(lease);
    let next = tokio::time::timeout(Duration::from_secs(2), pid(&pool))
        .await
        .expect("the next lend answers at once");

    assert_ne!(next, sleeping);
}
