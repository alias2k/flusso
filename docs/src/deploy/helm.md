# Deploy with Helm

Install flusso on Kubernetes as a single-replica Deployment with the config in a ConfigMap, secrets from a Secret, a Service on the public surface, and optional Prometheus Operator scraping.

## When to use this

You run Kubernetes and Postgres and OpenSearch already exist; the chart deploys neither. It lives in the repository at `deploy/helm/flusso/`.

## Steps

1. **Write a values file** with the config and schemas inline. Keep connection and sink URLs as `{ env = "VAR" }` references so no secret lands in the ConfigMap. Schema paths resolve against the keys under `schemas`.

   ```yaml
   config:
     create: true
     flussoToml: |
       [source]
       type = "postgres"
       connection_url = { env = "SOURCE_POSTGRES_CONNECTION_URL" }

       [sinks.primary]
       type = "opensearch"
       url = { env = "PRIMARY_OPENSEARCH_URL" }

       [[index]]
       name = "users"
       schema = "users.schema.yml"
       enabled = true
     schemas:
       users.schema.yml: |
         version: 1
         table: users
         primary_key: id
         fields:
           - keyword: email
             required: true
   ```

2. **Provide the secrets.** Either let the chart manage a Secret, or point at yours. Both are mounted with `envFrom`, so each key becomes an environment variable.

   ```yaml
   secrets:
     create: true
     data:
       SOURCE_POSTGRES_CONNECTION_URL: postgres://flusso:…@pg:5432/app
       PRIMARY_OPENSEARCH_URL: https://opensearch:9200
       FLUSSO_ADMIN_PASSWORD: change-me
   ```

   or `secrets.existingSecret: my-flusso-secret`.

3. **Install.**

   ```sh
   helm install flusso ./deploy/helm/flusso \
     --namespace flusso --create-namespace -f my-values.yaml
   ```

   The chart renders a Deployment with `replicas: 1`, the `Recreate` strategy, a read-only root filesystem, and a non-root user: one process per replication slot, never two during a rollout ([why](../operate/one-process-per-slot.md)).

4. **Verify.** The notes print the in-cluster URL. Port-forward and read the status:

   ```sh
   kubectl -n flusso port-forward svc/flusso 9464:9464
   curl localhost:9464/status
   ```

## Options and variations

Every value and its default is in [Helm chart values](../reference/helm-values.md).

- **The lock is ephemeral in `--config` mode.** `run` recompiles on every start and writes the lock to a writable `lock-state` emptyDir, so the ConfigMap stays the source of truth.
- **Reach the private surface** with `kubectl port-forward` on `http.privatePort`; by default it isn't exposed in the cluster. Set `FLUSSO_ADMIN_PASSWORD` in the Secret. See [Secure the private surface](../operate/private-surface.md).
- **Expose the private surface to the dashboard** with `http.privateInCluster` and `service.private.enabled`, which adds the Service `<fullname>-private`. The chart refuses it while the admin password may be the default ([the rule](../reference/helm-values.md#the-admin-password-rule)). The dashboard has a chart of its own: [Watch several instances on the dashboard](../operate/dashboard.md).
- **There's no chart for the visual designer.** On Kubernetes the config is a ConfigMap, and a file saved in a pod never reaches it. [Open the designer](../author/design-visually.md) where the files are kept (your checkout), then deploy them.
- **Flags via env.** Anything under `run.*` can equally be set through `env` as `FLUSSO_*`.

## Related

- [Ship with Docker](docker.md) for the image the chart runs.
- [Watch it run](../operate/watch-it-run.md) for scraping the metrics the Service exposes.
