//! One session with the server: the client, the task that drives its socket,
//! and what flusso keeps beside them.
//!
//! Every query marks the connection [`State::InQuery`] (inside a transaction,
//! [`State::InTransactionQuery`]) before its first `.await` and back after its
//! last, so a connection whose query was dropped mid-flight still says so when
//! it comes back: it is never lent again, and the server is asked to cancel
//! the query. The pool decides from [`Freshness`] whether a connection may be lent
//! or kept ([`on_lend`], [`on_return`], [`expired`]).
//!
//! Dropped idle, a connection closes gracefully: the server gets its
//! `Terminate`. Dropped in any other state, or marked to be cut, its task is
//! aborted at once, since a dead path would only stall a goodbye.
//!
//! A statement is prepared once per connection, with every parameter's type
//! declared, and run again from the cache. One the server reports stale is
//! evicted and, outside a transaction, prepared and run once more.

use std::fmt;
use std::future::{Future, poll_fn};
use std::io;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures::TryStreamExt;
use tokio::runtime::Handle;
use tokio::task::{AbortHandle, JoinHandle};
use tokio::time::{Instant, timeout};
use tokio_postgres::error::{DbError, Severity};
use tokio_postgres::types::Type;
use tokio_postgres::{AsyncMessage, CancelToken, Client, Row, Statement};

use super::error::{ServerError, SqlError, chain};
use super::pool::{IDLE_TIMEOUT, MAX_LIFETIME, Registration};
use super::row::Bind;
use super::session::{self, Session};
use super::socket::{self, CONNECT_WITHIN, Socket};
use super::statements::{self, Stale, StatementCache, StatementCounters};
use super::tls::{TlsConnector, TlsStream};
use super::url::ConnectSpec;
use super::{JUST_TESTED, NOTICE_TARGET, TEST_WITHIN};

/// How long a closing connection has to say goodbye before its task is
/// aborted.
const CLOSE_WITHIN: Duration = Duration::from_secs(1);

/// One session with the server.
pub(crate) struct Connection {
    /// Taken first on a graceful close, so the task sends `Terminate`.
    client: Option<Client>,
    driving: Driving,
    ended: Arc<Ended>,
    /// For a best-effort `CancelRequest` on an abandoned query.
    cancel: CancelToken,
    spec: Arc<ConnectSpec>,
    /// Its entry in a pool's sockets, removed when it drops.
    registration: Option<Registration>,
    backend_pid: Option<i32>,
    statements: StatementCache<Statement>,
    opened_at: Instant,
    /// When the connection last proved it answers: a test passed, or a
    /// statement was answered in full. `None` after a statement failed, until
    /// a test passes.
    tested_at: Option<Instant>,
    returned_at: Instant,
    state: State,
    /// Whether `state` is running a statement, for a [`Canceller`] to read
    /// from outside: written beside `state` by
    /// [`set_state`](Connection::set_state).
    running: Arc<AtomicBool>,
    /// Whether dropping it aborts its task, whatever its state.
    cut: bool,
    #[cfg(test)]
    tests_run: usize,
}

/// What the connection was doing when its holder let go of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    Idle,
    InQuery,
    InTransaction,
    /// A statement of an open transaction is running.
    InTransactionQuery,
    /// The server lost a statement tokio-postgres keeps itself (its type
    /// lookups), out of flusso's reach: never lent again.
    Broken,
}

impl State {
    /// Whether a statement is running: what a `CancelRequest` would stop.
    fn is_running(self) -> bool {
        matches!(self, Self::InQuery | Self::InTransactionQuery)
    }
}

/// How the driving task ended, kept for the queries that only see
/// "connection closed".
#[derive(Debug, Clone)]
pub(crate) enum Ending {
    /// The server sent an error while no query waited: a `FATAL` such as
    /// `idle_session_timeout`, `pg_terminate_backend` or a shutdown.
    Server(ServerError),
    /// The socket failed. When keepalive or `TCP_USER_TIMEOUT` declares the
    /// path dead, Linux reports the last soft error the socket recorded:
    /// `HostUnreachable` / `NetworkUnreachable` once resolving the next hop
    /// for a probe or retransmission failed, else `TimedOut`.
    Io { kind: io::ErrorKind, text: String },
    /// The server closed the socket without a word, or the task ended on a
    /// protocol error.
    Closed(String),
}

/// What the driving task leaves for the connection.
#[derive(Debug, Default)]
struct Ended {
    ending: OnceLock<Ending>,
    /// The backend's pid, for the task's log once the session read it.
    pid: OnceLock<i32>,
}

/// The driving task, aborted when dropped.
#[derive(Debug)]
struct Driving(Option<JoinHandle<()>>);

/// Whether a connection coming back may serve again.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Returned {
    Discard(&'static str),
    /// Discard, and send the server a `CancelRequest`: a query was abandoned
    /// mid-flight.
    Cancel,
    Test,
    /// Back to the pool with no test: its last statement, or a test, was
    /// answered in full within [`JUST_TESTED`].
    Keep,
}

/// Whether an idle connection may be lent.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Lending {
    Discard(&'static str),
    Ready,
    Test,
}

/// What the pool's decisions read of a connection.
#[derive(Debug, Clone, Copy)]
pub(super) struct Freshness {
    pub(super) state: State,
    pub(super) closed: bool,
    pub(super) age: Duration,
    pub(super) idle: Duration,
    /// Since the connection last proved it answers; [`Duration::MAX`] after
    /// a statement failed.
    pub(super) untested: Duration,
}

/// Whether a statement the server reports stale is prepared and run once
/// more. Never inside a transaction: the failed statement aborted it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Retry {
    Once,
    Never,
}

/// Whether a query keeps every row or only the first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Keep {
    All,
    First,
}

/// What a query read: its rows, and how many it affected.
struct Fetched {
    rows: Vec<Row>,
    affected: u64,
}

impl Connection {
    /// Open a socket to `spec`'s target, negotiate TLS, start up, and set up
    /// `session`.
    ///
    /// # Errors
    ///
    /// `SqlError::Connect` with no socket, `SqlError::Server` when the server
    /// refuses (authentication, too many clients, starting up), another
    /// `SqlError` for TLS or a connection that broke.
    pub(crate) async fn open(spec: &Arc<ConnectSpec>, session: Session) -> Result<Self, SqlError> {
        Self::open_counting(spec, session, Arc::default()).await
    }

    /// [`open`](Self::open), its statement cache counting into `counters`.
    ///
    /// # Errors
    ///
    /// As [`open`](Self::open).
    pub(crate) async fn open_counting(
        spec: &Arc<ConnectSpec>,
        session: Session,
        counters: Arc<StatementCounters>,
    ) -> Result<Self, SqlError> {
        let socket = socket::open(spec.target()).await?;
        let tls = TlsConnector::new(spec.tls(), spec.target().server_name());
        let (client, connection) = spec
            .config()
            .connect_raw(socket, tls)
            .await
            .map_err(SqlError::from_driver)?;
        let ended = Arc::new(Ended::default());
        let driving = Driving(Some(tokio::spawn(drive(connection, Arc::clone(&ended)))));
        let now = Instant::now();
        let mut opened = Self {
            cancel: client.cancel_token(),
            client: Some(client),
            driving,
            ended,
            spec: Arc::clone(spec),
            registration: None,
            backend_pid: None,
            statements: StatementCache::new(spec.statement_capacity(), counters),
            opened_at: now,
            tested_at: Some(now),
            returned_at: now,
            state: State::InQuery,
            running: Arc::new(AtomicBool::new(true)),
            cut: false,
            #[cfg(test)]
            tests_run: 0,
        };
        let begun = match opened.client() {
            Ok(client) => session::begin(client, session).await,
            Err(error) => return Err(error),
        };
        match begun {
            Ok(pid) => {
                opened.backend_pid = pid;
                if let Some(pid) = pid {
                    let _set = opened.ended.pid.set(pid);
                }
                opened.set_state(State::Idle);
                Ok(opened)
            }
            Err(error) => Err(opened.failure(error).await),
        }
    }

    /// The server's process for this session, when the session read it.
    pub(crate) fn backend_pid(&self) -> Option<i32> {
        self.backend_pid
    }

    /// Whether the session ended: nothing sent on it will be answered.
    pub(crate) fn is_closed(&self) -> bool {
        self.client.as_ref().is_none_or(Client::is_closed)
    }

    /// How the driving task ended; `None` while it runs, or when it was cut.
    pub(crate) fn ending(&self) -> Option<&Ending> {
        self.ended.ending.get()
    }

    /// A `Sync` round trip within [`TEST_WITHIN`]: the cheapest exchange the
    /// server must answer. A failure marks the connection to be cut.
    ///
    /// # Errors
    ///
    /// `SqlError::Untested` when no answer came in time, another `SqlError`
    /// when the connection broke.
    pub(super) async fn test(&mut self) -> Result<(), SqlError> {
        #[cfg(test)]
        {
            self.tests_run += 1;
        }
        self.start_statement()?;
        let checked = match self.client() {
            Ok(client) => timeout(TEST_WITHIN, client.check_connection()).await,
            Err(error) => return Err(error),
        };
        let tested = match checked {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(self.failure(error).await),
            Err(_) => Err(SqlError::Untested {
                within: TEST_WITHIN,
            }),
        };
        self.set_state(State::Idle);
        self.answered(&tested);
        if tested.is_err() {
            self.cut = true;
        }
        tested
    }

    /// A simple-protocol statement with no rows wanted: the heartbeat's
    /// `SELECT 1`.
    ///
    /// # Errors
    ///
    /// As [`batch_execute`](Self::batch_execute).
    pub(crate) async fn simple(&mut self, sql: &str) -> Result<(), SqlError> {
        self.batch_execute(sql).await
    }

    /// Every row `sql` returns.
    ///
    /// # Errors
    ///
    /// What the server or the connection answered.
    pub(crate) async fn query(
        &mut self,
        sql: &str,
        binds: &[Bind<'_>],
    ) -> Result<Vec<Row>, SqlError> {
        Ok(self.fetch(sql, binds, Keep::All).await?.rows)
    }

    /// The first row `sql` returns. The whole result is read first, so an
    /// error in a later row or at the implicit commit (a deferred constraint)
    /// is the result.
    ///
    /// # Errors
    ///
    /// What the server or the connection answered.
    pub(crate) async fn query_first(
        &mut self,
        sql: &str,
        binds: &[Bind<'_>],
    ) -> Result<Option<Row>, SqlError> {
        Ok(self
            .fetch(sql, binds, Keep::First)
            .await?
            .rows
            .into_iter()
            .next())
    }

    /// The same as [`query_first`](Self::query_first), for a row that must be
    /// there.
    ///
    /// # Errors
    ///
    /// `SqlError::NoRow` when there is none; what the server or the
    /// connection answered.
    pub(crate) async fn query_one(
        &mut self,
        sql: &str,
        binds: &[Bind<'_>],
    ) -> Result<Row, SqlError> {
        self.query_first(sql, binds).await?.ok_or(SqlError::NoRow)
    }

    /// How many rows `sql` affected.
    ///
    /// # Errors
    ///
    /// What the server or the connection answered.
    pub(crate) async fn execute(&mut self, sql: &str, binds: &[Bind<'_>]) -> Result<u64, SqlError> {
        Ok(self.fetch(sql, binds, Keep::All).await?.affected)
    }

    /// Statements on the simple protocol, with no parameters: DDL. The check
    /// reads where each `;`-separated statement starts, which holds for
    /// flusso's own constant texts.
    ///
    /// # Errors
    ///
    /// `SqlError::Setup` when a statement of `sql` controls a transaction:
    /// tokio-postgres does not say whether one is open, so only
    /// [`transaction`](Self::transaction) may open one. What the server or the
    /// connection answered otherwise.
    pub(crate) async fn batch_execute(&mut self, sql: &str) -> Result<(), SqlError> {
        refuse_transaction_control(sql)?;
        let marked = self.start_statement()?;
        let ran = self.batch(sql).await;
        self.unmark(marked);
        ran
    }

    /// Open a transaction on this connection.
    ///
    /// # Errors
    ///
    /// `SqlError::Setup` when the connection is not idle: in a transaction
    /// already, or broken, which a transaction must not make lendable again.
    /// What the server or the connection answered to `BEGIN` otherwise.
    pub(crate) async fn transaction(&mut self) -> Result<Transaction<'_>, SqlError> {
        if self.state != State::Idle {
            return Err(SqlError::Setup(format!(
                "a transaction opens only on an idle connection, this one is {:?}",
                self.state
            )));
        }
        self.set_state(State::InTransaction);
        let marked = match self.start_statement() {
            Ok(marked) => marked,
            Err(error) => {
                self.set_state(State::Idle);
                return Err(error);
            }
        };
        let began = self.batch("BEGIN").await;
        self.unmark(marked);
        began?;
        Ok(Transaction { connection: self })
    }

    async fn fetch(
        &mut self,
        sql: &str,
        binds: &[Bind<'_>],
        keep: Keep,
    ) -> Result<Fetched, SqlError> {
        let retry = match self.state {
            State::Idle => Retry::Once,
            State::InQuery | State::InTransaction | State::InTransactionQuery | State::Broken => {
                Retry::Never
            }
        };
        let marked = self.start_statement()?;
        let fetched = self.fetch_retrying(sql, binds, keep, retry).await;
        self.unmark(marked);
        self.answered(&fetched);
        fetched
    }

    /// Run `sql`; with [`Retry::Once`], once more with a statement prepared
    /// again when the cached one went stale. A statement goes stale behind a
    /// `DEALLOCATE`, a schema change, or a pooler that moved the session.
    async fn fetch_retrying(
        &mut self,
        sql: &str,
        binds: &[Bind<'_>],
        keep: Keep,
        retry: Retry,
    ) -> Result<Fetched, SqlError> {
        let types: Vec<Type> = binds.iter().map(|(_, ty)| ty.clone()).collect();
        let error = match self.fetch_once(sql, &types, binds, keep).await {
            Ok(fetched) => return Ok(fetched),
            Err(error) => error,
        };
        let Some(stale) = statements::stale(&error) else {
            return Err(error);
        };
        if self.state == State::Broken {
            return Err(error);
        }
        drop(self.statements.remove_stale(sql, &types, stale));
        if retry == Retry::Never {
            return Err(error);
        }
        let again = self.fetch_once(sql, &types, binds, keep).await;
        let Err(error) = &again else {
            return again;
        };
        let Some(stale) = statements::stale(error) else {
            return again;
        };
        drop(self.statements.remove_stale(sql, &types, stale));
        if stale == Stale::Missing {
            self.set_state(State::Broken);
        }
        again
    }

    async fn fetch_once(
        &mut self,
        sql: &str,
        types: &[Type],
        binds: &[Bind<'_>],
        keep: Keep,
    ) -> Result<Fetched, SqlError> {
        let statement = self.prepared(sql, types).await?;
        let read = match self.client() {
            Ok(client) => read(client, &statement, binds, keep).await,
            Err(error) => return Err(error),
        };
        match read {
            Ok(fetched) => Ok(fetched),
            Err(error) => Err(self.failure(error).await),
        }
    }

    /// The statement for `sql` with `types`, from the cache or prepared now. A
    /// `26000` from prepare can only come from tokio-postgres's own type
    /// lookups, which flusso cannot evict: the connection is broken.
    async fn prepared(&mut self, sql: &str, types: &[Type]) -> Result<Statement, SqlError> {
        if let Some(statement) = self.statements.get(sql, types) {
            return Ok(statement);
        }
        let preparing = std::time::Instant::now();
        let prepared = match self.client() {
            Ok(client) => client.prepare_typed(sql, types).await,
            Err(error) => return Err(error),
        };
        kernel::profile::add("pg.prepare_statement", "", preparing.elapsed());
        let statement = match prepared {
            Ok(statement) => statement,
            Err(error) => {
                let error = self.failure(error).await;
                if statements::stale(&error) == Some(Stale::Missing) {
                    self.set_state(State::Broken);
                }
                return Err(error);
            }
        };
        drop(self.statements.insert(sql, types, statement.clone()));
        Ok(statement)
    }

    async fn batch(&mut self, sql: &str) -> Result<(), SqlError> {
        let ran = match self.client() {
            Ok(client) => client.batch_execute(sql).await,
            Err(error) => return Err(error),
        };
        let ran = match ran {
            Ok(()) => Ok(()),
            Err(error) => Err(self.failure(error).await),
        };
        self.answered(&ran);
        ran
    }

    /// Record how an exchange ended. A full answer, `ReadyForQuery` included,
    /// proves the connection as a test would; a failure leaves it to be
    /// tested before it serves again.
    fn answered<T>(&mut self, outcome: &Result<T, SqlError>) {
        self.tested_at = outcome.is_ok().then(Instant::now);
    }

    /// Mark the connection running a statement, unless its pool was closed;
    /// the state to go back to, if it marked.
    ///
    /// # Errors
    ///
    /// `SqlError::PoolClosed` once its pool was closed, the connection left
    /// as it was.
    fn start_statement(&mut self) -> Result<Option<State>, SqlError> {
        let marked = self.mark_in_query();
        let closed = self.registration.as_ref().is_some_and(Registration::closed);
        if closed {
            self.unmark(marked);
            return Err(SqlError::PoolClosed);
        }
        Ok(marked)
    }

    /// Mark the connection running a statement; the state to go back to, if
    /// it marked.
    fn mark_in_query(&mut self) -> Option<State> {
        let running = match self.state {
            State::Idle => State::InQuery,
            State::InTransaction => State::InTransactionQuery,
            State::InQuery | State::InTransactionQuery | State::Broken => return None,
        };
        let before = self.state;
        self.set_state(running);
        Some(before)
    }

    /// Back to the state before a statement [`mark_in_query`](Self::mark_in_query)
    /// marked, unless it broke the connection.
    fn unmark(&mut self, marked: Option<State>) {
        if let Some(before) = marked
            && matches!(self.state, State::InQuery | State::InTransactionQuery)
        {
            self.set_state(before);
        }
    }

    fn set_state(&mut self, state: State) {
        self.state = state;
        // HAZARD: `SeqCst`, paired with the pool's `closed` flag: see
        // `Sockets::close`.
        self.running.store(state.is_running(), Ordering::SeqCst);
    }

    fn client(&self) -> Result<&Client, SqlError> {
        self.client
            .as_ref()
            .ok_or(SqlError::Closed { ending: None })
    }

    /// `error` as flusso reports it: a closed connection names how its task
    /// ended.
    async fn failure(&mut self, error: tokio_postgres::Error) -> SqlError {
        if !error.is_closed() {
            return SqlError::from_driver(error);
        }
        // tokio-postgres closes its request channel just before the task
        // returns its error, so a request can fail in between: wait for the
        // task, which is ending.
        if self.ended.ending.get().is_none() {
            self.driving.wait(CLOSE_WITHIN).await;
        }
        SqlError::Closed {
            ending: self.ended.ending.get().cloned(),
        }
    }

    /// What the pool's decisions read.
    pub(super) fn freshness(&self) -> Freshness {
        Freshness {
            state: self.state,
            closed: self.is_closed(),
            age: self.opened_at.elapsed(),
            idle: self.returned_at.elapsed(),
            untested: self
                .tested_at
                .map_or(Duration::MAX, |tested_at| tested_at.elapsed()),
        }
    }

    /// Abort the task when this connection drops.
    pub(super) fn cut(&mut self) {
        self.cut = true;
    }

    /// The connection came back to the pool now.
    pub(super) fn mark_returned(&mut self) {
        self.returned_at = Instant::now();
    }

    /// How many lend and return tests ran on it.
    #[cfg(test)]
    pub(super) fn tests_run(&self) -> usize {
        self.tests_run
    }

    /// The driving task, for a pool to abort on a silence.
    pub(super) fn abort_handle(&self) -> Option<AbortHandle> {
        self.driving.0.as_ref().map(JoinHandle::abort_handle)
    }

    /// Whether its pool announced or ran a cut of every connection after it
    /// registered: its task is aborted or about to be, so it must not be
    /// returned or cancelled.
    pub(super) fn was_cut(&self) -> bool {
        self.registration
            .as_ref()
            .is_some_and(Registration::was_cut)
    }

    /// Keep `registration` until this connection drops.
    pub(super) fn register(&mut self, registration: Registration) {
        self.registration = Some(registration);
    }

    /// What a `CancelRequest` for this connection's statement needs, and
    /// whether one runs, for its pool to cancel it from outside.
    pub(super) fn canceller(&self) -> Canceller {
        Canceller {
            running: Arc::clone(&self.running),
            token: self.cancel.clone(),
            spec: Arc::clone(&self.spec),
            pid: self.backend_pid,
        }
    }

    /// A best-effort `CancelRequest` for the query this connection was running.
    /// Its outcome is only logged: the server never says whether it cancelled.
    pub(super) fn cancel_request(&self) -> impl Future<Output = ()> + Send + 'static {
        let canceller = self.canceller();
        async move {
            let pid = canceller.pid;
            match canceller.send().await {
                Ok(()) => tracing::debug!(pid, "asked the source to cancel an abandoned query"),
                Err(error) => {
                    tracing::debug!(pid, %error, "could not cancel an abandoned query");
                }
            }
        }
    }
}

/// One connection's way to ask the server to cancel its statement, on a
/// socket of its own, while the connection itself stays with its holder.
#[derive(Clone)]
pub(crate) struct Canceller {
    running: Arc<AtomicBool>,
    token: CancelToken,
    spec: Arc<ConnectSpec>,
    pid: Option<i32>,
}

impl Canceller {
    /// Whether the connection is running a statement now.
    pub(crate) fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// The server's process for the connection.
    pub(crate) fn pid(&self) -> Option<i32> {
        self.pid
    }

    /// Send the `CancelRequest`, within [`CONNECT_WITHIN`]. Sent is all the
    /// server confirms: it never says whether a statement was cancelled.
    ///
    /// # Errors
    ///
    /// `SqlError::ConnectTimedOut` past [`CONNECT_WITHIN`], else what opening
    /// the socket or sending the request failed with.
    pub(crate) async fn send(self) -> Result<(), SqlError> {
        let sent = timeout(CONNECT_WITHIN, async {
            let socket = socket::open(self.spec.target()).await?;
            let tls = TlsConnector::new(self.spec.tls(), self.spec.target().server_name());
            self.token
                .cancel_query_raw(socket, tls)
                .await
                .map_err(SqlError::from_driver)
        })
        .await;
        sent.unwrap_or(Err(SqlError::ConnectTimedOut {
            within: CONNECT_WITHIN,
        }))
    }
}

impl fmt::Debug for Canceller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Canceller")
            .field("pid", &self.pid)
            .field("running", &self.is_running())
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for Connection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Connection")
            .field("backend_pid", &self.backend_pid)
            .field("state", &self.state)
            .field("cut", &self.cut)
            .field("ending", &self.ending())
            .finish_non_exhaustive()
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        if self.cut || self.state != State::Idle {
            self.driving.abort();
            return;
        }
        drop(self.client.take());
        self.driving.close_within(CLOSE_WITHIN);
    }
}

/// A transaction on one connection: `BEGIN` sent, `COMMIT` or `ROLLBACK` to
/// come. Dropped unfinished, it leaves the connection in the transaction, so
/// it is never lent again.
#[derive(Debug)]
pub(crate) struct Transaction<'c> {
    connection: &'c mut Connection,
}

impl Transaction<'_> {
    /// As [`Connection::query`], with no retry of a stale statement.
    #[cfg(test)]
    pub(crate) async fn query(
        &mut self,
        sql: &str,
        binds: &[Bind<'_>],
    ) -> Result<Vec<Row>, SqlError> {
        self.connection.query(sql, binds).await
    }

    /// As [`Connection::query_first`], with no retry of a stale statement.
    #[cfg(test)]
    pub(crate) async fn query_first(
        &mut self,
        sql: &str,
        binds: &[Bind<'_>],
    ) -> Result<Option<Row>, SqlError> {
        self.connection.query_first(sql, binds).await
    }

    /// As [`Connection::query_one`], with no retry of a stale statement.
    #[cfg(test)]
    pub(crate) async fn query_one(
        &mut self,
        sql: &str,
        binds: &[Bind<'_>],
    ) -> Result<Row, SqlError> {
        self.connection.query_one(sql, binds).await
    }

    /// As [`Connection::execute`], with no retry of a stale statement.
    #[cfg(test)]
    pub(crate) async fn execute(&mut self, sql: &str, binds: &[Bind<'_>]) -> Result<u64, SqlError> {
        self.connection.execute(sql, binds).await
    }

    /// Statements on the simple protocol, `SET LOCAL` included.
    ///
    /// # Errors
    ///
    /// `SqlError::Setup` when a statement controls the transaction: use
    /// [`commit`](Self::commit) or [`rollback`](Self::rollback).
    pub(crate) async fn batch_execute(&mut self, sql: &str) -> Result<(), SqlError> {
        refuse_transaction_control(sql)?;
        let marked = self.connection.start_statement()?;
        let ran = self.connection.batch(sql).await;
        self.connection.unmark(marked);
        ran
    }

    /// Commit, and leave the connection idle.
    ///
    /// # Errors
    ///
    /// What the server or the connection answered to `COMMIT`.
    pub(crate) async fn commit(self) -> Result<(), SqlError> {
        self.finish("COMMIT").await
    }

    /// Roll back, and leave the connection idle.
    ///
    /// # Errors
    ///
    /// What the server or the connection answered to `ROLLBACK`.
    pub(crate) async fn rollback(self) -> Result<(), SqlError> {
        self.finish("ROLLBACK").await
    }

    /// Commit when `ran` succeeded; else roll back and return `ran`'s error.
    /// A `COMMIT` or `ROLLBACK` that fails leaves the connection in the
    /// transaction, so it is discarded as it comes back; one rolled back
    /// serves again.
    ///
    /// # Errors
    ///
    /// `ran`'s error; what the server or the connection answered to `COMMIT`.
    pub(crate) async fn settle<T>(self, ran: Result<T, SqlError>) -> Result<T, SqlError> {
        let error = match ran {
            Ok(value) => {
                self.commit().await?;
                return Ok(value);
            }
            Err(error) => error,
        };
        if let Err(rollback) = self.rollback().await {
            tracing::debug!(
                %rollback,
                "could not roll back a failed transaction; its connection is discarded",
            );
        }
        Err(error)
    }

    async fn finish(self, sql: &str) -> Result<(), SqlError> {
        let marked = self.connection.start_statement()?;
        let ran = self.connection.batch(sql).await;
        self.connection.unmark(marked);
        ran?;
        if self.connection.state == State::InTransaction {
            self.connection.set_state(State::Idle);
        }
        Ok(())
    }
}

/// Whether an idle connection may be lent.
pub(super) fn on_lend(connection: &Freshness) -> Lending {
    if connection.closed {
        return Lending::Discard("the connection closed");
    }
    if connection.age > MAX_LIFETIME {
        return Lending::Discard("the connection reached its lifetime");
    }
    if connection.idle > IDLE_TIMEOUT {
        return Lending::Discard("the connection was idle too long");
    }
    if connection.untested <= JUST_TESTED {
        return Lending::Ready;
    }
    Lending::Test
}

/// Whether a connection coming back may serve again.
pub(super) fn on_return(connection: &Freshness) -> Returned {
    match connection.state {
        State::InQuery | State::InTransactionQuery if !connection.closed => {
            return Returned::Cancel;
        }
        State::InQuery | State::InTransactionQuery => {
            return Returned::Discard("the connection closed mid-query");
        }
        State::InTransaction => return Returned::Discard("a transaction was left open"),
        State::Broken => return Returned::Discard("the server lost a statement of the driver"),
        State::Idle => {}
    }
    if connection.closed {
        return Returned::Discard("the connection closed");
    }
    if connection.age > MAX_LIFETIME {
        return Returned::Discard("the connection reached its lifetime");
    }
    if connection.untested <= JUST_TESTED {
        return Returned::Keep;
    }
    Returned::Test
}

/// Whether an idle connection is past what the pool keeps.
pub(super) fn expired(connection: &Freshness) -> bool {
    connection.closed || connection.age > MAX_LIFETIME || connection.idle > IDLE_TIMEOUT
}

/// Refuse a statement of `sql` that controls a transaction.
fn refuse_transaction_control(sql: &str) -> Result<(), SqlError> {
    const CONTROL: &[&str] = &[
        "BEGIN",
        "START",
        "COMMIT",
        "END",
        "ROLLBACK",
        "ABORT",
        "SAVEPOINT",
        "RELEASE",
    ];
    let controls = |statement: &str| {
        let mut words = statement.split_whitespace();
        let Some(first) = words.next() else {
            return false;
        };
        let first = first.to_ascii_uppercase();
        CONTROL.contains(&first.as_str())
            || (first == "PREPARE"
                && words
                    .next()
                    .is_some_and(|second| second.eq_ignore_ascii_case("TRANSACTION")))
    };
    match statements(sql)
        .into_iter()
        .find(|statement| controls(statement))
    {
        Some(statement) => Err(SqlError::Setup(format!(
            "`{}` controls a transaction: open one with `transaction()`",
            statement.trim()
        ))),
        None => Ok(()),
    }
}

/// The statements of `sql`: split at each `;` outside a quoted string, a
/// quoted identifier and a dollar-quoted body, so a `DO` block is one.
fn statements(sql: &str) -> Vec<&str> {
    let mut statements = Vec::new();
    let mut start = 0;
    let mut rest = sql.char_indices();
    while let Some((at, character)) = rest.next() {
        match character {
            ';' => {
                statements.extend(sql.get(start..at));
                start = at + 1;
            }
            '\'' | '"' => {
                rest.by_ref().find(|&(_, inner)| inner == character);
            }
            '$' => {
                if let Some(close) = dollar_quote_end(sql, at) {
                    rest.by_ref().find(|&(next, _)| next + 1 >= close);
                }
            }
            _ => {}
        }
    }
    statements.extend(sql.get(start..));
    statements
}

/// Where the dollar-quoted body opening at `open` ends, past its closing tag;
/// the end of `sql` when it never closes. `None` when no tag opens there (a
/// parameter such as `$1`).
fn dollar_quote_end(sql: &str, open: usize) -> Option<usize> {
    let after = sql.get(open + 1..)?;
    let tag_length = after.find(|c: char| !(c.is_alphanumeric() || c == '_'))?;
    if after.get(tag_length..tag_length + 1) != Some("$") {
        return None;
    }
    let tag = sql.get(open..open + tag_length + 2)?;
    let body = open + tag.len();
    Some(
        sql.get(body..)
            .and_then(|text| text.find(tag))
            .map_or(sql.len(), |offset| body + offset + tag.len()),
    )
}

/// Run `statement` and read its whole result to the end, so nothing of it is
/// left on the connection.
async fn read(
    client: &Client,
    statement: &Statement,
    binds: &[Bind<'_>],
    keep: Keep,
) -> Result<Fetched, tokio_postgres::Error> {
    let params = binds.iter().map(|(value, _)| *value);
    let mut stream = pin!(client.query_raw(statement, params).await?);
    let mut rows = Vec::new();
    while let Some(row) = stream.try_next().await? {
        if keep == Keep::All || rows.is_empty() {
            rows.push(row);
        }
    }
    let affected = stream.rows_affected().unwrap_or_default();
    Ok(Fetched { rows, affected })
}

impl Driving {
    fn abort(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }

    /// Let the task end on its own, aborting it after `within`; at once with
    /// no runtime to wait on.
    fn close_within(&mut self, within: Duration) {
        let Some(mut handle) = self.0.take() else {
            return;
        };
        if handle.is_finished() {
            return;
        }
        match Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(async move {
                    if timeout(within, &mut handle).await.is_err() {
                        handle.abort();
                    }
                });
            }
            Err(_) => handle.abort(),
        }
    }

    /// Wait at most `within` for the task to end.
    async fn wait(&mut self, within: Duration) {
        let Some(handle) = &mut self.0 else {
            return;
        };
        if timeout(within, handle).await.is_ok() {
            self.0 = None;
        }
    }
}

impl Drop for Driving {
    fn drop(&mut self) {
        self.abort();
    }
}

type PgConnection = tokio_postgres::Connection<Socket, TlsStream>;

/// Drive `connection` until it ends, logging the server's notices and leaving
/// how it ended in `ended`.
async fn drive(mut connection: PgConnection, ended: Arc<Ended>) {
    loop {
        match poll_fn(|cx| connection.poll_message(cx)).await {
            Some(Ok(AsyncMessage::Notice(notice))) => log_notice(&notice),
            Some(Ok(_)) => {}
            None => return,
            Some(Err(error)) => {
                let ending = Ending::from(&error);
                ending.log(ended.pid.get().copied());
                // HAZARD: the ending is written before `connection` drops. A
                // waiting query sees "connection closed" only once it does, and
                // reads the ending then.
                let _set = ended.ending.set(ending);
                drop(connection);
                return;
            }
        }
    }
}

/// Log a server notice under [`NOTICE_TARGET`] at the level its severity maps
/// to, so a `WARNING` reaches a `warn`-level log and chatter stays below
/// `info`.
fn log_notice(notice: &DbError) {
    let severity = notice.severity();
    let code = notice.code().code();
    let message = notice.message();
    let detail = notice.detail();
    let hint = notice.hint();
    match notice.parsed_severity() {
        Some(Severity::Panic | Severity::Fatal | Severity::Error) => {
            tracing::error!(target: NOTICE_TARGET, severity, code, message, detail, hint, "server notice");
        }
        Some(Severity::Warning) => {
            tracing::warn!(target: NOTICE_TARGET, severity, code, message, detail, hint, "server notice");
        }
        Some(Severity::Notice) => {
            tracing::info!(target: NOTICE_TARGET, severity, code, message, detail, hint, "server notice");
        }
        Some(Severity::Debug) => {
            tracing::debug!(target: NOTICE_TARGET, severity, code, message, detail, hint, "server notice");
        }
        Some(Severity::Info | Severity::Log) | None => {
            tracing::trace!(target: NOTICE_TARGET, severity, code, message, detail, hint, "server notice");
        }
    }
}

impl From<&tokio_postgres::Error> for Ending {
    fn from(error: &tokio_postgres::Error) -> Self {
        if let Some(server) = error.as_db_error() {
            return Self::Server(ServerError::from(server));
        }
        if error.is_closed() {
            return Self::Closed("the server closed the socket without a word".to_owned());
        }
        let io_error =
            std::error::Error::source(error).and_then(|source| source.downcast_ref::<io::Error>());
        match io_error {
            Some(io_error) => Self::Io {
                kind: io_error.kind(),
                text: chain(error),
            },
            None => Self::Closed(chain(error)),
        }
    }
}

impl Ending {
    fn log(&self, pid: Option<i32>) {
        match self {
            Self::Server(server) => {
                tracing::info!(pid, reason = %server, "the source closed a connection");
            }
            Self::Io { kind, text } => {
                tracing::warn!(pid, ?kind, error = %text, "a source connection failed");
            }
            Self::Closed(text) => tracing::info!(pid, reason = %text, "a source connection closed"),
        }
    }
}

impl fmt::Display for Ending {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Server(server) => write!(f, "the server ended it: {server}"),
            Self::Io { text, .. } | Self::Closed(text) => f.write_str(text),
        }
    }
}

#[cfg(test)]
mod tests;
