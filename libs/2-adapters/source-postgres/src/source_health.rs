//! Whether the source's SQL connections still answer, and which query is slow.
//!
//! A connection a middlebox dropped reports nothing: a query on it waits for
//! an answer that never comes, exactly like a query that is only slow.
//! [`SourceHealth`] tells the two apart for every pool that shares it, a
//! [`SqlPool`](crate::sql_pool::SqlPool) or an [`sql::Pool`]:
//!
//! - **Silent**: the [`Heartbeat`] asks `SELECT 1` on a connection of its own.
//!   When that goes unanswered and a fresh connection shows that the fault is
//!   not the server's load, every query running at that moment fails, and the
//!   engine retries it as it retries any other failed query.
//! - **Slow**: a query that runs past [`SLOW_QUERY`] on connections not found
//!   silent is reported, and left running.
//!
//! A silence also closes every connection a pool of the [`sql`]
//! layer holds ([`CutOnSilence`]), so none waits on a dead path again.
//!
//! The replication stream is not judged here: `cdc::attentive` listens for the
//! server's own pings.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use kernel::{IndexName, TableName};
use source::cdc::SlowQuery;
use source::{Result, SourceError};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, sleep_until, timeout, timeout_at};

use crate::sql::{self, ConnectSpec, Ending, Found, Ignored, Session, SqlError};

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

// The kernel gives up on a question sent on a dead path only after the beat's
// own verdict, which an unanswered question keeps.
const _: () =
    assert!(sql::USER_TIMEOUT.as_secs() > ANSWER_WITHIN.as_secs() + FRESH_WITHIN.as_secs());

/// How often the warning that the heartbeat cannot log in repeats.
const LOGIN_WARNING_REPEAT: Duration = Duration::from_secs(60);

/// An error type a query can fail with once the source is judged silent.
pub(crate) trait FromSilence {
    /// The connections went silent while the query ran.
    fn went_silent() -> Self;

    /// A small question got no answer `within`.
    fn no_answer(within: Duration) -> Self;
}

/// Something holding SQL connections that a silence must close.
pub(crate) trait CutOnSilence: Send + Sync + fmt::Debug {
    /// Mark every connection held as about to be cut, closing none: a query
    /// that ends on the silence before [`cut`](Self::cut) runs then discards
    /// its connection with no cancel request.
    fn condemn(&self);

    /// Close every connection held, lent or idle.
    fn cut(&self);
}

/// What a query is for, for the report that it is slow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Purpose {
    /// The documents of an index.
    Documents(IndexName),
    /// The root keys a backfill of an index walks.
    Keys(IndexName),
    /// The rows of a table, to find which documents a change reaches.
    Reached(TableName),
    /// Anything else, in words that follow "a query".
    Other(&'static str),
}

impl Purpose {
    /// The source's catalog: types, keys, operators.
    pub(crate) const CATALOG: Self = Self::Other("reading the catalog");
}

impl fmt::Display for Purpose {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Documents(index) => write!(f, "building documents of index `{index}`"),
            Self::Keys(index) => write!(f, "reading the root keys of index `{index}`"),
            Self::Reached(table) => {
                write!(
                    f,
                    "looking in table `{table}` for the documents a change reaches"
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
/// so one heartbeat judges the pools of both, and the capture reports the slow
/// query of either.
#[derive(Debug, Clone, Default)]
pub struct SourceHealth(Arc<Shared>);

#[derive(Debug)]
struct Shared {
    /// How many times the connections were found silent. A query fails once
    /// it moves past what it was when the query began.
    silences: watch::Sender<u64>,
    /// Whether the last beat found the server out of capacity.
    busy: AtomicBool,
    running: Mutex<HashMap<u64, Running>>,
    next_query: AtomicU64,
    heartbeat: Mutex<Option<HeartbeatTask>>,
    /// What a silence closes, while it lives.
    cut: Mutex<Vec<Weak<dyn CutOnSilence>>>,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            silences: watch::Sender::new(0),
            busy: AtomicBool::new(false),
            running: Mutex::default(),
            next_query: AtomicU64::new(0),
            heartbeat: Mutex::default(),
            cut: Mutex::default(),
        }
    }
}

/// A query in flight.
#[derive(Debug)]
struct Running {
    since: Instant,
    purpose: Purpose,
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
    pub(crate) async fn attend<T, E: FromSilence>(
        &self,
        purpose: Purpose,
        query: impl Future<Output = std::result::Result<T, E>>,
    ) -> std::result::Result<T, E> {
        let mut silences = self.0.silences.subscribe();
        let running = self.enter(purpose);
        let mut report_at = running.since + SLOW_QUERY;
        tokio::pin!(query);
        loop {
            tokio::select! {
                biased;
                // HAZARD: an error that comes with a silence is the silence: a
                // cut connection fails with "connection closed" in the same poll.
                // An answer that arrived is kept.
                answer = &mut query => return match answer {
                    Err(_) if silences.has_changed().unwrap_or(false) => Err(E::went_silent()),
                    answer => answer,
                },
                // The sender lives in `self`, so this resolves only on a silence.
                _ = silences.changed() => return Err(E::went_silent()),
                () = sleep_until(report_at) => {
                    tracing::warn!(
                        purpose = %running.purpose,
                        running_seconds = running.since.elapsed().as_secs(),
                        "a source query is slow. It is left running: look for a missing index, a \
                         lock it waits on, or a server or pooler with no capacity left",
                    );
                    report_at = Instant::now() + SLOW_QUERY_REPEAT;
                }
            }
        }
    }

    /// The answer of `query`, or an error once it has waited [`ANSWER_WITHIN`]
    /// while the server has capacity to answer. For a question so small that
    /// nothing else explains the wait.
    pub(crate) async fn answer_soon<T, E: FromSilence>(
        &self,
        query: impl Future<Output = std::result::Result<T, E>>,
    ) -> std::result::Result<T, E> {
        tokio::pin!(query);
        loop {
            if let Ok(answer) = timeout(ANSWER_WITHIN, &mut query).await {
                return answer;
            }
            if !self.0.busy.load(Ordering::Relaxed) {
                return Err(E::no_answer(ANSWER_WITHIN));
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
                purpose: query.purpose.to_string(),
            })
    }

    /// Start the heartbeat on `connection_url`, unless it runs already.
    ///
    /// # Errors
    ///
    /// `SourceError::Setup` for a URL flusso cannot read, or an environment
    /// that would send the heartbeat elsewhere than the other connections.
    pub(crate) fn watch(&self, connection_url: &str) -> Result<()> {
        let mut heartbeat = self
            .0
            .heartbeat
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if heartbeat.is_some() {
            return Ok(());
        }
        // Parsed here, so a URL flusso cannot read fails the caller, not the task.
        let spec = ConnectSpec::parse(connection_url)?;
        let var = |name: &str| std::env::var(name).ok();
        refuse_mixed_environment(&spec.ignored_environment(var, sql::default_password_file()))?;
        refuse_environment_options(var)?;
        let shared = Arc::downgrade(&self.0);
        let on_pulse = move |pulse| {
            if let Some(shared) = shared.upgrade() {
                shared.on_pulse(pulse);
            }
        };
        let server = Server {
            spec: Arc::new(spec),
        };
        *heartbeat = Some(HeartbeatTask(tokio::spawn(
            Heartbeat::new(server).run(on_pulse),
        )));
        Ok(())
    }

    /// Close `holder`'s connections on every silence, while it lives.
    pub(crate) fn cut_on_silence(&self, holder: Weak<dyn CutOnSilence>) {
        let mut cut = self.0.lock_cut();
        cut.retain(|holder| holder.strong_count() > 0);
        cut.push(holder);
    }

    /// Act as the heartbeat does on finding the connections silent.
    #[cfg(test)]
    pub(crate) fn declare_silent(&self) {
        self.0.on_pulse(Pulse::Silent);
    }

    fn enter(&self, purpose: Purpose) -> InFlight<'_> {
        let id = self.0.next_query.fetch_add(1, Ordering::Relaxed);
        let since = Instant::now();
        self.lock_running().insert(
            id,
            Running {
                since,
                purpose: purpose.clone(),
            },
        );
        InFlight {
            health: self,
            id,
            since,
            purpose,
        }
    }

    fn lock_running(&self) -> MutexGuard<'_, HashMap<u64, Running>> {
        self.0
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl Shared {
    fn on_pulse(&self, pulse: Pulse) {
        self.busy.store(pulse == Pulse::Busy, Ordering::Relaxed);
        if pulse != Pulse::Silent {
            return;
        }
        let holders: Vec<_> = {
            let mut cut = self.lock_cut();
            cut.retain(|holder| holder.strong_count() > 0);
            cut.iter().filter_map(Weak::upgrade).collect()
        };
        // HAZARD: condemn, then move the silence counter, then cut. A query
        // woken by the counter drops its connection at once, on another
        // worker: condemned first, that connection is discarded instead of
        // sending a cancel to the silent server. Cut last, every attended
        // query sees the silence by the time its connection reports
        // "connection closed".
        for holder in &holders {
            holder.condemn();
        }
        self.silences.send_modify(|count| *count += 1);
        for holder in holders {
            holder.cut();
        }
    }

    fn lock_cut(&self) -> MutexGuard<'_, Vec<Weak<dyn CutOnSilence>>> {
        self.cut.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Refuses an environment that sends the heartbeat, the walsender check and
/// the document builder elsewhere than the capture's sqlx pools, which still
/// read these variables: one refused a login, or on another server, would
/// judge nothing. `PGOPTIONS` is [`refuse_environment_options`]'s.
// TODO(#614): delete with the last sqlx pool on the SQL side, which reads these; the warning
// `ConnectSpec::parse` logs stays, reworded to cover every SQL connection.
fn refuse_mixed_environment(ignored: &[Ignored]) -> Result<()> {
    const ELSEWHERE: &[&str] = &[
        "PGHOST",
        "PGPORT",
        "PGUSER",
        "PGPASSWORD",
        "PGPASSFILE",
        "PGDATABASE",
        "PGSSLMODE",
        "PGSSLROOTCERT",
        "PGSSLCERT",
        "PGSSLKEY",
    ];
    const DIFFERENTLY: &str = "flusso's heartbeat, replication-stream check and document builder \
                               would connect differently from the capture's SQL connections";
    let refused = ignored
        .iter()
        .find(|ignored| ignored.found == Found::Exists || ELSEWHERE.contains(&ignored.variable));
    let Some(&Ignored {
        variable,
        url_key,
        found,
    }) = refused
    else {
        return Ok(());
    };
    Err(SourceError::Setup(match found {
        Found::Set => format!(
            "{variable} is set and the connection URL leaves out `{url_key}`: {DIFFERENTLY}. \
             Put `{url_key}` in the URL, or unset {variable}"
        ),
        Found::Exists => format!(
            "the password file {variable} exists and the connection URL has no password: \
             {DIFFERENTLY}. Put the password in the URL, or move {variable}"
        ),
    }))
}

/// Refuses a set `PGOPTIONS`, whether or not the connection URL has `options`:
/// the capture's sqlx pools add the URL's `options` to it rather than replace
/// it, so their sessions would run other settings than the builder's.
// TODO(#614): delete with `refuse_mixed_environment`.
fn refuse_environment_options(var: impl Fn(&str) -> Option<String>) -> Result<()> {
    if !var("PGOPTIONS").is_some_and(|value| !value.is_empty()) {
        return Ok(());
    }
    Err(SourceError::Setup(
        "PGOPTIONS is set: the capture's SQL connections add it to the connection URL's \
         `options`, while flusso's heartbeat, replication-stream check and document builder \
         read the URL alone, so their sessions would run with other settings. Unset PGOPTIONS \
         and put the settings in the URL's `options`"
            .to_owned(),
    ))
}

/// A query's entry in [`Shared::running`], removed when the query ends or is
/// dropped.
struct InFlight<'a> {
    health: &'a SourceHealth,
    id: u64,
    since: Instant,
    purpose: Purpose,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.health.lock_running().remove(&self.id);
    }
}

/// A server the heartbeat asks: Postgres, or a test double.
trait Beats: Send + Sync + 'static {
    type Connection: Send;

    fn connect(
        &self,
    ) -> impl Future<Output = std::result::Result<Self::Connection, SqlError>> + Send;

    fn ask(
        &self,
        connection: &mut Self::Connection,
    ) -> impl Future<Output = std::result::Result<(), SqlError>> + Send;
}

/// The source itself. Every connection reads the certificate files again, so
/// one opened after a certificate was rotated uses the new ones. Its
/// connections belong to no pool: a silence never cuts its own judge.
struct Server {
    spec: Arc<ConnectSpec>,
}

impl Beats for Server {
    type Connection = sql::Connection;

    async fn connect(&self) -> std::result::Result<sql::Connection, SqlError> {
        sql::Connection::open(&self.spec, Session::Bare).await
    }

    async fn ask(&self, connection: &mut sql::Connection) -> std::result::Result<(), SqlError> {
        connection.simple("SELECT 1").await
    }
}

/// Asks the server a trivial question on a connection of its own, over and
/// over.
struct Heartbeat<B: Beats> {
    server: B,
    connection: Option<B::Connection>,
    /// When the warning that the heartbeat cannot log in was last given.
    login_warned: Mutex<Option<Instant>>,
}

/// What one beat found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pulse {
    /// The server answered, or refused out loud: no query waits for nothing.
    Heard,
    /// The connection is dead while nothing says so.
    Silent,
    /// The server is there, with no capacity to answer. The question stays
    /// open, so the next beat judges the same connection.
    Busy,
}

impl<B: Beats> Heartbeat<B> {
    fn new(server: B) -> Self {
        Self {
            server,
            connection: None,
            login_warned: Mutex::new(None),
        }
    }

    async fn run(mut self, on_pulse: impl Fn(Pulse) + Send) {
        loop {
            let pulse = self.beat().await;
            match pulse {
                Pulse::Heard => {}
                Pulse::Silent => tracing::warn!(
                    "the connections to the source went silent: a query on an open connection got \
                     no answer, so every query running now is stopped and tried again",
                ),
                Pulse::Busy => tracing::warn!(
                    "the source is reachable and answers no query: the server, or a pooler in \
                     front of it, has no capacity left. Running queries are left alone",
                ),
            }
            on_pulse(pulse);
            sleep(BEAT_EVERY).await;
        }
    }

    /// One question. Unanswered in [`ANSWER_WITHIN`], it is judged beside a
    /// fresh connection: a pooler with no server connection free leaves a
    /// question waiting too, but it accepts the fresh connection and leaves
    /// that one's question waiting as well, behind the first, or turns the
    /// connection away out loud.
    async fn beat(&mut self) -> Pulse {
        let Some(mut connection) = self.connection.take() else {
            return match self.fresh(ANSWER_WITHIN + FRESH_WITHIN).await {
                Fresh::Answered(connection) => {
                    self.connection = Some(connection);
                    Pulse::Heard
                }
                Fresh::TurnedAway | Fresh::Refused => Pulse::Heard,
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
                    Ok(Fresh::Unanswered | Fresh::TurnedAway) => {
                        drop(asked);
                        self.connection = Some(connection);
                        return Pulse::Busy;
                    }
                    Ok(Fresh::Unreachable | Fresh::Refused) => return Pulse::Silent,
                    Ok(Fresh::Answered(connection)) => {
                        self.connection = Some(connection);
                        return Pulse::Silent;
                    }
                }
            }
        };
        drop(asked);
        let Err(error) = answer else {
            self.connection = Some(connection);
            return Pulse::Heard;
        };
        drop(connection);
        // A question the server refused out loud drops the connection; the
        // next beat opens another. One whose connection failed without a word
        // from the server (keepalive declared the path dead) is judged as an
        // unanswered one is.
        if said_out_loud(&error) {
            return Pulse::Heard;
        }
        match self.fresh(FRESH_WITHIN).await {
            Fresh::Answered(fresh) => {
                self.connection = Some(fresh);
                Pulse::Silent
            }
            Fresh::Unreachable | Fresh::Refused => Pulse::Silent,
            Fresh::Unanswered | Fresh::TurnedAway => Pulse::Busy,
        }
    }

    /// Open a connection and ask on it, all `within`.
    async fn fresh(&self, within: Duration) -> Fresh<B::Connection> {
        let deadline = Instant::now() + within;
        let mut connection = match timeout_at(deadline, self.server.connect()).await {
            Ok(Ok(connection)) => connection,
            Ok(Err(error)) => return self.failed(&error),
            Err(_) => return Fresh::Unreachable,
        };
        match timeout_at(deadline, self.server.ask(&mut connection)).await {
            Ok(Ok(())) => Fresh::Answered(connection),
            Ok(Err(error)) => self.failed(&error),
            Err(_) => Fresh::Unanswered,
        }
    }

    /// What a fresh connection's `error` says; a refused login is warned
    /// about, at most once a minute: until the heartbeat can log in, silent
    /// connections go unnoticed.
    fn failed(&self, error: &SqlError) -> Fresh<B::Connection> {
        if refuses_login(error) && self.login_warning_due(Instant::now()) {
            tracing::warn!(
                %error,
                "the heartbeat cannot log in to the source. Silent connections go unnoticed until \
                 it can",
            );
        }
        Fresh::failed(error)
    }

    fn login_warning_due(&self, now: Instant) -> bool {
        let mut warned = self
            .login_warned
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if warned.is_some_and(|at| now < at + LOGIN_WARNING_REPEAT) {
            return false;
        }
        *warned = Some(now);
        true
    }
}

/// What became of a connection opened for one question.
enum Fresh<C> {
    Answered(C),
    /// The server, or a pooler, said no itself: too many connections, still
    /// starting up.
    TurnedAway,
    /// The connection failed, at either step, with no word from the server.
    Refused,
    /// No connection in time.
    Unreachable,
    /// A connection, and no answer on it in time.
    Unanswered,
}

impl<C> Fresh<C> {
    fn failed(error: &SqlError) -> Self {
        match error {
            SqlError::Server(_) => Self::TurnedAway,
            _ => Self::Refused,
        }
    }
}

/// Whether the server said why the question failed: it refused it, or ended
/// the connection itself (`idle_session_timeout`, `pg_terminate_backend`, a
/// shutdown), or closed the socket.
fn said_out_loud(error: &SqlError) -> bool {
    matches!(
        error,
        SqlError::Server(_)
            | SqlError::Closed {
                ending: Some(Ending::Server(_) | Ending::Closed(_))
            }
    )
}

/// Whether `error` is the server refusing the login (SQLSTATE class 28).
fn refuses_login(error: &SqlError) -> bool {
    error
        .sqlstate()
        .is_some_and(|code| code.code().starts_with("28"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
