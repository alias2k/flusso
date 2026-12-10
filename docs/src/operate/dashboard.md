# Watch several instances on the dashboard

Run `flusso-dashboard`, point it at one flusso or several, and read their status, charts and problems in the browser, with reindex and reattach a click away.

## When to use this

Several flussos (prod, staging, a few tenants) and nobody wants to `curl /status` each one, or one flusso with hundreds of indexes where a terminal can't show what needs a look. The dashboard is a small server and a page: the server forwards the page's calls to each instance's HTTP surfaces and holds no credentials; the page polls, charts and judges.

It doesn't replace Prometheus and the alerts ([Watch it run](watch-it-run.md)): it keeps 15 minutes in the browser's memory, alerts nobody, and sees nothing while no tab is open.

## Steps

1. **Make the private surface reachable, if you want the operations.** Reading needs only each instance's public surface. Reindex and reattach go to the private one, which flusso binds to `127.0.0.1` by default, so the dashboard's host must reach it:

   - **Helm**: on the flusso chart, put the admin password in a Secret, then set `http.privateInCluster: true` and `service.private.enabled: true`. The private surface is then the Service `<fullname>-private` on 9465. The chart refuses it while the password may be the default ([the rule](../reference/helm-values.md#the-admin-password-rule)).
   - **Elsewhere**: `--private-address 0.0.0.0:9465` (or `FLUSSO_PRIVATE_ADDRESS`) with `FLUSSO_ADMIN_PASSWORD` set ([Secure the private surface](private-surface.md)).

   Without it the page still shows everything; signing in fails with *The login couldn't be checked*.

2. **Name the instances.** Each has the base URLs of its two surfaces, as the dashboard's host reaches them (never the browser).

   - **One flusso** needs no file: its two URLs go in environment variables, in the next step. On Helm, use the chart's values instead.
   - **Several** go in a `dashboard.toml`, one `[[instance]]` each:

     ```toml
     [[instance]]
     name = "prod"
     public_url = "http://flusso-prod:9464"
     private_url = "http://flusso-prod-private:9465"

     [[instance]]
     name = "staging"
     public_url = "http://flusso-staging.staging.svc:9464"
     private_url = "http://flusso-staging-private.staging.svc:9465"
     ```

   Every key and variable is in [Dashboard](../reference/dashboard.md#config-file).

3. **Run it.** Pick one:

   - **Docker, one flusso**: give its two URLs. Here flusso is a container named `flusso` on the network `my-network`:

     ```sh
     docker run --rm -p 8080:8080 --network my-network \
       -e FLUSSO_DASHBOARD_PUBLIC_URL=http://flusso:9464 \
       -e FLUSSO_DASHBOARD_PRIVATE_URL=http://flusso:9465 \
       alias2k/flusso-dashboard:X.Y.Z
     ```

   - **Docker, several**: mount the file over the image's `/config`:

     ```sh
     docker run --rm -p 8080:8080 \
       -v "$PWD/dashboard.toml:/config/dashboard.toml:ro" \
       alias2k/flusso-dashboard:X.Y.Z
     ```

     Either way, use the tag of the flusso it watches ([Ship with Docker](../deploy/docker.md#the-dashboard-image)).

   - **Helm**: the `flusso-dashboard` chart renders the file from values:

     ```yaml
     config:
       instances:
         - name: prod
           publicUrl: http://flusso-prod:9464
           privateUrl: http://flusso-prod-private:9465
     ```

     ```sh
     helm install dashboard ./deploy/helm/flusso-dashboard \
       --namespace flusso --create-namespace -f dashboard-values.yaml
     ```

     The default instance list matches a flusso release named `flusso` with the private Service on. Every value is in [Helm chart values](../reference/helm-values.md#flusso-dashboard-chart).

   - **From the repository**: `just dashboard` builds the page (needs Node) and serves it at `http://127.0.0.1:8080` against `just run`'s flusso (`apps/dashboard/dashboard.example.toml`). Or `docker compose --profile dashboard up -d --build dashboard` builds the image and serves it at `http://localhost:8081`, reaching the host's flusso as `host.docker.internal` (`dev/dashboard/dashboard.toml`), so that flusso must listen beyond loopback.

4. **Verify.** `curl localhost:8080/healthz` answers `200`, and the log says `dashboard listening` with the instance names. Open the page: the dot beside the instance's name turns from grey to a colour within a few seconds. With several, click the name to see them all. An instance that stays red with *Doesn't answer* has a URL the dashboard's host can't reach.

5. **Sign in where you need the operations.** Reading needs no login. On an instance's page, **Sign in** takes the user and password of that instance's private surface (`FLUSSO_ADMIN_USER`/`FLUSSO_ADMIN_PASSWORD`), one login per instance. It lasts as long as the tab: closing it signs out.

## Read the page

A header runs across the top and stays put while the page scrolls below it. Both share one centred column, so a very wide screen leaves margins at the sides. The page's blocks sit on one grid (twelve columns on a wide screen, two on a tablet, one on a phone), top to bottom:

- **The first card** starts with the health word (*Healthy*, *Needs a look* or *Unhealthy*) and how many red and amber problems there are. Below: the phase, pid, uptime, slot lag and what pins it, the visibility wait, the applied and searchable positions, and engine errors with the last one. While the instance doesn't answer, it keeps the last answer, marked as such.
- **The problem list** says why the dot isn't green, red first, repeats grouped into one line. Each problem names what to look at: a lane, an index, a sink. The rules behind each colour are in [Health rules](../reference/dashboard.md#health-rules).
- **The charts**, two to a row: throughput, changes in flight per sink, slot lag with a drain estimate, and flush latency p50/p99 per sink (from `/metrics`). Each sink keeps one colour across all four.
- **The sink cards**, four to a row on a wide screen, two on a tablet: each sink's phase, changes in flight, write rate and searchable gap. A figure with nothing to show yet reads `none`.
- **The matrix** ends the page, since it grows with the index count. See below.

What a red or amber problem means for flusso, and what to do about it, is in the runbooks: [A lane is stalled](stalled-lane.md), [Handle rejected documents](rejected-documents.md), [Bring back a detached index](detached-index.md).

### Switch instances

The header holds the shown instance's name and its dot: red, amber or green, grey until the first answer. The language and theme switches are on the right.

- **One instance**: the name is plain text, with nothing to open.
- **Several**: the name is a button. It slides a menu in from the left: every instance in the file's order, with its dot and what's wrong (`2 red, 1 amber`, or `No problems`). The shown one has a check mark.
- **Trouble elsewhere**: *2 others have problems* appears beside the name when other instances are red or amber, its dot in the worst colour among them. It opens the menu too.
- **Closing the menu**: pick an instance, click outside, or press Escape or the `×`.
- **Links**: the URL (`#/<instance>`) names the shown instance, so a link opens on it. Ctrl-click (⌘-click on a Mac) a menu row to open it in another tab.

The shown instance is polled more often than the others ([Polling](../reference/dashboard.md#polling)), so another's dot may lag by some seconds.

### The charts

- **Time** runs along the bottom as `HH:mm:ss` in the reader's clock, ticks spaced so no two labels overlap or clip. On a narrow chart it labels just the two ends.
- **Values** start at zero. Counts tick at whole numbers and bytes at whole units (KiB, MiB, …), so no label repeats.
- **The first poll** draws a single point at the right edge of a full 15-minute axis; the lines grow leftward from there. Before any answer the axis is the 15 minutes up to now.
- **A restart** of flusso shows as a gap. The window lives in the tab: a reload starts it empty. Hover a chart for each line's value at that instant.

### The matrix

A row per index, a column per sink, then Waiting, Failed docs, All sinks and a last column holding the row's `⋯`. Each sink cell shows what that sink holds of the index ([index states](../reference/http.md#index-states)) and its lane's health when it isn't `open`. Every column is in [the matrix reference](../reference/dashboard.md#the-sinks--indexes-matrix).

- **What stands out.** Settled states are muted, so the rest catch the eye. A tag after the name (`down`, `exempt`, `held: lane`, …) flags an unusual ingest side; hover `down` or a failure count for the detail.
- **Zero is muted, not blank.** Waiting and Failed docs show a grey `0` when nothing waits or failed. Waiting shows a grey `–` instead when the instance doesn't report it (an older flusso); hover it to see why.
- **Order.** Rows needing a look come first. Past 10 rows the settled ones fold behind one line, so hundreds of indexes show the few that matter. The filter narrows by name and counts the troubled rows it hides. Click Index, Waiting or Failed docs to sort by it; a third click goes back.
- **Hover** highlights the row under the pointer, or the one holding the keyboard focus.
- **Wide matrices** scroll sideways inside their card; the page itself never does.

### On a phone

The header keeps the instance's name and shortens the rest: no `flusso /` before it, a dot alone for the others' problems, and the language as its code. The menu works the same. Every block takes the full width, in the order above, and Tab follows what is seen.

## Reindex and reattach

Every operation lives in one menu. Open it three ways:

- **A sink cell's `⋯`**, next to the state: that cell's operations, headed by the sink's name, then the row's, headed by the index's.
- **The `⋯` at the row's end**: the row's operations alone.
- **A right-click** on the row: on a sink cell, as its `⋯`; anywhere else, as the row's. A row with nothing to offer gets the browser's own menu.

A `⋯` shows only where there is something to offer. The menu follows its row when a poll moves it, and closes onto its `⋯` when the row leaves sight or the page is scrolled by hand (a scroll the page makes on its own, as a problem appears above, doesn't close it). Escape, a pick, a click outside or a second press on the `⋯` close it too.

- **Reindex** (on a cell) rebuilds the index into a new generation on that sink and backfills it; reads stay on the old one until it is seeded ([Reindex without downtime](reindex.md)). **Reindex on every sink** (the row's section) asks every sink at once. The menu leaves it out where flusso would skip it, such as a rebuild already under way.
- **Reattach, accepting the gap** shows only on a detached lane of a sink with `backfill = false`, which can't rebuild. It accepts the gap: what changed while detached never reaches the index ([Bring back a detached index](detached-index.md)).

Then:

1. **Signed out**, every item shows a lock; picking one opens the sign-in first, then carries on.
2. **Confirm.** Each operation asks first; a reattach's confirmation says since when the gap runs.
3. **Watch the cell.** It shows `Sending…`, then the request until `/status` shows the operation done. A sink flusso skipped shows its reason on its own cell. A `401` signs the instance out: sign in again.

## Options and variations

- **https instances.** flusso's listeners speak plain HTTP, so an `https://` URL means a TLS proxy or mesh in front of them. The dashboard verifies it against the Mozilla roots, plus `ca_file` for a private CA (the chart's `caFile.existingSecret`).
- **Several replicas** work: the server keeps no state.
- **Logs** go to stderr; an instance that times out or can't be reached is logged as a warning. `RUST_LOG` sets the filter.

## Security

- **The dashboard holds no credentials.** The browser sends the Basic auth header with each operation; the proxy forwards it untouched and adds none. The password is kept in the tab's `sessionStorage`, never in a cookie or `localStorage`.
- **Basic auth travels in plain text** between the dashboard and a `http://` instance. Inside one cluster that is often accepted; otherwise make the instances `https://` (`ca_file` for a private CA).
- **The page has no login of its own.** Anyone who reaches it reads every instance's status, the last error strings included. Keep the Service internal, or put the chart's ingress behind your controller's authentication.
- **Whoever reaches the private Service with the password can reindex**, dashboard or not. Restrict it to the dashboard (below), and keep the password in a Secret, not in values.

### Restrict the private Service

With a CNI that enforces NetworkPolicies, admit only the dashboard's pods to flusso's private port. This allows everything else on the public one (probes, Prometheus):

```yaml
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata:
  name: flusso-private-from-dashboard
  namespace: flusso
spec:
  podSelector:
    matchLabels:
      app.kubernetes.io/name: flusso
  policyTypes: [Ingress]
  ingress:
    - from:
        - podSelector:
            matchLabels:
              app.kubernetes.io/name: flusso-dashboard
      ports:
        - port: 9465
    - ports:
        - port: 9464
```

Add a `namespaceSelector` beside the `podSelector` when the dashboard runs in another namespace.

## Related

- [Dashboard](../reference/dashboard.md): config, flags, routes, image, health rules.
- [Helm chart values](../reference/helm-values.md): both charts.
- [Watch it run](watch-it-run.md): Prometheus, Grafana and alerts.
