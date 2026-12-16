//! A plain client for what tests and benches do around flusso: DDL, seeds,
//! reading the catalog back. Not flusso's connection layer: no TLS, no pool,
//! no keepalive, no statement cache.
//!
//! Every session runs [`SESSION`] before it is handed out: `DateStyle`,
//! `TimeZone` and `extra_float_digits` as sqlx's client set them as startup
//! parameters, so a test that moves the database to another zone or style
//! and reads `::text` back through this client reads what it read before.
//! `SET`s, not startup `options`, as in flusso's own sessions.
//!
//! The URL is read by tokio-postgres's own parser, which reads no `PG*`
//! variable. Only a TCP host connects (a name, an IPv4 or a bracketed IPv6
//! address), and with no TLS: `sslmode=require` is refused before
//! connecting, `prefer` connects in plain text. A server must accept plain-text
//! connections from the tests and benches.
//!
//! # Owns
//!
//! - Opening one tokio-postgres session from a `postgres://` URL on TCP.
//!
//! # Not here
//!
//! - flusso's own connections: `source_postgres`'s `sql` layer.
//!
//! ```no_run
//! use test_postgres::sql::{self, tokio_postgres::types::Type};
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
//! let client = sql::connect("postgres://postgres:postgres@127.0.0.1:5432/postgres").await?;
//! client.batch_execute("CREATE TABLE t (id int)").await?;
//! let rows = 3_i32;
//! client
//!     .execute_typed(
//!         "INSERT INTO t SELECT g FROM generate_series(1, $1) g",
//!         &[(&rows, Type::INT4)],
//!     )
//!     .await?;
//! # Ok(())
//! # }
//! ```

use std::str::FromStr;

use tokio::net::TcpStream;
pub use tokio_postgres;
use tokio_postgres::config::{Host, SslMode};
use tokio_postgres::{Client, Config, NoTls};

/// What [`connect`] sets on every session, in one simple-protocol round trip.
pub const SESSION: &str =
    "SET DateStyle = 'ISO, MDY'; SET TimeZone = 'UTC'; SET extra_float_digits = 2";

/// The port a URL without one connects to.
const DEFAULT_PORT: u16 = 5432;

/// Opening a session failed.
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    /// tokio-postgres could not read the URL.
    #[error("reading the connection URL")]
    Url(#[source] tokio_postgres::Error),
    /// The URL names a Unix socket, or no host.
    #[error("the connection URL names no TCP host")]
    NotTcp,
    /// The URL asks for TLS, which this client doesn't speak.
    #[error(
        "the connection URL requires TLS (`sslmode=require`), which the test setup client \
         doesn't speak: point it at a server that accepts plain-text connections"
    )]
    TlsRequired,
    /// No socket to the host.
    #[error("connecting to {host} port {port}")]
    Socket {
        /// The host, as the URL names it.
        host: String,
        /// The port.
        port: u16,
        #[source]
        source: std::io::Error,
    },
    /// The server refused the startup: the user, the password, the database.
    #[error("starting the session")]
    Startup(#[source] tokio_postgres::Error),
    /// The server refused [`SESSION`].
    #[error("setting the session up")]
    Session(#[source] tokio_postgres::Error),
}

/// One session to `url`, its connection driven by a spawned task, with
/// [`SESSION`] set.
///
/// # Errors
///
/// A [`ConnectError`] naming the step that failed.
///
/// # Panics
///
/// Outside a Tokio runtime: the connection's task is spawned on it.
pub async fn connect(url: &str) -> Result<Client, ConnectError> {
    let config = Config::from_str(url).map_err(ConnectError::Url)?;
    if config.get_ssl_mode() == SslMode::Require {
        return Err(ConnectError::TlsRequired);
    }
    let (host, port) = tcp_address(&config)?;
    let stream = TcpStream::connect((host.as_str(), port))
        .await
        .map_err(|source| ConnectError::Socket {
            host: host.clone(),
            port,
            source,
        })?;
    let (client, connection) = config
        .connect_raw(stream, NoTls)
        .await
        .map_err(ConnectError::Startup)?;
    tokio::spawn(async move {
        if let Err(error) = connection.await {
            tracing::debug!(%error, "a setup session ended with an error");
        }
    });
    client
        .batch_execute(SESSION)
        .await
        .map_err(ConnectError::Session)?;
    Ok(client)
}

/// One round trip that runs no statement: what sqlx's pool sent on a
/// connection before lending it (`test_before_acquire`, on by default).
///
/// A bench or writer that measured or paced sqlx's pooled queries sends it
/// before each query, so its numbers stay comparable with runs on sqlx.
///
/// # Errors
///
/// The session's error when it is gone.
pub async fn ping(client: &Client) -> Result<(), tokio_postgres::Error> {
    client.batch_execute("").await
}

/// The host and port of the first host `config` names, which must be a TCP
/// one. An IPv6 host comes without its brackets.
fn tcp_address(config: &Config) -> Result<(String, u16), ConnectError> {
    let Some(Host::Tcp(host)) = config.get_hosts().first() else {
        return Err(ConnectError::NotTcp);
    };
    let port = config.get_ports().first().copied().unwrap_or(DEFAULT_PORT);
    Ok((host.clone(), port))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
