#!/usr/bin/env bash
# Issue #654: the backfill profile on one machine, laid out like a small
# production deployment. Everything is a container, pinned and memory-limited:
#
#   flusso-rig-opensearch  CPUs $OS_CPUS, 16 GiB, 8 GiB heap, memory locked
#   flusso-rig-postgres    CPUs $PG_CPUS, 16 GiB, tuned as a 16 GiB server
#   flusso-rig-flusso      CPUs $FLUSSO_CPUS, 4 GiB, this branch's `runtime` image
#   the harness            CPUs $DRIVER_CPUS (taskset)
#
#   rig.sh build                      the flusso image and the harness
#   rig.sh up                         start Postgres and OpenSearch
#   rig.sh seed <scenario> <factor>   seed once, VACUUM ANALYZE, CHECKPOINT
#   rig.sh run  <scenario> <rounds>   profile the backfill <rounds> times
#   rig.sh reset                      what `run` does between rounds
#   rig.sh status                     the rig's containers and what is seeded
#   rig.sh down                       remove the rig's containers, network, volumes
#
# `run` never reseeds: between rounds it stops flusso, drops its slot and
# publication, deletes its indexes and waits for both servers to settle.
# Results go under target/rig/<scenario>-<time>/, `profile.md` first.
# `PERF=1 rig.sh run …` adds one run under `sudo -n perf record`.
# `RIG_BENCH_ARGS` adds harness flags to every run (`--sink-set batch_size=2000`),
# `RIG_FLUSSO_DOCKER_ARGS` container flags to flusso's (`-e FLUSSO_WRITES=2`),
# `RIG_LABEL` a suffix to the results folder.
#
# Only containers, volumes and the network named flusso-rig-* are ever
# touched. Scenarios: reference, complex.

set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
RIG=$ROOT/dev/bench/rig
TABLE=$ROOT/.github/scripts/experiment-backfill-654.py

NET=flusso-rig
PG=flusso-rig-postgres
OS=flusso-rig-opensearch
FLUSSO=flusso-rig-flusso
PG_VOLUME=flusso-rig-pgdata
OS_VOLUME=flusso-rig-osdata
IMAGE=${RIG_IMAGE:-flusso-rig-flusso:latest}
PERF_IMAGE=flusso-rig-flusso:perf

OS_CPUS=${OS_CPUS:-0-3,12-15}
PG_CPUS=${PG_CPUS:-4-7,16-19}
FLUSSO_CPUS=${FLUSSO_CPUS:-8-9,20-21}
DRIVER_CPUS=${DRIVER_CPUS:-10-11,22-23}
PG_PORT=${PG_PORT:-35432}
OS_PORT=${OS_PORT:-39200}
SETTLE=${SETTLE:-15}

PG_IMAGE=postgres:$(sed -n 's/^pub const DEFAULT_TAG: &str = "\(.*\)";/\1/p' "$ROOT/dev/test-postgres/src/lib.rs")
OS_IMAGE=opensearchproject/opensearch:2
PG_URL=postgres://postgres:postgres@127.0.0.1:$PG_PORT/postgres
OS_URL=http://127.0.0.1:$OS_PORT
TARGET=${CARGO_TARGET_DIR:-$ROOT/target}
BENCH=$TARGET/release/flusso-bench

say() { printf '\033[1m[rig]\033[0m %s\n' "$*" >&2; }
die() { say "$*"; exit 1; }
exists() { docker container inspect "$1" >/dev/null 2>&1; }
pinned() { taskset -c "$DRIVER_CPUS" "$@"; }
psql() { docker exec -i "$PG" psql -U postgres -X -q -v ON_ERROR_STOP=1 "$@"; }

scenario_ok() {
  case "${1:-}" in reference | complex) ;; *) die "scenario must be reference or complex, got '${1:-}'" ;; esac
}

build() {
  say "building $IMAGE (the Dockerfile's runtime target)"
  docker build --target runtime -t "$IMAGE" "$ROOT"
  say "building the harness"
  (cd "$ROOT" && RUSTC_WRAPPER='' cargo build --release --locked -p flusso-bench)
}

up() {
  docker image inspect "$IMAGE" >/dev/null 2>&1 && [ -x "$BENCH" ] || build
  docker network inspect "$NET" >/dev/null 2>&1 || docker network create "$NET" >/dev/null
  if ! exists "$OS"; then
    say "starting $OS on CPUs $OS_CPUS"
    docker run -d --name "$OS" --network "$NET" \
      --cpuset-cpus "$OS_CPUS" --memory 16g --memory-swap 16g \
      --ulimit memlock=-1:-1 --ulimit nofile=65536:65536 \
      -e discovery.type=single-node \
      -e DISABLE_SECURITY_PLUGIN=true -e DISABLE_INSTALL_DEMO_CONFIG=true \
      -e bootstrap.memory_lock=true \
      -e "OPENSEARCH_JAVA_OPTS=-Xms8g -Xmx8g" \
      -v "$OS_VOLUME:/usr/share/opensearch/data" \
      -p "127.0.0.1:$OS_PORT:9200" \
      "$OS_IMAGE" >/dev/null
  fi
  if ! exists "$PG"; then
    say "starting $PG on CPUs $PG_CPUS"
    docker run -d --name "$PG" --network "$NET" \
      --cpuset-cpus "$PG_CPUS" --memory 16g --memory-swap 16g --shm-size 16g \
      -e POSTGRES_PASSWORD=postgres \
      -v "$PG_VOLUME:/var/lib/postgresql/data" \
      -p "127.0.0.1:$PG_PORT:5432" \
      "$PG_IMAGE" postgres \
      -c shared_buffers=4GB -c effective_cache_size=12GB \
      -c maintenance_work_mem=1GB -c work_mem=16MB \
      -c max_wal_size=8GB -c checkpoint_completion_target=0.9 \
      -c random_page_cost=1.1 -c effective_io_concurrency=200 \
      -c wal_level=logical -c max_wal_senders=10 -c max_replication_slots=10 \
      -c shared_preload_libraries=pg_stat_statements \
      -c pg_stat_statements.track_planning=on -c pg_stat_statements.max=10000 >/dev/null
  fi
  docker start "$OS" "$PG" >/dev/null
  wait_ready
  say "up: Postgres $PG_URL, OpenSearch $OS_URL"
}

wait_ready() {
  local tries
  for tries in $(seq 1 180); do
    # Twice: the image's entrypoint restarts the server once after initdb.
    if psql -c 'SELECT 1' >/dev/null 2>&1 && sleep 1 && psql -c 'SELECT 1' >/dev/null 2>&1 &&
      curl -fsS "$OS_URL/_cluster/health?wait_for_status=yellow&timeout=1s" >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
  done
  die "Postgres and OpenSearch were not both ready within three minutes"
}

need_up() {
  exists "$PG" && exists "$OS" || die "the rig is not up: run '$0 up' first"
  wait_ready
}

# flusso gone, its slot, publication and indexes too; both servers idle.
reset() {
  need_up
  docker rm -f "$FLUSSO" >/dev/null 2>&1 || true
  psql >/dev/null <<'SQL'
SELECT pg_terminate_backend(active_pid) FROM pg_replication_slots WHERE active_pid IS NOT NULL;
SELECT pg_sleep(0.5);
SELECT pg_drop_replication_slot(slot_name) FROM pg_replication_slots;
DO $$
DECLARE found record;
BEGIN
  FOR found IN SELECT pubname FROM pg_publication LOOP
    EXECUTE format('DROP PUBLICATION %I', found.pubname);
  END LOOP;
END $$;
CHECKPOINT;
SQL
  local index
  for index in $(curl -fsS "$OS_URL/_cat/indices?h=index" | grep -v -e '^\.' -e '^top_queries-' || true); do
    curl -fsS -X DELETE "$OS_URL/$index" >/dev/null
  done
  if [ "${RESTART:-0}" = 1 ]; then
    say "restarting both servers (RESTART=1)"
    docker restart "$PG" "$OS" >/dev/null
    wait_ready
  fi
  curl -fsS "$OS_URL/_cluster/health?wait_for_status=yellow&wait_for_no_initializing_shards=true&wait_for_events=languid&timeout=120s" >/dev/null
  sleep "$SETTLE"
}

seed() {
  local scenario=${1:-} factor=${2:-}
  scenario_ok "$scenario"
  [[ "$factor" =~ ^[0-9]+$ ]] && [ "$factor" -ge 1 ] || die "usage: $0 seed <scenario> <rows-factor>"
  need_up
  [ -x "$BENCH" ] || build
  SETTLE=0 reset
  say "emptying the database"
  psql -c 'DROP SCHEMA public CASCADE' -c 'CREATE SCHEMA public' >/dev/null
  say "seeding $scenario at --rows-factor $factor"
  BENCH_PG_URL=$PG_URL pinned "$BENCH" --scenario "$scenario" --scale ci --rows-factor "$factor" --seed-only
  psql -c "COMMENT ON DATABASE postgres IS 'flusso-rig $scenario $factor'" >/dev/null
  psql -c "SELECT relname AS \"table\", n_live_tup AS rows, pg_size_pretty(pg_total_relation_size(relid)) AS size FROM pg_stat_user_tables ORDER BY relname" >&2
}

seeded() {
  psql -At -c "SELECT coalesce(shobj_description(oid, 'pg_database'), '') FROM pg_database WHERE datname = 'postgres'"
}

machine_facts() {
  local first=${FLUSSO_CPUS%%[-,]*}
  echo "### The machine at the start"
  echo
  echo '```'
  echo "time:           $(date -Is)"
  echo "kernel:         $(uname -r)"
  echo "cpu:            $(sed -n 's/^model name[^:]*: //p' /proc/cpuinfo | head -n 1), $(nproc) CPUs"
  echo "governor:       $(cat "/sys/devices/system/cpu/cpu$first/cpufreq/scaling_governor" 2>/dev/null || echo unknown)"
  echo "epp:            $(cat "/sys/devices/system/cpu/cpu$first/cpufreq/energy_performance_preference" 2>/dev/null || echo unknown)"
  echo "power profile:  $(powerprofilesctl get 2>/dev/null || echo unknown)"
  echo "on AC:          $(cat /sys/class/power_supply/A*/online 2>/dev/null | head -n 1 || echo unknown)"
  echo "pinning:        opensearch $OS_CPUS, postgres $PG_CPUS, flusso $FLUSSO_CPUS, harness $DRIVER_CPUS"
  echo "images:         $PG_IMAGE $(docker image inspect -f '{{.Id}}' "$PG_IMAGE" | cut -c8-19), $OS_IMAGE $(docker image inspect -f '{{.Id}}' "$OS_IMAGE" | cut -c8-19), $IMAGE $(docker image inspect -f '{{.Id}}' "$IMAGE" | cut -c8-19)"
  echo "commit:         $(git -C "$ROOT" rev-parse --short HEAD)$(git -C "$ROOT" diff --quiet || echo ' (with uncommitted changes)')"
  echo "seeded:         $(seeded)"
  echo
  free -m
  echo
  echo "other containers running:"
  { docker ps --format '{{.Names}} ({{.Image}})' | grep -v '^flusso-rig-' || echo none; } | sed 's/^/  /'
  echo
  echo "busiest processes:"
  ps -eo pcpu,pmem,comm --sort=-pcpu | head -n 9 | sed 's/^/  /'
  echo '```'
  echo
}

# One backfill into $1, flusso from image $2, sampled once a second.
one_run() {
  local dir=$1 image=$2 scenario=$3 factor=$4 sampler status=0
  mkdir -p "$dir"
  # taskset directly: `$!` must be the sampler, not a subshell around it.
  taskset -c "$DRIVER_CPUS" python3 "$RIG/sample.py" "$dir/samples.tsv" \
    "opensearch:$OS=$OS_CPUS" "postgres:$PG=$PG_CPUS" "flusso:$FLUSSO=$FLUSSO_CPUS" >/dev/null 2>&1 &
  sampler=$!
  BENCH_PG_URL=$PG_URL BENCH_OS_URL=$OS_URL \
    BENCH_FLUSSO_PG_URL=postgres://postgres:postgres@$PG:5432/postgres \
    BENCH_FLUSSO_OS_URL=http://$OS:9200 \
    BENCH_PG_CONTAINER=$(docker inspect -f '{{.Id}}' "$PG") \
    BENCH_OS_CONTAINER=$(docker inspect -f '{{.Id}}' "$OS") \
    BENCH_FLUSSO_IMAGE=$image BENCH_FLUSSO_CONTAINER=$FLUSSO \
    BENCH_FLUSSO_LOG=$dir/flusso.log \
    BENCH_FLUSSO_DOCKER_ARGS="--network $NET --cpuset-cpus $FLUSSO_CPUS --memory 4g --memory-swap 4g --user $(id -u):$(id -g) ${RIG_FLUSSO_DOCKER_ARGS:-}" \
    pinned "$BENCH" --scenario "$scenario" --scale ci --rows-factor "$factor" \
    --backfill-only --profile --no-seed --wall-cap-secs "${WALL_CAP_SECS:-3600}" \
    ${RIG_BENCH_ARGS:-} --out "$dir/instrumented" >"$dir/bench.log" 2>&1 || status=$?
  kill "$sampler" 2>/dev/null || true
  wait "$sampler" 2>/dev/null || true
  docker rm -f "$FLUSSO" >/dev/null 2>&1 || true
  return "$status"
}

perf_run() {
  local out=$1 scenario=$2 factor=$3 dir=$1/perf pid='' tries
  if ! sudo -n true 2>/dev/null; then
    say "PERF=1 skipped: 'sudo -n' is not available (perf_event_paranoid is $(cat /proc/sys/kernel/perf_event_paranoid)). Run 'sudo -v' first, or allow perf without a password."
    return 0
  fi
  command -v perf >/dev/null || { say "PERF=1 skipped: perf is not installed"; return 0; }
  if ! docker image inspect "$PERF_IMAGE" >/dev/null 2>&1; then
    say "building $PERF_IMAGE (symbols kept, frame pointers)"
    docker build --target runtime -t "$PERF_IMAGE" \
      --build-arg "CARGO_BUILD_ENV=CARGO_PROFILE_RELEASE_STRIP=false CARGO_PROFILE_RELEASE_DEBUG=line-tables-only RUSTFLAGS=-Cforce-frame-pointers=yes" "$ROOT"
  fi
  say "perf run"
  reset
  mkdir -p "$dir"
  one_run "$dir" "$PERF_IMAGE" "$scenario" "$factor" &
  local run=$!
  for tries in $(seq 1 600); do
    pid=$(docker inspect -f '{{.State.Pid}}' "$FLUSSO" 2>/dev/null || true)
    [ -n "$pid" ] && [ "$pid" != 0 ] && break
    sleep 0.1
  done
  if [ -z "$pid" ] || [ "$pid" = 0 ]; then
    say "perf run: flusso's container never started; see $dir/bench.log"
    wait "$run" || true
    return 0
  fi
  sudo -n perf record -F 499 -g -e cpu-clock -p "$pid" -o "$dir/perf.data" >"$dir/perf-record.log" 2>&1 || true
  wait "$run" || say "the perf run's backfill failed; see $dir/bench.log"
  sudo -n chown "$(id -u):$(id -g)" "$dir/perf.data" 2>/dev/null || true
  # The container is gone by now: its files, for the symbols.
  mkdir -p "$dir/symfs"
  local holder
  holder=$(docker create "$PERF_IMAGE")
  docker export "$holder" | tar -x -C "$dir/symfs" 2>/dev/null || true
  docker rm "$holder" >/dev/null
  perf report -i "$dir/perf.data" --symfs "$dir/symfs" --no-children --sort symbol -g none --stdio -t ';' --percent-limit 0.2 >"$dir/self.txt" 2>/dev/null || true
  perf report -i "$dir/perf.data" --symfs "$dir/symfs" --children --sort symbol -g none --stdio -t ';' --percent-limit 0.5 >"$dir/children.txt" 2>/dev/null || true
  {
    echo "One extra backfill under \`perf record -F 499 -g -e cpu-clock\`, flusso built with symbols and frame pointers (\`$PERF_IMAGE\`). Its timings are not comparable with the rounds'."
    echo
    python3 "$TABLE" perf "$dir"
  } >"$out/perf.md"
}

run() {
  local scenario=${1:-} rounds=${2:-} round seeded_scenario factor out failed=0
  scenario_ok "$scenario"
  [[ "$rounds" =~ ^[0-9]+$ ]] && [ "$rounds" -ge 1 ] || die "usage: $0 run <scenario> <rounds>"
  need_up
  read -r _ seeded_scenario factor _ <<<"$(seeded) - -"
  [ "$seeded_scenario" = "$scenario" ] || die "the database holds '$(seeded)', not $scenario: run '$0 seed $scenario <rows-factor>' first"
  out=$TARGET/rig/$scenario-$(date +%Y%m%d-%H%M%S)${RIG_LABEL:+-$RIG_LABEL}
  mkdir -p "$out"
  echo "$scenario" >"$out/scenario.txt"
  machine_facts >"$out/machine.md"
  printf 'bench args: %s\nflusso docker args: %s\nopensearch cpus: %s\n' "${RIG_BENCH_ARGS:-}" "${RIG_FLUSSO_DOCKER_ARGS:-}" "$(docker inspect -f '{{.HostConfig.CpusetCpus}}' "$OS")" >"$out/variant.txt"
  for round in $(seq 1 "$rounds"); do
    say "round $round of $rounds: resetting"
    reset
    say "round $round of $rounds: backfilling $scenario (factor $factor)"
    if one_run "$out/r$round" "$IMAGE" "$scenario" "$factor"; then
      say "round $round: $(grep -o 'backfilled.*' "$out/r$round/bench.log" | tail -n 1 | sed 's/\x1b\[[0-9;]*m//g')"
    else
      failed=1
      say "round $round FAILED; the end of $out/r$round/bench.log:"
      tail -n 15 "$out/r$round/bench.log" >&2
    fi
  done
  [ "${PERF:-0}" = 1 ] && perf_run "$out" "$scenario" "$factor"
  python3 "$TABLE" table "$out" >"$out/profile.md"
  say "results: $out"
  say "profile: $out/profile.md"
  return "$failed"
}

status() {
  docker ps -a --filter name=flusso-rig- --format 'table {{.Names}}\t{{.Status}}\t{{.Ports}}'
  if exists "$PG" && psql -c 'SELECT 1' >/dev/null 2>&1; then echo "seeded: $(seeded)"; fi
}

down() {
  local name
  for name in "$FLUSSO" "$PG" "$OS"; do
    if exists "$name"; then docker rm -f -v "$name" >/dev/null && say "removed container $name"; fi
  done
  for name in "$PG_VOLUME" "$OS_VOLUME"; do
    if docker volume inspect "$name" >/dev/null 2>&1; then docker volume rm "$name" >/dev/null && say "removed volume $name"; fi
  done
  if docker network inspect "$NET" >/dev/null 2>&1; then docker network rm "$NET" >/dev/null && say "removed network $NET"; fi
  say "down (the images and target/rig are kept)"
}

command=${1:-}
shift || true
case "$command" in
  build | up | reset | status | down) "$command" ;;
  seed | run) "$command" "$@" ;;
  *) sed -n '2,24p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//' >&2; exit 2 ;;
esac
