//! Continuity e2e: [`ChangeCapture::continuity`] must report
//! [`Continuity::Fresh`] exactly while the replication slot is missing and
//! [`Continuity::Resumed`] once it exists, without ever creating it itself;
//! [`ChangeCapture::prepare`] creates it, idempotently. Together that is what
//! lets the engine stage rebuilds *before* the slot comes into existence, so a
//! crash in between re-stages instead of trusting a stale seed (issue #120).
//!
//! Requires Docker. Ignored by default; run with:
//!
//! ```text
//! cargo test -p sources-postgres --test continuity -- --ignored
//! ```

#![allow(clippy::unwrap_used, unused_crate_dependencies)]

use std::time::{Duration, Instant};

use source::cdc::{ChangeCapture, Continuity, Landed, SourcePosition};
use source_postgres::{ReplicationConfig, WalChangeCapture};
use sqlx::Row;
use sqlx::postgres::PgPoolOptions;
use testcontainers_modules::testcontainers::ImageExt;
use testcontainers_modules::testcontainers::runners::AsyncRunner;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn continuity_is_read_only_and_prepare_creates_the_slot() {
    let container = test_postgres::image()
        .with_cmd([
            "postgres",
            "-c",
            "wal_level=logical",
            "-c",
            "max_wal_senders=10",
            "-c",
            "max_replication_slots=10",
        ])
        .start()
        .await
        .unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let pool = PgPoolOptions::new().connect(&url).await.unwrap();

    // One capture per "run", as each `flusso run` builds its own.
    let run = || {
        let replication = ReplicationConfig::new(
            "127.0.0.1",
            "postgres",
            "postgres",
            "postgres",
            "flusso",
            "flusso",
        )
        .with_port(port);
        WalChangeCapture::new(replication, url.clone())
    };
    let slot_exists = || async {
        sqlx::query("SELECT count(*) AS n FROM pg_replication_slots WHERE slot_name = 'flusso'")
            .fetch_one(&pool)
            .await
            .unwrap()
            .try_get::<i64, _>("n")
            .unwrap()
            == 1
    };

    let first = run();
    assert_eq!(first.continuity().await.unwrap(), Continuity::Fresh);
    assert!(
        !slot_exists().await,
        "continuity is read-only: asking must not create the slot"
    );
    assert_eq!(
        first.continuity().await.unwrap(),
        Continuity::Fresh,
        "still fresh until prepare runs"
    );

    first.prepare().await.unwrap();
    assert!(slot_exists().await, "prepare created the slot");
    assert_eq!(first.continuity().await.unwrap(), Continuity::Resumed);
    first.prepare().await.unwrap();
    assert!(slot_exists().await, "prepare is idempotent");

    // A restart finds the slot the previous run created.
    let second = run();
    assert_eq!(second.continuity().await.unwrap(), Continuity::Resumed);

    // The operator drops the slot (a replaced database drops it too, since
    // Postgres refuses DROP DATABASE while a logical slot is bound to it).
    sqlx::query("SELECT pg_drop_replication_slot('flusso')")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        second.continuity().await.unwrap(),
        Continuity::Fresh,
        "a missing slot is a fresh start again"
    );
}

/// What the capture reads off the slot is what the slot holds: its lag, where
/// a stream starts, and who holds it. Each of these swallows or logs a read
/// it can't decode, so only a comparison with the slot itself catches one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn the_slot_reads_back_as_its_lag_start_position_and_holder() {
    let container = test_postgres::image()
        .with_cmd([
            "postgres",
            "-c",
            "wal_level=logical",
            "-c",
            "max_wal_senders=10",
            "-c",
            "max_replication_slots=10",
        ])
        .start()
        .await
        .unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let admin = test_postgres::sql::connect(&url).await.unwrap();
    let run = || {
        let replication = ReplicationConfig::new(
            "127.0.0.1",
            "postgres",
            "postgres",
            "postgres",
            "flusso",
            "flusso",
        )
        .with_port(port);
        WalChangeCapture::new(replication, url.clone())
    };

    let first = run();
    first.prepare().await.unwrap();
    assert!(
        first.lag().await.unwrap().is_some(),
        "a slot that exists has a lag"
    );
    let confirmed = admin
        .query_one(
            "SELECT pg_wal_lsn_diff(confirmed_flush_lsn, '0/0')::bigint \
             FROM pg_replication_slots WHERE slot_name = 'flusso'",
            &[],
        )
        .await
        .unwrap()
        .get::<_, i64>(0);
    assert!(confirmed > 0, "a new slot confirms its creation point");

    let _stream = first.live().await.unwrap();
    assert_eq!(
        first.reached(Landed::Idle),
        Some(SourcePosition(u64::try_from(confirmed).unwrap())),
        "a stream starts where the slot confirmed"
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    let holder = loop {
        let pid = admin
            .query_one(
                "SELECT active_pid FROM pg_replication_slots WHERE slot_name = 'flusso'",
                &[],
            )
            .await
            .unwrap()
            .get::<_, Option<i32>>(0);
        if let Some(pid) = pid {
            break pid;
        }
        assert!(
            Instant::now() < deadline,
            "the first stream never held the slot"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let seen = admin
        .query_one(
            "SELECT a.application_name, host(a.client_addr), a.client_port, \
                to_char(a.backend_start AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS') \
             FROM pg_stat_activity a WHERE a.pid = $1",
            &[&holder],
        )
        .await
        .unwrap();
    let (name, addr, client_port, since) = (
        seen.get::<_, String>(0),
        seen.get::<_, String>(1),
        seen.get::<_, i32>(2),
        seen.get::<_, String>(3),
    );

    let Err(refusal) = run().live().await else {
        panic!("a second stream opened on a held slot");
    };

    let refusal = refusal.to_string();
    let expected = format!(
        "in use by Postgres backend {holder} (application_name \"{name}\", \
         from {addr}:{client_port}, connected since {since} UTC)"
    );
    assert!(
        refusal.contains(&expected),
        "the refusal names every column of the holder, {expected}: {refusal}"
    );
}
