//! The flags that override one adapter's options.

use config::Config;
use kernel::{AdapterConfig, SinkName};
use sink_stdout::StdoutConfig;
use source_postgres::PostgresConfig;
use stream_channel::ChannelConfig;

/// Flags and `FLUSSO_*` variables that override one adapter's options: laid
/// over the file's entries before validation, so flag > env > file.
#[derive(Debug, Default, Clone)]
pub(crate) struct Overrides {
    /// `--slot` → `[source] slot` (Postgres).
    pub(crate) slot: Option<String>,
    /// `--publication` → `[source] publication` (Postgres).
    pub(crate) publication: Option<String>,
    /// `--manage-publication` → `[source] manage_publication` (Postgres).
    pub(crate) manage_publication: Option<bool>,
    /// `--manage-replica-identity` → `[source] manage_replica_identity` (Postgres).
    pub(crate) manage_replica_identity: Option<bool>,
    /// `--pretty` → `pretty = true` on every stdout sink (and the default one).
    pub(crate) pretty: bool,
    /// `--queue-capacity` → `[stream] capacity` (channel).
    pub(crate) queue_capacity: Option<usize>,
}

/// Apply [`Overrides`] to `config`. A deployment with no sink gets the default
/// stdout sink here, named `stdout`, so every run has at least one sink entry.
pub(crate) fn apply_overrides(config: &mut Config, overrides: &Overrides) {
    if config.source.kind == PostgresConfig::KIND {
        if let Some(slot) = &overrides.slot {
            config.source.options.insert("slot", slot.clone());
        }
        if let Some(publication) = &overrides.publication {
            config
                .source
                .options
                .insert("publication", publication.clone());
        }
        if let Some(manage) = overrides.manage_publication {
            config.source.options.insert("manage_publication", manage);
        }
        if let Some(manage) = overrides.manage_replica_identity {
            config
                .source
                .options
                .insert("manage_replica_identity", manage);
        }
    }
    if config.stream.kind == ChannelConfig::KIND
        && let Some(capacity) = overrides.queue_capacity
    {
        config.stream.options.insert("capacity", capacity);
    }
    if config.sinks.is_empty()
        && let Ok(name) = SinkName::try_new(StdoutConfig::KIND)
    {
        config
            .sinks
            .insert(name, config::SinkEntry::new(StdoutConfig::KIND));
    }
    if overrides.pretty {
        for entry in config.sinks.values_mut() {
            if entry.kind == StdoutConfig::KIND {
                entry.options.insert("pretty", true);
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use adapters::{SinkConfig, sink_config, source_config, stream_config};

    use super::*;

    fn config(toml: &str) -> Config {
        use config::ParseFrom;
        Config::from(config::toml::ConfigToml::try_parse(toml).unwrap())
    }

    #[test]
    fn overrides_land_on_their_adapter_and_default_the_sink() {
        let mut cfg = config("[source]\ntype = \"postgres\"\n");
        apply_overrides(
            &mut cfg,
            &Overrides {
                slot: Some("search".into()),
                publication: None,
                manage_publication: Some(false),
                manage_replica_identity: Some(false),
                pretty: true,
                queue_capacity: Some(64),
            },
        );
        let postgres = source_config(&cfg).unwrap();
        assert_eq!(postgres.slot, "search");
        assert_eq!(postgres.publication, "flusso");
        assert!(!postgres.manage_publication);
        assert!(!postgres.manage_replica_identity);
        assert_eq!(stream_config(&cfg).unwrap().capacity, Some(64));
        let (name, entry) = cfg.sinks.iter().next().unwrap();
        assert_eq!(name.as_ref(), "stdout");
        match sink_config(name, entry).unwrap() {
            SinkConfig::Stdout(stdout) => assert!(stdout.pretty),
            other => panic!("expected the default stdout sink, got {other:?}"),
        }
    }
}
