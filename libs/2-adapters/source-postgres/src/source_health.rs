//! Whether the source's SQL connections still answer, and which query is slow.
//!
//! A connection a middlebox dropped reports nothing: a query on it waits for
//! an answer that never comes, exactly like a query that is only slow.
//! [`SourceHealth`] tells the two apart for every [`SqlPool`](crate::sql_pool::SqlPool)
//! that shares it:
//!
//! - **Silent**: the [`Heartbeat`] asks `SELECT 1` on a connection of its own.
//!   When that goes unanswered and a fresh connection shows that the fault is
//!   not the server's load, every query running at that moment fails, and the
//!   engine retries it as it retries any other failed query.
//! - **Slow**: a query that runs past [`SLOW_QUERY`] while the heartbeat
//!   answers is reported, and left running.
//!
//! The replication stream is not judged here: it listens for the server's own
//! pings (`cdc::stream`).

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use kernel::{IndexName, TableName};
use source::Result;
use source::cdc::SlowQuery;
use sqlx::{ConnectOptions, PgConnection};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, sleep_until, timeout, timeout_at};

/// How long a query runs before it is reported as slow. A document query
/// answers in milliseconds, so one this far past that names a missing index or
/// a lock rather than a busy moment.
const SLOW_QUERY: Duration = Duration::from_secs(30);

/// How often the warning about one slow query repeats.
const SLOW_QUERY_REPEAT: Duration = Duration::from_secs(60);

/// The pause between two heartbeats. With [`ANSWER_WITHIN`] and
/// [`FRESH_WITHIN`], silent connections are noticed within thirty seconds.
const BEAT_EVERY: Duration = Duration::from_secs(10);

/// How long a heartbeat waits before it suspects its connection.
const ANSWER_WITHIN: Duration = Duration::from_secs(10);

/// How long a fresh connection then has to show where the fault is.
const FRESH_WITHIN: Duration = Duration::from_secs(10);

/// What a query reads, for the report that it is slow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Reading {
    /// The documents of an index.
    Documents(IndexName),
    /// The root keys a backfill of an index walks.
    Keys(IndexName),
    /// The rows of a table, to find which documents a change reaches.
    Reached(TableName),
    /// Anything else, in words that follow "a query".
    Other(&'static str),
}

impl Reading {
    /// The source's catalog: types, keys, operators.
    pub(crate) const CATALOG: Self = Self::Other("reading the catalog");
}

impl fmt::Display for Reading {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Documents(index) => write!(f, "building documents of index `{index}`"),
            Self::Keys(index) => write!(f, "reading the root keys of index `{index}`"),
            Self::Reached(table) => {
                write!(
                    f,
                    "finding the documents a change reaches in table `{table}`"
                )
            }
            Self::Other(words) => f.write_str(words),
        }
    }
}

/// What the source's SQL connections are doing. Cheap to clone; the pools of
/// one source share it.
///
/// [`PgDocumentBuilder::health`](crate::PgDocumentBuilder::health) hands it to
/// [`WalChangeCapture::with_source_health`](crate::WalChangeCapture::with_source_health),
/// which starts the heartbeat and reports the slow query of both.
#[derive(Debug, Clone, Default)]
pub struct SourceHealth(Arc<Shared>);

#[derive(Debug)]
struct Shared {
    /// How many times the connections were found silent. A query fails once
    /// it moves past what it was when the query began.
    silences: watch::Sender<u64>,
    running: Mutex<HashMap<u64, Running>>,
    next_query: AtomicU64,
    heartbeat: Mutex<Option<HeartbeatTask>>,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            silences: watch::Sender::new(0),
            running: Mutex::default(),
            next_query: AtomicU64::new(0),
            heartbeat: Mutex::default(),
        }
    }
}

/// A query in flight.
#[derive(Debug)]
struct Running {
    since: Instant,
    reading: Reading,
}

/// The heartbeat's task, aborted with the last [`SourceHealth`], which the
/// task only refers to weakly.
#[derive(Debug)]
struct HeartbeatTask(JoinHandle<()>);

impl Drop for HeartbeatTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl SourceHealth {
    /// The answer of `query`, or an error once the connections are found
    /// silent while it runs. One that is only slow is reported and left to
    /// finish.
    pub(crate) async fn attend<T>(
        &self,
        reading: Reading,
        query: impl Future<Output = sqlx::Result<T>>,
    ) -> sqlx::Result<T> {
        let mut silences = self.0.silences.subscribe();
        let running = self.enter(reading);
        let mut report_at = running.since + SLOW_QUERY;
        tokio::pin!(query);
        loop {
            tokio::select! {
                biased;
                answer = &mut query => return answer,
                // The sender lives in `self`, so this resolves only on a silence.
                _ = silences.changed() => return Err(went_silent()),
                () = sleep_until(report_at) => {
                    tracing::warn!(
                        reading = %running.reading,
                        running_seconds = running.since.elapsed().as_secs(),
                        "a source query is slow: Postgres answers other queries, so this one is \
                         left running. Look for a missing index or a lock it waits on",
                    );
                    report_at = Instant::now() + SLOW_QUERY_REPEAT;
                }
            }
        }
    }

    /// The query running longest, once it has run past [`SLOW_QUERY`].
    pub(crate) fn slow_query(&self) -> Option<SlowQuery> {
        self.lock_running()
            .values()
            .min_by_key(|query| query.since)
            .filter(|query| query.since.elapsed() >= SLOW_QUERY)
            .map(|query| SlowQuery {
                running: query.since.elapsed(),
                reading: query.reading.to_string(),
            })
    }

    /// Start the heartbeat on `connection_url`, unless it runs already.
    pub(crate) fn watch(&self, connection_url: &str) -> Result<()> {
        let mut heartbeat = self
            .0
            .heartbeat
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if heartbeat.is_some() {
            return Ok(());
        }
        // Parsed here, so a URL sqlx refuses fails the caller, not the task.
        crate::sql_pool::connect_options(connection_url)?;
        let shared = Arc::downgrade(&self.0);
        let on_silence = move || {
            if let Some(shared) = shared.upgrade() {
                shared.silences.send_modify(|count| *count += 1);
            }
        };
        let server = Server {
            connection_url: connection_url.to_owned(),
        };
        *heartbeat = Some(HeartbeatTask(tokio::spawn(
            Heartbeat::new(server).run(on_silence),
        )));
        Ok(())
    }

    fn enter(&self, reading: Reading) -> InFlight<'_> {
        let id = self.0.next_query.fetch_add(1, Ordering::Relaxed);
        let since = Instant::now();
        self.lock_running().insert(
            id,
            Running {
                since,
                reading: reading.clone(),
            },
        );
        InFlight {
            health: self,
            id,
            since,
            reading,
        }
    }

    fn lock_running(&self) -> MutexGuard<'_, HashMap<u64, Running>> {
        self.0
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// A query's entry in [`Shared::running`], removed when the query ends or is
/// dropped.
struct InFlight<'a> {
    health: &'a SourceHealth,
    id: u64,
    since: Instant,
    reading: Reading,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.health.lock_running().remove(&self.id);
    }
}

fn went_silent() -> sqlx::Error {
    sqlx::Error::Io(io::Error::new(
        io::ErrorKind::TimedOut,
        "the connections to the source went silent: Postgres stopped answering on them without \
         closing them",
    ))
}

/// A server the heartbeat asks: Postgres, or a test double.
trait Beats: Send + 'static {
    type Connection: Send;

    fn connect(&self) -> impl Future<Output = sqlx::Result<Self::Connection>> + Send;

    fn ask(
        &self,
        connection: &mut Self::Connection,
    ) -> impl Future<Output = sqlx::Result<()>> + Send;
}

/// The source itself. The URL is read anew for every connection, so one opened
/// after a certificate was rotated uses the new files.
struct Server {
    connection_url: String,
}

impl Beats for Server {
    type Connection = PgConnection;

    async fn connect(&self) -> sqlx::Result<PgConnection> {
        crate::sql_pool::connect_options(&self.connection_url)
            .map_err(|error| sqlx::Error::Configuration(error.into()))?
            .connect()
            .await
    }

    async fn ask(&self, connection: &mut PgConnection) -> sqlx::Result<()> {
        sqlx::raw_sql("SELECT 1").execute(connection).await?;
        Ok(())
    }
}

/// Asks the server a trivial question on a connection of its own, over and
/// over.
struct Heartbeat<B: Beats> {
    server: B,
    connection: Option<B::Connection>,
}

/// What one beat found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pulse {
    /// The server answered, or refused out loud: no query waits for nothing.
    Heard,
    /// The connection is dead while nothing says so.
    Silent,
    /// The server takes connections and answers no query on any of them.
    Busy,
}

impl<B: Beats> Heartbeat<B> {
    fn new(server: B) -> Self {
        Self {
            server,
            connection: None,
        }
    }

    async fn run(mut self, on_silence: impl Fn() + Send) {
        loop {
            match self.beat().await {
                Pulse::Heard => {}
                Pulse::Silent => {
                    tracing::warn!(
                        "the connections to the source went silent: a query on an open connection \
                         got no answer, so every query running now is stopped and tried again",
                    );
                    on_silence();
                }
                Pulse::Busy => tracing::warn!(
                    "the source accepts connections and answers no query: the server, or a pooler \
                     in front of it, has no capacity left. Running queries are left alone",
                ),
            }
            sleep(BEAT_EVERY).await;
        }
    }

    /// One question. Unanswered in [`ANSWER_WITHIN`], it is judged beside a
    /// fresh connection: a pooler with no server connection free leaves a
    /// question waiting too, but it accepts the fresh connection and leaves
    /// that one's question waiting as well, behind the first.
    async fn beat(&mut self) -> Pulse {
        let Some(mut connection) = self.connection.take() else {
            return match self.fresh(ANSWER_WITHIN + FRESH_WITHIN).await {
                Fresh::Answered(connection) => {
                    self.connection = Some(connection);
                    Pulse::Heard
                }
                Fresh::Refused => Pulse::Heard,
                Fresh::Unreachable => Pulse::Silent,
                Fresh::Unanswered => Pulse::Busy,
            };
        };
        let mut asked = Box::pin(self.server.ask(&mut connection));
        let answer = match timeout(ANSWER_WITHIN, &mut asked).await {
            Ok(answer) => answer,
            Err(_) => {
                let fresh = tokio::select! {
                    biased;
                    answer = &mut asked => Err(answer),
                    fresh = self.fresh(FRESH_WITHIN) => Ok(fresh),
                };
                match fresh {
                    Err(answer) => answer,
                    Ok(Fresh::Unanswered) => return Pulse::Busy,
                    Ok(Fresh::Unreachable | Fresh::Refused) => return Pulse::Silent,
                    Ok(Fresh::Answered(connection)) => {
                        self.connection = Some(connection);
                        return Pulse::Silent;
                    }
                }
            }
        };
        drop(asked);
        // A refused question drops the connection; the next beat opens another.
        self.connection = answer.is_ok().then_some(connection);
        Pulse::Heard
    }

    /// Open a connection and ask on it, all `within`.
    async fn fresh(&self, within: Duration) -> Fresh<B::Connection> {
        let deadline = Instant::now() + within;
        let mut connection = match timeout_at(deadline, self.server.connect()).await {
            Ok(Ok(connection)) => connection,
            Ok(Err(_)) => return Fresh::Refused,
            Err(_) => return Fresh::Unreachable,
        };
        match timeout_at(deadline, self.server.ask(&mut connection)).await {
            Ok(Ok(())) => Fresh::Answered(connection),
            Ok(Err(_)) => Fresh::Refused,
            Err(_) => Fresh::Unanswered,
        }
    }
}

/// What became of a connection opened for one question.
enum Fresh<C> {
    Answered(C),
    /// An error came back, from either step.
    Refused,
    /// No connection in time.
    Unreachable,
    /// A connection, and no answer on it in time.
    Unanswered,
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
