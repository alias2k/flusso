# syntax=docker/dockerfile:1
#
# Registry-ready image for the `flusso` binary.
#
# The default (`runtime`) target is a generic, config-less image meant to be
# published to a container registry: it bakes in NO config and NO secrets. You
# supply a `flusso.toml` (+ schemas) or a compiled `flusso.lock` at run time —
# mount one in and pass `--config`, or bake your own lock into a child image —
# and connection/sink URLs come from the environment via `{ env = "VAR" }`
# secret references resolved where the pipeline runs.
#
#   docker build -t alias2k/flusso:VERSION .
#
# The `demo` target extends the same runtime with the repo's dev config compiled
# into `/app/flusso.lock`; it is what docker-compose.demo.yml builds to run
# flusso in-cluster with no host toolchain (see that file).
#
#   docker build --target demo -t flusso:dev .
#
# The `dashboard` target is the dashboard server (apps/dashboard) with its built
# page, published as `alias2k/flusso-dashboard`; its config is mounted.
#
#   docker build --target dashboard -t alias2k/flusso-dashboard:VERSION .

# The `design` target is the visual schema designer (apps/design), published as
# `alias2k/flusso-design`; the project folder it edits is mounted.
#
#   docker build --target design -t alias2k/flusso-design:VERSION .

# ---- chef (shared build base: official Rust + cargo-chef) ----
# cargo-chef distills the dependency graph into a recipe and compiles ONLY the
# dependencies as a standalone layer, so the CI `cache-to/from: type=gha` layer
# cache reuses the expensive dependency build on every build where Cargo.toml /
# Cargo.lock are unchanged. (Plain `--mount=type=cache` dirs are NOT exported by
# the gha cache, so the previous Dockerfile recompiled cold on every release.)
FROM rust:1-trixie AS chef
WORKDIR /usr/src/flusso
RUN cargo install cargo-chef --locked

# ---- planner (distill the dependency graph into recipe.json) ----
FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

# ---- cooked (the workspace's dependencies, compiled once for every binary) ----
FROM chef AS cooked
# The pinned toolchain must be in place BEFORE cooking: the cached dependency
# layer has to be compiled with the SAME rustc as the final build, or a
# toolchain mismatch re-fingerprints every artifact and the cache buys nothing.
# rust-toolchain.toml is not part of the recipe, so copy it in explicitly.
COPY rust-toolchain.toml .
COPY --from=planner /usr/src/flusso/recipe.json recipe.json

# Compile dependencies only. This is the layer the gha cache persists — keyed on
# recipe.json, it is reused until a dependency in Cargo.toml/Cargo.lock changes.
RUN cargo chef cook --release --recipe-path recipe.json

# ---- builder ----
FROM cooked AS builder
# Now the workspace itself. Its dependencies are already compiled in target/, so
# this only builds the `flusso` binary. Copy it out to a real path for the
# runtime stage.
COPY . .
# Extra `NAME=value` settings for this build only; the rig's perf image keeps
# its symbols and frame pointers through it (dev/bench/rig/rig.sh, #654).
ARG CARGO_BUILD_ENV=""
RUN env ${CARGO_BUILD_ENV} cargo build --release --locked -p flusso-cli \
    && cp target/release/flusso /usr/local/bin/flusso

# ---- flusso (the published image's contents) ----
# Defined here so `demo` can build on it; `runtime`, the last stage, is this
# image unchanged, so a bare `docker build .` builds it.
FROM debian:trixie-slim AS flusso

# ca-certificates: the OS trust store, read for an `https://` OTLP endpoint (the
# OpenSearch sink carries its own root bundle); a non-root system user to run as.
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 65532 flusso \
    && useradd --system --uid 65532 --gid flusso --no-create-home --shell /usr/sbin/nologin flusso

COPY --from=builder /usr/local/bin/flusso /usr/local/bin/flusso

# Apache-2.0 §4(a): ship the license text with the distributed binary.
COPY --from=builder /usr/src/flusso/LICENSE /usr/share/doc/flusso/LICENSE

WORKDIR /app
USER 65532:65532

# Operational HTTP surface (/healthz /readyz /status /metrics).
EXPOSE 9464

# Bare `flusso run` loads /app/flusso.lock when no flusso.toml is present (the
# config-less runtime image, or a child image with a baked lock). Pass `--config`
# to a mounted flusso.toml and it recompiles + rewrites the lock on start, like
# `cargo run`. Bind to all interfaces so a sidecar/Prometheus can reach the surface.
ENTRYPOINT ["flusso"]
CMD ["run", "--public-address", "0.0.0.0:9464"]

# OCI metadata. These LABELs are a fallback for a bare local `docker build`; in
# CI the docker workflow's metadata-action applies its own labels (version,
# revision, created, source, …) via `--label`, which override these. CI stamps
# VERSION/REVISION as build-args; `created` is set by metadata-action, not here.
ARG VERSION=0.0.0-dev
ARG REVISION=unknown
ARG CREATED=unknown
LABEL org.opencontainers.image.title="flusso" \
      org.opencontainers.image.description="Keep OpenSearch in sync with Postgres from declarative config." \
      org.opencontainers.image.source="https://github.com/alias2k/flusso" \
      org.opencontainers.image.licenses="Apache-2.0" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${REVISION}" \
      org.opencontainers.image.created="${CREATED}"

# ---- demo lock (compile the repo's dev config → flusso.lock; no DB, no secrets) ----
FROM builder AS demo-lock
RUN flusso build --config dev/flusso.toml --out /flusso.lock

# ---- demo (the flusso image + baked dev lock; built by docker-compose.demo.yml) ----
FROM flusso AS demo
COPY --from=demo-lock /flusso.lock /app/flusso.lock

# ---- dashboard page (the React SPA, built from the root npm workspace) ----
# `npm ci` needs every workspace's package.json beside the lock, the designer's
# included; only the shared UI package and the dashboard's frontend are built.
FROM node:26-trixie-slim AS dashboard-page
WORKDIR /usr/src/flusso
COPY package.json package-lock.json ./
COPY packages/ packages/
COPY apps/design/frontend/package.json apps/design/frontend/package.json
COPY apps/dashboard/frontend/ apps/dashboard/frontend/
RUN npm ci && npm run build -w apps/dashboard/frontend

# ---- dashboard server ----
FROM cooked AS dashboard-builder
COPY . .
RUN cargo build --release --locked -p flusso-dashboard \
    && cp target/release/flusso-dashboard /usr/local/bin/flusso-dashboard

# ---- dashboard (the published `flusso-dashboard` image) ----
# Distroless: no shell, no package manager. The binary verifies `https://`
# instances against its own root bundle plus the config's `ca_file`, so the
# image needs no OS trust store.
FROM gcr.io/distroless/cc-debian13:nonroot AS dashboard

COPY --from=dashboard-builder /usr/local/bin/flusso-dashboard /usr/local/bin/flusso-dashboard
COPY --from=dashboard-page /usr/src/flusso/apps/dashboard/dist /app/dist
COPY --from=dashboard-builder /usr/src/flusso/LICENSE /usr/share/doc/flusso-dashboard/LICENSE

WORKDIR /app
USER 65532:65532

# Mount the config at /config/dashboard.toml, or watch one flusso with no file:
# set FLUSSO_DASHBOARD_PUBLIC_URL and FLUSSO_DASHBOARD_PRIVATE_URL. The variables below
# win over the file's `listen` and `assets`: the page is the one built into the image, and
# the server listens on every interface (its own default is loopback).
ENV FLUSSO_DASHBOARD_CONFIG=/config/dashboard.toml \
    FLUSSO_DASHBOARD_LISTEN=0.0.0.0:8080 \
    FLUSSO_DASHBOARD_ASSETS=/app/dist
EXPOSE 8080

ENTRYPOINT ["/usr/local/bin/flusso-dashboard"]

ARG VERSION=0.0.0-dev
ARG REVISION=unknown
ARG CREATED=unknown
LABEL org.opencontainers.image.title="flusso-dashboard" \
      org.opencontainers.image.description="A status page for several flusso instances, with reindex and reattach passed through to each one's private surface." \
      org.opencontainers.image.source="https://github.com/alias2k/flusso" \
      org.opencontainers.image.licenses="Apache-2.0" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${REVISION}" \
      org.opencontainers.image.created="${CREATED}"

# ---- designer ----
# The designer's page is committed built (apps/design/dist) and embedded in the
# binary, so no Node stage is needed.
FROM cooked AS design-builder
COPY . .
RUN cargo build --release --locked -p flusso-design \
    && cp target/release/flusso-design /usr/local/bin/flusso-design \
    && mkdir -p -m 1777 /rootfs/state \
    && chmod 1777 /rootfs/state

# ---- design (the published `flusso-design` image) ----
# Distroless: no shell, no package manager. The sample preview's and the catalog's
# Postgres connections carry their own root bundle, so the image needs no OS trust
# store.
FROM gcr.io/distroless/cc-debian13:nonroot AS design

COPY --from=design-builder /usr/local/bin/flusso-design /usr/local/bin/flusso-design
COPY --from=design-builder /usr/src/flusso/LICENSE /usr/share/doc/flusso-design/LICENSE
# `/state` holds the records an interrupted save is recovered from; a volume there
# keeps them when the container is replaced. Writable by any user, so the image
# also runs as `--user "$(id -u):$(id -g)"`, who owns the mounted project.
COPY --from=design-builder /rootfs/ /

USER 65532:65532

# Mount the project folder at /config. The designer listens on every interface, so
# it needs FLUSSO_DESIGN_PASSWORD and refuses to start without one.
ENV FLUSSO_CONFIG=/config/flusso.toml \
    FLUSSO_DESIGN_ADDRESS=0.0.0.0:7700 \
    FLUSSO_DESIGN_NO_OPEN=true \
    XDG_STATE_HOME=/state
EXPOSE 7700

ENTRYPOINT ["/usr/local/bin/flusso-design"]

ARG VERSION=0.0.0-dev
ARG REVISION=unknown
ARG CREATED=unknown
LABEL org.opencontainers.image.title="flusso-design" \
      org.opencontainers.image.description="A visual editor for flusso's config and schemas, over a mounted project folder." \
      org.opencontainers.image.source="https://github.com/alias2k/flusso" \
      org.opencontainers.image.licenses="Apache-2.0" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${REVISION}" \
      org.opencontainers.image.created="${CREATED}"

# ---- runtime (the published `flusso` image; the default target) ----
# Last, because a build with no `--target` builds the last stage.
FROM flusso AS runtime
