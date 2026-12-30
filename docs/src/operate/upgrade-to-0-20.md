# Upgrade to 0.20

0.20 notices connections to Postgres that died without closing, reports a source query that runs too long, opens its SQL connections itself on tokio-postgres instead of sqlx, tunes and orders backfills for speed, makes `/status` say what each sink found of each index, gives the visual designer a program of its own, and updates every dependency. Each change below links to its section.

**Check before upgrading: running flusso**

- **`flusso design` is now `flusso-design`** (breaking), a program you install on its own: [The designer is its own program](#the-designer-is-its-own-program).
- **The image is on Debian 13**, which matters to an image built on top of one: [The image is on Debian 13](#the-image-is-on-debian-13).
- **Script time zones follow IANA 2026f**: Cuba's offset changes from 2026-11-01 on, and some Brazilian zones' in 1965 and 1966; values already indexed stay as they are: [Time zones follow IANA 2026f](#time-zones-follow-iana-2026f).

**Check before upgrading: Postgres**

- **`PG*` variables and `~/.pgpass` are no longer read** (breaking for whoever relies on one): the connection URL says everything: [The URL is the whole connection](#the-url-is-the-whole-connection).
- **flusso holds one more Postgres connection**, for a heartbeat: [One more Postgres connection](#one-more-postgres-connection).
- **Behind PgBouncer**, `extra_float_digits` joins the settings a transaction-mode pool doesn't keep, and `ignore_startup_parameters` no longer needs it: [Behind PgBouncer](#behind-pgbouncer).

**Check before upgrading: OpenSearch and backfills**

- **An index being backfilled is tuned for loading** (`async` translog, a larger flush threshold, no replicas, until its seed), and a node restart during a backfill starts that index's backfill over: [Backfill tuning](#backfill-tuning).

**Check before upgrading: tooling that reads `/status`**

- **Index states in `/status` say what each sink found** (breaking for tooling that reads them): four new states, `unseeded`, `live_only`, `detached` and `disabled`; `pending` only while the sink hasn't said; and a sink's phase follows them in two more cases: [Index states say what each sink found](#index-states-say-what-each-sink-found).

**Running flusso**

- **A `json` value holding the key `$serde_json::private::RawValue` is indexed as written**; some used to crash flusso or stall their index: [A JSON key that crashed flusso](#a-json-key-that-crashed-flusso).
- **JSON flusso can't read no longer stalls an index set to `skip`**; its document is left out instead: [JSON flusso can't read is decided by on_error](#json-flusso-cant-read-is-decided-by-on_error).
- **Three kinds of row that stalled their index no longer do**, an integer overflow in an aggregate among them: [Values that stalled an index](#values-that-stalled-an-index).
- **The `flusso` binary is built for speed and allocates with mimalloc**, so it is larger and its memory use isn't 0.19's: [A binary built for speed](#a-binary-built-for-speed).

**Postgres**

- **A connection that dies without closing is noticed within 45 s** and replaced, where flusso used to stay `live` and index nothing; one dying alone mid-query fails within 30 s, where it read as a slow query for two hours: [Silent connections are noticed](#silent-connections-are-noticed).
- **A source query past 30 s is reported**, in the log, `/status`, a metric, an alert and both dashboards: [A slow source query is reported](#a-slow-source-query-is-reported).
- **The slot of a flusso that vanished is free within 30 s**, whatever the server's `wal_sender_timeout`: [The slot is freed within 30 s](#the-slot-is-freed-within-30-s).
- **The `PGHOSTADDR` refusal of 0.20's nightly builds is gone**: [PGHOSTADDR is no longer refused](#pghostaddr-is-no-longer-refused).
- **Errors from Postgres read as Postgres wrote them**, with its detail and hint: [Error messages](#error-messages).
- **sqlx's log lines are gone**, notices have a new target, and the driver stays at `info`: [Log lines](#log-lines).
- **Postgres sees other statement names and a few statements per new connection**: [What Postgres sees](#what-postgres-sees).

**OpenSearch and backfills**

- **A backfill into a new index writes no delete for a row its filters leave out**, and an unseeded index starts from an empty copy after a lost slot: [Backfills skip rows that are no documents](#backfills-skip-rows-that-are-no-documents).
- **Of several indexes backfilling, the smallest are built and seeded first**: [Small indexes are seeded first](#small-indexes-are-seeded-first).
- **A backfill sends more bulk requests at once**, as many as the OpenSearch cluster's processors suggest, up to 16: [Backfill writes follow the cluster](#backfill-writes-follow-the-cluster).
- **A backfill's bulk requests hold more**, sized from the cluster's heap, and a backfill sends fewer at once while the cluster answers `429` or `503`: [Backfill writes are larger and ease off](#backfill-writes-are-larger-and-ease-off).
- **A backfill sends no `refresh=true`**: its documents become searchable with the seed, where 0.19 also refreshed at a page with nothing queued behind it: [A backfill forces no refresh](#a-backfill-forces-no-refresh).
- **Every bulk request asks OpenSearch for errors only**, and a delete of a missing document is no longer a rejection: [Bulk answers are read by position](#bulk-answers-are-read-by-position).

**Code that embeds the crates**

- **`flusso-query`'s `diesel-async` feature needs diesel-async 0.10** and diesel 2.4 (breaking), `flusso-script`'s `Zone::Named` holds jiff 1's `TimeZone` (breaking), and the crates need newer `serde_json`, `rustls` and `webpki-root-certs`: [Dependencies of the crates](#dependencies-of-the-crates).
- **A response `flusso-query` can't parse is `Error::Decode`**, no longer `Error::Http` (breaking for code that matches or retries on it): [Unreadable responses are Error::Decode](#unreadable-responses-are-errordecode).
- **`DocumentBuilder::keys`, `Request::Backfill` and `Records` changed shape**: [Key pages and backfill requests](#key-pages-and-backfill-requests).
- **`Sink::backfill_capacity`, `Observer::on_backfill_writes` and `Observer::on_backfill_bulk` are new**, all with defaults; `stream::Hold::new` takes another guard type, and a sink can say it was answered busy: [Backfill writes are larger and ease off](#backfill-writes-are-larger-and-ease-off).
- **`WalChangeCapture` takes the document builder's connection health**, so one heartbeat watches both: [Sharing the connection health](#sharing-the-connection-health).
- **A binary that embeds the source adds the driver's log filter**: [Keeping row values out of the log](#keeping-row-values-out-of-the-log).

## The designer is its own program

**What changed.** The visual designer left the `flusso` binary. It's a program and a Docker image of its own, with the same flags and variables.

| Before | 0.20 |
| --- | --- |
| `cargo install flusso-cli` | `cargo install flusso-design` for the designer, or [its installer or image](../author/design-visually.md#open-the-designer) |
| `flusso design --config flusso.toml` | `flusso-design --config flusso.toml` |
| `cargo install flusso-cli --no-default-features` | `cargo install flusso-cli`: there's no designer left to leave out |
| `--features design` | gone: cargo refuses it |

**Who is affected.** Whoever opens the designer, and every script, task runner or CI job that names `flusso design` or the `design` feature. `flusso design` fails with `unrecognized subcommand 'design'`. A deployment that only runs flusso isn't affected.

**What to do.** Install `flusso-design` and rename the command. Then, if you:

- **run it on `0.0.0.0` or another address that isn't loopback**: set `FLUSSO_DESIGN_PASSWORD`, or it doesn't start ([Login](../reference/flusso-design.md#login));
- **reach it on loopback under another host name**, through a proxy say: set the password too. Without one it answers only to `localhost`;
- **have a proxy in front**: make it pass the browser's `Host` on ([Over a network](../reference/flusso-design.md#over-a-network));
- **start it in a folder that doesn't exist yet**: create the folder first. Only a missing `flusso.toml` still opens an empty project;
- **collect its traces**: it no longer exports any;
- **use the `flusso-design` crate**: `DesignOptions` has a new field, `login`.

## The image is on Debian 13

**What changed.** `alias2k/flusso` is built on Debian 13 (trixie) instead of 12 (bookworm).

**Who is affected.** An image built `FROM alias2k/flusso` that installs packages or copies in a program. One that only adds a lock or a config isn't.

**What to do.** Rebuild it, with package names and package sources that exist in Debian 13.

## Time zones follow IANA 2026f

**What changed.** The [zone database](../author/scripts/dates.md#the-rules) built into flusso moves from IANA release 2026e to 2026f. `in_zone` and `at_zone` in a [script field](../reference/scripts.md) give other results in 23 zones:

| Zones | When | Before | 0.20 |
| --- | --- | --- | --- |
| Cuba (`America/Havana`, `Cuba`) | from 2026-11-01 to 2027-03-14 | `-05` | `-04` |
| Brazil's | the night of 1965-03-31 | daylight time ends at 00:00 | it ends at 24:00 |
| Brazil's | the night of 1966-03-01 | daylight time ends at 00:00 | it ends at 01:00 |

**Who is affected.** Indexes with a script that converts to or from one of these zones, on values in those periods.

**What to do.** Nothing for new values. One already indexed keeps the old result until its row changes; to correct them all, [reindex](reindex.md).

## The URL is the whole connection

**What changed.** flusso's SQL connections read no libpq environment variable and no password file. Up to 0.19 they filled in any part the URL left out from `PGHOST`, `PGPORT`, `PGUSER`, `PGPASSWORD`, `PGDATABASE`, `PGSSLMODE`, `PGSSLROOTCERT`, `PGSSLCERT`, `PGSSLKEY`, `PGAPPNAME`, `PGOPTIONS` or `~/.pgpass`, while the replication stream read none of them. Now both connect with exactly what the URL and the `ssl_*` keys say: [Environment variables and password files](../reference/source-postgres.md#environment-variables-and-password-files).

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

## One more Postgres connection

**What changed.** flusso asks `SELECT 1` every 10 s on a connection of its own, and on a second one for up to 10 s while the first doesn't answer. When the replication stream says nothing for 30 s, it asks Postgres whether it still serves the stream on one of the two connections it already keeps for the slot and the slot lag. With the default `builds = 4` it holds at most 10 SQL connections beside the replication stream, 9 before: [the list](../reference/source-postgres.md#connections-flusso-holds).

**Who is affected.** A role with a tight `CONNECTION LIMIT`, a server near `max_connections`, a small PgBouncer pool.

**What to do.** Leave room for one more.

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

## Backfill tuning

**What changed.** An OpenSearch sink now gives a generation that is still being backfilled `index.translog.durability = async`, an `index.translog.flush_threshold_size` of `1gb` and no replicas. Before the index is seeded it sets each back to its configured value and flushes. A shard that restarted meanwhile can have lost acknowledged writes, so flusso records each shard's primary term and never seeds a generation whose term moved: it builds the index again from the first row. The whole of it: [Backfill tuning](../reference/sink-opensearch.md#backfill-tuning).

**Who is affected.** Every deployment with an OpenSearch sink that backfills; it is on by default. Mind these:

- **A node restart during a backfill** (a rolling upgrade of the cluster) throws away that index's backfill so far, where 0.19 resumed from its checkpoint.
- **With replicas configured**, a freshly seeded index is `yellow` until OpenSearch has copied them: the seed doesn't wait.
- **The role needs `cluster:monitor/state` and `indices:admin/flush`** (the flush on flusso's indexes) for the tuning; 0.19 used neither. Without one of them nothing fails: flusso asks for both before it tunes an index, and backfills it with its configured settings, with a warning, when the cluster refuses. The same goes for a cluster that refuses the loading settings themselves: [what the tuning needs](../reference/sink-opensearch.md#what-the-tuning-needs-from-the-cluster).
- **An index template that sets `index.translog.durability = async`** on flusso's indexes keeps them untuned, and as they are. Repeat the setting in `index_settings` to have them tuned.

**What to do.** Nothing, to take it. To keep 0.19's behaviour, set `backfill_tuning = false` on the sink:

```toml
[sinks.primary]
type = "opensearch"
url = "https://search.internal:9200"
backfill_tuning = false
```

**Before going back to 0.19**, let running backfills finish, or start 0.20 once with `backfill_tuning = false`: 0.19 doesn't know the loading settings and would seed a generation that still has them.

## Index states say what each sink found

The same change is in 0.19 from 0.19.4 on; this section applies when you come from 0.19.3 or earlier.

**What was wrong.** A sink that started with some indexes seeded and others to backfill showed the seeded ones as `pending`, and its phase as `backfilling`, for the life of the process (issue #574). A sink that asked for no backfill showed every index as `seeded`, whatever it held.

**What changed.** `indexes` and `sinks.<name>.indexes` in [`/status`](../reference/http.md#index-states), and [`GET /indexes`](../reference/http.md#get-indexes), show what each sink reported of each index when it staged it, and nothing else:

- **`seeded` at the start.** An index the sink already holds complete reads `seeded` as soon as the sink has staged, beside others that read `backfilling`.
- **`unseeded`**: no complete snapshot and no backfill asked, as under `--skip-backfill`. Earlier releases read `seeded`.
- **`live_only`**: every index of a `backfill = false` sink, the stdout sink included. Earlier releases read `seeded`. An index only such sinks take reads `live_only` in the top-level `indexes` too.
- **`detached`**: an index whose lane is detached.
- **`disabled`**: an index with `enabled = false`, in the top-level `indexes` only. It has no entry under a sink or in `GET /indexes`, where earlier releases listed it as `pending` forever.
- **`pending` means "not reported".** An index reads `pending` while its sink starts, and while its lane is `restaging`: its target went missing, a restart set it aside, a reindex is retried before it could stage, or a rebuild over a gap waits for the slot. What it read before no longer shows: a `backfilling` or `seeded` index whose lane goes `restaging` reads `pending` until that staging ends.
- **A rebuild put back reads `detached`**, not the state it had before the rebuild.

**A sink's phase, and so `/readyz`, differs in two cases:**

- **A `backfilling` sink whose only backfilling index goes `restaging` reads `live`**, and `/readyz` stays `200`, until the backfill is asked again. That backfill was cut with its target, so none is in flight. Earlier releases kept the sink `backfilling` throughout.
- **A `failed` sink stays `failed`**, and `/readyz` `503`, until its staging ends. Earlier releases flipped it to `backfilling`, and `/readyz` to `200`, the moment that staging asked a backfill.

**Who is affected.** Tooling that matches index states, or that waits on a sink's phase or on `/readyz` around a restart of a sink.

**What to do.**

- Expect `unseeded`, `live_only`, `detached` and `disabled` beside `pending`, `backfilling`, `rebuilding` and `seeded`.
- Don't wait for `seeded` on a `backfill = false` sink: wait for `live_only`.
- Don't look for a disabled index under a sink.
- Read a `pending` index together with its lane's `health` and `reason` ([lane health](../reference/http.md#lane-health)).

## A JSON key that crashed flusso

**What was wrong.** flusso read an object whose first key is `$serde_json::private::RawValue` as something its JSON library had written, in any column whose value it reads as JSON:

| Under that key | Earlier releases | 0.20 |
| --- | --- | --- |
| text holding JSON, `"[1,2]"` | indexed as `[1,2]` | indexed as written |
| other text, a number, or a second key beside it | the document couldn't be built, so its index stalled | indexed as written |
| text holding JSON with that key again, about 400 times over | flusso crashed | indexed as written |

**What to do.** Nothing: a stalled index goes on after the upgrade. A document indexed wrong is corrected when its row changes, or by a [reindex](reindex.md).

## JSON flusso can't read is decided by on_error

**What was wrong.** A row holding [JSON flusso can't read](../reference/index-and-on-error.md#documents-that-fail-to-build), such as a value nested more than 127 levels deep, stalled its index whatever `on_error` said.

**What changed.** It fails its own document, and the index's `on_error` decides:

- **`stop`** still stalls the index. The error now names the document and the field.
- **`skip`** leaves the document out and goes on.

**What to do.** Nothing. An index on `skip` that was stalled goes on after the upgrade, without that document. To hear of such documents, alert on `flusso_script_failures_total` ([Handle rejected documents](rejected-documents.md#options-and-variations)).

## Values that stalled an index

**What was wrong.** Some values made Postgres refuse the query that builds documents, so their index stalled whatever `on_error` said (issue #606).

**What changed.** Three of them no longer do:

| The row holds | 0.20 |
| --- | --- |
| integers that overflow in an [aggregate expression](../reference/aggregates.md#arithmetic-input), `quantity * unit_price` past 2³¹ | the true value is indexed |
| in a document or an object level of more than 50 fields: a `json` value with `\u0000`, half of a surrogate pair or a huge number | built as on a smaller level: `\u0000` is indexed, and the other two are [JSON flusso can't read](../reference/index-and-on-error.md#documents-that-fail-to-build), for `on_error` to decide |
| in an `array: true` field with `transforms`, over a `json` column: a string with `\u0000` or half of a surrogate pair | the document fails, naming the field, and `on_error` decides |

The [values that still stall](../reference/index-and-on-error.md#values-postgres-refuses) now say so: the error names the index and the usual causes.

**What to do.** Nothing: a stalled index goes on after the upgrade, and no index is rebuilt. Three things can look different:

- **A sum too big for its `value_type`** can now reach OpenSearch, which refuses the document: an item-level rejection `on_error` decides. Declare a wider type.
- **An aggregate expression over integers** costs Postgres somewhat more. Where nothing overflowed, its value is the same, and a `1.0 * …` written against overflow can go, unless the expression divides: without it, integer division truncates.
- **A number with an exponent** (`1e2`), on a level of more than 50 fields, can be spelled differently in `_source` the next time its document is built. Such levels used to rewrite it without one (`100`).

## A binary built for speed

**What changed.** The released binaries and images were compiled for size. They're now compiled for speed (`opt-level = 3`), and the `flusso` binary allocates with [mimalloc](https://github.com/microsoft/mimalloc) instead of the system allocator. No flag, key or output changes.

| | Earlier releases | 0.20 |
| --- | --- | --- |
| `flusso` on Linux x86-64 | about 18 MB | about 25 MB |
| Allocator of `flusso` | the system's | mimalloc |
| Allocator of `flusso-design` | the system's | the system's |

**Who is affected.**

- A deployment with a memory limit sized closely from an earlier release: another allocator keeps freed memory differently, so resident memory at the same `max_built_mib` can differ.
- Whoever builds `flusso-cli` from source for a target with no C compiler. The supported targets already needed one.

**What to do.**

- Watch resident memory after the upgrade before tightening a limit; [the memory budget](../reference/config-toml.md#concurrency) itself counts as before.
- To build with the system allocator: `cargo install flusso-cli --no-default-features`. `mimalloc` is the crate's one feature, on by default.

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

## PGHOSTADDR is no longer refused

**What changed.** Nightly builds of 0.20 refused to start while `PGHOSTADDR` named another address than the connection URL's host, since their SQL connections followed the variable and the replication stream didn't. No release did. Nothing reads it now, so nothing refuses it.

**What to do.** An `env -u PGHOSTADDR` wrapper can go. To connect to an address, write it as the URL's host.

## Error messages

**What changed.** An error Postgres returns reads as Postgres wrote it, with its `DETAIL` and `HINT` lines when it sends them. The connection errors are flusso's own:

| Up to 0.19 | 0.20 |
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

**What changed.** Up to 0.19 a sink ran `[concurrency] writes` bulk requests at once (4 by default) whatever it wrote. Now backfill pages have their own number. With neither `writes` nor `backfill_writes` set, an OpenSearch sink reads its data nodes' processors and runs twice those of the smallest node, at least 4 and at most 16; live changes still never take more than `writes`. A deployment that sets `writes` keeps that number for backfill pages too. On a rig with OpenSearch on 4 processors a backfill of 7.75M documents ran at 54,481 documents a second with 4 writes and 58,430 with the 8 it now takes; on 8 processors the step from 4 writes was larger, from 59,371 to about 81,000 with 8. The whole of it: [Backfill writes](../reference/config-toml.md#backfill-writes).

**Who is affected.** A deployment that sets **neither** `writes` nor `backfill_writes` (no `[concurrency]` key of either name, no `--writes` or `--backfill-writes`, no `FLUSSO_WRITES` or `FLUSSO_BACKFILL_WRITES`), with an OpenSearch sink on a cluster whose smallest data node has more than 2 processors: its backfills and reindexes send up to 16 bulk requests at once, where they sent 4. A cluster of 1 or 2 processors keeps 4. Live indexing is unchanged. A deployment that sets `writes`, to any value, keeps `writes` bulk requests at once for backfill pages, as on 0.19. What each of those requests holds changes for both: [the next section](#backfill-writes-are-larger-and-ease-off).

**What to do.**

- **Nothing**, when the cluster has room: backfills get faster.
- **To keep 0.19's number**, set `writes` (`[concurrency] writes = 4`, `--writes 4` or `FLUSSO_WRITES=4`), or set `backfill_writes` to the same value. Do it when a backfill shares the cluster with search traffic that a faster backfill slows. A backfill that makes the cluster answer `429` now [eases off](#backfill-writes-are-larger-and-ease-off) towards `writes` by itself, so that alone is no reason to pin it.
- **A deployment that sets `writes` and wants more backfill writes** sets `backfill_writes` too.

`/status` shows what each sink runs: `sinks.<name>.backfill_writes` (a stdout sink reads `ordered`: it writes one item at a time, as before).

## Backfill writes are larger and ease off

**What changed.** Two things, both for backfill pages only.

- **A backfill write holds several pages.** Up to 0.19 a write held about one batch (`[batch] max_changes` documents, 256 by default). Now the pages of one index that are ready together go out as one write, up to a size in MiB of built documents. An OpenSearch sink takes the size from its smallest data node's heap, between 1 and 8 MiB a write; a write still holds at most `batch_size` documents. Pages merge only when more are ready than the sink has free write slots, so a sink that keeps up writes a page a write, as before. The whole of it: [Backfill write size](../reference/config-toml.md#backfill-write-size).
- **Backfill writes ease off a busy cluster.** A sink that runs more backfill writes than `writes` halves them when OpenSearch answers `429` or `503`, never below `writes`, and takes one back for every 10 seconds without such an answer. The sink's own resends are unchanged. The whole of it: [When the destination is busy](../reference/config-toml.md#when-the-destination-is-busy).

Live batching, live writes and their size are unchanged. So are the order of a document's versions, what a `/wait` covers and what a backfill's restart resumes from.

**Who is affected.** Every deployment with an OpenSearch sink that backfills or reindexes, **including one that sets `writes` or `backfill_writes`**:

- Its backfill and reindex bulk requests can hold more documents: up to `batch_size` (1,000 by default), where they held up to `max_changes`.
- Its sink sends one more request per staging (at start, and when the sink restarts), `GET /_nodes/data:true/os,jvm`, which needs `cluster:monitor/nodes/info`. Only a deployment that sets **both** a number of writes (`writes` or `backfill_writes`) and `backfill_write_mib` doesn't send it.
- With `on_error = "stop"`, a document refused inside a merged write parks its index with every page of that write. The pages ahead of the refused one are written once more before the lane settles on the refused page. Nothing is lost; a few pages are sent twice.

A stdout sink, and a sink with `backfill = false`, are not affected.

**What to do.**

- **Nothing**, in most cases: a backfill sends fewer, fuller requests, and slows itself down when the cluster says it is busy.
- **To keep 0.19's behaviour**, set `backfill_write_mib = 0` (`--backfill-write-mib 0` or `FLUSSO_BACKFILL_WRITE_MIB=0`) **beside** `writes`. With both set, backfill pages are written `writes` at once, each write sized as a live one, the nodes request is not sent and nothing eases (there is no backfill write past `writes` to give up).
- **To write larger or smaller backfill requests**, set `backfill_write_mib` (1 to 1,024). A set value is not held to the 1–8 MiB of a suggestion. For small documents raise the sink's `batch_size` too, or a write stops at 1,000 documents first.
- **A role without `cluster:monitor/nodes/info`** keeps `writes` backfill writes, each sized as a live one, with one warning naming the permission. Grant it, or set `backfill_writes` and `backfill_write_mib`. A service that doesn't expose the request gets one warning saying so, with the status.
- **A cluster slow to answer** holds a start up by at most 2 seconds for this read, and keeps 0.19's numbers until a later staging reads it.
- **A dashboard or alert on documents per write** (`flusso.flush.documents`, `flusso.flush.size`) sees larger `backfill` writes.

`/status` shows both per sink: `sinks.<name>.backfill_write` (`bytes`, and where the number came from) and `in_use` in `sinks.<name>.backfill_writes`, which drops below `limit` while a backfill is eased. Each cut is one `info` line: `the destination answered busy: fewer backfill writes at once, one more every 10 s without a busy answer`.

**Code that embeds the crates.**

- **`Sink::backfill_capacity()`** is the one question a sink is asked: `Option<BackfillCapacity>`, its `writes` at once and, optionally, the `bytes_in_flight` its destination takes over all of them. The default has no opinion.
- **`SinkEngine::with_backfill_writes(Some(n))` and `with_writes_set(true)`** keep the sink's writes from being taken. The sink is still asked, for its bytes, unless `with_backfill_write_bytes(Some(n))` is set too (`Some(0)`: sized as a live write).
- **A sink reports a busy destination** as `WriteReport.busy` (how often it resent for a busy answer) or `SinkError::Busy` (its retries ran out on one; displayed as a failed write). A sink that reports neither is never eased.
- **`stream::Hold::new` takes an `Arc<dyn stream::Held>`**; `Held::bytes` (default: none) and `Hold::sized(guard, bytes)` give an item the size a backfill write is filled by, read back with `Hold::bytes()`. An item with no size is never merged past the live limit.
- **`Observer::on_backfill_bulk`** reports a sink's `BackfillBulk` (`bytes`, `source`) at each staging; `BackfillWrites` gains `in_use`, and `Observer::on_backfill_writes` is also called at every cut and step back.

## A backfill forces no refresh

**What changed.** A copy being backfilled has automatic refresh off until its seed (it is created with `refresh_interval: -1`), in 0.19 as now. Up to 0.19 one thing still refreshed it before the seed: a backfill page written while nothing else of its index was queued behind it carried `refresh=true`, like a live change on a quiet index. A backfill normally has its next pages queued, so that was the odd page, often the last one: a backfill of 8,000 rows forced one such refresh. Now only a live change makes a write refresh. A backfill's documents become searchable with the seed, which refreshes the index before reads move to it, as before. The rule: [Refresh](../reference/sink-opensearch.md#refresh).

**Who is affected.** One case reads differently: a backfill into the copy searches already read, which is a new index's first backfill and an index started with `--skip-backfill` and backfilled by a later start. A search during it never followed the backfill page by page. In 0.19 it found the rows written up to the last page that happened to have nothing queued behind it, which could be none of them until the end; now it finds them at the seed, or when a live change of that index is written and refreshes it. A reindex builds a copy searches don't read, so nothing changes there, and a `searchable` wait answers `backfilling` until the seed in both versions.

**What to do.** Nothing, unless something searches an index during its first backfill and counted on those partial results: wait for the index to read `seeded` in [`/status`](../reference/http.md), or read by id. Code that drives a `Sink` through the engine sees `CaughtUp::No` on every write of backfill pages. A live write that a page followed still gets a caught-up write once nothing of its index is being written: when the page lands, when a stop skips it, or when its lane parks on it.

## Bulk answers are read by position

**What changed.**

- **Every `_bulk` request carries `filter_path=errors,took,items.*.status,items.*.error`.** OpenSearch answers each document with its status, and its error when it has one, in the order sent: [What flusso asks back](../reference/sink-opensearch.md#retries).
- **An answer that reports failures for another number of documents than the request held fails the write** at once, with no bulk retry: the sink restarts with its backoff and the batch is delivered again. Up to 0.19 flusso matched such an answer by the index and id it carried, which the filter leaves out.
- **A delete of a document OpenSearch doesn't hold is no longer a rejection.** OpenSearch answers it `404` with no error. Up to 0.19, when the same request held a real failure, that delete was reported as rejected too: quarantined under `on_error = "skip"`, its lane parked under `stop`.

**Who is affected.** A proxy or gateway in front of OpenSearch that matches `_bulk` by its exact URL, drops query parameters or rewrites the answer. An alert on quarantined documents may count fewer.

**What to do.** Let the proxy pass the parameter and the answer through unchanged. Otherwise nothing.

## Dependencies of the crates

Versions a crate built against flusso's has to accept:

| Package | Earlier releases | 0.20 | Where it shows |
| --- | --- | --- | --- |
| `diesel-async` (breaking) | 0.9 | 0.10 | `flusso-query`'s `diesel-async` feature: [`position::diesel_async::current`](../query/read-your-writes.md#reading-the-position) takes its connection |
| `diesel` with `diesel-async` | 2.3 | 2.4 | the version diesel-async 0.10 takes |
| `jiff` (breaking) | 0.2 | 1.1 | `flusso-script`'s public `Zone::Named` |
| `serde_json` | 1 | 1.0.157 | every crate that reads JSON; it fixes RUSTSEC-2026-0650 |
| `rustls` | 0.23 | 0.23.46 | TLS connections; it fixes RUSTSEC-2026-0285 and RUSTSEC-2026-0349 |
| `webpki-root-certs` | 1 | 1.0.10 | the bundled root certificates, without those RUSTSEC-2026-0383 distrusts |

**What to do.** Move your own `diesel`, `diesel-async` and `jiff` to these versions with flusso's crates. For the other three, `cargo update -p <package>` is enough when a lock holds an older one.

## Unreadable responses are Error::Decode

**What changed.** `flusso-query` returns `Error::Decode`, naming the request's path, where it returned `Error::Http` for:

- **A response that isn't the JSON expected:** an HTML page from a proxy, an empty body, JSON that stops halfway.
- **A document that doesn't fit the struct**, fetched with `get`. A search already returned `Error::Decode` for one.

`Error::Http` stays for a request that fails in transport, a connection dropped in the middle of a body included.

**Who is affected.** Code that matches or retries on `Error::Http` to handle one of these.

**What to do.** Match `Error::Decode` for them. The `serde_json::Error` inside is of category `Data` whatever the cause, so its `is_eof()` and `is_syntax()` don't tell them apart.

The same release reads a key that starts with `$serde_json::private::` [with a mark in front](../query/document-structs.md#flusso-types-to-rust-types).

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

## Related

- [flusso-design](../reference/flusso-design.md)
- [HTTP endpoints](../reference/http.md#get-status)
- [Source: Postgres](../reference/source-postgres.md#silent-connections-and-slow-queries)
- [Behind PgBouncer](../reference/source-postgres.md#behind-pgbouncer)
- [Watch it run](watch-it-run.md)
- [Upgrade to 0.19](upgrade-to-0-19.md)
