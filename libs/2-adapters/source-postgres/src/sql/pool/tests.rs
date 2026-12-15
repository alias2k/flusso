#![allow(clippy::unwrap_used)]

use tokio::net::TcpListener;
use tokio::time::Instant;

use super::*;
use crate::sql::Type;

fn is_send<T: Send>(_: T) {}

#[tokio::test]
async fn the_pool_futures_are_send() {
    let pool = Pool::connect_lazy(
        "postgres://u@127.0.0.1:1/d?sslmode=disable",
        PoolOptions::new(1, Session::Plain),
        SourceHealth::default(),
    )
    .unwrap();
    let id = 1_i32;
    let binds = [(&id as _, Type::INT4)];
    is_send(pool.query_one(Purpose::Other("a test"), "SELECT $1", &binds));
    is_send(pool.query(Purpose::Other("a test"), "SELECT 1", &[]));
    is_send(pool.run(Purpose::Other("a test"), |lent| {
        Box::pin(async move { lent.execute("SELECT 1", &[]).await })
    }));
}

#[tokio::test]
async fn a_pool_is_never_built_with_deadpools_default_size() {
    for max_size in [1, 3] {
        let pool = Pool::connect_lazy(
            "postgres://u@127.0.0.1:1/d?sslmode=disable",
            PoolOptions::new(max_size, Session::Plain),
            SourceHealth::default(),
        )
        .unwrap();
        assert_eq!(pool.status().max_size, max_size);
    }
}

/// A server that accepts every connection and never answers.
async fn unanswering() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut accepted = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            accepted.push(socket);
        }
    });
    port
}

fn unanswered_pool(port: u16, options: PoolOptions) -> Pool {
    Pool::connect_lazy(
        &format!("postgres://u@127.0.0.1:{port}/d?sslmode=disable"),
        options,
        SourceHealth::default(),
    )
    .unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_lend_is_bounded_as_a_whole() {
    let wait = Duration::from_secs(4);
    let pool = unanswered_pool(
        unanswering().await,
        PoolOptions::new(1, Session::Plain).wait(wait),
    );

    let started = Instant::now();
    let lent = pool.lend().await;

    assert!(
        matches!(lent, Err(SqlError::ConnectTimedOut { within }) if within == wait),
        "{lent:?}"
    );
    assert!(started.elapsed() < CREATE_WITHIN, "{:?}", started.elapsed());
}

#[tokio::test(start_paused = true)]
async fn a_server_that_never_answers_is_a_connect_timeout_not_a_full_pool() {
    let pool = unanswered_pool(unanswering().await, PoolOptions::new(1, Session::Plain));

    let lent = pool.lend().await;

    assert!(
        matches!(lent, Err(SqlError::ConnectTimedOut { within }) if within == DEFAULT_WAIT),
        "{lent:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_lend_waiting_for_a_slot_another_lend_holds_is_a_pool_timeout() {
    let wait = Duration::from_secs(4);
    let pool = unanswered_pool(
        unanswering().await,
        PoolOptions::new(1, Session::Plain).wait(wait),
    );
    let opening = pool.clone();
    let holder = tokio::spawn(async move { opening.shared.pool.get().await.map(drop) });
    tokio::time::sleep(Duration::from_secs(1)).await;

    let lent = pool.lend().await;

    assert!(
        matches!(lent, Err(SqlError::PoolTimedOut { waited }) if waited == wait),
        "{lent:?}"
    );
    holder.abort();
}
