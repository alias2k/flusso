#![allow(clippy::unwrap_used)]

use axum::body::{Body, to_bytes};
use axum::http::Request;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use tower::ServiceExt;

use super::*;

const LOOPBACK: &str = "127.0.0.1:7700";
const EVERYWHERE: &str = "0.0.0.0:7700";

/// Everything the designer serves: its page, the page's files, the API.
const SERVED: [&str; 4] = ["/", "/index.html", "/any/page/of/the/spa", "/api/adapters"];

/// Review of #296: a dismiss naming a field it does not take is refused.
#[test]
fn a_dismiss_with_an_unknown_field_is_refused() {
    assert!(serde_json::from_str::<Dismissed>(r#"{"ids":["1-2"]}"#).is_ok());
    assert!(serde_json::from_str::<Dismissed>(r#"{"ids":["1-2"],"extra":1}"#).is_err());
}

fn login(user: &str, password: &str) -> Option<Login> {
    Some(Login::new(user, password).unwrap())
}

fn basic(credentials: &str) -> String {
    format!("Basic {}", STANDARD.encode(credentials))
}

struct Answer {
    status: StatusCode,
    challenge: Option<String>,
    /// Whether the answer forbids showing it in a frame.
    unframed: bool,
    body: String,
}

/// What a designer on `address` asking for `login` answers.
async fn ask(
    (address, login): (&str, Option<Login>),
    (method, path): (&str, &str),
    headers: &[(&str, &str)],
) -> Answer {
    let state = AppState {
        config_path: Arc::new(PathBuf::from("flusso.toml")),
        adapters: Arc::new(Vec::new()),
        validate: ConfigValidator::new(|_| Ok(())),
    };
    let access = Access::new(address.parse().unwrap(), login).unwrap();
    let mut request = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let request = request.body(Body::empty()).unwrap();

    let response = router(state, access).oneshot(request).await.unwrap();
    let status = response.status();
    let challenge = response
        .headers()
        .get("www-authenticate")
        .map(|value| value.to_str().unwrap().to_owned());
    let sends = |name: &str, value: &str| response.headers().get(name).is_some_and(|v| v == value);
    let unframed = sends("x-frame-options", "DENY")
        && sends("content-security-policy", "frame-ancestors 'none'");
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    Answer {
        status,
        challenge,
        unframed,
        body: String::from_utf8_lossy(&body).into_owned(),
    }
}

#[test]
fn an_address_that_is_not_loopback_needs_a_login() {
    for address in [
        EVERYWHERE,
        "[::]:7700",
        "192.168.1.5:7700",
        "[::ffff:10.0.0.1]:7700",
    ] {
        let address = address.parse().unwrap();

        let refused = Access::new(address, None).unwrap_err().to_string();

        assert!(refused.contains("FLUSSO_DESIGN_PASSWORD"), "{refused}");
        assert!(Access::new(address, login("admin", "pw")).is_ok());
    }
    for address in [
        LOOPBACK,
        "127.8.8.8:7700",
        "[::1]:7700",
        "[::ffff:127.0.0.1]:7700",
    ] {
        assert!(Access::new(address.parse().unwrap(), None).is_ok());
    }
}

#[tokio::test]
async fn a_login_is_asked_for_everything_served() {
    for address in [EVERYWHERE, LOOPBACK] {
        for path in SERVED {
            let here = || (address, login("admin", "pw"));

            let asked = ask(here(), ("GET", path), &[("host", LOOPBACK)]).await;
            assert_eq!(asked.status, StatusCode::UNAUTHORIZED, "{address}{path}");
            assert_eq!(
                asked.challenge.as_deref(),
                Some(r#"Basic realm="flusso designer", charset="UTF-8""#)
            );

            let sent = basic("admin:pw");
            let headers = [("host", "designer.lan"), ("authorization", sent.as_str())];
            let answered = ask(here(), ("GET", path), &headers).await;
            assert_eq!(answered.status, StatusCode::OK, "{address}{path}");
        }
        let posted = ask(
            (address, login("admin", "pw")),
            ("POST", "/api/save"),
            &[("host", LOOPBACK)],
        )
        .await;
        assert_eq!(posted.status, StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn anything_but_the_user_and_password_is_refused() {
    let raw = STANDARD.encode("admin:pw");
    for sent in [
        basic("root:pw"),
        basic("admin:wrong"),
        basic("admin:"),
        basic("admin"),
        basic(":pw"),
        basic(""),
        basic("admin:pw "),
        format!("Bearer {raw}"),
        raw,
        "Basic".to_owned(),
        "Basic !!!".to_owned(),
    ] {
        let headers = [("host", LOOPBACK), ("authorization", sent.as_str())];

        let answer = ask((EVERYWHERE, login("admin", "pw")), ("GET", "/"), &headers).await;

        assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{sent}");
    }
}

#[tokio::test]
async fn a_password_may_hold_colons_and_any_letter() {
    for password in ["a:b", ":", "zażółć gęślą jaźń", "пароль:🔑", " "] {
        let sent = basic(&format!("admin:{password}"));
        let lower = sent.replacen("Basic", "basic", 1);
        for sent in [sent, lower] {
            let headers = [("host", LOOPBACK), ("authorization", sent.as_str())];

            let answer = ask(
                (EVERYWHERE, login("admin", password)),
                ("GET", "/"),
                &headers,
            )
            .await;

            assert_eq!(answer.status, StatusCode::OK, "{password}");
        }
    }
    assert!(Login::new("ad:min", "pw").is_err());
    assert!(Login::new("admin", "").is_err());
}

#[tokio::test]
async fn loopback_without_a_login_is_open() {
    for host in [
        "127.0.0.1:7700",
        "localhost:7700",
        "LOCALHOST",
        "[::1]:7700",
        "[::1]",
    ] {
        for path in SERVED {
            let answer = ask((LOOPBACK, None), ("GET", path), &[("host", host)]).await;

            assert_eq!(answer.status, StatusCode::OK, "{host}{path}");
        }
    }
}

#[tokio::test]
async fn a_rebound_host_is_refused_where_there_is_no_login() {
    let rebound: [&[(&str, &str)]; 6] = [
        &[("host", "evil.example:7700")],
        &[("host", "evil.example"), ("origin", "http://evil.example")],
        &[("host", "localhost.evil.example:7700")],
        &[("host", "127.0.0.1.evil.example:7700")],
        &[("host", "10.0.0.1:7700")],
        &[],
    ];
    for headers in rebound {
        for path in SERVED {
            let answer = ask((LOOPBACK, None), ("GET", path), headers).await;

            assert_eq!(answer.status, StatusCode::FORBIDDEN, "{headers:?}{path}");
        }
    }
}

#[tokio::test]
async fn a_request_from_another_website_is_refused() {
    let sent = basic("admin:pw");
    for origin in [
        "http://evil.example",
        "https://evil.example:7700",
        "http://localhost:3000",
        "http://127.0.0.1:7700",
        "null",
        "file://",
        "",
    ] {
        for login in [None, login("admin", "pw")] {
            let headers = [
                ("host", "localhost:7700"),
                ("origin", origin),
                ("authorization", sent.as_str()),
            ];
            for asked in [
                ("POST", "/api/save"),
                ("OPTIONS", "/api/save"),
                ("GET", "/"),
            ] {
                let answer = ask((LOOPBACK, login.clone()), asked, &headers).await;

                assert_eq!(answer.status, StatusCode::FORBIDDEN, "{origin}");
            }
        }
    }
}

/// The Vite dev proxy passes the page's own `Host` on, and so must a reverse
/// proxy that ends TLS.
#[tokio::test]
async fn the_designers_own_page_is_answered() {
    let sent = basic("admin:pw");
    for (host, origin) in [
        ("127.0.0.1:7700", "http://127.0.0.1:7700"),
        ("localhost:5173", "http://localhost:5173"),
        ("[::1]:7700", "http://[::1]:7700"),
        ("localhost", "http://localhost"),
    ] {
        let headers = [("host", host), ("origin", origin)];

        let answer = ask((LOOPBACK, None), ("GET", "/api/adapters"), &headers).await;

        assert_eq!(answer.status, StatusCode::OK, "{origin}");
    }
    for (host, origin) in [
        ("designer.lan:7700", "http://designer.lan:7700"),
        ("designer.example", "https://designer.example"),
        ("designer.example", "https://Designer.example:443"),
    ] {
        let headers = [
            ("host", host),
            ("origin", origin),
            ("authorization", sent.as_str()),
        ];

        let answer = ask(
            (EVERYWHERE, login("admin", "pw")),
            ("GET", "/api/adapters"),
            &headers,
        )
        .await;

        assert_eq!(answer.status, StatusCode::OK, "{origin}");
    }
}

/// A `GET` another website's page sends carries no `Origin`.
#[tokio::test]
async fn an_api_call_for_another_website_is_refused() {
    let sent = basic("admin:pw");
    for login in [None, login("admin", "pw")] {
        for (site, path, status) in [
            (Some("cross-site"), "/api/adapters", StatusCode::FORBIDDEN),
            (Some("cross-site"), "/api/project", StatusCode::FORBIDDEN),
            (Some("cross-site"), "/", StatusCode::OK),
            (Some("same-origin"), "/api/adapters", StatusCode::OK),
            (Some("none"), "/api/adapters", StatusCode::OK),
            (None, "/api/adapters", StatusCode::OK),
        ] {
            let mut headers = vec![("host", LOOPBACK), ("authorization", sent.as_str())];
            headers.extend(site.map(|site| ("sec-fetch-site", site)));

            let answer = ask((LOOPBACK, login.clone()), ("GET", path), &headers).await;

            assert_eq!(answer.status, status, "{site:?} {path}");
        }
    }
}

#[tokio::test]
async fn no_other_page_may_show_the_designer_in_a_frame() {
    for (host, path, status) in [
        (LOOPBACK, "/", StatusCode::OK),
        (LOOPBACK, "/api/adapters", StatusCode::OK),
        ("evil.example", "/", StatusCode::FORBIDDEN),
        (LOOPBACK, "/healthz", StatusCode::OK),
    ] {
        let answer = ask((LOOPBACK, None), ("GET", path), &[("host", host)]).await;
        assert_eq!(answer.status, status);
        assert!(answer.unframed, "{host}{path}");
    }
    let asked = ask((EVERYWHERE, login("admin", "pw")), ("GET", "/"), &[]).await;
    assert_eq!(asked.status, StatusCode::UNAUTHORIZED);
    assert!(asked.unframed);
}

#[test]
fn the_url_to_open_is_one_a_browser_can() {
    for (listening, url) in [
        ("0.0.0.0:7700", "http://localhost:7700"),
        ("[::]:7701", "http://localhost:7701"),
        ("[::ffff:0.0.0.0]:7700", "http://localhost:7700"),
        ("127.0.0.1:7700", "http://127.0.0.1:7700"),
        ("[::1]:7700", "http://[::1]:7700"),
        ("192.168.1.5:80", "http://192.168.1.5:80"),
    ] {
        assert_eq!(url_of(listening.parse().unwrap()), url);
    }
}

#[tokio::test]
async fn healthz_alone_is_open_to_all() {
    let foreign = [("host", "evil.example"), ("origin", "http://evil.example")];
    for here in [(LOOPBACK, None), (EVERYWHERE, login("admin", "pw"))] {
        let answer = ask(here.clone(), ("GET", "/healthz"), &foreign).await;
        assert_eq!(
            (answer.status, answer.body.as_str()),
            (StatusCode::OK, "ok")
        );

        for path in ["/healthz/", "/healthz/api", "/api/healthz"] {
            let answer = ask(here.clone(), ("GET", path), &foreign).await;
            assert!(answer.status.is_client_error(), "{path}: {}", answer.status);
        }
    }
}
