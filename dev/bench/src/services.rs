//! Postgres and OpenSearch for a run: containers by default, or an existing
//! pair through `BENCH_PG_URL` / `BENCH_OS_URL` (the Postgres must have
//! `wal_level = logical` and accept plain-text connections, which the
//! harness's own sessions open, and both must be empty — the harness creates
//! the scenario's tables and flusso creates its indexes).
//!
//! With a delay (`--pg-delay-ms`, `delay.rs`) flusso reaches Postgres through
//! Toxiproxy: [`Services::flusso_pg_url`] is the proxied URL, while
//! [`Services::pg_url`] stays direct for the harness's own sessions.
//!
//! The rig (`rig/rig.sh`) runs flusso as a container on the servers' own
//! network: `BENCH_FLUSSO_PG_URL` / `BENCH_FLUSSO_OS_URL` are the URLs flusso
//! is given there, and `BENCH_PG_CONTAINER` / `BENCH_OS_CONTAINER` the
//! external servers' container ids, for their CPU time.

use std::time::Duration;

use anyhow::{Context, Result};
use testcontainers_modules::testcontainers::core::wait::HttpWaitStrategy;
use testcontainers_modules::testcontainers::core::{IntoContainerPort, WaitFor};
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use testcontainers_modules::testcontainers::{ContainerAsync, GenericImage, ImageExt};

/// The same OpenSearch image the e2e suites use; recorded in every report, as
/// the Postgres image (`test_postgres::image_name`) is, so an image bump is
/// visible as one.
pub(crate) const OPENSEARCH_IMAGE: &str = "opensearchproject/opensearch:2";

#[derive(Debug)]
pub(crate) struct Services {
    /// Postgres, direct: the harness's seeding, writers and probes.
    pub(crate) pg_url: String,
    /// Postgres as flusso reaches it: through Toxiproxy under a delay, else
    /// `pg_url`.
    pub(crate) flusso_pg_url: String,
    pub(crate) os_url: String,
    /// OpenSearch as flusso reaches it: `BENCH_FLUSSO_OS_URL` when flusso
    /// runs in a container on the servers' network, else `os_url`.
    pub(crate) flusso_os_url: String,
    /// What actually served the run: the image, or `external` for an env URL.
    pub(crate) pg_image: String,
    pub(crate) os_image: String,
    /// The round trip added between flusso and Postgres, and what it measured.
    pub(crate) pg_delay: Option<crate::delay::RoundTrip>,
    /// The containers' ids, for their CPU time (profile, #654).
    pub(crate) pg_container: Option<String>,
    pub(crate) os_container: Option<String>,
    _delay: Option<crate::delay::Delay>,
    _pg: Option<test_postgres::Container>,
    _os: Option<ContainerAsync<GenericImage>>,
}

/// Start (or take) the two services; `pg_delay_ms` puts Toxiproxy between
/// flusso and Postgres.
pub(crate) async fn start(pg_delay_ms: Option<u64>) -> Result<Services> {
    let (pg_url, pg_image, pg) = match std::env::var("BENCH_PG_URL") {
        Ok(url) => (url, "external".to_owned(), None),
        Err(_) => {
            let image = test_postgres::image_name();
            tracing::info!(%image, "starting Postgres");
            let container = test_postgres::image()
                .with_cmd([
                    "postgres",
                    "-c",
                    "wal_level=logical",
                    "-c",
                    "max_wal_senders=10",
                    "-c",
                    "max_replication_slots=10",
                    // The backfill profile (#654) reads the statements' times.
                    "-c",
                    "shared_preload_libraries=pg_stat_statements",
                    "-c",
                    "pg_stat_statements.track_planning=on",
                    "-c",
                    "pg_stat_statements.max=10000",
                ])
                .start()
                .await
                .context("starting the Postgres container")?;
            let port = container.get_host_port_ipv4(5432).await?;
            (
                format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres"),
                image,
                Some(container),
            )
        }
    };
    let (os_url, os_image, os) = match std::env::var("BENCH_OS_URL") {
        Ok(url) => (url, "external".to_owned(), None),
        Err(_) => {
            tracing::info!(image = OPENSEARCH_IMAGE, "starting OpenSearch");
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
                .with_env_var("OPENSEARCH_JAVA_OPTS", "-Xms1g -Xmx1g")
                .with_startup_timeout(Duration::from_secs(180))
                .start()
                .await
                .context("starting the OpenSearch container")?;
            let port = container.get_host_port_ipv4(9200).await?;
            (
                format!("http://127.0.0.1:{port}"),
                OPENSEARCH_IMAGE.to_owned(),
                Some(container),
            )
        }
    };
    let delay = match pg_delay_ms {
        Some(added_ms) => Some(crate::delay::start(&pg_url, added_ms).await?),
        None => None,
    };
    Ok(Services {
        flusso_pg_url: delay.as_ref().map_or_else(
            || std::env::var("BENCH_FLUSSO_PG_URL").unwrap_or_else(|_| pg_url.clone()),
            |delay| delay.url.clone(),
        ),
        flusso_os_url: std::env::var("BENCH_FLUSSO_OS_URL").unwrap_or_else(|_| os_url.clone()),
        pg_delay: delay.as_ref().map(|delay| delay.round_trip.clone()),
        pg_container: pg
            .as_ref()
            .map(|container| container.id().to_owned())
            .or_else(|| std::env::var("BENCH_PG_CONTAINER").ok()),
        os_container: os
            .as_ref()
            .map(|container| container.id().to_owned())
            .or_else(|| std::env::var("BENCH_OS_CONTAINER").ok()),
        _delay: delay,
        pg_url,
        os_url,
        pg_image,
        os_image,
        _pg: pg,
        _os: os,
    })
}

impl Services {
    /// What served the run, as recorded in every point's `extra.images`.
    pub(crate) fn images(&self) -> crate::report::Images {
        crate::report::Images {
            postgres: self.pg_image.clone(),
            opensearch: self.os_image.clone(),
            pg_delay_ms: self.pg_delay.as_ref().map(|delay| delay.added_ms),
        }
    }
}
