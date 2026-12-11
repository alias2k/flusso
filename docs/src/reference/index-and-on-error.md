# Index entries and on_error

An `[[index]]` entry names one index, points at its schema, and may override the deployment's item-rejection policy and its sinks' per-index options.

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `name` | [Postgres identifier](identifiers.md) | — | The logical index name, the pipeline's stable identity. |
| `schema` | relative path ending `.yml`/`.yaml` | — | The `*.schema.yml`, resolved from the config file's directory. |
| `enabled` | bool | — | Whether this index is built on this run. A disabled index is left untouched at the sink. |
| `on_error` | `"stop"` \| `"skip"` | the global `on_error` | Per-index override of the per-document failure policy. |
| `[index.sinks.<name>]` | table per sink | none | This index's options on the sink named `<name>`. See [sinks](#sinks). |

All three of `name`, `schema`, and `enabled` are required.

## on_error

`on_error` decides what one bad **document** does. It covers two failures:

- **An item-level rejection.** The destination took the write but refused one document: a mapping conflict, a value it can't index, an [id OpenSearch refuses](sink-opensearch.md#document-ids).
- **A document that fails to build.** One of its fields can't be built from its row: see [Documents that fail to build](#documents-that-fail-to-build).

| Value | What happens to the document | What happens to its index |
| --- | --- | --- |
| `"stop"` (default) | Nothing is dropped. A rejected document's batch stays unconfirmed; a document that fails to build is retried after a wait, doubling up to 60 s by default. With two or more indexes only its index stops meanwhile ([A failing index](config-toml.md#a-failing-index)); with one, the ingest engine restarts. | A rejection **parks** the index's lane on that sink. After 1 s, then with the wait doubling up to 60 s, it writes a [fresh build](#a-refused-lanes-fresh-build) of the batch alone, until it lands. The index's later changes wait behind it; the other indexes keep being written. See [A lane is stalled](../operate/stalled-lane.md). |
| `"skip"` | A rejected document is **quarantined**: logged, counted in `flusso.documents.quarantined`, shown in `/status` as `documents_quarantined`. A document that fails to build keeps its previous indexed version (none on a first backfill). It doesn't land until its source row changes again. | Keeps going: the rest of the batch is applied and acknowledged, and the slot moves past the bad document. |

The top-level `on_error` is the default for every index; an `[[index]]` entry's `on_error` overrides it. In a write holding several indexes, each is decided by its own policy: a `stop` rejection parks only its own lane, the others land, and a `skip` index's rejections are quarantined. The policy is operational, not part of the document shape, so changing it never triggers a reindex. The runbook is [Handle rejected documents](../operate/rejected-documents.md).

### Documents that fail to build

A document fails to build when one of its fields:

- **has a [script that fails](scripts.md#failures)** on it;
- **is an [`array: true`](field-types.md#array) column** holding an element it can't take:
  - an object or an array;
  - a string with `\u0000` or half of a surrogate pair, if the field has [`transforms`](field-types.md#transforms): they run in Postgres, which can't hold either as text;
- **holds JSON flusso can't read**, most often in a `json` or `map` field:
  - **Nested too deep.** flusso reads at most 127 levels of objects and arrays in a whole document. The document itself is the first, so a `json` field at the root can hold 126.
  - **A number past a `double`'s range** (about ±1.8 × 10^308), unless the field is a `decimal`.
  - **Half of a surrogate pair**, like `"\ud800"`, which Postgres's `json` type accepts.

The failure names the index, the document's id and the field.

### A refused lane's fresh build

A lane parked on a refused document, under `stop`, doesn't write the same batch forever. At each probe it asks for a **fresh build**: the batch's documents built again from the rows as they are now. The fresh build is written alone, in the batch's place.

- **A fixed row lands.** The lane opens and the batches queued behind it follow. No restart.
- **A deleted row is written as a delete**, which lands, so deleting the row also opens the lane.
- **Still refused**, the lane stays parked, and the next probe asks again.
- **The schedule is [`[backoff]`](config-toml.md#backoff)'s, as before.** A probe waits for its fresh build at most its backoff wait, and never more than 5 s. Past that it writes the batch as it was, and the next probe asks again.
- **A document never goes back to an older version.** Once a fresh build lands, older copies of its documents still queued on that lane are skipped, also when a failed sink run sends them again.
- **Only refused lanes rebuild.** A `blocked` lane writes the same batch until the block lifts.
- **A stop doesn't rebuild.** Its last probe of a parked lane writes the batch as it was.
- **A fresh build that fails in the database** (a query Postgres refuses, a script failing on the row) is the index's own failure, as a live build's is: `/status` shows `ingest.indexes.<name>.state` `down`, with `last_error.live`, and counts it in `restarts.live` ([A failing index](config-toml.md#a-failing-index)). With one index, it fails the whole run, at every probe.

A lane waiting for its fresh build shows `refused`, with `next_probe` at the end of the wait. Each probe counts once in [`flusso.lane.probes`](metrics.md), by how its write came back.

### What never reaches on_error

Every other failure is handled the same way under either policy, and no document is left out:

| Failure | Example | What happens |
| --- | --- | --- |
| The index refuses writes for now | a [write block](sink-opensearch.md#write-blocks), a closed index, a role without write permission on that index | The lane parks as `blocked` and is probed with the same backoff; it resumes once the refusal is lifted. |
| Postgres [refuses a value](#values-postgres-refuses) while building documents | a raw filter that divides by zero on one row | The build is retried after a wait, and fails again until the row, the database or the schema is fixed. With two or more indexes only its index waits ([A failing index](config-toml.md#a-failing-index)). |
| The index's target is gone | its generation [deleted while flusso runs](sink-opensearch.md#seeding) | That index alone is staged again and backfilled; the other indexes keep being written. |
| The destination is busy | HTTP 429 or 503, including the flood-stage disk block | [Resent](sink-opensearch.md#retries); a write that runs out of retries fails like the row below. |
| The destination fails the whole write | unreachable, credentials refused, the whole request refused | The sink's run stops and restarts with backoff; the batch is redelivered. Every index on that sink waits. |

### Values Postgres refuses

Postgres sometimes fails the whole query that builds documents because of one value. The index then waits and tries again, under `skip` too. What can cause it:

- **SQL of yours that fails on some row:** a raw filter, a view, a function, a row-level security policy, a domain's check, a virtual generated column.
- **A float overflow** in an [aggregate](aggregates.md#arithmetic-input).
- **A document over 1 GB.**

`skip` can't leave the bad document out, because Postgres doesn't say which one it is. It may even run your SQL on rows no document reads, so a guess could drop healthy documents.

The error, in the log and in `/status`'s `last_error`, names the index: [When an index is down](../operate/stalled-lane.md#when-an-index-is-down-or-its-backfill-keeps-failing) has the fixes.

## sinks

`[index.sinks.<name>]` holds the options one sink takes for this index only. `<name>` is a sink name from `[sinks.<name>]`, not an adapter type, so two OpenSearch sinks can carry different options for the same index. What the table may hold is the sink adapter's business:

| Sink type | Per-index options |
| --- | --- |
| `opensearch` | `index_settings`. See [Sink: OpenSearch](sink-opensearch.md#index-settings). |
| `stdout` | none |

`build`, `check`, and `run` reject a `<name>` that isn't a declared sink, a sink whose adapter takes no per-index options, and any key the adapter doesn't know. Like `on_error`, these options are operational: they never change the index's content hash.

## Example

```toml
on_error = "stop"

[[index]]
name = "users"
schema = "users.schema.yml"
enabled = true

[[index]]
name = "analytics"
schema = "analytics.schema.yml"
enabled = true
on_error = "skip"

[index.sinks.primary]
index_settings = { "mapping.total_fields.limit" = 5000 }
```
