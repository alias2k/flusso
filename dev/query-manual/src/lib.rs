//! The query manual's Rust examples, compiled.
//!
//! Every Rust block in `docs/src/query/*.md` is included by mdBook anchor from
//! `tests/manual/<page>.rs`, which compiles against this crate's own
//! `flusso.toml`: the manual's example store. The test binary also guards the
//! pages: a Rust block that is not such an include fails it, unless the
//! allow-list in `tests/manual/pages.rs` names it with its reason.
//!
//! ```text
//! cargo nextest run -p flusso-query-manual
//! ```

// The dev-deps exist for the examples; the (empty) lib's own `--test` build
// links them and would flag every one as unused.
#![cfg_attr(test, allow(unused_crate_dependencies))]
