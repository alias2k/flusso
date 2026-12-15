//! TLS for the SQL connections, for every `sslmode`.
//!
//! | `sslmode` | Certificate | Name | CA file |
//! | --- | --- | --- | --- |
//! | `prefer`, `require` | anything (signatures still checked) | no | not read |
//! | `verify-ca` | a chain to Mozilla's roots or the CA file | no | read |
//! | `verify-full` | a chain to Mozilla's roots or the CA file | yes | read |
//!
//! `disable` and `allow` never get here: tokio-postgres asks for TLS only
//! under `prefer` and stricter. Every connection reads the files again, so one
//! opened after a certificate was rotated uses the new ones. The provider is
//! `ring`, passed explicitly, so the process default never matters, and the
//! roots are Mozilla's bundle plus the CA file, never the OS store.

use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_postgres::tls::{ChannelBinding, TlsConnect};

use super::socket::Socket;
use super::url::{TlsSettings, Verification};

/// Wraps one connection's socket in TLS, reading the certificate files as
/// they are now.
#[derive(Debug, Clone)]
pub(crate) struct TlsConnector {
    settings: TlsSettings,
    server_name: String,
}

impl TlsConnector {
    /// TLS as `settings` say, checking a certificate against `server_name`
    /// where the mode checks names.
    pub(crate) fn new(settings: &TlsSettings, server_name: String) -> Self {
        Self {
            settings: settings.clone(),
            server_name,
        }
    }
}

impl TlsConnect<Socket> for TlsConnector {
    type Stream = TlsStream;
    type Error = TlsError;
    type Future = Pin<Box<dyn Future<Output = Result<TlsStream, TlsError>> + Send>>;

    fn connect(self, socket: Socket) -> Self::Future {
        Box::pin(async move {
            let config = client_config(&self.settings).await?;
            let name =
                ServerName::try_from(self.server_name.clone()).map_err(|_| TlsError::Name {
                    name: self.server_name,
                })?;
            tokio_rustls::TlsConnector::from(Arc::new(config))
                .connect(name, socket)
                .await
                .map(TlsStream)
                .map_err(TlsError::Handshake)
        })
    }
}

/// tokio-rustls' stream, wrapped to be tokio-postgres's `TlsStream`.
#[derive(Debug)]
pub(crate) struct TlsStream(tokio_rustls::client::TlsStream<Socket>);

impl AsyncRead for TlsStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for TlsStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

impl tokio_postgres::tls::TlsStream for TlsStream {
    /// None: every connection authenticates with plain SCRAM-SHA-256,
    /// whether TLS carries it or not.
    fn channel_binding(&self) -> ChannelBinding {
        ChannelBinding::none()
    }
}

/// Why TLS could not be set up.
#[derive(Debug, thiserror::Error)]
pub(crate) enum TlsError {
    #[error("reading {}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{} holds a certificate that cannot be read", path.display())]
    Certificate {
        path: PathBuf,
        #[source]
        source: rustls::pki_types::pem::Error,
    },
    #[error("{} holds a certificate rustls refuses as a trust anchor", path.display())]
    Anchor {
        path: PathBuf,
        #[source]
        source: rustls::Error,
    },
    #[error("{} holds no private key", path.display())]
    NoKey { path: PathBuf },
    #[error("the client certificate and key must be given together (sslcert and sslkey)")]
    Unpaired,
    #[error("{name:?} cannot be checked as a server name")]
    Name { name: String },
    #[error("building the certificate verifier")]
    Verifier(#[source] rustls::client::VerifierBuilderError),
    #[error("building the TLS configuration")]
    Config(#[source] rustls::Error),
    #[error("the TLS handshake")]
    Handshake(#[source] io::Error),
}

/// The client certificate chain and its key.
struct ClientIdentity {
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
}

/// The rustls configuration for `settings`, reading every file it needs now.
pub(crate) async fn client_config(settings: &TlsSettings) -> Result<ClientConfig, TlsError> {
    let client = match (&settings.client_cert, &settings.client_key) {
        (Some(cert), Some(key)) => Some(client_identity(cert, key).await?),
        (None, None) => None,
        _ => return Err(TlsError::Unpaired),
    };
    let verification = settings.mode.verification();
    let ca = match (&settings.root_cert, verification) {
        (_, Verification::Nothing) | (None, _) => None,
        (Some(path), _) => Some((path.clone(), read(path).await?)),
    };
    build_config(
        verification,
        ca.as_ref()
            .map(|(path, bytes)| (path.as_path(), bytes.as_slice())),
        client,
    )
}

async fn client_identity(cert: &Path, key: &Path) -> Result<ClientIdentity, TlsError> {
    let chain = read(cert).await?;
    let chain = CertificateDer::pem_slice_iter(&chain)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| TlsError::Certificate {
            path: cert.to_owned(),
            source,
        })?;
    let key_pem = read(key).await?;
    let key = PrivateKeyDer::from_pem_slice(&key_pem).map_err(|error| match error {
        rustls::pki_types::pem::Error::NoItemsFound => TlsError::NoKey {
            path: key.to_owned(),
        },
        source => TlsError::Certificate {
            path: key.to_owned(),
            source,
        },
    })?;
    Ok(ClientIdentity { chain, key })
}

async fn read(path: &Path) -> Result<Vec<u8>, TlsError> {
    tokio::fs::read(path)
        .await
        .map_err(|source| TlsError::Read {
            path: path.to_owned(),
            source,
        })
}

/// The configuration from what was read: the part the unit tests drive.
fn build_config(
    verification: Verification,
    ca: Option<(&Path, &[u8])>,
    client: Option<ClientIdentity>,
) -> Result<ClientConfig, TlsError> {
    #[expect(
        deprecated,
        reason = "ring is the provider the replication stream and the sinks use; it offers no post-quantum key exchange, \
                  which only aws-lc-rs has, and which no Postgres server negotiates over the \
                  SQL protocol's TLS today"
    )]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .map_err(TlsError::Config)?;
    let builder = match verification {
        Verification::Nothing => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AnyCertificate { provider })),
        Verification::Chain | Verification::ChainAndName => {
            let verifier =
                WebPkiServerVerifier::builder_with_provider(Arc::new(roots(ca)?), provider)
                    .build()
                    .map_err(TlsError::Verifier)?;
            if verification == Verification::Chain {
                builder
                    .dangerous()
                    .with_custom_certificate_verifier(Arc::new(ChainOnly { verifier }))
            } else {
                builder.with_webpki_verifier(verifier)
            }
        }
    };
    match client {
        Some(identity) => builder
            .with_client_auth_cert(identity.chain, identity.key)
            .map_err(TlsError::Config),
        None => Ok(builder.with_no_client_auth()),
    }
}

/// Mozilla's roots, plus every certificate of the CA file: one the user named
/// that rustls refuses fails, where the bundle skips what it cannot use.
fn roots(ca: Option<(&Path, &[u8])>) -> Result<RootCertStore, TlsError> {
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().cloned());
    let Some((path, pem)) = ca else {
        return Ok(roots);
    };
    for certificate in CertificateDer::pem_slice_iter(pem) {
        let certificate = certificate.map_err(|source| TlsError::Certificate {
            path: path.to_owned(),
            source,
        })?;
        roots.add(certificate).map_err(|source| TlsError::Anchor {
            path: path.to_owned(),
            source,
        })?;
    }
    Ok(roots)
}

/// Accepts any certificate, still checking the handshake's signatures.
#[derive(Debug)]
struct AnyCertificate {
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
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

/// Checks the chain and ignores the name it was issued for.
#[derive(Debug)]
struct ChainOnly {
    verifier: Arc<WebPkiServerVerifier>,
}

impl ServerCertVerifier for ChainOnly {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match self.verifier.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        ) {
            Err(rustls::Error::InvalidCertificate(
                CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
            )) => Ok(ServerCertVerified::assertion()),
            verified => verified,
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.verifier.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.verifier.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.verifier.supported_verify_schemes()
    }
}

#[cfg(test)]
mod tests;
