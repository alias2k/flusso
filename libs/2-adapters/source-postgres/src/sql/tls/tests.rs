#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::path::PathBuf;
use std::sync::Arc;

use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{DistinguishedName, ServerConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::*;
use crate::sql::tests::Scratch;
use crate::sql::url::SqlSslMode;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tls")).join(name)
}

fn provider() -> Arc<CryptoProvider> {
    Arc::clone(
        build_config(Verification::Nothing, None, None)
            .unwrap()
            .crypto_provider(),
    )
}

/// Accepts any client certificate, so the test can see what was presented.
#[derive(Debug)]
struct AnyClient {
    provider: Arc<CryptoProvider>,
}

impl ClientCertVerifier for AnyClient {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        false
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// A TLS server presenting `certificate` on 127.0.0.1, answering one byte
/// with the client certificate chain it was shown.
struct Server {
    port: u16,
    presented: tokio::task::JoinHandle<Option<Vec<CertificateDer<'static>>>>,
}

async fn serve(certificate: &str, key: &str) -> Server {
    let chain = CertificateDer::pem_file_iter(fixture(certificate))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let key = PrivateKeyDer::from_pem_file(fixture(key)).unwrap();
    let provider = provider();
    let config = ServerConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_client_cert_verifier(Arc::new(AnyClient { provider }))
        .with_single_cert(chain, key)
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let presented = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.ok()?;
        let mut stream = acceptor.accept(socket).await.ok()?;
        let mut byte = [0; 1];
        stream.read_exact(&mut byte).await.ok()?;
        let presented = stream.get_ref().1.peer_certificates().map(<[_]>::to_vec);
        stream.write_all(&byte).await.ok()?;
        presented
    });
    Server { port, presented }
}

/// Connect to `server` with `settings`, checking `name`, and trade one byte.
async fn connect(server: &Server, settings: TlsSettings, name: &str) -> Result<(), TlsError> {
    let socket = TcpStream::connect(("127.0.0.1", server.port))
        .await
        .unwrap();
    let mut stream = TlsConnector::new(&settings, name.to_owned())
        .connect(Socket::Tcp(socket))
        .await?;
    stream.write_all(b"x").await.unwrap();
    let mut byte = [0; 1];
    stream.read_exact(&mut byte).await.unwrap();
    Ok(())
}

fn settings(mode: SqlSslMode, root_cert: Option<PathBuf>) -> TlsSettings {
    TlsSettings {
        mode,
        root_cert,
        ..TlsSettings::default()
    }
}

fn refused_for(error: &TlsError) -> String {
    let TlsError::Handshake(error) = error else {
        panic!("expected a handshake failure, got {error:?}");
    };
    format!("{error:?}")
}

#[tokio::test]
async fn prefer_and_require_accept_a_certificate_no_root_vouches_for() {
    for mode in [SqlSslMode::Prefer, SqlSslMode::Require] {
        let server = serve("server.crt", "server.key").await;
        connect(&server, settings(mode, None), "anything.example")
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn prefer_never_reads_the_ca_file() {
    let server = serve("server.crt", "server.key").await;
    let missing = Some(PathBuf::from("/nonexistent/flusso-ca.crt"));
    connect(&server, settings(SqlSslMode::Prefer, missing), "localhost")
        .await
        .unwrap();
}

#[tokio::test]
async fn verify_ca_accepts_a_chain_to_the_ca_whatever_the_name() {
    let server = serve("rotation-server-a.crt", "rotation-server-a.key").await;
    let ca = Some(fixture("rotation-ca-a.crt"));
    connect(&server, settings(SqlSslMode::VerifyCa, ca), "localhost")
        .await
        .unwrap();
}

#[tokio::test]
async fn verify_ca_refuses_a_chain_to_no_known_root() {
    let server = serve("rotation-server-a.crt", "rotation-server-a.key").await;
    let error = connect(&server, settings(SqlSslMode::VerifyCa, None), "127.0.0.1")
        .await
        .unwrap_err();
    assert!(refused_for(&error).contains("UnknownIssuer"), "{error:?}");
}

#[tokio::test]
async fn verify_full_checks_the_name() {
    let ca = Some(fixture("rotation-ca-a.crt"));
    let server = serve("rotation-server-a.crt", "rotation-server-a.key").await;
    connect(
        &server,
        settings(SqlSslMode::VerifyFull, ca.clone()),
        "127.0.0.1",
    )
    .await
    .unwrap();
    let server = serve("rotation-server-a.crt", "rotation-server-a.key").await;
    let error = connect(&server, settings(SqlSslMode::VerifyFull, ca), "localhost")
        .await
        .unwrap_err();
    assert!(refused_for(&error).contains("NotValidForName"), "{error:?}");
}

#[test]
fn the_mozilla_roots_stay_beside_the_ca_file() {
    let pem = std::fs::read(fixture("rotation-ca-a.crt")).unwrap();
    let mozilla = roots(None).unwrap().len();
    assert!(mozilla > 100, "{mozilla}");
    assert_eq!(
        roots(Some((&fixture("rotation-ca-a.crt"), &pem)))
            .unwrap()
            .len(),
        mozilla + 1
    );
}

#[tokio::test]
async fn a_rotated_ca_file_is_read_by_the_next_connection() {
    let scratch = Scratch::new();
    let ca = scratch.path().join("ca.crt");
    std::fs::copy(fixture("rotation-ca-a.crt"), &ca).unwrap();
    let verify = || settings(SqlSslMode::VerifyFull, Some(ca.clone()));

    let a = serve("rotation-server-a.crt", "rotation-server-a.key").await;
    connect(&a, verify(), "127.0.0.1").await.unwrap();
    let b = serve("rotation-server-b.crt", "rotation-server-b.key").await;
    assert!(connect(&b, verify(), "127.0.0.1").await.is_err());

    std::fs::copy(fixture("rotation-ca-b.crt"), &ca).unwrap();
    let b = serve("rotation-server-b.crt", "rotation-server-b.key").await;
    connect(&b, verify(), "127.0.0.1").await.unwrap();
}

#[tokio::test]
async fn a_client_certificate_is_presented_in_every_mode_that_negotiates() {
    let expected = CertificateDer::pem_file_iter(fixture("rotation-server-b.crt"))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    for mode in [
        SqlSslMode::Prefer,
        SqlSslMode::Require,
        SqlSslMode::VerifyCa,
        SqlSslMode::VerifyFull,
    ] {
        let server = serve("rotation-server-a.crt", "rotation-server-a.key").await;
        let settings = TlsSettings {
            mode,
            root_cert: Some(fixture("rotation-ca-a.crt")),
            client_cert: Some(fixture("rotation-server-b.crt")),
            client_key: Some(fixture("rotation-server-b.key")),
        };
        connect(&server, settings, "127.0.0.1").await.unwrap();
        assert_eq!(
            server.presented.await.unwrap(),
            Some(expected.clone()),
            "{mode:?}"
        );
    }
}

#[tokio::test]
async fn one_of_certificate_and_key_is_refused() {
    let only_cert = TlsSettings {
        client_cert: Some(fixture("rotation-server-b.crt")),
        ..TlsSettings::default()
    };
    assert!(matches!(
        client_config(&only_cert).await,
        Err(TlsError::Unpaired)
    ));
    let only_key = TlsSettings {
        client_key: Some(fixture("rotation-server-b.key")),
        ..TlsSettings::default()
    };
    assert!(matches!(
        client_config(&only_key).await,
        Err(TlsError::Unpaired)
    ));
}

#[tokio::test]
async fn a_bad_pem_names_its_file() {
    let scratch = Scratch::new();
    let garbled = scratch.path().join("garbled.crt");
    std::fs::write(
        &garbled,
        "-----BEGIN CERTIFICATE-----\n!!!!\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    let error = client_config(&settings(SqlSslMode::VerifyFull, Some(garbled.clone())))
        .await
        .unwrap_err();
    assert!(matches!(error, TlsError::Certificate { .. }), "{error:?}");
    assert!(
        error.to_string().contains(&garbled.display().to_string()),
        "{error}"
    );

    let not_a_ca = scratch.path().join("not-a-ca.crt");
    std::fs::write(
        &not_a_ca,
        "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    let error = client_config(&settings(SqlSslMode::VerifyCa, Some(not_a_ca.clone())))
        .await
        .unwrap_err();
    assert!(matches!(error, TlsError::Anchor { .. }), "{error:?}");
    assert!(
        error.to_string().contains(&not_a_ca.display().to_string()),
        "{error}"
    );

    let missing = scratch.path().join("missing.crt");
    let error = client_config(&settings(SqlSslMode::VerifyCa, Some(missing.clone())))
        .await
        .unwrap_err();
    assert!(matches!(error, TlsError::Read { .. }), "{error:?}");
    assert!(
        error.to_string().contains(&missing.display().to_string()),
        "{error}"
    );
}

#[tokio::test]
async fn a_socket_path_is_no_server_name() {
    let server = serve("server.crt", "server.key").await;
    let error = connect(
        &server,
        settings(SqlSslMode::Require, None),
        "/var/run/postgresql",
    )
    .await
    .unwrap_err();
    assert!(matches!(error, TlsError::Name { .. }), "{error:?}");
}

#[test]
fn the_provider_is_ring() {
    let config = build_config(Verification::Nothing, None, None).unwrap();
    let suites = |list: &[rustls::SupportedCipherSuite]| {
        list.iter().map(|suite| suite.suite()).collect::<Vec<_>>()
    };
    let provider = config.crypto_provider();
    assert_eq!(
        suites(&provider.cipher_suites),
        suites(rustls::crypto::ring::DEFAULT_CIPHER_SUITES)
    );
    let groups = |list: &[&dyn rustls::crypto::SupportedKxGroup]| {
        list.iter().map(|group| group.name()).collect::<Vec<_>>()
    };
    assert_eq!(
        groups(&provider.kx_groups),
        groups(rustls::crypto::ring::DEFAULT_KX_GROUPS)
    );
}
