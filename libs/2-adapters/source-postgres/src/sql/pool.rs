//! A pool of SQL connections to the source, on deadpool with flusso's own
//! manager.
//!
//! deadpool tests nothing and limits nothing by default. Here:
//!
//! - A lend is bounded as a whole by the pool's wait ([`PoolOptions::wait`]):
//!   the wait for a free slot, every lend test and a new connection all count.
//! - A connection that last proved it answers (a test passed, or a statement
//!   was answered in full) over [`JUST_TESTED`](super::JUST_TESTED) ago is
//!   tested before it is lent; one past [`IDLE_TIMEOUT`] or [`MAX_LIFETIME`]
//!   is closed instead.
//! - A connection coming back within [`JUST_TESTED`](super::JUST_TESTED) of
//!   its last answer is kept at once; any other is tested off the caller's
//!   path. One whose query was abandoned is dropped, and the server asked to
//!   cancel its query; one left in a transaction or broken is dropped.
//! - Every query goes through [`SourceHealth::attend`], and a silence the
//!   heartbeat finds closes every connection the pool holds, lent or idle.
//! - [`SourceHealth::close`] closes the pool, refuses every statement a
//!   connection it opened would start, and reaches each of them through
//!   [`Sockets`] to cancel the statements running on them.
//! - A connection the server refuses for a moment (a refused socket, too many
//!   clients, a server starting up) is opened again with a growing pause
//!   until the lend's wait ends.

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::Duration;

use deadpool::managed::{
    self, Metrics, Object, PoolError, RecycleError, RecycleResult, TimeoutType,
};
use futures::future::BoxFuture;
use source::SourceError;
use tokio::runtime::Handle;
use tokio::task::{AbortHandle, JoinHandle};
use tokio::time::{Instant, timeout};
use tokio_postgres::Row;
use tokio_postgres::error::SqlState;

use super::TEST_WITHIN;
use super::connection::{Canceller, Connection, Lending, Returned, expired, on_lend, on_return};
use super::error::SqlError;
use super::row::Bind;
use super::session::Session;
use super::statements::StatementCounters;
use super::url::ConnectSpec;
use crate::source_health::{ConnectionHolder, Purpose, SourceHealth};

/// How long a lend waits for a connection: long enough to ride out a burst
/// that holds every connection, short enough that a stuck pool fails the
/// query instead of stalling the engine.
const DEFAULT_WAIT: Duration = Duration::from_secs(30);

/// How long opening one connection may take: socket, TLS, startup, session.
/// A lend's own wait usually ends first; this bounds a lend given a longer
/// one.
const CREATE_WITHIN: Duration = Duration::from_secs(30);

/// How long a connection stays idle in the pool: a quiet source holds no
/// sessions it does not use, and a busy one rarely reopens.
pub(super) const IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// How long a connection serves at most. A replacement reads the certificate
/// files again, so a rotated certificate takes effect within this long.
pub(super) const MAX_LIFETIME: Duration = Duration::from_secs(30 * 60);

/// How often idle connections past either limit are closed.
const REAP_EVERY: Duration = Duration::from_secs(60);

/// The first pause before a refused connection is opened again. A server
/// finishing its startup accepts within milliseconds, so a short first pause
/// reaches it at once; each pause doubles, up to a fifth of the lend's time
/// left when it began, so a server down for longer is not hammered.
const FIRST_RETRY_AFTER: Duration = Duration::from_millis(10);

/// Where [`Pool::unconnected`] points: port 1 refuses every connection.
#[cfg(any(test, feature = "bench"))]
const NOWHERE: &str = "postgres://flusso@127.0.0.1:1/flusso?sslmode=disable";

/// A pool of SQL connections to the source. Cheap to clone. Every query goes
/// through [`SourceHealth::attend`], and a silence cuts every connection it
/// holds.
#[derive(Debug, Clone)]
pub(crate) struct Pool {
    shared: Arc<Shared>,
    /// How long a lend through this handle waits: the pool's own, or shorter
    /// ([`lending_within`](Self::lending_within)).
    wait: Duration,
}

#[derive(Debug)]
struct Shared {
    pool: managed::Pool<Manager>,
    health: SourceHealth,
    /// Held for its `Drop`: the reaper stops with the pool.
    _reaper: Option<AbortOnDrop>,
}

/// The name a pool's statement counts carry until it is
/// [named](PoolOptions::named): every production pool is.
const UNNAMED: &str = "other";

/// How a pool is sized and what its connections set up.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PoolOptions {
    max_size: usize,
    wait: Duration,
    session: Session,
    name: &'static str,
}

impl PoolOptions {
    /// At most `max_size` connections, each setting up `session`, a lend
    /// waiting [`DEFAULT_WAIT`].
    #[must_use]
    pub(crate) fn new(max_size: usize, session: Session) -> Self {
        Self {
            max_size,
            wait: DEFAULT_WAIT,
            session,
            name: UNNAMED,
        }
    }

    /// The pool's statement counts carry `name`, a stable label (`builder`,
    /// `admin`, …). Pools of one [`SourceHealth`] given one name share their
    /// counts.
    #[must_use]
    pub(crate) fn named(self, name: &'static str) -> Self {
        Self { name, ..self }
    }

    /// A lend waits at most `within`.
    #[must_use]
    pub(crate) fn wait(self, within: Duration) -> Self {
        Self {
            wait: within,
            ..self
        }
    }
}

impl Pool {
    /// A pool on `connection_url` with one connection open, so a bad URL,
    /// password or server fails here. Starts `health`'s heartbeat.
    ///
    /// # Errors
    ///
    /// `SourceError::Setup` for a URL that cannot be read,
    /// `SourceError::Connection` when the first connection fails.
    pub(crate) async fn connect(
        connection_url: &str,
        options: PoolOptions,
        health: SourceHealth,
    ) -> Result<Self, SourceError> {
        let pool = Self::connect_lazy(connection_url, options, health)?;
        let first = pool
            .lend()
            .await
            .map_err(|error| SourceError::Connection(error.to_string()))?;
        first.release_untested();
        Ok(pool)
    }

    /// A pool on `connection_url` that opens nothing until its first query.
    /// Starts `health`'s heartbeat.
    ///
    /// # Errors
    ///
    /// `SourceError::Setup` for a URL that cannot be read.
    pub(crate) fn connect_lazy(
        connection_url: &str,
        options: PoolOptions,
        health: SourceHealth,
    ) -> Result<Self, SourceError> {
        let spec = Arc::new(ConnectSpec::parse(connection_url)?);
        health.watch(connection_url)?;
        let manager = Manager {
            spec,
            session: options.session,
            sockets: Arc::default(),
            statements: health.statement_counters(options.name),
        };
        let pool = managed::Pool::builder(manager)
            .max_size(options.max_size)
            .wait_timeout(Some(options.wait))
            .create_timeout(Some(CREATE_WITHIN))
            .recycle_timeout(Some(TEST_WITHIN))
            .runtime(deadpool::Runtime::Tokio1)
            .build()
            .map_err(|error| SourceError::Setup(format!("building the SQL pool: {error}")))?;
        let reaper = Handle::try_current()
            .ok()
            .map(|runtime| AbortOnDrop(runtime.spawn(reap(pool.weak()))));
        let shared = Arc::new(Shared {
            pool,
            health,
            _reaper: reaper,
        });
        let holder: Weak<dyn ConnectionHolder> =
            Arc::downgrade(&shared) as Weak<dyn ConnectionHolder>;
        shared.health.hold(holder);
        Ok(Self {
            shared,
            wait: options.wait,
        })
    }

    /// A pool that never connects (port 1 refuses), with no heartbeat and no
    /// reaper: an offline builder's, for the benches and unit tests.
    #[cfg(any(test, feature = "bench"))]
    #[expect(
        clippy::expect_used,
        reason = "a constant URL and a builder given its runtime cannot fail"
    )]
    pub(crate) fn unconnected(options: PoolOptions) -> Self {
        Self::unwatched(NOWHERE, options).expect("the offline URL parses")
    }

    /// A pool on `connection_url` with no heartbeat and no reaper, so only
    /// its lends open connections.
    ///
    /// # Errors
    ///
    /// `SourceError::Setup` for a URL that cannot be read.
    #[cfg(any(test, feature = "bench"))]
    pub(crate) fn unwatched(
        connection_url: &str,
        options: PoolOptions,
    ) -> Result<Self, SourceError> {
        let spec = Arc::new(ConnectSpec::parse(connection_url)?);
        let health = SourceHealth::default();
        let manager = Manager {
            spec,
            session: options.session,
            sockets: Arc::default(),
            statements: health.statement_counters(options.name),
        };
        let pool = managed::Pool::builder(manager)
            .max_size(options.max_size)
            .wait_timeout(Some(options.wait))
            .create_timeout(Some(CREATE_WITHIN))
            .recycle_timeout(Some(TEST_WITHIN))
            .runtime(deadpool::Runtime::Tokio1)
            .build()
            .map_err(|error| SourceError::Setup(format!("building the SQL pool: {error}")))?;
        Ok(Self {
            shared: Arc::new(Shared {
                pool,
                health,
                _reaper: None,
            }),
            wait: options.wait,
        })
    }

    /// The same pool, its lends bounded by `within` instead of the pool's own
    /// wait, and never longer than it. Shares every connection and the cut.
    #[must_use]
    pub(crate) fn lending_within(&self, within: Duration) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
            wait: within.min(self.wait),
        }
    }

    /// The health every pool of this source shares.
    pub(crate) fn health(&self) -> &SourceHealth {
        &self.shared.health
    }

    /// Every row of `sql`.
    ///
    /// # Errors
    ///
    /// What the lend, the server or the connection answered;
    /// `SqlError::WentSilent` once the connections are found silent.
    pub(crate) async fn query(
        &self,
        purpose: Purpose,
        sql: &str,
        binds: &[Bind<'_>],
    ) -> Result<Vec<Row>, SqlError> {
        self.attend(purpose, async |lent| lent.query(sql, binds).await)
            .await
    }

    /// [`query`](Self::query), with how long the wait for a connection and
    /// the statement on it took (profile, #654).
    ///
    /// # Errors
    ///
    /// As [`query`](Self::query).
    pub(crate) async fn query_timed(
        &self,
        purpose: Purpose,
        sql: &str,
        binds: &[Bind<'_>],
    ) -> Result<(Vec<Row>, [Duration; 2]), SqlError> {
        let ran = async {
            let asked = std::time::Instant::now();
            let mut lent = self.lend().await?;
            let lent_at = std::time::Instant::now();
            let rows = lent.query(sql, binds).await?;
            Ok((rows, [lent_at - asked, lent_at.elapsed()]))
        };
        self.shared.health.attend(purpose, Box::pin(ran)).await
    }

    /// The first row of `sql`, the whole result read first.
    ///
    /// # Errors
    ///
    /// As [`query`](Self::query).
    pub(crate) async fn query_first(
        &self,
        purpose: Purpose,
        sql: &str,
        binds: &[Bind<'_>],
    ) -> Result<Option<Row>, SqlError> {
        self.attend(purpose, async |lent| lent.query_first(sql, binds).await)
            .await
    }

    /// The first row of `sql`, which must be there.
    ///
    /// # Errors
    ///
    /// `SqlError::NoRow` when there is none; as [`query`](Self::query).
    pub(crate) async fn query_one(
        &self,
        purpose: Purpose,
        sql: &str,
        binds: &[Bind<'_>],
    ) -> Result<Row, SqlError> {
        self.attend(purpose, async |lent| lent.query_one(sql, binds).await)
            .await
    }

    /// How many rows `sql` affected.
    ///
    /// # Errors
    ///
    /// As [`query`](Self::query).
    pub(crate) async fn execute(
        &self,
        purpose: Purpose,
        sql: &str,
        binds: &[Bind<'_>],
    ) -> Result<u64, SqlError> {
        self.attend(purpose, async |lent| lent.execute(sql, binds).await)
            .await
    }

    /// Statements on the simple protocol: DDL.
    ///
    /// # Errors
    ///
    /// As [`Connection::batch_execute`]; as [`query`](Self::query).
    pub(crate) async fn batch_execute(&self, purpose: Purpose, sql: &str) -> Result<(), SqlError> {
        self.attend(purpose, async |lent| lent.batch_execute(sql).await)
            .await
    }

    /// Several statements on one connection: a transaction, a probe and its
    /// follow-up.
    ///
    /// # Errors
    ///
    /// What `work` returns; as [`query`](Self::query).
    pub(crate) async fn run<T>(
        &self,
        purpose: Purpose,
        work: impl for<'c> FnOnce(&'c mut Lent) -> BoxFuture<'c, Result<T, SqlError>> + Send,
    ) -> Result<T, SqlError> {
        let ran = async {
            let mut lent = self.lend().await?;
            work(&mut lent).await
        };
        // HAZARD: boxed for the reason given on `attend`.
        self.shared.health.attend(purpose, Box::pin(ran)).await
    }

    /// Lend a connection and run `work` on it, inside `attend`, so the wait
    /// for a connection counts as the query's and fails on a silence.
    async fn attend<T>(
        &self,
        purpose: Purpose,
        work: impl AsyncFnOnce(&mut Lent) -> Result<T, SqlError>,
    ) -> Result<T, SqlError> {
        let ran = async {
            let mut lent = self.lend().await?;
            work(&mut lent).await
        };
        // HAZARD: keep the box. Unboxed, the lend (deadpool's wait plus
        // `Manager::create` opening a connection) and the query, about 18 KB,
        // sit inline in every caller's future, which is then that large even
        // on paths that never query. `PgDocumentBuilder::resolve` is boxed by
        // `async_trait` on each call, so a resolve that runs no query would
        // allocate and move all of it, more than doubling its time. The box
        // costs one allocation per query, next to a round trip.
        self.shared.health.attend(purpose, Box::pin(ran)).await
    }

    /// One connection, the whole lend bounded by this handle's wait: deadpool's
    /// own wait covers only the free slot, not the tests and the new
    /// connection after it. Time that ran out while a connection was being
    /// opened is the last refusal a retry was paused on, else
    /// `SqlError::ConnectTimedOut`, so a server that never answers is not
    /// reported as a full pool and one that keeps refusing is reported by
    /// what it answered.
    pub(super) async fn lend(&self) -> Result<Lent, SqlError> {
        let started = Instant::now();
        let clock = Arc::new(LendClock {
            deadline: started + self.wait,
            opening: OnceLock::new(),
            refused: Mutex::new(None),
        });
        let got = LEND.scope(Arc::clone(&clock), self.shared.pool.get());
        match timeout(self.wait, got).await {
            Err(_) => Err(match (clock.take_refusal(), clock.opening.get()) {
                (Some(refused), _) => refused,
                (None, Some(since)) => SqlError::ConnectTimedOut {
                    within: self.wait.saturating_sub(since.duration_since(started)),
                },
                (None, None) => SqlError::PoolTimedOut { waited: self.wait },
            }),
            Ok(got) => got
                .map(Lent::new)
                .map_err(|error| from_pool(error, self.wait)),
        }
    }

    #[cfg(test)]
    pub(super) fn status(&self) -> managed::Status {
        self.shared.pool.status()
    }
}

tokio::task_local! {
    /// The lend running in this task: deadpool calls [`Manager::create`] inside
    /// the lend's own future.
    static LEND: Arc<LendClock>;
}

/// When a lend must be done, when it began opening a connection, and the
/// refusal its last retry was paused on.
#[derive(Debug)]
struct LendClock {
    deadline: Instant,
    opening: OnceLock<Instant>,
    /// The error [`Manager::open_until`] is retrying after: a last attempt
    /// that started just before the deadline is cut by the lend's timeout,
    /// which then reports this instead of the bare timeout.
    refused: Mutex<Option<SqlError>>,
}

impl LendClock {
    fn refuse(&self, error: SqlError) {
        *self.refused.lock().unwrap_or_else(PoisonError::into_inner) = Some(error);
    }

    fn take_refusal(&self) -> Option<SqlError> {
        self.refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

fn from_pool(error: PoolError<SqlError>, waited: Duration) -> SqlError {
    match error {
        PoolError::Timeout(TimeoutType::Wait | TimeoutType::Recycle) => {
            SqlError::PoolTimedOut { waited }
        }
        PoolError::Timeout(TimeoutType::Create) => SqlError::ConnectTimedOut {
            within: CREATE_WITHIN,
        },
        PoolError::Backend(error) => error,
        PoolError::Closed => SqlError::PoolClosed,
        PoolError::NoRuntimeSpecified | PoolError::PostCreateHook(_) => {
            SqlError::Setup(format!("the SQL pool is misconfigured: {error}"))
        }
    }
}

impl ConnectionHolder for Shared {
    fn condemn(&self) {
        self.pool.manager().sockets.condemn();
    }

    fn cut(&self) {
        let removed = self.pool.retain(|_, _| false).removed;
        let idle = removed.len();
        for mut connection in removed {
            connection.cut();
        }
        let lent = self.pool.manager().sockets.cut_all();
        tracing::info!(lent, idle, "closed the source connections after a silence");
    }

    fn close(&self) {
        self.pool.manager().sockets.close();
        self.pool.close();
    }

    fn running(&self) -> Vec<Canceller> {
        self.pool.manager().sockets.running()
    }
}

/// A connection lent by the pool. Dropped, it goes back as [`on_return`]
/// decides: kept, tested, or discarded.
pub(crate) struct Lent {
    object: Option<Object<Manager>>,
}

impl Lent {
    fn new(object: Object<Manager>) -> Self {
        Self {
            object: Some(object),
        }
    }

    /// Give the connection back with no return test: nothing ran on it.
    fn release_untested(mut self) {
        drop(self.object.take());
    }
}

impl fmt::Debug for Lent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Lent")
            .field("connection", &self.object.as_deref())
            .finish()
    }
}

impl Deref for Lent {
    type Target = Connection;

    #[expect(
        clippy::expect_used,
        reason = "the object is taken only as the Lent is consumed"
    )]
    fn deref(&self) -> &Connection {
        self.object
            .as_ref()
            .expect("a lent connection is present until dropped")
    }
}

impl DerefMut for Lent {
    #[expect(
        clippy::expect_used,
        reason = "the object is taken only as the Lent is consumed"
    )]
    fn deref_mut(&mut self) -> &mut Connection {
        self.object
            .as_mut()
            .expect("a lent connection is present until dropped")
    }
}

impl Drop for Lent {
    fn drop(&mut self) {
        let Some(mut object) = self.object.take() else {
            return;
        };
        let returned = if object.was_cut() {
            Returned::Discard("cut after a silence")
        } else {
            on_return(&object.freshness())
        };
        match returned {
            Returned::Discard(reason) => {
                tracing::debug!(
                    pid = object.backend_pid(),
                    reason,
                    "discarding a source connection"
                );
                drop(Object::take(object));
            }
            Returned::Cancel => {
                tracing::debug!(
                    pid = object.backend_pid(),
                    "discarding a connection abandoned mid-query"
                );
                let cancel = object.cancel_request();
                drop(Object::take(object));
                if let Ok(runtime) = Handle::try_current() {
                    runtime.spawn(cancel);
                }
            }
            Returned::Keep => object.mark_returned(),
            Returned::Test => match Handle::try_current() {
                Ok(runtime) => {
                    runtime.spawn(test_returned(object));
                }
                Err(_) => {
                    let mut connection = Object::take(object);
                    connection.cut();
                }
            },
        }
    }
}

/// Test a connection that came back; keep it in the pool only if it answers.
async fn test_returned(mut object: Object<Manager>) {
    if object.test().await.is_ok() {
        object.mark_returned();
        return;
    }
    drop(Object::take(object));
}

#[derive(Debug)]
struct Manager {
    spec: Arc<ConnectSpec>,
    session: Session,
    sockets: Arc<Sockets>,
    statements: Arc<StatementCounters>,
}

impl managed::Manager for Manager {
    type Type = Connection;
    type Error = SqlError;

    async fn create(&self) -> Result<Connection, SqlError> {
        let clock = LEND
            .try_with(|clock| {
                clock.opening.get_or_init(Instant::now);
                Arc::clone(clock)
            })
            .ok();
        let mut connection = match clock {
            Some(clock) => self.open_until(&clock).await?,
            None => self.open().await?,
        };
        if let Some(task) = connection.abort_handle() {
            let registration = self.sockets.register(task, connection.canceller());
            connection.register(registration);
        }
        Ok(connection)
    }

    async fn recycle(&self, connection: &mut Connection, _: &Metrics) -> RecycleResult<SqlError> {
        match on_lend(&connection.freshness()) {
            Lending::Ready => Ok(()),
            Lending::Discard(reason) => Err(RecycleError::message(reason)),
            Lending::Test => connection.test().await.map_err(RecycleError::Backend),
        }
    }
}

impl Manager {
    async fn open(&self) -> Result<Connection, SqlError> {
        Connection::open_counting(&self.spec, self.session, Arc::clone(&self.statements)).await
    }

    /// Open a connection, again after a pause while the server refuses it for
    /// a moment ([`retryable`]) and the next try would start before
    /// the lend's deadline. The last error once out of time, so a server that
    /// stays away is reported by what it answered; each error retried after
    /// is left on `clock` for a lend whose time runs out mid-attempt.
    async fn open_until(&self, clock: &LendClock) -> Result<Connection, SqlError> {
        let deadline = clock.deadline;
        let longest = deadline.saturating_duration_since(Instant::now()) / 5;
        let mut pause = FIRST_RETRY_AFTER;
        loop {
            let error = match self.open().await {
                Ok(connection) => {
                    clock.take_refusal();
                    return Ok(connection);
                }
                Err(error) => error,
            };
            if !retryable(&error) || Instant::now() + pause >= deadline {
                return Err(error);
            }
            tracing::debug!(%error, ?pause, "the source refused a connection; trying again");
            clock.refuse(error);
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(longest);
        }
    }
}

/// Whether a connection failed in a way a server starting up or busy for a
/// moment fails it: a refused socket, `53300` too many clients, `57P03` not
/// accepting connections yet, or a session setup cut by a closed connection.
/// A server refusing a session setting is not: it refuses it every time.
fn retryable(error: &SqlError) -> bool {
    match error {
        SqlError::Connect { source, .. } => source.kind() == io::ErrorKind::ConnectionRefused,
        SqlError::Server(server) => {
            [SqlState::TOO_MANY_CONNECTIONS, SqlState::CANNOT_CONNECT_NOW].contains(server.code())
        }
        SqlError::Closed { .. } => true,
        _ => false,
    }
}

/// The driving task of every connection a pool opened, so a silence can close
/// the lent ones, and its canceller, so a stop can cancel what they run.
#[derive(Debug, Default)]
struct Sockets {
    next: AtomicU64,
    tasks: Mutex<HashMap<u64, Socket>>,
    /// How many cuts were announced ([`condemn`](Self::condemn)) or ran
    /// ([`cut_all`](Self::cut_all)): a connection registered before the last
    /// one reads as cut.
    epoch: AtomicU64,
    /// Whether [`close`](Self::close) ran: no statement starts on a
    /// registered connection after it.
    closed: AtomicBool,
}

impl Sockets {
    fn register(self: &Arc<Self>, task: AbortHandle, canceller: Canceller) -> Registration {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let epoch = self.epoch.load(Ordering::Acquire);
        self.lock().insert(id, Socket { task, canceller });
        Registration {
            sockets: Arc::clone(self),
            id,
            epoch,
        }
    }

    /// Count a cut ahead of [`cut_all`](Self::cut_all): every connection
    /// registered now reads as cut, though its task still runs.
    fn condemn(&self) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
    }

    /// Abort every registered task; how many there were. It counts a cut too,
    /// so a connection registered since [`condemn`](Self::condemn) reads as
    /// cut.
    fn cut_all(&self) -> usize {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        let tasks = std::mem::take(&mut *self.lock());
        for socket in tasks.values() {
            socket.task.abort();
        }
        tasks.len()
    }

    /// Refuse every statement a registered connection would start from now
    /// on.
    fn close(&self) {
        // HAZARD: `SeqCst` here, on each connection's running flag, and on
        // both loads. A statement marks itself running, then reads `closed`;
        // `close` sets `closed`, then `running` reads the flags. With both
        // sides `SeqCst`, one of them sees the other, so no statement starts
        // unseen by the cancel that follows.
        self.closed.store(true, Ordering::SeqCst);
    }

    /// The canceller of each registered connection running a statement now.
    fn running(&self) -> Vec<Canceller> {
        self.lock()
            .values()
            .filter(|socket| socket.canceller.is_running())
            .map(|socket| socket.canceller.clone())
            .collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Socket>> {
        self.tasks.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One connection as its pool's [`Sockets`] reaches it.
#[derive(Debug)]
struct Socket {
    task: AbortHandle,
    canceller: Canceller,
}

/// A connection's entry in its pool's [`Sockets`], removed when it drops.
#[derive(Debug)]
pub(super) struct Registration {
    sockets: Arc<Sockets>,
    id: u64,
    /// The cut count when it was registered.
    epoch: u64,
}

impl Registration {
    /// Whether its pool was closed: no statement may start on it.
    pub(super) fn closed(&self) -> bool {
        self.sockets.closed.load(Ordering::SeqCst)
    }

    /// Whether a cut was announced or ran since it registered: its task is
    /// aborted or about to be, so it must not be returned or cancelled.
    pub(super) fn was_cut(&self) -> bool {
        self.sockets.epoch.load(Ordering::Acquire) > self.epoch
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.sockets.lock().remove(&self.id);
    }
}

/// Close idle connections past [`IDLE_TIMEOUT`] or [`MAX_LIFETIME`], every
/// [`REAP_EVERY`], while the pool lives.
async fn reap(pool: managed::WeakPool<Manager>) {
    loop {
        tokio::time::sleep(REAP_EVERY).await;
        let Some(pool) = pool.upgrade() else {
            return;
        };
        let reaped = pool.retain(|connection, _| !expired(&connection.freshness()));
        drop(reaped);
    }
}

/// A task aborted when this drops.
#[derive(Debug)]
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests;
