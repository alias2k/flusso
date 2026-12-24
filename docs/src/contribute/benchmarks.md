# Benchmarks

flusso's performance is measured by **scenarios** that run the real binary against Postgres and OpenSearch containers, backed by **component benches** that say which stage moved. Every push to `main` records a data point; a PR is gated by the in-process benches alone.

The vocabulary (benchmark, component bench, scenario, headline metric, baseline, regression, soak) is in [`CONTEXT.md`](https://github.com/alias2k/flusso/blob/main/CONTEXT.md); the decision record is [ADR 0006](https://github.com/alias2k/flusso/blob/main/docs/adr/0006-benchmarks-real-binary-scenarios-with-published-history.md).

## The three layers

| Layer | What runs | Needs | Where | Job |
| --- | --- | --- | --- | --- |
| Scenarios | the shipped `flusso` binary as a child process, a seeded store, a seeded change writer | Docker | `dev/bench` (`flusso-bench`) | `main` pushes |
| Component benches, Docker-backed | Criterion over a live Postgres / OpenSearch: document build and resolve, bulk indexing, the full pipeline's change and burst paths; the review cases (`cases`) | Docker | `benches/` in `source-postgres`, `sink-opensearch`, `engine` | `main` pushes; `cases` only locally |
| Component benches, in-process | Criterion with no I/O: the two engines over the channel stream with mocks, pgoutput decode over a recorded fixture, resolving the changes that need no query (root table, unread table, update of unread columns, a path walked from the key) over a builder whose pool never connects, the document reader and its render over float-heavy documents, sink rendering, script fields over built documents | nothing | `benches/engine.rs`, `benches/pgoutput.rs`, `benches/resolve.rs`, `benches/documents.rs`, `benches/render.rs`, `benches/scripted.rs` | every PR, A/B |

The scenario numbers are what gets watched. The component benches exist so that when a headline metric moves, the stage that moved is already on record for the same commit.

### Why the engine bench holds each sink write

`benches/engine.rs`'s `live_drain_held` drains a burst through both engines with an instant mock source, builder and sink. Each sink holds its write of batch *n* until the ingest engine has started building batch *n + 1*, or has ended. That fixes **which side frees each batch**: the sink, as in production, where a write takes far longer than the ingest engine takes to drop its own copy.

The rule is an order, not a timing margin, so a slower runner can't flip it. The ingest engine drops its copy of a batch at the end of that batch's commit, before it builds the next one.

The old `live_drain` (the same bench without the hold) measured a coin flip:
- whichever side dropped the last reference to a batch, the ingest engine after publishing or the sink as it acknowledged, freed its documents, and with an instant sink the two raced within about a microsecond;
- when the sink lost the race, it freed the batch while the ingest engine built the next one, and both slowed down on the allocator;
- forcing either outcome on `main` gave about 33 ms (the ingest engine frees) against about 80 ms (the sink frees) for `sinks2/64`, an exact match between `main` and a branch in each regime, so the series' swings on `main` were that race, not the engines.

Spread over six runs on `main`, pinned to 4 CPUs:

| case | `live_drain` (race) | `live_drain_held` |
| --- | ---: | ---: |
| `sinks1/64` | 43–63 ms (41%) | 75–78 ms (4%) |
| `sinks2/64` | 60–76 ms (26%) | 75–79 ms (5%) |
| `sinks1/256` | 32–68 ms (91%) | 74–78 ms (5%) |
| `sinks2/256` | 29–52 ms (72%) | 73–75 ms (3%) |

**What the figure means.** The hold releases the sink on the first line of build *n + 1*, so the free overlaps the next build on **every** batch. That is the contended upper bound, not what production does: production has the sink freeing too, but a real build mostly waits on Postgres. The sink-frees regime costs about 2.4× locally and about 3× on CI's runner against the ingest-frees one. Batch size moves the figure, since the ingest's work per batch is what it measures: with the engine spawned, CI's `sinks1` read about 184 / 121 / 48 ms for `/1`, `/64` and `/256`.

- **Still caught:** allocation volume, and the ingest engine's work per batch.
- **Not caught:** sink-side cost smaller than the ingest's per-batch work.

**What the hold itself costs.** With the ingest engine forced to free every batch (the hold then only adds its wake-up), `live_drain_held` against `main`'s `live_drain` measured, medians of six pinned to 4 CPUs: 1–3% at `/64` and `/256`, 3–6% at `/1` (one `Notify` wake-up per batch). An earlier check with a 50 µs busy-wait in place of the hold measured 31–32 ms, the ingest-frees figure.

**Why the build-start point.** Two other release points were measured, six runs each, pinned to 4 CPUs:

| case | build *n + 1* starts (shipped) | build *n + 1* finishes | the ingest engine ends |
| --- | ---: | ---: | ---: |
| `sinks1/1` | 67.5 ms (18%) | 68.4 ms (15%) | deadlocks |
| `sinks1/64` | 77.0 ms (16%) | 46.5 ms (12%) | 38.2 ms (8%) |
| `sinks1/256` | 75.1 ms (6%) | 35.4 ms (1%) | 37.8 ms (1%) |
| `sinks2/64` | 76.5 ms (18%) | 42.4 ms (6%) | 38.3 ms (1%) |
| `sinks2/256` | 74.4 ms (7%) | 34.8 ms (2%) | 37.8 ms (2%) |

Medians, with the spread (max over min) in brackets. That session ran beside other load, so the shipped column's spread reads wider than in the table above.
- **Releasing at the end** holds every batch in the lane until the ingest ends: at `/1` that is 10,000 batches against a lane of 1,024, so it deadlocks.
- **Releasing when build *n + 1* finishes** separates the batch sizes again, but what the free overlaps then depends on its length against the ingest's publish and next resolve. `/256` lands on the ingest-frees figure (35 ms: the free is hidden). `/64` lands between the two regimes (42–47 ms) with the widest spread. A case sitting on that slope moves a lot when either side's timing changes, which is the regime flip this bench was fixed to remove.
- **The build-start point** overlaps the free with the same work every time.

The rename restarted the history's `inprocess/live_drain/*` series as `inprocess/live_drain_held/*`: the old points measured the race, and the new ones would have read as a step up.

### Why the engine bench spawns its engines

Each engine in `benches/engine.rs` is a task spawned onto the runtime's workers, as the daemon's supervisor spawns it. Criterion's async iteration only stages the sinks, awaits the ingest engine's task and waits for the lanes to drain: the supervisor's part.

Until issue #447 the ingest engine ran inside that iteration, i.e. inside `Runtime::block_on` of a multi-thread runtime. That differs from a worker in one way that matters:

- when a task's cooperative budget is spent, tokio defers the refused future's wake-up until the poll returns, but only where a scheduler context is set (a worker, or a current-thread `block_on`);
- under a multi-thread `block_on` the future wakes at once, so the poller in `ingest/together.rs`, which drives the reader and the builders as futures of one task, re-polls it up to its cap of 64 polls each time the budget runs out;
- the binary never pays that, so the old bench overstated the per-batch cost, most at `/1`.

The runtime is multi-threaded like the binary's (`apps/cli/src/main.rs`) and pins 4 workers: the binary's default on CI's 4-core runner, and the same shape on a larger machine.

The change stepped the `inprocess/live_drain_held/*` and `inprocess/snapshot/rows` series. Their points from then on carry `extra.images.engine` (stamped in `bench.yml`), which restarts the regression window instead of reading as a regression. The first PR comparison after it measured the harness change, not the engines.

The scenarios and the Docker-backed component benches start the same Postgres image as the e2e suites; see [Which Postgres](testing.md#which-postgres).

## Headline metrics

A scenario reports these under the series `<scenario>/<scale>/…`:

| Metric | Unit | Direction | How it's measured |
| --- | --- | --- | --- |
| `visible_latency_p50_ms`, `visible_latency_p99_ms` | ms | smaller | A paced trickle of changes; each stamped root-row update is timed from commit until a search on the index's alias returns the document with that stamp. Refresh included: this is what a user sees. The probe polls every 5 ms and takes the midpoint between the last search that missed and the one that found it, so polling adds no bias and an error of a few milliseconds either way. That is about ten `_count` requests per probe, some 200 a second at the `ci` rate, against the OpenSearch being measured. Latency points from before this probe (issue #399) were measured with a 20 ms poll that took the hit's answer, and read about 10 ms high; the new points carry `extra.images.probe`, so the step between them restarts each latency series' window. Only root-row updates carry the stamp, so related-table changes are in the mix but not timed. |
| `drain_changes_per_s` | changes/s | bigger | Several writers commit a fixed burst as fast as Postgres accepts. Time runs from the first write until `changes_captured` covers every row written and every sink has nothing in flight. The report also records how long the writers themselves took, so a Postgres-bound run is recognisable. "Nothing in flight" means every lane of the sink has landed every change since ADR 0012 stage 8a slice 3 (before, a sink's first lane of a batch counted it), so the series stepped there: its points carry `extra.images.drain`, which restarts the window. |
| `backfill_docs_per_s` | docs/s | bigger | Documents seeded divided by the time from spawning the binary until `/status` reports `live` with every index seeded. |
| `peak_rss_mib`, `cpu_seconds` | MiB, s | smaller | Sampled from the child with `ps` every half second. |
| `flush_p50_ms`, `flush_p99_ms` | ms | smaller | Attribution, not headline: the sink's flush-duration histogram from `/metrics` at the end of the run. |

## Where the time went

Each scenario phase (backfill, trickle, burst) also gets an **attribution table**: how much of the phase's wall time each pipeline stage took, per task. It's read from flusso's own [`flusso.stage.duration`](../reference/metrics.md#where-the-time-goes) histogram, two scrapes of `/metrics` around the phase, so the release binary needs no patch. It also lists, per phase, the batches the memory budget held back (`flusso.memory.refused`) and how their waits ended (`flusso.memory.wait`, by work and wake). It isn't a data point: the run logs it and writes it to `attribution.md` (and `phases.attribution` in `summary.json`), ready to paste into a PR.

```text
**burst** (7.37 s wall)

| task | stage | work | sink | index | batches | busy s | busy/wall | ms/batch |
| --- | --- | --- | --- | --- | ---: | ---: | ---: | ---: |
| ingest | idle |  |  |  | 120 | 0.03 | 0.00 | 0.22 |
| ingest | resolve | live |  |  | 113 | 5.48 | 0.74 | 48.50 |
| ingest | build | live |  |  | 113 | 1.73 | 0.23 | 15.29 |
| ingest | publish | live |  |  | 113 | 0.00 | 0.00 | 0.02 |
| ingest | lane_wait | live | primary |  | 113 | 0.00 | 0.00 | 0.01 |
| ingest | other |  |  |  |  | 0.13 | 0.02 |  |
| sink primary | idle |  | primary |  | 120 | 1.69 | 0.23 | 14.09 |
| sink primary | write | live | primary |  | 113 | 5.52 | 0.75 | 48.82 |
| sink primary | other |  |  |  |  | 0.16 | 0.02 |  |
```

Here the ingest task is busy all the burst (`resolve` 0.74 + `build` 0.23), while the sink is `idle` for 0.23 of it: the burst is ingest-bound, and the reverse lookups are most of it.

How to read it:

- **Rows are grouped by task**: the ingest task first, then each sink. `lane_wait` is ingest time (the ingest task waiting on that sink's lane), so it sits with the ingest rows, and it overlaps `publish`.
- **`busy/wall` is busy seconds per wall second**: the mean number of that stage in flight. A stage a task runs one at a time stays at or under 1, and one task's stages add up to about 1. Once a task runs a stage concurrently (several writes or builds in flight), it can pass 1.
- **`start-up`** opens each task in the backfill table: the time before its loop ran. For the ingest task that's the `live` start-up step (process start to the live stream); a sink's loop starts as the source is prepared, so it's `live` less `prepare` and `open_live`.
- **`other`** is the wall time a task's stages and start-up don't account for: acknowledgements, confirmations, a stop, and the idle stretch still open when the phase ends. An idle stretch is cut every second, so up to a second of a task's idle time at a phase boundary can land in `other` there and in the next phase's `idle`. Anything larger is a gap in the timing. It goes negative once stages overlap.
- **The busier side sets the pace.** A sink rarely `idle` while the ingest task often is: sink-bound. The ingest task rarely `idle` while the sink mostly is: ingest-bound.
- **`publish` is the ingest task blocked on a full lane**, `lane_wait` the same per sink: a high one names the slow sink.
- **`page` is getting a backfill's keys**: waiting for the next page of root keys and buffering them. High with `build` low means reading the keys is the limit.
- The **flush table** gives documents and KiB per flush per sink (flushes that wrote something); the backfill table adds the **start-up steps** (source, staging per sink, prepare, open_live, and `live`, the whole time to the first live stream).

Rows appear per `sink` and per `index` where the engine reports them, so a change that splits work per index shows up without touching the harness.

### What a phase cost OpenSearch

The **refresh requests** table counts the refresh requests flusso sent (`flusso.sink.refreshes`). It can't see the refreshes OpenSearch schedules by itself, nor the merges either kind causes. So each phase's attribution ends with OpenSearch's own counters, after every table of flusso's: the harness reads `GET /<index>/_stats/refresh,merge,indexing,segments` for each of the scenario's indexes at the phase's boundaries and reports what moved in between (also `phases.attribution[].opensearch` in `summary.json`). It isn't a data point either.

```text
| opensearch | index | external shard refreshes | shard refreshes | refresh s | merges | merged docs | merge s | indexed docs | indexing s | segments |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| | orders | 12 | 14 | 0.310 | 1 | 40 | 0.052 | 20 | 0.480 | 7 (+3) |
```

| Column | OpenSearch counter | Reads as |
| --- | --- | --- |
| `external shard refreshes` | `refresh.external_total` | Refreshes that made documents searchable: the ones flusso forced and the ones OpenSearch scheduled, together. One per refresh of one shard copy. |
| `shard refreshes`, `refresh s` | `refresh.total`, `refresh.total_time_in_millis` | Every refresh, internal ones included, and their time. |
| `merges`, `merged docs`, `merge s` | `merges.total`, `merges.total_docs`, `merges.total_time_in_millis` | Merges completed in the phase. `merged docs` counts Lucene documents, so each `nested` element is one. |
| `indexed docs`, `indexing s` | `indexing.index_total`, `indexing.index_time_in_millis` | Documents written (one per flusso document) and the time indexing them. |
| `segments` | `segments.count` | Segments at the end of the phase, and the change over it in brackets. |

How to read it:

- **Counts are summed over every shard copy** (`_all.total`), per index, with an `all` row when there are several.
- **A counter moves when its work completes.** A merge still running at a boundary is counted in the next phase; the table says how many were.
- **The trickle phase is not a clean reading of the live path's cost.** Its latency probe searches the indexes some 200 times a second. For refresh and merge counts on a sparse stream, run [`just bench-trickle`](#running-locally), which sends no search.
- **A stats request is no search**: it refreshes nothing and wakes no idle shard.
- **A row whose counter went down is not a cost.** The counters are read through the index's alias. When the alias moves to another generation inside a phase (a reindex, a rebuild), the row compares two indexes. The table says so under it, and `made_anew` is `true` in the JSON. A move to a generation whose every total is higher isn't caught.

#### Two refresh counts, two units

flusso's count and OpenSearch's are **not the same unit**, so don't subtract one from the other.

| Count | One is |
| --- | --- |
| flusso's `refresh requests` | One request that refreshes: a `?refresh=true` bulk or a `_refresh`, whatever number of indexes and shards it covers. |
| OpenSearch's `external shard refreshes` | One refresh of one shard copy. |

Observed on `opensearchproject/opensearch:2` (2.19.7), reading `refresh.external_total` around single requests:

| Request | `external_total` moved by |
| --- | ---: |
| `_refresh` of a one-shard index with nothing to refresh | 1 |
| `_refresh` of a three-shard index | 3 |
| `?refresh=true` bulk of one document into a three-shard index | 1 (the shard it touched) |
| one `?refresh=true` bulk writing to two indexes | 1 in each |
| a scheduled refresh with a document waiting | 1 |
| a scheduled refresh with nothing waiting | 0 |
| creating an index | 2 per shard |

So a refresh request with nothing to refresh still counts, once per shard copy it reaches, and a scheduled one with nothing to do doesn't. The two counts are equal only for requests that each reach one shard copy of one index. Two tiny [`bench-trickle`](#running-locally) runs on the same image show both sides:

- **One index, one shard copy** (`complex`): 4 changes per shape gave 4 refresh requests and 4 external shard refreshes in every shape, at a gap below the `refresh_interval` and above it. The units coincide.
- **Three indexes, one shard copy each** (`reference`): 9 changes at a 500 ms gap, 3 to each index, gave 6 refresh requests (a write that carried two indexes' documents is one request) and 9 external shard refreshes, 3 in each index. Per index that is one refresh per change to it, where the two totals read 0.67 and 1.00 per change.

Every point carries the container image tags and the scale parameters in its `extra` field. A component bench point carries the Postgres image (`extra.images.postgres`, printed by `cargo run -q -p flusso-test-postgres`), so a tag change restarts its window too. The stamp lands on every component point, the OpenSearch-only `opensearch` series included, so their windows restart with the rest.

## Scenarios and scales

| Scenario | Store | Change mix |
| --- | --- | --- |
| `reference` | the dev store (`dev/*.schema.yml`, three indexes), seeded deterministically | 70% root updates across users / products / orders, 20% related-table updates (line items, reviews, addresses, profiles), 10% inserts and deletes including soft-delete toggles |
| `complex` | one worst-case `users` document: 1:1, 1:N with a nested 1:N, M:N through a junction, seven aggregates, an object, transforms, a default, a constant, soft-delete | 40% line-item updates (the multi-hop resolve), 30% orders, 20% users (the timed change), 10% junction inserts and deletes |
| `sync-standby` | `reference`'s store, config and scales | `reference`'s, with the latency and drain writers committing behind an emulated 2 ms synchronous standby: every change reaches flusso before it is visible and is held until it is (see [Behind a synchronous standby](../reference/source-postgres.md#behind-a-synchronous-standby)). The standby is a name no server answers to plus a task that cancels each commit's wait after 2 ms, so a real standby's throughput and jitter aren't modelled. Run by hand; CI doesn't record it. |

Two scales, `ci` and `default`; the presets are in `dev/bench/src/scale.rs`. The scale is part of the series name, so a CI point and a local point are never compared. The seed derives every value from the row index, no `random()`, so a scale yields the same dataset every run. The dev root tables carry `updated_at` for this: the writer stamps it and the document exposes it as `updatedAt`.

Caps: a wall-clock cap for the whole run and an RSS cap on the child. Either one failing writes `failure.json` with the phase and reason and turns the job red.

**The memory budget's check.** `--max-peak-rss-mib <MiB>` fails a run whose flusso peaked above it. `just bench-budget` runs `reference` at default scale with `FLUSSO_MAX_BUILT_MIB=64`, `FLUSSO_BUILDS=4` and `FLUSSO_WRITES=4`, capped at 224 MiB. The cap leaves room for about 100 MiB of working set plus the 64 MiB budget; without a binding budget the backfill peaks near 350 MiB. CI runs it on every push to `main` (`scenarios` job), so a change that stops the budget binding fails a step, not just a dashboard. It is not a data point.

## Running locally

```sh
just bench                         # in-process benches, no Docker, ~2 minutes
just bench main                    # same, saved as Criterion baseline `main`
just bench-compare main pr         # fail past 10% slower (CI's first pass; CI then re-measures a breach)
just bench-components              # the Docker-backed component benches
just review-ab origin/main         # A/B the working tree against a base on those benches (see below)
just review-digest                 # same documents as the base? (see below)
just review-plans                  # same query plans as the base? (see below)
just bench-scenario reference ci   # a scenario; also `complex`, `sync-standby`, and `default` scale
just bench-startup reference 8     # time to `live` with each index declared 8 times (see below)
just bench-backfill-sizes 21       # when each of 21 indexes of very different sizes is seeded (see below)
just bench-trickle reference ci    # what a sparse live stream costs OpenSearch in refreshes and merges (see below)
just load                          # the soak tool: watch it, it produces no comparable number
```

`bench-scenario` starts its own containers, builds a release `flusso` (or takes `FLUSSO_BIN`), and writes `target/bench/<scenario>-<scale>/{smaller,bigger,summary}.json` and `attribution.md`. `BENCH_PG_URL` and `BENCH_OS_URL` point it at an existing pair instead; the Postgres must have `wal_level = logical` and accept plain-text connections (the harness's own sessions speak no TLS, and a URL with `sslmode=require` is refused), and both must be empty. `--pg-delay-ms <ms>` (`BENCH_PG_DELAY_MS`) puts Postgres a network round trip away from flusso ([below](#postgres-a-round-trip-away)).

`bench-startup` measures start-up instead of the four phases (`flusso-bench --startup <copies>`): each of the scenario's indexes declared `copies` times under its own name, `--skip-backfill`, timed from spawning the binary to `/status` `live`. Each of `--runs` rounds (3) starts fresh (no index, slot or publication) and then restarts. It writes `target/bench/<scenario>-startup/startup.json`, every start with the load average beside it, and the min/median/max per kind. Each start also keeps the steps flusso timed itself, read from [`flusso.startup.duration`](../reference/metrics.md#start-up): `source`, `stage` per sink (the whole of that sink's concurrent staging), `prepare`, `open_live`, and `live`. The outside figure is a little larger than `live`: it also covers the process starting before `flusso run` takes its first clock reading. It's a by-hand check for a change to staging; `bench.yml` doesn't run it. To compare two builds, pass each as `FLUSSO_BIN` against one `BENCH_PG_URL`/`BENCH_OS_URL` pair, alternating, so the load the machine is under falls on both alike.

`bench-backfill-sizes` measures a backfill of many indexes of very different sizes (`flusso-bench --backfill-sizes <indexes>`, issue #666). Its store is its own: one table and one index per position, the first with `--largest` rows (200,000), the rest a tenth, a hundredth, a thousandth of it and none, in turn. Each of `--runs` rounds (3) starts flusso with no index, slot or publication and polls `/status` every 10 ms until every index reads `seeded`. It writes `target/bench/backfill-sizes/sizes.json`: per round, each index with its rows and its seconds from spawn to `seeded`, the mean over the indexes, the last index's time and the load average. The tables are analysed, so every walk has a row estimate; `--unanalysed` leaves them without statistics, the state right after a bulk load. The mean is the figure the order of the backfill moves; the last index's time is the whole backfill and should not. A by-hand check: `bench.yml` doesn't run it and it adds no history series. Compare two builds as for `bench-startup`.

`bench-trickle` measures what a sparse live stream costs OpenSearch in refreshes and merges (`flusso-bench --trickle`, issue #668). It replaces the latency and drain phases: after the backfill it runs one **shape** after another, each a schedule of single-row commits. A commit moves one root row's `updated_at`, a column only that root's own index reads, so one commit is one document in one index.

| Shape | Commits |
| --- | --- |
| a gap per `--trickle-gaps-ms` value (200, 2,000 and 20,000 ms: below, around and above the sink's 10 s [`refresh_interval`](../reference/sink-opensearch.md#refresh)) | `--trickle-changes` rounds (20), each one commit to every index's root table, a gap apart |
| clumps | 4 commits within 100 ms to the first index's root table, every 3 s, for about `--trickle-changes` commits |

It writes `target/bench/<scenario>-<scale>-trickle/trickle.json` and `trickle.md`: per shape the headline numbers, then OpenSearch's refreshes per index, then each shape's attribution with [OpenSearch's counters](#what-a-phase-cost-opensearch).

| Number | Unit | Meaning |
| --- | --- | --- |
| shard copies | shard copies | What OpenSearch's counters are summed over, across the scenario's indexes: the copies that answered the stats request (`_shards.successful`). A replica with no node to live on isn't one. |
| OpenSearch external shard refreshes / change | refreshes of one shard copy, per commit | `refresh.external_total` over every index: forced and scheduled together. |
| flusso refresh requests / change | refresh requests, per commit | `flusso.sink.refreshes`: the requests flusso sent, whatever each covered. |
| merged docs / indexed doc | | `merges.total_docs` over `indexing.index_total`: how many times over the written documents were merged. |
| (refresh + merge) / indexing time | | Refresh plus merge time over indexing time. |

It also gives indexed documents per change, which is 1 unless a change reaches several documents.

The two refresh numbers are in [different units](#two-refresh-counts-two-units). The number to read against the changes is the per-index one: for each index, its `number_of_shards`, `number_of_replicas` and shard copies counted, the commits the shape made to its root table, and its own `external_total` over the shape (`shapes[].indexes.<index>` in the JSON). For an index of one shard copy that is its refreshes per change to it. An index a shape left alone (every index but the first, in the clumps) has refreshes and no ratio.

> **No search is sent.** The latency probe would keep every shard awake, so this mode never runs it. A shape waits on flusso's own `/status` until every change it committed was captured and no sink has a change in flight, and the report says so in its `probe` field.

Before each reading the mode **settles**: the shape drained, then the settle, so the refresh OpenSearch schedules for the last change is counted with the shape that wrote it, then no merge running (waited for at most two minutes). The settle is read from the seeded indexes: their longest `index.refresh_interval` plus 2 s, so 12 s with the sink's default and whatever the scenario's `flusso.toml` sets otherwise; with no scheduled refresh (`-1`) it is 2 s. `--trickle-settle-ms` sets it instead. The report says which it was (`settle_ms`, `settle_from`).

Before the first shape comes a **warm-up**: 3 commits to every root table, settled like a shape. The first segments written after a backfill can start a merge of the backfill's own segments, and the warm-up is there to take that one. Its numbers are in the report under `warm_up` and after the backfill's attribution, never among the shapes.

> **The warm-up takes the first merge, not every merge of backfill segments.** On `complex`/`ci` the warm-up's 3 changes showed 50,910 merged documents and the first shape none. On `reference`/`ci` the warm-up merged nothing and the next shape's 3 changes to `orders` showed 58,908. An index this small keeps segments the merge policy treats as small, so a later merge of a few new one-document segments can fold them in again. Read `merged docs` per shape and per index beside `segments`, and treat `merged docs / indexed doc` at the `ci` scale as dominated by it.

The run takes about 9 minutes at the defaults (the 20 s gap is most of it). A by-hand check: `bench.yml` doesn't run it and it adds no history series. `sync-standby` is refused.

To compare a branch by hand: run `just bench main` on `main`, `just bench pr` on the branch, then `just bench-compare main pr`. Criterion keeps both under `target/criterion`.

## Comparing a branch with its base

`just review-ab` measures the working tree against a base on the Docker-backed benches. Each side runs several times so the noise is measured too, and a case only counts as slower once a re-run confirms it. It's for reviewing a change to the source, the engine or the sink, where the in-process gate can't see the database.

```sh
just review-ab                                      # base origin/main, the tests' default Postgres, every bench
just review-ab main --pg 14,16,18                   # one table per Postgres version
just review-ab main --bench cases --filter '^key/'  # one bench, a Criterion filter
just review-ab --clean                              # delete the warm base build (results stay)
just review-ab --clean-results                      # delete target/review-ab, the results
```

| Flag | Default | Meaning |
| --- | --- | --- |
| `<base>` | `origin/main` | any commit-ish, as your clone has it: the command never fetches |
| `--pg` | the tests' default ([Which Postgres](testing.md#which-postgres)) | Postgres versions, comma-separated (`postgres:<v>-alpine`) |
| `--bench` | `postgres,cases,pipeline` | bench targets; only these are built; `pipeline` also starts an OpenSearch |
| `--filter` | none | a Criterion filter (a regex over the case id) |
| `--limit` | `5` | the smallest change, in percent, that counts |
| `--rounds` | `3` | runs per side; 2 is weaker (a 3.45% first-pass flag rate per case under bursts), more narrows the spread |
| `--own-benches` | off | run each side's own bench sources instead of the head's on both |
| `--own-review` | off | with `--digest` or `--plans`: run each side's own `review` harness over its own `cases.rs`, nothing laid over the base; for a change to what a form calls, compared with the base's own way (the base must have the harness) |
| `--bench-cpus`, `--server-cpus` | from `nproc` | core lists (`taskset -c` syntax) for the bench process and the containers; also `REVIEW_AB_BENCH_CPUS`, `REVIEW_AB_SERVER_CPUS` |
| `--no-pin` | | run unpinned; also `REVIEW_AB_PIN=0` |
| `--pg-delay-ms` | none | add that round trip, in whole milliseconds, between the benches and Postgres ([below](#postgres-a-round-trip-away)); also `REVIEW_AB_PG_DELAY_MS`; the modes refuse it |
| `--clean` | | remove the cache, `~/.cache/flusso/review-ab`, and nothing else (results stay), then exit |
| `--clean-results` | | remove `target/review-ab`, every earlier run's tables and Criterion output, then exit |
| `--digest`, `--plans` | | instead of the benches, compare the built documents ([`just review-digest`](#same-documents-just-review-digest)) or the query plans ([`just review-plans`](#same-plans-just-review-plans)); a mode refuses `--bench`, `--rounds`, `--limit` and `--own-benches` |

The first line names the base commit and its commit date. The command doesn't fetch, so `origin/main` is whatever was last fetched: run `git fetch` first when the latest `main` matters.

What it does:

1. **Runs one at a time.** It takes an exclusive lock on `~/.cache/flusso/review-ab/lock` for the whole run; a second run fails at once. Containers a killed run left behind (`flusso-review-<pid>-*` whose process is gone) are removed first.
2. **Builds the base in a warm tree.** `~/.cache/flusso/review-ab/tree` (or `$FLUSSO_REVIEW_HOME`, which must be new, empty, or an existing review-ab cache; anything else is refused and left untouched) is the base checked out with a private git index: no worktree is registered, and only the files that changed since the last base are rewritten. Before each build it's reset to the base commit. It has its own target dir beside it, seeded once from the head's `release` dir with `cp -a --reflink=auto`: shared blocks on a filesystem with reflinks (btrfs, XFS), a full copy of about 2 GB on one without. One shared target dir would let cargo run one tree's binary for the other; `bench-provenance.py` checks each side ran its own.
3. **Reuses that build when it's current.** `review-ab-stamp.py` records the base commit, the toolchain, `RUSTFLAGS` and `CARGO_PROFILE_*`, `bench-in-process.sh`'s hash, the bench files laid over the base, and each bench executable's sha256. When all of them match, cargo isn't called for the base at all; otherwise the output says why it rebuilds.
4. **Runs the same harness on both sides.** The head's `postgres.rs`, `cases.rs` and `pipeline.rs` are copied over the base, so a base that predates a case is still measured. They open their sessions through `test_postgres::sql`; a base from before it (one still on sqlx) gets the head's `dev/test-postgres/src/sql.rs` too, with its `pub mod` and the dependencies it needs added to the base's `test-postgres` manifest, and the features it needs added to an entry the base already has (`review-ab-setup-client.py`). The `select_1` baselines and the scenario writers send the round trip a sqlx pool sent before each lend (`test_postgres::sql::ping`), so they measure what they measured on sqlx. When a build fails in a bench target, the error suggests `--own-benches`. That flag refuses a base whose benches predate `REVIEW_AB_PG_URL`: they would run on their own testcontainer, Postgres 11, while the head ran on `--pg`.
5. **Starts named containers.** One `flusso-review-<pid>-pg<v>` per version, plus `flusso-review-<pid>-os` for `pipeline`. Each bench run gets a fresh database and an emptied cluster through `REVIEW_AB_PG_URL` / `REVIEW_AB_OS_URL`, variables only this command sets. A trap removes exactly these containers, on success, failure or Ctrl-C.
6. **Pins CPUs.** The bench process runs under `taskset -c` on one set of cores and the containers get `--cpuset-cpus` on a disjoint one, so the server and the client stop trading cores with each other and with the rest of the machine. By default core 0 is left alone and the next 2·k cores are split in two, with k = min(4, (nproc − 1) / 2): 1-4 and 5-8 on a 24-core machine. The output's third line names the cores. Without `taskset`, or with fewer than 5 cores, it runs unpinned and says so. Other processes can still run on those cores; pinning narrows the noise, it doesn't reserve the cores.
7. **Alternates.** Per version, per bench: base, head, base, head, base, head (`--rounds 3`). The order doesn't cancel a drift; the spread check below catches it.
8. **Re-runs what it flags.** A case is flagged when the head's fastest run is slower than the base's by more than `--limit` and more than twice the control spread. Each flagged case then runs again on its own (Criterion's `--exact`), base then head, and the PR gate's rule decides: it's **slower** when the re-run, or the mean of both passes, is past its threshold, and **flagged, cleared on re-run** otherwise.
9. **Prints one table per version**, from `bench-compare.py --repeats … --confirm …`:

```text
| case | base (fastest … slowest) | head (fastest … slowest) | change | control spread | verdict |
| --- | ---: | ---: | ---: | ---: | --- |
| `key/uuid` | 1.234 ms … 1.256 ms | 1.501 ms … 1.522 ms | +21.6% | 1.8% | slower ⚠️ (re-run +20.9%) |
```

The control spread is the gap between one binary's two fastest runs, as a share of the fastest, the larger of the two sides: the noise of the fastest run, which is what the change compares. With 3 rounds that's the range of all runs but the slowest, so one run hit by a burst doesn't widen it; that run still shows in the base and head columns. More rounds narrow it: the two fastest of more runs sit closer together, and one bad run more doesn't move them. A range over all runs would widen instead. A `faster` isn't re-run, so on a busy machine treat one as a hint, not a result. The command exits 1 only on a case that is **slower**, that is, confirmed by its re-run. When both sides' bench binaries are byte-identical, the output says so: every difference in the table is noise.

### How far to trust it

Measured on a shared development machine with another agent building and testing beside it, Postgres 16, 3 rounds, CPUs pinned:

- **Identical code**, the 22 `cases` (load average 2.4 to 14.7): exit 0. Two cases flagged, `key/float8` at +7.9% and `root/wide_composite_key` at +17.3%, and both cleared on re-run. One case, `batch/10`, read `faster` at −20.7%: `faster` isn't re-run.
- **Identical code, all 36 cases, before pinning** (two runs, load 2.9 to 14.6): exit 0 both times, one flag, cleared.
- **A 3 ms sleep added to every `build_many` call**, the 22 `cases` (load 2.6 to 11.9): **slower** on 18, each confirmed by its re-run. That's every case where 3 ms is more than the 5% limit; the true change ranged from +22% (`key/citext`, 13 ms) to +2500% (`batch/1`). The 4 left as `noise` are `batch/10000` and the ~150 ms composite-key, keyless and wide composite-key roots, where 3 ms is +2% to +3%.
- The same slowed run before pinning, with the spread taken over all runs, caught 4 of those 18. On the 4 to 11 ms cases the spread fell from 14%–61% to 1.7%–9.6%.

The smallest slowdown tested and caught on the 4 to 11 ms cases is +28% (`root/hash_partitioned`). Their spreads put the floor at 5% to 19%, depending on the case, but nothing below +28% was tested there. A change smaller than the 5% limit is never reported, and on a case whose spread is wide, the floor is twice that spread: read it in the row.

### When a case you care about reads `noise`

`noise` means "not past max(limit, 2 × spread)", not "unchanged". To look closer:

1. Run that case alone, with more rounds: `just review-ab main --bench cases --filter '^key/uuid$' --rounds 7`. One case takes a minute or two a round. What more rounds buy, simulated on identical code with the noise models of `SpreadSimulation` in `test_review_ab.py` (20,000 trials; the test pins the property with fewer): with 3% Gaussian noise the median spread goes from 3.4% at 3 rounds to 2.7% at 5 and 2.4% at 7. When 30% of runs are hit by a burst of 20–100%, it goes from 6.5% to 3.4% and 2.8%. The first-pass false-flag rate is under 3% **per case**. Over the ~37 cases of a full run, that means about half of all runs on identical code flag at least one case before the re-run, which is what the re-run is for. After it, 0.3% per case survive with Gaussian noise. Under the burst model it's 1.3%, mostly through the gate's mean rule, which confirms a large first pass even when the re-run is clean. The four identical-code runs measured here confirmed none. `--rounds 2` is weaker: under bursts its first-pass rate is 3.5% per case and its median spread 45%.
2. Read the row's spread. If it's still wide, the machine is the problem: wait for other builds to finish, or move the run to a quieter machine. `--bench-cpus` / `--server-cpus` can steer it away from busy cores.
3. Lower `--limit` only for a case whose spread is well under it, and say so in the review.

What it can't see on a busy machine: a change smaller than the 5% limit; a change on a case whose spread is wide that run; and anything outside the benches, such as planner choices on other data sizes or another Postgres version than the ones asked for (`--pg`).

> **Tip:** a quiet machine matters more than more samples. Another build beside it shows up as a wide control spread, and the table then calls small changes noise, which is the honest answer.

### Disk

| Path | Size | Holds |
| --- | --- | --- |
| `~/.cache/flusso/review-ab/` | about 2 GB | the warm base tree, its target dir, the stamp, the lock |
| `target/review-ab/<timestamp>/` | a few MB each | Criterion output and the tables; the last 5 are kept |

`just review-ab --clean` deletes the cache, `--clean-results` the results; each prints what it removes, with its size, first. `--clean` removes a directory only when it is a review-ab cache: one carrying `.flusso-review-ab`, or a cache from before that marker whose `stamp.json` is a real stamp with nothing foreign beside it. On an empty or new directory it says "nothing to clean". The cache is rebuilt by the next run.

### The review cases

`cases` (in `source-postgres`) is `build_many` over the ids a reviewer of a source change keeps asking about. Keys are read back as the WAL decoder reads them, and each case is checked before it's measured: one that doesn't build the expected number of documents is skipped with a message, so it shows as measured on one side only.

A case's number is its steady state, and depends on no other case. Each case is measured on a document builder of its own, with its own connections, made when the case first runs. Before any sample is taken the builder opens all ten connections of its pool and builds the case until every connection has run the case's statement eight times. That is past the five executions Postgres plans afresh under the default `plan_cache_mode` before it decides whether to keep one plan, so the samples hold the plan each connection settled on and no first call on a new connection. A connection keeps its prepared statements and plans, so on one shared builder a case's number moved with the cases run before it and with a filter that left some out.

| Group | Cases |
| --- | --- |
| `batch` | 1, 10, 100, 1000, 10000 ids of a plain `int` root |
| `hit_ratio` | 0, 50, 100% of 1000 ids exist |
| `key` | `int`, `uuid`, `varchar`, `numeric`, `float8`, `char`, `citext` |
| `small_batch` | `<key>_<n>`: `n` ids of a 1,000-row root of `key`, a root of a few pages. 10 ids of `uuid`, `varchar`, `citext`; 16 ids of `int`, `uuid`, `varchar`, `citext`, the fewest that are [semi-joined](../reference/source-postgres.md#a-root-of-a-few-pages) before Postgres 17 |
| `root` | hash- and range-partitioned on the key, composite key, the composite key hash-partitioned on `tenant` and range-partitioned on `id`, keyless (`REPLICA IDENTITY FULL`), a wide row with a large unread column, the same with a composite key, a root and child never analysed (autovacuum off, never vacuumed) |
| `partitioned_batch` | 512 ids of an `int` root hash-partitioned on its key, in statements of `<n>` ids over `<p>` partitions (`p<p>_by_<n>`): 4 partitions by 8, 64, 512; 16 by 2, 8, 64, 512; 64 by 2, 4, 8, 16, 64, 512; 512 by 2, 16, 64, 128, 512 |

Every root has a `has_many` child keyed by its key type. Read the key types and the root shapes against `key/int`, the plain `int` root of 1,000 rows, not against `batch/1000`, which reads 1,000 rows of the 10,000-row `plain` table. `batch/1` is bimodal: on byte-identical binaries it read +29.4% against a 28.6% spread, so it can't show a small change, only a large one such as a round trip added per call. The composite-key and keyless roots declare `primary_key: id`, which isn't the table's key; `flusso run` warns about it and starts, and that warned-but-running shape is what they measure. Every `partitioned_batch` case builds the same 512 documents, so its time divides by the statements it took: 256 at `by_2`, one at `by_512`. A partition holds 2,000 rows or more (128,000 rows a root, 1,024,000 over 512 partitions), so its key index is worth a probe. The grid has both sides of the cut where a batch on such a root switches from all keys at once to each key on its own (8 ids, or a quarter of the partitions: see [A partitioned root](../reference/source-postgres.md#a-partitioned-root)); its partitions hold 11 pages or more, past the 8 below which a root stays on all keys at once, as `root/hash_partitioned` and `root/range_partitioned` do (4 partitions of 2 pages). The group's roots are created when its first case runs, so after every other group was measured and not at all when a filter leaves the group out (creating them takes about 17 s), so it shares no table with the groups before it. A case that doesn't build its 512 documents stops the run there. It takes 10 samples over 3 s a case. `cases` runs only from `just bench-components` and `just review-ab`: the `main` history doesn't record it.

### Same documents: `just review-digest`

Run it on any change to how documents are built (the source's queries, value decoding, the key forms): it answers "does the branch build the same documents as its base", which the timing table can't.

```sh
just review-digest                       # base origin/main, the tests' default Postgres
just review-digest main --pg 14,18       # one table per version
just review-digest --filter '^k_'        # only these indexes (a regex over the index name)
```

It's `review-ab.sh --digest`: the same lock, warm base build, stamp, provenance check, named containers and CPU pinning as `review-ab`, with the `review` bench target run once per side instead of Criterion. That target includes `cases.rs` for its roots and is laid over the base with it; only a review mode builds it, so `just review-ab` itself still builds any base it built before. What the harness needs from the crate is listed in its `// review-ab requires:` lines, and a base that lacks one is refused with its name: the harness needs a base from #675 on, where `DocumentBuilder::keys` takes a `KeyScope` and answers a `KeyPage` (its `fn walk_window` line). To compare a base older than that, pass `--own-review`, which needs a base that has a harness of its own: each side then runs its own harness, the base's backfill form its cursor, the head's its key pages (`just review-digest origin/main --own-review`). On a fresh database per side it seeds the [review cases](#the-review-cases)' roots and, per root index, builds:

| Form | What |
| --- | --- |
| `build` | 20 present ids and 2 missing ones, one at a time |
| `build_many<16` | 10 present ids and 1 missing one: the array-constructor key form |
| `build_many>=16` | every row and 5 missing ids: the array-parameter key form, chunked |
| `backfill` | the root's key pages (1,024 keys each), each key its own document, built in batches of 256, as the ingest engine does |

Each document is written as the sink would get it (`sink::to_json`, keys sorted), and the table has one row per index:

```text
| index | documents, base | documents, head | base | head | verdict |
| --- | ---: | ---: | --- | --- | --- |
| `k_int` | 2038 | 2038 | 5961c3bff63b | 5961c3bff63b | same |
| `k_numeric` | 2038 | 2038 | 8c6ea84e14c8 | 83157eb20e83 | differ ⚠️, forms disagree on head ⚠️ |
```

- `same`: both sides wrote byte-identical documents, tombstones included.
- `differ`: below the table, the first differing ids (with the form that built them) and a diff of one document.
- `forms disagree`: on one side, two forms built different documents for the same id: `build` against `build_many`, say. It's flagged even when base and head agree, since the two forms must never differ.
- `no documents`: neither side built a document for an index the harness declared.

The digest covers the forms, not the history: a missing id is a tombstone in each form. Below the table, a note per index says what the harness left out: the composite-key and keyless roots get no missing ids (a change's key there is more than `id` and the harness makes up `id` alone, so the tombstone path of those roots is not compared) and no `backfill` rows (a backfill skips a root without a single-column primary key, as `flusso run` does). Exit 0 when every index is `same`, 1 on a difference, 2 on a setup error.

What it can't see: the `cases` schema is two `keyword` columns and one `has_many` child (`id`, `label`, ordered by `id`), so nothing about

- other column types and their decoding (numbers, dates, `json`, arrays, `bytea`, …);
- `belongs_to`, `has_one`, `many_to_many`, nested relations, `order_by` and `limit` beyond that one child;
- filters, soft delete, aggregates, `via`, scripts;
- live changes and their reverse resolution, and anything about time.

And `sink::to_json` renders a `Decimal` value as its nearest `f64`, so a change to a decimal beyond float precision doesn't show in the digest.

### Same plans: `just review-plans`

Run it on any change to the SQL a document build sends. Two regressions of #336 only showed here: a batch under 10 keys planned again on every call, and partition pruning lost under a generic plan.

```sh
just review-plans                        # base origin/main, the tests' default Postgres
just review-plans main --pg 14,16,18     # pg_stat_statements differs across versions
just review-plans --filter '^root/'      # only these cases (a regex over the case)
```

It's `review-ab.sh --plans`. Postgres starts with `shared_preload_libraries = pg_stat_statements,auto_explain`, `pg_stat_statements.track_planning = on` and `auto_explain` logging every statement's plan as JSON, with `log_analyze` (timing off). Per `plan_cache_mode` (`auto`, `force_generic_plan`, set on each side's fresh database), each side runs every case: each `cases` root at 1, 10 and 100 keys (`plain/1`, `key/uuid/10`, `root/hash_partitioned/100`, …), 20 calls of `build_many` over one connection, as a daemon's pool reuses its prepared statements.

```text
| case | statements | calls | plans | plans per call | root scan | partitions | flag |
| --- | ---: | ---: | ---: | ---: | --- | --- | --- |
| `key/int/1` | 1 | 20 | 6 → 21 | 0.00 → 1.00 | Index Scan using k_int_pkey | — | plans every call ⚠️ |
| `root/range_partitioned/10` | 1 | 20 | 1 | 0.00 | Seq Scan | 2 of 4, 2 removed → 4 of 4 | pruning lost ⚠️ |
```

A cell reads `base → head` when the sides differ.

- **statements, calls, plans**: from `pg_stat_statements`, summed over every statement naming the case's root. Summed, because Postgres 18 merges `ARRAY[…]` lists of different lengths into one entry. A composite-key or keyless root makes 1 call per batch of 10, as a plain root does, and so does a partitioned root keyed by several columns, which looks each key up on its own inside the statement.
- **plans per call**: over the second 10 calls, so the first 5 custom plans under `auto` don't count. 0.00 is a cached plan; 1.00 is a plan made on every call.
- **root scan**: the first node of the case's last logged plan that scans the root (or one of its partitions) and ran, with its index.
- **partitions**: for a partitioned root, the partitions scanned in that plan and `Subplans Removed` (pruning when the plan starts, under a generic plan). A scan counts only when it ran (`Actual Loops` above 0): a partition skipped by run-time pruning below a join counts as pruned, though the plan lists it. A custom plan prunes while planning, so it shows fewer partitions and nothing removed.

Flags, head against base: **plans every call** (≥ 0.5 plans per call on head, fewer on base), **root scan changed**, **pruning lost** (more partitions left on head, `Subplans Removed` read from the root's own Append, both sides making as many calls), **pruning not comparable** (more partitions left on head while the sides made different numbers of calls: a batch's one plan runs every partition its keys reach, so it can't be read against one id's plan, but a head that batches where base built per id is exactly how pruning is lost, so it's flagged for a look), **no plan** (no logged plan of the case scans its root on a side, so nothing about its scan can be said), **one side only**. A server log with no plan at all for a side and `plan_cache_mode` is a setup error, naming both and the log, not a quiet pass. Planning on every call on both sides is shown, not flagged: under `auto`, the partitioned roots and some 10-key batches do that on `main`. Exit 0 when nothing is flagged, 1 on a flag, 2 on a setup error.

A **root scan changed** on a cases root can be the planner right: those roots hold about a thousand rows, where a sequential scan beats the index for a batch of 10 or 100 keys. What keeps a batch on the primary key index of a large table is `source-postgres`'s `a_batch_of_composite_ids_on_a_large_root_reads_it_through_its_primary_key` (200,000 rows, generic plans), not this flag.

What it can't see: the plan on other data sizes and statistics than the `cases` roots', statements other than the document build (resolution's lookups, the catalog reads, the backfill cursor), and the cost of planning: `review-ab` measures time.

### On CI: the `review-ab` label

A laptop on battery, or one building something else, is a poor place to measure. To get the A/B from a CI runner instead, add the `review-ab` label to the pull request. `.github/workflows/review-ab.yml` then runs, on one runner:

1. `review-ab.sh --digest` (`just review-digest`),
2. `review-ab.sh --plans` (`just review-plans`),
3. `review-ab.sh` over `postgres`, `cases` and `pipeline` (`just review-ab`), 3 rounds, the tests' default Postgres.

The head is the PR's merge commit and the base its first parent, so the A/B measures the PR's change and nothing else. Each push to the PR runs it again while the label is on, and a newer run cancels the one in flight. Remove the label so later pushes don't run it; a run in flight goes on until it ends, so cancel it from the Actions tab. Most of the time goes to building both sides; the job gives up at 150 minutes.

- **Reading it:** each mode's tables are on the run's summary page, under a heading with the mode's exit code. When a mode failed before printing a table, the summary shows the end of its log instead. The whole `target/review-ab` directory (Criterion output, the digest and plan files, the server log, the build logs) is the `review-ab` artifact.
- **It's advisory.** The check isn't required: red means a confirmed slower case, a flagged digest or plan, or a setup error (exit 2, a base the review harness can't build, for instance). It blocks nothing; read the tables and say what you found in the review.
- **Runner noise.** A hosted runner has 4 vCPUs, so CPU pinning is off (the output says so), and it shares its host with other jobs. The rounds, the control spread and the re-run of each flagged case still apply, and they're what keep that noise out: expect wider spreads than on a quiet, pinned machine, so a small change is more often called `noise`. For a close look at one case, run it locally with more rounds (above).
- **Its cache** is the `bench` cache that `main`'s `scenarios` job saves; this job restores it and never saves.
- **Another Postgres.** The `review-ab-pg18` label runs step 3 alone on Postgres 18, as a job of its own in the same workflow (`review-ab on Postgres 18`), with the same base, rounds and rules; its artifact is `review-ab-pg18`. Use it when a change's plans may differ by server version. The two labels are independent: either, or both.

## Postgres a round trip away

Locally a round trip to Postgres costs about 0.03–0.2 ms, so a change that saves round trips (one lookup instead of four) measures as noise, though behind a real network each one saved is milliseconds. Both tools can put Postgres further away ([#622](https://github.com/alias2k/flusso/issues/622)):

```sh
BENCH_PG_DELAY_MS=5 just bench-scenario reference ci   # flusso-bench --pg-delay-ms 5
just review-ab main --pg-delay-ms 5 --bench postgres   # REVIEW_AB_PG_DELAY_MS=5 also works
```

- **How.** [Toxiproxy](https://github.com/Shopify/toxiproxy) (`ghcr.io/shopify/toxiproxy:2.9.0`) runs on the host network in front of Postgres and adds the round trip asked for as two latency toxics, in whole milliseconds: half of it, rounded down, on the way there, the rest on the way back (1 ms is 0 + 1, 5 ms is 2 + 3). The host network makes it Linux only (elsewhere the option is refused at once). It listens on `127.0.0.1`, so a `BENCH_PG_URL` server must be reachable from the host, in plain text.
- **What goes through it.** In a scenario, only flusso: it gets the proxied URL, while the harness's seeding, writers and probes stay direct, so the measured latency is flusso's. In `review-ab`, the benches: `REVIEW_AB_PG_URL` names the proxy, and the script's own `psql` (each run's fresh database) stays direct.
- **It's checked.** At start each tool times `SELECT 1` directly and through the proxy (`flusso-bench` on one session, `review-ab` with `pgbench` for 3 s) and prints both; a proxied round trip below 90% of the delay asked for stops the run, since the toxic didn't take. `review-ab` prints the line above each Postgres version's table; `flusso-bench` writes it to `summary.json` as `pg_round_trip`.
- **`0` is not "no proxy".** `--pg-delay-ms 0` keeps the proxy in the path with no toxic. The proxy costs about 0.1 ms per round trip of its own (CI measured 0.065 ms direct, 0.158 ms proxied), so compare a delayed run with other delayed runs, 0 included, never with an undelayed one.
- **The history stays apart.** Every point of a delayed scenario carries `pg_delay_ms` in its `extra.images`, and an undelayed point carries no such key, so its images are what they always were. `bench-regression.py` restarts a series' window when the images change, so delayed and undelayed points never share one. `main`'s scenarios run undelayed.
- **It's slow per id.** A `cases` id runs `build_many` many times per sample, each several round trips: at 5 ms the whole bench takes most of an hour per side. Narrow it with `--filter`.

### On CI: the `review-latency` label

Add the `review-latency` label to a pull request and `.github/workflows/review-latency.yml` runs `.github/scripts/review-latency.sh` on one runner, the PR's merge commit against its first parent, at a round trip of 0, 1 and 5 ms:

1. **The reference scenario** at `ci` scale, 3 rounds, the head's `flusso-bench` driving the base's and the head's release `flusso` in turn, the side going first alternating each round. Each run gets a fresh Postgres and its own proxy; one OpenSearch, emptied between runs, serves them all.
2. **The Docker benches** `postgres`, `cases` and `pipeline` through `review-ab.sh --pg-delay-ms`, 2 rounds, over a subset of cases (`baseline/select_1`, `resolve/*`, `build/*`, the composite and keyless roots, `key/int`, `change/item_update`, `change_burst/*`; `REVIEW_LATENCY_FILTER` changes it).

It takes about two to three hours. No new scenario round or bench level starts after 210 minutes, and at 245 minutes the run still going is killed, so the summary and the artifact are always written; what was skipped or cut is listed under **Notes**. Remove the label so later pushes don't run it.

- **Reading it:** the run's summary page has the scenario's runs, one per row (the round trip measured through the proxy, visible latency p50 and p99, drain throughput and time, backfill throughput, CPU, peak RSS), then the mean over rounds of each headline metric per round trip: base, head, the change, and every round's value, so a mean pulled by one run shows. Then `review-ab`'s tables, one per round trip, with the round trip above each. The `review-latency` artifact holds everything, each scenario run's `summary.json`, `attribution.md` and log included.
- **What to look for.** A change that saves round trips should gain more at 5 ms than at 1 and show nothing at 0; a change that adds them the reverse. At 0 the two sides should agree within noise: if they don't, the difference isn't about the network.
- **A failed run fails the job.** A scenario run that fails (the latency toxic not taking included) reads `failed in <phase>: <reason>` in its row, and `review-ab.sh` failing to set up shows its log's tail as that round trip's table; either makes the job red, once the summary is written. A run cut at the time limit doesn't.
- **It's advisory** and judges nothing: `review-ab`'s verdict column still applies to its tables, but the job doesn't fail on it. It isn't a required check.

## What CI does

`.github/workflows/bench.yml` has two jobs; `review-ab.yml` and `review-latency.yml` add one each, on request.

- **On a pull request**, `in-process` checks the PR's base out into a second worktree and builds the six in-process benches there (a base that predates the script, resolve or documents bench builds the others), then builds them on the PR. Then it runs them, the base first, saving baseline `base`, then the PR as `pr`. Both sides run on the same runner, each from its own target directory, and write their baselines to one Criterion directory (`CRITERION_HOME`).
  - Each tree needs its own target directory. With one shared directory, cargo treats the base's build as fresh for the PR tree (a workspace member's artifacts are keyed by its path inside the workspace, and freshness is by modification time) and the PR side runs the base's binary. Before comparing, `bench-provenance.py` checks that each side's recorded executables come from its own target directory and prints both sides' sha256 per bench. Identical hashes alone are not an error: a PR that changes only tests or comments compiles to the same bench binary.
  - A bench that is **identical on both sides** isn't run and gets no verdict: two runs of the same bytes can only differ by runner noise. It shows in the table as `identical binaries, not compared`, and can't fail the gate. When every bench is identical (a docs-only PR), nothing runs and the gate passes with one line saying so.
  - Identical means the same executable sha256 **and** the same run-time inputs. A run-time input is what a bench reads when it runs rather than what's compiled into it: a fixture opened from disk, an environment variable. `include_bytes!`, as `pgoutput` uses for its WAL fixture, puts the file in the binary, so a changed fixture already changes the hash. `.github/scripts/bench-inputs.tsv` declares each bench's run-time inputs (none today), `bench-in-process.sh` hashes them into the bench's identity, and a test fails when a bench source reads a file or variable that isn't declared. That test reads the bench sources only, not the library code they call.
  - The skip works only when the same tree builds to the same bytes. Every in-process bench and the `flusso` release binary do. `scripted` didn't, until [#355](https://github.com/alias2k/flusso/issues/355): built without Rhai's default `ahash/runtime-rng`, `ahash` baked a random seed into each compile. Keep Rhai's default features. CI's `test` job runs `.github/scripts/check-ahash-seed.py`, which reads the resolved features with `cargo tree` (under a second, no build) and fails when `ahash` has `compile-time-rng` without `runtime-rng`, for `flusso` and `flusso-design`.
  - `.github/scripts/check-reproducible-build.sh scripted|cli|design` builds one twice and fails when the bytes differ. It's a manual check, not a CI step. Measured at `-j3`:
    - **default:** covers Rhai's seed only. It rebuilds `ahash`, `rhai` and their dependents in your target dir: about 20–27 s for `scripted`, 2:43 for `cli`. Run it after changing Rhai's or `ahash`'s features.
    - **`--full`:** covers every dependency, from an empty target dir twice: 1:27 for `scripted`; `cli` is two full release builds. Run it after adding a dependency that may generate values at build time.
  - Two builds that differ in bytes can differ in speed with no code change. On `scripted`, six builds that differed only in that seed ran about 5% apart (5.4% `flat`, 5.6% `nested`), each reproducible for its own bytes (spread within one build: 1% to 3%), while one binary run under five different hash seeds stayed within 0.6%. So it's code layout, not hashing. It stays under the 10% breach line.
  - A bench target on one side only isn't a reason to fail. One the PR adds runs on the PR alone and its ids are listed as measured on one side only; one the PR removes fails the provenance check, as it always did.
  - A bench whose bytes differ and that both sides' executables list, but that only one side measured, fails the job: there's no median to judge it against.
  - A Criterion id belongs to the executable that lists it (`--list`, recorded per bench at build time). An id no executable lists, or one a differing executable also lists, is compared: what can't be proven identical is never skipped.
  - A base with none of the in-process benches only warns: there is nothing to gate against yet. Any other failure on the base fails the job, and so does a comparison that finds no bench measured on both sides, unless every bench present on both sides is identical.
  - A bench whose median is more than 10% slower is a **breach**, not yet a failure. A shared runner still has noisy moments, and one sample past 10% is often just that.
  - `.github/scripts/bench-gate.sh` re-measures each breach on its own (Criterion's `--exact` filter on its full id, so `live_drain_held/sinks1/6` never runs `…/64`), base then PR, one bench at a time, saved as `base-confirm` and `pr-confirm`. Both trees and both target directories are kept, so cargo finds both builds fresh, and the provenance check proves each re-run executed the same binary as its first pass.
  - A breach is confirmed, and fails the job, when the re-run is past 10% or the mean of the first-pass and re-run changes is; it clears only when both are within 10%. A breach left unmeasured, because a re-run failed or the 600 s budget (`BENCH_CONFIRM_BUDGET_SECS`, checked before each benchmark) ran out, counts as confirmed: if most of the suite breaches, the gate re-measures it all and a broken runner still goes red.
  - The log and the step summary show the first-pass table, then one row per re-measured bench with the first-pass change, both re-run medians, the re-run change, the mean and the verdict.
- **On a pull request labelled `review-ab`**, `.github/workflows/review-ab.yml` runs the Docker-backed A/B and both review modes ([above](#on-ci-the-review-ab-label)). Advisory, never a required check.
- **On a pull request labelled `review-latency`**, `.github/workflows/review-latency.yml` runs the reference scenario and the Docker-backed A/B with Postgres 0, 1 and 5 ms of round trip away ([above](#on-ci-the-review-latency-label)). Advisory, never a required check.
- **On a push to `main`**, `scenarios` runs the in-process benches, the Docker-backed component benches, and both scenarios at `ci` scale, converts everything to one list of data points, and stores them with `github-action-benchmark` on the `benchmarks` data branch. The Pages workflow folds that branch into the site at [`/bench/`](https://alias2k.github.io/flusso/bench/).

## What counts as a regression

The storage action's own alerting is off. `.github/scripts/bench-regression.py` reads the history and compares each new point to the **median of the previous five** points of the same series. A point is over when it is worse than that median by more than 25% (20% for peak RSS) and by more than three times the window's own median absolute deviation, so a series that swings from run to run needs a move larger than its swings. A regression is the newest point being over **and** the one before it being over against its own window, two consecutive runs of `main`. One bad run is noise until the next confirms it. A change in the container image tags restarts the window.

When a regression is found the script opens one issue, "Performance regression on main", keeps it current on later runs, and closes it when every series is back within its threshold. It only ever touches the newest open issue the workflow's bot opened under that title and its `bug` label: an issue a person files under the same title is left alone.

Around that rule, without changing what it flags:

- **Malformed entries.** Inside a readable data file, these are skipped with a `warning:` line instead of crashing the check:
  - a value that isn't a number (`true`/`false` still reads as 1/0, as before);
  - a bench without a name or that isn't an object;
  - a point that isn't an object, or whose `benches` isn't a list;
  - `"commit": null`, which is read as an unknown commit.
- **Unreadable history.** A data file that is missing, truncated or not a JSON object fails the step with an `error:` line before `gh` is called, and so does one whose `entries` isn't an object or holds a suite that isn't a list. The issue is never closed on a history that couldn't be read.

### Detection power

How large a lasting step does the rule actually catch? For each series the script measures it:

1. It injects a lasting step into the series' history at each of its last 20 runs, at 1, 1.2, 1.5, 2, 3, 4, 6 and 8 times its threshold.
2. It runs the rule on the step's second run.
3. The series' detection power is the smallest step caught there 9 times out of 10, or "not reliably caught" up to the largest step tried.

The full table, weakest series first, goes to the `scenarios` job summary. Under it, one line counts the series left out: too few runs to measure, or none in the last 50 runs (the rule no longer judges those). The header and the issue give two figures:

- how many series catch a lasting step of 1.5 times their threshold 9 times out of 10;
- the step the median series needs.

The issue gets those two figures in two sentences under the findings, with a link to the run whose summary has the table. A step of exactly the threshold is never the measure: the rule needs a point strictly past it, so such a step is caught about as often as not even on a quiet series.

On the current history a step of 1.5 times the threshold is caught reliably on 1 of 51 series, and the median series needs about +150%:

- the quietest (the `complex` scenario's p50 latency and peak RSS) need +38–40%;
- most series need +75–200%;
- the two p99 latencies, `complex/ci/cpu_seconds` and the four throughput series aren't caught 9 times out of 10 even at the largest step tried (+200%, or a 75% drop).

A silent series isn't one that's fine.

### Runner facts

Every data point records the machine it ran on, in its `extra`: the CPU model, the core count, and three calibrations of fixed work that runs no flusso code (a SHA-256 pass over 64 MiB, a 256 MiB memory copy, a synced 64 MiB disk write). `.github/scripts/bench-runner-facts.py` stamps them in the `scenarios` job, writing each file through a temporary file and a rename. It never fails the job: a calibration that can't run (a full or read-only disk, too little memory) is left out, and a file it can't read or write is left as it was, each with a warning. Nothing reads these facts yet; they're for the rule's next version. A point's image is read from `extra.images` only: an `extra` without an `images` key means "no image", the same as a point without `extra`, so a point carrying runner facts and no image keeps the same window as before. A reader that looks `images` up the way the script on `main` did (missing reads as `null`) would see a new image at the first stamped run and restart the window of every series without images.

### Known limits

The rule misfires in three known ways ([#317](https://github.com/alias2k/flusso/issues/317)):

- **A slow runner moves a whole run.** GitHub runs `main` on a few kinds of machine. On a slower one nearly every series crosses its threshold together, which isn't a regression of any of them.
- **A series alternating between two levels.** When a five-point window holds mostly one kind of machine, its median and spread sit on that level, and a point from the other kind looks like a move.
- **A lasting step absorbed by the median.** After a real step, the window's median reaches the new level within a few runs, so a regression flagged late, or whose issue was closed, isn't seen again.

Telling these apart needs to know which machine ran each point, which the history before runner facts doesn't record. The rule will be revisited once about 40 `main` runs carry them. Until then #317 stays open: the median series needs a lasting step of about +150% to be caught reliably, and only 1 of 51 series catches 1.5 times its threshold, so the rule is a coarse alarm for large steps, not a check at 25%.

The script's tests replay it over a snapshot of the real history (`.github/scripts/fixtures/`) next to a frozen copy of the rule as it stands, and CI's `scripts` job runs them:

```sh
python3 -m unittest discover -s .github/scripts -p 'test_*.py'
```

## Re-recording the pgoutput fixture

The decode bench reads `libs/2-adapters/source-postgres/benches/fixtures/pgoutput.bin`: the raw `XLogData` payloads a Postgres 16 sent for a fixed set of inserts, updates, deletes, and a truncate across tables keyed by `int`, `bigint`, `uuid`, and a composite key. Re-record it only when the decoder's input needs to change:

```sh
cargo nextest run -p flusso-source-postgres --test record_pgoutput --run-ignored all
```

Review the size, then commit. A new fixture is a new baseline for that bench.

## Related

- [Testing](testing.md), for the suites that run beside the benches.
- [Metrics](../reference/metrics.md), for the `/metrics` series the harness reads.
