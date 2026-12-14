//! `flusso run` when its Postgres connections go silent: packets dropped,
//! nothing closed, no reset. A laptop wakes, a NAT forgets its flows, a
//! failed-over proxy keeps the old sockets (issue #376). A proxy silences the
//! connections; flusso must notice, say so, and index what was committed
//! meanwhile, and must mistake neither an idle source, a busy walsender nor a
//! slow query for a silent one.
//!
//! Requires Docker. Ignored by default; run with:
//!
//! ```text
//! cargo nextest run -p flusso-cli --run-ignored all -E 'binary(silent_source)'
//! ```

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, unused_crate_dependencies)]

mod common;
#[path = "common/live.rs"]
mod live;

use std::time::{Duration, Instant};

use live::{Connections, Flusso, PgProxy, Project};
use serde_json::Value;
use sqlx::PgPool;

/// How soon flusso must say its source went silent: it notices within 30 s,
/// and the rest is the runner's.
const NOTICED: Duration = Duration::from_secs(45);

/// How soon a change must be indexed after a silence: noticing it, the
/// restart's waits, and the slot freed by the server.
const RECOVERED: Duration = Duration::from_secs(120);

/// `flusso run` behind a proxy that can go silent, its index seeded.
struct Deployment {
    flusso: Flusso,
    proxy: PgProxy,
    pool: PgPool,
    os_url: String,
    _containers: Box<dyn std::any::Any>,
}

impl Deployment {
    async fn start(name: &str) -> Self {
        Self::with_schema(name, None).await
    }

    /// A deployment whose documents count the rows of table `u`, so a lock on
    /// `u` makes a build wait while `t` can still be written.
    async fn counting_u(name: &str) -> Self {
        Self::with_schema(
            name,
            Some(
                "version: 1\ntable: t\nprimary_key: id\nfields:\n  - integer: id\n    \
                 required: true\n  - keyword: name\n    required: false\n  - count: us\n    \
                 table: u\n    foreign_key: t_id\n",
            ),
        )
        .await
    }

    async fn with_schema(name: &str, schema: Option<&str>) -> Self {
        let (pg, pg_url) = live::postgres(&[]).await;
        let (os, os_url) = common::start_opensearch().await;
        let pool = live::pool(&pg_url).await;
        sqlx::query("CREATE TABLE u (id int PRIMARY KEY, t_id int)")
            .execute(&pool)
            .await
            .unwrap();
        live::insert(&pool, 1..=10, "before").await;
        let proxy = PgProxy::start(pg.get_host_port_ipv4(5432).await.unwrap()).await;
        let project = Project::new(name, &proxy.url("postgres:postgres"), &os_url, "");
        if let Some(schema) = schema {
            std::fs::write(project.dir.join("t.schema.yml"), schema).unwrap();
        }
        let mut flusso = Flusso::start(&project, &[]).await;
        flusso.until_seeded().await;
        let deployment = Self {
            flusso,
            proxy,
            pool,
            os_url,
            _containers: Box::new((pg, os)),
        };
        deployment.rename(1, "warm").await;
        deployment.until_indexed(1, "warm", RECOVERED).await;
        deployment
    }

    async fn rename(&self, id: i32, name: &str) {
        sqlx::query("UPDATE t SET name = $2 WHERE id = $1")
            .bind(id)
            .bind(name)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    async fn until_indexed(&self, id: i32, name: &str, limit: Duration) {
        let deadline = Instant::now() + limit;
        loop {
            let documents = live::documents(&self.os_url, "t").await;
            if documents.get(&id).and_then(Option::as_deref) == Some(name) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "row {id} was never indexed as {name:?} within {limit:?}: /readyz {}, status \
                 {:#}\n{}",
                self.ready().await,
                live::status(self.flusso.public).await.unwrap_or_default(),
                self.flusso.stderr()
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    async fn signal_walsender(&self, signal: &str) {
        let pid: i32 = sqlx::query_scalar("SELECT active_pid FROM pg_replication_slots")
            .fetch_one(&self.pool)
            .await
            .unwrap();
        let kill = format!("COPY (SELECT 1) TO PROGRAM 'kill -{signal} {pid}'");
        sqlx::query(sqlx::AssertSqlSafe(kill))
            .execute(&self.pool)
            .await
            .unwrap();
    }

    /// What `/readyz` answers.
    async fn ready(&self) -> u16 {
        reqwest::get(format!("http://{}/readyz", self.flusso.public))
            .await
            .unwrap()
            .status()
            .as_u16()
    }
}

/// Every connection goes silent and the network is back at once: flusso
/// follows the source again by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires docker"]
async fn changes_are_indexed_again_after_every_connection_went_silent() {
    let deployment = Deployment::start("every").await;

    deployment.proxy.silence(Connections::All);
    deployment.rename(2, "after").await;

    deployment.until_indexed(2, "after", RECOVERED).await;
}

/// The replication stream alone goes silent, while every SQL query answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires docker"]
async fn changes_are_indexed_again_after_the_replication_stream_went_silent() {
    let deployment = Deployment::start("stream").await;

    deployment.proxy.silence(Connections::Replication);
    deployment.rename(2, "after").await;

    deployment.until_indexed(2, "after", RECOVERED).await;
}

/// The pools' connections go silent, while the replication stream delivers:
/// each is replaced as it is next used, long before anything restarts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires docker"]
async fn changes_are_indexed_again_after_the_sql_connections_went_silent() {
    let deployment = Deployment::start("pools").await;

    deployment.proxy.silence(Connections::Sql);
    deployment.rename(2, "after").await;

    deployment.until_indexed(2, "after", NOTICED).await;
}

/// The connections go silent under a document query the server is still
/// running: its answer never comes, and the document is built again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires docker"]
async fn a_document_being_built_when_the_connections_went_silent_is_built_again() {
    let deployment = Deployment::counting_u("building").await;
    let lock = locked_u(&deployment.pool).await;
    deployment.rename(2, "after").await;
    until_a_query_waits_on_u(&deployment.pool).await;

    deployment.proxy.silence(Connections::All);
    lock.rollback().await.unwrap();

    deployment.until_indexed(2, "after", RECOVERED).await;
}

/// A source that answers nothing at all, new connections included: `/status`
/// and `/readyz` say so, and flusso recovers once it answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires docker"]
async fn a_source_gone_silent_is_not_ready_until_it_answers_again() {
    let mut deployment = Deployment::start("unreachable").await;
    assert_eq!(deployment.ready().await, 200);

    deployment.proxy.unreachable();
    let status = deployment
        .flusso
        .until_status("not live", NOTICED, |status| status["phase"] != "live")
        .await;
    assert_eq!(deployment.ready().await, 503, "{status:#}");
    let error = status["last_error"].as_str().unwrap_or_default();
    assert!(error.contains("silent"), "{status:#}");

    // Long enough for the restarts to meet connections nobody answers.
    tokio::time::sleep(Duration::from_secs(40)).await;
    assert_eq!(deployment.ready().await, 503);
    deployment.rename(2, "after").await;
    deployment.proxy.reachable();

    deployment.until_indexed(2, "after", RECOVERED).await;
    assert_eq!(deployment.ready().await, 200);
}

/// A healthy source with nothing to send is not a silent one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires docker"]
async fn an_idle_deployment_stays_live() {
    let deployment = Deployment::start("idle").await;

    tokio::time::sleep(Duration::from_secs(80)).await;

    let status = live::status(deployment.flusso.public).await.unwrap();
    assert_eq!(status["phase"], "live", "{status:#}");
    assert_eq!(status["errors"], 0, "{status:#}");
    let log = deployment.flusso.stderr();
    assert_eq!(log.matches("opened replication stream").count(), 1, "{log}");
}

/// A walsender that decodes a large transaction it streams little of says
/// nothing for minutes. Frozen here, it keeps its stream: one that gave up on
/// it would decode the same transaction again, for good.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires docker"]
async fn a_walsender_busy_past_the_silence_keeps_its_stream() {
    let deployment = Deployment::start("busy").await;

    deployment.signal_walsender("STOP").await;
    deployment.rename(2, "after").await;
    tokio::time::sleep(Duration::from_secs(70)).await;
    deployment.signal_walsender("CONT").await;

    deployment.until_indexed(2, "after", NOTICED).await;
    let status = live::status(deployment.flusso.public).await.unwrap();
    assert_eq!(status["errors"], 0, "{status:#}");
    let log = deployment.flusso.stderr();
    assert_eq!(log.matches("opened replication stream").count(), 1, "{log}");
}

/// A query Postgres takes long to answer is neither cut short nor kept
/// quiet: `/status` and the log report it while it runs, and no longer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires docker"]
async fn a_slow_query_is_reported_and_left_running() {
    let mut deployment = Deployment::counting_u("slow").await;
    let lock = locked_u(&deployment.pool).await;
    deployment.rename(2, "after").await;

    let status = deployment
        .flusso
        .until_status("a slow query", Duration::from_secs(50), |status| {
            status["slow_query"].is_object()
        })
        .await;
    let slow = &status["slow_query"];
    assert!(slow["seconds"].as_f64().unwrap() >= 30.0, "{slow}");
    assert!(
        slow["purpose"].as_str().unwrap().contains("`t`"),
        "names the index: {slow}"
    );
    let log = deployment.flusso.stderr();
    assert!(log.contains("a source query is slow"), "{log}");
    assert_eq!(deployment.ready().await, 200, "slow, not silent");
    assert_eq!(status["errors"], 0, "{status:#}");

    lock.rollback().await.unwrap();
    deployment.until_indexed(2, "after", NOTICED).await;
    deployment
        .flusso
        .until_status("no slow query", NOTICED, |status| {
            status.get("slow_query") == Some(&Value::Null)
        })
        .await;
}

/// A transaction that makes every read of `u` wait until it ends.
async fn locked_u(pool: &PgPool) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut lock = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE u IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    lock
}

async fn until_a_query_waits_on_u(pool: &PgPool) {
    live::eventually(
        "a document query waits on the lock",
        Duration::from_secs(30),
        || async {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_locks WHERE relation = 'u'::regclass AND NOT granted",
            )
            .fetch_one(pool)
            .await
            .unwrap();
            waiting > 0
        },
    )
    .await;
}
