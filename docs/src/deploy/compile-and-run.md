# Compile and run

Turn `flusso.toml` and its schemas into a running pipeline, either straight from the source files or through a committed `flusso.lock`.

## When to use this

You have a validated config and want to run it, locally or in a deployment. The lock is optional for a dev machine and the recommended unit to ship; see [flusso.lock](../reference/lock.md).

## Steps

1. **Run from source.** With `flusso.toml` in the working directory (or given with `--config`), `run` recompiles it, rewrites `flusso.lock` if the bytes changed, and runs.

   ```sh
   flusso run --config flusso.toml --public-address 0.0.0.0:9464
   ```

   flusso checks the slot, ensures every index exists with its mapping, backfills unseeded indexes, then follows live changes. `/readyz` returns `200` once backfill begins. How long a backfill takes follows what each document costs OpenSearch to index: [`flusso show mapping`](../reference/cli.md#what-a-mapping-costs-to-index) lists the indexes by mapped fields before you start one.

2. **Commit the lock.** The rewritten `flusso.lock` is deterministic TOML. Commit it; a config change shows as a readable diff.

3. **Gate it in CI.** `flusso check` fails when the committed lock isn't what the config compiles to, and on any schema that won't work as written. Offline it needs no database; against a staging database it also checks types, nullability and capture:

   ```sh
   flusso check --config flusso.toml --offline
   ```

   A stale lock is fixed with `flusso check --fix` (or `flusso build`), then committed. What it reports: [Checks and findings](../reference/checks.md).

4. **Ship the lock, run it locked.** In a deployment, copy or mount only the lock and pin it:

   ```sh
   flusso run --locked --lock /app/flusso.lock
   ```

   Nothing is recompiled or rewritten. Secrets resolve from the environment here. Or build the lock explicitly in CI:

   ```sh
   flusso build --config flusso.toml --out flusso.lock
   ```

5. **Restart without a backfill.** Once seeded, a restart skips the backfill on its own because the sink remembers. `--skip-backfill` forces that even when the sink disagrees; it exists for recovery, not routine use.

6. **Stop.** `SIGTERM`, `SIGINT` or `SIGHUP` drains: nothing new is read, what was already read is built, lands on every sink and is confirmed to Postgres, then flusso exits `0`, within 30 seconds by default. The same sender twice within half a second (Ctrl-C pressed twice), or three signals within a second, exit at once; whatever wasn't confirmed is read again on the next start. The sequence, deadline and exit codes are in [Stopping](../reference/cli.md#stopping).

## Options and variations

- **Refuse a wrong index at start.** A plain `run` starts on most errors `check` reports (a `[]` column without `array: true`, a capture gap it can't close), logging each and counting it on `flusso_index_schema_errors`. `--strict` (`FLUSSO_STRICT=true`) refuses to start on them instead. See [Validation at start](../reference/checks.md#validation-at-start).
- **Configure from the environment.** Every flag has a `FLUSSO_*` twin: `FLUSSO_CONFIG`, `FLUSSO_PUBLIC_ADDRESS`, `FLUSSO_INDEX_PREFIX`. See [Environment variables](../reference/environment.md#cli-flags).
- **Where it listens.** Both surfaces default to localhost. A container needs the public one on `0.0.0.0`; the private one should stay on localhost. Defaults and ports are in [HTTP endpoints](../reference/http.md).
- **Change the admin password** before exposing anything: `--admin-password` / `FLUSSO_ADMIN_PASSWORD`. flusso warns on every start while it's the default.
- **Logs** go to stderr; `RUST_LOG` filters them; `FLUSSO_LOG_FORMAT=json` structures them.
- **Retry timing.** A failed engine restarts, a parked lane is probed, and a [failing index](../reference/config-toml.md#a-failing-index) restarts alone or retries its backfill, after 1 s, doubling to 60 s. [`[backoff]`](../reference/config-toml.md#backoff) (or `--backoff-initial-ms` / `--backoff-max-ms`) changes both ends.
- **Memory.** `[concurrency] max_built_mib` (or `--max-built-mib`, default 512) bounds built documents waiting for the sinks. Ingest waits when it's full; that's back-pressure, not a fault. With two or more indexes, one index's live documents hold at most half of it (`index_budget_share`), so a burst on one leaves room for the others. See [config.toml](../reference/config-toml.md#concurrency).

## Run under a task runner or supervisor

One flusso per replication slot: a second one on the same addresses fails at start, and on other addresses waits for the slot (and, should both run, can [stop the first](../operate/one-process-per-slot.md)). So whatever starts flusso must also stop it, and give the [drain](../reference/cli.md#stopping) its 30 seconds before killing it, plus 2: a stop that gives up exits up to about 1.5 s past its deadline.

| Supervisor | Waits after `SIGTERM` by default | Set |
| --- | --- | --- |
| Kubernetes | 30 s | `terminationGracePeriodSeconds` above the deadline. The Helm chart sets 45 (`terminationGracePeriodSeconds`) and refuses a value at or below `run.shutdownTimeoutSecs`. |
| Docker / compose | 10 s | `docker stop -t 35`, or `stop_grace_period: 35s` on the service. |
| systemd | 90 s | Nothing; `TimeoutStopSec` already exceeds it. |
| moon | 2 s | `killProcessThreshold`, see below. |

### Under moon or another task runner

A task runner on a dev machine starts flusso as its child and can die without stopping it: killed, crashed, or taken down with its terminal around a laptop's sleep. flusso then keeps running, holding port 9464 and the slot, and the next start reports `another flusso is already serving there; it reports pid <pid>`. Two settings fix that:

- **`--exit-with-parent`** (or `FLUSSO_EXIT_WITH_PARENT=true`; `1` is refused): flusso stops, draining as usual, when the process that started it is gone.
- **The runner's kill delay above the deadline**, so a stop the runner asks for isn't cut short.

For moon, in the project's `moon.yml`:

```yaml
tasks:
  flusso:
    command: 'flusso run --exit-with-parent'
    options:
      persistent: true
```

and in `.moon/workspace.yml` (or `MOON_PIPELINE_KILL_PROCESS_THRESHOLD=35000` in the environment):

```yaml
pipeline:
  killProcessThreshold: 35000
```

moon runs the command as its own child, so flusso follows moon itself. In general flusso follows its **direct** parent: keep `flusso run` the task's only command, and in a wrapper script start it with `exec flusso run …`. A shell that stays in between survives a runner that is killed, and flusso would follow the shell. One Ctrl-C reaches flusso twice, from the terminal and forwarded by the runner: that is one stop, and it drains. Press it twice quickly to exit at once.

### A flusso left over

`/status` on its public address names the `pid` it reports (inside a container, its own namespace's). `kill <pid>` stops it gracefully; two `kill`s from the same shell within half a second stop it at once.

## Related

- [Ship with Docker](docker.md) and [Deploy with Helm](helm.md) for the two packaging routes.
- [CLI](../reference/cli.md#run) for every `run` flag, and [Stopping](../reference/cli.md#stopping) for what a stop does.
