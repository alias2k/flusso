# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

flusso keeps OpenSearch in sync with Postgres from declarative config. You describe a
search document in YAML (`*.schema.yml`); flusso derives the index mapping, seeds it,
then follows Postgres logical replication so the index stays current. Read `README.md`
for the full picture. The user manual is an mdBook under `docs/`, published to GitHub Pages twice (issue #209):
the site root (`alias2k.github.io/flusso/`) serves `docs/` as of the **newest release tag of the
highest released `major.minor`** (`release_groups.py manual-tags`), `/main/` serves `main`'s tip with an "unreleased" banner and `noindex` (overlays in
`docs/channels/`, built by `.github/scripts/build-manuals.sh`); the versioned editor schemas sit
beside them under `/schemas/`. `pages.yml` deploys only from `main`: a push to `main` rebuilds both,
and a release tag (`flusso-{config,cli,query}-v*`, pushed by `publish-groups.yml` with the release App so it
fires workflows) dispatches a `main` run, which moves the root to that release. So a docs change reaches
`/main/` at merge and the root once it's on the newest release line and that line releases.
`docs/src/SUMMARY.md` is the page tree: seven parts (Start here, Author, Deploy, Operate,
Query, Reference, Contribute) under one rule, **one fact, one home**. Every `*.schema.yml`
key, `flusso.toml` key, adapter option, env var, CLI flag, Helm value, metric, and HTTP
endpoint is documented once, on a page under `docs/src/reference/`, and the how-to parts link
there instead of restating it. Adapter option tables are **generated** (`just schema-gen` →
`docs/src/reference/generated/`) and included by the adapter pages; edit the doc comment on the
adapter's config struct, never the table. Docker recipes are `docs/src/deploy/docker.md`, the query
manual is the sixteen chapters under `docs/src/query/` (every Rust block an include of compiled code,
see `dev/query-manual` under Commands), the designer is
`docs/src/author/design-visually.md` + `designer-reference.md`, and the human-facing
architecture tour is `docs/src/contribute/` (this file stays the agent-facing index). Page
types, templates, and the ownership rule are in `docs/STYLE.md`. Every crate has its own
`README.md` — its crates.io/docs.rs landing, wired via `#![doc = include_str!("../README.md")]`
(the `sdk/query` README is a landing too, kept separate from its `//!`) — and `libs/README.md`
maps the crate layering. When you change a doc's content, update the Reference page or README
that owns it; when you move a page, add an `[output.html.redirect]` entry in `docs/book.toml`.
CI's `docs` job builds the book, runs `lychee --offline --include-fragments` on it, and asserts
every `alias2k.github.io/flusso/<path>` URL in the repo's markdown and Rust resolves to a built
page (`.github/scripts/check-manual-links.sh`; a `/main/<path>` URL is checked against the same
book). Deep links in crate READMEs and Rust docs stay at the root (they reach readers through
crates.io at release, when the root has the page); links in `plugin/**` point at `/main/`, since the
plugin is installed from the repository and describes `main`.

## Commands

Common workflows are wrapped in a `justfile` — run `just` to list them (e.g. `just up`,
`just run`, `just check`, `just test`, `just lint`, `just bench`, `just load`, `just status`). It needs
[`just`](https://just.systems) (`cargo install just --locked`). The raw commands it wraps
are below.

Tests run with [`cargo-nextest`](https://nexte.st) (`cargo install cargo-nextest --locked`).

```sh
cargo nextest run                          # fast tests: unit + parse/convert, no deps
cargo nextest run --run-ignored all        # + Postgres e2e (needs a running Docker daemon)
cargo nextest run -E 'test(name_substr)'   # a single test by name
cargo test --doc                           # doctests — nextest does NOT run these
cargo clippy --workspace                   # lint (NOT --all-targets; see below)
just bench                                 # in-process benches (engine loop, pgoutput decode, resolve, document reader, sink render, script fields); no Docker
just bench-components                      # Docker-backed Criterion benches (postgres, cases, opensearch, engine pipeline)
just review-ab origin/main                 # A/B the working tree vs a base on the Docker-backed benches (warm base build)
just review-digest                         # same documents as the base? one digest per index (review-ab --digest)
just review-plans                          # same plans? plans per call, root scan, pruning (review-ab --plans)
just bench-scenario reference ci           # a scenario on the real binary (dev/bench); see docs/src/contribute/benchmarks.md
cargo +nightly fuzz run pgoutput_decode    # fuzz the WAL decoder (from libs/2-adapters/source-postgres)
```

- **Fuzzing** needs nightly + `cargo install cargo-fuzz --locked`. The one target,
  `pgoutput_decode`, lives in `libs/2-adapters/source-postgres/fuzz/` (its own workspace, kept out
  of the strict `[workspace.lints]`) and drives the otherwise crate-private pgoutput decoder
  via the `source-postgres` `fuzzing` feature (`fuzz_pgoutput_decode`). Contract: the
  decoder must never panic on arbitrary bytes — an `Err` is the correct outcome. Run from the
  crate dir; a crash lands in `fuzz/artifacts/`.
- **Benchmarks are three layers** (ADR 0006; the vocabulary — benchmark, component bench,
  scenario, headline metric, baseline, regression, soak — is `CONTEXT.md`'s Measuring section; the
  chapter is `docs/src/contribute/benchmarks.md`). (1) **Scenarios** (`dev/bench`, `flusso-bench`,
  unpublished) run the real release `flusso` binary as a child process against testcontainers
  (or `BENCH_PG_URL`/`BENCH_OS_URL`) through `reference` (the dev store, three indexes),
  `complex` (the worst-case document) and `sync-standby` (`reference` with its writers behind an
  emulated 2 ms synchronous standby, `dev/bench/src/standby.rs`; by hand only, not in `bench.yml`)
  at a `ci` or `default` scale (or `--startup <copies>`, `just bench-startup`: time to `live` with each
  index declared `copies` times, `--skip-backfill`, fresh then restart, `startup.rs`; by hand only) (or `--backfill-sizes <indexes>`, `just bench-backfill-sizes`: its own store of one table per index, the first of `--largest` rows, the rest a tenth, a hundredth, a thousandth and none in turn; per round each index's seconds to `seeded`, their mean and the last, `sizes.json`; `--unanalysed` leaves the tables without statistics; `sizes.rs`, issue #666; by hand only, no history series) (or `--trickle`, `just bench-trickle`: after the backfill, single-row commits to each index's root table (`Root::change`: `updated_at` alone, one document in one index) at each `--trickle-gaps-ms` gap (200, 2,000, 20,000 ms around the sink's 10 s `refresh_interval`), `--trickle-changes` rounds each, then clumps of 4 within 100 ms every 3 s, after a warm-up of 3 commits per root meant to take the merge of the backfill's segments that the first new segments start (reported as `warm_up`, never a shape; a later shape on a small index can still fold backfill segments in); **no search is sent**, the probe never runs: a shape waits on `/status` (`wait_drained`), settles (the seeded indexes' longest `index.refresh_interval` plus 2 s, or `--trickle-settle-ms`; then no merge running) and reads `/metrics` and OpenSearch's counters; per shape, OpenSearch's external shard refreshes and flusso's refresh requests per change (**two units**: one per shard copy refreshed against one per request, so each index's own count is given beside its shard copies and the changes to it), merged per indexed document, refresh + merge over indexing time, `trickle.{json,md}`; `trickle.rs`, issue #668; by hand only, no history series), and report the headline
  metrics: visible latency p50/p99 (commit → searchable, via the `updated_at`/`updatedAt` stamp on
  the dev root tables), drain throughput of a burst, backfill throughput, peak RSS + CPU (sampled
  with `ps`), plus flush p50/p99 from `/metrics` for attribution and, per phase, a table of each
  stage's busy seconds per wall second, by task (`attribution.md`, from `flusso.stage.duration`;
  issue #399), ending, after every table of flusso's, with what the phase cost OpenSearch by its own counters (`opensearch.rs`, issue #668: `GET /<index>/_stats/refresh,merge,indexing,segments` per scenario index at each phase boundary, `_all.total`, deltas of `refresh.external_total`/`total` (one per shard copy refreshed, not flusso's refresh requests), merges, documents indexed, their times and `segments.count`; read through the alias, so a running total that went down flags its row `made_anew`, not a phase cost; `phases.attribution[].opensearch` in `summary.json`, a new key beside the existing ones, never a point). The latency probe polls every 5 ms and reports the midpoint between the last miss and
  the hit; latency points carry `extra.images.probe` so that change restarts their window, and drain points
  `extra.images.drain` (`flusso.rs`'s `DRAINED`: what `wait_drained`'s `changes_in_flight` 0 means, which
  moved in ADR 0012 stage 8a slice 3). (2) **Docker-backed component
  benches** (`postgres`, `opensearch`, `engine`'s `pipeline` — attribution only; its backfill group
  is gone; plus `source-postgres`'s `cases`, `build_many` over batch sizes, hit ratios, key types,
  `small_batch` (10 and 16 ids of 1,000-row roots by key type) and
  root shapes, plus `partitioned_batch`: 512 ids of a root hash-partitioned on its one key column, in statements of 2 to 512 ids over 4, 16, 64 and 512 partitions of 2,000 rows or more, its roots created when its first case runs (after the other groups, never when a filter leaves the group out), 10 samples over 3 s; every case of every group is measured on a builder of its own, made when Criterion first runs the case (`warm_builder`, issue #643): once the sessions of the case before it ended, every connection of its pool is opened and the case built until each has run its statement 8 times, past the five executions Postgres plans afresh under `plan_cache_mode = auto`, so a case's number is its steady state and depends on no other case; the cases are checked up front on a builder dropped before any is measured; run only by `just bench-components` and `just review-ab`, never by `bench.yml`, so the
  history has no `cases` series). `postgres`, `cases` and `pipeline` read `REVIEW_AB_PG_URL`/`REVIEW_AB_OS_URL`,
  which only `review-ab` sets (so `flusso-bench`'s `BENCH_PG_URL` never reaches them), and start
  testcontainers without them. **`just review-ab [base]`** (`review-ab.sh`, issue #340) is the
  reviewer's A/B: an exclusive `flock` on `~/.cache/flusso/review-ab/lock` for the whole run (a second run
  fails at once); containers of a killed run removed (`review-ab-housekeeping.py stale`: labelled `flusso.review-ab.owner` with this host and pid namespace,
  pid gone; `review-ab-housekeeping.py cache-state`: the cache must be new, empty, carry `.flusso-review-ab`, or be
  a pre-marker cache whose `stamp.json` has exactly a stamp's keys with nothing foreign beside it; anything else is
  refused and left untouched); the base in a warm
  tree checked out with a private index (no `git worktree`), reset to the base commit before each build,
  with its own target dir; the head's bench sources laid over it (`--own-benches` opts out and refuses a
  base whose benches predate `REVIEW_AB_PG_URL`; the head's benches connect through `test_postgres::sql`, so a
  base without `dev/test-postgres/src/sql.rs` gets the head's module, its `pub mod` and its dependencies laid over
  too, `review-ab-setup-client.py`); reused without cargo when `review-ab-stamp.py check`
  says it is current (commit, toolchain, `RUSTFLAGS`/`CARGO_PROFILE_*` + `bench-in-process.sh`'s hash + `CARGO_TARGET_<TRIPLE>_{RUSTFLAGS,LINKER}` + cargo config files,
  overlaid files, the executables' sha256, the benches asked for); `bench-in-process.sh` builds only those
  (`BENCH_SET=docker BENCH_ONLY=… BENCH_BUILD_ONLY=1`); named `flusso-review-<pid>-*` containers
  (`--pg 14,16,18`, an OpenSearch for `pipeline`) removed by a trap; CPU pinning (`review-ab-housekeeping.py cpus`: the bench
  under `taskset -c`, the containers `--cpuset-cpus` on a disjoint set, default core 0 left alone and the
  next 2·k split, k = min(4, (nproc − 1) / 2); `--bench-cpus`/`--server-cpus`/`--no-pin` or
  `REVIEW_AB_*_CPUS`/`REVIEW_AB_PIN=0`; off, and said so, without `taskset` or under 5 cores); per version,
  per bench, `--rounds` (3) of base then head (`base-<r>`/`head-<r>`); `bench-compare.py --repeats
  --breaches` flags a case past the limit and twice the control spread (the gap between
  each side's two fastest runs, which narrows with more rounds, pinned by `SpreadSimulation`), each
  flagged case is re-run alone (`--exact`, base then head) and `--confirm` decides with the gate's rule (`confirmed()`,
  shared with `bench-gate.sh`'s path); exit 1 only on a confirmed case. Never fetches. Keeps the last 5
  `target/review-ab/<timestamp>` dirs; `--clean` deletes the cache, `--clean-results` the results. On CI, the
  `review-ab` label on a PR runs `--digest`, `--plans` and the bench A/B on one runner
  (`.github/workflows/review-ab.yml`: merge commit vs its first parent, tables in the job summary,
  advisory, restores the `bench` cache, never saves; `change_class.py`'s `UNGATED_WORKFLOWS`; the
  `review-ab-pg18` label runs the bench A/B alone with `--pg 18`, a second job of that workflow). Tests: `test_review_ab.py` (the script
  end to end over fake `cargo`/`docker`/bench executables in a throwaway repo). Two **modes** (issue #347) swap
  the measuring step and keep the rest: they run `source-postgres`'s `review` bench target (`benches/review.rs`,
  not a benchmark), which includes `cases.rs` as a `#[path]` module for its roots, laid over the base with it and
  built, stamped and provenance-checked like any bench. Only a mode builds or overlays it (`bench-in-process.sh`'s
  docker set lists it; review-ab passes it in `BENCH_ONLY` only in a mode), so `cases.rs` must use nothing old
  bases lack (the setup client aside, which is laid over with it) and plain `review-ab` keeps building any base it built before (guard: `test_review_modes.py`'s
  `HarnessSplit`, a proxy that checks names, not a compile of `cases.rs` against an old base); what `review.rs` needs is one `// review-ab requires: <text>` line each, looked up with
  `git grep` in the base's `source-postgres/src`, and a base without it is refused by name (from #675 on today, its `fn walk_window` line: `keys` takes a `KeyScope` and answers a `KeyPage`; an older base takes `--own-review`).
  A mode refuses `--bench`, `--rounds`, `--limit`, `--own-benches`; `--own-review` lays nothing over the base,
  each side running its own `review.rs` over its own `cases.rs` (for a change to what a form calls: the
  backfill form pages `keys` since #386 stage 3, which bases before it lack; refused without the base's harness). **`just review-digest`** (`--digest`): each side builds every
  root index's documents by `build`, `build_many` under 16 keys and 16+, and a backfill (key pages of 1,024 →
  `build_many` by 256), rendered by `sink::to_json` with sorted keys; `review-ab-digest.py` prints a digest per
  index and side, `same`/`differ` (with the first ids and a diff), `forms disagree` (two forms built one id
  differently) and `no documents` (an index the harness declared with `#index` and nothing built), plus the
  harness's `#note`s (no missing ids on a root keyed by more than `id`, no backfill on a root without a
  single-column key). **`just review-plans`** (`--plans`): Postgres with `pg_stat_statements` (`track_planning`) and
  `auto_explain` (JSON, every statement, `log_analyze` with timing off, so a root or partition scan counts only
  when it ran: `Actual Loops` above 0); per `plan_cache_mode` (`auto`, `force_generic_plan`, set on the fresh
  database) each side runs each root at 1/10/100 keys, 2 × 10 `build_many` calls on one connection, counts
  summed over the root's statements (Postgres 18 merges `ARRAY[…]` lists into one entry), each case opened and
  closed by a `flusso-review-case` marker statement in the server log; `review-ab-plans.py` flags plans per call
  ≥ 0.5 on head only, a changed root scan, lost pruning (partitions left, `Subplans Removed` of the root's own
  Append; between sides making as many calls, else `pruning not comparable`: head batching where base built per id), and `no plan` for a case with no logged plan on a side; a log with no plan for a whole side and
  `plan_cache_mode` exits 2. A mode exits 0/1
  (flagged)/2 (setup). Tests: `test_review_modes.py`. **Postgres a round trip away** (issue #622):
  `flusso-bench --pg-delay-ms`/`BENCH_PG_DELAY_MS` (`dev/bench/src/delay.rs`: Toxiproxy on the host network
  in front of the scenario's Postgres, flusso's URL only, the harness's sessions direct; `extra.images.pg_delay_ms`
  only when set, so undelayed windows are untouched) and `review-ab.sh --pg-delay-ms`/`REVIEW_AB_PG_DELAY_MS`
  (`REVIEW_AB_PG_URL` through the proxy); the round trip is split down then up in whole ms and measured at start
  (below 90% is an error); the `review-latency` label's job (`review-latency.yml` → `review-latency.sh`, tables by
  `review-latency-table.py`, tests `test_review_latency.py`) runs the reference scenario and the Docker benches at
  0, 1 and 5 ms, advisory (no new run past 210 minutes, the one going killed at 245, `REVIEW_LATENCY_STOP`, so
  the summary and artifact always land; a failed run or a review-ab setup failure fails the job after it). (3) **In-process benches**, no Docker, the PR gate: `engine`'s `engine` (both engines
  over the channel stream with mocks, each a spawned task as the daemon runs it, never under criterion's
  `block_on`, where a spent coop budget wakes at once: issue #447, its points carry `extra.images.engine`; `live_drain_held` holds each sink write until the ingest engine
  has begun its next build, so the sink always frees the batch, overlapping that build: the contended
  upper bound, not production's ratio; with an instant sink who freed it was a microsecond race worth
  about 2.4× locally, about 3× on CI's runner. It catches allocation volume and ingest work per batch,
  not sink-side cost below that work), `source-postgres`'s `pgoutput` (the decoder over the recorded
  `benches/fixtures/pgoutput.bin`; `tests/record_pgoutput.rs`, an `#[ignore]`d Docker test in the
  nextest `docker` group, re-records it), `source-postgres`'s `resolve` (`PgDocumentBuilder::resolve`
  for the changes that need no query — root table, unread table, update of unread columns, a path walked
  from the key — over
  `bench_offline_builder`, a pool that never connects; its group is `resolve_no_io`, apart from the
  Docker `postgres` bench's `resolve`; issue #332), `source-postgres`'s `documents` (`coerce_document` + the sink
  render over float-heavy documents via `bench_document_reader`, issue #366), `sink-opensearch`'s `render`, `script`'s `scripted` (public
  API, no feature; `bench-in-process.sh` skips a bench a PR base predates). `pgoutput`, `resolve`, `documents` and `render` sit behind each
  crate's `bench` cargo feature (like `fuzzing`), so CI's `cargo check --all-targets` passes
  `--features flusso-source-postgres/bench,flusso-sink-opensearch/bench`. `.github/workflows/bench.yml`:
  on a PR, `in-process` builds the in-process benches on the base (its own worktree **and its own
  target dir**: a shared one makes cargo run the base's binary for the PR, since a workspace member's
  fingerprint is keyed by its path inside the workspace) and the PR, then runs the base then the PR,
  same runner, both into one `CRITERION_HOME`; `bench-provenance.py` checks each side's recorded
  executables come from its own target dir; a base with no in-process bench (exit 78) only warns, any
  other base failure fails. A bench **identical on both sides** (issue #346; `bench_identity.py` is the
  one home: same executable sha256 and same run-time inputs declared in `.github/scripts/bench-inputs.tsv`,
  hashed into `<baseline>.identity.tsv`; ids tied to their executable by `--list` in `<baseline>.ids.tsv`)
  is not run (`BENCH_SKIP_SAME_AS`) and gets no verdict ("identical binaries, not compared"); every
  target present on both sides identical passes (a target the PR adds is listed one-sided); an id no
  executable lists is compared; one both list under a differing target but one side measured is exit 2; `test_bench_gate.py` scans the bench sources
  for undeclared run-time reads and pins the differing-binary output to `fixtures/gate-golden/`
  (`origin/main`'s, before #346). `bench-gate.sh`
  re-measures each bench past 10% slower (`bench-compare.py`) on its own, base then PR (`--exact`), and
  a breach is confirmed when the re-run or the mean of both passes is past 10%, cleared only when both
  are within it; on a `main` push, `scenarios` runs everything and stores the
  points via `github-action-benchmark` on the `benchmarks` data branch (folded into Pages at
  `/bench/`), then `bench-regression.py` compares each point to the median of the previous five and
  calls a regression only on two consecutive points past 25% (20% RSS) and past three times the
  window's median absolute deviation (a noisy series needs a larger move, issue #317), image-tag change restarts
  the window, one self-maintained issue. Around the rule (PR #331, flagging nothing differently): it prints
  each series' **detection power** (the smallest lasting step the rule catches within two runs 9 times out
  of 10, measured by injecting steps at each of the last 20 runs and running the rule; weakest first; series
  absent from the last 50 runs or too short left out and counted) to the job summary, puts only the count of
  series caught at 1.5× their threshold and the median step in the issue (`--skip-detection-power`, tests
  only, leaves it out), skips malformed entries with a warning, and exits 1 before
  `gh` on an unreadable or structurally wrong data file; an `extra` without `images` reads as no image, so
  runner facts never restart a window; `bench-runner-facts.py` stamps every point with the runner (CPU
  model, cores, no-flusso calibrations; written via temp file + rename), read by nothing yet, never
  failing the job. Tests: `python3 -m unittest discover -s .github/scripts -p
  'test_*.py'` (CI's `scripts` job) over the real history in `.github/scripts/fixtures/`, with a frozen
  copy of the rule that every change must flag identically to. `just load` is the soak script — not a benchmark.
- The `#[ignore]`d e2e tests live in `source-postgres`'s lib tests `sql::tests::live` (the `sql`
  connection layer against a real Postgres, in nextest's `docker` filters by `test(/^sql::tests::live::/)`)
  and its `integration`, `key_matching`, `keyset`, `filter_operands`,
  `config_coverage`, `publication`, `introspection`, `tls`, `wal_idle`, `continuity`, and `partitions` binaries
  (`keyset`, issue #386 stage 3: a backfill's key pages read every row once in the primary key index's
  order for every key type, hash- and range-partitioned twins included, at page sizes 1 to 1,024, with a
  type whose operators sit off the search path, as the cases roots' cursor did, and hold no lock between
  pages; `tls` boots a hostssl-only Postgres with a committed throwaway self-signed cert and
  proves the replication stream + SQL pool honor `sslmode`; `wal_idle`: the slot keeps
  advancing from keepalives/filtered commits while watched tables are idle, so unrelated
  writes don't pin WAL retention — issue #111 (the capture's half: the test confirms `Idle` itself; the
  engine's half, the tick confirming with nothing new landed, is `wal_release`'s
  `idle_after_a_burst_the_slot_reaches_the_current_wal_position`); `continuity`: `continuity()` is read-only and
  reports `Fresh` exactly while the slot is missing, `prepare()` creates it — issue #120;
  `partitions`: a range-partitioned root and child stream under the parent's name via
  `publish_via_partition_root`, resolve, and backfill through the parent — issue #143) plus
  `engine`'s `wal`, `wal_release`, `visibility`, `backfill`, `keyset_backfill` and `pipeline`
  binaries (`keyset_backfill`: writes run right after each full key page, behind, ahead of and inside the
  page just read, including key changes both ways across the cursor, soft-deletes, a root filter and
  re-parents, on a plain and a hash-partitioned root and across a stop mid-walk; the sink must end equal
  to a `build` of every row; `wal_release`, issue #204: with the engines running over recording sinks, the slot's
  `confirmed_flush_lsn` and `restart_lsn` pass the WAL written by changes that produce no document
  — an unread table under `FOR ALL TABLES`, unread-column updates, filtered/soft-deleted/orphaned
  rows, a large and a split mixed transaction, idle WAL after a burst — `confirmed_flush_lsn` within
  `CONFIRM_BOUND` (5 s, what flusso controls; also from the last sink flush for bursts and lone
  changes that produce documents, issue #205), `restart_lsn` within `RELEASE_BOUND` (45 s, also
  waits on Postgres's next `running_xacts` record), and the sinks got exactly the expected ops; a stalled sink
  pins the slot at its oldest unlanded position (`Progress`'s `Before` over every lane) until it catches
  up, a `backfill = false` sink does not; the full
  source→engine→sink e2e lives in `engine` — a leaf source crate must not dev-depend on
  the engine, or it can't be published before the engine and the layering is violated);
  `testcontainers` spins up Postgres (and, for `pipeline`, OpenSearch). `engine`'s `wal`
  drives a *recording* sink (asserts which op the engine emits); `engine`'s `pipeline`
  drives a **real OpenSearch sink** and reads the index back over HTTP, asserting the
  actual document after each change: live insert/update/delete across
  `uuid`/`int`/`bigint`/`text` keys, soft-delete tombstoning (boolean + timestamp markers,
  set→removed, cleared→restored), backfill (active rows seeded, soft-deleted skipped), and the
  two seed-marker contradictions (restart after the generation index was deleted → reseeded in
  place; restart after the slot was dropped + data changed → rebuilt into a new generation, stale
  rows gone, old generation dropped), and `deleted_and_reparented_children_leave_their_old_parent`
  (a hard-deleted / re-parented `has_many` child and a row three relations deep leave their old
  parent's document, traced through the WAL pre-image; tables under `REPLICA IDENTITY FULL`, which
  also proves a `FULL` root keeps a plain `_id` — issue #140), and
  `a_self_referencing_has_many_rebuilds_the_parent` (a root-table row inside its own `has_many` —
  insert, update, delete, re-parent, and a two-level grandchild — rebuilds its parent, because a
  root-table change resolves to its own id *and* walks every path back at the root — issue #167),
  and `a_root_filtered_tree_indexes_only_top_level_rows` (the guide's tree with a `parent_id
  is_null` root filter: only top-level rows are documents across child/grandchild changes,
  re-parenting, promotion, and demotion), and `binary_columns_and_constants_are_indexed_as_written` (issue #291: a `bytea` at the root, as
`bytea[]`, in every join kind and two levels deep reads back as base64 of its bytes on backfill and
after a live update; constants land as written), and `date_and_time_columns_are_indexed_and_queryable`
(issue #304: `date`/`timestamp`/`timestamptz` and their arrays land as ISO 8601 a default `date`
mapping takes, on backfill and live, under a non-UTC `TimeZone`, with a `range` and a sort over each;
`sink::Json` writes a naive timestamp with a `T`) and `a_tuned_timestamp_mapping_meets_the_iso_form`
(a space-only `format` now indexes, since flusso appends `strict_date_optional_time`: a range in the
user's form and in ISO both match, a date histogram's `key_as_string` prints the user's form; an
`indexed: false` join stores the `T` form), and
`a_numeric_keeps_every_digit_as_a_json_number` (issue #327: a `decimal` scalar, array element,
`sum`/`max` and `map` value hold every digit as a JSON number, past `rust_decimal`'s range too, an
exponent form as written, on backfill and live; asserted on `_source`'s raw text) and
`a_non_finite_number_reaches_the_sink_as_postgres_wrote_it` (`NaN`/`Infinity` stay the strings
Postgres wrote: a mapped number field is an item-level rejection `on_error` decides at the sink;
`ignore_malformed`, an unindexed join and a namesake's discarded value keep it), and `an_update_of_an_unread_column_writes_nothing` (issue #169: an update changing
  only a column no document reads leaves the row's and its parent's `_version` alone; `wal`'s
  `an_update_of_unread_columns_rebuilds_nothing` covers root, child, aggregate, each read-column
  kind, and the no-pre-image fallback; `on_pairs_rebuild_the_parent_from_either_side` covers `on:`
  pairs on `has_many`/`belongs_to`/a direct aggregate/a `via` hop, both sides of a pair, and the skip). `sink-opensearch`'s `map_keys` binary (issue #177)
  proves on a live OpenSearch that map keys take their `values` type under the strict root and
  inside a `nested` array, and that a value a plain field would refuse is an item-level rejection;
  its `an_unindexed_subtree_is_stored_but_not_searchable` (issue #170) proves an `indexed: false`
  join/`json` lands in `_source`, matches no query, and accepts values a mapped field would refuse,
  and that a `subfields: false` text field maps bare but stays searchable.
  `daemon`'s `fence` binary (issue #136) runs the real daemon over a real Postgres and OpenSearch
  and reads OpenSearch **once, unpolled**, after each fence: applied and searchable, a position
  behind unwatched WAL, a transaction split across batches, concurrent writers, a stalled sibling
  sink. `sink-opensearch`'s `reindex` binary also pins the visibility a write reports
  (`a_flush_reports_when_its_documents_become_searchable`).
  `sink-opensearch`'s and `dev/query-e2e`'s `tls` binaries (issues #239, #243) run OpenSearch over
  `https://` with its security plugin's demo certificate (an untrusted CA, basic auth): the sink
  with `tls_verify = true` and `flusso-query` (no verify-off switch) refuse it promptly, and both
  read back once given the demo CA as `ca_file`, verification on; the sink with `false` writes too.
  The refusing sink allows six bulk retries whose backoff outlasts the deadline, so a prompt flush
  failure proves a refused certificate is not retried. The sink's is one sequential test, since it
  changes process-wide state: `SSL_CERT_FILE` names the demo CA (an OS-trust-store client accepts,
  the pinned sink still refuses), then the checks run with no process-default rustls provider and
  again with `ring` installed. The refusal must name the certificate: the sink renders a transport error's whole
  source chain (`transport.rs`'s `request_error`).
  ADR 0012 stage 10's spikes and live checklist (slice 3) stay as live guards: `sink-opensearch`'s
  and `source-postgres`'s `detach_spikes` (S1/S3/S4: what OpenSearch answers the probe's write check
  and `write_serving`, flood stage on the meta index, the WAL limit read as the deployment's role;
  results and what they change in slice 4 are the stage-10 note's "Slice 3 as built"), and
  `flusso-cli`'s `detach_rebuild`, `detach_reattach`, `detach_two_processes`, `detach_reconnect` (the
  real binary, one or two processes; harness `apps/cli/tests/common/live.rs`: a proxy per container
  that refuses, holds, delays, answers late or as missing exactly the request a promise is about, and a
  Postgres role per process whose revoked `REPLICATION` keeps it off the slot; a lane is detached in a
  running process by a record written by hand plus one write answered as missing, which the process
  adopts under its held opening and acts on with its own `Sink::detach`). The `opensearch` group's
  binaries also need a CI part in `.github/scripts/test-parts.py` ("OpenSearch e2e: detach" holds these).
  New e2e binaries must be added to the filtersets in `.config/nextest.toml` (both profiles) to get
  the docker/opensearch group caps and retries.
  It is the only test that catches a live change rebuilt as the *wrong* op (e.g. an update
  written as a tombstone because the WAL key decoder and the read-back decoder disagree on
  the `GenericValue` variant). **A key is parsed by one function on both sides** (issue #295,
  `src/text_value.rs`'s `typed_value`): the WAL decoder on each cell, and every read-back of a key
  (a backfill's key pages, `document/keys.rs`, the batched build's `doc_key`, reverse queries, the root-key lookup) selects it
  with `value::key_select` — `text_value::key_text`, a rendering **no session setting changes**
  (`'\x' || encode(col, 'hex')` for `bytea`, `float8send`/`float4send` bits for floats, else
  `format('%s', col)`: the output function, `::text` trims `char(n)`; dates follow the `DateStyle=ISO`
  / `TimeZone=UTC` the builder's sessions set (`sql::Session::Builder`; PgBouncer replays both)) beside the column
  itself, never decoded, whose row description gives the base type OID — and parses it in
  `value::decode_key` (`text_value::read_back`); a type outside `text_value::is_key_type` reads as
  null (refused at start). **No startup `options`** anywhere (PgBouncer refuses them; issue #295's
  second review): the replication session runs `text_value::REPLICATION_SETTINGS` (`DateStyle`,
  `TimeZone`, `bytea_output`, `extra_float_digits`) as `SET`s on a gated `pgwire-replication` session
  before `START_REPLICATION` (`capture.rs`'s `live`), a refusal stopping the start. The builder session keeps its
  `SET bytea_output = 'hex'` only as a backstop for a `bytea` the query can't reach (below). The temporal parser reads any year
  width by hand (chrono's `%Y` stops at four digits), so a year past 9999 is typed and keeps its
  `+10000-01-01` id. A domain column is retyped to its base OID when the
  stream keys its `Relation` (`stream.rs`'s `retype_domains`). A value the parser can't hold
  (`infinity`, numeric `NaN`) stays text on both sides and binds as `$n::text::<type>`
  (`sql::key_cast`): the text names every type a statement depends on, so a statement cache (the
  `sql` layer's, keyed by text and declared types, or a pooler's, keyed by text) never runs a key
  under another type's plan. For the same cache reason a
  backfill's key page (`query::key_page_query`) is its own statement text per root table, key type
  and bound type (the first page has no bound), so no page decodes another root's keys with its row
  description. **A resolved document id is
  the root row's own key** (`resolve.rs`'s `reads_root_from_a_link` / `root_keys`): where a path
  ends on a link column's value (`row_link` of its first step) and the root key's equal values can
  render differently (`ColumnMeta::equal_is_identical`: `numeric`, floats, `citext`, a
  nondeterministic collation) or the link column's type differs from the key's, `resolve` reads the
  keys back from the root table, one request per change per root, link column and link values
  (`RootLinks`, sent through `Lookups`, so indexes naming the same parent rows send it once;
  `root_keys_query` casts each link from its bound type to its link column's type), as the change is
  resolved: a batched read was tried and dropped, since resolving at commit slowed the engine's
  `live_drain` bench by 13% and moved when the database is read; every other key type costs no query.
  **A change sends each distinct request once** (issue #617): every reverse lookup and root-key
  read-back goes through `run_reverse`, which answers from `resolve.rs`'s `Lookups`, a memo per
  `resolve`/`resolve_scope` call keyed by the statement text and its parameters (plain
  `GenericValue` equality, the one `seen` and `RootLinks` merge by); an error is never kept, the
  pre-image's old parent is added after it, per path, and the two scopes of a root-table change
  (#547) don't share it. So a table reached by several paths (a `has_many` and its aggregates, or
  several indexes) costs one lookup per distinct request, and indexes sharing a root and a link
  column read the key back once (guards: `resolve::tests`' `each_request_is_run_once_per_change`,
  `requests_sending_different_bytes_are_run_apart`, `a_failed_lookup_is_not_remembered`;
  `integration`'s `a_change_reaching_a_table_by_several_paths_looks_it_up_once`,
  `indexes_sharing_a_root_and_a_link_read_its_key_back_once`; `wal`'s
  `a_burst_reaching_a_table_by_six_paths_looks_each_row_up_once`).
  Whether a path reads its keys back is decided once per path and kept on its `PathReads`
  (`document/reads.rs`), tagged with the column-type cache's generation, which every
  `ColumnTypes::forget_table` bumps (issue #332; guards: `document::tests`'
  `a_path_walked_from_the_key_looks_up_no_column_once_known`,
  `a_changed_column_type_reaches_the_kept_root_link_answer`). **A
  resolved value is compared as the join compares its column** (`resolve.rs`'s `cast_types`): every
  reverse query casts a bound value to the type of the column it was read from (the hop's origin: a
  `belongs_to` target key, a junction's far key, the previous hop's link), so a `char(5)` link against
  a `text` key resolves what the build joins. **A hop looks all its keys up in one request**
  (issue #623, `resolve.rs`'s `look_up`): past a reversed `belongs_to` or `many_to_many` a change fans
  out, and a hop's keys go as `column = ANY(…)` (`query::reverse_many_query`) per `LOOKUP_KEYS`
  (1,024), grouped by bound kind as `KeyForm`'s `key_arrays` groups them (a key carried as text in
  its own group, each element cast to the type its single lookup casts to, so the rows found are the
  same); one array parameter per kind (read through a sub-select when bound as another type than
  the one it is cast to, as a batch's key list is: `query::among`, issue #643), or, on a table partitioned by the column compared
  (`ColumnMeta.in_partition_key`: a plain column of `pg_partitioned_table.partattrs`), padded
  placeholders, which Postgres prunes by (a table partitioned by another column takes the array: the
  keys can't prune it, and placeholders cost planning). A hop of one key (the first hop always, where
  the pre-image's old parent is added) sends the single-key `reverse_query` as before. Plans checked
  on Postgres 16 under `auto` and `force_generic_plan`: the array keeps the column's index scan from 1
  to 1,000 keys (Postgres takes it for 10 elements). The #617 memo keys on the batched request. The
  column-type cache keeps each column's table OID (`ColumnMeta.relation_oid`), and a `Relation`
  naming another OID forgets the table (`forget_changed`), so a table dropped and created again,
  partitioned another way, is read afresh. Guards: `integration`'s
  `a_hop_fanned_out_by_a_belongs_to_looks_its_keys_up_together` (plain and partitioned,
  `pg_stat_statements`), `a_hop_over_keys_of_several_kinds_finds_what_each_alone_finds`,
  `a_hop_of_several_keys_compares_each_as_the_join_does` (a fanned-out hop over 13 key and link type
  pairs against a join; a `char`/`text`, `citext`/`text` or `int`/`numeric` pair fails if a key is
  cast to the compared column's type instead of its origin's), `partitions`'
  `a_hop_of_several_keys_is_pruned_where_its_table_is_partitioned_by_them` (`auto_explain` under
  `force_generic_plan`), `stream::tests`' `a_relation_message_naming_another_table_oid_*`, `wal`'s
  `a_change_fanned_out_by_a_belongs_to_looks_each_hop_up_once`, `query::tests`' `a_reverse_lookup_*`. Guards of the casts: `wal`'s
  `every_relation_position_keyed_by_*` (root, `has_many` + `on`, `belongs_to`, `many_to_many`,
  `via`, pre-image, backfill, ids equal to the backfill's; also under non-ISO `DateStyle`s,
  `bytea_output = escape`, `extra_float_digits = 0`, `±infinity`, BC and numeric `NaN` keys) and
  `*_rebuilds_the_roots_own_document` (citext, numeric, float8, a nondeterministic collation, `char(5)`
  ↔ `text`), `the_pipeline_runs_through_pgbouncer_in_{session,transaction}_mode` (PgBouncer 1.26),
  `a_burst_of_numeric_links_reads_one_root_key_back_per_change` / `a_burst_of_int_links_reads_no_root_key_back`
  (`pg_stat_statements`), the `*_past_9999` cases,
  `text_value::tests`, `pgoutput`'s `a_value_decodes_as_the_document_builder_reads_it_back`, and
  `document::tests`' `equal_keys_render_alike_except_for_numbers_and_loose_text`. `.config/nextest.toml` caps their concurrency and
  retries them — they're legitimately slow/flaky.
- **The file formats are frozen for the major** (issue #109): any `flusso.toml` or
  `*.schema.yml` a release in the major accepts must keep loading on every later one, and so
  must any `flusso.lock` from 0.16 on (backwards only — `deny_unknown_fields` stays; deprecate,
  don't remove). The lock is **deterministic TOML** (format 3; `libs/1-config/src/compiled.rs`, no
  `flusso_version` field — byte-stable across flusso upgrades; each port entry is written as its
  `type` plus its options with sorted keys). Format 2 (kernel-typed adapter settings, before
  0.16) and the pre-freeze MessagePack are rejected with a regenerate hint, version checked
  before the body (ADR 0005). `from_bytes` and `loader::load` read every CRLF line break as LF before
  parsing (`src/line_endings.rs`), so a lock or `flusso.toml` git converted holds its LF twin's config
  and content hashes (issue #488; the writer escapes every carriage return a value holds as `\r`, so
  an LF lock reads as written; a YAML schema already folds CRLF; the designer parses `flusso.toml`
  through `ConfigToml::try_parse` and keeps its bytes; guard `tests/line_endings.rs`). Two guards in `libs/1-config/tests/`: `golden_lock.rs` byte-pins
  the serialized shape against a maximal fixture (`tests/fixtures/golden/`; re-bless with
  `FLUSSO_BLESS=1` after reviewing the diff) and `compat.rs` walks the immutable per-release
  corpus `tests/compat/` (see its README; never edit a snapshot — fix the change instead; `v0.15`
  keeps only its user-authored files, the lock guarantee starts at `v0.16`).
- **Generated artifacts are drift-guarded.** `libs/1-config/config.schema.json` (the complete
  `flusso.toml` editor schema) and `docs/src/reference/generated/*.md` (one option table per
  adapter) are rendered from the adapters' `#[derive(AdapterConfig)]` declarations by
  `flusso schema config` / `flusso schema docs`; a unit test in `apps/cli/src/commands/schema_cmd.rs`
  fails when the committed copies differ. `just schema-gen` refreshes both. The derive's error
  messages are pinned with trybuild in `libs/0-kernel/derive/tests/ui/`.
- **Both editor schemas agree with the loader** (issue #566; the manual's home is
  `docs/src/contribute/testing.md`, "The editor schemas"). Two suites over `dev/schema-check`
  (`flusso-schema-check`, unpublished, path-only dev-dependency: `jsonschema` draft-07 checks, the
  repository walk, the mutation engine, the verdict comparison): `apps/cli/src/commands/schema_cmd/suite.rs`
  for `config.schema.json` and `libs/1-config/tests/index_schema.rs` for `index.schema.yml`. Each:
  the schema is valid draft-07 with every `$ref`, `default` and example in order; **every file is
  accounted for**: the repository's files as git lists them (`corpus.rs`: tracked and untracked,
  ignored left out, so a git checkout is required; a `CHANGELOG.md`'s blocks left out, as the
  classifier runs nothing for one), every config (or `*.schema.yml`) file and every
  Markdown block that is a whole document must load or be named with a reason in the suite's
  `REFUSED_ON_PURPOSE` (the designer's recovery fixtures, a command template holding `$1`), a block
  that is a fragment is completed and counted, and the schema passes all of them (counts printed,
  non-empty); **every mutation of every accepted document is compared** with flusso's verdict, none
  sampled or capped (`mutate.rs`: an unknown key per level, every other kind's key added, each key
  removed, a boolean, an integer, a string, an empty list, an empty table and `null` for each value, each
  table under the root as the list of its values in the order the loader reads its keys, a key written empty in YAML, every other token the
  schema knows and an unknown one, a name in capitals, padded with each whitespace, dotted, with `$`,
  a leading digit, a space, empty, at and past its length limit, each string blank in each kind of
  whitespace (U+0085 and U+FEFF included) and holding `\r`, `\n` and `=>`, each number at and around
  every stated bound and integer width, as a fraction and as a whole float, each list one shorter,
  one longer, longer by its first item in capitals, its first item a list and a `null`; and, from
  the loader itself (`Extras`), each key its refusal of an unknown key lists and the schema leaves
  out, as a string and as `null`, every type name it parses wherever a type is enumerated, the key
  the parser injects (`field`, #571) and the index settings flusso owns; about 12,700 for the config
  schema, 156,500 for the index schema, which takes about 40 s under nextest). flusso's verdict is the real loader's (the config suite writes each config beside a stub
  schema and calls `config::load`, then `adapters::validate`). The index suite also holds the three
  hand-written patterns to the loader character by character (identifier and field name against the
  newtypes, "not blank" against Rust's `trim`). A disagreement fails unless
  listed with a reason: `GAPS` (flusso refuses, the schema accepts: only rules a schema can't state,
  never an unknown key, wrong type or missing key; every entry names a phrase the
  refusal must hold, `saying`, so a rule the schema does state still fails when it goes) or `QUIRKS` (flusso loads, the schema rightly
  refuses: an unquoted `true` as a name, a table written as the list of its values); an entry matching nothing or naming no phrase fails, and so does a schema property no accepted document sets
  (add it to `apps/cli/tests/fixtures/schema/every-option.toml` or
  `libs/1-config/tests/fixtures/schema/`). The config suite also checks every field of every adapter
  and per-index struct is a schema property and that a secret passes in both forms. **Fix the schema,
  never the test or the loader**: the generator in `schema_cmd.rs` (it defines `SinkName`, folds
  `SinkEntry`'s keys into each sink alternative, leaves no `patternProperties` on `sinks`, and states
  each `uint8`/`uint16`/`uint32`'s `maximum`: `state_integer_ranges`), the kernel's `JsonSchema`
  impls (`common/identifier_schema.rs`: a name's pattern takes what the newtype's `trim`/`lowercase`
  accepts, the whitespace `trim` strips written out, since a regex engine's `\s` is not Rust's), or
  `index.schema.yml` (its `field` keeps every key in `properties` for completion; `dependencies` has
  one entry per type key with that kind's keys as `propertyNames`, its required keys, and the keys
  that may not be `null` for it, as the loader's per-kind struct has them; `allOf` holds the rules
  across keys; each rule carries an `errorMessage`/`patternErrorMessage` where `yaml-language-server`
  shows one; a rule across keys is an `if`/`then`, never a `not` or `oneOf`, whose messages it
  doesn't show (`filter` and `soft_delete` are `oneOf`s of whole shapes, not rules); no regex
  shorthand (`\s`, `\S`, `\d`, `\w`, `\b`) in either schema: engines disagree on them). Outside the suites: the test parts
  export the accepted configs (`FLUSSO_SCHEMA_CORPUS_DIR`) and `.github/scripts/check-taplo.sh` lints
  them with a pinned `@taplo/cli` plus a config taplo must refuse, failing on a missing or empty
  export unless the part's JUnit report shows the writer test didn't run; `pages.yml` runs
  `.github/scripts/check-published-schemas.py` (tests: `test_check_published_schemas.py`) so a release
  whose config schema has an unresolved `$ref` fails the deploy, the releases already published that
  way (`PUBLISHED_BROKEN`, 0.16.0 to 0.19.2) only warning. **A change to any `.toml`, `.yml` or
  Markdown file runs the two suites** (`change_class.py`'s two `RustRead`s, each filtered to its
  suite), so a docs-only pull request runs them and no other Rust test.
- **Every Postgres start goes through `dev/test-postgres`** (`flusso-test-postgres`, issue #342):
  `test_postgres::image()` for the run's image, `test_postgres::pinned(Pinned::…)` for a test that
  needs one version (it prints why), `test_postgres::Container` as the type. The version, the
  `FLUSSO_TEST_PG_TAG` override and the exceptions are owned by `docs/src/contribute/testing.md`
  ("Which Postgres"). `test_postgres::standby` runs a real streaming standby in the primary's container
  (`publish` on the request, then `Standby::start`; `stop`/`resume`/`promote`, never an immediate
  stop: the primary reaps the standby's postmaster and would restart). `test_postgres::route` silences one route to a
  container at packet level (`Route::open`/`silence`; Linux only, gate on `cfg(target_os = "linux")`), so a
  test sees keepalive and `TCP_USER_TIMEOUT` end a connection: a proxy would answer the probes.
  `test_postgres::sql` is the setup client every test and bench uses (DDL, seeds, reading back): `connect` opens one tokio-postgres session over TCP, no TLS, with
  `DateStyle`/`TimeZone`/`extra_float_digits` set as flusso's `Session::Builder` sets them
  (`sslmode=require` refused); `Pool`/`PoolOptions` (10 sessions by default, one opened by
  `connect`, a lend tested by one round trip and bounded as a whole by `acquire_timeout`, a refused or
  starting server retried until it, a session lent again only once every statement on it returned: one
  with a statement dropped mid-way, a broken link or a `begin` transaction dropped open is closed; a
  `BEGIN` in a statement's own text is the caller's to end) with `lease`/`begin`/`Lease::detach`; `query`/`query_scalar`/`query_as`/`raw_sql` declare each
  parameter as its Rust type's Postgres type (`Bind::TYPE`), prepare then run, and `fetch_one` reads the
  first row. One file (`sql.rs`): `review-ab-setup-client.py` lays it over older bases, adding the
  manifest's dependencies and widening their features. `test_postgres::sql::ping` is the round trip the
  pre-#614 pool sent before each lend, kept in the `select_1` baselines and the scenario writers so their
  series stay comparable; flusso's own connections stay on the `sql` layer. `review-ab.sh` reads its default `--pg` from the crate's `DEFAULT_TAG`.
  `testcontainers-modules`' own `Postgres::default()` is `11-alpine`. Guard:
  `.github/scripts/check-postgres-image.py` (via `test_check_postgres_image.py`, CI's `scripts` job)
  rejects any import of `testcontainers_modules::postgres` outside that crate (nested, glob, renamed),
  `Postgres::default`, `with_tag`/`with_name`, and a `GenericImage` naming Postgres or a non-literal
  image. The crate is a **path-only dev-dependency** of the published crates (`cargo publish` strips
  it), so it stays outside the layering.
- **The query manual's Rust examples are compiled and checked** (issue #526). Every Rust block under
  `docs/src/query/` is an mdBook `{{#include}}` of an anchor in `dev/query-manual/tests/manual/<page>.rs`
  (`flusso-query-manual`, unpublished), flush left (`#[rustfmt::skip]` on each page module),
  compiled by that crate's one test binary against its own `flusso.toml` (the manual's example store,
  which the derive finds by walking up; widen it there, never the derive's fixtures). Where a page
  states what an example does, a test runs the example as written and must fail when its meaning
  changes: against `stub.rs` (a local stand-in for OpenSearch and flusso's `/wait`, recording each
  request) or through the `rendered!`/`bodies!` macros (each statement of a block rendered). The
  binary's `pages` module is the guard: blocks found with `pulldown-cmark` as mdBook finds them (any
  fence, any depth, info string's first token `rust`/`rs` in any case, subfolders); a Rust block that is
  no such include fails unless `ALLOWED` names it (page, FNV-1a hash of its whole text, reason), as does
  an `{{#include}}`/`{{#rustdoc_include}}`/`{{#playground}}` outside a Rust block, raw HTML marked
  `language-rust`, an anchor no page includes, a block repeated elsewhere drifting from its anchor
  (`COPIES`: the plugin's map example and every Rust block of `sdk/query/README.md`, in `readme.rs`),
  and a `flusso_query` name used before its page shows its import (`unimported`: the first block of a
  page using a name shows its `use` line, later ones may rely on it; by name, plus `Sortable` for
  `.asc()`/`.desc()`). Not caught: an anchor where the compiler doesn't look (a string literal, a
  `#[cfg]`-off item). `change_class.py` runs the crate's tests on any `docs/src/query/**` change.
- `apps/cli/tests/agent_docs_paths.rs` asserts every repo path named in `plugin/**`,
  `.claude/commands/**` and `.claude/skills/**` exists — the moved-file guard for those pointer-heavy trees. Ordinary test,
  caught by the nextest step.
- **Env-var tests live in the adapters.** `libs/2-adapters/source-postgres/tests/config_env.rs`
  and `libs/2-adapters/sink-opensearch/tests/config_env.rs` mutate the override variables
  (`SOURCE_POSTGRES_CONNECTION_URL`, `<SINK>_OPENSEARCH_*`). nextest gives each test its own
  process; the Postgres one is a single sequential test and each OpenSearch test uses its own
  sink name, so plain `cargo test` is safe too. An intermittent failure there is an env race
  from a new test sharing a variable, not a regression.
- CI's required `clippy + tests` is a verdict job over parallel jobs (issue #444; `ci.yml`'s
  `plan`/`build`/`lint`/`tests`/`verdict`). `lint` runs, in order: `cargo fmt --all --check` → `cargo clippy --workspace` →
  `cargo check --workspace --all-targets --features flusso-source-postgres/bench,flusso-sink-opensearch/bench`
  (compiles benches + examples, which clippy and nextest skip — clippy omits `--all-targets`,
  nextest only builds test targets; the features unlock the three feature-gated in-process bench targets) →
  `.github/scripts/check-ahash-seed.py`
  (`cargo tree --offline`, for `flusso-cli` and `flusso-design`: `ahash` keeps `runtime-rng` beside `compile-time-rng`, issue #355) → `cargo test --doc` → `RUSTDOCFLAGS="-D warnings" cargo doc
  --workspace --no-deps --document-private-items` (broken/ambiguous/redundant intra-doc links fail
  the build); `doctests` runs `cargo test --doc` on the build job's `test` cache. `build` runs `cargo nextest archive --workspace` once, and `test-parts.py check` lists the run
  and each part (`--run-ignored all`) and fails on a test in no part or in two; then one `tests` job per part
  runs `cargo nextest run --archive-file … --profile ci --run-ignored all -E <part>` (extracted into the
  checkout, so `CARGO_BIN_EXE_*`/`CARGO_TARGET_TMPDIR` paths hold). The parts are
  `.github/scripts/test-parts.py`'s `PARTS`, their one home: the `opensearch` group over three by measured
  time (a new `opensearch`-group binary must be named in one, or `check` fails naming it), `boundary` alone,
  `rest` the complement (unit, `docker` group, the trybuild `ui` harnesses, `consumer_lints`); the group caps
  in `.config/nextest.toml` still hold per runner. `verdict` (named `clippy + tests`, `if: always()`) is green
  only when every job succeeded (a run with no crate affected may skip `lint`/`doctests`/`tests`) and the parts' JUnit artifacts
  (`nextest-junit-<part>`, uploaded with `overwrite`, so after "Re-run failed jobs" it reads each part's latest
  attempt; the archive is kept 7 days) sum to the build's listed count. Rust caches are saved from `main` only
  (`build`: `test`, `lint`: `lint`, `bench`'s `scenarios` + `in-process`: `bench`, fuzz, other-platforms,
  postgres-matrix; `rust-test-setup`'s `save-if` defaults to `main`); pull requests restore and never save (the
  10 GB quota). `.github/actions/pinned-rust` installs only the `rust-toolchain.toml` toolchain and removes
  every other (rust-cache keys on each installed toolchain). The `boundary` part restores
  `target/tests/flusso-boundary/cache` (its content-addressed results). Match these before assuming green. A `CLI on <os> (check)` job runs `cargo check -p
  flusso-cli -p flusso-design --locked` on `windows-latest` and `macos-latest`, the release targets beside Linux
  (`dist-workspace.toml`): a cross check from Linux can't build `ring`, and code that compiles only on
  Unix (`#[cfg(unix)]` the signal and `/proc` items) would otherwise fail only at a release tag. **Each job runs only when the part of the repo it
  checks changed** (issues #402, #518). `.github/scripts/change_class.py` is the one home of the table:
  it places every changed file (everything / a versions-only manifest / a crate by the longest member
  directory, a `NOTHING_RUST` file inside one excepted / `RUST_READS` / `NOTHING_RUST` / unplaced = everything), takes the affected crates as the
  placed ones plus every dependent (normal, dev, build), and decides each job (`JOBS`: crate rules
  `CRATE_JOBS`, path rules `PATH_JOBS`, a script of the job). Every gated job runs
  `.github/actions/change-class` first (the **base's** `change-class.sh` and `change_class.py`, never
  the change's own) and gates its steps on `run != 'false'`, so each reports green with why in its
  summary; a job skips only on an explicit `false`. The change is the whole change: a PR's merge
  commit against `HEAD^1` (its `HEAD^2` must be the PR head), a push to `main` against
  `github.event.before` (an ancestor, deepened if needed; else everything). `ci.yml` also runs on
  pushes to `release/**` and PRs into it; there the classifier runs everything (a push to, or a PR
  into, a branch other than the default), and `bench.yml`'s PR gate runs as on any PR. The bench
  history, Dependabot and the build caches stay `main`-only. Runs on `main` are never
  cancelled (`cancel-in-progress` only for pull requests), but a run that fails or is cancelled by hand
  still leaves its range unchecked: the next push's range starts at the previous tip whatever its run
  did. The base's-copy guarantee doesn't cover the action's bootstrap (`action.yml`'s `run:` block)
  or the workflows, which are the change's own; the bootstrap runs everything when the change touches
  it or the two scripts. `plan` passes the affected
  crates (`packages`) and the tests reading a changed file (`tests`) to `test-parts.py matrix|check
  --packages … --tests …`, which scopes every part and drops a part holding none of them; `build`
  archives only `archive`'s packages; `lint`/`doctests` need an affected crate (`crates`); jobs that
  build no tests (`other-platforms`, `fuzz`, `scenarios`) follow non-dev dependencies only; a crate's
  `CHANGELOG.md` affects nothing; `build`
  always runs `check-release-trains.py` (with `--branch`: the pushed branch or the PR's base, and
  `--release-lines` from `git ls-remote`) and, when a `Cargo.toml`/`Cargo.lock` changed,
  `cargo metadata --locked`. `test_change_class.py` fails on an unplaced tracked file and on a Rust
  string literal naming a tracked file outside its crate that `RUST_READS` doesn't cover nor
  `NOT_READS` explain, and on a config file in a crate quoting a `../` path the rule doesn't reach
  (anything else, as the derive's `flusso.toml` discovery, is listed by hand). Exception:
  `release.yml`'s PR `plan` keeps a `paths:` filter. Manual: `docs/src/contribute/testing.md`
  ("Which jobs run").
  A `docs` job builds the mdBook (`mdbook build docs`), link-checks it (`lychee --offline
  --include-fragments --root-dir docs/book 'docs/book/**/*.html'`), and runs
  `.github/scripts/check-manual-links.sh`. An `alerts` job (not a required check) runs
  `.github/scripts/check-alerts.sh`: promtool and helm from their Docker images over
  `dev/prometheus/` (config as compose mounts it, the rule tests in `dev/prometheus/tests/`) and the
  chart's `PrometheusRule`. A separate `fuzz` job runs a 60-second
  `pgoutput_decode` smoke fuzz on nightly (see below); a separate workflow, `postgres-matrix.yml`
  (issue #348, **not** a required check), runs `-E 'rdeps(flusso-test-postgres)'` under the `ci`
  profile once per tested major other than the default (`TESTED_TAGS` in `dev/test-postgres`, their
  one home; `cargo run -q -p flusso-test-postgres -- matrix` prints the legs), nightly and on
  `workflow_dispatch` only, no `pull_request` trigger: for a PR, `gh workflow run
  postgres-matrix.yml --ref <branch>` (its checks attach to the head commit's checks page and the
  Actions tab, not to the PR's checks list); it shares its setup with
  `clippy + tests` through `.github/actions/rust-test-setup`, and a failing nightly maintains one issue
  via `.github/scripts/postgres-matrix.py` (unit-tested in the `scripts` job); the `query.rs` proptests need no special
  handling — they're ordinary tests caught by the test parts. A `scripts` job runs the stdlib unit
  tests under `.github/scripts` (`python3 -m unittest discover -s .github/scripts -p 'test_*.py'`).
  Outside `ci.yml`, `audit.yml`'s
  `advisories (cargo deny)` job runs `cargo deny check advisories --all-features` weekly and on
  changes to a `Cargo.toml`/`Cargo.lock` — advisory only, never a required check — and
  `.github/dependabot.yml` opens grouped weekly `chore(deps)` PRs (cargo, npm, actions; skips
  flusso's own crates, `rust-toolchain.toml`, ESLint 10). A bot npm bump fails the dist-drift guard
  until the SPA is rebuilt and committed on its branch (`docs/src/contribute/dependencies.md`).
- **The designer (`apps/design`) has two test layers.** (1) A property/"fuzz" round-trip
  (`apps/design/tests/roundtrip.rs`, proptest): random valid `IndexSchema`s →
  `codegen → parse → convert` identity — an ordinary test, caught by the nextest step (plus the
  `api.rs` integration test). (2) A
  `designer-frontend` CI job, run at the repo root over the **npm workspace** (root `package.json`
  + `package-lock.json`: every `packages/*` and every `apps/*/frontend`, picked up by glob in the
  workspaces, the lint/format scripts, the ESLint `files` and the Prettier override; every step covers them;
  a new `apps/*/frontend`'s own CI job, and its `PATH_JOBS`/`NOTHING_RUST` entries in
  `.github/scripts/change_class.py`, are added by hand): `npm ci`,
  a **Prettier** format check (`npm run format:check`, root `.prettierrc.json` scoped to the workspace:
  printWidth 120 / double quotes / semicolons / trailing-all; `just design-fmt [check]`;
  `eslint-config-prettier` is appended last so ESLint owns no formatting rules), **ESLint**
  (`npm run lint`, one root `eslint.config.js`, flat config, **type-aware** —
  typescript-eslint recommended+stylistic *type-checked* sets, plus react / react-hooks / jsx-a11y /
  react-refresh, all as errors; CI runs it `--max-warnings 0`; `just design-lint [fix]`. Pinned to
  ESLint 9 because eslint-plugin-react/jsx-a11y don't support 10 yet; the canvas's pointer-driven
  rows scope off the jsx-a11y interaction rules), an **i18n completeness check** (`npm run check:i18n`
  → each workspace's, over `packages/ui/scripts/check-i18n.mjs`'s `checkI18n`: every `t("…")` key the
  designer uses exists in the `en` base catalog and every locale defines the same key set — so a
  feature can't ship UI without its translations; `packages/ui` ships no catalog, so it may use no
  key), `npm test` (`node --test scripts/*.test.mjs`: pure `src/model/` functions, run with
  Node's type stripping, e.g. `model/recovery.ts`, the recovery notice's wording), `npm run typecheck`
  (each workspace against its own tsconfig, so an atom no app imports is still checked), then `npm run build` + a `git diff` guard that the committed
  `apps/design/dist/` matches a fresh Vite build (the embedded SPA must not drift). There is **no**
  browser e2e — the UI is validated by dogfooding; the `designer-frontend` build/lint guards plus the
  Rust round-trip are the automated net.
- **A designer save is crash-safe, and a rollback settles each file once** (`apps/design/src/commit/`;
  its module docs hold the table of what a kill leaves and what the next start does). A rollback
  writes its per-file decisions into the save's record (state folder) before changing a file, takes
  each step as one rename (a backup over its file; a created file to its temp name), flushes the
  project folders it changed, then writes that step's mark in the record (every project change is
  flushed before any record write: a power cut never keeps a mark without its rename), and marks the
  record `settled` before deleting the save's own files, so a kill then a user edit never re-settles a
  file (issue #302). Completion is recorded, never read off the disk: an unmarked step is decided
  again from what the disk holds, as a fresh rollback would, so a deleted backup blocks instead of
  reading as "restored" (review of #305), except that the plan records each step's file `(dev, ino)`
  (`state::FileId`, Unix only) and that file at the step's destination proves the rename ran: the
  step is marked done and what the user put at the name it left is kept and named. Guards: the commit
  kill matrices (`a_save_killed_after_any_step_*`, `a_recovery_killed_after_any_step_*`,
  `a_file_recovery_settled_keeps_what_the_user_wrote_since`, `a_rollback_resumed_twice_keeps_what_it_decided`,
  `a_save_file_gone_after_the_plan_never_reads_as_a_step_done`, each asserting the promise: unblocked
  means every untouched file holds its pre-save bytes or is told kept),
  `every_change_is_flushed_before_the_record_says_it_happened` (call order through the `Disk` seam's
  test log), `a_file_made_again_after_its_removal_ran_is_kept_and_named` /
  `a_file_given_the_saves_text_after_its_restore_ran_is_kept_and_named`,
  `a_save_an_older_designer_left_recovers` (fixtures in `commit/fixtures/`, written by `056b4292`), and
  `api`'s `every_kill_during_recovery_still_tells_the_save_once` / `a_file_recovery_settled_is_never_settled_again`
  / `a_file_in_the_way_of_a_removal_is_its_own_problem`.
- **The designer frontend is Tailwind v4 + shadcn/Radix, atomic-design, on the shared UI package.**
  `packages/ui` (`@flusso/ui`, private, consumed as TypeScript source, no build) is what every flusso
  web app shares and holds nothing designer-specific: the shadcn atoms
  (`@flusso/ui/components/<atom>`: `button`/`input`/`select`/`checkbox`/`dialog`/`tooltip`/`popover`/
  `command`/…, shadcn's `components.json` lives there), `cn` (`@flusso/ui/cn`), `randomId` (`@flusso/ui/id`) and `copyText`
  (`@flusso/ui/clipboard`), which work over plain HTTP off loopback, where a browser has no
  `crypto.randomUUID` and no `navigator.clipboard` (ESLint's `no-restricted-properties` refuses both
  by name), the `t()` translator
  (`@flusso/ui/i18n`: `I18nProvider` takes the app's languages + catalogs, a missing key falls back
  to the base catalog; `useT`), the theme switch (`@flusso/ui/theme`: `storedTheme`/`applyTheme`,
  dark unless `html[data-theme=light]`), and `@flusso/ui/theme.css`: the flusso palette, shadcn's
  tokens mapped onto it via `@theme inline` (so `--primary` = brand
  emerald, `--accent` = the panel-3 hover surface — the flusso `--accent`/`--border`/`--muted` vars
  are never shadowed), the `dark:` variant bound to `html[data-theme=dark]`, the shared tokens
  (`accent2`/`slate`/`warn`, `text-2xs`/`text-3xs`, `tracking-caps`), app-wide basics (scrollbars,
  selection, reduced motion, `body`), and an `@source` so Tailwind scans the atoms. The designer keeps
  its catalogs (`src/locales/`), its `i18n.tsx` (the provider over them), its molecules and its
  stylesheet. Molecules like
  `Hint`, `Field`, `Block`/`Bridge`/`Drawer`, the `Select`/`Combobox` pickers (the `Combobox` is a
  searchable Popover+cmdk list with optional free entry, used where a column is chosen) — all in
  `widgets.tsx` — compose them. The designer has **one** stylesheet,
  `src/index.css` (the Tailwind entry) — no `styles.css`. It imports `@flusso/ui/theme.css`, adds the
  designer's own palette (`string`/`kind-*`/`diff-*` tokens, the type and kind hues), and holds the
  bespoke component + React Flow `--xy-*` theming under `@layer components` (utilities still win). **React Flow's own `style.css` is `@import`ed into a
  dedicated `reactflow` layer** (ordered `theme, base, reactflow, components, utilities`) from
  `index.css` — *not* JS-imported in `Canvas.tsx`, because a JS import is unlayered and would beat
  the `@layer components` overrides (e.g. the connection-handle dots would fall back to RF's gray
  border-centred defaults). Keep new UI on shadcn atoms + Tailwind utilities, in
  **rem not px**, and **custom values — especially colours — as `@theme` tokens, never arbitrary
  `[var(--x)]`/`[0.6875rem]`** (`text-string`, not `text-[var(--string)]`).
  **The palette is three layers (issue #589), and components name only the middle one.** Scales
  (`--<hue>-<step>`, 50–950, in `oklch()`: Tailwind v3's plus `neutral` and `gold`) are primitives,
  named only where a token is defined; semantic tokens (`--bg`, `--panel`, `--row-hover`,
  `--accent-surface`, `--danger-border`, `--k-root-surface`, `--t-number-border`, …), one scale step
  per theme, are the only colours a component, a stylesheet rule or inline style names; the
  `--color-*` Tailwind colours sit over them (Tailwind's own colours are off, `--color-*: initial`, so
  `bg-red-500` doesn't build). **No colour is made by transparency**: no `/<n>` on a colour utility, no
  `rgba()`/`hsla()`/`color-mix()`/alpha colour, no `opacity` to tint text or an icon (a whole element
  faded for a state, disabled or stale, is not a colour, and says so on its line with a
  `colours: state fade` comment, or the check fails); a tint is its own step, a fade runs between
  two solid tokens. The see-through exceptions are `--overlay` and `--shadow-*`, defined in `theme.css`
  only. Every `var(--x)` a colour reads must be defined by some stylesheet (React Flow's included),
  with no hex fallback. Guards: `packages/ui/scripts/check-colours.mjs` (+ its test, which also runs it over every
  app), `palette.test.mjs` (every step converts to its hex; every colour keeps its value but the ones
  #589 moved), and each app's `scripts/palette.test.mjs`; `npm test` in `packages/ui` runs in both
  frontend CI jobs.
  Every name box (index, sink, field, canvas title) goes through `components/nameDraft.ts`'s
  `useNameDraft`: the typed name is a draft in the UI store with its own `settle`/`drop` (Save
  settles, Undo/Redo/Reset drop; their buttons `keepFocus`), applied through the store's
  `renameField`/`renameIndex`/`renameSink`, which take an identity (uid, row id, sink id) and read
  the current state (`model/renames.ts`), never a closure's snapshot. **A blur inside a pointer
  press applies the name when the press ends**, after the click's handlers ran (`model/press.ts`:
  the pure reducer and `createPressTracker` on injectable timers, both under `npm test` in
  `scripts/press.test.mjs`, as `model/renameChips.ts` is in `scripts/renameChips.test.mjs`; the
  document-level capture listeners that feed it live in `nameDraft.ts`), so
  nothing re-renders mid-press and no click is lost to a moved or re-created control; Tab, Enter,
  unmount and Save apply at once, and a control acting on the renamed thing calls
  `settleNameDraft()` first (Save, duplicate, remove, Code mode). Lists are keyed by identity,
  never by a name a box can change (sidebar `e.id`, sink cards and per-sink sections
  `sinkIds[name]`, the Inspector by index row id + uid). Layout still never moves when a name
  applies (reasons float and take no pointer events, `model/renameChips.ts` keeps chips in place,
  a node header is one non-wrapping line); closing the palette hands the focus back through the
  draft's `refocus`. No test runs a browser, so a change here needs a by-hand check that each
  control near a pending name still takes its click; the canvas keeps React Flow's
  `measured`/`selected` across a re-projection, or every node is hidden until re-measured (issue #284).
- **The dashboard frontend (`apps/dashboard/frontend`) follows the designer's frontend rules** (Tailwind
  v4 + the `@flusso/ui` atoms, rem not px, custom values as `@theme` tokens, semantic colour tokens
  only and no colour by transparency, a row hovering with `row-hover`, `t()` in every locale) and
  has its own CI job, `dashboard SPA (lint + tests + build)` (`dashboard-frontend` in `ci.yml`,
  `dashboard` in `change_class.py`): Prettier and ESLint `--max-warnings 0` over the app, `check:i18n`,
  `npm test` (`node --test scripts/*.test.mjs` over `src/model/`: health, the rolling window, rates,
  LSNs, problems; plus `packages/ui`'s palette tests and colour check), `typecheck` and `build`. **Its build output, `apps/dashboard/dist/`, is never
  committed** (`.gitignore`; the server reads it from disk, so the crate needs no Node), so the job has
  no drift step. `just dashboard` builds it and serves it against the dev stack
  (`apps/dashboard/dashboard.example.toml`). How the server sends the page's files (compression, caching,
  the `/assets/*` `404`) is owned by `docs/src/reference/dashboard.md` ("The page's files"; code in
  `proxy.rs`'s `page`, guards in `apps/dashboard/tests/proxy.rs`); the one chunk is past Vite's 500 kB default, so
  `vite.config.ts` raises `chunkSizeWarningLimit` to 600 kB (no code splitting: one view, loaded once).
- **The toolchain is pinned in `rust-toolchain.toml`** (CI's `dtolnay/rust-toolchain@stable`
  installs stable, but rustup honors the pin and switches to it). This exists because
  `flusso-query-derive`'s trybuild UI tests (`sdk/query-derive/tests/ui/*.stderr`) compare
  against exact compiler diagnostics, whose wording drifts between releases — a floating
  `stable` breaks them on every rustc bump. To upgrade: bump the channel, then re-bless with
  `TRYBUILD=overwrite cargo test -p flusso-query-derive`.

### Running the dev stack

```sh
docker compose up -d                       # Postgres + OpenSearch + Dashboards + Prometheus + Grafana
cargo run -- check --config dev/flusso.toml   # validate config/schemas against the DB
cargo run -- run   --config dev/flusso.toml --public-address 127.0.0.1:9464   # backfill + follow; serve metrics/status
```

The compose stack adds **Prometheus** (`:9090`) and **Grafana** (`:3000`, anonymous admin,
pre-provisioned with a flusso dashboard). Prometheus scrapes flusso's `/metrics` on the
*host* via `host.docker.internal:9464`, so run `flusso run` with `--public-address 127.0.0.1:9464`.
Prometheus config and Grafana provisioning live under `dev/prometheus/` and `dev/grafana/`.

The `Dockerfile` is a **registry-ready, config-less** image (its default `runtime` target
bakes no config and no secrets; you mount a `flusso.toml`/`flusso.lock` and pass `--config`,
or bake a lock into a child image). `runtime` is the **last stage**, so a bare
`docker build .` builds it: the image's contents are the `flusso` stage and `runtime` is
`FROM flusso` with nothing added, so stages after it (demo, dashboard, design) can't become the default.
It also defines a `demo` target that extends that `flusso` stage with the repo's dev config compiled into `/app/flusso.lock` — that target is what the
demo compose builds. A **`dashboard` target** is the dashboard image (`alias2k/flusso-dashboard`):
a Node stage runs `npm ci` over the root workspace and builds `apps/dashboard/frontend`, a Rust
stage builds `-p flusso-dashboard` on the same cooked dependency layer (`cooked`), and a distroless
`cc-debian13:nonroot` runtime holds the binary plus `/app/dist`, its config mounted at
`/config/dashboard.toml`, or none and one instance from variables (issue #592) (`FLUSSO_DASHBOARD_LISTEN=0.0.0.0:8080`/`_ASSETS=/app/dist` set in the image,
so a file's `listen`/`assets` are overridden). `docker.yml` pushes it beside `flusso` on the same
`flusso-cli-v*` tags (docker-image.yml's `target`/`image` inputs; the digest artifacts and gha cache
scope are per target), and `prerelease.yml` beside flusso's under the `nightly`/`X.Y-rc` tags (its
`publish` waits for flusso's image only); the dashboard is in no release group, so it rides the cli
train: its chart's `appVersion` (the image tag it runs) is `flusso-cli`'s version, moved by
`release_groups.set_version` with the cli (the bump, the cut) and held there by the version rules
(`problems`; guard `test_dashboard_chart_version.py`). Its image's OCI title and description are its
own (docker-image.yml's `labels` input; flusso's image passes none). Its logs
carry no ANSI codes unless stderr is a terminal and `NO_COLOR` is unset. The base
compose has a `dashboard` service behind the `dashboard` profile (`docker compose --profile dashboard
up -d --build dashboard`, `:8081`, `dev/dashboard/dashboard.toml`, the host flusso via
`host.docker.internal` like Prometheus); `just dashboard` stays the host workflow on `:8080`.
A **`design` target** is the designer's image (`alias2k/flusso-design`, issue #602), pushed by the same
two workflows under the same tags: `-p flusso-design` on the cooked layer, distroless, no Node stage
(`apps/design/dist` is committed and embedded). It edits the folder mounted at `/config`, listens on
`0.0.0.0:7700` so it needs `FLUSSO_DESIGN_PASSWORD`, and keeps its save records in `/state`
(`XDG_STATE_HOME`, mode 1777, a volume in compose, so it also runs as `--user "$(id -u):$(id -g)"`). The base compose's
`design` service (profile `design`, `127.0.0.1:7701`, admin / `flusso`) edits `dev/`; `just design`
stays the host workflow on `:7700`.

For a **self-contained demo** that runs flusso *in* the cluster too (no host toolchain),
layer the demo override on the base the Docker way:
`docker compose -f docker-compose.yml -f docker-compose.demo.yml up --build`. The override
(`docker-compose.demo.yml`) just *adds* a `flusso` service built from the `Dockerfile`'s
`demo` target (release binary + a baked `flusso.lock`), pointed at the in-network services via
`SOURCE_POSTGRES_CONNECTION_URL` / `PRIMARY_OPENSEARCH_URL`. It publishes `9464`, so the base Prometheus scrapes
it via the same `host.docker.internal:9464` it uses for a host-run flusso — one config, both
modes. Same project as the base, so it shares its volumes; don't run a host `cargo run` flusso
and the container at once (same replication slot).

**The release profile is built for speed** (issue #660): `[profile.release]` is `opt-level = 3`, thin LTO, one
codegen unit, `panic = "abort"`, stripped; `[profile.dist]` (the release binaries), the Docker images, the
scenario benches' `flusso` child and, through cargo's `bench` profile, every Criterion bench inherit it. The
`flusso` binary allocates with mimalloc (`flusso-cli`'s default-on `mimalloc` feature, a `#[global_allocator]`
in `apps/cli/src/main.rs`; the 0.1 crate line, which compiles C with `cc`, as `aws-lc-sys` and `ring` already
do on every release target); `flusso-design` and `flusso-dashboard` keep the system allocator. Peak RSS is the
allocator's to move: `bench.yml`'s budget check caps it at 224 MiB (`--max-peak-rss-mib`).

`default-members = ["apps/cli"]`, so bare `cargo run` is the `flusso` binary. CLI
subcommands: `build` (compile config+schemas → portable `flusso.lock`, no DB, no secrets
baked in), `check` (validate only; `--offline` skips the DB; a passing section is one line, a
failing one prints in full with its SQL, then warnings, errors last (a capture gap `run` won't close
among them), and a summary line, whose verdict is the exit code (`Report::failure`); `--color
auto|always|never`; `--format json` is the same report, one `Report` value rendered twice, with no
config or mapping; it compares the `--lock` with what the config compiles to, byte for byte as `run`
does before rewriting it (`lock.rs`'s `LockState`, offline too): current is one line, missing a
note, the same config in other bytes (CRLF, formatting: `same_config`) a note, since `run --locked`
runs it, stale (`lock_stale`, naming the indexes or settings that differ) or unreadable
(`lock_unreadable`: the line and column and what was expected, never the text there nor a value the
parser quotes, which `config::from_bytes`'s `CompileError::Decode` holds for `run --locked` too) an error, each advice naming the `--out` /
`--lock` that writes the path compared; with no config it checks the lock, and says there was
nothing to compare; `check --fix` (a flag with **no** `FLUSSO_FIX`, so an inherited variable never
rewrites a lock; guard `fix_is_a_flag_only_with_no_environment_variable`) rewrites a lock the config
can repair through `config::write` (temp file beside it, renamed; in place where none can be made, as
`build`) after the config validated, reported `rewritten` with the state it found, and fixes nothing
else; a plain `check` never writes (`check_report.rs`'s `a_plain_check_never_writes_the_lock`); `plan_config`, in `lock.rs`, decides for `run` and `check` alike), `show config|mapping [index]` (the deployment,
secrets redacted, or the typed mapping; no DB; reads `--config` or the `--lock`; `--format json`;
`commands/show.rs`, reusing `print::config`/`print::resolved`; `show mapping` ends with what each
mapping costs to index per OpenSearch sink, issue #669: `sink_opensearch::mapping_cost`
(`mapping/cost.rs`) counts the indexed fields, subfields included, per `nested` level and by kind off
the properties `mapping.rs` renders, never from a second copy of the subfield rules, and what
`subfields: false` would drop by rendering the field again without them, only for a field that takes
the key (`kernel::Field::takes_subfields` / `FlussoType::takes_subfields`, the one rule the YAML
conversion refuses by too: `text`/`keyword`/`uuid` columns and scripts, never an enum, identifier,
custom type, constant or aggregate); the schema's fields are walked beside the resolved ones, paired
by position among the emitted ones, which also tells a join (takes `indexed: false`) from a group;
of fields sharing a name only the last, the one rendered, counts; one index named prints the
breakdown (`print::cost`), every index an overview, largest first (`print::cost_overview`), JSON a
`cost` per sink on each entry; counts only, no timings or advice; guards `mapping::cost::tests`'
`the_count_is_the_fields_of_the_rendered_mapping` and `each_map_is_counted_as_its_rendered_template`
(a YAML schema of every kind, namesakes included, against `build_index_body`),
`a_field_that_cannot_take_subfields_false_has_nothing_to_drop`,
`show::tests`' `show_mapping_*cost*`), `run`
(cargo-style: when a `flusso.toml` is present — the default path, or `--config` — it
recompiles and **rewrites the `flusso.lock`** (skipped when byte-identical) then runs that,
so the committed lock stays current; with no config it loads the existing `--lock`;
`--locked` runs the lock as-is with no recompile; a lock-write failure is fatal;
`--skip-backfill` resumes live only; `--strict` refuses to start on any error `check` reports — see
`resolve_config`/`plan_config` in `apps/cli/src/commands/run.rs`), `schema` (print an embedded
editor-assist JSON Schema: `schema config` or `schema index`; no DB), `script run` (build one
document — `--id`, the first row, or `--input` JSON with no DB — run its index's scripts, print input,
prints, and output or the failure with a caret; `--watch` re-runs on file changes). See `dev/README.md` for the walk-through. **Every flag also reads a
`FLUSSO_*` env var** (clap's `env` feature, except `--backoff-*`, whose `FLUSSO_BACKOFF_*` `run`
reads itself so a refusal names each value's origin, and `reattach --sink`, read from the command
line only since a reattach accepts lost changes on exactly the lane named; the flag wins when both
are set) — e.g.
`FLUSSO_CONFIG`, `FLUSSO_SLOT`, `FLUSSO_PUBLIC_ADDRESS` — so the binary configures cleanly from
the environment (Helm/compose). This is separate from the config's own reserved env vars
(`SOURCE_POSTGRES_CONNECTION_URL`, `<SINK>_OPENSEARCH_URL`: one `<ENTRY>_<TYPE>_<KEY>` rule) and
`{ env = "VAR" }` secret refs.

A **Helm chart** lives at `deploy/helm/flusso/` — a single-instance Deployment (one
replication slot → `replicas: 1`, enforced; `Recreate` strategy), config via ConfigMap
(`config.flussoToml` + `config.schemas`, `--config`-mounted) and secrets via `envFrom`,
plus a Service, optional Prometheus-Operator `ServiceMonitor`, and probes on the HTTP
surface. Postgres/OpenSearch are external, not deployed by the chart. See its `README.md`.
The private surface listens on `127.0.0.1` in the pod unless `http.privateInCluster` (then
`0.0.0.0` and a container port `private`); `service.private.enabled` adds a second Service,
`<fullname>-private` on `service.private.port` (9465), refused by the chart without
`http.privateInCluster`; both default off. `http.privateInCluster` is refused until the chart sees an
admin password other than `flusso`, judging the first place flusso reads it: `--admin-password` in
`run.extraArgs`, else `env.FLUSSO_ADMIN_PASSWORD` (Kubernetes takes `env` over `envFrom`), else
`secrets.data.FLUSSO_ADMIN_PASSWORD` when the chart creates the Secret (judged even beside an `envFrom`
that might replace it), else `secrets.existingSecret` or an `envFrom` source, trusted unseen. Both charts' pods run under the
`RuntimeDefault` seccomp profile.
The dashboard has its own chart, `deploy/helm/flusso-dashboard/` (one dashboard watches several
flussos): Deployment + Service + a ConfigMap rendering `dashboard.toml` from `config.instances`
(or `config.existingConfigMap`, refused beside `config.create`; every instance field must be YAML text, a bool or number refused with "quote it", and is rendered as a TOML string), an optional Ingress, an optional CA Secret mounted for `ca_file`
(`caFile.existingSecret`), probes on `GET /healthz`; its default instance's `privateUrl` is
`http://flusso-private:9465`, the flusso chart's private Service for a release named `flusso`. CI's `alert rules + chart` job
(`check-alerts.sh`) lints both charts.

## Workspace lints are strict — they fail the build

`Cargo.toml [workspace.lints]` denies (not warns) a large set. Code that trips these
**will not compile**:

- `unwrap_used`, `expect_used` — no `.unwrap()`/`.expect()` outside test code. Return
  `Result`. Test modules opt out with `#![allow(clippy::unwrap_used)]` / `#[allow(...)]`.
- `print_stdout`, `print_stderr` — use `tracing`, never `println!`/`eprintln!`.
- `indexing_slicing` — no `slice[i]`; use `.get(i)`, iterators, etc.
- `warnings = "deny"`, `unsafe_code`, `missing_debug_implementations` (every public type
  must derive `Debug`), `unused_*`, `unreachable_*`.

Why `clippy` runs **without** `--all-targets`: test targets use `.unwrap()`, which the
deny rules would reject. A test crate that needs a normally-denied dependency only at test
time uses `#![cfg_attr(test, allow(unused_crate_dependencies))]` (see `libs/2-engine`).

## Architecture

### Crate layering

Crates live under `libs/`, `apps/`, and `sdk/`; the **numeric prefix is the dependency layer** —
a crate only depends on lower-numbered ones (`0-kernel` → `1-{ports/*, config}` →
`2-{adapters/*, engine, script}` → `3-{adapters, daemon}` → `apps`, `sdk`). The five seams are named in `CONTEXT.md`:
**kernel** (the shared vocabulary), **ports** (source, stream, sink: the contracts the engine
drives), **adapters** (one implementation of one port for one technology, at
`libs/2-adapters/<port>-<technology>`), **engine** (the generic loop), **daemon** (the
supervisor that assembles a deployment). Keep this acyclic when adding crates; `libs/README.md`
is the crate table. `apps/dashboard` (`flusso-dashboard`, unpublished) is an app that depends on no
flusso crate: it talks to flusso only over HTTP.

Layer 0 also holds `stop_signals` (`libs/0-stop-signals`, depends on nothing of flusso): the signals
`flusso run` and `flusso-design` stop on, and which repeat of one forces the exit.

Layer 0 is the `kernel` (`libs/0-kernel`, plus its proc-macro `libs/0-kernel/derive`): the
**cross-cutting vocabulary** every layer trades in — `GenericValue`, the newtypes, `IndexMapping`,
`IndexSchema`, `Field`/`Filter`, `FailurePolicy`, `Secret`, the `Options` tree, `PortEntry`, and
the `AdapterConfig` trait. It names no adapter and no file format. Everything that turns config
*files* into that vocabulary lives a layer up in the `config` crate (`libs/1-config`): the two
file *parsers* as modules (`toml`, `yaml`), the **assembled `Config`** (source/stream/sinks as
`PortEntry`s + `Index`), the conversion, the loader, and the lock. **Adapters own their
configuration** (ADR 0001): each adapter crate declares its config struct with
`#[derive(AdapterConfig)]` (`source_postgres::PostgresConfig`, `stream_channel::ChannelConfig`,
`sink_opensearch::OpensearchConfig`, `sink_stdout::StdoutConfig`), and the registry
(`libs/3-adapters`, the `flusso-adapters` crate, extern `adapters`, shared by `flusso` and
`flusso-design`) is the one place that maps a `type` to it. So the config crate
never names an adapter, an adapter can never reach the assembled `Config` (it depends only on
the kernel and its port), and adding an adapter is its crate + one registry entry + the build
arm in `apps/cli/src/backends.rs`. See "Config layer" below.

### The pipeline (`libs/2-engine/src/ingest.rs` + `sink_engine.rs`)

```text
                 ┌─ lanes (users,primary) (orders,primary) ─▶ SinkEngine(primary) ─▶ write ×writes ─▶ ack ─┐
ChangeCapture ─▶ IngestEngine ─┤                                                                          ├─▶ Progress ─▶ confirm
  resolve · build once · publish└─ lanes (users,audit)   (orders,audit)   ─▶ SinkEngine(audit)   ─▶ write ×writes ─▶ ack ─┘
                 ◀─ request lane ─ Backfill { index, sink } ─────────────────────
```

Two generic engines, backend-neutral (ADR 0002/0003, issue #130). The **ingest engine**
(`IngestEngine`) owns the source side: capture → batch → resolve → dedup → `build_many` once →
publish one `LaneItem::Batch` of kernel `Envelope`s per index to that index's lane of every sink; it also drains the
**request lane** and serves `Request::Backfill { index, sink }` as snapshots. One **sink
engine** per sink (`SinkEngine`), reading all its sink's lanes: `stage` (ensure indexes, retire stale seeds, request its
backfill) then recv → `write` (up to `writes` at once) → ack. Everything they drive — `ChangeCapture`,
`DocumentBuilder`, `Stream` (lanes + request lane), `Sink` — is a **trait object**; the engine's
`Progress` (`libs/2-engine/src/progress.rs`, one per deployment, shared by both engines and the fence)
is the one concrete piece.
`FanOutSink` is gone; sinks are independent. Key invariants to preserve when editing the engines:

- **One reader, one dispatcher, a builder per index (ADR 0012 stage 8a slices 6a, 6b-1b and 6b-1c;
  rules R1–R10 in the stage note's §3.8, I1–I13 in §3.9).** The ingest engine's run polls a **reader**
  (`ingest/reader.rs`, `reading`), the **dispatcher** (`ingest/dispatcher.rs`, the run's result) and a
  **builder** per index with lanes (`ingest/builder.rs`, each with its own `Builds`, `Runs`, lanes,
  inbox and signals) as futures of its own task (`ingest/together.rs`, `together`
  for N; review round 3 of 6a: a spawned reader cost a scheduler hop per hand-over and per grant, +22%
  at one change per batch): one `AtomicU64`, bit 0 the "being polled" mark, bit 1 the stop's watch,
  bits 2–63 one group per future (`i mod 62`: futures past 62 share a group and may be polled unwoken);
  a wake during the poll only raises its group's flag and the poll goes on; a pass takes every raised
  running flag with one `fetch_and` and polls those futures from a start that rotates every poll, so
  none takes tokio's whole budget; a poll makes at most 64 future polls (`MAX_POLLS`, the watch
  included; a spent tokio budget ends a poll by itself), and a poll cut mid-pass raises the groups it
  took and didn't poll again (one `fetch_or`); a wake is a `fetch_or`, a pass ends with a
  `compare_exchange` (loom-modelled: three wakers, two sharing a group, and the cut); an ended future
  is masked on its own, not its group; the stop is watched once per run and its end wakes the reader
  and the dispatcher (the reader reads the flag and registers nothing for it). **The dispatcher**
  forwards every request ready on the request lane to the builder's inbox, never waiting on it, from
  one long-lived future (`feed`, which keeps the lane's `recv` across polls: a wake for a registration
  or the tick allocates nothing and takes no lock), and stops forwarding once the builder is gone (`forward`: a send to a dropped inbox releases the
  delivery, which would be received again at once); confirms once per poll after a registration,
  inside the arm's poll, which stays pending (`Progress::poll_registered`, a flag and an `AtomicWaker` beside the fence's listener, raised
  wherever the listener fires: a run routed, a build's lanes, a release) and always on the 1 s tick,
  which also raises the builder's tick (its budget backstop grant); raises the builder once at the
  stop; signals the end only while the builder reported itself idle (the reader ended with its stream,
  no snapshot, no coalescing set, inbox empty), received everything forwarded and the request lane is
  empty, and forwards nothing after; and finishes the run from the builder's one-shot result:
  `drain_lanes` + `close_live` at a stop, a last confirmation at the stream's end, or its error. **The
  builder** is 6a's loop without those: it gathers requests on a deadline (`max_delay` from the first;
  started once every sink with a lane of its index asked and the inbox is empty), granting live batches
  meanwhile; at the stop it drops its snapshot and coalescing set (served again on the next start),
  waits for its slice channel to close (the reader's end, R7) and settles. **Per index (6b-1c)**: the
  reader hands each builder the changes that touched its index (`Run` slices with each change's read
  number; with one builder it hands it every change, so one index keeps 6b-1b's grants and gate
  path, its batches changed only where the document cap splits a change); each builder cuts R3's
  batches over its own queue, and one index's build takes at most `max_changes` documents (O2:
  `Progress::take_through_at_most`; a grant counts and reserves at most that many, and checks whether a waiting document through its
  candidate is building or held from the builds' side (`Pending::any_held` over the building ids and
  `Builds::held_by_backfill`), so a grant check costs work bounded by `builds × max_changes`, not by
  what waits: guard `a_grant_check_beside_running_builds_looks_at_no_more_than_builds_and_one_batch`; what a capped take
  leaves keeps the candidate, full while `max_changes` or more are left, so its parts build at once up
  to `builds`, F2: `full_leftover`); builders share one gate (`Builds::with_gate`) and, with two or
  more, a batch a pass didn't grant keeps a waiter in its kind's line (G9′, `Builds::ask_in_lines`,
  `Waiter::set_parts`: a growth keeps the refusal, a shrink clears it), the budget decided by the gate
  (G5) so a refused batch keeps its place and younger builders reserve behind it (G6), woken by any
  change of the gate past the generation it asked at (`Gate::changed_since`), and left when no batch
  or slot is ready, before an await outside the loop that pends (a publish or `walk_marks`, each polled
  once first), and on every way out of the builder (`LeavesLines`, a drop guard); a build drops its
  permit as its task ends, so a builder blocked publishing holds none; in `settle` the waits on a
  build or a budget release also end on the builder's turn, and a pass that asks for nothing leaves
  the lines; one builder keeps G9's pass and
  never joins a line (`one_index_never_waits_in_a_gate_line`). A builder held by the budget or by a
  publish blocked on a full lane **folds** (only with two or more): its queued slices are dropped
  (`Runs::clear`), the reader hands it nothing, and it takes its backlog oldest first in takes of at
  most `max_changes` (each waking the reader, `Lead::wake`) until nothing waits on its index. **Walks run at once** (6b-3: each
  builder walks its own index as soon as its requests are gathered; 6b-1c's walk token is gone); `Idle` with several builders is one clock (`IdleClock`: reported
  only while every builder is idle). The reader
  owns the live stream and the resolver, reads a run as `main`'s `drain_ready` did (cut at
  `max_changes`, `max_delay`, would-block, the stop), resolves it, **marks** its documents
  (`Progress::mark_reads`, each id with its read number), **counts** it (`Progress::read_changes`), raises
  **`routed`** to the run's last position (`Progress::routed`: a lane with nothing outstanding answers
  `Through(max(newest, routed))`, so a quiet index pins neither confirmation nor a fence; unset by
  `forget_all`; ADR 0012 stage 8a §3.9 D1), then **hands it over** (`Run`, unbounded
  channel, each change with the instant it was read), in that order. The builder owns everything else: it cuts the live batch from the queued changes as `main` cut one
  (`ingest/live.rs`'s `Runs::candidate`: every change read before `max(the first one's read, the last
  live grant) + max_delay`, up to `max_changes`, cut inside a run where needed; full at `max_changes`;
  no deadline in `settle`; checked against `main_batches`, a model of `main`'s loop, in
  `ingest::tests::reading`, valid on a millisecond grid with no two arrivals at one instant; `Runs` owns
  the hand-over's receiver and drains it before forming any candidate, so no wake of the builder forms a
  batch without a change already read; beside a running live build, where only
  a full batch may start, a hand-over walks nothing until `max_changes` are queued and stops walking once
  the deadline is known to cut the batch, `Runs::full_candidate`), takes only documents marked through the batch's last change (`Progress::take_through`), and
  each index's lanes are registered with that index's frontier (below), so no step claims a newer run's change. **The lead**:
  before each run the reader waits while one index has `max_waiting_per_index` documents waiting, all
  indexes `max_waiting`, or `max_waiting` changes are read ahead of the oldest change still queued on a
  builder that doesn't fold (`Lead`'s queues; `engine::MaxWaiting`;
  `[concurrency]` keys, `--max-waiting-per-index`/`--max-waiting` + `FLUSSO_MAX_WAITING*`, never in the
  lock, defaults `2 × max_changes` and `2 × builds × max_changes`, an unset one following the other
  as `[backoff]`'s pair does, judged by `daemon::max_waiting` in `check`/`build`/`run`/`Daemon::start`:
  0, or both set with the total below the per-index bound, refused naming each origin). **The exemption
  (6b-2)**: with two or more builders, an index whose builder is **held** (`Lead::hold`, written by the
  builder: its live batch refused by the budget, or a publish pending on a full lane, until its next live
  grant or the publish going through) with `max_waiting_per_index` documents or more waiting is latched
  **exempt** by the reader in `Lead::reached` (cleared when fewer wait); its documents count toward no
  per-index or total bound, only toward `max_pending_documents` over every exempt index
  (`IngestEngine::with_max_pending_documents`, `[concurrency] max_pending_documents`,
  `--max-pending-documents` + `FLUSSO_MAX_PENDING_DOCUMENTS`, default 1,000,000, never in the lock,
  judged by `daemon::max_pending_documents`), where the reading stops for every index. **An exempt index
  grows only while it is held and some other index is free** (the exemption is there so others keep
  going; `Lead::someone_free`, read only while some index is held). **Free** = not held
  and nothing of it waiting on a lane unacknowledged for `STUCK_AFTER` (5 s) with none acknowledged
  (`ingest/outstanding.rs`: a `Published` guard in every item's `Hold`, live and backfill, counts it from
  publish until every lane let go of it, one guard per item shared by its lanes, so a healthy sink's
  acknowledgement doesn't free an index another sink holds; an index that publishes nothing is free). Latched but not
  growing (its hold ended, or no other index is free, e.g. a whole sink down within about 5 s) it is frozen
  at the count it stopped growing at and may only drain; with no index free none becomes exempt. A truly
  silent index stays free, so beside it the held ones read on to `max_pending_documents` (the slice's own
  case, which this cannot be told from). Either edge of a hold wakes the reader (D4), and the dispatcher's
  1 s tick wakes a waiting reader whenever there are two or more builders (`Lead::tick`: what lets it read
  on once an index is acknowledged again). **The exemption's log lines** (per index: not exempt, exempt and
  growing, exempt and frozen; and the pending cap's) are logged **only from that tick**, for every index
  and the cap whatever the reader is doing (`Lead::deciding`: the latch's rule without its writes, so the
  check changes nothing the reader reads), one line a minute per index and one for the cap, the current
  state logged at the next tick once the minute is over; their state is the engine's
  (`reader::ExemptionLog`, kept across engine runs like `Outstanding`), so within a minute and a second of
  any change the last line names the current state, except while no engine run is live (a restart's
  backoff). Guards: `ingest::tests::exemption`'s `on_an_idle_stream_the_last_lines_name_the_state_within_a_minute`,
  `across_an_ingest_restart_the_last_line_names_the_state_within_a_minute`, `reader::tests`'
  `an_index_after_one_over_its_bound_still_logs_its_state`; with one index the engine keeps neither record
  (`IngestEngine.exemption` is `None`) and `Lead::hold` does nothing. The slot stays pinned by the exempt index (its oldest unbuilt document is its
  lanes' backlog), so WAL grows. One builder keeps
  6b-1b's lead. A pending document costs 266 B held, 314 B at the peak (`tests/pending_memory.rs`, a
  counting allocator). Guards: `reader::tests`' `an_index_at_its_cap_is_exempt_only_while_its_builder_is_held`
  and siblings, `ingest::tests`' `a_parked_index_changing_many_documents_does_not_stop_the_reading` (slice
  4's acceptance test turned around), `ingest::tests::builders`' `reading_stops_for_every_index_at_max_pending_documents`,
  `an_index_reaches_its_exemption_with_nothing_else_in_flight`, `the_stream_end_builds_an_exempt_backlog`,
  `a_stop_builds_and_lands_an_exempt_backlog_under_the_deadline`, `a_stop_with_an_exempt_index_still_stuck_does_not_end`;
  the random schedules hold `orders` stuck for a random stretch in every third two-index seed. **The stop**: the reader hands over
  its cut run, ends and returns the stream; the builder waits for that (the barrier), builds and
  publishes every run handed over, an exempt backlog included (O3), and hands its end to the dispatcher,
  which drains, then `close_live`. A run never ends `Ok` with a document waiting
  (`EngineError::DocumentsLeft`); a stop cut short by `--shutdown-timeout-secs` exits 1 and the CLI's log
  names each index left with documents read and not built (`shutdown::unbuilt_indexes`,
  `daemon::Status::waiting_by_index`).
  A reader error (through the builder, which joins the reader) or a builder error reaches the
  dispatcher over the builder's one-shot and ends the run (with two or more builders, a failure of a
  builder's own index restarts it alone instead: slice 8, below); a panic in any of the three unwinds
  the run's task, as `main`'s did; returning drops the reader and the builder in place (nothing spawned, nothing
  outlives the run), and an engine restart forgets the
  old marks before the new reader starts. A change read always counts read: the run being read is a guard that counts what wasn't
  handed over when it drops, so `changes_captured` and the read count move together. `Idle` ends where the reader began the run that woke the
  builder; the run's `Resolve` is reported by the builder after it. Guards: `reader::tests` (run as the engine runs it;
  marked and counted before the hand-over, the lead per index, in all and in changes, a take before the
  registration and before the wait, the stop in a run and at the lead, an error, a panic, the run
  dropped), `together::tests` (wakes served in one poll, a wake from outside, a wake from another thread
  mid-pass and at the end of a pass, the cap of 64 polls and a cut pass's groups raised again, a shared
  group polling every future in it, an ended future masked on its own, an idle builder polled only when
  woken, the watch waking the reader and the dispatcher only, a panic in any future, fairness with three
  futures, the watch woken at the end of a pass, and the loom models of the one-word handshake, bounded
  at three preemptions), `dispatcher::tests` (a request for a builder gone goes back to its lane once),
  the engine's `coalescing_for_one_index_delays_no_live_change_of_it`,
  `a_request_forwarded_after_the_builder_went_idle_is_served`, `tests::stop`'s
  `a_request_arriving_mid_snapshot_waits_for_it`,
  `the_dispatcher_confirms_after_the_builder_that_registered` and `tests::stop`'s
  `a_stop_reaches_a_builder_whose_stream_ended_while_its_snapshot_waits_on_a_page`, `live::tests` (a batch formed only after the hand-over is
  drained), `ingest::tests::reading` (batches as `main` cut them, a
  paced trickle and bursts behind slow builds against `main_batches`, a backlog resolved a change a
  millisecond, a batch ending inside a run closing its step there, a grant beside a landing taking the
  runs handed over, a full batch beside a running build after one its deadline cut, a stop's batches of
  `max_changes`, captured equal to read when a build error aborts the reader, a trickle beside a
  running build, nothing committed ahead, confirmation pinned, the stop mid-run and
  far ahead, both errors, a reader panic, a burst past tokio's cooperative budget, the idle/resolve split, a parked lane bounding pending memory), the CLI's
  `max_waiting` binary and `run::tests`, the daemon's `a_waiting_bound_below_one_index_stops_the_start`.
- **A failure of one index's own work restarts its builder alone, or its walk alone (ADR 0012 stage
  8a, slice 8-1; the stage note's §3.10).** With two or more builders, a failure of the builder's
  **walk** (a key read failed or panicked on its own task; a backfill batch's build failed or panicked,
  or one of its documents failed under `on_error = "stop"`) is taken in the builder's loop, no error
  returned (fix round 2): the snapshot is dropped, that walk's unpublished slots discarded
  (`Builds::fail_walk`, `Job::Discarded`, the walk known by its `reached` record; `land` halts no grant
  for a backfill slot beside other builders), its requests kept with each lane resumed after the last
  mark published to it, gathered as a coalescing set held until the walk's retry time (`retry: true`:
  "every sink asked" doesn't start it, a new request joins it, and a set starts only once no walk runs,
  so a retry never drops a newer walk; a walk failure `down` finds is reported and waits its own wait
  too), and the index's live work goes on, not held, not folding; a retry wait is idle time. An `EngineError::Source` or `DocumentFailed` a builder returns (a live build that
  failed or panicked, inline included through `catch_unwind` on its first poll; a live document under
  `on_error = "stop"`) is its index's (`ingest/restart.rs`'s `restarts_alone`, the one predicate); a lane or request-lane
  error, a bug variant, the reader, the dispatcher, any failure while stopping and any failure of a lone
  builder end the run as before (one index keeps the whole-run restart and its replay, and pays nothing;
  a build panicking at its first poll is a failed build there too, so the daemon restarts the run where
  the unwound task used to end the deployment: the daemon's
  `a_panicking_build_restarts_the_ingest_engine_and_never_hangs`).
  The builder (`builder.rs`'s `build` loop and `down`): waits for its running builds (`Builds::abandon`),
  gives every unreleased build of its index back to the pending set (`Progress::give_back`: each id
  waits again at its own change and read number, kept per id in the build, an id marked again
  meanwhile at the older of the two; never `forget`: nothing is read again, and its lanes stay `Before`
  the oldest of them, so the slot and every fence of the index stay pinned while the other indexes'
  pass; the `newest` invariant needs no reset, since `newest` moved only past builds already taken),
  keeps its requests (the snapshot's, the coalescing set's and a finished walk's still queued to
  complete, carried as a coalescing set due at once, each lane's `after` moved to the last walk mark
  published to it: `Snapshot::reached`, recorded as each backfill slot is published, so the walk
  resumes where its lanes are; the channel adapter wakes a waiting `recv` on a release too, so the
  engine doesn't depend on carrying them), sets its lead queue `held` and `folding` **before** it waits
  for its running builds (the reader hands it nothing, and at its cap it is exempt while another index
  is free, 6b-2's mechanism), clears its budget hold, takes fresh `Builds` (whose drop removes only its
  own index from the shared budget wait, ending it only when no builder is held), and waits its
  `Retry`, counted from the failure (it restarts the wait after it, or once `down` returns if later)
  (`[backoff]` via `IngestEngine::with_backoff`, 1 s doubling to `max_ms`, one schedule per
  kind, each started over once its kind moved since its last failure: a live item of the index
  numbered, or a backfill batch carrying a walk mark published (`IngestEngine::walk_batches`; a source
  that can't mark walks never moves it, its retries starting from the first key); a stop cuts a live
  wait short: one more try under the stop, O3; a walk's wait it drops with the held set, the request
  served on the next start). `down` keeps a held set as it is and calls `Builds::restarting` (the index
  leaves the budget's held set; once none is held, the wait ends and the next refusal is counted). The restarted builder folds and asks for its backlog once as it starts (nothing else
  would: the reader hands a folding builder nothing); leaving the fold with nothing waiting and nothing
  refused ends its hold (a quiet index makes no live grant to end it). A backlog candidate never carries a position
  older than the builder's last live grant (`Runs::backlog`, the floor), so a lane's positions never go
  down within a run. Reported as `Observer::on_index_failed` / `on_index_restarted` and an `error!` /
  `info!` line; `/status` and metrics are slice 8-2. Guards: `ingest::tests::restart` (each kind of
  failure restarts alone with the other index landing, every given-back document rebuilt, the slot and
  the index's lane `Before` its oldest unbuilt change at the restart while the sibling's answers
  `Through`, exempt past its cap while down, the waits doubling and starting over, a stop cutting the
  wait, a failure while stopping ending the run, an inline build panic, one index ending the run, an
  open stream's backlog and walk served after the restart, a lane's positions never going down across
  a restart, a quiet restarted index free again, `ingest::tests::walk_failures` (a walk failing alone
  over two sinks: live documents flowing, later backfill slots discarded (a batch already built behind the failed one thrown away and built again: `a_resumed_walk_whose_later_batches_were_building_when_it_failed_restarts`), a request joining the retry, a
  stop during the wait, a live failure keeping the walk's retry, one-off failures each waiting the first
  wait, the random two-sink schedules), `builds::tests`' `a_hold_after_a_lone_held_index_restarted_is_counted`, a failure beside a slow build held at once, a walk
  resuming where its lanes are, a poison backfill row backing off beside live traffic, one budget wait
  across another index's restart, two builds of one document given back at the older change, a lane
  failure ending the run; the review of #456's guards `nothing_counts_or_fences_past_a_given_back_change`,
  `a_thousand_failures_leak_nothing`, `every_index_down_stops_the_reading_and_a_stop_ends_with_an_error`), `restart::tests` (the predicate, the
  waits), `pending::tests`' `a_give_back_*`, `tests::builders`'
  `a_failed_walk_restarts_its_index_alone_and_the_other_walk_reads_on`,
  `a_build_error_restarts_its_builder_alone_beside_a_held_builder`,
  `a_key_read_panicking_on_its_own_task_restarts_its_index_alone`, and the random schedules, whose
  two-index seeds restart builders at random build failures and, in half of them, fail one whole run
  (a resolve) too.

- **The index whose root table changed is resolved and built first (issue #547).**
  A change to one row fans out to every index that embeds it, and each index's builder asks the
  shared gate for a permit; with the permits taken by the embedding indexes, the row's own document
  (the one its writer reads back, and fences on) waited in the live line behind them.
  `DocumentBuilder::root_tables` (default: none, nothing goes first; Postgres: each index's
  `IndexSchema.table`, the bare table name `resolve_change` compares a change's table with; a
  decorator forwards it) names each index's root table, read once per run. **A change to a root
  table is resolved in two steps** (with two or more builders): `DocumentBuilder::resolve_scope`
  (`ResolveScope::Roots`: every document of the indexes rooted at the changed table, complete for
  them, a self-referencing relation included; `Rest`: every other index's; the default answers
  nothing and everything, so a source that doesn't split is one `resolve`; Postgres filters
  `resolve_change`'s one loop by index, so the two are its `resolve` by construction; a decorator
  forwards it; a table no index is rooted at, and one builder, take the one `resolve`). Between the
  two (`reader.rs`'s `hand_roots`) each root index's documents are marked and its slice (`Run.own`)
  handed over, so the row's own document is built, and a fence on its index passes, while the
  reverse lookups for the embedding indexes are out. **A burst on a root table is one slice**
  (review of #557; handing a slice per change made one build, lane item and write per change and
  rebuilt a repeated row each time): before the first `Rest` lookup, and again before each one
  after it, `gather` takes every change the stream has ready (`now_or_never`, never awaited) on
  the **same table**, resolves its root scope (`resolve_roots`) and `hand_roots` hands the root
  indexes one slice for all of them. **A slice goes ahead of its run only from a reader that has caught up**
  (`gather`'s `caught_up`: the stream would block or ended, or the reader holds `max_changes`):
  when it stops at a change to another table ready behind the group, or at a stop, nothing is
  marked or handed ahead of the run. **A run's cut still hands over every document the run holds**
  (`hand_over`, at the deadline or `max_changes`): the root documents of the changes still owed
  their lookup are marked with the rest and their index's slice ends past the read count, caught
  up or not (users1, users2, orders3 ready, lookups longer than `max_delay`: the first cut hands
  `users` reads 1–2 and `orders` read 1 with the count at 1). It is safe as a slice handed ahead
  is: one index's documents, in read order, the count and `routed` at the last whole change. Handing ahead
  behind a backlog of changes to several tables was one build, lane item and write per root
  change (`reference`/`ci`'s burst: 5,581 builds and a 30.8 s drain against `main`'s 1,044 and
  18.6 s in the same session; with the rule 476 and 7.9 s against 547 and 9.0 s). The changes owed their lookup wait in `Reading.rest`, oldest
  first, at most `max_changes` with the run's resolved changes; a change to another table waits in
  `Reading.peeked`, unresolved, until every lookup before it answered (the rest of an owed change
  names no index rooted at its own table, and may name any other). `read_run` makes one lookup per
  turn (`resolve_rest`) and still cuts the run at its deadline or `max_changes`: `hand_over`
  counts only the changes resolved whole (`Reading.changes`), routes the last of them and hands
  their slices, and the owed ones go on in the next run. A deadline-cut run makes only the lookups that fit in
  `max_delay` while `gather` refills `rest` up to `max_changes` at each run's start, so an owed
  change can wait several runs for its lookup: end to end as on `main`, where it waited unread
  in the stream. A lone change is a group of one with nothing ready behind it: its root slice goes out at once
  (#135). A paced stream the reader keeps up with (changes arriving one by one, each in its own
  transaction) still hands each arrival ahead, and the builder joins what queued while its build
  ran: 500 such changes were 68 to 88 root builds in the fan-out harness, 19 to 21 on `main`. **What keeps it safe, each
  load-bearing**: (1) *an index's documents are marked in read order*: a slice handed ahead holds
  every change read so far that touched the index and all their documents (`Reading.pending`, per
  builder) are marked with it; every change before the owed ones is resolved whole by then, and
  an owed change's rest names no index rooted at its table, which is why only one table's changes
  are resolved ahead, or a root document would be marked before an earlier change's document of
  the same index and the lane's `newest` and the frontier would pass it; a root scope is routed
  only to indexes rooted at the table (`route`'s `roots_only`); (2) *only that index's documents
  are marked ahead*; the read count and `routed` wait until the change is resolved whole, so no
  frontier or catch-up covers the change, no quiet lane answers through it, and confirmation,
  `committed` and a fence on any other index or on every index wait for its last document;
  (3) *a run cut between the two steps* (a lookup failed) counts every change read as read and
  unmarked (`read_unmarked`: the count is still before them), `forget_all` caps every lane below
  them, and the replay resolves each whole, building the root documents again; while a `Rest`
  lookup keeps failing, every restart writes again the root documents of the changes read with
  it (those of up to `max_changes` changes; one change names one per index rooted at its table), the root index shows the new rows, the embedding indexes stay stale and confirmation is held (the lookup's failure is the
  run's, with its backoff and `last_error`); (4) *a stop* costs at most the lookup in flight, as on
  `main` (`read_run` reads the stop before every lookup, of either scope, and gives a change taken past a group up with none; `Reading::abandon`): the changes still owed theirs and the
  peeked one are given up like a cut run's (read and unmarked, what was not marked dropped;
  the peeked one never captured), nothing is confirmed past them and the next start replays
  them, writing again the root documents that had gone ahead (so after a stop a restart can
  rewrite the root documents of up to `max_changes` changes, where `main` rewrote none when the stop fell
  between two transactions; when the last change resolved whole shares its transaction with a given-up
  one, confirmation stays before that commit (`Positions`: `confirm_through` of a change that is not its
  commit's last) and the whole transaction replays, embedding documents included, as on `main` for a
  transaction a stop split). A wait at the lead before a run that keeps the last one's start is not
  `Resolve` time. At the run's end the remaining marks, the count and
  `routed` come before the remaining slices; when a root slice went ahead the reader yields one
  poll first (`polled_once`), and a source that names root tables but answers nothing for `Roots`
  keeps #553's order (root slices first, at the run's end). **The yield is best effort**: a builder
  woken for another reason is polled in the same pass, and the gate is what orders the builds. A
  builder that entered or left the fold during the yield (`Lead::folds_counted`) is handed no slice:
  its backlog took the documents, marked before the yield. **The priority reaches the root change
  and no further**: `Runs.own` keeps the newest root change handed over, and a batch is
  `LiveCandidate.first` (→ `Waiter::set_first`) only while a document of the index waits at or
  before it (`commit.rs`'s `reaches_root_change`: `Progress::waits_at_or_before(index, read)`, read
  off the waiting documents alone, so the priority ends when the root document is taken, not when
  the count reaches its change; takes are oldest first, so those are the takes that reach the root
  row's document, at most `max_changes` documents each); what a capped take leaves past the root change, and later runs, go in line
  order. Entering the fold forgets it (`Runs::clear`): a folding builder's backlog takes and a
  rebuild are never first. A builder whose own live build is running asks for nothing but a full
  batch, as before, so a root change read meanwhile joins the line when that build lands, behind
  whoever the freed permit went to. The gate's rule **G4′** offers a live permit to the first such
  waiter ahead of older eligible live waiters, every fourth grant made past an older waiter
  (`OLDEST_EVERY`, counted in `State.passed` only while one is passed) going to the oldest; G4 (live
  or backfill) is decided first. **Budget standing stays in line order**: a waiter is behind (G6) by
  its place whichever is asked first, and a root waiter passes no older waiter the limit refused
  the last time it was asked, whatever the generation and whatever its batch is now (a shrinking
  estimate clears the refusal, not the claim), until that one was asked again (`gate.rs`'s `fronts`,
  `Waiting.claims`), so room a release brought is offered first to the waiter that waited for it.
  Order per lane and per document is untouched: only which index's build starts first moves. Parts
  of one change still land per index: a position is confirmed, and a fence on every index passes,
  only once every index's part landed, and a run that dies between two parts rebuilds what its
  `Progress` holds unbuilt from the replay. Under `on_error = "stop"` a failed build of one index
  publishes nothing of that index (it restarts alone, slice 8) while other indexes' parts of the
  same change may already have landed; the change stays unconfirmed until the failed index's part
  lands. A root table's change costs two resolve calls, each with its own memo of lookups (#617), so
  a request both scopes send runs twice; the lookups of the second step still run
  one after another on the resolver's one connection (concurrent or batched lookups are a
  possible follow-up), and nothing is read from the stream while one is out, so a root change
  that arrives during a lookup waits for that one lookup. One index pays nothing (no slices, no line, one `resolve`). Guards:
  `tests::roots`' `a_root_tables_document_lands_before_the_rest_of_its_change_is_resolved`,
  `a_stop_between_the_two_steps_publishes_the_rest_before_it_confirms`,
  `a_stop_gives_up_the_changes_still_owed_a_lookup`,
  `a_restart_after_a_stop_replays_the_changes_it_gave_up`,
  `a_lookup_failing_after_the_root_document_landed_replays_the_whole_change`,
  `a_burst_on_a_root_table_is_one_build_of_its_index_each_row_once`,
  `root_changes_after_a_landed_change_move_only_their_own_lane` (the production state: every
  other lane answers `Through` an earlier change), `under_stop_…`/`under_skip_a_failing_embedding_document_…`
  (`on_error` per index after the root document landed), and `tests::roots::schedule`'s
  `random_schedules_over_the_two_resolve_steps_confirm_and_fence_nothing_early` (seeded,
  `FLUSSO_ROOTS_SEED` replays: failing lookups, builds and writes, stops; each document carries the
  newest change emitted when it was built, stamped as the stream emits it, so nothing is confirmed,
  fenced or counted committed before it is written, at any change of a document and not only its
  first; and the read count covers only changes resolved whole while a stream is read; the seeds together must
  hold a stop that gave up a change whose own document was already written); the daemon's `tests::roots`
  `only_a_fence_on_the_changed_rows_own_index_passes_before_the_rest_is_looked_up` (the real
  `Fence`, both levels); `source-postgres`'s `ack::tests`
  `a_lane_that_landed_the_last_emitted_change_moves_no_other_lanes_answer` and
  `a_root_change_landed_mid_transaction_fences_nothing_of_its_commit`,
  `a_change_given_up_after_the_last_whole_one_keeps_confirmation_at_its_commit` and
  `a_change_given_up_inside_a_transaction_keeps_confirmation_before_its_commit`; `progress::tests::frontier`'s
  `a_document_marked_ahead_of_its_count_waits_only_until_it_is_taken`; `reader::tests`'
  `a_burst_on_a_root_table_reaches_its_index_in_one_slice`, `a_change_to_another_table_waits_for_the_lookups_before_it`,
  `a_backlog_of_changes_to_several_tables_is_handed_over_as_a_run`,
  `a_run_cut_inside_a_group_counts_what_is_resolved_whole`,
  `changes_arriving_during_a_groups_lookups_reach_their_index_before_the_next_lookup`,
  `a_group_is_no_larger_than_a_run`, `a_stream_ending_inside_a_group_finishes_the_group`,
  `a_folding_root_builder_has_its_documents_marked_and_no_slice`,
  `a_root_builder_folding_after_its_slice_went_ahead_is_handed_nothing_more`,
  `a_root_tables_document_is_handed_over_before_the_rest_is_resolved`,
  `an_earlier_change_of_the_index_is_marked_with_its_root_document`,
  `a_run_cut_between_the_two_steps_counts_its_change_unmarked`,
  `the_lead_counts_a_root_document_marked_ahead_of_its_run`,
  `a_stop_finishes_the_lookup_in_flight_and_gives_up_the_owed_changes`,
  `a_stop_during_a_root_lookup_starts_no_lookup_after_it`,
  `a_stop_between_runs_looks_nothing_up_for_the_change_taken_past_a_group`,
  `a_wait_at_the_lead_between_two_runs_of_one_change_is_no_resolve_time`,
  `a_stop_while_behind_marks_nothing_of_the_changes_it_gives_up`,
  `a_run_cut_while_behind_hands_its_owed_root_documents_with_the_run`,
  `a_run_that_resolved_no_change_whole_keeps_its_time_for_the_next`,
  `one_builder_resolves_each_change_in_one_call`; `source-postgres`'s `integration`
  `the_two_scopes_of_a_resolve_are_the_whole_resolve` (Docker: 187 changes over six indexes, a
  table rooting two of them, a `via` hop, a partitioned root, every image shape) and `document::tests`'
  `each_scope_applies_the_skip_the_pre_image_and_the_null_key_as_one_resolve_does`; and
  `tests::roots`
  (`a_root_tables_document_lands_while_the_documents_embedding_it_still_build`,
  `a_freed_permit_goes_to_the_root_tables_build_ahead_of_older_waiters`,
  `what_a_take_leaves_past_the_root_change_waits_its_turn`,
  `the_fourth_permit_past_an_older_waiter_is_the_older_waiters`,
  `a_run_that_dies_between_two_parts_redelivers_every_part`: a permit per index, so it holds
  before #547 too), `gate::tests`' `a_root_waiter_goes_ahead_of_older_live_waiters`,
  `a_root_waiter_takes_no_room_an_older_refused_waiter_waits_for`,
  `a_root_waiter_takes_no_room_an_older_waiter_whose_batch_shrank_waits_for`,
  `a_shrunk_waiters_claim_ends_when_it_is_asked_again`,
  `a_waiter_no_longer_holding_a_root_change_keeps_its_place`,
  `every_fourth_grant_past_an_older_waiter_goes_to_the_oldest`,
  `a_root_waiter_takes_no_turn_from_backfill`, `reader::tests`'
  `the_index_whose_root_table_changed_is_handed_its_slice_a_poll_ahead`,
  `a_run_touching_no_root_table_is_handed_over_at_once` and
  `a_builder_that_folded_during_the_yield_is_handed_no_slice`, `live::tests`'
  `the_newest_root_change_handed_over_is_kept_until_passed`.

- **Of several indexes backfilling, the one with the least left goes first (issue #666).** Checked
  first (`ingest::tests::sizes`, both engines over mocks on paused time, 21 indexes: one of 65,536
  rows, six of 6,400, six of 640, four of 50, four empty; 4 builds, 4 writes; in units of one build):
  no index waited behind the large walk. Each builder re-joined the gate's backfill line at the back
  after a grant, so walking indexes took grants in turn and an index of `k` batches was seeded after
  `k` rounds of every other walk (tiny 5.2, small 11.2 to 12.2, mid 49.2 to 50.2, large 107.2, mean
  23.7); behind a slow sink the large lanes' `turn` did the same to writes. Two rules, with two or
  more builders. **G4″ (the gate, `ingest/gate.rs`)**: a backfill waiter carries a rank
  (`Waiter::set_rank`, `Gate::join_ranked`; `Builds::rank_backfill`, set in `commit.rs`'s `grant`
  from `Snapshot::left`): the documents its walk has left, exact once the walk read its last page
  (the keys in hand), else the source's estimate less the keys read, else as many again as read (at
  least `KEY_PAGE`); a walk resumed after a recorded point is never given the estimate, which counts
  the whole index (unknown length is self-correcting; guard
  `a_resumed_walk_is_not_ranked_by_its_whole_tables_estimate`: seeded after 4.1 builds' time, 22.1
  when ranked by the table); a walk of several indexes is `UNRANKED`. A backfill permit is offered to the
  eligible waiter of the least rank ahead of older ones (equal ranks keep line order), every fourth
  such grant (`OLDEST_BACKFILL_EVERY`, `State.passed_backfill`, counted only while an older waiter
  is passed) to the oldest, so no walk is starved while smaller ones keep arriving. **Budget
  standing stays in line order**, as under G4′: a ranked waiter is behind (G6) by its place and
  passes no older waiter holding a limit refusal (`claims`), so under a budget that binds the order
  falls back to turns (measured: a 2 MiB budget moved only the tiny indexes). G4 (live or backfill)
  is decided first. **The estimate** is `DocumentBuilder::estimated_keys(index)` (default `None`; a
  decorator forwards it), asked once per walk after `last_key`, as a key read of its own (K1: the
  permit is let go between the two, so it is held for one read at a time), only when walks read
  apart (several builders) and the walk starts at the first key, a failure logged at `debug` and
  read as `None`, never the walk's (`an_estimate_that_cannot_be_read_fails_no_walk`; when it is
  asked: `an_estimate_is_asked_once_per_walk_and_never_of_one_index_alone`; the decorator's forward:
  `script`'s `a_backfill_walks_the_inner_builders_keys`). Postgres
  (`document/keys.rs`'s `estimated_rows`): `pg_class.reltuples` of the root, for a
  partitioned root the sum over its leaves at every level (`pg_partition_tree`; the parent's own
  count is never read: it holds no rows), one attended catalog read on the builder's pool, never a
  scan; `None` for a root that isn't walked (no single-column primary key: a keyless table, a view,
  refused by `walked_key` before any query), a partitioned root with no partition, and a
  table or leaf never analysed (`reltuples` below 0, the meaning from Postgres 14, the oldest tested
  major); too high under a filter or
  `soft_delete`, too low for a parent of inheritance children (counted alone, walked with them),
  which only orders less exactly.
  **The sink engine (`writes.rs`'s `pick`)**: among large lanes' backfill, a lane with a
  `SnapshotComplete` that will seed in the window (`ending_in_sight`, one pass over the window per
  backfill pick; `SinkEngine::seeds`: no stop cut it and it `answers` the outstanding request, logging
  nothing, so a completion cut by a new target, #428, puts no lane ahead), the one with the fewest
  documents to write before that seed (its writes out and its items before the completion, not what
  it read behind it), goes before the lane whose turn it is; every fourth start of a large lane both
  wanted goes by turn (`TURN_EVERY`, `Run.ending`, counted only on such starts), and `turn` moves
  only on a pick by turn, which gives the `16·G` bound stated under #548. Live items, small
  lanes (#548), the lane cap, admission and barriers are unchanged; order per lane and per document
  is untouched (only which index's batch starts next moves). After, same test: with estimates tiny
  2.2 to 3.2, small 4.2 to 8.2, mid 20.2 to 49.2, large 107.2, mean 17.8; without, mid 44.2 to 50.2,
  mean 21.0; sink-bound (a write twice a build) mean 49.7 to 37.5, the large 254.2 to 256.2. Guards:
  `gate::tests`' `the_backfill_waiter_with_the_least_left_goes_ahead_of_older_ones`,
  `a_backfill_waiter_whose_rank_changes_keeps_its_place`,
  `every_fourth_backfill_grant_past_an_older_waiter_goes_to_the_oldest`,
  `a_backfill_waiter_with_less_left_takes_no_room_an_older_refused_waiter_waits_for`,
  `a_ranked_backfill_waiter_takes_no_turn_from_live`; `ingest::tests::sizes`'
  `of_many_indexes_backfilling_together_the_ones_with_the_least_left_are_seeded_first`,
  `without_an_estimate_an_index_goes_first_once_its_walk_read_its_last_page`,
  `behind_a_slow_sink_the_lane_closest_to_its_seed_is_written_first`,
  `a_budget_of_a_few_batches_keeps_the_turns_and_starves_no_index`,
  `an_index_stuck_on_a_parked_lane_holds_back_no_other_indexs_seed`; `tests::small`'s
  `a_backfill_lane_whose_end_is_in_sight_goes_before_the_lane_whose_turn_it_is`,
  `of_lanes_ending_in_sight_the_one_with_the_least_left_goes_first`,
  `live_items_keep_their_turns_beside_a_backfill_ending_in_sight`,
  `what_a_lane_read_behind_its_completion_does_not_count_as_left`,
  `a_completion_that_seeds_nothing_puts_its_lane_ahead_of_no_turn`,
  `beside_a_lane_ending_in_sight_every_large_lane_starts_within_four_starts_a_lane`; `ingest::tests::walks`'
  `two_backfilling_indexes_share_the_backfill_grants`; `keyset`'s
  `a_walks_size_is_estimated_from_the_statistics_or_not_at_all` (plain, partitioned on one and two
  levels, never analysed, a count set below zero, a view, a keyless root, a root in another schema
  than its namesake on the search path; Postgres 14, 16, 18). Measured on the real binary by
  `just bench-backfill-sizes` (below).

- **One lane per `(index, sink)` (ADR 0012 stage 7).** `stream::LaneKey { index, sink }`; the daemon
  builds every enabled index × every sink (`Backends::stream(config, &[LaneKey])`), `Stream::lanes(sink)`
  is a sink engine's set. Publish (`ingest/commit.rs`) groups a built batch by index (`group_by_index`, one
  `Arc<[Envelope]>` per index, the documents moved, each piece carrying the build's `Hold`): one item per
  `(index, sink)` lane, keyed by the index's next `stream::ItemKey` (`Progress::next_key`: a counter
  per index in `Progress`, outliving every run, the same key on every lane of the index; ADR 0012 stage
  8a slice 1), not by its position, since two items of a lane may end on the same change; the item
  still carries the batch's last position (envelopes, ordered sinks); a lane with no item is
  `Progress::skipped`, so a quiet index pins nothing. **A sink's `changes_committed` is `Progress::committed`**
  (stage 8a slices 3 and 6b-1a, §3.6 and §3.9 §3 of its note): every mark carries its change's read
  number; a live grant closes one `Step` number and registers each index's lanes with that index's
  **frontier** (`Progress::close_steps`: a take's `Taken::frontier`, else `Progress::frontier`; one below
  the oldest read still waiting, else the read count), with an item or without (`published_build`/`skipped_build`);
  a lane has committed the frontier of the newest step it landed through, or, with nothing unlanded,
  every read below its index's oldest unbuilt one (`Pending::least_unbuilt`: a document waiting, a build
  not yet released; the read count when none: the catch-up, so a change that builds nothing counts once
  read and everything before it landed; 6b-1c, since a lane is registered only with its own index's
  steps); each lane
  keeps a high-water, so a sink's count (the least over its lanes; every read with no lane) never goes
  down. Reads the reader's guard counts without marks (a run cut by an error, `Progress::read_unmarked`)
  stop every frontier and catch-up at once (`readable`), until the next run. `forget_all` caps each
  lane's catch-up one below the least read the ended run left unbuilt (waiting, in a build never
  released, or cut) until a step is registered on that lane, or until a step closes while its index has
  nothing waiting or building (a quiet index's lanes get no step of their own); it runs under the registry lock throughout, so a reader sees the run whole or forgotten, never
  its documents gone while `routed` still answers. The read count is written with release after the marks and read with
  acquire first. Computed when read (`Status::with_progress`, the observable `flusso.changes.committed`);
  nothing listens. A lane keeps at most `k + 2` steps (`k` its unlanded items: a skip replaces the
  lane's newest entry), so a parked lane holds no growing record (`Progress::steps_kept`). Guards:
  `daemon` `tests::committed`, `progress::tests::{committed,frontier,routed,restart,model,parked,compaction_changes_no_count,forgetting,cut}`,
  `reader::tests`' `routed_moves_only_after_the_runs_marks` and `a_run_cut_before_its_marks_counts_no_sooner_than_the_first_grant`,
  `ingest::tests::reading`'s `a_fence_on_a_quiet_index_passes_while_another_index_builds`. Snapshots and `SnapshotComplete { index }` go to
  `(index, s)` of each requesting sink; requests are one per index and coalesce by sink set. The sink
  engine (`writes.rs`'s `Run`) keeps per lane a consumer, its window, counts and barrier; admission is per
  lane (two lanes never share a document); `pick` takes live first, every fourth contested grant to
  backfill, a small lane before the others three starts in four (#548, below), the others taking turns (`turn`); an ordered sink writes the live front with the lowest position;
  `SnapshotComplete` is a barrier on its own lane only, and its `mark_seeded` runs as a flight holding a
  write slot (seeds of several lanes at once, beside other lanes' writes; the lane blocked until it
  returns; a failed seed fails the run like a write; guards: `tests::seeding`); after a failed run only the failed lanes
  (`Blame::Lanes`) write their front alone; a reindex is still staged sink-wide between writes. `Fences`
  and caught-up are per lane (a write is caught up when nothing else of its lane waits). The fence takes
  `indexes` (`/wait?index=…`, repeatable, `UnknownIndex` → 404); `/status` has `sinks.<s>.lanes.<index>`;
  `flusso.lane.outstanding{index,sink}`; `flusso-query` fences on the indexes a read reads, cached per
  `(level, index)` (`fence.rs`'s `After`). Guards: `engine` `tests::keys`
  (`a_key_survives_an_ingest_restart`, `a_batch_takes_one_key_per_index_for_every_lane`,
  `each_index_keys_its_own_items_and_its_lanes_share_them`, `a_live_item_without_a_key_fails_the_sink_engine`:
  a live item with no key is `EngineError::UnkeyedLiveItem`),
  `progress::tests`' `two_items_sharing_their_newest_position_land_one_at_a_time`, `fences::tests`'
  `two_items_sharing_a_position_are_applied_one_at_a_time`, `tests::lanes`
  (`a_batch_is_split_by_index_and_a_quiet_index_pins_nothing`,
  `a_stalled_index_holds_back_neither_its_siblings_writes_nor_its_progress`,
  `lanes_take_turns_so_a_backlog_on_one_index_does_not_starve_another`,
  `a_snapshot_complete_waits_only_for_its_own_lane`), the channel's
  `a_release_on_one_lane_leaves_the_others_alone`, the daemon's
  `a_stalled_sibling_index_blocks_no_fence_on_the_healthy_index`, `positions_report_each_lane`, the CLI's
  `a_wait_on_named_indexes_echoes_them` / `an_unknown_or_invalid_index_is_refused`, `flusso-query`'s
  `a_fenced_client_waits_once_per_level_and_index`,
  `a_combined_search_and_a_multi_search_wait_on_every_index_they_read`.
- **Ready items merge into one write (stage 7, #397's revisit).** `writes.rs`'s `pick` takes the first
  item as before, then every other admissible item of the same kind (live or backfill), across lanes
  and of one lane, up to `SinkEngine::with_write_documents` (the daemon passes `[batch] max_changes`)
  and `Sink::write_limit` (OpenSearch: `batch_size`), never splitting an item, never waiting; it keeps
  the no-hash front pick unless another item could fit (`could_join_the_front`). **The one exception
  to the document limit** is a backfill write of one large lane alone, which a second phase grows past
  `with_write_documents` up to a size in bytes (#665, the "A backfill write holds a lane's ready pages"
  bullet below; live writes and writes of several lanes never pass it). One `writes` slot per
  write; the engine calls `Sink::write_parts(&[&[Envelope]], caught_up)` (default: `write` per part,
  `caught_up` on the last, reports folded; OpenSearch overrides it with one `_bulk`). Each part is
  decided alone: a `stop` rejection keeps that part unacknowledged and blames its lane only, the others
  land and are acknowledged; an `Err` blames every part's lane. A live write is caught up when some lane of it
  has nothing else waiting. A barrier lane and an ordered sink write one item alone. Guards:
  `tests::merge`, and `tests::concurrent`'s seeded schedule run with merging off and on (its other
  tests keep one item per write: `Rig::new` sets `with_write_documents(1)`).
  **The merge wait** (`merge_holds`): with several lanes, a live item ready while a write is out waits
  for the writes out, then goes out merged; bounded hard by `SinkEngine::with_merge_wait` (the daemon
  passes `[batch] max_delay`, 50 ms) from the earlier of the oldest waiting item's ready time and the
  youngest write out's send time, so a stalled or slow lane holds no other index past it. Nothing is
  held while a backfill item waits, nor on an ordered sink, one lane, or without merging; the slot cap
  and a quiet lane's one item are unchanged (stage-7 §14; guards: `tests::wait`).
  **A small lane is written apart, and first three starts in four (#548).** A lane with at most
  `SMALL_LANE` (16) documents unwritten, and at most half a write (`small_most`, so two small items
  always fit), is small, judged at each grant (`unwritten_documents`: what waits in the window, which
  holds one item per lane while every slot is busy, plus what the lane's writes out hold, so a lane
  with a bulk out is large and its next item goes out when the bulk returns; no counter, since a
  superseded build shrinks a waiting item). Of the starts a small and a large lane both wanted
  (`preferred_live`, `preferred_backfill`: one count per run for each kind, since one shared count
  let the backfill grants take every large turn), three go to a small lane and every fourth (`LARGE_EVERY`) to the
  large lane in turn (`turn` moves only on a large pick by turn), so each of `G` large lanes with an
  admissible item starts within `4·G` such starts (backfill while some large lane ends in sight,
  #666: within `4·G` starts of large lanes, so `16·G` such starts), and a lone small item meeting the
  fourth waits for that large write. Among small lanes `pick` takes the oldest front item that has waited the merge
  wait since the sink engine took it into its window (`Queued.ready_at`, not since it was published; no fresher front then starts a small write ahead of it), else the front of the lane with the
  fewest documents unwritten. A write holds one class only: small lanes merge with small lanes, oldest item first,
  large with large as before, so a small lane's write never returns with another index's bulk, and a
  burst's small lanes still share one request. `merge_holds` holds each class only for writes of its
  own (`Flight.small`): with a slot free, a small item never waits for a bulk and a large one never
  for a small write; and each lane for its own writes out, whatever class they went out as
  (`Holds.own`: a lane changes class with what it has unwritten), so a lane's item goes out when its
  write returns, never beside it, which holds no other lane. A class's deadline is taken from its own
  oldest waiting item, so while a large write is out a large item can start up to one merge wait
  later than under one hold over every lane; an item still waits at most the merge wait from when it
  was taken. Nothing reads who waits on a fence. Slots, the lane cap, admission, caught-up
  and `on_error` are unchanged. Guards: `tests::small`.

- **At-least-once via write-then-ack and `Progress` (ADR 0012 stage 6).** A position describes
  itself: `kernel::Position { seq, fence_before, confirm_before, confirm_through }`, the stamps the
  source's own (Postgres, `cdc/ack.rs`'s `Positions::emit`, under the one lock it takes per change:
  `fence_before` = commit LSN − 1, `confirm_before` = the **horizon** before it, `confirm_through` =
  the commit LSN if it is its commit's last change, else `confirm_before`), so the capture keeps
  only `next_seq`, the horizon and the confirmed LSN, no map. The ingest engine **routes** a live
  batch (`commit.rs`'s `publish`): `Progress::published(lane, key, oldest, last)` registers it on each lane
  **as that lane's own send succeeds** (one lane per call;
  `skipped(lane, last)` for a lane a batch has nothing for), so a full lane holds back only itself. A sink
  engine raises its lane's **marks** (`Progress::applied` / `searchable`, in `writes.rs`'s
  `write_returned`, before the ack): the last item written, and made searchable, with every item
  before it in lane order (`Fences`' in-order answers, by item key; the observer still hears the item's
  position); lane order is registration order and key order, so a mark
  covers every registered item up to it, and one that runs ahead covers an item registered later.
  **Pending documents (ADR 0012 stage 8a slice 2):** `Progress` keeps per index the documents marked
  for a build and not yet published (`progress/pending.rs`: waiting ids at their oldest change, and
  each build taken under a `Token` with its oldest). The reader marks each run
  (`Progress::mark`, dropping ids of an index with no lane); the builder offers a batch to the gate only while no
  waiting id is in a running build (`main`'s admission, checked before a permit; a build's ids leave
  admission when it **lands**, `build_landed`, as `main`'s `Builds::holding` did); a grant takes every
  index's waiting ids into one build, an empty one when the run touched no document a lane receives
  (as `main`, so those changes settle in slot order). Publishing marks the build **sending**
  (`build_sending`), then each lane's `published_build(lane, key, oldest, last, token)` (or
  `skipped_build` for a lane the batch has nothing for) registers the item and settles the build for
  that lane **before one notification**, so a fence waiter woken by it sees the new answer; `release`
  after every lane's. A lane's answer counts its own items, a sending build it hasn't taken (both its
  own: stall age, `Pin::Lane`), and its index's **backlog** (waiting ids, builds not sending and not
  registered on it: `Pin::Backlog`), so a full sibling lane still holds back only itself. What a run
  left behind unpublished is forgotten when the next run starts (`forget_all`): confirmation stayed
  before it, so the replay marks it again. A live batch carries its own live run's newest change
  (`Job::Live.position` is a `Position`, carried out of the gate by `Grant::Live`), as on `main`:
  every document it takes was marked by that live run. Positions grow along a lane in grant order;
  across engine runs the position contract above is what holds. A batch never borrows another change's
  position, so a lane that lands it answers through its own changes only (guard:
  `a_replayed_batch_claims_no_change_another_lane_landed`, with a source that replays a change under
  the position it had). A live item whose index has no pending build is refused
  (`EngineError::UnregisteredLiveItem`), never published unregistered.
  Each lane answers `Before(oldest of its unlanded items and its index's pending documents)` /
  `Through(the newest position routed to it)` / `Idle`. **A lane's `newest` names only positions
  whose every document of its index was taken** (`Progress::register`: raised only while the index has
  nothing at or before it waiting or in another unregistered build, `Pending::all_taken_through`): a
  take cut by the cap or the fold's backlog take registers at a position some of its documents still
  wait at, and after `forget_all` a lane answering through it would confirm documents never written
  (6b-1c review, blocker 1; guards: `progress::tests::restart`'s `a_capped_take_…`/`a_backlog_take_lets_no_restart_answer_through_what_it_left_waiting`,
  `tests::builders`' `after_a_failed_part_no_run_confirms_the_change_before_its_replay`, the seeded
  model's landing check across restarts with a replay of each position's changes, and the random
  schedules, whose source resumes after what it was confirmed and fans a third of the seeds' changes
  out to several documents). It relies on takes being oldest first and never around a held document
  (`waiting_of` answers `None` while one is held): an item's oldest is then no later than anything its
  take left
  (`source::cdc::Landed`), and several lanes (`landed()`, `over`) answer as the lane that covers least,
  so a lane that hasn't taken a batch yet holds the others back and a fence on a healthy lane isn't
  held back by a full sibling. Both engines take the one `Arc<Progress>` in their constructors
  (`IngestEngine::new`, `SinkEngine::new`): none is built without it. The ingest engine hands it to `ChangeCapture::confirm` after a commit when
  it changed and on the 1 s tick **always**, since the source's answer moves with idle WAL while
  the case stays put; `drain_lanes` the same. The source decides what an emitted-but-unrouted change
  means: `Through(p)` follows the horizon only while `p.seq + 1 == next_seq`, else `p.confirm_through`;
  `Idle` follows it only while nothing was ever emitted (`FIRST_SEQ`), else nothing moves. Confirmation
  is monotonic. **Locks:** the registrations sit under one lock that only the ingest engine (once per
  lane per batch, and per confirmation) and a fence reader take; a sink engine never does. A reader
  reads every lane under it, so no registration falls between two lanes' answers (marks only grow: a
  mark read early makes its lane's answer older, never wider). Each mark is one `AtomicU64` with one
  writer (its lane's sink engine), raised by a plain load and store. A registration calls the fence's
  listener, which wakes waiters only while one is open. Per run of `live_drain_held/sinks2/1`
  (20,000 lane items), counted in the bench: lane ledger locks 60,030 → about 40,000–46,500 (timing),
  plus 30,002 registry locks and 40,000 mark stores.
  The Postgres capture confirms within ~1 s of the last flush (issue #205): `Positions::confirm` wakes
  the stream loop (`confirmed_moved`), which hands `confirmed_lsn()` to the replication client at once
  instead of at the next replication event, and `WalChangeCapture::new` sets the client's status
  interval to 1 s (`STATUS_INTERVAL`, fixed, no option) and its idle wake-up to 20 s (`IDLE_REPORT`,
  see the silent-source invariant). `pgwire-replication` 0.5 sends
  a raised LSN within its status interval on its own (issue #215), but only once `update_applied_lsn`
  is called, which only the stream loop can do (`recv` takes `&mut`), so the wake-up stays. Idle WAL
  is released by the tick's confirmation (keepalives move the horizon only; `read_through` confirms
  nothing). A sink engine that dies before its write returns leaves the item unacked; the lane
  redelivers it to the restarted engine (idempotent rebuild, deterministic id). **The position
  contract** (the `ChangeCapture` port, `cdc/capture.rs`): positions strictly increase within one
  stream, and over the capture's life a position never names a different change than it named
  before, because `Progress` keeps each lane's newest position for its whole life. Two numberings
  keep it: keep numbering across reopened streams (Postgres: `Positions::new(start_lsn, first_seq)`
  continues `next_seq`, so the `next_seq` test stays exact across an ingest restart), or give a
  replayed change the position it had (the engine tests' sources). Renumbering with new meanings is
  unsafe, on `main` too.
  Guards: `progress::tests` (`every_interleaving_answers_as_the_model_does`, 300 seeded interleavings
  against a model; `a_marked_id_pins_confirmation_until_its_build_lands`,
  `a_build_holds_a_lane_only_until_its_item_is_registered_there`,
  `an_id_of_an_index_without_lanes_pins_nothing`, `a_run_forgets_what_an_earlier_run_left_behind`,
  `a_registration_that_moves_a_lanes_answer_notifies_after_it`, `progress::pending::tests`, `engine`
  `tests::pending` (`a_document_being_built_holds_confirmation_in_the_progress`,
  `a_skipped_lane_is_not_held_by_a_full_lane_of_another_index`,
  `a_change_that_builds_nothing_settles_after_the_batch_before_it`,
  `a_replayed_batch_claims_no_change_another_lane_landed`), `ingest::tests`'
  `a_document_whose_build_landed_is_built_again_while_an_earlier_slot_waits` (passes on `main`'s
  engine too) and `what_a_failed_run_left_behind_is_rebuilt_from_the_replay_in_batches`, the daemon's
  `a_fence_on_a_healthy_sink_passes_while_its_index_build_waits_on_a_full_sibling` and
  `a_build_left_behind_holds_both_levels_so_settled_cuts_off_no_answerable_wait`;
  `a_stalled_lane_pins_confirmation_and_its_own_fence_only`,
  `a_skipped_lane_pins_nothing`, `a_landing_reported_before_its_registration_still_counts`,
  `a_mark_never_moves_back`, `a_healthy_lane_reaches_what_it_landed_while_a_sibling_lane_is_full`,
  `several_lanes_answer_their_least_and_an_unknown_lane_none` (successor of the channel's
  `watermark_is_the_minimum_over_lanes`), `concurrent_registration_and_landing_never_answer_past_a_lane`,
  threads against an oracle), `tests::lanes`' `a_healthy_lane_reaches_what_it_landed_while_a_sibling_lane_is_full`
  (engine) and the daemon's `tests::lanes` `a_fence_on_a_healthy_sink_passes_while_a_sibling_lane_is_full`, `confirms_no_position_before_its_flush`,
  `redelivers_the_unacked_batch_to_a_restarted_sink_engine`, the channel adapter's
  `several_deliveries_can_be_outstanding_and_ack_independently`, the daemon's
  `failed_sink_engine_restarts_and_redelivers` / `failed_ingest_engine_restarts_and_resumes_the_stream`,
  the Postgres adapter's `ack::tests` (`a_change_emitted_but_not_routed_is_never_fenced_or_confirmed`,
  `the_tick_releases_idle_wal_while_routed_stays_put`, `a_fresh_process_never_confirms_its_first_unrouted_change`,
  `an_idle_stream_after_an_ingest_restart_still_releases_wal`, `a_reopened_stream_continues_the_numbering`,
  `a_position_is_stamped_from_its_commit_and_the_horizon_before_it`),
  `a_confirmation_reaches_the_client_without_a_replication_event` (`cdc::stream` unit, over the
  `Replication` seam), and the `wal_release` e2e (`the_slot_confirms_within_seconds_of_the_last_flush`,
  `CONFIRM_BOUND` 5 s; an empty batch is still published and lands, keepalives move the horizon, a
  `backfill = false` lane lands).
- **A fence only observes, per sink, at two levels (issue #136, ADR 0009).** A client reads the
  **source position** after its commit (the LSN of a non-transactional logical message it emits, the
  **marker**; `pg_current_wal_lsn()` is the slow fallback, ADR 0009's last amendment) and waits on the daemon's `Fence`
  (`libs/3-daemon/src/fence.rs`; the CLI serves it as `GET /wait`) until a sink, or every sink, has
  every commit at or before it **applied** (its write and every earlier one returned) or **searchable** (a refresh covered
  it). Nothing is flushed or refreshed for a waiter. Four pieces,
  each load-bearing: (1) `ChangeCapture::reached(Landed) -> Option<SourcePosition>` translates how
  far a sink's lane landed (`Progress::lane(sink, Level::Applied | Searchable)`) into the source's
  terms. The Postgres `Positions` (`cdc/ack.rs`) reads it off the stamps plus a **horizon** (the LSN
  through which everything read is emitted: moved by the last change of a commit being emitted, and
  by a keepalive or a filtered commit while nothing is buffered (dropped otherwise), and by a
  non-transactional logical message (any prefix; a transactional one moves nothing) under the same
  guard, its move deferred until a held transaction is emitted, never dropped; seeded from the slot's
  `confirmed_flush_lsn`). `Before(o)` answers `o.fence_before`, **strictly below the oldest
  outstanding change's commit**, because the changes of one transaction share its commit LSN: a
  transaction split across batches is neither confirmed nor fenced until its last change has landed.
  A fence claims everything short of that commit; `confirm` stops at `o.confirm_before`, the **end of
  the last covered commit**, because Postgres skips a transaction whose commit record *starts* before
  the confirmed LSN (never confirm into an unprocessed commit's record). (2) A sink
  *reports* visibility (`WriteReport.visibility`: `Immediate` / `Within(d)` / `Deferred`); the
  sink engine keeps the live items it received per lane in item-key order, each with its position
  (`sink_engine/fences.rs`, kept across restarts of its run), reports each item landed and how far it
  is searchable to `Progress` by key **before the ack**, and `Observer::on_position_applied` /
  `on_position_searchable` with the item's position, in key order (the daemon's `FenceObserver` only wakes waiters on them), with a timer arm for searchable. A **caught-up** write (a live one, nothing else
  queued or waiting) makes every write that returned before its grant searchable (the
  `Sink::write` contract; each returned write gets a sequence number). **A backfill write is never
  caught up (issue #668)**: `writes.rs` counts a lane as caught up only for a part with a position,
  in `grant` and for a substitute probe (`substituted`) alike, so a backfill page forces no refresh of a
  copy nothing vouches for before its seed, whose `mark_seeded` refreshes it. The rule is the
  engine's, since only the engine knows a part's kind; the sink's half is that the seed drops the
  unrefreshed marks made before its refresh was sent (`refresh.rs`'s `Unrefreshed::refreshed`; the
  point is noted before the refresh goes out, so a write returning during it keeps its mark), or the
  first caught-up write after it would refresh the generation again: the generation's once the
  refresh returned, the hash alias's only once the alias step succeeded, since until then a mark
  under the alias is an unforced live write into the generation it still serves, which a seed
  failing before the alias moved never refreshed. A live item on a backfilling lane is caught up as
  on any lane. **Whatever ends a backfill item as the last thing on its lane asks one question**,
  `Fences::owed_behind_backfill` (`writes.rs`'s `owed_behind_backfill`): a live position still waits
  for a caught-up write (`wants_a_caught_up_write`) **or** a live write of the lane forced no
  refresh and no caught-up write of the lane covered it since, its interval passed or not
  (`LaneFences.unforced`); on a pure live lane the next caught-up live write covers such a write,
  behind a backfill item nothing else would. It is asked by a backfill part landing last on its
  lane, by a stop's `skip_backfill` for each page it acknowledges unwritten, by a completion a stop
  or a new target cut (it seeds nothing), and when a lane parks on a backfill page
  (`refresh_behind_parked_backfill`: the page stays in the window, so no acknowledgement would ask;
  the empty caught-up write goes out with nothing to acknowledge, unless a write of the lane is
  still out, which is then covered only by the probe that lands). So a pure backfill
  sends no caught-up write at all, and a backfill into the copy reads see (a first backfill, one in place after `--skip-backfill`) shows its pages
  to a search at the seed or with a live change's refresh (guards: `tests::refresh`'s
  `a_backfill_write_is_never_caught_up`, `a_merged_backfill_write_is_never_caught_up`,
  `a_live_write_on_a_backfilling_lane_is_still_caught_up`,
  `a_stop_skipping_the_backfill_behind_a_live_write_still_refreshes_it`,
  `a_lane_parking_on_a_backfill_page_still_refreshes_the_live_write_before_it`,
  `a_live_write_whose_interval_passed_behind_a_backfill_page_is_still_refreshed`,
  `a_backfill_part_landing_last_on_its_lane_keeps_the_lanes_caught_up_write`, `tests`'
  `a_snapshot_flush_releases_no_deferred_position_itself`, `tests::parking`'s
  `a_fixed_row_unparks_its_lane` (a backfill page's substitutes), the sink's
  `a_seed_leaves_the_next_caught_up_write_nothing_to_refresh`,
  `a_seed_in_place_drops_the_marks_made_through_the_alias`,
  `a_seed_that_fails_before_its_aliases_moved_keeps_the_aliass_mark`,
  `a_write_returning_during_the_seeds_refresh_keeps_its_mark` and
  `refresh::tests`' `a_refresh_drops_only_the_earlier_marks_of_its_indexes`, the seeded schedule's
  bound on empty caught-up writes out at once (one per lane), and `pipeline`'s
  `a_backfill_forces_no_refresh_before_its_seed`, which reads `refresh.external_total` of a
  backfilled index against an empty one's). Before the ack that
  leaves its lane quiet a position not yet searchable gets an **empty caught-up write**, since
  the last writes of a burst can return after the caught-up one. It is a flight, never awaited in
  the run loop (which alone drives the other writes, one of which may hold the sink's one refresh);
  a lane on which something landed meanwhile is checked again when it returns, a backfill part
  landing last asks the fences, a starting run sends one over every quiet lane still owed one, and
  an ordered sink's takes its one slot (guards: `tests::refresh`, and the schedule test, which also
  runs over a sink holding a lock across caught-up writes and checks each lane ends searchable). The OpenSearch sink reports
  `Within(refresh_interval)` for an unforced write (`Deferred` with `refresh_interval = "-1"`),
  remembers every index an unforced write touched, and refreshes them in the next caught-up write,
  one caught-up refresh at a time (`refreshing`: take, refresh, put back on failure), so a second
  caught-up write never answers `Immediate` over a refresh still running or failed (guards
  `a_caught_up_write_waits_for_an_earlier_refresh_still_running`,
  `a_caught_up_write_refreshes_what_a_failed_refresh_put_back`), skipping an index its own
  `?refresh=true` bulk covered: one it wrote, with one primary shard (read per generation in
  `ensure_index`, `IndexTarget.single_shard`; a bulk refreshes only the shards it touched) and marked
  before the bulk was sent (`refresh.rs`'s `Unrefreshed`, marks with sequence numbers; guards
  `a_caught_up_write_over_the_one_index_left_unrefreshed_sends_no_extra_refresh`, `refresh::tests`); its
  `ensure_index` refreshes a seeded generation once per start, because what an earlier run left
  unrefreshed is remembered nowhere (fences are unavailable until staging is done); a closed generation is skipped
  there, which keeps fences honest: every read of a closed index errors, and opening it makes all it held searchable. (3) The fence reads both levels off `Progress` per sink whenever a waiter checks
  (searchable never above applied), and keeps each level monotonic across a reopened source stream.
  (4) **It vouches only for what reads see (#379, `fence-rebuilding.md`).** Each lane's `Serving`
  (beside its `Furthest`, same mutex) is set by the sink engine's events through `FenceObserver`:
  `on_sink_started` serves a `Pending` lane, but **not one the staging left out** (its last health
  `restaging`: records unread or index not ensured, the one state staging leaves an unstaged lane
  in, `leave_restaging`), which its opening serves (`on_lane_health` `Open`, after its own staging
  read its records and announced any rebuild they show; #505: served at the sink's start, a rebuild
  heard later froze at the new stream's start, past changes an earlier process wrote into a
  generation reads don't see; the world's `served_unread` holds it for every lane after every event:
  nothing but `Pending` or a `Rebuilding` frozen at nothing, which a reindex of a lane still left out
  announces before any read, before this process read the lane's records; guards
  `a_lane_its_start_left_out_*`, `a_reindex_restarted_with_its_records_unreadable_*`, the
  `detach_reconnect` e2e `a_start_with_a_rebuilds_records_unreadable_vouches_only_for_what_reads_see`),
  `on_backfill_requested` makes it `Backfilling` (a
  `Rebuilding` lane stays), `on_index_rebuilding` (emitted in the `Rebuild` staging step **before**
  `Sink::reindex`, and at every staging (a start, a restage, an ensure again) for an unseeded index
  whose reads see another copy than the one written, `SinkEngine::reads_see_another_copy`: on a sink
  that keeps records its last records read or a rebuild the engine announced since, else
  `Sink::is_rebuilding`; a restart in the middle of a rebuild, backfill asked or not, #493; and the
  read again after an opening that finds one on an attached lane, `SinkEngine::heard_rebuild`) makes
  it `Rebuilding`, freezing what a lane that served its writes had reached
  (the old generation gets nothing new after it: the on-demand reindex runs with no write in
  flight), else `None` (a `Fresh` start vouches for nothing), `on_index_seeded` (after
  `mark_seeded` refreshed and moved the alias) serves it. Apart from the fence's word, the engine
  marks a lane that **writes a copy reads don't see** (`SinkEngine::writes_unseen`, heard as
  `Observer::on_index_writes_unseen`, which `/status` shows as `rebuilding` until a backfill is
  asked, the seed, or the rebuild put back, `Observer::on_index_writes_seen`, which `rebuild_over`
  sends only for an index it had marked; with no seed after it the rebuild was put back and the lane
  is taken detached, so `/status` reads `detached`, never a state remembered from before the rebuild:
  the reviews of #498, round 3, m1, and of #575, 4): only once the marker moved (a records read says so, or the `Rebuild` step's
  ensure created the generation), never for a reindex owed whose staging moved nothing (the review
  of #498, round 2, m2; guards `an_owed_reindex_that_moved_nothing_leaves_a_detach_its_place`,
  `a_read_again_that_finds_a_rebuild_tells_the_fence`,
  `a_backfilling_index_stays_backfilling_when_its_writes_go_unseen`). A wait needing an unserved lane holds and
  passes when seeded; at its timeout it is `FenceOutcome::Unserved` → `503` `backfilling` /
  `rebuilding` + `lanes`. Guards: `fence::tests`' `a_backfilling_index_*`, `a_reindex_*`,
  `a_rebuild_after_a_fresh_source_vouches_for_nothing`, `a_recreated_index_*`,
  `a_wait_naming_only_healthy_indexes_*`, the engine's
  `an_index_is_announced_rebuilding_before_the_sink_moves_its_writes`,
  `a_sink_that_asks_no_backfill_still_announces_a_rebuild_it_starts_in`, `http::tests`'
  `a_wait_on_an_index_being_seeded_or_rebuilt_*`, the `fence` e2e. Guards: the Postgres adapter's
  `a_split_transaction_is_not_confirmed_until_its_last_change`,
  `a_keepalive_during_a_flight_does_not_pin_the_resume_point`,
  `confirmation_stops_at_a_commit_boundary_where_a_fence_goes_further`, `reached_*`,
  `emitting_the_last_change_of_a_commit_moves_the_horizon`; the engine's
  `a_position_becomes_searchable_when_its_refresh_interval_passes`,
  `a_deferred_position_waits_for_a_caught_up_immediate_write`,
  `an_idle_engine_makes_its_last_writes_searchable`, `fences::tests`; the daemon's `fence::tests`
  (`searchable_trails_applied_until_the_engine_reports_it`,
  `a_stalled_sibling_blocks_an_all_sinks_fence_but_not_one_on_the_healthy_sink`,
  `idle_source_progress_wakes_a_waiter`); the CLI's `http::tests`; and the `fence` live e2e.
- **A change is emitted only once its transaction is visible (issue #343, ADR 0010).** Postgres
  flushes a commit record before new snapshots see the transaction, so the walsender can deliver a
  change every read would still miss. The contract is on the port (`ChangeCapture::live`: a change
  is yielded only once it can be read back); the engine is unchanged. The Postgres stream
  (`cdc/stream.rs`) keeps `Begin`'s xid and holds committed transactions in `pending`, in commit
  order; the front one is emitted only once its xid is `readable`. A snapshot read
  (`pg_current_snapshot()::text`, judged in Rust by `cdc/visibility.rs`'s `Snapshot::sees`, the
  32-bit xid **widened by its signed distance to `xmax`**, which is last-finished + 1, not the next
  xid) runs on **its own task** (`refresh`, one read at a time) while an xid is `unchecked`, so
  reads overlap the engine's build; the task lives as long as the stream and sleeps on
  `Refresh.wake` otherwise (the stream stores `wanted` then `notify_one`s, and `Notify` keeps the
  permit), because a task that exited on its own missed a commit arriving as it went idle (item 1
  of the #343 review; guard `a_commit_arriving_as_the_snapshot_task_stops_is_still_checked`). A
  read has its own one-connection pool (`visibility_pool`), times out after `READ_TIMEOUT` (5 s)
  and is retried for `READ_FAILURES_FOR` (30 s) before the stream ends with it. The stream keeps
  the newest snapshot (≤ 1 s, `SNAPSHOT_REUSE`) and checks each commit against it on arrival, so
  a lone change costs one read, idle none, a lagging burst a few. A read per check, inline or one
  task each, made the stream not-ready and halved `drain_ready`'s batches (256 flushes for a
  burst main did in 117); burst batches are cut by `max_delay`, not by the stream. While the front is held the loop `select!`s
  `confirmed_moved` (confirmations keep reaching the client, #205), `recv` up to the read-ahead
  bound (`with_read_ahead`, the CLI passes `max_changes × 16`) and the poll schedule
  (`poll_delay`: 0.5 ms for 20 ms, tokio rounds it to 1 ms, then doubling to 50 ms). A transaction
  touching no table an index reads (`required_tables`, by name) needs no check. **Fences and
  confirmation stay honest only because the hold lives in `pending`**: nothing there is registered
  and the horizon never moves past buffered changes; hold anywhere else and both guards need
  extending. A hold past 5 s warns (sessions with `wait_event = 'SyncRep'`; the inspection is
  bounded and best effort), every minute after, and stops the stream if the server now takes in
  flusso as a synchronous standby (`refuse_standby`/`standby_listing`: by name, case-insensitive,
  or by `*`, each with its own remedy; the walsender's `sync_state` as a cross-check, NULL without
  `pg_read_all_stats`). `WalChangeCapture::check_server` refuses a server in recovery or one taking
  in flusso, before `prepare` writes, in every `live` (on the SQL pool and on the gated
  replication session), in the CLI's `Backends::source`, so `run` exits, and in `flusso check`
  (`backends::source_server_problem`, printed under *Source server*, `server` in JSON).
  `ChangeCapture::readable_wait` → `Status::with_source` → `/status` `visibility_wait_seconds` and
  the `flusso.replication.visibility_wait` gauge (read live; dev dashboard panel and
  `FlussoVisibilityWait` alert). The `HoldClock` (`cdc/hold_clock.rs`) times every transaction from when a
  snapshot first found it invisible, the ones behind the front too, and outlives a stream, so a
  reopened stream and the next front go on from there; an emitted xid leaves it, a refusal clears it.
  The warning keeps one pace for all of them: 5 s into a hold, then once a minute across restarts and
  fronts, afresh once nothing is held. One held
  transaction stalls the whole stream; no opt-out. Guards: `engine`'s `visibility` e2e (every
  scenario holds commits on a standby that never answers: nothing written during an 8 s hold, the
  document within 1 s of the release; root/child/re-parent/delete/count, a later commit released
  first, the slot not confirmed past a held commit, restart, backfill and a split transaction
  during a hold, `COMMIT PREPARED`, an unread table not held, the refusal at start and while
  running); `daemon`'s `fence` `a_fence_never_covers_a_commit_read_before_it_was_visible`;
  `visibility::tests` (widening at epochs 0 and ≥ 1, the standby-name forms, the schedule) and
  `postgres_agrees_on_every_widened_xid` (Docker, against `pg_visible_in_snapshot`);
  `stream::tests`' `a_held_transaction_is_not_emitted_and_nothing_passes_it`,
  `an_earlier_held_transaction_holds_back_a_later_visible_one`,
  `a_confirmation_is_handed_over_during_a_hold`, `a_hold_reads_no_further_than_its_bound`,
  `a_hold_on_a_server_waiting_for_flusso_stops_the_stream`, the race test above,
  `a_snapshot_read_that_never_answers_ends_the_stream`,
  `a_snapshot_read_failing_for_a_moment_is_retried`,
  `a_stall_inspection_that_never_answers_leaves_the_hold_running`,
  `a_reopened_stream_times_the_same_transaction_from_its_first_hold`,
  `the_next_held_transaction_is_timed_from_when_it_was_first_found_invisible`,
  `the_warning_keeps_its_minute_across_reopened_streams`,
  `a_stall_refusal_clears_the_clock`; `capture::tests`' `a_standby_is_refused`,
  `a_refusal_clears_the_hold_clock`; `visibility::tests`'
  `the_refusal_names_a_remedy_that_works_for_its_form`; `flusso-cli`'s `source_server` e2e (`check`
  and `run` refuse `ANY 1 (*)` alike, and a real standby until it is promoted). Against a real
  streaming standby (`test_postgres::standby`, issue #370), `visibility`'s
  `a_commit_waiting_for_a_lost_standby_is_indexed_once_it_is_back`,
  `a_commit_waiting_to_be_replayed_is_indexed_once_the_standby_replays_it` (`remote_apply`) and
  `a_replication_session_on_a_standby_is_refused` (SQL on the primary, the stream on the standby). The e2e helper `SyncRep::configure` waits until a probe
  commit is seen in `SyncRep` (`standbys_in_force`): whether a commit waits is a flag the
  checkpointer sets on reload, after sessions see the setting, and an unforced probe table
  creation hung on a session the reload signal hadn't reached.
- **A silent source is an error, a slow query is a report (issue #376).** A connection dropped
  without a FIN reports nothing, so every wait on the source is judged. (1) **The stream**
  (`cdc/attentive.rs`'s `Attentive`, around the client): the session sets `wal_sender_timeout`
  to `SILENT_AFTER` (30 s; `ping_setting`, before `START_REPLICATION`), so the server pings an idle
  client at half of it and ends a vanished client's walsender at all of it. **Silence alone is not
  death**: a walsender decoding a rewriting DDL's transaction (Postgres 14 and 15 send nothing
  meanwhile) or sending one huge value is silent for minutes, and a stream ended then decodes the
  same transaction again, for good. So after `SILENT_AFTER` the server is asked over SQL whether
  *this* walsender (slot + pid) still serves, every 5 s; `recv` fails once it is gone or the question
  goes unanswered (`answer_soon`). Both halves need `IDLE_REPORT` (20 s): above half the timeout,
  because a report puts the server's ping off (a 1 s one made a healthy idle stream receive nothing,
  ever); below all of it, because a walsender at work hears from flusso only through these reports.
  The question in flight is kept on `Attentive`, since a hold drops `recv` many times a second.
  Opening the stream is bounded too (`OPEN_WITHIN`).
  (2) **SQL** (`source_health.rs`'s `SourceHealth`, the builder's, handed to the capture by
  `with_source_health`): opening any `sql::Pool` (`SourceHealth::watch`) starts its one
  `Heartbeat`, `SELECT 1` every 10 s on its own `sql::Connection`; unanswered for 10 s, a fresh connection decides within 10 more: its query hangs
  too, or the server turns it away out loud (too many connections) = busy, nothing is cut and the
  same connection is judged again by the next beat; anything else = silent, and every query running
  at that moment fails (`attend`) and is retried as a failed query.
  Every query is attended (`SourceHealth::attend`) through every `sql::Pool` method (the document
  builder's queries, the capture's admin, visibility and catalog queries, the walsender check). A
  silence also cuts every `sql::Pool` (`ConnectionHolder`): idle connections dropped, lent ones' driving
  tasks aborted. `SourceHealth::close(within)` (issue #628) first closes every pool sharing the health
  (`ConnectionHolder::close`: deadpool's `close`, and the pool's `Sockets.closed`, which
  `Connection::start_statement` reads after marking itself running, so a statement on a connection
  already lent, `BEGIN`/`COMMIT`/`ROLLBACK` included, is `SqlError::PoolClosed`; both sides `SeqCst`,
  so the snapshot misses none), then sends a `CancelRequest` for every connection running a
  statement (`sql::Canceller`, kept per connection in the pool's `Sockets`; its flag is written beside
  `Connection.state` by `set_state`), all at once, bounded as a whole, idle connections untouched
  (guards: `sql::tests::live`'s
  `a_close_cancels_the_running_query_and_sends_nothing_for_an_idle_one`,
  `a_close_with_nothing_running_sends_nothing`, `a_close_whose_cancel_the_server_never_answers_ends_within_its_bound`,
  `after_a_close_no_statement_starts_on_a_lent_connection_or_a_new_lend`,
  `a_close_cancels_a_commit_still_running`). The walsender check borrows the capture's admin pool with a shorter wait
  (`Pool::lending_within(QUESTION_LEND)`, 7 s, asserted at compile time to leave the question 2 s of
  `ANSWER_WITHIN`); a check the server turns away out loud, or one that finds no connection to borrow
  in time, is `Asked::Refused`: warned once a minute, asked again every 5 s, never silence (guards:
  `attentive::tests`' `an_admin_pool_with_no_connection_free_is_a_refusal_not_silence`, the pool full,
  production constructor, paused time; `attentive::tests::live`'s
  `a_refused_connection_is_a_refusal_not_silence`, the server's refusal). (3) **Pools**
  (`sql/pool.rs`, deadpool): a connection proves it answers by a passed test or a statement answered
  in full (`Connection::answered`; a failed statement clears it); within `JUST_TESTED` (1 s) of that it is
  lent and taken back with no test (`Returned::Keep`: a return test per query cost the shared-key
  roots ~10% in the `cases` bench), else tested, on return off the caller's path, within
  `TEST_WITHIN` (3 s); a connection abandoned mid-query is dropped and its query cancelled;
  a lend is bounded as a whole by its wait, time run out while opening is `ConnectTimedOut`; idle
  10 min, lifetime 30 min. Every `sql` socket carries TCP keepalive (10 s idle, 5 s, 3 probes) and,
  on Linux, `TCP_USER_TIMEOUT`, so a lone dead connection fails within 30 s. A query past `SLOW_QUERY`
  (30 s) is **never cut** for being slow: a warning (repeated each minute), `ChangeCapture::slow_query`
  → `Status::slow_query` → `/status` `slow_query`, the `flusso.source.slow_query` gauge, the
  `FlussoSlowQuery` alert (over a 2 m window: the gauge is 0 for a query's first 30 s), the
  dashboard's amber problem; `/readyz` stays 200. A lone connection dying mid-query fails within 30 s
  (keepalive and `TCP_USER_TIMEOUT`, issue #609), as `Ending::Io`: Linux reports the last soft error the socket
  recorded, `HostUnreachable` once neighbour resolution for a probe or retransmission failed (a detached
  Docker network does), else `TimedOut`; the #609 test accepts either. Guards: `flusso-cli`'s `silent_source` e2e (a proxy that goes silent
  without closing, `common::live`'s `PgProxy::silence`; `a_walsender_busy_past_the_silence_keeps_its_stream`
  freezes the walsender), `attentive::tests`, `source_health::tests`
  (`a_beat_on_an_open_connection_tells_silent_from_busy`,
  `a_silence_fails_the_queries_running_and_no_later_one`,
  `a_silence_behind_a_busy_moment_is_found_by_the_next_beat`,
  `a_query_is_reported_as_slow_past_its_limit_and_still_answers`), the daemon's
  `status_reports_the_sources_slow_query`, `attentive::tests`'
  `a_refused_question_is_asked_again_not_silent`, and `sql::tests::live`'s
  `a_connection_silenced_alone_mid_query_fails_within_thirty_seconds` (#609 on the `sql` layer),
  `an_idle_connection_on_a_silenced_route_is_not_lent`,
  `a_silence_closes_the_lent_connections_and_drops_the_idle_ones`,
  `a_connection_that_just_answered_is_returned_and_lent_without_a_test`,
  `a_connection_whose_last_statement_failed_is_tested_on_return`.
- **Built once; grant order is delivery order.** A batch buffers `(Position, ChangeEvent)`s,
  resolves each to `DocumentId`s, dedups, then `build_many` assembles each touched document
  **once** for all sinks. A backfill (a *snapshot*) goes through the same build but is **never
  resolved** (issue #385): it walks each requested index's root keys in pages
  (`DocumentBuilder::keys(index, after, through, limit, scope)`, `engine::KEY_PAGE` = 1,024, the engine
  holding the page's `read_through`; issue #386 stage 3) up to `through`, the index's greatest key read
  once when its walk starts (`DocumentBuilder::last_key`): a row past it got its key after the slot
  existed, so the live stream delivers it, and writers inserting greater keys can't keep a walk going
  (guards: `tests::snapshot`'s `a_walk_ends_at_the_greatest_key_its_index_had_when_it_started`,
  `keyset`'s `a_walk_ends_at_the_greatest_key_it_found_when_it_started`, `keyset_backfill`'s
  `rows_added_ahead_of_the_walk_end_it_where_it_began_and_are_built_once`). Each key is its own
  document of that index (a key with a null part addresses nothing), built once per snapshot. The
  Postgres page is `WHERE key OPERATOR(s.>) $1::<bound>::<key type> ORDER BY key USING OPERATOR(s.<)
  LIMIT n` with `(key OPERATOR(s.<=) $2…) AS within` in the select list (a second range condition in
  the `WHERE` made a generic plan sort every page), on the builder's pool, one statement, no
  transaction (`document/keys.rs`, `query::key_page_query`/`last_key_query`). The operators are the
  primary key index's own btree operators, read from its opclass and written schema-qualified, so the
  index serves the order whatever the search path (a `citext` in `ext` compared as `text` would skip
  rows); a role that may not use their schema gets the bare names and `USING <`, correct but sorting
  each page, warned once per index (guards: `keyset`'s
  `a_key_whose_operators_are_off_the_search_path_is_paged_once` and
  `…_is_walked_through_its_index`, by `pg_stat_user_tables`).
  `ORDER BY` names the key column through its relation (`query::walk_order_column`: a bare name is
  an output column first, and the page selects `key`, `within`, `kept`; guard `keyset`'s
  `a_key_column_named_as_a_page_names_its_output_is_walked_whole`).
  **A walk leaves rows out only into a target created for it (issue #667).** `DocumentBuilder::keys`
  takes a `source::document::KeyScope` and answers a `KeyPage { keys, read_through, ended }`.
  `Documents` on an index with root filters or a `soft_delete` reads one more select-list column,
  `kept`: the document query's own soft-delete predicate and root filters (the `Builder`'s, the
  table aliased `root` as there), `IS TRUE`; its parameters come first, then the cursor
  and the bound. A key not kept is dropped by the source, so nothing is built and no delete written
  for it. `Every`, and an index with neither, read the unfiltered statement, and so does an index
  whose root filters or soft-delete `when` hold a raw fragment (`query::leaves_out_by_raw_sql`): raw
  SQL can change its answer with no change the index resolves (`root.expires_at > now()`), so a live
  upsert written before the walk reaches its row is corrected only by the walk building the row
  (guard `query::tests`' `a_key_page_of_an_index_filtered_by_raw_sql_reports_no_row_as_left_out`). **Never in the
  `WHERE`**: Postgres plans a filter it thinks selective as a scan of the whole table and a sort, per
  page (seen on 16). **Who may ask for `Documents`**: a delete for a row that is no document is what
  corrects a target that already holds documents, so the sink engine sets
  `Request::Backfill.from_empty` only when the staging that asks created the target
  (`Ensured.created`, `Staged::Unseeded.created`) and the walk starts at its first key
  (`SinkEngine::request_backfill`), and the walk reads `Documents` for an index only when every lane
  asking says so (`Walk::reading_every_key_of`). So a walk resumed after a process restart, a
  `backfill = false` sink turned on, an index enabled again, a start after `--skip-backfill`, a
  restored generation, a walk begun by an older binary, a rebuild's attach and a sink that never
  says `created` (stdout) all read every key, as `main`. `from_empty` is the sink engine's own word
  about its target, valid for an in-process stream only. **A page is bounded work** (`keys.rs`'s
  `key_page`): windows (one statement each) until it has `limit` kept keys, the walk ends or
  `limit × WIDEST_WINDOW` (64) rows were read, then it answers with what it has, even nothing;
  `window_for` sizes each window from the rows seen (doubling while nothing was kept, else what the
  rate says the missing keys take; power-of-two pages, seven statement texts), and the next page
  starts at the window the last one would have needed (`walk_windows`, per index). Kept keys past
  `limit` are read again by the next page. The engine's walk follows `read_through`, ends on
  `ended` (never on a short page), gives the key-read permit back between pages, and **moves the
  walk mark over a stretch that kept nothing**: `Snapshot.read` holds an index's read position while
  it has no key buffered, `walk_marks` prefers it, an empty page counts `1/EMPTY_PAGES_A_BATCH` (16)
  of a batch, and `publish_backfill` publishes an item with no envelope carrying the mark, which the
  sink engine lands and records like any other. Live changes still write a delete per change to a row
  an index leaves out (`resolve_change` names every index rooted at the table; `wal`'s
  `a_change_to_a_row_a_root_filter_leaves_out_is_a_delete_in_that_index`). Guards: `keyset`'s
  `a_walk_reads_only_the_keys_whose_rows_are_documents` (ten filter shapes, the raw ones read whole, plain and partitioned,
  pages of 1 to 1,024, against a `build` of every row, and every key under `Every`),
  `a_page_of_a_sparse_walk_answers_after_a_bounded_read` (`pg_stat_statements`), `keys::tests`'
  `a_window_follows_the_rate_of_rows_kept`, `query::tests`'
  `a_key_page_reports_the_rows_the_document_query_keeps` and
  `a_key_page_of_every_key_reports_no_row_as_left_out`, `tests::snapshot`'s
  `a_walk_reads_on_past_pages_that_bring_few_keys_or_none`,
  `a_stretch_that_keeps_no_row_still_moves_the_walk_mark`,
  `a_walk_reads_every_key_unless_every_lane_started_from_an_empty_target`, `tests::resume`'s
  `a_batch_with_no_document_still_moves_the_record`, `tests::staging`'s
  `only_a_target_the_asking_staging_created_is_asked_as_empty` and
  `a_backfill_in_place_after_a_start_that_asked_none_is_not_asked_as_empty`, `wal`'s
  `a_backfill_into_a_target_that_may_hold_documents_deletes_what_its_filter_leaves_out`.
  **An interrupted backfill resumes (ADR 0012 stage 8b, `docs/adr/0012-stage-notes/stage-8b-resume.md`).**
  Each snapshot item carries `Batch.walked` (a `stream::WalkMark`, the source's opaque text of the
  batch's greatest key of that index: `DocumentBuilder::walk_mark`, set in `commit.rs`'s
  `walk_marks`); the sink engine's per-lane `sink_engine/walked.rs` tracker records the landed
  prefix's mark (`Sink::record_walked`, at most every `RECORD_EVERY` = 10 s, a flight holding no
  slot, the lane's `SnapshotComplete` waiting for it; any release of a lane item holds the mark
  for the rest of the walk); staging reads it back (`Sink::seeding`) into `Request::Backfill.after`,
  and forgets it on a `Fresh` source before `prepare` (`forget_walked`). The walk
  (`ingest/snapshot.rs`'s `plan_walk`/`WalkPlan`) starts after the least point and cuts segments
  at the others, ordered by the source (`DocumentBuilder::compare_keys`, Postgres: the key
  index's own `<`); a lane is served from the segment after its point (`Walk::reaches`,
  `Snapshot::lanes_now`), a straddling batch going to the lanes of its last key. Postgres marks are
  JSON with the key and its order (`format_type`, the key index's opclass and collation:
  `keys.rs`'s `WALK_ORDER_SQL`); `resume_after` refuses a mark whose order changed. The OpenSearch
  meta doc keeps `walked {mark, generation}` (partial `_update`, never upserted), read only while
  unseeded and of the active generation; `ensure_index` rewrites an unseeded doc only when it
  creates the generation. Guards: `walked::tests`, `tests::resume`, `tests::snapshot`'s
  `*_resumed_*`/`lanes_at_different_points_*`/`a_point_*`, `keyset`'s
  `a_walk_resumed_after_its_mark_misses_no_row_and_repeats_none` and
  `a_mark_from_another_order_is_never_resumed`, the sink's `seeding` e2e
  `a_backfill_checkpoint_lives_with_its_unseeded_generation`, and the CLI's kill e2e.
  No snapshot spans pages: `prepare` made the slot first, and a page names ids only, each document
  read when it is built. Only a root whose single-column catalog primary key is the declared one is
  paged; any other answers an empty page with a warning (#391). The page future lives in
  `ingest/snapshot.rs`'s `Walk`, not in the `select!`, so a live change winning it drops no page. Resolving it like a live change ran a reverse query per related path and row
  and rebuilt related indexes' parents in every batch a child row landed in. They are published
  *without* a position and *only* to the requesting lanes, ending with `LaneItem::SnapshotComplete`;
  up to `builds` batches build at once on the builder (`[concurrency] builds` /
  `--builds` / `FLUSSO_BUILDS`, default 4 via `daemon::DEFAULT_BUILDS`, at most 32;
  `IngestEngine::with_builds`, default 1; ADR 0012 stage 4, `ingest/builds.rs`), **published in
  grant order** through a reorder queue of at most `2 × builds` slots (`SnapshotComplete` takes a
  slot of its own), so lane order is grant order and live positions only grow. A batch is granted
  only when no running build holds one of its documents (sorted 64-bit id hashes; nothing hashed at
  `builds = 1`), so a later build of a document starts after the earlier one returned, reads newer
  state, and lands later. Live goes first except every fourth contested grant (the counter moves
  only on contested grants); a second live build waits for a full batch. The gate (`ingest/gate.rs`,
  ADR 0012 stage 8a slice 5, rules G1–G9 in the stage note and the module doc) also has a FIFO line per
  kind for the index tasks of 6a/6b (`Gate::acquire`, unused in production until then): the budget asked
  at grant under the gate's lock, a refused waiter keeping its place while the permit goes on, a waiter
  behind an older limit refusal reserving with `Budget::reserve_behind` (no room by the limit), wake-ups
  after the lock is let go (a returned permit wakes only when someone waits, decided under the lock),
  cancel-safe. **A waiter's standing is computed, never a mark another waiter refreshes**: eligibility
  and "behind" are read at each ask from every refusal and the budget's current generation, and while
  any waiter is in a line the budget moves its generation on every add too (`Budget::watch`), so a
  refusal at the current generation is what the budget would answer now. The gate owns its
  budget and asks it itself (`Gate::new(permits, budget)`, `acquire(work, parts)`), only at the
  generation it chose the waiter at (`Budget::reserve_at`: moved since, it chooses again). The gate
  tests run on paused time, where a loop that never yields stops tokio's timeouts too, so
  `.config/nextest.toml` ends each after 30 s in both profiles, and every other engine unit test after
  3 minutes. **Every build goes through the lines** (slice 6a; `Gate::choose` is gone): a grant pass
  (`Gate::pass`) puts each batch ready, with a slot, in its kind's line, asks once and leaves, so G4's
  count and G6 hold for every build; with no waiter in either line it is one hold of the gate's lock,
  nothing joined or woken (guards: `gate::tests`' `a_pass_alone_*`, `builds::tests`'
  `no_build_takes_room_by_the_limit_ahead_of_a_waiter_the_limit_refused`,
  `the_builder_leaves_the_lines_after_each_grant_pass`). Key reads (a page or an index's bound) take
  one shared `tokio::sync::Semaphore` permit, inside the read, from before its query until it returns
  (K1). With two or more builders each read runs on a task of its own (`snapshot::KeyRead`,
  `Walk::reading_apart`, aborted on drop), so a builder that stops stepping its walk (a publish blocked
  on a full lane, a batch waiting on the budget) still gives the permit back and keeps the page on the
  task; one builder reads inline, spawning nothing. A walk reads no page ahead (at most `KEY_PAGE` keys
  held per walk). Planning a resumed walk (`plan_walk`'s `resume_after`/`compare_keys`) takes the same
  permit while some lane has a recorded point, so key reads stay one at a time and the builder's pool
  `builds` + 1. A read panicking on its task panics the run, as inline. Guards:
  `snapshot::tests`' `one_index_stuck_mid_walk_does_not_stop_another_indexs_key_reads`,
  `a_dropped_walk_ends_its_key_read`, `a_walk_holds_one_page_and_reads_no_further_until_it_is_taken`,
  `a_walk_dropped_while_its_read_waits_for_the_permit_takes_no_permit_later`; `tests::builders`'
  `indexes_walk_at_once`, `planning_reads_of_walks_at_once_run_one_at_a_time`,
  `a_stop_mid_walks_ends_every_key_read_and_serves_every_request_next_start`,
  `a_failed_walk_ends_the_run_and_every_other_key_read`, `an_aborted_run_leaves_no_key_read_running`
  (each counts the runtime's alive tasks), `one_index_spawns_no_task_for_its_key_reads`,
  `a_key_read_panicking_on_its_own_task_panics_the_run`; `ingest::tests::walks`'
  `two_backfilling_indexes_share_the_backfill_grants`, `a_walk_blocked_on_a_full_lane_holds_no_other_walks_key_reads`
  (the engine-level K1 case: a builder blocked in a publish mid-read). Guards:
  `gate::tests` (each mutation of the rules in the stage note's table, under the gate's bounds in
  `docs/adr/0012-stage-notes/stage-8a.md`, fails at least one test, but one shown equivalent), `snapshot::tests`'
  `walks_read_one_key_page_at_a_time`. A build is polled once
  where it is granted and spawned only if that doesn't finish it (mocks never spawn); spawned ones
  are awaited through `Flights`. A failed build (or a `Document::Failed` under `stop`) stops
  grants; slots before it are published, nothing from it on, and the run awaits every running build
  before returning the error. The stop and the stream's end `settle`: the buffered live batch once
  its ids are free, then every build, in order. The builder's pool is `builds + 1`
  (`backends.rs`: key pages run beside the builds); changes are resolved on a pool of their own, one
  connection sharing the builder's caches (`PgDocumentBuilder::on_own_pool`, `SourceParts.resolver`,
  `IngestEngine::with_resolver`; ADR 0012 stage 8a). The sink engine keeps that order
  **per document** while it writes several items at once (admission, below), so sinks need no
  versioning. Guards: `ingest::tests` (`random_schedules_keep_every_document_in_order`, seeded,
  `FLUSSO_BUILD_SCHEDULE_SEED` replays; `builds_run_at_once_up_to_the_setting`;
  `a_document_is_never_built_twice_at_once`; `every_fourth_contested_grant_goes_to_the_backfill`;
  `a_failed_build_publishes_nothing_after_it`;
  `a_document_failed_under_stop_publishes_nothing_after_it_and_skip_goes_on`;
  `a_stop_finishes_the_builds_in_flight_and_starts_no_other`;
  `one_build_at_a_time_builds_and_publishes_as_before`, recorded from the serial engine),
  `builds_a_repeatedly_touched_document_once_per_batch`, `snapshots_go_only_to_the_requesting_lane`,
  `tests::snapshot`'s `a_backfill_of_related_indexes_builds_each_document_once` /
  `a_backfill_beside_seeded_related_indexes_writes_them_nothing` /
  `a_backfill_of_one_of_two_indexes_on_a_table_builds_only_that_one` /
  `each_page_follows_the_last_key_the_walk_read`, `engine`'s `keyset_backfill` e2e, and `engine`'s `backfill` e2e
  (`pg_stat_statements`: no reverse lookup; every document once and equal to its `build`; two
  indexes on one table, a self-referencing `has_many`, `soft_delete`, a root filter, seeded
  siblings).
- **Backfill is each *sink's* decision, and requests are at-least-once.** `stage` asks the sink
  `is_seeded` per index and sends one `Backfill` request for the unseeded set (skipped under
  `--skip-backfill` or the sink's `backfill = false`, the stateless-sink opt-out); the ingest
  engine coalesces requests into one snapshot fanned to every requester — it drains what is
  already queued with no wait (every startup request is, since the daemon stages every sink
  first) and holds for stragglers only while some lane has not asked, for at most
  `BatchPolicy::max_delay` (a seeded sibling that never asks costs one `max_delay`; a straggler
  past it gets its own snapshot), on a deadline beside the live work, which goes on meanwhile
  (6b-1b; `coalescing_for_one_index_delays_no_live_change_of_it`) — and acks a request only after its `SnapshotComplete` is
  published (a crash mid-snapshot redelivers it); the sink engine keeps an `outstanding` map of
  requested, not-yet-seeded indexes (each with its request's ticket and target) so re-staging after
  its own restart (and a reindex control for the same index) doesn't ask twice while the index's
  target is the one its backfill was asked for; a backfill cut by a new target is asked for again
  (next bullet). A seeded sibling sees nothing. The channel adapter therefore keeps
  a **ticketed in-flight ledger** per lane: several deliveries can be outstanding, each acked by
  ticket; a nacked or dropped-unacked delivery is marked due by its own ticket and redelivered alone,
  due ones in lane order, never the deliveries still in flight beside it, so a released delivery can
  follow later acked ones: the sink engine's admission keeps document order (issue #395; guards
  `releasing_one_delivery_redelivers_only_that_one`, `released_deliveries_come_back_in_lane_order`).
  A release wakes a `recv` already waiting (the channel's `Notify`, registered before the ledger is
  read), which hands the released delivery back first (review of #456; guards
  `a_dropped_request_wakes_a_recv_already_waiting`, `a_nack_or_a_drop_wakes_a_recv_already_waiting_in_lane_order`). (A single redelivery slot
  made the coalescing loop receive the same request forever — the OOM behind the first attempts.)
  Guards: `an_unseeded_sink_requests_a_snapshot_then_marks_seeded`, `a_seeded_sink_requests_nothing`,
  `backfill_false_makes_a_stateless_sink_live_only`,
  `concurrent_requests_for_the_same_index_coalesce_into_one_snapshot`,
  `a_backfill_with_every_lane_asking_starts_without_waiting`,
  `a_straggling_reindex_request_within_max_delay_joins_the_snapshot`, the daemon's
  `unseeded_sink_is_backfilled_without_touching_its_sibling`.
- **A backfill whose target changed can't seed it (issue #428).** Each `Request::Backfill`
  carries a `stream::Ticket`, numbered up per sink engine (from one in each process: enough for an
  in-process stream; one that outlives the process needs tickets unique across processes); the
  ingest engine answers a lane's requests in one snapshot under the greatest ticket it serves, on
  every snapshot `Batch.ticket` and the `SnapshotComplete { index, ticket }`. `Sink::ensure_index`
  answers `Ensured { target: Option<TargetId>, created }`: the **identity** of the target the index
  now writes to (OpenSearch: the generation's `index.uuid`), which a target created anew (deleted,
  auto-created, restored) never shares. `outstanding` keeps, per index, `Asked { ticket, target, cut }`.
  `step` compares right after `ensure_index`, before any other fallible step (`check_target`): another
  identity, `created` when either side names none, or any `Step::Restage` (it only runs after a write
  found the target missing) **cuts** the backfill. The cut is sticky until a fresh request is
  published (`request_backfill` replaces the entry), so a staging that fails after finding it (a
  failed `forget_walked` or publish, `ensure_index` failing after it created, another index failing
  in the same `each_index`, a restage failing before a run failure) loses nothing; and identity
  alone catches a target the failed attempt never reported. While cut, `answers` is false: no item
  of the old request records a walk mark, its `SnapshotComplete` is acknowledged without seeding
  (`superseded`), and every `stage`/`restage` asks again (`ask_again`: forget the checkpoint, request
  from the first key for the current target). The old snapshot's remaining pages are still written
  (each a build in lane order, so never a step back; the fresh walk repeats them). A seed the sink
  refuses with `SinkError::TargetChanged` puts its `SnapshotComplete` back and stages the lane again
  (`Held::Missing`), which cuts. A seed the sink refuses with `SinkError::RetireBlocked` (#479: the
  new generation is built but the old one can't leave the aliases: OpenSearch answers a
  `cluster_block_exception` naming it, `403` under `index.blocks.read_only`, `429` under
  `read_only_allow_delete` by any `_aliases` form; `generations.rs`'s `retire_blocked`, never busy,
  never retried; each `index [x] blocked by:` segment read on its own, only when every index named is
  one the seed retires, never the new generation) puts the completion back and parks the lane `blocked`
  on it (`retire_blocked_reason`: the new generation as built, the old one, the block, the exits in
  order of harm; a delete is offered only when every named block allows it, and says it takes reads of
  the index offline until the next probe, since the aliases go with the old generation). It covers a
  block on the old generation only: a node-wide flood stage also blocks the new one, whose backfill
  writes are refused as busy, so the sink restarts as on `main` before any seed. The completion is the lane's probe:
  `runnable_complete` runs a parked lane's only once its probe is due; a landed seed opens the lane. The
  run never fails for it; a stop probes it once more, then acknowledges it unseeded (`lock_skipped`).
  Under `read_only_allow_delete` an operator's `DELETE` of the old generation lets the next probe seed
  (spike B1: only a plain `DELETE` passes that block); flusso deleting it itself is the owner's open
  call. Guards: `tests::seeding`'s `a_seed_refused_by_a_blocked_old_generation_*` and siblings,
  `generations::tests`' `a_seed_refused_by_an_old_generations_block_is_retire_blocked`, `reindex`'s
  `spike_b1_*` and `a_seed_past_a_read_only_*` live cases, `lane_parking`'s
  `a_reindex_past_a_read_only_generation_parks_its_seed_until_the_block_is_lifted`. A
  restage resets the lane's `Walked`; a walk ends at its `SnapshotComplete`'s lane order
  (`Walked::ended`, boundaries recorded at receive), keeping the next walk's items the run read ahead;
  a held walk keeps none of its items and tracks none that arrive (binary search by lane order), and
  a release of an item it never held (a live one) holds nothing. **The OpenSearch sink** records the
  generation's `index.uuid` in its meta doc at creation (an older doc gains it on the next
  `ensure_index`); `ensure_index` finding an **unseeded** generation under that name with another
  uuid (deleted, then auto-created dynamically by a write under the default `action.auto_create_index`)
  deletes it and creates it strict and empty, without a checkpoint, answered as created, unless the
  hash alias serves it (no write auto-creates a generation with the alias on it; a seed killed between
  its alias move and its marker can leave a uuid of a number taken again since): that one is the
  generation reads see, kept, its uuid recorded in place of the stale one (`adopt_uuid`; guard
  `an_ensure_keeps_the_generation_reads_see_under_another_uuid`, the world's
  `an_ensure_never_deletes_the_generation_reads_see_under_a_number_taken_again`); a seeded one
  with another uuid was replaced outside flusso (a restore, or a recreate by hand: seeded writes use
  `require_alias`, and flusso's own staging can't leave one) and is adopted as it is, served as seeded
  even if empty; before creating a generation the meta doc is written unseeded naming no uuid, and the
  uuid recorded only after the create, so a failure in between never leaves "seeded" or an old uuid
  beside the new, empty generation (the next staging adopts it unseeded); `mark_seeded`
  answers `TargetChanged` for a generation missing or with another uuid. An unseeded generation with
  another uuid (auto-created by a write after a deletion) is deleted by the next staging and recreated strict: that
  is the decided handling of an impostor, with no write alias per unseeded generation (stage 9 note §17). The fence stays
  `Backfilling` (or `Rebuilding`) until the fresh seed; a reindex control is still ignored while
  outstanding; a stop after the cut skips as before; other lanes of the snapshot answer their own
  tickets. Guards: `tests::gone` (both engines over a sink keeping generations: deleted mid-backfill,
  a second deletion during the fresh one, deleted while the sink engine restarts, (a) a failed forget
  and (b) an `ensure_index` failing after it created, a restart with the target intact asking nothing
  more, a reindex racing it, an auto-created impostor refused at its seed; by hand: the stale and
  repeated completions, a stop after the cut, (c) a cut beside another index failing to stage, (d) a
  restage failing before a run failure; ingest: one walk answering two requests under the later
  ticket, also a resumed one with a fresh one), `walked::tests` (read-ahead, a held walk keeps
  nothing, a release never received), and the sink's `reindex` e2e
  `a_generation_deleted_mid_backfill_is_staged_as_created_without_its_checkpoint` and
  `an_auto_created_generation_is_never_seeded_and_is_replaced_by_a_strict_one` (auto-create on),
  `a_seeded_generation_recreated_by_a_staging_that_then_failed_is_never_served_seeded`. A lane's
  `SnapshotComplete` waits while the lane is being staged again, not while it is parked (a stop that
  skips a parked lane's refused page lets the completion behind it run: `parking`'s
  `a_parked_lanes_completion_runs_once_a_stop_skipped_the_page_in_front`).
- **A sink's indexes are staged concurrently (issue #398).** `SinkEngine::each_index` runs one
  `Step` per index, `STAGE_CONCURRENCY` (8) at once, each index's own steps in order; the `Sink`
  port allows `ensure_index`/`is_seeded`/`reindex` at once for different indexes, never for one,
  and beside a `write`/`mark_seeded` of other indexes only (stage 9's restaging lane). After a failure no further index is started (a
  hanging cluster would cost a timeout per wave), the ones in flight finish, and
  `EngineError::Staging` names every failure seen; the daemon retries the whole stage. A reindex
  control stages the same way, each index once even when named twice. `validate_indexes` checks `VALIDATE_CONCURRENCY` (4) indexes at
  once, reported in index order. Guards: the engine's `tests::staging`, the daemon's
  `every_index_of_every_sink_is_staged_before_the_source_prepares`, `validation::tests`'
  `indexes_are_checked_concurrently_and_reported_in_order`, the OpenSearch `reindex` e2e's
  `many_indexes_staged_at_once_each_get_their_own_generation` (24 at once on a fresh cluster).
- **A live stream that ends still drains queued requests.** The ingest engine returns `Ok` only
  once the live stream ended *and* no snapshot is active *and* the request consumer is empty, so
  a sink that staged its backfill before the ingest engine started is still served.
- **A stop is a graceful drain, not an abort (issue #371).** `engine::Stop`, handed to the ingest
  engine (`with_stop`) and the supervisor by the daemon, is checked between the live stream's items
  (the reader's `next_live` polls it before the stream, its `drain_ready` stops at it, then the builder
  waits for the reader's end before settling: the barrier of slice 6a), never by aborting a task. Once
  requested: the phase is `stopping` (not ready; `DaemonControl::reindex` → `ControlError::Stopping`);
  nothing more is read and no request served; a snapshot in progress is dropped unacked (the sink
  re-requests it on the next start, a backfill being idempotent), and a sink engine handed the stop
  (`SinkEngine::with_stop`) acks snapshot batches still waiting on its lane unwritten (the writes in
  flight finish) and skips their index's `SnapshotComplete`, so it isn't marked seeded with documents
  missing (the empty caught-up write before the ack that leaves the engine idle makes a `Deferred`
  position searchable: the last live write ran with snapshot batches still queued, guard
  `a_deferred_sink_still_refreshes_when_skipped_snapshot_batches_follow_the_last_live_one`);
  the buffered batch is published as a
  normal commit; `engine::drain_lanes` (the same drain `supervise` runs when the stream ends) waits until
  every lane is acked, confirming what landed as it moves; then `ChangeCapture::close_live` (Postgres:
  `Positions::request_close` → the stream loop hands `confirmed_lsn` over, `Replication::close` waits until
  a status update carried it, then stops the worker: stopping first would skip the update, the worker
  checks its stop before a due status; with nothing confirmed past the stream's start position, which
  the slot already holds, it stops at once) and the engine polls the stream to its end. A close that
  couldn't hand the position over (no status update in 5 s, `Replication::close` → `false`) ends the
  stream with `the final position was not confirmed to the source`, as does a stream that doesn't end
  within `CLOSE_WAIT`: the run fails, so the stop exits 1, never 0, with the position unconfirmed
  (guards: `a_close_whose_final_position_never_reaches_the_server_ends_the_stream_with_an_error`,
  `a_stop_whose_final_position_never_reaches_the_source_fails_the_run`). A stalled sink holds
  the drain (confirmation follows the slowest lane); the caller's deadline bounds it. After it the supervisor
  waits on `Fence::settled` only while a `/wait` on `searchable` is open, so a stop nobody waits on
  doesn't sit out a `Within(refresh_interval)`. A stop during staging ends before `prepare`: the daemon's first
  staging looks at the stop first and again after (`biased`), and the ingest engine checks it before the source's first
  `prepare` (`has_prepared`: a run restarted after going live still prepares and opens, its stream being how the final
  position is handed over; the note's X22); an ingest engine that fails while stopping is not restarted. Guards: `engine` `tests::stop` (a stop raised mid-burst
  ends the batch there, `drain_ready`'s check; mid-build batch
  published and flushed by every sink, final confirm before close; nothing read after the stop; an
  abandoned snapshot re-served; queued snapshot batches skipped, their index left unseeded; a stalled
  sink; a stop before the run), `daemon` `tests::stop`
  (staging, `stopping` + refused reindex, searchable waiter vs none), `source-postgres`'s
  `a_close_hands_over_the_confirmed_position_then_ends_the_stream_without_a_change`, and the
  `flusso-cli` `shutdown` e2e (steady writes: everything at or before `confirmed_flush_lsn` indexed, a
  restart rewrites no `_version`; a paused OpenSearch: exit 1 at the deadline naming the sink, a
  restart converges; a fence position answered by the next process at both levels;
  `random_stops_under_writes_converge_after_a_restart`, seeded, `FLUSSO_STOP_SEED` replays: stops at
  random points of a backfill and live writes, then the index must equal the table).
- **…but a seed is only as good as the stream behind it (issue #120).** Run order is
  `source.continuity()` → stage every sink (`ensure_index` all, on `Fresh` `reindex` +
  `ensure_index` every still-`is_seeded` index, request backfill) → `source.prepare()` (the
  ingest engine's first act) → serve requests + live. `continuity` is **read-only** (Postgres:
  does the slot exist?); `prepare` creates the resume point. **The order is load-bearing twice**:
  rebuilds are staged *before* `prepare` creates the slot (a crash in between comes back `Fresh`
  and re-stages) and `prepare` runs *before* any snapshot (a write no key page sees is in the
  stream). The daemon enforces it by finishing every sink's first `stage` before
  spawning the ingest engine. Only *seeded* indexes are rebuilt (#121). **An unseeded
  index starts empty under `Fresh` (issue #667):** before the rebuilds, `empty_unseeded` runs
  `Step::Empty` (`Sink::start_empty`, `Records::start_empty_as` stamped, no default on `Records`; `Sink::start_empty`'s default: nothing to do) for
  each unseeded index whose target this staging didn't create (`Staged::Unseeded.created`), then
  ensures it again; a backfill builds only rows that exist, so a document the target kept of a row
  deleted while the slot was gone would stay (as on `main`), and the target created here is what
  lets the walk leave rows out (`from_empty`, above). OpenSearch (`stage_empty`): an unseeded marker whose generation may hold a
  document (refresh, `_count`; missing: no; uncountable: yes) is rewritten to the next generation
  (`rewrite_marker`, gaps kept), reads stay where they were, the seed sweeps the old one; the lane
  is announced rebuilding and marked as writing unseen. Not on a `backfill = false` sink, and not
  under `--skip-backfill`, where staging warns only: the next start, `Resumed`, backfills the
  unseeded generation in place and reads every key, so only documents of rows hard-deleted during the
  lost stretch stay until a reindex, as on `main` (the manual's dropped-slot page says so). Guards: `tests::staging`'s `a_fresh_source_starts_an_unseeded_index_from_an_empty_target`,
  the sink's `reindex` e2e `an_unseeded_generation_holding_documents_is_left_for_an_empty_one`,
  `pipeline`'s `restart_backfills_an_unseeded_index_from_empty_when_the_slot_was_dropped` (fails with
  `empty_unseeded` off). Both trait methods are required. The sink-side half: the OpenSearch
  `ensure_index` retracts a seeded marker whose generation index is missing; while running,
  seeded writes go through the hash alias with `require_alias`, so a deleted generation is a
  write-wide `Err` and the restart re-stages it (#123). Its `reindex` no-ops while unseeded and
  `mark_seeded` drops every non-active generation (#121): refresh, `refresh_interval` restore and
  the holder/generation lookups run at once, then one atomic `_aliases` call moves both aliases
  and `remove_index`es the stale generations (refused: re-read, hash alias alone), then the marker,
  last (#354, #410). `ensure_index` creates a first generation with its aliases in the create
  request, a rebuild's bare (#403). `mark_seeded` is safe for several indexes at once beside other
  indexes' writes (one meta doc per index, disjoint aliases). Guards: `seeding` e2e (behind a
  fault proxy: request order, a crash after every request, `several_indexes_seed_at_once_*`;
  `docs/adr/0012-stage-notes/seed.md`). Guarded by the
  engine's `fresh_source_*`/`skip_backfill_with_a_fresh_source_*` unit tests, the daemon's
  `fresh_source_rebuilds_seeded_sinks_before_preparing`, the sink's
  `deleted_generation_is_recreated_and_reported_unseeded`,
  `generation_deleted_while_running_is_reported_missing_and_is_rebuilt`, the `lane_parking` e2e's
  `a_generation_deleted_mid_run_is_staged_again_alone`,
  `a_second_reindex_while_rebuilding_stages_nothing`, `mark_seeded_sweeps_an_orphan_generation` e2e, the Postgres `continuity` e2e,
  and the two `restart_*` cases in `engine`'s `pipeline` e2e.
- **An unseeded OpenSearch generation loads, and is seeded only if no primary restarted (issues
  #662 to #664).** `sink-opensearch`'s `loading.rs`, behind `backfill_tuning` (default on) and
  `OpensearchSink::with_backfill` (the CLI passes the sink's `backfill` and not `--skip-backfill`;
  `loads()` is both). A generation is **created with its configured settings** (the create body is
  unchanged), then `enter_loading`, in this order: read the primary terms (one `GET
  _cluster/state/metadata,routing_table/<index>` with a `filter_path`, `cluster:monitor/state`: the
  terms and whether each primary is started), read its durability, **flush it** (the seed's flush
  needs `indices:admin/flush`, which no earlier version used: asked while the index is empty), write
  the terms into the seed marker (`loading: {generation, primary_terms, lost, left}`, every key written since the partial `_update`
  merges objects,
  scoped by generation, trusted only while the marker's uuid is the live one), then one `PUT
  _settings`: `index.translog.durability = async`, `index.translog.flush_threshold_size` of `1gb`
  (the user's when larger), `index.number_of_replicas = 0` (left alone under
  `index.auto_expand_replicas`). The baseline before the settings, so a crash leaves a baseline with
  no loading settings, never the reverse. **Entering never fails for what the cluster refuses**
  (`Unanswered::Refused`: a `4xx` other than `408`/`429`): a refused state read or flush, or refused
  loading settings (`put_loading`: OpenSearch refuses a settings update whole; the baseline is
  cleared), leaves the configured settings and a warning; a `5xx` or transport failure fails the
  staging, which is retried. **The marker alone says a generation loads**, never its live settings:
  one with no baseline is judged `Enter`/`Live` with no request, so an `async` durability from an
  index template or an operator restarts no backfill, and `enter_loading` leaves such an index
  untuned (unless `index_settings` names `async`). So every whole-marker write that puts the marker
  back on a generation keeps its `loading` (`plan.rs`'s `detaching_from`, `put_back`, `restored`;
  `rewritten`, for a generation created anew, drops it). **Never a generation readers rely on**:
  `ensure_generation` enters an existing unseeded generation the hash alias serves only while it is
  untouched (`untouched`: no `walked` checkpoint and a `_count` of 0 after the staging's refresh, as
  a first generation whose creating staging failed before its baseline; a count that can't be read
  is not empty), else logs at `info` and leaves it (a live-only index later run with backfill on, one
  keeping a gap, each only once it holds documents: an empty one keeping a gap is tuned until the
  reindex of its rebuild restores its settings); the first generation loads at its creation and resumes through its baseline. **A generation the marker leaves gets its configured
  settings back first** (`restore_settings`, no flush: a replaced first generation that keeps serving
  reads, `stage_reindex` over a marker with a baseline, and `stage_empty` leaving an unseeded
  generation that holds documents under a fresh slot, #667, whose rewritten marker drops the
  baseline and whose new generation loads as a created one; guard `seeding`'s
  `a_loading_generation_left_for_an_empty_one_gets_its_settings_back`). **The seed** (`finish_loading`, only when
  the target loads, before the refresh and any alias move) and a run that does not load share one
  order (`leave_and_compare`): `PUT _settings` back to the configured values (the user's
  `index_settings`, else `request`, `null`, `number_of_replicas`), `POST _flush` that must fail on
  no shard, the terms read **after** it; then the seed writes `Baseline::Left` (`left: true`:
  `judge_loading` answers `Live` for it, so a seed that then fails or parks on `RetireBlocked` never
  tunes the complete generation again and its replicas are copied once; the seed's whole marker
  write drops the field) and a take-back clears the baseline; a term that moved or a primary
  not started is `SinkError::TargetChanged` at the seed (the #428 path: completion put back, lane
  staged again), an unreadable one `SinkError::Read` (a refused read names the permission and the
  option, a failed one says it is read again), never a seed. Replicas are not waited for.
  **Staging** (`judge_loading` → `Judged`): a loading generation whose terms hold keeps loading
  (checkpoint kept; where the durability is no longer `async`, a seed or take-back cut short after
  its settings, it is flushed and its terms compared again before the loading settings go back,
  since a refused `PUT` there drops the baseline; with `async` in `index_settings` the durability
  never tells whether the loading settings are on, so every staging of such a loading generation
  flushes, compares and sets them again); one whose terms moved is
  **replaced, never refilled** (a lost delete would leave its document): deleted and created again
  under its name, or, when the hash alias serves it, left serving while the marker moves to the next
  number; both answer `created`, which cuts the backfill and its checkpoint. A run that does not load
  takes the settings back in the seed's order; on lost writes it can't rebuild, so it marks the
  marker `Baseline::Lost` and keeps the generation, which the next run that backfills, or a `reindex`
  (`stage_reindex` moves such a marker), replaces; with the option off a refused terms read counts as
  lost. A primary not started at entry leaves the configured settings. A closed and reopened index or
  a restore moves the terms too: a rebuild nobody needed, accepted. Not covered: a lane detached
  while its first generation loads keeps the loading settings on it until its rebuild's seed (no
  threshold detaches yet). Guards: `loading::tests` (bodies, restore targets, order, each refusal,
  `an_async_durability_flusso_did_not_set_is_never_taken_for_loading`,
  `a_run_that_does_not_load_compares_the_terms_only_after_its_flush`,
  `a_generation_resumed_after_a_cut_short_seed_is_flushed_and_compared_first`,
  `a_generation_that_left_loading_is_never_tuned_again`,
  `only_an_untouched_generation_reads_see_may_still_load`, over the detach stub),
  `plan::tests`' `a_marker_put_back_on_a_loading_generation_keeps_its_baseline`, `seeding`'s
  `a_generation_loads_until_its_seed_restores_and_flushes_it`, the loading variants of the two crash
  matrices, `a_generation_whose_primary_was_allocated_again_while_loading_is_never_seeded`,
  `a_restart_mid_backfill_replaces_a_generation_whose_primary_was_allocated_again`,
  `a_run_that_does_not_load_gives_no_loading_settings_and_takes_them_back` (also: a generation reads
  see is tuned while empty, never once it holds documents),
  `a_generation_whose_seed_could_not_finish_is_not_tuned_again`, `a_first_generation_replaced_at_a_restart_serves_reads_with_its_configured_settings`,
  `an_index_template_setting_async_durability_never_restarts_the_backfill`, and `lane_parking`'s
  `a_primary_allocated_again_during_a_backfill_builds_the_index_again` (both engines). Manual:
  `docs/src/reference/sink-opensearch.md` ("Backfill tuning").
- **Reindex is an operation on one sink, no restart.** `DaemonControl::reindex(index,
  Option<SinkName>)` sends `SinkControl::Reindex` to the targeted engines; once its writes in flight
  returned (no new write starts meanwhile) each stages `reindex` + `ensure_index` and sends a fresh
  `Backfill` request (guard `a_reindex_waits_for_the_writes_in_flight`). Untargeted sinks
  are untouched; "all" coalesces into one snapshot; a `backfill = false` sink ignores it. The
  `Envelope` a sink receives is the ingest engine's one build, shared: `Batch.envelopes` is an
  `Arc<[Envelope]>`, so publishing to every lane and the channel's redelivery ledger copy no
  documents, and nothing downstream mutates it — an emitting sink stamps its own `SinkName`
  as it writes (`sink` on the wire; the stdout sink takes its name at construction), `position` serializes as the opaque `seq` string, and `Envelope<D = GenericValue>` is
  generic over the document so a consumer deserializes an emitting sink's output as the same
  type. Guards:
  `reindex_control_stages_and_requests_a_snapshot_without_restarting`, the daemon's
  `reindex_operation_targets_one_sink`.
- **Built documents are held within a byte budget (ADR 0012 stage 5).** `[concurrency] max_built_mib`
  (`--max-built-mib` / `FLUSSO_MAX_BUILT_MIB`, 16..=1,048,576, default 512 via
  `daemon::DEFAULT_MAX_BUILT_MIB`, the owner's call after 64 was tried: `stage-5.md` "The default"; never in the lock) is an `engine::Budget` the daemon hands the ingest
  engine (`IngestEngine::with_budget`; without one nothing is counted) and `/status` (`memory`). **Shared
  per index since ADR 0012 stage 8a slice 4**: with two or more indexes with lanes, one index holds at most
  `[concurrency] index_budget_share` of it (`--index-budget-share` / `FLUSSO_INDEX_BUDGET_SHARE`, default
  0.5 via `daemon::DEFAULT_INDEX_BUDGET_SHARE`; refused outside (0, 1], `nan` included, by the one judge
  `daemon::index_budget_share` that `check`, `build`, `run` (`lay_index_budget_share`, flag > env > file)
  and `Daemon::start` share, naming where the value came from; never in the lock); with one index nothing
  changes. Every count lives under one lock (`Budget::admit` decides, `Budget::reserve` checks and adds in
  one step), so many reservers never pass the limit together; every release bumps a generation and
  `notify_waiters` outside the lock, and a waiter passes the generation of its refusal to
  `Budget::released_since` (no lost wake-up). A grant estimates per index (ids × a running average per
  index and kind) in `Builds::choose`, admits, lets the gate pick, then reserves: a backfill batch fits
  whole or not at all, and so does a live batch (one index per builder, 6b-1c; slice 4's deferral is
  gone): an index the budget refuses holds only its own builder, which folds. Rules (`budget.rs`'s module doc): 1 total ≤ limit, 2 backfill ≤ half, 3 an index's **live** bytes
  ≤ its share (its backfill bytes don't count, so an index's backfill or reindex leaves its live stream
  `main`'s room), 4 backfill holding nothing gets one batch, 5 an index holding no live bytes gets one live
  batch whatever 1 and 3 say (so one stuck index, a parked lane at its share for hours, leaves the others
  building until it has `2 × max_changes` documents waiting, then reading stops for all as before; 6b-2
  lifts that; live holding nothing takes every index). Total ≤ limit + one live batch per index + one backfill
  batch + settle slack; one index's live batch is take-all, up to about `3 × max_changes` changes'
  documents with two or more indexes (a per-index cap would register a step while documents of it still
  wait). Indexes are offered oldest waiting first and the first refused by the limit stops younger ones
  **holding live bytes** from taking room by it (no starvation by small batches; rule 5 is never held back).
  A live wait (`flusso.memory.refused`/`wait`) lasts while any builder is held (`Waits` keeps the held
  builders: overlapping holds of several are one wait, counted once); whether a hold was counted
  belongs to the engine (`builds::Waits`), its clock to the engine run: a run that ends reports its open wait
  up to then, and the next run's refusal of the same hold starts a new clock without counting again. Each index's settled `Charge` rides only that
  index's lane items. A candidate the budget can't fit is not admissible, so the gate's every-fourth
  counter doesn't move, and the loop waits on `Budget::released_since` (`ingest.rs`'s release arm;
  `settle` waits too). The build future
  walks its documents (`budget::document_bytes`, B-tree nodes not entries; `tests/heap_walk.rs` holds it
  to a counting allocator within 0.8–1.2) and the reservation settles to that, at least `FLOOR` (1 KiB).
  The `Arc<Charge>` rides every lane's piece as `stream::Batch.hold` (an opaque `Hold`, serde-skipped,
  equal to any other), so the bytes return when the last copy drops: every lane acknowledged and no
  ledger can redeliver. Rules: total within the limit, backfill within half, an index holding no live
  bytes always granted one live batch (rule 5) and **an index holding no backfill bytes one backfill
  batch** (rule 4, per index since 6b-3: one walk on a parked lane keeps backfill's half for as long
  as it is stuck, and every other walk still goes on; guards `an_index_holding_no_backfill_bytes_gets_one_backfill_batch`,
  `ingest::tests::walks`' `a_stuck_index_walking_does_not_hold_a_healthy_indexs_walk`,
  `a_stuck_walk_at_the_limit_holds_no_healthy_walk_whose_batches_pass_half`), so a batch
  larger than the budget builds alone; held stays within the limit plus each in-flight build's
  **actual** batch and one live and one backfill batch per index (a grant is checked against its
  estimate, then settles to what it built). `[stream] capacity` / `--queue-capacity` are deprecated
  (load, warn, ignored); `ChannelStream::from_config` gives lanes `LANE_BACKSTOP` (1,048,576) items,
  which the floor keeps from binding (`ChannelStream::new` keeps an explicit capacity for tests).
  Metrics `flusso.memory.built{work}`, `flusso.memory.refused{work}` (once per wait) and
  `flusso.memory.wait{work,wake}` (each wait's length and the event that ended it: `Observer::on_budget_wait`,
  `Wake`; the loop marks each grant's wake with `Builds::woke`; guard
  `every_budget_wait_ends_on_a_release_not_the_tick`, which fails with the release arm off; `flusso-bench`'s
  attribution lists them per phase). `run` warns
  when the budget alone reaches the cgroup limit or host memory (`apps/cli/src/memory.rs`, Linux files, best effort). Guards:
  `budget::tests`, `ingest::tests`' `random_schedules_under_a_tiny_budget_stay_within_it_and_finish`
  (held ≤ limit + each build's actual batch at every write, every byte back at the end),
  `a_stalled_sink_paces_builds_and_they_resume_when_it_does`,
  `live_keeps_room_beside_a_backfill_holding_its_half`, `a_batch_bigger_than_the_budget_still_builds`,
  `a_batch_redelivered_after_a_failed_write_gives_its_bytes_back_once_written`,
  `one_bursting_index_of_three_holds_its_share_and_the_others_build`,
  `a_deferred_index_is_never_counted_committed_before_its_documents_land`,
  `an_index_held_past_its_waiting_bound_is_exempt_and_the_reading_goes_on`,
  `random_schedules_over_three_indexes_with_one_bursting_stay_within_their_shares` (sink stalled for a
  second; each index's live bytes ≤ its share plus one batch at every write, which fails with the share off),
  `an_index_held_at_its_share_is_one_wait_however_many_builds_pass_it`,
  `an_index_backfilling_behind_a_slow_sink_keeps_both_live_streams_building` (`orders`' live documents
  built before its backfill completes), `a_parked_index_at_its_share_leaves_a_healthy_index_writing_for_ten_minutes` (lanes as large as
  a deployment's), `a_hold_across_an_engine_restart_is_one_wait`,
  `a_wait_open_when_an_engine_run_ends_is_reported_up_to_that_moment`, `budget::tests`' rule and bound tests, the daemon's `tests::budget`, the CLI's
  `index_budget_share` binary; every `ingest::tests` deployment with a budget asserts it returns to zero
  (`Deployment::assert_released`), and `Budget`'s `Drop` asserts no index is still counted.
- **A lone change on a quiet stream is committed at once (issue #135).** `BatchPolicy`
  (default 256 changes / 50 ms; `flusso.toml`'s `[batch]` table `max_changes`/`max_delay_ms`,
  laid over the defaults by the daemon; `--batch-max-changes`/`--batch-max-delay-ms` +
  `FLUSSO_BATCH_*` override at run time, never baked into the lock) controls batch grouping:
  the reader's `drain_ready` reads every change the stream has ready (`now_or_never`) while its run
  `is_open` (not full, deadline not passed), and the run goes to the builder the moment the stream
  would block (the builder joins queued runs into a batch as `main`'s open run gathered them), so a burst fills batches for
  at most `max_delay` while a trickle never waits it out. Grants are event-driven (a buffered change,
  a landed build, a budget release, the snapshot taking keys); there is no deadline arm: a batch past
  its deadline only stops taking changes, and is granted when the gate allows. `max_changes:
  1` reproduces a write per change. The coalescing wait for further requests is `max_delay`. Guards:
  `a_lone_change_on_a_quiet_stream_commits_without_waiting`,
  `max_delay_caps_a_batch_while_changes_keep_arriving` (both on a channel-fed `MockSource::fed`
  whose live stream stays open and pending).
- **Several writes per sink, one document at a time (ADR 0012 stage 2).** A sink engine writes up to
  `writes` lane items at once (`[concurrency] writes`, `--writes` / `FLUSSO_WRITES`, default 4
  `daemon::DEFAULT_WRITES`; `SinkEngine::with_writes`, default 1; `Config.concurrency` is
  `#[serde(skip)]`, **never in the lock**, so `run --locked` takes the flag, env or default). It takes
  an item from the lane only to use it (a free write slot, or a live item to find behind backfill)
  into a **window** of at most `LOOKAHEAD` (32) waiting items, so a sink holds at most `writes + 32`
  delivered items beside the lane's `capacity` (`sink_engine/writes.rs`; `wants_more`). **A write of
  more than `POLLED_HERE` (16) documents runs on a task of its own** (issue #656, `launch`): rendering,
  the request and reading the answer happen there, up to `writes` at once on other threads, and the
  run awaits the task as a flight, so everything decided when a write returns stays on the run's task,
  one write at a time; `Aborted` aborts the task when the run is dropped (it ends at its next wait) and
  re-raises a write's panic on the run's task; the task carries the run's `sink.run` span when the
  write's own debug span is off, so what the sink logs there names its sink. A smaller write is polled by the run at once, and one
  that completes on its first poll is handled there: a task is two hops per write, more than a few
  documents' work, and one hop per write is what failed the gate at `live_drain_held/sinks2/1` before
  (guards: `tests::tasks`' `a_write_of_many_documents_is_never_polled_on_the_runs_task`,
  `a_small_write_is_polled_by_the_run_and_costs_no_task`, `a_dropped_run_leaves_no_write_running`,
  `a_write_panicking_on_its_own_task_panics_the_run`, `a_write_on_its_own_task_reports_the_time_it_took`,
  `a_write_on_its_own_task_logs_under_the_runs_span`;
  the seeded schedule runs its four-write schedules again with every write on a task,
  `SinkEngine::with_every_write_on_a_task`). A flight still running
  waits in `sink_engine/flights.rs`'s `Flights`, polled only when its own waker fired: `FuturesUnordered`
  woke the run after every all-pending pass, an empty wake-up per waiting write that failed the gate
  at `live_drain_held/sinks2/1` (guard `a_pass_that_leaves_every_future_pending_does_not_wake_the_run`); `grant` stops
  once a write that returned at its first poll fails the run. **An acknowledged item's documents are
  freed by the sink engine's task, with the lane's ledger unlocked** (issue #658): the acknowledgement
  drops the lane's copy of the batch, the last one, so its document trees are freed there; the channel
  adapter's `Channel::ack` takes the entry out under the ledger lock and frees it after unlocking
  (guard: the channel's `an_acknowledged_item_is_freed_with_the_ledger_unlocked`). **Don't move that
  free to another task**: tried in PR #672, it put the frees on another thread than the one that ran
  beside the next build, and CI's gate read `live_drain_held/sinks1/256` +71% and `snapshot/rows` +82%
  (allocator contention with the ingest engine's builds; base and PR both on `162d049e5`). While there is room the `select!` awaits the lane's `recv` (the
  wake-up for the next item), through `next_delivery`, which makes the boxed `recv` future only when
  polled (`select!` evaluates a disabled branch's expression too); between waits, `fill` takes what
  is queued only when `is_empty` says something is (the channel answers from atomics, its due count
  and the queue's capacity, never the ledger lock the ingest shares; an acked handle takes no lock
  on drop; guard `only_a_handle_dropped_unacked_is_redelivered`). With nothing waiting and no room the
  run waits only on the landing write, a control message and a due position (the lane, a stop and the
  idle tick can't matter there; guards `a_reindex_taken_before_a_failed_write_is_staged_after_the_restart`,
  `a_stop_during_the_only_write_still_skips_the_backfill_behind_it`). **Admission**: an item starts
  only when no earlier unfinished item (in flight, or waiting ahead of it) shares a document
  (`(index, id)` hashed to `u64`, only when a comparison is needed: nothing in flight and one kind
  waiting grants the front item unhashed; a collision only holds an item back). Unfinished means
  unacknowledged: an item written and waiting for its lane's empty caught-up write (`Refreshing`) is
  redelivered if that write fails, so it holds back later items sharing its documents until it is
  acknowledged (guards: `tests::refresh`'s
  `a_later_build_waits_for_an_earlier_one_whose_caught_up_write_is_out`,
  `another_document_is_written_while_a_caught_up_write_is_out`). Each item's hashes are sorted and it
  keeps the answer for every earlier item it was compared with (`Documents.compared`, by the other's
  `identity`; sets of at most `WALKED_EVERY_TIME` hashes together are walked each time), so a grant
  pass walks only pairs it has not seen and builds no set (issue #657; guards: `writes::tests`'
  `two_sets_are_walked_once_and_answer_as_the_walk_does`, `an_items_changed_documents_are_compared_afresh`).
  **Selection**: live
  (positioned) items first, every fourth *contested* grant (both kinds admissible) to the oldest
  admissible backfill item; a `SnapshotComplete` starts once nothing before it on its lane is waiting or
  in flight, and nothing behind it on its lane starts until its seed returned; a reindex waits for the
  writes and seeds in flight.
  A live write is **caught up** when the window and the lane have nothing else; a backfill write never is (#668, the fence bullet). A **failure** (a write
  `Err`; a `stop` rejection parks its lane instead, see the stage 9 bullet) starts nothing new: the writes in flight are awaited and acked when they
  succeeded, then the run ends with the first error and the lane redelivers only what is unacked;
  the engine remembers the failed run (`failed_run`, also set on a fresh engine, so every process
  writes its oldest unconfirmed item alone), and the next run is a **barrier**: it grants only the
  window's front item until a write lands, so a write refused as a whole every time halts
  the sink across engine restarts (nothing behind it lands, the backoff grows, the lane fills); in
  the run that first meets it, disjoint writes started while it is in flight can land, confirmation
  staying before it; a new process whose oldest unconfirmed item was already written (a sibling
  lags, a confirmation was lost) lands it and opens the window, and disjoint items past the failing
  one, granted beside it or while it is in flight, can land before it fails (nothing lost).
  A lane closing ends the run once the window and the writes in flight are done. Guards: the
  engine's `tests::concurrent` (`a_document_is_never_written_twice_at_once_and_its_versions_never_go_down`,
  seeded, `FLUSSO_SCHEDULE_SEED` replays; `writes_run_at_once_up_to_the_setting`,
  `an_item_waits_for_an_earlier_one_sharing_a_document`,
  `a_later_write_finishing_first_moves_neither_confirmation_nor_the_fence`,
  `live_goes_first_except_every_fourth_contested_grant`, `a_snapshot_complete_is_a_barrier`,
  `a_reindex_waits_for_the_writes_in_flight`, `a_failed_write_lets_the_others_finish_and_comes_back_alone`,
  `a_stop_finishes_the_writes_in_flight_and_skips_waiting_backfill`,
  `an_idle_engine_makes_its_last_writes_searchable`,
  `after_a_failed_run_the_oldest_item_is_written_alone_until_it_lands`,
  `a_fresh_engine_writes_nothing_past_a_persistent_stop_rejection`), the daemon's
  `a_stop_rejection_halts_its_lane_writing_several_items_at_once`, `tests::busy`'s
  `a_busy_item_holds_back_only_the_items_sharing_its_documents`, the daemon's
  `writes_default_to_four_unless_the_config_sets_them`, the golden lock (its `flusso.toml` sets
  `[concurrency]`, the lock stays byte-identical), and the sinks' concurrency tests below.
- **Backfill writes follow the destination, live writes keep `writes` (issue #665).** A sink
  engine's run has two numbers: `writes` and the **backfill writes** in force
  (`libs/2-engine/src/backfill_writes.rs`'s `BackfillWrites::in_force`, `SinkEngine::backfill_writes`):
  `[concurrency] backfill_writes` (`--backfill-writes` / `FLUSSO_BACKFILL_WRITES`, flag > env > file,
  never in the lock; one judge, `daemon::backfill_writes`, which `check`, `build`, `run`
  (`lay_backfill_writes`) and `Daemon::start` share: 0, below `writes` or past 64 refused naming each
  origin; `SinkEngine::with_backfill_writes`) when set, for every sink, the sink's writes not taken; else,
  **when `writes` was set** (`daemon::writes_set`: `Config.concurrency.writes` is `Some`, from the file,
  `--writes` or `FLUSSO_WRITES`; `None` under `--locked` with no flag; `SinkEngine::with_writes_set`),
  `writes` itself (`BackfillWrites::at_set_writes`, source `writes_set`), the sink's writes not taken: an
  explicit `writes` is never passed unasked; else
  the writes of the sink's `Sink::backfill_capacity` (default `None`, no opinion; `BackfillCapacity {
  writes, bytes_in_flight }`, one question for both numbers of the next bullet), held within `writes` and
  `MAX_SUGGESTED_BACKFILL_WRITES` (16); else `writes`. **When it is asked**: once at every
  `SinkEngine::stage` (the daemon's first staging and each restart of the sink's run), before the
  indexes are staged, while the writes follow the sink (`follows_the_sink`: neither number set) **or**
  no size is set for a backfill write (`sizes_by_the_sink`), never for a `backfill = false` or ordered
  sink nor under a requested stop (the ask is raced against the stop, which is no answer and reports
  nothing); the answer's writes are taken only while the writes follow the sink, its bytes only while
  no size is set, so a deployment that set `writes` or `backfill_writes` is asked for the bytes alone
  and one that set a size too is asked nothing; no answer keeps the last suggestion of the process; a
  run takes the limit once, at `Run::new`, so it never changes under a run (how many of them are in
  use does: the next bullet). **The run** (`writes.rs`): writes and
  seeds in flight never pass the backfill number (`backfill_slots`), live writes among them never pass
  `writes` (`live_writing`, and per lane the lane's share of `writes`, `lane_live_cap`), so the slots
  past `writes` are only ever taken by backfill items and seeds; `grant` hands `pick` an `Open { live,
  extra }` and `pick` leaves live items out while live is closed; a freed slot still goes to live first
  by the every-fourth rule, so a live item waits for one return, as before; a lane's cap is over all the
  slots; the window (`lane_wants_more`) takes one item for a free slot past `writes` while no live item
  of the lane waits, to learn its kind, so under live traffic alone a one-lane sink holds `writes + 1`
  delivered items where it held `writes`; a lane whose live item waits is read on for such a slot only
  while a backfill write of it is out and no backfill item of it waits (`lane_backfill_writing`): the
  page behind the live item ends that item's merge hold, as it did when `writes` slots served both
  kinds. A failed run's barrier and a parked lane's probe may take any slot (held to the
  first `writes` a continuous backfill would starve them). With the two numbers equal nothing new is
  evaluated: the run is the one before #665. The OpenSearch sink (`nodes.rs`) answers twice the
  processors of its **smallest** data node, and a fortieth of its smallest heap as the bytes in flight
  (`HEAP_PER_BYTE_IN_FLIGHT`; only when every data node names a heap), from one `GET
  /_nodes/data:true/os,jvm?filter_path=nodes.*.os.allocated_processors,nodes.*.jvm.mem.heap_max_in_bytes`
  (`cluster:monitor/nodes/info`); the read is bounded by `NODES_WITHIN` (2 s, or the client's timeout when shorter: a staging awaits
  it); a refusal (a `4xx` other than `408`/`429`) is a warning once per sink (`nodes_refused`, spent by a
  refusal only): a `401`/`403` names the permission and the key, another status says the cluster does
  not answer the nodes request (`ask_with_status`, `nodes::Unread`), any other failure, a timeout or no data node a
  `debug` line, all `None`, never a failed staging. An ordered sink is `BackfillWrites::ordered()`:
  limit 1, source `ordered`, its own log line. Reported by `Observer::on_backfill_writes` (when the number in force changes, with an `info!`
  line) → `/status` `sinks.<s>.backfill_writes {limit, source, in_use}` (`set`/`suggested`/`writes`/`writes_set`/`ordered`). Rig
  (OpenSearch on its own processors, 7.75M documents; one write per processor against two): 54,481 to
  58,430 documents a second on 4 processors, 87,918 to 90,022 on 8; more builds didn't help. Guards: `backfill_writes::tests`, `tests::concurrent`'s
  `backfill_writes_run_at_once_up_to_their_setting_and_live_keeps_writes`,
  `live_writes_alone_never_pass_writes_whatever_backfill_may_run`,
  `without_a_setting_or_a_suggestion_backfill_runs_writes_at_once`,
  `a_staging_follows_the_sinks_suggestion_within_its_bounds`,
  `a_run_writes_backfill_by_the_suggestion_its_staging_read`,
  `a_set_number_of_backfill_writes_wins_over_the_sinks_suggestion`,
  `an_ordered_sink_takes_no_backfill_writes`,
  `more_backfill_writes_keep_the_fresh_engines_barrier_and_the_seeds`,
  `more_backfill_writes_still_write_a_failed_runs_item_alone`,
  `one_lane_backfilling_leaves_a_slot_for_its_sibling`,
  `a_lane_takes_only_its_share_of_the_live_writes_beside_backfill_slots`,
  `a_live_item_waits_for_a_live_write_while_backfill_slots_are_free`,
  `a_sink_that_takes_no_backfill_and_a_staging_under_a_stop_ask_nothing`,
  `live_traffic_alone_holds_one_item_more_where_backfill_has_its_own_slots`,
  `a_live_item_behind_which_a_backfill_page_waits_sits_out_no_merge_wait`,
  `set_writes_are_the_backfill_writes_and_the_sinks_writes_are_not_taken`,
  `a_staging_asks_once_and_takes_the_writes_only_when_they_follow_the_sink`,
  `a_deployment_that_set_both_numbers_asks_the_sink_nothing`,
  `a_stop_cuts_the_question_a_sink_has_not_answered`, `tests::seeding`'s
  `a_seed_runs_in_a_slot_past_writes_and_counts_toward_the_backfill_writes`, and the seeded schedule's sets with more
  backfill writes than live ones (total at most the backfill number, live at most `writes`); the
  daemon's `tests::backfill_writes`; `nodes::tests` and `seeding`'s
  `the_cluster_suggests_backfill_writes_from_its_data_nodes_processors`; `config_toml`'s
  `backfill_writes` cases, `golden_lock`'s `backfill_writes_never_reaches_the_lock`, the CLI's
  `run::tests` (`lay_backfill_writes`) and `tests/backfill_writes.rs` (the real binary: `check`/`build`/
  `run` alike, env over file, flag over env, `writes` counted as set in its three forms). The e2e harness
  sets no number: a test that paces a walk by a delay per bulk passes `live::PACED`
  (`--backfill-writes 4 --backfill-write-mib 0`: four pages at once, a page a bulk); `shutdown`'s
  killed-backfill test asserts `writes_set` under `--writes 1` and paces itself with
  `--backfill-write-mib 0` too,
  `detach_rebuild`'s first test `suggested` with nothing set.
- **A backfill write holds a lane's ready pages up to a size, and backfill writes ease off a busy
  destination (issue #665, second half).** Live items, their merging, the merge wait and live writes are
  untouched by both. **A size per item**: `stream::Hold::bytes()`, read off the guard the hold keeps
  (`stream::Held::bytes`, default none; the engine's `Charge` and `commit.rs`'s `PublishedItem` name
  theirs, so a `Hold` stays one pointer wide and costs no allocation; `Hold::sized(guard, bytes)` wraps
  any guard, for tests; equality and serde as before); `ingest/commit.rs`'s `holds()` gives every
  published item its index's charge in bytes of built documents, the unit `max_built_mib` counts; the channel's ledger keeps the
  `Batch`, so a redelivered item keeps its size; an item that names no size is never merged past the
  live limit. **The size in force** (`backfill_writes.rs`'s `BackfillBulk { bytes, source }`,
  `SinkEngine::backfill_bulk`, taken once per run at `Run::new`): `[concurrency] backfill_write_mib`
  (`--backfill-write-mib` / `FLUSSO_BACKFILL_WRITE_MIB`, flag > env > file, whole MiB of built
  documents, never in the lock; one judge, `daemon::backfill_write_mib`, which `check`, `build`, `run`
  (`lay_backfill_write_mib`) and `Daemon::start` share: past 1,024 refused naming its origin;
  `SinkEngine::with_backfill_write_bytes`) when set, not held to the suggestion's bounds, `0` meaning no
  size (a backfill write sized as a live one, source `set`); else the sink's `bytes_in_flight` shared
  by the backfill writes in force, held within `MIN_SUGGESTED_BULK` (1 MiB) and `MAX_SUGGESTED_BULK`
  (8 MiB), source `suggested`; else none (`batch`); an ordered sink merges nothing (`ordered`).
  Reported by `Observer::on_backfill_bulk` at each staging → `/status` `sinks.<s>.backfill_write
  {bytes, source}`. **The merge** (`writes.rs`'s `fill_backfill_bulk`, a second phase of `pick` after
  the existing merge loop, which is unchanged): only when the pick is backfill, its first lane is not
  small (#548), it is not in lane order (ordered sink, barrier, probe), a size is in force and every
  item the first phase picked is the first lane's. It adds the lane's remaining admissible backfill
  candidates in window order, stopping at the first that fails one of: the parts' bytes within the
  size (an item with no size stops it), the documents within `Sink::write_limit()` (OpenSearch:
  `batch_size`), and the lane's **share**, its ready candidates over the slots it could still take
  (`ready.div_ceil(free)`, `free` the lesser of the backfill writes in use less the writes out and the
  lane's cap less its own), so as many writes start as with a page a write and pages merge only when
  more are ready than slots. Admission is decided before any merging (a candidate shares no document
  with an earlier unfinished item), each page stays a part with its own acknowledgement, walk mark and
  budget hold, a lane's `SnapshotComplete` ends what is merged, and a part of a backfill write is never
  caught up (#668). A refusal is placed by index, so a `stop` rejection in a merged write of one lane
  parks the lane with every part of that write unacknowledged, as a merged live write of one lane's
  items always did (`landed` partitions parts by `held` index); the pages ahead of the refused one are
  then written once more, each as a probe that lands and opens the lane before the next merged write
  is refused, until the refused page is the lane's front. `could_join_the_front` also answers true
  for a backfill front with a size in force when more batch items wait than backfill writes are in
  use. **Easing** (`sink_engine/easing.rs`'s `Easing`, kept on the `SinkEngine` so a failed run's cut
  reaches the next run; `Run.eased`): the sink says busy as `WriteReport.busy` (the resends a busy
  answer cost; the OpenSearch sink counts each bulk answer with busy items and each request refused
  `429`/`503`) or `SinkError::Busy` (its retries spent on a busy answer; displayed as a failed write),
  its own bulk retry unchanged. A write of any kind that returns busy and was sent after the last cut
  (`Run.cut_before`, by flight number) halves the backfill writes **in use**, never below `writes`
  (`Easing::busy`), applied in `landed` before the write's failure is handled; any busy return
  restarts the come-back clock; a return with no busy answer brings back one write per
  `EASE_BACK_EVERY` (10 s) the clock has run, up to the limit (`Easing::clean`; no timer: the number
  moves when a write returns). It holds backfill only: `Open.backfill` is `writing < eased`, `pick`
  leaves a lane's backfill candidates out while it is closed or the lane holds `cap_of(eased)` writes,
  an item in lane order (a failed run's barrier, a parked lane's probe) takes any slot, seeds,
  completions, caught-up writes and checkpoints are untouched, and a live item starts while fewer than
  `writes` live writes are out whatever is eased; `lane_wants_more` still takes one item for a slot
  past `writes` to learn its kind (by the slots in all: a live item behind a page must be seen), and
  reads on past a waiting live item only for a backfill write in use. Nothing is eased with no
  backfill write past `writes`, nor once a stop is requested; a staging holds the number within the
  limit it settles (`Easing::hold_within`). `BackfillWrites.in_use`, reported by
  `Observer::on_backfill_writes` on every cut and step back (`info!` on a cut and when back at the
  limit). Guards: `stream`'s `a_sized_hold_reports_its_bytes_and_an_unsized_one_none`, the channel's
  `a_redelivered_item_keeps_its_size`, `tests::lanes`' `a_published_item_carries_its_index_charges_bytes`;
  `backfill_writes::tests` (the size's sources and bounds), `easing::tests`; `tests::merge`'s
  `ready_backfill_pages_of_one_lane_go_out_in_one_write_up_to_the_size`,
  `with_no_size_in_force_a_backfill_write_is_sized_as_a_live_one`,
  `a_page_that_names_no_size_ends_the_write`,
  `a_merged_backfill_write_holds_no_more_documents_than_the_sink_takes`,
  `as_many_backfill_writes_start_as_with_a_page_a_write`,
  `pages_of_several_lanes_share_a_write_only_within_the_live_limit`,
  `a_backfill_write_that_merged_another_lanes_item_takes_nothing_more` (a write of two lanes built by
  the first phase is not grown),
  `live_items_are_never_merged_past_the_live_limit`,
  `a_snapshot_complete_ends_what_a_backfill_write_merges`,
  `a_page_is_never_merged_with_an_earlier_build_of_its_documents`,
  `a_stop_rejection_in_a_merged_backfill_write_parks_its_lane_with_its_parts_unacknowledged`,
  `a_lane_parked_on_a_merged_backfill_write_probes_its_way_to_the_refused_page`,
  `a_failed_merged_backfill_write_is_redelivered_whole`; `tests::resume`'s
  `pages_written_in_merged_writes_record_the_last_landed_mark`,
  `a_merged_write_still_out_holds_the_record_before_its_pages`; `tests::concurrent`'s
  `a_sink_that_names_no_bytes_leaves_backfill_writes_sized_as_live_ones`,
  `a_busy_backfill_write_halves_the_backfill_writes_in_use`,
  `only_a_write_sent_after_the_last_cut_cuts_again`,
  `the_backfill_writes_come_back_one_every_ten_seconds_without_a_busy_answer`,
  `a_busy_answer_restarts_the_come_back_clock`,
  `a_write_refused_as_busy_cuts_and_the_next_run_keeps_the_cut`,
  `a_run_after_a_cut_starts_no_more_backfill_writes_than_are_in_use` (before any write of the new run
  returned), `after_a_cut_no_backfill_write_starts_until_fewer_than_the_eased_number_are_out` (two
  lanes: the sink-wide bound, where each lane's own cap has room),
  `a_parked_lanes_probe_starts_whatever_the_eased_number` (three lanes, both kinds closed),
  `live_writes_are_not_held_while_backfill_is_eased`, `a_busy_live_write_eases_the_backfill_writes`,
  `with_no_backfill_writes_past_writes_a_busy_answer_eases_nothing`,
  `while_eased_one_lane_leaves_a_backfill_write_for_its_sibling`,
  `a_staging_holds_the_writes_in_use_within_its_limit`, `a_busy_answer_after_a_stop_eases_nothing`,
  and the seeded schedule's two sets with a size four pages fill over a sink answering busy to one
  write in four (`…_with_merged_backfill_writes_and_a_busy_destination`); the sink port's
  `write_parts_sums_the_busy_counts_of_its_parts`; the OpenSearch sink's `transport::tests`
  (`a_write_whose_items_were_resent_as_busy_reports_how_often`,
  `a_request_refused_with_429_counts_as_busy`, `items_still_busy_after_the_retries_fail_the_write_as_busy`,
  `a_transport_failure_is_not_busy`, `a_request_refused_with_400_is_not_busy`,
  `a_merged_write_past_max_bytes_is_split_into_requests`), `nodes::tests`
  (`the_smallest_heap_gives_the_bytes_in_flight`, `a_node_without_a_heap_figure_suggests_writes_only`,
  `the_sink_asks_the_data_nodes_processors_and_heaps_in_one_request`); the daemon's
  `tests::backfill_writes` (`the_backfill_write_size_is_automatic_unless_set_and_refused_past_its_cap`,
  `the_status_shows_how_large_each_sinks_backfill_write_may_be`,
  `a_backfill_write_size_past_its_cap_stops_the_start`); `config_toml`'s `backfill_write_mib` cases,
  `golden_lock`'s `backfill_write_mib_never_reaches_the_lock`, the CLI's `run::tests`
  (`lay_backfill_write_mib`) and `tests/backfill_write_mib.rs` (the real binary); and `pipeline`'s
  `a_backfill_written_in_merged_bulks_equals_a_build_of_every_row` (Docker: one write at a time and a
  64 MiB size, writes of more than a page and at most `batch_size` documents, every row indexed once
  as built). Not measured here: the gain, which needs a rig run against `main`.
- **One schedule for every engine-level retry (`[backoff]`).** `engine::Backoff` (`policy.rs`:
  `initial`, doubling, capped at `max`; 1 s / 60 s by default; equal values wait a constant interval)
  times a failed engine's restart (sink and ingest, `supervise.rs`'s `Backoff`), a parked lane's
  probe and a re-staged lane's next staging (`LaneState`). `flusso.toml`'s `[backoff]`
  `initial_ms`/`max_ms`, `--backoff-initial-ms`/`--backoff-max-ms`, `FLUSSO_BACKOFF_*` (flag > env >
  file > default; `run.rs`'s `lay_backoff` reads the variables itself, not through clap, so each
  value keeps its `config::BackoffOrigin`). **One judge**, `daemon::backoff`: an unset `max_ms` is
  `max(60000, initial_ms)` (raising the first wait alone is always valid), an explicit one below
  `initial_ms` is refused with each value's origin and the ways to set it; `run` (before it binds),
  `check`, `build` and `Daemon::start` all call it, so they refuse the same file alike. Like
  `[concurrency]` it is never written into the lock (`Config.backoff` is `#[serde(skip)]`; the golden
  `flusso.toml` sets it, `backoff_never_reaches_the_lock`). `0` is refused at parse. A wait no
  `Instant` holds goes to the far future (`health.rs`'s `later`) and `/status` holds a probe past
  every date at the latest one (`status.rs`'s `wall_clock`), so `u64::MAX` ms parks a lane once and
  panics nothing. The OpenSearch sink's own bulk retry is not on it. Guards: `config_toml`'s
  `backoff_*`, `health::tests`, `tests::parking`'s `*_on_the_configured_schedule` and
  `a_lane_parked_on_the_longest_schedule_neither_panics_nor_spins`, the daemon's `tests::backoff`
  (`*_on_the_configured_backoff`, `a_backoff_resolves_*`, `a_backoff_refusal_says_*`,
  `a_lane_parked_on_the_longest_backoff_*`), `status::tests`, the CLI's `run::tests` (`lay_backoff`)
  and `tests/backoff.rs` (the real binary: `check`/`build`/`run` alike, env over file, flag over env).
- **Item-level rejections vs write-wide errors.** `Sink::write` returns a `WriteReport`:
  `Err` is write-wide (transport down, whole request refused) and stops *that sink engine*,
  which the daemon restarts with exponential backoff (`[backoff]`, below; 1 s doubling to 60 s by
  default, reset to the first wait after a run that made progress: the sink engine's oldest unfinished
  lane item landed, `SinkEngine::advanced` (not any acknowledgement: a later item landing beside an
  older one that then fails is no progress; guards `only_the_oldest_unfinished_item_landing_counts_as_progress`,
  `a_write_landing_after_an_older_one_failed_is_no_progress`),
  or the ingest engine moved its source forward,
  `IngestEngine::advances`: `ChangeCapture::reached` past the furthest it reported (keepalives on a
  quiet stream count), or, only for a source that answers no `reached`, confirmed past its furthest
  confirmation (a reopened stream numbers a replayed change afresh, so a stream position moves on
  every replay), or a snapshot finished; publishing
  is not progress, since a restart publishes a replayed change or backfill page again; guards
  `tests::backoff`'s `*_restarts_after_one_second_again` / `*_doubles_its_backoff`) while the ingest engine and the other sinks keep running — its lane fills, so a
  stalled sink eventually paces ingest and pins WAL (per-sink lag/in-flight are the alarm). An
  `Ok` report lists documents the destination *applied the write but rejected* individually. The
  `FailurePolicies` (global `FailurePolicy` default + per-index overrides, from config `on_error`,
  resolved by **logical** index name) decide each when the write returns: `Stop` **parks the
  lane** with the part unacked (next bullet); `Skip` quarantines it
  (`Observer::on_document_quarantined`, with the sink) and acks so the poison isn't redelivered.
  A `Stop` part never quarantines; the other parts of a merged write are decided on their own. The
  OpenSearch sink does *not* retry item-level rejections, and reports an index refused as a whole
  per index, never as a rejection or an `Err`: `WriteReport::blocked` (`cluster_block_exception`,
  an item-level 403 `security_exception`, and a closed index's `index_closed_exception` at any status, its
  reason naming the index: `bulk::is_blocked`, stage 9 slice 3) and `WriteReport::missing`
  (`index_not_found_exception`: `bulk::is_missing`), mapped to the logical index from the write's
  own envelopes; `ensure_index`'s once-per-start refresh skips a closed generation
  (`refresh_index_if_open`), so one closed generation never fails its sink's staging (a closed `flusso_meta` still does), while the seed's refresh stays
  strict (guards `bulk::tests::a_closed_index_is_blocked_never_rejected`, `lane_parking`'s
  `a_closed_index_blocks_its_lane_until_opened` and `a_reindex_moves_a_closed_index_to_a_new_generation`); a refusal naming an index no part holds fails the write. **A bulk request asks only for what its
  answer is read for** (issue #659): `bulk::RESPONSE_FILTER`, `filter_path=errors,took,items.*.status,items.*.error`,
  on every `_bulk` URL. `items.*.status` keeps every action's entry in place (checked on OpenSearch
  2.19 and 1.3: `items.*.error` alone drops the accepted ones, and with them every position), so a
  rejected or busy item is still matched to its action by position; `BulkBody::parse` reads the bytes
  typed and skips `items` once `errors` read `false`. An answer that can't be read, or one reporting
  failures for another number of items than actions sent, fails the write (no `_index`/`_id` is read
  back to guess with). A delete answered 404 with no `error` (the document isn't there) is applied,
  not a rejection. Guards: `bulk::tests`' `a_filtered_response_keeps_every_actions_place`,
  `the_items_of_a_response_without_errors_are_not_read`,
  `a_failing_response_answering_another_number_of_actions_fails_the_write`,
  `a_delete_of_a_document_that_is_not_there_is_no_rejection`, and the `document_ids` e2e
  `documents_opensearch_refuses_among_others_are_rejected_by_their_own_ids`. An item refused as **busy**
  (429 or 503: a full write queue, a circuit breaker, an unavailable shard; issue #395) is neither:
  `send_bulk_chunk` resends those items alone (`bulk::read_bulk_response` lists them by position,
  `bulk::is_busy`) from the same `max_retries` budget and backoff as a request-wide failure, and
  items still busy after it fail the write (`Err`), so the item stays unacked, and admission holds
  back any later item sharing a document, until every document in it is written or rejected for
  what it holds; a busy item never reaches `on_error`, and a real rejection beside it is reported
  once. Resending a subset is safe only while a request writes each document once (ids deduped per
  batch, admission across writes): `transport.rs` `debug_assert!`s it. `Sink::write` keeps nothing
  between calls (the OpenSearch sink builds each write's actions locally; the stdout sink writes a
  whole write under its lock, guard `concurrent_writes_never_interleave_their_lines`), so a failed
  write leaves nothing for the redelivered item to duplicate (guards
  `a_batch_written_again_after_a_failed_write_is_sent_once`,
  `concurrent_writes_each_send_their_own_documents`,
  `a_caught_up_write_refreshes_what_earlier_writes_left`). An id OpenSearch validates before
  running `_bulk` (an upsert's past 512 UTF-8 bytes, or an empty one) would 400 the *whole* request,
  so `write` rejects it item-level without sending it (`bulk::refused_id`; issue #301; never truncate
  or hash it); a delete's over-long id is sent (OpenSearch answers `not_found`). Guarded by
  `skip_policy_*`/`stop_policy_*`/`per_index_stop_*`, `bulk::tests`' `refused_id` cases and
  `an_item_refused_with_{429,503}_is_transient_not_a_rejection`, `transport::tests`'
  `items_refused_as_busy_are_resent_until_written` / `items_still_busy_after_the_retries_fail_the_write`
  (a stub `_bulk`), the engine's `tests::busy::a_batch_is_not_acked_until_its_busy_documents_are_written`, the sink's
  `document_ids` e2e (seeded alias and unseeded generation, multi-byte ids at the limit), and
  `pipeline`'s `an_id_past_512_bytes_is_decided_by_on_error` (`skip` acks, `stop` parks the lane unacked).
- **One lane's failure parks that lane, not the sink (ADR 0012 stage 9, #404).** A part held back
  (refused under `stop`, its index blocked, or missing) goes back in the sink engine's window at its
  receive order, unacknowledged (`writes.rs`'s `put_back`), so the lane's marks, fences and the slot
  stay where they are (`Progress::pinned_by` names it); the other parts land. A **parked** lane
  (refused, blocked) is not granted, takes nothing more from its lane, and its items neither hold
  nor end a merge wait (`merge_holds`); when its backoff is due (`health.rs`'s `LaneState` on the
  engine's `Backoff`, `SinkEngine::with_backoff`, the daemon's `[backoff]`; reset only by that lane's
  probe landing) its front item is written alone (a **probe**, `Flight.probe`):
  landed, the lane opens; held again, the backoff doubles; a write `Err` fails the run as before. A
  stop probes every parked lane once more at once (`probe_on_stop`). A write block never reaches
  `on_error`, so nothing is quarantined under `skip`. A **restaging** lane (missing target), once
  nothing of it is in flight, runs `SinkEngine::restage` as a flight holding no slot: `ensure_index`
  for its index alone beside other indexes' writes (the port allows staging beside writes of other
  indexes), then a `Backfill` request when unseeded and none is outstanding; then it opens and its
  items are written again; a failed staging retries on the backoff; `stage` reopens restaging lanes.
  A reopened lane keeps its staging backoff (`LaneState.unproven`, `restage_backoff`: a park in between
  doesn't move it) until one of its writes lands, so a target
  staging can't cure is staged again after the first wait, then doubling, not in a loop (guard
  `a_missing_target_staging_cannot_cure_is_retried_with_a_backoff`); staging waits for the lane's
  writes in flight (`restaging_waits_for_the_lanes_writes_in_flight`). A part lets go of its batch
  (and its budget `Hold`) before its acknowledgement (`a_parts_bytes_are_back_when_its_acknowledgement_returns`).
  An ordered sink's order is per lane: a parked lane is overtaken (stdout never parks).
  The health (`LaneHealth`, public; `on_lane_health`/`on_lane_probe` events) lives on the
  `SinkEngine` and outlives a run; a parked lane stays parked across a failed run, on its schedule.
  **A refused lane's probe is a fresh build** (stage 9 second half, slice 1; the note's §14.1): when its
  probe is due and its front item's keys are found (`Batch.ids`: the build's own `Arc<Vec<DocumentId>>`, shared by refcount with every lane, never serialized; `writes.rs`'s `keys_of` matches each envelope by rendered id and index, and an unmatched one, or two keys of its index rendering alike, means no keys, so the item itself is probed; the vector is lent, and `Builds::spare` takes it back from `lent` once only the pool holds it, so no allocation per build; `DocumentId`/`RowKey` live in the kernel; the note's §15.0 has the per-batch cost), the sink engine offers
  `Request::Rebuild { index, sink, keys, ticket }` (`now_or_never`: a request lane nobody reads never
  stalls the sink) and waits for the answer on its sink's **substitute lane** (`Stream::substitutes`,
  a default that answers `Unsupported` and leaves the old same-item probe; the channel adapter has one per
  sink) at most its backoff and `SUBSTITUTE_WAIT` (5 s), then probes the item itself (a builder blocked
  publishing to this full lane can't answer). The dispatcher routes a `Rebuild` to the index's builder on
  a channel of its own (`dispatcher::Route.rebuilds`: a running walk doesn't hold it back); `Builds::choose`
  offers it to the gate in the same pass as the live and snapshot batches, asked as live with no budget
  part (never refused, not counted: one per parked lane), admitted only when no running build holds one
  of its documents, at most one waiting per lane (a newer ticket replaces it, `Builds::ask_rebuild`) and
  none granted once stopping (`drop_rebuilds`); `Job::Rebuild` publishes it as a `stream::Substitute` to that
  sink only and acks the request; nothing is registered (the parked item stays the one its position waits on); a failing fresh
  build halts as a live one (the index restarts alone). The substitute is written alone as the lane's
  probe in the item's place (`Part.substitute`): landed, the item is acknowledged as if it had (key,
  walk mark) and the lane opens; refused, it is dropped and the backoff doubles; a ticket the lane
  doesn't wait for is dropped. **Build numbers** (`Batch.build`, one counter on `IngestEngine`, taken
  at publish; publication order per index is grant order, and builds of one document never overlap):
  each lane keeps a map, document id → the highest build number of a substitute that landed with it
  (`LaneState.superseded`, merged, never replaced; also the documents of a substitute refused for others,
  which landed anyway), and an item numbered below an entry is written without that document
  (`health.rs`'s `supersedes`); an entry goes only once no item numbered below it can be delivered again
  (`writes.rs`'s `prune_superseded`, the note's 14.10: while the lane has entries its run keeps one
  account of its items received and not acknowledged, entered in `queue`, left only in `acknowledged`
  after `ack` returned `Ok`, seeded mid-run from the window, the writes in flight and the caught-up waits;
  the entry goes once the account's smallest build, or with none one past the newest received in this
  run, has reached it; nothing is pruned once the run failed), and the map lives on the `SinkEngine`, which the daemon
  runs again after a failure, so a redelivered older item is still stripped; a run-wide count of lanes
  with entries is all an open lane pays per received item. So no document goes back to an older build. A stop's last probe writes the item as it is
  (`probe_now` drops an awaited rebuild; builders don't take rebuilds once stopping). Guards:
  `tests::parking`'s `a_fixed_row_unparks_its_lane`, `a_deleted_row_unparks_its_lane_with_a_delete`,
  `a_stale_or_unanswered_fresh_build_falls_back_to_the_item`,
  `an_older_build_queued_behind_the_parked_item_is_not_written_over_its_substitute`,
  `a_stop_probes_a_refused_lane_with_its_own_item`; `ingest::tests::rebuilds`. **A reindex unsticks a lane**
  (slice 2, the note's 15.1): `SinkEngine::reindex` returns the indexes it staged and those it could not
  (`Reindexed`, per index: one failing never drops another's backfill). One that could not is **owed**
  (`LaneState.reindex`, kept across runs, so staging at a start leaves it): its lane is `restaging` with the
  error as reason and `start_restages` retries the reindex (`reindex_again`) on the restage backoff, so the
  fence's `rebuilding` stays true until a seed (§15.3; guards `a_reindex_whose_staging_fails_is_retried_until_it_stages`,
  `a_reindex_of_two_indexes_stages_one_while_the_other_is_retried`, `an_owed_reindex_outlives_a_failed_run`);
  asking for an index's backfill failing makes that index owed too, never fails the run (`stage_reindex`
  records every index staged or owed before returning; guards `a_failed_ask_for_a_backfill_leaves_every_index_of_the_reindex_owed`,
  `a_reindex_whose_backfill_request_fails_is_owed`). Once stopping, nothing is staged and no new backfill is
  asked for: no restaging lane (target gone or owed) is staged again, a pending reindex is dropped, a staging already
  out ends as state only (no lane opened; an ask already in progress completes, never served), and a restaging lane's live items and completion are acknowledged
  unapplied as held items are, read and released until none is ready (`release_restaging_on_stop`; the note's
  X19 table says what releases every item in every lane state; guards
  `a_stop_while_a_reindex_is_owed_drains_at_once_and_stages_nothing`, `a_reindex_pending_at_a_stop_is_not_staged`,
  `a_stop_releases_the_completion_waiting_on_an_owed_lane`, `a_stop_releases_a_lane_restaging_a_missing_target`,
  `a_stop_during_an_owed_retry_records_it_and_writes_nothing_more`,
  `a_retry_returning_staged_during_a_stop_leaves_the_lane_owed`). Both reindex paths (inline, retry) end in
  `settle_reindex`. Staging is per index under `Resumed` (#471, the note's §18): an index it can't ensure is left
  `restaging` with why (`LaneState.unensured`) and staged again by its lane's restage path with ensure's rules
  (`ensure_again`: an intact target keeps its backfill and walk), the rest go on, and `reopen_restaged` skips it; a
  walk checkpoint is recorded only for the backfill it belongs to (`walked.rs` keeps each page's ticket, and
  `record_walked` drops a reached mark whose ticket no longer `answers`: `Walked::discard_unless`; the note's R5);
  once one index is ensured every index is started (`Spread::OnceAnswered`) until eight fail in a row or the stop is
  asked (the rest left out as `not tried`), while none is up to eight more are
  tried one at a time, and none ensured then is the destination's failure and fails the staging as a whole, as does
  a `Fresh` first staging on any index (its rebuild must be staged before `prepare`); `start_restages` runs at most
  `STAGE_CONCURRENCY` stagings at once (`ensure_per_index`, `leave_restaging`; guards
  `a_restart_goes_on_without_the_index_it_cannot_ensure`, `a_resumed_start_goes_on_without_the_index_it_cannot_ensure`,
  `a_staging_none_of_whose_indexes_is_ensured_fails_as_a_whole`, `a_fresh_staging_waits_for_every_index`,
  `staging::a_failing_index_anywhere_among_many_leaves_only_itself_out`,
  `staging::a_destination_down_is_tried_one_more_wave_one_at_a_time_then_fails`,
  `gone::an_index_left_out_by_a_staging_keeps_its_backfill_when_its_target_is_intact`,
  `staging::many_lanes_due_at_once_are_staged_again_at_most_the_bound_at_a_time`). A run
  restarted during the stop stages with `stage_while_stopping`: ensure only, an index that
  can't be ensured left restaging; a stop landing while a staging ensures is looked at again before any ask or
  reopen (guards `staging_after_a_run_failed_during_the_stop_only_ensures`,
  `an_open_lane_not_ensured_under_the_stop_is_released`, `a_stop_during_a_staging_makes_it_ensure_only`). The
  engines are never started, and the source never prepared for the first time, once a stop is requested (the note's X22). The owed reindex is in memory: a process restart forgets it
  (the note's X20). For each index staged, a lane parked or restaging opens (`writes.rs`'s `reindexed`), a parked lane's front item is held (`LaneRun.held`,
  `LaneState.held_for_seed` by item key and build so a redelivery is held again) unwritten and unacknowledged
  until the index is seeded, then acknowledged and reported applied (`release_held`), so the slot never passes
  its change before the new generation holds it; an outstanding backfill of a lane not open is cut and asked again
  (open lane: ignored, as before). Guards: `tests::parking`'s `a_reindex_*` and
  `a_held_item_redelivered_after_a_failed_run_is_held_again`; the random schedules
  (refused `orders` stretches), which assert fresh builds were published.
  The run ends only on a sink-wide failure (a write `Err`, a seed, a lane delivery or ack). `/status`
  `sinks.<s>.lanes.<i>.health` (`open`/`refused`/`blocked`/`restaging`, the same words as the
  metric's `why`; "parked" names the refused and blocked states together: the metric, the alert, the
  logs) (+ `parked_since`, `next_probe`, `reason`), `flusso.lane.parked{why}`,
  `flusso.lane.probes{outcome}`, and the stop's deadline message names the lane. Not yet: fresh
  builds of a refused item (§6, needs 8a), reindex per lane, a per-index memory share (a parked lane
  can fill the budget, as a stalled sink does). Guards: `tests::parking` (paused time),
  `health::tests`, `tests::concurrent`'s `a_stop_rejection_*`/`a_fresh_engine_writes_nothing_past_*`,
  `tests::merge`'s `a_stop_rejection_in_a_merged_write_parks_only_its_own_lane`/
  `a_parked_lane_stays_parked_when_an_acknowledgement_fails`, `tests::wait`'s
  `a_stop_rejection_in_a_merged_write_loses_no_other_part`, `tests::refresh`'s
  `a_quiet_lane_beside_a_parked_one_is_made_searchable`, the daemon's
  `status_reports_each_lanes_health`, the CLI's `a_parked_lane_is_exported_with_why_*`,
  `a_parked_lanes_probes_are_counted_by_outcome`, `a_parked_lane_is_named_in_the_deadline_message`,
  `bulk::tests`' block/missing cases, and the `lane_parking` e2e (a write block under `stop` and
  `skip`: the sibling stays current, nothing quarantined, the lane pins the slot, lifted it catches up
  with no restart; a generation deleted mid-run staged again alone), and `flusso-cli`'s `shutdown`
  `a_stop_with_a_write_blocked_lane_gives_up_at_the_deadline_naming_the_lane_and_a_restart_converges`.
  Detaching a lane stuck past a threshold and rebuilding its index (#394) is decided in
  `docs/adr/0012-stage-notes/stage-10.md`; slice 1 and slice 2 (§10a: the detach, the attach, the
  rebuild and `reattach`) are built. No threshold detaches yet (slice 4): only tests send
  `SinkControl::Detach`, while a reindex of a detached index and `flusso reattach` are operator-reachable. Every staging step reads
  the detach records first (`Records::detachment`, before `reindex` and `ensure_index`; OpenSearch:
  `detachment.rs`, one `_mget` of the seed marker, `detach:{alias}` and `stuck:{alias}`). Only a
  missing meta index or document reads as nothing kept; any other answer fails the step (the index
  restaging alone under `Resumed`, the staging under `Fresh`). A marker carrying `detaching_from` with
  no record is put back, conditionally, and one this version can't read is logged and staged as
  before. Each `_mget` entry must answer for the id asked, found or not found. What a record means
  is `sink_engine.rs`'s `AtStaging`: `detached` → `Staged::Detached` (not ensured, not backfilled,
  the lane detached); a seeded marker on a generation newer than the record's `serving`
  (`MarkerAt::Newer`), whatever the record's `live_only` (the review of the closing round, E) → the
  record is deleted (`forget_detachment`, on the version read) and staged as before; `detached` with the marker on serving → `Records::detach`
  again (one the sink keeps no record of fails the step), and so is a `rebuilding` record beside a
  marker on serving, and an unreadable record beside any marker but a newer unseeded one (O30);
  `rebuilding` with its marker moved → `AtStaging::Rebuilding(attempts)`, the process-start attach (the
  lane `rebuilding`, its backfill asked, its walk resuming from its mark), or under `--skip-backfill` /
  `backfill = false` `Records::demote` and staged detached (O26); a `rebuilding` record beside a marker
  seeded on a newer generation is a finished rebuild (`Finished`: record deleted); unreadable beside a
  newer unseeded marker → staged as before; **no record** with the marker on an unseeded generation the
  alias doesn't serve (`Detachment::unrecorded_rebuild`: a reindex or a rebuild over a gap before its
  seed; decided on the marker **as the read leaves it**, a half-moved marker put back first, the
  rule `plan.rs` states for every read: `plan::reading`, which the sink and `meta::memory` share, so a
  detach of a rebuild killed between its marker and its record reads as the rebuild it puts back, B1
  of the review of #498's round 2; the OpenSearch sink asks the alias only for such a marker unseeded,
  no detach moving it, with no record, past the first generation: a rebuild's marker names a
  generation past every one that existed, so a first backfill, a never-rebuilt `backfill = false`
  sink and a seeded index make no alias request; the read's failure is `SinkError::Read`, failing
  that index's staging like any records read; guards `a_marker_put_back_on_a_rebuild_is_read_as_the_rebuild`,
  `plan::tests`' `a_read_answers_as_a_read_of_what_it_left`, `meta::memory::tests`'
  `a_read_that_puts_the_marker_back_answers_as_a_read_of_what_it_left`) →
  `AtStaging::UnrecordedRebuild`: as before where a backfill can seed it (under `--skip-backfill` the
  rebuild keeps taking live writes, announced `rebuilding`), and on a `backfill = false` sink
  `Decision::PutBack`: a live-only `Records::detach` with no `through` (gated like any detach), then
  the live-only demotion puts the marker back on the generation reads see and drops the partial, the
  lane detached (#493; guards `a_rebuild_nothing_recorded_is_put_back_where_no_backfill_can_seed_it`,
  the world's `a_start_mid_rebuild_with_no_backfill_vouches_for_nothing_reads_miss`, whose `Store`
  records the generation each write went into: a lane vouches only for writes reads see). The lane
  remembers a put-back it was taken detached for (`LaneState.put_back`), so the read once the slot is
  held decides it from the records alone, whatever the alias serves by then. A detach records where
  **reads** stood (`SinkEngine::detach_place`): the lane's place unless the engine marked the lane as
  writing a copy reads don't see (`writes_unseen`) and it wasn't seeded since, else nothing (a
  reattach's gap then starts at the first position); decided from what the engine heard, reading
  nothing, so no lane waits on the destination
  (guard `a_detach_during_a_rebuild_records_no_place_where_reads_stood`, over a sink whose
  `is_rebuilding` never answers; `a_sink_keeping_records_is_asked_nothing_more_at_staging`). **A lane
  is never left dropping with no record** (the review of #498, round 3, F1): a lane a start took as
  detached while what its records asked waited for the slot (`undecided`) drops what reaches it, so
  records the read once the slot is held would leave as before (`AsBefore`, or a finished rebuild's
  `Forget`) get its detach recorded where its fence froze instead (`record_detach`, live only on a
  `backfill = false` sink), the lane staying detached for a rebuild or a reattach to end; attaching it
  would accept a loss nobody accepted (O16; guard
  `a_lane_a_start_took_detached_is_never_left_dropping_with_no_record`). A lane the process holds detached stays so at any later
  staging; a staging during a run says itself it found the index detached (`Outcome::Restage(Ok(true))`,
  `Reindexed.detached`) and the run adopts the lane. **The detach** (R4–R6):
  `SinkControl::Detach` sets `LaneState.detach_asked`; the lane detaches at its next probe the
  destination refuses (`hold` with `probe`) or, restaging, when its staging comes due instead of
  staging; a landed probe or staging drops the ask. Once nothing of the lane is in flight
  (`start_detaches`) the sink records it (`Records::detach`, OpenSearch `detachment/record.rs`: the
  marker moved first past every generation keeping `detaching_from`, then the record created or
  replaced on its version, then unserved generations deleted, best effort; every write conditional
  on the `_mget` before it, a 409 reads again; `refused_keys` as JSON text). `Kept` only: the lane's
  health becomes `LaneHealth::Detached` (stored first, so the daemon fence's `FenceObserver` freezes
  `Serving::Detached { through }` before the lane moves), then `Progress::detach` (out of every
  minimum, its backlog too; registrations ignored; kept by `forget_all`; with no attached lane
  `landed()` is `Landed::Free`), then `forget_detached` (sink `Fences::forget_lane`, a pending
  reindex of it, its outstanding backfill cut), then every item of it in the window or held is
  acknowledged unwritten, and each later delivery is too, one at a time (`discards`; `drain_detached`
  acknowledges and takes again until none is pending, so no discard waits for the run's next wake-up).
  `NotKept` (the default) drops the ask; an error keeps it and sets `detach_unsure`: before the lane's
  next probe a `detached` record found is deleted and the marker put back (`clear_failed_detach`). A fence past `through` answers `Unserved::Detached` at once, never "not following";
  `/status` shows the lane `detached`, not counted in `flusso.lane.parked`. **The rebuild** (R13, r1–r4,
  step 4): a reindex of a detached index calls `Records::begin_rebuild` (OpenSearch: every generation
  but the one the alias serves deleted, the marker moved past every generation with its gaps, the
  record `rebuilding`, not live only, with `attempts + 1`, all conditional;
  the record says `rebuilding` before `Attach` is sent, S2), `ensure_index`, `on_index_rebuilding`
  (the fence `Rebuilding`, frozen until the seed, S3), then attaches; at `Attached` the lane opens
  `rebuilding` and asks its backfill; the seed's `mark_seeded` deletes the record after the marker.
  O20(c): a reindex of a rebuild waiting for its attach or open is ignored (`409` at the edge,
  `Status::reindex_refusal`), one parked on its seed's retire block (`ParkReason::SeedBlocked`) is
  ignored too (`409` quoting the block and its exits: O28's cost), any other parked or restaging one
  detaches again and rebuilds. A rebuild that can't begin is owed (`LaneState.rebuild_owed`,
  `retry_rebuilds` on the staging backoff, the reason saying why). A rebuild resumed at a start calls
  `on_index_rebuilding` (serves `rebuilding`); O26 demotes only at a process start (a rebuild running
  in the process survives a re-staging). **`reattach
  --accept-gap`** (O16, step 4): only on a `backfill = false` sink (`DaemonControl::reattach`,
  `ControlError::CanRebuild` otherwise; `POST /indexes/<name>/reattach?sink=&accept_gap=true`; `flusso
  reattach <index> --sink <name> --accept-gap`; `--sink` reads no env var); the edge waits for the
  engine's verdict (`SinkControl::Reattach { reply }`, `Reply<ReattachVerdict>`, at most 30 s:
  `Started` → `202`, `Refused(why)` → `409`, `Failed`/run ended/timeout → `503`);
  `SinkEngine::reattach` reads the records (detached, live only, marker on serving, seeded or not: a
  `backfill = false` sink never seeds; otherwise a refusal naming what works), checks the slot gate
  before its first write (`Erasing::may_loosen`: a reattach refused for the slot writes nothing, #499;
  guards: engine `a_reattach_refused_for_the_slot_writes_nothing`, the world's rule that a gap added
  with no stream held is a violation, live `a_process_without_the_slot_waits_its_reindex_refuses_its_reattach_and_changes_no_record`),
  `ensure_index`, the gated `Erasing::record_gaps` (the kept list plus `{from: the record's through,
  to: None}`; a record with no `through`, as a detach during a rebuild leaves it, gives a gap that
  refuses every position up to its end, as documented: fence `a_gap_with_no_start_refuses_up_to_its_end_what_the_detach_still_vouched`),
  `forget_detachment` (the commit point; guard:
  `a_reattach_killed_before_any_step_comes_back_with_its_gap_or_detached`), attach; `take_attached` sets
  the last gap's `to` where the lane stands (`SinkEngine::place`: `progress.lane` through
  `SourcePositions`, the daemon's `CapturePositions`), tells the fence (`Observer::on_lane_gaps`)
  **before** the lane opens, then keeps them (`record_reattached`, through the gated
  `Erasing::record_gaps`, as is a read's settle in `known_gaps`: no gap list changes with no stream
  held, the review of #503, M1; a failure fails the run and the restage completes it). An `Attached`
  taken once the stream ended is still taken (the builder routes the lane's items to it), its end
  left open in the records; the next read while this process holds the slot writes the attach's
  place it remembers (`SinkEngine::refused_ends`: the gate passes only with the records as this
  process knows them; never below the gap's start, `not_below_start`), and a later process, with no
  memory, settles it at the larger of where its lane stands and the gap's start (the second review
  of #503, F1; issue #510). A refusal's line names its reason
  (`NotHeld::reason`). An `ensure_index` recording a generation's uuid keeps the marker's stamp
  (`set_uuid`, F2: the holder reads the marker as it last read it). Guards: `tests::detach`'s
  `an_attached_taken_after_the_stream_ended_writes_its_gap_end_only_once_held`,
  `the_settle_of_a_refused_attach_end_writes_the_attach_place`,
  `a_refused_attach_end_settled_by_a_later_process_is_where_its_lane_stands`,
  `a_refused_attach_end_is_not_written_over_another_processs_change`,
  `a_settle_refused_at_the_gate_writes_nothing_and_says_why`,
  `an_attach_end_refused_for_unreadable_records_*`; the adapter's
  `whole_marker_writes_carry_their_stamp_and_partial_ones_keep_it`; the world's
  `an_attached_taken_after_the_stream_ended_writes_no_gap_end`, `AttachesLate`/`AttachAfterTheEnd`,
  and its rule that this process changes no gap and stamps no marker naming an existing generation
  with no stream held). The gaps live in the seed marker (`gaps: [{from, to}]`, OpenSearch `_update`;
  an older single `gap` reads as a list of one; `Detachment.gaps`; only the seed of a generation
  created after them drops them, the reviews of the closing round, A, and of round 14, B-1: a seed of
  the generation the alias already served keeps them, `plan::seeded`; on a sink that can backfill,
  `SinkEngine::request_backfill` never asks a backfill of an index keeping a gap whose target is the
  generation reads see (`gaps_kept` and not `Sink::is_rebuilding`): it owes a rebuild through the
  pending-reindex path instead (`owe_rebuild_over_a_gap`, the lane's reason `REBUILD_OVER_A_GAP` while
  it waits for the slot), and the adapter's reindex moves such an unseeded marker
  (`plan::reindex_moves`); an index with no gap is backfilled in place, as on `main`). A start on a `backfill = false` sink puts a `detached`
  record that isn't live only, or one beside a marker off the generation reads see (D), back live
  only on that generation (`Records::demote(mapping, true)`), so a reattach applies. A record written
  while nothing served the index (its generation deleted from under the sink) names no generation:
  never finished, never reattached; so does one naming a generation a hand deletion freed (issue
  #492: generation numbers are reused once every generation is gone; the world leaves both out of its
  liveness). Every detach records `through` (`Detach.through`, the lane's place before it
  leaves the minimum) and carries it on `LaneHealth::Detached`, where the fence freezes (S3: what is
  refused after a reattach starts where vouching stopped). The fence refuses a position in `(from,
  to]` of any gap at once (`FenceOutcome::InGap`, `/wait` `409` `reason: gap`, naming that gap),
  vouches between gaps as usual; an unknown end stretches its gap; the seed clears them. Only a read
  while this process holds the slot (`Rereads::holding`) settles a gap end it can't read
  (`known_gaps(.., settle)`, `SourcePositions::parses`; a staging hears the gap and flags it,
  `gaps_unsettled`): an unknown `to` becomes where the lane stands (nothing of it landed since, so
  the gap still covers what was dropped), but never below the gap's start (#510: where reads stood
  at the detach can lie past the slot's position, another lane holding it behind; the next stream
  then redelivers everything the lane dropped, so it lost nothing and the gap settles at
  `(from, from]`, empty, kept until a seed; guards `an_open_gap_settled_behind_its_start_ends_at_its_start`,
  `an_open_gap_settled_past_its_start_ends_where_the_lane_stands`), an unreadable `from` unknown
  (reaching back only into the past). **A gap ending at or below its start is empty** (`sink::Gap`'s
  doc): the lane lost nothing, and the fence's `gap_holding` leaves it out by name, so it refuses
  no position, an inverted `(24, 4]` a build before #510 wrote included (guard
  `a_gap_ending_at_or_below_its_start_refuses_nothing`); `/status` lists it as an ordinary gap. `Records::record_gaps` takes a decision over the list kept (`DecideGaps`); OpenSearch writes it
  conditionally on the marker's `if_seq_no`/`if_primary_term`, reading again on a conflict; the
  attach takes its gap by its start, open or not, and only ever moves its end later (S-a': another
  process believing it held the slot may have settled it at a stale place). A gap entry that can't
  be read is a gap with unknown ends, never no gap (`/status` `settling: true` while an end is
  unknown); after an attach, kept gaps with such an end are settled at the next turn while held. A reattach reuses an open last
  gap starting at its record's `through` (one gap per detach); a failed record delete is read again
  (gone: the reattach goes on). **O29 (narrowed by the owner on 2026-11-26): this process destroys or rewrites no record
  another process may rely on unless it holds the slot; plain writes behave as on `main`. Cut on
  2026-11-27: another process's change to the records stops the deployment, nothing is reconciled.
  The fence: a lane answers `starting` from the moment a new stream may answer until its own records
  were read under that stream; `gap`, `detached`, `rebuilding` and `backfilling` take precedence as
  themselves.** `engine::Rereads`: the ingest engine opens the stream only through
  `Rereads::open(source.live())` (tripwire `the_live_stream_is_opened_only_through_rereads_open`;
  `ChangeCapture::streams_opened`, counted by Postgres, makes the fence read every lane as unread
  while the source opened more streams than `Rereads::opened`); reads count per lane, for the
  stream they began under (`read_begins`). **Record writes:** the engine holds its sink only as
  `sink_engine/slot.rs`'s `Plain` (the `Sink` inside reachable from that module alone, so an
  erasing call elsewhere doesn't compile, however spelled), whose `Erasing` checks
  `Rereads::may_erase_records` (the stream held, or the run ended cleanly: `Held`/`finished`, sound
  because a live stream ends `Ok` only when the deployment is over; with no ingest engine wired,
  `will_open` unset and nothing opened, as on `main`) **immediately before each sink call**, never
  ahead of the awaits before it. Gated, each a simple wait: a seed (owed per index, `OwedSeed`, when
  met on an open lane: its documents are written, only `mark_seeded` waits; it lands once the slot
  is held (its gate reads records read under an earlier stream again first) and nothing is in
  flight; refused on #479's blocked generation it parks its lane `SeedBlocked` as the probe; a
  seed met on a parked lane is that lane's probe and waits out of the grant until an opening,
  `seed_waits_for_slot`; a stop cuts a seed that can't land, acknowledging it unseeded), the
  failed-detach clear, a reattach (refused with the reason; its gap stays and is reused), a reindex
  (restaging), a rebuild (owed; `retry_rebuilds` waits for the slot), a demotion and a detach (both
  delete every generation but the serving one: a staging with no slot takes the lane as detached
  and undecided, `LaneState.undecided`, and the first read while held decides it). A backfill
  resumes from its walk checkpoint unless a gap is kept (`request_backfill`, `known.keeps_gaps`).
  Safe without the slot, each with its reason in `slot.rs`'s table (the one home of every record,
  marker and generation write): a finished rebuild's record, the `Fresh` staging's reindex,
  `ensure_index`'s marker rewrite and auto-created generation delete, the read's put-back of a
  half-moved marker, gap writes, walk checkpoints. **Another process's change stops the
  deployment** (`sink_engine/known.rs`, the one definition, its table in the module docs), judged by
  **who wrote the records**, never by predicting what a write leaves (the review of round 10): every
  record and marker write carries a `sink::Stamp` (`KnownRecords::stamp`: a writer token made once
  per sink engine at process start, never persisted, and a write number), which the sink stores and
  returns (`Detachment.record_stamp`/`marker_stamp`); forgetting a record writes a tombstone carrying
  its forgetter's stamp, conditional on the version read, never a delete. A sink that keeps records
  answers `Sink::records()` with its `sink::Records`, whose record and marker writes take the stamp
  and have no defaults, and the engine writes through it alone on such a sink, so no marker goes out
  unstamped (the review of round 11, m-2); the OpenSearch adapter writes every whole record or marker
  through `put_if`/`put_meta`, which stamp it. Its decisions over the meta documents are pure plans
  (`detachment/plan.rs`, re-exported as `sink_opensearch::meta`: documents read in, writes out, the
  HTTP code sending each conditionally); `meta::memory` (feature `testing`) runs the same plans over an
  in-memory meta index. **A gap is dropped only by the seed of a generation created after it** (the
  reviews of the closing round, A, and of round 14, B-1): a detach that moves the marker keeps its gaps in `detaching_from`, a rebuild or demotion
  over a marker no detach moved makes it, a created generation and a reindex rewrite the marker
  carrying both (`rewrite_marker`, conditional; only a seed of a newer generation drops them), and the
  put-back and a live-only demotion restore every gap from both places (S-1). A marker carrying
  `detaching_from` reads as moved, never on serving, whatever its number (a generation deleted from
  under it lets the next take the same number). No plan deletes the generation the alias serves (E).
  **The marker's `uuid` always names the generation in its `active_generation`, or is absent**, and
  `seeded` and `walked` too (the review of round 13, F; of #498, round 3, m2): a live-only demotion
  (`plan.rs`'s `restored`) takes `seeded` and `uuid` from the marker itself when it stands on the
  serving generation under no other uuid than the live one, else from a `detaching_from` naming the
  serving generation only when its uuid is the live one (`Kept.serving_uuid`, read on a live-only
  demotion only: a number is taken again once a detach or a hand deletion freed it, so a number alone
  proves nothing), else goes back unseeded with no uuid; the gaps come back from both places either
  way (guards `a_demotion_over_a_number_taken_again_takes_only_what_names_the_live_generation`, the
  world's `a_demotion_over_a_number_taken_again_drops_nothing_unrecorded`). A uuid naming another
  generation makes the next `ensure_index` delete the generation as "not the one flusso created",
  unless the alias serves it (`adopt_uuid`, the second line of defence). A generation's uuid is recorded
  only on the marker still naming it, by a conditional write (m-B, `record_uuid`). A start refreshes
  the generation the alias serves whatever its seeded flag (m-C). Every meta-index read goes through
  one helper, `generations.rs`'s `meta_read` (`get_meta`, `read_kept`): on a shard not ready, and only
  then (m-D), it waits for the meta index's primary and reads again, until the read succeeds or one
  deadline passes (a fifth under the client's `timeout_secs`, 0.5–30 s; then a `SinkError::Read` naming
  the meta shard). The wait asks cluster health for `wait_for_active_shards=1` beside `yellow`:
  OpenSearch answers `yellow` at once for an index just created whose primary is still initializing
  (#500), so a status alone ended the wait early. Any failure is a `SinkError::Read`, never "write
  failed" (H, and CI's `many_indexes_staged_at_once_each_get_their_own_generation`). A
  live-only detach tolerates a failed generation listing (its deletes are best effort; m-4). A detach over a record already detached or rebuilding keeps its `through` (and a detached
  one its `since`): the serving generation lacks every change from the first drop. A read is the same when
  each document carries this writer or is exactly what was last read (the record: presence, version,
  stamp, state, attempts, `through`; the marker: stamp and gaps); an unstamped document is adopted at
  a start and foreign to a running process once it differs; a write of unknown outcome needs nothing
  kept, since the next read shows its stamp, what was read before, or something foreign; a failed
  call counts as landed exactly when the record read back while held carries its own stamp
  (`slot::settled`); a gated write with nothing read of its index reads the records first, so no own
  write goes out unjudged (m-3); a read under the same held opening, `Rereads::held_or_alone`, never after a clean end,
  is adopted; the failed-detach clear forgets only a record stamped by this process, and a lane's own
  landed detach found by the read again is taken as detached, as staging takes it; every gated write
  stands on records read under the opening held now (`slot`'s `held_fresh` reads stale ones again
  first), a refusal names why (`slot::NotHeld`: no slot, the read that failed, another's change), and
  a change found by any read stops; a lane taken detached on a read from an earlier stream is read
  again); anything else that
  differs is `Change::Foreign`, the run returns `EngineError::ForeignChange`
  (`stops_the_deployment`) from staging or `Run::advance`, the read is not counted, the supervisor
  ends the deployment with it (no restart, the other sinks stop too) and the CLI exits 1. No change
  of the index is confirmed past what its records cover: `Progress::hold_while_unread` holds
  confirmation while a detached lane is unread, and attached or parked lanes write nothing before
  their read. One deployment never meets it (its OpenSearch sinks on distinct clusters, which `run`
  checks by `cluster_uuid`, every cluster at once, at most 10 s, after binding its listeners: the
  review of the closing round, C), own writes of lost outcome included
  (`a_single_process_never_stops`, whose world lands and fails every write). Two OpenSearch sinks on
  one cluster share every name there (the deployment's `prefix` alone): `run` refuses them
  (`clusters::distinct_clusters_online`) and `check` reports them as a `shared_cluster` error of its
  report; both ask each sink's cluster its `cluster_uuid` (`GET /`,
  `OpensearchSink::cluster_uuid`), so two URLs of one cluster are found, and `check --offline`
  compares URLs only (`clusters::cluster_findings`); a sink whose URL can't be resolved or whose
  cluster can't be asked (a `cluster_uuid` of `_na_` or empty included: a cluster not formed yet, B;
  the read fails as `SinkError::Read`, no "write failed") is `check_skipped` in `check` and only logged
  by `run` (`commands/run.rs`'s `bind_then_compare_clusters`: the listeners first). Sinks on different
  clusters (a backup) are accepted (S-4). What the stamps rely on from OpenSearch is pinned by
  the adapter's `detachment::tests` (request bodies, and
  `every_record_or_marker_body_carries_the_callers_stamp`) and, on a real cluster, `seeding`'s
  `who_wrote_each_record_survives_every_write_as_opensearch_answers_it`,
  `a_gap_comes_back_with_the_marker_onto_the_serving_generation` and
  `two_urls_of_one_cluster_answer_one_cluster_uuid`. The world's `Store`
  (`libs/3-daemon/src/fence/tests/gate_world.rs`) keeps its meta index in `meta::memory` (a
  path-only dev-dependency with `testing`, which `cargo publish` strips: with a version, packaging
  resolved the registry's adapter, which has no `testing` yet), so the
  stand-in decides as the sink does, for this process and the other alike (`MemoryMeta` gives each
  generation a uuid and models `ensure_index`'s uuid check, the uuid record and the alias attach); its
  oracle adds that what reads see moves only by a seed (`read_by`: the world's own ledger of the
  generation the alias serves and its uuid; deleted, emptied or recreated is a failure, but for a write
  carrying a uuid a hand deletion freed, #492), that a seed into the generation reads already saw
  drops no gap, that every third change is a delete whose dropped row keeps its document in the
  generation reads saw (if a seed had completed on it) until reads see another one seeded past it or a
  reattach's gap ended before the wait (B-1), and that a `backfill = false` sink's detached lane comes
  back by a reattach, or a start and a reattach. **The world kills a process inside an operation of
  several writes** (the review of #498, round 2; `Event::Killed`, drawn often): a detach, a rebuild's
  begin, a demotion, a seed, an ensure creating its generation, or a reattach (its gap, then the
  forget that is its commit point) lands its first writes (`MemoryMeta::die_after` cuts each: a
  plan's steps and best-effort deletes, the seed's alias move, marker and record delete; the world's
  `Store::killing_one` a reattach's single writes), the call then never returns, and the next
  process starts as it was, with `--skip-backfill` or with `backfill` flipped (pinned:
  `a_detach_killed_mid_rebuild_*`, `a_process_killed_inside_any_operation_*`, which kills a detach
  on both sinks, so during a rebuild). **A record names the generation reads see** (#515): a seed
  killed past its alias move drops the generation its record names, so a rebuild and a demotion
  write the record's `serving` from the alias they read (`plan.rs`'s `name_serving`), never a copy of
  the field; and a read judges an unseeded marker no detach moved, off its record's generation,
  against the alias (`plan::may_be_on_serving_beside_a_record`, one more alias request in that state
  only): on the generation the alias serves it is `MarkerAt::Serving`, so a `rebuilding` record beside
  it is detached again (`DetachAgain`), never backfilled in place, since a backfill writes only rows
  that exist and that generation kept the documents of rows deleted while the lane was detached (the
  plan's rule "a backfill never goes in place into a generation reads saw while the lane dropped
  changes", the gap rule's twin). A moved marker keeps reading as moved, so the first start after
  such a kill resumes the complete rebuild in place. That kill is no longer a dead end: a
  `backfill = false` lane is reattached, a `backfill = true` one rebuilt (pinned:
  `a_rebuild_is_never_backfilled_into_the_generation_reads_saw_while_it_dropped_changes`,
  `a_rebuild_over_a_killed_seed_and_a_killed_demotion_vouches_for_no_deleted_row`,
  `a_seed_killed_after_its_alias_moved_beside_a_rebuild_record_is_reattached`,
  `a_seed_killed_after_its_alias_moved_is_rebuilt_once_backfill_is_on_again`, the plan's
  `a_marker_on_the_generation_the_alias_serves_beside_a_record_naming_another_is_on_serving` and
  `a_rebuild_or_a_demotion_records_the_generation_the_alias_serves`, `meta::memory`'s
  `a_seed_killed_past_its_alias_move_still_reads_as_its_rebuild`, the adapter's request test
  `a_marker_off_its_records_generation_is_judged_by_the_alias`, and the `detach_rebuild` e2e
  `a_rebuild_over_a_killed_seed_and_a_killed_demotion_never_seeds_what_reads_see`); the liveness
  checks skip only a record a hand deletion stranded (`stranded_by_a_hand_deletion`, #492's shapes).
  **The world's sends land, then register** (the review of #498, round 3, F2;
  the world on `main` had this too): `World::send` runs each lane send unconstrained by tokio's
  per-poll budget and requires it to land (a world step sends a whole replay in one poll), an item is
  registered in `Progress` only once its lane took it, as `ingest/commit.rs`'s `publish` does, and the
  lanes are a deployment's size (`LANE_BACKSTOP`); guard `a_replay_past_the_per_poll_budget_reaches_every_lane`. **A panic in any engine task fails the case** (#510: `World::note_panic`, the run's `JoinError` at `settle_once` and `stop`; the world restarted a panicked run like a failed one, so a `debug_assert!` firing in sink tasks went unseen; guards `a_commit_point_gap_settled_behind_*`). **A lane another process drops loses only what no reattach gave up** (#511: `World::another_process` starts the dropped range it records past the changes this process's own reattach accepted as lost, `lost_from`, as under a record already there; the other process's record still says where its own reads stood; guard `another_process_dropping_a_change_a_reattach_gave_up_takes_nothing_more`). **A commit point's open gap ends where the replay begins** (#508): a reattach killed after its commit point leaves its gap open, settled by the next opening's read where the lane stands, so the world's `World::open` ends it just before the first change of the lane's index that opening redelivers (the replay starts at the slot's position, which can lag the horizon), else at the horizon: exact, so an engine settling the end earlier fails a wait (guards `a_gap_settled_under_a_replay_ends_where_the_replay_begins`, `a_wait_inside_a_gap_settled_under_a_replay_vouches_for_nothing_it_lost`). The engine's `Gate` (`tests::detach`) keeps what it is
  asked and nothing more (item 1). A staging that finds the index seeded on another target than its outstanding backfill
  asked for is foreign too. Every read tells the fence its gap list, empty included (a created
  generation drops the gaps). Open (#490, an owner lease, and reconciliation if ever): a sink call
  already begun when the stream ends (`mark_seeded` refreshes the whole generation and drops others
  before its marker write; `begin_rebuild`/`demote` delete generations before their conditional
  writes), and the time before this process notices Postgres dropped its walsender. **The read
  again:** after every opening `Run::read_again` reads each lane's records; a pass begins only while
  the slot is held and reads every lane it took in even once the stream ended (a lane held back by
  its own record write is read once that write lands: #513, guards
  `a_lane_due_behind_its_seed_is_read_and_written_once_the_seed_lands_with_no_slot`,
  `a_stop_during_a_failed_reconnect_drains_a_lane_due_behind_its_seed`). Every lane startable at
  once is read in one batch (`start_reads` → `SinkEngine::read_records_many` →
  `Records::detachments`: one flight drives the request, `Outcome::BatchDone`, and each lane waits
  for its own answer in a flight of its own, `Outcome::Read`; no write slot) and decides each when it
  lands (`read_landed`) with the function staging uses
  (`decide`/`act_on_records`); another process's rebuild is taken over only at a process's first
  staging. A lane that can start only later (its own record write out, or opened unread since) is
  read in a batch of its own when it can, with its own meta-shard wait: waiting for the running
  batch would hold it behind a sibling's slow read (#502). The OpenSearch sink answers a batch in one
  `_mget` per 100 indexes, each index decided from its own documents, one meta-shard wait shared by
  the indexes whose documents say it isn't ready; a request the destination answered and refused
  whole is read again index by index, at most `sink::READS_AT_ONCE` (8) at once, but one that gets no
  answer (a connection failure, a timeout) or whose login or permissions are refused fails every index
  still to read at once, with no further request (`detachment.rs`'s `Refused`; guards
  `a_request_that_gets_no_answer_fails_every_index_at_once`, `a_refused_login_fails_every_index_at_once`);
  the port's default for other sinks reads each index alone, at most 8 at once. A batch still out for
  an earlier opening is given up (`give_up_reads_before`, aborted; its lanes land as
  `Outcome::GaveUp`, or as `Read` when the answer was handed over first, dropped alike: `abandoned`
  counts in `writing()`), so the lanes are read under the new one at once. A read is judged
  (`judged`, another process's change included) when it lands and only while it counts: a given-up
  one's answer can predate this process's own writes since (guard
  `a_read_given_up_for_a_newer_opening_stops_nothing_whatever_it_found`). Nothing of a lane is
  granted, seeded or substituted until its own read under the held opening, nor while its read is
  due or out, even once the stream ended meanwhile, since that read may find another process's change (`Run::unread`,
  checked in `pick`, `runnable_complete` and `awaits_a_substitute`; guards
  `a_lanes_writes_wait_for_its_read_when_the_stream_ends_during_it` and the world's
  `a_lanes_writes_wait_for_its_read_once_the_stream_ends`), and its owed seed, detach, clear,
  reattach and owed rebuild wait for it too (`waits_for_its_read`), so one index's slow read holds
  only its lane (#502). Read failures are decided when the read again ends (`read_again_done`): a
  failed lane is restaged alone with ensure's rules (`left_unread`, #471's rule), but when no index's
  records could be read (no read of the pass got through: the destination down, a refused login) the
  sink's run fails, for the daemon's backoff and `last_error`, its error naming the sink and how many
  indexes failed; so a one-index sink fails its run on any read failure after a reopen; a detached
  lane's failure leaves it unread (`given_up`). A lane's read starts only once no write of its
  records is out (`records_in_flight`; a checkpoint starting while it is out is harmless, the read
  being judged by who wrote), and its restage and `Attached` wait for its read (`lane_reading`,
  `waits_for_its_read`: the attach's end is a gated gap write and stands on it). Where #499 and #502
  meet: a reattach and an `Attached` wait for their lane's read after an opening; an attach end the
  gate refused (`refused_ends`) survives the lane's per-lane restage and is written at the attach's
  place by the read after it, and until then the fence hears that remembered end, not the open one
  read (`known_gaps`' `heard`, guard `a_read_landing_with_no_slot_hands_the_fence_the_remembered_attach_end`),
  an attach end written forgetting only its own (`forget_refused_end`,
  `an_attach_end_written_forgets_only_its_own_remembered_end`); a reattach waiting when no index's
  records could be read is answered as the sink's run fails (guards: `a_reattach_waits_for_its_lanes_read_after_an_opening`,
  `an_attached_waits_for_its_lanes_read_after_an_opening`,
  `a_reattach_waiting_when_the_sink_fails_is_answered`,
  `an_attach_end_refused_for_unreadable_records_is_written_once_they_read`, the world's
  `a_late_attached_and_a_held_read_hold_every_rule_at_once`). A
  lane stored open while unread (`store_lane`, `opened_unread`) is read in the same go, which clears
  `opened_unread` (`unread_taken_in`), so no second full read follows. `advance` asserts (debug)
  that no lane counts unhealthy while every lane is open. The daemon's first staging is unchanged:
  it still ends only when every index is staged or set aside (#120's order, and the startup
  backfill coalescing), so a start whose one index's meta read retries holds its siblings for that
  read's bound (24 s), where a reconnect holds them for nothing. Guards: `tests::detach`'s
  `after_an_opening_a_slow_records_read_holds_only_its_own_lane`,
  `after_an_opening_a_failed_records_read_restages_its_lane_alone`,
  `a_restaged_lane_is_read_again_on_its_own_while_a_siblings_read_takes_long`,
  `a_lane_whose_read_is_out_is_not_written_until_it_lands`, the ten-lane
  `a_lane_past_the_staging_bound_is_read_without_waiting_for_slower_ones` and
  `a_lanes_clear_waits_for_its_own_read_past_the_staging_bound`,
  `a_read_left_from_an_earlier_opening_gives_way_to_the_new_one`,
  `after_an_opening_every_lanes_read_failing_alike_fails_the_sinks_run`,
  `a_parked_lane_whose_read_again_fails_leaves_no_lane_counted_unhealthy`,
  `a_lane_taken_in_after_its_restage_is_read_once_and_nothing_twice`; the world's per-index read hold
  (`HoldRead`, `OneReadHeld`, pinned `one_lanes_held_read_holds_only_that_lane`); and
  `detach_reconnect`'s item 17 (a `503`, a read block and a closed meta index). The fence keeps a
  rebuild across a detach heard again; `on_lane_rebuild` with none ends it. Still open, as on
  `main`: a late plain write from a process whose walsender Postgres dropped before it noticed
  (real fencing is its own issue). Guards: `fence::tests::gate_property`;
  `fence::tests::gate_world::every_lane_vouches_only_for_what_it_holds` (real sink engines over a
  stand-in that judges each write; one capture per process; the world's own record of whether this
  process holds a stream; streams ending, another process's drop, rebuild, finished rebuild or
  reattach, this process's own failed detach, new processes; a stop starts a fresh process, which
  must converge; nothing confirmed past what is recorded or held; its runs and mutation results are
  in the note's §10a) and `a_single_process_never_stops` (the same world with no other process);
  `known::tests`; `daemon::tests`' `a_change_by_another_process_stops_the_deployment`;
  `tests::detach`'s `*_stops_the_deployment`, `*_stops` (each foreign change, staging and run),
  `a_stream_that_ended_seeds_nothing_over_a_detach_written_since`,
  `a_stop_while_an_opening_failed_still_drains_the_lanes`, `a_clear_waits_*`,
  `a_reattach_is_refused_while_no_stream_is_held`, `a_reindex_*_while_no_stream_is_held` /
  `a_reindex_waits_for_the_slot_before_it_rewrites_a_record`, `a_seed_met_without_the_slot_*`,
  `a_start_staging_before_the_stream_opens_demotes_nothing`,
  `a_detach_with_no_slot_held_waits_for_the_slot`,
  `an_owed_rebuild_begins_at_once_when_the_slot_comes_back`,
  `a_parked_seed_without_the_slot_waits_without_spinning`,
  `an_owed_seed_meeting_a_blocked_old_generation_parks_its_lane`,
  `an_owed_seed_whose_target_changed_meanwhile_never_lands`, the eighth re-check's
  `a_rebuild_taken_over_at_a_start_resumes_its_walk`,
  `a_detached_lane_is_asked_no_backfill_at_the_next_opening`, `a_stop_drains_a_lane_parked_on_*`;
  `gate_world`'s pinned event lists (not seeds: a seed replays another list once the strategy
  changes; `PROPTEST_CASES` sets both properties' cases), each asserting a stop where it ends in one:
  `a_reattach_waiting_*_as_the_stream_ends_deletes_no_record`, `*_ends_in_a_stop*`,
  `*_drops_nothing_unrecorded`, `an_owed_seed_waits_for_a_read_under_the_stream_now_held`,
  `a_reattach_over_anothers_reattach_*`,
  `a_gap_heard_before_the_index_was_created_again_is_forgotten`, `*_never_stops_a_single_process`,
  `an_owed_seed_never_lands_on_a_read_answered_under_an_earlier_stream`,
  `a_rebuild_restart_whose_read_back_is_lost_never_stops_a_single_process`,
  `anothers_detach_from_the_same_place_ends_in_a_stop`,
  `a_lane_restaging_on_its_longest_backoff_is_served_by_the_end` (the liveness phase outlasts the
  minute-long backoff), `another_process_s_detach_of_a_rebuildable_sink_carries_the_gaps`,
  `a_gap_survives_a_backfill_flipped_on_and_off_again`,
  `a_gap_survives_a_failed_detach_s_clear_and_the_put_back` (a sink's `backfill` flips between
  processes: `FlipBackfill`), `a_detach_over_a_detached_record_keeps_where_the_drop_began`,
  `a_live_only_detach_over_a_moved_marker_leaves_it_moved`,
  `another_process_never_reattaches_beside_a_moved_marker`; `known::tests`; `slot::tests`'
  `every_gated_write_reads_records_from_an_earlier_stream_first`, `a_refused_gated_write_names_why`,
  `a_record_keeping_sink_has_its_marker_writes_stamped`,
  `a_gated_write_with_nothing_read_reads_first_and_never_stops_one_process`;
  `tests::detach`' `a_rebuild_restart_detach_with_no_through_never_stops_one_process`,
  `a_failed_live_only_demotion_is_not_taken_as_done`,
  `anothers_detach_from_the_same_place_is_never_taken_for_ours`,
  `many_failed_rebuild_tries_never_stop_one_process`,
  `a_rebuild_restart_whose_detach_is_unknown_writes_nothing_until_a_read`,
  `a_rebuild_restart_whose_read_back_failed_once_is_cleared_and_goes_on`,
  `the_clear_forgets_no_record_another_writer_stamped`,
  `a_seed_whose_record_delete_failed_deletes_it_and_never_stops_one_process`,
  `a_rebuild_that_landed_unseen_never_stops_one_process`,
  `a_reattach_whose_delete_failed_finishes_either_way_without_a_stop`,
  `a_read_after_a_clean_end_judges_another_process_s_change`,
  `a_detach_that_landed_unseen_is_taken_as_done_from_its_read_back`,
  `a_failed_detach_read_again_before_its_clear_is_taken_as_landed`,
  `a_rebuild_restart_whose_detach_failed_writes_nothing_onto_its_record`; `gate_world`'s
  `a_demotion_never_stands_on_records_read_under_an_earlier_stream`,
  `a_retried_rebuild_reads_records_from_an_earlier_stream_first`,
  `a_change_found_by_a_gated_write_s_read_stops_the_deployment`,
  `a_lane_taken_detached_on_a_read_from_an_earlier_stream_is_read_again`; `clusters::tests`'
  `two_opensearch_sinks_on_one_cluster_are_refused`,
  `urls_that_differ_pass_the_url_comparison`, `sinks_answering_one_cluster_uuid_share_a_cluster`,
  `a_cluster_that_cannot_be_asked_is_a_skipped_check`,
  `a_sink_url_that_cannot_be_resolved_is_a_skipped_check`; `check::tests`'
  `sinks_on_one_cluster_are_an_error_and_an_unresolved_url_a_skipped_check`; `check_report`'s
  `two_sinks_on_one_cluster_are_a_finding_of_the_report`;
  `a_process_whose_stream_never_opened_deletes_no_record`, `*_that_spans_an_opening_*`,
  `a_failed_read_of_a_detached_lane_never_fails_the_run`;
  `tests::parking::a_substitute_arriving_with_an_opening_is_written_only_once_read`;
  `progress::tests::detach`'s `a_detached_lane_*holds_confirmation*`; `fence::tests`'
  `a_detach_heard_again_during_a_rebuild_keeps_it_a_rebuild`,
  `a_stream_opened_past_the_counted_openings_vouches_for_nothing`; source-postgres's
  `idle_is_never_answered_below_the_streams_start` (`Landed::Idle`'s contract; `known_gaps`
  debug-asserts a settled end is never below its start, which the settle makes true by itself, #510). Nothing waits on a sink: one that is down holds the
  slot. **The attach** (R7, R8, step 3; nothing sends
  `SinkControl::Attach` yet): the sink engine numbers an attempt (`SinkEngine::attempts`), keeps it in
  `LaneState.attaching` and sends `Request::Attach { index, sink, attempt }` (again after a run
  restart); the dispatcher routes it on the builder's third channel (`Route.attaches`, read while a
  walk runs). The builder pauses its grants (`Builds::pause`; `choose` grants nothing), publishes what
  is ready, and once `Builds::is_quiet` (no slot, no running build) calls `Progress::attach` (a detached
  lane, for an attempt above its last: `newest` from `routed_ever`, which `forget_all` keeps; the same
  attempt on an attached lane is `Again`, anything else `Stale`), then publishes `LaneItem::Attached`,
  then acknowledges. The sink engine holds the `Attached` it waits for at the lane's front
  (`take_attached`, after `drain_detached` acknowledged every discard) and opens the lane; any other
  `Attached` is acknowledged and dropped. The daemon fence goes from `Detached` to `Writes` on the open.
  R7, with `Progress::any_detached` (an atomic load) gating each look-up of a lane: `publish_live` registers a skip on
  a detached lane, `publish_backfill` and `finish_snapshot` send it nothing, `start_snapshot`
  acknowledges its `Backfill` unserved, and `cut_detached_walk` cuts a walk only detached lanes asked
  for. `IngestEngine::confirm` measures advances afresh when the answer leaves `Free` (m6). Guards:
  `ingest::tests::attach` (the quiesce over a held build, a run dying between attach and `Attached`,
  stale attempts, R7, a cut walk, m6), `progress::tests::detach`'s attach cases, and `tests::detach`'s
  `items_before_attached_*`, `an_older_attempts_attached_is_discarded`,
  `a_second_attached_of_the_same_attempt_discards_nothing`,
  `a_run_restart_after_attached_never_writes_a_redelivered_earlier_item`. Guards (step 4):
  `tests::detach`'s rebuild cases (`a_reindex_of_a_detached_index_rebuilds_it_to_the_seed`,
  `an_attached_lane_stays_attached_across_a_sink_run_restart`, `a_reindex_after_an_attach_is_staged`,
  `a_reindex_of_a_rebuild_is_ignored_unless_it_parked`, `a_start_attaches_a_rebuild_or_demotes_it`),
  the reattach cases (`a_reattach_keeps_the_gap_deletes_the_record_and_attaches_the_lane`,
  `a_reattach_is_refused_where_it_does_not_apply`,
  `a_reattach_cut_short_before_its_attach_completes_its_gap_once_the_slot_is_held`) and O29's
  (`a_lane_the_records_say_detached_once_the_slot_is_held_is_taken_as_detached`,
  `a_staging_once_the_slot_is_held_counts_as_the_read`); `ingest::tests::attach`'s O27 case; the
  OpenSearch `detachment::tests::record` rebuild kill matrix, demotion, seed and
  `a_reattach_keeps_its_gap_with_the_seed_marker`; the daemon's `fence::tests`
  (`a_fence_on_a_rebuilding_lane_vouches_for_no_change_dropped_while_detached`,
  `a_reattached_lane_vouches_only_from_its_attach`,
  `an_open_gap_refuses_everything_past_its_start_and_a_seed_ends_it`,
  `a_detach_freezes_where_the_sink_recorded_it`,
  `a_sink_that_has_not_read_its_records_since_the_slot_opened_vouches_for_nothing`); the CLI's
  `http::tests` (`a_reindex_of_a_rebuild_starting_or_running_is_refused_with_409`,
  `a_wait_inside_a_reattachs_gap_is_refused_with_409`,
  `a_reattach_is_refused_unless_it_applies_and_queued_when_it_does`, `status_shows_a_lanes_gaps_until_a_seed`).
  Guards (the detach): `tests::records`, `tests::detach` (a refused probe, the
  drain and a healthy sibling sink within 100 ms, a restaging lane, a landed probe dropping the ask,
  `NotKept` with the parked item still written, a failed record, one that landed although its call
  failed, a run dying mid-record, a restarted run, a reindex, every staging pair, a staging during a
  run, the fence heard before the minimum is left), `progress::tests::detach`,
  `detachment::tests` and `detachment::tests::record` (the kill matrix over a stand-in meta store:
  killed before each write, the next staging reads nothing kept, the marker put back, or detached),
  the daemon's `fence::tests::a_detached_lane_answers_at_once` /
  `a_lane_detached_before_the_start_answers_detached_at_once`, and `seeding`'s live cases
  (`staging_reads_the_records_in_one_request_then_asks_what_it_asked_before`).
- **A document a script fails on is decided on the ingest side (issue #198).** A
  `DocumentBuilder` may return `Document::Failed { id, failure: BuildFailure }`; the ingest engine
  resolves the index's `FailurePolicies` (the same `on_error` the sink engines use, handed to it by
  the daemon via `IngestEngine::with_failure_policies`): `Stop` returns `EngineError::DocumentFailed`
  before anything in the batch is published (the change is retried after the restart), `Skip` reports
  `Observer::on_document_failed` and publishes nothing for that id, so every sink keeps its indexed
  version and the position still advances. Guards: `skip_policy_leaves_a_failed_document_out_and_keeps_going`,
  `stop_policy_fails_the_ingest_engine_on_a_failed_document`. **JSON flusso can't read is
  one too (issue #600)**: past 127 levels, a lone surrogate, a number past `f64`
  (`value.rs`'s `Malformed`, named by the deepest field the read got to). JSON broken outside every
  field's value is the query's doing and stays a query error, as does everything Postgres refuses.
  **So the document query must not fail on a row's values (issue #606)**: integer expressions run in
  `numeric`, levels past 50 fields are `row_to_json` (no `jsonb`), array `transforms` read `json` and
  pass on what Postgres can't decode (`sql::UNDECODABLE`, a `Failed` document). What still fails (a raw
  filter, a view, `float8` overflow) is never traced to a document: Postgres may run user SQL on rows
  no document reads, so probing blamed healthy ones. `query_failed` says so. Guards: `integration`'s
  `an_integer_overflow_in_an_aggregate_*`, `a_wide_level_holds_json_that_jsonb_refuses`,
  `an_array_element_postgres_cannot_decode_*`, `flusso-cli`'s `refused_values` e2e.
  Guards: `integration`'s `a_row_holding_json_flusso_cannot_read_fails_its_own_document_alone`,
  `value::tests`' `an_unreadable_document_names_the_deepest_field_the_read_got_to` and
  `json_broken_outside_every_field_is_a_query_error`, `flusso-cli`'s `unreadable_documents` e2e.
- **A staging reports what it found of every index, and `Status` shows only that (issue #574).**
  `Observer::on_sink_started(sink, &SinkStaging)` carries one `engine::IndexStaging` per index of the
  sink (`libs/2-engine/src/staging.rs`: `Seeded`, `Backfilling` (asked now or still outstanding),
  `Rebuilding`, `Unseeded` (`--skip-backfill`, a staging a stop cut short after it asked the sink, a
  rebuild over a gap that waits), `LiveOnly` (`backfill = false`: the sink is never asked whether it
  is seeded), `Detached` (also a lane taken detached while its record write waits for the slot),
  `SetAside` (its lane is left `restaging`, whose own staging reports it: not ensured, owed a reindex,
  or not reopened under the stop), `NotStaged` (nothing learned: a staging begun under the stop, which
  ensures and asks nothing, and under a `Fresh` source cut by the stop both the indexes it never
  reached, whose lanes are open, and the ones the sink holds complete, whose seeds are stale with no
  rebuild staged)). A `SinkStaging` is built only by `SinkStaging::of`, which asks an
  outcome for each index, and the engine builds it in one place, `SinkEngine::staging`, over
  `self.mappings` with a total match on what each index's step returned: an index can't be left
  without an outcome, and a new exit of `stage_inner` can't reach `staged` without one. It is called
  last, after `reopen_restaged`, and reads each lane's health: a lane still `restaging` is `SetAside`
  whatever its step returned, so a sink engine restart never reports `Seeded` for a lane whose next
  retry reports `restaging` again. It rides
  `on_sink_started` rather than an event of its own so no observer hears the start without it. A lane
  staged on its own later reports `Observer::on_index_staged`, through one function
  (`report_staged`, which like `staging` passes what was found through `left_as(health, found)`: a
  lane left `restaging` is `SetAside`, whatever the sink answered): `restage` and `ensure_again`
  return what they found and the run reports it once it settled the lane's health
  (`writes.rs`'s `restage_returned` → `report_restaged`, after `store_lane`, so a lane the stop
  leaves `restaging` reports `SetAside` and a reopened one is heard open first), and an attach that
  asks no backfill (`attached_without_backfill`: `LiveOnly` on a `backfill = false` sink, a
  reattach; on any other sink, the test-only plain `SinkControl::Attach`, the sink is asked
  `seeding` and the answer reported). **`Status` stores only what was reported and reads the rest
  off facts it holds** (the review of #575; `libs/3-daemon/src/status.rs`). Every way an index state
  is set: `Pending` when the sink's map is built (nothing reported yet) and when its lane's health
  becomes `Restaging` (`set_lane_health`: staged again on its own, so what a staging found before no
  longer counts; a stored `Rebuilding` stays, since the engine reports where a rebuild ends);
  `Status::staged` from `on_sink_started` / `on_index_staged` (`SetAside` is the lane's `Restaging`
  report again, `Status::set_aside`: `pending`, a stored `Rebuilding` kept; `NotStaged` and `Detached`
  change nothing stored); `mark_backfilling` from `on_backfill_requested`;
  `mark_seeded` from `on_index_seeded`; `mark_rebuilding` from `on_index_writes_unseen`;
  `rebuilding_over` from `on_index_writes_seen` (a stored `Rebuilding` becomes `Pending`: the seed's
  report follows, or the rebuild was put back and the lane's `Detached` health shows; nothing is
  remembered to restore). At snapshot time `detached` overlays a lane whose health is `Detached`
  (the one home of that fact) and the top-level `indexes` reads `disabled` for an index the config
  disables (`Status::tracks`). A sink's map holds only the indexes it maintains
  (`with_ingest_indexes`: the enabled ones). A sink's phase: `Starting` at construction, `Failed` /
  `Stopped` from `on_engine_error` / `on_engine_stopped`, and `Status::following` at
  `on_sink_started` and, through `follow` (which moves only a sink already `backfilling` or `live`),
  after every index or lane-health change: `backfilling` only while an index on an attached lane
  reads `backfilling`, else `live` (so a `backfilling` sink whose only backfilling lane goes
  `restaging` reads `live` until the backfill is asked again, and a `failed` sink stays `failed` until
  its staging ends); the indexes are read under the phase's lock. `/readyz` follows the phase, so it differs from before in those two cases only; unseeded, live-only, detached and
  pending indexes hold neither. Across sinks `indexes` shows the first of `backfilling`,
  `rebuilding`, `detached`, `unseeded`, `pending`, `seeded`, `live_only` any sink reports. The
  metrics observer's `flusso.indexes.seeded` still counts `on_index_seeded` only: seeds by this
  process. Guards: `engine` `tests::staging`'s `a_staging_reports_what_it_found_of_every_index`,
  `a_staging_that_skips_the_backfill_reports_the_unseeded_indexes`,
  `a_sink_that_takes_no_backfill_reports_its_indexes_live_only`,
  `a_second_staging_reports_the_backfills_still_outstanding`,
  `a_fresh_staging_reports_every_rebuilt_index_backfilling`,
  `a_staging_under_the_stop_reports_that_it_learned_nothing`,
  `a_staging_a_stop_cuts_short_reports_what_it_had_found`,
  `a_fresh_staging_a_stop_cuts_short_reports_no_stale_seed`, `tests::parking`'s
  `an_owed_reindex_outlives_a_failed_run` (the restart's staging reports the owed lane `SetAside`),
  `an_index_staged_on_its_own_reports_what_it_found`, `a_restage_reports_what_it_found_of_its_index`;
  `tests::detach`'s `a_restage_returning_under_the_stop_reports_its_index_set_aside`,
  `tests::detach`'s `a_staging_reports_an_index_its_records_say_is_detached`,
  `a_staging_reports_a_lane_that_waits_for_the_slot_as_detached`,
  `a_rebuild_over_a_gap_that_waits_reads_restaging_past_its_staging`,
  `a_reattached_lane_reports_its_index_live_only`,
  `a_plain_attach_reports_what_the_sink_says_of_its_index`,
  `a_target_gone_mid_run_is_heard_restaging_before_its_staging_reports`; the daemon's
  `status::tests` (`an_index_found_seeded_at_start_reads_seeded_while_another_backfills`,
  `each_staging_outcome_reads_as_what_the_sink_found`,
  `an_index_reads_seeded_only_when_the_sink_found_it_seeded`,
  `an_index_set_aside_reads_what_its_own_staging_finds`,
  `a_detached_index_reads_detached_until_it_is_attached_again`,
  `across_sinks_an_index_reads_seeded_only_when_no_sink_says_otherwise`,
  `a_disabled_index_reads_disabled_and_no_sink_tracks_it`,
  `an_index_whose_lane_is_staged_again_reads_pending_until_that_staging_reports`,
  `a_rebuild_put_back_never_reads_a_state_shown_before_it`,
  `a_backfill_asked_during_a_staging_does_not_start_the_sink`,
  `an_index_set_aside_reads_as_its_restaging_lane_does`), `tests::restaged` (the real daemon: a target
  gone mid-run reads `pending` with the sink `live`, then `backfilling`, then `seeded`), `tests`'
  `a_rebuild_put_back_reads_detached_not_what_it_read_before`, and `tests::partly_seeded` (the real
  daemon, asserted while it runs: one index seeded, one backfilled, one disabled).
- **Observability is a trait, not baked in.** Both engines report to an `Observer`
  (`libs/2-engine/src/observer.rs`) — sync, cheap, no-op by default, set via `with_observer`;
  every sink-side event carries the `SinkName`, engine errors an `EngineId`. It depends only on
  the trait, never on metrics or a status backend. The daemon's `Status` phase falls back to
  `Starting` on an ingest error (the supervisor restarts it); only a clean
  `on_engine_stopped(Ingest)` is the final `Stopped`. `reports_lifecycle_and_progress_to_the_observer`
  guards the emit points. **Where time goes is one event** (issue #399): `Observer::on_stage(StageTiming)`
  names a `Stage` by what it is, per task: ingest `idle`, `page` (getting snapshot rows: key-page
  waits, decoding and buffering; `read` is kept for ADR 0012's reader), `resolve`, `build`, `publish`, `lane_wait` (ingest time
  with a `sink` label), `snapshot` (open/close); each sink `idle` (only while no write is in flight and
  nothing is taken: `writes.rs`'s `idle_since`, opened at run start, closed by every arm and by
  taking an item), `write` (one per `Sink::write` in flight, so its rate passes 1 at `writes` > 1,
  plus the idle caught-up write), `seed` (`mark_seeded`, per `index`),
  `reindex`; with `work` (live/backfill), `sink` and `index` where known. Reported **once per
  batch, lane item, idle stretch or operation, never per change or document**; an idle window
  closes on every `select!` arm before its work and is cut by a 1 s tick (the sink's `IDLE_TICK`
  arm, the ingest `confirm_tick`), so a quiet hour is a flat line; the ingest loop reads no clock
  of its own: `mark` (where the last arm's work ended) carries across iterations, `waited` closes
  the wait from it (`idle` with no snapshot, else the snapshot's `page`), and the snapshot arm's one
  clock read per step puts the wait for a key page and the buffering of its keys into `page`. A task's stages add up to its wall time less bookkeeping (acks, confirms, a stop);
  share is busy seconds per wall second, which passes 1 once a task runs a stage concurrently.
  `on_startup_step` per start step (`source`, `stage` per sink, `prepare`, `open_live`). The CLI
  records them as `flusso.stage.duration{stage,work,sink,index}`, `flusso.flush.documents`/
  `flusso.flush.size` (non-empty writes; bytes from `WriteReport.bytes`) and the
  `flusso.startup.duration` gauge (`live` once per process); `flusso-bench` prints an attribution
  table per phase, grouped by task with an `other` row (`dev/bench/src/attribution.rs`).
  `WriteReport`, `CommitStats`, `StageTiming`, `Stage` and `StartupStep` are `#[non_exhaustive]`
  (builders: `WriteReport::clean()…`, `CommitStats::new`). When an engine is restructured, keep
  reporting each stage at its new home, with the `index`/`sink` it now runs per. Guards:
  `tests::timings` (paused clock: each stage's time, a full lane (120 batches: the sink's window
  holds `writes` + 32 before the lane fills), a backfill's pages/snapshot/seed,
  idle cut every second and a reindex not idle), `telemetry::observer::tests` (the `/metrics`
  names), `attribution::tests`, and `test_bench_regression.py`'s `ProbeMarker`.

### The daemon (`libs/3-daemon/src/lib.rs`) — domain only

The daemon owns the **domain**: it is the *supervisor* that assembles one deployment from a
`Config` — but it does **not** name concrete backends. Backend construction is a seam: the
`Backends` trait (`backends.rs`: `validate`, `source` → `SourceParts` = capture + document
builder, `stream`, `sinks` → `SinkParts` = name + `Sink` + `SinkOptions`) is supplied to
`Daemon::new`, so the daemon depends only on `source`/`stream`/`sink`, never on
Postgres/OpenSearch. The CLI is the one place that implements it (see below). A second
source-neutral capability lives beside `validate_indexes`: `CaptureProvisioning`
(`libs/1-ports/source/src/provisioning.rs`) — given the tables an index reads
(`SourceSpec::all_tables`), a source reports coverage + a privilege verdict (`CoverageReport`)
and, when allowed, provisions the gap. Postgres backs it with a **publication**
(`libs/2-adapters/source-postgres/src/cdc/publication.rs`, `impl CaptureProvisioning for
WalChangeCapture`): `run` auto-creates/extends it in `prepare()` **before the slot** (pgoutput
decodes a change against the publication as of its WAL position; `live` repeats it only for a
caller that skipped `prepare`) when the role
is privileged enough and `manage_publication` isn't opted out, else warns with the exact SQL;
`check` inspects read-only and prints the same. A partitioned table (issue #143) streams under
each *partition's* name unless the publication sets `publish_via_partition_root`, and resolution
matches by name: a publication flusso creates always sets it, an existing one is `SET` (same
privilege rule) only when an index reads a partitioned table — reported as
`CoverageReport.misrouted` — and a change for a table no index reads warns once
(`PgDocumentBuilder::resolve`). The trait/report never name "publication", so
the daemon/CLI/printer stay backend-neutral. The same trait's read-only `inspect_pre_image`
reports a second prerequisite (issue #140, ADR 0007): reverse resolution traces a deleted or
re-parented child to its old parent through the change's **pre-image** (`ChangeEvent.before:
Option<RowImage>`, passed to `DocumentBuilder::resolve` and read only on the first hop, unioned
with the current-DB lookup), so each child table's replica identity must carry its link column
(`SourceSpec::pre_image_columns`: `has_one`/`has_many` `foreign_key`, junction `left_key`), and
every table an index reads should log its **whole** old row, for the #169 skip below (issue #202).
`SourceSpec::pre_images` lists every `all_tables` entry with its links (mostly none); the CLI hands
it to `run` and `check`. `PreImageReport` keeps two severities apart: `gaps` (a link column is
missing: correctness — a loud warning with the SQL, and the stream warns once per table) and
`partial` (only the rest of the row: the skip is lost — one info line per start); a `partial` entry
with `PreImageGap.kept` set is one the source leaves on purpose (`will_manage` is then false, its own
info line, `check` says "kept as is" and prints no SQL for it). Postgres answers
from `relreplident` (`cdc/replica_identity.rs`, `shortfall`); `check` prints a Replica identity
section with both groups (read-only); `run` **sets** `REPLICA IDENTITY FULL` on every member that
isn't `FULL` and isn't **kept** — a `USING INDEX` identity whose index carries the whole, non-empty
primary key and every link (issue #212; `Member::kept`, per member, so a carrying partition stays while
a sibling missing the link is set). The PK half holds with no link too: on an index without it the
decoder keys changes by the index's columns (wrong `_id`, deletes miss), and a dropped identity index
carries nothing, so both are set — in `prepare()`, **before the slot** (a change logged in between would decode with the
old identity), via `ensure_pre_image` when `manage_replica_identity` (default on; `false` alters
nothing) and the role owns the table — each relation in its own transaction under a 5 s
`lock_timeout`, so a timeout or an unowned table never stops the others or the start; a partitioned
table is set on the parent and every partition (a partition added later is caught at the next
start), but only when it misses a link, or alone on each member whose identity leaves out the
parent's primary key (issue #224: a partition's change is decoded under the parent's `Relation`,
which flags the parent's key, so it would read null): its updates carry no post-image, so `partial`
never lists it; an intermediate partitioned table (stores no rows, announced under the root) is
neither reported nor set. A member short of the primary key, on any table, is a `gaps` entry with
`PreImageGap.missing_key` set (`replica_identity::plan` decides for both `shortfall` and `apply`).
A change whose old-tuple key reads null is still emitted (the stream warns once per table and kind,
`stream.rs` `addressable`/`Unkeyed`; an update drops only its key-change delete), and
`PgDocumentBuilder::resolve` never turns a key with a null part (`RowKey::has_null`) into a document
id (a root keyed by other columns than its `primary_key`, i.e. a table without one, warns once), and
a hop whose link column (`link_on_row`) is in the key takes the parent from the key with no query,
so a table without a primary key — keyed by every column under `FULL`, where a null is row data —
resolves from its row; any other key with a null walks its hop from `before` alone (no query binds a
null). Only a junction can be such a relation table: any other relation table without a primary key fails
every build in `table_primary_key` (issue #225). Guards: `replica_identity::tests` (`shortfall`,
`a_partitioned_table_is_left_alone_only_while_every_member_logs_the_primary_key`,
`an_intermediate_partitioned_table_is_never_reported_or_set`), `stream::tests`'
`a_delete_without_its_primary_key_under_a_full_parent_carries_the_old_row`, `document::tests`'
`a_child_change_with_a_null_key_still_rebuilds_the_parent_its_old_row_names` and the `keyless`/
null-key cases, `wal`'s `a_keyless_junction_rebuilds_every_parent_its_rows_link` and
`a_change_on_a_keyless_counted_table_stops_the_engine`, `partitions`'
`a_partition_whose_identity_leaves_out_the_primary_key_is_set_to_full` and
`a_keyless_child_partition_under_a_full_parent_still_rebuilds_the_parent_it_left`, `publication`'s
`every_table_an_index_reads_is_set_to_full` (root + `belongs_to` target, opt-out, a lock timeout on
one table), `an_identity_index_carrying_the_link_is_kept_and_the_rest_are_set_to_full`, and
`a_table_the_role_does_not_own_is_reported_and_the_rest_are_set`, `wal`'s
`managed_replica_identity_skips_unread_columns_on_the_root_and_a_belongs_to_target` and
`a_kept_identity_index_still_traces_deleted_and_reparented_rows`. The WAL decoder keys a change by the table's **catalog
primary key** (looked up per `Relation` message in `cdc/stream.rs`), never by the identity flags,
which mark every column under `FULL`. **An update that changes no column a document reads rebuilds nothing**
(issue #169): an update with a pre-image also carries a post-image (`ChangeEvent::Upsert.after`,
built in `cdc/stream.rs` via `pgoutput::post_image`; an unchanged-TOAST `'u'` cell takes the old
identity column's value; a **partitioned** table's update carries none — its partitions log old
rows by their own identity while the `Relation` flags the root's, so placeholder nulls would read as
real), and `PgDocumentBuilder::resolve` emits the root row's own id only when `source::root_columns`
was touched and walks a path only when `source::relation_columns` of its last relation was
(`ColumnUse::touched_by` over a per-change `RowDiff`: a missing image or column, or a key change,
counts as touched; the sets are derived once per builder in `document/reads.rs`, beside each path's
`fields::PathAddress`, so resolving a change never searches the field tree: guard
`resolving_a_change_searches_no_field_tree`). Those functions
(`libs/1-ports/source/src/spec/columns.rs`, beside `row_link`, which `pre_image_columns` and the
resolver's `link_on_row` share, and `soft_delete_column`, which the document query's soft-delete
predicate uses too) are the one derivation of "which columns a path reads" — fields, filters,
`order_by`, aggregate input, link. A **raw filter anywhere in an index** makes every set of that
index "all" (raw SQL is pasted into a correlated subquery and can read `root.…`, a junction, an
enclosing level; guard: `wal`'s `a_raw_filter_reading_the_root_row_rebuilds_on_that_column`). A third source-neutral capability is
`SchemaIntrospection` (`libs/1-ports/source/src/introspection.rs`): where `Catalog` answers
"the type of *this* column" (plus "what is *this* table's primary key" and "do *these*
`transforms` take *this* column", two methods whose defaults mean "unknown, skip the check";
Postgres answers the second with a table-free `SELECT lower(NULL::<format_type>)`, so validation
takes no lock — issue #225; "do *these* two columns compare", `compares`, the same way with
`SELECT NULL::<link> = NULL::<key>`: every link is checked against the key it names (`belongs_to`
`column`, `foreign_key` against the parent's or last hop's key, both junction keys, each hop's
`foreign_key`, both sides of each `on:` pair; one simple-protocol statement per distinct type pair,
cached, at start only; a refusal other than "no such operator" is no verdict: the probe answers
`SourceError::Unchecked` with Postgres's message and validation reports `CheckSkipped`, a warning
naming what wasn't checked and why, for the transform probe too — issue #324, since `check` installs
no logger; guards: `config_coverage`'s `a_check_the_role_may_not_run_is_reported_as_skipped`, the
mock-catalog `a_check_the_store_refuses_to_run_is_reported_as_skipped`), and a pair with no
`=` operator is `LinkTypeMismatch`, since the document query fails to plan for any root row,
whatever the related rows hold — issue #313; pairs that compare across
types, at any value, never stop the engine: a link no key can equal matches no parent — issue #312,
`wal`'s `linked_by_a_value_no_key_equals!` cases; an `ids` `element_type` is checked against the
related key's type by `validation/element.rs`'s `fit` (verdicts measured on OpenSearch 2):
`IdsElementMismatch` when it holds no key, `IdsElementLossy` (an error since issue #485; it still starts) when it holds only some or
changes them — issue #299; guards: `config_coverage`'s
`validation_reports_a_link_postgres_cannot_compare_with_its_key` and
`validation_checks_an_ids_element_type_against_the_related_key`; and "does *this* table exist": `validate_indexes` walks every
relation at any depth and looks up its table, key, junction keys, `via` hops, both sides of each
`on:` pair, value/null-check filter columns, `order_by` and a join's `primary_key` on the table
each lives on — issue #202; a missing table is a `SourceError::UnknownTable` diagnostic, reported
once per relation; `Diagnostic.path` is the field path; and on the root table the root `filters`
and the `soft_delete` marker's column, `when` and `field` (issue #211), and the root key (issue #225:
the table's single-column catalog key, `RootPrimaryKey` when none or composite; the declared
`primary_key` must exist and be that key, `RootPrimaryKeyMismatch` otherwise, since the batched
build matches the table's key on the declared column and writes only tombstones live, and the
backfill pages no such root (it writes nothing) — `wal`'s
`a_root_primary_key_other_than_the_tables_writes_no_document`; and of a type `Catalog::reads_key`
accepts, `UnsupportedKeyType` otherwise (issue #295: Postgres answers from the base type through
domains against `document::value::KEY_TYPES`, the types `decode_key` reads — not `json`/`jsonb`;
any other key reads back null, so the backfill indexes no row and no related change reaches a document — `config_coverage`'s
`a_root_key_the_builder_cannot_read_back_is_refused`); on a root without a single-column
key a missing declared column is `UnknownColumn` only when a relation reads it, else
`RootPrimaryKey`; anchored at the key name,
`table`/`primary_key`/`filters`/`soft_delete`, with `Diagnostic.anchor` = `Anchor::IndexKey` so the
designer tells a key from a same-named field; every relation table also needs a single-column
primary key; a `field` that reads no column — `source::soft_delete_column` is `None`,
which the document query silently skips — is an error that `validate_spec` reports with no
database, so `check --offline` shows it; so is `DuplicateFieldName` (issue #284), a warning while a document still holds what the index maps (else `DuplicateFieldNameWrong`, an error; see above): two
fields sharing a `FieldName` at one level still load (format freeze), but the OpenSearch mapping
keeps the last, the Postgres document holds the last one's value coerced through the first one's
declaration (`coerce_document`; a first constant builds its own value, a last one reaches the
first as text, or as `null` for a list or object, and a `binary` column as hex text), and an
`emit: false` namesake strips the name from every
document (the designer refuses to make one: `model/names.ts`'s `fieldNameProblem`); the message
is built from `source::duplicate_outcome` (`libs/1-ports/source/src/duplicates.rs`), which the live
`apps/cli/tests/duplicate_names.rs` matrix (every ordered pair of 38 field kinds through the real
builder and OpenSearch sink; `opensearch` nextest group) pins pair by pair, a pair it can't place
getting `Unknown` and a wording that claims nothing; a pair that never gives an indexed document
whatever the rows (issue #316: `source::never_indexed` — an `array: true` scalar column before an
`object` fails every build, a constant a structured or `binary` last one's mapping refuses even
with `ignore_malformed` is refused in every document) is `DuplicateFieldNameFailsToBuild` /
`DuplicateFieldNameRefused` instead, an error; the matrix asserts `never_indexed` for every pair
against a third, all-null row (scripts return nothing on it) and a re-run under
`index.mapping.ignore_malformed`; a finding
under a duplicated name carries its position (`Diagnostic.positions`, rendered by `dotted_path` as
`orders#2.total`; the designer gets them on `DiagnosticDto.positions` and the exact text from
`/api/preview`'s `schema_diagnostics`, shown only while the fields it describes are unchanged:
`model/issues.ts`'s `exactDuplicateIssues`); guards: the `validation::tests` mock-catalog
cases and `config_coverage`'s `validation_reports_a_typo_in_every_relation_position` /
`validation_reports_a_typo_in_every_root_position`, `validation_reports_what_no_document_build_gets_past`). Every `Diagnostic` carries a
`DiagnosticKind`, which fixes its `Severity`; a join `primary_key` naming no column is the
`IgnoredPrimaryKey` warning, since relations key on the catalog primary key) and `CaptureProvisioning` answers "is this table set coverable",
`introspect` *enumerates* the whole relational catalog (`RelationalCatalog` — every table's
columns/types/PK/FKs, each with a suggested `FlussoType`) so discovery-driven tooling can pick
from what's really there; `junction_candidates` (a free function, not a trait method) flags m2m
junctions. Postgres backs it over `pg_catalog`/`information_schema`; the visual designer
(`apps/design`) is its first consumer. **`run` validates at start** (issue #211):
`backends.rs`'s `build_documents` runs `validate_indexes` on the document builder's own connection
inside `Backends::source`, before anything is staged (`--locked` included; an unreachable database
still fails as `connecting to Postgres`), prints every diagnostic to stderr with `check`'s printer
(warnings above errors), and refuses to start only on a kind that cannot work as written (under
`--strict` / `FLUSSO_STRICT`, on any `Error`; issue #485): `stops_the_start` matches
`DiagnosticKind` exhaustively (`UnknownTable`/`UnknownColumn`/`UnreadSoftDeleteMarker`/
`RelationPrimaryKey`/`TransformNotApplicable`/`RootPrimaryKeyMismatch`/`UnsupportedKeyType`/
`NotAnArrayColumn`/`LinkTypeMismatch`/`DuplicateFieldNameFailsToBuild`/`DuplicateFieldNameRefused`/`TimeOfDayAsDate`
stop; the last two only while `a_sink_refuses` — every sink is an OpenSearch sink `plain_opensearch` can prove
plain: an allow-list (no `pipeline`, only `PLAIN_SETTINGS` index settings, plus
`ignore_malformed` where it doesn't lift the refusal; every `OpensearchConfig` field is destructured
by name, so a new option must be decided) — any state it doesn't model means no stop
(`refused_only_by_a_mapping`);
type, numeric, nullability (and `NullabilityUntracked`), ignored-primary-key, `UndeclaredArrayColumn`, `IdsElementMismatch` (an empty
`ids` array still indexes), `IdsElementLossy`, `DuplicateFieldName`, `DuplicateFieldNameWrong`, `TimeOfDayFormat`, `RootPrimaryKey`
and `CheckSkipped` findings print and start, as they built or ran in 0.17), so a new kind forces a decision there. A kind
that stops a deployment the previous release started is a breaking change: allowed in a minor or major release when it is the correct behaviour, marked breaking, with an entry on that release's upgrade page (`docs/src/operate/upgrade-to-*.md`) saying what stops and how to fix it. `DiagnosticKind` stays exhaustive for that match; `Diagnostic` and `Anchor` are
`#[non_exhaustive]` (`Diagnostic::new` builds one). `check` still fails on every `Error`. **An index
that starting flusso does not make work as its schema says is an `Error`, whatever the cause**
(issue #485): `Nullability` (a null where the schema says never), `UndeclaredArrayColumn` (a list
where it says one value), `IdsElementLossy` (other ids than the table's) and
`DuplicateFieldNameWrong` are errors that still start without `--strict`; `IgnoredPrimaryKey`,
`CheckSkipped`, `DuplicateFieldName` and `NullabilityUntracked` stay warnings. A namesake pair's
severity is decided in one place, `source::duplicate_is_wrong(same, Reach)` over `duplicate_outcome`:
`Holds` a value the mapping takes and `Unknown` are the `DuplicateFieldName` warning, every other
outcome (`Holds` as raw JSON, `Wrapped`, `FirstsChildren`, `Nothing` beside an emitted namesake,
`Null`, `AsText`, `FailsToBuild`, `Rejected`, `Stored`: a value kept unchecked in `_source` where an
`indexed: false` join or an `enabled: false` object declares another shape) is
`DuplicateFieldNameWrong`. The `Reach` says what holds the level: `Indexed`, `Stored` (under an
unindexed parent: a refusal is worded as stored, never as a refusal), `Scripts` (the pair is, or is
under, an input-only field and a running script can read it: one at that level or above through
`this`, one anywhere whose text names `root`, as the scripts crate decides who gets `root`; judged by
what the script reads, as if every namesake were emitted, a script namesake's own output never) and
`Absent` (nothing reads it: only `FailsToBuild` is wrong); `validation.rs`'s `Level` decides it. The
live `duplicate_names` matrix asserts each pair's severity against what it saw, except a pair seen
holding one namesake's value (raw JSON can't be told apart there), and the designer counts the kind
among its duplicate kinds (`model/issues.ts`). `required` over a column of a relation that records no nullability is
`NullabilityUntracked`, not `Nullability`: `Catalog::tracks_nullability` (default `true`, the table
rule; Postgres: `relkind` not `v`/`m`/`f`), asked only before a nullability finding. **A gap in
capture `run` won't close is an error too** (`apps/cli/src/gaps.rs`, `publication_gap` /
`replica_identity_gap`): a table the publication doesn't stream (or misroutes) when the role can't
fix it or `manage_publication = false`, and a replica identity `gaps` entry (primary key or parent
link) `run` won't set; a gap `run` closes, a `partial` entry (only the #169 skip) and a kept table are
not (`print::Status`: `ok`/`run_fixes`/`by_hand`/`problem`, the one judge for both formats). `check`
prints each as an `[error]` line at the bottom with its section's SQL and counts it; `Backends::source`
inspects the same, read-only, before staging, after checking the server; one verdict
(`backends.rs`'s `start_verdict`) then judges schema findings and gaps together, so `--strict` refuses
once with both, a refused start printing everything; a plain start reports each gap as the schema
errors' event and gauge, once per index reading its table, and hands the capture the tables it
reported (`WalChangeCapture::with_reported_gaps`), so `prepare` logs those gaps at `debug`, not as a
second warning, while a table that falls out of the publication later still warns
(`ReportedGaps::covers_publication`). Each `Error` the start goes on with is a `tracing::error!` event
(target `flusso::schema_errors`; `index`, `kind`, `field`, the message) at every start and a value
of the `flusso.index.schema_errors{index,kind}` gauge (`telemetry/schema_errors.rs`). Under OTLP the
event is a span event of the `daemon.start` span: the CLI has no OTel log bridge. One copy per
reader of stderr (`schema_errors::Reader`): at a terminal the start's report prints it and the stderr
log leaves the event out (a per-layer filter in `telemetry/mod.rs`); into a log the event is the copy
and the report leaves it out; a refused start prints everything. No opt-out
flag. The stopping kinds apply only where every document carries the value, mapped as declared:
the root and plain objects (`validation.rs`'s `carries`: a `Group`, emitted, no `options`); a pair
elsewhere is the plain `DuplicateFieldName`. `TimeOfDayAsDate` (issue #309): a `time`/`timetz`
column under a `timestamp`/`date` field there (`Checker.date_mapped`: no namesake, no `options`
at all); not a `min`/`max` or a field in a join (a parent with no related row indexes).
`TimeOfDayFormat` (an error that starts): a mapped date field whose `format` reads a time of day only
(`kernel::reads_time_of_day_only`, the append rule's own classifier, which leaves such a format as
written) over a value that is none: a `timestamp` column, `min`/`max` or `ids` key whose base type
isn't `time`/`timetz` is decided by the database walk (`Checker::time_of_day_format`, `time_format`
set per field while nothing above unmaps it), anything the schema alone types (a `date` field, a
`custom` over date/timestamp types, a constant, a script) by `time_of_day_formats`, which
`validate_spec` runs too (guards `a_time_of_day_format_over_a_timestamp_column_is_reported`,
`a_time_of_day_format_where_flusso_writes_a_date_is_reported_with_no_database`). Guards:
`backends::tests` (one per kind, the `strict_*` cases, plus `only_an_opensearch_sink_that_maps_the_value_as_written_refuses_it`),
`validation::tests`' `an_index_that_differs_from_its_schema_is_an_error`, `schema_errors::tests`,
`check::tests` (`both_formats_render_the_same_report`, `a_partial_replica_identity_set_by_hand_is_no_error`),
`gaps::tests`, `validation::tests`' `required_over_a_views_column_is_a_warning_that_says_why`,
`config_coverage`'s `required_over_a_views_column_is_a_warning_and_over_a_tables_an_error`,
`apps/cli/tests/check_report.rs` (the
report's order, one-line sections and colour, a JSON report with no config, mapping or secret; no
Docker), `apps/cli/tests/strict_start.rs` (live Postgres: `--strict` refuses from the config and
from a `--locked` lock, a schema error and a `publication_gap` alike, creating no slot or publication
and leaving the replica identity; a plain start logs the event and sets the gauge),
`config_coverage`'s `an_enum_or_domain_column_is_a_type_mismatch_that_still_builds` and
`a_time_of_day_under_a_date_mapping_is_reported`, `apps/cli/tests/time_columns.rs` (live Postgres
+ OpenSearch: reported only where no document indexes; the workarounds index and leave `check`
silent), and the two `*_some_document_survives_starts_and_indexes` tests (in `duplicate_names.rs`
and `time_columns.rs`: the real `flusso run` binary, via `tests/common`, starts and indexes each
configuration the review found refused, and still refuses the root cases). The daemon
wires a `StatusObserver` (`observer.rs`) that updates a shared per-sink `Status` (`status.rs`),
runs the engines under `supervise.rs` (stage every sink engine → spawn them + the ingest engine
as independent tasks → restart a failed one with backoff while the others keep going; the
ingest engine ending cleanly ends the deployment after the lanes drain), exposes the reindex
*operation* through `DaemonControl`, and polls source capture lag out-of-band (`lag.rs` over
`ChangeCapture::lag`). It also samples every `(index, sink)` lane once a second (`stall.rs`, ADR
0012 stage 8c): a lane's **stall age** is how long its own oldest unlanded item
(`Progress::own_oldest`: its unlanded items and a batch being published it hasn't taken; its index's
backlog, on no lane yet, stalls no lane; stage 8a slice 2) has stayed its oldest, reset when it changes or clears (nothing per item; a backfill-only
lane has none, backfill items carry no position); its **WAL behind** is the slot lag less how far its
`ChangeCapture::reached` is ahead of `Progress::landed`'s; what `landed` is decided by is
`pinned_by` (`engine::Pin`: a lane, or `Backlog(index)` while that index's backlog is older than
what every lane holds itself; a tie, within a lane or across lanes, names the lane; non-null during
every live build). `/status` lanes carry
`stall_seconds`/`wal_behind_bytes` (absent without tracking) and the document `pinned_by` (`{index,
sink}`, `sink` null for a backlog); the CLI exports `flusso.lane.stall_age`, `flusso.lane.wal_behind`,
`flusso.slot.pinned_by` (`{index}` alone for a backlog); guards: `stall::tests`'
`a_healthy_lane_is_not_stalled_by_its_index_backlog`, `progress::tests`'
`a_backlog_pinning_confirmation_is_named_by_its_index`,
`a_build_sent_to_some_lanes_and_blocked_on_one_pins_that_lane`,
`a_lane_wins_a_tie_with_another_indexs_backlog`, the CLI's
`an_index_backlog_pinning_the_slot_is_exported_by_its_index`; `warn!` past `STALL_WARN` (10 min) and every 10 min after, `info!` on
recovery. `FlussoLaneStalled` (`dev/prometheus/rules/flusso.rules.yml`, tested by
`dev/prometheus/tests/flusso.rules.test.yml` with `promtool test rules`, outside `rules/` which the
dev server loads whole; the Helm chart's `prometheusRule`, kept equal by
`.github/scripts/test_alert_rule_copies.py`) fires past 10 min of age, or past 1 GiB of WAL behind
with an age over 60 s (WAL behind includes WAL flusso hasn't read, so a catch-up has it too), for 5
min; `FlussoLaneParked` (same two copies and rule tests) fires on `flusso_lane_parked > 0` for 5 min,
the only alert a refused backfill page (no position, no stall age) reaches;
runbook `docs/src/operate/stalled-lane.md`. Guards: `stall::tests`, the
`fence` e2e's stalled-index block (age, sibling at 0, `pinned_by`, recovery). It is **telemetry-agnostic** — it depends only on the
engine's `Observer` trait, not on any metrics backend — and owns **no transport**: no HTTP
server, no process signals, no metrics *recording* or *exporter*; those are the binary's.
`Daemon::start()` builds everything and returns a `RunningDaemon` exposing `status()` (an
`Arc<Status>` a transport can read), `control()` (a `DaemonControl` for `reindex`), and
`run(shutdown)`, which runs until the live stream ends, or the caller's `shutdown` future fires and the deployment has drained (the stop invariant above). A binary attaches its own metrics
observer via `Daemon::with_observer`; the engines drive a `FanOut` (`engine::FanOut`) of the
status observer plus any attached ones. So the daemon's public contract is *data*: the
backend-agnostic `Observer` events and the `Status` handle.

The CLI (`apps/cli`) is the **composition root**. It is the single crate that names concrete
backends: `backends.rs`'s `FlussoBackends` implements the daemon's `Backends` trait, resolving
the connection (in the running environment) and building the Postgres source + the configured
sinks (the source-type dispatch and the OpenSearch/stdout `match` live here, not in the daemon). Adding a backend = a new match arm here plus its crate; the daemon and engine are
untouched. The composition root is also where `Config` is translated into the backend-facing
subsets it needs: the Postgres source builder takes a `SourceSpec` (the enabled indexes +
their schemas, in `kernel` types — `source::SourceSpec`), never the whole `Config`.
The `Config`→`SourceSpec` translation lives here, in `backends.rs`'s `source_spec` helper (it
filters out disabled indexes); `check.rs` calls the same helper to drive `validate_indexes`,
which is `SourceSpec`-based. So the source crate has no dependency on `Config` at all (nor can
it — `Config` lives at layer 2 in `schema`, above the backends), and the OpenSearch sink already
takes only `IndexMapping`/`Mapping`. It is also the composition root for transport and telemetry (grouped under `apps/cli/src/` as
`telemetry/` and `http/`): it installs the
meter provider (`telemetry/metrics.rs` — one `SdkMeterProvider` feeding a Prometheus reader scraped
at `/metrics`, and an OTLP periodic push when the standard
`OTEL_EXPORTER_OTLP_*` env vars configure an endpoint, matching the trace export in
`telemetry/mod.rs`), defines the metrics and records them (`telemetry/observer.rs`'s `OtelObserver`,
attached via `with_observer`; metric names/labels/buckets live here because they're a presentation
choice), serves **two** HTTP surfaces (`http/mod.rs`): a **public** one (`/healthz` `/readyz`
`/status` `/metrics` `/wait`, unauthenticated; `/wait` long-polls the daemon's `Fence`, default
5 s, capped at 60 s: `200` reached, `408` timed out, `400`/`404` refused, `409` inside a gap a
reattach accepted, `503` before the source is live or once flusso is stopping; `/status` adds the process `pid`; `GET /indexes/{name}/status`
is one index's `ingest.indexes.<name>` entry, `404` naming the known indexes for an unknown or
disabled one, `400` for no index name) and a **private** one (`GET /indexes`, `POST
/indexes/{name}/reindex[?sink=]`: `202` `{"index", "sink", "queued": true}`, `400` an invalid index
or sink name, `404` an unknown one, `409` a rebuild starting or running (O20, `skipped` lists the lanes
an unnamed reindex left out), `503` stopping or not running; `POST
/indexes/{name}/reattach?sink=&accept_gap=true` (O16): `202`, `400` without the sink or `accept_gap`,
`404` unknown, `409` the lane not detached or being attached, its sink can rebuild, or the engine
refused (each with `reason`, naming what works), `503` stopping (first, before any other refusal),
busy, the engine's run ended, or no verdict within 30 s; a reindex of a detached index on a
`backfill = false` sink is `409` naming `flusso reattach`; `POST /reindex` is gone since slice 7; HTTP Basic auth in
`http/auth.rs`, default `admin`/`flusso` with a loud startup warning; each listener answers `404` for
the other's `/indexes/…` routes), both reading the daemon's `Status`, and owns the process signals.
**Per-index ingest state (ADR 0012 stage 8a, slice 7)**: `/status`'s `ingest.indexes.<name>`
(`daemon::IndexIngestSnapshot`: `documents_waiting`; `backlog_seconds`, how long ago the index's oldest
unbuilt change was read, from `Stalls`' ring of `(changes read, instant)` per 1 s sample over
`Progress::oldest_unbuilt`'s read number, at most `BACKLOG_SPAN` (3,600) samples, 0 while no engine run
is live and forgotten when one goes live or fails (`Stalls::forget_backlog`); it grows only for an index
stuck or exempt: reading stops at an index's cap, so one that paces the reader stays within its read-ahead
(seconds) however far it falls behind the source, which is its lanes' `wal_behind` and the slot lag;
`pacing_reader`, the reader stopped at this index's `per_index` bound now (the `PacingReader` guard);
`exemption`/`exemption_since`; `working`, about progress, not holds: false while items of it wait
on a lane unacknowledged for `engine::STUCK_AFTER` (5 s), from the engine's record with two or more
indexes and from the lanes' stall ages with one (one index keeps no record); `held_by`/`held_sinks`/
`held_since`, information only; `backfill`: `{"state": "walking", "sinks"}`, `{"state": "retrying",
"retry_at"}` while a failed walk waits (due at, can be past), or `{"state": "waiting"}` while a walk its
live failure cut waits for the builder's restart (slice 8-2); `state` `running`/`down`, `down_since`, `last_error`
`{live, backfill}`, each null or `{message, at}` (one kind never hides the other; the message cut at
`INDEX_ERROR_BYTES`, 4096, on a char boundary), `restarts` `{live, backfill}` (slice 8-2: fed by `StatusObserver` from
`on_index_failed`/`on_index_restarted`, which carry `engine::Work` as the kind; a whole run's failure,
start or stop clears down and retrying (`Status::forget_index_runs`) and keeps the error and the counts;
`working` reads false while down; one index is never down)), one entry per **enabled** index (`Status::with_ingest_indexes`:
a disabled index has no entry, no `flusso.index.*` series and `404` on both index routes, and no entry in a sink's
`indexes` or `GET /indexes`, where nothing would report it; the top-level `indexes.<name>` reads `disabled`, #574), reads the ingest engine's `engine::IndexStates`, kept for the
engine's life and attached to `Status` once the engine exists (`Status::attach_index_states`). The engine
writes it only at edges (the tick's exemption, `IndexStates::budget` in the builder's loop on a change,
`lane_full` while any publish pends, `IngestEngine::publish_to` being the one path, a snapshot's end
included; the `Walking` guard on the snapshot), and an engine run's end, by any path, clears the
exemption and the budget hold (`ClearsAtRunEnd` → `IndexStates::clear_run`). Metrics (observable gauges
read from `Status`, `telemetry/metrics.rs`'s `register_index_gauges`): `flusso.index.{documents_waiting,
backlog_age, exempt, frozen, working, held{by}, backfilling, backfill_retrying, down}` and the observable
counter `flusso.index.restarts{index,kind}` (`flusso_index_restarts_total`; slice 8-2); `flusso.reader.waits{bound}` (plus `index` on `per_index`) is a
histogram (buckets up to 600 s) recorded by `Observer::on_reader_wait` (`ReaderBound`: `per_index`,
`total`, `changes`, `pending`, from `Lead::reached_by`) only for a wait that pended past its first poll.
Alert `FlussoIndexBacklog`: `max by (index) (flusso_index_exempt) > 0 or max by (index)
(flusso_index_backlog_age_seconds) > 60`, `for: 10m` (the chart's `indexBacklogSeconds`/`indexBacklogFor`):
"exempt or stuck", never "held" (a healthy sink at its limit holds its builder) and not lag behind the
source (bounded reading keeps a non-exempt backlog seconds old); it also fires during a planned catch-up
longer than `for` when one index is slower than the others (it is exempt meanwhile). Guards: `index_states::tests`, `ingest::tests::states` (incl.
`a_healthy_sink_bound_burst_is_never_stuck`, the failed-run and stopped-run clears, the snapshot end's lane
hold), `reader::tests`' `the_lead_names_*` and `only_a_wait_that_pended_is_reported`, `stall::tests`'
backlog cases (steady, stuck or exempt, draining, the hour cap), `ingest::tests::states`'
`an_index_falling_behind_its_source_keeps_a_backlog_within_its_read_ahead` and
`the_index_that_stops_the_reader_is_named_and_shown_while_it_does`, the daemon's
`a_disabled_index_has_no_ingest_entry`, `status::tests`' ingest cases, the
daemon's `the_status_reads_each_index_from_the_ingest_engine`, `http::tests`' index-route cases,
`telemetry::metrics::tests`' `each_index_is_exported_with_its_ingest_state`, `observer::tests`'
`the_readers_waits_are_a_histogram_by_bound`, the promtool rule test, `agent_docs_paths`'
`no_agent_doc_names_a_route_that_is_gone`. It binds **both** listeners up front (a bad
`--public-address`/`--private-address` fails fast; a taken one names the flusso there, from its
`/status` pid), then `Daemon::with_observer(otel).start()`
→ register the `in_flight` observable gauge (read from `Status` at collection) → serve both →
`run(stop)` → close. **The CLI owns the stop's signals, deadline and exit code (issue #371,
`shutdown.rs`, over the `stop_signals` crate it shares with the designer); the daemon owns the drain** (see the engine invariant above). `SIGINT`/`SIGTERM`/`SIGHUP`,
or the parent exiting under `--exit-with-parent` (`parent_id()` polled, no `unsafe`; opt-in), resolves
the future handed to `RunningDaemon::run`; the whole stop (drain, then HTTP close, then telemetry flush)
runs under `shutdown::within` (biased to the finished drain) and `--shutdown-timeout-secs` (default 30;
`0` aborts without draining, exit 0): past it the log names the step and the sinks still holding changes
and the process exits 1. Past the deadline and on `0`, before exiting, `shutdown::cancel_source_queries`
closes the source's SQL pools to new statements and asks Postgres to cancel every statement still
running on them (`SourceHealth::close`, at most `CANCEL_WITHIN` = 500 ms; the CLI keeps the health from
`FlussoBackends::source_health`, so the daemon names no backend), since Postgres runs a query whose client
left until it writes to the socket, holding its snapshot; a forced exit cancels nothing, the replication
stream needs nothing (issue #628; guards: the `shutdown` e2e's
`a_stop_that_gives_up_at_its_deadline_cancels_the_query_still_running`,
`a_stop_without_a_drain_cancels_the_query_still_running`). Signals are read with `signal-hook`'s origin iterator (`extended-siginfo`, on a
thread; tokio's signals don't give the sender): `stop_signals::forced` forces `128 + n` on the same sender
(pid; the kernel and outside-namespace senders are their own) twice within 500 ms, or any three within
1 s; every other repeat logs `stop already requested …` (`Throttle`, once a second). One Ctrl-C under a
forwarding runner is two senders, one stop; `SIGHUP` is caught only when it wasn't ignored at start
(`/proc/self/status` `SigIgn`; not caught where `/proc` is missing). HTTP close and telemetry flush are `side_step`s: at most
5 s each, ending before the deadline, and giving up on one is logged but still exits 0 (not the data
path). `/wait` (`http::Waits`) stays open through the drain and answers `503` + `Retry-After` +
`reason: stopping` once it ends (`starting` before the source is live); `/status` carries `pid` and the
`stopping` phase. `main` builds its runtime by hand and `shutdown_timeout`s it (1 s). `flusso-design`
reads its signals through the same crate and gives its connections 5 s (`apps/design/src/cli.rs`). Guards: `stop_signals::tests`, `shutdown::tests` (paused time), the `http::tests`
`/wait`/`pid`/taken-address cases, and the `flusso-cli` `shutdown` e2e (real binary, OpenSearch group).
A taken address names the flusso there (its `/status` pid); a busy slot names its holder from
`pg_stat_activity` before the stream opens (`WalChangeCapture::ensure_slot_free`). The lock is written
to a temporary file beside the file its path resolves to (through a symlink), with that file's
permissions, and renamed (`compiled.rs`'s `write_bytes`), so a stop mid-start never truncates it; where
no file can be made beside it (EACCES/EROFS) or the rename can't land (EBUSY/EXDEV) it is written in
place, as before (`falls_back`; guards: `compiled::tests`). With no meter provider installed the global meter is a no-op
and the instruments cost nothing — which is why the daemon tests run with no setup. A view in
`telemetry/metrics.rs` overrides the flush-duration histogram buckets to seconds (OTel's defaults
assume milliseconds). The Postgres `ChangeCapture::lag` and slot-check share a small lazily-opened
admin pool (`WalChangeCapture::admin_pool`) so periodic lag probes reuse connections.

### Config layer — two-stage parse then convert, then adapter validation

`config::load(path)` is the front door (`libs/1-config`, layer 1): it reads `flusso.toml`,
resolves+parses every referenced `*.schema.yml`, and returns one `Config`. Downstream crates that
legitimately compose a deployment (the daemon, the CLI, the designer, the query derive) depend on
`config` and reach the vocabulary via its re-export of `kernel`. Each file *parser* (the `toml`
and `yaml` modules) works in two stages:

1. **Parse** — `serde` deserializes into permissive *entity* types that mirror the file
   1:1; unknown top-level fields are rejected. A port table (`[source]`, `[stream]`,
   `[sinks.<name>]`) parses into `kernel::PortEntry`: `type` + every other key as an
   uninterpreted `Options` tree (`kernel::options`, sorted keys, serde + `IntoDeserializer`).
2. **Convert** — entities are lifted into the model and rules the format can't express are
   applied (identifier validation, join/aggregate arity, declared-type placement, filter
   shapes). For `*.schema.yml` → `IndexSchema` this lives in the `yaml` module. For
   `flusso.toml` → the assembled `Config` the conversion is a *composition* step
   (`libs/1-config/src/deployment/conversion.rs`, the `From<ConfigToml>` impl); port entries
   pass through and an omitted `[stream]` becomes `channel` with defaults.
3. **Validate against the adapters** — in the registry crate, not the config crate:
   `adapters::validate(&Config)` (`libs/3-adapters`, also the daemon's
   `Backends::validate`) deserializes every entry's options into its adapter's
   `#[derive(AdapterConfig)]` struct with `deny_unknown_fields`. `build`, `check` (incl.
   `--offline`), `run`, and the designer call it right after load, so a typo in a sink option
   fails before any network call or lock write. `load` alone therefore does **not** mean
   "fully validated". The same goes for **per-index sink options** (issue #168): an `[[index]]`
   entry's `[index.sinks.<name>]` tables are `Index.sinks: BTreeMap<SinkName, Options>`, keyed by
   sink **name**, and `adapters::index_sink_config` checks the name is a declared sink and
   deserializes the table into that adapter's per-index struct (declared with
   `#[adapter(index_options = T)]`, published as `AdapterDescription::index_schema`; OpenSearch's is
   `OpensearchIndexConfig { index_settings }`). Like `on_error`, they sit outside `IndexSchema`,
   so they never move the content hash (`index_settings_never_change_the_content_hash`).

**Adapter knobs that are flags** (`--slot`, `--publication`, `--manage-publication`,
`--manage-replica-identity`, `--pretty`,
`--queue-capacity`) are laid over the file's entries by `overrides::apply_overrides` before
validation (flag > env > file); `DaemonOptions` carries nothing adapter-specific. A deployment
with no sink gets a `stdout` entry there.

**Secrets are deferred, never resolved at parse/convert time.** A `{ env = "VAR" }`
reference is a `kernel::Secret` (serialized exactly as written: a string or `{ env = "VAR" }`)
and is read by the adapter's config type in the environment that *runs* the pipeline — so a
compiled `flusso.lock` carries no secret it wasn't given literally. **One override rule for
every adapter**: `kernel::override_var(entry, kind, field)` = `<ENTRY>_<TYPE>_<KEY>`
(`PRIMARY_OPENSEARCH_URL`, `SOURCE_POSTGRES_CONNECTION_URL`, nested keys joined with `_`),
applied to `Secret` fields; an explicit `{ env }` beats it. `DATABASE_URL` no longer exists.

**One declaration renders everything.** `AdapterConfig::description()` yields the adapter's
draft-07 schema (doc comments → descriptions, serde defaults → defaults), its example, and its
secret paths (found by the `x-flusso-secret` marker `Secret`'s `JsonSchema` plants), plus its
per-index options schema when it takes any (`index_schema`). The CLI
renders the complete `flusso.toml` editor schema (`flusso schema config`, incl. `index[].sinks`),
the Reference option tables (`flusso schema docs`; a per-index table as `<port>-<kind>-index.md`), and hands the descriptions to the designer (`GET /api/adapters`),
whose forms are schema-driven (`apps/design/frontend/src/components/AdapterForm.tsx`). Adding an
option to an adapter = edit the struct, run `just schema-gen`, commit.

### Schema YAML is type-first

Each field is `- <type>: <name>` — e.g. `keyword: email`, `has_many: orders`,
`count: orderCount`, `geo: location`. The type key's value is the field/document name;
siblings are whatever that type allows. There is no `- field: x` + `type:` form. Joins
split by relationship verb, which names where the key lives: `belongs_to` (this table's
`column` pointing at the target, defaulting to the field name), `has_one`/`has_many`
(the related table's `foreign_key`), `many_to_many` (`through` a junction). Aggregates
split by op (`count`/`sum`/`avg`/`min`/`max`, plus `ids` — a flat scalar array of the
related table's primary keys, typed by an explicit `element_type`; `ResolvedField.array`
flags it — and `exists`, a non-null `boolean`, appended last to `AggregateOp` so the derived
`Hash` keeps every earlier discriminant). What an aggregate over `through` counts (`distinct`,
`through.filters`) is owned by the Aggregates reference. An aggregate reaches a table several
hops away with `via` (issue #172): `Aggregate.via: Vec<ViaHop>` (`table`, `foreign_key` pointing
at the table before, `filters`), downward foreign keys only (a hop's `column`/`through` is parsed
only to be rejected), its own key then pointing at the last hop. `Relation::via()` exposes it;
everything that walks relations must cover it: the SQL ties the key to the last hop through
nested `IN` levels (`Builder::parent_match`), reverse resolution walks one `Step::Via` per hop
(`document/fields.rs`), `via_columns` is the hop's #169 read set, and `all_tables` /
`pre_image_columns` include each hop. Guards: `an_aggregate_via_hops_rebuilds_its_parent_from_every_hop`,
`a_self_reaching_via_rebuilds_every_ancestor_it_reaches` (a hop back into the root's own table),
`a_via_under_a_nested_relation_rebuilds_the_root_from_every_hop` (a table that is both a relation
and a hop) (all `wal`), `an_aggregate_via_hops_adds_one_step_per_hop`, the `*via*` SQL tests.
Any hop but a junction takes `on:` (issue #173): `ColumnPair { local, related }` lists on
`Join.on`, `Aggregate.on` (direct key only) and `ViaHop.on`, each one more equality ANDed with
the key (`local` on the table before the hop, `related` on the hop's table; rejected at load on
`many_to_many`, over `through`, half-written or duplicated). `Relation::on()` / `parent_on()`
(the pairs whose `local` is on the parent row). The SQL appends `AND related = parent.local`; across
`via` a hop with pairs is a row-value `IN` selecting the next level's `local` columns
(`ParentMatch::link`). Reverse resolution is unchanged (the key walk is a superset); the #169
sets carry both sides (`related` on the hop's table, `local` on the level before: `Collector::level`,
`via_columns(schema, hop, next_on)` via `source::via_hops`, `Step::Via { hop, next_on }`), and
`pre_image_columns` needs no `related` column (a row changing only those keeps its key). Guards:
`on_pairs_rebuild_the_parent_from_either_side` (`wal`), the `on_pairs_*` SQL tests,
`a_schema_without_on_keeps_its_content_hash`.
`sum`/`avg`/`min`/`max` fold a `kernel::Expression` (issue #194; grammar and storage in the
`expression.rs` module doc, semantics in the Aggregates reference): parsed by hand, **no regex**,
depth-capped. A whole input `ColumnName::try_new` accepts is that column (so every old
spelling still loads, Unicode lowercasing included); a plain column is the `Column` leaf,
serialized and hashed as the bare `ColumnName` (format freeze); an expression is stored in the
lock as its canonical text, which must nest no deeper than the tree is tall (a double negation
renders `- -a`) so every accepted tree re-parses from its lock. An expression's
`sum`/`min`/`max` takes only a numeric `value_type`, rejected at load.
`sql::arithmetic` renders every `/` as `(left / NULLIF(right, 0))` (issue #202): a zero divisor
nulls that row, which the aggregate skips, instead of failing the document query and stalling the
deployment. **An expression over an integer column is computed in `numeric`**
(`sql::exact_arithmetic`, issue #606), so it can't overflow; integer / integer is `div()`, which
truncates as integers do. Which columns are integers comes from the column-type cache, so such a query
checks every column of the expression itself (`Builder::document`: `pg_typeof` of the column through a
null row of its table against the cached OID) and returns a JSON `null` document (never an SQL one, a
tombstone) when one differs: `Stale::NumberType`, types read again, built again once. Guards:
`integration`'s `an_aggregate_expression_builds_what_postgres_computes_natively` and
`an_expression_column_changing_type_is_computed_as_its_new_type_at_once`.
`AggregateOp::input()` is the one accessor (`sql::arithmetic`, `relation_columns`,
`validate_indexes`, designer codegen); the designer checks input through `POST /api/expression`,
the same parser. Guards: `a_plain_column_aggregate_keeps_its_content_hash`, the
`expression::tests` proptests (`a_tree_up_to_the_cap_renders_to_text_that_parses_back`),
`every_chain_up_to_the_cap_renders_to_text_that_parses_back`,
`a_whole_column_name_keeps_the_column_name_rules`, `the_deepest_expression_survives_a_lock_round_trip`
(`golden_lock`), `an_expression_needs_a_numeric_value_type`,
`an_aggregate_expression_rebuilds_from_each_operand` (`wal`).
**The content hash is the physical index name**, so `Aggregate`
and `Through` hand-write `Hash` (destructuring `Self`) to skip `distinct`/`filters`/`via`/`on` when
unset (`ViaHop` and `Join` likewise for `on`, a hop's pairs under their own tag) — a schema that doesn't opt in keeps its index; `a_through_schema_keeps_its_content_hash`
and `a_schema_without_via_keeps_its_content_hash` pin it. `Column` and `Join` do the same for the two mapping opt-outs (issue #170):
`subfields: false` (`text`/`keyword`/`uuid` → `Column.subfields`, projected to
`Mapping.subfields`; the sink drops the auto subfields, keeping a `text` field's analyzer) and
`indexed: false` (`json` → `Column.indexed`, any join → `Join.indexed`, projected to
`Mapping.indexed`). An unindexed field keeps its `mapping_type` and resolved children (the
*stored* shape, so the derive still shape-checks a struct against it), but the OpenSearch sink
renders it `{"type": "object", "enabled": false}` and `collect_enum_sorts`/`collect_map_templates`
stop at it; descendants' mapping-only settings are accepted and ignored, `options` on the
unindexed field itself is rejected. Guards: `a_schema_that_never_opts_out_keeps_its_content_hash`,
`opting_out_of_subfields_or_indexing_changes_the_content_hash`. **A date `format` reads what flusso
writes** (issue #485's timestamp decision; it replaced the `timestamp_format` error): a mapped
date-typed field (`MappingType::Date` or `date_nanos`) gets `||strict_date_optional_time` appended last
only when its `options.format` can't read what flusso writes **into that field** (`DateValues`, from
the schema: a `date` value `2024-01-02`, a `timestamp` the `T` forms; a `custom` only when every `postgres:` type is `date` /
`timestamp…` by name, else no append (another type, a domain: the user's, as on 0.17); a format of time-of-day patterns only is
left alone: over a `time` column it is `time_of_day_as_date`'s workaround, over anything else the
`TimeOfDayFormat` error; the declared type decides, never the column's: a `date` field over a
timestamp column is a `TypeMismatch` that says when its `format` refuses the timestamp,
`Checker::date_format_refuses`, guard `a_date_field_over_a_timestamp_column_says_its_format_refuses_the_timestamp`);
the named formats' table is `config/date_format.rs`'s module
doc (`iso8601` and the `date_optional_time` family read both kinds, `date`/`year_month_day` dates
only). `kernel::iso_date_format` decides per field, `IndexSchema::completed_date_formats` walks what the
index maps (no input-only field, nothing under an `indexed: false` join or `enabled: false` object), and
the projection (never the schema, so an older lock gets it too; `show mapping` notes each) and the
content hash (`projection.rs`'s `Revised`: `ISO_DATE_FORMAT_REVISION` once, only when that walk finds
one; `Field`'s `Hash` is `main`'s) follow it, so the hash moves exactly when the mapping does (a few
indexes that already indexed move too: an all-letter literal read as a named format, a `timestamp`
field over a `date` column). A year past 9999 or
before 0 is still refused, as by the default mapping. Guards: the projection tests'
`a_date_format_that_cannot_read_what_flusso_writes_gets_the_iso_pattern_last` (each pattern, both
kinds), `a_date_field_whose_format_reads_what_flusso_writes_there_keeps_it_and_its_hash` (pinned to
`main`'s hash), `a_custom_date_over_a_date_or_timestamp_column_takes_the_rule`,
`every_date_mapping_with_a_refusing_format_resolves_with_the_iso_pattern`,
`a_schema_whose_date_format_gets_the_iso_pattern_moves_off_its_hash`, and `pipeline`'s
`a_tuned_timestamp_mapping_meets_the_iso_form` (indexed, a range in either form, `key_as_string`,
`docvalue_fields` and `fields` in the user's form, sort values in epoch milliseconds, a `yyyy-MM-dd`
date column untouched). Any new optional field on a hashed kernel config type needs the same treatment. A `map:` field (`values:` = the shared leaf type) is a dynamic-key object over a
`json`/`jsonb` column — `FlussoType::Map { values }` → OS `object` with `dynamic: true`
injected into options (so runtime keys are accepted); the resolved `Mapping.map_values` is
the **full `Mapping` every key gets** (what a plain field of `values` resolves to, incl.
`FlussoType::default_options`, the identifier analyzer) and the only thing distinguishing a
`map` from a plain `object`/`json`. The OpenSearch sink maps each key with it through one root
`dynamic_templates` entry per map (`flusso_map:<path>`, `path_match: "<path>.*"`, the property
`build_property` renders, never a second copy of the rules; issue #177), plus one addition:
a keyword key with subfields also gets an exact `.keyword` (`add_exact_key_subfield`, issue #191),
so `path.*.keyword` names the exact values alone. `Column`'s
hand-written `Hash` adds `MAP_KEY_MAPPING_REVISION` (`2`: typed keys, then the `.keyword`; both
in 0.17.0) for a map column only, so map schemas
moved to a new physical index when keys became typed and nothing else did
(`a_schema_without_a_map_keeps_its_content_hash` / `a_map_schema_moves_off_its_dynamically_mapped_hash`). The same
pattern moves two more sets once (issue #291): `BINARY_ENCODING_REVISION` (a `binary` column or an
`ids` of `binary`; the document query renders a `bytea` inside its JSON as `\x…` hex text, which
`document/value.rs`'s `coerce_scalar` turns back into `GenericValue::Bytes` for `sink::Json` to
base64). That text is rendered **in the query, not by the session's `bytea_output`** (issue #298: a
transaction-mode pooler drops a session `SET`): `PgDocumentBuilder::value_columns` finds every value
column whose base type is `bytea`, or an array whose element is (`ColumnMeta.element_name`: `typelem`
then every domain, so `blob[]` of a domain `blob` counts) (`fields::collect_value_columns`: column
fields at any depth, `min`/`max` over a plain column, an `ids` key) from the cached catalog lookup, and
the `Builder` wraps it in `sql::hex_text` (`E'\\x' || encode(…, 'hex')`) or `sql::hex_array`, whatever
the declared type (a `keyword` over `bytea` keeps its `\x…` text), so the bytes under `hex` are
unchanged and `escape` stores the same. A `bytea` nested in a composite, a range or an array of
composites is out of reach: the builder session's `SET bytea_output = 'hex'` stays as the backstop
(a direct connection reads it as before; behind a transaction-mode pooler it follows the server, which
the manual's "Behind PgBouncer" states), and `CONSTANT_OBJECT_REVISION` in `Field`'s `Hash`
(a `constant` that `constant_is_stored_unindexed`: an object, or a list holding one or mixing scalar
kinds — string/number/boolean, nulls aside, nested lists flattened, and a fractional or out-of-range
number after a whole one, which the first element's `long` would refuse or cut — since one OpenSearch field takes
one kind and the strict root refuses keys in a childless `object`; built as written by `coerce_field`
from the schema, never from the query's untyped literal, and projected as an `indexed: false`
`object`, so the designer and the derive (no handle) follow). Guards:
`a_binary_schema_moves_off_its_hex_text_hash`,
`a_schema_without_binary_or_an_object_constant_keeps_its_content_hash`,
`a_constant_list_mixing_kinds_moves_its_hash` / `_is_stored_unindexed`,
`a_constant_list_of_one_kind_stays_indexed_and_keeps_its_hash`, `integration`'s
`a_database_set_to_escape_bytea_output_still_builds_the_bytes`, the `engine` `bytea_output` e2e. **The
column-type cache follows the table** (`document/mod.rs`'s `ColumnTypes`, `PgDocumentBuilder::column_types`):
the CLI hands it to `WalChangeCapture::with_column_types`, and the stream drops a table's entries on a
`Relation` message (Postgres sends one after a definition change) naming another type OID or modifier than a cached
column's (`ColumnTypes::forget_changed`; unchanged types keep them, so a stream start costs no lookup), and a failed document query
(`failed_query`) or reverse lookup (`failed_lookup`) drops those of every table its index reads, so a
type change never loops the ingest engine on a stale cast or `encode`. A reverse lookup keeps its
query error typed (`resolve::LookupError`, the `sql::SqlError` boxed) up to `resolve_change` /
`read_root_links`, whose loops hold the index, so `resolve`'s happy path is main's and no argument is
threaded through the hops (its no-query paths are `just bench`'s `resolve_no_io`). The cache entry
compares `(type OID, typmod)` with the `Relation` message's, so a resize (`varchar(5)` →
`varchar(10)`) refreshes it. **A miss reads the whole table** (issue #624, `read_table`): one catalog
query answers every column of the table, cached as complete, so its other columns cost no query and
`Catalog::has_table` reads the cache; a column it lacks reads the table again (as `main` asked the
catalog each time), so a column dropped then added back is found with no `Relation` replayed; an empty
answer asks `to_regclass` once (a table may have no columns) and is `UnknownTable` when there is none.
A read is cached whole only if no definition change (`forget_table`, or a `Relation` for a table with
no entry: `ColumnTypes::definitions`) happened while it was out. A column cached alone (tests, the
bench) leaves its table unread. A `Relation` naming a column a wholly cached table lacks (`ADD COLUMN`)
forgets the table too (`stream::tests`' `a_relation_message_with_a_column_more_forgets_a_wholly_cached_table`),
as does one naming another table OID than the one each column was read from (#623's `relation_oid`, read by
the same query).
Concurrent misses on one table are not merged. Guards: `integration`'s
`a_tables_columns_are_read_from_the_catalog_in_one_query` (`pg_stat_statements`: one read for a
30-column table through validation and a build), `a_column_dropped_then_added_back_is_found_again`,
`a_table_with_no_columns_exists_and_a_missing_one_does_not`, `document::tests`'
`a_table_read_whole_answers_every_column_from_the_cache` and
`a_table_read_across_a_definition_change_is_not_cached_whole`. **Statement texts carry every type a prepared statement depends on**
(issue #335): the `sql` layer keys its prepared statements per connection by text and declared
parameter types, and Postgres refuses one whose result type changed. So a bound key is spelled
`$n::<bound>::<key type>` (`sql::key_cast`, as `root_keys_query` does), and a selected key's typed
column is cast to the key type (`value::key_select`). The connection itself prepares a refused
statement again and runs it once more, decoding with the new types; that doesn't help behind PgBouncer
in transaction mode, which keeps the old plan under the statement's text, so the texts still matter and
the `0A000` branches (`document/mod.rs`, `document/keys.rs`) are still reached there. **A key or filter operand is never cast to a size**: the key type is `ColumnMeta.key_type`
(`PgDocumentBuilder::key_type`), the base type's schema-qualified `typname` with no modifier
(`pg_catalog.bpchar`/`pg_catalog."bit"`, never `character`/`bit`, which mean `char(1)`/`bit(1)`),
because an explicit cast to `varchar(5)`/`numeric(10,2)`/`bit(5)`/`time(0)`/`interval year`/a domain
over one truncates, pads or rounds without an error: a key would match no row, and a filter value
(`filter_column_types` takes the same type, issue #338) would match a row holding another value and
turn `neq`/`not_in` against the row they should keep. Postgres still does the comparison; plans keep
their index scans. When the role has no USAGE on the base type's schema (a domain `app.dcit` over
`ext.citext`) it is the declared type's `typname` instead, as before (a cast to a domain checks its
constraints); `has_schema_privilege` is read by the same catalog query and cached with the type, the
backfill's key lookup follows the same rule, and a role refused `has_schema_privilege` itself (42501)
gets the lookup once more without the probe, every key cast to its declared type unless the base
type is in `pg_catalog`, which every role may use (`COLUMN_META_SQL_UNPROBED`, remembered per
builder). `text_value::is_key_type` reads the row description's `typname` (`citext` in any schema). **The batched
build serves exactly the ids a single `build` serves, by construction**: `build_many` groups ids by
index and by the columns each id is keyed by (issue #618: one column, a composite key, a keyless root
keyed by its whole row; no declared `primary_key` needed; a one-column id matches the declared
`primary_key` when there is one, whatever column it names, as on main: `batch_columns`), and `query::documents_query` reads the root
rows as main did, one level in (`SELECT root.pk AS flusso_key, <document> FROM root
WHERE root.pk = ANY(<keys>) … OFFSET 0`; a key of several columns is
`(root.a, root.b) IN (SELECT * FROM unnest(<one array per column>) AS flusso_keys)`, its columns
`flusso_key`, `flusso_key_2`, …, joined back on every column, by key `doc_key`, `doc_key_2`, …; one
column renders byte for byte as before), the keys written in the `query::KeyForm` decided per chunk
(`KeyForm::for_batch`, which also answers the `Pairing`; for several columns: one id builds alone,
`None`; else a constructor under 16, parameters from 16, `Pairing::Join` on an unpartitioned root and
`Pairing::PerKey` on a partitioned one (issue #633), since a row-value `IN` there prunes nothing and
seq-scans every partition: `query::per_key`, one level, the requested keys unnested with their
positions `CROSS JOIN LATERAL` the single build's query comparing each root key column with
`flusso_requested`'s, fenced by `OFFSET 0`, or `ORDER BY <tie-break> LIMIT 1` / `LIMIT 1` for a
`Shared` key; **the fence is load-bearing**, without it Postgres pulls the subquery up into a hash
join over every partition; the plan is a nested loop into the partitions' key indexes, one probe per
id, pruned per probe, so partitions are pruned only at run time: every plan opens every partition
(under `auto` about five per statement text and connection before the generic plan is kept) and each
execution locks them all and their key indexes, about 2 × partitions locks per build times `builds`,
which on several thousand partitions exhausts the lock table (`out of shared memory`, reproduced at
6,000 partitions with four sessions; the manual says to raise `max_locks_per_transaction`); a constructor pads each kind group to at least `PER_KEY_LEAST` (8) keys,
pads at position 0 and dropped before the lateral: padded to 2 or 4, Postgres expects fewer probes
from the values than its generic plan's ten and plans every call (21 plans in 20 calls), so
`key_params` counts 8 placeholders per key and column there and `chunk_len` shrinks a chunk of more
than 546 key columns (1,600: 4); guard `partitions`' `a_small_batch_looked_up_per_key_reuses_its_plan`
(2 ids, 3 ids, 2 ids of two kinds; on a root of one key column and 32 partitions 8 and 12 ids; `pg_stat_statements` plans at most half the calls); no `FULL JOIN`, an unanswered position is no row,
never by key; guards `partitions`' `ids_of_several_columns_on_a_partitioned_root_are_pruned_under_a_generic_plan`
(`auto` and `force_generic_plan`, both key forms, one and two kinds, a unique and a shared key:
nested loop, key index scans only, loops equal to the ids, unread partitions never executed, one
statement per chunk), `key_matching`'s partitioned twins at 2/15/16/17 ids and `integration`'s
raw-filter test on a partitioned twin; for one column: a partitioned root whose key is `RootKey::Unique`
(`query::RootLayout`; its whole primary key, so the column it is partitioned by) takes `Pairing::PerKey`
from `max(8, ceil(partitions / 4))` ids (`RootLayout::per_key_from`: `PER_KEY_FLOOR`,
`PER_KEY_PARTITIONS_PER_ID`), a constructor under 16 and parameters from 16 (issue #641), and the joined
constructor below, and at every size while its average leaf holds `PER_KEY_LEAF_PAGES` (8) pages or
fewer: a probe of a leaf that small is planned as a sequential scan of it (the planner takes the index
from about 450 rows in 3 pages, 8 pages of wide rows, on Postgres 14, 16 and 18), so every id would
filter the whole leaf; a root never analysed has 0 pages on record and stays joined. `query::Leaves`
(count and summed `pg_class.relpages` of the leaf partitions through every level:
`ROOT_SIZE_SQL`, `pg_partition_tree`) is read with the root's own pages when the root's primary key
is (`root_key_cache`) and again once older than `ROOT_SIZE_REFRESH` (below: a root that grows past
either cut switches within ten minutes). The several-column form has no such condition (no cheaper form to fall back on; its
probes of a tiny leaf are sequential scans too). The cut is the measured break-even on Postgres 16 and 18 (4 → 8, 16 → 8, 64 → 16,
512 → 128 ids): the joined `= ANY(…)` searches every partition it keeps with the whole list (about 14
root buffers per id at 64 partitions and 512 ids against 3 per key), while a per-key statement opens
and locks every partition, a fixed cost per statement that grows with the partitions (+1,187% at 2 ids
over 512 partitions on 16). A `Shared` key on a partitioned
root is joined at every size (its column needn't be the partition's, so a per-key probe would search
every partition per id: measured up to 36 times the buffers); guards `query::tests`'
`a_batch_of_one_column_is_looked_up_per_key_on_a_root_partitioned_by_it` (both sides of the cut from 1
to 4,096 partitions), `a_root_of_small_partitions_is_joined_at_every_size` and `a_shared_key_of_one_column_on_a_partitioned_root_is_joined_at_every_size`,
the proptest `only_a_root_partitioned_by_its_one_key_column_looks_a_batch_up_per_key`, `partitions`'
`a_shared_key_of_one_column_on_a_partitioned_root_is_joined` and
`a_batch_is_pruned_to_its_keys_partitions_under_a_generic_plan` (roots of 10, 8 and 64 partitions: 1, 3
and 7 ids, 15 on the 64, joined and pruned; 8 and 24, 16 on the 64, per key as #633's guard reads the
plan) and `a_large_batch_of_one_column_is_a_probe_per_key_under_a_custom_plan` (64 and 512 ids under
`auto`: the one-column guard that fails without the `OFFSET 0`),
`a_root_of_small_partitions_is_joined_until_its_size_is_read_again` (1,000 rows over 4 partitions
joined at 64 ids; grown to 40,000 and analysed, the same builder still joins within its interval, and
probes per key once a handle of it read the size again, as a new builder does) and `a_root_partitioned_on_two_levels_is_cut_by_its_leaves` (2 ranges × 20 hash partitions: 9 ids
joined, 10 per key), `key_matching`'s one-column partitioned twins at 2/7/8/15/16/17 ids through two
builders, one that read the twins as they are (joined at every size) and one that read their leaves
with `relpages` written to 64 (per key from eight); **a batch of 16 keys or more on an unpartitioned root of a few pages is semi-joined to its keys, before Postgres 17** (issue #647, `Pairing::Hashed`, decided in `RootLayout::hashed(keys)`): one key column, `keys >= SMALL_BATCH` (so always `KeyForm::Parameters`), `server_version_num` below `query::INDEXED_SMALL_ROOTS_FROM` (170000; read by the size query and kept with the size), an unpartitioned root whose key is `RootKey::Unique` and whose `pg_class.relpages` is 1 to `query::SMALL_ROOT_PAGES` (16). The root is restricted by `root.pk IN (SELECT "flusso_member" FROM unnest(<array>) AS "flusso_keys"("flusso_member"))` (`query::member_of`) over the very array parameters `= ANY` compares with, cast to the key type (#643's sub-select is not needed, the unnest runs once), in the statement paired by key and the one paired by position, the soft-delete and root filters after it as before, the root still the only `FROM` item of its level. Postgres 14 to 16 read a root that small in full with the key list as the scan's filter, which a kept plan searches key by key for every row (a 1,000-row `citext` root: 15,880 / 61,984 / 381,184 equality calls for 16 / 64 / 512 keys, against the keys' count plus about 1,000 + 2n hash calls semi-joined); semi-joined it is one scan of the root hash-joined to the keys, the same comparison (the column's `=` against a key cast to the key type; checked against today's form and #643's over 7 key types on 14, 16 and 18). CI's `cases` on Postgres 16, 1,000 documents of a 1,000-row root (512 + 488 keys): `key/citext` 154.7 → 15.9 ms, `char` 25.9 → 11.6, `varchar` 24.9 → 11.7, `uuid` 13.2 → 11.7, `int`/`float8`/`numeric` unchanged. **Why not from Postgres 17**: 17 and 18 read such a root by its key index, and with the form on at every version every `key/*` case was 1.1% to 4.6% slower on 18 and 10 keys 7% to 30% slower. **Why not under 16 keys**: on 14 and 16 a by-key batch of 9 to 15 keys of a `uuid`/`text`/`varchar`/`bytea` root is planned on every call under `auto` (21 plans in 20 calls: only a plan made for the values hashes the list, so the kept plan always costs more than the average custom one), which the semi-join cured (10 keys: `uuid` -17.0%, `varchar` -20.7%) while costing `citext` +20.7% (its kept plan was a bitmap scan; semi-joined it read and hashed all 1,000 rows); a full scan for a handful of keys is the wrong trade, so that point of #647 is left as it is. The cut is 16 pages because from about 20 pages of narrow rows the planner turns the semi-join into an index probe per key (3 buffers a key), where `= ANY` is one index condition. Left on `= ANY`: fewer than 16 keys, Postgres 17 and later, a root with 0 pages on record (never vacuumed or analysed: it may be of any size), a `Shared` key (its `DISTINCT ON` form was not measured), several key columns, every partitioned root. **A root's size is read again** (`document/mod.rs`'s `RootSize`: its own pages, its `Leaves` and the server's version, one catalog query, `ROOT_SIZE_SQL`): `root_table` reads it with the primary key and again once the cached reading is older than `ROOT_SIZE_REFRESH` (10 minutes; `PgDocumentBuilder::with_root_size_refresh` for tests), on the build that finds it due, which stamps the entry under the cache's mutex first, so builds meanwhile use the old size and one build reads; a failed read keeps the old size until the next interval, logged at `debug`; the primary key is kept for the builder's life. The size only chooses between forms that find the same rows. Guards (each passes on every tested major: from 17 they assert the batch keeps `= ANY`): `query::tests`' `a_batch_of_one_column_is_semi_joined_on_a_root_of_a_few_pages` (1, 2, 16 pages against 0, 17 and 1,000; 15 against 16 keys; servers 169999 against 170000), `only_a_unique_key_of_one_column_on_an_unpartitioned_root_is_semi_joined`, `a_semi_joined_batch_unnests_the_array_the_joined_form_compares_with`, the proptest `only_an_unpartitioned_root_of_a_few_pages_semi_joins_a_batch_of_its_one_key_column`; `integration`'s `a_batch_on_a_root_of_a_few_pages_scans_it_once_and_hashes_its_keys` (`varchar`, `uuid`, `citext`, `int` roots of 1,000 rows, `force_generic_plan` and `auto`; 16 and 64 keys: one scan of the root, one loop, no filter, a hash join, at most half the calls planned, failing on Postgres 16 without the form; 10 keys: `= ANY`; `auto_explain` with `log_analyze` and timing off, `pg_stat_statements`), `a_root_grown_past_a_few_pages_is_joined_once_its_size_is_read_again` (also a root with no pages on record) and `a_semi_joined_batch_keeps_the_roots_soft_delete_and_filters` (both sides of 16 ids); `key_matching`'s first differential, whose second builder reads the unpartitioned tables once analysed (a page each) and builds every pair at 1/2/7/8/15/16/17 ids and beside every stored row, `pg_stat_statements` showing the semi-joined form ran on every table exactly when the server is before 17; #643's `a_batch_whose_keys_are_cast_reads_them_once_per_statement` writes its small roots' `relpages` to 0 so it still reads the joined form; `cases`' `small_batch` group (`<key>_<n>`: 10 ids of the `uuid`, `varchar` and `citext` roots, the same form on both sides, and 16 ids of those and `int`, the fewest that are semi-joined); any other partitioned root or fewer than 16 keys get `key_constructor`), the constructor being an
`ARRAY[$n::<bound>::<key type>, …]` per key column, ids grouped by the tuple of their parts' bound
types (`KindGroup`), each group padded to a power of two by repeating its last key (Postgres sees every key: a generic plan knows the length and is cached for a
batch of one — `a_small_batch_reuses_its_plan` — and plan-time pruning works for one id on a root
partitioned by its key; the position form unnests it
beside a `bigint[]` of positions, `0` for a pad, dropped before the join); any other batch gets
`key_arrays`, one `$n::<bound>[]::<key type>[]` parameter per kind group and column (declared by `document/query/params.rs`'s `Param` as `sql::array_of` of the kind's bound type; where the keys are bound as another type than the key's, text for `varchar`/`char(n)`/`citext`/`name` or a key of another kind, the root's condition reads the list through a sub-select, `= ANY((SELECT (<arrays>)::<type>[])::<type>[])`, `query::among`, issue #643: a plan kept for every call that filters a root of a few pages row by row would cast the array again per row, a copy of it even between types stored alike, where the sub-select runs once per statement and hands over an array of the type the column is compared as, `sql::compared_as`: `text` for a `varchar`, else the key type; it stays one array condition, so a root worth its index is searched as before, where unnesting the keys into a semi-join cost a probe per key; keys bound as the key's own type, `sql::is_bound_as`, keep `= ANY(<array>)`; a hop's `reverse_many_query` writes its list the same way; guards `integration`'s `a_batch_whose_keys_are_cast_reads_them_once_per_statement` and `a_hop_whose_keys_are_cast_reads_them_once_per_lookup`, `auto_explain`, failing without it on Postgres 14 and 16, where 18 reads a root that small by a bitmap scan; `query::tests`' `a_large_batch_bound_as_another_type_than_its_key_reads_its_keys_once`), which
binds and plans a large batch cheaper but which Postgres sizes at ten elements and can't prune by; at
most six statement texts per kind over all batch sizes on an unpartitioned root (five constructor
sizes and the array parameter; before Postgres 17 a root of a few pages has its array parameter in the
semi-joined form below, so a root whose size crosses that cut while a process runs sees seven), eleven on a
partitioned one keyed by one column, whose every joined size up to the 512-key chunk is a padded
constructor (ten), beside the per-key forms above its cut; a chunk is the largest power of two
up to 512 whose keys fit a statement's 65,535 parameters in the form a chunk of that size takes, and a
remainder under 16 in the constructor, `query::chunk_len`, 32 at 1,600 columns), the root the only `FROM` item there (a per-key batch, below, also has the requested keys' `flusso_key`,
`flusso_key_2`, …, `flusso_position` in scope behind the root's own names, so a raw filter naming one
that the root lacks fails a single build and resolves in such a batch),
so a raw filter's unqualified name resolves as in a single build — `integration`'s
`a_raw_filter_names_the_root_rows_columns_whatever_the_batched_query_names`, which reads the names off
the statement itself), and one level out joins it to the same keys unnested `WITH ORDINALITY` on the
same `=`, a `FULL JOIN` (Postgres runs it only as a hash or merge join: an inner join planned a nested
loop rescanning the materialized documents per key — `integration`'s
`a_batched_build_pairs_positions_without_a_nested_loop`), selecting the position (`doc_position`)
beside the document; `document/matching.rs`'s `match_rows` pairs by position alone (no Rust cast or
equality: Postgres's input/output forms are open-ended), an unanswered position is a tombstone, and a
row matched by several positions answers each under its own id. A batch whose keys pair by value
(`matching::pairs_by_key`: `ColumnMeta::equal_is_identical`, the one definition of a key whose `=`
is identity, and a key type whose cast keeps a requested key as it is —
`bool`/`int2/4/8`/`uuid`/`bytea`/`date`/`time`/`timestamp(tz)`/`text`/`varchar`, never `numeric`,
floats, `citext`, `char(n)` (pads) or `name` (cuts to 63 bytes) — and every key already of the kind
the column reads back as, column by column, `matching::pairing_key` an array of the parts for several)
runs the inner level alone, selecting `value::key_select` (`query::documents_by_key_query`, main's own
query, no join, which costs a light document about a quarter of its build) and pairs in
`match_by_key`, which reports a row no requested key equals: the cached key type is stale (its
`Relation` message is still to come), so `build_many` forgets the index's types and reruns that chunk
by position, as it does when the connection's own second try of the by-key statement is refused too, its result type
having changed (`0A000`, `text` → `name` changes the selected key's collation; `Stale::ResultType`), logging
the rerun at `debug` (`integration`'s `a_batch_by_key_with_a_stale_type_cache_still_finds_its_rows`,
`a_batch_survives_its_key_column_changing_from_text_to_name`,
`a_batch_survives_its_key_column_changing_behind_a_transaction_pooler`); everything else, a key read before a type change included, pairs by position. Where the declared key isn't the root's whole catalog primary key
(`query::RootKey::Shared`: keyless, composite, a partitioned root keyed with its partition column, a
view) a key several rows share builds the row its `query::TieBreak` orders first, in both builds
(`DISTINCT ON` / `first_row`): the table's primary-key columns when it has one, else the text of the
root columns the document reads (`source::root_columns`, the declared key included when the table has
it, since rows sharing a key can spell it differently, `1.5`/`1.50`; each text `COLLATE "C"`, since a
nondeterministic collation ties `Ab`/`ab`; rows equal there build the same document, and with none any
row answers, `TieBreak(None)`, no term rendered), else, under a raw filter, `ROW(root.*)::text COLLATE
"C"`, so the choice reads no column the document doesn't
(`a_key_several_rows_share_builds_the_same_row_both_ways`,
`rows_sharing_a_key_spelled_differently_build_the_first_spelling`,
`choosing_a_shared_keys_row_reads_no_column_the_document_does_not_read`: a view column that raises). The
builder's pool, which also serves a backfill's key reads (single statements outside any transaction,
`document/keys.rs`; no cursor and no pool of its own since #386 stage 3), sets `jit = off` on every session (`sql::Session::Builder`, a refusal
only warns: `a_server_that_refuses_the_jit_setting_still_connects`, Postgres 10; the lag pool doesn't;
`the_builders_sessions_run_without_jit`, `partitions`'
`a_batched_build_on_a_partitioned_root_is_not_jit_compiled`); the manual tells a transaction-mode
pool's users to set it on the role. The result
columns are a `bigint` and the document whatever the key's type; a key Postgres refuses to cast fails
the whole statement, as on main. Guard: `source-postgres`'s `key_matching` (a generated differential,
4,560 pairs: 120 requested keys of every kind and edge form, keys past 63 bytes included, against tables of 19 key types holding
every stored spelling they accept, `build` vs `build_many` alone, beside every stored row and among 17 keys of
the requested kind (so both `KeyForm`s), each table also as a hash-partitioned twin, on Postgres 16 with a
non-UTC database zone; and `the_batched_build_serves_composite_and_keyless_ids_a_single_build_serves`,
about 42,000 pairs: ids keyed by `(a, b)`, by a keyless table's whole row and by `a` alone, over the 19
types and a nondeterministic collation, rows equal under `=` but spelled differently, twins
hash-partitioned on `a` and on `b`, each id alone, in batches of 8, among 17 of its kinds and beside
every other; `a_batch_of_ids_keyed_by_several_columns_takes_a_statement_per_chunk` counts the
statements by `pg_stat_statements`). A group still builds per id where a key column's base type is
outside `value::KEY_TYPES` (`BatchCatalog::batchable`: an array, `json`, an enum, a range, which only a
keyless root keyed by its whole row has; an array would build a constructor of more dimensions), or an
id carries no key. A query Postgres refuses as a schema mismatch (`42883`/`42804`/`42703`/`42P01`), a
document query or a reverse lookup, names the index and `flusso check` (`query_failed`); it is a real
mismatch, which validation reports, not a stale cache. Guard: the `engine` `type_change` e2e (root key,
links, junction and `via` keys, a recreated table, a migration in one transaction, a concurrent reader
on several pooled connections, resizes of `varchar`/`char`/`numeric` keys, a `numeric` key read before
its scale changed, keys moving between `int`/`numeric` and `timestamp`/`timestamptz` inside one
migration, a text key becoming `timestamptz` from offset-less values, a domain over a type in a schema
the role may not use (builder, capture and backfill as that role), a role refused `has_schema_privilege`;
no restart, no tombstone), `matching::tests`, `document::tests`'
`no_key_cast_carries_a_type_modifier` and `no_filter_operand_cast_carries_a_type_modifier`, `source-postgres`'s
`filter_operands` e2e (every sized type under every value operator, and a `varchar`/`numeric` value in
every place a filter sits, built single and batched; a role refused `has_schema_privilege`), `stream::tests`'
`a_relation_message_with_another_type_modifier_forgets_its_tables_column_types`. No query per build. The cache is nested by schema, table and
column, looked up by borrowed names, and hands out `Arc<ColumnMeta>`, so a hit allocates nothing; each
`forget_table` bumps its generation, which answers derived from it (the per-path root-link decision)
check. Guards: `stream::tests`'
`a_relation_message_with_{other,the_cached}_types_*`, `bytea_output`'s `a_column_changing_type_mid_run_*`;
the same e2e
(direct, and through PgBouncer in transaction mode resetting each server connection, PG 18 for `min`/`max` over `bytea`,
`hex` and `escape` databases, backfill and live) and `query::tests`' `a_bytea_*`.
`values` must be a leaf kind (text/keyword/number/date); the conversion rejects others. An `enum:` field takes an optional `variants:` list (its own
`EnumBody`/`Field::Enum` entity) — the variants in rank order; empty/omitted = a
plain keyword. It lands on `Column.enum_order` (**not** on `FlussoType::Enum`,
which stays a unit variant so `value_type: enum` keeps working and the lock
round-trips), projected to `Mapping.enum_order`. The OpenSearch sink prebakes the
rank into a `.sort` keyword subfield via a per-field `mapping` char-filter
normalizer (variant → zero-padded rank), so an ordered enum sorts by declared
order with no script; out-of-set values sort after. Parsing lives in
`libs/1-config/src/yaml/entities/field.rs`; the core model is `kernel::FieldSource`
(`Join.kind: JoinKind`, with reverse resolution per kind in
`libs/2-adapters/source-postgres/src/document/resolve.rs`).

**Array columns (issue #276).** `array: true` on a scalar/`enum`/`custom`/`json` column field is
`Column.array` (hashed only when set), projected to `ResolvedField.array`; the mapping stays the
element type. The Postgres builder renders `transforms` per string element over `to_json(column)`
(`sql::element_transformed`, one path for `[]` and `json`/`jsonb`) and leaves an array `default`
(a list) to the decoder. `value::coerce_document` reads the row's raw `document` JSON bytes in one
pass (a schema-guided `DeserializeSeed`: `Level`/`FieldSeed`/`Joined`, no intermediate `Value` tree)
through a per-index `DocumentPlan` the builder builds once (the first field declared under each name:
a key resolves in one lookup in any order, and a namesake reads through its first declaration even
when `jsonb` sorted the keys, which only a level past 1,600 fields still does), and is **fallible**
(`DocumentError::Failed(BuildFailure)`, with the field path; `Malformed` inside a field's value fails the document too, #600). **Only a
declared `decimal` reads differently from a `serde_json::Value` walk** (issue #327): a column, array
element, `sum`/`min`/`max`, `ids` key or `map` value of `decimal` reads its raw number text
(`&RawValue`) into `GenericValue::BigDecimal` (the exact text, appended last to the enum), never
through `f64`; a declared `float` reads its raw text too (`single`), untyped numbers go through
`kernel::untyped_number` (issue #366), every other value reads as `main` did, `NaN`/`Infinity` stay strings, and reading goes on past a failure so a malformed document
is `Malformed` wherever it is and the failure reported is the first in declaration order; a raw value
read again may open no more levels than the document had left (`Untyped.remaining`), and skipped
values are checked (`Skip`). **A document that fails to read is read once more with
`serde_json`'s own key disguised** (`value/private_keys.rs`, issue #594): `&RawValue` refuses an
object whose first key starts with `$serde_json::private::RawValue`, which a user's `json` may hold
(guard: the proptest `serde_jsons_private_key_reads_as_any_other_key`, over every field kind). Guard: `value/differential.rs`, 7605 cases (every field kind but
`decimal`, aggregates, joins nested in joins, groups, namesakes, wide documents, depths at every level,
the spaced layout `jsonb` writes, fields built from schema YAML) whose sink bytes were recorded from
`main`'s reader and render into `differential.expected` (re-bless with `FLUSSO_BLESS=1` only for a
deliberate change). An array column's null
takes the default, a lone value is wrapped, null elements are dropped, and an object/array element of a non-`json` field is a `BuildFailure` that `build`/
`build_many` return as `Document::Failed` (so `on_error` decides). `Catalog::accepts_transforms`
takes `element: bool` (Postgres probes the `[]` base type, `text` for `json`/`jsonb`);
`NotAnArrayColumn`/`UndeclaredArrayColumn` are the catalog checks; they read `ColumnInfo.base_type`
(a domain resolved through `typbasetype`, which the element transform probe uses too), while the
declared type is still checked against the domain's own name. The designer's `array_default` /
`json_array_default` value slots refuse what the config conversion refuses, and `api::render_op`
refuses a schema whose file would not load, so a save never writes one (a `FileOp` carries its
content only as `schema`, written into `base`; there is no raw-text op). A type that reads an array
at a single-valued field is refused leading with "a column that holds an array needs the field
declared `array: true`", then "any other field (an aggregate, a constant) holds one value", since
the element type alone compiles and fails on every list; the mapping doesn't say which a field is
(`doc.rs`'s `single_value_message`; a fragment gives it where `check::declares_array`: a leaf other
than `geo_point`, or `json`; issue #485; `ui/vec_at_a_single_value.rs`). Query side: `check_type`'s
scalar arm also accepts a custom non-`Vec` type through const asserts (`OpaqueProbe::LEAF_ARRAY` +
`accepts_kind`), and `#[derive(FlussoValue)]` on a newtype over `Vec<E>` emits only
`FlussoValueMeta` (`E`'s kinds, `ARRAY`), no `FlussoValue<K>`. So `ARRAY` has **two
producers**, told apart by kinds (`OpaqueProbe::LEAF_ARRAY` = `ARRAY` with no `Nested`/`Object`
kind): a value array newtype goes only at an array leaf or a `json` array, a fragment array newtype
only at a `nested` field (root: `array_value_check`/`json_array_check`/`array_newtype_check`;
fragment: `array_shape_check`). **A `FlussoFragment`/`FlussoValue` type reads a JSON array exactly
when `ARRAY` is set** (issue #289; there is no separate "reads an array" fact): each derive refuses,
where the newtype is declared, every other newtype that would read one. A `FlussoRoot` reads an
object; `#[derive(FlussoMap)]` (`map.rs`'s `reads_an_object`) refuses every shape that certainly reads
no object (unit, a tuple of several, a newtype over a `Vec`/`Option`/primitive at macro time, over a
value, array newtype or derived sub-document through `OpaqueProbe`), and `from`/`try_from` on it, as on a fragment
(`serde_attr::converts_from`; trusted on a `FlussoValue`, like a field's `with`). A
`#[serde(flatten)]` field must read an object, on both derives, `opaque` or not
(`fragment::flattened_field`: macro error on a `Vec`/primitive, `!ARRAY && AT_OBJECT` asserts). The
forwarding `FlussoValue<K>` impl of an untagged value newtype carries both its bounds higher-ranked
(`for<'__flusso>`), so a newtype over an array newtype needs no `Serialize`. The value derive asserts `E` reads no array and is
no sub-document/object, refuses `Option<Vec<_>>`, and its untagged forwarding path forwards `ARRAY`
and refuses a sub-document inner type (a value's `__flusso_check` walks into nothing); the fragment
derive (`fragment.rs`'s `newtype_array`) refuses `Option<…>` of an array, a `Vec` of values, maps,
`Value` or arrays, and a value array newtype inside. Those asserts are spanned on the element type.
A `map` takes no `Vec` (`check::array_shape_ok`), as on a root. A fragment's shape check, and its
`opaque` check, let any element through at a `json` array, as a root does; a root does not walk a
non-`Vec` type at a `json` array, which `json_array_check` already placed. Guards:
`an_array_column_changes_the_content_hash_only_while_it_is_set`, the `value::tests`/`query::tests`
array cases, `validation::tests`' `an_array_*`, `config_coverage`'s
`array_columns_clean_up_their_value_and_are_checked_against_the_catalog`, the `array_columns` UI
pass test + `array_*`/`json_array_*`/`value_newtype_over_an_array_or_a_fragment`/
`fragment_newtype_reads_another_array`/`flatten_not_a_struct_or_map`/`map_type_reads_no_object`/
`value_newtype_without_serialize` compile-fail tests, `ui_pass/{opaque_at_a_json_array,
flatten_struct_or_map,map_type_shapes,refused_newtypes_fixed}.rs` (the last follows every refusal's
suggested fix and reads),
and `dev/query-e2e`'s `array_columns` (a derived root read back from real hits).

### Script fields (issue #198)

`script:` beside a leaf type key is `FieldSource::Script(Script { source, ty, nullable, array,
enum_order, subfields })`; `emit: false` on any field is `Field.emit` (input-only). Both hash only when
used (`Field`/`Script` hashing: `emit` hashed only when off), so a schema without them keeps its index.
The YAML entity is `Field { kind: FieldKind, emit }` (`emit` is lifted off the mapping before the body
deserializes). The projection maps a script as its declared leaf (`array` → `ResolvedField.array`) and
**drops `emit: false` fields from the mapping** — the Postgres builder still fetches them (it walks
`IndexSchema.fields`), and renders a script field as a `NULL` placeholder. The `script` crate
(`libs/2-script`, layer 2: kernel + source port only; Rhai with `sync`/`decimal`/`no_time`/`no_module`, default features on: their `ahash/runtime-rng` keeps the build reproducible, issue #355; CI's `check-ahash-seed.py` guards the features, `check-reproducible-build.sh` the bytes, by hand)
compiles every script once (`Scripts::compile`, all errors with line/column/excerpt; the source is
wrapped as `fn __flusso(root) { … }` so `this` can be bound — columns on line 1 are shifted back) and
`ScriptedBuilder` decorates any `DocumentBuilder`: per object level, scripts run against `this` (a
fresh copy per call) and `root` (read-only, shared), all before any output is written, so no script
sees another's output; then outputs are written and `emit: false` fields stripped. A failure becomes
`Document::Failed` (see the engine invariant). A declared `decimal` enters Rhai as the nearest
`Decimal` (about 28 significant digits, at most 28 after the point); exponent text as the `Decimal` nearest the `f64`
it names (`kernel::f64_to_nearest_decimal`, issue #366), a zero unsigned; past the range it is a string of the exact text (`value.rs`'s `declared_decimal`,
`#[cold]`: it slows `to_dynamic` otherwise). A `decimal` result is written exactly (`BigDecimal`, a
zero unsigned), a string returned to it fails with `main`'s message, and a decimal's `to_float()` is
the sandbox's own, parsed from its text, placed in the standard package's module (`sandbox.rs`; a
second module or the global namespace slows every call). Guard: `tests/decimal_from_main.rs`, 330
inputs recorded from `main`, plus doubles known independently. Sandbox: strict variables, failing on a missing
property, no `eval`, fixed limits (`sandbox.rs`). The CLI wraps the Postgres builder in
`backends.rs`, compiles scripts beside `adapters::validate` in `build`/`check`/`run`
(`compile_scripts`), records `flusso.script.failures{index,field}` and a rate-limited `error!` log
(`telemetry/script_log.rs`, array positions folded to `[]`); the daemon's `Status` carries
`script_failures` per index. The designer compiles scripts in `/api/preview` (`script_errors`) and runs
them on the sample (`/api/sample` takes an `id`). **Dates are typed (issue #364):** `value::to_dynamic` hands a `Date`/`Time`/`Timestamp`/`TimestampTz`
over as the custom Rhai types of `dates.rs` (`date`, `time`, `timestamp` with an optional zone,
`duration`), registered by `dates/library.rs` into the sandbox's one module (a second module slows
every call). A `Timestamp` keeps its wall clock plus the zone's offset there, so parts never touch the
zone database (jiff's bundled `jiff-tzdb`, used only for zones; chrono does the rest; jiff's range
ends near ±9999, so an instant past it is clamped to the edge, where the offset holds, and a leap
second is folded: a named zone reaches every year chrono does, `a_named_zone_reaches_as_far_as_a_fixed_offset`); calendar units and rounding move the wall clock and
`Zone::resolve` turns it back (gap: forward by its length; overlap: the earlier). Every comparison
between a date kind and another kind (string, number, bool, char, container, another date kind;
`()` for ordering only) is registered to **fail** with what to write (`library.rs`'s `mismatches`: one
function per operator, kind and side on `Dynamic`, which Rhai tries only after the exact signature
misses; an explicit matrix of ~600 functions slowed `scripted/flat` ~4% on CI),
since Rhai answers a mismatched comparison with a silent `false`; `switch` can't be hooked (a custom
type has no hash, so every arm is skipped) and is documented instead. `sort`/`sort_desc` with no
comparator are replaced by a copy of Rhai's that also sorts one date kind (the standard one refuses a
custom type; `tests/sort_parity.rs` runs every other element type through both and must agree, so a
Rhai bump that changes the original fails there), and a map's `to_json` writes each date as its text. `to_debug` is quoted, so a
container prints as strings did. Rhai names the found type as Rust spells it in some errors;
`dates::script_names` renames it in every runtime failure but a `throw` (`ErrorRuntime`: the script's
own text). The upgrade page's table of script changes is read by `every_replacement_on_the_upgrade_page_runs`,
which runs each "Write instead" snippet: keep every code span in that column complete. `months_until` counts as Postgres's `age()`
(fixture: `tests/fixtures/months_from_postgres.tsv`, 408 pairs from Postgres 16). No `now()`. A `map` of dates is typed for the script only (`view.rs`, from the schema;
the document keeps the text), and `flusso script run --input` types its JSON by the schema
(`input::document`). Guards: `tests/dates.rs` (every function and edge rule, plus proptests).
The manual's script guide
(`docs/src/author/scripts/`, dates in `dates.md`) includes its recipes by mdBook anchor from
`libs/2-script/tests/recipes/recipes.schema.yml`, which `tests/recipes.rs` runs and asserts: change a
recipe there, not in the page.

### Query side — `flusso-query` + the derive

`sdk/query` (crate `flusso-query`) is a backend-neutral OpenSearch/Elasticsearch query
client. `sdk/query-derive` (`flusso-query-derive`, re-exported behind the `derive`
feature) is a proc-macro that, **at compile time and with no DB**, discovers `flusso.toml`,
resolves the named index mapping, validates the struct against it, and generates a typed
query surface. `dev/search-api` is a working axum consumer. This is a deep subsystem — the
proc-macro internals (scope tagging, `FlussoValue<K>` kind markers, nested/object handles)
are documented in the `flusso-query-derive` memory note; read that before changing the
derive.

**Exactly one type references the schema: the root (issue #98).** `#[derive(FlussoRoot)]`
(which replaced `FlussoDocument` outright — no alias) binds to an index and
generates the **whole** handle tree — `doc.rs::codegen` walks the resolved mapping and
emits one namespace per container level into a generated `flusso_<root>_query` module
(`flusso_user_query::Orders`, `flusso_user_query::OrdersItems`) — never the caller's namespace, so a user
type named after a level can't collide.
An **object** flattens into its enclosing scope so its namespace chains from the parent as
`&self` methods (`User::account().tier()`); a **nested** array introduces its own scope so
its namespace is a named type with associated fns (`flusso_user_query::Orders::total()`) implementing
`FlussoScope` (the renamed `FlussoDocument` *trait*; `FlussoIndex` → `FlussoRoot`; both old
names removed). This
retired `path = "…"`, `resolve::Scope`/`scope_at`, and the "object under nested"
restriction.
Everything below the root is `#[derive(FlussoFragment)]`: **location-free**, so one
declaration serves several paths/indexes, validated by each root that embeds it. The two
derives can't see each other's tokens, so they meet as **const data**: the root bakes the
resolved level (`spec.rs` → `&[FieldSpec]` in `sdk/query/src/check.rs`) and emits
`const _: () = Frag::__flusso_check(children(LEVEL, "…"))` spanned on its field;
`fragment.rs` emits that const fn with one baked-message assertion per field, recursing
into sub-fragments. `FlussoValueMeta` carries a custom type's kinds/variants as consts (a
const fn can't name `FlussoValue<K>` for a `K` it only has as a value) — which is also how
enum-variant coverage is checked. Constraints: const `panic!` takes a literal (no
interpolation) and const eval **can't warn**, so a Rust variant the schema doesn't declare
is a hard error while a subset is silently fine. Embedding is checked by default;
`#[flusso(opaque)]` opts a plain struct out of the walk into its type only; the field still has to
exist, with the schema's nullability and array shape, and a type with `FlussoValueMeta` keeps its
kind check at a leaf (issue #256). A fragment does this as const assertions
(`fragment::opaque_check`, `OpaqueProbe::{HAS_META, KINDS}`): at a leaf a fragment rejects a type
without `FlussoValueMeta`, `opaque` or not, since it can't check the bound a root checks (issue
#265). A hand-written `FlussoValue` implements `FlussoValueMeta` by hand and calls
`flusso_query::embeddable!(T)`, which emits the hidden `__flusso_check` the fragment calls
(`check.rs`; `ui_pass/hand_written_value_in_fragment.rs`). `#[serde(flatten)]` and
`#[serde(transparent)]` newtypes are supported (both checked against the enclosing level). A
fragment newtype over a bare `Vec<Struct>` (or over another such newtype) sets
`FlussoValueMeta::ARRAY` (`fragment::newtype_array`), so it is placed where the `Vec` would be: at
a `nested` field, rejected at an `object`; the root asserts it in `doc::array_newtype_check`, a
fragment in `array_shape_check`, both through `OpaqueProbe::ARRAY` so `opaque` keeps it
(`ui_pass/newtype_over_vec_at_nested.rs`). A map type, or a `Vec` of maps, at an `object`/`nested`
level with fields is a "declare a struct" error on both derives; a `Vec` of maps goes only at a
`json` field (`ui/array_of_maps_at_a_level.rs`).

Dynamic-key `map` fields (issue #28) get typed handles too: `handles/map.rs` emits one
handle per value kind — `TextMap`/`KeywordMap`/`NumberMap`/`DateMap` — where
`.key(runtime_str)` returns the **plain-field handle** (`Text`/`Keyword`/`Number`/`Date`) of
the declared kind, since the sink maps every key like a plain field (#177): runtime keys,
compile-time value type. `TextMap`/`KeywordMap` carry the `WithSubfields`/`NoSubfields`
type-state (the derive stamps it via `string_handle`, same rule as a plain field) and hand it
to their keys. **The map handle mirrors its values kind across every key** (issue #186): the
plain handle's operators, same names/args, each a builder (`MapMatch`/`MapTerm`/`MapRange`/
`MapPrefix`/`MapWildcard`/`MapRegexp`/`MapFuzzy`, one `CrossKey` body + `cross_key_builder!`)
with `prefer(key, weight)` / `only_preferred()` over `KeyFields`. The analyzed family is a
`multi_match` over `path.*` (which also reaches each key's subfields: an exact-value boost, by
design; `match_phrase_prefix` renders `lenient: true` since a phrase prefix 400s on keyword
subfields); everything else is a `query_string` over one pattern, the value escaped/quoted (a
bare term starting `AND`/`OR`/`NOT` gets `\` on its first letter, a `wildcard` copies a user `\x`
pair through; `only_preferred()` with no `prefer` renders `match_none`, since empty `fields` falls
back to every field). A
field pattern can't exclude a key's subfields, so the exact family (`eq`/`any_of`/`prefix`/
`wildcard`/`regexp`/`fuzzy`) on `KeywordMap<_, WithSubfields>` delegates to its `keyword()` view
over the exact `path.*.keyword` the sink adds to keyword keys (issue #191); on `NoSubfields` it
renders over `path.*`. With subfields the map mirrors the plain accessors as **views**
(`TextMap::keyword()`/`keyword_lowercase()`, `KeywordMap::keyword()`/`text()`/`keyword_lowercase()`
→ a map handle over `path.*.<subfield>`). `search` was
removed (`matches` replaces it). `contains(part)` (string maps, subfields only) is a `MapContains`: a
`query_string` of the escaped `*part*` over `path.*.keyword_lowercase`, a case/accent-folded
substring match across keys; `has_key`/`exists` are presence checks. Guarded by the `*map*` unit
tests in `sdk/query/src/tests.rs`, the `map_cross_key_gated` UI test, the `map_exact_family`
pass tests (both type-states: `tests/ui_pass/`, `tests/ui_no_subfields/`), and `map_cross_key_queries_match_the_per_key_or` (every family vs the per-key `or`) +
`map_cross_key_adversarial_values_match_the_per_key_or` (operator words, backslashes, quotes,
empty values; with and without subfields) in the `map_keys` live e2e. The
doc-side type is `HashMap<String, V>` or `BTreeMap<String, V>` (blanket `FlussoMap<K>` impls
for any `V: FlussoValue<K>`), or a `#[derive(FlussoMap)]` struct of **any shape that reads an object** — newtype or
named fields (e.g. a translations type with a `fallback` beside the language keys) with a
**required** `#[flusso(keyword|text)]` value-kind tag (no default — untagged is a compile
error); the
derive's `check_type` map arm hard-checks a `HashMap`/`BTreeMap` value type and defers a
`FlussoMap<kind>` bound otherwise. What a `FlussoMap` type holds is checked against its tag where it
is declared (issue #294, `map.rs`): a newtype's `HashMap<String, V>` (`V` may be one `Option` level: a map value can be `null`) gets a `FlussoValue<tag>` bound
on `V`, any other wrapped type (and a named struct's flattened field) must carry the tag in
`OpaqueProbe::MAP_VALUES` (so `Box<…>`/a plain struct is refused), a named field must be `Option<V>`
with the same bound, `deny_unknown_fields` and a field's `alias` are refused. A `FlussoFragment`
newtype over a map (through `Option`), and an untagged `FlussoValue` newtype over a map type, carry
`MAP_VALUES` (the map's value kinds; `[Object]` for `serde_json::Value` values, so only `json` takes
it) and a forwarding `FlussoMap<K>` impl, so they go exactly where the map goes. A map key the
derive knows by name reads no arbitrary string (a number, `bool`, `char`, `Uuid`, a tuple) is refused
(`doc::non_string_key`, run by every derive on every field); any other key type is trusted. **Refuse by
name only what can't be a user's own string type** (the owner's rule: a struct that compiled on
`main` and read real documents keeps compiling; `ui_pass/map_keys_of_your_own.rs` and
`ui_pass/tagged_newtypes_over_named_types.rs` guard it, since the boundary test can't see
over-refusal). A `FlussoFragment` newtype over a leaf value is refused
(`fragment::newtype_over_a_value`): it is a `FlussoValue`. A tagged `FlussoValue` newtype
(`value::tagged_inner`) looks through the std wrappers serde reads transparently, refuses a map, a std
collection, a slice/tuple/array, a primitive other than `String`/`char` and `NonZero*` at macro time,
and a flusso type that reads an object through const data; any other type (named `Date`, `Decimal`,
a type from another crate, an alias) is trusted. The `FlussoMap` derive also emits `FlussoValueMeta` (its
`MAP_VALUES` carries the declared value kind) + a no-op `__flusso_check`, which is what lets
the type sit inside a `FlussoFragment`; a hand-written `impl FlussoMap<K>` alone works only at a
root — in a fragment it fails to compile, with the E0277 note pointing at the derive (or at a hand
`FlussoValueMeta` + `embeddable!`). Both
sides also enforce the value kind symmetrically (fragment `map_kind_ok` assert; the root's
`embed_checks` mirrors it, so a map wrapper on a plain object/nested is rejected everywhere),
and an opaque `json` field (object, no children) accepts any map-shaped type on both sides.
`handle_fn` dispatches on `Mapping.map_values` (`Text`→`TextMap`, `Keyword`→`KeywordMap`,
`Date`→`DateMap`, the numerics→`NumberMap`). Phase 2 (per-key analyzers for per-language
stemming) is deferred.

**The boundary is pinned (issues #294, #306).** What the derive checks and trusts, and the two
places a root and a fragment differ, is one section, owned by `docs/src/query/document-structs.md`
("What the derive trusts"); don't restate it here. `sdk/query-derive/tests/boundary.rs` places two
shape lists (hand-written `named_shapes`, and `generated_shapes`: inner type × wrapper × newtype
derive; a shape whose declarations alone are refused is not placed) at the fields of the `boundary`
fixture (every leaf kind, `custom` `ip`, the aggregates, an `enum` with variants, maps, `json`, every
join verb, an unindexed join, `subfields: false`; required kinds bare, nullable ones in `Option`;
generated shapes skip the `NAMED_ONLY` kinds, a time-budget cut) on a root, then in a fragment for
shapes that compile at some root field other than `custom` (at `custom` alone otherwise), ~12,100
cases (`ct`/`kns`/`bt`/`mm` share another field's mapping and are not placed). Cold it takes ~232 s
here and ~330 s on CI (alone on the `derive boundary` part's runner; CI restores its results cache, so an
unchanged derive takes seconds); nextest marks it SLOW at 300 s and kills it at 900 s
(`slow-timeout = { period = "300s", terminate-after = 3 }`), so keep a cold CI run under ~600 s when widening. It compiles them in ≤60-module files
in its own crate and target dir (`target/tests/flusso-boundary/`, so the `ui` harness never waits on
its lock; nextest group `boundary`, one at a time): the first round runs `cargo check`, later rounds
`cargo build`; each file is named after a hash of its text and of every input (derive, `flusso-query`,
`config`, `kernel`, fixtures, `Cargo.lock`, toolchain), and its results are cached under that name, so
a rerun on an unchanged derive compiles nothing. It reads sample documents (null, missing keys, empty
and many elements, a `null` map value, each date form, and an extreme one: numbers at each kind's edge,
a value outside `variants:`, `jsonb` values of another type) into what builds, and fails on a
compile-then-fail case unless, for every document it fails on, a `TRUSTED` rule matches that document
and its error; or on a (shape, field) whose root and fragment outcomes differ unless `DISAGREE` lists
it (`*` = every field); outcomes are recorded in `tests/boundary.outcomes` (re-record with
`FLUSSO_BLESS=1`), and each rule's phrase must appear in the manual. The outcome is only `refused`,
not which check refused, so three refusals that another check backs up are pinned by their `ui`
`.stderr` files instead (see the test's module doc).

**The output passes a strict consumer's lints (issue #431).** Code spanned on the user's tokens
is linted as the user's code. The one allowance is `#[allow(clippy::assertions_on_constants)]` on a
fragment's `__flusso_check`, emitted only when it flattens a field (`fragment.rs`'s `embeddable`):
never allow a group or a lint that doesn't fire, since a consumer may `forbid` any lint and an
`allow` of a forbidden one is E0453. Every generated `pub` handle has a doc. Guard:
`sdk/query-derive/tests/consumer_lints.rs` (nextest group `boundary`) runs `cargo clippy` with a strict
consumer's lints denied (the workspace's, rustc's common extras, clippy's default + pedantic) over
every `ui_pass` case (their own code's lints allowed: unread fields, `unwrap()`, …) and
`tests/consumer/{public,private}.rs` (a documented library exporting each derived kind behind a glob
import and forbidding a lint from each clippy group, and a binary using private derived types,
nothing allowed), in `target/tests/flusso-consumer-lints/`, its own target dir (~30 s cold).

**Ordered enums (issue #87).** A keyword mapping with `Mapping.enum_order` set gets the
`Enum<S, Sub>` handle (`handles/string.rs`) instead of `Keyword`: same value ops (delegated;
`.keyword()` exposes the full keyword surface), but `.asc()`/`.desc()` sort on the prebaked
`{field}.sort` subfield — a plain, nesting-aware field sort, **no script** — so the enum
sorts by declared order. `handle_fn` branches the `Keyword` arm on `enum_order.is_some()`;
`check_type` is unchanged (still keyword-kind). A bare enum stays `Keyword`.

**Sorting a `map` by key, with language fallback (issue #58).** `Type::field().sort_key("it").or("en")`
reads as "sort by `it`, else `en`" and returns a `MapKeySort` (`handles/sort.rs`) that implements
`Sortable`, so it flows through the **normal** `SortBuilder::by(handle, dir)` (same
`Into<MaybeOrderBy>` optionality as any field sort) — single key is just `sort_key("it")` with no
`.or`. It renders a `_script` sort whose painless source walks the keys in order and sorts by the
first one a doc has — true fallback, not lexicographic tiers. String maps sort case- and
accent-insensitively on each key's `.keyword_lowercase` (`MapSortValueKind::Folded`, no script
lowercasing; so `TextMap::sort_key` exists only with subfields), a `KeywordMap<_, NoSubfields>` on
the bare key with `toLowerCase` (`Exact`); numeric/date maps on the bare key (epoch millis
for dates). Nesting-aware via the scope path, like a field sort. `missing_first`/`missing_last`/`missing(v)`
(on the produced `Sort`, or via an `OrderBy` through `by`) **redirect into the script's
`params.missing`** with a direction-correct sentinel (`Sort` carries a `script_kind` flag + a `dedup_id`
distinct from the render key, so several `_script` map sorts dedup by field path and coexist).
**A single key sorts like a plain field** (the `MapKey` marker is gone, #177): with typed keys a
text key with subfields sorts on its real `.keyword_lowercase`, a keyword/number/date key on its
doc-valued path, and a text key without subfields is not `Sortable` — the `NoSubfields` type-state
already forbids it, as for a plain field. Guarded by the `*_map_sort_key_*`/`map_sort_*` tests, the
`map_key_not_sortable` UI test (in the `ui_no_subfields` harness), and the `map_keys` live e2e in
`dev/query-e2e`.

The query surface is **builder-based** (issue #19): each leaf operator returns a small
per-query builder (`handles/string.rs`/`scalar.rs`/`geo.rs`/`nested.rs`) carrying that
query's options plus the universal `boost`/`name` (the `Common` carrier + `common_opts!`
macro in `handles/mod.rs`), implementing `AsQuery<S>` so it composes and renders the DSL
shorthand when no option is set; `and`/`or`/`not`/`to_value` are **provided methods on
`AsQuery`** (inherent `Query` methods shadow them, so existing behavior is unchanged — but
`.or()` on a *builder* needs `use flusso_query::AsQuery`). Compound/scoring queries live in
`handles/compound.rs` (`constant_score`/`dis_max`/`function_score`/`boosting`), standalone
ones in `handles/extra.rs` (`ids`/`query_string`/`simple_query_string`/`combined_fields`/
`script`/`script_score`/`distance_feature`/`rank_feature`/`more_like_this`); `Sort` is a
builder (`sort.rs`); search-level controls + the `Highlight` builder live on `Search`
(`search.rs`). The `uuid` feature makes `uuid::Uuid` a `keyword` value (no `#[flusso(skip)]`). `Box<str>` and `Cow<'_, str>` are
values wherever `String` is (`FlussoValue`/`FlussoValueMeta` impls beside `String`'s), `Arc<str>`/`Rc<str>`
behind the `rc` feature (serde's `rc`). A fragment checks a std type it knows by name (a primitive, a
generic std wrapper) through `OpaqueProbe`, with no walk into it; any other type without flusso metadata
needs the walk, so it can't stand even at a `custom` field (stable Rust has no const fn pointer or const
trait call to skip it).
Every scalar handle is typed by **kind**, not by one fixed Rust type: value ops take `impl
FlussoValue<kind::…>`. Numerics are **split per type** — `Number<kind::Byte|Short|Integer|Long|
Float|Double|Decimal, S>` — and `FlussoValue` is impl'd by **lossless widening**, so `eq(5)` works
on `long`/`double`/`decimal` but a float on an integer field (or `i64` on a `short`) is a compile
error. `decimal` vs `double` is carried by `Mapping.decimal` (0-core), since both map to OS
`double`. `Bool` is kind-based too (`kind::Bool`). `FlussoValue<K>` has a `serde::Serialize`
supertrait. A `#[derive(FlussoValue)]` **newtype inherits its inner type's kinds** (blanket
forward impl) — `struct Money(Decimal)` is a decimal value with no tag; an enum requires an
explicit `#[flusso(keyword|text)]`, no default (numeric/date tags don't exist). An enum may
add `exhaustive` (`#[flusso(keyword, exhaustive)]`, issue #100): a partial projection is
normally legal, but the marker makes every embedding demand the schema's **whole** declared
`variants:` set (rides `FlussoValueMeta::EXHAUSTIVE` as const data; an untagged newtype
forwards it; enum-only — on a newtype/`FlussoMap` it's a macro error, and at a field with no
declared variants it's a const error, so a schema edit can't silently disarm it).
An `indexed: false` field gets **no handle** (`emit_level` skips it) but still deserializes and is
shape-checked; a `subfields: false` field is stamped `NoSubfields` like a sink with
`auto_subfields` off (`ui/unindexed_has_no_handle.rs`, `ui/subfields_false_has_no_keyword.rs`, the
`stored` fixture index in `derive.rs`). A `#[flusso(scope = "…")]` that renames nothing is a compile
error (issue #244, `doc.rs`'s `misplaced_scope`, `fragment.rs`): it is allowed only on a root field
whose key names an indexed `nested` or `object` level (`has_namespace`, the same test `emit_level`
uses), a `skip` field included; leaf, `map`, `json`, unindexed, flattened and fragment fields are
rejected (`ui/scope_on_*.rs`, `ui/scope_in_fragment.rs`, `a_skipped_field_still_renames_its_level`). The same holds for the
other attributes (issue #251): `opaque` only where a custom type's check would run (`misplaced_attrs`,
shared by both derives, plus the root's mapping-aware `opaque_without_a_shape_check`; the placements
that do something are pinned by `ui_pass/opaque_placements.rs`), no `rename` on a `#[serde(flatten)]`
field, a `#[flusso(rename)]` only naming one of the field's `#[serde(alias)]`es (issue #262: the derive
reads serde's key itself, so any other is redundant or a key serde never reads; `doc::unseen_rename`), no
`scope_mod` on a root that generates no module, and a fragment reads every container
`#[flusso(…)]` (`ui/opaque_*.rs`, `ui/rename_on_flatten_field.rs`, `ui/rename_contradicts_serde.rs`,
`ui/rename_serde_does_not_see.rs`,
`ui/scope_mod_without_levels.rs`, `ui/fragment_location_in_second_attribute.rs`). A flattened
`serde_json::Value` or map is serde's catch-all and is checked on neither derive (both go through
`fragment::embedded_type`; `ui_pass/flattened_catch_all.rs`).
Issue #256 closed the rest: a `#[flusso(…)]` the derive never reads is an error (a `FlussoValue`
newtype's field or enum variant, a `FlussoMap` field, the field of a `#[serde(transparent)]`
fragment/root: `value::unread_attr`, `doc::newtype_field`; a transparent struct is read as the one
field serde reads, `serde_attr::passed_over_by_transparent` mirroring serde's rule, tuple or named,
issue #262); every key is given once
(`lib.rs`'s `once`; `keyword` beside `text` is a conflict); on a root `keyword`/`text` field
`opaque` on a type with no variants to check is a const error through `flusso_query::OpaqueProbe`
(inherent consts exist only with `FlussoValueMeta`; its `OpaqueWithoutMeta` fallback lets a
hand-written `FlussoValue` keep `opaque` on a root). Serde attributes are read in one place,
`serde_attr.rs`, which steps over every item it doesn't read (`bound = ""` before `rename_all`).
Built-in leaf types are matched by **name** (a macro can't resolve paths, and path matching would
reject re-exports like `sqlx::types::Uuid`), except where no built-in could sit: a flattened field
and a root `object`/`nested` field take a `Date`/`Uuid`/… as the user's own type
(`fragment::checked_type`'s `structured`), but a flattened `GeoPoint` stays flusso's (unchecked).
A field's key is its `#[serde(rename)]`, plain or the `deserialize` name. A raw-identifier field
(`r#type`) reads the unraw key; a schema key that is a keyword in any edition gets a
raw-identifier handle (`doc::KEYWORDS`, `doc::generated_ident`; `reserved` fixture,
`ui_pass/raw_identifiers.rs`), and one no identifier spells (`_`) is an error
(`ui/unnamable_schema_key.rs`), as are two keys giving one handle on a level or one scope type in the
module (`doc::claim_handle`, `Namespaces::claim_scope`; `colliding` fixture, issue #262). A map type
at an `object` with fields is rejected on both derives; a map of `serde_json::Value` fits a `json`
field on both (`check::has_fields`/`is_json`, `ui/map_at_structured_object.rs`,
`ui_pass/fragment_json_maps.rs`).
`Text`/`Keyword` expose `.keyword()`/`.keyword_lowercase()`/`.text()` subfield accessors
(runtime methods, not derive codegen — keeps the field method returning the shared handle
type for `multi_match`/composition). Issue #19 acceptance test: `sdk/query-derive/tests/
derive.rs::acceptance_realistic_projection_needs_no_escape_hatch`.

**Sorting + nesting-aware path metadata (issue #49).** `FlussoScope` carries only
`const PATH: &[Segment]` (the container chain from the index root, in `sdk/query/src/path.rs`);
the index identity + `query`/`get` live on the root-only `FlussoRoot: FlussoScope` supertrait,
so a fragment physically can't `.query()`. Since #98 the derive emits `FlussoScope` for the root
and for **each generated nested namespace** (a fragment gets neither — it has no location), and
`FlussoRoot` only for the root; the `Root` scope marker stays (the shared root/flattened-object
scope, so combined search and object handles keep composing) and impls `FlussoScope` with
`PATH = &[]`. Sorting goes through a `Sortable` trait
(`asc`/`desc`, impl'd for `Keyword`/`Text`/`Number`/`Date`/`Bool`, **not** `Geo`/`Object`/map) whose
sorts are nesting-aware: `Sort::field::<S>` reads `nested_boundaries(S::PATH)` and renders the
recursive `nested:{path, nested:{…}}` chain (mode defaulted from direction), so a bare
`flusso_user_query::Orders::placed_at().desc()` is correct at top level; `NestedProjection` (inner_hits) strips that
wrapper. `SortBuilder` (`by`/`near`/`score`/`score_if`/`raw`/`tiebreak`/`or_default`/`build`,
deduping by key; tiebreaks always last, and `or_default` applies when only tiebreaks were added) collapses request→`sort` mapping; `OrderBy`/`MaybeOrderBy` carry a direction +
optionality (a request's `Option<dir>` self-skips). `Search`/`MultiSearch`/`NestedProjection` take
plural `.sorts(..)`.

**Index prefix (issue #24).** A deployment-wide `prefix` (top-level `Config` field;
`--index-prefix`/`FLUSSO_INDEX_PREFIX` override it, flag > env > config) is prepended to
**every** name the OpenSearch sink owns — the hash alias `{prefix}{logical}_{hash}`, its
generations, the `{prefix}{logical}` convenience alias, and the `{prefix}flusso_meta` index —
so several deployments (dev/staging/nightly) can share one cluster. Write side: resolved +
validated in `commands/run.rs` (`kernel::validate_index_prefix`), threaded via
`backends.rs` into `OpensearchSink::with_index_prefix`; the sink prefixes at the single
chokepoint (`hash_alias`/`convenience_alias`/`meta_index` helpers in `lib.rs`). Read side is
**runtime, not baked**: the derive still emits the unprefixed `INDEX`/`SCHEMA_HASH`, and
`flusso-query`'s `Client::index_prefix` prepends the prefix to each request path (and strips
it from `_index` in combined-search decode), so one compiled consumer serves every env. The
generation naming functions (`generations.rs`) are prefix-agnostic — they operate on whatever
hash-alias string they're handed.

Combined-search decode (`sdk/query/src/multi.rs`, `decode_response`) also **normalizes the
generation suffix**: a hit's `_index` is the concrete `{logical}_{hash}_{n}` behind the hash
alias (OpenSearch reports the backing index, never the alias the query used), so the `_{n}` is
collapsed back to a union variant's `{logical}_{hash}` before dispatch — anchored on the
union's known targets, not a blind trailing-`_{digits}` trim, because the eight-hex hash can
itself be all digits. Without this, every hit from a real deployment missed dispatch (issue
#67). Single-index search and `_msearch` don't dispatch by `_index`, so they were unaffected.
Guarded by the `multi_decode_*` unit tests and the `combined_search` live e2e (`dev/query-e2e/tests/`
— an unpublished crate, so the published `flusso-query` carries no flusso lib deps and the query
release train can't be dragged into a release by a libs bump).

**Page cursors (issue #156, ADR 0008).** Offset paging is unchanged; `Search::cursor(Option<PageCursor>)`
/ `MultiSearch::cursor(..)` return a typestate (`CursorSearch`/`MultiCursorSearch`) over `search_after`
(`sdk/query/src/cursor.rs`). **Live by default** (no server state, never expires);
`.point_in_time()` opts into a **pinned walk** over an OpenSearch PIT (OpenSearch only, ES is #157),
and the token — not the builder — decides the mode on resume. Gotchas: OpenSearch has no
`_shard_doc`, so the sort is made total with `_id` (union: `_index`, `_id`) and an unsorted walk leads
with `_score`; a live union resume rewrites each `_index` sort value to the generation its hash alias
serves now (`GET {path}/_alias`), or a reindex mid-walk repeats every tie; a PIT search POSTs to bare
`/_search` and continues with the *returned* `pit_id`; the token's fingerprint is a hand-rolled
FNV-1a over the body (minus delivery keys) and the *prefixed* path, pinned by
`the_fingerprint_is_pinned`; a gone PIT is `CursorExpired`, matched on the exception type, not the 404.
`Walk<I>` (`sdk/query/src/walk.rs`, issue #158) streams a whole walk (`pages`/`hits`/`id_stream`
consume the cursor search): a hand-written `futures_core::Stream` over a boxed page fetch, fetching the
next page once the current one is consumed; its `Drop` closes a still-pinned point-in-time by **spawning** on
`tokio::runtime::Handle::try_current()` (`Drop` can't await), while `into_cursor` keeps it open.
Guarded by `tests::cursor`, `tests::walk`, and the `cursor_paging` live e2e (helpers shared in
`tests/common/`).

**Fenced reads (issue #136, ADR 0009).** Reads still go straight to OpenSearch; the one thing the
client asks flusso is to wait. `Client::flusso(url)` sets the daemon's public address
(`fence_sink`, `fence_timeout` tune it) and `Client::after(position)` returns a **clone** carrying
the position: the hook is in the transport (`Client::fence_before` in `sdk/query/src/fence.rs`,
called by `get_one` → applied, and by `search_at`/`count_at`/`open_pit`/`search_pit`/`msearch_raw`
→ searchable), so every terminal is covered with no builder change, and a fenced client waits once
per level (an `AtomicU8` its clones share; only a fence that passed marks it). A new read path must
call `fence_before`. A fence never falls back to a stale read. It **rides out a restart** (issue
#377): `fence_timeout` (default 20 s) is one deadline across attempts and the fence returns by it.
`fence::run` is the loop, separate from the HTTP `ask`, so its tests run on paused time. Each request
asks `/wait` for the time left less a margin (`timeout_ms` rounded up, never 0) and may take at most
the time left, connect included. Unavailable (`503`/`502`/`504`/`429`, transport failure) pauses
the larger of the backoff (100 ms doubling to 2 s) and `Retry-After`, plus up to half again of
jitter (one past the deadline fails at once); a `408` with time left is asked again at once only if
flusso held it about as long as asked, else paced the same. The status decides before the body is
read. `400`/`404` are `FenceRefused`; a refused certificate (typed `rustls::Error` check, as the
sink's), a redirect error and a missing `.flusso(url)` are `FenceMisconfigured`, both at once. Out
of time, the last answer decides: `FenceTimeout` or `FenceUnavailable { cause: UnavailableCause, reason }`.
Nothing is spawned, so dropping the read stops it. Guards: `tests::fence` (stub daemon, incl. TLS),
`tests::fence_pacing` (paused time: pacing, deadline, jitter spread over 500 clients), and
`apps/cli`'s `fence_restart` e2e (the real binary stopped and restarted on one address, both
levels; `flusso-query` is a path-only dev-dependency there).
`position::MARKER_FLUSH_SQL` (Postgres 17+, `flush => true`) / `MARKER_SQL` emit the marker and return
its LSN; `CURRENT_SQL` (`pg_current_wal_lsn()`) stays valid but waits for a keepalive on a quiet
database. The `diesel`/`diesel-async` features add `position::{diesel,diesel_async}::current`
(backend types only, no driver): `server_version_num` read once per process, the marker, and on its
failure `pg_current_wal_lsn()` for the rest of the process (both failing returns the marker's error). Guarded by
`tests::fence` (a local TCP stub standing in for both servers).

**A response reads serde_json's private keys with `U+FDD0` in front (issue #601).** A consumer's build may
turn on serde_json's `raw_value` or `arbitrary_precision`, whose `Value` claims an object whose first key is
`$serde_json::private::{RawValue,Number}`, failing the page. So `json.rs` marks every key starting with
`$serde_json::private::` in the text before anything parses it, in every build, and nothing takes the mark
off; a stored mark gets another, and text with no such key is parsed as it arrived. Read JSON from outside
only through `json::read` (a response) or `json::from_slice`, never `response.json()` (a fence's
reply, which holds no `Value`, aside). Guards:
`json::tests`, `tests/private_keys.rs` (also run it with `--features serde_json/arbitrary_precision`).

**Read-time fields (issue #381, ADR 0011).** A root names a context type
(`#[flusso(index = …, context = Viewing)]`; `FlussoRoot::Context`, `()` for a plain root) and declares
`#[flusso(rules = f)]` / `#[flusso(computed = f)]` fields, decided when a document is read
(`sdk/query/src/rules/`). A rule field is ordered `Condition → outcome` arms (`Rules<T>`); the one
list is decided twice and the two must agree: in Rust on `_source` for the value (`Plan::value`), and
as plain queries for the filter, sort and counts (`RuleField<T>`; `Plan::select`), never a script.
Invariants to keep when editing:
- **A test exists only if Rust decides it as the index does.** Conditions are built from rule handles
  (`RuleKeyword`/`RuleBool`/`RuleNumber<K>`/`RuleDate`), which the derive emits behind `Root::doc()`
  (`read_time.rs`'s `rule_handles`) for keyword, boolean, whole-number, `double`, `decimal` and date leaves
  and the plain objects holding them, and only when the mapping has no option outside
  `RULE_SAFE_OPTIONS`. A new handle or test needs both halves (`Test::render` and `Test::holds` in
  `condition.rs`) and a case in the live fuzz. A document value of another type than its field is
  read as the index coerced it (`condition.rs`'s `scalar`: a fraction in a whole-number field
  dropped towards zero, a number or boolean spelled as text, `""` as `false`).
- **Rust decides the form that is sent.** `positive` pushes negations down and flips a negated range
  on a field the schema declares always present (`Presence::TOTAL`); `Plan` stores each arm as sent
  (`when`, `unless`) and `Plan::value` refuses a document no filter would select (`UNDECIDED`).
  "No value" is one thing on both sides: a fixed `null` and a missing stored field are selected
  together by `eq(None)` and fail every ordered comparison (`RuleField::one_of` / `compares`).
- **The value order** (sort, counts, and ordered comparison through a stored keyword) is
  `Rules::order`, else the replaced enum's `variants:` followed by the other fixed values the rules
  name (`RuleField::ordered`): a stored enum rarely declares what only the rules yield.
- **Dates compare at the millisecond** (`date.rs`): a timestamp to the second is one instant, a bare
  date its whole day, with `gt`/`lte` measured from the end of the stretch. The plain `Date` handle
  still lets OpenSearch read the whole second (issue #382).
- **The handle's type carries presence** (`Required`/`Optional`/`Array`), which decides what an arm
  may yield it as (`IntoOutcome`: `T`, `Option<T>`, `Vec<T>`; `assume_present()` is the opt-out).
- **A rule sort is the score**: `Sort::ranked` carries `function_score` functions, `Search::ranked`
  wraps the finished query (outside a `filter_nested` projection) and packs adjacent rule sorts;
  `Sort::to_value` of a rule sort is the invalid stand-in, so a combined search or a nested
  projection refuses it.
- **What survives compilation is refused before sending.** A rule that cannot be evaluated renders as
  the `flusso_invalid_rule` stand-in clause; `rules::refuse_invalid` stops it in `search_at`,
  `count_at`, `search_pit` and `msearch` (`append_lines`) as `Error::ReadTimeField`. A new transport
  that sends a query body must call it. A rule list that cannot be built fails every terminal of
  its root before anything is sent (`Search::runnable`, `Computation::check`).
- **Every read path computes.** `Computation` (rules first, all from the stored document; computed
  fields after, in declaration order) is applied in `Search::send`, `CursorSearch::send_from`,
  `msearch::decode_slot` and `Client::get_one_with`, before the document decodes. A new read path
  must apply it. A combined search cannot, so its derive requires `CombinedSearchVariant`
  (`Context = ()`; issue #383).
- The derive names the handle of a stored root field `stored_<name>()` when the root itself takes
  the plain name: a read-time field replaces it, or (on a root with a context) the key generates
  `doc`/`query`/`get` (`ReadTimeNames`).
Guards: `rules::tests` (incl. `pushing_negations_down_never_changes_what_a_condition_decides`, and
`reading`: every read path over a local stub server, computed, and refused with nothing sent),
`rules::date::tests`, the derive's `tests/read_time.rs` (`every_readable_kind_has_a_rule_handle`
over the `boundary` fixture) and the `rule_*` / `read_time_*` / `context_root_*` UI cases
(`rule_handle_missing_for_a_kind`: every kind with no handle), and the `read_time` live e2e
(values, filters, sorts, walks and counts against a plain-Rust oracle; random conditions decided by
the index and by Rust, over coerced values too: `store_loose_values`).

## Keeping this file current

This file is a living index — keep it accurate as part of normal work, no separate ask
needed. When a change makes something here wrong or missing, update it in the **same**
change: a crate added/moved/renamed (fix the layering + "Where things live" table), a
command or test workflow that changes, a new engine invariant or guard test, a lint policy
change, or a config/schema format change. Don't let it drift; don't pad it with detail that
belongs in the linked docs.

## Keeping the designer current (every feature aligns it)

The visual designer (`apps/design`) is part of the product surface, not an optional extra:
a feature isn't done until the designer can author it **and** its UI is fully translated.
When a change adds or alters something a user authors — a `*.schema.yml`/`flusso.toml` key,
a field type tag/sibling, an enum token, a source/sink capability — align the designer in the
**same** change: model/codegen/preview (`apps/design/`), the canvas/inspector controls
(`apps/design/frontend/`), and the introspection/source-steer if the source informs it. The one
exception is an **adapter option**: the designer's source/stream/sink forms render from the
adapters' `#[derive(AdapterConfig)]` descriptions (`AdapterForm.tsx`; per-index sink options from
`index_schema`, in each index row's drawer), so a new option or a new adapter needs no designer
edit beyond `just schema-gen`.
And any user-facing string goes through `t("ns.key")` with the key added to **every** locale
catalog in `apps/design/frontend/src/locales/` (English `en.ts` is the base; translate the rest).
`packages/ui` holds no strings; a shared atom that needs one takes it from the app.
Two CI guards in the `designer-frontend` job enforce this and will fail the build otherwise: the
**i18n check** (`npm run check:i18n`, key parity across locales) and the **dist-drift** guard
(committed `apps/design/dist/` must match a fresh build — so rebuild + commit the SPA). Locally:
`just design-i18n`, then rebuild the SPA (`npm run build` at the repo root). The `/implement` flow has an explicit step for this.

## Where things live (jump here first)

| To work on… | Go to |
| --- | --- |
| The sync loops / batching / ack ordering | `libs/2-engine/src/` — `ingest.rs` (`IngestEngine`: the builder's loop; `ingest/reader.rs` the reader: read, resolve, mark, the lead; `ingest/together.rs` the reader, the dispatcher and the builders polled as one task; `ingest/dispatcher.rs` requests forwarded, confirmation, the tick, the end and the stop; `ingest/builder.rs` the builder's loop, request coalescing and its restart in place (slice 8); `ingest/restart.rs` whose failure restarts one builder alone, and its waits; `ingest/live.rs` the queued runs formed into batches, `ingest/builds.rs` admission and the grant-ordered slots, `ingest/gate.rs` the build permits (live first, every fourth contested grant to backfill), `ingest/commit.rs` granting and publishing, `ingest/snapshot.rs` request coalescing and the key walk, `ingest/confirm.rs` confirming `Progress::landed`; `progress.rs` the per-lane `Progress`; `budget.rs` the memory budget: `Budget`, `Reservation`/`Charge`, the heap walk), `sink_engine.rs` (`SinkEngine`: `stage`, reindex staging) with `sink_engine/writes.rs` (the run: window, admission, live-first selection, barriers, concurrent writes, failure policies) and `sink_engine/fences.rs` (applied/searchable in item-key order), `sink_engine/flights.rs` (the writes in flight, polled when woken), `sink_engine/easing.rs` (the backfill writes in use while the destination answers busy), `backfill_writes.rs` (`BackfillWrites`, `BackfillBulk`: the backfill writes and write size in force), `sink_engine/walked.rs` (the landed prefix of a backfill walk, recorded for resume), `policy.rs` (`BatchPolicy`/`FailurePolicies`), `tests.rs` (drives both engines over a real `ChannelStream`) |
| Pipeline observability trait (`Observer`, `BuildStats`/`CommitStats`, `EngineId`, `FanOut`) | `libs/2-engine/src/observer.rs` |
| Per-index ingest state an operator reads (slice 7: exemption, holds, walk, working) | engine `libs/2-engine/src/index_states.rs` (`IndexStates`); daemon `status.rs` (`ingest.indexes.<name>`, `index_ingest`), `stall.rs` (`backlog`); CLI `http/mod.rs` (`/indexes/{name}/status`), `telemetry/metrics.rs` (`register_index_gauges`), `telemetry/observer.rs` (`flusso.reader.waits`); alert `FlussoIndexBacklog` in `dev/prometheus/rules/` and `deploy/helm/flusso/templates/prometheusrule.yaml` |
| Script fields (Rhai): compile, run, strip input-only fields, the `DocumentBuilder` decorator, the sandbox, value conversion, typed dates | `libs/2-script/src/` — `scripts.rs` (`Scripts`: plan + apply), `builder.rs` (`ScriptedBuilder`), `sandbox.rs`, `value.rs`, `dates.rs` + `dates/library.rs` (the date types + their Rhai registration), `view.rs` (a `map` of dates typed for scripts), `input.rs` (JSON typed by the schema); `benches/scripted.rs`; CLI `commands/script.rs` (`flusso script run`), `telemetry/script_log.rs` |
| Daemon (domain): supervisor, `DaemonControl`, per-sink `Status`, `StatusObserver`, lag poll, the fence | `libs/3-daemon/src/` — `lib.rs` (`Daemon`/`RunningDaemon`/`DaemonOptions`), `supervise.rs` (stage → spawn → restart with backoff; `DaemonControl::reindex`, `detached` for a transport's tests), `backends.rs` (`Backends` trait + `SourceParts`/`SinkParts` seam), `observer.rs`, `status.rs` (incl. `ingest.indexes.<name>`, slice 7), `lag.rs`, `stall.rs` (stall age, WAL behind, `pinned_by`, an index's backlog age), `fence.rs` (`Fence`/`FenceRequest`/`FenceOutcome`/`FenceObserver`) |
| Silent connections and slow source queries (issue #376) | `libs/2-adapters/source-postgres/src/source_health.rs` (`SourceHealth`: heartbeat, running queries, `ConnectionHolder`, `close`), `sql/` (the tokio-postgres layer, every SQL connection of the source: `pool.rs` lend/return tests and the cut, `connection.rs`, `socket.rs` keepalive, `tls.rs`, `statements.rs`, `url.rs`, `error.rs`; live tests in `sql/tests/live.rs`), `cdc/attentive.rs` (silence on the stream), `cdc/capture.rs` (`open_client`); `libs/3-daemon/src/status.rs` (`slow_query`); CLI `telemetry/metrics.rs` (`register_slow_query_gauge`); e2e `apps/cli/tests/silent_source.rs` |
| Read-after-visible (issue #343): holding a change until its transaction is visible, the stall warning, the synchronous-standby refusal | `libs/2-adapters/source-postgres/src/cdc/stream.rs` (the hold in `pending`, the snapshot read on its own task), `cdc/visibility.rs` (`Snapshot`, `widen`, `poll_delay`, `refuse_standby`, `standby_listing`, `PgVisibility`), `cdc/capture.rs` (`check_server`, `with_read_ahead`, `readable_wait`); `libs/3-daemon/src/status.rs` (`with_source`); CLI `telemetry/metrics.rs` (`register_visibility_wait_gauge`); e2e `libs/2-engine/tests/visibility.rs`; scenario `dev/bench/src/standby.rs` (`sync-standby`) |
| Read-your-writes (fences), end to end | source: `libs/1-ports/source/src/cdc/capture.rs` (`SourcePosition`, `reached`, `on_advance`), `libs/2-adapters/source-postgres/src/cdc/ack.rs` (`Positions`: stamps + horizon, no map) and `stream.rs` (who moves the horizon); sink: `libs/1-ports/sink/src/sink.rs` (`Visibility`), `libs/2-adapters/sink-opensearch/src/sink_impl.rs` (`settle_visibility`); engine: `libs/2-engine/src/progress.rs` (`Progress`: what each lane landed), `sink_engine/writes.rs` (`write_returned` reports to it), `sink_engine/fences.rs` (the searchable queue); daemon: `libs/3-daemon/src/fence.rs`; CLI: `apps/cli/src/http/mod.rs` (`wait`); client: `sdk/query/src/fence.rs`, `position.rs`; e2e: `libs/3-daemon/tests/fence.rs` |
| Adapter registry (the one place that names adapters): `type` → config struct, `validate`, descriptions | `libs/3-adapters/src/lib.rs` (`flusso-adapters`); the CLI's flag overrides: `apps/cli/src/overrides.rs`; two sinks on one cluster: `apps/cli/src/clusters.rs` |
| Adapter assembly (build the running source/sinks): the `Backends` impl | `apps/cli/src/backends.rs` (`FlussoBackends` — Postgres source + OpenSearch/stdout sinks) |
| Transport + telemetry (binary): exporters, metrics recording, HTTP surfaces, auth, signals | `apps/cli/src/` — `telemetry/mod.rs` (traces), `telemetry/metrics.rs` (meter provider + `in_flight` gauge), `telemetry/observer.rs` (`OtelObserver`), `http/mod.rs` (public + private routers + `serve`), `http/auth.rs` (Basic auth), `commands/run.rs` (orchestration + signals) |
| Config loading + the assembled `Config`/`Index` with `PortEntry` ports (layer 1) | `libs/1-config/src/` — `lib.rs` (`load`), `loader.rs`, `compiled.rs` (`flusso.lock`), `deployment/` (the `Config` family + `From<ConfigToml>` conversion + `resolve_mappings`) |
| Kernel vocabulary (the shared types — layer 0) | `libs/0-kernel/src/` — `config/` (`IndexSchema`, `FailurePolicy`, `Secret`, …), `common/` (newtypes), `GenericValue`, `envelope.rs` (`Envelope`/`Op`/`Position` — the stream message), `options.rs` (`Options`/`OptionValue`), `port_entry.rs`, `adapter.rs` (`AdapterConfig`/`AdapterDescription`/`Port`/`override_var`); the derive in `libs/0-kernel/derive/` |
| Adapter config types (one per adapter, `#[derive(AdapterConfig)]`) | `libs/2-adapters/source-postgres/src/config.rs` (`PostgresConfig`, `Connection`, `SslMode`, `Tls`), `stream-channel/src/config.rs`, `sink-opensearch/src/config.rs` (+ `TextAnalysis`, the per-index `OpensearchIndexConfig`; `settings.rs` holds `IndexSettings`: normalization, owned-key rejection, layering), `sink-stdout/src/config.rs` |
| `flusso.toml` parsing (entities only; conversion is beside `Config`) | `libs/1-config/src/toml/` (`entities/`) |
| `*.schema.yml` parsing / field syntax | `libs/1-config/src/yaml/entities/field.rs`, `conversion.rs` |
| Postgres WAL capture / backfill / doc building / publication management | `libs/2-adapters/source-postgres/src/` — `cdc/` (incl. `publication.rs`, `replica_identity.rs`), `document/` (`resolve.rs`: reverse resolution + the first-hop pre-image union; `keys.rs`: a backfill's key pages) |
| Source trait abstractions (`ChangeCapture` + `Continuity`, `ChangeEvent` + `RowImage` pre-image, `DocumentBuilder`, `SourceSpec` + `all_tables`/`pre_image_columns`/`pre_images`, `validate_indexes`, `CaptureProvisioning`/`CoverageReport`/`PreImageReport`, `SchemaIntrospection`/`RelationalCatalog`) | `libs/1-ports/source/src/` (`provisioning.rs` for coverage; `introspection.rs` for catalog enumeration + `junction_candidates`) |
| Dashboard server (pass-through proxy from the dashboard page to several flussos' HTTP surfaces, issue #580) | `apps/dashboard/` (`flusso-dashboard`, binary, `publish = false`) — `src/config.rs` (the TOML file: `listen`, `assets`, `[[instance]]` `name`/`public_url`/`private_url`; `FLUSSO_DASHBOARD_*` overrides via `cli.rs`; or no file and one instance from `FLUSSO_DASHBOARD_PUBLIC_URL`/`_PRIVATE_URL`/`_NAME`, `GivenInstance`, refused beside a file, issue #592), `src/proxy.rs` (the six `/api` routes, the allow-list, `Authorization` passed through untouched on private routes, `WWW-Authenticate` never forwarded, 2 s / 35 s timeouts → `502`, unknown instance → `404`, static `assets` with `index.html` fallback), `src/cli.rs` (flags, logging, SIGINT/SIGTERM); `GET /healthz` for probes; `ca_file` (PEM, beside the Mozilla roots, read when the router is built so a bad file fails the start); tests against a stub flusso in `tests/proxy.rs`, `ca_file` against an `https://` stub signed by a throwaway CA in `tests/tls.rs` (`tests/fixtures/tls/`), the binary's start per variable in `tests/start.rs` |
| Visual schema designer (web app: introspect → edit → preview → write files) | `apps/design/` (`flusso-design`) — `server.rs` (axum + JSON API: project/catalog/test-connection/**parse**/**expression**/**value**/preview/validate/**sample**/diff/save; `value.rs` reads a typed inspector value as its saved file will in its slot (`constant`/`default`/`option`; a `default` takes only a scalar), refusing a number it cannot hold exactly or nesting past `MAX_DEPTH` (32, so preview/diff/save stay under serde_json's 128 levels), and returns the file's spelling for the *Saved as* note; the frontend's `model/exact.ts` keeps integers past 2^53 exact in every parse/clone, and `model/pending.ts` holds values still being read, one per target, flushed before Save/Code/undo (Save waits a bounded time and refuses, naming the field, on a read that failed or got no answer) and dropped on Reset; a reply is applied through the setter of the render it was typed in, which addresses the field by `uid` (`edit.updateField`), and the inspector is keyed by that uid), `codegen.rs` (model → canonical `*.schema.yml`/`flusso.toml`: a new file's form), `api.rs`'s `plan` (every save check, before any write: which on-disk index each saved index is comes from `SaveRequest.identity`, else by name, never from the request's word; a file the review leaves out is not checked; after any save every index of the on-disk `flusso.toml` has a file of its own with its own schema), the **stale-page check** (issue #280: `load_project` returns `Project.digests`, SHA-256 per project-relative file the model came from (`../x` outside the folder), `null` = absent; the page sends them as `SaveRequest.digests` — **required**, and `SaveRequest` denies unknown fields: `read_save_request` answers a page of another designer version with a 400 `BadRequest { reload }` — and merges `SaveResponse.digests` after its own save; `flusso.toml` is compared **first** (`stale_file`), before `plan` reads the disk: the review is that entry alone (`stale_config`), the save a `Stale` 409; then `plan` marks `OpDiff.stale` per file (a file the page never loaded counts as expected absent) and `save_with` refuses, under the lock, an applied entry that is marked; the expected digests go into `commit` as `Expect::Holds` (`Write.expect`/`Remove.expect`): `Journal::plan` takes them as the journal's `before`, and `run` re-checks each file (`Disk::holds`, not a counted step; `Disk::editing_at_check` is the test hook) right before the rename that replaces or removes it, so a lock-free writer meanwhile stops the commit with `Changed`, `undo_reached` undoes the renames done (keeping any file written since, `Disk::with_edit` is the test hook), and the API answers the same 409 naming every changed file — only a write between that check and the rename can still be lost; "overwrite anyway" sends the review's `StaleFile.on_disk`; completed recoveries are kept per process (`COMPLETED`) and reported on a diff/save whose digests show the page hasn't seen them (`unseen_recoveries`, compared before the save writes), and the page shows each `RecoveredSave.id` once; "overwrite anyway" recomputes the review with the override (`api.diff`'s `overwrite`), so Write shows every file it writes; guards: `tests/api.rs`'s `a_page_cannot_save_over_a_file_another_page_saved` and siblings, `a_config_another_page_restructured_is_the_refusal_not_a_failed_check`, `a_request_from_another_designer_version_is_told_to_reload`, `api::tests`' `a_file_written_*` and `an_editor_writing_during_a_save_gets_a_save_or_the_refusal`, and `commit::tests`' `an_editor_write_after_any_step_is_kept_and_nothing_is_left`), `commit/` (the all-or-nothing commit, kill- and power-loss-safe, issue #274; invariant in `mod.rs`'s doc: the project is, or after recovery becomes, exactly before or after a save: under `lock.rs`'s advisory lock (`.flusso-save.lock`, std `File::try_lock`, held for the whole commit and every recovery; never followed: a link or non-file there is `LockError::NotAFile`), `journal.rs` writes `.flusso-save.journal` (format 2 JSON: every destination and removal **relative to the config's folder**, with SHA-256 of each file before and after; temp/backup names are derived from the path, a token and the position, never stored). Order: a **record** in the user's state folder (`state.rs`: `<token>.json` = journal bytes' digest + canonical config folder + `committed`, under `$XDG_STATE_HOME/flusso/design-saves/` via `etcetera`, 0700/0600, `create_new` through a hard-linked temp, never followed, non-blocking reads, a folder or record open to others or another owner's is not used; `State::for_saving` falls back to an unrecorded save, logged once; pruned at start past 180 days, or with its folder missing once past 7 days (`GONE_AGE`); a temp a killed private write left goes once its pid is dead (an hour where that can't be checked); a unit test sees only its thread's `state::use_test_dir`, the integration tests call `api::use_state_dir`), then the journal, flushed temp files, hard-link backups, renames with `flusso.toml` last, the **commit point = marking the record committed** (one rename, then the state folder flushed), rename to `.flusso-save.done`, cleanup, record removed last; journal/staging/temps are written and read with `O_NOFOLLOW` (`disk.rs`'s `no_follow`). **A journal is acted on only when a record of this folder names its exact bytes**, so once, in its own folder: `recover.rs` decides roll back vs finish from the record, never the file name; a file holding a **third text** (neither its before- nor after-text, or deleted) is another program's write and is kept, never blocks (`recover::Kept`, `RecoveredSave.kept`): `finish` cleans up around it, a rollback restores the rest (`Backups::Keep` in recovery keeps and names its before-text backup, `Backups::Drop` in the save's own undo drops it, a backup holding the kept bytes always goes), so the result is before or after plus that write, never a mix; only an unreadable file, a missing backup or a failed step blocks; `Journal::steps` then accepts only what a save writes (plain names, leading `..` for a `plan`-accepted outside file, no save-file name, no link, config only as the last write, removals inside, `dirs` ancestors of a destination, ≤ `MAX_ENTRIES` paths of ≤ `fspath::MAX_PATH` bytes); anything else (no record, another folder's, no state folder, too large, malformed, not a save, `.journal` + `.done` both) is never acted on: `recover.rs` blocks with a read-only `Report` that looks only inside the config folder (`Inside`; an outside path is text, `Holds::Outside`) and gives `Report::route` back/forward as literal `HandStep`s (each file's `Fix`, every implied temp/backup on disk whatever it holds, created folders if empty, the journal last) plus "delete only the journal"; a blocked *recorded* save carries its `Direction`, per `Problem` a `fix` from a copy verified by digest at report time (never a backup while finishing: the after-text is nowhere else) and, when every problem is a missing backup, `keep` steps; `commit::tests` follow every such step literally and assert the promised state. Every recovery action is digest-gated (an empty temp is deleted only while rolling back and its file unreplaced; a `dirs` folder only when empty); `fspath::on_disk` (shared with `plan`, which caps request paths at `MAX_PATH`) bisects for the deepest existing ancestor, so resolution is O(log n) canonicalizations; the backups are deleted only once the commit mark is flushed; `api.rs`'s `recover_project` runs it at `flusso-design` start, on `/api/project` (handlers run it under `spawn_blocking`), and before a diff/save that finds a journal: a rollback lets the diff/save go on with the notice, a completion is reported except the process's own save whose cleanup it left (`OWN_CLEANUP`), and the pages that loaded before it are caught by the digest check below; a blocked one is a 409 too (carrying `SaveRecovery`, with `BlockedSave.report`; the frontend's `components/Recovery.tsx` shows the notice or, when blocked, the files and the report instead of the project); stray `*.flusso-save.*` files with no journal are only reported; `disk.rs`'s `Disk` counts steps so `commit::tests` fails, or stops dead after, each one, for the commit and for recovery itself, and `a_process_aborted_mid_save_is_recovered` re-runs the test binary as a child that aborts mid-save), `keep/` (a save, `/api/diff` and the preview's YAML over an existing file: its text is patched only where the canonical renderings of its model and the saved model differ, so comments and untouched formatting stay — `yaml.rs` a line-based block scanner: the comment block directly above a key/item is its own, a blank-line-separated one is nobody's and stays put, a list's trailing comments are the list's; `toml_doc.rs` over `toml_edit`, the same rules for headers via markers in their prefixes; list items, `[[index]]` entries and sinks pair by identity — `pairing.rs`, from the uids/index ids/sink ids the client sends as `FileOp.identity`/`SaveRequest.identity`/`PreviewRequest.identity` (before = the model the base reads as, after = the saved model; a sink rename is applied to the TOML in place, `[index.sinks]` included, before the patch; an identity with an empty, repeated or unknown id is ignored), else by name, never by slot; a `|+` scalar owns the blank lines after it, so the patcher drops blank lines it would put after one (`KEPT_OPEN`); a comment dropped while its owner may still exist counts in `OpDiff.dropped`; the result is re-parsed and must equal the model, else the canonical form with `OpDiff.notice`; the Code-mode text is the save `base` — `FileOp.base`, the design store's `texts`, under undo with `doc`), `preview.rs` (mapping + document tree), `assets.rs` (embedded SPA); the `flusso-design` binary in `src/main.rs` + `cli.rs` (flags, logging, stop), `access.rs` (issue #602: the login, required on any address but loopback, and the refusal of a rebound `Host`, a foreign `Origin` or a cross-site `/api/*` call, one layer over every route but `/healthz`; every answer forbids framing), `folder.rs` (the config's folder: missing or unreadable stops the start, unwritable is warned about then and named by the save's error; a missing `flusso.toml` alone is an empty project the first save creates; tests through the real router in `server/tests.rs`, the binary's start in `tests/start.rs`; Vite's dev proxy keeps the browser's `Host`, `changeOrigin: false`); frontend under `apps/design/frontend/` (React Flow node-graph canvas — `model/` projects the `IndexSchema` tree ↔ nodes/edges + path-addressed edits (every field carries a client-only `uid` from `ids.ts`: a container's is its node id, which collapse state + drag positions key on, and inspector edits address a field by it; stripped from every request), plus `complete.ts` (incomplete-field checks) and `prune.ts` (drops incomplete pieces from the **live preview** payload only, so a mid-build blank name doesn't 400 the strict backend, and lists them; that copy is lossy, so Code mode seeds from the unpruned schema and refuses to open while anything would be pruned), `selection.ts` (the selection carries the selected field's uid; the store re-points its path after every doc change and clears it once the field is gone), `rowIds.ts` (option rows keyed by a row id, not their editable key), `components/` the canvas/nodes/inspector/catalog-browser), built to `apps/design/dist/`; property round-trip in `apps/design/tests/roundtrip.rs` (also: random edits saved into a hand-written, commented file keep every comment with the field it names). The **sample document** preview builds a real doc from one live row via `PgDocumentBuilder::sample_document` (postgres crate — keeps tokio-postgres/`RowKey` there; reuses the `build` path + `sink::to_json`) |
| Dashboard page (header bar + instance menu, status page, health, problems; issue #581) | `apps/dashboard/frontend/` (`flusso-dashboard-frontend`, builds to the uncommitted `apps/dashboard/dist/`) — `src/monitor.ts` (one poll loop per instance: 2 s selected, 10 s others, paused while the tab is hidden; `useInstance`, and `useLevel`/`useLevels`, which re-render only when a level changes), `src/model/` (pure, under `npm test`: `status.ts` the `/status` types, `health.ts` red/amber/green, `window.ts` the 15-minute ring + series break at a restart + `rate`, `lsn.ts`, `problems.ts`, `matrix.ts` the sinks × indexes matrix + each row's ingest tags/waiting/backfill/failures, `rows.ts` row order, folding, click-to-sort, the row `signature` and `sameRowView`, the one test a row re-renders by, `menu.ts` the row menu's sections, `instances.ts` what the header and the instance menu say of each instance, `ticks.ts` the chart axes' ticks), `src/components/` (`TopBar` the header bar above the scrolling `main`, `InstanceMenu` its slide-in switcher, `InstancePage`, `PageGrid` + `grid.ts`: the one 12/2/1-column page grid and its spans, and the centred `PAGE_COLUMN` the header and the page share, `HeaderStrip` a subgrid of it, `ProblemList`, `SinkCards`, `Matrix`, `RowMenu`: one menu for a row's right-click and `⋯`, `LineChart`), `src/route.ts` (`#/<instance>`), `src/locales/`; `apps/dashboard/dashboard.example.toml` + `just dashboard` |
| Shared web UI package (shadcn atoms, flusso palette + `@theme` tokens, theme switch, `cn`, `t()`) and the npm workspace | `packages/ui/` (`@flusso/ui`) — `src/components/` (atoms), `src/theme.css` (palette: scales, semantic tokens, `@theme` colours; `dark:` variant, app-wide basics), `src/theme.ts`, `src/cn.ts`, `src/i18n.tsx`, `scripts/check-i18n.mjs` (`checkI18n`, every app's translation check), `scripts/palette.mjs` (`@flusso/ui/palette`: reads and resolves a stylesheet's palette for the tests), `scripts/check-colours.mjs` (no colour by transparency), `components.json` (shadcn); root `package.json` (workspaces + the lint/format/build/`typecheck` scripts; `typecheck` runs each workspace against its own tsconfig), `package-lock.json`, `eslint.config.js`, `.prettierrc.json` |
| `Sink` trait (`write`, safe for concurrent calls; seeding; `reindex`), `WriteReport`, `SinkOptions`, JSON render | `libs/1-ports/sink/src/` |
| OpenSearch sink (bulk, mappings, seeding; alias-over-generations + reindex) | `libs/2-adapters/sink-opensearch/src/` — `lib.rs` (the `OpensearchSink` type + ctor), `sink_impl.rs` (the `Sink` impl), `loading.rs` (an unseeded generation's loading settings and the primary-term guard), `transport.rs` (HTTP plumbing + index CRUD), `generations.rs` (aliases, meta doc, generation naming), `mapping.rs` (index body/analysis), `bulk.rs` (wire format + chunking) |
| Stream port (`Stream`, lanes, `LaneItem`/`Request`, `Producer`/`Consumer`/`AckHandle`) / in-process channel adapter (ticketed in-flight ledger) | `libs/1-ports/stream/src/` (`items.rs`, `queue.rs`), `libs/2-adapters/stream-channel/src/lib.rs` |
| Editor schema + Reference table generation (`flusso schema config\|docs`, drift test) | `apps/cli/src/commands/schema_cmd.rs`; artifacts at `libs/1-config/config.schema.json`, `docs/src/reference/generated/` |
| Whether the editor schemas agree with the loader (corpus, mutations, taplo, published copies) | `dev/schema-check/` (shared engine), `apps/cli/src/commands/schema_cmd/suite.rs`, `libs/1-config/tests/index_schema.rs`, `.github/scripts/check-taplo.sh`, `.github/scripts/check-published-schemas.py`; manual: `docs/src/contribute/testing.md` ("The editor schemas") |
| CLI subcommands (`build`/`run`/`check`/`show`/`schema`/`indexes`/`reindex`/`reattach`) | `apps/cli/src/` — `main.rs` dispatches; `commands/` holds one module per command (`build.rs`, `run.rs` → composition root: installs telemetry, serves the HTTP surfaces, drives `Daemon::start`/`run`, owns signals; `check.rs` (the report: one `Report`, rendered human or JSON), `show.rs` (`show config`/`show mapping`), `schema_cmd.rs`, the `indexes`/`reindex`/`reattach` HTTP-client `admin.rs`, shared `print.rs`); `telemetry/` and `http/` hold the transport (`telemetry/schema_errors.rs`: the schema errors and capture gaps a start goes on with), `gaps.rs` the capture gaps `run` won't close, `lock.rs` which file a command reads and whether the lock is current, `backends.rs` the backend assembly |
| On-demand reindex (alias-over-generations, per sink, no restart) | sink: `libs/2-adapters/sink-opensearch/src/sink_impl.rs` (`reindex`/`ensure_index`/`mark_seeded`) + `generations.rs` (generation helpers); engine `SinkEngine::reindex` (staged between batches + a `Backfill` request); daemon `DaemonControl::reindex` (`supervise.rs`); CLI `http/mod.rs` (`POST /indexes/{name}/reindex?sink=`), `commands/admin.rs` (client, `--sink`). Deferred write-side zero-downtime follow-on: issue #6 |
| Query client (`flusso-query`) | `sdk/query/src/` (`cursor.rs`: page cursors; `walk.rs`: streaming a walk; `fence.rs`: fenced reads; `position.rs`: reading the source position; `rules/`: read-time fields — `condition.rs` the two-sided tests, `date.rs`, `handles.rs` the rule handles, `list.rs` `Rules`/`Plan`, `field.rs` `RuleField`, `computation.rs`) |
| `#[derive(FlussoRoot)]` / `#[derive(FlussoFragment)]` proc-macros | `sdk/query-derive/src/` — `lib.rs` (entry points + `Attrs`), `doc.rs` (field parsing/validation + the recursive handle tree + `embed_checks`), `read_time.rs` (what `context`/`rules`/`computed` generate, and which stored fields get a rule handle), `fragment.rs` (the location-free shape check), `spec.rs` (baking a level into `&[FieldSpec]`), `resolve.rs` (finding `flusso.toml`); the const-check vocabulary is `sdk/query/src/check.rs`. Plus the `flusso-query-derive` memory note |
| Runnable example (stack, seed, consumer) | `dev/` (`flusso.toml`, `postgres/init/`, `search-api/`) |
| The query manual's Rust examples (compiled) + the guard that pages include them | `dev/query-manual/` (`flusso.toml` + schemas: the manual's example store; `tests/manual/<page>.rs`; `tests/manual/pages.rs`) |
| The Postgres image tests and benches start (default tag, `FLUSSO_TEST_PG_TAG`, `Pinned` exceptions, `Container`, `standby`, `route`: a route that goes silent, `sql`: the setup client) + its guard | `dev/test-postgres/` (`flusso-test-postgres`, `publish = false`, path-only dev-dependency), `.github/scripts/check-postgres-image.py` + `test_check_postgres_image.py`, `docs/src/contribute/testing.md` ("Which Postgres") |
| Benchmarks: scenario harness, in-process + Docker benches, CI gate + history | `dev/bench/` (`flusso-bench`: `src/main.rs` phases, `scenario.rs` mixes, `scale.rs` presets, `startup.rs` time to `live`, `sizes.rs` when each index of a many-index backfill is seeded, `opensearch.rs` OpenSearch's own counters per phase, `trickle.rs` what a sparse live stream costs OpenSearch, `flusso.rs` child process, `scenarios/`), `libs/2-engine/benches/{engine,pipeline}.rs`, `libs/2-adapters/source-postgres/benches/{pgoutput,resolve,postgres,cases,review}.rs` + `tests/record_pgoutput.rs`, `libs/2-adapters/sink-opensearch/benches/{render,opensearch}.rs`, `.github/workflows/{bench,review-ab}.yml`, `.github/scripts/bench-*.{py,sh}`, `.github/scripts/review-ab*.{sh,py}` (`just review-ab`, `review-digest`, `review-plans`; the two review modes' harness is `benches/review.rs`, over `cases.rs`'s roots), `.github/workflows/review-latency.yml` + `.github/scripts/review-latency*.{sh,py}` (the round trip A/B; `dev/bench/src/delay.rs` the proxy), `docs/src/contribute/benchmarks.md`, ADR 0006 |
| Releasing: groups, version rules, the "Release a line" and "Cut a release line" buttons, publish on a group tag, the bump PR, nightly/candidates, "latest" | `release-groups.toml`, `.github/scripts/release_groups.py` (+ `release_history.py`, `check-release-trains.py`, `release-bump.py`, `workflow_text.py`, PyYAML, for the guard tests), `.github/workflows/{release-line,cut-line,publish-groups,publish,release-pr,prerelease,docker,docker-image,release}.yml`, `docs/src/contribute/releasing.md`, `RELEASING.md` (one-time setup) |
| Registry image / containerized demo | `Dockerfile` (`runtime` target, the last stage = config-less registry image; `demo` target = + baked dev lock; `dashboard` target = the dashboard image, distroless, page built in a Node stage; `design` target = the designer image, distroless), `.github/workflows/docker.yml` + `docker-image.yml` (the three images on `flusso-cli-v*`; `prerelease.yml` for nightly/rc), `docker-compose.yml`'s `dashboard` service (profile `dashboard`, `dev/dashboard/dashboard.toml`), `docker-compose.demo.yml` (override adding the `flusso` service, built from the `demo` target), `.dockerignore`; user-facing shipping recipes in `docs/src/deploy/docker.md` |
| Kubernetes deploy (Helm charts) | `deploy/helm/flusso/` — `Chart.yaml`, `values.yaml`, `templates/`, `README.md`; the dashboard's `deploy/helm/flusso-dashboard/` (same layout, plus `ingress.yaml`); both linted by `.github/scripts/check-alerts.sh` |
| Agent-facing docs (the Claude plugin + internal commands) | `plugin/` — `ARCHITECTURE.md` is the contract (one corpus/three consumers, who owns which meaning, the self-containment rule), `skills/*/SKILL.md` the knowledge corpus (`flusso-query` discloses `migration.md`/`options.md`/`maps.md`/`read-time.md`), `commands/` thin workflow entries, `agents/flusso-expert.md`, `hooks/`; `.claude/commands/{implement,new-issue}.md` the internal spine; `.claude/skills/coordinator/SKILL.md` how a round of issues is driven through agents (order of work, the two independent reviews, merge and issue rules). Guarded by `apps/cli/tests/agent_docs_paths.rs` |
| Domain glossary + architecture decisions | `CONTEXT.md` (the vocabulary: kernel / ports / adapters / engine / daemon, stream / lane / envelope / position / source position / fence, operation vs primitive vs transport) and `docs/adr/` (0001 adapter-owned config, 0004 the rename, 0005 lock format 3, 0006 benchmarks, 0007 reverse resolution reads the pre-image, 0008 page cursors are keyset with an opt-in point-in-time, 0009 a fence waits on the source's own position, per sink, at two observed levels: accepted; 0010 a change is emitted once its transaction is visible: accepted, issue #343; 0011 read-time fields are rules decided twice, with no script: accepted, issue #381; 0012 each index runs on its own task and order is kept per document: accepted, issue #386, landing in stages, so the pipeline above describes `main` until each stage updates it; 0002/0003 the engine split: `proposed` until phase 2 of #130 lands) |

## Conventions

- **Code is self-descriptive; comments are the exception, not the rule.** The code itself —
  names, types, structure — must carry the meaning. Do **not** write comments that narrate or
  restate what the code already says. The only inline comments that belong in production code
  are: (1) doc comments (`///`/`//!`) on items/modules — always keep and write these for the
  published API surface; and (2) comments that explain genuinely *non-obvious* behavior the code
  cannot express — a correctness invariant or ordering that would otherwise look like a bug,
  cancel-safety/concurrency rationale, why an unused/`_`-bound value or a deliberate no-op must
  stay, an upstream-bug workaround, or a "must happen before X" constraint. If a comment could be
  deleted by renaming a variable or extracting a function, do that instead of commenting. When
  reviewing or editing, strip narration; keep only the genuine gotchas.
  - **NEVER add useless comments when writing new code.** Useless means any of: a comment that
    describes the change you just made ("added X", "now does Y") — that belongs in the commit, not
    the code; a comment that restates code that already describes itself; a comment that
    re-describes a function or type that already carries an explicit doc comment.
  - **DO comment, briefly, in exactly these cases:** a public-API function gets a short `///`
    saying what it does for the caller; an externally-exported struct used as public API gets a
    `///`, and so do its fields. That is the bar for "when to comment" — public surface, said
    once, concisely.
  - **Module docs (`//!`) are the one place to be detailed.** Every module gets a `//!` header
    that explains what the module does and how it fits in, and includes runnable examples
    (```rust``` blocks — they're doctests, so keep them compiling). This is where depth belongs;
    spend the words here instead of scattering them across inline comments.
  - **Tone, everywhere — write for an ADHD reader.** Lead with the point, keep sentences short and
    concrete, prefer scannable structure (a one-line summary first, then specifics) over dense
    prose. Applies to `///`, `//!`, and the rare inline gotcha alike.
  - **Prose docs have their own tone guide.** The above governs code comments. The mdBook
    chapters (`docs/src/`) and per-crate READMEs follow `docs/STYLE.md` — impersonal/conversational
    voice, expert body with newcomer callouts, terse + scannable, `flusso` always lowercase. Read it
    before writing or editing a doc page.
- Domain newtypes (validated identifiers, URLs) use the `nutype` crate (`try_new`) — see
  `libs/0-kernel/src/common/`. `GenericValue` is the **typed canonical value vocabulary** that
  crosses layers — the middle type a source maps *into* and a sink maps *out of*. It's
  fine-grained (numerics split by width; `Date`/`Time`/`Timestamp`/`TimestampTz`; `Uuid`;
  `Bytes`) so no type is erased in transit, and its serde is **derived/format-agnostic** (a
  queue may encode it however it likes; it round-trips losslessly). A sink converts it to its
  own representation at its boundary (`sink::Json` is the JSON translation the OpenSearch and
  stdout sinks write, a `Serialize` view where e.g. `bytea`→base64 lives, a `BigDecimal` is written as
  its exact number text through serde_json's raw value and a `Decimal` as its nearest `f64`, as
  always; `sink::to_json` is the same as a `Value` tree, numbers as `f64`, a `BigDecimal` past
  `f64`'s range as its text) — core picks no wire format. serde_json's
  `arbitrary_precision` stays off: it is global, allocates per number, and breaks numbers under
  serde's buffered (`flatten`/`untagged`) deserialization.
- **Numbers are read and written exactly (issue #366).** serde_json's default float parser is not
  correctly rounded (about one `float8` in three read one ulp off), so `float_roundtrip` is on where
  flusso reads numbers it keeps: `source-postgres`, the CLI (`script run --input`) and `flusso-query`
  (`_source`, cursor sort values; always on, so it unifies into the consumer's build: a deliberate choice,
  cost stated in its README). A declared `float` reads its raw text (`value.rs`'s `single`) as Postgres's
  `::float4` would: up to 9 significant digits or 18+ parsed as `f32` (trailing zeros not counted: `jsonb` pads a large double with them), 10–17 (a `float8`'s shortest text)
  through the correct `f64` then `as f32` (a correct `f64` then `as f32` on a `float4`'s text rounds twice:
  `7.038531e-26`); past `f32` it is infinite (written `null`, as 0.17). A number with no declared type is
  `kernel::untyped_number`, the one rule for the reader and `--input`: the exact `Decimal` of its shortest
  digits, below 1 with more digits than `Decimal` holds the `BigDecimal` of them (the sink writes them as
  they are, a script reads the nearest `Decimal`), past ±7.9e28 0.17's string (a number there would be
  refused by a dynamically mapped `float` key), so a script sees one kind; a whole number past `i64` is the
  exact `Decimal`. `f64` ↔ `Decimal` goes through `kernel::f64_to_decimal`/`f64_to_nearest_decimal`/
  `decimal_to_f64` (shortest text / correctly rounded, with an exact `m / 10^s` fast path), never
  `Decimal::try_from(f64)` or `to_f64`, which are lossy. Guards: `value::tests`'
  `a_double_is_read_as_the_value_postgres_wrote`, `a_float_is_read_as_the_single_postgres_wrote`,
  `a_float_reads_as_postgres_casts_to_float4`, `every_float_postgres_writes_is_read_as_itself`, the
  `kernel::common::float` proptests, `script`'s `tests/untyped_numbers.rs` and
  `a_decimal_with_an_exponent_keeps_the_doubles_digits`, `flusso-query`'s
  `a_double_is_read_as_opensearch_wrote_it` (fails without the feature only when the crate is built alone),
  and `pipeline`'s `a_float8_is_indexed_as_the_double_postgres_holds` and
  `an_untyped_number_lands_where_0_17_s_did` (a fresh index and one 0.17's form mapped).
- Sources/sinks are `#[async_trait]` trait objects; mock them in tests as the engine tests do.
- **Every `reqwest` client flusso builds pins its trust roots.** reqwest 0.13 verifies against the
  OS trust store by default; the OpenSearch sink, `flusso-query` and the CLI's admin client each
  call `tls_certs_only` with the Mozilla bundle from `webpki-root-certs` (`mozilla_roots`), as 0.12's
  `rustls-tls` did. A new client that skips it silently changes which certificates it trusts. A
  private CA is *added* to that set, never swapped for the OS store: the sink's `ca_file` option,
  `Client::ca_file`/`ca_pem`, the admin client's `--ca-file` (each read at build time, so a bad file
  fails the start). The sink's bulk retry skips a refused certificate (`transport::is_certificate_error`,
  typed: the `rustls::Error` inside nested `io::Error`s, opened with `get_ref`). The
  OTLP exporter builds its own client and reads the OS store.
- **The source's SQL connections are one layer**, `source-postgres`'s `sql` (`src/sql/`:
  tokio-postgres + deadpool; the heartbeat, the capture's admin, visibility and catalog pools, the
  walsender check, publication and replica identity management, and the document builder, whose
  parameters are bound by `document/query/params.rs`'s `Param`, each declared as the type
  `query::sql::bound_type` names (an array as `sql::array_of` of it), the type its `$n::<bound>::`
  cast spells). Every query
  is attended (the #376 invariant). A statement run for a side effect in a transaction goes through
  `Transaction::batch_execute` (simple protocol; refuses transaction control outside quotes) and
  ends with `Transaction::settle` (commit on success, else rollback; a connection whose commit or
  rollback fails is not lent again). Replica identity is set relation by relation: a failure on
  one (a refusal, a lock timeout, a lost connection) is that table's reason in its warning, and the rest still run. The `sql` layer reads the connection URL itself
  (`ConnectSpec`, never `Config::from_str`, no PG* variable or `~/.pgpass`), opens the socket
  (keepalive, `TCP_USER_TIMEOUT`), does TLS for every `sslmode` (`tls.rs`: ring, Mozilla roots plus
  the URL's CA, the files read again per connection; the replication stream, through
  pgwire-replication, trusts only that CA once one is set), sets the session on every connection
  but the heartbeat's (`session.rs`'s `Session::Bare`), caches named statements per connection (evicted and run once more on `0A000`/
  `26000` outside a transaction) and renders one `SqlError`. Each pool's caches count hits, prepares, evictions and stale
  statements into one `StatementCounters` (relaxed atomics, no lock per query) kept on the `SourceHealth` under the pool's name
  (`PoolOptions::named`: `builder`, `resolver`, `admin`, `visibility`; issue #625), read through `ChangeCapture::statements` →
  `Status::statements` → `/status` `statements` and `flusso.source.statements{pool,outcome}`, and logged as a `source.statements`
  debug line per pool once a minute when moved (guards: `statements::tests`, `sql::tests::live`'s
  `a_pools_statement_counts_move_as_its_queries_run`, the daemon's `status_reports_each_source_pools_statement_counts`, the CLI's
  `each_source_pools_statement_outcomes_are_exported`). tokio-postgres logs bound values at
  `debug`, so both binaries add `source_postgres::QUIET_DRIVER_LOGS` (`tokio_postgres=info`) unless
  `RUST_LOG` names the driver (`names_the_driver`); server notices log under `NOTICE_TARGET` at their
  severity (guard: `sql::tests::live`'s `notices_keep_their_severity`). A new connection reads the
  certificate files again (guard: the `tls` e2e's `a_rotated_certificate_is_read_by_the_next_connection`).
  No PG* variable is read, `PGHOSTADDR` included: the host is the URL's, as the replication stream's.
  A `sql::Pool` lend retries opening a
  connection the server refuses for a moment (refused socket, `53300`, `57P03`, a session setup cut)
  within its wait, and a connection lent across a silence's cut is discarded without a
  `CancelRequest`.
- **The whole workspace publishes to crates.io** (so `cargo install flusso-cli` works), under a
  `flusso-*` package namespace. Every crate is published **except** `dev/search-api`
  (`flusso-dev-search-api`), `dev/query-e2e` (`flusso-query-e2e`), `dev/query-manual`
  (`flusso-query-manual`), `dev/bench` (`flusso-bench`), `dev/test-postgres` (`flusso-test-postgres`),
  `dev/schema-check` (`flusso-schema-check`) and `apps/dashboard` (`flusso-dashboard`)
  — all `publish = false` (a runnable example, a live-e2e guard, the query manual's compiled examples,
  the benchmark harness, the test Postgres image, what the editor schemas' tests share, not shipping code;
  and the dashboard server, deployed on its own, never installed from crates.io). The
  catch: a crate's published **package name** (`flusso-engine`, `flusso-kernel`, …) differs
  from the **extern name** code uses (`engine`, `kernel`, `source_postgres`, …). Two mechanisms keep that split
  so the rename needs **no source change**: each lib sets `[lib] name = "<extern>"`, and each
  `[workspace.dependencies]` entry keeps its short key plus `package = "flusso-…"` + `version`.
  So `use kernel::…`, `package(flusso-source-postgres)` in `.config/nextest.toml`, and the
  fuzz crate's `package = "flusso-source-postgres"` path-dep all coexist. Shared listing metadata
  (license, repo, authors, keywords, readme) lives in `[workspace.package]`; crates inherit it
  with `.workspace = true`, and set their own `description` + `categories`. **Releases are per group, from a
  release line, on a tag** (issue #529; the process is `docs/src/contribute/releasing.md`, the rules
  `.github/scripts/release_groups.py`). Three groups in `release-groups.toml`: **libs** (every
  `libs/*` crate, one version), **cli** (`flusso-cli` + `flusso-design`, the two binaries), **query** (`flusso-query` + `flusso-query-derive`, the derive exact-pinned `=x.y.z`
  serde-style). Each crate owns its `version` (no shared `[workspace.package] version`), and the
  internal `[workspace.dependencies]` reqs are **minor-precision** (`"0.19"`) — load-bearing: a
  patch never touches the crates depending on the patched one, so a libs patch releases libs alone.
  Never tighten those reqs to patch precision. `main` is the nightly; `release/X.Y` holds one minor;
  **nothing publishes on a merge**. A release is a press of **Release a line** (`release-line.yml`,
  `workflow_dispatch`; the line is the branch picked under "Use workflow from", refused unless a
  `release/X.Y` branch, `check_line`, so a line's own tooling releases it and a tooling fix is
  backported to each line; inputs `group`, `dry-run`; one run per line): `find` picks the bump pull
  request by number and author, never branch name (`bump_pull`/`own_pull`: the App's own, from this
  repository; a fork's is named and ignored), waits for its checks (`wait_checks`, `WAIT_MINUTES`)
  and requires it to be one commit on the line's tip whose tree is exactly what `release-bump.py`
  writes there (`check_bump`, the commit's `Bump-Date:` trailer giving the date); `merge` (environment
  `release-app`, the App's token minted right before use, the tip read again) merges that head as the
  App (a pull-request-only bypass actor); `pending` waits for the merge's checks and finds the groups
  whose manifest version isn't finished (`pending`: a crate off crates.io or missing its crate tag;
  nothing pending ends green); then it calls `publish-groups.yml`, which a hand-pushed group tag
  `libs-vX.Y.Z` / `cli-vX.Y.Z` / `query-vX.Y.Z` also calls through `publish.yml` (one copy; guard
  `test_release_workflows.py`). There `verify` runs `check-tag` per group in dependency order
  (`group_order`) before any tag: the commit is on the line, the group's manifests hold that
  version, no crate of the group is tagged or on crates.io at it from another commit
  (`made_elsewhere`: the tag, or the `.crate`'s `.cargo_vcs_info.json`; a version is one commit and a
  group tag is never moved), the version rules hold, the line's required checks (read from the
  branch's rules) passed on the commit, every crate of another group it depends on is on crates.io,
  not yanked, and no group it depends on has a change no release of it holds
  (`unreleased_dependencies`, the bump's rule), a group released earlier in the same press counting
  as released (`releasing`), and names the crates left (`publish-plan`, `unpublished`); `rehearse`
  runs `cargo publish --dry-run` over them with no secret (always). Then the `publish` job, the only
  one with `CARGO_REGISTRY_TOKEN`, in the `release` environment (**the organization's owners as
  required reviewers**, one approval per press, kept by hand in `RELEASING.md`: the real gate, since
  a run reads its workflow from the line or tag; plus rulesets), runs nothing from the repository but
  `cargo publish --no-verify -p … -p …` (cargo 1.90's multi-package publish), the credential provider
  pinned by env; no Python script publishes. `dry-run` merges, tags and uploads nothing: `verify
  --report` on the bump's head (else the tip) and the rehearsal, no environment, no token. The `tag`
  job (environment `release-app`) pushes the group tags (button only, carrying `BUTTON_TRAILER`, so
  their `publish.yml` run skips: `made_by_button`), then the annotated per-crate tags, made by the App's bot user, one per push with the release App
  (`RELEASE_PLZ_APP_*`; a workflow-token push fires nothing, and GitHub fires nothing for >3 tags in
  one push), which start `docker.yml`/`release.yml`/`pages.yml`, plus a GitHub
  release per crate (`flusso-cli`'s a draft `release.yml` publishes once its binaries are in);
  `aftermath` (`if: failure()`) says which crates and tags exist and how to finish: press again if the
  line hasn't moved, re-run the run's failed jobs if it has, else the next patch. A version is
  **taken** once its group tag, a crate tag anywhere or a crate on crates.io exists
  (`release_groups.taken_at`): the bump moves past it and lists only the changes since the commit it
  was made from. **Cut a release line** (`cut-line.yml`, on `main` only, `cut_plan`): creates
  `release/X.Y` at `main`'s tip as the App, then `main`'s move to X.(Y+1).0 (`next_minor`) as the
  App's own pull request from `release-cut/X.(Y+1)`, waits for its checks, requires it to be exactly
  that move on `main`'s tip (`check_move`) and merges it as the App; a press with the line already
  cut finishes the move. The App's key is an environment secret of `release-app` (refs `main`,
  `release/*`, group tags); its slug is the variable `RELEASE_APP_SLUG`. On every push to a line, `release-pr.yml` runs `release-bump.py` and opens
  `release-bump/X.Y`: the next patch of each group a commit since its tag changed (`History.touches`:
  a file its package holds per `include`/`exclude`, so `apps/cli/ADOPTIONS.md` counts; an inherited
  non-dev `[workspace.dependencies]` entry or `[workspace.package]` key; for `flusso-cli` also
  `[profile.*]`, `rust-toolchain.toml`, `Dockerfile`, `.dockerignore`, `dist-workspace.toml`,
  `.cargo/`, and an external `Cargo.lock` package it, `flusso-design` or `flusso-dashboard` reaches through normal/build dependencies,
  `release_history.reached_from`; workflows never), in `.github/scripts/release_history.py`;
  for a line's `X.Y.0`, since the previous line's fork point (every group gets its section with no
  version change; changelogs are never written by hand); its commit carries `Bump-Date:`;
  manifests, lock, exact pin, `CHANGELOG.md` sections in release-plz's Keep a Changelog form with each
  entry's PR link from its `Merge pull request #N`, a `-x` backport naming its original pull request
  on `main`, an unknown `#N` linking `/issues/` (idempotent, a section keeps its date); breaking and
  `feat` commits flagged. Not release-plz: it diffs against crates.io's newest version (or the highest tag in
  `git_only`), whatever line, and has no patch-only mode. **The version rules**
  (`check-release-trains.py`, `release_groups.problems`, every build job): a group's crates share a
  version, groups share `major.minor`, every publishable crate is in a group, on `release/X.Y`
  every publishable crate is `X.Y.*`, on `main` each is on the minor right after the newest line
  (same major). **"Latest" follows the highest version, never the newest tag**: GitHub's latest
  release (only `flusso-cli`'s; `release.yml` passes `--latest`), Docker `latest`, the manual's root,
  the schemas' `latest`/`v<minor>` (`release_groups.py latest|manual-tags|schema-tags`, unit-tested).
  `prerelease.yml` builds a `nightly` (daily unless its pre-release is published from `main`'s tip
  with assets) and an `X.Y-rc` (every push to a line) through the reusable `release.yml`
  (`workflow_call`: `tag`, `version` written into `flusso-cli` by every dist job, `upload-to` a draft
  `<tag>-next`; every name read from `inputs.tag`, never `github.ref_name`) and then
  `docker-image.yml` (no `sha-<short>` tag), and publishes the draft over the channel's previous
  pre-release only once both passed; nothing on crates.io (the crates are a git dependency).
  `release.yml`'s jobs run the scripts under `actions/setup-python` (dist's runners are
  `ubuntu-22.04`, Python 3.10; the scripts need 3.11 and say so at start), which
  `test_workflow_python.py` checks step by step for every workflow (a setup-python after the step,
  an inline import, a local composite action); its `binaries uploaded` job fails a run whose release
  lacks an archive dist planned (`release_groups.py binaries-check`). Both programs' binaries come on the
  one `flusso-cli-vX.Y.Z` release (issue #602): dist announces only the package a tag names, so
  `release.yml`'s `dist-tag` step hands it the bare `vX.Y.Z`, which announces every dist-able package at
  that version, `dist-workspace.toml`'s `simple-download-url` gives the installers the real release's
  address, and a pre-release sets both crates' versions (guard `test_release_workflows.py`'s
  `DistBuildsBothPrograms`) (issue #532: dist's `macos-14` default was retired, the leg
  cancelled, `host` skipped, no assets since 0.15.1; `dist-workspace.toml`'s
  `[dist.github-custom-runners]` sets `macos-15`/`macos-15-intel`), and its `workflow_dispatch` (`tag`)
  attaches binaries to an existing release. A libs fix reaches the docker/dist binaries only via a
  cli release: land a `fix(cli): adopt …` commit appending to `apps/cli/ADOPTIONS.md` (the binaries
  build in-tree from the tag, so they carry the line's libs). A dashboard-only fix (`apps/dashboard`,
  `flusso-dashboard`, in no group) needs the same: the dashboard image is built only on a
  `flusso-cli-v*` tag, so without an adopt commit nothing releases it. Tests: `test_release_groups.py`,
  `test_release_bump.py`, `test_check_release_trains.py`, `test_workflow_python.py`,
  `test_release_workflows.py` (CI's `scripts` job, which installs `python3-yaml`; independent of the
  machine's git identity). `test_release_workflows.py` reads workflows with PyYAML through
  `workflow_text.py` (YAML 1.2 booleans, one document; missing PyYAML fails it under GitHub Actions
  and skips it loudly elsewhere) and pins structure: `publish` needs `verify` and `rehearse`, `tag`
  needs `publish` with no status function, report mode only for a dry run, no `continue-on-error`,
  `defaults` or `shell:` in a release workflow, each guarding step present with exactly its `if:`
  (`GUARDS`), a secret read only as a plain `secrets.NAME` and only in its job and environment, the
  registry token's job running only `PUBLISH_COMMANDS` and `cargo +"$RUST_CHANNEL" publish --no-verify`
  (the channel rust-toolchain.toml's), no other non-dry-run `cargo publish`, nothing waiting after a
  token is minted, nothing pushing to `main` or a line. It also **runs** each guarding step under
  `bash -e` over stand-in commands: every refusal reaches its command and fails the step, each merge
  refuses a moved tip or a retargeted, pushed, closed, draft, forked or foreign pull request (read
  again right before it), and the publish skips a crate already on crates.io from the run's commit
  and stops on one from another commit or any other answer from crates.io. `docker.yml` pushes in the `docker` environment
  (no reviewer) unless the repository variable `DOCKER_ENVIRONMENT` names another (`release`). The pre-0.16 names (`flusso-schema-core`, …) stay on
  crates.io at their last release; `scripts/tombstone-crates.sh` publishes a final pointer README
  under each (manual, needs a token; ADR 0004).
- **Agent-facing docs follow `writing-for-agents`, not `docs/STYLE.md`.** `plugin/**`,
  `.claude/commands/**` and `.claude/skills/**` are consumed by an agent, so `plugin/ARCHITECTURE.md` is the standard: each
  meaning has exactly one home and everything else points at it. **This file owns the definition of
  done** (the designer + i18n + dist rule, the editor JSON schemas, the CI order, the engine
  invariants); a skill or command restating any of it is the defect, so point here instead. The
  internal commands point at the `mattpocock-skills` collection (`/grill-with-docs`, `/code-review`), which
  `.claude/settings.json` declares so any checkout has it. `apps/cli/tests/agent_docs_paths.rs`
  fails the build on a dangling repo path in either tree.
- `dev/` is a runnable example, not shipping code; the two editor-assist schemas live **inside
  the `config` crate** (so they ship in the published `.crate`): `config::CONFIG_SCHEMA`
  (`libs/1-config/config.schema.json`, **generated** by `flusso schema config` from the adapters'
  descriptions, drift-guarded by a CLI test) and `config::INDEX_SCHEMA`
  (`libs/1-config/index.schema.yml`, hand-curated), each embedded via a crate-local
  `include_str!` and emitted by `flusso schema config|index`. They sit in-crate (not bare at the
  repo root) because `cargo package` only bundles files under the crate dir. On each release the
  `.github/workflows/pages.yml` workflow publishes copies to GitHub Pages under an immutable
  per-version path (`https://alias2k.github.io/flusso/schemas/v<version>/{index.schema.yml,config.schema.json}`,
  plus `v<minor>` and `latest` aliases), triggered by the `flusso-config-v*` release tags (the
  pre-0.16 `flusso-schema-{index-yaml,config-toml}-v*` tags are still read at their old paths);
  editor `# yaml-language-server: $schema=…` modelines point at that versioned URL, while in-repo
  files (`dev/*.schema.yml`, the test fixtures) use a relative path to the in-crate files.
  `libs/1-config/tests/schema_drift.rs` guards the index schema's enumerable sets — field type
  tags, field siblings, enum tokens — against the parser (reading the embedded const), so adding
  a tag/sibling/variant fails CI until the schema matches. It does **not** check descriptions,
  defaults, the permissive `field` union, or the identifier `pattern`s (which can't model the
  newtypes' trim/lowercase sanitization); what both schemas decide, patterns included, is checked by
  the two suites of "Both editor schemas agree with the loader" above. Generating the config schema
  does not make it right: it was generated with an unresolved `$ref` from 0.16.0 to 0.19.2.
