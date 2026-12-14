# Dashboard

Everything `flusso-dashboard` reads and serves: its config file, its flags and variables (enough on their own for one instance), its routes, its image, and the rules behind the page's colours. The how-to is [Watch several instances on the dashboard](../operate/dashboard.md).

## Config file

`dashboard.toml`, TOML. Unknown keys are refused. Watching one flusso needs no file: see [One instance, no file](#one-instance-no-file).

| Key | Type | Default | Meaning |
| --- | --- | --- | --- |
| `listen` | string | `127.0.0.1:8080` | The address the server binds, `host:port`. Loopback by default, since the page drives reindexes: listening wider is the deployment's choice. |
| `assets` | string | `dist` | The folder of the built page, relative to the config file. How its files are served is in [The page's files](#the-pages-files). |
| `ca_file` | string | none | A PEM file of CA certificates an `https://` instance may be signed by, trusted beside the Mozilla root bundle (never the OS trust store). Relative to the config file. Read at start: a missing file, or one with no PEM certificate, stops the start. |
| `[[instance]]` | list of table | — | The flusso instances, in the instance menu's order. At least one. |
| `instance.name` | string | — | The name the page shows and addresses the instance by. Non-empty, unique. The only part of an instance the page ever sees. |
| `instance.public_url` | string | — | Base URL of the instance's [public surface](http.md) (`/status`, `/metrics`). |
| `instance.private_url` | string | — | Base URL of its private surface (`/indexes`, reindex, reattach). |

Both URLs must be plain `http://` or `https://` bases: no query, no fragment, no `user:password@`. A path is kept, so `https://gw.internal/flusso-prod/` works behind a gateway. The URLs are reached from the dashboard's host, never from the browser.

## Flags and environment variables

| Flag | Variable | Default | Meaning |
| --- | --- | --- | --- |
| `--config` | `FLUSSO_DASHBOARD_CONFIG` | `dashboard.toml` | The config file. A folder there, or nothing, counts as no file. |
| `--listen` | `FLUSSO_DASHBOARD_LISTEN` | the file's `listen`, else `127.0.0.1:8080` | Replaces `listen`. |
| `--assets` | `FLUSSO_DASHBOARD_ASSETS` | the file's `assets`, else `dist` | Replaces `assets`. A relative path is taken from the working directory, not the config file's folder. |
| `--ca-file` | `FLUSSO_DASHBOARD_CA_FILE` | the file's `ca_file` | Replaces `ca_file`, or sets it with no file. A relative path is taken from the working directory. |
| `--public-url` | `FLUSSO_DASHBOARD_PUBLIC_URL` | none | The one instance's `public_url`. |
| `--private-url` | `FLUSSO_DASHBOARD_PRIVATE_URL` | none | The one instance's `private_url`. |
| `--name` | `FLUSSO_DASHBOARD_NAME` | `flusso` | The one instance's `name`. |
| — | `RUST_LOG` | `info` | Log filter, as for [flusso](environment.md#logging-and-telemetry). Logs go to stderr; `NO_COLOR` turns colour off. |

A flag wins over its variable, both over the file. An empty `FLUSSO_DASHBOARD_*` variable counts as unset. `--version` and `--help` print as usual. The server stops on `SIGINT` or `SIGTERM` once its open requests are answered.

### One instance, no file

`--public-url` and `--private-url` together make one instance, and no config file is read. The URLs follow the file's rules. The start is refused, with the reason in the log, when:

- one URL is set without the other;
- the name is set without the URLs;
- `--name` is given an empty value;
- both URLs are set and there is a config file too, at the `--config` path: remove one or the other;
- there are no URLs and no config file.

## Routes

The server forwards a fixed set of routes and nothing else. Any other path outside `/api` is one of [the page's files](#the-pages-files).

| Route | Forwards to |
| --- | --- |
| `GET /healthz` | nothing: `200` while the server runs. Calls no instance, so a flusso that is down never fails a probe. |
| `GET /api/instances` | nothing: the configured names, never the URLs. |
| `GET /api/instances/<instance>/status` | public [`GET /status`](http.md#get-status) |
| `GET /api/instances/<instance>/metrics` | public [`GET /metrics`](http.md#get-metrics) |
| `GET /api/instances/<instance>/indexes` | private [`GET /indexes`](http.md#get-indexes) |
| `POST /api/instances/<instance>/indexes/<index>/reindex` | private [`POST /indexes/<index>/reindex`](http.md#post-indexesnamereindexsinkname) |
| `POST /api/instances/<instance>/indexes/<index>/reattach` | private [`POST /indexes/<index>/reattach`](http.md#post-indexesnamereattachsinknameaccept_gaptrue) |

- **Pass-through, holding no credentials.** The request's `Authorization` header reaches the private surface untouched; the proxy adds none. The query string goes as written.
- **The answer comes back as flusso gave it**: status, body, `Content-Type`, `Retry-After`. `WWW-Authenticate` is dropped, so a `401` never opens the browser's own login dialog.
- **Time limits.** A call has 2 s, a reattach 35 s. No answer in time, or no connection, is a `502` with a JSON `error`. An unknown instance or route is a `404`.
- **Nothing added.** A pass-through answer is never compressed and gets no `Cache-Control`.

### The page's files

Every path outside `/healthz` and `/api` is read from `assets`:

| Path | Answer | `Cache-Control` |
| --- | --- | --- |
| `/assets/<file>`, the file exists | the file (Vite's content-hashed names) | `public, max-age=31536000, immutable` |
| `/assets/<file>`, no such file; `/assets`; `/assets/` | `404`, never the page | `no-cache` |
| any other path a file matches | the file | `no-cache` |
| any other path | `index.html`, so the page's own routes load it | `no-cache` |

- **Compressed** as the browser's `Accept-Encoding` allows: brotli or gzip, else as is. Bodies under 32 bytes and images (SVG aside) go uncompressed.
- **Checked cheaply.** Every file found carries an `ETag` and a `Last-Modified`, so checking one that hasn't changed answers `304` without the body.
- **Why the split.** A hashed name never changes its content, so a browser keeps it for a year; `index.html` is checked on every load, so a new release reaches the next one. A `404` under `/assets/` stays uncached: the file may be deployed a moment later.

## Image

| | |
| --- | --- |
| Repository | `alias2k/flusso-dashboard` on Docker Hub; `ghcr.io/alias2k/flusso-dashboard` mirrors it. |
| Tags | The same as [flusso's image](../deploy/docker.md#steps), pushed by the same release: `flusso-dashboard:X.Y.Z` is built from the commit `flusso:X.Y.Z` is, and watches that flusso. `nightly` and `X.Y-rc` too. |
| Base | `gcr.io/distroless/cc-debian13:nonroot` (Debian 13): no shell, no OS trust store (none needed, see `ca_file`). Runs as uid/gid 65532. |
| Entrypoint | `/usr/local/bin/flusso-dashboard` |
| Port | `8080` |
| Set in the image | `FLUSSO_DASHBOARD_CONFIG=/config/dashboard.toml`, `FLUSSO_DASHBOARD_LISTEN=0.0.0.0:8080`, `FLUSSO_DASHBOARD_ASSETS=/app/dist` (the page built into the image). So a mounted file's `listen` and `assets` are ignored. Don't empty one: it then counts as unset. An empty `FLUSSO_DASHBOARD_LISTEN` falls back to loopback (unless a mounted file sets `listen`), and nothing outside the container reaches the server. |

The crate is `flusso-dashboard` (`apps/dashboard`), `publish = false`: the image and the [Helm chart](helm-values.md#flusso-dashboard-chart) are how it ships.

## Polling

- **The selected instance** is polled for `/status` every 2 s, the others every 10 s. A poll waits for its answer (5 s at most) before the next is scheduled.
- **`/metrics`** is asked for the selected instance only, beside its `/status`, for the flush latency chart. A failed one shows on that chart alone, never in the health.
- **A hidden tab** polls nothing; on return every instance is polled at once.
- **The charts' window** is the last 15 minutes, in the tab's memory only: a reload starts it empty. A restart of the instance (a new `pid`, or less uptime than the time since the last poll allows) starts a new series, drawn with a gap, and rates and growth are read within the latest series.

## Health rules

Each instance is **red**, **amber** or **green**, from its latest poll and the window. The dots in the header and the instance menu, the page's first card and the problem list read the same rules, so a problem has one level wherever it shows. The first card says it in words: *Unhealthy*, *Needs a look* or *Healthy*. Grey (*Waiting for the first answer*) means no poll has answered or failed yet.

**Red**:

| Problem | From |
| --- | --- |
| Doesn't answer | the `/status` call failed or timed out |
| Its answer can't be read | the answer isn't a `/status` document as flusso writes it |
| Phase `stopped` | `phase` |
| A sink failed | `sinks.<name>.phase` is `failed` |
| An index is down | `ingest.indexes.<index>.state` is `down` |
| New engine errors | `errors` grew within the latest series of the window |
| Documents quarantined | `sinks.<name>.documents_quarantined` > 0 |
| A lane refused, blocked or detached | `sinks.<name>.lanes.<index>.health`, and every entry of `detached` |

**Amber**:

| Problem | From |
| --- | --- |
| Phase `starting`, `backfilling` or `stopping` | `phase` |
| A transaction waits to become visible | `visibility_wait_seconds` is set |
| A source query is slow | `slow_query` is set; the line says how long it has run and what it is for |
| The slot lag keeps growing | `slot_lag_bytes` rose 3 times in a row, each to a new value. A fall ends the streak, and so does one value held over 30 s (about two of flusso's [lag samples](cli.md#run)). Repeats of one value aren't counted either way. |
| Documents failed to build | `script_failures.<index>.count` > 0 |
| A backfill retries | `ingest.indexes.<index>.backfill.state` is `retrying` |
| A lane is being staged again | lane `health` is `restaging` |
| A lane waits to be attached, or is being rebuilt | the lane's `attaching` is `true`, or it carries `rebuilding` |
| An unknown state | a deployment or sink phase, lane health, ingest state or backfill state this dashboard doesn't know (a newer flusso's). Never read as fine. |

**Green**: none of the above. The fields are on [HTTP endpoints](http.md#get-status).

The problem list groups repeats (150 lanes being rebuilt are one line) and puts red before amber.

## The sinks × indexes matrix

The page ends with one card per sink, then the matrix: one row per index; a column per sink, then **Waiting**, **Failed docs**, **All sinks** and the row's `⋯`.

**Sink cards** show the sink's phase (`sinks.<name>.phase`), with a dot when it isn't `live`: red for `failed` or `stopped`, amber otherwise. Beside it: changes in flight, the write rate over the last 30 s, and how far its searchable position trails its applied one. A figure with no value yet (no rate before two polls) reads `none`.

**Columns:**

| Column | Shows | From |
| --- | --- | --- |
| Index | The name, then its tags. A tag when the ingest side is unusual, none otherwise: `down` (hover: the last live failure and the live restarts), `exempt` or `frozen`, `held: budget` or `held: lane`, `not working` (left out when `down`). | `ingest.indexes.<index>`: `state`, `last_error.live`, `restarts.live`, `exemption`, `held_by`, `working` |
| One per sink | The sink's [index state](http.md#index-states), and a `⋯` when the cell offers an operation; `N queued` while the lane holds items not written yet; the lane's health when it isn't `open`, with its stall and reason. | `sinks.<name>.indexes.<index>`, `sinks.<name>.lanes.<index>`: `outstanding`, `health`, `stall_seconds`, `reason` |
| Waiting | Documents not yet built and how long the oldest change has waited, e.g. `1,204 · 12s`. A muted `0` until the oldest change has waited a whole second: under steady writes documents wait a few milliseconds, which would flicker. A muted `–` when the instance doesn't report `backlog_seconds` for the index (an older flusso, or no ingest entry). | `ingest.indexes.<index>`: `documents_waiting`, `backlog_seconds` |
| Failed docs | Documents that failed to build (hover: the last one's id, field, message and time). A muted `0` when none did. | `script_failures.<index>` |
| All sinks | The index's state across sinks. A backfill adds `· retry in 30s` (`retry due` once past), or `· waits for the index`. | `indexes.<index>`, `ingest.indexes.<index>.backfill`: `state`, `retry_at` |
| (last, unlabelled) | The row's `⋯`, when some sink can reindex the index. | as Reindex below |

`seeded`, `live only` and `disabled` are muted; `unseeded` and `detached` show at warning strength; every other state at full strength, so what isn't settled stands out. A flusso that doesn't send a field shows nothing for it, except Waiting's `–`.

- **Row order.** Red rows first, then amber (a problem naming the index), then busy rows (backfilling, rebuilding, an operation pending, a sink with a problem of its own, an ingest tag other than `held`, something in Waiting), then settled rows (seeded or live only with every lane `open`, or disabled). By name within each. A `held` tag shows but moves no row: a healthy sink at its limit holds its builder now and then, and a row unfolding with each hold would make the list jump.
- **Folding.** Past 10 matching rows, the settled ones fold behind one line, when at least two would. The name filter counts the red and amber rows it hides.
- **Sorting.** A click on Index, Waiting or Failed docs sorts every matching row by it: names A to Z first, numbers largest first; a second click reverses, a third goes back to the default order. Waiting sorts by documents, then by seconds. Ties go by name. While a sort is on, nothing folds.
- **The menu.** A right-click on a row or a `⋯` opens one menu. On a sink cell it holds that cell's operations, headed by the sink, then the row's, headed by the index; anywhere else on the row, the row's alone. A section with nothing to offer is left out; with no section, a right-click gets the browser's own menu. While an operation is being sent its `⋯` is disabled and its section left out. Signed out, every operation shows locked and picking one opens the sign-in.
- **Reindex** is offered on every lane of a sink that can backfill, except where flusso would [skip it](http.md#a-reindex-that-is-skipped): a rebuild starting, running on an open lane, or parked on its seed (`seed_blocked`). A row's menu reindexes on every sink.
- **Reattach** is offered only on a `detached` lane of a sink with `backfill = false` (`sinks.<name>.backfill`), not already attaching. It always sends `accept_gap=true`, after a confirmation naming the gap.
- **A requested mark** stays on the cell until `/status` shows the operation's end: the lane `open` again and the index seeded (live only, after a reattach).

## Sign-in

Per instance, HTTP Basic, checked with `GET /api/instances/<instance>/indexes`: `200` signs in, `401` is a wrong login. The `Authorization` header is kept in the tab's `sessionStorage` only (never `localStorage`, never a cookie), so it lasts as long as the tab. A `401` on any operation signs that instance out. Reading needs no sign-in.

## Example

```toml
listen = "0.0.0.0:8080"
ca_file = "private-ca.pem"

[[instance]]
name = "prod"
public_url = "https://flusso-prod.internal:9464"
private_url = "https://flusso-prod.internal:9465"

[[instance]]
name = "staging"
public_url = "http://flusso-staging.staging.svc:9464"
private_url = "http://flusso-staging-private.staging.svc:9465"
```
