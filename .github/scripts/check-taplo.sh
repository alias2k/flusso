#!/usr/bin/env bash
# taplo, the TOML language server editors use, reads flusso's `flusso.toml`
# editor schema over every config flusso accepts (issue #566). flusso-cli's
# `every_config_flusso_accepts_passes_the_schema` test writes those configs
# into the directory `FLUSSO_SCHEMA_CORPUS_DIR` names; this lints them. A
# schema taplo cannot load refuses every file, so this is the check that an
# editor can use the schema at all.
#
# Usage: check-taplo.sh <corpus directory> [<JUnit report>]. Run from the
# repository root.
#
# A missing or empty corpus fails: nothing linted must never read as passed.
# The one exception is a test run that did not hold the test that writes the
# corpus (a CI part scoped to other crates), which the JUnit report of that
# run shows; without a report the corpus is required.
set -euo pipefail

TAPLO=@taplo/cli@0.7.0
WRITER=every_config_flusso_accepts_passes_the_schema
CORPUS="${1:?usage: check-taplo.sh <corpus directory> [<JUnit report>]}"
REPORT="${2:-}"
SCHEMA="file://$PWD/libs/1-config/config.schema.json"

shopt -s nullglob
CONFIGS=("$CORPUS"/*.toml)
shopt -u nullglob

if [ "${#CONFIGS[@]}" -eq 0 ]; then
  if [ -n "$REPORT" ] && [ -f "$REPORT" ] && ! grep -q "$WRITER" "$REPORT"; then
    echo "this run did not hold flusso-cli's $WRITER test, so there is no config to lint"
    exit 0
  fi
  echo "no config in $CORPUS: the $WRITER test writes them when FLUSSO_SCHEMA_CORPUS_DIR names that directory" >&2
  exit 1
fi

lint() {
  npx --yes "$TAPLO" lint --no-auto-config --schema "$SCHEMA" "$@"
}

echo "== ${#CONFIGS[@]} configs flusso accepts"
lint "${CONFIGS[@]}"
echo "taplo linted ${#CONFIGS[@]} configs"

echo "== a config flusso refuses, which taplo must refuse too"
WRONG="$(mktemp -d)/flusso.toml"
cat > "$WRONG" <<'TOML'
[source]
type = "postgres"
connection_url = "postgres://localhost/app"

[sinks.primary]
type = "opensearch"
url = "http://localhost:9200"
no_such_option = true
TOML
if lint "$WRONG"; then
  echo "taplo accepted a sink option that does not exist: it is not applying the schema" >&2
  exit 1
fi
echo "refused, as it should be"
