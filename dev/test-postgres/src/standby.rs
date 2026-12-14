//! A real streaming standby beside a test's primary.
//!
//! The standby is a second Postgres server in the primary's own container,
//! copied with `pg_basebackup` and following over a physical replication slot,
//! so it needs no Docker network and no second image. It is a hot standby: it
//! answers reads, and `pg_is_in_recovery()` is true on it.
//!
//! Three steps, because the container publishes its ports when it starts:
//! [`publish`] the standby's port on the request, start the container, then
//! [`Standby::start`].
//!
//! ```no_run
//! use test_postgres::standby::{self, Standby};
//! use testcontainers_modules::testcontainers::{ImageExt, runners::AsyncRunner};
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
//! let request = test_postgres::image().with_cmd(["postgres", "-c", "wal_level=logical"]);
//! let container = standby::publish(request).start().await?;
//! let standby = Standby::start(&container).await?;
//! let url = format!("postgres://postgres:postgres@127.0.0.1:{}/postgres", standby.port());
//! # let _ = url;
//! # Ok(())
//! # }
//! ```
//!
//! Naming it in `synchronous_standby_names` ([`NAME`]) is the test's to do:
//! that is a setting of the primary.

use testcontainers_modules::postgres::Postgres;
use testcontainers_modules::testcontainers::core::{ExecCommand, IntoContainerPort};
use testcontainers_modules::testcontainers::{ContainerRequest, ImageExt};

use crate::Container;

/// The `application_name` the standby follows the primary with.
pub const NAME: &str = "standby";

/// The port the standby listens on inside the container, beside the primary's 5432.
const PORT: u16 = 5433;

/// The standby's data directory, outside the image's volume.
const DATA: &str = "/tmp/standby";

/// Why a standby step failed: the Docker call, or the script's own output.
pub type Error = Box<dyn std::error::Error + Send + Sync>;

/// Publish the standby's port beside the primary's.
pub fn publish(request: impl Into<ContainerRequest<Postgres>>) -> ContainerRequest<Postgres> {
    // One mapped port turns off publishing the image's own, so both are named.
    request
        .into()
        .with_mapped_port(0, 5432.tcp())
        .with_mapped_port(0, PORT.tcp())
}

/// A standby following the primary of one container.
#[derive(Debug)]
pub struct Standby {
    port: u16,
}

impl Standby {
    /// Copy the primary running in `container` and follow it. Returns once the
    /// standby answers queries. `container` must come from [`publish`].
    ///
    /// # Errors
    ///
    /// When the container is gone, its request was not [`publish`]ed, or the
    /// copy or the start fails (with the server's log).
    pub async fn start(container: &Container) -> Result<Self, Error> {
        let port = container.get_host_port_ipv4(PORT.tcp()).await?;
        as_postgres(
            container,
            &format!(
                "pg_basebackup -U postgres -D {DATA} -R -X stream -c fast -C -S {NAME} && \
                 chmod 700 {DATA}"
            ),
        )
        .await?;
        let standby = Self { port };
        standby.resume(container).await?;
        Ok(standby)
    }

    /// The standby's port on the host.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Stop the standby: the primary loses it as an operator's restart or a
    /// failed machine would make it. Its slot keeps the WAL it misses.
    ///
    /// # Errors
    ///
    /// When the server does not stop.
    pub async fn stop(&self, container: &Container) -> Result<(), Error> {
        // HAZARD: never `-m immediate`. The standby's postmaster is the
        // container's orphan, so the primary reaps it, and takes a non-zero
        // exit for the crash of one of its own processes and restarts.
        as_postgres(container, &format!("pg_ctl -D {DATA} -m fast -w stop")).await
    }

    /// Start a [`stop`](Self::stop)ped standby again; it catches up from the slot.
    ///
    /// # Errors
    ///
    /// When the server does not start (with its log).
    pub async fn resume(&self, container: &Container) -> Result<(), Error> {
        // `wal_level` is what a promoted standby needs to serve logical
        // replication, and what lets Postgres 16 and later make a logical slot
        // on the standby itself.
        as_postgres(
            container,
            &format!(
                "pg_ctl -D {DATA} -l {DATA}.log -w \
                 -o '-p {PORT} -c wal_level=logical -c cluster_name={NAME}' start \
                 || {{ cat {DATA}.log; exit 1; }}"
            ),
        )
        .await
    }

    /// Make the standby a primary of its own, and return once it is one.
    ///
    /// # Errors
    ///
    /// When the server does not leave recovery.
    pub async fn promote(&self, container: &Container) -> Result<(), Error> {
        as_postgres(container, &format!("pg_ctl -D {DATA} -w promote")).await
    }
}

/// Run `script` in `container` as the user that owns the servers.
async fn as_postgres(container: &Container, script: &str) -> Result<(), Error> {
    let script = format!("{{ {script}; }} 2>&1");
    let mut run = container
        .exec(ExecCommand::new([
            "su",
            "postgres",
            "-s",
            "/bin/sh",
            "-c",
            script.as_str(),
        ]))
        .await?;
    let output = run.stdout_to_vec().await?;
    match run.exit_code().await? {
        Some(0) => Ok(()),
        code => Err(format!(
            "`{script}` exited with {code:?}: {}",
            String::from_utf8_lossy(&output)
        )
        .into()),
    }
}
