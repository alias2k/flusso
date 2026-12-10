# flusso-dashboard

The server behind flusso's dashboard: it serves the dashboard page and passes
the page's calls through to the HTTP surfaces of one or several flusso
instances.

flusso's listeners speak no TLS, send no CORS headers, and the private one
should stay inside the cluster. The dashboard sits beside them: the browser
talks to it alone, and it forwards a fixed set of routes. It is a
**pass-through proxy holding no credentials**: the page's `Authorization`
header reaches flusso's private surface untouched, and the proxy adds none.

```toml
listen = "0.0.0.0:8080"   # default 127.0.0.1:8080
assets = "dist"           # the built page, beside this file; default "dist"
ca_file = "private-ca.pem" # optional: PEM CA certificates for https:// instances

[[instance]]
name = "prod"
public_url = "http://flusso-prod:9464"
private_url = "http://flusso-prod:9465"
```

```sh
flusso-dashboard --config dashboard.toml
```

Watching one flusso needs no file, only its two addresses:

```sh
FLUSSO_DASHBOARD_PUBLIC_URL=http://flusso:9464 \
FLUSSO_DASHBOARD_PRIVATE_URL=http://flusso:9465 \
flusso-dashboard
```

| Flag | Variable | Meaning |
| --- | --- | --- |
| `--config` | `FLUSSO_DASHBOARD_CONFIG` | the config file |
| `--listen` | `FLUSSO_DASHBOARD_LISTEN` | over the file's `listen` |
| `--assets` | `FLUSSO_DASHBOARD_ASSETS` | over the file's `assets` |
| `--ca-file` | `FLUSSO_DASHBOARD_CA_FILE` | over the file's `ca_file` |
| `--public-url` | `FLUSSO_DASHBOARD_PUBLIC_URL` | the one flusso's public address |
| `--private-url` | `FLUSSO_DASHBOARD_PRIVATE_URL` | the one flusso's private address |
| `--name` | `FLUSSO_DASHBOARD_NAME` | the one flusso's name, default `flusso` |

A flag wins over its variable, both win over the file, and an empty variable
counts as unset. The two URLs go together, and never beside a config file:
either stops the start.

| Dashboard route | Forwards to |
| --- | --- |
| `GET /healthz` | none: `200` while the server runs (for probes) |
| `GET /api/instances` | none: the configured names, never the URLs |
| `GET /api/instances/{instance}/status` | public `GET /status` |
| `GET /api/instances/{instance}/metrics` | public `GET /metrics` |
| `GET /api/instances/{instance}/indexes` | private `GET /indexes` |
| `POST /api/instances/{instance}/indexes/{index}/reindex` | private `POST /indexes/{index}/reindex` |
| `POST /api/instances/{instance}/indexes/{index}/reattach` | private `POST /indexes/{index}/reattach` |

- The query string is forwarded as written; the upstream status and body come
  back as they are, with `Content-Type` and `Retry-After`.
- `WWW-Authenticate` is never forwarded, so a `401` doesn't open the browser's
  own login dialog.
- A call has 2 s (a reattach 35 s). An instance that doesn't answer in time
  is a `502` with a JSON reason, an unknown instance a `404`.
- An `https://` instance is verified against the Mozilla root bundle plus
  `ca_file`'s certificates (relative to the config file; `--ca-file` to the
  working directory), never the OS trust store.
  The file is read at start: a missing file, or one holding no PEM
  certificate, stops the start.
- Any other path is one of the page's files, read from `assets`: compressed,
  cached by name, a missing `/assets/*` file a `404`, and `index.html` for any
  other path. The page is not embedded: building the server needs no Node.
- The page's source is `frontend/`; `npm run build -w apps/dashboard/frontend`
  (at the repository root) writes it to `dist/`, which is never committed.
  `just dashboard` builds it and serves it against the dev stack, with
  `dashboard.example.toml`.

The binary stops on SIGINT or SIGTERM once the open requests are answered.
Not published to crates.io: it ships as the `flusso-dashboard` image (the
`Dockerfile`'s `dashboard` target) and the `deploy/helm/flusso-dashboard` chart.

The whole contract (config, routes, how the page's files are served, health
rules) is the manual's [Dashboard reference](https://alias2k.github.io/flusso/main/reference/dashboard.html).
