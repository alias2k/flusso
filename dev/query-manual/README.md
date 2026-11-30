# flusso-query-manual

The query manual's Rust examples, compiled. Not published.

Every Rust block in [`docs/src/query/`](../../docs/src/query/) is an mdBook include of an anchor in
`tests/manual/<page>.rs`. Those files compile against this crate's own `flusso.toml`, the manual's
example store, so an example that stops compiling fails the build instead of reaching a reader.
`tests/manual/pages.rs` guards the pages: a Rust block that is not such an include fails it, unless
its allow-list names the block with a reason.

```sh
cargo nextest run -p flusso-query-manual
```

How to add or change an example: [Writing docs](../../docs/src/contribute/writing-docs.md#rust-examples-in-the-query-manual).
