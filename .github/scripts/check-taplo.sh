#!/usr/bin/env bash
# taplo, the TOML language server editors use, reads flusso's `flusso.toml`
# editor schema over every config flusso accepts (issue #566). flusso-cli's
# `every_config_flusso_accepts_passes_the_schema` test writes those configs
# into the directory `FLUSSO_SCHEMA_CORPUS_DIR` names; this lints them. A
# schema taplo cannot load refuses every file, so this is the check that an
# editor can use the schema at all.
#
# Usage: check-taplo.sh <corpus directory>. Run from the repository root.
# Passes with a note when the directory is missing: the test that writes it
# runs only when a change affects flusso-cli.
set -euo pipefail

TAPLO=@taplo/cli@0.7.0
CORPUS="${1:?usage: check-taplo.sh <corpus directory>}"
SCHEMA="file://$PWD/libs/1-config/config.schema.json"

if ! compgen -G "$CORPUS/*.toml" > /dev/null; then
  echo "no config in $CORPUS: flusso-cli's schema tests did not run here, nothing to lint"
  exit 0
fi

lint() {
  npx --yes "$TAPLO" lint --no-auto-config --schema "$SCHEMA" "$@"
}

echo "== every config flusso accepts"
lint "$CORPUS"/*.toml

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
