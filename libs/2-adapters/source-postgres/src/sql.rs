//! SQL connections to the source: flusso opens the socket, negotiates TLS,
//! sets up the session, caches statements and pools connections, over
//! tokio-postgres and deadpool.
//!
//! A connection a middlebox dropped answers nothing and closes nothing. Every
//! socket here carries TCP keepalive and, on Linux, `TCP_USER_TIMEOUT`, so the
//! kernel declares such a path dead within half a minute and the query waiting
//! on it fails with the reason. A connection is tested as it is lent and as it
//! comes back, one whose query was abandoned is never lent again, and a
//! silence the heartbeat finds closes every connection a pool holds.
//!
//! # Owns
//!
//! - The connection URL's dialect ([`ConnectSpec`]): what each key means, read
//!   by flusso, never by tokio-postgres's own parser, and no libpq environment
//!   variable.
//! - TLS for every `sslmode`, with the Mozilla roots plus a configured CA, the
//!   certificate files read again by every connection.
//! - The session every connection sets up ([`Session`]), the statements it
//!   keeps, and the one error type ([`SqlError`]).
//! - The pool ([`Pool`]): lend and return tests, idle and lifetime limits, and
//!   the cut on a silence.
//!
//! # Not here
//!
//! - The replication stream: `cdc::stream`, over pgwire-replication.
//! - Whether the connections went silent: `source_health`, which judges them
//!   and calls [`Pool`] back to cut.
//!
//! ```rust
//! assert!(source_postgres::names_the_driver("warn,tokio_postgres=debug"));
//! assert!(!source_postgres::names_the_driver("debug"));
//! ```

use std::time::Duration;

mod connection;
mod error;
mod pool;
mod row;
mod session;
mod socket;
mod statements;
mod tls;
mod url;

pub(crate) use connection::{Canceller, Connection, Ending, Transaction};
#[cfg(test)]
pub(crate) use error::ServerError;
pub(crate) use error::SqlError;
pub(crate) use pool::{Pool, PoolOptions};
pub(crate) use row::{Bind, get, position, raw};
pub(crate) use session::Session;
pub(crate) use socket::USER_TIMEOUT;
pub(crate) use statements::{Stale, StatementCounters};
pub(crate) use tokio_postgres::types::Type;
pub(crate) use url::ConnectSpec;

/// The `RUST_LOG` directive a binary adds unless a directive of `RUST_LOG`
/// names `tokio_postgres` itself: the driver logs every bound parameter at
/// `debug`, and those are row values.
pub const QUIET_DRIVER_LOGS: &str = "tokio_postgres=info";

/// The target server notices are logged under, at the level their severity
/// maps to: an `ERROR` at `error`, a `WARNING` at `warn`, a `NOTICE` at
/// `info`, a `DEBUG` at `debug`, an `INFO` or `LOG` at `trace`.
pub const NOTICE_TARGET: &str = "flusso::postgres::notice";

/// How long a connection has to answer a test before it is replaced.
pub(crate) const TEST_WITHIN: Duration = Duration::from_secs(3);

/// How recently a connection proved it answers, by a test or by a statement
/// answered in full, to be returned and lent again without a test. A peer that
/// goes silent after that answer is found by the socket's keepalive and
/// `TCP_USER_TIMEOUT` on the next query, and by the source's heartbeat.
pub(crate) const JUST_TESTED: Duration = Duration::from_secs(1);

/// Whether a `RUST_LOG` value has a directive whose target is the driver
/// itself, `tokio_postgres` or one of its modules. A binary that finds none
/// adds [`QUIET_DRIVER_LOGS`].
pub fn names_the_driver(rust_log: &str) -> bool {
    rust_log.split(',').any(|directive| {
        let target = directive
            .split(['=', '['])
            .next()
            .unwrap_or_default()
            .trim();
        target == "tokio_postgres" || target.starts_with("tokio_postgres::")
    })
}

#[cfg(test)]
mod tests;
