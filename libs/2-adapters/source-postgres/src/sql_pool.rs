//! The sqlx pools the capture side queries the source through. The document
//! builder, the heartbeat and the replication-stream check go through the
//! [`sql`](crate::sql) layer instead.
//!
//! sqlx pools connect with [`PgConnectOptions`], and two of its habits would
//! change what flusso connects to:
//!
//! - It keeps the first TLS setup it reads from the certificate files for the
//!   pool's life, so a connection opened after a certificate was rotated would
//!   be refused until flusso restarts. [`SqlPool::run`] makes a new connection
//!   read the files again.
//! - It takes `PGHOSTADDR` from the environment over the URL's host, while the
//!   replication stream connects to the host, so the two could read different
//!   servers. [`SqlPool`] refuses to open then.
//!
//! A third would leave flusso waiting for good: sqlx tests a connection, as it
//! hands it out and as it takes it back, with no time limit, so one that died
//! without a word keeps its place in the pool. [`SqlPool`] tests connections
//! itself, within [`TEST_WITHIN`], and every query goes through
//! [`SourceHealth::attend`], which fails it once the connections are found
//! silent.

use std::future::Future;
use std::net::IpAddr;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use source::{Result, SourceError};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use sqlx::{Connection, PgConnection, PgPool};
use url::Url;

use crate::source_health::{FromSilence, Purpose, SourceHealth};
use crate::sql::{JUST_TESTED, TEST_WITHIN};

/// The variable sqlx reads the server's address from.
const HOST_ADDRESS_VAR: &str = "PGHOSTADDR";

/// A pool of SQL connections to the source. Cheap to clone.
#[derive(Debug, Clone)]
pub(crate) struct SqlPool {
    pool: PgPool,
    /// What the pool connects with, where a connection may use TLS.
    tls_options: Option<Arc<PgConnectOptions>>,
    health: SourceHealth,
}

impl SqlPool {
    /// A pool on `connection_url` with one connection open. Any pool starts
    /// the heartbeat of its `health`, so no query runs without one.
    pub(crate) async fn connect(
        connection_url: &str,
        pool: PgPoolOptions,
        health: SourceHealth,
    ) -> Result<Self> {
        let options = connect_options(connection_url)?;
        health.watch(connection_url)?;
        let pool = tested(pool)
            .connect_with(options.clone())
            .await
            .map_err(connection)?;
        Ok(Self::over(pool, options, health))
    }

    /// A pool on `connection_url` that opens its first connection when used.
    pub(crate) fn connect_lazy(
        connection_url: &str,
        pool: PgPoolOptions,
        health: SourceHealth,
    ) -> Result<Self> {
        let options = connect_options(connection_url)?;
        health.watch(connection_url)?;
        let pool = tested(pool).connect_lazy_with(options.clone());
        Ok(Self::over(pool, options, health))
    }

    fn over(pool: PgPool, options: PgConnectOptions, health: SourceHealth) -> Self {
        let uses_tls = !matches!(
            options.get_ssl_mode(),
            PgSslMode::Disable | PgSslMode::Allow
        );
        Self {
            pool,
            tls_options: uses_tls.then(|| Arc::new(options)),
            health,
        }
    }

    /// Run one query or transaction on the pool: a connection it opens uses
    /// the certificate files as they are now. Fails once the source's
    /// connections are found silent; a query that is only slow is reported
    /// and left to finish.
    pub(crate) async fn run<'p, T, Q>(
        &'p self,
        purpose: Purpose,
        query: impl FnOnce(&'p PgPool) -> Q,
    ) -> sqlx::Result<T>
    where
        Q: Future<Output = sqlx::Result<T>>,
    {
        if let Some(options) = &self.tls_options {
            self.pool.set_connect_options(without_kept_tls(options));
        }
        self.health.attend(purpose, query(&self.pool)).await
    }
}

/// `options`, testing each connection within [`TEST_WITHIN`] as the pool takes
/// it back and, when it has been idle since, as it is handed out.
fn tested(options: PgPoolOptions) -> PgPoolOptions {
    options
        .test_before_acquire(false)
        .before_acquire(|connection, meta| {
            Box::pin(async move {
                if meta.idle_for > JUST_TESTED {
                    answers(connection).await?;
                }
                Ok(true)
            })
        })
        // HAZARD: sqlx tests the connection again after this hook, with no time
        // limit. The hook goes first so a dead connection never gets that far;
        // without it one keeps its place in the pool until TCP gives up.
        .after_release(|connection, _| {
            Box::pin(async move {
                answers(connection).await?;
                Ok(true)
            })
        })
}

async fn answers(connection: &mut PgConnection) -> sqlx::Result<()> {
    tokio::time::timeout(TEST_WITHIN, connection.ping())
        .await
        .unwrap_or_else(|_| {
            Err(sqlx::Error::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("the connection did not answer within {TEST_WITHIN:?}"),
            )))
        })
}

#[cfg(test)]
impl From<PgPool> for SqlPool {
    fn from(pool: PgPool) -> Self {
        Self {
            pool,
            tls_options: None,
            health: SourceHealth::default(),
        }
    }
}

/// `options` without the TLS setup an earlier connection made. Clones share
/// it, and setting any TLS option drops it.
fn without_kept_tls(options: &PgConnectOptions) -> PgConnectOptions {
    options.clone().ssl_mode(options.get_ssl_mode())
}

/// What a connection to `connection_url` is opened with.
pub(crate) fn connect_options(connection_url: &str) -> Result<PgConnectOptions> {
    let options = PgConnectOptions::from_str(connection_url).map_err(connection)?;
    let address = std::env::var(HOST_ADDRESS_VAR).ok();
    refuse_other_address(&options, connection_url, address.as_deref())?;
    Ok(options)
}

/// Refuses a `PGHOSTADDR` that sends the capture's sqlx queries elsewhere
/// than `connection_url`'s host, for a pool that does not read it: the
/// document builder's. A URL sqlx cannot read is left to that pool to report.
///
/// # Errors
///
/// `SourceError::Setup` naming the variable, as [`connect_options`] does.
pub(crate) fn refuse_host_address(connection_url: &str) -> Result<()> {
    let address = std::env::var(HOST_ADDRESS_VAR).ok();
    refuse_host_address_in(connection_url, address.as_deref())
}

fn refuse_host_address_in(connection_url: &str, address: Option<&str>) -> Result<()> {
    let Ok(options) = PgConnectOptions::from_str(connection_url) else {
        return Ok(());
    };
    refuse_other_address(&options, connection_url, address)
}

/// Refuses an `address` (the value of `PGHOSTADDR`) that sqlx would connect to
/// in place of the URL's host.
fn refuse_other_address(
    options: &PgConnectOptions,
    connection_url: &str,
    address: Option<&str>,
) -> Result<()> {
    let Some(address) = address.and_then(|text| text.parse::<IpAddr>().ok()) else {
        return Ok(());
    };
    let host = options.get_host();
    let by_socket = options.get_socket().is_some() || host.starts_with('/');
    let in_url = Url::parse(connection_url)
        .is_ok_and(|url| url.query_pairs().any(|(key, _)| key == "hostaddr"));
    let is_host = host.trim_matches(['[', ']']).parse() == Ok(address);
    if by_socket || in_url || is_host {
        return Ok(());
    }
    Err(SourceError::Setup(format!(
        "{HOST_ADDRESS_VAR} is set to {address}: SQL queries would go there, while the \
         replication stream goes to the connection URL's host, {host}. Unset \
         {HOST_ADDRESS_VAR}, or use the address as the connection URL's host"
    )))
}

impl FromSilence for sqlx::Error {
    fn went_silent() -> Self {
        Self::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "the connections to the source went silent: Postgres stopped answering on them \
             without closing them",
        ))
    }

    fn no_answer(within: Duration) -> Self {
        Self::Io(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("no answer within {within:?}"),
        ))
    }
}

fn connection(error: sqlx::Error) -> SourceError {
    SourceError::Connection(error.to_string())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn refusal(connection_url: &str, address: Option<&str>) -> Option<String> {
        let options = PgConnectOptions::from_str(connection_url).unwrap();
        refuse_other_address(&options, connection_url, address)
            .err()
            .map(|error| error.to_string())
    }

    #[test]
    fn an_address_other_than_the_urls_host_is_refused_by_name() {
        for url in ["postgres://u@db.internal/d", "postgres://u@10.0.0.1/d"] {
            let refusal = refusal(url, Some("10.0.0.2")).unwrap();

            assert!(
                refusal.contains("PGHOSTADDR is set to 10.0.0.2"),
                "{refusal}"
            );
            assert!(
                refusal
                    .ends_with("Unset PGHOSTADDR, or use the address as the connection URL's host"),
                "{refusal}"
            );
        }
    }

    #[test]
    fn the_builder_is_refused_an_address_the_capture_would_connect_to_instead() {
        let refused = refuse_host_address_in("postgres://u@db.internal/d", Some("10.0.0.2"));
        assert!(
            refused.is_err_and(|error| error.to_string().contains("PGHOSTADDR is set to 10.0.0.2"))
        );

        assert!(refuse_host_address_in("postgres://u@10.0.0.2/d", Some("10.0.0.2")).is_ok());
        assert!(refuse_host_address_in("postgres://u@db.internal/d", None).is_ok());
        assert!(refuse_host_address_in("not a url", Some("10.0.0.2")).is_ok());
    }

    #[test]
    fn an_address_that_changes_nothing_is_accepted() {
        let url = "postgres://u@db.internal/d";
        for (url, address) in [
            (url, None),
            (url, Some("")),
            (url, Some("db.other")),
            ("postgres://u@10.0.0.2/d", Some("10.0.0.2")),
            ("postgres://u@[::1]/d", Some("::1")),
            ("postgres://u@h/d?hostaddr=10.0.0.1", Some("10.0.0.2")),
            ("postgres://u@%2Fvar%2Frun/d", Some("10.0.0.2")),
        ] {
            assert_eq!(refusal(url, address), None, "{url} {address:?}");
        }
    }
}
