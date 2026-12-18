//! Whether the source's SQL connections still answer, and which query is slow.
//!
//! A connection a middlebox dropped reports nothing: a query on it waits for
//! an answer that never comes, exactly like a query that is only slow.
//! [`SourceHealth`] tells the two apart for every [`sql::Pool`] that shares
//! it:
//!
//! - **Silent**: the [`Heartbeat`] asks `SELECT 1` on a connection of its own.
//!   When that goes unanswered and a fresh connection shows that the fault is
//!   not the server's load, every query running at that moment fails, and the
//!   engine retries it as it retries any other failed query.
//! - **Slow**: a query that runs past [`SLOW_QUERY`] on connections not found
//!   silent is reported, and left running.
//!
//! A silence also closes every connection a pool holds ([`ConnectionHolder`]), so
//! none waits on a dead path again. A process giving up on its stop closes
//! them and asks the server to cancel every statement still running on them
//! ([`SourceHealth::close`]), since a server running a query does not
//! read its socket and would keep the query, and its snapshot, after the
//! process is gone.
//!
//! Each pool's statement counts live here too, under the pool's name
//! ([`SourceHealth::statement_counters`]), so the capture reports the
//! builder's and its own alike ([`SourceHealth::statements`]). While the
//! heartbeat runs, a debug line per pool sums them up once a minute, when they
//! moved.
//!
//! The replication stream is not judged here: `cdc::attentive` listens for the
//! server's own pings.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use kernel::{IndexName, TableName};
use source::Result;
use source::cdc::{PoolStatements, SlowQuery, StatementCounts};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, sleep_until, timeout, timeout_at};

use crate::sql::{self, ConnectSpec, Ending, Session, SqlError, StatementCounters};

/// How long a query runs before it is reported as slow. A document query
/// answers in milliseconds, so one this far past that names a missing index or
/// a lock rather than a busy moment.
const SLOW_QUERY: Duration = Duration::from_secs(30);

/// How often the warning about one slow query repeats.
const SLOW_QUERY_REPEAT: Duration = Duration::from_secs(60);

/// The pause between two heartbeats. With [`ANSWER_WITHIN`] and
/// [`FRESH_WITHIN`], silent connections are noticed within thirty seconds.
const BEAT_EVERY: Duration = Duration::from_secs(10);

/// How long a heartbeat waits before it suspects its connection, and how long
/// [`SourceHealth::answer_soon`] waits for a small question's answer.
pub(crate) const ANSWER_WITHIN: Duration = Duration::from_secs(10);

/// How long a fresh connection then has to show where the fault is.
const FRESH_WITHIN: Duration = Duration::from_secs(10);

// The kernel gives up on a question sent on a dead path only after the beat's
// own verdict, which an unanswered question keeps.
const _: () =
    assert!(sql::USER_TIMEOUT.as_secs() > ANSWER_WITHIN.as_secs() + FRESH_WITHIN.as_secs());

/// How often the warning that the heartbeat cannot log in repeats.
const LOGIN_WARNING_REPEAT: Duration = Duration::from_secs(60);

/// How often the statement counts are summed up in the log: often enough to
/// watch a cache thrash, rarely enough to stay out of the way at debug.
const STATEMENTS_SUMMARY_EVERY: Duration = Duration::from_secs(60);

/// Something holding SQL connections: a silence must close them, and a stop
/// that gives up cancels what they run.
pub(crate) trait ConnectionHolder: Send + Sync + fmt::Debug {
    /// Mark every connection held as about to be cut, closing none: a query
    /// that ends on the silence before [`cut`](Self::cut) runs then discards
    /// its connection with no cancel request.
    fn condemn(&self);

    /// Close every connection held, lent or idle.
    fn cut(&self);

    /// Refuse every statement and lend from now on.
    fn close(&self) {}

    /// A canceller for each connection held that is running a statement now.
    fn running(&self) -> Vec<sql::Canceller> {
        Vec::new()
    }
}

/// What [`SourceHealth::close`] cancelled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cancelled {
    /// Statements running when it looked.
    pub running: usize,
    /// `CancelRequest`s that reached the server in time. The server never
    /// says whether it cancelled one.
    pub sent: usize,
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
    watching: Mutex<Option<Watching>>,
    /// What a silence closes, while it lives.
    cut: Mutex<Vec<Weak<dyn ConnectionHolder>>>,
    /// Each pool's statement counts, by the pool's name. Locked only to add
    /// a pool or to read them all; a query counts through its own `Arc`.
    statements: Mutex<BTreeMap<&'static str, Arc<StatementCounters>>>,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            silences: watch::Sender::new(0),
            busy: AtomicBool::new(false),
            running: Mutex::default(),
            next_query: AtomicU64::new(0),
            watching: Mutex::default(),
            cut: Mutex::default(),
            statements: Mutex::default(),
        }
    }
}

/// A query in flight.
#[derive(Debug)]
struct Running {
    since: Instant,
    purpose: Purpose,
}

/// The tasks [`SourceHealth::watch`] starts, aborted with the last
/// [`SourceHealth`], which they only refer to weakly.
#[derive(Debug)]
struct Watching {
    _heartbeat: Task,
    _summary: Task,
}

/// A task aborted when dropped.
#[derive(Debug)]
struct Task(JoinHandle<()>);

impl Drop for Task {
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
        purpose: Purpose,
        query: impl Future<Output = std::result::Result<T, SqlError>>,
    ) -> std::result::Result<T, SqlError> {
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
                    Err(_) if silences.has_changed().unwrap_or(false) => Err(SqlError::WentSilent),
                    answer => answer,
                },
                // The sender lives in `self`, so this resolves only on a silence.
                _ = silences.changed() => return Err(SqlError::WentSilent),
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
    pub(crate) async fn answer_soon<T>(
        &self,
        query: impl Future<Output = std::result::Result<T, SqlError>>,
    ) -> std::result::Result<T, SqlError> {
        tokio::pin!(query);
        loop {
            if let Ok(answer) = timeout(ANSWER_WITHIN, &mut query).await {
                return answer;
            }
            if !self.0.busy.load(Ordering::Relaxed) {
                return Err(SqlError::NoAnswer {
                    within: ANSWER_WITHIN,
                });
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

    /// The counters of the pool named `pool`, shared by every pool given
    /// that name.
    pub(crate) fn statement_counters(&self, pool: &'static str) -> Arc<StatementCounters> {
        Arc::clone(self.0.lock_statements().entry(pool).or_default())
    }

    /// What each pool's statement caches did, by pool name.
    pub(crate) fn statements(&self) -> Vec<PoolStatements> {
        self.0.statements()
    }

    /// Start the heartbeat on `connection_url`, and the statement summary,
    /// unless they run already.
    ///
    /// # Errors
    ///
    /// `SourceError::Setup` for a URL flusso cannot read.
    pub(crate) fn watch(&self, connection_url: &str) -> Result<()> {
        let mut watching = self
            .0
            .watching
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if watching.is_some() {
            return Ok(());
        }
        // Parsed here, so a URL flusso cannot read fails the caller, not the task.
        let spec = ConnectSpec::parse(connection_url)?;
        let shared = Arc::downgrade(&self.0);
        let on_pulse = move |pulse| {
            if let Some(shared) = shared.upgrade() {
                shared.on_pulse(pulse);
            }
        };
        let server = Server {
            spec: Arc::new(spec),
        };
        *watching = Some(Watching {
            _heartbeat: Task(tokio::spawn(Heartbeat::new(server).run(on_pulse))),
            _summary: Task(tokio::spawn(sum_up_statements(Arc::downgrade(&self.0)))),
        });
        Ok(())
    }

    /// Close every pool sharing this health, then ask the server to cancel
    /// every statement still running on their connections, all at once,
    /// waiting at most `within` for the requests to go out. For a process
    /// about to exit: once closed, no lend succeeds and no statement starts
    /// on a connection already lent (`SqlError::PoolClosed`), so nothing
    /// runs that the cancel didn't see. The cancelled statements fail with
    /// `57014`.
    pub async fn close(&self, within: Duration) -> Cancelled {
        let holders = self.0.holders();
        for holder in &holders {
            holder.close();
        }
        let cancellers: Vec<sql::Canceller> =
            holders.iter().flat_map(|holder| holder.running()).collect();
        let running = cancellers.len();
        if running == 0 {
            return Cancelled::default();
        }
        let sent = AtomicUsize::new(0);
        let requests = cancellers.into_iter().map(|canceller| {
            let sent = &sent;
            async move {
                let pid = canceller.pid();
                match canceller.send().await {
                    Ok(()) => {
                        sent.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(error) => {
                        tracing::debug!(pid, %error, "could not cancel a running query");
                    }
                }
            }
        });
        let all = timeout(within, futures::future::join_all(requests)).await;
        if all.is_err() {
            tracing::debug!(
                ?within,
                "some cancel requests did not reach the source in time"
            );
        }
        Cancelled {
            running,
            sent: sent.into_inner(),
        }
    }

    /// Close `holder`'s connections on every silence, while it lives.
    pub(crate) fn hold(&self, holder: Weak<dyn ConnectionHolder>) {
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
        let holders = self.holders();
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

    /// Every holder still alive.
    fn holders(&self) -> Vec<Arc<dyn ConnectionHolder>> {
        let mut cut = self.lock_cut();
        cut.retain(|holder| holder.strong_count() > 0);
        cut.iter().filter_map(Weak::upgrade).collect()
    }

    fn lock_cut(&self) -> MutexGuard<'_, Vec<Weak<dyn ConnectionHolder>>> {
        self.cut.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn statements(&self) -> Vec<PoolStatements> {
        self.lock_statements()
            .iter()
            .map(|(pool, counters)| PoolStatements {
                pool: (*pool).to_owned(),
                counts: counters.read(),
            })
            .collect()
    }

    fn lock_statements(&self) -> MutexGuard<'_, BTreeMap<&'static str, Arc<StatementCounters>>> {
        self.statements
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// Log each pool's statement counts every [`STATEMENTS_SUMMARY_EVERY`], those
/// that moved since the last line only, while `shared` lives.
async fn sum_up_statements(shared: Weak<Shared>) {
    let mut logged = HashMap::new();
    loop {
        sleep(STATEMENTS_SUMMARY_EVERY).await;
        let Some(shared) = shared.upgrade() else {
            return;
        };
        for pool in moved(&mut logged, shared.statements()) {
            let counts = pool.counts;
            tracing::debug!(
                name: "source.statements",
                pool = %pool.pool,
                hits = counts.hits,
                prepares = counts.prepares,
                evictions = counts.evictions,
                stale_missing = counts.stale_missing,
                stale_result_type = counts.stale_result_type,
                "source statement caches",
            );
        }
    }
}

/// The pools of `now` whose counts differ from those in `logged`, which
/// takes the new counts.
fn moved(
    logged: &mut HashMap<String, StatementCounts>,
    now: Vec<PoolStatements>,
) -> Vec<PoolStatements> {
    now.into_iter()
        .filter(|pool| logged.insert(pool.pool.clone(), pool.counts) != Some(pool.counts))
        .collect()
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
