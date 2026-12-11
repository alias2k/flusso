#![doc = include_str!("../README.md")]

use std::sync::LazyLock;

use anyhow::{Context, anyhow};
use config::Config;
use kernel::{AdapterConfig, AdapterDescription, IndexName, Options, Port, PortEntry, SinkName};
use sink_opensearch::{OpensearchConfig, OpensearchIndexConfig};
use sink_stdout::StdoutConfig;
use source_postgres::PostgresConfig;
use stream_channel::ChannelConfig;

/// The registered adapters' descriptions, in port order then by kind.
pub fn descriptions() -> &'static [AdapterDescription] {
    static ALL: LazyLock<Vec<AdapterDescription>> = LazyLock::new(|| {
        vec![
            PostgresConfig::description(),
            ChannelConfig::description(),
            OpensearchConfig::description(),
            StdoutConfig::description(),
        ]
    });
    &ALL
}

/// The description of one registered adapter, if `kind` is known for `port`.
pub fn description(port: Port, kind: &str) -> Option<&'static AdapterDescription> {
    descriptions()
        .iter()
        .find(|d| d.port == port && d.kind == kind)
}

/// The kinds registered for `port`, for error messages.
fn known_kinds(port: Port) -> String {
    descriptions()
        .iter()
        .filter(|d| d.port == port)
        .map(|d| d.kind.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Instantiate every port entry's adapter config, and every index's per-sink
/// config, without connecting.
///
/// # Errors
///
/// The first entry that isn't its adapter's config, naming its table.
pub fn validate(config: &Config) -> anyhow::Result<()> {
    validate_ports(config)?;
    for (index, entry) in &config.indexes {
        for (sink, options) in &entry.sinks {
            index_sink_config(config, index, sink, options)?;
        }
    }
    Ok(())
}

/// [`validate`] over a parsed but unloaded `flusso.toml`: the per-index sink
/// options come from its `[[index]]` entries, with no schema file read.
///
/// # Errors
///
/// As [`validate`].
pub fn validate_draft(draft: &config::toml::ConfigToml) -> anyhow::Result<()> {
    let config = Config::from(draft.clone());
    validate_ports(&config)?;
    for entry in &draft.index {
        for (sink, options) in &entry.sinks {
            index_sink_config(&config, &entry.name, sink, options)?;
        }
    }
    Ok(())
}

fn validate_ports(config: &Config) -> anyhow::Result<()> {
    source_config(config)?;
    stream_config(config)?;
    for (name, entry) in &config.sinks {
        sink_config(name, entry)?;
    }
    Ok(())
}

/// One index's options for one sink, as that sink's adapter reads them.
///
/// Exhaustive on purpose: `flusso` matches every variant to build the adapter,
/// so a new one doesn't compile until it decides.
#[derive(Debug, Clone)]
pub enum IndexSinkConfig {
    /// An `opensearch` sink's options for the index.
    Opensearch(OpensearchIndexConfig),
}

/// The `[index.sinks.<sink>]` table of `index` as its sink's per-index config.
///
/// # Errors
///
/// When no sink is named `sink`, its adapter takes no per-index options, or
/// `options` aren't that adapter's.
pub fn index_sink_config(
    config: &Config,
    index: &IndexName,
    sink: &SinkName,
    options: &Options,
) -> anyhow::Result<IndexSinkConfig> {
    let table = format!("[[index]] \"{index}\": [index.sinks.{sink}]");
    let Some(entry) = config.sinks.get(sink) else {
        let declared = config
            .sinks
            .keys()
            .map(|name| name.as_ref())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(anyhow!(
            "{table}: no sink is named \"{sink}\"; declared sinks: {declared}"
        ));
    };
    match entry.kind.as_str() {
        OpensearchConfig::KIND => options
            .clone()
            .deserialize_into()
            .map(IndexSinkConfig::Opensearch)
            .with_context(|| format!("{table} (type = \"{}\")", entry.kind)),
        other => Err(anyhow!(
            "{table}: the {other} sink takes no per-index options"
        )),
    }
}

/// The source entry as its adapter's typed config.
///
/// # Errors
///
/// When no adapter of that port has the entry's `type`, or its options aren't
/// that adapter's.
pub fn source_config(config: &Config) -> anyhow::Result<PostgresConfig> {
    let entry = &config.source;
    match entry.kind.as_str() {
        PostgresConfig::KIND => PostgresConfig::from_options(entry.options.clone())
            .with_context(|| format!("[source] (type = \"{}\")", entry.kind)),
        other => Err(unknown_kind(Port::Source, other, "[source]")),
    }
}

/// The stream entry as its adapter's typed config.
///
/// # Errors
///
/// When no adapter of that port has the entry's `type`, or its options aren't
/// that adapter's.
pub fn stream_config(config: &Config) -> anyhow::Result<ChannelConfig> {
    let entry = &config.stream;
    match entry.kind.as_str() {
        ChannelConfig::KIND => ChannelConfig::from_options(entry.options.clone())
            .with_context(|| format!("[stream] (type = \"{}\")", entry.kind)),
        other => Err(unknown_kind(Port::Stream, other, "[stream]")),
    }
}

/// One sink entry as its adapter's typed config.
///
/// Exhaustive on purpose: `flusso` matches every variant to build the adapter,
/// so a new one doesn't compile until it decides.
#[derive(Debug, Clone)]
pub enum SinkConfig {
    /// An `opensearch` sink.
    Opensearch(Box<OpensearchConfig>),
    /// A `stdout` sink.
    Stdout(StdoutConfig),
}

/// The sink entry `name` as its adapter's typed config.
///
/// # Errors
///
/// When no adapter of that port has the entry's `type`, or its options aren't
/// that adapter's.
pub fn sink_config(name: &SinkName, entry: &PortEntry) -> anyhow::Result<SinkConfig> {
    let table = format!("[sinks.{name}]");
    match entry.kind.as_str() {
        OpensearchConfig::KIND => OpensearchConfig::from_options(entry.options.clone())
            .map(|config| SinkConfig::Opensearch(Box::new(config)))
            .with_context(|| format!("{table} (type = \"{}\")", entry.kind)),
        StdoutConfig::KIND => StdoutConfig::from_options(entry.options.clone())
            .map(SinkConfig::Stdout)
            .with_context(|| format!("{table} (type = \"{}\")", entry.kind)),
        other => Err(unknown_kind(Port::Sink, other, &table)),
    }
}

fn unknown_kind(port: Port, kind: &str, table: &str) -> anyhow::Error {
    anyhow!(
        "{table}: unknown {port} type \"{kind}\"; known types: {}",
        known_kinds(port)
    )
}

#[cfg(test)]
mod tests;
