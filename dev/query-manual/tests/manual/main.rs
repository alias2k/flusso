//! The query manual's Rust examples, compiled and checked, and the guard that
//! keeps every page including them.
//!
//! Each module holds the examples of one page, `docs/src/query/<page>.md`,
//! each between `// ANCHOR: <name>` and `// ANCHOR_END: <name>`, flush left:
//! mdBook keeps the indentation of included lines. The page includes it:
//!
//! ```text
//! {{#include ../../../dev/query-manual/tests/manual/sorting.rs:builder}}
//! ```
//!
//! The examples resolve against this crate's `flusso.toml`, the manual's
//! example store. Where a page states what an example does, a test runs the
//! example as written against [`stub`], a local stand-in for OpenSearch, and
//! checks what it sent. [`pages`] fails on a Rust block of a page that is not
//! such an include, unless its allow-list names the block.
#![allow(unused_crate_dependencies)]
// The examples are a consumer's code: its public types, and functions and
// bindings the page shows but nothing here runs.
#![allow(unreachable_pub, dead_code, unused_variables)]

/// Renders each query statement of a block, as the block writes it.
macro_rules! rendered {
    ($($query:expr;)*) => {
        vec![$(::flusso_query::AsQuery::to_value(&$query)),*]
    };
}

/// The request body of each search statement of a block, as the block writes it.
macro_rules! bodies {
    ($($search:expr;)*) => {
        vec![$($search.body()),*]
    };
}

// The examples are laid out as the pages show them, flush left: rustfmt
// would indent them.
#[rustfmt::skip]
mod binding;
#[rustfmt::skip]
mod composing;
#[rustfmt::skip]
mod document_structs;
#[rustfmt::skip]
mod enums_and_values;
#[rustfmt::skip]
mod field_handles;
#[rustfmt::skip]
mod maps;
#[rustfmt::skip]
mod nested;
#[rustfmt::skip]
mod overview;
#[rustfmt::skip]
mod paging;
#[rustfmt::skip]
mod read_time_fields;
#[rustfmt::skip]
mod read_your_writes;
#[rustfmt::skip]
mod readme;
#[rustfmt::skip]
mod results_and_escape_hatch;
#[rustfmt::skip]
mod several_indexes;
#[rustfmt::skip]
mod sorting;
#[rustfmt::skip]
mod streaming;
mod pages;
mod stub;

/// What an example's enclosing function returns, so its `?` compiles.
type Fallible<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
