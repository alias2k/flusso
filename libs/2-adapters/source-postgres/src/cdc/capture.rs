use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use crate::source_health::{Purpose, SourceHealth};
use crate::sql::{self, PoolOptions, Session};
use crate::sql_pool::SqlPool;
use async_trait::async_trait;
use futures::stream::BoxStream;
use pgwire_replication::{Lsn, ReplicationClient, ReplicationConfig};
use source::cdc::{
    AdvanceListener, ChangeCapture, Continuity, Landed, LiveChange, SlowQuery, SourcePosition,
};
use source::{
    CaptureProvisioning, CoverageReport, PreImageColumns, PreImageReport, QualifiedTable, Result,
    SourceError,
};
use sqlx::Row;
use tokio::sync::OnceCell;

use super::ack::{Listeners, Positions};
use super::attentive::{Attentive, SILENT_AFTER, SlotWalsender, ping_setting};
use super::hold_clock::HoldClock;
use super::visibility::{PgVisibility, refuse_standby};
use super::{publication, replica_identity, stream};
use crate::ColumnTypes;

/// How often the replication client reports a raised position to the server.
/// Together with `confirm` handing the position over at once, the slot
/// releases WAL within about this long after the last sink flush.
const STATUS_INTERVAL: Duration = Duration::from_secs(1);

/// How long the client hears nothing before it reports an unmoved position.
/// Above half of `attentive::SILENT_AFTER`, because a report puts off the
/// server's ping, which an idle connection lives on. Below all of it, because
/// a server that decodes or sends one change for longer than that hears from
/// flusso only through these reports, and would end the connection.
const IDLE_REPORT: Duration = Duration::from_secs(20);

/// How long opening the stream may take, from connecting to streaming: as long
/// as an open stream may be silent.
const OPEN_WITHIN: Duration = SILENT_AFTER;

/// The replication connection's `application_name`, shown in
/// `pg_stat_replication` and `pg_stat_activity`, unless the caller set one.
const APPLICATION_NAME: &str = "flusso";

/// How many changes the stream reads ahead while a transaction is held, unless
/// the caller set it: sixteen of the engine's default batches.
const READ_AHEAD: usize = 256 * 16;

const READING_THE_SLOT: Purpose = Purpose::Other("reading the replication slot");

/// Postgres change capture over logical replication (pgoutput).
///
/// Exposes the three [`ChangeCapture`] capabilities the engine orchestrates:
///
/// - [`continuity`](ChangeCapture::continuity) reports, read-only, whether the
///   replication slot exists. The slot *is* the resume point: a missing slot will
///   be created at the current WAL position and knows nothing of earlier
///   changes, so this reports [`Continuity::Fresh`] and the engine rebuilds
///   every index the sink still calls seeded. [`prepare`](ChangeCapture::prepare)
///   then creates the slot — after that reconciliation and before any
///   backfill, so every write a backfill's pages don't see reaches the stream.
/// - [`live`](ChangeCapture::live) connects to the replication slot and streams
///   committed row changes as thin, positioned [`ChangeEvent`](source::cdc::ChangeEvent)s. Resume is the
///   slot's: its `confirmed_flush_lsn` is the durable cursor on the server,
///   advanced as far as [`confirm`](ChangeCapture::confirm) has been called.
///
/// The backfill reads no change: it pages each index's root keys through the
/// document builder (`PgDocumentBuilder`'s `keys`), on the builder's pool.
///
/// A change is yielded only once its transaction is visible to a new snapshot
/// (issue #343, ADR 0010): the stream holds a committed transaction, and every
/// one after it, until then. [`readable_wait`](ChangeCapture::readable_wait)
/// reports how long it has held one.
///
/// # Prerequisites
///
/// The server must have `wal_level = logical`. The replication **slot** is
/// created automatically by [`prepare`](ChangeCapture::prepare) (before the first
/// backfill) if it does not exist yet, and the
/// **publication** is created/extended (also by `prepare`, before the slot) to
/// cover every table any index reads —
/// see [`CaptureProvisioning`] — when the role is privileged enough and
/// management is not opted out; otherwise flusso warns with the SQL to run.
#[derive(Debug, Clone)]
pub struct WalChangeCapture {
    config: ReplicationConfig,
    /// Ordinary SQL connection URL, for the admin pool and the visibility
    /// reads.
    connection_url: String,
    /// A small, lazily-opened SQL pool shared by the slot check and the
    /// out-of-band [`lag`](Self::lag) polling, so periodic status probes reuse
    /// connections instead of opening and tearing one down each time. Shared
    /// across clones (an `Arc`), opened on first use.
    admin_pool: Arc<OnceCell<SqlPool>>,
    /// Every table the enabled indexes read — the set the publication must
    /// cover. Empty unless set via [`with_publication_management`](Self::with_publication_management).
    required_tables: BTreeSet<QualifiedTable>,
    /// Whether to auto-create/extend the publication in [`prepare`](ChangeCapture::prepare), before the slot.
    /// When false, a coverage gap is only reported, never provisioned.
    manage_publication: bool,
    /// Every table whose whole old row the pre-image should carry, with the
    /// link columns resolution can't do without. Ensured by
    /// [`prepare`](ChangeCapture::prepare); set via
    /// [`with_pre_image_management`](Self::with_pre_image_management).
    pre_image_columns: PreImageColumns,
    /// Whether [`prepare`](ChangeCapture::prepare) sets `REPLICA IDENTITY FULL`
    /// on the tables that aren't. When false, a gap is only reported.
    manage_replica_identity: bool,
    /// The position bookkeeping of the open live stream, so `confirm` can reach
    /// it. Replaced each time `live` opens a stream; `None` before the first.
    positions: Arc<Mutex<Option<Arc<Positions>>>>,
    /// Who to wake when a stream's horizon moves; handed to every stream
    /// `live` opens.
    listeners: Arc<Listeners>,
    /// Set by [`prepare`](ChangeCapture::prepare) once it has ensured coverage,
    /// taken by the next [`live`](ChangeCapture::live) so it doesn't repeat it.
    coverage_ensured: Arc<AtomicBool>,
    /// Every call of `live`, counted first (O29's fail-safe).
    streams_opened: Arc<AtomicU64>,
    /// How many changes a stream reads ahead while a transaction is held; set
    /// via [`with_read_ahead`](Self::with_read_ahead).
    read_ahead: usize,
    /// Which transaction the stream holds and since when; outlives a stream.
    hold_clock: HoldClock,
    /// The snapshot reads' own connection, opened on first use: a read never
    /// queues behind a catalog lookup or a lag probe on the admin pool.
    visibility_pool: Arc<OnceCell<SqlPool>>,
    /// The walsender check's own connection, opened only once a stream has
    /// been quiet long enough to be asked about.
    walsender_pool: Arc<OnceCell<sql::Pool>>,
    /// The document builder's column types, dropped per table as each
    /// stream reads its `Relation`; set via
    /// [`with_column_types`](Self::with_column_types).
    column_types: Option<ColumnTypes>,
    /// Whether the source's connections answer, and which query is slow;
    /// shared with the document builder via
    /// [`with_source_health`](Self::with_source_health).
    health: SourceHealth,
    /// The gaps the caller already reported, which
    /// [`prepare`](ChangeCapture::prepare) logs at `debug` instead of
    /// warning again; set via [`with_reported_gaps`](Self::with_reported_gaps).
    reported: ReportedGaps,
}

/// The capture gaps a caller reported before [`prepare`](ChangeCapture::prepare)
/// (the CLI does at start): `prepare` won't fix them either, so it doesn't
/// warn about them a second time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReportedGaps {
    /// The tables whose publication gap was reported: missing from it, or
    /// streamed under their partitions' names.
    pub publication: BTreeSet<QualifiedTable>,
    /// The tables whose replica identity gap was reported.
    pub replica_identity: BTreeSet<QualifiedTable>,
}

impl ReportedGaps {
    /// Whether every table `report` finds not covered was reported.
    pub fn covers_publication(&self, report: &CoverageReport) -> bool {
        report
            .missing
            .iter()
            .chain(&report.misrouted)
            .all(|table| self.publication.contains(table))
    }

    /// Whether `table`'s replica identity gap was reported.
    pub fn covers_replica_identity(&self, table: &QualifiedTable) -> bool {
        self.replica_identity.contains(table)
    }
}

impl WalChangeCapture {
    /// Create a capture from a `pgwire-replication` configuration and the
    /// ordinary SQL connection URL the snapshot reads through (the same URL the
    /// document builder connects with).
    ///
    /// Leave `config.start_lsn` at [`Lsn::ZERO`](pgwire_replication::Lsn::ZERO)
    /// to resume from the slot's `confirmed_flush_lsn` — the usual choice.
    /// A non-zero `start_lsn` is taken as already confirmed by every sink.
    /// The client reports a raised position to the server within a second, and
    /// answers the pings the server sends on a quiet connection; a server
    /// silent for longer than two of them ends the stream with an error.
    ///
    /// `config.publication` names one publication: the one
    /// [`CaptureProvisioning`] inspects and provisions. Without an
    /// `application_name`, the connection reports itself as `flusso`. Before
    /// streaming, the session sets the `DateStyle`, `TimeZone`, `bytea_output`
    /// and `extra_float_digits` the decoder parses, whatever the database or
    /// role sets; a server or pooler that refuses one stops the start.
    pub fn new(config: ReplicationConfig, connection_url: impl Into<String>) -> Self {
        let named = config.application_name.is_some();
        let config = config
            .with_status_interval(STATUS_INTERVAL)
            .with_wakeup_interval(IDLE_REPORT);
        Self {
            config: if named {
                config
            } else {
                config.with_application_name(APPLICATION_NAME)
            },
            connection_url: connection_url.into(),
            admin_pool: Arc::new(OnceCell::new()),
            required_tables: BTreeSet::new(),
            manage_publication: false,
            pre_image_columns: PreImageColumns::new(),
            manage_replica_identity: false,
            positions: Arc::new(Mutex::new(None)),
            listeners: Arc::new(Listeners::default()),
            coverage_ensured: Arc::new(AtomicBool::new(false)),
            streams_opened: Arc::new(AtomicU64::new(0)),
            read_ahead: READ_AHEAD,
            hold_clock: HoldClock::default(),
            visibility_pool: Arc::new(OnceCell::new()),
            walsender_pool: Arc::new(OnceCell::new()),
            column_types: None,
            health: SourceHealth::default(),
            reported: ReportedGaps::default(),
        }
    }

    /// Say which gaps the caller already reported (with their SQL): `prepare`
    /// logs those at `debug`. One it finds and couldn't foresee (a table it
    /// was allowed to set and couldn't) is still a warning.
    pub fn with_reported_gaps(mut self, reported: ReportedGaps) -> Self {
        self.reported = reported;
        self
    }

    /// How many changes a stream reads ahead while it holds a transaction that
    /// is not visible yet: typically sixteen batches (`max_changes × 16`).
    /// Reading ahead lets one snapshot query cover every transaction read so
    /// far; the bound keeps a long hold from buffering without limit.
    pub fn with_read_ahead(mut self, changes: usize) -> Self {
        self.read_ahead = changes.max(1);
        self
    }

    /// Refuse a server flusso cannot read from safely: a standby (the check
    /// and every read must reach the primary the stream reads, issue #343), or
    /// one whose `synchronous_standby_names` lists flusso's `application_name`
    /// (every commit would wait on flusso while flusso waits for the commit to
    /// become visible). Run before anything writes, and again by every
    /// [`live`](ChangeCapture::live).
    pub async fn check_server(&self) -> Result<()> {
        let (in_recovery, names): (bool, String) = self
            .admin_pool()
            .await?
            .run(Purpose::Other("checking the source server"), |pool| {
                sqlx::query_as(
                    "SELECT pg_is_in_recovery(), current_setting('synchronous_standby_names')",
                )
                .fetch_one(pool)
            })
            .await
            .map_err(|e| SourceError::Query(format!("checking the source server: {e}")))?;
        self.judge_server(in_recovery, &names)
    }

    fn judge_server(&self, in_recovery: bool, names: &str) -> Result<()> {
        let judged = Self::judged(in_recovery, names, self.application_name());
        if judged.is_err() {
            self.hold_clock.clear();
        }
        judged
    }

    fn judged(in_recovery: bool, names: &str, application_name: &str) -> Result<()> {
        if in_recovery {
            return Err(SourceError::Setup(
                "the source is a standby (pg_is_in_recovery() is true): flusso must read the \
                 primary, where a transaction's visibility is decided. Point the connection URL \
                 at the primary directly, not through anything that routes reads to replicas"
                    .to_owned(),
            ));
        }
        if let Some(refusal) = refuse_standby(names, application_name) {
            return Err(refusal);
        }
        Ok(())
    }

    /// [`check_server`](Self::check_server) on the replication session itself,
    /// before it starts: the stream must read the same primary the checks do.
    async fn check_replication_session(&self, client: &mut ReplicationClient) -> Result<i32> {
        let rows = client
            .simple_query(
                "SELECT pg_is_in_recovery()::text, current_setting('synchronous_standby_names'), \
                 pg_backend_pid()::text",
            )
            .await
            .map_err(|e| {
                SourceError::Connection(format!("checking the replication session's server: {e}"))
            })?;
        let text = |column: usize| {
            rows.first()
                .and_then(|row| row.get(column))
                .and_then(Option::as_ref)
                .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
        };
        let in_recovery = text(0).as_deref() == Some("true");
        self.judge_server(in_recovery, &text(1).unwrap_or_default())?;
        text(2)
            .and_then(|pid| pid.parse().ok())
            .ok_or_else(|| SourceError::Connection("the replication session has no pid".to_owned()))
    }

    /// A replication session that streams: connected, set up, checked and
    /// started.
    async fn open_client(&self) -> Result<Attentive<ReplicationClient, SlotWalsender>> {
        let mut client = ReplicationClient::connect_gated(self.config.clone())
            .await
            .map_err(|e| SourceError::Connection(e.to_string()))?;
        for setting in crate::text_value::REPLICATION_SETTINGS {
            client.simple_query(setting).await.map_err(|e| {
                SourceError::Connection(format!(
                    "the replication session refused `{setting}`, which flusso needs to read \
                     keys from the WAL: {e}"
                ))
            })?;
        }
        let pings = ping_setting();
        client.simple_query(&pings).await.map_err(|e| {
            SourceError::Connection(format!(
                "the replication session refused `{pings}`, which flusso needs to notice a \
                 connection that died without closing: {e}"
            ))
        })?;
        let walsender = SlotWalsender {
            pool: self.walsender_pool().await?.clone(),
            slot: self.config.slot.clone(),
            pid: self.check_replication_session(&mut client).await?,
        };
        client
            .start()
            .await
            .map_err(|e| SourceError::Connection(e.to_string()))?;
        Ok(Attentive::new(client, walsender))
    }

    fn application_name(&self) -> &str {
        self.config
            .application_name
            .as_deref()
            .unwrap_or(APPLICATION_NAME)
    }

    /// Hand over the document builder's column types
    /// ([`PgDocumentBuilder::column_types`](crate::PgDocumentBuilder::column_types)).
    /// Postgres sends a table's `Relation` message before its first change in
    /// a stream and again after its definition changes; one that names another
    /// type than a cached column's drops that table's cached types, so a change
    /// after an `ALTER COLUMN … TYPE` is built from the column's new type.
    pub fn with_column_types(mut self, column_types: ColumnTypes) -> Self {
        self.column_types = Some(column_types);
        self
    }

    /// Share the document builder's connection health
    /// ([`PgDocumentBuilder::health`](crate::PgDocumentBuilder::health)): the
    /// heartbeat this capture runs then fails the builder's queries too once
    /// the connections go silent, and
    /// [`slow_query`](ChangeCapture::slow_query) covers them.
    pub fn with_source_health(mut self, health: SourceHealth) -> Self {
        self.health = health;
        self
    }

    /// Declare the tables the publication must cover and whether to provision
    /// the gap automatically on [`prepare`](ChangeCapture::prepare) (or
    /// [`live`](ChangeCapture::live), for a caller that skips it). `required` is typically
    /// [`SourceSpec::all_tables`](source::SourceSpec::all_tables); the
    /// composition root supplies it along with the `manage` opt-out.
    pub fn with_publication_management(
        mut self,
        required: BTreeSet<QualifiedTable>,
        manage: bool,
    ) -> Self {
        self.required_tables = required;
        self.manage_publication = manage;
        self
    }

    /// Declare the tables whose whole old row the pre-image should carry, with
    /// the link columns resolution needs from each — typically
    /// [`SourceSpec::pre_images`](source::SourceSpec::pre_images) — and whether
    /// to set `REPLICA IDENTITY FULL` on the ones that aren't.
    /// [`prepare`](ChangeCapture::prepare) sets it before the slot where the
    /// role may (warning where a link is still missing, one info line for the
    /// rest), and the stream warns once per table when a change arrives
    /// without its link.
    pub fn with_pre_image_management(mut self, columns: PreImageColumns, manage: bool) -> Self {
        self.pre_image_columns = columns;
        self.manage_replica_identity = manage;
        self
    }

    /// Ensure the declared pre-image columns. Advisory: a failure degrades
    /// reverse resolution, it doesn't stop capture, so it is logged.
    async fn ensure_pre_images(&self) {
        if self.pre_image_columns.is_empty() {
            return;
        }
        if let Err(error) = self
            .ensure_pre_image(&self.pre_image_columns, self.manage_replica_identity)
            .await
        {
            tracing::warn!(%error, "could not ensure replica identities");
        }
    }

    /// The snapshot reads' own pool of one connection, its acquire bounded by
    /// the read timeout.
    async fn visibility_pool(&self) -> Result<&SqlPool> {
        self.visibility_pool
            .get_or_try_init(|| async {
                let options = sqlx::postgres::PgPoolOptions::new()
                    .max_connections(1)
                    .acquire_timeout(stream::READ_TIMEOUT);
                SqlPool::connect_lazy(&self.connection_url, options, self.health.clone())
            })
            .await
    }

    /// The walsender check's pool of one connection, which opens it on the
    /// first check.
    async fn walsender_pool(&self) -> Result<&sql::Pool> {
        self.walsender_pool
            .get_or_try_init(|| async {
                sql::Pool::connect_lazy(
                    &self.connection_url,
                    PoolOptions::new(1, Session::Bare),
                    self.health.clone(),
                )
            })
            .await
    }

    /// The shared admin pool, opened on first call and reused thereafter. Kept
    /// deliberately small — it serves only the slot check, lag probes, and
    /// catalog introspection, not the change or snapshot paths.
    pub(super) async fn admin_pool(&self) -> Result<&SqlPool> {
        self.admin_pool
            .get_or_try_init(|| async {
                let options = sqlx::postgres::PgPoolOptions::new().max_connections(2);
                SqlPool::connect(&self.connection_url, options, self.health.clone()).await
            })
            .await
    }

    /// Whether the replication slot exists — read-only. If it does, its plugin
    /// is validated: a slot with the wrong plugin was created for a different
    /// consumer and must not be clobbered, so that is an error.
    async fn slot_continuity(&self) -> Result<Continuity> {
        let pool = self.admin_pool().await?;
        let row = pool
            .run(READING_THE_SLOT, |pool| {
                sqlx::query("SELECT plugin FROM pg_replication_slots WHERE slot_name = $1")
                    .bind(&self.config.slot)
                    .fetch_optional(pool)
            })
            .await
            .map_err(|e| SourceError::Query(e.to_string()))?;
        let Some(row) = row else {
            return Ok(Continuity::Fresh);
        };
        let plugin: String = row
            .try_get("plugin")
            .map_err(|e| SourceError::Query(e.to_string()))?;
        if plugin != "pgoutput" {
            return Err(SourceError::Connection(format!(
                "replication slot '{}' exists but uses plugin '{}', expected 'pgoutput'",
                self.config.slot, plugin,
            )));
        }
        Ok(Continuity::Resumed)
    }

    /// Refuses to open the stream while another connection reads the slot,
    /// naming that connection, since Postgres's own refusal names only a
    /// backend pid. Advisory: a failed lookup lets the stream open and fail
    /// with Postgres's message.
    async fn ensure_slot_free(&self) -> Result<()> {
        let pool = self.admin_pool().await?;
        let row = pool
            .run(READING_THE_SLOT, |pool| {
                sqlx::query(
                    "SELECT s.active_pid, a.application_name, host(a.client_addr) AS client_addr, \
                    a.client_port, \
                    to_char(a.backend_start AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS') \
                        AS backend_start \
             FROM pg_replication_slots s \
             LEFT JOIN pg_stat_activity a ON a.pid = s.active_pid \
             WHERE s.slot_name = $1 AND s.active",
                )
                .bind(&self.config.slot)
                .fetch_optional(pool)
            })
            .await;
        let Ok(Some(row)) = row else {
            return Ok(());
        };
        let holder = SlotHolder {
            backend_pid: row.try_get("active_pid").ok(),
            application_name: row.try_get("application_name").ok(),
            client_addr: row.try_get("client_addr").ok(),
            client_port: row.try_get("client_port").ok(),
            since: row.try_get("backend_start").ok(),
        };
        Err(SourceError::Connection(holder.refusal(&self.config.slot)))
    }

    /// Where the stream about to open starts: the configured start LSN, or the
    /// slot's `confirmed_flush_lsn` when resuming from the slot. Everything at
    /// or before it was confirmed by every sink, which is what lets a fence on
    /// an old position pass before the first keepalive arrives. Advisory: a
    /// failed lookup starts the bookkeeping at zero and the first event the
    /// stream reads corrects it.
    async fn stream_start_lsn(&self) -> u64 {
        if !self.config.start_lsn.is_zero() {
            return self.config.start_lsn.as_u64();
        }
        let confirmed = async {
            let pool = self.admin_pool().await?;
            let row = pool
                .run(READING_THE_SLOT, |pool| {
                    sqlx::query(
                        "SELECT confirmed_flush_lsn::text AS lsn FROM pg_replication_slots \
                 WHERE slot_name = $1",
                    )
                    .bind(&self.config.slot)
                    .fetch_optional(pool)
                })
                .await
                .map_err(|e| SourceError::Query(e.to_string()))?;
            let text: Option<String> = match row {
                Some(row) => row
                    .try_get("lsn")
                    .map_err(|e| SourceError::Query(e.to_string()))?,
                None => None,
            };
            Ok::<_, SourceError>(text.and_then(|text| Lsn::parse(&text).ok()))
        };
        match confirmed.await {
            Ok(Some(lsn)) => lsn.as_u64(),
            Ok(None) => 0,
            Err(error) => {
                tracing::warn!(%error, "could not read the slot's confirmed position");
                0
            }
        }
    }

    fn open_positions(&self) -> Option<Arc<Positions>> {
        self.positions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Ensure the replication slot exists, creating it if it does not. Runs
    /// over the shared admin pool so it can run before the replication
    /// connection is opened.
    async fn ensure_slot(&self) -> Result<()> {
        if self.slot_continuity().await? == Continuity::Resumed {
            tracing::debug!(slot = %self.config.slot, "replication slot already exists");
            return Ok(());
        }
        let pool = self.admin_pool().await?;
        pool.run(Purpose::Other("creating the replication slot"), |pool| {
            sqlx::query("SELECT pg_create_logical_replication_slot($1, 'pgoutput')")
                .bind(&self.config.slot)
                .execute(pool)
        })
        .await
        .map_err(|e| {
            SourceError::Connection(format!(
                "failed to create replication slot '{}': {e}",
                self.config.slot,
            ))
        })?;
        tracing::info!(slot = %self.config.slot, "created replication slot");
        Ok(())
    }
}

#[async_trait]
impl ChangeCapture for WalChangeCapture {
    #[tracing::instrument(name = "wal.continuity", skip_all, err)]
    async fn continuity(&self) -> Result<Continuity> {
        self.slot_continuity().await
    }

    #[tracing::instrument(name = "wal.prepare", skip_all, err)]
    async fn prepare(&self) -> Result<()> {
        self.check_server().await?;
        // Before the slot: a change logged after the slot exists but before the
        // ALTERs would decode with the old identity, or against the old
        // publication (a missing table, a partition's name), and be lost.
        self.ensure_pre_images().await;
        self.ensure_coverage(&self.required_tables, self.manage_publication)
            .await?;
        self.coverage_ensured.store(true, Ordering::SeqCst);
        self.ensure_slot().await
    }

    /// Opens the replication stream. The slot check and, unless `prepare` just
    /// did it, the coverage check are repeated here (both idempotent) so `live`
    /// stays correct for a caller that never ran
    /// [`prepare`](ChangeCapture::prepare).
    #[tracing::instrument(name = "wal.live", skip_all, err)]
    async fn live(&self) -> Result<BoxStream<'static, Result<LiveChange>>> {
        self.streams_opened.fetch_add(1, Ordering::SeqCst);
        if !self.coverage_ensured.swap(false, Ordering::SeqCst) {
            self.ensure_coverage(&self.required_tables, self.manage_publication)
                .await?;
        }
        self.ensure_slot().await?;
        self.check_server().await?;
        self.ensure_slot_free().await?;

        let catalog = self.admin_pool().await?.clone();
        let visibility_pool = self.visibility_pool().await?.clone();
        let client = tokio::time::timeout(OPEN_WITHIN, self.open_client())
            .await
            .unwrap_or_else(|_| {
                Err(SourceError::Connection(format!(
                    "the source stayed silent: opening the replication stream got no answer \
                     within {OPEN_WITHIN:?}"
                )))
            })?;

        let start_lsn = self.stream_start_lsn().await;
        let mut slot = self
            .positions
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let first_seq = slot.as_ref().map_or(0, |previous| previous.next_seq());
        let positions = Arc::new(Positions::new(
            start_lsn,
            first_seq,
            Arc::clone(&self.listeners),
        ));
        *slot = Some(Arc::clone(&positions));
        drop(slot);
        tracing::info!(start_lsn, "opened replication stream");
        let visibility = PgVisibility {
            pool: visibility_pool,
            application_name: self.application_name().to_owned(),
            slot: self.config.slot.clone(),
        };
        let read_tables = (!self.required_tables.is_empty()).then(|| {
            self.required_tables
                .iter()
                .map(|table| table.table.clone())
                .collect()
        });
        Ok(stream::build(
            client,
            catalog,
            visibility,
            stream::Settings {
                pre_image_links: self.pre_image_columns.clone(),
                read_tables,
                read_ahead: self.read_ahead,
                hold_clock: self.hold_clock.clone(),
            },
            positions,
            self.column_types.clone(),
        ))
    }

    /// The open stream reports the confirmed position, waits until the
    /// server was sent it, ends replication (CopyDone) and ends.
    fn close_live(&self) -> bool {
        match self.open_positions() {
            Some(positions) => {
                positions.request_close();
                true
            }
            None => false,
        }
    }

    fn readable_wait(&self) -> Option<Duration> {
        self.hold_clock.waited()
    }

    fn slow_query(&self) -> Option<SlowQuery> {
        self.health.slow_query()
    }

    fn streams_opened(&self) -> Option<u64> {
        Some(self.streams_opened.load(Ordering::SeqCst))
    }

    fn confirm(&self, landed: Landed) {
        if let Some(positions) = self.open_positions() {
            positions.confirm(landed);
        }
    }

    /// A position is a WAL LSN in Postgres's own text form (`0/16B3748`), what
    /// a fence marker (`pg_logical_emit_message`) or `pg_current_wal_lsn()`
    /// returns.
    fn parse_position(&self, text: &str) -> Result<SourcePosition> {
        Lsn::parse(text.trim())
            .map(|lsn| SourcePosition(lsn.as_u64()))
            .map_err(|error| {
                SourceError::Decode(format!("`{text}` is not a WAL position (an LSN): {error}"))
            })
    }

    fn format_position(&self, position: SourcePosition) -> String {
        Lsn::from_u64(position.0).to_pg_string()
    }

    fn reached(&self, landed: Landed) -> Option<SourcePosition> {
        let positions = self.open_positions()?;
        Some(SourcePosition(positions.reached(landed)))
    }

    fn on_advance(&self, listener: AdvanceListener) {
        self.listeners.add(listener);
    }

    /// Bytes between the slot's `confirmed_flush_lsn` and the server's current
    /// WAL LSN — how far behind the destination is. Returns `None` until the
    /// slot exists (it is created on the first [`live`](Self::live) connect).
    #[tracing::instrument(name = "wal.lag", skip_all, err)]
    async fn lag(&self) -> Result<Option<u64>> {
        let pool = self.admin_pool().await?;

        // `pg_wal_lsn_diff` yields a numeric byte distance; cast to bigint so it
        // decodes as an integer. A slot whose consumer is fully caught up reads
        // zero; a never-connected slot has no row, hence `Option`.
        let row = pool
            .run(Purpose::Other("measuring the replication lag"), |pool| {
                sqlx::query(
                    "SELECT pg_wal_lsn_diff(pg_current_wal_lsn(), confirmed_flush_lsn)::bigint \
                     AS lag FROM pg_replication_slots WHERE slot_name = $1",
                )
                .bind(&self.config.slot)
                .fetch_optional(pool)
            })
            .await
            .map_err(|e| SourceError::Query(e.to_string()))?;

        let lag = match row {
            Some(row) => {
                let bytes: i64 = row
                    .try_get("lag")
                    .map_err(|e| SourceError::Query(e.to_string()))?;
                // A negative diff (slot momentarily ahead of the read LSN) clamps
                // to zero — there is no meaningful "negative lag".
                Some(bytes.max(0) as u64)
            }
            None => None,
        };
        Ok(lag)
    }
}

#[async_trait]
impl CaptureProvisioning for WalChangeCapture {
    async fn inspect_coverage(
        &self,
        required: &BTreeSet<QualifiedTable>,
    ) -> Result<CoverageReport> {
        let pool = self.admin_pool().await?;
        publication::inspect_publication(pool, &self.config.publication.to_string(), required).await
    }

    #[tracing::instrument(name = "wal.ensure_coverage", skip_all, err)]
    async fn ensure_coverage(
        &self,
        required: &BTreeSet<QualifiedTable>,
        manage: bool,
    ) -> Result<CoverageReport> {
        let pool = self.admin_pool().await?;
        let report =
            publication::inspect_publication(pool, &self.config.publication.to_string(), required)
                .await?;

        if report.satisfied {
            tracing::debug!(
                publication = %self.config.publication,
                "publication covers every required table",
            );
            return Ok(report);
        }

        let join = |tables: &[QualifiedTable]| {
            tables
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        };
        let missing = join(&report.missing);
        let misrouted = join(&report.misrouted);

        if manage && report.manageable {
            publication::apply_publication(
                pool,
                &self.config.publication.to_string(),
                &report.missing,
                !report.misrouted.is_empty(),
            )
            .await?;
            tracing::info!(
                publication = %self.config.publication,
                tables = %missing,
                partitioned = %misrouted,
                "provisioned publication for missing tables and partitioned tables",
            );
        } else {
            let reason = if !manage {
                "automatic publication management is disabled".to_owned()
            } else {
                report.blockers.join("; ")
            };
            if self.reported.covers_publication(&report) {
                tracing::debug!(
                    publication = %self.config.publication,
                    missing = %missing,
                    partitioned = %misrouted,
                    "publication gap left as reported at start",
                );
            } else {
                tracing::warn!(
                    publication = %self.config.publication,
                    missing = %missing,
                    partitioned = %misrouted,
                    reason = %reason,
                    remediation = %report.remediation.join(" "),
                    "publication is missing tables, or streams partitioned tables under their \
                     partitions' names, and flusso will not fix it automatically; run the \
                     printed SQL (until then, changes to those tables are dropped)",
                );
            }
        }

        Ok(report)
    }

    async fn inspect_pre_image(&self, required: &PreImageColumns) -> Result<PreImageReport> {
        replica_identity::inspect(self.admin_pool().await?, required).await
    }

    #[tracing::instrument(name = "wal.ensure_pre_image", skip_all, err)]
    async fn ensure_pre_image(
        &self,
        required: &PreImageColumns,
        manage: bool,
    ) -> Result<PreImageReport> {
        let pool = self.admin_pool().await?;
        let report = replica_identity::inspect(pool, required).await?;
        let mut unset = Vec::new();
        let mut kept = Vec::new();
        for gap in report.gaps.iter().chain(&report.partial) {
            if let Some(reason) = &gap.kept {
                kept.push(format!("{} ({reason})", gap.table));
                continue;
            }
            let reason = if manage {
                let mut reasons = gap.blockers.clone();
                let links = required
                    .get(&gap.table)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                if let Err(error) = replica_identity::apply(pool, gap, links).await {
                    reasons.push(error.to_string());
                }
                if reasons.is_empty() {
                    tracing::info!(
                        table = %gap.table,
                        missing = %replica_identity::join_columns(&gap.missing),
                        missing_key = %replica_identity::join_columns(&gap.missing_key),
                        "set REPLICA IDENTITY FULL: deleted and re-parented rows reach their old \
                         parent's document, and an update that changes no column a document reads \
                         rebuilds nothing",
                    );
                    continue;
                }
                reasons.join("; ")
            } else {
                "automatic replica identity management is disabled".to_owned()
            };
            if gap.missing.is_empty() && gap.missing_key.is_empty() {
                unset.push((gap, reason));
                continue;
            }
            if self.reported.covers_replica_identity(&gap.table) {
                tracing::debug!(
                    table = %gap.table,
                    "replica identity gap left as reported at start",
                );
                continue;
            }
            if !gap.missing_key.is_empty() {
                replica_identity::warn_unkeyed(
                    &gap.table,
                    &gap.missing_key,
                    &reason,
                    &gap.remediation,
                );
            }
            if !gap.missing.is_empty() {
                replica_identity::warn_untraceable(
                    &gap.table,
                    &gap.missing,
                    &reason,
                    &gap.remediation,
                );
            }
        }
        if !kept.is_empty() {
            tracing::info!(
                tables = %kept.join("; "),
                "replica identity kept as is on these tables: its index already carries the \
                 primary key and every parent link, so flusso does not set it to FULL; an update there always rebuilds every \
                 document that reads the table",
            );
        }
        if !unset.is_empty() {
            let tables = unset
                .iter()
                .map(|(gap, reason)| format!("{} ({reason}): {}", gap.table, gap.remediation))
                .collect::<Vec<_>>()
                .join("; ");
            tracing::info!(
                %tables,
                "replica identity is not FULL on these tables, so an update there rebuilds every \
                 document that reads the table even when it changes no column a document reads; \
                 run the printed SQL to skip those",
            );
        }
        Ok(report)
    }
}

/// The connection reading a replication slot, as `pg_stat_activity` shows it.
/// A field is `None` where the role may not see it.
#[derive(Debug, Default)]
struct SlotHolder {
    backend_pid: Option<i32>,
    application_name: Option<String>,
    client_addr: Option<String>,
    client_port: Option<i32>,
    since: Option<String>,
}

impl SlotHolder {
    fn refusal(&self, slot: &str) -> String {
        let pid = self
            .backend_pid
            .map_or_else(|| "?".to_owned(), |pid| pid.to_string());
        let mut seen = Vec::new();
        if let Some(name) = self
            .application_name
            .as_deref()
            .filter(|name| !name.is_empty())
        {
            seen.push(format!("application_name \"{name}\""));
        }
        match (&self.client_addr, self.client_port) {
            (Some(addr), Some(port)) if port > 0 => seen.push(format!("from {addr}:{port}")),
            (Some(addr), _) => seen.push(format!("from {addr}")),
            (None, _) => {}
        }
        if let Some(since) = &self.since {
            seen.push(format!("connected since {since} UTC"));
        }
        let seen = if seen.is_empty() {
            String::new()
        } else {
            format!(" ({})", seen.join(", "))
        };
        format!(
            "replication slot \"{slot}\" is in use by Postgres backend {pid}{seen}: another \
             flusso, or another consumer, is reading it. Stop that process, or give this run its \
             own --slot; flusso retries until the slot is free. If the holder is gone for good, \
             `SELECT pg_terminate_backend({pid})` frees the slot"
        )
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn table(name: &str) -> QualifiedTable {
        QualifiedTable::new(
            kernel::DatabaseSchema::try_new("public").unwrap(),
            kernel::TableName::try_new(name).unwrap(),
        )
    }

    fn coverage(missing: &[&str], misrouted: &[&str]) -> CoverageReport {
        CoverageReport {
            satisfied: false,
            present: Vec::new(),
            missing: missing.iter().map(|name| table(name)).collect(),
            misrouted: misrouted.iter().map(|name| table(name)).collect(),
            manageable: false,
            blockers: Vec::new(),
            remediation: Vec::new(),
        }
    }

    /// `prepare` stays quiet only about gaps the start reported (review 3 of
    /// #486): a table missing from the publication later, after an ingest
    /// restart, still warns.
    #[test]
    fn a_publication_gap_the_start_did_not_report_still_warns() {
        let reported = ReportedGaps {
            publication: BTreeSet::from([table("a"), table("parts")]),
            replica_identity: BTreeSet::from([table("items")]),
        };
        assert!(reported.covers_publication(&coverage(&["a"], &["parts"])));
        assert!(reported.covers_publication(&coverage(&["a"], &[])));
        assert!(!reported.covers_publication(&coverage(&["a", "b"], &[])));
        assert!(!reported.covers_publication(&coverage(&[], &["b"])));
        assert!(!ReportedGaps::default().covers_publication(&coverage(&["a"], &[])));
        assert!(reported.covers_replica_identity(&table("items")));
        assert!(!reported.covers_replica_identity(&table("orders")));
    }

    fn config() -> ReplicationConfig {
        ReplicationConfig::new("localhost", "app", "pw", "db", "slot", "pub")
    }

    #[test]
    fn a_slot_in_use_names_the_connection_reading_it() {
        let holder = SlotHolder {
            backend_pid: Some(167),
            application_name: Some("flusso".to_owned()),
            client_addr: Some("172.17.0.1".to_owned()),
            client_port: Some(53422),
            since: Some("2026-11-16 16:49:50".to_owned()),
        };

        assert_eq!(
            holder.refusal("flusso"),
            "replication slot \"flusso\" is in use by Postgres backend 167 (application_name \
             \"flusso\", from 172.17.0.1:53422, connected since 2026-11-16 16:49:50 UTC): another \
             flusso, or another consumer, is reading it. Stop that process, or give this run its \
             own --slot; flusso retries until the slot is free. If the holder is gone for good, \
             `SELECT pg_terminate_backend(167)` frees the slot"
        );
    }

    #[test]
    fn a_holder_the_role_cannot_see_is_named_by_its_backend_alone() {
        let holder = SlotHolder {
            backend_pid: Some(42),
            ..SlotHolder::default()
        };

        assert!(
            holder
                .refusal("s")
                .starts_with("replication slot \"s\" is in use by Postgres backend 42: another"),
            "{}",
            holder.refusal("s")
        );
    }

    #[test]
    fn the_replication_connection_is_named_flusso_unless_the_caller_named_it() {
        let capture = WalChangeCapture::new(config(), "postgres://app@localhost/db");
        assert_eq!(capture.config.application_name.as_deref(), Some("flusso"));

        let named = config().with_application_name("search-sync");
        let capture = WalChangeCapture::new(named, "postgres://app@localhost/db");
        assert_eq!(
            capture.config.application_name.as_deref(),
            Some("search-sync")
        );
    }

    /// A standby is refused, whatever its standby names, and the message
    /// points at the primary.
    #[test]
    fn a_standby_is_refused() {
        let refusal = WalChangeCapture::judged(true, "", "flusso").unwrap_err();
        let text = refusal.to_string();
        assert!(text.contains("pg_is_in_recovery() is true"), "{text}");
        assert!(text.contains("at the primary directly"), "{text}");
        assert!(WalChangeCapture::judged(false, "other", "flusso").is_ok());
        assert!(WalChangeCapture::judged(false, "", "flusso").is_ok());
    }

    /// The standby names are matched against the connection's own name.
    #[test]
    fn a_server_naming_the_connection_is_refused() {
        assert!(WalChangeCapture::judged(false, "search-sync", "search-sync").is_err());
        assert!(WalChangeCapture::judged(false, "flusso", "search-sync").is_ok());
        assert!(WalChangeCapture::judged(false, "ANY 1 (*)", "search-sync").is_err());
    }

    /// Item 7: a refused server ends the hold the status reports; it would
    /// otherwise grow while every restart is refused.
    #[tokio::test]
    async fn a_refusal_clears_the_hold_clock() {
        let capture = WalChangeCapture::new(config(), "postgres://app@localhost/db");
        capture.hold_clock.holds_front(7);
        assert!(capture.readable_wait().is_some());
        assert!(capture.judge_server(false, "flusso").is_err());
        assert_eq!(capture.readable_wait(), None);
        capture.hold_clock.holds_front(7);
        assert!(capture.judge_server(false, "").is_ok());
        assert!(
            capture.readable_wait().is_some(),
            "an accepted server keeps it"
        );
    }
}
