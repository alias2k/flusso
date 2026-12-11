//! The pools every SQL query to the source goes through.
//!
//! sqlx pools connect with [`PgConnectOptions`], and two of its habits would
//! change what flusso connects to:
//!
//! - It keeps the first TLS setup it reads from the certificate files for the
//!   pool's life, so a connection opened after a certificate was rotated would
//!   be refused until flusso restarts. [`SqlPool::get`] makes a new connection
//!   read the files again.
//! - It takes `PGHOSTADDR` from the environment over the URL's host, while the
//!   replication stream connects to the host, so the two could read different
//!   servers. [`SqlPool`] refuses to open then.

use std::net::IpAddr;
use std::str::FromStr;
use std::sync::Arc;

use source::{Result, SourceError};
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgSslMode};
use url::Url;

/// The variable sqlx reads the server's address from.
const HOST_ADDRESS_VAR: &str = "PGHOSTADDR";

/// A pool of SQL connections to the source. Cheap to clone.
#[derive(Debug, Clone)]
pub(crate) struct SqlPool {
    pool: PgPool,
    /// What the pool connects with, where a connection may use TLS.
    tls_options: Option<Arc<PgConnectOptions>>,
}

impl SqlPool {
    /// A pool on `connection_url` with one connection open.
    pub(crate) async fn connect(connection_url: &str, pool: PgPoolOptions) -> Result<Self> {
        let options = connect_options(connection_url)?;
        let pool = pool
            .connect_with(options.clone())
            .await
            .map_err(connection)?;
        Ok(Self::over(pool, options))
    }

    /// A pool on `connection_url` that opens its first connection when used.
    pub(crate) fn connect_lazy(connection_url: &str, pool: PgPoolOptions) -> Result<Self> {
        let options = connect_options(connection_url)?;
        Ok(Self::over(pool.connect_lazy_with(options.clone()), options))
    }

    fn over(pool: PgPool, options: PgConnectOptions) -> Self {
        let uses_tls = !matches!(
            options.get_ssl_mode(),
            PgSslMode::Disable | PgSslMode::Allow
        );
        Self {
            pool,
            tls_options: uses_tls.then(|| Arc::new(options)),
        }
    }

    /// The pool, to run one query or transaction on: a connection it opens
    /// uses the certificate files as they are now.
    pub(crate) fn get(&self) -> &PgPool {
        if let Some(options) = &self.tls_options {
            self.pool.set_connect_options(without_kept_tls(options));
        }
        &self.pool
    }
}

#[cfg(any(test, feature = "bench"))]
impl From<PgPool> for SqlPool {
    fn from(pool: PgPool) -> Self {
        Self {
            pool,
            tls_options: None,
        }
    }
}

/// `options` without the TLS setup an earlier connection made. Clones share
/// it, and setting any TLS option drops it.
fn without_kept_tls(options: &PgConnectOptions) -> PgConnectOptions {
    options.clone().ssl_mode(options.get_ssl_mode())
}

fn connect_options(connection_url: &str) -> Result<PgConnectOptions> {
    let options = PgConnectOptions::from_str(connection_url).map_err(connection)?;
    let address = std::env::var(HOST_ADDRESS_VAR).ok();
    refuse_other_address(&options, connection_url, address.as_deref())?;
    Ok(options)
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
