# Sink: OpenSearch

A `[sinks.<name>]` table with `type = "opensearch"`: the connection and bulk options, the index settings it applies, and how the sink names, maps, refreshes, and seeds the indexes it owns.

{{#include generated/sink-opensearch.md}}

`<NAME>` in the override variables is the uppercased sink name: `[sinks.primary]` reads `PRIMARY_OPENSEARCH_URL`. Precedence is in [Environment variables](environment.md#config-values).

## Retries

A write sends its documents in bulk requests and retries what can succeed on a second try, up to `max_retries` times, waiting 200 ms and doubling:

| What failed | Retried | After the last retry |
| --- | --- | --- |
| The whole request: no response, or a non-2xx status | the whole request | the write fails |
| Single documents refused as **busy**: HTTP 429 (a full write queue, a circuit breaker, a flood-stage disk block) or 503 (a shard unavailable or timed out) | only those documents; the rest of the request is already written | the write fails |
| Single documents refused because their **index** refuses writes (a [write block](#write-blocks), a role without write permission on it) or is gone (`index_not_found_exception`) | not inside the write | n/a: the index's lane parks, or is staged again (see [Write blocks](#write-blocks) and [Seeding](#seeding)) |
| Single documents refused for any other reason (a mapping conflict, a malformed value, a version conflict) | never: the same document is refused again | n/a: each is an [item-level rejection](index-and-on-error.md#on_error), reported once |
| An answer flusso can't read, or one that reports failures for another number of documents than the request held | never | the write fails at once: no document of it can be told written from refused |
| The server's certificate | never | the write fails at once (see below) |

A busy document never reaches [`on_error`](index-and-on-error.md#on_error): under `skip` it is not quarantined, and under `stop` it doesn't park its lane. When the write fails, the sink engine restarts with backoff (one second, doubling to 60 s while it keeps failing, back to one second once a restart writes a batch) and the batch it held comes back, so nothing it carried is confirmed or lost.

**What flusso asks back.** Every bulk request carries `filter_path=errors,took,items.*.status,items.*.error`, so OpenSearch answers each document with its status, and its error when it has one, and leaves out the index, id, version and shard counts flusso never reads. Each document keeps its place in the answer, which is how a refused or busy one is matched to what was sent. When the answer says `"errors": false`, the per-document part isn't read at all. A proxy in front of the cluster that matches or rewrites bulk requests has to pass the parameter on and keep the answer's shape. A delete of a document OpenSearch doesn't hold is answered `404` with no error and counts as applied, never as a rejection.

What a long busy spell costs:

- **The sink falls behind.** While it retries (a full disk, a cluster refusing work for minutes) its lane fills, the ingest engine is paced to it, and the replication slot keeps WAL on the Postgres server until the sink catches up. Watch the sink's lag and the slot's retained WAL; see [Watch it run](../operate/watch-it-run.md).
- **A backfill slows itself down.** A sink that runs more backfill writes than `writes` halves them at a busy answer and takes them back one every 10 seconds without one: [When the destination is busy](config-toml.md#when-the-destination-is-busy). Live writes keep `writes`.
- **A redelivered batch is written again in full.** The documents OpenSearch accepted before the write failed are rewritten, with `refresh=true` when the sink is caught up: more load on a cluster that is already refusing work. Each resend logs `OpenSearch refused documents as busy; resending them` with the count and OpenSearch's reason; a write that runs out of retries fails with `… still refused as busy after <n> retries`.

## Write blocks

Some refusals are about an **index**, not its documents. The sink reports them per index, so the sink engine holds that index's lane and keeps writing the others. None of them reaches [`on_error`](index-and-on-error.md#on_error): nothing is quarantined under `skip`, and `stop` isn't consulted.

| OpenSearch answers each item | Cause | The lane |
| --- | --- | --- |
| `403 cluster_block_exception` | `index.blocks.write` or `index.blocks.read_only`, set by an operator | `blocked` |
| `403 security_exception` | a role without write permission on that index | `blocked` |
| `400 index_closed_exception` | the index closed with `POST /<index>/_close` (some versions answer `403 cluster_block_exception`, `FORBIDDEN/4/index closed`, instead) | `blocked` |
| `404 index_not_found_exception` | the generation was deleted while flusso runs: see [Seeding](#seeding) | `restaging` |

A `blocked` lane writes its oldest batch again alone on the [`[backoff]`](config-toml.md#backoff) schedule (1 s, doubling to 60 s, by default). Once the block is lifted the next try lands and the lane resumes, with no restart. Meanwhile [`/status`](http.md#lane-health) shows the lane `blocked` with OpenSearch's reason, and the lane holds the replication slot: the runbook is [A lane is stalled](../operate/stalled-lane.md).

**A closed index** gets its own reason, `index [<generation>] is closed`, since OpenSearch's reads only `closed`. Opening that generation (`POST /<generation>/_open`, or through its alias) lets the next try land. It doesn't stop the sink from starting either: staging skips the refresh it can't make on a closed generation, and the lane parks at its first write. **`{prefix}flusso_meta` is not covered**: closed, it fails the sink's staging, so none of the sink's indexes is written until it's opened.

```text
{"index":{"status":403,
  "error":{"type":"cluster_block_exception","reason":"index [users_1a2b3c4d_1] blocked by: [FORBIDDEN/8/index write (api)];"}}}
```

Two look alike and aren't index-wide:

- **The flood-stage disk block** answers `429`, so it is [busy](#retries): resent inside the write, and a write still refused after `max_retries` fails and restarts the sink. `index.blocks.read_only_allow_delete` set by hand is the same block (`TOO_MANY_REQUESTS/12/… read-only-allow-delete block`), so it is busy too.
- **A request-level 403** (the whole `_bulk` refused: credentials, a role with no bulk permission at all) fails the write, and the sink restarts with backoff.

## TLS and transport errors

An `https://` cluster's certificate is verified against the Mozilla root bundle built into flusso. The operating system's trust store is never read, so a CA installed into the container's store changes nothing. For a cluster behind a private or company CA, point `ca_file` at its PEM bundle: those certificates are trusted on top of the Mozilla roots, verification stays on.

```toml
[sinks.primary]
type = "opensearch"
url = "https://search.internal:9200"
ca_file = "/etc/flusso/opensearch-ca.pem"
```

The file is read when the sink starts: a missing file, or one with no `-----BEGIN CERTIFICATE-----` block, stops the start with the path in the message. `flusso check` and `flusso build` don't read it, so the file only has to exist where flusso runs. To trust the OS store's CAs as well, point `ca_file` at its bundle (`/etc/ssl/certs/ca-certificates.crt` on Debian). `tls_verify = false` skips verification altogether, `ca_file` included (flusso warns at start when both are set); keep it for a local cluster.

A refused certificate is configuration, not a network blip, so a bulk request it fails is **not** retried: the write fails at once, whatever `max_retries` says, and the sink engine restarts with backoff until the certificate is trusted.

A request that gets no HTTP response is reported, in the log and in [`/status`](http.md#get-status), with its cause. A refused certificate reads:

```text
write failed: listing indices failed: error sending request for url (https://127.0.0.1:9200/_cat/indices/users_00000239?h=index&format=json): client error (Connect): invalid peer certificate: UnknownIssuer
```

A refused connection ends in `tcp connect error: Connection refused` instead. Credentials written into the `url` (`https://user:pass@host`) never appear in the message.

## Cluster requirements

| Requirement | Detail |
| --- | --- |
| OpenSearch 2.x | The query side also speaks Elasticsearch 7.x. |
| A reachable HTTP(S) endpoint | The `url`. |
| A user that can create, alias, write, and delete flusso's indexes, and read their settings | Plus the small `{prefix}flusso_meta` index. Staging and seeding read each generation's `index.uuid` (`GET /{generation}/_settings/index.uuid`). Staging reads each index's [meta documents](#the-meta-documents) with `POST /{prefix}flusso_meta/_mget`, so the role needs `indices:data/read/mget` there (the `read` action group has it); without it the sink retries its staging and writes nothing. |
| `cluster:monitor/state` | Only with [`backfill_tuning`](#backfill-tuning) on (the default): flusso reads each loading generation's primary terms with `GET /_cluster/state/metadata,routing_table/{generation}`. A role without it still works: its indexes are backfilled with their configured settings, and a warning says so. |
| `indices:admin/flush` on flusso's indexes | Only with `backfill_tuning` on: a generation that loaded is flushed (`POST /{generation}/_flush`) before it is seeded, which no earlier version did. Asked once before a generation is tuned, so a role without it also keeps its configured settings, with a warning. The tuning's settings updates need what the seed's `refresh_interval` update already did. |
| `cluster:monitor/nodes/info` | Unless both the number of backfill writes ([`[concurrency] backfill_writes`](config-toml.md#backfill-writes) or `writes`) and their size ([`backfill_write_mib`](config-toml.md#backfill-write-size)) are set: flusso reads the data nodes' processors and heaps with `GET /_nodes/data:true/os,jvm`. A role without it still works: backfill pages are written `writes` at once, each write sized as a live one, and one warning names the permission. See [Backfill writes](#backfill-writes). |
| `analysis-icu` on every node | Only with `text_analysis = "icu"`. |
| `GET /` (`cluster:monitor/main`) | Only with two or more OpenSearch sinks: `check` and `run` read each cluster's `cluster_uuid` there to refuse [two sinks on one cluster](checks.md#two-opensearch-sinks-on-one-cluster). Without it the comparison is skipped with a warning, and the run goes on. |
| A cluster of its own | Per OpenSearch sink of a deployment: two on one cluster are [refused](checks.md#two-opensearch-sinks-on-one-cluster). |
| `action.auto_create_index` excluding flusso's generations | Recommended. Keep `{prefix}flusso_meta` allowed (it's created by its first write) and forbid `{prefix}{logical}_*` for each index, first match wins; [why](#why-forbid-auto-create). With no `prefix`: `+flusso_meta,-users_*,-orders_*,+*`. With `prefix = "staging_"`, every entry carries it: `+staging_flusso_meta,-staging_users_*,-staging_orders_*,+*` (an unprefixed entry never matches, and the trailing `+*` lets auto-create through). |

## Index naming

| Name | Is | Purpose |
| --- | --- | --- |
| `{prefix}{logical}_{hash}` | alias | The **hash alias**. What flusso and `flusso-query` address. The hash derives from the schema. |
| `{prefix}{logical}_{hash}_{n}` | index | A **generation**: the concrete index holding data. `n` increments on reindex. |
| `{prefix}{logical}` | alias | The **convenience alias** for humans and dashboards. Best-effort: if a real index already owns the name, flusso warns and carries on. |
| `{prefix}flusso_meta` | index | The [meta documents](#the-meta-documents). The **seed marker**, one per index: its active generation, that generation's `uuid` (its `index.uuid`, see [Each generation's identity](#each-generations-identity)), its seeded state, and, while it is unseeded, how far its backfill got (`walked`: the source's own text and the generation it was recorded for), so a restart resumes after it, and the primary terms it began loading with, or that it left loading (`loading`, see [Backfill tuning](#backfill-tuning)). `walked` is written as a partial update, never creating a doc, and read only while the doc is unseeded and names the same generation. |

A structural schema change moves the hash, so the new shape gets a fresh alias and generation, re-seeded from scratch, rather than colliding with the old mapping. An on-demand reindex builds generation `n+1` behind the same hash alias while `n` keeps serving, then the alias flips atomically and `n` is dropped, along with any other `{logical}_{hash}_{n}` nothing serves. A reindex while the index is still unseeded does nothing: a rebuild from scratch is already pending. See [Reindex without downtime](../operate/reindex.md).

Writes to a **seeded** index go through the hash alias, each bulk item flagged `require_alias`, so a write never creates an index under that name. Writes to an **unseeded** generation (first seed, or a rebuild while the alias still serves `n`) go to the generation by its concrete name.

### The meta documents

`{prefix}flusso_meta` holds up to three documents per index, all keyed by its hash alias:

| `_id` | Holds |
| --- | --- |
| `{prefix}{logical}_{hash}` | The seed marker (see the table above), plus `stamp`, `gaps` and, while a detach has moved it, `detaching_from`. |
| `detach:{prefix}{logical}_{hash}` | The **detach record**, while the index is [detached](../operate/detached-index.md) or being rebuilt after a detach: its `state` (`detached` or `rebuilding`), whether it is `live_only` (a `backfill = false` sink), the generation `serving` reads, why, how many rebuilds began, and `through`, where reads stood at the detach. Once a seed or a reattach is done with it, a **tombstone** (`state: "forgotten"`) takes its place instead of a delete, and reads as no record. |
| `stuck:{prefix}{logical}_{hash}` | Reserved. Read, never written. |

- **`stamp`**, on the marker and the record, names the process that last wrote it: `{"writer", "seq"}`, one writer per sink engine per process start, so a process tells its own writes from [another's](../operate/one-process-per-slot.md). A marker an older flusso wrote has none until it is next written.
- **`gaps`** lists the changes each [reattach](../operate/detached-index.md#what-a-gap-means) accepted as missing, `{"from", "to"}` in the source's text. Only the seed of a new generation drops them: a rebuild, a reindex or a recreated generation carries them until it is seeded, and an unseeded index keeping gaps on the generation reads see is rebuilt, never backfilled in place ([Ending a gap](../operate/detached-index.md#ending-a-gap)).
- **`detaching_from`**: a detach moves the marker to a new, unseeded generation past every existing one and keeps where it was in `detaching_from` (its generation, seeded state, `uuid`, `walked`, `gaps`), writes the record, then deletes every generation but the one serving. Every write is conditional on the version read.

These documents are flusso's own bookkeeping, not an interface: their fields can change between releases.

Every staging of an index (a start, a sink's restart, a reindex, and each of their retries) reads all three first, in one `POST /{prefix}flusso_meta/_mget`, before anything else touches the index:

- **After a reconnect** every index's records are read together: one `_mget` per 100 indexes, sent one after another. The indexes whose documents say the meta shard isn't ready wait for it together, with one wait, then only they are read again. A request OpenSearch answers but refuses as a whole (a `429`, `502`, `503` or `504`, or an answer that isn't its documents) is read again index by index, at most 8 at once, so a refusal caused by one index's documents holds only that index. A request that gets no answer (a refused connection, a TLS failure, the client's timeout) or whose login is refused (`401` or `403`) fails every index still to read at once, with no further request: reading each alone would only repeat it. Each index is decided from its own documents as soon as they arrive ([what one failed read does](http.md#when-a-restart-cant-ensure-an-index)).
- **A rebuild nothing recorded** is looked for with one `GET /_alias/{prefix}{logical}_{hash}`, only while the seed marker is unseeded, no detach moved it, no detach record is kept, and it names a generation past the first: a marker on another generation than the alias serves is a [reindex](../operate/reindex.md) or a rebuild over a gap still to be seeded. A seeded index, a first backfill and a `backfill = false` sink that was never rebuilt make no such request. Its failure fails the read: `alias lookup failed: HTTP <status>: …`. The role already needs that alias read for seeding and reindexing.
- **Beside a detach record** the alias is read once more, with the same `GET /_alias/{prefix}{logical}_{hash}`, only while the seed marker is unseeded, no detach moved it, and it stands on another generation than the record names. A marker on the generation the alias serves then reads as on it, and the index is detached again ([why](../operate/detached-index.md#options-and-variations)). No other state makes this request.
- **Nothing kept reads as empty**: the meta index missing (a `404` with OpenSearch's `index_not_found_exception`) or a document not found.
- **Any other answer fails the staging**, and it's retried like any failed staging ([details](http.md#when-a-restart-cant-ensure-an-index)): a `403` (a role without `indices:data/read/mget`), a `404` that isn't OpenSearch's (a reverse proxy, a wrong path in the `url`), a timeout, a `5xx`. The error reads `reading the detach records failed: HTTP 403 Forbidden: …`.
- **A meta index not ready yet** (just created, or its primary shard recovering) is waited for, on this read and every other read of `{prefix}flusso_meta`: flusso waits for an active primary and reads again until the read answers, under one deadline, the sink's `timeout_secs` less a fifth (at least 1 s), kept between 0.5 s and 30 s: 24 s at the default `timeout_secs = 30`. Past it the read fails with `the meta index's primary shard ({prefix}flusso_meta shard 0) was not ready within 24s: <the last refusal>`, and the staging is retried like any failed staging. A start waits for such an index, up to that deadline, before its other indexes open; after a reconnect only that index waits. One index's records can be unready while others read only when `{prefix}flusso_meta` has several shards: flusso creates it implicitly, by its first write, so a catch-all index template can give it several.
- **A `detached` record** stages the index detached: not ensured, not backfilled, its lane out of the slot's minimum. **A `rebuilding` record** resumes the rebuild on a start that backfills, and puts it back to detached on one that can't. A record that can't be acted on as it stands (one this version can't read, or one whose seed marker isn't where the record says it should be) detaches the index again. See [Bring back a detached index](../operate/detached-index.md). A `stuck:` document is read and not acted on.
- **A marker carrying `detaching_from` with no record beside it** (a detach that died between its two writes) is put back as `detaching_from` says it was, gaps included, conditionally on the marker read (logged at warn); one this version can't read is logged at error level and left as is.

## Mapping

Each index is created up front from the resolved schema mapping with `dynamic: strict`: types come from the schema, and a document with an unmapped key is rejected. The one open spot is a [`map`](objects-and-maps.md#map): its object takes runtime keys, and a `dynamic_templates` entry per map (named `flusso_map:<path>`, matching `<path>.*`) maps each key like a plain field of the map's `values`. An index that already exists is left as is. The `on_error` policy decides what an item-level rejection does; see [Index entries and on_error](index-and-on-error.md#on_error).

## Document ids

A document's `_id` is its root key as a string. OpenSearch caps an `_id` at **512 bytes** of UTF-8, not characters: 512 ASCII characters fit, 257 two-byte characters (`é`) don't. A long `text` key can go over, and so can a `bytea` key past 255 bytes, since its id is the `\x…` hex text.

OpenSearch checks ids before it runs a bulk request, and one bad id refuses the whole request. So the sink checks first: a document it would refuse is **rejected on its own**, never sent, and the rest of the write lands. The id is never truncated or hashed, since that would point the row at a different document.

| Operation | Id | Outcome |
| --- | --- | --- |
| upsert | 1 to 512 bytes | Sent. |
| upsert | over 512 bytes | Rejected: `document id is 600 bytes; OpenSearch accepts at most 512 bytes in an _id`. |
| upsert | empty | Rejected: `document id is empty; OpenSearch needs a non-empty _id`. |
| delete | empty | Not sent, and not a rejection: no document has an empty id. |
| delete | over 512 bytes | Sent. OpenSearch answers `not_found`: no document can carry that id. |

A rejected id is an item-level rejection like any other, so the index's [`on_error`](index-and-on-error.md#on_error) decides it and nothing retries it:

- **`skip`**: the document is quarantined and the batch is acked. The log carries `document rejected by sink; quarantining and continuing` with the `index`, `id`, and `reason` (a log line and `last_error` show the first 64 characters of a longer id, then its length); [`/status`](http.md#get-status) counts it in `documents_quarantined`, and the [`flusso.documents.quarantined`](metrics.md) counter goes up. The row stays out of the index until its key changes.
- **`stop`**: the rest of the batch is written, and the index's lane **parks** with the batch unconfirmed, while the sink's other indexes keep being written. [`/status`](http.md#lane-health) shows the lane `refused` with the reason `refused: id kkkk… (600 bytes) (document id is 600 bytes; …)`. Each probe writes a [fresh build](index-and-on-error.md#a-refused-lanes-fresh-build) of the document and is refused again, until the row's key is shortened or the row deleted, or the policy is `skip` and flusso restarted. See [A lane is stalled](../operate/stalled-lane.md).

## Index settings

`index_settings` adds OpenSearch index settings to the indexes the sink creates, in two places:

| Where | Applies to |
| --- | --- |
| `index_settings` in `[sinks.<name>]` | Every index this sink creates. |
| `index_settings` in an `[[index]]` entry's `[index.sinks.<name>]` | That index only, on that sink. |

{{#include generated/sink-opensearch-index.md}}

A key is a setting name, with or without the `index.` prefix (`"mapping.total_fields.limit"` = `index.mapping.total_fields.limit`); nested tables flatten to dotted keys. The typical use is raising the mapping limits a wide document hits: `index.mapping.total_fields.limit` (1000 by default, and each `text`/`keyword` field costs 3–4 fields with `auto_subfields` on; see [Keep content without indexing it](../author/keep-content-unindexed.md) to shrink the mapping instead), `index.mapping.nested_fields.limit`, `index.mapping.nested_objects.limit`.

**Precedence**, highest first:

1. Keys flusso owns, **rejected** by `build`, `check`, and `run` rather than silently dropped: `index.refresh_interval` (see [Refresh](#refresh); set the `refresh_interval` option instead), anything under `index.analysis` (the `flusso_*` components) or `index.blocks` (flusso must write, swap aliases, and update settings), and `index.hidden` (generations are found by wildcard, which skips hidden indexes).
2. The index's own `index_settings`.
3. The sink-wide `index_settings`.
4. The typed `number_of_shards` and `number_of_replicas` options.

A higher layer replaces the same key and any key nested under or above it. They also reject a key given twice (`mapping.x` and `index.mapping.x`), a key that is both a value and a table, an empty table, and `null`. That is all flusso checks: an unknown key, a wrong case, or a bad value passes through as written and fails index creation.

> **Warning:** some settings flusso leaves open weaken its guarantees. `index.translog.durability = "async"` lets OpenSearch acknowledge a bulk before it is durable, and flusso then confirms the replication slot past it. ([Backfill tuning](#backfill-tuning) uses the same setting only on a generation that is still being backfilled, and checks for what it can lose before the index is seeded; set here, it applies to the seeded index too, with no such check.) `index.mapping.ignore_malformed` and `index.mapping.coerce` drop or reshape values that `on_error` would otherwise see as rejections.

**When settings apply.** Settings are read when a generation is **created**: the first seed, a schema change, or a [reindex](../operate/reindex.md). Changing them never updates a live index and never triggers a rebuild on its own, because they are not part of the content hash. The sink reads its settings once, at startup, so a reindex against a running flusso still uses the old ones. To apply a change, restart (or redeploy) flusso with the new config, then run `flusso reindex <index>`: the new generation is created with the new settings and the alias flips to it.

```toml
[sinks.primary]
type = "opensearch"
url = "https://search.internal:9200"
index_settings = { "mapping.total_fields.limit" = 2000 }

[[index]]
name = "orders"
schema = "orders.schema.yml"
enabled = true

[index.sinks.primary]
index_settings = { "mapping.total_fields.limit" = 5000, "mapping.nested_objects.limit" = 20000 }
```

## Refresh

| Phase | `refresh_interval` | Why |
| --- | --- | --- |
| Backfill | `-1`, and no forced refresh | Bulk seeding without refresh churn: a backfill's writes never refresh, and the [seed](#seeding) refreshes the index once before reads move to it. The other settings a backfill changes are in [Backfill tuning](#backfill-tuning). |
| Seeded, backlog draining | the configured value | Bounds staleness under sustained load. |
| Seeded, caught up | immediate refresh on each caught-up write | Search is fresh when traffic is light. |

The configured value therefore only matters while a backlog is draining. Raise it for throughput under load; lower it toward `1s` for fresher reads while behind.

A write is **caught up** when nothing else is queued behind it. It carries `refresh=true`, and refreshes every index the writes before it left unrefreshed, so everything written before it is searchable when it returns. Several writes run at once ([`[concurrency] writes`](config-toml.md#concurrency)), so the last ones of a burst can finish after the caught-up one; when the sink goes idle with something not yet searchable, flusso sends it an empty caught-up write, which refreshes what is left. So a burst is searchable as it ends, not `refresh_interval` later.

Only a live change makes a write caught up. A backfill's write never is, whatever is queued behind it:

- **A backfill sends no refresh of its own.** Its documents become searchable with the seed, which refreshes the index before the aliases move.
- **A live change written during a backfill is refreshed as on any index**: by its own write when nothing is queued behind it, else by one empty caught-up write once nothing of its index is being written. That holds when what was queued behind it is a backfill page: the empty write is sent when the page lands, when a stop skips the page, or when OpenSearch refuses the page and its index [waits to be written again](../operate/stalled-lane.md).
- **A backfill into the copy searches already read shows no progress until its seed**, unless a live change of that index refreshes it meanwhile. The copy has automatic refresh off until the seed (the table above), so nothing else makes its rows searchable. That is a new index's first backfill, and one that was started with `--skip-backfill` and is backfilled by a later start: a search finds the index as it was until the seed, then all of it. A document read by id (`GET <index>/_doc/<id>`) is there as soon as it is written. A reindex builds a copy searches don't read, so nothing changes for it. A [`searchable` fence](http.md#get-waitpositionposition) on a backfilling index answers `backfilling` until the seed either way.

Each write also reports when its documents become searchable, which is what a [`searchable` fence](http.md#get-waitpositionposition) waits on: at once for a caught-up write, within `refresh_interval` otherwise, or at the next caught-up write with `refresh_interval = "-1"`. flusso never refreshes because a reader is waiting.

## Backfill tuning

A generation that is still being backfilled holds nothing that can't be built again, and a rebuild's is not what readers see. With `backfill_tuning` on (the default), flusso gives it settings that suit loading, and takes them back before the index is [seeded](#seeding):

| Setting | While it is backfilled | Once seeded |
| --- | --- | --- |
| `index.translog.durability` | `async`: the translog is synced every few seconds, not on every bulk | your `index_settings` value, else `request` |
| `index.translog.flush_threshold_size` | `1gb`, or your `index_settings` value when it is larger | your `index_settings` value, else OpenSearch's default (`512mb`) |
| `index.number_of_replicas` | `0`: no replica indexes each document again | your `index_settings` value, else the `number_of_replicas` option |
| `index.refresh_interval` | `-1` | the `refresh_interval` option ([Refresh](#refresh)); this one doesn't depend on `backfill_tuning` |

- **Your values are the ones restored.** Setting one of these keys in [`index_settings`](#index-settings) changes what the seeded index gets, not what it loads with. Only a `flush_threshold_size` above `1gb` is also used while loading.
- **`index.auto_expand_replicas`** in your settings leaves the replica count to OpenSearch, while loading too.
- **`1gb`** is twice OpenSearch's default: half as many Lucene commits over a long backfill, for at most 512 MB more translog on disk per shard, whatever the node's size.
- **When the settings go on.** A generation is created with its configured settings; flusso then records its shards' primary terms and switches it to the loading settings, before anything is written to it. An unseeded rebuild generation an earlier version left, or one a run without tuning created, gets them at its next staging.
- **Never a generation readers rely on.** A first backfill's generation is tuned at its creation, or at a later staging while it is still untouched: no backfill checkpoint and no document (the start that created it failed before the tuning went on). An unseeded generation the aliases serve that holds documents (the index of a [`backfill = false`](config-toml.md#several-sinks) sink later run with backfill on, a first backfill a run without tuning began) keeps its configured settings, and an `info` line says so: readers rely on its replicas and its durability. An index [keeping a gap](#seeding) is left alone the same way once it holds documents; an empty one is tuned until the reindex of its rebuild gives it its configured settings back. Reading the count needs nothing a search doesn't; a count that can't be read leaves the generation untuned.
- **Only when the cluster takes them.** If it [refuses](#what-the-tuning-needs-from-the-cluster) a request the tuning needs, or the settings themselves, the generation keeps its configured settings and a warning says why. Nothing is at risk at that point, so nothing fails.
- **`index.translog.durability = async` in `index_settings`.** The loading settings then change no durability, so nothing on the index tells flusso whether they are on. At every staging of an unseeded loading generation (a start, a sink's restart, a restage) it flushes the generation, compares its primary terms and sets the loading settings again: one flush and two requests more per staging, nothing else.
- **Settings flusso didn't configure.** A generation that already has `index.translog.durability = async` from somewhere else than `index_settings` (an index template, usually) is left exactly as it is: not tuned, and never taken for one flusso put into loading. To have such an index tuned, repeat the setting in `index_settings`. An `index.translog.flush_threshold_size` set only by a template is not kept by the seed, which sets your `index_settings` value or the default: repeat that one too.

### The seed takes them back

When the backfill completes, and before any alias moves:

1. The three settings go back to their configured values, in one request.
2. The generation is flushed (`POST /{generation}/_flush`): everything written so far is committed to disk. A flush that fails on any shard fails the seed.
3. The [guard](#a-shard-that-restarted-while-loading) below is checked.
4. The seed marker records that the generation left loading. A seed that then can't finish (a [blocked old generation](#seeding), a failed alias move) leaves it with its configured settings at every later staging, so its replicas are copied once.

**Replicas are not waited for.** With `number_of_replicas` above zero, the alias moves while OpenSearch is still copying the new replicas, so the index is `yellow` for a while after a seed, and a node lost in that window takes the only copy of a shard with it. A single-node cluster never allocates them, which is why flusso doesn't wait. To have the copies first, watch `GET /_cluster/health/{generation}?wait_for_status=green` before relying on the index, or turn the tuning off.

### A shard that restarted while loading

With `async` durability, a shard whose node restarts comes back without its last few seconds of acknowledged writes. flusso has acknowledged them too: it may have recorded a backfill checkpoint past them, and confirmed live changes to the replication slot. Seeding that generation would serve an index with documents missing, or with documents of rows deleted since.

OpenSearch raises a shard's **primary term** every time its primary is allocated again, and flusso watches it:

- **Recorded** in the seed marker (`loading`: the generation and each shard's term) before the loading settings go on.
- **Compared at every staging** of the index (a start, a sink's restart, a restage), before the backfill's checkpoint is trusted.
- **Compared at the seed**, after the flush: a term that didn't move means nothing written before the flush was lost.

A term that moved, or a primary that isn't active (a node lost with no replica leaves the shard red), means the generation is **never seeded**. It is replaced by an empty one, and the index is backfilled again from the first row, with no restart:

| The generation | What replaces it |
| --- | --- |
| A rebuild's (reads see an older generation) | It is deleted and created again under its name. |
| A first backfill's (the aliases already name it) | The next generation number is built beside it; it gets its configured settings back and keeps serving what it has until that seed drops it. |

It is replaced, not topped up, because a walk only writes rows that exist: a lost delete would leave its document behind.

```text
WARN this index may have lost writes it acknowledged while it loaded with index.translog.durability = async; building it again from the first key index="users_1a2b3c4d_2" why="its shards' primary terms were [1] when it began loading and are [2] now: a primary was allocated again"
```

What else moves a primary term: closing and opening the generation, restoring it, or `POST /_cluster/reroute` allocating a primary by hand. None of them loses a write for sure, and each still costs a fresh backfill: the guard only knows the primary was allocated again. A relocation doesn't move it.

**The cost.** A node restart during a backfill throws away that index's backfill so far. Without the tuning it would have resumed from its checkpoint. On a cluster that restarts nodes often during long backfills (a rolling upgrade), turn the tuning off first.

### What the tuning needs from the cluster

Three requests beyond what an untuned backfill sends: the cluster state for the terms (`cluster:monitor/state`), a flush (`indices:admin/flush`), and the settings update with the loading values. flusso sends all three **before** a generation is tuned, while it is empty, so a cluster that won't serve one of them costs the tuning and nothing else:

| Before a generation loads | flusso |
| --- | --- |
| The cluster state or the flush is **refused** (a `4xx` other than `408` and `429`: a missing permission, an endpoint a managed service doesn't expose) | Leaves the generation with its configured settings and warns: `backfill_tuning needs cluster:monitor/state …` or `… needs indices:admin/flush …`. |
| The loading settings are **refused** (a setting the service forbids, a rule on the replica count such as zone awareness with balanced replicas) | The same, with `the cluster refuses the settings backfill_tuning loads an index with …` and the cluster's reason. OpenSearch refuses a settings update whole, so none of the three is applied. |
| A request **fails for a moment** (a `5xx`, a timeout, `429`) | The staging fails and is retried, as for any other request. |
| A primary is not active yet, right after the create | Leaves the generation with its configured settings. |

Once a generation loads, flusso never seeds it on a guess:

| Once a generation loads | flusso |
| --- | --- |
| The terms can't be read, or the flush is refused or fails | The staging or the seed fails and is retried, with `could not read the primary terms of <generation> …` or `flush failed …` in the log and [`/status`](http.md#get-status). |
| The way out of a **refused** read (a permission taken away since) | Grant it back, or set `backfill_tuning = false` and restart: the generation is then built again without the tuning. |
| The way out of a refused **flush** | Grant `indices:admin/flush`: the flush is what makes the generation durable before it is seeded, with the option on or off. |
| A read that only **failed for a moment** | Nothing to do: it is read again at the next try. `backfill_tuning = false` changes nothing here. |

### Runs that backfill nothing

A sink with [`backfill = false`](config-toml.md#several-sinks) never seeds, and a run with [`--skip-backfill`](cli.md) seeds nothing either. Neither gives a generation the loading settings, since nothing would take them back.

A generation such a run **finds** loading (the earlier run backfilled) gets its configured settings back and a flush at staging, then its terms are compared, in [the seed's order](#the-seed-takes-them-back), and its baseline is cleared. A later run that backfills tunes a rebuild's generation again; a first backfill's, which readers see and which holds documents by then, stays as it is. If its primary was allocated again meanwhile, the run can't build it again, so it keeps what it holds, with its configured settings, and logs `this index may have lost writes … this run backfills nothing`. The next run that backfills replaces it, and so does `flusso reindex <index>`, which builds it into a new generation.

The same goes for `backfill_tuning = false` set on a sink with loading generations: at the next start they get their configured settings back, and one that may have lost writes is built again.

### Turning it off

```toml
[sinks.primary]
type = "opensearch"
url = "https://search.internal:9200"
backfill_tuning = false
```

Every generation is then created, backfilled and seeded with its configured settings, as before 0.20. `refresh_interval` is still `-1` until the seed.

## Backfill writes

How many bulk requests a backfill sends at once, and how much each holds, follow the cluster. The sink asks it one question and suggests two numbers from the answer:

| Suggested | From | In force |
| --- | --- | --- |
| **Backfill writes at once** | Twice the processors of the smallest data node. | At least `writes`, at most 16. Only while neither [`[concurrency] backfill_writes`](config-toml.md#backfill-writes) nor `writes` is set. |
| **The size of one backfill write** | A fortieth of the smallest data node's heap, shared by the backfill writes in force. | At least 1 MiB, at most 8 MiB of built documents. Only while [`backfill_write_mib`](config-toml.md#backfill-write-size) is not set. |

Live writes keep `writes` and their size.

**Why a fortieth of the heap.** OpenSearch refuses indexing once the requests a node is working on hold a tenth of its heap (`indexing_pressure.memory.limit`, its default). The sink aims for a quarter of that over all its backfill writes together, which leaves room for replicas, live writes and the node's own copies of a request.

| Smallest heap | In flight | 4 writes | 8 writes | 16 writes |
| --- | --- | --- | --- | --- |
| 512 MiB | 12.8 MiB | 3.2 MiB | 1.6 MiB | 1 MiB |
| 1 GiB | 25.6 MiB | 6.4 MiB | 3.2 MiB | 1.6 MiB |
| 4 GiB | 102.4 MiB | 8 MiB | 8 MiB | 6.4 MiB |
| 8 GiB or more | 204.8 MiB or more | 8 MiB | 8 MiB | 8 MiB |

A write is still at most `batch_size` documents, and a write whose request passes `max_bytes` goes out as several requests (both in the options table at the top of this page). What the size changes for a backfill, and what it never touches: [Backfill write size](config-toml.md#backfill-write-size).

| | |
| --- | --- |
| The request | `GET /_nodes/data:true/os,jvm?filter_path=nodes.*.os.allocated_processors,nodes.*.jvm.mem.heap_max_in_bytes`: one small answer, each data node's `allocated_processors` and `heap_max_in_bytes`. It needs `cluster:monitor/nodes/info`. |
| When it is sent | Each time the sink is staged: at start, and when the sink restarts after a failure. A node resized while flusso runs is picked up then. Not sent when both numbers are set (`writes` or `backfill_writes`, and `backfill_write_mib`), for a sink with `backfill = false`, or once a stop is requested. |
| What is taken from it | The writes only while they follow the cluster, the size only while none is set. A deployment that set `writes` is asked for the size alone. |
| Several data nodes | The smallest decides both: an index with one primary shard sends every bulk to one node. |
| A node that names no heap | No size is suggested (that node may be the smallest); the writes still are. Backfill writes are then sized as live ones. |
| How long it may take | 2 seconds, or `timeout_secs` when that is shorter. A staging waits for the answer, so a cluster that doesn't answer holds a start up by no more. |
| **Refused** (a `4xx` other than `408` and `429`) | No suggestion: numbers read earlier in the process are kept, else backfill pages are written `writes` at once and sized as live writes. The first refusal is the one warning: a `401` or `403` names `cluster:monitor/nodes/info` (grant it, or set `backfill_writes` and `backfill_write_mib`); any other status (`404`, `400`, `405`: a managed service that doesn't expose the endpoint) says the cluster does not answer the nodes request, with the status. |
| **Failed** (no answer in time, a `5xx`), or no data node answers | No suggestion this time, logged at `debug`; numbers read earlier in the process are kept, else `writes` and a live write's size. It is read again at the next staging. |

The read never fails a start or a staging. `/status` shows both numbers in force ([`sinks.<name>.backfill_writes` and `backfill_write`](http.md#get-status)).

**A busy cluster gets fewer backfill writes.** A `429` or `503`, on single documents or a whole request, is [resent](#retries) as before, and also halves the backfill writes in use, down to `writes` at the least; they come back one every 10 seconds without a busy answer. The rule: [When the destination is busy](config-toml.md#when-the-destination-is-busy).

## Seeding

A generation is created with the aliases it may carry. The first generation of a hash alias gets the hash alias and the convenience alias in its create request; the convenience alias is left out while an index holds that name. A rebuild's generation is created with none, because the old generation keeps serving until the swap.

> ℹ️ **Note** — A first seed has no older copy to serve meanwhile. Both aliases name the new generation from the moment it is created, so a reader sees the index filling: the documents a refresh has already covered, and the whole index once `/status` shows it `seeded`. A rebuild is different: a reindex, a schema change that moves the hash, or a lost slot. Readers stay on the complete old generation until the swap below. To keep readers off an index until its first backfill finishes, wait for `seeded` in `/status` before sending them to it.

When a backfill completes, the sink seeds the index in this order:

1. Check the generation is the one staging found: it exists and has the same `index.uuid` (see [Each generation's identity](#each-generations-identity)). If not, nothing is seeded: the index is staged again and backfilled in full.
2. With [`backfill_tuning`](#backfill-tuning): restore its configured settings, flush it, and check no shard restarted while it loaded. If one did, nothing is seeded and the index is built again, as in step 1. Then clear the baseline in the marker.
3. Refresh the generation, restore its `refresh_interval`, and read the alias holders and the other generations, all at once.
4. Move both aliases onto the generation and drop every other generation of the hash alias, in one atomic `_aliases` call. On a rebuild, readers see the old generation or the new, refreshed one, never neither. On a first seed the aliases are already there, and nothing moves. If OpenSearch refuses that call because an old generation is blocked, nothing moves and the lane parks: [An old generation that can't be retired](#an-old-generation-that-cant-be-retired). If it refuses it for another reason, the hash alias is moved alone and the convenience alias stays best-effort.
5. Write the marker in `flusso_meta`, last. If anything before it fails, the index stays unseeded, and the next start runs the backfill again. The backfill is idempotent.

Seeded state is recorded in `flusso_meta`, so a restart skips a completed backfill. A missing replication slot overrides every marker; see [Recover from a dropped slot](../operate/dropped-slot.md). It also moves an **unseeded** index whose generation holds any document (counted after a refresh; a generation that can't be counted is taken to hold some) to the next generation, created empty: the marker is rewritten to name it, reads stay on the generation they saw, and the seed drops the old one. A backfill writes only rows that exist, so a document of a row deleted while the slot was gone would otherwise stay. A generation left this way while it was [loading](#backfill-tuning) gets its configured settings back first, and the new one loads from its creation.

### An old generation that can't be retired

A rebuild behind the same hash alias (a [reindex](../operate/reindex.md), or every seeded index after a [lost slot](../operate/dropped-slot.md)) ends by retiring the old generation in step 4. When that generation carries a block, OpenSearch refuses the whole `_aliases` call with a `cluster_block_exception` naming it. The new generation is built and complete, but readers can't be moved onto it.

The seed then **parks the index's lane** `blocked`, instead of failing the sink:

- **The probe is the seed.** It is tried again, as is, on the [`[backoff]`](config-toml.md#backoff) schedule (1 s, doubling to 60 s, by default). The first try that passes moves the aliases, drops the old generation, writes the marker and opens the lane, with no restart.
- **Meanwhile** nothing restarts: the sink's phase doesn't turn `failed` for it, `/readyz` stays ready, the sink's other indexes keep being written, and readers stay on the old generation. The index stays `backfilling` in [`/status`](http.md#get-status), and its live changes on that sink wait behind the seed, so the lane holds the replication slot, and a `/wait` that needs the index answers `503 rebuilding` at its timeout.
- **The reason** names the new generation, the old one (several when several are blocked), OpenSearch's words, and the ways out below, in order of harm ([lane health](http.md#lane-health)):

  ```text
  blocked: the new generation users_1a2b3c4d_2 is built, but the old generation users_1a2b3c4d_1 can't be retired: index [users_1a2b3c4d_1] blocked by: [FORBIDDEN/5/index read-only (api)]; lift the block on users_1a2b3c4d_1. The seed then finishes on its own
  ```

How it ends depends on the old generation's state:

| The old generation | The seed | Ways out the reason names |
| --- | --- | --- |
| `index.blocks.write`, or closed | passes, as before | none needed |
| `index.blocks.read_only` | parks | lift the block. OpenSearch refuses a `DELETE` under it too |
| `index.blocks.read_only_allow_delete` | parks | the block clears once disk usage falls below the high watermark, if disk usage set it; or lift the block; or delete the old generation |

**Deleting the old generation costs reads.** Both aliases (`{logical}` and the hash alias) go with it, so reads through them answer `404` until the seed's next probe adds them to the new generation: at most one backoff wait, `max_ms` (60 s by default). Lifting the block costs nothing.

**A reindex doesn't help.** The index is still unseeded, so a [reindex](http.md#a-reindex-of-a-lane-flusso-doesnt-write) stages no new generation: it walks the backfill again into the same new one and parks at the seed again while the block stands.

**At a stop** the seed is tried once more. Still refused, the index is left unseeded and the stop doesn't wait for it ([lanes at a stop](cli.md#lanes-flusso-doesnt-write-at-a-stop)); the next start resumes the backfill from its last checkpoint, then seeds, or parks again.

Only a block on the **old** generation parks the seed. A node past the flood stage blocks the new generation too: its backfill writes are refused as [busy](#retries) and the sink restarts with backoff, before any seed.

### Each generation's identity

OpenSearch gives every index it creates its own `index.uuid`, and a new one each time an index is created again under the same name: after a delete, by an auto-create, or by a snapshot restore. flusso records the uuid of each generation it creates in the index's `flusso_meta` doc, and compares it with the live one:

| When | Request | Another uuid, or no index, means |
| --- | --- | --- |
| Staging (every start, every restage) | `GET /{generation}/_settings/index.uuid` | See the table below. |
| Seeding | the same, once more | The generation isn't the one staged: nothing is seeded. |
| A live-only demotion (a detach put back on a `backfill = false` sink) | the same, of the generation the alias serves | Decides which seed-marker fields still describe that generation. |

Creating a generation writes its meta doc twice: unseeded and naming no uuid **before** the create, then the new uuid after it. A staging that fails in between leaves an unseeded doc beside the new, empty generation, never a `seeded` marker or an older generation's uuid; the next start backfills it. A meta doc an older flusso wrote without a `uuid` gains it on the next start, and nothing is rebuilt.

### A generation deleted or replaced

A deleted or replaced generation never ends up seeded with rows missing. Each case, by what was done to it:

| What happened | flusso notices | What it does |
| --- | --- | --- |
| A **seeded** generation deleted between runs | at the next start | Retracts the marker with a warning, recreates the generation empty, and backfills it. This is the supported way to force a rebuild of one index. |
| A **seeded** generation deleted while flusso runs | at the next write: the alias went with it, and `require_alias` makes OpenSearch answer `index_not_found_exception` | Stages that one index again (its lane `restaging`), recreates the generation as above, and backfills it; the sink's other indexes keep being written. Reads through the alias return 404 until the generation exists, then see it filling. |
| An **unseeded** generation (first backfill, or a rebuild) deleted mid-backfill, auto-create forbidden | at the next write: `index_not_found_exception` | Stages that index again and backfills it **from the first row**. The backfill that was cut seeds nothing. |
| An **unseeded** generation deleted mid-backfill, auto-create allowed | at the seed, or at the next start, whichever comes first: the next write silently recreated it with a dynamic mapping, under another uuid | Never seeds it. Deletes it, creates it again with the strict mapping, and backfills it from the first row. |
| An **unseeded** generation whose primary was allocated again while it loaded with [`backfill_tuning`](#backfill-tuning) (a node restart, a close and open) | at the seed, or at the next staging, whichever comes first: a primary term moved | Never seeds it. Builds an empty generation in its place and backfills it from the first row ([details](#a-shard-that-restarted-while-loading)). |
| A **seeded** generation under another uuid: restored from a snapshot, or recreated by hand | at the next start | Keeps it and serves it as found, even empty, with an info line. Run [`flusso reindex <index>`](../operate/reindex.md) to rebuild it. |
| An **unseeded** generation under another uuid that the hash alias serves (its number taken again since the marker recorded a uuid) | at the next start | Keeps it, with a warning, and records its uuid: a generation reads see is never deleted. No write auto-creates a generation with the alias on it. |

A deletion while the sink engine restarts, or during a staging that fails part way, ends the same way: the next staging finds the new generation and asks for a full backfill. While the fresh backfill runs, the index stays `backfilling` in [`/status`](http.md#get-status) and `/wait` answers `503 backfilling` (`rebuilding` on a rebuild) for it until it is seeded.

The log says which case it is:

| Level | Message | Case |
| --- | --- | --- |
| warn | `staged into a new target while its backfill was running: the rows that backfill wrote are not there, so it can't seed this one; asking for a fresh backfill` | an unseeded generation was replaced mid-backfill |
| info | `a backfill cut short by a new target completed; it seeds nothing, the fresh one does` | the cut backfill's last page was written |
| warn | `this generation is not the one flusso created (deleted, then recreated by a write under action.auto_create_index); deleting it and creating it again` | an auto-created generation found at staging |
| warn | `this index may have lost writes it acknowledged while it loaded with index.translog.durability = async; building it again from the first key` | a loading generation whose primary was allocated again |
| info | `the seeded generation has another index.uuid than when it was created (restored from a snapshot, or recreated by hand?); keeping it` | a restored or hand-made seeded generation |
| warn | `the generation reads see has another index.uuid than the seed marker recorded; keeping it and recording its uuid` | an unseeded generation the hash alias serves |

### Why forbid auto-create

[Cluster requirements](#cluster-requirements) recommends an `action.auto_create_index` pattern that forbids flusso's generations. An unseeded generation is written by its concrete name, so nothing else stops a write from recreating one that was deleted. With the pattern, the next write reports the generation missing and flusso replaces it at once. Without it, until the seed or the next start:

- **Writes land in the auto-created index.** Wasted work, never a partial seed: the fresh backfill rewrites everything.
- **Its dynamic mapping may refuse a document.** Under `on_error = "stop"` the lane parks `refused` and stays parked: its probes go to the same index. A restart replaces the index and heals the lane.

## Analysis and subfields

Every index defines three `flusso_*` analysis components.

| Name | Kind | Does |
| --- | --- | --- |
| `flusso_text` | analyzer | Natural language: tokenize, lowercase, fold accents. The default for `text`. |
| `flusso_code` | analyzer | Identifier-like text: splits on punctuation, case, and letter/digit boundaries, then lowercases and folds. `C-01234` is found by `C01234`, `c-01234`, or `01234`. The analyzer for `identifier` and for a `keyword`'s `.text` subfield. |
| `flusso_lowercase` | normalizer | Single token, lowercased and folded, for case-insensitive exact match and sort. |

With `text_analysis = "icu"` the tokenizer and folding swap to the ICU plugin's, for CJK and Thai segmentation and folding across scripts.

With `auto_subfields` on, each string field is enriched:

| Field type | Shape | Query this for… |
| --- | --- | --- |
| `text`, `identifier` | analyzer + `.keyword` + `.keyword_lowercase` | the field: full-text; `.keyword`: exact filter, aggregation, exact sort; `.keyword_lowercase`: case-insensitive sort and lookup |
| `keyword`, `enum`, `uuid` | `.text` (`flusso_code`) + `.keyword_lowercase` | the field: exact term, aggregation; `.text`: full-text; `.keyword_lowercase`: case-insensitive sort |

Keyword subfields cap at `ignore_above: 256`. An `enum` with declared `variants` also gets a `.sort` subfield holding each value's rank; see [Field types](field-types.md#enum). Any key set in a field's `options` overrides the auto default for that field: your `analyzer` replaces the default, your `fields` replaces the subfields wholesale. A field with [`subfields: false`](field-types.md#subfields) keeps the analyzer and gets no subfields, and a field with [`indexed: false`](joins.md#indexed) is one disabled `object` with nothing under it mapped.

## Example

```toml
[sinks.primary]
type = "opensearch"
url = { env = "PRIMARY_OPENSEARCH_URL" }
username = "flusso"
password = { env = "OS_PASSWORD" }
batch_size = 2000
refresh_interval = "5s"
number_of_replicas = 2
```
