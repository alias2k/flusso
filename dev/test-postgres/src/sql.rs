//! A plain client for what tests and benches do around flusso: DDL, seeds,
//! reading the catalog back, through a pool and the statement shapes tests
//! use. Not flusso's connection layer: no TLS, no keepalive, no statement
//! cache.
//!
//! Every session runs [`SESSION`] before it is handed out: `DateStyle`,
//! `TimeZone` and `extra_float_digits` as sqlx's client set them as startup
//! parameters, so a test that moves the database to another zone or style
//! and reads `::text` back through this client reads what it read before.
//! `SET`s, not startup `options`, as in flusso's own sessions.
//!
//! The URL is read by tokio-postgres's own parser, which reads no `PG*`
//! variable. Only a TCP host connects (a name, an IPv4 or a bracketed IPv6
//! address), and with no TLS: `sslmode=require` is refused before
//! connecting, `prefer` connects in plain text. A server must accept plain-text
//! connections from the tests and benches.
//!
//! # Owns
//!
//! - Opening one tokio-postgres session from a `postgres://` URL on TCP.
//! - [`Pool`]: the pool the tests were written against with sqlx. Ten
//!   sessions by default, one opened by [`Pool::connect`]; a session is tested
//!   with one round trip before each lend and replaced when that fails; a
//!   refused or starting server is connected to again with a doubling pause.
//!   A lend, its wait, its test and its connects, is bounded as a whole by
//!   [`PoolOptions::acquire_timeout`], and fails with [`Error::TimedOut`].
//! - The lend test is an empty simple query: one round trip like sqlx's lone
//!   `Sync`, but not the same message. It sets the session's
//!   `pg_stat_activity.query` to `''`, and behind PgBouncer it takes a server
//!   link for the round trip.
//! - A session goes back to the pool only once every statement sent on it
//!   returned, with the server's answer or its error. One with a statement
//!   dropped mid-way, a broken link, or a [`PoolTransaction`] dropped open is
//!   closed instead. A transaction a statement's own text opens
//!   (`raw_sql("BEGIN")`) is the caller's to end: the pool never sees it, as
//!   sqlx's never did.
//! - [`query`], [`query_scalar`], [`query_as`] and [`raw_sql`]: each
//!   parameter is declared with the type sqlx declared for its Rust type
//!   ([`Bind::TYPE`]), never inferred by the server; a statement is prepared,
//!   then run; `fetch_one` reads the first row and ignores the rest.
//!
//! # Not here
//!
//! - flusso's own connections: `source_postgres`'s `sql` layer.
//!
//! HAZARD: this module is one file. `review-ab-setup-client.py` lays this file
//! alone over a base that predates it and adds this crate's dependencies to
//! the base's manifest: a submodule would be missing there, and a dependency
//! only a submodule used would fail the base's build as unused.
//!
//! ```no_run
//! use test_postgres::sql::{self, PoolOptions};
//!
//! # async fn example() -> Result<(), sql::Error> {
//! let pool = PoolOptions::new()
//!     .max_connections(2)
//!     .connect("postgres://postgres:postgres@127.0.0.1:5432/postgres")
//!     .await?;
//! sql::query("INSERT INTO t (id, name) VALUES ($1, $2)")
//!     .bind(7_i32)
//!     .bind("seven")
//!     .execute(&pool)
//!     .await?;
//! let rows = sql::query_scalar::<i64>("SELECT count(*) FROM t")
//!     .fetch_one(&pool)
//!     .await?;
//! # let _ = rows;
//! # Ok(())
//! # }
//! ```
//!
//! One session, without a pool:
//!
//! ```no_run
//! use test_postgres::sql::{self, tokio_postgres::types::Type};
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
//! let client = sql::connect("postgres://postgres:postgres@127.0.0.1:5432/postgres").await?;
//! client.batch_execute("CREATE TABLE t (id int)").await?;
//! let rows = 3_i32;
//! client
//!     .execute_typed(
//!         "INSERT INTO t SELECT g FROM generate_series(1, $1) g",
//!         &[(&rows, Type::INT4)],
//!     )
//!     .await?;
//! # Ok(())
//! # }
//! ```

use std::future::Future;
use std::io;
use std::marker::PhantomData;
use std::ops::Deref;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use deadpool::managed::{self, Metrics, Object, PoolError, RecycleError, RecycleResult};
use tokio::net::TcpStream;
pub use tokio_postgres;
use tokio_postgres::config::{Host, SslMode};
use tokio_postgres::error::SqlState;
use tokio_postgres::types::{FromSqlOwned, ToSql, Type};
use tokio_postgres::{Client, Config, NoTls, Row};

/// What [`connect`] sets on every session, in one simple-protocol round trip.
pub const SESSION: &str =
    "SET DateStyle = 'ISO, MDY'; SET TimeZone = 'UTC'; SET extra_float_digits = 2";

/// The port a URL without one connects to.
const DEFAULT_PORT: u16 = 5432;

/// Opening a session failed.
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    /// tokio-postgres could not read the URL.
    #[error("reading the connection URL")]
    Url(#[source] tokio_postgres::Error),
    /// The URL names a Unix socket, or no host.
    #[error("the connection URL names no TCP host")]
    NotTcp,
    /// The URL asks for TLS, which this client doesn't speak.
    #[error(
        "the connection URL requires TLS (`sslmode=require`), which the test setup client \
         doesn't speak: point it at a server that accepts plain-text connections"
    )]
    TlsRequired,
    /// No socket to the host.
    #[error("connecting to {host} port {port}")]
    Socket {
        /// The host, as the URL names it.
        host: String,
        /// The port.
        port: u16,
        #[source]
        source: std::io::Error,
    },
    /// The server refused the startup: the user, the password, the database.
    #[error("starting the session")]
    Startup(#[source] tokio_postgres::Error),
    /// The server refused [`SESSION`].
    #[error("setting the session up")]
    Session(#[source] tokio_postgres::Error),
}

/// One session to `url`, its connection driven by a spawned task, with
/// [`SESSION`] set.
///
/// # Errors
///
/// A [`ConnectError`] naming the step that failed.
///
/// # Panics
///
/// Outside a Tokio runtime: the connection's task is spawned on it.
pub async fn connect(url: &str) -> Result<Client, ConnectError> {
    let config = Config::from_str(url).map_err(ConnectError::Url)?;
    if config.get_ssl_mode() == SslMode::Require {
        return Err(ConnectError::TlsRequired);
    }
    let (host, port) = tcp_address(&config)?;
    let stream = TcpStream::connect((host.as_str(), port))
        .await
        .map_err(|source| ConnectError::Socket {
            host: host.clone(),
            port,
            source,
        })?;
    let (client, connection) = config
        .connect_raw(stream, NoTls)
        .await
        .map_err(ConnectError::Startup)?;
    tokio::spawn(async move {
        if let Err(error) = connection.await {
            tracing::debug!(%error, "a setup session ended with an error");
        }
    });
    client
        .batch_execute(SESSION)
        .await
        .map_err(ConnectError::Session)?;
    Ok(client)
}

/// One round trip that runs no statement, as sqlx's pool made one on a
/// connection before lending it (`test_before_acquire`, on by default): an
/// empty simple query, where sqlx sent a lone `Sync`.
///
/// A bench or writer that measured or paced sqlx's pooled queries sends it
/// before each query, so its numbers stay comparable with runs on sqlx.
///
/// # Errors
///
/// The session's error when it is gone.
pub async fn ping(client: &Client) -> Result<(), tokio_postgres::Error> {
    client.batch_execute("").await
}

/// The host and port of the first host `config` names, which must be a TCP
/// one. An IPv6 host comes without its brackets.
fn tcp_address(config: &Config) -> Result<(String, u16), ConnectError> {
    let Some(Host::Tcp(host)) = config.get_hosts().first() else {
        return Err(ConnectError::NotTcp);
    };
    let port = config.get_ports().first().copied().unwrap_or(DEFAULT_PORT);
    Ok((host.clone(), port))
}

/// How many sessions a pool holds by default: sqlx's default, which these
/// tests were written against.
pub const DEFAULT_MAX_CONNECTIONS: usize = 10;

/// How long a lend may take by default, its wait, its test and its connects
/// together: sqlx's default `acquire_timeout`.
pub const DEFAULT_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(30);

/// The first pause before a refused connect is tried again, as sqlx paused.
const FIRST_RETRY_AFTER: Duration = Duration::from_millis(10);

/// A statement failed, or no session could be had.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A session could not be opened, and the failure is not one that is
    /// tried again.
    #[error("opening a session")]
    Connect(#[source] ConnectError),
    /// No session within the pool's acquire timeout: every one stayed in use,
    /// a lend test or a connect got no answer, or the server kept refusing.
    #[error("no session within {0:?}")]
    TimedOut(Duration),
    /// The pool was closed.
    #[error("the pool is closed")]
    Closed,
    /// The server refused the statement, or the session ended under it.
    #[error("running a statement")]
    Statement(#[source] tokio_postgres::Error),
    /// `fetch_one` got no row.
    #[error("the statement returned no row")]
    NoRow,
}

impl Error {
    /// The server's SQLSTATE, when the server answered with an error.
    pub fn code(&self) -> Option<&SqlState> {
        match self {
            Self::Statement(error)
            | Self::Connect(ConnectError::Startup(error) | ConnectError::Session(error)) => {
                error.code()
            }
            _ => None,
        }
    }
}

/// How a [`Pool`] is sized and how long a lend may take.
#[derive(Debug, Clone)]
pub struct PoolOptions {
    max_connections: usize,
    acquire_timeout: Duration,
}

impl Default for PoolOptions {
    fn default() -> Self {
        Self {
            max_connections: DEFAULT_MAX_CONNECTIONS,
            acquire_timeout: DEFAULT_ACQUIRE_TIMEOUT,
        }
    }
}

impl PoolOptions {
    /// [`DEFAULT_MAX_CONNECTIONS`] sessions, a lend bounded by
    /// [`DEFAULT_ACQUIRE_TIMEOUT`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// At most `max` sessions open at once.
    #[must_use]
    pub fn max_connections(self, max: usize) -> Self {
        Self {
            max_connections: max,
            ..self
        }
    }

    /// A lend, its wait for a free session, its test and its connects, takes
    /// at most `within`.
    #[must_use]
    pub fn acquire_timeout(self, within: Duration) -> Self {
        Self {
            acquire_timeout: within,
            ..self
        }
    }

    /// A pool on `url` with one session open, so a bad URL, a refused login
    /// or an unreachable server fails here.
    ///
    /// # Errors
    ///
    /// [`Error::Connect`] when the first session is refused,
    /// [`Error::TimedOut`] when the server keeps refusing or never answers.
    ///
    /// # Panics
    ///
    /// Outside a Tokio runtime.
    pub async fn connect(self, url: &str) -> Result<Pool, Error> {
        let manager = Manager {
            url: url.to_owned(),
            retry_cap: self.acquire_timeout / 5,
        };
        #[expect(
            clippy::expect_used,
            reason = "a builder given a runtime and no hooks cannot fail"
        )]
        let sessions = managed::Pool::builder(manager)
            .max_size(self.max_connections)
            .wait_timeout(Some(self.acquire_timeout))
            .runtime(deadpool::Runtime::Tokio1)
            .build()
            .expect("the pool builds");
        let pool = Pool {
            sessions,
            acquire_timeout: self.acquire_timeout,
        };
        drop(pool.lease().await?);
        Ok(pool)
    }
}

/// A pool of setup sessions. Cheap to clone: every clone shares the sessions.
#[derive(Debug, Clone)]
pub struct Pool {
    sessions: managed::Pool<Manager>,
    acquire_timeout: Duration,
}

impl Pool {
    /// A pool on `url` with the default options, one session open.
    ///
    /// # Errors
    ///
    /// As [`PoolOptions::connect`].
    pub async fn connect(url: &str) -> Result<Self, Error> {
        PoolOptions::new().connect(url).await
    }

    /// One session, held until the [`Lease`] drops.
    ///
    /// # Errors
    ///
    /// [`Error::TimedOut`] when no session is free, tested or opened within
    /// the acquire timeout, [`Error::Connect`] when a new session is refused,
    /// [`Error::Closed`] once the pool is closed.
    pub async fn lease(&self) -> Result<Lease, Error> {
        let within = self.acquire_timeout;
        let session = match tokio::time::timeout(within, self.sessions.get()).await {
            Err(_) => return Err(Error::TimedOut(within)),
            Ok(Ok(session)) => session,
            Ok(Err(error)) => return Err(from_pool(error, within)),
        };
        Ok(Lease {
            session: Some(session),
            in_flight: AtomicUsize::new(0),
            unknown: AtomicBool::new(false),
        })
    }

    /// A transaction on one session, open until committed or rolled back.
    ///
    /// # Errors
    ///
    /// As [`lease`](Self::lease), and [`Error::Statement`] when `BEGIN` fails.
    pub async fn begin(&self) -> Result<PoolTransaction, Error> {
        let transaction = PoolTransaction {
            lease: self.lease().await?,
            open: true,
        };
        raw_sql("BEGIN").execute(&transaction.lease).await?;
        Ok(transaction)
    }

    /// No further lends; idle sessions are closed, lent ones as they return.
    pub fn close(&self) {
        self.sessions.close();
    }
}

/// One session lent by a [`Pool`]. Dropping it returns the session, unless a
/// statement on it was dropped before it returned or its state is unknown:
/// that session is closed.
#[derive(Debug)]
pub struct Lease {
    /// `None` only once detached or dropped.
    session: Option<Object<Manager>>,
    /// The statements sent on the session that have not returned. A dropped
    /// statement never returns, so [`Drop`] sees it here.
    in_flight: AtomicUsize,
    /// Set for good once the session's state is unknown: a statement failed
    /// on the link rather than on the server, or a transaction was dropped
    /// open.
    unknown: AtomicBool,
}

impl Lease {
    /// The session, out of the pool for good: the pool may open another in
    /// its place. Dropping the [`Client`] ends the session.
    pub fn detach(mut self) -> Client {
        Object::take(self.object())
    }

    #[expect(
        clippy::expect_used,
        reason = "the session is taken only by `detach` and `drop`, which consume the lease"
    )]
    fn object(&mut self) -> Object<Manager> {
        self.session.take().expect("the lease holds its session")
    }

    fn start(&self) {
        self.in_flight.fetch_add(1, Ordering::AcqRel);
    }

    /// One statement returned with `result`. An error the server did not
    /// answer leaves the session's state unknown.
    fn settle<T>(&self, result: &Result<T, tokio_postgres::Error>) {
        let unanswered = match result {
            Ok(_) => false,
            Err(error) => error.as_db_error().is_none(),
        };
        if unanswered {
            self.forget_state();
        }
        self.in_flight.fetch_sub(1, Ordering::AcqRel);
    }

    fn forget_state(&self) {
        self.unknown.store(true, Ordering::Release);
    }

    fn reusable(&self) -> bool {
        self.in_flight.load(Ordering::Acquire) == 0 && !self.unknown.load(Ordering::Acquire)
    }
}

impl Deref for Lease {
    type Target = Client;

    #[expect(
        clippy::expect_used,
        reason = "the session is taken only by `detach` and `drop`, which consume the lease"
    )]
    fn deref(&self) -> &Client {
        self.session.as_ref().expect("the lease holds its session")
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        if !self.reusable() {
            drop(Object::take(session));
        }
    }
}

/// A transaction on one leased session. Dropped while open, its session is
/// closed, which rolls the transaction back and releases its locks (sqlx
/// queued a `ROLLBACK` and kept the session).
#[derive(Debug)]
pub struct PoolTransaction {
    lease: Lease,
    open: bool,
}

impl PoolTransaction {
    /// `COMMIT`, then the session goes back to the pool.
    ///
    /// # Errors
    ///
    /// [`Error::Statement`] when the commit fails; the session is closed.
    pub async fn commit(mut self) -> Result<(), Error> {
        raw_sql("COMMIT").execute(&self.lease).await?;
        self.open = false;
        Ok(())
    }

    /// `ROLLBACK`, then the session goes back to the pool.
    ///
    /// # Errors
    ///
    /// [`Error::Statement`] when the rollback fails; the session is closed.
    pub async fn rollback(mut self) -> Result<(), Error> {
        raw_sql("ROLLBACK").execute(&self.lease).await?;
        self.open = false;
        Ok(())
    }
}

impl Drop for PoolTransaction {
    fn drop(&mut self) {
        if self.open {
            self.lease.forget_state();
        }
    }
}

fn from_pool(error: PoolError<ConnectError>, within: Duration) -> Error {
    match error {
        PoolError::Timeout(_) => Error::TimedOut(within),
        PoolError::Backend(error) => Error::Connect(error),
        PoolError::Closed => Error::Closed,
        PoolError::NoRuntimeSpecified | PoolError::PostCreateHook(_) => {
            unreachable!("the pool is built with a runtime and no hooks")
        }
    }
}

/// Opens sessions for a [`Pool`] and tests them before each lend.
#[derive(Debug)]
struct Manager {
    url: String,
    /// The longest pause between two connects: a fifth of the acquire
    /// timeout, as sqlx capped it at a fifth of the time left.
    retry_cap: Duration,
}

impl managed::Manager for Manager {
    type Type = Client;
    type Error = ConnectError;

    async fn create(&self) -> Result<Client, ConnectError> {
        retry_transient(|| connect(&self.url), self.retry_cap).await
    }

    async fn recycle(&self, client: &mut Client, _: &Metrics) -> RecycleResult<ConnectError> {
        if client.is_closed() {
            return Err(RecycleError::message("the session is closed"));
        }
        // deadpool drops a recycle error and opens another session.
        ping(client)
            .await
            .map_err(|_| RecycleError::message("the lend test failed"))
    }
}

/// `attempt` until it succeeds or fails in a way that is not [`transient`],
/// pausing 10 ms, then twice as long each time up to `cap`. It never gives up
/// on a transient failure: the lend's timeout ends it, as sqlx's did.
async fn retry_transient<T, F, Fut>(mut attempt: F, cap: Duration) -> Result<T, ConnectError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, ConnectError>>,
{
    let mut pause = FIRST_RETRY_AFTER.min(cap);
    loop {
        let error = match attempt().await {
            Ok(session) => return Ok(session),
            Err(error) => error,
        };
        if !transient(&error) {
            return Err(error);
        }
        tracing::debug!(%error, ?pause, "the server refused a setup session; trying again");
        tokio::time::sleep(pause).await;
        pause = (pause * 2).min(cap);
    }
}

/// Whether sqlx tried this failure again: a refused socket, `53300` too many
/// connections, `57P03` a server starting up.
fn transient(error: &ConnectError) -> bool {
    match error {
        ConnectError::Socket { source, .. } => source.kind() == io::ErrorKind::ConnectionRefused,
        ConnectError::Startup(error) | ConnectError::Session(error) => {
            error.code().is_some_and(|code| {
                *code == SqlState::TOO_MANY_CONNECTIONS || *code == SqlState::CANNOT_CONNECT_NOW
            })
        }
        ConnectError::Url(_) | ConnectError::NotTcp | ConnectError::TlsRequired => false,
    }
}

/// What a statement runs on: a [`Pool`] (one session for the statement), a
/// [`Lease`], a [`PoolTransaction`] or a detached [`Client`].
///
/// Sealed: its method is in a private module, so only these types run
/// statements.
pub trait Executor: sealed::Session {}

impl Executor for Pool {}
impl Executor for Lease {}
impl Executor for PoolTransaction {}
impl Executor for Client {}
impl<T: Executor + ?Sized> Executor for &T {}

mod sealed {
    use std::future::Future;

    /// Where a statement gets its session.
    pub trait Session: Sync {
        fn session(&self) -> impl Future<Output = Result<On<'_>, super::Error>> + Send;
    }

    /// The session a statement runs on.
    #[derive(Debug)]
    pub enum On<'a> {
        /// Lent for this statement alone.
        Leased(super::Lease),
        /// A lease the caller holds.
        Borrowed(&'a super::Lease),
        /// A detached session, never returned to a pool.
        Client(&'a tokio_postgres::Client),
    }
}

use sealed::On;

impl sealed::Session for Pool {
    async fn session(&self) -> Result<On<'_>, Error> {
        Ok(On::Leased(self.lease().await?))
    }
}

impl sealed::Session for Lease {
    async fn session(&self) -> Result<On<'_>, Error> {
        Ok(On::Borrowed(self))
    }
}

impl sealed::Session for PoolTransaction {
    async fn session(&self) -> Result<On<'_>, Error> {
        Ok(On::Borrowed(&self.lease))
    }
}

impl sealed::Session for Client {
    async fn session(&self) -> Result<On<'_>, Error> {
        Ok(On::Client(self))
    }
}

impl<T: sealed::Session + ?Sized> sealed::Session for &T {
    fn session(&self) -> impl Future<Output = Result<On<'_>, Error>> + Send {
        (**self).session()
    }
}

impl On<'_> {
    fn client(&self) -> &Client {
        match self {
            Self::Leased(lease) => lease,
            Self::Borrowed(lease) => lease,
            Self::Client(client) => client,
        }
    }

    fn lease(&self) -> Option<&Lease> {
        match self {
            Self::Leased(lease) => Some(lease),
            Self::Borrowed(lease) => Some(lease),
            Self::Client(_) => None,
        }
    }

    /// Run `work` on the session, counted in flight on a lease until it
    /// returns.
    async fn run<T>(
        &self,
        work: impl Future<Output = Result<T, tokio_postgres::Error>>,
    ) -> Result<T, Error> {
        let lease = self.lease();
        if let Some(lease) = lease {
            lease.start();
        }
        let result = work.await;
        if let Some(lease) = lease {
            lease.settle(&result);
        }
        result.map_err(Error::Statement)
    }
}

/// A value a statement binds, declared as the type sqlx declared for it.
pub trait Bind: ToSql + Send + Sync {
    /// The parameter's declared type.
    const TYPE: Type;
}

macro_rules! bind_as {
    ($($rust:ty => $declared:ident),* $(,)?) => {
        $(impl Bind for $rust {
            const TYPE: Type = Type::$declared;
        })*
    };
}

bind_as!(
    bool => BOOL,
    i16 => INT2,
    i32 => INT4,
    i64 => INT8,
    f32 => FLOAT4,
    f64 => FLOAT8,
    &str => TEXT,
    String => TEXT,
    Box<str> => TEXT,
    Vec<u8> => BYTEA,
    &[u8] => BYTEA,
);

impl<T: Bind> Bind for &T {
    const TYPE: Type = T::TYPE;
}

impl<T: Bind> Bind for Option<T> {
    const TYPE: Type = T::TYPE;
}

/// A row read as a tuple of its columns, by position.
pub trait FromRow: Sized {
    /// The tuple `row` holds.
    ///
    /// # Errors
    ///
    /// A column missing, or of a type the tuple's member can't read.
    fn from_row(row: &Row) -> Result<Self, tokio_postgres::Error>;
}

macro_rules! tuple_from_row {
    ($($member:ident $at:tt),+) => {
        impl<$($member: FromSqlOwned),+> FromRow for ($($member,)+) {
            fn from_row(row: &Row) -> Result<Self, tokio_postgres::Error> {
                Ok(($(row.try_get::<_, $member>($at)?,)+))
            }
        }
    };
}

tuple_from_row!(A 0);
tuple_from_row!(A 0, B 1);
tuple_from_row!(A 0, B 1, C 2);
tuple_from_row!(A 0, B 1, C 2, D 3);
tuple_from_row!(A 0, B 1, C 2, D 3, E 4);
tuple_from_row!(A 0, B 1, C 2, D 3, E 4, F 5);

type Params<'q> = Vec<(Box<dyn ToSql + Send + Sync + 'q>, Type)>;

/// A statement and its parameters, read as rows.
#[derive(Debug)]
pub struct Query<'q> {
    sql: String,
    params: Params<'q>,
}

/// A statement whose first column is read as `T`.
#[derive(Debug)]
pub struct QueryScalar<'q, T> {
    query: Query<'q>,
    read: PhantomData<fn() -> T>,
}

/// A statement whose rows are read as the tuple `T`.
#[derive(Debug)]
pub struct QueryAs<'q, T> {
    query: Query<'q>,
    read: PhantomData<fn() -> T>,
}

/// Statements sent as one simple query, with no parameter.
#[derive(Debug)]
pub struct RawSql {
    sql: String,
}

/// A statement, prepared with its parameters' declared types, then run.
pub fn query<'q>(sql: impl Into<String>) -> Query<'q> {
    Query {
        sql: sql.into(),
        params: Vec::new(),
    }
}

/// A statement whose first column is read as `T`.
pub fn query_scalar<'q, T: FromSqlOwned>(sql: impl Into<String>) -> QueryScalar<'q, T> {
    QueryScalar {
        query: query(sql),
        read: PhantomData,
    }
}

/// A statement whose rows are read as the tuple `T`.
pub fn query_as<'q, T: FromRow>(sql: impl Into<String>) -> QueryAs<'q, T> {
    QueryAs {
        query: query(sql),
        read: PhantomData,
    }
}

/// Statements sent as one simple query: any number of them, in one implicit
/// transaction.
pub fn raw_sql(sql: impl Into<String>) -> RawSql {
    RawSql { sql: sql.into() }
}

impl<'q> Query<'q> {
    /// Bind the next parameter, declared as [`Bind::TYPE`].
    #[must_use]
    pub fn bind<B: Bind + 'q>(mut self, value: B) -> Self {
        self.params.push((Box::new(value), B::TYPE));
        self
    }

    /// Run it; the rows it affected.
    ///
    /// # Errors
    ///
    /// No session ([`Pool::lease`]), or [`Error::Statement`].
    pub async fn execute(self, on: &(impl Executor + ?Sized)) -> Result<u64, Error> {
        let on = on.session().await?;
        on.run(execute(on.client(), &self.sql, &self.params)).await
    }

    /// The first row; any further rows are ignored.
    ///
    /// # Errors
    ///
    /// As [`execute`](Self::execute), and [`Error::NoRow`] when there is none.
    pub async fn fetch_one(self, on: &(impl Executor + ?Sized)) -> Result<Row, Error> {
        self.fetch_optional(on).await?.ok_or(Error::NoRow)
    }

    /// The first row, if any; any further rows are ignored.
    ///
    /// # Errors
    ///
    /// As [`execute`](Self::execute).
    pub async fn fetch_optional(self, on: &(impl Executor + ?Sized)) -> Result<Option<Row>, Error> {
        Ok(self.fetch_all(on).await?.into_iter().next())
    }

    /// Every row.
    ///
    /// # Errors
    ///
    /// As [`execute`](Self::execute).
    pub async fn fetch_all(self, on: &(impl Executor + ?Sized)) -> Result<Vec<Row>, Error> {
        let on = on.session().await?;
        on.run(rows(on.client(), &self.sql, &self.params)).await
    }
}

impl<'q, T: FromSqlOwned> QueryScalar<'q, T> {
    /// Bind the next parameter, declared as [`Bind::TYPE`].
    #[must_use]
    pub fn bind<B: Bind + 'q>(self, value: B) -> Self {
        Self {
            query: self.query.bind(value),
            ..self
        }
    }

    /// The first row's first column.
    ///
    /// # Errors
    ///
    /// As [`Query::fetch_one`], and [`Error::Statement`] when the column
    /// can't be read as `T`.
    pub async fn fetch_one(self, on: &(impl Executor + ?Sized)) -> Result<T, Error> {
        scalar(&self.query.fetch_one(on).await?)
    }

    /// The first row's first column, if there is a row.
    ///
    /// # Errors
    ///
    /// As [`fetch_one`](Self::fetch_one), without [`Error::NoRow`].
    pub async fn fetch_optional(self, on: &(impl Executor + ?Sized)) -> Result<Option<T>, Error> {
        self.query
            .fetch_optional(on)
            .await?
            .as_ref()
            .map(scalar)
            .transpose()
    }

    /// Every row's first column.
    ///
    /// # Errors
    ///
    /// As [`fetch_one`](Self::fetch_one), without [`Error::NoRow`].
    pub async fn fetch_all(self, on: &(impl Executor + ?Sized)) -> Result<Vec<T>, Error> {
        self.query.fetch_all(on).await?.iter().map(scalar).collect()
    }
}

impl<'q, T: FromRow> QueryAs<'q, T> {
    /// Bind the next parameter, declared as [`Bind::TYPE`].
    #[must_use]
    pub fn bind<B: Bind + 'q>(self, value: B) -> Self {
        Self {
            query: self.query.bind(value),
            ..self
        }
    }

    /// The first row, as `T`.
    ///
    /// # Errors
    ///
    /// As [`Query::fetch_one`], and [`Error::Statement`] when the row can't be
    /// read as `T`.
    pub async fn fetch_one(self, on: &(impl Executor + ?Sized)) -> Result<T, Error> {
        tuple(&self.query.fetch_one(on).await?)
    }

    /// The first row as `T`, if there is one.
    ///
    /// # Errors
    ///
    /// As [`fetch_one`](Self::fetch_one), without [`Error::NoRow`].
    pub async fn fetch_optional(self, on: &(impl Executor + ?Sized)) -> Result<Option<T>, Error> {
        self.query
            .fetch_optional(on)
            .await?
            .as_ref()
            .map(tuple)
            .transpose()
    }

    /// Every row, as `T`.
    ///
    /// # Errors
    ///
    /// As [`fetch_one`](Self::fetch_one), without [`Error::NoRow`].
    pub async fn fetch_all(self, on: &(impl Executor + ?Sized)) -> Result<Vec<T>, Error> {
        self.query.fetch_all(on).await?.iter().map(tuple).collect()
    }
}

impl RawSql {
    /// Send it as one simple query.
    ///
    /// # Errors
    ///
    /// No session ([`Pool::lease`]), or [`Error::Statement`].
    pub async fn execute(self, on: &(impl Executor + ?Sized)) -> Result<(), Error> {
        let on = on.session().await?;
        on.run(on.client().batch_execute(&self.sql)).await
    }
}

fn scalar<T: FromSqlOwned>(row: &Row) -> Result<T, Error> {
    row.try_get(0).map_err(Error::Statement)
}

fn tuple<T: FromRow>(row: &Row) -> Result<T, Error> {
    T::from_row(row).map_err(Error::Statement)
}

/// `sql` prepared with its parameters' declared types, then run: a result
/// column of a type tokio-postgres doesn't know is looked up while preparing,
/// before any row is queued.
async fn rows(
    client: &Client,
    sql: &str,
    params: &Params<'_>,
) -> Result<Vec<Row>, tokio_postgres::Error> {
    let types: Vec<Type> = params.iter().map(|(_, ty)| ty.clone()).collect();
    let statement = client.prepare_typed(sql, &types).await?;
    client.query(&statement, &values(params)).await
}

async fn execute(
    client: &Client,
    sql: &str,
    params: &Params<'_>,
) -> Result<u64, tokio_postgres::Error> {
    let types: Vec<Type> = params.iter().map(|(_, ty)| ty.clone()).collect();
    let statement = client.prepare_typed(sql, &types).await?;
    client.execute(&statement, &values(params)).await
}

fn values<'a>(params: &'a Params<'_>) -> Vec<&'a (dyn ToSql + Sync)> {
    params
        .iter()
        .map(|(value, _)| value.as_ref() as &(dyn ToSql + Sync))
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;
