# Ship with Docker

Build the smallest possible flusso image from the published base and a `flusso.lock`, without compiling Rust or copying a schema tree into the build context.

## When to use this

flusso is going into a container. Two things get "compiled" and conflating them is what makes Docker feel heavy: the **binary**, a full Rust build published once per release as `alias2k/flusso`, and the **lock**, which `flusso build` produces from a config in a second. The binary is never built downstream. Get a lock, ship the lock, run the lock.

## Steps

1. **Pick an image tag.** `alias2k/flusso:X.Y.Z` (exact, immutable, for production), `X.Y` (follows patches), `latest` (the highest release), or `sha-<short>` (per commit). `ghcr.io/alias2k/flusso` is an identical mirror. Two unreleased tags exist for trying a change early: `nightly` (`main`, rebuilt daily) and `X.Y-rc` (the next patch of a line, rebuilt on every push); neither is for production.

2. **Build the lock where the paths resolve.** Schema paths in `flusso.toml` are relative to that file, with no globbing, so the lock must be compiled where the referenced files exist. Locally, in CI, or from the image itself:

   ```sh
   docker run --rm -v "$PWD:/src" -w /src alias2k/flusso:X.Y.Z \
     build --config flusso.toml --out flusso.lock
   ```

   Commit it or publish it as a CI artifact. It carries no secrets.

3. **Bake it into a child image.**

   ```dockerfile
   # syntax=docker/dockerfile:1
   FROM alias2k/flusso:X.Y.Z
   COPY flusso.lock /app/flusso.lock
   ```

   The inherited entrypoint is `flusso run --public-address 0.0.0.0:9464`, which loads `/app/flusso.lock` when no `flusso.toml` is present. The build context is one file.

4. **Run it with secrets from the environment.**

   ```sh
   docker run --rm -p 9464:9464 \
     -e SOURCE_POSTGRES_CONNECTION_URL=… -e PRIMARY_OPENSEARCH_URL=… -e OS_PASSWORD=… \
     myorg/search:1.0
   ```

5. **Verify.** `curl localhost:9464/readyz` returns `200` once backfill starts; `/status` shows the phase and per-index state.

## Options and variations

- **Mount instead of bake.** `-v "$PWD/flusso.lock:/app/flusso.lock"` on the base image, no child image at all.
- **Mount the config instead.** `-v "$PWD:/config" alias2k/flusso:X.Y.Z run --config /config/flusso.toml` recompiles on start, like `cargo run`. The lock is then written next to the config, so the mount must be writable.
- **Compile the lock inside Docker** when schemas are scattered across a monorepo and you want a hermetic build. A builder stage runs `flusso build` over a context pruned to just the config files by a per-Dockerfile ignore file:

  `flusso.Dockerfile`:

  ```dockerfile
  # syntax=docker/dockerfile:1
  FROM alias2k/flusso:X.Y.Z AS lock
  WORKDIR /src
  COPY . .
  RUN flusso build --config flusso.toml --out /app/flusso.lock

  FROM alias2k/flusso:X.Y.Z
  COPY --from=lock /app/flusso.lock /app/flusso.lock
  ```

  `flusso.Dockerfile.dockerignore`:

  ```gitignore
  *
  !flusso.toml
  !**/*.schema.yml
  ```

  `COPY . .` preserves the directory structure so relative paths resolve; the ignore file keeps the rest of the repo out of the context. BuildKit honors `<name>.dockerignore` beside its Dockerfile, so the allowlist affects nothing else. A `COPY *.schema.yml` can't do this: Docker's `COPY` has no `**` and flattens matches into one directory.

- **Give a stop time to drain.** `docker stop` waits 10 s before `SIGKILL`, a stop may take 30: run `docker stop -t 35`, or set `stop_grace_period: 35s` under compose. See [Run under a task runner or supervisor](compile-and-run.md#run-under-a-task-runner-or-supervisor).
- **The image itself** is `debian:trixie-slim` (Debian 13) plus `ca-certificates`, runs as uid 65532 and exposes 9464.

## The dashboard image

The [dashboard](../operate/dashboard.md) ships as its own image, `alias2k/flusso-dashboard`, pushed with flusso's under the same tags. Take the tag of the flusso it watches. To watch one flusso it needs only that flusso's two URLs:

```sh
docker run --rm -p 8080:8080 --network my-network \
  -e FLUSSO_DASHBOARD_PUBLIC_URL=http://flusso:9464 \
  -e FLUSSO_DASHBOARD_PRIVATE_URL=http://flusso:9465 \
  alias2k/flusso-dashboard:X.Y.Z
```

To watch several, mount a config file at `/config/dashboard.toml`, and leave those variables out:

```sh
docker run --rm -p 8080:8080 \
  -v "$PWD/dashboard.toml:/config/dashboard.toml:ro" \
  alias2k/flusso-dashboard:X.Y.Z
```

- **A private CA** goes in the same folder as the file, named relative to it: `-v "$PWD:/config:ro"` with `ca_file = "ca.pem"` in `dashboard.toml`. With no file, mount the CA alone: `-v "$PWD/ca.pem:/ca.pem:ro" -e FLUSSO_DASHBOARD_CA_FILE=/ca.pem`.
- **Under compose**, the instances are reached by service name (`http://flusso:9464`); the flusso service needs `--private-address 0.0.0.0:9465` for the operations.
- **Build it from the repository** with `docker build --target dashboard -t flusso-dashboard .`; the Node build of the page happens inside.

What the image sets and runs as is in [Dashboard](../reference/dashboard.md#image).

## The designer image

The [visual designer](../author/design-visually.md) ships as `alias2k/flusso-design`, pushed with flusso's under the same tags. It's a tool for whoever edits the schemas, not a part of a deployment: it edits the config files in a folder you mount.

- **Run it**: [Design a schema visually, with Docker](../author/design-visually.md#with-docker).
- **What it sets and expects**: [flusso-design](../reference/flusso-design.md#image).
- **Build it from the repository** with `docker build --target design -t flusso-design .`.

## Related

- [flusso.lock](../reference/lock.md) for what the lock is and how `run` treats it.
- [Deploy with Helm](helm.md) when the target is Kubernetes.
