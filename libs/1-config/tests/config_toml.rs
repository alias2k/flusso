#![allow(
    unused_crate_dependencies,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing
)]

//! Parsing and conversion of `flusso.toml`: the port entries pass through as
//! `type` + uninterpreted options, the globals convert, and the strict parts
//! (unknown top-level keys, a missing `type`) are rejected here. What the
//! options *mean* is each adapter's business and is tested in its crate.

use config::toml::{ConfigToml, ParseError};
use config::{Config, DEFAULT_STREAM_KIND, ParseFrom};
use kernel::{OptionValue, PortEntry, SinkName};

fn parse(toml: &str) -> Result<ConfigToml, ParseError> {
    ConfigToml::try_parse(toml)
}

fn convert(toml: &str) -> Config {
    Config::from(parse(toml).expect("valid toml"))
}

fn sink(name: &str) -> SinkName {
    SinkName::try_new(name).unwrap()
}

#[test]
fn parse_fixture() {
    let raw = include_str!("config.toml");
    let config = parse(raw).unwrap();
    assert_eq!(config.source.kind, "postgres");
    assert_eq!(config.sinks.len(), 2);
    assert_eq!(config.index.len(), 1);
}

#[test]
fn source_entry_keeps_its_options_uninterpreted() {
    let config = convert(
        r#"
        [source]
        type = "postgres"
        connection_url = { env = "PG_URL" }
        ssl_mode = "verify-full"
        anything_the_adapter_understands = 42
        "#,
    );
    assert_eq!(config.source.kind, "postgres");
    let env = config
        .source
        .options
        .get("connection_url")
        .and_then(OptionValue::as_map)
        .unwrap();
    assert_eq!(env.get("env").and_then(OptionValue::as_str), Some("PG_URL"));
    assert_eq!(
        config
            .source
            .options
            .get("ssl_mode")
            .and_then(OptionValue::as_str),
        Some("verify-full")
    );
    assert_eq!(
        config
            .source
            .options
            .get("anything_the_adapter_understands")
            .and_then(OptionValue::as_i64),
        Some(42)
    );
}

#[test]
fn source_without_type_is_rejected() {
    let error = parse(
        r#"
        [source]
        connection_url = "postgres://u@h/d"
        "#,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("type"), "{error}");
}

#[test]
fn missing_source_is_rejected() {
    let error = parse(
        r#"
        [sinks.primary]
        type = "stdout"
        "#,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("source"), "{error}");
}

#[test]
fn stream_defaults_to_the_channel_with_no_options() {
    let config = convert("[source]\ntype = \"postgres\"\n");
    assert_eq!(config.stream, PortEntry::new(DEFAULT_STREAM_KIND));
}

#[test]
fn stream_entry_is_carried() {
    let config = convert(
        r#"
        [source]
        type = "postgres"

        [stream]
        type = "channel"
        capacity = 256
        "#,
    );
    assert_eq!(config.stream.kind, "channel");
    assert_eq!(
        config
            .stream
            .options
            .get("capacity")
            .and_then(OptionValue::as_i64),
        Some(256)
    );
}

#[test]
fn sinks_are_named_entries() {
    let config = convert(
        r#"
        [source]
        type = "postgres"

        [sinks.primary]
        type = "opensearch"
        url = "https://search.internal:9200"
        password = { env = "OS_PW" }

        [sinks.audit]
        type = "stdout"
        pretty = true
        "#,
    );
    assert_eq!(config.sinks.len(), 2);
    let primary = &config.sinks[&sink("primary")];
    assert_eq!(primary.kind, "opensearch");
    assert_eq!(
        primary.options.get("url").and_then(OptionValue::as_str),
        Some("https://search.internal:9200")
    );
    let audit = &config.sinks[&sink("audit")];
    assert_eq!(audit.kind, "stdout");
    assert_eq!(
        audit.options.get("pretty").and_then(OptionValue::as_bool),
        Some(true)
    );
}

#[test]
fn sink_without_type_is_rejected() {
    let error = parse(
        r#"
        [source]
        type = "postgres"

        [sinks.primary]
        url = "https://search.internal:9200"
        "#,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("type"), "{error}");
}

#[test]
fn empty_sinks_is_ok() {
    let config = convert("[source]\ntype = \"postgres\"\n");
    assert!(config.sinks.is_empty());
}

#[test]
fn unknown_top_level_key_is_rejected() {
    let error = parse(
        r#"
        [source]
        type = "postgres"

        [sinkz.primary]
        type = "stdout"
        "#,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("sinkz"), "{error}");
}

#[test]
fn server_addresses_convert() {
    let config = convert(
        r#"
        [source]
        type = "postgres"

        [server]
        public_address = "0.0.0.0:9464"
        private_address = "127.0.0.1:9465"
        "#,
    );
    assert_eq!(
        config.server.public_address.map(|a| a.to_string()),
        Some("0.0.0.0:9464".to_owned())
    );
    assert_eq!(
        config.server.private_address.map(|a| a.to_string()),
        Some("127.0.0.1:9465".to_owned())
    );
}

#[test]
fn server_section_is_optional_and_strict() {
    let config = convert("[source]\ntype = \"postgres\"\n");
    assert!(config.server.public_address.is_none());
    let error = parse(
        r#"
        [source]
        type = "postgres"

        [server]
        public_adress = "0.0.0.0:9464"
        "#,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("public_adress"), "{error}");
    let error = parse(
        r#"
        [source]
        type = "postgres"

        [server]
        public_address = "not-an-address"
        "#,
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("address") || error.contains("socket"),
        "{error}"
    );
}

#[test]
fn concurrency_section_converts_and_is_optional_and_strict() {
    let config = convert("[source]\ntype = \"postgres\"\n");
    assert_eq!(
        config.concurrency.writes, None,
        "no [concurrency] means the defaults"
    );
    let config = convert(
        r#"
        [source]
        type = "postgres"

        [concurrency]
        writes = 8
        backfill_writes = 12
        backfill_write_mib = 6
        builds = 6
        max_built_mib = 256
        "#,
    );
    assert_eq!(config.concurrency.writes, std::num::NonZeroUsize::new(8));
    assert_eq!(
        config.concurrency.backfill_writes,
        Some(config::CountValue::from_file(12)),
        "kept as written, with where it was set: the daemon judges its range"
    );
    assert_eq!(
        convert("[source]\ntype = \"postgres\"\n\n[concurrency]\nwrites = 8\n")
            .concurrency
            .backfill_writes,
        None,
        "unset is automatic"
    );
    assert_eq!(
        config.concurrency.backfill_write_mib,
        Some(config::CountValue::from_file(6)),
        "kept as written, with where it was set: the daemon judges its cap"
    );
    assert_eq!(
        convert("[source]\ntype = \"postgres\"\n\n[concurrency]\nbackfill_write_mib = 0\n")
            .concurrency
            .backfill_write_mib,
        Some(config::CountValue::from_file(0)),
        "0 is a value: sized as a live write"
    );
    assert_eq!(config.concurrency.builds, std::num::NonZeroUsize::new(6));
    assert_eq!(
        config.concurrency.max_built_mib,
        std::num::NonZeroUsize::new(256)
    );
    for (table, refused) in [
        ("writes = 0", "writes"),
        ("builds = 0", "builds"),
        ("backfill_writes = -1", "backfill_writes"),
        ("backfill_writes = \"auto\"", "backfill_writes"),
        ("backfill_write_mib = -1", "backfill_write_mib"),
        ("backfill_write_mib = 1.5", "backfill_write_mib"),
        ("reads = 4", "reads"),
    ] {
        let error = parse(&format!(
            "[source]\ntype = \"postgres\"\n\n[concurrency]\n{table}\n"
        ))
        .unwrap_err()
        .to_string();
        assert!(error.contains(refused) || error.contains("zero"), "{error}");
    }
}

#[test]
fn batch_section_converts_and_is_optional_and_strict() {
    let config = convert("[source]\ntype = \"postgres\"\n");
    assert!(config.batch.is_empty(), "no [batch] means engine defaults");
    let config = convert(
        r#"
        [source]
        type = "postgres"

        [batch]
        max_changes = 64
        max_delay_ms = 10
        "#,
    );
    assert_eq!(config.batch.max_changes, std::num::NonZeroUsize::new(64));
    assert_eq!(config.batch.max_delay_ms, Some(10));
    let config = convert(
        r#"
        [source]
        type = "postgres"

        [batch]
        max_changes = 1
        "#,
    );
    assert_eq!(config.batch.max_changes, std::num::NonZeroUsize::new(1));
    assert_eq!(config.batch.max_delay_ms, None);
    let error = parse(
        r#"
        [source]
        type = "postgres"

        [batch]
        max_changes = 0
        "#,
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("max_changes") || error.contains("zero"),
        "{error}"
    );
    let error = parse(
        r#"
        [source]
        type = "postgres"

        [batch]
        max_delay = 10
        "#,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("max_delay"), "{error}");
}

#[test]
fn index_prefix_converts_and_defaults_to_empty() {
    assert_eq!(convert("[source]\ntype = \"postgres\"\n").prefix, "");
    assert_eq!(
        convert("prefix = \"staging_\"\n[source]\ntype = \"postgres\"\n").prefix,
        "staging_"
    );
}

#[test]
fn on_error_converts_and_defaults_to_stop() {
    assert_eq!(
        convert("[source]\ntype = \"postgres\"\n").on_error,
        kernel::FailurePolicy::Stop
    );
    assert_eq!(
        convert("on_error = \"skip\"\n[source]\ntype = \"postgres\"\n").on_error,
        kernel::FailurePolicy::Skip
    );
}

#[test]
fn parse_with_index_entries() {
    let config = parse(
        r#"
        [source]
        type = "postgres"

        [[index]]
        name = "users"
        schema = "users.schema.yml"
        enabled = true
        on_error = "skip"

        [[index]]
        name = "orders"
        schema = "orders.schema.yml"
        enabled = false
        "#,
    )
    .unwrap();
    assert_eq!(config.index.len(), 2);
    assert_eq!(config.index[0].name.as_ref(), "users");
    assert_eq!(config.index[0].on_error, Some(kernel::FailurePolicy::Skip));
    assert!(!config.index[1].enabled);
}

#[test]
fn port_entries_serialize_as_written() {
    let config = parse(
        r#"
        [source]
        type = "postgres"
        connection_url = "postgres://u@h/d"

        [sinks.primary]
        type = "opensearch"
        url = "https://search.internal:9200"
        batch_size = 500
        "#,
    )
    .unwrap();
    let text = toml::to_string(&config).unwrap();
    assert!(
        text.contains("[source]\ntype = \"postgres\"\nconnection_url = \"postgres://u@h/d\""),
        "{text}"
    );
    assert!(text.contains("[sinks.primary]\ntype = \"opensearch\"\nbatch_size = 500\nurl = \"https://search.internal:9200\""), "{text}");
    let again = parse(&text).unwrap();
    assert_eq!(again.source, config.source);
    assert_eq!(again.sinks, config.sinks);
}

#[test]
fn index_sink_options_are_keyed_by_sink_name_and_left_uninterpreted() {
    let config = parse(
        r#"
        [source]
        type = "postgres"

        [[index]]
        name = "orders"
        schema = "orders.schema.yml"
        enabled = true

        [index.sinks.primary]
        index_settings = { "mapping.total_fields.limit" = 5000 }
        anything = "the adapter decides"
        "#,
    )
    .unwrap();
    let entry = &config.index[0];
    let options = &entry.sinks[&sink("primary")];
    let settings = options.get("index_settings").unwrap().as_map().unwrap();
    assert_eq!(settings["mapping.total_fields.limit"].as_i64(), Some(5000));
    assert_eq!(
        options.get("anything").unwrap().as_str(),
        Some("the adapter decides")
    );
}

#[test]
fn an_index_without_sink_options_serializes_without_the_table() {
    let config = parse(
        r#"
        [source]
        type = "postgres"

        [[index]]
        name = "orders"
        schema = "orders.schema.yml"
        enabled = true
        "#,
    )
    .unwrap();
    assert!(config.index[0].sinks.is_empty());
    let written = toml::to_string(&config).unwrap();
    let index = written.split("[[index]]").nth(1).unwrap();
    assert!(!index.contains("sinks"), "{written}");
}

#[test]
fn writes_past_the_cap_are_refused_naming_it() {
    let error = parse("[source]\ntype = \"postgres\"\n\n[concurrency]\nwrites = 65\n")
        .unwrap_err()
        .to_string();
    assert!(error.contains("64"), "{error}");
    let config = convert("[source]\ntype = \"postgres\"\n\n[concurrency]\nwrites = 64\n");
    assert_eq!(config.concurrency.writes, std::num::NonZeroUsize::new(64));
}

#[test]
fn builds_past_the_cap_are_refused_naming_it() {
    let error = parse("[source]\ntype = \"postgres\"\n\n[concurrency]\nbuilds = 33\n")
        .unwrap_err()
        .to_string();
    assert!(error.contains("32"), "{error}");
    let config = convert("[source]\ntype = \"postgres\"\n\n[concurrency]\nbuilds = 32\n");
    assert_eq!(config.concurrency.builds, std::num::NonZeroUsize::new(32));
}

#[test]
fn max_built_mib_outside_its_bounds_is_refused_naming_them() {
    for refused in ["15", "1048577"] {
        let error = parse(&format!(
            "[source]\ntype = \"postgres\"\n\n[concurrency]\nmax_built_mib = {refused}\n"
        ))
        .unwrap_err()
        .to_string();
        assert!(error.contains("16..=1048576"), "{error}");
    }
    let config = convert("[source]\ntype = \"postgres\"\n\n[concurrency]\nmax_built_mib = 16\n");
    assert_eq!(
        config.concurrency.max_built_mib,
        std::num::NonZeroUsize::new(16)
    );
    assert_eq!(
        config::parse_max_built_mib("512"),
        Ok(std::num::NonZeroUsize::new(512).unwrap())
    );
    assert!(config::parse_max_built_mib("8").unwrap_err().contains("16"));
    assert!(config::parse_max_built_mib("0").is_err());
}

#[test]
fn the_builds_flag_takes_the_same_cap() {
    assert_eq!(
        config::parse_builds("4"),
        Ok(std::num::NonZeroUsize::new(4).unwrap())
    );
    assert!(config::parse_builds("33").unwrap_err().contains("32"));
    assert!(config::parse_builds("0").is_err());
}

#[test]
fn the_writes_flag_takes_the_same_cap() {
    assert_eq!(
        config::parse_writes("4"),
        Ok(std::num::NonZeroUsize::new(4).unwrap())
    );
    assert!(config::parse_writes("65").unwrap_err().contains("64"));
    assert!(config::parse_writes("0").is_err());
}

#[test]
fn backoff_section_converts_and_is_optional() {
    let config = convert("[source]\ntype = \"postgres\"\n");
    assert_eq!(
        (config.backoff.initial_ms, config.backoff.max_ms),
        (None, None),
        "no [backoff] means the defaults"
    );
    let config = convert(
        r#"
        [source]
        type = "postgres"

        [backoff]
        initial_ms = 200
        max_ms = 800
        "#,
    );
    let from_file = |ms| std::num::NonZeroU64::new(ms).map(config::BackoffValue::from_file);
    assert_eq!(config.backoff.initial_ms, from_file(200));
    assert_eq!(config.backoff.max_ms, from_file(800));
    let constant =
        convert("[source]\ntype = \"postgres\"\n\n[backoff]\ninitial_ms = 500\nmax_ms = 500\n");
    assert_eq!(constant.backoff.max_ms, from_file(500));
    let inverted =
        convert("[source]\ntype = \"postgres\"\n\n[backoff]\ninitial_ms = 2000\nmax_ms = 1000\n");
    assert_eq!(
        inverted.backoff.max_ms,
        from_file(1000),
        "the pair is judged by the daemon's resolver, which says where each value came from"
    );
}

#[test]
fn backoff_refusals_name_the_key() {
    for (table, says) in [
        ("initial_ms = 0", "initial_ms"),
        ("max_ms = 0", "max_ms"),
        ("multiplier = 2", "multiplier"),
    ] {
        let error = parse(&format!(
            "[source]\ntype = \"postgres\"\n\n[backoff]\n{table}\n"
        ))
        .unwrap_err()
        .to_string();
        assert!(error.contains(says), "{table}: {error}");
    }
    assert_eq!(
        config::parse_backoff_ms("250"),
        Ok(std::num::NonZeroU64::new(250).unwrap())
    );
    for refused in ["0", "-1", "soon"] {
        assert!(
            config::parse_backoff_ms(refused)
                .unwrap_err()
                .contains("at least 1"),
            "{refused}"
        );
    }
}

#[test]
fn backoff_is_never_written_back() {
    let config =
        convert("[source]\ntype = \"postgres\"\n\n[backoff]\ninitial_ms = 200\nmax_ms = 800\n");
    let written = serde_json::to_string(&config).unwrap();
    assert!(!written.contains("backoff"), "{written}");
}
