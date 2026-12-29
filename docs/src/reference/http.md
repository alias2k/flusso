# HTTP endpoints

`flusso run` serves two listeners. Trust is gated by port, not path: the public surface is unauthenticated and changes nothing; the private surface is HTTP Basic auth and can change state.

| Surface | Default bind | Auth | Endpoints |
| --- | --- | --- | --- |
| public | `127.0.0.1:9464` | none | `GET /healthz`, `GET /readyz`, `GET /status`, `GET /metrics`, `GET /wait`, `GET /indexes/<name>/status` |
| private | `127.0.0.1:9465` | HTTP Basic | `GET /indexes`, `POST /indexes/<name>/reindex`, `POST /indexes/<name>/reattach` |

Each surface answers `404` for the other's routes.

The [dashboard](dashboard.md#routes) reads both surfaces for a browser, through a proxy that forwards a fixed subset of these routes and holds no credentials.

Bind addresses: `--public-address` / `--private-address`, then `FLUSSO_PUBLIC_ADDRESS` / `FLUSSO_PRIVATE_ADDRESS`, then `[server]` in `flusso.toml`, then the default. Credentials: `--admin-user` / `--admin-password` or `FLUSSO_ADMIN_USER` / `FLUSSO_ADMIN_PASSWORD`, defaulting to `admin` / `flusso`. They are never config keys. A warning is logged on every start while the password is the default. Both listeners are bound before the pipeline starts, so a bad address fails fast; a serve-loop error is logged and never stops the pipeline.

## GET /healthz

`200` while the process runs. Liveness.

## GET /readyz

`200` when the phase is `backfilling` or `live` and so is every sink's; `503` otherwise: while `starting`, while a sink is `failed` and waits to restart, from `stopping` on. A stopping or stopped pipeline is deliberately not ready.

A [parked lane](#lane-health) leaves `/readyz` at `200`: the other indexes are written and served, and a restart would not unpark it. Watch the lane instead: its `health` in `/status`, the `flusso_lane_parked` series, and the `FlussoLaneParked` alert ([A lane is stalled](../operate/stalled-lane.md)). So does a `detached` lane, or one with a [gap](#a-wait-inside-a-gap): `/status` shows them (`detached`, `gaps`) and [`/wait`](#get-waitpositionposition) refuses what they can't vouch for. A [slow source query](#get-status) (`slow_query`) leaves it at `200` as well, while a [silent source](source-postgres.md#silent-connections-and-slow-queries) turns it `503`: the phase is `starting` until the stream is open again.

## GET /status

The live status document as JSON: the deployment, then one block per sink.

| Field | Type | Meaning |
| --- | --- | --- |
| `pid` | int | The flusso process's id, to stop it by. |
| `phase` | `starting` \| `backfilling` \| `live` \| `stopping` \| `stopped` | Where the deployment is: `starting` until the ingest engine follows the source and every sink has staged (and again while a failed ingest engine restarts), `backfilling` while any sink has a backfill in flight, `stopping` from a [stop](cli.md#stopping) until its drain ends, `stopped` once the source stream ended. |
| `uptime_seconds` | int | Since the daemon started. A reindex does not restart anything. |
| `indexes` | map of name to an [index state](#index-states) | Each index's state across sinks. A disabled index is listed too, as `disabled`. |
| `ingest.indexes.<index>` | object | What the ingest side knows of each enabled index: is it behind, stuck or down, and why. See [Per-index ingest state](#per-index-ingest-state). |
| `changes_captured` | int | Changes the ingest engine pulled from the source. |
| `changes_in_flight` | int | Captured minus the slowest sink's `changes_committed`. `0` means every sink has written everything read. |
| `documents_built` | int | Documents assembled by the ingest engine (once, however many sinks). |
| `slot_lag_bytes` | int or null | Null until the first lag sample. |
| `pinned_by` | object or null | What holds the replication slot back the most: whatever holds the oldest change not yet written. Two forms. **A lane**, `{ "index", "sink" }`: that index's oldest change on that sink. **An index's backlog**, `{ "index", "sink": null }`: documents of that index waiting to be built or being built, not yet handed to any sink. The backlog form shows up for a moment during live builds; one that stays means builds aren't keeping up ([A lane is stalled](../operate/stalled-lane.md#when-an-indexs-backlog-holds-the-slot)). On a tie the lane is named. Null while nothing is outstanding. |
| `visibility_wait_seconds` | number or null | How long the source has held a committed transaction that isn't visible yet; every later change waits behind it. Timed from when that transaction was first found invisible, so an ingest engine restart doesn't reset it. Null while nothing waits, and once the source server is refused. See [Behind a synchronous standby](source-postgres.md#behind-a-synchronous-standby). |
| `slow_query` | object or null | The source query that has been running longest, once past 30 s: `seconds`, how long it has run, and `purpose`, what it is for in words (``building documents of index `orders` ``). It is left running. Null while every query answers in time. See [A source query is slow](../operate/watch-it-run.md#a-source-query-is-slow). |
| `statements.<pool>` | object, absent | What each pool of SQL connections to the source did with its prepared statements since the start, summed over its connections: `hits`, `prepares`, `evictions`, `stale_missing`, `stale_result_type`. The pools and what each count means are [`flusso.source.statements`](metrics.md)'s. |
| `applied_position` | string or null | The source position every sink has applied: a fetch by id sees every commit at or before it. The slowest sink's. Null until the source follows live changes. |
| `searchable_position` | string or null | The source position every sink can search. The slowest sink's. |
| `detached` | list, absent | Every [detached](#lane-health) lane, as `{"index", "sink"}`: reads of that index on that sink are frozen. Absent while none is. See [Bring back a detached index](../operate/detached-index.md). |
| `memory.limit_bytes` | int | `[concurrency] max_built_mib` in bytes. |
| `memory.built_bytes` | int | Built documents not yet acknowledged by every sink, builds in flight included. See [config.toml](config-toml.md#concurrency). |
| `memory.backfill_bytes` | int | Backfills' share of `built_bytes`, every index's together: at most half the limit, past one batch per index backfilling ([memory budget](config-toml.md#concurrency)). |
| `errors` | int | Engine errors, ingest and sink. An index that restarts alone isn't one: its failure is under [`ingest.indexes.<index>`](#per-index-ingest-state). |
| `last_error` | string or null | The latest engine error. |
| `script_failures.<index>.count` | int | Documents of that index that [failed to build](index-and-on-error.md#documents-that-fail-to-build), whether or not a script was the cause. Under either `on_error` policy (a `stop` index counts each retry). The key is absent until one fails. |
| `script_failures.<index>.last` | object | The most recent: `id`, `field` (path, e.g. `variants[2].gross`), `message`, `line` and `column` in the script (null without a position), `at` (RFC 3339). |
| `sinks.<name>.phase` | `starting` \| `backfilling` \| `live` \| `failed` \| `stopped` | `starting` until the sink has staged. Then `backfilling` while a backfill of one of its indexes is in flight on an attached lane, else `live`, whatever its other [index states](#index-states) are. `failed` while the daemon waits to restart that sink engine; the others keep running. |
| `sinks.<name>.backfill` | bool | The sink's [`backfill`](config-toml.md) option: `false` when flusso never backfills it. Such a sink's detached lane is [skipped by a reindex](#a-reindex-that-is-skipped). Always present. |
| `sinks.<name>.backfill_writes` | object | `{"limit", "source", "in_use"}`: how many writes the sink runs at once while it writes backfill pages, where the number came from, and how many of them it uses right now. `source` is `set` ([`[concurrency] backfill_writes`](config-toml.md#backfill-writes)), `suggested` (by the sink, for its destination), `writes` (nothing set and no suggestion: the live writes), `writes_set` ([`[concurrency] writes`](config-toml.md#concurrency) was set and `backfill_writes` was not: the same number, whatever the sink suggests) or `ordered` (a sink that emits an ordered stream, stdout: `limit` is 1, whatever is set). `in_use` equals `limit`, except for a while after the destination [answered busy](config-toml.md#when-the-destination-is-busy): then it is lower, never below `writes`. Absent until the sink first staged. |
| `sinks.<name>.backfill_write` | object | `{"bytes", "source"}`: how many bytes of built documents one backfill write of the sink holds at most ([Backfill write size](config-toml.md#backfill-write-size)), and where the number came from. `bytes` is `null` when a backfill write is sized as a live one. `source` is `set` ([`[concurrency] backfill_write_mib`](config-toml.md#backfill-write-size); `bytes` is `null` when it is `0`), `suggested` (by the sink, for its destination), `batch` (nothing set and no suggestion: `bytes` is `null`) or `ordered` (stdout: one item a write, `bytes` is `null`). Absent until the sink first staged. |
| `sinks.<name>.indexes` | map of name to an [index state](#index-states) | What that sink found of each index it maintains: the enabled ones. A disabled index has no entry. |
| `sinks.<name>.changes_committed` | int | Live changes this sink has written, counted in read order. A change counts once **every lane** of the sink (one per index) has written it, or had nothing to write for it, and every change read before it counts. A change that gives no document for the sink (an update of a column no document reads) counts as soon as it is read and everything read before it is written. A redelivered batch that had already landed counts once, so it never passes `changes_captured`. Never goes down, also across an ingest engine restart. A sink with no index counts every change read. A [detached](#lane-health) lane doesn't count: the sink's other lanes decide. |
| `sinks.<name>.changes_in_flight` | int | Captured minus this sink's committed. Above `0` while any lane of the sink is behind: one stalled or [parked](#lane-health) index holds the count for all the sink's indexes. `0` means everything read is written on this sink. When the ingest engine fails and restarts, changes it had read but not yet written stay in flight from the moment it fails until the restarted engine builds their index again. |
| `sinks.<name>.envelopes_applied` | int | Documents written to this sink. |
| `sinks.<name>.batches` | int | |
| `sinks.<name>.documents_quarantined` | int | Non-zero means data is being dropped under `on_error = "skip"`. |
| `sinks.<name>.last_flush_micros` | int | Duration of this sink's most recently finished write. |
| `sinks.<name>.detached_lanes` | list of string, absent | The indexes whose lanes on this sink are detached. Absent while none is. |
| `sinks.<name>.applied_position` | string or null | The source position this sink has applied. |
| `sinks.<name>.searchable_position` | string or null | The source position this sink can search. Trails `applied_position` by the destination's refresh while a backlog drains. The slowest of its lanes. |
| `sinks.<name>.lanes.<index>.applied_position` | string or null | How far this sink has applied that index: its `(index, sink)` lane. A stalled index holds back only its own lane here. |
| `sinks.<name>.lanes.<index>.searchable_position` | string or null | How far this sink can search that index. |
| `sinks.<name>.lanes.<index>.outstanding` | int | Items routed to the lane and not written yet. A lane that stays high is the one holding back the slot. |
| `sinks.<name>.lanes.<index>.stall_seconds` | number, absent | How long the lane's oldest outstanding change has stayed its oldest: the lane has written nothing for that long. Only what the lane holds itself counts: items routed to it and not written yet, and a built batch being handed to it that it hasn't taken (a full lane). Its index's backlog (documents not built or not yet handed to a sink) stalls no lane: `pinned_by` names it instead. 0 while the lane holds nothing, and while it lands steadily. Sampled every second. Backfill rows aren't counted: they carry no position. See [A lane is stalled](../operate/stalled-lane.md). |
| `sinks.<name>.lanes.<index>.wal_behind_bytes` | int, absent | Bytes of WAL the replication slot keeps behind this lane: the slot lag less how far the lane is ahead of whatever pins the slot (another lane, or an index's backlog). It counts WAL flusso hasn't read yet as well as what it read and hasn't landed (a stalled lane pins both), so a healthy catch-up shows a large value on lanes that land every second: read it with the stall age. It is computed from the slot lag, polled every `--lag-poll-secs` (15 s by default); a failed poll keeps the last value. Absent while the lane holds nothing itself (an index's backlog doesn't count), or before the first lag sample. |
| `sinks.<name>.lanes.<index>.health` | `open` \| `refused` \| `blocked` \| `restaging` \| `detached` | Whether flusso writes the lane. See [Lane health](#lane-health). |
| `sinks.<name>.lanes.<index>.parked_since` | string, absent | When the lane stopped being written, or was detached (RFC 3339, UTC). Absent while `open`. |
| `sinks.<name>.lanes.<index>.next_probe` | string, absent | When a `refused` or `blocked` lane next writes its oldest batch again, or tries its seed again (RFC 3339, UTC). A probe further ahead than any date shows as the latest date there is. Absent while `open` or `restaging`. |
| `sinks.<name>.lanes.<index>.reason` | string, absent | Why the lane isn't written, in the destination's words. Absent while `open`. |
| `sinks.<name>.lanes.<index>.rebuilding` | int, absent | A rebuild of a detached index is under way: how many rebuilds its record counts as started. Absent otherwise. |
| `sinks.<name>.lanes.<index>.attaching` | bool, absent | `true` while the lane waits to be attached again: a rebuild starting, or a reattach. Absent otherwise. |
| `sinks.<name>.lanes.<index>.seed_blocked` | bool | `true` while the lane is `blocked` on its seed: the new generation is built and the old one can't leave the aliases. A rebuild parked so is [skipped by a reindex](#a-reindex-that-is-skipped). `false` otherwise. Always present. |
| `sinks.<name>.lanes.<index>.gaps` | list, absent | The changes each reattach accepted as missing, oldest first: `{"from", "to"}`, in the source's text, `null` for an end not known; `"settling": true` while `to` isn't known yet (flusso settles it at its next read of the records while it holds the slot). A fence refuses a position inside any of them. A gap whose `to` is at or below its `from` (`{"from": "24", "to": "24"}`) is **empty**: the index lost nothing, and no position is refused for it; it is listed like any other until a seed. Absent while none, and once a seed rebuilt the index. See [What a gap means](../operate/detached-index.md#what-a-gap-means). |
| `sinks.<name>.lanes.<index>.backfill_checkpoints` | int, absent | Times this run recorded how far the lane's backfill got, so a restart resumes after it (about one every 10 s while a backfill lands); absent while 0. Staying absent through a long backfill means nothing lands. See [Postgres source](source-postgres.md), "An interrupted backfill resumes". |

A source position is in the source's own text form: for Postgres, a WAL LSN such as `0/16B3748`, comparable with `pg_current_wal_lsn()` and with the marker a client reads ([The source position](source-postgres.md#the-source-position)). Both positions keep moving while the watched tables are idle, because the source follows unrelated WAL too.

```json
{
  "pid": 48213,
  "phase": "live",
  "ingest": {
    "indexes": {
      "orders": { "documents_waiting": 0, "backlog_seconds": 0.0, "state": "running", "last_error": { "live": null, "backfill": null }, "restarts": { "live": 0, "backfill": 0 }, "exemption": "none", "working": true, "held_by": null, "backfill": null, "pacing_reader": false },
      "products": { "documents_waiting": 0, "backlog_seconds": 0.0, "state": "running", "last_error": { "live": null, "backfill": null }, "restarts": { "live": 0, "backfill": 0 }, "exemption": "none", "working": true, "held_by": null, "backfill": null, "pacing_reader": false },
      "users": { "documents_waiting": 0, "backlog_seconds": 0.0, "state": "running", "last_error": { "live": null, "backfill": null }, "restarts": { "live": 0, "backfill": 0 }, "exemption": "none", "working": true, "held_by": null, "backfill": null, "pacing_reader": false }
    }
  },
  "uptime_seconds": 412,
  "indexes": { "orders": "seeded", "products": "seeded", "users": "seeded" },
  "changes_captured": 1520,
  "changes_in_flight": 0,
  "documents_built": 2103,
  "slot_lag_bytes": 3211264,
  "visibility_wait_seconds": null,
  "slow_query": null,
  "statements": {
    "admin": { "hits": 812, "prepares": 9, "evictions": 0, "stale_missing": 0, "stale_result_type": 0 },
    "builder": { "hits": 4210, "prepares": 28, "evictions": 0, "stale_missing": 0, "stale_result_type": 0 },
    "resolver": { "hits": 1517, "prepares": 6, "evictions": 0, "stale_missing": 0, "stale_result_type": 0 },
    "visibility": { "hits": 380, "prepares": 1, "evictions": 0, "stale_missing": 0, "stale_result_type": 0 }
  },
  "applied_position": "0/16B3748",
  "searchable_position": "0/16B3748",
  "errors": 0,
  "last_error": null,
  "pinned_by": null,
  "memory": { "limit_bytes": 536870912, "built_bytes": 1048576, "backfill_bytes": 0 },
  "sinks": {
    "primary": {
      "phase": "live",
      "backfill": true,
      "backfill_writes": { "limit": 8, "source": "suggested", "in_use": 8 },
      "backfill_write": { "bytes": 3355443, "source": "suggested" },
      "indexes": { "orders": "seeded", "products": "seeded", "users": "seeded" },
      "changes_committed": 1520,
      "changes_in_flight": 0,
      "envelopes_applied": 2103,
      "batches": 87,
      "documents_quarantined": 0,
      "last_flush_micros": 14210,
      "applied_position": "0/16B3748",
      "searchable_position": "0/16B3748",
      "lanes": {
        "orders": { "applied_position": "0/16B3748", "searchable_position": "0/16B3748", "outstanding": 0, "stall_seconds": 0.0, "health": "open", "seed_blocked": false },
        "products": { "applied_position": "0/16B3748", "searchable_position": "0/16B3748", "outstanding": 0, "stall_seconds": 0.0, "health": "open", "seed_blocked": false },
        "users": { "applied_position": "0/16B3748", "searchable_position": "0/16B3748", "outstanding": 0, "stall_seconds": 0.0, "health": "open", "seed_blocked": false }
      }
    }
  }
}
```

### Index states

`sinks.<name>.indexes` shows what each sink **found** of each index when it staged it, and what happened to it since. Nothing is concluded from another index or from what wasn't reported: an index reads `seeded` only when its sink said so, and `pending` whenever its sink hasn't said what it is.

| State | Meaning on one sink |
| --- | --- |
| `pending` | The sink hasn't said what the index is. Three cases: the sink is still `starting`; the index's [lane](#lane-health) reads `restaging`, so the index is staged again on its own and that staging hasn't finished; or its rebuild was put back and its lane is about to read `detached`. A lane is `restaging` when a start [set it aside](#when-a-restart-cant-ensure-an-index), when its target went missing while running, when a [reindex couldn't stage](#when-the-reindex-cant-stage) and is retried, and when a [rebuild over a gap](../operate/detached-index.md#ending-a-gap) waits for the slot; the lane's `reason` says which. What the index read before no longer counts: a `backfilling` index whose target is gone reads `pending`, not `backfilling`, until its staging asks the backfill again, and it stays `pending` through every retry and through a restart of its sink engine. |
| `seeded` | The sink says it holds a complete snapshot: found at the start, or seeded by a backfill since. One exception: on a new replication slot under [`--skip-backfill`](cli.md#run) the staging warns and rebuilds nothing, so an index the sink holds as seeded still reads `seeded`, although that seed predates the slot and may miss changes. |
| `backfilling` | A backfill of it is asked for and hasn't seeded yet. |
| `rebuilding` | The sink writes a new generation reads don't see yet, and no backfill of it runs: a reindex whose [staging is retried](#when-the-reindex-cant-stage) after it created that generation, or a rebuild left by a start with [`--skip-backfill`](cli.md#run). A reindex that couldn't create it reads `pending`, its lane `restaging` with why. A reindex of a `backfilling` index is ignored while its lane is `open` and its backfill outstanding, so the index stays `backfilling`; on a lane that isn't `open`, a reindex of it that fails to stage reads `pending`. Once `rebuilding`, it stays so while its lane is `restaging`. A backfill asked turns it `backfilling`, its seed `seeded`. A rebuild [put back](../operate/detached-index.md#a-rebuild-a-backfill--false-sink-cant-seed) ends it without a seed: the lane is detached, so the index reads `detached`, and nothing it read before the rebuild comes back. |
| `unseeded` | The sink holds no complete snapshot and no backfill is asked. Two cases stay on screen: a start with [`--skip-backfill`](cli.md#run), where it stays `unseeded` until a start without the flag, or a reindex, backfills it; and an index a start's staging reached while flusso was [stopping](cli.md#stopping). A third passes in a moment: an unseeded index that [keeps a gap](../operate/detached-index.md#ending-a-gap) reads `unseeded` from its staging until its rebuild begins (`rebuilding`, then `backfilling`) or is found to wait for the slot (`pending`, its lane `restaging`). The index holds what was written to it so far. |
| `live_only` | The sink has [`backfill = false`](config-toml.md): flusso never backfills it and never asks it whether it holds a snapshot. It gets the changes from the start on. |
| `detached` | The index's [lane](#lane-health) on the sink is detached: nothing of it is written there until it is rebuilt or reattached. Once attached again it reads what the sink then finds: `backfilling` for a rebuild, `live_only` after a reattach. |
| `disabled` | Only in the top-level `indexes`: the config sets `enabled = false`, so no sink maintains the index. |

**A sink engine that restarts** stages again and reports every index again: a backfill still outstanding stays `backfilling`, and an index whose lane that staging leaves `restaging` stays `pending`. While the sink is `failed` and waits for that restart, its indexes show the states it last reported.

**During a [stop](cli.md#stopping)** no backfill is asked. A staging the stop interrupts reports what it had found: `seeded` for an index the sink holds complete, `unseeded` for one it doesn't (`backfilling` if its backfill was asked earlier and is still outstanding), `pending` for one it didn't reach. On a new replication slot every seed is stale and the interrupted staging rebuilds none, so it says nothing of an index the sink holds complete: that one keeps the state it had. A staging that begins after the stop only ensures the indexes and asks the sink nothing, so each index keeps the state it had. A `restaging` lane whose own staging returns during the stop is not opened, so its index stays `pending`, whatever that staging found: the next start stages it. Two exceptions: an index already `rebuilding` stays `rebuilding`, and one whose staging asked its backfill just before the stop reads `backfilling` for a moment, then `pending`.

**Across sinks**, `indexes` shows the first of these that any sink reports: `backfilling`, `rebuilding`, `detached`, `unseeded`, `pending`, `seeded`, `live_only`. So an index is `seeded` once no sink reports anything before it and at least one seeded it, and `live_only` when only sinks with `backfill = false` take it. A disabled index reads `disabled`.

Only `backfilling` moves a phase, and only once the sink follows its lanes: a sink is `backfilling` while an index on an attached lane reads `backfilling`, else `live`. A `rebuilding`, `unseeded`, `live_only`, `detached` or `pending` index leaves its sink `live` and `/readyz` ready: the sink follows its lanes, and the state says what the index holds. Two consequences:

- **A `backfilling` sink can read `live` before the backfill seeds.** When the target of its only `backfilling` index goes missing, that backfill is cut: the index reads `pending`, no backfill is in flight, and the sink reads `live` until the lane's staging asks the backfill again.
- **A `failed` sink stays `failed`**, and `/readyz` `503`, until its staging ends, also when that staging asks a backfill on the way.

### Per-index ingest state

`ingest.indexes.<index>` answers "which index is behind, stuck or down, and why", from the ingest side: documents read and not built yet, whether the index is [down](config-toml.md#a-failing-index) and what failed last, the [exemption](config-toml.md#a-stuck-index), what holds the index's builds, and its backfill. What each sink has landed of it stays under `sinks.<sink>.lanes.<index>`. One entry per **enabled** index, with one index too. [`GET /indexes/<name>/status`](#get-indexesnamestatus) serves one entry alone.

| Field | Type | Meaning |
| --- | --- | --- |
| `documents_waiting` | int | Documents of the index read and not yet taken by a build. |
| `backlog_seconds` | number | How long ago the index's oldest change not built yet was read (waiting, or in a build not yet handed to a sink). `0` when there is none. Grows only while the index is stuck or exempt: [below](#what-backlog_seconds-shows). |
| `state` | `running` \| `down` | `down` from a failure of the index's live work until it restarts alone ([A failing index](config-toml.md#a-failing-index)); `running` otherwise. Always `running` with one index, where a failure restarts the whole ingest engine. |
| `down_since` | string, absent | When its live work failed (RFC 3339, UTC). A restart clears it, so in a loop of failures it is the latest one's time: `restarts.live` counts the loop. Absent while `running`. |
| `last_error` | object | The index's last failure of each kind: `{"live": …, "backfill": …}`. Each is `null` before any failure of that kind, else `{"message", "at"}`, `at` in RFC 3339, UTC. One kind never hides the other. Kept after the index recovered, for the life of the process. `message` is the error as logged, cut at 4 KiB with ` … (cut)` appended. Both stay `null` with one index. |
| `restarts` | object | `{"live": n, "backfill": n}`: how often the index restarted after a live failure, and its backfill started again after a backfill failure, since the process started. A failure that ends the whole run restarts nothing here. Always `0` with one index. |
| `exemption` | `none` \| `exempt` \| `frozen` | `exempt`: held at `max_waiting_per_index` while another index works, so reading goes on for the others; its documents count only toward `max_pending_documents`. `frozen`: exempt, but its hold ended or no other index works, so it may drain but not grow. Always `none` with one index, and between engine runs. See [A stuck index](config-toml.md#a-stuck-index). |
| `exemption_since` | string, absent | When it entered that state (RFC 3339, UTC), to within a second. Absent while `none`. |
| `working` | bool | `false` while items of the index wait at a sink and none has been acknowledged for 5 s, and while the index is `down`. About progress, not holds: an index held by the memory budget whose sink keeps acknowledging is working. [Below](#working-with-one-index-and-with-several). |
| `held_by` | `budget` \| `lane` \| null | What holds the index's builds right now. `budget`: its live batch is refused by the [memory budget](config-toml.md#concurrency). `lane`: a publish (a batch, or a backfill's end) waits on a full lane. For information: a hold alone isn't a fault. Null while the index is `down`: it holds nothing, and `state` says why it builds nothing. Cleared when an engine run ends. |
| `held_sinks` | list of string, absent | With `lane`, the sinks whose lanes are full. Absent otherwise. |
| `held_since` | string, absent | When this hold began (RFC 3339, UTC); a new hold starts its own. Absent while nothing holds it. |
| `backfill` | object or null | The index's backfill, by its `state`. `{"state": "walking", "sinks": [...]}`: it runs, for these sinks. `{"state": "retrying", "retry_at": "…"}`: it failed and waits to retry, its live changes flowing; `retry_at` (RFC 3339, UTC) is when it is due, and can be in the past while another backfill of the index runs, or while the index waits on a full lane or is down. `{"state": "waiting"}`: the index went `down` while it ran, and it starts again once the index restarts. Null while none. |
| `pacing_reader` | bool | The reader is stopped at this index's bound right now (`max_waiting_per_index`, or the count a frozen index froze at): this index sets the pace of reading for every index. |

An index that is exempt and waits on a full lane of `primary`:

```json
"users": {
  "documents_waiting": 48211, "backlog_seconds": 734.0,
  "state": "running", "last_error": { "live": null, "backfill": null }, "restarts": { "live": 0, "backfill": 0 },
  "exemption": "exempt", "exemption_since": "2026-11-19T12:03:14Z",
  "working": false,
  "held_by": "lane", "held_sinks": ["primary"], "held_since": "2026-11-19T12:03:09Z",
  "backfill": null, "pacing_reader": false
}
```

An index that is down after a document failed under `on_error = "stop"`, restarted twice already, and exempt while the others read on:

```json
"orders": {
  "documents_waiting": 1840, "backlog_seconds": 312.0,
  "state": "down", "down_since": "2026-11-19T12:08:41Z",
  "last_error": { "live": { "message": "document `42` in index `orders` could not be built: …", "at": "2026-11-19T12:08:41Z" }, "backfill": null },
  "restarts": { "live": 2, "backfill": 0 },
  "exemption": "exempt", "exemption_since": "2026-11-19T12:04:02Z",
  "working": false, "held_by": null, "backfill": null, "pacing_reader": false
}
```

#### What `backlog_seconds` shows

- **It grows only while the index is stuck or exempt**, a second a second, and falls as the index catches up.
- **It is not a lag behind the source.** Reading stops at each index's cap, so an index that paces the reader stays within its read-ahead (seconds), at its sink's limit or however far behind the source it falls. How far an index is behind is its lanes' `wal_behind_bytes` (`flusso_lane_wal_behind_bytes{sink,index}`) and `slot_lag_bytes`.
- **`0` while no engine run reads**: starting, a restart's backoff, a source down. A restarted run starts from `0`.
- **`0` for a build blocked at its publish** with nothing else waiting, while its lane is full: its documents were taken. That lane's stall age shows it, and `FlussoLaneStalled` covers it.
- **Sampled every second, at most an hour.** A change read longer ago reads as 3600.

#### `working` with one index, and with several

- **With two or more indexes**, backfill items count: a backfill nothing acknowledges for 5 s makes the index not working.
- **With one index**, only live changes count (it is read off the lanes' stall ages), so a backfill nothing acknowledges still reads as working. `FlussoLaneParked` covers a refused backfill page.
- **Not the exemption's test.** To decide whether another index is working, the exemption also counts a held index as not working ([A stuck index](config-toml.md#a-stuck-index)); this field doesn't.

### Lane health

Each `(index, sink)` lane is written unless something about that one index stops it. Then the lane is held, its changes stay unconfirmed (so it [holds the replication slot](../operate/stalled-lane.md#what-it-costs-while-it-lasts)), and the sink's other indexes keep being written.

| `health` | Meaning | `reason` holds | Until |
| --- | --- | --- | --- |
| `open` | Written as usual. | (absent) | |
| `refused` | A document of the lane was refused under [`on_error = "stop"`](index-and-on-error.md#on_error). | `refused: id <ids> (<first reason>)`, a few ids at most | a probe lands |
| `blocked` | The destination refuses every write to the index for now: a [write block](sink-opensearch.md#write-blocks), a closed index, a role without write permission on it. Or a rebuild's seed can't [retire the old generation](sink-opensearch.md#an-old-generation-that-cant-be-retired), which is blocked. | `blocked: <OpenSearch's reason>`; for a closed index, `blocked: index [<generation>] is closed`; for a seed, `blocked: the new generation <new> is built, but the old generation <old> can't be retired: <OpenSearch's reason>; <the ways out>. The seed then finishes on its own` | a probe lands |
| `restaging` | The index's target was deleted while flusso ran, a [reindex couldn't stage](#when-the-reindex-cant-stage) its new generation, or a [restart couldn't ensure the index](#when-a-restart-cant-ensure-an-index): it is staged again, alone. | OpenSearch's reason; for a reindex, `the reindex could not stage: <error>` or `the reindex could not ask for its backfill: <error>`; after a restart, `could not be ensured: <error>` or `not tried: 8 indexes in a row could not be ensured before it`; after a reconnect, `could not be read again once the slot was held: <error>`; while the records ask what waits for the slot, `the records ask for a demotion or a detach, which waits until this process holds the slot` | staging succeeds |
| `detached` | The lane is out of the replication slot's minimum: nothing of it is written, and reads of its index stay as they were at the detach. Its detach is recorded in the sink's [meta documents](sink-opensearch.md#the-meta-documents). | `the detach record says detached` (`, live only` on a `backfill = false` sink); `the records say a rebuild is under way; put back to detached once this process holds the slot`; `the detach records can't be acted on as they stand (…); detached again`; after a failed rebuild, `the rebuild could not begin: <why>; tried again in <d>`; for a lane a start took detached while its records waited for the slot, then found them no longer asking for it, `this process took the index detached at its start, while what its records asked waited for the slot, and has dropped what reached it since; the records read once the slot is held no longer say so, so the detach is recorded where reads stood: a rebuild (a reindex, on a sink that can backfill) or a reattach ends it`; for a rebuild a `backfill = false` sink can't seed, [put back](../operate/detached-index.md#a-rebuild-a-backfill--false-sink-cant-seed): `a rebuild of this index was under way (a reindex, or a rebuild over a gap) and this sink can't seed it (backfill = false): put back, detached, live only, on the generation reads see, …` | a [rebuild](../operate/detached-index.md) seeds it, or a reattach opens it |

A `refused` or `blocked` lane is **parked**: flusso holds it and probes it, and the logs say `the lane is parked`. The metric [`flusso.lane.parked`](metrics.md) and the `FlussoLaneParked` alert cover every lane that isn't `open`, `restaging` included, except a `detached` one; their `why` label is the lane's `health`. A detached lane is neither probed nor staged: [Bring back a detached index](../operate/detached-index.md).

A **probe** writes a parked lane's oldest batch again, alone, on the [`[backoff]`](config-toml.md#backoff) schedule (1 s after it parked, doubling to 60 s, by default). A lane parked on its seed tries the seed again instead. A `refused` lane's probe writes a [fresh build](index-and-on-error.md#a-refused-lanes-fresh-build) of that batch instead; while it waits for one, the lane stays `refused` and `next_probe` is the end of the wait. Another lane landing never shortens the wait; a stop probes at once. A failed staging of a `restaging` lane is retried on the same schedule. A [reindex](#a-reindex-of-a-lane-flusso-doesnt-write) of the index opens a lane in any of the three states, except one parked on its seed. A lane flusso doesn't write:

```json
"users": {
  "applied_position": "0/16B3748", "searchable_position": "0/16B3748", "outstanding": 3, "stall_seconds": 412.0,
  "health": "blocked", "seed_blocked": false,
  "parked_since": "2026-11-19T12:03:11Z",
  "next_probe": "2026-11-19T12:10:03Z",
  "reason": "blocked: index [users_1a2b3c4d_1] blocked by: [FORBIDDEN/8/index write (api)];"
}
```

#### When a restart can't ensure an index

Each time a sink's run restarts, flusso **ensures** every index of the sink again: it checks the index's generation and its `flusso_meta` record, creating what's missing. When one index can't be ensured while the destination answers for others, only that index waits:

- **The lane** turns `restaging`. Its `reason` is `could not be ensured: <error>`, with the destination's answer. An index flusso didn't get to, because the destination stopped answering part way, reads `not tried: 8 indexes in a row could not be ensured before it`. The log says `the index was not ensured; its lane is staged again on its own while the sink's other indexes go on`.
- **The sink's other indexes** start and keep being written. The sink's `phase` is `live` (or `backfilling`), so `/readyz` isn't held by it.
- **The retry.** The lane is tried again at once (a lane that had only just reopened waits its backoff first), then on the [`[backoff]`](config-toml.md#backoff) schedule. Each try logs `staging the index again: it could not be ensured`; a failed one logs `could not stage the index again; trying again later` with that try's error, while `reason` keeps the error of the staging that left the lane out. The try that succeeds opens the lane, with no restart: `the index is staged again; the lane is open`.
- **Its backfill.** One that was running goes on from where it got. If the index's generation was recreated meanwhile, the backfill starts again from the first row. An unseeded index nobody asked a backfill for yet gets one.
- **Meanwhile** the lane writes nothing, and holds the replication slot and its fences: a `/wait` that needs the index doesn't pass. Set aside at a start, the index answers `503` `starting` at the wait's timeout until its lane opens, on its own: the sink's other indexes answer as usual. If that staging finds a rebuild under way (a reindex the previous process didn't finish), it answers `rebuilding` until the seed. `flusso_lane_parked{why="restaging"}` is `1`, so `FlussoLaneParked` fires after 5 minutes.

**After a reconnect.** Each time the replication stream opens again, the sink reads every index's records again. Each lane waits for its own read only, so one slow index (its meta shard not ready, [waited for](sink-opensearch.md#the-meta-documents) up to 24 s) or one that fails holds back none of the sink's other indexes:

- **A read that fails** sets that index aside, as above. Its `reason` is `could not be read again once the slot was held: <error>`, the log says `the index's records can't be read: its lane is staged again on its own while the sink's other indexes go on`, and `/wait` answers `503` `starting` until its lane opens.
- **When no index's records can be read** (the destination down, a refused login), the sink's run fails instead and is restarted after its [`[backoff]`](config-toml.md#backoff) wait. A request with no answer, or refused for its login (`401`, `403`), fails every index still to read at once, so this comes without reading each index alone first ([the requests](sink-opensearch.md#the-meta-documents)). `last_error` reads `sink <name>: no index's records could be read again once the slot was held (<n> of <m> failed; the first, <index>: <error>)`, and the log adds `: the sink's run fails, and is started again after its backoff`. A sink with one index does so whenever its read fails.

The same holds at a start whose replication slot was kept. A start with a new slot (the first one, or after the slot was [dropped](../operate/dropped-slot.md)) doesn't go on without the index: flusso can't tell whether an index it couldn't reach needs a rebuild before it starts reading, so the start retries with backoff, nothing read meanwhile, and the log says `staging failed; retrying` with the error of each index that failed.

**When the destination is down instead.** flusso can't tell one index's refusal from a destination that is down by the error alone, so it reads it from the indexes:

- **Some index was ensured:** the destination answers, and only the indexes that failed wait, as above. Once 8 indexes in a row fail, flusso stops trying more (the destination stopped answering) and leaves the rest `not tried`.
- **None of the first 8 was:** flusso tries up to 8 more, one at a time. The first that is ensured shows the destination answers.
- **None of those either:** the destination is down. The whole sink waits and retries with backoff, as for any failed restart, and the log says `staging failed; retrying`. At a start, nothing is read until it answers.

Two limits follow:

- **Sixteen refusals read as down.** A sink whose first sixteen indexes, in index-name order, are all refused while the rest are fine waits as if the destination were down.
- **A silent destination is slow to read as down.** Refused connections fail at once. A destination that accepts connections and never answers costs up to nine request timeouts before a restart reads it as down (the first 8 indexes at once, then 8 one at a time): 270 s at the OpenSearch sink's default [`timeout_secs`](sink-opensearch.md) of 30. A stop asked meanwhile starts no further try.

A closed `{prefix}flusso_meta` is read by every index, so none is ensured: the whole sink waits ([Write blocks](sink-opensearch.md#write-blocks)).

## GET /metrics

Prometheus exposition text. `404` with a note when metrics are disabled. Series are listed in [Metrics](metrics.md).

## GET /wait?position=\<position\>

Hold the request until a commit is readable: a fence. `position` is what the client read from the source after its commit; for Postgres, the LSN of a marker written after the commit (see [The source position](source-postgres.md#the-source-position)). The answer comes once every source commit at or before it has reached the requested level, or the timeout passes.

| Parameter | Type | Default | Meaning |
| --- | --- | --- | --- |
| `position` | string | — | The source position to wait for, in the source's own text form. |
| `until` | `applied` \| `searchable` | `searchable` | `applied`: the sink's writes up to it returned, so a fetch by id sees the commit. `searchable`: a search sees it too. |
| `sink` | string | none | Wait for this sink only. Omitted, the wait covers every sink, so the slowest one decides. |
| `index` | string, repeatable | none | Wait for these indexes only (`index=users&index=orders`). Omitted, the wait covers every index. A read needs only the indexes it reads, so a stalled index doesn't hold up reads of the others. |
| `timeout_ms` | int | `5000` | How long to hold the request. Values above `60000` are cut to `60000`. |

| Response | When |
| --- | --- |
| `200` | Reached. |
| `408` | The timeout passed first. Nothing is wrong with the request; ask again or give up. |
| `400` | `position` is missing or not a position the source can read, or `until`, `sink`, `index`, or `timeout_ms` is malformed. |
| `404` | `sink` is not a configured sink, or an `index` is not an enabled index. |
| `409` | At once: the position falls inside a [gap](#a-wait-inside-a-gap) on a lane the wait needs. Waiting can't help. `reason: gap`. |
| `503` | This process can't answer now, or can't vouch for the position yet. `Retry-After: 1`, and `reason` says why: `starting` (the source isn't following live changes yet: startup, the ingest engine restarting, a lane whose records aren't read yet since the slot last opened, or an index its start [set aside](#when-a-restart-cant-ensure-an-index) until it is staged and its lane opens), `stopping` (the [stop](cli.md#stopping)'s drain is over), `backfilling` or `rebuilding` (below), `detached` (at once: a lane the wait needs is [detached](#lane-health) short of the position). |

`200` and `408` share a body; errors carry `{"error": "…"}`, a `409` and a `503` also `"reason"`.

```json
{ "reached": true, "position": "0/16B3780", "until": "searchable", "sink": "primary", "indexes": ["users"] }
```

`position` is how far the lanes waited on have got (the slowest one): at or past the one asked for on `200`, short of it on `408`. `indexes` echoes the `index` parameters, empty when none was given.

A `503` for an index that is being seeded, rebuilt or is detached, or whose lane answers `starting`, also names the lanes holding it up:

```json
{ "error": "reads don't see this position yet: users on primary (rebuilding)", "reason": "rebuilding",
  "position": "0/16B3780", "lanes": [{ "index": "users", "sink": "primary", "state": "rebuilding" }] }
```

With several such lanes, `reason` is the strongest of their states: `detached`, then `rebuilding`, then `backfilling`, then `starting`. For `detached`, `position` is how far the detached lanes froze, `""` when none can say (a lane detached before this process started, or detached in the middle of a rebuild).

- **It only waits.** Nothing is flushed, refreshed or written sooner on a caller's behalf; an index with few documents to write [goes first](config-toml.md#concurrency) whoever waits. Under a draining backlog `searchable` trails `applied` by up to the sink's [`refresh_interval`](sink-opensearch.md#refresh).
- **It vouches only for what reads see.** While a sink seeds an index for the first time, reads see it filling; while it rebuilds one (a [reindex](../operate/reindex.md), including one [waiting to stage](#when-the-reindex-cant-stage), or every seeded index after the [slot was lost](../operate/dropped-slot.md)), reads see the old copy and live writes go to the new one. A wait that needs such an index holds, and is answered `200` the moment the index is seeded and covers the position. If the timeout comes first it is `503` with `reason: backfilling` or `rebuilding` instead of `408`. During a reindex the old copy still serves everything written before the reindex began, so a wait for such a position is `200` throughout. A process that starts in the middle of a reindex knows nothing of what the old copy holds, so it vouches for nothing of that index until the swap, also when it starts with [`--skip-backfill`](cli.md#run), which leaves the swap to a later start. Without the slot, the old copy misses changes, so after a lost slot nothing is vouched for until the rebuild is seeded. The reason is `rebuilding` when any lane holding the wait rebuilds, else `backfilling`.
- **Each index gets there on its own.** One commit that touches two indexes can be written to one well before the other, or one index can be [down](config-toml.md#a-failing-index) while the other is written. A wait naming one index passes once that index has it; a wait naming both, or none, passes once both have it. The index whose root table holds the changed row [goes first](config-toml.md#concurrency): a wait naming only that index passes before the indexes that embed the row hold the change, while a wait naming an embedding index, a sink alone, or nothing waits for the whole change.
- **A position already passed answers at once**, however old it is.
- **During a stop it keeps answering.** A wait open when the stop begins, or opened during the drain, is answered `200` if its position lands meanwhile: that is when in-flight commits reach the sinks. While a wait on `searchable` is open the drain also waits out the sink's refresh interval, inside the stop's deadline. Once the drain is over every wait still open is answered `503` with `reason: stopping`, and so is a new one.
- **A detached lane answers at once.** It vouches for what its index had reached at the detach and never moves past it: a wait for a position up to there passes, one past it is `503` with `reason: detached` at once, never held. See [Bring back a detached index](../operate/detached-index.md).
- **Right after each opening of the slot**, a lane answers `starting` until its sink has read the index's records under the new stream, normally well under a second ([a read that is slow or fails](#when-a-restart-cant-ensure-an-index) holds only its own index); a wait held over it passes once they're read. A gap, a detached, rebuilding or backfilling lane answers as itself meanwhile. See [Run one flusso per slot](../operate/one-process-per-slot.md#while-flusso-doesnt-hold-the-slot).
- **A `503` means ask again**, against the same address, until your own timeout. The position is the source's own (a WAL LSN), so the next process answers the same question: it starts from the position the last one confirmed, which after a graceful stop covers everything the last one indexed.

### A wait inside a gap

A [reattach](#post-indexesnamereattachsinknameaccept_gaptrue) accepts that the changes from a lane's detach to its attach never reach its index: a **gap**. A wait whose position falls inside a gap of any lane it needs is answered `409` at once, naming each such lane and its gap (`from` and `to` in the source's text, `null` for an end not known):

```json
{ "error": "the position falls inside changes a reattach accepted as missing: users on audit (from 0/16B3748 to 0/17C0010); reindex the index on a sink that can rebuild it",
  "reason": "gap", "position": "0/16C0000",
  "lanes": [{ "index": "users", "sink": "audit", "state": "gap", "gap": { "from": "0/16B3748", "to": "0/17C0010" } }] }
```

A position before a gap's `from` or after its `to` is waited on as usual, and an empty gap (its `to` at or below its `from`) refuses nothing. A gap whose `from` is `null` reaches back to the first position: every position up to its `to` is refused. The gaps are kept with the seed marker, so a restart refuses the same positions; a seed of the index ends them. A `409` is checked before anything else, so it wins over every `503` reason. Name the read's indexes (`index=…`) so a gap on another index doesn't refuse it.

The runbook is [Read your own writes](../operate/read-your-writes.md); the Rust client is [Reading your own writes](../query/read-your-writes.md).

## GET /indexes/\<name\>/status

One index's [ingest state](#per-index-ingest-state): the same object as `/status`'s `ingest.indexes.<name>`. Public surface; the private one answers `404`.

```sh
curl -s localhost:9464/indexes/users/status
```

| Response | When |
| --- | --- |
| `200` | The entry. |
| `400` | `{"error": "invalid index name \"…\""}`: not an index name. |
| `404` | `{"error": "unknown index <name>", "indexes": ["orders", …]}`: not an enabled index. `indexes` lists the enabled ones. |

## GET /indexes

Every sink's `indexes` map from `/status`: `{"primary": {"users": "seeded", …}, "audit": {…}}`. Enabled indexes only. Basic auth required.

## POST /indexes/\<name\>/reindex[?sink=\<name\>]

Stage a from-scratch rebuild of one index into a fresh generation on one sink, or on every sink when `sink` is omitted. Basic auth required; the public surface answers `404`. New in 0.19; the route it replaces is on the [upgrade page](../operate/upgrade-to-0-19.md#reindex-moved-to-the-index-path).

```sh
curl -u admin:… -X POST 'http://10.0.0.5:9465/indexes/users/reindex?sink=primary'
```

| Response | When |
| --- | --- |
| `202 Accepted` | Queued: `{"index": "users", "sink": "primary", "queued": true, "queued_on": ["primary"]}`, with `"sink": null` for every sink; `queued_on` lists the sinks it was queued on. Each targeted sink engine stages the new generation between two batches and requests its own snapshot; nothing restarts, reads stay on the old generation until the swap, and untargeted sinks are untouched. A sink with `backfill = false` logs and ignores it. Without `sink`, `skipped` lists the sinks it [didn't queue on](#a-reindex-that-is-skipped), when any. Watch `/status` for the index leaving and returning to `seeded` under that sink. On a [detached](#lane-health) index it begins a rebuild: [Bring back a detached index](../operate/detached-index.md). |
| `400` | `{"error": "invalid index name \"…\""}` or `{"error": "invalid sink name \"…\""}`. |
| `401` | Credentials missing or wrong. |
| `404` | `{"error": "unknown index <name>", "indexes": [...]}`: not an enabled index. `{"error": "unknown sink <name>"}`: not a configured sink. |
| `409` | `{"error", "reason", "index", "skipped": [{"sink", "reason"}]}`: the sink named, or every sink, is [skipped](#a-reindex-that-is-skipped). `reason` is the first one's. Nothing is queued. |
| `503` | Stopping: `Retry-After: 1` and `{"error": "flusso is stopping and takes no operation; ask the next process", "reason": "stopping"}` ([stopping](cli.md#stopping)). Otherwise `{"error": "…"}`: that sink's operation queue is full (retry shortly), or its engine has stopped for good. |

Without `sink`, each sink stages on its own: one that can't stage doesn't hold up the others.

### A reindex that is skipped

A lane whose index is being rebuilt after a detach takes no second reindex, and a detached lane on a sink that can't rebuild needs a reattach instead. Such a sink is skipped, with one of these reasons:

| `reason` | The lane |
| --- | --- |
| `the index is being rebuilt (starting)` | A rebuild waits for the lane's attach. |
| `the index is being rebuilt` | A rebuild runs, the lane open. |
| `the rebuild waits for the block on the serving generation: <the lane's reason>` | The rebuild's seed is [parked](sink-opensearch.md#an-old-generation-that-cant-be-retired) on the old generation's block; its complete generation is kept. Lift the block. |
| `this sink can't rebuild the index (backfill = false): flusso reattach <index> --sink <sink> --accept-gap` | Detached, on a `backfill = false` sink: [reattach](#post-indexesnamereattachsinknameaccept_gaptrue) it. |

A rebuild whose lane is parked or restaging for another reason isn't skipped: the reindex starts it again.

### A reindex of a lane flusso doesn't write

A reindex is also the way out for a [lane](#lane-health) stuck on something that lives in the index. What it does depends on the lane's `health` when it is staged:

| Lane | What the reindex does |
| --- | --- |
| `open` | Stages a new generation and backfills it. If the index's backfill is still running, it does nothing: that backfill is already rebuilding. |
| `refused` or `blocked` | Opens the lane. The item it was stuck on isn't written again: its documents come from the new generation's backfill, which reads every row after the reindex. Items behind it are written into the new generation. |
| `blocked` on its seed | Stages nothing: the index is still unseeded. The backfill runs again into the same new generation, and the lane parks at the seed again while the old generation's block stands ([details](sink-opensearch.md#an-old-generation-that-cant-be-retired)). |
| `restaging` | Opens the lane; the items it held are written into the new generation. |
| not `open`, with the index's backfill still running | Cuts that backfill and starts it again from the first row. |

**Until the new generation is seeded:**

- The stuck item's change and every later change on the lane count as not landed, so the replication slot stays before them, and `pinned_by` can name the lane.
- The lane reads `open`, yet its `stall_seconds` keeps growing: a long backfill can fire `FlussoLaneStalled` ([A lane is stalled](../operate/stalled-lane.md#unstick-a-lane-with-a-reindex)).
- A [`/wait`](#get-waitpositionposition) that needs the index holds, and answers `503` with reason `rebuilding` at its timeout.

At the seed the stuck item is acknowledged and the lane's positions move on. The log says `reindexed: the lane is open; its parked item waits for the new generation's backfill` when the lane opens.

**What it cures.** The new generation comes from the same schema and mapping, so a reindex cures what lives in the index: `index.blocks.write` on that index, a closed index (the seed drops the closed generation), settings or a mapping changed by hand, an `index_settings` change picked up by a restart. It doesn't cure:

- **A row the mapping refuses.** The new backfill is refused at that row, the lane parks `refused` again, and the reindex completes once the row is fixed ([fresh build](index-and-on-error.md#a-refused-lanes-fresh-build)).
- **A block on the whole cluster.** The new generation can't be created ([below](#when-the-reindex-cant-stage)).
- **`index.blocks.read_only` or `read_only_allow_delete` on the old generation.** The seed can't retire it, so the lane parks `blocked` at the seed until the block is lifted ([details](sink-opensearch.md#an-old-generation-that-cant-be-retired)).

### When the reindex can't stage

The call has already answered `202`. When the sink can't create the new generation, or can't ask for its backfill, the reindex waits and is tried again on its own:

- **The lane** turns `restaging`, its `reason` `the reindex could not stage: <error>` (or `the reindex could not ask for its backfill: <error>`), and the log says `the reindex could not stage; the lane waits for it and it is tried again`. A lane that was `open` stops being written; a parked lane stays held.
- **The retry** follows [`[backoff]`](config-toml.md#backoff): the first wait, doubling to the longest. A momentary error heals by itself. The retry that stages is the reindex, as in the table above.
- **The sink's other indexes** keep being written.
- **Alerts.** `flusso_lane_parked{why="restaging"}` is `1`, so `FlussoLaneParked` fires after 5 minutes.
- **`/status`** shows the index `rebuilding` under the sink once the new generation was created (`could not ask for its backfill`); while it can't be created, the index keeps its state.
- **Fences.** A `/wait` that needs the index answers `503 rebuilding` at its timeout, until the new generation is seeded.
- **The slot** stays before the lane's oldest change not written.

**A restart keeps or drops it.** The waiting reindex is kept in memory. A sink engine that fails and restarts keeps it. A restart of flusso keeps only what the sink already recorded:

| When flusso stopped | The next start |
| --- | --- |
| The new generation was created; a later step failed | Backfills it. |
| The index's backfill was still running when the reindex was asked | Resumes that backfill. |
| Anything else | The reindex is gone. Ask for it again if the lane is still stuck. |

Either way the item the lane was stuck on is written again like any other, so a cause still in place parks the lane again. A stop drops a reindex not staged yet, too ([Stopping](cli.md#lanes-flusso-doesnt-write-at-a-stop)).

The runbook is [Reindex without downtime](../operate/reindex.md); the CLI wrapper is [`flusso reindex`](cli.md#reindex).

## POST /indexes/\<name\>/reattach?sink=\<name\>&accept_gap=true

Reattach a [detached](#lane-health) lane on a sink with `backfill = false`, which can't rebuild the index, accepting that the changes made while it was detached never reach it: a [gap](#a-wait-inside-a-gap). Basic auth required; the public surface answers `404`. Both parameters are required.

```sh
curl -u admin:… -X POST 'http://10.0.0.5:9465/indexes/users/reattach?sink=audit&accept_gap=true'
```

The answer waits for the sink engine's verdict, given between two batches, for at most 30 s.

| Response | When |
| --- | --- |
| `202 Accepted` | Started: `{"index": "users", "sink": "audit", "started": true}`. The sink checked the records, kept the gap with the seed marker and deleted the detach record; the lane is being attached (`attaching: true` in `/status`), then opens with its gap under `gaps`. |
| `400` | `{"error", "index"}`: an invalid index name, `sink` missing (`name the sink: a reattach is for one lane (?sink=<name>)`) or invalid, or `accept_gap` not exactly `true` (`a reattach drops the changes made while the lane was detached: say so with accept_gap=true`). |
| `401` | Credentials missing or wrong. |
| `404` | `{"error": "unknown index <name>", "indexes": [...]}` or `{"error": "unknown sink <name>", "index"}`. |
| `409` | `{"error", "reason", "index", "sink"}`: the reattach doesn't apply, and `reason` says what does. [The reasons](#a-reattach-that-is-refused). Nothing changed. |
| `503` | Stopping: `Retry-After: 1` and `reason: stopping`, as for a reindex. Otherwise `{"error", "index"}`: the sink's operation queue is full or its engine stopped; `the reattach failed: <error>. …` (the lane still `detached` in `/status`: ask again; `attaching` or open: it took effect); the sink engine's run ended before the reattach started (nothing changed: ask again); or `no verdict within 30s: …` (it may still start: watch `/status`). |

### A reattach that is refused

| `reason` | Means |
| --- | --- |
| `this sink can rebuild the index (backfill = true), with nothing missing: flusso reindex <index> --sink <sink>` | A [reindex](#post-indexesnamereindexsinkname) rebuilds it instead, with no gap. |
| `the lane is not detached` | Nothing to reattach. |
| `the lane is being attached already` | A reattach or rebuild is under way. |
| `the sink keeps no detach record of the index: it is not detached` | The records say otherwise than the lane. |
| `the seed marker is not on the generation reads see (a demotion not finished); restart flusso: …. If a start leaves it so (the generation the record names is gone), set backfill = true on sink <sink> and restart flusso: the start rebuilds the index` | Restart flusso, which puts the record back to detached, live only, on the generation reads see; then reattach again. The refusal comes back after the restart only once a generation index of the index was deleted by hand, so the record names a generation that is gone ([a known limit](../operate/detached-index.md#a-known-limit)). The way out the reason names, `backfill = true` and a restart, then starts a rebuild that may never be taken as finished. |
| `the record was written while this sink could rebuild; restart flusso: …` | The same. |
| `the record says <record>, not detached; restart flusso: …` | The same. |
| `the record was read without its version` | Ask again. |
| `this process doesn't hold the slot …`, `the records, read under an earlier stream, could not be read again …`, `another process changed the records …` | flusso doesn't hold the replication slot right now: [what waits for it](../operate/one-process-per-slot.md#while-flusso-doesnt-hold-the-slot). Ask again once it does. |

The runbook is [Bring back a detached index](../operate/detached-index.md); the CLI wrapper is [`flusso reattach`](cli.md#reattach).
