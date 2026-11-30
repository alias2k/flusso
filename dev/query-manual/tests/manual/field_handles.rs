//! `docs/src/query/field-handles.md`.
#![allow(unused_must_use)]
use flusso_query::FlussoRoot;

#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "users")]
struct User {
    id: i32,
}

fn subfields() {
// ANCHOR: subfields
User::full_name();                     // Text    → analyzed match
User::full_name().keyword();           // Keyword → exact, wildcard, prefix
User::full_name().keyword_lowercase(); // Keyword → case-insensitive match and sort
User::email().text();                  // Text    → full-text over a keyword
// ANCHOR_END: subfields
}
