# Secure the private surface

Change the control surface's default credentials, keep it off the network, and reach it safely when you need it.

## When to use this

Before the first deployment anywhere other than a laptop. The private surface (`/indexes`, `/indexes/<name>/reindex`) ships with well-known default credentials so it works out of the box (they're listed in [HTTP endpoints](../reference/http.md)), and flusso logs a warning on every start while the password is unchanged.

## Steps

1. **Set the credentials from the environment.** They are flags and env vars, never config keys, so a committed `flusso.toml` or `flusso.lock` can't leak them.

   ```sh
   FLUSSO_ADMIN_USER=ops FLUSSO_ADMIN_PASSWORD="$(openssl rand -base64 24)" flusso run …
   ```

   In Kubernetes, put both in the Secret the chart mounts with `envFrom`.

2. **Leave the bind address on localhost.** The default bind is correct for production. The public surface is the one that needs `0.0.0.0` for scrapes and probes; the private one doesn't, unless the [dashboard](dashboard.md) runs reindexes and reattaches from elsewhere in the cluster (see below).

3. **Reach it through a tunnel.** From the host, the client subcommands already point at the local private surface. From outside, forward the port:

   ```sh
   kubectl -n flusso port-forward deploy/flusso 9465:9465
   flusso indexes --admin-user ops --admin-password "$FLUSSO_ADMIN_PASSWORD"
   ```

4. **Confirm the warning is gone.** Startup logs no longer mention the default password.

## Options and variations

- **Expose it deliberately** only behind something that adds TLS and its own authentication (an ingress with client certificates, a service mesh). The surface itself speaks plain HTTP with Basic auth. When that TLS uses a private CA, give the client subcommands its bundle: `flusso indexes --server https://flusso.internal --ca-file ca.pem` (see [`indexes`](../reference/cli.md#indexes)).
- **Open it to the dashboard only.** The dashboard passes the browser's login through to the private surface, so that surface must be reachable from the dashboard's pod: the Helm chart's `http.privateInCluster` and `service.private.enabled` ([values](../reference/helm-values.md#flusso-chart)). Then restrict who reaches the private Service with a NetworkPolicy ([example](dashboard.md#restrict-the-private-service)).
- **The public surface is read-only** and unauthenticated by design: `/status` reveals counters and the last error string, nothing more. Gate it by network if that's sensitive.
- **Credential checks are constant-time** on both user and password.

## Related

- [HTTP endpoints](../reference/http.md) for what each surface serves.
- [Deploy with Helm](../deploy/helm.md#options-and-variations) for `http.privatePort`.
