//! `ca_file`: the dashboard reaching an `https://` flusso signed by a private
//! CA. The stub presents `fixtures/tls/server.crt` (for `localhost` and
//! `127.0.0.1`), signed by the throwaway `fixtures/tls/ca.crt`, whose key was
//! discarded once it signed.

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    unused_crate_dependencies,
    reason = "a test fails on the step it names, and uses only some of the crate's dependencies"
)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::http::StatusCode;
use dashboard::{Config, Overrides, RouterError, Timeouts};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const STATUS: &str = r#"{"phase":"live"}"#;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/tls")
        .join(name)
}

/// An `https://` flusso answering every request with [`STATUS`].
async fn https_stub() -> String {
    let certs = vec![CertificateDer::from_pem_file(fixture("server.crt")).expect("the cert")];
    let key = PrivateKeyDer::from_pem_file(fixture("server.key")).expect("the key");
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("TLS versions")
    .with_no_client_auth()
    .with_single_cert(certs, key)
    .expect("the server config");
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("its address").port();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut stream) = acceptor.accept(socket).await else {
                    return;
                };
                let mut request = Vec::new();
                let mut chunk = [0; 1024];
                while !request.windows(4).any(|end| end == b"\r\n\r\n") {
                    match stream.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(read) => request.extend_from_slice(chunk.get(..read).unwrap()),
                    }
                }
                let answer = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                     content-length: {}\r\nconnection: close\r\n\r\n{STATUS}",
                    STATUS.len()
                );
                let _ = stream.write_all(answer.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    format!("https://localhost:{port}")
}

fn config(instance: &str, ca_file: Option<&Path>) -> Config {
    let ca_line = ca_file.map_or_else(String::new, |path| {
        format!("ca_file = {:?}\n", path.display().to_string())
    });
    let text = format!(
        "{ca_line}[[instance]]\nname = \"secure\"\npublic_url = \"{instance}\"\nprivate_url = \"{instance}\"\n"
    );
    Config::parse(&text, Path::new("."), Overrides::default()).expect("the test config")
}

async fn status_through(config: &Config) -> reqwest::Response {
    let router = dashboard::router(config, Timeouts::default()).expect("the router");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("its address"));
    tokio::spawn(dashboard::serve(listener, router, std::future::pending()));
    reqwest::get(format!("{url}/api/instances/secure/status"))
        .await
        .expect("call the dashboard")
}

#[tokio::test]
async fn an_instance_signed_by_the_ca_file_is_reached() {
    let instance = https_stub().await;

    let response = status_through(&config(&instance, Some(&fixture("ca.crt")))).await;

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.text().await.expect("a body"), STATUS);
}

#[tokio::test]
async fn without_the_ca_file_the_instance_is_refused() {
    let instance = https_stub().await;

    let response = status_through(&config(&instance, None)).await;
    let status = response.status();
    let body: serde_json::Value =
        serde_json::from_str(&response.text().await.expect("a body")).expect("a JSON body");

    assert_eq!(status, StatusCode::BAD_GATEWAY);
    let reason = body["reason"].as_str().expect("a reason");
    assert!(reason.contains("certificate"), "{reason}");
}

#[test]
fn a_ca_file_that_is_missing_or_holds_no_certificate_fails_the_start() {
    let missing = fixture("absent.crt");
    let not_pem = fixture("../../proxy.rs");
    let key_only = fixture("server.key");

    let errors = [&missing, &not_pem, &key_only].map(|path| {
        dashboard::router(
            &config("https://localhost", Some(path)),
            Timeouts::default(),
        )
        .err()
        .unwrap_or_else(|| panic!("{} was accepted", path.display()))
    });

    assert!(
        matches!(&errors[0], RouterError::ReadCaFile { path, .. } if *path == missing),
        "{:?}",
        errors[0]
    );
    for error in &errors[1..] {
        assert!(
            matches!(
                error,
                RouterError::EmptyCaFile { .. } | RouterError::ParseCaFile { .. }
            ),
            "{error:?}"
        );
    }
}
