//! The one error every SQL operation on the source fails with.
//!
//! [`SqlError`]'s `Display` renders the whole report: Postgres's message with
//! its detail and hint, or the driver's label followed by every cause. The
//! callers turn it into a [`source::SourceError`], which holds text only, so
//! nothing of the chain may stay behind in `source()`.

use std::fmt;
use std::io;
use std::time::Duration;

use tokio_postgres::error::{DbError, SqlState};

use super::connection::Ending;
use super::statements::{self, Stale};
use crate::source_health::FromSilence;

/// A SQL operation on the source failed.
#[derive(Debug)]
pub(crate) enum SqlError {
    /// Postgres refused: an error at startup, prepare or execute.
    Server(ServerError),
    /// tokio-postgres failed otherwise: TLS, a parameter it could not encode,
    /// a column it could not decode.
    Driver(tokio_postgres::Error),
    /// The connection had ended when the query asked: tokio-postgres says
    /// only "connection closed", so the cause is how its task ended.
    Closed { ending: Option<Ending> },
    /// No socket to `target`.
    Connect { target: String, source: io::Error },
    /// A query expected a row and got none.
    NoRow,
    /// No connection came free in the pool in time.
    PoolTimedOut { waited: Duration },
    /// Opening a connection took too long.
    ConnectTimedOut { within: Duration },
    /// The pool was closed.
    PoolClosed,
    /// A connection's test went unanswered.
    Untested { within: Duration },
    /// The heartbeat found the source's connections silent.
    WentSilent,
    /// A small question went unanswered.
    NoAnswer { within: Duration },
    /// The URL or a setting cannot work.
    Setup(String),
}

/// What Postgres said, copied out of tokio-postgres's `DbError`.
#[derive(Debug, Clone)]
pub(crate) struct ServerError {
    code: SqlState,
    message: String,
    detail: Option<String>,
    hint: Option<String>,
    routine: Option<String>,
}

impl SqlError {
    /// Classifies a tokio-postgres error: one Postgres sent becomes
    /// [`Server`](Self::Server).
    pub(crate) fn from_driver(error: tokio_postgres::Error) -> Self {
        match error.as_db_error() {
            Some(db) => Self::Server(ServerError::from(db)),
            None => Self::Driver(error),
        }
    }

    /// The SQLSTATE of an error Postgres sent; `None` for every other error.
    pub(crate) fn sqlstate(&self) -> Option<&SqlState> {
        self.server().map(ServerError::code)
    }

    /// What Postgres said, when it said it.
    pub(crate) fn server(&self) -> Option<&ServerError> {
        match self {
            Self::Server(server) => Some(server),
            _ => None,
        }
    }

    /// Why the cached statement this error refused went stale; `None` when it
    /// says no such thing.
    pub(crate) fn stale(&self) -> Option<Stale> {
        statements::stale(self)
    }
}

impl ServerError {
    /// The SQLSTATE.
    pub(crate) fn code(&self) -> &SqlState {
        &self.code
    }

    /// Postgres's message, without its detail and hint.
    pub(crate) fn message(&self) -> &str {
        &self.message
    }

    /// The source routine that raised it, which tells two errors of one code
    /// apart.
    pub(crate) fn routine(&self) -> Option<&str> {
        self.routine.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn new(code: SqlState, message: &str) -> Self {
        Self {
            code,
            message: message.to_owned(),
            detail: None,
            hint: None,
            routine: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_routine(self, routine: &str) -> Self {
        Self {
            routine: Some(routine.to_owned()),
            ..self
        }
    }
}

impl From<&DbError> for ServerError {
    fn from(error: &DbError) -> Self {
        Self {
            code: error.code().clone(),
            message: error.message().to_owned(),
            detail: error.detail().map(str::to_owned),
            hint: error.hint().map(str::to_owned),
            routine: error.routine().map(str::to_owned),
        }
    }
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)?;
        if let Some(detail) = &self.detail {
            write!(f, "\nDETAIL: {detail}")?;
        }
        if let Some(hint) = &self.hint {
            write!(f, "\nHINT: {hint}")?;
        }
        Ok(())
    }
}

impl fmt::Display for SqlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Server(server) => server.fmt(f),
            Self::Driver(error) => f.write_str(&chain(error)),
            Self::Closed {
                ending: Some(ending),
            } => write!(f, "connection closed: {ending}"),
            Self::Closed { ending: None } => {
                f.write_str("connection closed: cut after the source went silent")
            }
            Self::Connect { target, source } => write!(f, "connecting to {target}: {source}"),
            Self::NoRow => f.write_str("the query returned no row"),
            Self::PoolTimedOut { waited } => {
                write!(f, "no connection free in the pool within {waited:?}")
            }
            Self::ConnectTimedOut { within } => {
                write!(f, "opening a connection took longer than {within:?}")
            }
            Self::PoolClosed => f.write_str("the pool is closed"),
            Self::Untested { within } => {
                write!(f, "the connection did not answer within {within:?}")
            }
            Self::WentSilent => f.write_str(
                "the connections to the source went silent: Postgres stopped answering on them \
                 without closing them",
            ),
            Self::NoAnswer { within } => write!(f, "no answer within {within:?}"),
            Self::Setup(text) => f.write_str(text),
        }
    }
}

// HAZARD: no `source()`. `Display` already holds every cause; a report walking
// the chain would print each one twice.
impl std::error::Error for SqlError {}

impl FromSilence for SqlError {
    fn went_silent() -> Self {
        Self::WentSilent
    }

    fn no_answer(within: Duration) -> Self {
        Self::NoAnswer { within }
    }
}

/// `error`'s text, then the text of every cause, joined by `": "`.
pub(super) fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(next) = cause {
        text.push_str(": ");
        text.push_str(&next.to_string());
        cause = next.source();
    }
    text
}

#[cfg(test)]
mod tests;
