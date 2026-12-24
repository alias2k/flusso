# Upgrade to 0.21

0.21 notices connections to Postgres that died without closing, reports a source query that runs too long, and opens its SQL connections itself, on tokio-postgres instead of sqlx. Each change below links to its section.

**Check before upgrading**

- **`PG*` variables and `~/.pgpass` are no longer read** (breaking for whoever relies on one): the connection URL says everything: [The URL is the whole connection](#the-url-is-the-whole-connection).
- **flusso holds one more Postgres connection**, for a heartbeat: [One more Postgres connection](#one-more-postgres-connection).
- **Behind PgBouncer**, `extra_float_digits` joins the settings a transaction-mode pool doesn't keep, and `ignore_startup_parameters` no longer needs it: [Behind PgBouncer](#behind-pgbouncer).

- **An index being backfilled is tuned for loading** (`async` translog, a larger flush threshold, no replicas, until its seed), and a node restart during a backfill starts that index's backfill over: [Backfill tuning](#backfill-tuning).

**Running flusso**

- **A connection that dies without closing is noticed within 45 s** and replaced, where flusso used to stay `live` and index nothing; one dying alone mid-query fails within 30 s, where it read as a slow query for two hours: [Silent connections are noticed](#silent-connections-are-noticed).
- **A source query past 30 s is reported**, in the log, `/status`, a metric, an alert and both dashboards: [A slow source query is reported](#a-slow-source-query-is-reported).
- **The slot of a flusso that vanished is free within 30 s**, whatever the server's `wal_sender_timeout`: [The slot is freed within 30 s](#the-slot-is-freed-within-30-s).
- **0.20's `PGHOSTADDR` refusal is gone**: [PGHOSTADDR is no longer refused](#pghostaddr-is-no-longer-refused).
- **Errors from Postgres read as Postgres wrote them**, with its detail and hint: [Error messages](#error-messages).
- **sqlx's log lines are gone**, notices have a new target, and the driver stays at `info`: [Log lines](#log-lines).
- **Postgres sees other statement names and a few statements per new connection**: [What Postgres sees](#what-postgres-sees).
- **A backfill into a new index writes no delete for a row its filters leave out**, and an unseeded index starts from an empty copy after a lost slot: [Backfills skip rows that are no documents](#backfills-skip-rows-that-are-no-documents).
- **Of several indexes backfilling, the smallest are built and seeded first**: [Small indexes are seeded first](#small-indexes-are-seeded-first).
- **A backfill sends more bulk requests at once**, as many as the OpenSearch cluster's processors suggest, up to 16: [Backfill writes follow the cluster](#backfill-writes-follow-the-cluster).
- **A backfill sends no `refresh=true`**: its documents become searchable with the seed, where 0.20 also refreshed at a page with nothing queued behind it: [A backfill forces no refresh](#a-backfill-forces-no-refresh).
- **Every bulk request asks OpenSearch for errors only**, and a delete of a missing document is no longer a rejection: [Bulk answers are read by position](#bulk-answers-are-read-by-position).

**Code that embeds the crates**

- **`WalChangeCapture` takes the document builder's connection health**, so one heartbeat watches both: [Sharing the connection health](#sharing-the-connection-health).
- **A binary that embeds the source adds the driver's log filter**: [Keeping row values out of the log](#keeping-row-values-out-of-the-log).
- **`DocumentBuilder::keys`, `Request::Backfill` and `Records` changed shape**: [Key pages and backfill requests](#key-pages-and-backfill-requests).
- **`Sink::backfill_writes` and `Observer::on_backfill_writes` are new**, both with defaults: [Backfill writes follow the cluster](#backfill-writes-follow-the-cluster).

## The URL is the whole connection

**What changed.** flusso's SQL connections read no libpq environment variable and no password file. Up to 0.20 they filled in any part the URL left out from `PGHOST`, `PGPORT`, `PGUSER`, `PGPASSWORD`, `PGDATABASE`, `PGSSLMODE`, `PGSSLROOTCERT`, `PGSSLCERT`, `PGSSLKEY`, `PGAPPNAME`, `PGOPTIONS` or `~/.pgpass`, while the replication stream read none of them. Now both connect with exactly what the URL and the `ssl_*` keys say: [Environment variables and password files](../reference/source-postgres.md#environment-variables-and-password-files).

**Who is affected.** A deployment that keeps a part of its connection outside the URL: a password in `PGPASSWORD` or `~/.pgpass`, a `PGSSLMODE=verify-full`, a CA in `PGSSLROOTCERT`.

**What to do.** Move each into the config. flusso warns at start, once, naming every variable it finds set and the URL key that replaces it (`flusso's SQL connections do not read these libpq variables …`). Mind TLS above all: an ignored `PGSSLMODE=verify-full` still connects, at `prefer`, verifying nothing.

```toml
[source]
type = "postgres"
ssl_mode = "verify-full"
ssl_root_cert = "/etc/flusso/ca.pem"

[source.connection_url]
host = "db.internal"
database = "app"
user = "flusso"
password = { env = "PGPASSWORD" }
```


## Backfill tuning

**What changed.** An OpenSearch sink now gives a generation that is still being backfilled `index.translog.durability = async`, an `index.translog.flush_threshold_size` of `1gb` and no replicas. Before the index is seeded it sets each back to its configured value and flushes. A shard that restarted meanwhile can have lost acknowledged writes, so flusso records each shard's primary term and never seeds a generation whose term moved: it builds the index again from the first row. The whole of it: [Backfill tuning](../reference/sink-opensearch.md#backfill-tuning).

**Who is affected.** Every deployment with an OpenSearch sink that backfills; it is on by default. Mind these:

- **A node restart during a backfill** (a rolling upgrade of the cluster) throws away that index's backfill so far, where 0.20 resumed from its checkpoint.
- **With replicas configured**, a freshly seeded index is `yellow` until OpenSearch has copied them: the seed doesn't wait.
- **The role needs `cluster:monitor/state` and `indices:admin/flush`** (the flush on flusso's indexes) for the tuning; 0.20 used neither. Without one of them nothing fails: flusso asks for both before it tunes an index, and backfills it with its configured settings, with a warning, when the cluster refuses. The same goes for a cluster that refuses the loading settings themselves: [what the tuning needs](../reference/sink-opensearch.md#what-the-tuning-needs-from-the-cluster).
- **An index template that sets `index.translog.durability = async`** on flusso's indexes keeps them untuned, and as they are. Repeat the setting in `index_settings` to have them tuned.

**What to do.** Nothing, to take it. To keep 0.20's behaviour, set `backfill_tuning = false` on the sink:

```toml
[sinks.primary]
type = "opensearch"
url = "https://search.internal:9200"
backfill_tuning = false
```

**Before going back to 0.20**, let running backfills finish, or start 0.21 once with `backfill_tuning = false`: 0.20 doesn't know the loading settings and would seed a generation that still has them.

## One more Postgres connection

**What changed.** flusso asks `SELECT 1` every 10 s on a connection of its own, and on a second one for up to 10 s while the first doesn't answer. When the replication stream says nothing for 30 s, it asks Postgres whether it still serves the stream on one of the two connections it already keeps for the slot and the slot lag. With the default `builds = 4` it holds at most 10 SQL connections beside the replication stream, 9 before: [the list](../reference/source-postgres.md#connections-flusso-holds).

**Who is affected.** A role with a tight `CONNECTION LIMIT`, a server near `max_connections`, a small PgBouncer pool.

**What to do.** Leave room for one more.

## Silent connections are noticed

**What was wrong.** When a router, a NAT or a firewall dropped flusso's connections without closing them, or the server froze, flusso kept waiting on them (issue #376). `phase` stayed `live` and `/readyz` `200` while nothing was indexed, until someone restarted it.

**What changed.**

- **The replication stream** ends with `the replication stream went silent: …` once Postgres has said nothing for 30 s and no longer serves it. flusso reconnects as after any source failure: `phase` is `starting` and `/readyz` `503` until it follows the source again. Opening the stream gives up after 30 s too.
- **SQL queries** running when the connections go silent fail and are run again.
- **One SQL connection dying alone** in the middle of a query, while the others answer, fails within 30 s and its query is run again (issue #609). Every connection now carries TCP keepalive and, on Linux, `TCP_USER_TIMEOUT`, so the operating system gives up on a dead path; before, it waited about two hours and the query read as slow. Behind PgBouncer or a TCP proxy the pooler answers the probes, so a link dying behind it still reads as slow: [Postgres isn't running the query](watch-it-run.md#postgres-isnt-running-the-query).

A quiet database isn't a silent one: Postgres pings an idle stream every 15 s. The details are in [Silent connections and slow queries](../reference/source-postgres.md#silent-connections-and-slow-queries).

**What to do.** Nothing. A workaround that restarts flusso when it stops indexing can go. There is nothing to configure.

## A slow source query is reported

**What changed.** A query on Postgres that has run for 30 s is left running, as before, and now shows:

| Where | What |
| --- | --- |
| The log | a warning, `a source query is slow. It is left running: …`, repeated every minute |
| [`/status`](../reference/http.md#get-status) | `slow_query`: `null`, or `seconds` and `purpose` |
| [`/metrics`](../reference/metrics.md) | `flusso_source_slow_query_seconds`, `0` while none is slow |
| Alerts | `FlussoSlowQuery`, in `dev/prometheus/rules/flusso.rules.yml` and the Helm chart's `prometheusRule` |
| Dashboards | a panel in Grafana's, an amber problem on flusso's own |

`/readyz` stays `200`.

**Who is affected.** Tooling that refuses unknown fields in `/status`. A chart with `prometheusRule.enabled`, which gains the alert.

**What to do.** Copy the new rule if you keep your own copy of the rules. When it fires, follow [A source query is slow](watch-it-run.md#a-source-query-is-slow).

## The slot is freed within 30 s

**What changed.** flusso sets `wal_sender_timeout` to 30 s on its replication session, over what the server or the role sets (60 s by default, off at `0`). When a flusso disappears without closing its connection, because its host died or the network dropped it, Postgres ends that session and frees the slot within 30 s, so the next flusso can take it.

**What to do.** Nothing.

## Behind PgBouncer

**What changed.** The settings flusso's SQL connections need are `SET` on each new connection, not sent at startup:

- **`ignore_startup_parameters = extra_float_digits` is no longer needed.** No connection sends a startup parameter PgBouncer refuses. Keeping it does no harm.
- **`extra_float_digits` joins `bytea_output` and `jit`**: the connections that build documents set it to `2`, and in transaction mode it stays on whichever server connection ran the `SET`, reaching other clients of the pool too. `DateStyle` and `TimeZone` are `SET`s as well, and PgBouncer keeps those for flusso.
- **`max_prepared_statements = 0` fails later.** The start used to stop with `prepared statement "sqlx_s_1" already exists`. Now `check` and the start pass and queries fail now and then with `prepared statement "s…" does not exist`. The requirement is unchanged: above `0`.

**Who is affected.** flusso behind PgBouncer in transaction mode.

**What to do.** On Postgres 10 or 11, or with `extra_float_digits` at `0` or below on the database or role, set it on flusso's role, or a document's floats can come out with other digits on another server connection and be rewritten for nothing:

```sql
ALTER ROLE flusso SET extra_float_digits = 2;
```

On Postgres 12 and later at the default, nothing. The details: [Behind PgBouncer](../reference/source-postgres.md#behind-pgbouncer).

## PGHOSTADDR is no longer refused

**What changed.** 0.20 refused to start while `PGHOSTADDR` named another address than the connection URL's host, since its SQL connections followed the variable and the replication stream didn't. Nothing reads it now, so nothing refuses it.

**What to do.** An `env -u PGHOSTADDR` wrapper can go. To connect to an address, write it as the URL's host.

## Error messages

**What changed.** An error Postgres returns reads as Postgres wrote it, with its `DETAIL` and `HINT` lines when it sends them. The connection errors are flusso's own:

| Up to 0.20 | 0.21 |
| --- | --- |
| `error returned from database: <message>` | `<message>`, then `DETAIL: …` and `HINT: …` lines |
| `pool timed out while waiting for an open connection` | `no connection free in the pool within 30s`, or the last error opening one, such as `connecting to db.internal:5432: Connection refused` |
| `error communicating with database: …` | `connection closed: …`, with the cause, or `the connections to the source went silent: …` |

Wrapping text flusso adds (`failed to set REPLICA IDENTITY FULL on …`, `connecting to Postgres`) is unchanged. `/status`'s `last_error` and the designer's *Test connection* show the new texts.

**Who is affected.** An alert or a log search matching sqlx's wording.

**What to do.** Match Postgres's message, or the SQLSTATE you care about, instead.

## Log lines

**What changed.**

- **sqlx's lines are gone**: the `slow statement: execution time exceeded alert threshold` warnings (target `sqlx::query`), the `acquired connection, but time to acquire exceeded slow threshold` ones (`sqlx::pool::acquire`), and every statement at `debug`. A slow query is [reported](#a-slow-source-query-is-reported) instead.
- **Notices log under `flusso::postgres::notice`**, at the same levels as under `sqlx::postgres::notice`.
- **The driver, `tokio_postgres`, stays at `info`** unless `RUST_LOG` names it, since at `debug` it logs row values.
- **New lines** about connections: `a source connection failed`, `the source closed a connection`, `a source connection closed`, and the warning naming ignored `PG*` variables. What each means: [Read the source's log lines](watch-it-run.md#read-the-sources-log-lines).

**Who is affected.** A `RUST_LOG` filter or a log pipeline that names `sqlx` targets.

**What to do.** Replace `sqlx::postgres::notice` with `flusso::postgres::notice`; drop the other `sqlx` directives. [Logging](../reference/environment.md#logging-and-telemetry) has the levels.

## What Postgres sees

**What changed.** The document, lookup and catalog statements are the same texts. Around them:

- **Prepared statements are named `s1`, `s2`, …**, not `sqlx_s_1`, still prepared once per connection and kept up to 100.
- **Each new connection but the heartbeat's runs its setup**: `SET DateStyle`, `SET TimeZone` and `SELECT pg_backend_pid()`, plus `SET extra_float_digits`, `SET bytea_output` and `SET jit = off` on the ones that build documents. The heartbeat's connection sends only `SELECT 1`. They show in `pg_stat_statements` and under `log_statement = 'all'`. sqlx's own `pg_type` lookups are gone; a `citext` or enum key shows the driver's type lookup once per connection instead.
- **A query flusso gives up on is cancelled.** It closes the connection and sends a cancel request, so the server log shows `canceling statement due to user request`. sqlx left it running.
- **`statement-cache-capacity=0`** in the URL prepares, runs and closes each statement, rather than using the unnamed statement.

**What to do.** Nothing, unless a monitor counts statements by name.

## Bulk answers are read by position

**What changed.**

- **Every `_bulk` request carries `filter_path=errors,took,items.*.status,items.*.error`.** OpenSearch answers each document with its status, and its error when it has one, in the order sent: [What flusso asks back](../reference/sink-opensearch.md#retries).
- **An answer that reports failures for another number of documents than the request held fails the write** at once, with no bulk retry: the sink restarts with its backoff and the batch is delivered again. Up to 0.20 flusso matched such an answer by the index and id it carried, which the filter leaves out.
- **A delete of a document OpenSearch doesn't hold is no longer a rejection.** OpenSearch answers it `404` with no error. Up to 0.20, when the same request held a real failure, that delete was reported as rejected too: quarantined under `on_error = "skip"`, its lane parked under `stop`.

**Who is affected.** A proxy or gateway in front of OpenSearch that matches `_bulk` by its exact URL, drops query parameters or rewrites the answer. An alert on quarantined documents may count fewer.

**What to do.** Let the proxy pass the parameter and the answer through unchanged. Otherwise nothing.

## Sharing the connection health

**What changed.** `source_postgres::SourceHealth` is new: whether the source's SQL connections answer, and which query is slow. Each one runs a heartbeat of its own.

**Who is affected.** Code that builds a `WalChangeCapture` and a `PgDocumentBuilder` itself.

**What to do.** Hand the builder's to the capture. Without it, each keeps a heartbeat connection, and the builder's slow queries aren't reported.

```rust
let capture = WalChangeCapture::new(replication, sql_url)
    .with_source_health(builder.health());
```

`ChangeCapture` has a new method, `slow_query()`, which answers `None` by default.

## Keeping row values out of the log

**What changed.** The source's SQL connections run on tokio-postgres, which logs every bound parameter at `debug`: row values. `flusso` and `flusso-design` filter it to `info`; a binary of your own that embeds `source_postgres` doesn't, unless it asks.

**Who is affected.** A program that builds a `PgDocumentBuilder` or a `WalChangeCapture` and logs at `debug`.

**What to do.** Add `source_postgres::QUIET_DRIVER_LOGS` to the filter unless `RUST_LOG` names the driver itself:

```rust
let rust_log = std::env::var("RUST_LOG").unwrap_or_else(|_| "info".into());
let mut filter = EnvFilter::new(&rust_log);
if !source_postgres::names_the_driver(&rust_log) {
    filter = filter.add_directive(source_postgres::QUIET_DRIVER_LOGS.parse()?);
}
```

Server notices log under `source_postgres::NOTICE_TARGET`.

## Backfills skip rows that are no documents

**What was wrong.** A backfill built every row of the root table. For each row the index's root `filters` leave out, or its `soft_delete` marks, it sent a delete for a document that was never indexed (issue #667).

**What changed.**

- **A backfill into a physical index flusso just created skips those rows.** Nothing is built and no delete is sent for them. That covers a first start, a reindex, a schema change and a dropped slot.
- **Every other backfill is unchanged.** One that continues after a restart, one into an index that already existed, the rebuild of a detached index, any backfill of an index with a `raw` root filter or soft-delete condition, and any backfill of the `stdout` sink read every row and send the deletes, since those deletes are what corrects an index that already holds documents. [Capture](../reference/source-postgres.md#capture) has the list.
- **After a lost slot, an unseeded index that holds documents starts from an empty copy.** Its backfill goes into a new generation; reads stay on the old one until the seed, which drops it. Before, it was backfilled in place and kept the documents of rows deleted while the slot was gone. See [Recover from a dropped slot](dropped-slot.md#options-and-variations).

**Who is affected.** Indexes with root `filters` or `soft_delete`: fewer deletes and a shorter backfill. A consumer of the `stdout` sink sees no change.

**What to do.** Nothing.

## Small indexes are seeded first

**What changed.** When several indexes backfill at once, a free build slot goes to the index with the fewest documents left, and each sink writes an index whose last backfill batch is delivered before the others'. Before, the indexes took turns batch by batch, so a small index waited a round of every other index for each of its batches. Every fourth such slot still goes to another backfill (the one that waited longest when building, the next in turn when writing), so a large index keeps moving. The rule and its limits: [`[concurrency]`](../reference/config-toml.md#concurrency).

**Who is affected.** A deployment that backfills or reindexes several indexes of different sizes together. One index, and live indexing, are unchanged.

**What to do.** Nothing. The whole backfill takes as long as before; the small indexes are searchable earlier in it. On Postgres the order uses each table's row count from the planner's statistics: one more catalog read per index at the start of its backfill, and `ANALYZE` after a bulk load makes the order exact from the first batch.

## Backfill writes follow the cluster

**What changed.** Up to 0.20 a sink ran `[concurrency] writes` bulk requests at once (4 by default) whatever it wrote. Now backfill pages have their own number. With neither `writes` nor `backfill_writes` set, an OpenSearch sink reads its data nodes' processors and runs twice those of the smallest node, at least 4 and at most 16; live changes still never take more than `writes`. A deployment that sets `writes` keeps that number for backfill pages too. On a rig with OpenSearch on 4 processors a backfill of 7.75M documents ran at 59,371 documents a second with 4 writes and about 81,000 with 8. The whole of it: [Backfill writes](../reference/config-toml.md#backfill-writes).

**Who is affected.** Only a deployment that sets **neither** `writes` nor `backfill_writes` (no `[concurrency]` key of either name, no `--writes` or `--backfill-writes`, no `FLUSSO_WRITES` or `FLUSSO_BACKFILL_WRITES`), with an OpenSearch sink on a cluster whose smallest data node has more than 2 processors: its backfills and reindexes send up to 16 bulk requests at once, where they sent 4. A cluster of 1 or 2 processors keeps 4. Live indexing is unchanged. Such a deployment's sink sends one more request per staging, `GET /_nodes/data:true/os`, which needs `cluster:monitor/nodes/info`. A deployment that sets `writes`, to any value, is not affected: its backfill pages are written `writes` at once as on 0.20 and the request is not sent.

**What to do.**

- **Nothing**, when the cluster has room: backfills get faster.
- **To keep 0.20's behaviour**, set `writes` (`[concurrency] writes = 4`, `--writes 4` or `FLUSSO_WRITES=4`), or set `backfill_writes` to the same value. Do it when a backfill makes the cluster answer `429` (the sink then restarts with `… still refused as busy`), or when it shares the cluster with search traffic that a faster backfill slows.
- **A role without `cluster:monitor/nodes/info`** keeps `writes` for backfill, with one warning naming the permission. Grant it, or set `backfill_writes`. A service that doesn't expose the request gets one warning saying so, with the status.
- **A deployment that sets `writes` and wants more backfill writes** sets `backfill_writes` too.
- **A cluster slow to answer** holds a start up by at most 2 seconds for this read, and keeps `writes` for backfill until a later staging reads it.
- **Code that implements `Sink`** may answer `backfill_writes()` with what suits its destination; the default has no opinion. `SinkEngine::with_backfill_writes(Some(n))` sets the number and skips the question; `with_writes_set(true)` says `writes` was chosen, which skips it too and keeps `writes` for backfill.

`/status` shows what each sink runs: `sinks.<name>.backfill_writes` (a stdout sink reads `ordered`: it writes one item at a time, as before).

## A backfill forces no refresh

**What changed.** A copy being backfilled has automatic refresh off until its seed (it is created with `refresh_interval: -1`), in 0.20 as now. Up to 0.20 one thing still refreshed it before the seed: a backfill page written while nothing else of its index was queued behind it carried `refresh=true`, like a live change on a quiet index. A backfill normally has its next pages queued, so that was the odd page, often the last one: a backfill of 8,000 rows forced one such refresh. Now only a live change makes a write refresh. A backfill's documents become searchable with the seed, which refreshes the index before reads move to it, as before. The rule: [Refresh](../reference/sink-opensearch.md#refresh).

**Who is affected.** One case reads differently: a backfill into the copy searches already read, which is a new index's first backfill and an index started with `--skip-backfill` and backfilled by a later start. A search during it never followed the backfill page by page. In 0.20 it found the rows written up to the last page that happened to have nothing queued behind it, which could be none of them until the end; now it finds them at the seed, or when a live change of that index is written and refreshes it. A reindex builds a copy searches don't read, so nothing changes there, and a `searchable` wait answers `backfilling` until the seed in both versions.

**What to do.** Nothing, unless something searches an index during its first backfill and counted on those partial results: wait for the index to read `seeded` in [`/status`](../reference/http.md), or read by id. Code that drives a `Sink` through the engine sees `CaughtUp::No` on every write of backfill pages. A live write that a page followed still gets a caught-up write once nothing of its index is being written: when the page lands, when a stop skips it, or when its lane parks on it.

## Key pages and backfill requests

**What changed.**

- **`DocumentBuilder::estimated_keys` is new**, with a default that answers `None`: about how many keys a walk of an index reads. A builder that knows cheaply may answer; a decorator forwards it.
- **`DocumentBuilder::keys` takes a `KeyScope` and answers a `KeyPage { keys, read_through, ended }`.** `KeyScope::Documents` may leave out keys whose rows are no documents; `KeyScope::Every` must return every key. A page may hold fewer than `limit` keys, even none, without the walk being over.
- **`Request::Backfill` has `from_empty`.** A sink engine sets it when the staging that asks created the target and the walk starts at its first key.
- **`Sink::start_empty` is new**, with a default that does nothing, and **`Records::start_empty_as` is required**.

**Who is affected.** Code that implements `DocumentBuilder`, `Sink` with `Records`, or builds a `Request::Backfill` itself.

**What to do.**

- **A builder that pages every key** returns `KeyPage::of(keys, limit)` and ignores the scope.
- **A decorator** forwards the scope and returns the inner page as it is.
- **Code that walks keys** continues after `read_through`, not after the last key, and stops on `ended`, not on a short page.
- **A hand-built request** sets `from_empty: false`, which keeps the old behaviour.
- **A `Records` implementation** writes `start_empty_as` as it writes its other stamped marker writes.

## Related

- [Source: Postgres](../reference/source-postgres.md#silent-connections-and-slow-queries)
- [Behind PgBouncer](../reference/source-postgres.md#behind-pgbouncer)
- [Watch it run](watch-it-run.md)
- [Upgrade to 0.20](upgrade-to-0-20.md)
