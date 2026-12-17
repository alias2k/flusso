#!/usr/bin/env bash
# Throwaway experiment (never merged): what #620 changes once Postgres is a
# network round trip away. Base and head are built in their own trees and
# target dirs; Toxiproxy sits between flusso (or a bench) and Postgres and
# adds a latency toxic of RTT/2 per direction (whole milliseconds: Toxiproxy's
# unit, so 1 ms is 1 ms downstream only and 5 ms is 2 up + 3 down).
#
#   latency-ab.sh <base sha> <head sha> <out dir>
#
# Env: LATENCIES (default "0 1 5"), ROUNDS (default 2), DEADLINE_EPOCH (stop
# starting new scenario rounds after it).
set -euo pipefail

base_sha=${1:?base sha}
head_sha=${2:?head sha}
out=$(realpath -m "${3:?out dir}")
latencies=${LATENCIES:-0 1 5}
rounds=${ROUNDS:-3}
deadline=${DEADLINE_EPOCH:-0}
summary=${GITHUB_STEP_SUMMARY:-/dev/stderr}
repo=$(git rev-parse --show-toplevel)
work=${RUNNER_TEMP:-/tmp}/latency-ab
mkdir -p "$out" "$work"

base_tree=$work/base
head_tree=$repo
base_target=$work/base-target
head_target=${CARGO_TARGET_DIR:-$repo/target}
PG_IMAGE=postgres:16-alpine
TOXI_IMAGE=ghcr.io/shopify/toxiproxy:2.9.0
OS_IMAGE=opensearchproject/opensearch:2
TOXI=http://127.0.0.1:8474
PROXY_PORT=15432

log() { echo "[$(date -u +%H:%M:%S)] $*" >&2; }

# ── trees ─────────────────────────────────────────────────────────────────────
prepare_trees() {
  # The checkout is the head commit plus this experiment's two files.
  git -C "$repo" diff --stat "$head_sha" HEAD >&2
  git -C "$repo" worktree add -q --detach "$base_tree" "$base_sha"
  # Head's bench sources over the base, as review-ab does: the same cases,
  # measured against each side's library.
  for f in libs/2-adapters/source-postgres/benches/cases.rs \
    libs/2-adapters/source-postgres/benches/postgres.rs \
    libs/2-engine/benches/pipeline.rs; do
    git -C "$repo" show "$head_sha:$f" >"$base_tree/$f"
  done
  # A 5 ms round trip makes a per-id case take seconds per iteration: ten
  # samples per case on both sides.
  for tree in "$base_tree" "$head_tree"; do
    sed -i 's/group.sample_size(20);/group.sample_size(10);/' \
      "$tree/libs/2-adapters/source-postgres/benches/cases.rs"
  done
  # flusso-bench (head's) gives flusso the proxied URL and keeps its own
  # seeding, writers and probes on the direct one.
  python3 - "$head_tree/dev/bench/src/main.rs" <<'PY'
import sys
path = sys.argv[1]
text = open(path).read()
old = "workdir.path(),\n        &services.pg_url,"
new = ("workdir.path(),\n        &std::env::var(\"LATENCY_FLUSSO_PG_URL\")"
       ".unwrap_or_else(|_| services.pg_url.clone()),")
assert text.count(old) == 1, "spawn call not found"
open(path, "w").write(text.replace(old, new))
PY
}

# bench_exe <tree> <target> <package> <bench>: build it, print its path.
bench_exe() {
  (cd "$1" && CARGO_TARGET_DIR=$2 cargo bench --no-run -p "$3" --bench "$4" --message-format=json 2>/dev/null) |
    jq -r 'select(.reason == "compiler-artifact" and .target.kind == ["bench"] and .executable != null) | .executable' |
    tail -1
}

build_side() { # build_side <name> <tree> <target>
  local name=$1 tree=$2 target=$3
  log "building $name (release flusso)"
  (cd "$tree" && CARGO_TARGET_DIR=$target cargo build --release --locked -p flusso-cli ${4:+-p flusso-bench})
  echo "$target/release/flusso" >"$work/$name.flusso"
  log "building $name benches"
  (cd "$tree" && CARGO_TARGET_DIR=$target cargo bench --no-run --locked -p flusso-source-postgres --bench postgres --bench cases)
  (cd "$tree" && CARGO_TARGET_DIR=$target cargo bench --no-run --locked -p flusso-engine --bench pipeline)
  bench_exe "$tree" "$target" flusso-source-postgres postgres >"$work/$name.postgres"
  bench_exe "$tree" "$target" flusso-source-postgres cases >"$work/$name.cases"
  bench_exe "$tree" "$target" flusso-engine pipeline >"$work/$name.pipeline"
  for b in flusso postgres cases pipeline; do
    [ -x "$(cat "$work/$name.$b")" ] || { echo "error: no $b executable for $name" >&2; exit 1; }
    log "$name $b: $(cat "$work/$name.$b")"
  done
}

# ── services ──────────────────────────────────────────────────────────────────
pg_ip=
start_pg() { # start_pg <name>
  docker rm -f "$1" >/dev/null 2>&1 || true
  docker run -d --name "$1" -e POSTGRES_PASSWORD=postgres "$PG_IMAGE" \
    -c wal_level=logical -c max_wal_senders=20 -c max_replication_slots=20 -c max_connections=300 >/dev/null
  local until=$((SECONDS + 120))
  until docker exec "$1" pg_isready -U postgres -h 127.0.0.1 -q 2>/dev/null; do
    ((SECONDS < until)) || { echo "error: Postgres did not start" >&2; exit 1; }
    sleep 0.5
  done
  sleep 1
  pg_ip=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$1")
  curl -sf -X POST "$TOXI/proxies/pg" -d "{\"upstream\":\"$pg_ip:5432\"}" >/dev/null
}

start_toxiproxy() {
  docker run -d --name toxi --network host "$TOXI_IMAGE" -host=127.0.0.1 -port=8474 >/dev/null
  local until=$((SECONDS + 60))
  until curl -sf "$TOXI/version" >/dev/null; do
    ((SECONDS < until)) || { echo "error: toxiproxy did not start" >&2; exit 1; }
    sleep 0.5
  done
  curl -sf -X POST "$TOXI/proxies" \
    -d "{\"name\":\"pg\",\"listen\":\"127.0.0.1:$PROXY_PORT\",\"upstream\":\"127.0.0.1:5432\",\"enabled\":true}" >/dev/null
}

set_latency() { # set_latency <rtt ms>
  local rtt=$1 up down
  curl -s -X DELETE "$TOXI/proxies/pg/toxics/lat_up" >/dev/null || true
  curl -s -X DELETE "$TOXI/proxies/pg/toxics/lat_down" >/dev/null || true
  up=$((rtt / 2))
  down=$((rtt - up))
  if [ "$up" -gt 0 ]; then
    curl -sf -X POST "$TOXI/proxies/pg/toxics" \
      -d "{\"name\":\"lat_up\",\"type\":\"latency\",\"stream\":\"upstream\",\"toxicity\":1.0,\"attributes\":{\"latency\":$up,\"jitter\":0}}" >/dev/null
  fi
  if [ "$down" -gt 0 ]; then
    curl -sf -X POST "$TOXI/proxies/pg/toxics" \
      -d "{\"name\":\"lat_down\",\"type\":\"latency\",\"stream\":\"downstream\",\"toxicity\":1.0,\"attributes\":{\"latency\":$down,\"jitter\":0}}" >/dev/null
  fi
  log "latency: RTT $rtt ms (upstream $up ms, downstream $down ms)"
}

# measure_rtt <rtt>: pgbench SELECT 1 over the proxy and direct.
measure_rtt() {
  local direct proxied
  direct=$(docker run --rm --network host -e PGPASSWORD=postgres "$PG_IMAGE" sh -c \
    "echo 'SELECT 1;' >/tmp/s.sql; pgbench -h $pg_ip -p 5432 -U postgres -n -c1 -T5 -f /tmp/s.sql postgres" 2>&1 |
    sed -n 's/^latency average = //p')
  proxied=$(docker run --rm --network host -e PGPASSWORD=postgres "$PG_IMAGE" sh -c \
    "echo 'SELECT 1;' >/tmp/s.sql; pgbench -h 127.0.0.1 -p $PROXY_PORT -U postgres -n -c1 -T5 -f /tmp/s.sql postgres" 2>&1 |
    sed -n 's/^latency average = //p')
  echo "| $1 | $direct | $proxied |" >>"$out/rtt.md"
  log "SELECT 1 at RTT $1: direct $direct, proxied $proxied"
}

start_opensearch() {
  docker run -d --name os -p 127.0.0.1:9200:9200 \
    -e discovery.type=single-node -e DISABLE_SECURITY_PLUGIN=true -e DISABLE_INSTALL_DEMO_CONFIG=true \
    -e action.destructive_requires_name=false -e OPENSEARCH_JAVA_OPTS="-Xms1g -Xmx1g" \
    "$OS_IMAGE" >/dev/null
  local until=$((SECONDS + 240))
  until curl -sf http://127.0.0.1:9200/_cluster/health >/dev/null; do
    ((SECONDS < until)) || { echo "error: OpenSearch did not start" >&2; exit 1; }
    sleep 1
  done
}

empty_opensearch() {
  curl -sf -X DELETE 'http://127.0.0.1:9200/_all' >/dev/null || true
}

# ── component benches ────────────────────────────────────────────────────────
db=0
run_bench() { # run_bench <rtt> <side> <bench> <filter>
  local rtt=$1 side=$2 bench=$3 filter=$4 exe dir pkgdir
  exe=$(cat "$work/$side.$bench")
  db=$((db + 1))
  docker exec bpg psql -U postgres -qc "CREATE DATABASE r$db" >/dev/null
  empty_opensearch
  case $bench in
  pipeline) pkgdir=libs/2-engine ;;
  *) pkgdir=libs/2-adapters/source-postgres ;;
  esac
  local tree=$head_tree
  [ "$side" = base ] && tree=$base_tree
  dir=$out/criterion/rtt$rtt/$side/$bench
  mkdir -p "$dir"
  log "── $bench · $side · RTT $rtt ms"
  local started=$SECONDS
  (cd "$tree/$pkgdir" &&
    REVIEW_AB_PG_URL=postgres://postgres:postgres@127.0.0.1:$PROXY_PORT/r$db \
      REVIEW_AB_OS_URL=http://127.0.0.1:9200 CRITERION_HOME=$dir \
      "$exe" --bench --noplot --save-baseline run "$filter" >"$dir/stdout.log" 2>"$dir/stderr.log") ||
    log "warning: $bench $side at RTT $rtt exited $? (see $dir/stderr.log)"
  log "   took $((SECONDS - started)) s"
  docker exec bpg psql -U postgres -qc "DROP DATABASE r$db WITH (FORCE)" >/dev/null || true
}

component_benches() {
  start_pg bpg
  for rtt in $latencies; do
    set_latency "$rtt"
    measure_rtt "$rtt"
    for side in base head; do
      run_bench "$rtt" "$side" postgres '^(baseline/select_1|resolve/related_table|build/.*)$'
      run_bench "$rtt" "$side" cases '^(root/(keyless|composite_key|wide_composite_key|hash_composite)|key/int)$'
      run_bench "$rtt" "$side" pipeline '^(change/item_update|change_burst/.*)$'
    done
    python3 - "$out" "$rtt" >>"$out/components.md" <<'PY'
import json, os, sys
out, rtt = sys.argv[1], sys.argv[2]
def load(side):
    found = {}
    root = os.path.join(out, "criterion", f"rtt{rtt}", side)
    for bench in ("postgres", "cases", "pipeline"):
        for dirpath, _, files in os.walk(os.path.join(root, bench)):
            if os.path.basename(dirpath) == "run" and "estimates.json" in files:
                meta = json.load(open(os.path.join(dirpath, "benchmark.json")))
                est = json.load(open(os.path.join(dirpath, "estimates.json")))
                med = est["median"]
                found[(bench, meta["full_id"])] = (med["point_estimate"],
                    med["confidence_interval"]["lower_bound"], med["confidence_interval"]["upper_bound"])
    return found
def fmt(ns):
    if ns >= 1e9: return f"{ns/1e9:.3f} s"
    if ns >= 1e6: return f"{ns/1e6:.2f} ms"
    return f"{ns/1e3:.1f} µs"
base, head = load("base"), load("head")
print(f"\n### Component benches, RTT {rtt} ms (median, [95% CI of the median])\n")
print("| bench | case | base | head | change |")
print("| --- | --- | ---: | ---: | ---: |")
for key in sorted(set(base) | set(head)):
    b, h = base.get(key), head.get(key)
    bs = f"{fmt(b[0])} [{fmt(b[1])}–{fmt(b[2])}]" if b else "—"
    hs = f"{fmt(h[0])} [{fmt(h[1])}–{fmt(h[2])}]" if h else "—"
    ch = f"{(h[0]/b[0]-1)*100:+.1f}%" if b and h else "—"
    print(f"| {key[0]} | {key[1]} | {bs} | {hs} | {ch} |")
PY
    cat "$out/components.md" >"$out/components.snapshot.md"
  done
  docker rm -f bpg >/dev/null
}

# ── scenarios ─────────────────────────────────────────────────────────────────
run_scenario() { # run_scenario <rtt> <side> <round>
  local rtt=$1 side=$2 round=$3 dir
  dir=$out/scenario/rtt$rtt/$side-$round
  mkdir -p "$dir"
  start_pg spg
  empty_opensearch
  log "── reference/ci · $side · round $round · RTT $rtt ms"
  local started=$SECONDS
  BENCH_PG_URL=postgres://postgres:postgres@$pg_ip:5432/postgres \
    BENCH_OS_URL=http://127.0.0.1:9200 \
    LATENCY_FLUSSO_PG_URL=postgres://postgres:postgres@127.0.0.1:$PROXY_PORT/postgres \
    "$(cat "$work/head.bench")" --scenario reference --scale ci \
    --flusso-bin "$(cat "$work/$side.flusso")" --out "$dir" >"$dir/stdout.log" 2>"$dir/stderr.log" ||
    log "warning: scenario $side round $round at RTT $rtt failed (see $dir/stderr.log)"
  log "   took $((SECONDS - started)) s"
  docker rm -f spg >/dev/null
}

scenario_table() {
  python3 - "$out" >"$out/scenarios.md" <<'PY'
import json, os, sys, statistics
out = sys.argv[1]
root = os.path.join(out, "scenario")
rows = []
def resolve(summary, phase):
    for att in summary["phases"]["attribution"]:
        if att["phase"] != phase:
            continue
        rs = [r for r in att["stages"] if r.get("stage", r.get("labels", {}).get("stage")) == "resolve"]
        if not rs:
            return None
        busy = sum(r["busy_seconds"] for r in rs)
        batches = sum(r["batches"] for r in rs)
        return busy / att["wall_seconds"], (busy * 1000 / batches if batches else 0.0)
    return None
results = {}
for rtt_dir in sorted(os.listdir(root), key=lambda d: int(d[3:])):
    for run in sorted(os.listdir(os.path.join(root, rtt_dir))):
        side, rnd = run.rsplit("-", 1)
        path = os.path.join(root, rtt_dir, run, "reference-ci", "summary.json")
        rec = {"rtt": rtt_dir[3:], "side": side, "round": rnd}
        if not os.path.exists(path):
            rec["failed"] = True
        else:
            s = json.load(open(path))
            pts = {p["name"].rsplit("/", 1)[-1]: p["value"] for p in s["smaller"] + s["bigger"]}
            rec.update(pts)
            rec["resolve_trickle"] = resolve(s, "trickle")
            rec["resolve_burst"] = resolve(s, "burst")
            rec["drain_seconds"] = s["phases"].get("drain_seconds")
        rows.append(rec)
print("\n### reference/ci per run (flusso → Toxiproxy → Postgres; harness and probes direct)\n")
print("| RTT | side | round | p50 ms | p99 ms | drain changes/s | drain s | backfill docs/s | resolve busy/wall (trickle) | resolve busy/wall (burst) | resolve ms/batch (burst) | cpu s | peak RSS MiB |")
print("| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |")
def f(v, d=1):
    return "—" if v is None else f"{v:.{d}f}"
for r in rows:
    if r.get("failed"):
        print(f"| {r['rtt']} | {r['side']} | {r['round']} | failed |||||||||| |")
        continue
    rt, rb = r.get("resolve_trickle"), r.get("resolve_burst")
    print(f"| {r['rtt']} | {r['side']} | {r['round']} | {f(r.get('visible_latency_p50_ms'))} | {f(r.get('visible_latency_p99_ms'))} | "
          f"{f(r.get('drain_changes_per_s'),0)} | {f(r.get('drain_seconds'))} | {f(r.get('backfill_docs_per_s'),0)} | "
          f"{f(rt[0] if rt else None,2)} | {f(rb[0] if rb else None,2)} | {f(rb[1] if rb else None,2)} | "
          f"{f(r.get('cpu_seconds'))} | {f(r.get('peak_rss_mib'),0)} |")
print("\n### reference/ci, mean over rounds (head vs base)\n")
print("| RTT | metric | base | head | change | base runs | head runs |")
print("| ---: | --- | ---: | ---: | ---: | --- | --- |")
metrics = [("visible_latency_p50_ms", "visible p50 ms", 1), ("visible_latency_p99_ms", "visible p99 ms", 1),
           ("drain_changes_per_s", "drain changes/s", 0), ("backfill_docs_per_s", "backfill docs/s", 0)]
for rtt in sorted({r["rtt"] for r in rows}, key=int):
    for key, label, d in metrics:
        vals = {}
        for side in ("base", "head"):
            vals[side] = [r[key] for r in rows if r["rtt"] == rtt and r["side"] == side and key in r]
        if not vals["base"] or not vals["head"]:
            continue
        b, h = statistics.mean(vals["base"]), statistics.mean(vals["head"])
        print(f"| {rtt} | {label} | {b:.{d}f} | {h:.{d}f} | {(h/b-1)*100:+.1f}% | "
              f"{', '.join(f'{v:.{d}f}' for v in vals['base'])} | {', '.join(f'{v:.{d}f}' for v in vals['head'])} |")
PY
}

scenarios() {
  local round rtt side
  for round in $(seq 1 "$rounds"); do
    if [ "$round" -gt 1 ] && [ "$deadline" -gt 0 ] && [ "$(date +%s)" -gt "$deadline" ]; then
      log "deadline passed: no round $round"
      echo "Round $round skipped: out of time." >>"$out/notes.md"
      break
    fi
    for rtt in $latencies; do
      set_latency "$rtt"
      # Alternate the order between rounds.
      if [ $((round % 2)) -eq 1 ]; then sides="base head"; else sides="head base"; fi
      for side in $sides; do
        run_scenario "$rtt" "$side" "$round"
        scenario_table || true
      done
    done
  done
}

cleanup() { docker rm -f toxi os bpg spg >/dev/null 2>&1 || true; }
trap cleanup EXIT

step=${STEP:-all}
case $step in
build)
  prepare_trees
  if [ ! -d "$base_target" ] && [ -d "$head_target" ]; then
    log "seeding the base target dir from the restored cache"
    cp -a "$head_target" "$base_target"
  fi
  build_side head "$head_tree" "$head_target" with-bench
  echo "$head_target/release/flusso-bench" >"$work/head.bench"
  build_side base "$base_tree" "$base_target"
  ;;
measure)
  echo "| RTT (ms) | SELECT 1 direct | SELECT 1 through Toxiproxy |" >"$out/rtt.md"
  echo "| ---: | ---: | ---: |" >>"$out/rtt.md"
  : >"$out/components.md"
  start_toxiproxy
  start_opensearch
  component_benches
  scenarios
  scenario_table
  ;;
esac
