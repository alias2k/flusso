# Source: Postgres

The `[source]` table with `type = "postgres"`: how flusso connects, how it secures the connection, and what the server must provide.

{{#include generated/source-postgres.md}}

## Connection

`connection_url` takes one of three shapes.

**A URL string**, matching `^(postgresql|postgres)://`:

```toml
connection_url = "postgresql://user:pass@localhost:5432/mydb"
```

**An environment reference**, read where the pipeline runs:

```toml
connection_url = { env = "PG_URL" }
```

**Individual parts.** `database` is required; the rest default.

| Part | Type | Default |
| --- | --- | --- |
| `host` | string | `127.0.0.1` |
| `port` | 1–65535 | `5432` |
| `user` | string | `postgres` |
| `password` | string or `{ env }` | none |
| `database` | string | — |

```toml
[source.connection_url]
host = "db.internal"
database = "app"
password = { env = "PGPASSWORD" }
```

Whichever shape is written, the override variable `SOURCE_POSTGRES_CONNECTION_URL` replaces it when set, and supplies it when `connection_url` is omitted. A parts table's `password` takes `SOURCE_POSTGRES_CONNECTION_URL_PASSWORD`. Precedence and the full rule set live in [Environment variables](environment.md#config-values).

### URL parameters

flusso reads the URL itself; no libpq is involved. Two kinds of connection read it, and they read different parts:

| Part or parameter | Replication stream | SQL connections | Meaning |
| --- | --- | --- | --- |
| host, port, user, password, path | yes | yes | The server, the role and the database. A user is required; port `5432` by default; with no database, Postgres takes the user's name. |
| `sslmode`, `sslrootcert`, `sslcert`, `sslkey` | yes | yes | TLS, see [TLS](#tls). |
| `ssl-mode`, `ssl-root-cert`, `ssl-ca`, `ssl-cert`, `ssl-key` | no | yes | Aliases of the four above. Only the SQL connections read them, so write the plain names. |
| `host`, `hostaddr`, `port`, `dbname`, `user`, `password` | no | yes | The same parts as query parameters. `hostaddr` is an IP address connected to instead of resolving the host; the host still names the server for TLS. A `host` starting with `/`, or a URL host spelled `%2F…`, is a Unix socket directory. |
| `application_name` | no | yes | Sent at startup; see [Capture](#capture) for the replication connection's own name. |
| `options`, `options[name]=value` | no | yes | Startup `options`; `options[name]=value` adds `-c name=value`. PgBouncer refuses startup options. |
| `statement-cache-capacity` | no | yes | Prepared statements kept per connection, `100` by default. `0` keeps none: each statement is prepared, run and closed. [`flusso.source.statements`](metrics.md) shows whether it is enough: evictions growing with prepares mean it isn't. |
| anything else | no | no | Ignored with a warning naming the key, never its value: `ignoring unrecognized connect parameter`. `keepalives`, `connect_timeout` and the like change nothing; flusso's own [timeouts](#silent-connections-and-slow-queries) apply. |

> ⚠️ **Warning** — Write the server in the URL's own parts. A server named only by a query parameter (`?host=`, `?hostaddr=`, a Unix socket) reaches the SQL connections but not the replication stream, so flusso could follow one server's changes and build documents from another.

### Environment variables and password files

flusso reads no libpq environment variable and no password file. `PGHOST`, `PGHOSTADDR`, `PGPORT`, `PGUSER`, `PGPASSWORD`, `PGPASSFILE`, `PGDATABASE`, `PGAPPNAME`, `PGOPTIONS`, `PGSSLMODE`, `PGSSLROOTCERT`, `PGSSLCERT`, `PGSSLKEY` and `~/.pgpass` change nothing. Every connection goes where the URL says, with what it says.

When one of them is set (or `~/.pgpass` exists) and the URL leaves the matching part out, flusso logs one warning per process, `flusso's SQL connections do not read these libpq variables. Put each setting in the connection URL`, with each one and the URL key to use instead in its fields (`PGSSLMODE → sslmode`, `PGPASSWORD → password`). The TLS ones come first: a `PGSSLMODE=verify-full` that flusso ignores leaves the connection at `prefer`.

To take a value from the environment anyway, name the variable in a [`{ env = "…" }` reference](environment.md#config-values), such as `password = { env = "PGPASSWORD" }` in a parts table.

## TLS

TLS settings come from two surfaces, merged: the URL's libpq parameters (`sslmode`, `sslrootcert`, `sslcert`, `sslkey`) and the flat `ssl_*` keys above. **A config key overrides its URL parameter.** With neither, the mode is `prefer`.

| `ssl_mode` | Encrypted | Certificate checked | Hostname checked |
| --- | --- | --- | --- |
| `disable` | no | — | — |
| `prefer` | if the server offers it | no | no |
| `require` | yes | **no** | **no** |
| `verify-ca` | yes | yes | no |
| `verify-full` | yes | yes | yes |

> ⚠️ **Warning** — `require` encrypts but verifies nothing: a self-signed certificate from an attacker is accepted. That is the standard libpq meaning. Use `verify-full` in production, with `ssl_root_cert` when the CA isn't in the bundled Mozilla roots.

- **One decision, both connection kinds.** flusso opens a replication stream *and* ordinary SQL connections from one `connection_url`. The merged mode and files drive both, so a mode can't apply to half the traffic. The roots they trust can still differ (below).
- **`sslmode=allow`** isn't modeled. The replication stream treats it as `prefer`, the SQL connections as `disable`.
- **Rotated certificate files are picked up.** Each new SQL connection reads `sslrootcert`, `sslcert` and `sslkey` again, so replaced files take effect without a restart as connections are replaced.
- **The trusted roots differ by connection kind** once `ssl_root_cert` is set. The SQL connections trust the bundled Mozilla roots plus every certificate in it; the replication stream trusts only the certificates in it. Without it, both trust the Mozilla roots. So when both must verify, put the server's whole chain, up to its root, in the `ssl_root_cert` file. The operating system's store isn't read.
- **Mutual TLS** needs both `ssl_cert` and `ssl_key` (or both URL parameters). One without the other is a config error.
- **`ssl_sni_hostname`** is for connecting by IP or through a load balancer while the certificate names the real host. `verify-full` to an IP address requires it. It has no URL parameter and applies to the replication stream only.

## Behind PgBouncer

flusso connects through PgBouncer in session and in transaction mode alike, the replication connection included, once PgBouncer is set up for it:

- **PgBouncer 1.23 or newer.** Older versions refuse the replication connection. flusso then logs `unsupported startup parameter: replication` on each retry and indexes nothing.
- **`max_prepared_statements` above `0` in transaction mode.** flusso prepares its statements (named `s1`, `s2`, …) and runs them again. With `0` a statement prepared on one server connection can be run on another: queries fail now and then with `prepared statement "s…" does not exist`, often only under load, after `check` and the start went fine. flusso prepares such a statement again and retries it once, which hides some of the failures but not all.

No key depends on a setting a pooled connection could drop. Nor does a `bytea` column a document reads as a value: queries render it in a form no session setting changes. That covers any field type, a domain over `bytea`, [`array: true`](field-types.md#array) over `bytea[]`, over an array of such a domain or over a domain of either, joins, and `ids`, `min` and `max` aggregates.

A key that moved between `timestamp` and `timestamptz` while flusso ran is compared at UTC, the `TimeZone` each of flusso's SQL connections sets when it opens. Postgres reports `TimeZone` and `DateStyle` back to the client, so PgBouncer keeps both for flusso on every server connection it hands over. A pooler that doesn't, or a function a [raw filter](filters-and-soft-delete.md) calls that changes the session's zone, breaks it: a change read before such an `ALTER` may then miss its row.

A `bytea` nested inside another value is different: a field of a composite type, an array of composites, a range, or a multi-dimensional `bytea[]` read by a field that isn't `binary`. So is a column changed to `bytea` while flusso runs, until its table's next change or a restart. Postgres renders it by the session's `bytea_output`. flusso sets `bytea_output = hex` on each connection it opens, and a transaction-mode pool may not keep it. If a document reads such a value, set it on the database or role too: `ALTER ROLE flusso SET bytea_output = 'hex'`.

A `real` or `double precision` value inside a document is rendered by `extra_float_digits`, which the connections that build documents set to `2`; a transaction-mode pool doesn't keep that either. On Postgres 12 and later the default, `1`, renders the same digits, so nothing changes. On Postgres 10 or 11, or where the database or role sets it to `0` or below, a document built on another server connection can come out with other digits and be rewritten for nothing: set it on the role, `ALTER ROLE flusso SET extra_float_digits = 2`. Keys never depend on it.

These settings are `SET`s, and a `SET` stays on the server connection after flusso's statement ends: in transaction mode, `bytea_output`, `extra_float_digits` and `jit` can reach other clients of the same pool. Setting them on flusso's role instead, as above, keeps them to flusso.

A backfill's key pages are single statements on those pooled connections, so transaction mode serves them as it serves any query.

The connections that build documents and read the backfill also set `jit = off`; the one that reads the slot's lag doesn't. A batch over a partitioned root, or over a document with several `has_many`, passes the default `jit_above_cost` at a few hundred keys, and then compiles before it runs. Measured, turning it off made documents with several `has_many` 11 to 27% faster and one aggregate-heavy document about 3% slower. A transaction-mode pool may not keep the setting; set it on the role there: `ALTER ROLE flusso SET jit = off`. A server that refuses it, such as Postgres 10, which has no `jit`, keeps its own setting, and flusso logs a warning and runs.

## Connections flusso holds

Room to leave in the server's `max_connections`, the role's `CONNECTION LIMIT` and a pooler's pool. The default [`builds`](config-toml.md#concurrency) of 4 comes to at most 10 SQL connections beside the replication stream.

| For | Connections |
| --- | --- |
| Building documents and reading a backfill's keys | up to `[concurrency] builds` + 1 |
| Finding the documents a change reaches | 1 |
| The slot, the publication, replica identities, catalog lookups, the server check, the slot lag and the question whether Postgres still serves a [quiet replication stream](#silent-connections-and-slow-queries) | up to 2 |
| Checking that a commit [is visible](#behind-a-synchronous-standby) | 1, and for a moment a second while a read that timed out is cancelled |
| The [heartbeat](#silent-connections-and-slow-queries) | 1, and a second for up to 10 s while the first doesn't answer |
| The replication stream | 1, counted in `max_wal_senders`, not in `max_connections` |

- **Opened on demand.** A pool opens a connection when a query needs one and none is free, and one at start for building documents, so a wrong URL or password fails the start.
- **Closed when idle or old.** A connection idle for 10 minutes is closed, and one open for 30 minutes is replaced when it's next free.
- **A query flusso gives up on is cancelled.** When flusso stops waiting for a query (a timeout, a stop), it closes the connection and sends Postgres a cancel request, so the query doesn't hold a backend. A query on a connection that [went silent](#silent-connections-and-slow-queries) can't be cancelled, since nothing reaches the server that way: its backend stays until Postgres notices the client is gone, on its next write or at `client_connection_check_interval` (Postgres 14 and later).
- **Each connection but the heartbeat's sets up its session** on opening: `DateStyle`, `TimeZone`, and for the ones that build documents `extra_float_digits`, `bytea_output` and `jit` too, then reads its backend pid. In `pg_stat_statements` and a `log_statement` log these show as `SET` statements and `SELECT pg_backend_pid()`, once per connection. The heartbeat's connection sends only `SELECT 1`.
- **Each pool counts what its prepared statements did**, under its name; the pools and what each count means are [`flusso.source.statements`](metrics.md)'s, and `/status`'s [`statements`](http.md#get-status) shows the same counts. With `RUST_LOG=source_postgres=debug`, a `source.statements` line per pool sums them up once a minute, when they moved. A `prepare` count that keeps growing beside `eviction` means a connection holds more statement texts than [`statement-cache-capacity`](#url-parameters) keeps; one growing beside `stale_missing` means a pooler hands the session to server connections that don't have them ([Behind PgBouncer](#behind-pgbouncer)).
- **A table's catalog is read once.** The first time flusso needs a column's type (at start, or after a table's definition changed), one query on `pg_attribute` reads every column of that table, and the answer is kept until the table changes. A start validating many indexes over a few tables sends about one such query per table, not one per column: indexes checked at the same moment can each read a table they share before the first answer is kept. A column the table didn't have when it was read is looked up again each time it's asked for, so a column added later is found.

## Silent connections and slow queries

A connection can die without closing: a router, a NAT or a firewall drops it, or the server freezes. Nothing reports that, and a query on it looks the same as one that's only slow. flusso tells the two apart: a silent connection is replaced, a slow query is left running.

| | Noticed by | Within | Then |
| --- | --- | --- | --- |
| **The replication stream is silent** | nothing arrives for 30 s, not even the ping Postgres sends an idle stream every 15 s, and Postgres no longer serves the stream, or the question gets no answer | 45 s | The stream ends with `the replication stream went silent: …`, and the ingest engine restarts after the [`[backoff]`](config-toml.md#backoff) wait, as after any source failure. |
| **The stream doesn't open** | no answer while connecting | 30 s | The same, with `the source stayed silent: …`. |
| **The SQL connections are silent** | the heartbeat, `SELECT 1` every 10 s on a connection of its own, gets no answer for 10 s, and a fresh connection shows that the server isn't merely busy | 30 s | Every source query running fails with `the connections to the source went silent: …` and is run again. |
| **A pooled connection is dead** | a test as it is lent or given back, unless its last statement, or a test, was answered in full within the last second (a failed statement counts as no answer) | 3 s | It is replaced. |
| **One connection is dead mid-query** | TCP keepalive: a probe after 10 s without traffic, then every 5 s, 3 unanswered; on Linux also `TCP_USER_TIMEOUT`, 25 s for data sent and never acknowledged | 30 s | The operating system closes it, the query fails with `connection closed: …` and the error the network gave: `timed out`, or `No route to host` when the route to the server is gone. It is run again. |
| **A query is slow** | it has run for 30 s | 30 s | Never cut. It is reported until it ends: a warning, repeated every minute, [`slow_query`](http.md#get-status) and [`flusso.source.slow_query`](metrics.md). |

These limits are fixed; no option changes them. Nothing is lost either way: a change is confirmed to the slot only once every sink has written it. What to do about each is in [Watch it run](../operate/watch-it-run.md#a-source-query-is-slow).

- **`wal_sender_timeout` is 30 s on flusso's replication session**, whatever the server or the role sets. It makes Postgres ping a quiet stream, and it ends the walsender of a flusso that vanished without closing its connection, so the slot is free again within 30 s.
- **A busy server isn't a silent one.** When a fresh connection's query gets no answer either, or the connection is turned away (`too many clients`), the server, or the pooler in front of it, has no capacity left. flusso logs `the source is reachable and answers no query: …` and cuts nothing.
- **A refused question isn't silence either.** The check on a quiet replication stream borrows one of the two connections flusso keeps for the slot, the publication and the slot lag. When the server turns it away (`too many clients`, a pooler with no free slot), or neither connection is free within 7 s, flusso logs `could not ask the source whether the replication stream is alive; asking again` once a minute and asks again every 5 s. The stream is never ended for it.
- **A stream at work isn't a silent one.** Postgres can decode a large transaction for minutes and send nothing, such as one that rewrote a table. flusso asks it every 5 s whether it still serves the stream, and waits as long as it does.
- **Keepalive reaches the next hop only.** Behind PgBouncer or a TCP proxy, the pooler answers the probes. A link that dies between it and Postgres is the pooler's to notice (PgBouncer's `tcp_keepalive` settings); until it does, a query on that link reads as slow while the heartbeat, on another link, answers. [How to tell, and what to do](../operate/watch-it-run.md#postgres-isnt-running-the-query).
- **Outside Linux** keepalive covers a connection waiting for an answer, the usual case; data sent and never acknowledged waits for the operating system's own retransmission limit.

## Capture

flusso consumes a logical replication **slot** and subscribes to a **publication**. Both names are the `slot` and `publication` keys above; the `--slot` and `--publication` flags of [`run`](cli.md#run) override them.

- **The slot is created automatically** when missing; that needs only the `REPLICATION` attribute. A slot that had to be created has no memory of earlier changes, which is why a missing slot triggers a rebuild of every seeded index. See [Recover from a dropped slot](../operate/dropped-slot.md).
- **The publication is managed automatically** when `manage_publication` is on and the role can: flusso derives the full table set from the schemas (root tables plus every joined or aggregated table, junctions and `via` tables included) and creates or extends it. Creating or extending a publication needs ownership of those tables plus `CREATE` on the database, or superuser. When the role can't, or `manage_publication` is off, a table missing from it is a [capture gap](checks.md#capture-gaps): `flusso check` fails on it and prints the `CREATE PUBLICATION` / `ALTER PUBLICATION … ADD TABLE` statements; `run` reports it at start as an `error` event and keeps running, or refuses to start under `--strict`.
- **Partitioned tables are published via their root.** By default Postgres streams a partitioned table's changes under each partition's name, which no index reads. A publication flusso creates sets `publish_via_partition_root = true`. When an index reads a partitioned table and an existing publication lacks the option, flusso sets it under the same rule as coverage (needs ownership of the publication), or reports it as a capture gap with `ALTER PUBLICATION … SET (publish_via_partition_root = true);`. A change that arrives for a table no index reads is dropped with a warning, once per table. Changes a partitioned table took before the option was set were dropped this way; [`flusso reindex`](cli.md#reindex) its indexes to repair them.
  - The option applies to the whole publication. Once set, a partition's changes arrive under its topmost published ancestor's name, so an index that reads a partition directly while its partitioned table is also in the publication sees none of them (flusso warns when both are read), and so does any other subscriber of the same publication that expects partition names.
- **A change is read only once its transaction is visible.** Postgres writes a commit to the WAL before other sessions see it, so the change can reach flusso first. flusso holds it, and every change after it, until a new snapshot includes the transaction. On a primary without a synchronous standby the gap is microseconds and costs one round trip per batch of transactions; see [Behind a synchronous standby](#behind-a-synchronous-standby) for when it isn't.
- **Every read table's replica identity is set to `FULL` automatically** when `manage_replica_identity` is on and the role owns it. See [Replica identity](#replica-identity).
- **Idle tables don't pin WAL.** A running flusso advances the slot from server keepalives even while the watched tables are quiet, so writes to unrelated tables aren't retained on its behalf.
- **Retained WAL trails by seconds, not by change volume.** Two clocks decide it:
  - flusso reports its position about a second after every sink has flushed a change, so the slot's `confirmed_flush_lsn` passes the change then. The interval is fixed.
  - Postgres can recycle that WAL (the slot's `restart_lsn` moves) once it has logged its next periodic snapshot record, typically within about 15 seconds.

  A slow or stalled sink still holds the slot back: the confirmed position is the slowest sink's.
- **The replication connection is named `flusso`.** It shows as `application_name = 'flusso'` in `pg_stat_replication` and `pg_stat_activity`, so its walsender is easy to tell from other consumers'. The SQL connections keep whatever `application_name` the `connection_url` sets; that parameter doesn't rename the replication connection.
- **A column type change is followed without a restart.** This covers `ALTER TABLE … ALTER COLUMN … TYPE` on any column an index reads (a field, the root key, a link, a junction key, a `via` hop's key) and a related table dropped and recreated with other column types. Every change, from before and after the `ALTER`, lands as the right document, also when they share one transaction, whatever the key's type before and after: Postgres matches a change read under the old type to its row with the same `=` a single document's query uses.
  - The next change on the table is built with the column's new types. A query that runs into a type flusso hasn't read yet reads every type of its index afresh, and the retry after the [index's restart](config-toml.md#a-failing-index) builds it.
  - **A resize is a type change too**: `varchar(5)` → `varchar(10)`, `char(5)` → `char(10)`, `numeric(10,2)` → `numeric(12,4)`. A key is compared with its column's type without the size, so a key only the new size holds still finds its row.
  - **Revoking USAGE on the schema of a key's type** while flusso runs costs one restart: the next query is refused, the types are read again, and the key is cast to the column's declared type from then on.
  - **Built documents aren't rebuilt.** An `ALTER … TYPE` sends no change for the rows it touches, even when it rewrites their stored values, so each document keeps the values it was built with until its row changes. To rebuild them all at once, [reindex](../operate/reindex.md).
  - **A root key whose text changes moves its documents.** A document's `_id` is the root key as text, so a change like `numeric` → `numeric(10,2)` (`1.5` becomes `1.50`) gives each row a new document, `1.50`, on its next change. A change flusso read before the `ALTER` still carries `1.5` and still updates the document `1.5`: it finds its row, since `1.5 = 1.50`. The old documents stay; [reindex](../operate/reindex.md) to drop them.
  - **A related table recreated with its primary key on another column** is followed only after a restart.
  - **A type the schema can't work with fails every build of its index** until the schema or the column is changed back: a link Postgres can't compare with its key (a `text` link to an `integer` key), a transform the new type doesn't take, a dropped column. The error names the index and points at `flusso check`, which reports the field ([`link_type_mismatch`](checks.md#what-is-checked) for the link), and `run` refuses to start on it. Meanwhile the index is retried with backoff and its retries fail the same way (with one index, the ingest engine restarts). Once the database matches again, the next retry builds the change, with no restart.
- **Backfill** reads the root keys of each unseeded index in pages of 1,024, in key order, after the slot exists, and builds each key as its document. A backfill into a physical index flusso just created reads only the rows that are documents: a row the index's root [`filters`](filters-and-soft-delete.md#root-filters) leave out, or one its [`soft_delete`](filters-and-soft-delete.md#soft_delete) marks, is skipped, so nothing is built and no delete is written for it. `--skip-backfill` skips it. A partitioned root is read through the parent, every partition included.
  - **No long transaction.** Each page is one statement (`WHERE key > $last ORDER BY key LIMIT 1024`, an index range scan on the primary key, with the key's own comparison operators) on the connections that build documents. Between pages flusso holds no lock and no snapshot, so an `ALTER TABLE` on a root waits for one page at most, and vacuum isn't held back for the length of a backfill.
  - **Rows are skipped only into an empty index.** A delete for a row that is no document is how an index that already holds documents loses the ones it shouldn't have. So flusso skips those rows only when the backfill fills a physical index created empty for it, from its first key: a first start, a [reindex](../operate/reindex.md), a schema change, a [dropped slot](../operate/dropped-slot.md). The rebuild of a [detached index](../operate/detached-index.md) is the exception among reindexes: it reads every key. A backfill that continues after a restart, or one into an index that already existed (a sink whose `backfill` was turned on later, an index enabled again, a start after one with `--skip-backfill`), reads every key and writes a delete for each row that is no document, as every backfill did before. A sink that has no index to create (`stdout`) always gets every key. So does an index with a `raw` root filter or a `raw` soft-delete condition: raw SQL can change its answer without any row the index reads changing, and only building the row corrects that.
  - **Filters don't change the page's plan.** The root filters and the soft-delete condition are computed for each row the page reads, not put in its `WHERE`, so every page stays the same index range scan whatever the filter keeps.
  - **A filter that keeps few rows costs reads, not waiting.** One request for keys reads at most 65,536 rows, then answers with the keys it found, even none. The backfill records how far it read, so a restart doesn't read a skipped stretch again, and other indexes' backfills take their turn in between. The statements grow while they find nothing and shrink again where rows are kept.
  - **Rows written meanwhile land.** A page names only keys; each document is read when it is built. A row that gets a key behind the walk is in the WAL, which the slot keeps from before the first page, so it is built live.
  - **The backfill ends where the table ended when it started.** It reads the greatest key first and stops there. A row inserted past it, or whose key changes to past it, during the backfill is in the WAL and indexed live, once, so writers inserting new keys can't keep a backfill going.
  - **Each backfill's size is estimated from the statistics.** With several indexes to backfill, flusso reads each root table's row count as the planner has it (`pg_class.reltuples`; for a partitioned table the sum over its partitions at every level, since the parent holds no rows): one catalog read per index, no scan, and none for a backfill that resumes an interrupted one. It uses the count only to [build the smallest indexes first](config-toml.md#concurrency). A table never analysed or vacuumed has no count, nor has a partitioned table with one such partition; a parent of inheritance children (not partitions) counts its own rows only, so it is too low; a filter or `soft_delete` makes it too high, and a stale one is off by what changed since; then the order is less exact, and nothing else changes. `ANALYZE` after a bulk load gives every table one.
  - **Only a root with a single-column primary key is read**, the one `primary_key` names. Any other root (no primary key, a composite one, a view) is skipped with a warning, and its index is marked seeded with what live changes bring.
  - Indexes rooted at one table each read it once.
  - **An interrupted backfill resumes.** About every 10 s each sink records how far the backfill has landed there, as the key at the end of an unbroken run of written pages. After a crash, a stop or a restart the backfill continues after that key instead of from the first one. The rows at or before it changed meanwhile are in the WAL the slot kept, so they are indexed live. Several sinks share one backfill, and each sink is sent only the rows past its own point; one that joins mid-batch may be sent a few rows at or before its point again, never one fewer.
  - **It starts from the first key instead** when the replication slot is new (the changes since the recorded point are lost, and what the index already holds is [left for an empty copy](../operate/dropped-slot.md#options-and-variations)), after a [reindex](../operate/reindex.md), when the index's physical index was recreated or its schema changed, or when the root key's column, type, operator class or collation changed since the point was recorded. Each case logs why.
  - A key type whose comparison operators live in another schema (say `citext` installed in `ext`) is read through its index like any other, whatever the role's `search_path`. A role that may not use that schema still reads every key, but each page then sorts the rest of the table, and flusso logs a warning naming the schema once per index: `GRANT USAGE ON SCHEMA ext` to the role restores the index scan.

## Server requirements

| Requirement | Detail |
| --- | --- |
| Postgres 14 or newer | |
| `wal_level = logical` | Restart-required server setting. |
| `max_wal_senders`, `max_replication_slots` | Room for flusso plus any other consumer. |
| Row identity on every replicated table | A single-column primary key (the default `REPLICA IDENTITY` then carries it), or an explicit `REPLICA IDENTITY`. A change is always keyed by the primary key, whatever the replica identity. A table without one works only as a junction; see [Tables without a primary key](#tables-without-a-primary-key). |
| `REPLICA IDENTITY FULL` on every table an index reads | Set by flusso when the role owns the table; see [Replica identity](#replica-identity). Without the parent link in a child table's identity, deleting or re-parenting a child row leaves its old parent's document stale. |
| A role with `REPLICATION` and `SELECT` on the read tables | Enough to stream and create the slot. Publication management needs the stronger grant above. |
| The primary | `pg_is_in_recovery()` false, checked on the SQL and the replication connection at start. Whether a commit is visible is decided on the primary, and the check and every read must reach the server the stream reads. Point the connection URL at it directly, not through anything that routes reads to replicas. A standby is refused. |
| flusso not named a synchronous standby | `synchronous_standby_names` must not list flusso's `application_name` (`flusso`) or `*`. Refused at start; see [Behind a synchronous standby](#behind-a-synchronous-standby). |

> ⚠️ **Warning** — Postgres retains WAL until the slot confirms it. A flusso that stays down for days means WAL piling up on the server. Drop the slot when retiring a deployment.

## Behind a synchronous standby

With `synchronous_standby_names` set and `synchronous_commit` at `remote_write` or above, a commit waits for a standby **after** it is in the WAL and **before** other sessions see it. flusso receives the change in that window and holds it until the commit is visible: a document built earlier would hold the state before the commit, and nothing would build it again.

- **What it costs.** A change is indexed within about a millisecond of becoming visible: flusso checks every 0.5 ms (about 1 ms in practice) for the first 20 ms of a wait, then backs off to 50 ms. In the benchmark harness's `sync-standby` scenario (an emulated 2 ms standby) the visible latency p50 stayed at about 29 ms, the same as without a standby, and p99 was 82–88 ms against 57–80 ms.
- **One more connection.** The visibility reads run on a connection of their own (`pg_current_snapshot()`, no privilege needed), opened at the first check. A read that fails or takes longer than 5 seconds is retried for 30 seconds; after that the stream stops with the error and the ingest engine restarts it.
- **One transaction holds back all the others.** Changes are indexed in commit order, so a commit that stays invisible stalls every later one, from every session, until it is visible. What makes a commit wait that long:
  - a synchronous standby that is down or slow, with `synchronous_commit = on` (or `remote_write`, `remote_apply`);
  - `remote_apply` and a standby with `recovery_min_apply_delay`: every commit waits the delay;
  - a single session or role that sets `synchronous_commit` itself (`SET synchronous_commit = on`), while the server default is `local`.
- **A long wait is reported.** After 5 seconds flusso logs a warning naming the sessions waiting on synchronous replication (`pg_stat_activity` with `wait_event = 'SyncRep'`; a role without `pg_read_all_stats` sees only its own), and every minute after while any transaction waits, across ingest engine restarts. `/status` shows [`visibility_wait_seconds`](http.md#get-status) (of the transaction in front, timed from when it was first found invisible) and the [`flusso.replication.visibility_wait`](metrics.md) gauge rises. Nothing is indexed meanwhile, and the slot isn't confirmed past the held commit. To resolve it, bring the standby back, or take it out of `synchronous_standby_names` and reload; the commit becomes visible and flusso catches up. There is no setting to index around a held commit.
- **flusso can't be the synchronous standby.** If `synchronous_standby_names` takes in flusso's `application_name`, by name or by `*` in any form (`*`, `ANY 1 (*)`, `FIRST 2 (a, *)`), every commit would wait for flusso to confirm it while flusso waits for the commit to become visible. flusso refuses to start against such a server, and `flusso check` fails on it, both naming the setting and the remedy: take the name out (or give flusso another `application_name`), or, for `*`, replace it with the names of the synchronous standbys; renaming flusso doesn't help there. `*` is refused even where other standbys could fill the quorum, since flusso counts among the candidates. If the setting changes while flusso runs, the first held commit shows it: after 5 seconds flusso stops with the same message, and the ingest engine's restarts keep refusing until the setting no longer takes it in.
- **PostgreSQL 17's `synchronized_standby_slots`** makes the walsender wait for the listed physical standbys before it sends a change. That narrows the window but doesn't close it: the commit's session still has to wake up and finish after the standby answers.

## The source position

A Postgres source position is a WAL LSN in its text form (`0/16B3748`). A client reads it after its commit and hands it to a [fence](http.md#get-waitpositionposition). The statement that reads it writes a **marker**: a non-transactional logical decoding message, whose LSN is the position.

| Statement | `flusso_query::position` | When |
| --- | --- | --- |
| `SELECT pg_logical_emit_message(false, 'flusso.fence', '', true)::text` | `MARKER_FLUSH_SQL` | Postgres 17 or newer |
| `SELECT pg_logical_emit_message(false, 'flusso.fence', '')::text` | `MARKER_SQL` | before 17 |
| `SELECT pg_current_wal_lsn()::text` | `CURRENT_SQL` | the fallback: correct, slow on a quiet database |

`position::diesel::current` and `position::diesel_async::current` pick the statement themselves: they read `server_version_num` once per process, run the marker, and return its LSN. If the marker fails (a missing privilege, `wal_level` not `logical`), they run `pg_current_wal_lsn()` on the same connection and keep using it for the rest of the process. If that fails too, they return the marker's error.

- **Why a marker.** `pg_current_wal_lsn()` is the end of the whole server's WAL, which also holds WAL the logical walsender never sends: other databases on the server, checkpoints, vacuum, transactions still open. flusso's horizon stops at the client's commit and moves past it only on a keepalive or the next decoded commit. When the keepalive comes is up to the server. A marker is decoded and sent like a change, so flusso reaches it as soon as it has read the WAL between the commit and the marker.
- **Why it's correct.** The marker is written after the commit returned, so it lies after the commit in the WAL. Decoding is sequential: when flusso reads the marker, every commit before it has been read and emitted.
- **The flush.** On 17 and newer the fourth argument (`flush => true`) flushes the record, so the walsender sees it at once. Before 17 it waits for the WAL writer: up to `wal_writer_delay`, 200 ms by default.
- **What it costs.** One small WAL record per position read.
- **What moves the horizon.** Any non-transactional logical message, flusso's prefix or not, while nothing is open or held: the same guard as a keepalive. Unlike a keepalive it is never dropped. Behind a commit held until it is visible (see [Behind a synchronous standby](#behind-a-synchronous-standby)) the move waits until that commit is emitted. A transactional message moves nothing.

> ℹ️ **Info** — If the application's role can't execute `pg_logical_emit_message`, the helpers fall back to `pg_current_wal_lsn()`: fences stay correct and keep the old latency on a quiet database. To give the role the marker:
>
> ```sql
> GRANT EXECUTE ON FUNCTION pg_logical_emit_message(boolean, text, text) TO app;
> GRANT EXECUTE ON FUNCTION pg_logical_emit_message(boolean, text, text, boolean) TO app;  -- Postgres 17+
> ```

## Replica identity

flusso wants every table an index reads to log its **whole old row** on update and delete: `REPLICA IDENTITY FULL`. Two things read that old row (the WAL **pre-image**):

- **The primary key**, on every table and every partition: a change is addressed to its document by the key in its row, a delete by the key in its old row. Without it the change is keyed by other columns or by nothing: live writes can land under other ids than the backfill's, and a delete can leave its document in the index. A correctness gap.
- **The parent link**, on a child table: without it, a [deleted or re-parented row](#deleted-and-re-parented-rows) leaves its old parent's document stale. A correctness gap.
- **Every other column**, on any table: without them, an update can't be [compared column by column](#updates-that-change-nothing-a-document-reads), so it rebuilds every document that reads the table even when it changed nothing they read. Correct, only slower.

**flusso sets it itself** when `manage_replica_identity` is on (the default) and the role owns the table, the same grant publication management needs. When the ingest engine starts, before the replication slot is created, `flusso run` issues, per table an index reads that isn't `FULL` yet (root tables, joined and aggregated tables, `belongs_to` targets, junctions, `via` tables; a `DEFAULT` or `NOTHING` identity, and a `USING INDEX` one whose index misses a primary-key column or a parent link, or was dropped):

```sql
ALTER TABLE "public"."order_items" REPLICA IDENTITY FULL;
```

- **The cost: more WAL.** Every update and delete on those tables logs the whole old row instead of the primary key, so the server writes, retains, and ships more WAL, to flusso and to every other consumer of the server's WAL (replicas, backups, other slots). Wide rows and update-heavy tables feel it most, and a large `text`/`jsonb` value stored out of line is logged in full with each old row.
- **Other consumers of the table see it too.** Replica identity is per table, not per publication: another logical-replication consumer (Debezium, a native subscriber) starts receiving whole old rows. A native subscriber whose copy of the table has no primary key or usable index then matches rows by comparing every column, which fails on types with no equality operator (`json`, `point`).
- **A brief lock.** The statement needs an `ACCESS EXCLUSIVE` lock. It waits at most 5 seconds for it (`lock_timeout`), blocking that table's readers while it waits, then gives up rather than sit behind a long transaction. Each table is altered in its own transaction, so a timeout on one doesn't stop the others or the start; it is retried whenever the ingest engine (re)starts.
- **A `USING INDEX` identity whose index includes the whole primary key is kept**, on a child table only when it also includes the parent link (see [Deleted and re-parented rows](#deleted-and-re-parented-rows)). The rule holds for every table, a root or a `belongs_to` target too: on an index without the primary key, changes are keyed by the index's columns, so live writes land under other document ids than the backfill's and a delete removes nothing. flusso sets such a table to `FULL`, as it does one whose identity index was dropped (Postgres then logs nothing) or one with no primary key. flusso takes a kept identity as a deliberate choice, usually to hold down WAL for every consumer of the table, and never alters it. Deleted and re-parented rows still reach their old parent; only the [unread-column skip](#updates-that-change-nothing-a-document-reads) is lost there, so every update to that table rebuilds what reads it. `check` and the start-up log list it as kept, with the statement to run if the skip is worth the WAL to you.
- **Partitioned tables** are checked across the parent and every partition: each partition's own identity decides what its WAL logs, and Postgres doesn't pass the parent's down. A partitioned table *between* the parent and its partitions (a sub-partitioned partition) stores no rows and its changes arrive under the parent, so its identity decides nothing: flusso neither reports nor sets it. An update to one [always rebuilds](#updates-that-change-nothing-a-document-reads), so the rest of the row buys nothing, and a partitioned table whose every member logs the primary key and every parent link is left alone. Otherwise:
  - **A member that doesn't log the whole primary key** is set: a `USING INDEX` identity on an index without it, a dropped identity index, or `NOTHING`. Its changes arrive under the parent's name and are keyed by the parent's primary key, which its old row lacks, so a delete there can't reach its document and leaves it in the index, and an update that changes the key leaves the old document behind. Only those members are set. A partition's `DEFAULT` identity always logs the key: Postgres won't drop a partition's primary-key index. (`NOTHING` and a dropped identity index also make Postgres refuse the partition's updates and deletes once it's published.)
  - **A missing parent link** sets the parent and every partition that isn't `FULL` or a `USING INDEX` identity carrying the primary key and the link (kept, as above).

  Partitions created or attached later keep their own identity until flusso's next start, which checks them again and sets them; until then deleting or re-parenting a row in one leaves its old parent stale, and a delete in one without the primary key leaves its document. The stale parent is **silent**: the stream announces the partitioned table, whose identity already carries the link, so the per-change warning can't see the new partition's. A change without its key is not: the stream warns (see below). Restart flusso after adding partitions (or set `REPLICA IDENTITY FULL` on them as part of creating them).
- **When a table can't be set** (the role doesn't own it, the lock timed out, or management is off), flusso keeps running and says so once per start, at a severity that matches what's lost: a table missing a parent link or part of its primary key (on the table or a partition) is a [capture gap](checks.md#capture-gaps), an `error` event at start with the statement to run (refused under `--strict`; a lock that timed out is a warning, since the next start tries again), and the stream also warns once per table and kind of change when one arrives without its primary key. Such a change addresses no document of its own, so a document keyed by the row stays until a `flusso reindex` of that index; when the old row still carries the parent link (the partitioned table is `FULL`), the parents it sat in are rebuilt from it as usual. An update keeps rebuilding its row's document; only a primary-key change leaves the old one. A table that only misses the rest of the row is one **info** line listing those tables and their statements. Kept tables get their own **info** line.
- **`flusso check`** reports both groups read-only, apart: per table, what its old row misses (`primary key …`, `parent link …`), whether the next `run` will set it, keeps it as is (and why), or the statement to run by hand. A missing primary key or parent link that `run` won't set fails the check as a capture gap; a table missing only the rest of the row is by hand, and no error. In `--format json`, each entry's `missing_key` and `missing` list those columns, and a kept table's `kept` holds the reason and its `will_manage` is `false`.

**Opting out.** `manage_replica_identity = false` in `[source]` (or `--manage-replica-identity false`, `FLUSSO_MANAGE_REPLICA_IDENTITY=false`) makes flusso alter no table; it only reports. You then own all three: give every table and partition an identity that logs the primary key (`DEFAULT`, `FULL`, or a `USING INDEX` one whose index holds it), or changes there are keyed by other columns or by nothing, and a delete leaves its document in the index; give each child table its parent link (a `FULL` or a `USING INDEX` identity, per the table under [Deleted and re-parented rows](#deleted-and-re-parented-rows)), or deleted and re-parented rows leave stale parents; and every table you leave short of `FULL` rebuilds on every update. Opt out before the first 0.17 start if a table must not be altered (a hot table you can't lock for 5 seconds, a WAL budget you can't grow).

## Deleted and re-parented rows

Documents are rebuilt from the current rows. A child row that holds its parent's key is the exception: once it's deleted, or moved to another parent, the current table no longer says which parent it left. flusso reads that from the WAL **pre-image**, the old row Postgres logs for an update or delete, so the child table's `REPLICA IDENTITY` has to carry the link column.

| Table | Link column |
| --- | --- |
| `has_one` / `has_many` target, direct aggregate | its `foreign_key` |
| aggregate [`via`](aggregates.md#across-several-hops) table | its `foreign_key` |
| `many_to_many` junction | its `left_key` (already carried when it's part of the junction's primary key) |

`belongs_to` targets and the far side of a `many_to_many` need nothing: the rows that point at them are still there. The `related` columns of an [`on`](joins.md#on) pair need nothing either: a row that only changes them keeps its key, so its parent is still found from the current row.

| `REPLICA IDENTITY` | Carries the link? |
| --- | --- |
| `DEFAULT` | Only when the link is in the primary key. |
| `FULL` | Yes. What flusso sets; see [Replica identity](#replica-identity). |
| `USING INDEX` on a unique index that includes the primary key and the link (e.g. `(id, parent_id)`) | Yes, with less WAL than `FULL`. flusso keeps it as is (see [Replica identity](#replica-identity)). The index's columns must be `NOT NULL`. |
| `USING INDEX` on an index without the whole primary key (e.g. `UNIQUE (parent_id)`) | No: changes would be keyed by the wrong columns, the index's instead of the primary key, so the old row adds nothing beyond that key. flusso sets `FULL` on any table with such an identity, link or not. |
| `NOTHING` | No. |

flusso sets `FULL` on these tables by default, except where a `USING INDEX` identity already carries the primary key and the link; see [Replica identity](#replica-identity).

- A delete or re-parent that happened *before* the identity was set left its old parent stale; [`flusso reindex`](cli.md#reindex) the index to repair it.

## Tables without a primary key

A table without a primary key is keyed by its replica identity's columns. Under `FULL`, which flusso sets on it, that is the whole row, and a null in a column is just data. Under `DEFAULT` or `NOTHING` it logs no key: Postgres refuses its updates and deletes once it's published, and an insert fails the change stream (`carries no key columns`), so keep [`manage_replica_identity`](#replica-identity) on or set `FULL` yourself. Where such a table can sit:

| Position | Works? |
| --- | --- |
| `many_to_many` junction, aggregate `through` junction | Yes. The parent comes from the row's own `left_key`, so an insert, an update (a null `note` included), a re-parent (both parents), and a delete each rebuild the right documents. A row whose `left_key` is null links no parent. |
| `has_one` / `has_many` target, direct aggregate, `via` table, `belongs_to` target, `many_to_many` far table | No. Every document build needs the table's primary key and fails with `has no primary key`, at backfill or at the first change that reaches the index. `flusso check` reports it as `relation_primary_key`; see [Validation at start](checks.md#validation-at-start) for `run`. |
| Index root | No. Backfill skips the table with a warning, live documents are keyed by the whole row, so an update moves a document to a new id, and a row with a null column addresses no document (warned once per table). A composite primary key is skipped by the backfill too. A `primary_key` that several rows share (no primary key, a composite one, a view) builds, for each value, the same document in a batch and alone: from the first row by the table's primary key when it has one, else the first by the text of the columns the document reads, the key included, compared byte by byte (so of `1.5` and `1.50`, or `Ab` and `ab` under a case-insensitive collation, the first spelling builds; rows equal there build the same document; when it reads none but the key, any row does), else, with a [raw filter](filters-and-soft-delete.md), the first by the whole row's text. Choosing never reads a column the document doesn't, except under that raw filter. `flusso check` reports both as `root_primary_key`; see [Validation at start](checks.md#validation-at-start) for `run`. Documents keyed by several columns (a composite key, or a keyless table's whole row) are built in batches like any other, up to 512 per statement; see [How documents are built in batches](#how-documents-are-built-in-batches). |

The fix in each case is the same: give the table a primary key.

## How a change is traced

A change to a related row is traced back to the documents it sits in, one relation at a time, up to the root. Each step is one query, whatever the number of rows it starts from: a product in 240 order items finds the items with one query and the orders of those 240 items with one more, not one per item. A step with more than 1,024 rows behind it sends one query per 1,024.

Each query compares the rows' keys as the document query's join compares the columns (see [A link of another type](#a-link-of-another-type)), so it finds the same documents as one query per row would. On a table partitioned by the column a step compares, each key is its own parameter, so Postgres reads only the partitions the keys fall in. A table partitioned by another column gets its keys as one array, as an unpartitioned table does: the keys can't prune its partitions, so every partition is read.

## How documents are built in batches

The documents of one batch of changes are built with one statement per index and per 512 documents, whatever the root key: one column, a composite key, or a keyless table's whole row. A key of many columns takes fewer documents per statement, so that a statement stays within Postgres's 65,535 parameters (a keyless table of 200 columns, 256). Keys are compared by Postgres with the same `=` a single document uses, and a key several rows share builds the same row both ways (see [Tables without a primary key](#tables-without-a-primary-key)). One exception: when an index's `primary_key` names another column than the table's own single-column primary key, a batch matches on the declared column, so a live change writes a tombstone (`flusso check` reports this as `root_primary_key_mismatch`). Ids keyed by several columns are matched on their own columns, in a batch and alone.

Some batches are still built one statement per document, because a batch wouldn't plan as well or isn't proven to pick the same rows:

- **One document keyed by several columns.**
- **A keyless table with a column whose type isn't a [key type](#key-types)** (an array, `json`, an enum, a range): its documents are keyed by the whole row, that column included.

### A root of a few pages

A batch finds its rows with `key = ANY(…)`, which Postgres answers from the key's index on a table of any size worth one. On a table of a few pages Postgres 14 to 16 read the whole table instead and compare each row with the key list, key after key: 512 documents of a 1,000-row `citext` root took 381,184 comparisons, where hashing the keys takes 512 and about 2,000 hash computations.

So there a batch of 16 documents or more joins the table to its keys: `key IN (SELECT … FROM unnest(…))`. Postgres reads the table once and hashes the keys once. The keys are compared with the same `=`, so the batch finds the same rows.

A batch takes this form when all of these hold:

- The server is Postgres 16 or older. From 17 Postgres reads such a table by its index, and reading all of it to hash it was slower (1% to 5% on 1,000 documents).
- The batch holds 16 documents or more.
- The root isn't partitioned.
- Its root key is the table's one-column primary key.
- Postgres has 1 to 16 pages (up to 128 kB) on record for it (`pg_class.relpages`). A table never vacuumed or analysed has none and keeps `= ANY(…)`.

What it bought, building the 1,000 documents of a 1,000-row root on Postgres 16:

| Root key | `= ANY(…)` | Joined to its keys |
| --- | --- | --- |
| `citext` | 154.7 ms | 15.9 ms |
| `char(12)` | 25.9 ms | 11.6 ms |
| `varchar(40)` | 24.9 ms | 11.7 ms |
| `uuid` | 13.2 ms | 11.7 ms |
| `int`, `float8`, `numeric` | no change | |

Past 16 pages the join stops paying: from about 20 pages Postgres runs it as one index probe per key, where `= ANY(…)` is a single index search.

**A batch of fewer than 16 documents keeps `= ANY(…)`**, and with it one cost on Postgres 14 to 16: a batch of 9 to 15 documents on a `uuid`, `text`, `varchar` or `bytea` key of such a table is planned on every call, because the plan Postgres makes for the batch's own values always looks cheaper than the one it would keep. Joining those too was tried: 10 documents were 17% to 21% faster on `uuid` and `varchar` keys and 20% slower on a `citext` key, whose kept plan used the index while the join read and hashed all 1,000 rows. Reading a whole table for a handful of keys is the wrong trade, so they stay as they were.

flusso reads a root's size when it first builds a document of it and again every 10 minutes, so a root that grows past the cut, or is vacuumed for the first time, changes form within that time with no restart. A read that fails keeps the size read before.

### A partitioned root

A batch on a partitioned root is one statement, read in one of two ways:

- **All keys at once**: `key = ANY(…)`. Postgres skips the partitions no key falls in, then searches each of the others with the whole list.
- **Each key on its own**, inside the one statement: a probe of the key's index in the one partition the key falls in, about three pages of the root per document whatever the batch size and the number of partitions. The statement itself opens and locks every partition (see below), a cost that grows with the partitions and not with the batch.

Which one a batch takes:

| Root key | Documents in the batch | Read |
| --- | --- | --- |
| The table's one-column primary key (so the column it is partitioned by) | fewer than 8, or fewer than a quarter of the root's partitions | all keys at once |
| The same, its partitions averaging 8 pages (64 kB) or less | any | all keys at once |
| The same, its partitions larger | 8 or more, and at least a quarter of the root's partitions | each key on its own |
| One column that isn't the whole primary key (a composite one, as partitioning by another column needs) | any | all keys at once: the column doesn't decide the partition, so a probe per key would search every partition for each one |
| Several columns | 2 or more | each key on its own: all keys at once would scan every partition in full |
| Several columns | 1 | alone, planned for its key |

So a root of 64 partitions switches at 16 documents and one of 512 at 128. The cut is where each key on its own first ties or wins, measured on Postgres 16 and 18: at 512 documents a statement over 64 partitions or more it took a quarter to two fifths of the time, and below the cut up to 16 times as long (2 documents a statement over 512 partitions).

Small partitions stay on all keys at once because Postgres reads a partition of a few pages whole for each probe (it takes the index from about 450 rows in 3 pages, or 8 pages of wide rows, on Postgres 14, 16 and 18 alike), so each key on its own would filter the partition once per document. The size is what Postgres has on record (`pg_class.relpages`), so a root never analysed or vacuumed counts as empty and stays on all keys at once.

**The partitions and their size are read when flusso first builds a document of the root, and again every 10 minutes.** They are the leaf partitions, through every level of sub-partitioning. A root that grows past either cut, in partitions or in pages, switches within that time, and until then is read as before. Neither changes which rows a batch finds.

When each key is looked up on its own, Postgres can only skip partitions while the statement runs, not while it plans it. That has two costs on a table of many partitions:

- **A connection's first batches plan over every partition.** Under the default `plan_cache_mode`, Postgres plans a statement about five times on a connection before it keeps the plan, and a batch's statement differs by its size (under 16 documents) and by the kinds of its keys. So each connection plans a handful of statements five times each, then reuses them. A batch of two to seven documents keyed by several columns is sent padded to eight keys, because Postgres never keeps the plan of a smaller one.
- **Each batch that looks its keys up on their own locks every partition and every partition's key index**, though it reads only the ones its keys name: about twice the root's partitions in locks, held until the statement ends. A lookup of all keys at once locks the partitions its keys fall in, a single document's one. Batches run at once, up to [`[concurrency] builds`](config-toml.md) (4 by default), so on a root of several thousand partitions they can fill Postgres's lock table: the build fails with `out of shared memory`, seen at 6,000 partitions with four sessions. Raise `max_locks_per_transaction` on the server (it needs a restart) so that it holds `2 × partitions × builds` locks beside everyone else's.

## Key types

A root table's primary key is the document id. It must be of a type flusso reads back as a key; the same types work as any relation's key or link column (`foreign_key`, `belongs_to` `column`, junction keys, `via` hops, `on` pairs).

| Key type | Document id |
| --- | --- |
| `smallint`, `integer`, `bigint` | `42` |
| `numeric` | `1.5`, as stored (`1.50` stays `1.50`, a zero keeps its scale: `0.00`); `NaN`, `Infinity`, `-Infinity` |
| `real`, `double precision` | `1.5`, `-0`; `inf`, `-inf`, `NaN` |
| `boolean` | `true` |
| `text`, `varchar`, `char(n)`, `name`, `citext` | the text; `char(n)` keeps its padding (`ab `) |
| `uuid` | `00000000-0000-0000-0000-00000000000a` |
| `bytea` | `\x01ab`, the Postgres hex form |
| `date` | `2024-02-29`, `+10000-01-01`; `infinity`, `-infinity` |
| `time` | `10:00:00`, `23:59:59.500` |
| `timestamp` | `2024-02-29 10:00:00`, `2024-02-29 10:00:00.500`, `+10000-01-01 10:00:00`; `infinity`, `-infinity` |
| `timestamptz` | `2024-02-29T10:00:00+00:00`: RFC 3339, in UTC; `infinity`, `-infinity` |

- **A domain** counts as its base type: a domain over `integer` is an `integer` key.
- **A BC date** counts years from zero, as ISO 8601 does: 15 March 44 BC is `-0043-03-15`. A year past 9999 carries a `+`.
- **Fractional seconds** have three, six or nine digits, as many as the value needs.
- **Session settings don't change an id.** Queries render each key in a form no setting changes, every SQL connection sets `DateStyle` and `TimeZone` when it opens, and the replication connection sets `DateStyle`, `TimeZone`, `bytea_output` and `extra_float_digits` itself before it streams; a server that refuses one fails the stream with an error naming it, and flusso retries with backoff.
- **An id OpenSearch can't take**, such as an empty-string key or one longer than 512 bytes: see [Document ids](sink-opensearch.md#document-ids) on the OpenSearch sink.

### A link spelled differently

A link column can hold a value equal to its parent's key but written differently: `AB` for a `citext` key `Ab`, `1.500` for a `numeric` `1.5`, `-0` for a float `0`, or any text under a nondeterministic collation. The document it rebuilds is still the parent's own, under the parent's stored key: flusso reads that key back from the root table.

That costs one query per change and link column, for a root key whose equal values can be written differently (`numeric`, `real`, `double precision`, `citext`, a nondeterministic collation), and for a link column of another type than the key it names. Indexes on the same root that reach it through the same link column share that query when they name the same parent rows. Every other key costs nothing extra.

### A link of another type

A link column (`foreign_key`, `belongs_to` `column`, a junction key, a `via` hop's `foreign_key`, either side of an `on` pair) may be of another type than the key it names, as long as Postgres compares the two with `=`. `flusso check` asks Postgres, so the rule is exactly that: any pair Postgres compares with `=` works, and a domain counts as its base type. The common cases:

| Key | Links it compares with |
| --- | --- |
| `smallint`, `integer`, `bigint`, `numeric`, `real`, `double precision` | any of these |
| `text`, `varchar`, `char(n)`, `name`, `citext` | any of these |
| `date`, `timestamp`, `timestamptz` | any of these |
| any other type | its own type, and any other Postgres compares it with: `oid` and `regclass` with the integers, `"char"` with the text types, `time`, `timetz` and `interval` with each other, `inet` with `cidr`, `bit` with `bit varying` |

- **Compared as the join compares them.** A change is traced to the documents the document query's join reads: `char(5)` against `text` drops the padding, `integer` against `bigint` compares the numbers.
- **A link no key can equal matches no parent.** A `bigint` link past the `integer` range, a `numeric` `NaN` or fraction against an integer key, an infinite timestamp against a `date` key, text longer than a `char(n)` key: the row joins nothing, and a change to it rebuilds only the documents it names itself. The engine doesn't stop on it, in the backfill or live.
- **A pair Postgres can't compare fails every build.** `text` against `uuid`, `integer` against `text`, `bytea` against anything else, `time` against `timestamp`: the document query can't be planned, whatever the rows hold. `flusso check` reports it as `link_type_mismatch` on the relation's field, and [`run` refuses to start](checks.md#validation-at-start). Change one column's type, or join through a column of the key's type.

### Unsupported key types

Any other type (`inet`, an enum, `money`, `json`, `jsonb`, a range, …) reads back as no key, so the backfill would index no row and no change on a related table would reach a document: `flusso check` reports it as `unsupported_key_type` under `primary_key`, and [`run` refuses to start](checks.md#validation-at-start). A relation table keyed by such a type still works as a leaf (a `belongs_to` target, a `has_many` child, a `many_to_many` far table); a change two levels below it can't be traced through it.

## Updates that change nothing a document reads

An update rebuilds only the documents that read a column it changed. Bumping `last_seen_at` on a row that every document embeds, when no schema reads `last_seen_at`, writes nothing to any sink.

A column counts as read by a part of the document when it is:

| Read through | Columns |
| --- | --- |
| The root row's own document | its fields, the index `filters`, the `soft_delete` column and its `when` |
| A join | its fields, `filters`, `order_by`, the link (`foreign_key`), and the `related` side of its [`on`](joins.md#on) pairs |
| An aggregate | its input column (`sum`/`avg`/`min`/`max`), `filters`, the link, and the `related` side of its `on` pairs |
| An aggregate's `via` hop | the hop's `foreign_key`, `filters`, the `related` side of its `on` pairs, and the `local` side of the next hop's (or the aggregate's own, after the last hop) |
| A `many_to_many` junction | `left_key`, `right_key`, and `through.filters` |
| Any of them | the table's primary key, a nested `belongs_to`'s `column`, and the `local` side of the `on` pairs of the relations nested in it (the root row too) |

- A column reached only through `filters` or `order_by` counts: changing it can move the row in or out of the document.
- A `raw` filter can read any column of any table its SQL can name (the root row as `root`, a junction, an enclosing level), so an index with a `raw` filter anywhere (root `filters`, `soft_delete.when`, any join's or aggregate's `filters`, `through.filters`, a `via` hop's `filters`) rebuilds on every update, as it always has.
- Each part is checked on its own. Changing a field the root projects rebuilds the row's own document but not the parents that embed it, unless they read it too.
- Inserts and deletes always rebuild.

The comparison needs the update's old row, so it applies only to tables under `REPLICA IDENTITY FULL`, which flusso sets on every table an index reads by default (see [Replica identity](#replica-identity)). On a table left short of it, every update rebuilds.

- `USING INDEX` logs only the index's columns, so every update there rebuilds. flusso [keeps](#replica-identity) such an identity when it carries the parent links.
- A large value Postgres keeps out of line (TOAST) and the update didn't touch counts as unchanged.
- Values are compared as values, not as text: a `numeric` whose scale alone changes (`1.0` → `1.00`) rebuilds nothing, so the document keeps the old scale until something it reads changes.
- A join with a `limit` but no `order_by` that orders its rows totally picks rows in physical order. After a skipped update the document keeps its selection, where a rebuild might have picked different rows. Give a limited join a total `order_by` (end it with a unique column).
- An update to a partitioned table always rebuilds, whatever you set. `ALTER TABLE … REPLICA IDENTITY FULL` on a partitioned parent doesn't reach its partitions, each partition logs its old rows by its own identity, and the stream can't show which identity logged a row, so flusso doesn't compare them. There is nothing to set for this; the partitions flusso sets still serve [deleted and re-parented rows](#deleted-and-re-parented-rows).

## Example

```toml
[source]
type = "postgres"
connection_url = { env = "PG_URL" }
manage_publication = false
slot = "search"
ssl_mode = "verify-full"
ssl_root_cert = "/etc/ssl/rds-ca.pem"
```
