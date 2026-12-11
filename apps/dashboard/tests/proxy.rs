//! The dashboard against a stub flusso: a local axum on an ephemeral port that
//! records every request it receives and answers like flusso's surfaces.

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    unused_crate_dependencies,
    reason = "a test fails on the step it names, and uses only some of the crate's dependencies"
)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use dashboard::{Config, Overrides, Timeouts};
use tokio::net::TcpListener;

/// How long the stub takes to answer for an index named `slow`.
const SLOW_ANSWER: Duration = Duration::from_millis(600);

/// Timeouts the tests can outlast: `slow` is past `call`, within `reattach`.
const TEST_TIMEOUTS: Timeouts = Timeouts {
    call: Duration::from_millis(200),
    reattach: Duration::from_secs(3),
};

#[derive(Clone, Debug, PartialEq)]
struct Received {
    method: Method,
    path: String,
    query: Option<String>,
    authorization: Option<String>,
}

type Log = Arc<Mutex<Vec<Received>>>;

async fn flusso(State(log): State<Log>, method: Method, uri: Uri, headers: HeaderMap) -> Response {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .map(|value| value.to_str().expect("an ASCII header").to_owned());
    log.lock().expect("the log").push(Received {
        method: method.clone(),
        path: uri.path().to_owned(),
        query: uri.query().map(str::to_owned),
        authorization: authorization.clone(),
    });
    let path = uri.path().trim_start_matches("/flusso");
    if path.contains("/slow/") {
        tokio::time::sleep(SLOW_ANSWER).await;
    }
    let private = path.starts_with("/indexes");
    if private && authorization.is_none() {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Basic realm=\"flusso\"")],
            r#"{"error":"unauthorized"}"#,
        )
            .into_response();
    }
    match (method, path) {
        (Method::GET, "/status") => (
            [
                (header::CONTENT_TYPE, "application/json"),
                (header::SERVER, "flusso-stub"),
            ],
            r#"{"phase":"live"}"#,
        )
            .into_response(),
        (Method::GET, "/metrics") => {
            ([(header::CONTENT_TYPE, "text/plain")], "flusso_up 1\n").into_response()
        }
        (Method::GET, "/indexes") => (
            [(header::CONTENT_TYPE, "application/json")],
            r#"{"indexes":[]}"#,
        )
            .into_response(),
        (Method::POST, path) if path.ends_with("/reindex") => (
            StatusCode::SERVICE_UNAVAILABLE,
            [
                (header::RETRY_AFTER, "5"),
                (header::CONTENT_TYPE, "application/json"),
            ],
            r#"{"error":"stopping"}"#,
        )
            .into_response(),
        (Method::POST, path) if path.ends_with("/reattach") => {
            (StatusCode::OK, r#"{"reattached":true}"#).into_response()
        }
        _ => (
            StatusCode::IM_A_TEAPOT,
            "not a route the dashboard forwards",
        )
            .into_response(),
    }
}

struct Stub {
    url: String,
    log: Log,
}

impl Stub {
    async fn start() -> Self {
        let log = Log::default();
        let router = Router::new().fallback(flusso).with_state(Arc::clone(&log));
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the stub");
        let url = format!(
            "http://{}",
            listener.local_addr().expect("the stub's address")
        );
        tokio::spawn(async move { axum::serve(listener, router).await });
        Self { url, log }
    }

    fn received(&self) -> Vec<Received> {
        self.log.lock().expect("the log").clone()
    }

    fn last(&self) -> Received {
        self.received().pop().expect("a request reached the stub")
    }
}

fn assets() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/assets")
}

/// The dashboard over the stub as `prod` (and `prefixed`, the same stub
/// under `/flusso/`) plus `down`, a port nothing listens on.
async fn dashboard(stub: &Stub) -> String {
    let closed = TcpListener::bind("127.0.0.1:0").await.expect("bind a port");
    let down = format!("http://{}", closed.local_addr().expect("its address"));
    drop(closed);
    let text = format!(
        r#"
        [[instance]]
        name = "prod"
        public_url = "{stub}"
        private_url = "{stub}"

        [[instance]]
        name = "prefixed"
        public_url = "{stub}/flusso/"
        private_url = "{stub}/flusso"

        [[instance]]
        name = "down"
        public_url = "{down}"
        private_url = "{down}"
        "#,
        stub = stub.url,
    );
    let overrides = Overrides {
        assets: Some(assets()),
        ..Overrides::default()
    };
    let config = Config::parse(&text, Path::new("."), overrides).expect("the test config");
    let router = dashboard::router(&config, TEST_TIMEOUTS).expect("the router");
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the dashboard");
    let url = format!(
        "http://{}",
        listener.local_addr().expect("the dashboard's address")
    );
    tokio::spawn(dashboard::serve(listener, router, std::future::pending()));
    url
}

async fn get(url: String) -> reqwest::Response {
    reqwest::get(url).await.expect("call the dashboard")
}

async fn post(url: String, authorization: Option<&str>) -> reqwest::Response {
    let mut request = reqwest::Client::new().post(url);
    if let Some(authorization) = authorization {
        request = request.header(header::AUTHORIZATION, authorization);
    }
    request.send().await.expect("call the dashboard")
}

async fn json(response: reqwest::Response) -> serde_json::Value {
    serde_json::from_str(&response.text().await.expect("a body")).expect("a JSON body")
}

const BASIC: &str = "Basic YWRtaW46Zmx1c3Nv";

#[tokio::test]
async fn the_instance_list_holds_the_names_and_never_a_url() {
    let stub = Stub::start().await;
    let dashboard = dashboard(&stub).await;

    let response = get(format!("{dashboard}/api/instances")).await;

    assert_eq!(response.status(), StatusCode::OK);
    let body = response.text().await.expect("a body");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).expect("JSON"),
        serde_json::json!({ "instances": [{ "name": "prod" }, { "name": "prefixed" }, { "name": "down" }] })
    );
    assert!(
        !body.contains("127.0.0.1"),
        "a URL reached the page: {body}"
    );
    assert!(stub.received().is_empty());
}

#[tokio::test]
async fn each_route_reaches_its_flusso_route_on_its_surface() {
    let stub = Stub::start().await;
    let dashboard = dashboard(&stub).await;
    let api = format!("{dashboard}/api/instances/prod");

    let status = get(format!("{api}/status")).await;
    let status_type = status.headers().get(header::CONTENT_TYPE).cloned();
    let status_server = status.headers().get(header::SERVER).cloned();
    let status_body = status.text().await.expect("a body");
    let metrics = get(format!("{api}/metrics"))
        .await
        .text()
        .await
        .expect("a body");
    reqwest::Client::new()
        .get(format!("{api}/indexes"))
        .header(header::AUTHORIZATION, BASIC)
        .send()
        .await
        .expect("call the dashboard");
    post(format!("{api}/indexes/orders/reindex"), Some(BASIC)).await;
    post(format!("{api}/indexes/orders/reattach"), Some(BASIC)).await;

    assert_eq!(status_body, r#"{"phase":"live"}"#);
    assert_eq!(status_type.expect("a content type"), "application/json");
    assert!(
        status_server.is_none(),
        "only the allowed headers come back"
    );
    assert_eq!(metrics, "flusso_up 1\n");
    let reached: Vec<(Method, String)> = stub
        .received()
        .into_iter()
        .map(|received| (received.method, received.path))
        .collect();
    assert_eq!(
        reached,
        [
            (Method::GET, "/status".to_owned()),
            (Method::GET, "/metrics".to_owned()),
            (Method::GET, "/indexes".to_owned()),
            (Method::POST, "/indexes/orders/reindex".to_owned()),
            (Method::POST, "/indexes/orders/reattach".to_owned()),
        ]
    );
}

#[tokio::test]
async fn an_instance_url_with_a_path_keeps_it_as_a_prefix() {
    let stub = Stub::start().await;
    let dashboard = dashboard(&stub).await;

    get(format!("{dashboard}/api/instances/prefixed/status")).await;
    post(
        format!("{dashboard}/api/instances/prefixed/indexes/orders/reindex"),
        Some(BASIC),
    )
    .await;

    let paths: Vec<String> = stub.received().into_iter().map(|r| r.path).collect();
    assert_eq!(paths, ["/flusso/status", "/flusso/indexes/orders/reindex"]);
}

#[tokio::test]
async fn nothing_outside_the_allow_list_reaches_flusso() {
    let stub = Stub::start().await;
    let dashboard = dashboard(&stub).await;
    let api = format!("{dashboard}/api/instances/prod");

    let not_found = [
        get(format!("{api}/wait")).await.status(),
        get(format!("{api}/healthz")).await.status(),
        get(format!("{api}/indexes/orders/status")).await.status(),
        post(format!("{api}/indexes/orders/delete"), Some(BASIC))
            .await
            .status(),
        get(format!("{api}/indexes/orders/reindex/extra"))
            .await
            .status(),
        get(format!("{dashboard}/api/status")).await.status(),
    ];
    let wrong_method = [
        get(format!("{api}/indexes/orders/reindex")).await.status(),
        post(format!("{api}/status"), None).await.status(),
    ];

    assert_eq!(not_found, [StatusCode::NOT_FOUND; 6]);
    assert_eq!(wrong_method, [StatusCode::METHOD_NOT_ALLOWED; 2]);
    assert!(
        stub.received().is_empty(),
        "reached flusso: {:?}",
        stub.received()
    );
}

#[tokio::test]
async fn the_authorization_header_reaches_the_private_surface_untouched() {
    let stub = Stub::start().await;
    let dashboard = dashboard(&stub).await;
    let unusual = "Basic   bm90OmNoZWNrZWQ=  ";

    post(
        format!("{dashboard}/api/instances/prod/indexes/orders/reindex"),
        Some(unusual),
    )
    .await;

    assert_eq!(
        stub.last().authorization.as_deref(),
        Some(unusual.trim_end())
    );
}

#[tokio::test]
async fn no_authorization_is_added_and_none_goes_to_the_public_surface() {
    let stub = Stub::start().await;
    let dashboard = dashboard(&stub).await;

    get(format!("{dashboard}/api/instances/prod/indexes")).await;
    reqwest::Client::new()
        .get(format!("{dashboard}/api/instances/prod/status"))
        .header(header::AUTHORIZATION, BASIC)
        .send()
        .await
        .expect("call the dashboard");

    let authorizations: Vec<Option<String>> = stub
        .received()
        .into_iter()
        .map(|r| r.authorization)
        .collect();
    assert_eq!(authorizations, [None, None]);
}

#[tokio::test]
async fn a_401_comes_back_without_www_authenticate() {
    let stub = Stub::start().await;
    let dashboard = dashboard(&stub).await;

    let response = get(format!("{dashboard}/api/instances/prod/indexes")).await;

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(response.headers().get(header::WWW_AUTHENTICATE).is_none());
    assert_eq!(
        response.text().await.expect("a body"),
        r#"{"error":"unauthorized"}"#
    );
}

#[tokio::test]
async fn an_upstream_status_comes_back_with_its_body_and_retry_after() {
    let stub = Stub::start().await;
    let dashboard = dashboard(&stub).await;

    let response = post(
        format!("{dashboard}/api/instances/prod/indexes/orders/reindex"),
        Some(BASIC),
    )
    .await;

    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        response
            .headers()
            .get(header::RETRY_AFTER)
            .expect("Retry-After"),
        "5"
    );
    assert_eq!(
        json(response).await,
        serde_json::json!({ "error": "stopping" })
    );
}

#[tokio::test]
async fn query_parameters_are_forwarded_exactly() {
    let stub = Stub::start().await;
    let dashboard = dashboard(&stub).await;
    let api = format!("{dashboard}/api/instances/prod/indexes/orders");

    post(
        format!("{api}/reattach?sink=audit&accept_gap=true"),
        Some(BASIC),
    )
    .await;
    let reattach = stub.last();
    post(
        format!("{api}/reindex?sink=a%20b%2Fc&sink=again"),
        Some(BASIC),
    )
    .await;
    let reindex = stub.last();
    post(format!("{api}/reindex"), Some(BASIC)).await;
    let bare = stub.last();

    assert_eq!(
        reattach.query.as_deref(),
        Some("sink=audit&accept_gap=true")
    );
    assert_eq!(reindex.query.as_deref(), Some("sink=a%20b%2Fc&sink=again"));
    assert_eq!(bare.query, None);
}

#[tokio::test]
async fn an_index_name_stays_one_path_segment() {
    let stub = Stub::start().await;
    let dashboard = dashboard(&stub).await;

    post(
        format!("{dashboard}/api/instances/prod/indexes/a%2F..%2Fb/reindex"),
        Some(BASIC),
    )
    .await;

    assert_eq!(stub.last().path, "/indexes/a%2F..%2Fb/reindex");
}

/// Sends `path` as written on the request line, which an HTTP client would
/// normalize first, and returns the status line.
async fn raw_post(dashboard: &str, path: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let address = dashboard.trim_start_matches("http://");
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: {BASIC}\r\n\
         Content-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    answer.lines().next().unwrap_or_default().to_owned()
}

#[tokio::test]
async fn an_index_of_dots_never_reaches_flusso() {
    let stub = Stub::start().await;
    let dashboard = dashboard(&stub).await;

    for index in ["..", "%2e%2e", "%2E%2e", ".", "%2E"] {
        for operation in ["reindex", "reattach"] {
            let path = format!("/api/instances/prod/indexes/{index}/{operation}");
            let status = raw_post(&dashboard, &path).await;
            assert!(status.contains(" 404 "), "{path}: {status}");
        }
    }

    assert!(stub.received().is_empty(), "{:?}", stub.received());
}

#[tokio::test]
async fn a_call_past_its_timeout_answers_502() {
    let stub = Stub::start().await;
    let dashboard = dashboard(&stub).await;

    let response = post(
        format!("{dashboard}/api/instances/prod/indexes/slow/reindex"),
        Some(BASIC),
    )
    .await;

    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let body = json(response).await;
    assert_eq!(body["error"], "instance unreachable");
    assert_eq!(body["instance"], "prod");
}

#[tokio::test]
async fn a_reattach_waits_past_the_call_timeout() {
    let stub = Stub::start().await;
    let dashboard = dashboard(&stub).await;

    let response = post(
        format!("{dashboard}/api/instances/prod/indexes/slow/reattach"),
        Some(BASIC),
    )
    .await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        json(response).await,
        serde_json::json!({ "reattached": true })
    );
}

#[tokio::test]
async fn an_unreachable_instance_answers_502_without_naming_its_url() {
    let stub = Stub::start().await;
    let dashboard = dashboard(&stub).await;

    let response = get(format!("{dashboard}/api/instances/down/status")).await;

    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let body = response.text().await.expect("a body");
    let parsed: serde_json::Value = serde_json::from_str(&body).expect("JSON");
    assert_eq!(parsed["instance"], "down");
    assert!(
        parsed["reason"]
            .as_str()
            .is_some_and(|reason| !reason.is_empty())
    );
    assert!(
        !body.contains("127.0.0.1"),
        "the URL reached the page: {body}"
    );
}

#[tokio::test]
async fn an_unknown_instance_answers_404() {
    let stub = Stub::start().await;
    let dashboard = dashboard(&stub).await;

    let status = get(format!("{dashboard}/api/instances/staging/status")).await;
    let reindex = post(
        format!("{dashboard}/api/instances/staging/indexes/orders/reindex"),
        Some(BASIC),
    )
    .await;

    assert_eq!(status.status(), StatusCode::NOT_FOUND);
    assert_eq!(reindex.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        json(status).await,
        serde_json::json!({ "error": "unknown instance \"staging\"" })
    );
    assert!(stub.received().is_empty());
}

#[tokio::test]
async fn assets_are_served_and_any_other_page_path_gets_index_html() {
    let stub = Stub::start().await;
    let dashboard = dashboard(&stub).await;
    let index = std::fs::read_to_string(assets().join("index.html")).expect("the test page");

    let script = get(format!("{dashboard}/static/app.js")).await;
    let script_status = script.status();
    let script_body = script.text().await.expect("a body");
    let root = get(format!("{dashboard}/"))
        .await
        .text()
        .await
        .expect("a body");
    let deep = get(format!("{dashboard}/instances/prod/indexes")).await;
    let api_miss = get(format!("{dashboard}/api/nothing")).await;

    assert_eq!(script_status, StatusCode::OK);
    assert_eq!(script_body, "console.log(\"test asset\");\n");
    assert_eq!(root, index);
    assert_eq!(deep.status(), StatusCode::OK);
    assert_eq!(deep.text().await.expect("a body"), index);
    assert_eq!(api_miss.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        json(api_miss).await,
        serde_json::json!({ "error": "no such dashboard route" })
    );
}

const IMMUTABLE: &str = "public, max-age=31536000, immutable";
const HASHED: &str = "assets/index-C0ffee42.js";

async fn get_accepting(url: String, encoding: &str) -> reqwest::Response {
    reqwest::Client::new()
        .get(url)
        .header(header::ACCEPT_ENCODING, encoding)
        .send()
        .await
        .expect("call the dashboard")
}

fn cache_control(response: &reqwest::Response) -> Option<&str> {
    response
        .headers()
        .get(header::CACHE_CONTROL)
        .map(|value| value.to_str().expect("an ASCII header"))
}

fn content_encoding(response: &reqwest::Response) -> Option<&str> {
    response
        .headers()
        .get(header::CONTENT_ENCODING)
        .map(|value| value.to_str().expect("an ASCII header"))
}

#[tokio::test]
async fn a_hashed_asset_is_compressed_as_asked_and_cached_for_good() {
    let stub = Stub::start().await;
    let dashboard = dashboard(&stub).await;
    let file = std::fs::read(assets().join(HASHED)).expect("the test asset");
    let url = format!("{dashboard}/{HASHED}");

    let gzip = get_accepting(url.clone(), "gzip").await;
    let brotli = get_accepting(url.clone(), "br;q=1, gzip;q=0.5").await;
    let plain = get_accepting(url, "identity").await;

    assert_eq!(gzip.status(), StatusCode::OK);
    assert_eq!(content_encoding(&gzip), Some("gzip"));
    assert_eq!(cache_control(&gzip), Some(IMMUTABLE));
    let mut unzipped = Vec::new();
    std::io::Read::read_to_end(
        &mut flate2::read::GzDecoder::new(&gzip.bytes().await.expect("a body")[..]),
        &mut unzipped,
    )
    .expect("a gzip body");
    assert_eq!(unzipped, file);

    assert_eq!(content_encoding(&brotli), Some("br"));
    assert_eq!(cache_control(&brotli), Some(IMMUTABLE));
    let compressed = brotli.bytes().await.expect("a body");
    assert!(compressed.len() < file.len());
    let mut unbrotlied = Vec::new();
    std::io::Read::read_to_end(
        &mut brotli_decompressor::Decompressor::new(&compressed[..], 4096),
        &mut unbrotlied,
    )
    .expect("a brotli body");
    assert_eq!(unbrotlied, file);

    assert_eq!(content_encoding(&plain), None);
    assert_eq!(cache_control(&plain), Some(IMMUTABLE));
    assert_eq!(plain.bytes().await.expect("a body"), file);
}

#[tokio::test]
async fn a_missing_hashed_asset_is_a_404_never_cached_for_good() {
    let stub = Stub::start().await;
    let dashboard = dashboard(&stub).await;

    let missing = get(format!("{dashboard}/assets/index-0ld0ld00.js")).await;

    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    assert_eq!(cache_control(&missing), Some("no-cache"));
}

// Regression: #594.
#[tokio::test]
async fn a_browser_that_refuses_every_encoding_gets_the_file_uncompressed() {
    let stub = Stub::start().await;
    let dashboard = dashboard(&stub).await;
    let file = std::fs::read(assets().join(HASHED)).expect("the test asset");

    for encoding in ["*;q=0", "identity;q=0", "identity;q=0, *;q=0"] {
        let found = get_accepting(format!("{dashboard}/{HASHED}"), encoding).await;
        let missing =
            get_accepting(format!("{dashboard}/assets/index-0ld0ld00.js"), encoding).await;

        assert_eq!(found.status(), StatusCode::OK, "{encoding}");
        assert_eq!(content_encoding(&found), None, "{encoding}");
        assert_eq!(cache_control(&found), Some(IMMUTABLE), "{encoding}");
        assert_eq!(found.bytes().await.expect("a body"), file, "{encoding}");
        assert_eq!(missing.status(), StatusCode::NOT_FOUND, "{encoding}");
        assert_eq!(cache_control(&missing), Some("no-cache"), "{encoding}");
    }
}

#[tokio::test]
async fn the_page_is_revalidated_on_every_load() {
    let stub = Stub::start().await;
    let dashboard = dashboard(&stub).await;

    for path in [
        "/",
        "/index.html",
        "/instances/prod/indexes",
        "/static/app.js",
    ] {
        let response = get_accepting(format!("{dashboard}{path}"), "gzip").await;

        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(cache_control(&response), Some("no-cache"), "{path}");
    }
}

#[tokio::test]
async fn a_pass_through_answer_is_neither_compressed_nor_cached() {
    let stub = Stub::start().await;
    let dashboard = dashboard(&stub).await;

    let metrics = get_accepting(
        format!("{dashboard}/api/instances/prod/metrics"),
        "br, gzip",
    )
    .await;
    let status = get_accepting(format!("{dashboard}/api/instances/prod/status"), "br, gzip").await;

    for response in [&metrics, &status] {
        assert_eq!(content_encoding(response), None);
        assert_eq!(cache_control(response), None);
        assert!(response.headers().get(header::VARY).is_none());
    }
    assert_eq!(metrics.text().await.expect("a body"), "flusso_up 1\n");
    assert_eq!(status.text().await.expect("a body"), r#"{"phase":"live"}"#);
}

#[tokio::test]
async fn healthz_answers_without_calling_an_instance() {
    let stub = Stub::start().await;
    let dashboard = dashboard(&stub).await;

    let response = get(format!("{dashboard}/healthz")).await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.text().await.expect("a body"), "");
    assert!(stub.received().is_empty());
}
