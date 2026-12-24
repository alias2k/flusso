# flusso dev task runner.
#
# Requires `just` (https://just.systems):  cargo install just --locked
# Run `just` with no arguments to list every recipe.
#
# Recipes assume the dev stack in docker-compose.yml and the host toolchain.
# Override any variable on the CLI, e.g.  `just config=other.toml check`.

set shell := ["bash", "-c"]

config          := "dev/flusso.toml"
public_address  := "127.0.0.1:9464"
private_address := "127.0.0.1:9465"
db_url          := "postgres://postgres:postgres@127.0.0.1:5432/flusso"
prom      := "127.0.0.1:9090"

# Show the menu when run with no recipe.
default:
    @just --list

# Point git at the version-controlled hooks (run once after cloning).
setup:
    git config core.hooksPath .githooks
    @echo "core.hooksPath set to .githooks"

# ── dev stack (Docker) ───────────────────────────────────────────────────────

# Bring up Postgres + OpenSearch + Dashboards + Prometheus + Grafana (waits for healthy).
up:
    docker compose up -d --wait

# Stop the stack, keeping data volumes.
down:
    docker compose down

# `just reset db` recreates only the database (re-seeds Postgres); leaves the
# rest running. Volume names are explicit/compose-scoped — no cross-project grep.
# Reset the dev stack: `just reset` wipes all volumes + re-seeds; `reset db` = DB only.
reset target="all":
    #!/usr/bin/env bash
    set -euo pipefail
    case "{{target}}" in
      all)
        docker compose down -v
        docker compose up -d --wait
        ;;
      db)
        docker compose rm -sf postgres
        docker volume rm flusso_flusso-pgdata 2>/dev/null || true
        docker compose up -d --wait postgres
        ;;
      *)
        echo "unknown reset target '{{target}}' — use 'all' (default) or 'db'" >&2
        exit 1
        ;;
    esac

# Show stack status.
ps:
    docker compose ps

# Follow logs for all services, or one: `just logs prometheus`.
logs *svc:
    docker compose logs -f {{svc}}

# Self-contained demo: flusso running *inside* the cluster (no host toolchain).
demo:
    docker compose -f docker-compose.yml -f docker-compose.demo.yml up --build

# Open the Grafana dashboard.
grafana:
    open http://localhost:3000

# ── flusso CLI (host) ─────────────────────────────────────────────────────────

# Validate config + schemas against the database; prints the typed mapping.
check: up
    cargo run -- check --config {{config}}

# Validate config + schemas without a database.
check-offline:
    cargo run -- check --config {{config}} --offline

# Bring the stack up, then backfill + follow live changes; serves /status + /metrics.
run: up
    cargo run -- run --config {{config}} --public-address {{public_address}}

# Bring the stack up, then backfill + follow live changes; serves /status + /metrics.
help:
    cargo run -- help

# Same as `run` but skip the backfill (resume live capture only).
run-live: up
    cargo run -- run --config {{config}} --public-address {{public_address}} --skip-backfill

# Bring the stack up, then open the visual schema designer at http://127.0.0.1:7700
# (introspects the dev Postgres, edits dev/*.schema.yml + dev/flusso.toml live).
design: up
    cargo run -p flusso-design -- --config {{config}}

# Hot-reload dev for the designer UI: runs the backend (JSON API on :7700) plus
# the Vite dev server (the SPA with HMR, proxying /api → :7700). Edit anything
# under apps/design/frontend/src or packages/ui/src and the browser updates
# instantly — open the URL Vite prints (default http://localhost:5173). Ctrl-C
# stops both.
design-dev: up
    #!/usr/bin/env bash
    set -euo pipefail
    cargo run -p flusso-design -- --config {{config}} --no-open &
    backend=$!
    trap 'kill $backend 2>/dev/null || true' EXIT
    npm install && npm run dev -w apps/design/frontend

# Lint the designer frontend and the shared UI package (ESLint: TypeScript +
# react-hooks + react-refresh). `just design-lint fix` auto-fixes what it can.
design-lint fix="":
    npm run {{ if fix == "fix" { "lint:fix" } else { "lint" } }}

# Format the designer frontend and the shared UI package with Prettier.
# `just design-fmt check` only checks (what CI runs); bare `just design-fmt`
# rewrites in place.
design-fmt check="":
    npm run {{ if check == "check" { "format:check" } else { "format" } }}

# Check the designer's translations are complete (every UI string has a key in
# every locale catalog) and the shared UI package uses no key. Run after
# adding/changing any designer UI string.
design-i18n:
    npm run check:i18n

# Build the dashboard page, then serve it at http://127.0.0.1:8080 watching the dev stack's
# flusso (start it with `just run` in another terminal: public 9464, private 9465). The config is
# apps/dashboard/dashboard.example.toml; the built page (apps/dashboard/dist) is never committed.
dashboard:
    npm ci
    npm run build -w apps/dashboard/frontend
    cargo run -p flusso-dashboard -- --config apps/dashboard/dashboard.example.toml

# Measure the designer's backend test coverage (unit + integration + property).
# Needs cargo-llvm-cov: `cargo install cargo-llvm-cov` + `rustup component add llvm-tools-preview`.
coverage:
    cargo llvm-cov nextest -p flusso-design --html
    @echo "HTML report → target/llvm-cov/html/index.html"

# Serve the dev read API (axum, dev/search-api) over the synced indexes (:8080).
api: up
    cargo run -p flusso-dev-search-api

# Full dev suite: the sync engine + the axum search API together; Ctrl-C stops both.
dev: up
    #!/usr/bin/env bash
    set -euo pipefail
    cargo build -p flusso-cli -p flusso-dev-search-api
    trap 'kill 0 2>/dev/null' INT TERM EXIT
    cargo run -p flusso-dev-search-api &
    cargo run -p flusso-cli -- run --config {{config}} --public-address {{public_address}}

# Install the flusso CLI locally (into ~/.cargo/bin).
install:
    cargo install --path apps/cli --locked

# Compile config + schemas into a portable flusso.lock (no DB, no secrets baked in).
build-lock:
    cargo run -- build --config {{config}}

# Regenerate the artifacts rendered from the adapters' config declarations: the
# flusso.toml editor schema (libs/1-config/config.schema.json) and the Reference
# option tables (docs/src/reference/generated/). A CLI test fails when they drift.
schema-gen:
    cargo run -q -p flusso-cli -- schema config > libs/1-config/config.schema.json
    cargo run -q -p flusso-cli -- schema docs --out docs/src/reference/generated

# ── quality (mirrors CI) ───────────────────────────────────────────────────────

# Fast tests: unit + parse/convert, no external deps.
test:
    cargo nextest run --workspace

# Everything incl. the Postgres e2e tests (needs Docker; uses testcontainers).
test-all:
    cargo nextest run --workspace --run-ignored all

# Doctests (nextest does not run these).
doc:
    cargo test --doc --workspace

# Lint — workspace lints are strict; deliberately NOT --all-targets (see CLAUDE.md).
lint:
    cargo clippy --workspace

# Format every crate.
fmt:
    cargo fmt --all

# Check formatting without writing.
fmt-check:
    cargo fmt --all --check

# Full local CI gate: lint → e2e tests → doctests.
ci: lint test-all doc

# ── benchmarks (docs/src/contribute/benchmarks.md) ─────────────────────────────

# The in-process component benches (engine loop, pgoutput decode, resolve, document reader, sink render, script fields):
# no Docker, under two minutes. This is what gates a PR. Pass a name to save the
# results as a Criterion baseline for `just bench-compare`.
bench baseline="":
    #!/usr/bin/env bash
    set -euo pipefail
    if [ -n "{{baseline}}" ]; then
      .github/scripts/bench-in-process.sh "{{baseline}}"
    else
      cargo bench -p flusso-engine --bench engine
      cargo bench -p flusso-source-postgres --bench pgoutput --features bench
      cargo bench -p flusso-source-postgres --bench resolve --features bench
      cargo bench -p flusso-source-postgres --bench documents --features bench
      cargo bench -p flusso-sink-opensearch --bench render --features bench
      cargo bench -p flusso-script --bench scripted
    fi

# Compare two saved in-process baselines; fails past 10% slower (CI's first pass
# with `base` vs `pr`; CI then re-measures a breach, see bench-gate.sh).
# E.g. `just bench main` on main, `just bench pr` on the branch, then
# `just bench-compare main pr`.
bench-compare base cand:
    python3 .github/scripts/bench-compare.py target/criterion {{base}} {{cand}} 10

# The Docker-backed component benches (postgres build/resolve, opensearch bulk,
# the full pipeline) — attribution, a few minutes each.
bench-components:
    cargo bench -p flusso-source-postgres --bench postgres
    cargo bench -p flusso-source-postgres --bench cases
    cargo bench -p flusso-sink-opensearch --bench opensearch
    cargo bench -p flusso-engine --bench pipeline

# Compare the working tree with a base on the Docker-backed component benches
# (postgres, cases, pipeline): base and head alternate, 3 rounds each, on the
# Postgres versions asked for; a flagged case is re-run alone before it counts.
# Reuses a warm base build in ~/.cache/flusso/review-ab (`--clean` removes it).
# Never fetches: the base is origin/main as last fetched.
# E.g. `just review-ab`, `just review-ab main --pg 14,16,18 --bench cases --filter key/`.
[positional-arguments]
review-ab base="origin/main" *args:
    .github/scripts/review-ab.sh "$@"

# Same documents? Base and head build the `cases` roots' documents (`build`,
# `build_many` under 16 keys and 16+, a backfill); one row per index: a digest
# per side, same or differ, and a diff of a differing document. Exit 1 on a
# difference. Same warm build, lock and containers as review-ab.
# E.g. `just review-digest`, `just review-digest main --pg 14,18 --filter '^k_'`.
[positional-arguments]
review-digest base="origin/main" *args:
    .github/scripts/review-ab.sh --digest "$@"

# Same plans? Base and head run the `cases` roots at 1, 10 and 100 keys against
# a Postgres with pg_stat_statements and auto_explain, under plan_cache_mode
# auto and force_generic_plan; flags a plan made on every call, a changed root
# scan, lost partition pruning. Exit 1 on a flag.
# E.g. `just review-plans`, `just review-plans main --pg 14,16,18 --filter '^root/'`.
[positional-arguments]
review-plans base="origin/main" *args:
    .github/scripts/review-ab.sh --plans "$@"

# A scenario on the real binary: `just bench-scenario [reference|complex] [ci|default]`.
# Starts its own Postgres + OpenSearch containers (or uses BENCH_PG_URL /
# BENCH_OS_URL), builds a release flusso, writes target/bench/<scenario>-<scale>/.
bench-scenario scenario="reference" scale="ci":
    cargo run -p flusso-bench -- --scenario {{scenario}} --scale {{scale}} --out target/bench

# The memory budget still binds: a `reference` backfill at default scale with
# `max_built_mib = 64` and 4 builds must peak under 224 MiB of RSS (about 100
# MiB working set + 64 MiB + in-flight batches; unbounded it peaks near 350).
bench-budget:
    FLUSSO_MAX_BUILT_MIB=64 FLUSSO_BUILDS=4 FLUSSO_WRITES=4 cargo run -p flusso-bench -- --scenario reference --scale default --out target/bench/budget --max-peak-rss-mib 224

# Start-up on the real binary: time to `live` with each index declared `copies`
# times and the backfill skipped, fresh and on restart. Writes
# target/bench/<scenario>-startup/startup.json. The harness itself is a debug
# build; what it measures is the release flusso it builds, or FLUSSO_BIN.
bench-startup scenario="reference" copies="8" runs="3":
    cargo run -p flusso-bench -- --scenario {{scenario}} --startup {{copies}} --runs {{runs}} --out target/bench

# A backfill of many indexes of very different sizes on the real binary: when
# each index is seeded. Writes target/bench/backfill-sizes/sizes.json.
bench-backfill-sizes indexes="21" largest="200000" runs="3":
    cargo run -p flusso-bench -- --backfill-sizes {{indexes}} --largest {{largest}} --runs {{runs}} --out target/bench

# What a sparse live stream costs OpenSearch in refreshes and merges: after the
# backfill, single-row commits at each gap (ms), then in clumps, with no search
# sent to the indexes; a warm-up first, each reading settled past the indexes'
# refresh_interval. Writes target/bench/<scenario>-<scale>-trickle/trickle.{json,md}.
# By hand only; about 9 minutes at the defaults.
bench-trickle scenario="reference" scale="ci" gaps="200,2000,20000" changes="20":
    cargo run -p flusso-bench -- --scenario {{scenario}} --scale {{scale}} --trickle --trickle-gaps-ms {{gaps}} --trickle-changes {{changes}} --out target/bench

# ── load & observability ───────────────────────────────────────────────────────

# Soak: production-like load for N users (default 20000) that you watch live;
# needs `just run` going too. Not a benchmark — it produces no comparable number.
load users="20000": up
    ./scripts/bench-users.sh {{users}}

# Live pipeline status (phase, in-flight, slot lag, counters).
status:
    @curl -s http://{{public_address}}/status | python3 -m json.tool

# Raw Prometheus metrics exposition.
metrics:
    @curl -s http://{{public_address}}/metrics

# Backlog drain ETA, from the Prometheus recording rule.
eta:
    @curl -s "http://{{prom}}/api/v1/query?query=flusso:backlog_drain_eta_seconds" | python3 -c 'import sys,json; r=json.load(sys.stdin)["data"]["result"]; print(str(round(float(r[0]["value"][1])/60,1))+" min to drain" if r else "caught up (nothing draining)")'

# Open a psql shell on the dev database.
psql:
    psql "{{db_url}}"
