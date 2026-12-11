# flusso-adapters

The registry of [flusso](https://github.com/alias2k/flusso)'s adapters: the one crate that maps each port entry's `type` to the adapter that reads its options.

The CLI and the designer both start from it, so a `flusso.toml` one of them accepts, the other accepts too.

| Function | What it does |
| --- | --- |
| [`validate`], [`validate_draft`] | Reads every entry's options as its adapter's config, connecting to nothing: an unknown `type`, a misspelled option or a wrong value is an error naming the entry. |
| [`source_config`], [`stream_config`], [`sink_config`], [`index_sink_config`] | One entry as its adapter's typed config. |
| [`descriptions`], [`description`] | What each adapter declares about its options: the editor schema, the Reference tables and the designer's forms are rendered from these. |

```rust
use config::ParseFrom;
use config::toml::ConfigToml;

let draft = ConfigToml::try_parse("[source]\ntype = \"mysql\"\n")?;
let error = adapters::validate_draft(&draft).unwrap_err();

assert!(error.to_string().contains("unknown source type \"mysql\""));
# Ok::<(), Box<dyn std::error::Error>>(())
```

It builds no adapter: the CLI does, from these configs. Adding an adapter is its crate plus one arm in each `match` here.
