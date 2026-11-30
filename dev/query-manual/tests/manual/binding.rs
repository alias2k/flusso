//! `docs/src/query/binding.md`. Its blocks showing what the derive generates
//! are on the guard's allow-list.
use flusso_query::{Client, FlussoRoot};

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
