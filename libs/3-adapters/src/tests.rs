#![allow(clippy::unwrap_used)]

use super::*;

fn config(toml: &str) -> Config {
    use config::ParseFrom;
    Config::from(config::toml::ConfigToml::try_parse(toml).unwrap())
}

#[test]
fn validate_accepts_every_registered_kind_with_defaults() {
    let cfg = config(
        r#"
        [source]
        type = "postgres"

        [stream]
        type = "channel"

        [sinks.primary]
        type = "opensearch"
        url = "https://search:9200"

        [sinks.audit]
        type = "stdout"
        "#,
    );
    validate(&cfg).unwrap();
    assert_eq!(source_config(&cfg).unwrap().slot, "flusso");
    assert_eq!(stream_config(&cfg).unwrap().capacity, None);
}

#[test]
fn validate_names_the_entry_and_the_bad_option() {
    let cfg = config(
        r#"
        [source]
        type = "postgres"

        [sinks.primary]
        type = "opensearch"
        url = "https://search:9200"
        batch_sizee = 5
        "#,
    );
    let error = format!("{:#}", validate(&cfg).unwrap_err());
    assert!(error.contains("[sinks.primary]"), "{error}");
    assert!(error.contains("unknown field `batch_sizee`"), "{error}");
}

const INDEXED: &str = r#"
    [source]
    type = "postgres"

    [sinks.primary]
    type = "opensearch"
    url = "https://search:9200"

    [sinks.audit]
    type = "stdout"
"#;

fn with_index_sinks(sinks: &str) -> Config {
    use config::ParseFrom;
    let raw = format!(
        "{INDEXED}\n[[index]]\nname = \"orders\"\nschema = \"orders.schema.yml\"\nenabled = true\n{sinks}"
    );
    let mut parsed = config::toml::ConfigToml::try_parse(&raw).unwrap();
    let entry = parsed.index.remove(0);
    let mut cfg = Config::from(parsed);
    cfg.indexes.insert(
        entry.name,
        config::Index {
            enabled: true,
            schema: serde_json::from_value(serde_json::json!({
                "version": 1, "table": "orders", "db_schema": "public", "fields": []
            }))
            .unwrap(),
            on_error: None,
            sinks: entry.sinks,
        },
    );
    cfg
}

#[test]
fn validate_accepts_index_settings_for_an_opensearch_sink() {
    let cfg = with_index_sinks(
        "[index.sinks.primary]\nindex_settings = { \"mapping.total_fields.limit\" = 5000 }",
    );
    validate(&cfg).unwrap();
}

#[test]
fn validate_rejects_per_index_options_for_an_undeclared_sink() {
    let cfg = with_index_sinks("[index.sinks.primry]\nindex_settings = { x = 1 }");
    let error = format!("{:#}", validate(&cfg).unwrap_err());
    assert!(error.contains("[index.sinks.primry]"), "{error}");
    assert!(error.contains("no sink is named \"primry\""), "{error}");
    assert!(error.contains("audit, primary"), "{error}");
}

#[test]
fn validate_rejects_per_index_options_for_a_sink_that_takes_none() {
    let cfg = with_index_sinks("[index.sinks.audit]\npretty = true");
    let error = format!("{:#}", validate(&cfg).unwrap_err());
    assert!(
        error.contains("stdout sink takes no per-index options"),
        "{error}"
    );
}

#[test]
fn validate_rejects_an_unknown_per_index_option_and_an_owned_setting() {
    let cfg = with_index_sinks("[index.sinks.primary]\nindex_setings = { x = 1 }");
    let error = format!("{:#}", validate(&cfg).unwrap_err());
    assert!(error.contains("[[index]] \"orders\""), "{error}");
    assert!(error.contains("unknown field `index_setings`"), "{error}");
    let cfg =
        with_index_sinks("[index.sinks.primary]\nindex_settings = { refresh_interval = \"1s\" }");
    let error = format!("{:#}", validate(&cfg).unwrap_err());
    assert!(error.contains("owned by flusso"), "{error}");
}

#[test]
fn validate_rejects_an_owned_sink_wide_setting() {
    let cfg = config(
        r#"
        [source]
        type = "postgres"

        [sinks.primary]
        type = "opensearch"
        url = "https://search:9200"
        index_settings = { "analysis.analyzer.x.type" = "standard" }
        "#,
    );
    let error = format!("{:#}", validate(&cfg).unwrap_err());
    assert!(error.contains("[sinks.primary]"), "{error}");
    assert!(error.contains("index.analysis"), "{error}");
}

#[test]
fn validate_rejects_an_unknown_kind_and_lists_the_known_ones() {
    let cfg = config(
        r#"
        [source]
        type = "postgres"

        [sinks.bus]
        type = "kafka"
        "#,
    );
    let error = format!("{:#}", validate(&cfg).unwrap_err());
    assert!(error.contains("unknown sink type \"kafka\""), "{error}");
    assert!(error.contains("opensearch, stdout"), "{error}");
    let cfg = config("[source]\ntype = \"mysql\"\n");
    let error = format!("{:#}", validate(&cfg).unwrap_err());
    assert!(error.contains("unknown source type \"mysql\""), "{error}");
    assert!(error.contains("postgres"), "{error}");
}

#[test]
fn descriptions_cover_every_port() {
    let ports: Vec<Port> = descriptions().iter().map(|d| d.port).collect();
    assert!(ports.contains(&Port::Source));
    assert!(ports.contains(&Port::Stream));
    assert!(ports.contains(&Port::Sink));
    assert!(description(Port::Sink, "opensearch").is_some());
    assert!(description(Port::Sink, "postgres").is_none());
}
