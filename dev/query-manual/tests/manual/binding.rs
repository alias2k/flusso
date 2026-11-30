//! `docs/src/query/binding.md`. Its blocks showing what the derive generates
//! are on the guard's allow-list.
use flusso_query::{Client, Error};

// ANCHOR: root
use flusso_query::FlussoRoot;

#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "users")]
pub struct User { /* … */ }
// ANCHOR_END: root

fn prefixed() -> crate::Fallible {
// ANCHOR: prefix
use flusso_query::Client;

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
/// first request": the example's call, on a path inside a fresh folder.
#[test]
fn a_missing_ca_file_fails_the_builder() {
    let folder = std::env::temp_dir().join(format!("flusso-query-manual-ca-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let missing = folder.join("opensearch-ca.pem");
    let built = Client::connect("https://search.internal:9200").unwrap().ca_file(&missing);
    std::fs::remove_dir_all(&folder).unwrap();
    assert!(matches!(built, Err(Error::Ca(_))), "{built:?}");
}
