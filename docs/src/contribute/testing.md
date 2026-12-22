# Testing

Fast tests run with nextest and no dependencies; the container-backed end-to-end suites are opted in with a flag; a few special-purpose guards cover formats, fuzzing, and the designer.

## The commands

```sh
cargo nextest run --workspace                       # unit + parse/convert, no deps
cargo nextest run --workspace --run-ignored all     # + Postgres/OpenSearch e2e (needs Docker)
cargo nextest run -E 'test(name_substr)'            # one test
cargo test --doc --workspace                        # doctests; nextest doesn't run them
cargo clippy --workspace                            # lint, deliberately not --all-targets
just bench                                          # in-process benches; see Benchmarks
cargo +nightly fuzz run pgoutput_decode             # from libs/2-adapters/source-postgres
```

`default-members = ["apps/cli"]`, so a bare `cargo nextest run` tests only the CLI. Always pass `--workspace`. The `justfile` wraps these: `just test`, `just test-all`, `just doc`, `just lint`, `just ci`.

## CI order

The required check `clippy + tests` is a verdict over several jobs, so the test suite runs in parallel. Match this before assuming green.

`tests: lint (fmt, clippy, checks, doc links)` runs:

1. `cargo fmt --all --check`
2. `cargo clippy --workspace`
3. `cargo check --workspace --all-targets --features flusso-source-postgres/bench,flusso-sink-opensearch/bench` (compiles benches and examples, which clippy and nextest skip; the features unlock the three feature-gated in-process bench targets)
4. `.github/scripts/check-ahash-seed.py` (both binaries keep a per-process hash seed)
5. `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --document-private-items`

Beside it, `tests: doctests` runs `cargo test --workspace --doc` on the test build's cache, and the tests:

- **`tests: build (archive)`** builds every test binary once (`cargo nextest archive --workspace`), checks that the parts hold each test of the run exactly once, and uploads the archive.
- **One job per part** runs its share of the archive: `cargo nextest run --archive-file … --profile ci --run-ignored all -E <part>`. The `opensearch` group is split over three jobs by measured time; the derive's `boundary` test has a job to itself; `rest` takes everything else (unit and integration tests, the `docker` group, the trybuild `ui` harnesses, `consumer_lints`). Each job keeps the group caps of `.config/nextest.toml`, so a runner still runs one OpenSearch at a time. Each uploads its JUnit report as `nextest-junit-<part>`.
- **`clippy + tests`** is green only when every job succeeded and the parts' JUnit reports hold as many tests as the build listed. A failed, cancelled or skipped job turns it red. The exception is a run where [no crate is affected](#which-jobs-run): it may skip the lint, doctest and test jobs.

The parts and their filtersets live in `.github/scripts/test-parts.py`.

The parts run only the tests of the affected crates, plus any test that reads a changed file (see below).

Rust build caches are saved from `main` only, one per job kind (the test build, the lint job, the bench, fuzz and other-platform jobs); a pull request restores them and saves none, which keeps the repository under GitHub's 10 GB cache quota. Every job installs only the toolchain `rust-toolchain.toml` pins (`.github/actions/pinned-rust`), since rust-cache keys on every installed toolchain and a floating stable would miss each cache on its release. The test parts restore no build cache: they run the archive. The `boundary` part restores the boundary test's results (`target/tests/flusso-boundary/cache`, a few MB), so on an unchanged derive it compiles nothing; any change to what it hashes compiles every case again.

### When a part fails

- **A part flaked.** Press **Re-run failed jobs** on the run. The part runs again from the same archive, replaces its JUnit report, and `clippy + tests` reruns over the latest attempt of each part, still holding the reports to the full count.
- **The archive expired.** It's kept 7 days; after that a re-run part fails at "Download the archive". Press **Re-run all jobs**, which builds a new one, or push.

### Adding a test binary to a part

A binary in no test group, or in the `docker` group, lands in `rest` with nothing to do. A binary in the `opensearch` group also needs its id (`<package>::<binary>`, as nextest prints it) in the `binaries` of one `opensearch-*` part in `test-parts.py`. Otherwise its tests are in no part, and the build job fails naming the binary. Pick the part with the least time; the JUnit report's `time` per binary says what each one adds.

### Which jobs run

Each job runs only when the part of the repo it checks changed. One script decides every job: `.github/scripts/change_class.py`. It holds the whole table; this section is the overview.

A skipped job still reports under its own name. Its steps are skipped, it goes green in seconds, and its summary says why. So the four required checks always report. The plan job's summary lists each changed file with where it was placed, the affected crates, and every job with whether it runs and why.

- **What is diffed.** The whole change, never just its last commit. For a PR that's its merge commit against the base, so a later push doesn't hide an earlier code change. For a push to `main` it's the push's own range, from the previous tip to the new one, which can hold several commits. A rename counts both of its paths. Runs on `main` are never cancelled by a newer push. A run that fails, or that someone cancels by hand, still leaves its range unchecked: the next push starts at the previous tip whatever happened to that run, so re-run it.
- **Placing a file.** In order:
  1. A file that steers every build affects everything: the toolchain pin, `.cargo/`, `.config/`, the workflows and actions, the scripts a Rust job runs, and the root `Cargo.toml` or a `Cargo.lock` beyond member versions.
  2. A manifest or lock in which only workspace members' versions moved affects no crate. Only a `cargo metadata --locked` check runs.
  3. A file inside a crate affects that crate. Its README counts too, since it's compiled in as doctests.
  4. A file outside the crates that a crate reads is listed in `RUST_READS`. A build read affects the crate. A test read runs only the tests that read it.
  5. A file on the `NOTHING_RUST` list affects no crate.
  6. Anything else is unplaced, and runs everything.
- **Affected crates.** The crates placed, and every workspace crate that depends on one of them, transitively, dev-dependencies included. The build archives only those crates and the crates of the selected tests, and the parts run only their tests. Lint and doctests run when a crate is affected, not for a test selection alone. A removal or rename also runs `agent_docs_paths`, because it checks that every path the agent docs name exists. A crate's `CHANGELOG.md` affects no crate: the bump pull request writes it and nothing reads it.
- **The other jobs.** Some follow crates: the checks of both binaries on other platforms run for `flusso-cli` or `flusso-design`, fuzz for `flusso-source-postgres`, the in-process benches for the crates that have them, and the scenarios on `main` for `flusso-cli` or `flusso-bench`. Others follow paths: the designer job for the SPA's sources, the shared UI package, the root npm files and the committed build (`apps/design/frontend/`, `packages/`, `package.json`, `package-lock.json`, `eslint.config.js`, `.prettierrc.json`, `.prettierignore`, `apps/design/dist/`), the website job for `website/`, the manual for `docs/` and any file its deep-link check greps, the scripts job for `.github/` and the files its tests scan, and the alerts job for the chart and the dev Prometheus config. A change to a script a job runs also runs that job.
- **Only into the default branch.** A PR on any other base runs everything. So does any other event (`workflow_dispatch`, a schedule, a tag), a push whose previous tip is missing or isn't an ancestor (a new branch or a force push), and a diff the job can't take.
- **The base's rule judges.** Each job runs the base's copies of `change-class.sh` and `change_class.py`, never the change's own, so a change can't loosen the rule that judges it. A job is skipped only when the script explicitly says so. A base without the scripts, a script that fails, or an output that doesn't end with the verdict runs everything. The action's bootstrap and the workflows are the change's own, so the guarantee doesn't cover them; the bootstrap runs everything when the change touches it or either script.
- **Its guards.** `test_change_class.py` places every tracked file, and fails on one left unplaced. It also reads every Rust source's string literals, and fails on one naming a file outside its crate that `RUST_READS` doesn't cover and `NOT_READS` doesn't explain. It also reads the config files inside the crates and fails on a quoted `../` path the rule doesn't reach, such as a scenario's `flusso.toml` naming a schema outside its crate. Its limit: a path computed from something else, such as the query derive finding `flusso.toml` by walking up directories, has to be listed by hand.
- **One exception.** The `Release` workflow's `plan` job keeps a `paths:` filter. Gating dist's generated job by step would leave its downstream conditions reading empty outputs.

A separate job runs a 60-second `pgoutput_decode` fuzz on a pinned nightly; another builds and lints the designer SPA; a `website` job checks the project website's format and types, its translations' keys included, and builds it; a `docs` job builds the book and link-checks it. A `postgres-matrix` workflow runs the Postgres-backed suites on the other tested majors; see [Other majors](#other-majors). A `bench` workflow gates PRs on the in-process benches and records scenario history on `main`; see [Benchmarks](benchmarks.md). An `audit` workflow checks RustSec advisories weekly and on manifest or lock changes; see [Dependency updates](dependencies.md).

## Why clippy runs without --all-targets

The workspace lints deny `unwrap_used` and `expect_used`, and test targets use `.unwrap()`. Test modules opt out with `#![allow(clippy::unwrap_used)]`. A test crate needing a normally denied dependency uses `#![cfg_attr(test, allow(unused_crate_dependencies))]`.

## The e2e suites

The `#[ignore]`d suites spin up containers with `testcontainers`. They're legitimately slow and occasionally flaky, so `.config/nextest.toml` puts each binary in a test group by what it needs and retries it twice: the `docker` group (no OpenSearch, eight at a time) and the `opensearch` group (anything with OpenSearch, one at a time). Both groups get a longer slow-timeout than ordinary tests, a little longer still under the `ci` profile; `.config/nextest.toml` holds the numbers. A new e2e binary must be added to the filtersets in both profiles, and an `opensearch` one to a [part](#adding-a-test-binary-to-a-part).

### How many builds

The engine's Postgres e2e binaries (`pipeline`, `wal`, `wal_release`, `visibility`, `backfill`, `keyset_backfill`, `type_change`, `bytea_output`) run their ingest engine with `builds = 4`, the daemon's default, so they test what a deployment runs. `FLUSSO_E2E_BUILDS` sets another number for the whole run; `1` builds one batch at a time:

```sh
FLUSSO_E2E_BUILDS=1 cargo nextest run -p flusso-engine --run-ignored all -E 'binary(wal)'
```

They also hold built documents within a memory budget, the daemon's default 512 MiB. `FLUSSO_E2E_BUDGET_KIB` sets another (16384 for 16 MiB makes it bind on every backfill). A budget dropped with bytes still counted fails the test in debug builds: the standing check that every batch gives its bytes back.

### Which Postgres

Every test and bench that starts Postgres takes its image from one place, `dev/test-postgres` (`flusso-test-postgres`, unpublished, a dev-dependency only): `postgres:16-alpine`. `FLUSSO_TEST_PG_TAG` names another tag of the official image for the whole run, with no code change:

```sh
FLUSSO_TEST_PG_TAG=14-alpine cargo nextest run -p flusso-source-postgres --run-ignored all
```

Two tests need one version whatever the run's tag, and name it with a `test_postgres::Pinned` variant that carries the reason (each start prints one line saying which image it took instead of the run's, and why): `bytea_output` runs on Postgres 18 (the first with `min`/`max` over `bytea`), and `integration`'s JIT refusal test on Postgres 10 (no `jit` parameter). The scenario harness (`dev/bench`) and the Docker-backed component benches start the same image; the [`review-ab`](benchmarks.md#comparing-a-branch-with-its-base) command starts its own, from `--pg`.

`testcontainers-modules`' `Postgres::default()` alone starts `postgres:11-alpine`, a version flusso doesn't support. `.github/scripts/check-postgres-image.py`, run by CI's `scripts` job through its unit test, fails on any import of `testcontainers_modules::postgres` outside `dev/test-postgres` (nested, glob and renamed imports included; callers name the container type `test_postgres::Container`), on `Postgres::default`, on `with_tag`/`with_name`, and on a `GenericImage` whose arguments mention `postgres` or whose image name isn't a literal. `review-ab.sh` reads its default `--pg` from the same crate's `DEFAULT_TAG`.

### A real standby

`test_postgres::standby` runs a streaming standby beside a test's primary: a second server in the same container, copied with `pg_basebackup` and following over a physical slot. A test can stop it, start it again and promote it. Use it where the behavior depends on a server in recovery or on a standby's own answer; commits that only have to stay held are cheaper to make with a standby name nobody answers to (`SyncRep` in the engine's test helpers).

### A route that goes silent

`test_postgres::route` gives a test a second way to its Postgres: `Route::open` attaches the container to a Docker network of its own and returns the container's address there, and `Route::silence` detaches it. Packets to that address then reach nothing and nothing answers, while the mapped port keeps working, so the test can still look at the server. Use it where one connection has to die alone and flusso has to notice from the socket: the kernel's keepalive and `TCP_USER_TIMEOUT` are what end it. A user-space proxy can't stand in for it, since the proxy keeps its own socket alive and answers the keepalive probes, so a test through one passes without them. It works only on Linux (Docker Desktop's virtual machine doesn't route the host to a bridge network), so gate such a test on `cfg(target_os = "linux")`.

### The suites

| Crate | Binary | Needs | Proves |
| --- | --- | --- | --- |
| `source-postgres` | `integration` | Postgres | capture end to end: slot, stream, decode, backfill |
| `source-postgres` | `config_coverage` | Postgres | every schema key builds against a real catalog; validation reports a typo in every relation and root position |
| `source-postgres` | `publication` | Postgres | publication create/extend and `REPLICA IDENTITY FULL` management, incl. kept identity indexes, unowned tables and lock timeouts |
| `source-postgres` | `introspection` | Postgres | catalog enumeration for the designer |
| `source-postgres` | `tls` | Postgres | a hostssl-only Postgres honors `sslmode` on both the stream and the SQL pool |
| `source-postgres` | `wal_idle` | Postgres | the slot advances from keepalives while watched tables are idle |
| `source-postgres` | `partitions` | Postgres | a partitioned root and child: leaf changes arrive under the parent's name and resolve, a deleted child's pre-image reaches its old parent, backfill reads the partitions |
| `source-postgres` | `continuity` | Postgres | `continuity()` is read-only and `Fresh` exactly while the slot is missing; `prepare()` creates it |
| `source-postgres` | `record_pgoutput` | Postgres | not a test: re-records the decode bench's fixture (see [Benchmarks](benchmarks.md#re-recording-the-pgoutput-fixture)) |
| `source-postgres` | `detach_spikes` | Postgres | ADR 0012 stage 10's spike S4: the deployment's role, with no grant beyond `REPLICATION`, reads `max_slot_wal_keep_size` and its slot's `safe_wal_size` |
| `engine` | `wal` | Postgres | which op the engine emits per change, against a recording sink, including none for an update of columns no document reads |
| `engine` | `wal_release` | Postgres | the slot releases WAL that produces no document, confirms within 5 s of the last flush, and a stalled sink pins it while a `backfill = false` sink does not |
| `engine` | `visibility` | Postgres | a change is indexed only once its transaction is visible, against an emulated standby and a real one that goes away or is slow to replay; a synchronous-standby setting and a replication session on a standby are refused |
| `engine` | `backfill` | Postgres | a backfill of indexes that read each other's root tables runs no reverse lookup and writes every document once, equal to its `build` |
| `engine` | `bytea_output` | Postgres + PgBouncer | a `bytea` reads as the same text in backfill and live changes whatever the server's `bytea_output`, through a transaction-mode pooler |
| `engine` | `pipeline` | both | the full source-to-OpenSearch path, read back over HTTP: live ops across key types, soft-delete, backfill, the seed-marker contradictions, reverse resolution of deleted and re-parented children |
| `sink-opensearch` | `reindex` | OpenSearch | generations, alias swap, retracted markers, index-prefix isolation, per-index `index_settings`, and the visibility a flush reports |
| `sink-opensearch` | `map_keys` | OpenSearch | map keys take their `values` type under the strict root and inside a `nested` array; an `indexed: false` subtree is stored but matches no query |
| `sink-opensearch` | `tls` | OpenSearch | over `https://` with an untrusted CA: `tls_verify = true` refuses promptly without retrying, `ca_file` makes it trusted, `false` writes anyway |
| `sink-opensearch` | `document_ids` | OpenSearch | ids OpenSearch refuses before running `_bulk` (over 512 bytes and the like) don't take the rest of the request down |
| `sink-opensearch` | `detach_spikes` | OpenSearch | stage 10's spikes S1, S3 and S4: what OpenSearch answers to the detach probe's write check and `write_serving` under every block, a closed or deleted generation, a pipeline and the alias forms, and what flood stage does to the meta index |
| `daemon` | `fence` | both | the real daemon: one unpolled read after a fence sees the commit (applied and searchable), across unwatched WAL, split transactions, concurrent writers and a stalled sibling sink |
| `flusso-cli` | `duplicate_names` | both | the live matrix behind the `duplicate_field_name` warning: every pair of field kinds sharing a name, built and written for real |
| `flusso-cli` | `shutdown` | both | the real binary drains on `SIGTERM` under steady writes (everything read is indexed and confirmed, a restart rewrites nothing: it runs one index, and with several a restart can write again the own documents of the last changes read), gives up at the deadline naming the sink when OpenSearch is paused, and naming the lane when an index is write-blocked (both converge after a restart), answers a fence across a restart, treats a repeat signal within 1 s as the same stop, leaves a half-open request after its bound, stops on `SIGHUP` and with `--exit-with-parent`; a second start names the flusso holding the address and the slot |
| `flusso-cli` | `source_server` | Postgres | `check` and `run` refuse a standby (until it is promoted) and a server that would make flusso a synchronous standby |
| `flusso-cli` | `strict_start` | Postgres | `run --strict` refuses an error `check` fails on, from a config and from a `--locked` lock; a plain start goes on, logs it at `error` and sets `flusso.index.schema_errors` |
| `flusso-cli` | `time_columns` | both | a `time`/`timetz` column under a `timestamp` or `date` field: which cases index and which `validate_indexes` reports |
| `flusso-cli` | `detach_rebuild` | both | stage 10's live checklist, the real binary: a detached index rebuilt to its seed (`/wait` vouches up to the freeze meanwhile), and a rebuild killed mid-walk resumed from its checkpoint |
| `flusso-cli` | `detach_reattach` | both | `reattach --accept-gap` keeps its gap (`409 gap` across a restart) until a seed ends it; a reattach killed before each step comes back detached or with its gap |
| `flusso-cli` | `detach_two_processes` | both | two real processes over one slot: one meeting the other's detach, reattach or rebuild stops at its read (the cut) and touches nothing; a rebuild left by a dead process is resumed, or demoted by a start with no backfill before anything is dropped; a process off the slot waits its reindex and is refused its reattach, changing no record; a slot released server-side is let go |
| `flusso-cli` | `detach_reconnect` | both | one process across replication reconnects: an applied position passes within a second, a restage acts on the records read under the new stream, not the old one, an owed seed lands with no second walk, a lost answer stops nothing, unreadable records (blocked, closed, or a shard not ready) hold back one lane only, a gap write is conditional, a stop mid-reconnect exits at once |
| `flusso-cli` | `refused_values` | both | values that used to make Postgres refuse the document query: an integer overflow in an aggregate is indexed, an array string `transforms` can't take is decided by `on_error` |
| `flusso-cli` | `silent_source` | both | the real binary behind a proxy that goes silent without closing (every connection, the stream alone, the SQL pools alone, mid-build, unreachable): it notices, says so and indexes what was committed meanwhile; an idle deployment stays `live`; a slow query is reported and left running |
| `flusso-query-e2e` | `combined_search` | OpenSearch | generation-suffix normalization against a real cluster |
| `flusso-query-e2e` | `cursor_paging` | OpenSearch | page cursors: a live walk follows a reindex, a pinned walk reads one view, a streamed walk closes its point-in-time |
| `flusso-query-e2e` | `map_keys` | OpenSearch | every cross-key map query matches the per-key `or`, adversarial values included; sorting a map by key |
| `flusso-query-e2e` | `tls` | OpenSearch | `flusso-query` refuses an untrusted certificate and reads once given the CA |
| `flusso-query-e2e` | `array_columns` | OpenSearch | an `array: true` field is queried like a plain field of its element type |
| `flusso-query-e2e` | `geo_points` | OpenSearch | `GeoPoint` reads every point form a `text` or `jsonb` column can hold with the coordinates OpenSearch indexed |

The full source-to-sink e2e lives in `engine`, not in a source crate: a leaf source must not dev-depend on the engine or it can't be published first.

The `detach_*` binaries of `flusso-cli` share a harness, `apps/cli/tests/common/live.rs`. It puts a proxy in front of each container, so a test refuses, holds, delays or answers late exactly the request its promise is about, and runs each process as its own Postgres role: revoking that role's `REPLICATION` keeps the process off the slot while its SQL still works. A lane is detached in a running process by a record written by hand plus one write answered as if its target were gone: the restage reads the record and the process detaches itself.

### Other majors

flusso supports Postgres 14 or newer. CI tests three majors: the oldest supported, `14-alpine`; the default, `16-alpine`; and the newest, `18-alpine`. They're `TESTED_TAGS` in `dev/test-postgres`, beside the default. The test parts of the [CI order](#ci-order) run the default on every PR. The `postgres-matrix` workflow runs each of the others as one leg:

- **What a leg runs.** The test suites of every crate that starts Postgres, with `FLUSSO_TEST_PG_TAG` set: `cargo nextest run --profile ci --workspace --run-ignored all -E 'rdeps(flusso-test-postgres)'`. It uses the same `ci` profile as the test parts and the same setup steps (the composite action `.github/actions/rust-test-setup`). It doesn't run the Docker-backed benches (`postgres`, `pipeline`, `cases`) or `just review-ab`, which takes its image from `--pg`. A leg runs in one job, about 25 minutes.
- **When.** Nightly and on demand (`workflow_dispatch`). Never on a PR by itself, never a required check. To run it for a PR, dispatch it on the PR's branch. Its checks attach to the branch's head commit (the commit's checks page and the Actions tab), not to the PR's checks list:

  ```sh
  gh workflow run postgres-matrix.yml --ref <branch>
  ```

- **The summary** of each leg lists its failures, the tests that passed on a retry, and the tests that started a [pinned](#which-postgres) image instead of the leg's. The `ci` profile keeps passing output in its JUnit report for the binaries with a pinned test; `test_postgres_matrix.py` fails when a pinned test sits in a binary that isn't listed.
- **A failing nightly** opens or updates one issue, *Postgres matrix fails on a supported major* (label `area: ci-release`), naming each failing version and its tests with a link to the run. The next all-green nightly closes it. `.github/scripts/postgres-matrix.py` maintains it and touches only the newest issue with that title that the workflow's bot opened. A closed issue isn't reopened: the next failure opens a new one. Older bot issues with the same title, and anyone else's, are left alone. A dispatched run reports through its checks only.
- **A failing `plan` job** (it reads the tags) writes no issue; the failed run shows in the Actions tab.

15 and 17 aren't tested: the oldest, the default and the newest catch what differs between majors for less than half the cost of five legs. To test another major, add its tag to `TESTED_TAGS`; the workflow reads its legs from `cargo run -q -p flusso-test-postgres -- matrix`. To run one leg locally, a package at a time:

```sh
FLUSSO_TEST_PG_TAG=18-alpine cargo nextest run --profile ci --run-ignored all -p flusso-engine
git checkout libs/2-adapters/source-postgres/benches/fixtures/pgoutput.bin   # record_pgoutput re-records it
```

## Special guards

- **Env-var tests are process-isolated.** The adapters' `config_env` tests mutate the override variables (`SOURCE_POSTGRES_CONNECTION_URL`, `<SINK>_OPENSEARCH_*`); nextest gives each test a process, and each test touches only variables named after its own sink. Under plain `cargo test` the Postgres one is a single sequential test for that reason.
- **Format freeze.** `golden_lock.rs` and `compat.rs`; see [The config layer](config-layer.md#the-freeze).
- **Generated artifacts.** A CLI unit test regenerates the `flusso.toml` editor schema and the adapters' Reference tables and fails when the committed copies differ; `just schema-gen` refreshes them. What the schemas decide is checked apart: see [The editor schemas](#the-editor-schemas). The derive's own error messages are pinned with trybuild in `libs/0-kernel/derive/tests/ui/`.
- **Fuzzing.** The one target drives the crate-private pgoutput decoder through the `fuzzing` feature. Contract: never panic on arbitrary bytes; `Err` is correct. Needs nightly and `cargo-fuzz`.
- **Agent docs paths.** `apps/cli/tests/agent_docs_paths.rs` asserts every repo path named under `plugin/**` and `.claude/commands/**` exists.
- **Designer.** A proptest round-trip (`apps/design/tests/roundtrip.rs`: random `IndexSchema` through codegen, parse, convert, identity) plus the CI job: Prettier, type-aware ESLint, an i18n completeness check, and a dist-drift guard that the committed SPA matches a fresh build.
- **Web colours.** The designer and the dashboard share one palette, in `packages/ui/src/theme.css`, in three layers: scales (`--<hue>-<step>`, 50–950, `oklch()`), named only where a token is defined; semantic tokens (`--bg`, `--panel`, `--row-hover`, `--danger-border`, …), one step per theme, the only colours a component names; and the Tailwind colours over them (Tailwind's own are switched off, so `bg-red-500` doesn't build). No colour is made by transparency: no `bg-muted/50`, no `rgba()`/`hsla()`/`color-mix()` or alpha colour, no `opacity` to tint. A tint is its own step. A whole element faded for a state (disabled, stale) may use `opacity` with a `colours: state fade` comment on that line; the see-through `--overlay` and `--shadow-*` are defined in `theme.css` and nowhere else. `packages/ui/scripts/check-colours.mjs` (`npm run check:colours -w packages/ui`) fails on any other see-through form in the package or an app, and on a `var(--x)` colour no stylesheet defines; `palette.test.mjs` pins every step and token. `npm test` in `packages/ui` runs both, in each frontend's CI job.
- **Trybuild UI tests** in `flusso-query-derive` compare exact compiler diagnostics, which is why `rust-toolchain.toml` pins the channel. Re-bless after a bump with `TRYBUILD=overwrite cargo test -p flusso-query-derive`.

## The editor schemas

Two schemas give editors completion and errors: `libs/1-config/config.schema.json` for `flusso.toml` (generated from the adapters' config structs) and `libs/1-config/index.schema.yml` for `*.schema.yml` (written by hand). An editor trusts them, so each must agree with what flusso loads. Two suites hold that, one per schema, over the shared `dev/schema-check` crate (`flusso-schema-check`, unpublished, a dev-dependency only):

| Schema | Suite | Run it |
| --- | --- | --- |
| `config.schema.json` | `apps/cli/src/commands/schema_cmd/suite.rs` (beside the adapter registry) | `cargo nextest run -p flusso-cli -E 'test(~schema_cmd::suite::)'` |
| `index.schema.yml` | `libs/1-config/tests/index_schema.rs` | `cargo nextest run -p flusso-config -E 'binary(index_schema)'` |

Both need no Docker; the config suite takes about a second; the index suite takes about 40 seconds under nextest, which runs its tests side by side, and about a minute under `cargo test`, which runs this binary's slow tests one after another on a loaded machine. Each checks the same things:

- **The schema loads.** It is valid draft-07, every `$ref` resolves inside it, and every `default` and example passes the sub-schema it sits in.
- **Every file is accounted for.** The suite lists the repository's files with git (tracked and untracked, ignored ones left out, so it needs a git checkout) and takes every `flusso.toml`-shaped `.toml` (or `*.schema.yml`) file and every `toml` (or `yaml`) block in a Markdown file other than a `CHANGELOG.md` (the bump pull request writes those, and a change to one runs no test). A file, or a block that is a whole document, must load in flusso; one that doesn't fails the test unless `REFUSED_ON_PURPOSE` names it with a reason (the designer's crash-recovery fixtures, a command template holding `$1`). A block that is only part of a document is completed with the keys it leaves out and counted. The suite prints the counts and fails on an empty corpus.
- **It refuses nothing flusso accepts.** The schema must pass every document the corpus kept.
- **It refuses what flusso refuses.** Every accepted document is changed in one place at a time, and flusso's verdict on the result is compared with the schema's. Every mutation of every document is compared; nothing is sampled or capped. The mutations: an unknown key at each level; each key of every other field kind added; each key removed; each value replaced with a boolean, an integer, a string, an empty list, an empty table and, in YAML, `null` (and each key written empty); each table under the root rewritten as the list of its values, in the order the loader reads its keys (serde reads a struct from a list, field by field); each enumerated value swapped for every other token the schema knows and for an unknown one; each name in capitals, padded with each kind of whitespace, with a dot, a `$`, a leading digit, a space inside, empty, and at and past its length limit; each string blank in each kind of whitespace (a space, a tab, U+0085, U+3000, and U+FEFF, which Rust's `trim` keeps), and holding a carriage return, a line feed and `=>`; each number at, just inside and just outside every bound the schema states and each integer width's edge, as a fraction and as a whole float; each list one item shorter, one longer, longer by its first item in capitals, and with its first item replaced by a list and by `null`.
- **It tries what only the loader knows.** A schema can't be mutated towards a key it doesn't declare, so the suite asks the loader: its refusal of an unknown key lists the keys it reads at that level, and each one the schema leaves out is added as a string and as `null`. The same way the index suite takes every type name from the loader's refusal of an unknown one and writes each wherever a type is enumerated, and adds the key the parser injects itself (`field`); the config suite adds the index settings flusso owns (`IndexSettings::owned`).
- **The hand-written patterns are the loader's.** The index suite runs the identifier and field-name patterns against the newtypes character by character and length by length, and the "not blank" pattern of a variant, a script and a raw filter against Rust's `trim`. Neither schema writes a class shorthand (`\s`, `\d`, `\w`, `\b`): engines disagree on them, and a test refuses one.
- **Every option is in it.** Each field of each adapter's config struct, and of each per-index options struct, is a property of the schema, and a secret passes as a literal and as `{ env = "VAR" }`. (`schema_drift.rs` does the same for the index schema's enumerated sets.)

flusso's verdict is the real loader's: the config suite writes each config beside a stub schema and calls `config::load`, then validates it against the adapters, as `flusso check --offline` does.

A mutation the two disagree on fails the test, with one exception each way, both listed in the suite with a reason:

- `GAPS`: flusso refuses, the schema accepts. An entry is a pattern over mutation ids and a phrase flusso's refusal must hold (`saying`), so a mutation refused for another reason is not covered, and a rule the schema does state (a `minimum` beside a comparison between two keys) still fails when it goes. For a rule a schema states badly or not at all, such as a comparison between two numbers, a sink name that must be declared elsewhere in the file, or the grammar of an aggregate expression. An unknown key, a wrong type and a missing key are never listed: fix the schema.
- `QUIRKS`: flusso loads, the schema refuses, and the schema is right. For input flusso reads by accident of its parser, such as an unquoted `true` read as a table name, or a table written as the list of its values (`filters: [[status, eq, paid]]`, `batch = [64, 10]`). Its `saying` is the schema's phrase.

An entry that matches nothing fails too, so neither list keeps a stale line, and so does one with no phrase. A property no accepted document sets has nothing to mutate, and the suite fails naming it: add it to a fixture (`apps/cli/tests/fixtures/schema/every-option.toml` for `flusso.toml`, `libs/1-config/tests/fixtures/schema/` for an index schema).

When a suite fails, fix the schema: the generator (`schema_cmd.rs`), the doc comment or attribute on the adapter's struct, a kernel type's `JsonSchema` impl, or `index.schema.yml`. The file formats are frozen, so the loader isn't the thing to change. `SCHEMA_CHECK_SHOW_ALL=1` prints every disagreement instead of the first few.

### How `index.schema.yml` is laid out

A field is one object whose type key (`keyword:`, `has_many:`, …) decides its other keys. The schema's `field` keeps every key in `properties`, so an editor completes them all, and states the rules beside them:

- `dependencies`, one entry per type key: the keys that kind takes (`propertyNames`), the ones it requires, and the ones that may not be `null` for it.
- `allOf`: the rules across keys (exactly one type key, `default` against `array`, an aggregate's `foreign_key` or `through`). They are `if`/`then` over `properties`, never a `not` or a `oneOf`, whose failures an editor reports without the rule's own message.

`filter` and `soft_delete` are `oneOf`s of whole shapes, not rules. Each rule carries an `errorMessage` where `yaml-language-server` shows one. It shows its own wording for a missing required key, a list too short, a repeated item and a value outside an enumeration, and for a field with no type key it names the first kind (`Missing property "text"`): a schema can't change those.

### Outside the suites

- **taplo.** The test parts export the accepted configs (`FLUSSO_SCHEMA_CORPUS_DIR`) and `.github/scripts/check-taplo.sh` lints them with a pinned `@taplo/cli` and the committed schema, then requires taplo to refuse a config with a made-up sink option. It fails on a missing or empty export unless the part's JUnit report shows the test that writes it didn't run. taplo refuses every file under a schema it can't load, which no Rust validator shows. The index schema has no such step: `yaml-language-server` has no lint command, only the editor protocol.
- **Published copies.** `pages.yml` runs `.github/scripts/check-published-schemas.py` over the schema tree before it deploys: a release whose `config.schema.json` names a definition it doesn't hold fails the deploy. The releases published that way before the check (0.16.0 to 0.19.2) are listed in the script and only warn; they stay as their tags have them.

A change to any `.toml`, `.yml` or Markdown file (a `CHANGELOG.md` aside) runs the two suites, since each reads them all: a docs-only pull request runs them and nothing else of the Rust tests, so a snippet the schema refuses fails there.

## Alert rules and the chart

CI's `alerts` job (not a required check) runs them; run them by hand when you touch `dev/prometheus/` or `deploy/helm/flusso/`. Nothing to install, the tools come from their Docker images:

```sh
bash .github/scripts/check-alerts.sh
```

It checks the dev Prometheus config as compose mounts it (every file under `rules/` is loaded, so the rule tests live in `dev/prometheus/tests/`), runs the rule unit tests, `helm lint`s the chart with the `PrometheusRule` on, and puts the chart's rendered rules through `promtool check rules`.

`flusso.rules.test.yml` holds the alert's cases: a stalled lane fires 5 minutes after passing 10, a sibling that keeps landing doesn't, a catch-up with 2 GiB of slot lag and lanes that keep landing doesn't, and the same lag behind a lane silent for over a minute fires on WAL. The two copies of the alerts (the dev rules and the chart's template) are kept equal by `.github/scripts/test_alert_rule_copies.py`, in the `scripts` job.

## Where this shows up

- [Releasing](releasing.md) for what a green build feeds.
- [Benchmarks](benchmarks.md) for the performance suite that runs beside these.
