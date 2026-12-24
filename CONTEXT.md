# flusso

flusso keeps a search destination in sync with a relational source from declarative config: it derives the shape of each search document, seeds it, then follows the source's change feed so the destination stays current. This glossary fixes the words the codebase, the manual, and the issues use for that. Decisions live in `docs/adr/`.

## Language

### Shape of the system

**Kernel**:
The vocabulary every other part trades in: values, validated names, index schemas and mappings, the envelope, the position, the options tree. It names no adapter and no file format.
_Avoid_: core, schema-core, common

**Port**:
A contract the engine drives without knowing who implements it. There are exactly three: source, stream, sink.
_Avoid_: trait crate, abstraction layer, interface crate

**Adapter**:
A concrete implementation of one port for one technology (Postgres, an in-process channel, OpenSearch, stdout, NATS). An adapter owns its own configuration.
_Avoid_: backend, driver, plugin, connector

**Options**:
The kernel's neutral, ordered value tree that a port entry carries between the config and the adapter that understands it. The config never interprets it; the adapter deserializes it strictly.
_Avoid_: settings blob, raw config, extra fields

**Adapter description**:
What an adapter declares about its options from one place: the schema, an example, and the environment variables that override its secrets. The editor schema, the Reference tables, and the designer forms are all rendered from it.
_Avoid_: metadata, manifest, spec

**Port entry**:
One configured port in a deployment: its kind (which adapter) and its options. The source and the stream are singletons; sinks are named.
_Avoid_: backend config, connector block

**Engine**:
A generic loop that drives ports. There are two: the ingest engine and the sink engine.
_Avoid_: pipeline (as a component name), worker, runner

**Daemon**:
The supervisor that assembles one deployment from a config: one ingest engine, one sink engine per sink, the lanes between them. It restarts a failed engine and exposes operations.
_Avoid_: runtime, service, orchestrator

**Deployment**:
One running flusso: one source, one stream, its sinks, and the indexes it maintains. A second source is a second deployment.
_Avoid_: instance, cluster, installation

### Ports

**Source**:
The port that captures changes as they happen, snapshots current rows on request, and builds documents. Backed by one replication slot.
_Avoid_: database, upstream, origin, producer

**Stream**:
The port in the middle: it carries envelopes from the ingest engine down to each sink and requests from sink engines back up. flusso's "stream" is this port; when NATS's own stream must be distinguished, call that a "JetStream stream".
_Avoid_: queue, bus, broker, channel (as the port name)

**Lane**:
One `(index, sink)` pair's ordered feed inside the stream: the documents of one index for one sink. A sink engine reads all its sink's lanes. A stacked sink's lane is fed by the sink engine ahead of it instead of by the ingest engine.
_Avoid_: channel, topic, subject, partition

**Batch**:
The unit a lane carries and a sink engine acknowledges: the envelopes of the lane's index that one ingest commit built, in build order, with the position of the last change the commit covers (its key in the progress, the same on every lane). A commit that built nothing for an index publishes nothing to its lanes.
_Avoid_: chunk, bundle, message group

**Build gate**:
What hands out the ingest engine's `builds` build slots: live batches first, except every fourth slot a live and a backfill batch both wait for. A batch is granted only when no running build holds one of its documents, and built batches are published in the order they were granted.
_Avoid_: semaphore, permit pool, scheduler

**Memory budget**:
The heap built documents may hold until every lane has acknowledged them (`[concurrency] max_built_mib`). A build reserves its estimate when granted and settles to its measured size when it lands; the batch carries the charge until its last copy is dropped. Backfill holds at most half; a kind holding nothing is always granted one batch.
_Avoid_: queue capacity, buffer size, memory limit (the process limit is the deployment's)

**Snapshot complete**:
The lane marker that follows the last batch of a snapshot, telling the sink engine it may record the index as seeded.
_Avoid_: end marker, EOF, sentinel

**Request lane**:
The stream's upward feed. It carries backfill and reindex requests from sink engines to the ingest engine, which coalesces requests for the same index.
_Avoid_: control channel, command bus, callback

**Request**:
What travels up the request lane: a sink engine asking for a snapshot of one index into that index's lane, for a first seed or a reindex. Acknowledged only once the snapshot is fully published.
_Avoid_: command, job, ticket

**Sink**:
The port that writes documents to a destination and reports which it accepted, rejected, or already holds. Each sink has its own engine, its own seeding, its own reindex.
_Avoid_: destination, target, output, writer

**Write**:
One `Sink::write` call: one batch's envelopes sent to the sink. A sink engine runs up to `writes` of them at once, never two holding the same document, live batches before backfill pages. A write of live changes is *caught up* when nothing is queued behind it, a write of backfill pages never; a caught-up write makes everything written before it searchable.
_Avoid_: flush, apply, request (a write may take several bulk requests)

**Admission**:
The rule that a batch starts writing only when no earlier batch still being written, or waiting ahead of it on the lane, shares a document with it. It keeps each document's builds landing in order while writes overlap.
_Avoid_: locking, ordering, serialization

### What flows

**Change**:
A source event naming a row that was inserted, updated, or deleted, identified by table and key. Documents are always rebuilt from the current row; the only row contents a change may carry are its pre-image and, for an update, its post-image.
_Avoid_: event, mutation, delta, CDC record

**Pre-image**:
The changed row as it was before an update or delete, as far as the source's change feed carries it. Finds the documents that embedded the row's old version (a deleted or re-parented child), and, against the post-image, which columns an update changed; never builds a document. Postgres sends it according to the table's `REPLICA IDENTITY`.
_Avoid_: old row, before image, old tuple

**Post-image**:
An updated row's new values, carried only beside a pre-image. Compared with it to skip the documents that read none of the changed columns; never builds a document.
_Avoid_: new row, after image, new tuple

**Position**:
One change's place in the source's change feed: an ordered `seq`, plus stamps only the source reads (what it may confirm or fence while the change is the oldest outstanding, and once it has landed). It describes itself, so the source keeps no map of what it emitted. Snapshot batches carry none.
_Avoid_: LSN, offset, cursor, ack, checkpoint

**Progress**:
The engine's record, per lane, of what was routed to the lane and has not yet landed or become searchable, plus the newest routed position. One per deployment; it outlives every engine run. Confirmation and fences are read off it as a landed case.
_Avoid_: watermark (the stream no longer keeps one), ledger, tracker

**Landed** (`Before(o)` / `Through(p)` / `Idle`):
How far some lanes have landed what was routed to them: everything before `o`, the oldest position still outstanding; or everything through `p`, the newest routed; or nothing routed yet. The source turns it into a source position from the positions' stamps, and only it knows whether a change was emitted after `p`.
_Avoid_: watermark, min ack, commit point

**Routed**:
A batch is routed once the ingest engine has published it to every lane it goes to and registered it in the progress. A change emitted but not routed is in no lane, so only the source's own `next_seq` test keeps it from being confirmed.
_Avoid_: sent, enqueued

**Quiet stream**:
The live stream having no change ready right now. A change arriving on a quiet stream has nothing to batch with.
_Avoid_: idle, empty, drained (that is the lanes)

**Silent source**:
A source whose connections stopped answering without closing, as when a router drops them or the server freezes. Nothing reports it, so flusso notices by asking and by listening for the source's own pings, and opens the connections again.
_Avoid_: dead connection, disconnected (that one says so), hung, idle

**Slow query**:
A source query running far longer than any should. It is reported, never cut short; a query on a silent source is cut and run again.
_Avoid_: stuck query, timeout

**Source position**:
A point in the source's own change order, as a client can read it from the source itself after a commit (Postgres: the WAL LSN of a marker, a non-transactional logical message written after the commit; `pg_current_wal_lsn()` also works, more slowly on a quiet database). Ordered: every commit made before it was read lies at or before it. Unlike a position, it is meaningful outside the source, so it is what a client hands to a fence.
_Avoid_: token, LSN (outside the Postgres adapter), cursor, checkpoint, offset

**Fence**:
A wait until the lanes of the named indexes (or every index) on a sink (or every sink) have reached a caller-supplied source position at a chosen level, applied or searchable, related-table rebuilds included. It only observes: nothing is flushed or refreshed because a client waits. It vouches only for what reads of a lane's index see: while a sink seeds that index or rebuilds it beside the generation readers use, the fence holds, and past its timeout it answers that it can't vouch (backfilling or rebuilding) rather than pass. What a client uses to read its own writes.
_Avoid_: barrier, sync point, flush wait

**Applied**:
The fence level at which a sink's write for a change, and every earlier one, has returned, so a fetch by id at the destination sees it. A sink has applied a source position when every source commit at or before it is applied.
_Avoid_: flushed, durable, committed, written

**Searchable**:
The fence level at which a search at the destination also sees the change. It trails applied by the destination's refresh while a backlog drains; a sink reports when each write becomes searchable and is never asked to refresh because a reader waits.
_Avoid_: refreshed, indexed

**Document**:
One denormalized, typed search record built from a root row and its joins and aggregates, keyed by a deterministic id. Built once, on the ingest side.
_Avoid_: record, row, entity, payload

**Script field**:
A leaf computed by a script from the built document rather than read from a column: typed by its type key like any field, it reads only the object at its level and the whole document, never the source, never another script's output. Finished on the ingest side, once, before the document is published.
_Avoid_: computed column, derived field, formula, transform (that is a column-level `lowercase`/`trim`)

**Input-only field**:
A field marked `emit: false`: built like any field so scripts can read it, then stripped, so it reaches no sink and has no mapping.
_Avoid_: hidden field, private field, internal field

**Envelope**:
The message a lane carries: the index, the operation, the document id, the document, the position (`seq` on the wire), plus, filled in by the emitting sink as it writes, that sink's name and a `meta` summary. Emitting sinks forward it as-is; a consumer deserializes the same type over its own document type.
_Avoid_: message, event, wrapper, frame

**Rejected document**:
A document the destination refused individually inside an otherwise applied batch. A stacked sink withholds it downstream.
_Avoid_: failed doc, error item, dead letter

**Quarantine**:
What happens to a rejected document under a skip policy: it is reported and left out so the batch can be confirmed.

**Failed document**:
A document a script failed on. Decided on the ingest side by the index's failure policy: stop the ingest engine, or skip it so every sink keeps its indexed version. Unlike a rejected document it never reaches a sink.
_Avoid_: dead-letter, dropped, skipped (as a noun)

### Index lifecycle

**Index**:
One search document type defined by a schema, maintained in every sink of the deployment.
_Avoid_: collection, table, type

**Schema**:
The declarative description of an index: its root table, fields, joins, aggregates, and filters.
_Avoid_: definition, spec, config (for the index file)

**Junction**:
The table a `through` relation reads to connect a parent to its target rows: `left_key` names the parent, `right_key` the target. It may be a real entity (an order line) with its own columns.
_Avoid_: link table, bridge, pivot

**Junction filter**:
A filter inside `through` that narrows the junction rows, as opposed to the relation's own filters, which narrow the target rows.
_Avoid_: join filter, through condition

**Distinct (over a junction)**:
An aggregate over a junction that counts each target row once, keyed by the target's primary key, instead of once per junction row (the default).
_Avoid_: unique, dedup, SUM DISTINCT (which dedups by value)

**Mapping**:
The typed destination layout derived from a schema.
_Avoid_: index template, layout, projection

**Map key**:
A runtime key of a `map` field. It is mapped, searched, and sorted like a plain field of the map's `values` kind.
_Avoid_: dynamic field, sub-key, map entry

**Generation**:
One physical copy of an index in a destination. A reindex builds a fresh generation and swaps it in.
_Avoid_: version, revision, copy

**Stall age**:
How long a lane's oldest outstanding position has stayed its oldest: how long the lane has landed nothing. Zero while it has nothing outstanding, or lands steadily; a busy lane is not stalled. Kept per process.
_Avoid_: lag, backlog (that is how much waits, not how long nothing moved)

**Pinned by**:
The lane that decides how far the slot can be confirmed (the one `Progress`'s landed answer comes from), while it holds something back. A stalled lane pins the slot, and with it the WAL of every index.
_Avoid_: blocking lane, slowest sink

**Seeded**:
A sink's own record that it holds a complete snapshot of an index for the current schema. Decided per sink, never for the deployment.
_Avoid_: initialized, bootstrapped, warm

**Backfill**:
A sink engine's request for a full snapshot of an index into its own lane, made when its sink is not seeded.
_Avoid_: initial load, seed (as a verb for the whole process), bootstrap

**Reindex**:
A forced backfill into a fresh generation of one index on one sink or on all of them. Per sink; the targeted sink engine stages it between two batches and no sibling is touched.
_Avoid_: rebuild, resync, full refresh

**Stack**:
An opt-in chain between sinks: the downstream sink's lane is fed by the upstream's engine with the documents the upstream accepted. Declaration order otherwise means nothing.
_Avoid_: pipeline, cascade, ordering, dependency

### Roles

**Operation**:
Something done to a running deployment, owned by the daemon: reindex, later pause or resume.
_Avoid_: command, action, admin call

**Primitive**:
Something one engine can do to its own ports: stage a generation, request a snapshot, drain.
_Avoid_: operation, step, hook

**Transport**:
How the outside world reaches the daemon: HTTP surfaces, process signals, telemetry export. Owned by the binary, never by the daemon.
_Avoid_: API layer, server, interface

### Querying

**Page cursor**:
An opaque token handed back with a page of query results that resumes the same ordered result list right after that page's last hit's sort values, so inserts and deletes never shift the walk; paging by offset (`from`/`size`) re-runs the query and skips a count. A walk is live (each page reads the index now) unless pinned. Belongs to the query client, never to the change feed.
_Avoid_: cursor (alone; that is a position), scroll, continuation token, offset

**Pinned walk**:
A page cursor walk that reads one point-in-time view of the index, opened by its first page: no later write, no reindex, until it is closed or expires. Opt-in, because it holds a server-side context for its life.
_Avoid_: snapshot (that is the source's backfill read), frozen, consistent cursor

**Read-time field**:
A field of a query document that `flusso-query` decides when the document is read, because its value depends on something no document holds: the clock, the caller. Either a rule field or a computed field. Everything a row decides on its own is a write-time field instead (a script field, an aggregate).
_Avoid_: computed field (alone; that is one of the two kinds), virtual field, derived field (OpenSearch's own scripted feature), runtime field

**Context**:
The request-time values a root's read-time fields are decided from, in one consumer-defined type named on the root. Passed to every entry point and every rule field handle of that root.
_Avoid_: vars, params, request (alone)

**Rule field**:
A read-time field given by an ordered list of condition → outcome arms over stored fields, where the first arm that holds decides. Decided twice from the one list: in Rust for the value on a fetched document, by the index for the filter, sort and counts. Never a script.
_Avoid_: scripted field, case expression

**Rule handle**:
The handle of a stored field as a rule reads it, generated only for fields, and offering only tests, that Rust decides exactly as the index does. Distinct from the ordinary query handle of the same field.
_Avoid_: rule filter, condition handle

**Computed field**:
A read-time field given by a Rust function over the document and the context. Value only: it has no filter, sort or counts.
_Avoid_: rule field, script field (that is write-time)

### Measuring

**Benchmark**:
A measured run whose result is comparable across commits. If two runs of it cannot be put side by side, it is not a benchmark.
_Avoid_: test, load test, perf check

**Component bench**:
A benchmark of one stage in isolation: decoding, resolving, building, rendering, flushing. Explains a movement in a headline metric; is not itself one.
_Avoid_: microbenchmark, unit bench

**Scenario**:
A named reference workload run end to end against the real binary: a fixed dataset, a fixed change mix, a fixed size. `reference` is the mid-complexity everyday shape; `complex` is the worst-case document.
_Avoid_: suite, profile, workload (alone)

**Headline metric**:
One of the numbers a scenario reports and that is watched across commits: visible latency, drain throughput, backfill throughput, resource cost.
_Avoid_: KPI, stat, measurement

**Baseline**:
The stored headline metrics and component bench results for the main branch, the thing a new run is compared to.
_Avoid_: reference (taken by the scenario name), golden, snapshot

**Regression**:
A headline metric crossing its threshold against the baseline on two consecutive runs of main. One bad run is noise until the next confirms it.
_Avoid_: slowdown, degradation, alert (that is the notification, not the fact)

**Runner facts**:
What a benchmark data point records about the machine that ran it: CPU model, core count, and calibrations of fixed work that runs no flusso code. Recorded so a regression can be told apart from a slower machine; not read yet.
_Avoid_: environment, host info

**Soak**:
An interactive load tool watched by a person. It answers "does it keep up right now", produces no comparable number, and is not a benchmark.
_Avoid_: bench, load benchmark, stress test
