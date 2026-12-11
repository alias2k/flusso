//! Who may talk to the designer: the login, and the refusal of requests another
//! website sends.
//!
//! The designer reads and writes the project's files, so [`check`] stands in
//! front of every route but `/healthz`:
//!
//! | Request | Answer |
//! | --- | --- |
//! | with no login set, a `Host` that isn't loopback (DNS rebinding) | `403` |
//! | an `Origin` that isn't the designer's own page | `403` |
//! | one for `/api/*` a browser sends for another website | `403` |
//! | with a login set, anything but its user and password | `401` |
//!
//! And no other website may show the designer in a frame ([`forbid_framing`]).
//!
//! With no login the designer listens on loopback alone: [`Access::new`]
//! refuses any other address.

use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use anyhow::bail;
use axum::Json;
use axum::extract::{Request, State};
use axum::http::uri::{Authority, Uri};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// Whose page a browser sends a request for. Set by the browser alone, on
/// every request, a `GET` included, which carries no `Origin`.
const FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");

/// The user and password every request must carry (HTTP Basic).
#[derive(Clone)]
pub struct Login {
    /// The SHA-256 of `user:password`: comparing digests takes as long
    /// whatever was sent, its length included.
    credentials: [u8; 32],
}

impl Login {
    /// # Errors
    ///
    /// When `user` holds a `:`, which HTTP Basic can't carry, or `password`
    /// is empty.
    pub fn new(user: &str, password: &str) -> anyhow::Result<Self> {
        if user.contains(':') {
            bail!("the designer's user can't hold a `:` (HTTP Basic ends the user there)");
        }
        if password.is_empty() {
            bail!("the designer's password is empty");
        }
        Ok(Self {
            credentials: digest(format!("{user}:{password}").as_bytes()),
        })
    }

    fn accepts(&self, authorization: &HeaderValue) -> bool {
        credentials_in(authorization)
            .is_some_and(|sent| digest(&sent).ct_eq(&self.credentials).into())
    }
}

impl fmt::Debug for Login {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Login(<redacted>)")
    }
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// The `user:password` bytes of a `Basic` authorization.
fn credentials_in(authorization: &HeaderValue) -> Option<Vec<u8>> {
    let (scheme, encoded) = authorization.to_str().ok()?.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("Basic") {
        return None;
    }
    STANDARD.decode(encoded.trim()).ok()
}

/// What a request needs to be answered.
#[derive(Debug, Clone)]
pub(crate) struct Access {
    login: Option<Login>,
}

impl Access {
    /// The access of a designer listening on `address`.
    ///
    /// # Errors
    ///
    /// When `address` isn't loopback and there is no `login`.
    pub(crate) fn new(address: SocketAddr, login: Option<Login>) -> anyhow::Result<Self> {
        if login.is_none() && !is_loopback(address.ip()) {
            bail!(
                "the designer won't listen on {address} without a password: whoever reaches it \
                 can read and change the project. Set one with --password or \
                 FLUSSO_DESIGN_PASSWORD, or listen on 127.0.0.1"
            );
        }
        Ok(Self { login })
    }

    /// Why a request for `path` with these `headers` isn't answered.
    fn refusal(&self, path: &str, headers: &HeaderMap) -> Option<Refusal> {
        let host = authority(headers, header::HOST);
        if self.login.is_none() && !host.as_ref().is_some_and(names_loopback) {
            return Some(Refusal::Host);
        }
        if let Some(origin) = headers.get(header::ORIGIN)
            && !is_own_origin(origin, host.as_ref())
        {
            return Some(Refusal::Origin);
        }
        if path.starts_with("/api/") && headers.get(FETCH_SITE).is_some_and(|s| s == "cross-site") {
            return Some(Refusal::Origin);
        }
        let login = self.login.as_ref()?;
        let accepted = headers
            .get(header::AUTHORIZATION)
            .is_some_and(|sent| login.accepts(sent));
        (!accepted).then_some(Refusal::Login)
    }
}

/// Answer a request `access` refuses; hand any other on.
pub(crate) async fn check(
    State(access): State<Arc<Access>>,
    request: Request,
    next: Next,
) -> Response {
    match access.refusal(request.uri().path(), request.headers()) {
        Some(refusal) => refusal.into_response(),
        None => next.run(request).await,
    }
}

/// Keep every page from showing `response` in a frame.
pub(crate) async fn forbid_framing(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("frame-ancestors 'none'"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    response
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    Host,
    Origin,
    Login,
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let (status, error) = match self {
            Self::Host => (
                StatusCode::FORBIDDEN,
                "open the designer as localhost or 127.0.0.1: without a password it answers no \
                 other host name",
            ),
            Self::Origin => (
                StatusCode::FORBIDDEN,
                "the designer refuses requests from another website; a reverse proxy in front \
                 of it must pass the Host header on",
            ),
            Self::Login => (StatusCode::UNAUTHORIZED, "the designer needs a login"),
        };
        let mut response = (status, Json(serde_json::json!({ "error": error }))).into_response();
        if self == Self::Login {
            response.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static(r#"Basic realm="flusso designer", charset="UTF-8""#),
            );
        }
        response
    }
}

/// `::ffff:127.0.0.1` is loopback too.
fn is_loopback(ip: IpAddr) -> bool {
    ip.to_canonical().is_loopback()
}

fn names_loopback(host: &Authority) -> bool {
    let name = host.host();
    let address = name.trim_start_matches('[').trim_end_matches(']');
    name.eq_ignore_ascii_case("localhost") || address.parse().is_ok_and(is_loopback)
}

fn authority(headers: &HeaderMap, name: HeaderName) -> Option<Authority> {
    headers.get(name)?.to_str().ok()?.parse().ok()
}

/// Whether `origin` is the page the designer served on `host`. The scheme
/// isn't compared: behind a proxy that ends TLS, only the browser knows it.
fn is_own_origin(origin: &HeaderValue, host: Option<&Authority>) -> bool {
    let Some(host) = host else {
        return false;
    };
    let Some(origin) = origin.to_str().ok().and_then(|o| o.parse::<Uri>().ok()) else {
        return false;
    };
    let default_port = match origin.scheme_str() {
        Some("http") => 80,
        Some("https") => 443,
        _ => return false,
    };
    origin.authority().is_some_and(|origin| {
        let port = |a: &Authority| a.port_u16().unwrap_or(default_port);
        origin.host().eq_ignore_ascii_case(host.host()) && port(origin) == port(host)
    })
}
