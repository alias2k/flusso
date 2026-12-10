# flusso-dashboard Helm chart

Deploys the [flusso](https://alias2k.github.io/flusso/) dashboard: one page showing the status of several flusso instances, with their reindex and reattach operations. It is a pass-through proxy holding no credentials, so it is a chart of its own: one dashboard watches many flussos, each deployed with the `flusso` chart (or any other way).

> ⚠️ **Warning** — The dashboard has no login of its own. Its page shows every instance's status to whoever reaches it, and runs reindex and reattach once the browser signs in to an instance's private surface. Keep the Service internal, or restrict the ingress with your controller's authentication.

## Install

```sh
helm install dashboard ./deploy/helm/flusso-dashboard \
  --namespace flusso --create-namespace -f my-values.yaml
```

A minimal `my-values.yaml` lists the instances. The URLs are reached from the dashboard's pod, never from the browser:

```yaml
config:
  instances:
    - name: prod
      publicUrl: http://flusso-prod:9464
      privateUrl: http://flusso-prod-private:9465
    - name: staging
      publicUrl: http://flusso-staging.staging.svc:9464
      privateUrl: http://flusso-staging-private.staging.svc:9465
```

The private surface must be reachable from the dashboard's pod for reindex and reattach. The `flusso` chart binds it to `127.0.0.1` in its pod unless you set `http.privateInCluster: true` and `service.private.enabled: true` there ([The private surface in the cluster](../flusso/README.md#the-private-surface-in-the-cluster)); it is then the Service `<fullname>-private` on port 9465 (`<fullname>` is the release name when it contains `flusso`), the default `privateUrl` for a release named `flusso`. Without it the dashboard only reads status.

That chart refuses `http.privateInCluster` until it sees an admin password other than the default `flusso`. Keep that password in a Secret named by its `secrets.existingSecret`, not in plain text in its values: the dashboard passes the browser's sign-in through, so whoever reaches the private Service with the password can reindex.

## A private CA

An `https://` instance is verified against the Mozilla root bundle. For one signed by a private CA, put the CA's PEM certificates in a Secret and name it:

```sh
kubectl --namespace flusso create secret generic flusso-ca --from-file=ca.crt=./ca.pem
```

```yaml
caFile:
  existingSecret: flusso-ca
  key: ca.crt
```

The chart mounts it and writes `ca_file` into the dashboard's config. A missing or unreadable file stops the pod at start.

## Your own config

`config.create: false` with `config.existingConfigMap` mounts a ConfigMap of yours instead; it must hold a `dashboard.toml` key. The chart still sets the listen address (`port`) and the image serves its own page, so the file's `listen` and `assets` are ignored. Mount a CA yourself with `extraVolumes`/`extraVolumeMounts` and name it in the file's `ca_file`.

## Probes

Both probes call `GET /healthz`, which answers `200` while the server runs and calls no instance: a flusso that is down never restarts the dashboard.

## Values

`values.yaml` documents every key.
