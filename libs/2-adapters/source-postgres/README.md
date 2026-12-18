# flusso-source-postgres

The Postgres logical-replication **source** for flusso: capture row changes over the WAL, backfill existing rows on first seed, and build each index document from the schema's joins and aggregates.

## At a glance

| Trait (`source` port) | Role |
| --- | --- |
| `ChangeCapture` | streams thin per-row changes (table + primary key, plus the pre-image an update or delete logs) from a replication slot; stamps each position with the LSNs it stands for, so it confirms what every lane landed with no map; answers how far a sink has reached as an LSN, for fences |
| `DocumentBuilder` | resolves which documents a changed row affects, then assembles each one. Also implements `Catalog` (a column's SQL type + nullability, for index validation) |
| `CaptureProvisioning` | reports stream coverage + a privilege verdict for an index's tables, and provisions the gap (create/extend a publication, published via the partition root so a partitioned table's changes keep its own name) when allowed; does the same for replica identity: sets `REPLICA IDENTITY FULL` on every table an index reads, reporting a missing parent link apart from a table that only misses the rest of the old row |

**Configuration**: [`PostgresConfig`] is the `[source]` table with `type = "postgres"`,
declared once with `#[derive(AdapterConfig)]`: the connection (a URL, `{ env = "VAR" }`,
or a parts table), `manage_publication`, `slot`, `publication`, and the `ssl_*` keys.
[`PostgresConfig::resolve_connection_url`] applies the `SOURCE_POSTGRES_CONNECTION_URL`
override in the running environment.

**Re-exports** (so callers build a capture without depending on `pgwire-replication`
directly): `Lsn`, `ReplicationConfig`, `TlsConfig`.

**Connection helpers**: `replication_config` translates a connection URL + the
declared TLS settings ([`Tls`], from [`PostgresConfig::tls`]) into a
`ReplicationConfig` — merging the config keys over the URL's libpq `ssl*`
parameters (config wins; no mode anywhere means `prefer`) — and
`sql_connection_url` projects the same decision onto the URL handed to the SQL
connections, so the replication stream and the query connections share one TLS
mode and one set of files. Their trusted roots differ once a CA file is set: the
SQL connections trust the Mozilla roots plus that file, the replication stream
only that file.

**SQL connections** run on tokio-postgres, pooled by deadpool. flusso reads the
URL itself and no libpq environment variable or `~/.pgpass`, opens the socket
with TCP keepalive (and `TCP_USER_TIMEOUT` on Linux), so a connection a router
dropped fails within 30 s, and sets `DateStyle`, `TimeZone` and, for the
document builder, `extra_float_digits`, `bytea_output` and `jit` on every
connection but the heartbeat's, which sends only `SELECT 1`. The driver logs bound parameters (row values) at `debug`: a binary
embedding this crate adds [`QUIET_DRIVER_LOGS`] to its filter unless
`RUST_LOG` names `tokio_postgres` ([`names_the_driver`]). Server notices log
under [`NOTICE_TARGET`].

```rust
assert_eq!(source_postgres::QUIET_DRIVER_LOGS, "tokio_postgres=info");
assert!(!source_postgres::names_the_driver("debug"));
```

The URL keys, the connections each pool holds and the PgBouncer notes are in
the [Postgres source reference](https://alias2k.github.io/flusso/reference/source-postgres.html).

> 💡 **Did you know** — flusso only reads the WAL; it never polls your tables, so
> follow-mode load on Postgres stays flat regardless of table size.

> ⚠️ **Warning** — a connection a router dropped never errors on its own.
> [`WalChangeCapture`] listens for the server's pings on the replication stream,
> and a heartbeat (`SELECT 1` on a connection of its own) judges the SQL pools:
> when the source goes silent, every query running fails and is retried. Hand the
> capture the builder's [`SourceHealth`] ([`PgDocumentBuilder::health`],
> [`WalChangeCapture::with_source_health`]) so one heartbeat judges the pools of
> both. A query that is only slow is never cut: `ChangeCapture::slow_query`
> reports it.

## The traits

- **`ChangeCapture`** streams thin per-row changes (table + primary key) from a
  replication slot and confirms what every lane landed as an LSN. The key is the
  table's catalog primary key, not the replica-identity columns (all of them
  under `REPLICA IDENTITY FULL`); an update or delete also carries the old row's
  identity columns as its pre-image, which is how a deleted or re-parented child
  is traced to its old parent. An update with a pre-image also carries its new
  row as a post-image (an unchanged TOASTed value takes the old one). The slot advances
  only as far as the engine has durably written — at-least-once. While the
  watched tables are idle it still advances from the server's keepalives, so
  unrelated write traffic never pins WAL retention. `continuity` reports,
  read-only, whether the slot exists: a missing slot will start from now and has
  no memory of earlier changes (`Continuity::Fresh`), which is the engine's cue
  to rebuild every index the sink still calls seeded — a replaced database or a
  dropped slot can't leave a stale index behind. `prepare` then creates the slot,
  before the first backfill.
- **`DocumentBuilder`** resolves which documents a changed row affects and
  assembles each one. A root-table row that a self-join also folds in (a
  `has_many: children` back at the same table) resolves to its own document
  plus every one that embeds it, to the declared depth. An update whose two
  images agree on every column a document reads resolves to nothing for it;
  without both images everything resolves. It also implements
  `Catalog`, the store-specific half of index validation (a column's SQL type +
  nullability).
- **`CaptureProvisioning`** takes the tables an index reads, reports stream
  coverage and a privilege verdict, and — when allowed — provisions the gap by
  creating or extending a Postgres publication.

## Module layout

- `cdc/` — change capture. Decodes the pgoutput message stream (the
  crate-private decoder, fuzzed via the `fuzzing` feature), tracks relation
  metadata to extract each changed row's key, buffers per transaction and emits
  on commit tagged with the commit LSN, manages the replication slot and
  publication, and snapshots tables for backfill.
- `source_health.rs` — the heartbeat and the slow-query report: every query on
  every pool is attended, and a silence fails it and cuts the `sql/` pools'
  connections. `SourceHealth::close` closes them, so no statement starts again,
  and asks the server to cancel every statement still running on them, for a
  process that gives up on its stop.
- `sql/` — the SQL connection layer on tokio-postgres and deadpool: the
  connection URL read by flusso, sockets with TCP keepalive and
  `TCP_USER_TIMEOUT`, TLS for every `sslmode`, the session settings, a
  per-connection statement cache (its hits, prepares, evictions and stale
  statements counted per pool), one error type, and a pool that tests a
  connection as it lends it or as it comes back, unless its last statement,
  or a test, was answered in full within a second. Every SQL connection of the
  source runs on it: the heartbeat, the capture's queries and the document
  builder.
- `document/` — document assembly. Resolves a changed row back to the document
  keys it affects (reverse resolution per join kind, each distinct lookup run
  once per change however many paths reach the table), generates one server-side
  SQL query per document (nested relations assembled with `json_build_object` /
  `json_agg`, so there's no N+1), and decodes the result into the value tree.
