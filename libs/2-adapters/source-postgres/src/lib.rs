#![doc = include_str!("../README.md")]
// Integration/e2e tests (in `tests/`) pull dev-dependencies the unit-test build
// doesn't touch; allow that only under `cfg(test)` — the normal build still
// enforces unused dependencies.
#![cfg_attr(test, allow(unused_crate_dependencies))]

mod cdc;
mod config;
mod connection_url;
mod document;
mod source_health;
mod sql;
mod text_value;
mod tls;

pub use cdc::{ReportedGaps, WalChangeCapture};
pub use config::{Connection, PostgresConfig, SslMode, Tls};
pub use connection_url::{ConnectionUrl, ConnectionUrlError, Scheme};
pub use document::{Built, ColumnTypes, PgDocumentBuilder, ROOT_SIZE_REFRESH};
pub use source_health::{Cancelled, SourceHealth};
pub use sql::{NOTICE_TARGET, QUIET_DRIVER_LOGS, names_the_driver};
pub use tls::{replication_config, sql_connection_url};

// Re-exported so callers can build a capture without depending on
// `pgwire-replication` directly.
pub use pgwire_replication::{Lsn, ReplicationConfig, TlsConfig};

/// Fuzzing entry point for the pgoutput decoder — feeds arbitrary bytes through
/// it and asserts (by not panicking) that malformed input is rejected rather
/// than crashing. Used by the `fuzz/` cargo-fuzz crate; gated behind the
/// `fuzzing` feature and not part of the stable API.
#[cfg(feature = "fuzzing")]
pub fn fuzz_pgoutput_decode(data: &[u8]) {
    cdc::fuzz_decode(data);
}

/// Benchmark entry point for the pgoutput decoder: decodes one raw message and
/// reports whether it was a message this source acts on. Used by the
/// `pgoutput` bench; gated behind the `bench` feature and not part of the
/// stable API.
#[cfg(feature = "bench")]
pub fn bench_pgoutput_decode(data: &[u8]) -> bool {
    cdc::bench_decode(data)
}

/// Benchmark entry point for reverse resolution: a [`PgDocumentBuilder`] over a
/// pool that never connects, for the changes `resolve` answers with no query
/// (a root-table row, a table no index reads, an update of unread columns).
/// Used by the `resolve` bench; gated behind the `bench` feature and not part
/// of the stable API.
#[cfg(feature = "bench")]
pub fn bench_offline_builder(spec: std::sync::Arc<source::SourceSpec>) -> PgDocumentBuilder {
    document::offline_builder(spec)
}

/// Benchmark entry point for the document reader: reads a document the query
/// wrote, as JSON text, for `fields`; `None` for one that failed. Used by the
/// `documents` bench; gated behind the `bench` feature and not part of the
/// stable API.
#[cfg(feature = "bench")]
pub fn bench_document_reader(
    fields: Vec<kernel::Field>,
) -> impl Fn(&[u8]) -> Option<kernel::GenericValue> {
    document::value::bench_reader(fields)
}

/// Benchmark entry point: cache `schema.table.column` as an `integer` in
/// `builder`'s column types, so a bench over
/// [`bench_offline_builder`] reads it with no query. Gated behind the `bench`
/// feature and not part of the stable API.
#[cfg(feature = "bench")]
pub fn bench_cache_int_column(
    builder: &PgDocumentBuilder,
    schema: &str,
    table: &str,
    column: &str,
) {
    builder.column_types().cache(schema, table, column, 23);
}
