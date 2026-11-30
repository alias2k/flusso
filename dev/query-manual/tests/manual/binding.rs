//! `docs/src/query/binding.md`. Its blocks showing what the derive generates
//! are on the guard's allow-list.
use flusso_query::{Client, Error, FlussoRoot};

// ANCHOR: root
#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "users")]
pub struct User { /* … */ }
// ANCHOR_END: root

fn prefixed() -> crate::Fallible {
// ANCHOR: prefix
let client = Client::connect("https://localhost:9200")?
    .index_prefix(std::env::var("FLUSSO_INDEX_PREFIX").unwrap_or_default());
// ANCHOR_END: prefix
    Ok(())
}

fn private_ca() -> crate::Fallible {
// ANCHOR: ca
let client = Client::connect("https://search.internal:9200")?
    .ca_file("/etc/flusso/opensearch-ca.pem")?;
// ANCHOR_END: ca
    Ok(())
}

/// "a missing file … is an `Error::Ca` from the builder, not a failure at the
/// first request" (no such file here).
#[test]
fn a_missing_ca_file_fails_the_builder() {
    let error = private_ca().unwrap_err();
    assert!(matches!(error.downcast_ref::<Error>(), Some(Error::Ca(_))), "{error}");
}
