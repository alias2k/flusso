//! The dashboard's HTTP surface: a fixed set of `/api` routes, each passed
//! through to one route of one flusso instance, and the page's static files.
//!
//! | Dashboard route | flusso route |
//! | --- | --- |
//! | `GET /healthz` | none: `200` while the server runs |
//! | `GET /api/instances` | none: the configured names |
//! | `GET /api/instances/{instance}/status` | public `GET /status` |
//! | `GET /api/instances/{instance}/metrics` | public `GET /metrics` |
//! | `GET /api/instances/{instance}/indexes` | private `GET /indexes` |
//! | `POST /api/instances/{instance}/indexes/{index}/reindex` | private `POST /indexes/{index}/reindex` |
//! | `POST /api/instances/{instance}/indexes/{index}/reattach` | private `POST /indexes/{index}/reattach` |
//!
//! The query string goes through as written. On a private route the page's
//! `Authorization` header goes through untouched, and nothing else is added:
//! the proxy holds no credentials. The upstream status and body come back as
//! they are, with only `Content-Type` and `Retry-After` of the upstream
//! headers. An instance that can't be reached in time answers `502`, an
//! unknown one `404`, both with a JSON `error`.
//!
//! An `https://` instance is verified against the Mozilla roots plus the
//! config's `ca_file`, read when the router is built, so a bad file fails the
//! start.
//!
//! The page's files are compressed (brotli or gzip, as the browser accepts)
//! and cached by name: `/assets/*` holds Vite's hashed files, sent
//! `Cache-Control: public, max-age=31536000, immutable`, while `index.html`,
//! answering every other path, is sent `no-cache`, so a new release reaches
//! the next load. A missing file under `/assets/` is a `404`, never the page.
//! A pass-through answer is neither compressed nor given a `Cache-Control`.
//!
//! ```no_run
//! # async fn serve() -> Result<(), Box<dyn std::error::Error>> {
//! let config = dashboard::Config::load(
//!     std::path::Path::new("dashboard.toml"),
//!     dashboard::GivenInstance::default(),
//!     dashboard::Overrides::default(),
//! )?;
//! let router = dashboard::router(&config, dashboard::Timeouts::default())?;
//! let listener = tokio::net::TcpListener::bind(config.listen).await?;
//! dashboard::serve(listener, router, std::future::pending()).await?;
//! # Ok(())
//! # }
//! ```
//!
//! # Not here
//!
//! The configuration is `crate::config`'s; flags, signals and logging are
//! `crate::cli`'s.

use std::error::Error;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::body::Body;
use axum::extract::{Path as RoutePath, RawQuery, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, HeaderName, RETRY_AFTER};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::map_response;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::json;
use tokio::net::TcpListener;
use tower_http::compression::CompressionLayer;
use tower_http::services::{ServeDir, ServeFile};
use url::Url;

use crate::config::{Config, Instance};

/// How long a call to flusso may take, connect to last body byte.
///
/// flusso answers its status and index listing at once, so two seconds only
/// passes for an instance that is down or unreachable.
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a reattach may take: flusso waits up to 30 s for the sink
/// engine's verdict before it answers, plus room for the call itself.
pub const DEFAULT_REATTACH_TIMEOUT: Duration = Duration::from_secs(35);

// HAZARD: an allow-list. `WWW-Authenticate` must never be on it: forwarded
// with a `401`, it makes the browser show its own login dialog and cache the
// credentials, which every later request then carries without the page
// asking, a CSRF hole.
const FORWARDED_RESPONSE_HEADERS: [HeaderName; 2] = [CONTENT_TYPE, RETRY_AFTER];

/// How long the proxy waits for flusso before answering `502`.
#[derive(Clone, Copy, Debug)]
pub struct Timeouts {
    /// Every call but a reattach.
    pub call: Duration,
    /// A reattach, which flusso answers only once the sink engine decided.
    pub reattach: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            call: DEFAULT_CALL_TIMEOUT,
            reattach: DEFAULT_REATTACH_TIMEOUT,
        }
    }
}

/// Why the router could not be built.
#[derive(Debug, thiserror::Error)]
pub enum RouterError {
    /// The HTTP client to the instances could not be built.
    #[error("building the HTTP client")]
    Client(#[source] reqwest::Error),
    /// The config's `ca_file` could not be read.
    #[error("reading ca_file {}", path.display())]
    ReadCaFile {
        /// The file.
        path: PathBuf,
        /// What reading it answered.
        #[source]
        source: std::io::Error,
    },
    /// The config's `ca_file` is not a PEM bundle.
    #[error("parsing ca_file {}", path.display())]
    ParseCaFile {
        /// The file.
        path: PathBuf,
        /// What parsing it answered.
        #[source]
        source: reqwest::Error,
    },
    /// The config's `ca_file` holds no certificate.
    #[error("ca_file {} holds no PEM certificate (`-----BEGIN CERTIFICATE-----`)", path.display())]
    EmptyCaFile {
        /// The file.
        path: PathBuf,
    },
}

/// The dashboard's routes over `config`'s instances and assets.
///
/// # Errors
///
/// [`RouterError::Client`] when the HTTP client can't be built (its TLS
/// setup failed), and a `ca_file` error when the config names a file that
/// can't be read or holds no PEM certificate.
pub fn router(config: &Config, timeouts: Timeouts) -> Result<Router, RouterError> {
    let private_roots = match &config.ca_file {
        Some(path) => ca_file_roots(path)?,
        None => Vec::new(),
    };
    let proxy = Arc::new(Proxy {
        client: client(private_roots)?,
        instances: config.instances.clone(),
        timeouts,
    });
    let api = Router::new()
        .route("/instances", get(instances))
        .route("/instances/{instance}/status", get(status))
        .route("/instances/{instance}/metrics", get(metrics))
        .route("/instances/{instance}/indexes", get(indexes))
        .route(
            "/instances/{instance}/indexes/{index}/reindex",
            post(reindex),
        )
        .route(
            "/instances/{instance}/indexes/{index}/reattach",
            post(reattach),
        )
        .fallback(no_such_route)
        .with_state(proxy);
    Ok(Router::new()
        .route("/healthz", get(healthz))
        .nest("/api", api)
        .fallback_service(page(&config.assets)))
}

/// Serves `router` on `listener` until `shutdown` resolves and the open
/// requests are answered.
///
/// # Errors
///
/// The I/O error that stopped the server.
pub async fn serve(
    listener: TcpListener,
    router: Router,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown)
        .await
}

/// The client every call goes through: trusting the Mozilla root bundle,
/// as every flusso client does, plus `private_roots`, and following no
/// redirect, so an `Authorization` header never reaches a host the config
/// doesn't name.
fn client(private_roots: Vec<reqwest::Certificate>) -> Result<reqwest::Client, RouterError> {
    let mozilla_roots = webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .filter_map(|der| reqwest::Certificate::from_der(der).ok());
    reqwest::Client::builder()
        .tls_certs_only(mozilla_roots.chain(private_roots))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(RouterError::Client)
}

/// The certificates in the PEM bundle at `path`, which must hold at least one.
fn ca_file_roots(path: &Path) -> Result<Vec<reqwest::Certificate>, RouterError> {
    let pem = std::fs::read(path).map_err(|source| RouterError::ReadCaFile {
        path: path.to_owned(),
        source,
    })?;
    let certificates =
        reqwest::Certificate::from_pem_bundle(&pem).map_err(|source| RouterError::ParseCaFile {
            path: path.to_owned(),
            source,
        })?;
    if certificates.is_empty() {
        return Err(RouterError::EmptyCaFile {
            path: path.to_owned(),
        });
    }
    Ok(certificates)
}

/// The page's files, compressed: the hashed ones under `/assets/` cached for
/// good, and `index.html`, which answers any other path no file matches so the
/// page's own routes load it, revalidated on every load.
fn page(folder: &Path) -> Router {
    let hashed = Router::new()
        .fallback_service(ServeDir::new(folder.join("assets")))
        .layer(map_response(cached_for_good));
    Router::new()
        .nest_service("/assets", hashed)
        .fallback_service(ServeDir::new(folder).fallback(ServeFile::new(folder.join("index.html"))))
        .layer(map_response(revalidated))
        .layer(map_response(keep_status))
        .layer(CompressionLayer::new())
        .layer(map_response(restore_status))
}

/// The status the files answered with, before compression.
#[derive(Clone, Copy, Debug)]
struct FileStatus(StatusCode);

async fn keep_status(mut response: Response) -> Response {
    let status = FileStatus(response.status());
    response.extensions_mut().insert(status);
    response
}

/// A browser that refuses every encoding, the plain one included, gets the
/// file as it is: `CompressionLayer` sends it unchanged but as a `406`, which
/// would be cached for good and hide a missing file's `404`.
async fn restore_status(mut response: Response) -> Response {
    if let Some(FileStatus(status)) = response.extensions_mut().remove() {
        *response.status_mut() = status;
    }
    response
}

/// A hashed file never changes under its name. Only a file found is marked:
/// a `404` may be answered once the file is deployed.
async fn cached_for_good(mut response: Response) -> Response {
    let status = response.status();
    if status.is_success() || status == StatusCode::NOT_MODIFIED {
        response.headers_mut().insert(
            CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=31536000, immutable"),
        );
    }
    response
}

async fn revalidated(mut response: Response) -> Response {
    response
        .headers_mut()
        .entry(CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-cache"));
    response
}

#[derive(Debug)]
struct Proxy {
    client: reqwest::Client,
    instances: Vec<Instance>,
    timeouts: Timeouts,
}

/// Which of an instance's two surfaces a call goes to.
#[derive(Clone, Copy, Debug)]
enum Surface {
    Public,
    Private,
}

/// One call to forward, its path as flusso's segments.
#[derive(Debug)]
struct Call<'a> {
    surface: Surface,
    method: Method,
    path: &'a [&'a str],
    query: Option<String>,
    authorization: Option<HeaderValue>,
    timeout: Duration,
}

impl Proxy {
    fn instance(&self, name: &str) -> Option<&Instance> {
        self.instances.iter().find(|instance| instance.name == name)
    }

    fn public(&self, path: &'static [&'static str], query: Option<String>) -> Call<'static> {
        Call {
            surface: Surface::Public,
            method: Method::GET,
            path,
            query,
            authorization: None,
            timeout: self.timeouts.call,
        }
    }

    async fn forward(&self, name: &str, call: Call<'_>) -> Response {
        // HAZARD: the URL builder drops a `.` or `..` segment instead of
        // encoding it, so `indexes/../reindex` would reach `/indexes/reindex`,
        // a flusso route the allow-list doesn't name.
        if call
            .path
            .iter()
            .any(|segment| matches!(*segment, "" | "." | ".."))
        {
            return unknown_route();
        }
        let Some(instance) = self.instance(name) else {
            return error(
                StatusCode::NOT_FOUND,
                json!({ "error": format!("unknown instance {name:?}") }),
            );
        };
        let base = match call.surface {
            Surface::Public => &instance.public_url,
            Surface::Private => &instance.private_url,
        };
        let Some(url) = upstream_url(base, call.path, call.query.as_deref()) else {
            return bad_gateway(name, "instance URL takes no path");
        };
        let mut request = self.client.request(call.method, url).timeout(call.timeout);
        if let Some(authorization) = call.authorization {
            request = request.header(AUTHORIZATION, authorization);
        }
        match request.send().await {
            Ok(upstream) => passed_through(upstream),
            Err(failure) if failure.is_timeout() => {
                tracing::warn!(instance = name, timeout = ?call.timeout, "instance timed out");
                bad_gateway(
                    name,
                    &format!("no answer within {} s", call.timeout.as_secs_f64()),
                )
            }
            Err(failure) => {
                let reason = cause_chain(&failure.without_url());
                tracing::warn!(instance = name, reason, "instance unreachable");
                bad_gateway(name, &reason)
            }
        }
    }
}

/// `base` with flusso's `path` appended segment by segment, each one
/// percent-encoded, and `query` as the page wrote it. `None` for a base that
/// takes no path, which the config refuses.
fn upstream_url(base: &Url, path: &[&str], query: Option<&str>) -> Option<Url> {
    let mut url = base.clone();
    url.path_segments_mut().ok()?.pop_if_empty().extend(path);
    url.set_query(query);
    Some(url)
}

fn passed_through(upstream: reqwest::Response) -> Response {
    let status = upstream.status();
    let mut headers = HeaderMap::new();
    for name in FORWARDED_RESPONSE_HEADERS {
        for value in upstream.headers().get_all(&name) {
            headers.append(name.clone(), value.clone());
        }
    }
    let mut response = Response::new(Body::from_stream(upstream.bytes_stream()));
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    response
}

/// `error` and each of its sources, joined by `: `.
pub(crate) fn cause_chain(error: &dyn Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

fn error(status: StatusCode, body: serde_json::Value) -> Response {
    (status, Json(body)).into_response()
}

fn bad_gateway(instance: &str, reason: &str) -> Response {
    error(
        StatusCode::BAD_GATEWAY,
        json!({ "error": "instance unreachable", "instance": instance, "reason": reason }),
    )
}

async fn no_such_route() -> Response {
    unknown_route()
}

fn unknown_route() -> Response {
    error(
        StatusCode::NOT_FOUND,
        json!({ "error": "no such dashboard route" }),
    )
}

async fn healthz() -> StatusCode {
    StatusCode::OK
}

async fn instances(State(proxy): State<Arc<Proxy>>) -> Response {
    let names: Vec<_> = proxy
        .instances
        .iter()
        .map(|instance| json!({ "name": instance.name }))
        .collect();
    Json(json!({ "instances": names })).into_response()
}

async fn status(
    State(proxy): State<Arc<Proxy>>,
    RoutePath(instance): RoutePath<String>,
    RawQuery(query): RawQuery,
) -> Response {
    let call = proxy.public(&["status"], query);
    proxy.forward(&instance, call).await
}

async fn metrics(
    State(proxy): State<Arc<Proxy>>,
    RoutePath(instance): RoutePath<String>,
    RawQuery(query): RawQuery,
) -> Response {
    let call = proxy.public(&["metrics"], query);
    proxy.forward(&instance, call).await
}

async fn indexes(
    State(proxy): State<Arc<Proxy>>,
    RoutePath(instance): RoutePath<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let call = Call {
        surface: Surface::Private,
        method: Method::GET,
        path: &["indexes"],
        query,
        authorization: headers.get(AUTHORIZATION).cloned(),
        timeout: proxy.timeouts.call,
    };
    proxy.forward(&instance, call).await
}

async fn reindex(
    State(proxy): State<Arc<Proxy>>,
    RoutePath((instance, index)): RoutePath<(String, String)>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let call = Call {
        surface: Surface::Private,
        method: Method::POST,
        path: &["indexes", &index, "reindex"],
        query,
        authorization: headers.get(AUTHORIZATION).cloned(),
        timeout: proxy.timeouts.call,
    };
    proxy.forward(&instance, call).await
}

async fn reattach(
    State(proxy): State<Arc<Proxy>>,
    RoutePath((instance, index)): RoutePath<(String, String)>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let call = Call {
        surface: Surface::Private,
        method: Method::POST,
        path: &["indexes", &index, "reattach"],
        query,
        authorization: headers.get(AUTHORIZATION).cloned(),
        timeout: proxy.timeouts.reattach,
    };
    proxy.forward(&instance, call).await
}
