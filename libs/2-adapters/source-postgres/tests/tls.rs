//! End-to-end TLS test against a real Postgres that **only** accepts SSL
//! connections (a `hostssl`-only `pg_hba.conf`, like a managed provider's
//! default). Proves the replication stream and the SQL pool both negotiate
//! TLS from `sslmode=require` — and both fail without it — through the same
//! [`replication_config`]/[`sql_connection_url`] helpers the CLI uses.
//!
//! The server certificate under `tests/fixtures/tls/` is a **throwaway,
//! test-only** self-signed pair (its private key is deliberately public);
//! `require` performs no verification, so self-signed is fine.
//!
//! [`a_rotated_certificate_is_read_by_the_next_connection`] swaps the server's
//! certificate and the CA file while flusso runs, with the pairs
//! `rotation-{ca,server}-{a,b}` (throwaway too, for 127.0.0.1, valid until 2126).
//!
//! Requires Docker. Ignored by default; run with:
//!
//! ```text
//! cargo test -p flusso-source-postgres --test tls -- --ignored
//! ```

#![allow(clippy::unwrap_used, unused_crate_dependencies)]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use config::yaml::SchemaYaml;
use futures::StreamExt;
use kernel::{IndexName, IndexSchema, ParseFrom};
use source::SourceSpec;
use source::cdc::ChangeCapture;
use source_postgres::{
    PgDocumentBuilder, SslMode, Tls, WalChangeCapture, replication_config, sql_connection_url,
};
use testcontainers_modules::testcontainers::ImageExt;
use testcontainers_modules::testcontainers::core::{CopyDataSource, ExecCommand};
use testcontainers_modules::testcontainers::runners::AsyncRunner;

/// Reject every non-SSL TCP connection; local socket stays open for initdb.
const PG_HBA: &str = "local all all trust\n\
                      hostssl all all 0.0.0.0/0 scram-sha-256\n\
                      hostssl all all ::0/0 scram-sha-256\n";

/// The stock entrypoint can't run TLS out of the box: the key must be owned
/// by the server user with tight permissions, so a wrapper (running as root)
/// chowns it first, then hands over to the standard entrypoint with SSL
/// forced on and the hostssl-only HBA.
const BOOT: &str = "chown postgres:postgres /tls/server.key \
                    && chmod 600 /tls/server.key \
                    && exec docker-entrypoint.sh postgres \
                       -c wal_level=logical \
                       -c ssl=on \
                       -c ssl_cert_file=/tls/server.crt \
                       -c ssl_key_file=/tls/server.key \
                       -c hba_file=/tls/pg_hba.conf";

async fn ssl_only_postgres() -> test_postgres::Container {
    ssl_only_postgres_with(
        include_bytes!("fixtures/tls/server.crt"),
        include_bytes!("fixtures/tls/server.key"),
    )
    .await
}

async fn ssl_only_postgres_with(cert: &[u8], key: &[u8]) -> test_postgres::Container {
    // PG 14+ is required: the replication client requests the pgoutput
    // `messages` option, added in 14 (same as the engine's wal e2e).
    test_postgres::image()
        .with_copy_to(
            "/tls/server.crt",
            CopyDataSource::Data(cert.to_vec().into()),
        )
        .with_copy_to("/tls/server.key", CopyDataSource::Data(key.to_vec().into()))
        .with_copy_to(
            "/tls/next.crt",
            CopyDataSource::Data(
                include_bytes!("fixtures/tls/rotation-server-b.crt")
                    .to_vec()
                    .into(),
            ),
        )
        .with_copy_to(
            "/tls/next.key",
            CopyDataSource::Data(
                include_bytes!("fixtures/tls/rotation-server-b.key")
                    .to_vec()
                    .into(),
            ),
        )
        .with_copy_to(
            "/tls/pg_hba.conf",
            CopyDataSource::Data(PG_HBA.as_bytes().to_vec().into()),
        )
        .with_cmd(["sh", "-c", BOOT])
        .start()
        .await
        .unwrap()
}

fn capture(url: &str, tls: &Tls) -> WalChangeCapture {
    let replication = replication_config(url, tls, "flusso_tls", "flusso_tls").unwrap();
    let sql_url = sql_connection_url(url, tls).unwrap();
    WalChangeCapture::new(replication, sql_url)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn tls_required_server_accepts_require_and_rejects_disable() {
    let container = ssl_only_postgres().await;
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let base = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");

    shell(
        &container,
        "psql -qU postgres -c 'CREATE TABLE t (id int PRIMARY KEY)' \
         -c 'CREATE PUBLICATION flusso_tls FOR TABLE t'",
    )
    .await;

    // flusso's SQL connections honour the URL's sslmode: require connects,
    // disable is turned away by the hostssl-only HBA.
    let schema =
        "version: 1\ntable: t\nprimary_key: id\nfields:\n  - integer: id\n    required: true\n";
    let schema = IndexSchema::try_from(SchemaYaml::try_parse(schema).unwrap()).unwrap();
    let spec = Arc::new(SourceSpec::new(BTreeMap::from([(
        IndexName::try_new("t").unwrap(),
        schema,
    )])));
    PgDocumentBuilder::connect(&format!("{base}?sslmode=require"), Arc::clone(&spec))
        .await
        .unwrap();
    let plaintext = PgDocumentBuilder::connect(&format!("{base}?sslmode=disable"), spec)
        .await
        .err()
        .expect("a plaintext connection must be rejected by the hostssl-only server")
        .to_string();
    assert!(
        plaintext.contains("pg_hba.conf") && plaintext.contains("no encryption"),
        "the server's refusal of a plaintext session: {plaintext}",
    );

    // The replication stream: `live` creates the slot over the (TLS'd) admin
    // pool and opens the pgwire replication connection — the handshake this
    // feature exists for. A URL-borne sslmode=require must carry through.
    let url = format!("{base}?sslmode=require");
    let mut stream = capture(&url, &Tls::default()).live().await.unwrap();

    // A change flows over the encrypted stream end-to-end.
    shell(
        &container,
        "psql -qU postgres -c 'INSERT INTO t (id) VALUES (1)'",
    )
    .await;
    let change = tokio::time::timeout(std::time::Duration::from_secs(10), stream.next())
        .await
        .expect("a change should arrive over the TLS stream")
        .expect("stream should not end")
        .expect("change should decode");
    drop(change);
    drop(stream);

    // Config keys work without any URL parameter (the flat ssl_mode key).
    let config_tls = Tls {
        mode: Some(SslMode::Require),
        ..Tls::default()
    };
    let stream = capture(&base, &config_tls)
        .live()
        .await
        .expect("ssl_mode=require from config must open the stream");
    drop(stream);

    // And an explicit disable fails against this server, for both connections.
    let disabled = Tls {
        mode: Some(SslMode::Disable),
        ..Tls::default()
    };
    assert!(
        capture(&base, &disabled).live().await.is_err(),
        "ssl_mode=disable must be rejected by the hostssl-only server",
    );
}

const CA_A: &[u8] = include_bytes!("fixtures/tls/rotation-ca-a.crt");
const CA_B: &[u8] = include_bytes!("fixtures/tls/rotation-ca-b.crt");

/// Runs `script` in the container as root.
async fn shell(container: &test_postgres::Container, script: &str) {
    let mut run = container
        .exec(ExecCommand::new(["sh", "-ec", script]))
        .await
        .unwrap();
    let output = run.stdout_to_vec().await.unwrap();
    let code = run.exit_code().await.unwrap();
    assert_eq!(
        code,
        Some(0),
        "{script}: {}",
        String::from_utf8_lossy(&output)
    );
}

/// Ends every connection to the server, so the next query opens a new one.
async fn end_connections(container: &test_postgres::Container) {
    shell(
        container,
        "psql -qU postgres -c \"SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
         WHERE backend_type = 'client backend' AND pid <> pg_backend_pid()\"",
    )
    .await;
}

/// The two users of a SQL pool: the document builder and the capture.
struct Pools {
    builder: PgDocumentBuilder,
    index: IndexName,
    capture: WalChangeCapture,
}

impl Pools {
    /// Whether each can query the server, the builder first.
    async fn answer(&self) -> [bool; 2] {
        [
            self.builder.sample_document(&self.index).await.is_ok(),
            self.capture.check_server().await.is_ok(),
        ]
    }
}

// Regression: #594.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn a_rotated_certificate_is_read_by_the_next_connection() {
    let container = ssl_only_postgres_with(
        include_bytes!("fixtures/tls/rotation-server-a.crt"),
        include_bytes!("fixtures/tls/rotation-server-a.key"),
    )
    .await;
    shell(
        &container,
        "psql -qU postgres -c 'CREATE TABLE t (id int PRIMARY KEY)'",
    )
    .await;
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let ca = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("rotation-{port}.crt"));
    std::fs::write(&ca, CA_A).unwrap();
    let tls = Tls {
        mode: Some(SslMode::VerifyFull),
        root_cert: Some(ca.clone()),
        ..Tls::default()
    };
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres");
    let index = IndexName::try_new("t").unwrap();
    let schema =
        "version: 1\ntable: t\nprimary_key: id\nfields:\n  - integer: id\n    required: true\n";
    let schema = IndexSchema::try_from(SchemaYaml::try_parse(schema).unwrap()).unwrap();
    let spec = Arc::new(SourceSpec::new(BTreeMap::from([(index.clone(), schema)])));
    let pools = Pools {
        builder: PgDocumentBuilder::connect(&sql_connection_url(&url, &tls).unwrap(), spec)
            .await
            .unwrap(),
        index,
        capture: capture(&url, &tls),
    };
    assert_eq!(pools.answer().await, [true, true], "before the rotation");

    shell(
        &container,
        "cp /tls/next.crt /tls/server.crt && cp /tls/next.key /tls/server.key \
         && chown postgres /tls/server.key && chmod 600 /tls/server.key \
         && psql -qU postgres -c 'SELECT pg_reload_conf()'",
    )
    .await;

    // The server rereads its certificate a moment after it is told to.
    let refused = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            end_connections(&container).await;
            if pools.answer().await == [false, false] {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });
    refused
        .await
        .expect("the old CA must refuse the new certificate");

    std::fs::write(&ca, &CA_B[..CA_B.len() / 2]).unwrap();
    assert_eq!(
        pools.answer().await,
        [false, false],
        "a half-written CA file"
    );

    std::fs::write(&ca, CA_B).unwrap();
    assert_eq!(pools.answer().await, [true, true], "after the rotation");
    std::fs::remove_file(&ca).unwrap();
}
