//! Reading the source's position after a commit: what a fence waits on.
//!
//! After a commit, ask the database for a position past it. Every commit made
//! before the question lies at or before the answer, so once flusso has
//! reached it, your write is in the index. Hand it to
//! [`Client::after`](crate::Client::after) or
//! [`Client::wait`](crate::Client::wait).
//!
//! # Why a marker, not `pg_current_wal_lsn()`
//!
//! The answer is a **marker**: [`MARKER_SQL`] writes a tiny logical message
//! (`pg_logical_emit_message`, prefix `flusso.fence`) to the WAL and returns
//! where it ends. The walsender sends that message to flusso as soon as it
//! decodes it, and flusso's position moves to it once every commit before it
//! is in. So a fence depends on your commit and on WAL that already exists,
//! nothing else.
//!
//! [`CURRENT_SQL`] (`pg_current_wal_lsn()`) is the end of the **whole server's**
//! WAL: other databases, checkpoints, vacuum, transactions still open. flusso
//! is sent nothing for that WAL, so its position passes it only at a
//! keepalive, whenever the server sends one, or the next watched commit. A
//! fence on it can wait seconds, or time out, while your write is long
//! indexed.
//!
//! On Postgres 17 and later, [`MARKER_FLUSH_SQL`] also flushes the message, so
//! the walsender sees it at once. Earlier servers send it once the WAL writer
//! flushes it, within `wal_writer_delay` (200 ms by default).
//!
//! # Two rules
//!
//! Both are about asking the right server at the right time:
//!
//! - **After the commit, outside the transaction.** A position read inside the
//!   transaction lies before its commit, so a fence on it can pass too early.
//! - **On the primary.** A replica can't write a marker, and reports its own
//!   replay position, which is not the one flusso follows.
//!
//! # The `diesel` and `diesel-async` helpers
//!
//! The `diesel` and `diesel-async` features add a `current` helper for each.
//! It picks the statement once per process:
//!
//! 1. The first call reads `server_version_num` and remembers it: 17 or later
//!    runs [`MARKER_FLUSH_SQL`], anything earlier [`MARKER_SQL`].
//! 2. A marker that fails falls back to [`CURRENT_SQL`] on the same connection.
//!    If that works, the marker is taken as unavailable (a role refused it,
//!    say) and every later call goes straight to [`CURRENT_SQL`].
//! 3. If [`CURRENT_SQL`] fails too, the connection is broken: the marker's
//!    error is returned and nothing is remembered.
//!
//! With any other driver, run [`MARKER_FLUSH_SQL`] (Postgres 17+) or
//! [`MARKER_SQL`] and read the one `text` column.
//!
//! ```
//! use flusso_query::position::{CURRENT_SQL, MARKER_FLUSH_SQL, MARKER_SQL};
//!
//! assert_eq!(
//!     MARKER_SQL,
//!     "SELECT pg_logical_emit_message(false, 'flusso.fence', '')::text"
//! );
//! assert_eq!(
//!     MARKER_FLUSH_SQL,
//!     "SELECT pg_logical_emit_message(false, 'flusso.fence', '', true)::text"
//! );
//! assert_eq!(CURRENT_SQL, "SELECT pg_current_wal_lsn()::text");
//! ```

/// The statement that reads the end of the server's WAL: one row, one `text`
/// column (an LSN such as `0/16B3748`). A fence on it can wait for WAL flusso
/// is never sent; prefer [`MARKER_SQL`].
pub const CURRENT_SQL: &str = "SELECT pg_current_wal_lsn()::text";

/// The statement that writes a fence marker and returns its position: one
/// row, one `text` column. Works on any Postgres flusso supports.
pub const MARKER_SQL: &str = "SELECT pg_logical_emit_message(false, 'flusso.fence', '')::text";

/// [`MARKER_SQL`] that also flushes the marker, so flusso is sent it at once.
/// Postgres 17 and later.
pub const MARKER_FLUSH_SQL: &str =
    "SELECT pg_logical_emit_message(false, 'flusso.fence', '', true)::text";

#[cfg(any(feature = "diesel", feature = "diesel-async", test))]
mod mode {
    use std::sync::atomic::{AtomicU8, Ordering};

    /// The first `server_version_num` whose `pg_logical_emit_message` takes `flush`.
    const FLUSH_SINCE: i32 = 170_000;

    #[cfg(any(feature = "diesel", feature = "diesel-async"))]
    pub(super) const VERSION_EXPRESSION: &str = "current_setting('server_version_num')::int";
    pub(super) const CURRENT_EXPRESSION: &str = "pg_current_wal_lsn()::text";
    pub(super) const MARKER_EXPRESSION: &str =
        "pg_logical_emit_message(false, 'flusso.fence', '')::text";
    pub(super) const MARKER_FLUSH_EXPRESSION: &str =
        "pg_logical_emit_message(false, 'flusso.fence', '', true)::text";

    static MODE: AtomicU8 = AtomicU8::new(Mode::Unknown as u8);

    /// How this process reads a position.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    #[repr(u8)]
    pub(super) enum Mode {
        Unknown = 0,
        FlushMarker = 1,
        Marker = 2,
        Unavailable = 3,
    }

    impl Mode {
        pub(super) fn load() -> Self {
            Self::decode(MODE.load(Ordering::Relaxed))
        }

        pub(super) fn store(self) {
            MODE.store(self as u8, Ordering::Relaxed);
        }

        fn decode(raw: u8) -> Self {
            match raw {
                1 => Self::FlushMarker,
                2 => Self::Marker,
                3 => Self::Unavailable,
                _ => Self::Unknown,
            }
        }

        pub(super) fn for_version(server_version_num: i32) -> Self {
            if server_version_num >= FLUSH_SINCE {
                Self::FlushMarker
            } else {
                Self::Marker
            }
        }

        /// The marker expression to select, or `None` to go straight to
        /// `pg_current_wal_lsn()`.
        pub(super) fn marker(self) -> Option<&'static str> {
            match self {
                Self::FlushMarker => Some(MARKER_FLUSH_EXPRESSION),
                Self::Marker => Some(MARKER_EXPRESSION),
                Self::Unknown | Self::Unavailable => None,
            }
        }
    }

    /// The answer after the marker failed with `marker_error` and
    /// `pg_current_wal_lsn()` answered `current`, and the mode to remember.
    /// A connection that fails both reports the marker's error and changes
    /// nothing.
    pub(super) fn after_marker_failure<E>(
        marker_error: E,
        current: Result<String, E>,
    ) -> (Result<String, E>, Option<Mode>) {
        match current {
            Ok(position) => (Ok(position), Some(Mode::Unavailable)),
            Err(_) => (Err(marker_error), None),
        }
    }
}

/// The helper for [Diesel](https://diesel.rs)'s blocking connections.
#[cfg(feature = "diesel")]
pub mod diesel {
    use ::diesel::connection::LoadConnection;
    use ::diesel::pg::Pg;
    use ::diesel::sql_types::{Integer, Text};
    use ::diesel::{Connection, QueryResult, RunQueryDsl};

    use super::mode::{self, Mode};

    /// A position past every commit made before the call: a fence marker's,
    /// or `pg_current_wal_lsn()` where the marker is unavailable (see
    /// [the module](super)). Call it after the commit, on a connection to the
    /// primary that is not inside the transaction.
    pub fn current<C>(connection: &mut C) -> QueryResult<String>
    where
        C: Connection<Backend = Pg> + LoadConnection,
    {
        let mut known = Mode::load();
        if known == Mode::Unknown {
            let version: i32 =
                ::diesel::select(::diesel::dsl::sql::<Integer>(mode::VERSION_EXPRESSION))
                    .get_result(connection)?;
            known = Mode::for_version(version);
            known.store();
        }
        let Some(marker) = known.marker() else {
            return text(connection, mode::CURRENT_EXPRESSION);
        };
        match text(connection, marker) {
            Ok(position) => Ok(position),
            Err(marker_error) => {
                let current = text(connection, mode::CURRENT_EXPRESSION);
                let (answer, remembered) = mode::after_marker_failure(marker_error, current);
                if let Some(remembered) = remembered {
                    remembered.store();
                }
                answer
            }
        }
    }

    fn text<C>(connection: &mut C, expression: &str) -> QueryResult<String>
    where
        C: Connection<Backend = Pg> + LoadConnection,
    {
        ::diesel::select(::diesel::dsl::sql::<Text>(expression)).get_result(connection)
    }
}

/// The helper for [`diesel-async`](https://docs.rs/diesel-async) connections.
#[cfg(feature = "diesel-async")]
pub mod diesel_async {
    use ::diesel::QueryResult;
    use ::diesel::pg::Pg;
    use ::diesel::sql_types::{Integer, Text};
    use ::diesel_async::{AsyncConnection, RunQueryDsl};

    use super::mode::{self, Mode};

    /// A position past every commit made before the call: a fence marker's,
    /// or `pg_current_wal_lsn()` where the marker is unavailable (see
    /// [the module](super)). Call it after the commit, on a connection to the
    /// primary that is not inside the transaction.
    pub async fn current<C>(connection: &mut C) -> QueryResult<String>
    where
        C: AsyncConnection<Backend = Pg> + Send,
    {
        let mut known = Mode::load();
        if known == Mode::Unknown {
            let version: i32 =
                ::diesel::select(::diesel::dsl::sql::<Integer>(mode::VERSION_EXPRESSION))
                    .get_result(connection)
                    .await?;
            known = Mode::for_version(version);
            known.store();
        }
        let Some(marker) = known.marker() else {
            return text(connection, mode::CURRENT_EXPRESSION).await;
        };
        match text(connection, marker).await {
            Ok(position) => Ok(position),
            Err(marker_error) => {
                let current = text(connection, mode::CURRENT_EXPRESSION).await;
                let (answer, remembered) = mode::after_marker_failure(marker_error, current);
                if let Some(remembered) = remembered {
                    remembered.store();
                }
                answer
            }
        }
    }

    async fn text<C>(connection: &mut C, expression: &str) -> QueryResult<String>
    where
        C: AsyncConnection<Backend = Pg> + Send,
    {
        ::diesel::select(::diesel::dsl::sql::<Text>(expression))
            .get_result(connection)
            .await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::mode::{self, Mode};
    use super::{CURRENT_SQL, MARKER_FLUSH_SQL, MARKER_SQL};

    #[test]
    fn each_statement_selects_the_expression_the_helpers_run() {
        assert_eq!(CURRENT_SQL, format!("SELECT {}", mode::CURRENT_EXPRESSION));
        assert_eq!(MARKER_SQL, format!("SELECT {}", mode::MARKER_EXPRESSION));
        assert_eq!(
            MARKER_FLUSH_SQL,
            format!("SELECT {}", mode::MARKER_FLUSH_EXPRESSION)
        );
    }

    #[test]
    fn postgres_17_and_later_flush_the_marker() {
        assert_eq!(Mode::for_version(90_600), Mode::Marker);
        assert_eq!(Mode::for_version(160_004), Mode::Marker);
        assert_eq!(Mode::for_version(169_999), Mode::Marker);
        assert_eq!(Mode::for_version(170_000), Mode::FlushMarker);
        assert_eq!(Mode::for_version(180_001), Mode::FlushMarker);
        assert_eq!(
            Mode::FlushMarker.marker(),
            Some(mode::MARKER_FLUSH_EXPRESSION)
        );
        assert_eq!(Mode::Marker.marker(), Some(mode::MARKER_EXPRESSION));
    }

    #[test]
    fn an_unavailable_marker_goes_straight_to_the_current_position() {
        assert_eq!(Mode::Unavailable.marker(), None);
    }

    #[test]
    fn a_refused_marker_falls_back_and_is_remembered_unavailable() {
        let (answer, remembered) =
            mode::after_marker_failure("permission denied", Ok("0/16B3748".to_owned()));
        assert_eq!(answer, Ok("0/16B3748".to_owned()));
        assert_eq!(remembered, Some(Mode::Unavailable));
    }

    #[test]
    fn a_broken_connection_reports_the_markers_error_and_remembers_nothing() {
        let (answer, remembered) =
            mode::after_marker_failure("marker failed", Err("connection closed"));
        assert_eq!(answer, Err("marker failed"));
        assert_eq!(remembered, None);
    }

    #[test]
    fn every_mode_survives_the_process_cache() {
        for known in [
            Mode::Unknown,
            Mode::FlushMarker,
            Mode::Marker,
            Mode::Unavailable,
        ] {
            known.store();
            assert_eq!(Mode::load(), known);
        }
    }
}
