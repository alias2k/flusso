#!/usr/bin/env bash
# Compare a base with the working tree with Postgres a network round trip away
# (issue #622): the `review-latency` label's job (review-latency.yml), also
# runnable by hand on Linux.
#
#   review-latency.sh <base> <out dir>
#
# For each round trip in REVIEW_LATENCY_RTTS (default "0 1 5" ms), Toxiproxy
# sits between flusso (or a bench) and Postgres:
#
# - Scenario: `flusso-bench --scenario reference --scale ci --pg-delay-ms R`,
#   the head's harness driving the base's and the head's release `flusso` in
#   turn, REVIEW_LATENCY_ROUNDS rounds (default 3), the side that goes first
#   alternating each round. Only flusso's sessions go through the proxy.
# - Component benches: `review-ab.sh <base> --pg-delay-ms R` over postgres,
#   cases and pipeline, REVIEW_LATENCY_BENCH_ROUNDS rounds (default 2),
#   REVIEW_LATENCY_FILTER cases (default a subset: at 5 ms `cases` takes
#   seconds per id).
#
# STEP=build builds both release binaries (the base in its own worktree and
# target dir), STEP=measure runs; unset, both. Past REVIEW_LATENCY_DEADLINE
# (epoch seconds) no new scenario round or component level starts; at
# REVIEW_LATENCY_STOP (epoch seconds) a run still going is killed and nothing
# more starts. notes.md says what was skipped or cut. review-latency-table.py
# turns <out> into Markdown, written to <out>/summary.md.
#
# Exits 1, once the summary is written, when a scenario run failed or
# review-ab.sh failed to set up (exit 2 or more); a run cut at the stop and
# review-ab.sh's own verdict (exit 1) don't fail it.
#
# REVIEW_LATENCY_REVIEW_AB names the review-ab.sh to run (tests).
set -euo pipefail

base=${1:?usage: review-latency.sh <base> <out dir>}
out=$(realpath -m "${2:?usage: review-latency.sh <base> <out dir>}")
rtts=${REVIEW_LATENCY_RTTS:-0 1 5}
rounds=${REVIEW_LATENCY_ROUNDS:-3}
bench_rounds=${REVIEW_LATENCY_BENCH_ROUNDS:-2}
filter=${REVIEW_LATENCY_FILTER:-'^(baseline/select_1|resolve/.*|build/.*|root/(keyless|composite_key|wide_composite_key|hash_composite)|key/int|change/item_update|change_burst/.*)$'}
deadline=${REVIEW_LATENCY_DEADLINE:-0}
stop=${REVIEW_LATENCY_STOP:-0}
step=${STEP:-all}

scripts=$(cd "$(dirname "$0")" && pwd)
review_ab=${REVIEW_LATENCY_REVIEW_AB:-$scripts/review-ab.sh}
head_tree=$(git rev-parse --show-toplevel)
base_sha=$(git rev-parse --verify "$base^{commit}")
work=${RUNNER_TEMP:-${TMPDIR:-/tmp}}/review-latency
head_target=$(realpath -m "${CARGO_TARGET_DIR:-$head_tree/target}")
base_tree=$work/base
base_target=$work/base-target
mkdir -p "$out" "$work"

log() { echo "[$(date -u +%H:%M:%S)] $*" >&2; }
past_deadline() { [ "$deadline" -gt 0 ] && [ "$(date +%s)" -gt "$deadline" ]; }
past_stop() { [ "$stop" -gt 0 ] && [ "$(date +%s)" -ge "$stop" ]; }
failed=0

# Run "$@" killed at the stop (exit 124, or 137 if it ignored the TERM).
bounded() {
  if [ "$stop" -le 0 ]; then
    "$@"
    return
  fi
  local left=$((stop - $(date +%s)))
  ((left > 0)) || left=1
  timeout --kill-after=30 "$left" "$@"
}
cut() { [ "$1" -eq 124 ] || [ "$1" -eq 137 ]; }

build() {
  log "building the head's flusso and flusso-bench"
  (cd "$head_tree" && CARGO_TARGET_DIR=$head_target cargo build --release --locked -p flusso-cli -p flusso-bench)
  if [ -d "$base_tree" ]; then
    git -C "$head_tree" worktree remove --force "$base_tree"
  fi
  git -C "$head_tree" worktree add -q --detach "$base_tree" "$base_sha"
  if [ ! -d "$base_target/release" ] && [ -d "$head_target/release" ]; then
    mkdir -p "$base_target"
    cp -a --reflink=auto "$head_target/release" "$base_target/release"
  fi
  log "building the base's flusso (${base_sha:0:12})"
  (cd "$base_tree" && CARGO_TARGET_DIR=$base_target cargo build --release --locked -p flusso-cli)
}

opensearch=review-latency-os-$$
os_url=
start_opensearch() {
  docker run -d --name "$opensearch" -p 127.0.0.1::9200 \
    -e discovery.type=single-node -e DISABLE_SECURITY_PLUGIN=true -e DISABLE_INSTALL_DEMO_CONFIG=true \
    -e action.destructive_requires_name=false -e OPENSEARCH_JAVA_OPTS="-Xms1g -Xmx1g" \
    opensearchproject/opensearch:2 >/dev/null
  os_url=http://127.0.0.1:$(docker port "$opensearch" 9200 | head -1 | sed 's/.*://')
  local until=$((SECONDS + 240))
  until curl -sf "$os_url/_cluster/health" >/dev/null; do
    ((SECONDS < until)) || { echo "error: OpenSearch did not start" >&2; exit 1; }
    sleep 1
  done
}
cleanup() { docker rm -f "$opensearch" >/dev/null 2>&1 || true; }

scenarios() {
  local round rtt side sides dir started status bin
  start_opensearch
  for round in $(seq 1 "$rounds"); do
    if [ "$round" -gt 1 ] && past_deadline; then
      echo "- Scenario round $round and later skipped: out of time." >>"$out/notes.md"
      break
    fi
    sides="base head"
    [ $((round % 2)) -eq 1 ] || sides="head base"
    for rtt in $rtts; do
      for side in $sides; do
        if past_stop; then
          echo "- Scenario from round $round, RTT $rtt ms, $side on skipped: stopped." >>"$out/notes.md"
          cleanup
          return
        fi
        dir=$out/scenario/rtt$rtt/$side-$round
        mkdir -p "$dir"
        curl -sf -X DELETE "$os_url/_all" >/dev/null || true
        log "reference/ci · $side · round $round · RTT $rtt ms"
        started=$SECONDS
        bin=$head_target/release/flusso
        [ "$side" = head ] || bin=$base_target/release/flusso
        status=0
        BENCH_OS_URL=$os_url bounded "$head_target/release/flusso-bench" --scenario reference --scale ci \
          --flusso-bin "$bin" --pg-delay-ms "$rtt" --out "$dir" >"$dir/stdout.log" 2>"$dir/stderr.log" ||
          status=$?
        if cut "$status"; then
          echo "- Scenario round $round, RTT $rtt ms, $side: cut at the stop." >>"$out/notes.md"
          : >"$dir/cut"
        elif [ "$status" -ne 0 ]; then
          log "warning: the run failed (see $dir/stderr.log)"
          failed=1
        fi
        log "  took $((SECONDS - started)) s"
      done
    done
  done
  cleanup
}

components() {
  local rtt status log_file results
  mkdir -p "$out/components"
  for rtt in $rtts; do
    if past_deadline || past_stop; then
      echo "- Component benches at RTT $rtt ms and above skipped: out of time." >>"$out/notes.md"
      break
    fi
    log "component benches at RTT $rtt ms"
    log_file=$out/components/rtt$rtt.log
    status=0
    bounded "$review_ab" "$base_sha" --pg-delay-ms "$rtt" --rounds "$bench_rounds" --filter "$filter" \
      >"$log_file" 2>&1 || status=$?
    if cut "$status"; then
      echo "- Component benches at RTT $rtt ms: cut at the stop." >>"$out/notes.md"
    elif [ "$status" -ge 2 ]; then
      failed=1
    fi
    results=$(sed -n 's/^Criterion output: //p' "$log_file" | tail -1)
    if [ -n "$results" ] && compgen -G "$results/pg*/table.md" >/dev/null; then
      { cat "$results"/pg*/table.md | grep -v '^status ' || true; } >"$out/components/rtt$rtt.md"
      cp -R "$results" "$out/components/rtt$rtt"
    else
      { echo "review-ab.sh exited $status:"; echo; echo '```'; tail -40 "$log_file"; echo '```'; } >"$out/components/rtt$rtt.md"
    fi
  done
}

measure() {
  : >"$out/notes.md"
  scenarios
  components
  python3 "$scripts/review-latency-table.py" "$out" >"$out/summary.md"
  if [ "$failed" -ne 0 ]; then
    echo "error: a run failed; the summary says which" >&2
    exit 1
  fi
}

trap cleanup EXIT
case $step in
  build) build ;;
  measure) measure ;;
  all)
    build
    measure
    ;;
  *) echo "error: STEP is build, measure or unset" >&2; exit 2 ;;
esac
