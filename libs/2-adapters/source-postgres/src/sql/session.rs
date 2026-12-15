//! What a connection sets up after its startup, in one round trip.
//!
//! The values are the ones every reader of dates, zones and floats in this
//! crate parses. As `SET`s they override `ALTER DATABASE` and `ALTER ROLE`
//! defaults, as startup parameters would, and a pooler takes them where it
//! refuses startup `options`.

use tokio_postgres::{Client, SimpleQueryMessage};

/// What a connection sets up after its startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Session {
    /// Nothing: the heartbeat and the walsender check read no date, zone or
    /// float.
    Bare,
    /// `DateStyle` and `TimeZone`, which a query reading dates needs.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the capture's admin pool runs this session once it moves onto this layer"
        )
    )]
    Plain,
    /// [`Plain`](Self::Plain), plus `extra_float_digits` and `bytea_output`,
    /// which a refusal fails the connection on, and `jit = off`, which a
    /// refusal only warns about: the document queries read float and `bytea`
    /// text and run better without JIT.
    Builder,
}

/// The settings a query reading dates needs, then the backend's pid.
const PLAIN: &str = "SET DateStyle = 'ISO, MDY'; SET TimeZone = 'UTC'; SELECT pg_backend_pid()";

/// [`PLAIN`]'s settings, the float and `bytea` text the builder reads, then
/// the backend's pid.
const BUILDER: &str = "SET DateStyle = 'ISO, MDY'; SET TimeZone = 'UTC'; \
                       SET extra_float_digits = 2; SET bytea_output = 'hex'; \
                       SELECT pg_backend_pid()";

/// Asked apart from [`BUILDER`]: a server without the setting (Postgres 10)
/// still serves.
const NO_JIT: &str = "SET jit = off";

/// The statements that set `session` up; `None` for one with nothing to set.
pub(super) fn statements(session: Session) -> Option<&'static str> {
    match session {
        Session::Bare => None,
        Session::Plain => Some(PLAIN),
        Session::Builder => Some(BUILDER),
    }
}

/// Set `session` up on a fresh connection; the backend's pid, read in the same
/// round trip, when the session reads it.
///
/// # Errors
///
/// What the server or the connection answered to the settings; a refused
/// `jit = off` is only logged.
pub(super) async fn begin(
    client: &Client,
    session: Session,
) -> Result<Option<i32>, tokio_postgres::Error> {
    let Some(statements) = statements(session) else {
        return Ok(None);
    };
    let pid = client
        .simple_query(statements)
        .await?
        .iter()
        .find_map(|message| match message {
            SimpleQueryMessage::Row(row) => row.get(0).and_then(|pid| pid.parse().ok()),
            _ => None,
        });
    if session == Session::Builder
        && let Err(error) = client.batch_execute(NO_JIT).await
    {
        tracing::warn!(
            error = %super::error::chain(&error),
            "could not turn JIT compilation off for this session; it keeps the server's setting",
        );
    }
    Ok(pid)
}

#[cfg(test)]
mod tests;
