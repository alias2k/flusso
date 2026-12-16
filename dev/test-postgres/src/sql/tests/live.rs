//! The setup client against a real Postgres. Requires Docker.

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
