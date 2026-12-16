//! The `sync-standby` scenario's emulated synchronous standby (issue #343).
//!
//! Behind a synchronous standby every commit is flushed to the WAL, then waits
//! for the standby's answer before new snapshots see it, and flusso holds the
//! change until then. Instead of a second server this names a standby that
//! never answers and cancels each waiting commit once it has waited
//! [`ROUND_TRIP`]: the commit is in the WAL that long before it is visible,
//! as behind a standby with that round trip. What it does not model is a real
//! standby's own throughput or jitter.
//!
//! Only the scenario's writers wait (their sessions set `synchronous_commit =
//! on`); every other session commits locally. The two server settings it
//! changes are put back when the emulation is dropped, the run failing
//! included: to what `ALTER SYSTEM` had set before, or reset.

use std::time::Duration;

use std::sync::Arc;

use anyhow::{Context, Result};
use test_postgres::sql::tokio_postgres::Client;
use test_postgres::sql::tokio_postgres::types::Type;

use crate::writer::Writers;

/// How long each commit waits before the canceller releases it.
pub(crate) const ROUND_TRIP: Duration = Duration::from_millis(2);

/// The settings the emulation changes.
const SETTINGS: [&str; 2] = ["synchronous_commit", "synchronous_standby_names"];

/// The running emulation; dropping it stops releasing commits and puts the
/// server settings back.
#[derive(Debug)]
pub(crate) struct Standby {
    canceller: tokio::task::JoinHandle<()>,
    admin: Arc<Client>,
    /// Each setting's earlier `ALTER SYSTEM` value; `None`: there was none.
    before: Vec<(&'static str, Option<String>)>,
}

impl Drop for Standby {
    fn drop(&mut self) {
        self.canceller.abort();
        let admin = Arc::clone(&self.admin);
        let before = std::mem::take(&mut self.before);
        let restored = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(restore(&admin, &before))
        });
        if let Err(error) = restored {
            tracing::error!(
                %error,
                "could not put synchronous_commit and synchronous_standby_names back; \
                 reset them by hand"
            );
        }
    }
}

/// Each setting's value in `postgresql.auto.conf`, where `ALTER SYSTEM` writes.
async fn altered(admin: &Client) -> Result<Vec<(&'static str, Option<String>)>> {
    let mut before = Vec::new();
    for name in SETTINGS {
        let rows = admin
            .query_typed(
                "SELECT setting FROM pg_file_settings \
                 WHERE name = $1 AND sourcefile LIKE '%postgresql.auto.conf' AND applied",
                &[(&name, Type::TEXT)],
            )
            .await
            .context("reading the settings ALTER SYSTEM had set")?;
        let value = match rows.first() {
            Some(row) => row
                .try_get::<_, Option<String>>(0)
                .context("reading a setting ALTER SYSTEM had set")?,
            None => None,
        };
        before.push((name, value));
    }
    Ok(before)
}

async fn restore(admin: &Client, before: &[(&'static str, Option<String>)]) -> Result<()> {
    for (name, value) in before {
        let statement = match value {
            Some(value) => format!("ALTER SYSTEM SET {name} = '{}'", value.replace('\'', "''")),
            None => format!("ALTER SYSTEM RESET {name}"),
        };
        admin.batch_execute(&statement).await?;
    }
    admin.batch_execute("SELECT pg_reload_conf()").await?;
    Ok(())
}

/// Name the standby, start releasing commits after [`ROUND_TRIP`], and return
/// `writers` sessions that wait for it.
pub(crate) async fn start(
    admin: &Arc<Client>,
    url: &str,
    writers: usize,
) -> Result<(Standby, Writers)> {
    let before = altered(admin).await?;
    for statement in [
        "ALTER SYSTEM SET synchronous_commit = 'local'",
        "ALTER SYSTEM SET synchronous_standby_names = 'bench_standby_never_answers'",
        "SELECT pg_reload_conf()",
    ] {
        admin
            .batch_execute(statement)
            .await
            .with_context(|| format!("emulating a synchronous standby: {statement}"))?;
    }
    let sessions = Writers::connect(url, writers, Some("SET synchronous_commit = on"))
        .await
        .context("connecting the synchronous writers")?;
    let release = admin
        .prepare_typed(
            "SELECT pg_cancel_backend(pid) FROM pg_stat_activity \
             WHERE wait_event = 'SyncRep' \
             AND clock_timestamp() - query_start > make_interval(secs => $1)",
            &[Type::FLOAT8],
        )
        .await
        .context("preparing the commit release")?;
    let releaser = Arc::clone(admin);
    let seconds = ROUND_TRIP.as_secs_f64();
    let canceller = tokio::spawn(async move {
        let admin = releaser;
        loop {
            let released = admin.execute(&release, &[&seconds]).await;
            if let Err(error) = released {
                tracing::warn!(%error, "releasing synchronous commits");
            }
            tokio::time::sleep(Duration::from_micros(250)).await;
        }
    });
    Ok((
        Standby {
            canceller,
            admin: Arc::clone(admin),
            before,
        },
        sessions,
    ))
}
