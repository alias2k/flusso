# flusso-schema-check

What the tests of flusso's two editor schemas share. Not published: a
dev-dependency of the crates that own a schema.

The schemas are `libs/1-config/config.schema.json` (generated, for
`flusso.toml`; tested in `apps/cli`, where the adapter registry lives) and
`libs/1-config/index.schema.yml` (hand-written, for `*.schema.yml`; tested in
`libs/1-config`). Both test suites ask the same four questions:

| Question | Module |
| --- | --- |
| Is the schema valid draft-07, with every `$ref`, `default` and example in order? | `schema` |
| Which documents does the repository hold, and does each one meant to load do so? | `corpus` |
| What does every accepted document look like with one thing wrong, every way the schema suggests? | `mutate` |
| Does the schema's verdict match flusso's? | `compare` |

Each suite supplies flusso's verdict: this crate names no loader and no
adapter.

The guarantees and the tests that hold them are listed in
`docs/src/contribute/testing.md` ("The editor schemas").
