# flusso-dashboard

The server behind flusso's dashboard: it serves the dashboard page and passes
the page's calls through to the HTTP surfaces of several flusso instances.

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

`--config`, `--listen` and `--assets` also read `FLUSSO_DASHBOARD_CONFIG`,
`FLUSSO_DASHBOARD_LISTEN` and `FLUSSO_DASHBOARD_ASSETS`; a flag wins over its
variable, and both over the file.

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
  `ca_file`'s certificates (relative to this file), never the OS trust store.
  The file is read at start: a missing file, or one holding no PEM
  certificate, stops the start.
- Any other path is served from `assets`, `index.html` answering a path no
  file matches. The page is not embedded: building the server needs no Node.
- The page's files go out brotli or gzip, as the browser accepts. `/assets/*`
  (Vite's hashed names) is sent `Cache-Control: public, max-age=31536000,
  immutable`, and a missing one is a `404`; `index.html`, under any path, is
  sent `no-cache`, so a new release reaches the next load. Pass-through
  answers are neither compressed nor given a `Cache-Control`.
- The page's source is `frontend/`; `npm run build -w apps/dashboard/frontend`
  (at the repository root) writes it to `dist/`, which is never committed.
  `just dashboard` builds it and serves it against the dev stack, with
  `dashboard.example.toml`.

The binary stops on SIGINT or SIGTERM once the open requests are answered.
Not published to crates.io: it ships as the `flusso-dashboard` image (the
`Dockerfile`'s `dashboard` target) and the `deploy/helm/flusso-dashboard` chart.
