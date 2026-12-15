//! A pool of SQL connections to the source, on deadpool with flusso's own
//! manager.
//!
//! deadpool tests nothing and limits nothing by default. Here:
//!
//! - A lend is bounded as a whole by the pool's wait ([`PoolOptions::wait`]):
//!   the wait for a free slot, every lend test and a new connection all count.
//! - An idle connection tested over [`JUST_TESTED`](super::JUST_TESTED) ago is
//!   tested again before it is lent; one past [`IDLE_TIMEOUT`] or
//!   [`MAX_LIFETIME`] is closed instead.
//! - A connection coming back is tested off the caller's path; one whose
//!   query was abandoned is dropped, and the server asked to cancel its query.
//! - Every query goes through [`SourceHealth::attend`], and a silence the
//!   heartbeat finds closes every connection the pool holds, lent or idle.

use std::collections::HashMap;
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU64, Ordering};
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

use super::TEST_WITHIN;
use super::connection::{Connection, Lending, Returned, expired, on_lend, on_return};
use super::error::SqlError;
use super::row::Bind;
use super::session::Session;
use super::url::ConnectSpec;
use crate::source_health::{CutOnSilence, Purpose, SourceHealth};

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

/// A pool of SQL connections to the source. Cheap to clone. Every query goes
/// through [`SourceHealth::attend`], and a silence cuts every connection it
/// holds.
#[derive(Debug, Clone)]
pub(crate) struct Pool {
    shared: Arc<Shared>,
}

#[derive(Debug)]
struct Shared {
    pool: managed::Pool<Manager>,
    health: SourceHealth,
    wait: Duration,
    /// Held for its `Drop`: the reaper stops with the pool.
    _reaper: Option<AbortOnDrop>,
}

/// How a pool is sized and what its connections set up.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PoolOptions {
    max_size: usize,
    wait: Duration,
    session: Session,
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
        }
    }

    /// A lend waits at most `within`.
    #[must_use]
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the capture's snapshot reads bound their lend once they move onto this layer"
        )
    )]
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
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the capture's admin pool connects eagerly once it moves onto this layer"
        )
    )]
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
            wait: options.wait,
            _reaper: reaper,
        });
        let holder: Weak<dyn CutOnSilence> = Arc::downgrade(&shared) as Weak<dyn CutOnSilence>;
        shared.health.cut_on_silence(holder);
        Ok(Self { shared })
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
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the document builder queries this way once it moves onto this layer"
        )
    )]
    pub(crate) async fn query(
        &self,
        purpose: Purpose,
        sql: &str,
        binds: &[Bind<'_>],
    ) -> Result<Vec<Row>, SqlError> {
        self.attend(purpose, async |lent| lent.query(sql, binds).await)
            .await
    }

    /// The first row of `sql`, the whole result read first.
    ///
    /// # Errors
    ///
    /// As [`query`](Self::query).
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the document builder queries this way once it moves onto this layer"
        )
    )]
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
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the capture's provisioning writes this way once it moves onto this layer"
        )
    )]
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
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the capture's provisioning writes this way once it moves onto this layer"
        )
    )]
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
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the capture's slot creation runs this way once it moves onto this layer"
        )
    )]
    pub(crate) async fn run<T>(
        &self,
        purpose: Purpose,
        work: impl for<'c> FnOnce(&'c mut Lent) -> BoxFuture<'c, Result<T, SqlError>> + Send,
    ) -> Result<T, SqlError> {
        let ran = async {
            let mut lent = self.lend().await?;
            work(&mut lent).await
        };
        self.shared.health.attend(purpose, ran).await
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
        self.shared.health.attend(purpose, ran).await
    }

    /// One connection, the whole lend bounded by the pool's wait: deadpool's
    /// own wait covers only the free slot, not the tests and the new
    /// connection after it. Time that ran out while a connection was being
    /// opened is `SqlError::ConnectTimedOut`, so a server that never answers
    /// is not reported as a full pool.
    pub(super) async fn lend(&self) -> Result<Lent, SqlError> {
        let started = Instant::now();
        let opening = Arc::new(OnceLock::new());
        let got = OPENING.scope(Arc::clone(&opening), self.shared.pool.get());
        match timeout(self.shared.wait, got).await {
            Err(_) => Err(match opening.get() {
                Some(since) => SqlError::ConnectTimedOut {
                    within: self
                        .shared
                        .wait
                        .saturating_sub(since.duration_since(started)),
                },
                None => SqlError::PoolTimedOut {
                    waited: self.shared.wait,
                },
            }),
            Ok(got) => got
                .map(Lent::new)
                .map_err(|error| from_pool(error, self.shared.wait)),
        }
    }

    #[cfg(test)]
    pub(super) fn status(&self) -> managed::Status {
        self.shared.pool.status()
    }
}

tokio::task_local! {
    /// When the lend running in this task began opening a connection: deadpool
    /// calls [`Manager::create`] inside the lend's own future.
    static OPENING: Arc<OnceLock<Instant>>;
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

impl CutOnSilence for Shared {
    fn cut(&self) {
        let removed = self.pool.retain(|_, _| false).removed;
        let idle = removed.len();
        for mut connection in removed {
            connection.cut();
        }
        let lent = self.pool.manager().sockets.cut_all();
        tracing::info!(lent, idle, "closed the source connections after a silence");
    }
}

/// A connection lent by the pool. Dropped, it goes back through the return
/// test.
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
        let Some(object) = self.object.take() else {
            return;
        };
        match on_return(&object.freshness()) {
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
}

impl managed::Manager for Manager {
    type Type = Connection;
    type Error = SqlError;

    async fn create(&self) -> Result<Connection, SqlError> {
        OPENING
            .try_with(|opening| {
                opening.get_or_init(Instant::now);
            })
            .unwrap_or_default();
        let mut connection = Connection::open(&self.spec, self.session).await?;
        if let Some(task) = connection.abort_handle() {
            connection.register(self.sockets.register(task));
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

/// The driving task of every connection a pool opened, so a silence can close
/// the lent ones.
#[derive(Debug, Default)]
struct Sockets {
    next: AtomicU64,
    tasks: Mutex<HashMap<u64, AbortHandle>>,
}

impl Sockets {
    fn register(self: &Arc<Self>, task: AbortHandle) -> Registration {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.lock().insert(id, task);
        Registration {
            sockets: Arc::clone(self),
            id,
        }
    }

    /// Abort every registered task; how many there were.
    fn cut_all(&self) -> usize {
        let tasks = std::mem::take(&mut *self.lock());
        for task in tasks.values() {
            task.abort();
        }
        tasks.len()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, AbortHandle>> {
        self.tasks.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A connection's entry in its pool's [`Sockets`], removed when it drops.
#[derive(Debug)]
pub(super) struct Registration {
    sockets: Arc<Sockets>,
    id: u64,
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
