# Helm chart values

Every value the two charts accept, with its default: `deploy/helm/flusso/` runs flusso, `deploy/helm/flusso-dashboard/` runs the [dashboard](dashboard.md). Each chart's `values.yaml` carries the same list with comments.

## flusso chart

| Value | Default | Meaning |
| --- | --- | --- |
| `image.repository` | `alias2k/flusso` | Docker Hub; `ghcr.io/alias2k/flusso` mirrors it. |
| `image.tag` | chart `appVersion` | |
| `image.pullPolicy` | `IfNotPresent` | |
| `imagePullSecrets` | `[]` | |
| `nameOverride`, `fullnameOverride` | `""` | |
| `replicaCount` | `1` | Fixed. flusso consumes one replication slot; the chart fails if raised. The Deployment uses the `Recreate` strategy. |
| `config.create` | `true` | Render `flussoToml` and `schemas` into a ConfigMap and run `--config <mountPath>/flusso.toml`. |
| `config.existingConfigMap` | `""` | Mount your own ConfigMap instead. It must hold `flusso.toml` and the schemas. |
| `config.mountPath` | `/config` | |
| `config.flussoToml` | a two-line sample | The config. Keep URLs as `{ env = "VAR" }` references. |
| `config.schemas` | `{}` | Filename to contents, mounted beside `flusso.toml`. |
| `config.create: false` with no ConfigMap | | Run nothing extra; the image must carry `/app/flusso.lock`. |
| `run.slot` | `flusso` | Passed as `--slot`. |
| `run.publication` | `flusso` | Passed as `--publication`. |
| `run.skipBackfill` | `false` | Passed as `--skip-backfill`. |
| `run.queueCapacity` | `null` | Deprecated and ignored: passed as `--queue-capacity` only when set, which flusso warns about. `[concurrency] max_built_mib` bounds what the lanes hold. |
| `run.lagPollSecs` | `15` | Passed as `--lag-poll-secs`. |
| `run.shutdownTimeoutSecs` | `30` | Passed as `--shutdown-timeout-secs`: how long a [stop](cli.md#stopping) may drain. |
| `terminationGracePeriodSeconds` | `45` | How long Kubernetes waits after `SIGTERM` before `SIGKILL`. Must exceed `run.shutdownTimeoutSecs`; the chart fails otherwise. |
| `run.extraArgs` | `[]` | Raw args appended verbatim. |
| `http.port` | `9464` | Public surface, bound to `0.0.0.0` and exposed by the Service. |
| `http.privatePort` | `9465` | Private surface, bound to `127.0.0.1` in the pod unless `http.privateInCluster`. |
| `http.privateInCluster` | `false` | Bind the private surface to `0.0.0.0` in the pod, so something in the cluster (the dashboard) reaches it. Refused without an admin password other than the default: [the password rule](#the-admin-password-rule). |
| `secrets.create` | `false` | Manage a Secret from `secrets.data`. |
| `secrets.existingSecret` | `""` | Use a Secret you manage. |
| `secrets.data` | `{}` | Key to value; each becomes an env var through `envFrom`. |
| `env` | `{RUST_LOG: info}` | Plain environment variables. |
| `envFrom` | `[]` | Extra ConfigMaps or Secrets. |
| `service.type` | `ClusterIP` | |
| `service.port` | `9464` | |
| `service.annotations` | `{}` | |
| `service.private.enabled` | `false` | A second Service, `<fullname>-private`, on the private surface. Needs `http.privateInCluster`; the chart fails otherwise. Separate from the public Service so a NetworkPolicy can admit only the dashboard to it. |
| `service.private.type` | `ClusterIP` | |
| `service.private.port` | `9465` | |
| `service.private.annotations` | `{}` | |
| `metrics.serviceMonitor.enabled` | `false` | Create a Prometheus Operator `ServiceMonitor`. |
| `metrics.serviceMonitor.namespace` | release namespace | |
| `metrics.serviceMonitor.interval` | `30s` | |
| `metrics.serviceMonitor.scrapeTimeout` | `""` | |
| `metrics.serviceMonitor.labels`, `relabelings`, `metricRelabelings` | `{}`, `[]`, `[]` | |
| `serviceAccount.create`, `name`, `annotations` | `true`, `""`, `{}` | |
| `livenessProbe` | `GET /healthz` on `http`, 5 s delay, 10 s period | |
| `readinessProbe` | `GET /readyz` on `http`, 5 s delay, 10 s period, `failureThreshold: 30` | The threshold rides out a long backfill. |
| `prometheusRule.enabled` | `false` | Create a Prometheus Operator `PrometheusRule` with `FlussoLaneStalled`, `FlussoLaneParked`, `FlussoIndexBacklog`, `FlussoVisibilityWait` and `FlussoSlowQuery`. Requires the operator's CRDs. |
| `prometheusRule.namespace` | `""` | Defaults to the release namespace. |
| `prometheusRule.labels` | `{}` | Extra labels, to match your Prometheus `ruleSelector`. |
| `prometheusRule.laneStallSeconds` | `600` | `FlussoLaneStalled` fires past this stall age… |
| `prometheusRule.laneWalBehindBytes` | `1073741824` | …or past this much WAL kept behind one lane (1 GiB, WAL not read yet included)… |
| `prometheusRule.laneWalStallSeconds` | `60` | …while that lane has landed nothing for this long, so a catch-up whose lanes keep landing doesn't page. |
| `prometheusRule.for` | `5m` | How long the condition holds before `FlussoLaneStalled` fires; for `FlussoLaneParked`, how long a lane stays parked (`flusso_lane_parked > 0`). |
| `prometheusRule.indexBacklogSeconds` | `60` | `FlussoIndexBacklog` fires on an index whose oldest change not built yet was read longer ago than this (`flusso_index_backlog_age_seconds`), or on an exempt one… |
| `prometheusRule.indexBacklogFor` | `10m` | …once that has held this long. A planned catch-up longer than this, with one index slower than the others, fires it too. See [When FlussoIndexBacklog fires](../operate/stalled-lane.md#when-flussoindexbacklog-fires). |
| `prometheusRule.severity` | `page` | The alerts' `severity` label. |
| `resources` | `requests.memory: 512Mi` | No limit by default. A limit needs room for `[concurrency] max_built_mib` (512 MiB by default) plus about 150 MiB (768Mi for the default), the batches past it, what the budget doesn't count (request bodies, the source's read-ahead) and about 100 MiB, plus 10–20% allocator overhead; the formula is in [config.toml](config-toml.md#concurrency). |
| `podAnnotations`, `podLabels` | `{}` | |
| `podSecurityContext` | non-root, uid/gid 65532 | |
| `securityContext` | no privilege escalation, read-only root filesystem, all capabilities dropped | |
| `nodeSelector`, `tolerations`, `affinity` | `{}`, `[]`, `{}` | |

`<fullname>` is the release name, with `-flusso` appended unless the release name already contains `flusso`, or `fullnameOverride`.

### The admin password rule

`http.privateInCluster` is refused until the chart knows the private surface won't answer to the default `admin`/`flusso`. It judges the first place flusso reads the password from, in flusso's own order:

1. **`--admin-password` in `run.extraArgs`**, if given, decides: empty or `flusso` is refused.
2. **`env.FLUSSO_ADMIN_PASSWORD`**, if set, decides (Kubernetes takes `env` over `envFrom`).
3. **`secrets.data.FLUSSO_ADMIN_PASSWORD`**, when the chart creates the Secret (`secrets.create`, no `secrets.existingSecret`) and it holds the key, decides, even beside an `envFrom` source that might replace it.
4. **A Secret the chart can't read** is trusted: `secrets.existingSecret`, or any `envFrom` source. Make sure it holds `FLUSSO_ADMIN_PASSWORD`; flusso logs a warning on every start while it runs on the default.
5. **Otherwise** the chart refuses: nothing sets a password.

Prefer `secrets.existingSecret`: a password in `secrets.data` or `env` sits in plain text in the values file and in the release Helm stores.

## flusso-dashboard chart

| Value | Default | Meaning |
| --- | --- | --- |
| `image.repository` | `alias2k/flusso-dashboard` | Docker Hub; `ghcr.io/alias2k/flusso-dashboard` mirrors it. [The image](dashboard.md#image). |
| `image.tag` | chart `appVersion` | The flusso release the image watches. |
| `image.pullPolicy` | `IfNotPresent` | |
| `imagePullSecrets` | `[]` | |
| `nameOverride`, `fullnameOverride` | `""` | |
| `replicaCount` | `1` | The dashboard keeps no state (each browser keeps its charts and logins), so it can run more than one pod. |
| `port` | `8080` | The port it listens on, on every interface in the pod (`FLUSSO_DASHBOARD_LISTEN`). |
| `config.create` | `true` | Render `dashboard.toml` from `config.instances` (and `caFile`) into a ConfigMap. |
| `config.existingConfigMap` | `""` | Mount your own ConfigMap instead, with `config.create: false`; it must hold a `dashboard.toml` key. Its `listen` and `assets` are ignored. Setting both, or neither, fails the chart. |
| `config.mountPath` | `/config` | |
| `config.instances` | one instance `flusso`: `http://flusso:9464`, `http://flusso-private:9465` | List of `{name, publicUrl, privateUrl}`: the file's [`[[instance]]`](dashboard.md#config-file) entries, in the instance menu's order. At least one. The default matches the flusso chart installed as release `flusso` with `http.privateInCluster` and `service.private.enabled`. |
| `caFile.existingSecret` | `""` | A Secret holding a private CA's PEM certificates; mounted read-only and written into the file as `ca_file`. Only with `config.create`. |
| `caFile.key` | `ca.crt` | The Secret's key holding them. |
| `caFile.mountPath` | `/etc/flusso-dashboard/ca` | |
| `env` | `{RUST_LOG: info}` | Plain environment variables. Not the dashboard's [one-instance ones](dashboard.md#one-instance-no-file) (`FLUSSO_DASHBOARD_PUBLIC_URL`, `_PRIVATE_URL`, `_NAME`): the chart always mounts a config file, so the pod would refuse to start. Use `config.instances`. |
| `envFrom` | `[]` | Extra ConfigMaps or Secrets. |
| `extraVolumes`, `extraVolumeMounts` | `[]`, `[]` | E.g. a CA bundle for an `existingConfigMap`. |
| `service.type` | `ClusterIP` | |
| `service.port` | `8080` | |
| `service.annotations` | `{}` | |
| `ingress.enabled` | `false` | An Ingress to the Service. The dashboard has no login of its own: restrict it with the controller's authentication. |
| `ingress.className`, `annotations`, `hosts`, `tls` | `""`, `{}`, one host `flusso-dashboard.local` on `/`, `[]` | |
| `serviceAccount.create`, `name`, `annotations` | `true`, `""`, `{}` | |
| `livenessProbe` | `GET /healthz` on `http`, 2 s delay, 10 s period | `/healthz` calls no instance. |
| `readinessProbe` | `GET /healthz` on `http`, 1 s delay, 5 s period | |
| `resources` | `requests: {cpu: 10m, memory: 32Mi}` | No limit by default. |
| `podAnnotations`, `podLabels` | `{}` | |
| `podSecurityContext` | non-root, uid/gid 65532, `RuntimeDefault` seccomp | |
| `securityContext` | no privilege escalation, read-only root filesystem, all capabilities dropped | |
| `nodeSelector`, `tolerations`, `affinity` | `{}`, `[]`, `{}` | |

The how-tos are [Deploy with Helm](../deploy/helm.md) and [Watch several instances on the dashboard](../operate/dashboard.md).
