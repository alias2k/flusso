# flusso-cli — the `flusso` binary

The `flusso` binary: compile a deployment, validate it, run the sync engine, drive a
running server's control surface.

```sh
cargo install flusso-cli
```

flusso keeps OpenSearch in sync with Postgres from declarative config. For the full
story — the two config files, the pipeline, deploying — see the
[manual](https://alias2k.github.io/flusso/).

## Subcommands

All but the last two run locally; the last two are HTTP clients to a *running*
server's private control surface.

| Command | What it does |
| --- | --- |
| `flusso build` | Compile a `flusso.toml` + its schemas into one portable `flusso.lock`. No database, no secrets baked in (`{ env = "VAR" }` refs are carried through). |
| `flusso run` | Stream Postgres changes through the engine to the configured sink(s). |
| `flusso check` | Validate the config + every schema. With a database (drop `--offline`), it also confirms declared types/nullability match the live DB, and reports the source server, publication and replica identities. Passing sections are one line; errors print last; exits non-zero on any error. |
| `flusso show config\|mapping [index]` | Print the deployment (secrets redacted) or the fully-typed mapping with what it costs to index. No database. |
| `flusso schema config\|index` | Print the embedded editor-assist JSON Schema for `flusso.toml` or `*.schema.yml`. |
| `flusso indexes` | List a running server's indexes and their lifecycle state. |
| `flusso reindex <name>` | Trigger a from-scratch rebuild of one index on a running server (reads stay on the old copy until the rebuild swaps in). |

### `flusso run` compiles first, like `cargo run`

When a `flusso.toml` is present (the default path, or `--config`), `run` recompiles it and
**rewrites `flusso.lock`**, then runs that — the committed lock stays current for free.
With no config it loads the existing `flusso.lock`; `--locked` runs the lock as-is, no
recompile. Connection and credentials resolve here, in the running environment. The
replication slot is created automatically if it's missing.

Common `run` flags:

| Flag | Env | Default | Effect |
| --- | --- | --- | --- |
| `--config` / `-c` | `FLUSSO_CONFIG` | `flusso.toml` | Source config; presence triggers a recompile. |
| `--lock` | `FLUSSO_LOCK` | `flusso.lock` | Compiled artifact path (rewritten each start). |
| `--locked` | `FLUSSO_LOCKED` | off | Run the lock as-is, skip recompile. |
| `--slot` | `FLUSSO_SLOT` | `[source] slot`, else `flusso` | Replication slot name. |
| `--publication` | `FLUSSO_PUBLICATION` | `[source] publication`, else `flusso` | Publication name. |
| `--skip-backfill` | `FLUSSO_SKIP_BACKFILL` | off | Resume live capture only. |
| `--strict` | `FLUSSO_STRICT` | off | Refuse to start on any error `flusso check` reports. |
| `--public-address` | `FLUSSO_PUBLIC_ADDRESS` | — | Bind the public HTTP surface. |
| `--private-address` | `FLUSSO_PRIVATE_ADDRESS` | — | Bind the private control surface. |
| `--index-prefix` | `FLUSSO_INDEX_PREFIX` | — | Prefix every owned index name. |

The full flag set lives in the manual's
[CLI reference](https://alias2k.github.io/flusso/reference/cli.html).

```sh
flusso --help
flusso build  --config flusso.toml -o flusso.lock   # build the portable artifact
flusso check  --config flusso.toml                  # validate (+ check vs database)
flusso check  --config flusso.toml --offline        # validate without a database
flusso show   mapping --config flusso.toml          # print the typed mapping
flusso run                                          # run the compiled flusso.lock
flusso run    --config flusso.toml                  # compile from source and run
flusso run    --skip-backfill                       # resume live capture only
```

## Flags read from the environment too

**Every flag also reads a `FLUSSO_*` env var** (clap's `env` feature; the flag wins when
both are set) — so the binary configures cleanly from a container or Helm chart. This is
separate from the config's override variables (`SOURCE_POSTGRES_CONNECTION_URL`,
`<SINK>_OPENSEARCH_URL`, …: one `<ENTRY>_<TYPE>_<KEY>` rule for every adapter), all centralized in
[Environment variables](https://alias2k.github.io/flusso/reference/environment.html).

## HTTP surfaces

`flusso run` serves two HTTP listeners (bound up front, so a bad address fails fast):

- **Public** (`--public-address`, unauthenticated): `/healthz`, `/readyz`, `/status`,
  `/metrics` (Prometheus; OTLP push when `OTEL_EXPORTER_OTLP_*` is set), `/wait`,
  `/indexes/<name>/status`.
- **Private** (`--private-address`, HTTP Basic auth — default `admin`/`flusso` with a
  loud startup warning): `/indexes`, `POST /indexes/<name>/reindex`. The `indexes`/`reindex` subcommands are
  clients for this surface.

Logging honors `RUST_LOG` (default `info`); `FLUSSO_LOG_FORMAT=json` for structured logs.

## Cargo features

| Feature | Default | Effect |
| --- | --- | --- |
| `mimalloc` | on | The binary allocates with [mimalloc](https://github.com/microsoft/mimalloc) in place of the system allocator. It compiles C; `--no-default-features` builds without it. |

## Where it sits

`flusso-cli` is the composition root of the workspace: it's the one crate that names the
concrete backends (Postgres source, OpenSearch/stdout sinks) and owns transport,
telemetry, and signal handling. The reusable pieces live in the library crates — see the
[repository](https://github.com/alias2k/flusso) and the
[`libs/` overview](https://github.com/alias2k/flusso/tree/main/libs).
