# flusso-design

The program behind the visual designer: its flags and variables, what it makes of the folder it's pointed at, its login, how it stops, and its Docker image. To open it, see [Design a schema visually](../author/design-visually.md); what's on the page is in [Designer reference](../author/designer-reference.md).

## Flags and environment variables

| Flag | Variable | Default | Meaning |
| --- | --- | --- | --- |
| `-c`, `--config <path>` | `FLUSSO_CONFIG` | `flusso.toml` | The deployment to edit. May not exist yet. |
| `--address <ip:port>` | `FLUSSO_DESIGN_ADDRESS` | `127.0.0.1:7700` | Where to listen. Any address but a loopback one needs a password. |
| `--no-open` | `FLUSSO_DESIGN_NO_OPEN` | off | Don't open a browser. The variable takes `true` or `false`. |
| `--password <password>` | `FLUSSO_DESIGN_PASSWORD` | none | The [login's](#login) password. An empty one counts as unset. |
| `--user <user>` | `FLUSSO_DESIGN_USER` | `admin` | The login's user, asked for only with a password. It can't hold a `:`. |

- **A flag wins** over its variable.
- **Prefer the variable for the password**: a flag shows in the process list.
- **The database** is the one the config names. The [variables that fill or override a connection](environment.md#config-values), such as `SOURCE_POSTGRES_CONNECTION_URL`, work here as in `flusso run`.
- **Logs** go to stderr and follow `RUST_LOG`, `FLUSSO_LOG_FORMAT` and `NO_COLOR` ([logging](environment.md#logging-and-telemetry)). The designer exports no traces or metrics: it ignores the `OTEL_*` variables.

## The config's folder

The designer edits the folder `--config` lies in.

| At start | What happens |
| --- | --- |
| the folder has no `flusso.toml` | an empty project opens; the first save creates the file |
| the folder doesn't exist or can't be read | the designer doesn't start, and says so |
| the folder can't be written | it starts and logs `the designer can't save in <folder>` with the reason; editing works, a save fails (checked on Linux and macOS) |

## Login

One user and one password, over HTTP Basic: the browser asks for them.

| Listening on | Password set | Not set |
| --- | --- | --- |
| a loopback address (`127.0.0.1`, `::1`) | asked for | no login; answers only to `localhost` and loopback addresses |
| any other (`0.0.0.0` too) | asked for | doesn't start |

The login covers the page and the API. `GET /healthz` alone is open: it answers `ok`.

### Over a network

> ⚠️ **Warning** — the designer speaks plain HTTP, so anyone on the way can read the password. Whoever logs in can read and change the project. Over a network, put a reverse proxy that speaks HTTPS in front.

The proxy must pass the browser's `Host` header on with its port, or the designer refuses the page's requests. nginx replaces it unless told not to:

```nginx
location / {
    proxy_pass http://127.0.0.1:7700;
    proxy_set_header Host $http_host;
}
```

### Requests it refuses

| Request | Answer |
| --- | --- |
| without the login, or with a wrong one | `401` |
| for a host name that isn't loopback, while there is no login | `403`, `open the designer as localhost or 127.0.0.1` |
| sent by another website | `403`, `the designer refuses requests from another website` |

No page may show the designer in a frame.

## Stopping

Ctrl-C, `SIGTERM` and `SIGHUP` stop it. Open connections get 5 s. To force it, send the signal twice quickly, or any three within a second: the exact rule is [`flusso run`'s](cli.md#stopping). A save cut short is [settled on the next start](../author/designer-reference.md#when-a-save-is-cut-short).

## Image

`alias2k/flusso-design` (mirror: `ghcr.io/alias2k/flusso-design`) holds the program and nothing else: no shell. It runs as uid 65532 unless `--user` says otherwise, and sets:

| Variable | Value | So |
| --- | --- | --- |
| `FLUSSO_CONFIG` | `/config/flusso.toml` | mount the config's folder at `/config` |
| `FLUSSO_DESIGN_ADDRESS` | `0.0.0.0:7700` | publish port 7700, and set `FLUSSO_DESIGN_PASSWORD`: without it the container exits |
| `FLUSSO_DESIGN_NO_OPEN` | `true` | open the page yourself |
| `XDG_STATE_HOME` | `/state` | mount a volume there to keep [what an interrupted save is recovered from](../author/designer-reference.md#whose-save-is-recovered) |

- **Mount the folder, not the file.** A save creates and renames files beside `flusso.toml`.
- **Run as the folder's owner**, `--user "$(id -u):$(id -g)"`: it can then write there, and the files stay yours.
- **One state volume per project.** Every project is `/config` inside its container, so two sharing a volume would show each other's recovery notices.
- **A schema outside the mounted folder can't be reached.** If `flusso.toml` names `../shared/users.schema.yml`, mount the folder above and name the file: `-v "$PWD/..:/config" -e FLUSSO_CONFIG=/config/search/flusso.toml`.
