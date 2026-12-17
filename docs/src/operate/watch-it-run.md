# Watch it run

Read flusso's live status, scrape its metrics into Prometheus, and put the Grafana dashboard in front of them.

## When to use this

flusso is running and you want to know whether it's keeping up, what it's done, and when it last failed, from a terminal or a dashboard.

## Steps

1. **Read the status document.** The public surface serves it unauthenticated.

   ```sh
   curl -s localhost:9464/status | jq
   ```

   `phase` should be `live` and every entry in `indexes` should be `seeded` (`live_only` for an index that only `backfill = false` sinks take; [the states](../reference/http.md#index-states)). `ingest.indexes` says, per index, what waits to be built and what holds it: an `exemption` other than `none`, `working: false`, `state: "down"` or a `backfill` `retrying` marks an index in trouble ([per-index state](../reference/http.md#per-index-ingest-state); one index alone: `curl -s localhost:9464/indexes/users/status`). `changes_in_flight` is the backlog between capture and the sink's slowest index; `slot_lag_bytes` is how far the confirmed position trails Postgres. The field list is in [HTTP endpoints](../reference/http.md#get-status).

2. **Wire the probes.** `/healthz` is liveness; `/readyz` returns `200` from the start of backfill onward and `503` once the pipeline stops. Point Kubernetes probes at both; the Helm chart already does.

3. **Scrape `/metrics`.** Add a Prometheus job for the public address. In the dev stack this is `host.docker.internal:9464`; in Kubernetes, enable the chart's `ServiceMonitor` or scrape the Service.

   ```yaml
   scrape_configs:
     - job_name: flusso
       static_configs:
         - targets: ["flusso.internal:9464"]
   ```

   The series and their meanings are in [Metrics](../reference/metrics.md).

4. **Add the rules.** Copy `dev/prometheus/rules/flusso.rules.yml` from the repository. It derives the net drain rate and a time-to-clear estimate from slot lag alone, and alerts on a stalled or parked lane (`FlussoLaneStalled`, `FlussoLaneParked`), an index exempt or stuck (`FlussoIndexBacklog`), a long visibility wait (`FlussoVisibilityWait`), and a source query running too long (`FlussoSlowQuery`: [A source query is slow](#a-source-query-is-slow)). The first three share a runbook: [A lane is stalled](stalled-lane.md). No rule ships for a down index with nothing waiting, or a backfill that keeps failing: [add your own](stalled-lane.md#when-an-index-is-down-or-its-backfill-keeps-failing).

5. **Import the dashboard.** `dev/grafana/provisioning/dashboards/flusso.json` shows change throughput, in-flight backlog, slot lag with its trend, flush duration p95, documents built, errors, the drain ETA, the visibility wait, and the slowest source query. Its per-index row plots each index's backlog age, which indexes are exempt, frozen, held or not working, how often and how long the reader waits at its lead, by bound ([`flusso.reader.waits`](../reference/metrics.md)), which indexes are down or retrying a backfill, and how often each index restarted, by kind. In the dev stack it's provisioned at `localhost:3000`.

6. **Alert on the three that matter.**

   | Alert | Expression | Why |
   | --- | --- | --- |
   | data being dropped | `increase(flusso_documents_quarantined_total[10m]) > 0` | a document was rejected and skipped under `on_error = "skip"` |
   | falling behind | `flusso:slot_lag_bytes_rate5m > 0 for 15m` | the backlog is growing, not draining |
   | held by a commit | `flusso_replication_visibility_wait_seconds > 30 for 1m` | a commit isn't visible yet, so nothing after it is indexed; usually a synchronous standby not answering (see [Behind a synchronous standby](../reference/source-postgres.md#behind-a-synchronous-standby)) |

   Add `flusso_errors_total` increasing, `flusso_index_schema_errors > 0` (a start went on with an index that [won't work as written](../reference/checks.md#errors-a-start-goes-on-with)), and `up == 0` on the scrape target.

## A source query is slow

A query flusso runs on Postgres has passed 30 s: `slow_query` shows it from then on. `FlussoSlowQuery` fires when one runs for about a minute and a half, or when shorter ones keep coming for three minutes. flusso doesn't cut a slow query, and `/readyz` stays `200`. The log repeats `a source query is slow. It is left running: …` every minute until it ends.

**What waits for it** is in `purpose`:

```sh
curl -s localhost:9464/status | jq .slow_query
```

| `purpose` | What waits | Where to look first |
| --- | --- | --- |
| ``building documents of index `orders` `` | The documents of that build, and one of the `builds` slots. | An index on the `foreign_key` column of each table the schema joins or aggregates. |
| ``looking in table `orders` for the documents a change reaches`` | New changes of every index: lookups run one at a time. | An index, in that table, on the column the schema links by: a `belongs_to`'s `column`, a junction's keys. |
| ``reading the root keys of index `orders` `` | The index's backfill, and the other backfills' next pages. | A lock on the root table. |
| anything else (`reading the catalog`, …) | The start, or a check flusso makes. | A lock. |

**1. Find the query in Postgres.** Run this as flusso's role or with `pg_read_all_stats`; `flusso` stands for the role in `connection_url`.

```sql
SELECT pid, now() - query_start AS running, wait_event_type, wait_event,
       pg_blocking_pids(pid) AS blocked_by, left(query, 200) AS query
FROM pg_stat_activity
WHERE usename = 'flusso' AND backend_type = 'client backend' AND state = 'active'
ORDER BY query_start;
```

**2. Act on what it shows.**

- **`blocked_by` lists a pid: it waits for a lock**, usually a migration or a transaction left open. Look at that session, then let it finish or end it:

  ```sql
  SELECT pid, usename, state, now() - xact_start AS open_for, left(query, 200) AS query
  FROM pg_stat_activity WHERE pid = 4711;

  SELECT pg_terminate_backend(4711);
  ```

- **`blocked_by` is empty: the query itself is slow**, most often for want of an index on a link column. Postgres indexes primary keys on its own, not the columns that point at them:

  ```sql
  CREATE INDEX CONCURRENTLY ON orders (customer_id);
  ANALYZE orders;
  ```

  The query already running keeps its old plan. `SELECT pg_cancel_backend(<pid>);` on it makes flusso run it again, with the index.

Nothing is lost either way: flusso tries a query that ended again, after its [`[backoff]`](../reference/config-toml.md#backoff) wait, and the slot keeps the WAL meanwhile. Once no query is slow, `slow_query` is null, the gauge is 0 and the alert clears.

### Postgres isn't running the query

When step 1 shows no query as old as `slow_query.seconds`, the connection under it died, and flusso waits for an answer that won't come. Connected straight to Postgres this doesn't last: the operating system gives up on a dead connection within 30 s, the query fails and runs again. Behind PgBouncer or a TCP proxy it can: the pooler keeps flusso's side alive while the link behind it is gone ([why](../reference/source-postgres.md#silent-connections-and-slow-queries)).

- **If flusso's session is still there**, idle, end it with `pg_terminate_backend`. When the close gets through to flusso, the query is run again.
- **Otherwise restart flusso.** The stop may run to its [deadline](../reference/cli.md#stopping) and exit `1`, since the dead query holds the drain. Nothing is lost: the next start reads on from the slot.
- **If it keeps happening**, let the pooler notice dead server links sooner: PgBouncer's `tcp_keepalive`, `tcp_keepidle`, `tcp_keepintvl` and `tcp_keepcnt`.

## Postgres goes silent

When every connection stops answering without closing, flusso notices within 45 s ([how](../reference/source-postgres.md#silent-connections-and-slow-queries)) and reconnects on its own:

- **Meanwhile** `phase` is `starting`, `/readyz` is `503`, `errors` grows, and `last_error` says `… went silent …` or `… stayed silent …`.
- **After it**, flusso follows the source again at its next try, at most one [`[backoff]` `max_ms`](../reference/config-toml.md#backoff) after Postgres answers. A try can first find the slot still held by the old connection, which Postgres frees within 30 s.
- **What to do:** nothing for a single time. If it keeps coming back, look at what sits between flusso and Postgres: a NAT or firewall that drops connections, a proxy that failed over.

A warning that `the source is reachable and answers no query` is something else: Postgres, or the pooler in front of it, is out of capacity. Check the pooler's pool size against [the connections flusso holds](../reference/source-postgres.md#connections-flusso-holds).

## Read the source's log lines

The lines flusso logs about its connections to Postgres, and what each asks of you. The silences and slow queries above have their own sections.

| Line | Level | Means | Do |
| --- | --- | --- | --- |
| `a source connection failed` | `warn` | The operating system ended a connection: a reset, or keepalive found the path dead (`kind=TimedOut`, or `kind=HostUnreachable` when the route to the server is gone). Its query runs again. | Nothing for one. Many: look at the network path. |
| `the source closed a connection` | `info` | Postgres ended a session (`reason` holds its message): `pg_terminate_backend`, a restart, `idle_session_timeout`. | Nothing; a new one opens when needed. |
| `a source connection closed` | `info` | The socket closed with no message from Postgres (`reason`): a pooler or proxy restart, a server crash. Its query runs again. | Nothing for one. Many: look at the pooler or proxy. |
| `closed the source connections after a silence` | `info` | Follows [Postgres goes silent](#postgres-goes-silent): every connection open then is dropped. | Nothing. |
| `the heartbeat cannot log in to the source` | `warn` | The heartbeat's connection is refused, so a silence goes unnoticed. Repeats once a minute. | Fix what `error` names: a password, `pg_hba.conf`, the role's `CONNECTION LIMIT`. |
| `flusso's SQL connections do not read these libpq variables` | `warn` | A `PG*` variable or `~/.pgpass` would have changed the connection under another client. | Put the setting in the URL ([which key](../reference/source-postgres.md#environment-variables-and-password-files)). |
| `ignoring unrecognized connect parameter` | `warn` | The connection URL has a key flusso doesn't read (`key`). | Remove it, or use the [key flusso reads](../reference/source-postgres.md#url-parameters). |
| `could not turn JIT compilation off for this session` | `warn` | The server has no `jit` setting (Postgres 10) or refuses it. | Nothing. |
| `server notice` | the notice's | Postgres sent a notice: a `RAISE` in a function a [raw filter](../reference/filters-and-soft-delete.md) calls, a server `WARNING`. `severity`, `code`, `message`, `detail` and `hint` are fields. | Read `message`. The target is `flusso::postgres::notice`; its levels are in [Logging](../reference/environment.md#logging-and-telemetry). |

The Postgres driver itself stays at `info`, even under `RUST_LOG=debug`: at `debug` it logs bound parameters, which are row values. To see them anyway, name it: `RUST_LOG=debug,tokio_postgres=debug`.

## Options and variations

- **Push instead of scrape.** The same instruments export over OTLP every 10 s when `OTEL_EXPORTER_OTLP_ENDPOINT` is set. See [Ship traces over OTLP](traces-otlp.md).
- **Generate load** to see the numbers move: the dev stack's `dev/load.sql` defines `simulate_production()`, a read-modify-write loop.
- **Structured logs.** `FLUSSO_LOG_FORMAT=json` for a log pipeline; `RUST_LOG=flusso=debug,info` when chasing something.
- **The `just` shortcuts** in the repository: `just status`, `just metrics`, `just eta`, `just grafana`.

## Related

- [Metrics](../reference/metrics.md), [HTTP endpoints](../reference/http.md).
- [Watch several instances on the dashboard](dashboard.md) for a page over several flussos.
- [Handle rejected documents](rejected-documents.md) when the quarantine alert fires.
