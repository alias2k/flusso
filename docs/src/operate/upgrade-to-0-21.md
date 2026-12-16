# Upgrade to 0.21

0.21 notices connections to Postgres that died without closing, and reports a source query that runs too long. Each change below links to its section.

**Check before upgrading**

- **flusso holds one more Postgres connection**, for a heartbeat: [One more Postgres connection](#one-more-postgres-connection).

**Running flusso**

- **A connection that dies without closing is noticed within 45 s** and replaced, where flusso used to stay `live` and index nothing: [Silent connections are noticed](#silent-connections-are-noticed).
- **A source query past 30 s is reported**, in the log, `/status`, a metric, an alert and both dashboards: [A slow source query is reported](#a-slow-source-query-is-reported).
- **The slot of a flusso that vanished is free within 30 s**, whatever the server's `wal_sender_timeout`: [The slot is freed within 30 s](#the-slot-is-freed-within-30-s).

**Code that embeds the crates**

- **`WalChangeCapture` takes the document builder's connection health**, so one heartbeat watches both: [Sharing the connection health](#sharing-the-connection-health).

## One more Postgres connection

**What changed.** flusso asks `SELECT 1` every 10 s on a connection of its own, and on a second one for up to 10 s while the first doesn't answer. When the replication stream says nothing for 30 s, it asks Postgres whether it still serves the stream on one of the two connections it already keeps for the slot and the slot lag. With the default `builds = 4` it holds at most 10 SQL connections beside the replication stream, 9 before: [the list](../reference/source-postgres.md#connections-flusso-holds).

**Who is affected.** A role with a tight `CONNECTION LIMIT`, a server near `max_connections`, a small PgBouncer pool.

**What to do.** Leave room for one more.

## Silent connections are noticed

**What was wrong.** When a router, a NAT or a firewall dropped flusso's connections without closing them, or the server froze, flusso kept waiting on them (issue #376). `phase` stayed `live` and `/readyz` `200` while nothing was indexed, until someone restarted it.

**What changed.**

- **The replication stream** ends with `the replication stream went silent: …` once Postgres has said nothing for 30 s and no longer serves it. flusso reconnects as after any source failure: `phase` is `starting` and `/readyz` `503` until it follows the source again. Opening the stream gives up after 30 s too.
- **SQL queries** running when the connections go silent fail and are run again.

A quiet database isn't a silent one: Postgres pings an idle stream every 15 s. The details are in [Silent connections and slow queries](../reference/source-postgres.md#silent-connections-and-slow-queries).

**What to do.** Nothing. A workaround that restarts flusso when it stops indexing can go. There is nothing to configure.

## A slow source query is reported

**What changed.** A query on Postgres that has run for 30 s is left running, as before, and now shows:

| Where | What |
| --- | --- |
| The log | a warning, `a source query is slow: …`, repeated every minute |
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

## Sharing the connection health

**What changed.** `source_postgres::SourceHealth` is new: whether the source's SQL connections answer, and which query is slow. Each one runs a heartbeat of its own.

**Who is affected.** Code that builds a `WalChangeCapture` and a `PgDocumentBuilder` itself.

**What to do.** Hand the builder's to the capture. Without it, each keeps a heartbeat connection, and the builder's slow queries aren't reported.

```rust
let capture = WalChangeCapture::new(replication, sql_url)
    .with_source_health(builder.health());
```

`ChangeCapture` has a new method, `slow_query()`, which answers `None` by default.

## Related

- [Source: Postgres](../reference/source-postgres.md#silent-connections-and-slow-queries)
- [Watch it run](watch-it-run.md)
- [Upgrade to 0.20](upgrade-to-0-20.md)
