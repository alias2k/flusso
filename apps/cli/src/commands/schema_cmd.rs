//! `flusso schema` — the editor-assist schemas and the Reference option tables,
//! rendered from the registered adapters' descriptions.
//!
//! - `schema config` prints the complete JSON Schema for `flusso.toml`: the
//!   base derived from the config entities, with each port entry replaced by
//!   one alternative per registered adapter (its `type` constant plus its own
//!   option schema). The committed copy lives in the config crate
//!   (`libs/1-config/config.schema.json`) and a test here fails when it drifts;
//!   `just schema-gen` refreshes it.
//! - `schema index` prints the hand-curated `*.schema.yml` schema as embedded.
//! - `schema docs [--out DIR]` renders one Markdown option table per adapter,
//!   which the Reference pages `{{#include}}`; the same drift test guards them.

use std::io::Write;
use std::path::PathBuf;

use anyhow::Context;
use clap::{Args, ValueEnum};
use kernel::common::SinkName;
use kernel::{AdapterDescription, Port};
use schemars::JsonSchema;
use serde_json::{Map, Value, json};

use crate::adapters;

#[derive(Debug, Args)]
pub(crate) struct SchemaArgs {
    /// Which artifact to print: the `flusso.toml` schema, the `*.schema.yml`
    /// schema, or the adapters' Reference option tables.
    #[arg(value_enum, env = "FLUSSO_SCHEMA")]
    which: SchemaKind,

    /// For `docs`: write one `<port>-<kind>.md` per adapter into this directory
    /// instead of printing them all to stdout.
    #[arg(long, env = "FLUSSO_SCHEMA_OUT")]
    out: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum SchemaKind {
    Config,
    Index,
    Docs,
}

pub(crate) fn execute(args: SchemaArgs) -> anyhow::Result<()> {
    let mut out = std::io::stdout().lock();
    match args.which {
        SchemaKind::Config => writeln!(out, "{}", config_schema_json()?)?,
        SchemaKind::Index => writeln!(out, "{}", config::INDEX_SCHEMA.trim_end())?,
        SchemaKind::Docs => match args.out {
            Some(dir) => {
                std::fs::create_dir_all(&dir)
                    .with_context(|| format!("creating {}", dir.display()))?;
                for (file, table) in adapter_docs() {
                    let path = dir.join(&file);
                    std::fs::write(&path, table)
                        .with_context(|| format!("writing {}", path.display()))?;
                }
            }
            None => {
                for (file, table) in adapter_docs() {
                    writeln!(out, "<!-- {file} -->\n{table}")?;
                }
            }
        },
    }
    Ok(())
}

/// The complete `flusso.toml` schema, pretty-printed with a trailing newline:
/// the bytes committed at `libs/1-config/config.schema.json`.
pub(crate) fn config_schema_json() -> anyhow::Result<String> {
    let schema = assemble_config_schema();
    Ok(serde_json::to_string_pretty(&schema)?)
}

/// The base schema of the config entities with every port entry replaced by
/// the registered adapters' alternatives.
pub(crate) fn assemble_config_schema() -> Value {
    let mut generator = schemars::generate::SchemaSettings::draft07().into_generator();
    let sink_name = <SinkName as JsonSchema>::json_schema(&mut generator).to_value();
    let mut root = generator
        .into_root_schema_for::<config::toml::ConfigToml>()
        .to_value();
    let mut definitions = root
        .get("definitions")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    definitions.remove("PortEntry");
    definitions.remove("Options");
    definitions.insert(SinkName::schema_name().into_owned(), sink_name);
    let universal_sink_keys = definitions
        .remove(config::SinkEntry::schema_name().as_ref())
        .map(|entry| universal_keys(&entry))
        .unwrap_or_default();

    let alternatives = |port: Port, definitions: &mut Map<String, Value>| -> Value {
        let refs: Vec<Value> = adapters::descriptions()
            .iter()
            .filter(|d| d.port == port)
            .map(|d| {
                let name = format!("{}_{}", d.port, d.kind);
                let entry = adapter_entry_schema(d, definitions);
                definitions.insert(name.clone(), entry);
                json!({ "$ref": format!("#/definitions/{name}") })
            })
            .collect();
        json!({ "oneOf": refs })
    };

    let source = alternatives(Port::Source, &mut definitions);
    let stream = alternatives(Port::Stream, &mut definitions);
    let sink = alternatives(Port::Sink, &mut definitions);
    for description in adapters::descriptions()
        .iter()
        .filter(|d| d.port == Port::Sink)
    {
        let name = format!("{}_{}", description.port, description.kind);
        if let Some(properties) = definitions
            .get_mut(&name)
            .and_then(|entry| entry.get_mut("properties"))
            .and_then(Value::as_object_mut)
        {
            properties.extend(universal_sink_keys.clone());
        }
    }
    let index_sink: Vec<Value> = adapters::descriptions()
        .iter()
        .filter_map(|d| {
            let schema = d.index_schema.as_ref()?;
            let name = index_options_name(d);
            let entry = index_options_schema(d, schema, &mut definitions);
            definitions.insert(name.clone(), entry);
            Some(json!({ "$ref": format!("#/definitions/{name}") }))
        })
        .collect();
    if let Some(sinks) = definitions
        .get_mut("IndexEntry")
        .and_then(|entry| entry.pointer_mut("/properties/sinks"))
        .and_then(Value::as_object_mut)
    {
        // A `patternProperties` match exempts a key from `additionalProperties`,
        // so the generic `Options` pattern would shadow the per-index schemas.
        sinks.remove("patternProperties");
        sinks.insert(
            "additionalProperties".to_owned(),
            json!({ "oneOf": index_sink }),
        );
        sinks.insert("propertyNames".to_owned(), sink_name_reference());
    }

    if let Some(properties) = root.get_mut("properties").and_then(Value::as_object_mut) {
        for (key, schema) in [("source", source), ("stream", stream)] {
            if let Some(slot) = properties.get_mut(key) {
                let description = slot.get("description").cloned();
                *slot = schema;
                if let (Some(description), Some(object)) = (description, slot.as_object_mut()) {
                    object.insert("description".to_owned(), description);
                }
            }
        }
        if let Some(sinks) = properties.get_mut("sinks").and_then(Value::as_object_mut) {
            // A `patternProperties` match exempts a key from
            // `additionalProperties`, so the generic entry would shadow the
            // adapters' alternatives.
            sinks.remove("patternProperties");
            sinks.insert("additionalProperties".to_owned(), sink);
            sinks.insert("propertyNames".to_owned(), sink_name_reference());
        }
    }
    if let Some(object) = root.as_object_mut() {
        object.insert("definitions".to_owned(), Value::Object(definitions));
    }
    state_integer_ranges(&mut root);
    root
}

/// The largest value of each unsigned integer `format` narrower than what a
/// TOML integer holds. The wider ones end past it, so they need no bound.
const INTEGER_FORMAT_MAXIMA: &[(&str, u64)] = &[
    ("uint8", u8::MAX as u64),
    ("uint16", u16::MAX as u64),
    ("uint32", u32::MAX as u64),
];

/// Gives every integer under `schema` the `maximum` of its `format`. A
/// validator skips a `format` it does not know, so a `uint32` option would
/// otherwise take a number the loader refuses.
fn state_integer_ranges(schema: &mut Value) {
    match schema {
        Value::Object(object) => {
            let maximum = object
                .get("format")
                .and_then(Value::as_str)
                .and_then(|format| {
                    INTEGER_FORMAT_MAXIMA
                        .iter()
                        .find(|(name, _)| *name == format)
                })
                .map(|(_, maximum)| *maximum);
            if let Some(maximum) = maximum {
                object.entry("maximum").or_insert_with(|| json!(maximum));
            }
            object.values_mut().for_each(state_integer_ranges);
        }
        Value::Array(items) => items.iter_mut().for_each(state_integer_ranges),
        _ => {}
    }
}

/// A reference to the sink-name definition the assembled schema carries.
fn sink_name_reference() -> Value {
    json!({ "$ref": format!("#/definitions/{}", SinkName::schema_name()) })
}

/// The keys of a `[sinks.<name>]` table every adapter's alternative takes:
/// the properties of the generic sink entry, without the `type` each
/// alternative fixes itself.
fn universal_keys(sink_entry: &Value) -> Map<String, Value> {
    let mut keys = sink_entry
        .get("properties")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    keys.remove("type");
    keys
}

/// One adapter's entry schema: its option schema with the `type` constant
/// added and required, and its own definitions hoisted into the root under
/// `<port>_<kind>_<Name>`. Definitions every adapter shares by identity
/// ([`SHARED_DEFINITIONS`]) keep their name, so the root has one of each.
fn adapter_entry_schema(
    description: &AdapterDescription,
    definitions: &mut Map<String, Value>,
) -> Value {
    let prefix = format!("{}_{}_", description.port, description.kind);
    let mut schema = hoist_definitions(&description.schema, &prefix, definitions);
    if let Some(object) = schema.as_object_mut() {
        object.remove("$schema");
        object.remove("title");
        object.insert("title".to_owned(), Value::String(description.kind.clone()));
        let properties = object
            .entry("properties")
            .or_insert_with(|| Value::Object(Map::new()));
        if let Some(properties) = properties.as_object_mut() {
            let mut typed = Map::new();
            typed.insert(
                "type".to_owned(),
                json!({ "type": "string", "const": description.kind, "description": format!("Selects the {} {} adapter.", description.kind, description.port) }),
            );
            typed.extend(properties.clone());
            *properties = typed;
        }
        let required = object
            .entry("required")
            .or_insert_with(|| Value::Array(Vec::new()));
        if let Some(required) = required.as_array_mut() {
            required.insert(0, Value::String("type".to_owned()));
        }
        object.insert("additionalProperties".to_owned(), Value::Bool(false));
    }
    schema
}

/// The definition name of one adapter's per-index options schema.
fn index_options_name(description: &AdapterDescription) -> String {
    format!("{}_{}_index", description.port, description.kind)
}

/// One adapter's per-index options schema (an `[index.sinks.<name>]` table),
/// its definitions hoisted under `<port>_<kind>_index_<Name>`.
fn index_options_schema(
    description: &AdapterDescription,
    schema: &kernel::AdapterSchema,
    definitions: &mut Map<String, Value>,
) -> Value {
    let prefix = format!("{}_", index_options_name(description));
    let mut schema = hoist_definitions(schema, &prefix, definitions);
    if let Some(object) = schema.as_object_mut() {
        object.remove("$schema");
        object.insert(
            "title".to_owned(),
            Value::String(format!("{} (per index)", description.kind)),
        );
        object.insert("additionalProperties".to_owned(), Value::Bool(false));
    }
    schema
}

/// `schema` as a value with its own definitions moved into the root under
/// `prefix`, except [`SHARED_DEFINITIONS`], which keep their name; every
/// `$ref` is rewritten to match.
fn hoist_definitions(
    schema: &kernel::AdapterSchema,
    prefix: &str,
    definitions: &mut Map<String, Value>,
) -> Value {
    let mut schema = schema.clone().to_value();
    let local: Map<String, Value> = schema
        .as_object_mut()
        .and_then(|o| o.remove("definitions"))
        .and_then(|d| d.as_object().cloned())
        .unwrap_or_default();
    for (name, mut definition) in local {
        let target = if SHARED_DEFINITIONS.contains(&name.as_str()) {
            name
        } else {
            format!("{prefix}{name}")
        };
        rewrite_refs(&mut definition, &renames_placeholder(prefix));
        definitions.insert(target, definition);
    }
    rewrite_refs(&mut schema, &renames_placeholder(prefix));
    schema
}

/// Definitions every adapter shares by identity, kept unprefixed so the
/// assembled schema has one of each.
const SHARED_DEFINITIONS: &[&str] = &["Secret"];

/// The `$ref` rewrite for one adapter: `#/definitions/X` → prefixed, except
/// shared definitions.
fn renames_placeholder(prefix: &str) -> impl Fn(&str) -> Option<String> + '_ {
    move |reference: &str| {
        let name = reference.strip_prefix("#/definitions/")?;
        if SHARED_DEFINITIONS.contains(&name) {
            return None;
        }
        Some(format!("#/definitions/{prefix}{name}"))
    }
}

fn rewrite_refs(value: &mut Value, rename: &dyn Fn(&str) -> Option<String>) {
    match value {
        Value::Object(object) => {
            if let Some(Value::String(reference)) = object.get_mut("$ref")
                && let Some(renamed) = rename(reference)
            {
                *reference = renamed;
            }
            for child in object.values_mut() {
                rewrite_refs(child, rename);
            }
        }
        Value::Array(items) => {
            for item in items {
                rewrite_refs(item, rename);
            }
        }
        _ => {}
    }
}

/// One Markdown option table per registered adapter, as `(file name, content)`:
/// the Reference pages include these, so an option's description has exactly
/// one home, its doc comment.
/// An adapter that takes per-index options gets a second table,
/// `<port>-<kind>-index.md`.
pub(crate) fn adapter_docs() -> Vec<(String, String)> {
    let mut docs = Vec::new();
    for d in adapters::descriptions() {
        docs.push((format!("{}-{}.md", d.port, d.kind), render_table(d)));
        if let Some(schema) = &d.index_schema {
            docs.push((
                format!("{}-{}-index.md", d.port, d.kind),
                render_index_table(d, schema),
            ));
        }
    }
    docs
}

fn render_table(description: &AdapterDescription) -> String {
    let entry = match description.port.singleton_entry() {
        Some(entry) => format!("`[{entry}]`"),
        None => "`[sinks.<name>]`".to_owned(),
    };
    let mut out = format!(
        "<!-- Generated by `flusso schema docs` from the {} adapter's config type; edit the doc comments there, then run `just schema-gen`. -->\n",
        description.kind
    );
    out.push_str("| Key | Type | Default | Meaning |\n| --- | --- | --- | --- |\n");
    out.push_str(&format!(
        "| `type` | `\"{}\"` | — | Required. Selects this adapter for {entry}. |\n",
        description.kind
    ));
    out.push_str(&render_rows(
        description.schema.as_value(),
        description,
        &description.secrets,
    ));
    out
}

fn render_index_table(description: &AdapterDescription, schema: &kernel::AdapterSchema) -> String {
    let mut out = format!(
        "<!-- Generated by `flusso schema docs` from the {} adapter's per-index config type; edit the doc comments there, then run `just schema-gen`. -->\n",
        description.kind
    );
    out.push_str("| Key | Type | Default | Meaning |\n| --- | --- | --- | --- |\n");
    out.push_str(&render_rows(schema.as_value(), description, &[]));
    out
}

/// One table row per property of `schema`; a key in `secrets` gets the
/// override-variable note of `description`'s adapter.
fn render_rows(schema: &Value, description: &AdapterDescription, secrets: &[String]) -> String {
    let definitions = schema.get("definitions").and_then(Value::as_object);
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut out = String::new();
    if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
        for (key, property) in properties {
            let ty = render_type(property, definitions);
            let default = match property.get("default") {
                Some(Value::String(s)) => format!("`\"{s}\"`"),
                Some(Value::Null) => "none".to_owned(),
                Some(other) => format!("`{other}`"),
                None if required.contains(&key.as_str()) => "—".to_owned(),
                None => "none".to_owned(),
            };
            let mut meaning = String::new();
            if required.contains(&key.as_str()) {
                meaning.push_str("Required. ");
            }
            meaning.push_str(&one_line(
                property
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            ));
            if secrets.iter().any(|s| s == key) {
                let var = kernel::override_var(
                    description.port.singleton_entry().unwrap_or("<NAME>"),
                    &description.kind,
                    key,
                );
                meaning.push_str(&format!(" `{var}` overrides or supplies it."));
            }
            out.push_str(&format!(
                "| `{key}` | {ty} | {default} | {} |\n",
                meaning.trim()
            ));
        }
    }
    out
}

/// A property's type in the Reference vocabulary (`string`, `bool`, enum
/// tokens, `string or { env }`, …).
fn render_type(property: &Value, definitions: Option<&Map<String, Value>>) -> String {
    // schemars wraps a `$ref` in a one-element `allOf` when the field carries
    // its own description; the type is the referenced one.
    if let Some([inner]) = property
        .get("allOf")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
    {
        return render_type(inner, definitions);
    }
    if let Some(reference) = property.get("$ref").and_then(Value::as_str) {
        let name = reference.rsplit('/').next().unwrap_or(reference);
        return match name {
            "Secret" => "string or `{ env }`".to_owned(),
            other => definitions
                .and_then(|d| d.get(other))
                .map(|d| render_type(d, definitions))
                .unwrap_or_else(|| format!("`{other}`")),
        };
    }
    if let Some(tokens) = property.get("enum").and_then(Value::as_array) {
        return tokens
            .iter()
            .filter_map(Value::as_str)
            .map(|t| format!("`{t}`"))
            .collect::<Vec<_>>()
            .join(" \\| ");
    }
    if let Some(alternatives) = property
        .get("anyOf")
        .or_else(|| property.get("oneOf"))
        .and_then(Value::as_array)
    {
        // schemars renders a unit-variant enum as one `const` alternative per
        // variant (so each keeps its doc comment); show them as tokens.
        let tokens: Vec<String> = alternatives
            .iter()
            .filter_map(|a| a.get("const").and_then(Value::as_str))
            .map(|t| format!("`{t}`"))
            .collect();
        if !tokens.is_empty() && tokens.len() == alternatives.len() {
            return tokens.join(" \\| ");
        }
        let rendered: Vec<String> = alternatives
            .iter()
            .filter(|a| a.get("type").and_then(Value::as_str) != Some("null"))
            .map(|a| render_type(a, definitions))
            .collect();
        return rendered.join(" or ");
    }
    match property.get("type") {
        Some(Value::String(t)) => scalar_type(t, property),
        Some(Value::Array(types)) => types
            .iter()
            .filter_map(Value::as_str)
            .filter(|t| *t != "null")
            .map(|t| scalar_type(t, property))
            .collect::<Vec<_>>()
            .join(" or "),
        _ => "value".to_owned(),
    }
}

fn scalar_type(json_type: &str, property: &Value) -> String {
    match json_type {
        "boolean" => "bool".to_owned(),
        "integer" => match property.get("minimum").and_then(Value::as_i64) {
            Some(min) if min > 0 => format!("int ≥ {min}"),
            _ => "int".to_owned(),
        },
        "number" => "float".to_owned(),
        "array" => "list".to_owned(),
        "object" => "table".to_owned(),
        other => other.to_owned(),
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]
mod suite;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .to_path_buf()
    }

    /// The committed editor schema is what `flusso schema config` prints.
    #[test]
    fn committed_config_schema_is_current() {
        let generated = config_schema_json().unwrap() + "\n";
        assert_eq!(
            config::CONFIG_SCHEMA,
            generated,
            "libs/1-config/config.schema.json is stale — run `just schema-gen` and commit the result"
        );
    }

    /// The committed Reference tables are what `flusso schema docs` renders.
    #[test]
    fn committed_adapter_docs_are_current() {
        let dir = repo_root().join("docs/src/reference/generated");
        for (file, table) in adapter_docs() {
            let committed = std::fs::read_to_string(dir.join(&file)).unwrap_or_default();
            assert_eq!(
                committed, table,
                "docs/src/reference/generated/{file} is stale — run `just schema-gen` and commit the result"
            );
        }
    }

    fn references(value: &Value, found: &mut Vec<String>) {
        match value {
            Value::Object(object) => {
                if let Some(Value::String(reference)) = object.get("$ref") {
                    found.push(reference.clone());
                }
                object.values().for_each(|child| references(child, found));
            }
            Value::Array(items) => items.iter().for_each(|item| references(item, found)),
            _ => {}
        }
    }

    // Regression: #566.
    #[test]
    fn every_reference_in_the_config_schema_resolves_inside_it() {
        let schema = assemble_config_schema();
        let mut found = Vec::new();

        references(&schema, &mut found);

        assert!(!found.is_empty());
        let unresolved: Vec<&String> = found
            .iter()
            .filter(|reference| {
                reference
                    .strip_prefix('#')
                    .is_none_or(|pointer| schema.pointer(pointer).is_none())
            })
            .collect();
        assert!(unresolved.is_empty(), "unresolved: {unresolved:?}");
    }

    // Regression: #566.
    #[test]
    fn every_sink_is_checked_against_its_adapter_and_may_set_backfill() {
        let schema = assemble_config_schema();
        let sinks = schema.pointer("/properties/sinks").unwrap();

        let alternatives = sinks
            .pointer("/additionalProperties/oneOf")
            .and_then(Value::as_array)
            .unwrap();

        assert!(sinks.get("patternProperties").is_none());
        for alternative in alternatives {
            let reference = alternative.get("$ref").and_then(Value::as_str).unwrap();
            let adapter = schema.pointer(reference.trim_start_matches('#')).unwrap();
            assert_eq!(
                adapter.pointer("/properties/backfill/type"),
                Some(&json!("boolean")),
                "{reference}"
            );
            assert_eq!(
                adapter.get("additionalProperties"),
                Some(&Value::Bool(false))
            );
        }
    }

    #[test]
    fn assembled_schema_has_one_alternative_per_adapter() {
        let schema = assemble_config_schema();
        let source = schema.pointer("/properties/source/oneOf").unwrap();
        assert_eq!(source.as_array().unwrap().len(), 1);
        let sinks = schema
            .pointer("/properties/sinks/additionalProperties/oneOf")
            .unwrap();
        assert_eq!(sinks.as_array().unwrap().len(), 2);
        let opensearch = schema.pointer("/definitions/sink_opensearch").unwrap();
        assert_eq!(
            opensearch.pointer("/properties/type/const"),
            Some(&json!("opensearch"))
        );
        assert_eq!(
            opensearch.get("additionalProperties"),
            Some(&Value::Bool(false))
        );
        assert!(
            opensearch
                .pointer("/properties/url/allOf/0/$ref")
                .and_then(Value::as_str)
                .is_some_and(|r| r.ends_with("/Secret"))
        );
        assert!(schema.pointer("/definitions/Secret").is_some());
        assert!(schema.pointer("/definitions/PortEntry").is_none());
        assert_eq!(
            schema.pointer("/properties/sinks/propertyNames/$ref"),
            Some(&json!("#/definitions/SinkName"))
        );
    }

    #[test]
    fn index_entry_sinks_take_the_per_index_alternatives() {
        let schema = assemble_config_schema();
        let sinks = schema
            .pointer("/definitions/IndexEntry/properties/sinks")
            .unwrap();
        assert_eq!(
            sinks.pointer("/additionalProperties/oneOf/0/$ref"),
            Some(&json!("#/definitions/sink_opensearch_index"))
        );
        assert_eq!(
            sinks.pointer("/propertyNames/$ref"),
            Some(&json!("#/definitions/SinkName"))
        );
        assert!(sinks.get("patternProperties").is_none());
        assert!(schema.pointer("/definitions/Options").is_none());
        let opensearch = schema
            .pointer("/definitions/sink_opensearch_index")
            .unwrap();
        assert_eq!(
            opensearch.get("additionalProperties"),
            Some(&Value::Bool(false))
        );
        assert!(opensearch.pointer("/properties/index_settings").is_some());
        let docs = adapter_docs();
        let (_, table) = docs
            .iter()
            .find(|(file, _)| file == "sink-opensearch-index.md")
            .unwrap();
        assert!(table.contains("| `index_settings` | table |"), "{table}");
        assert!(!docs.iter().any(|(file, _)| file == "sink-stdout-index.md"));
    }

    #[test]
    fn tables_start_with_the_type_row_and_mark_required_keys() {
        let docs = adapter_docs();
        let (_, opensearch) = docs
            .iter()
            .find(|(file, _)| file == "sink-opensearch.md")
            .unwrap();
        assert!(opensearch.contains("| `type` | `\"opensearch\"` | — | Required."));
        assert!(
            opensearch.contains("| `url` | string or `{ env }` | — | Required."),
            "{opensearch}"
        );
        assert!(opensearch.contains("`<NAME>_OPENSEARCH_URL` overrides"));
        assert!(opensearch.contains("| `batch_size` | int | `1000` |"));
        let (_, postgres) = docs
            .iter()
            .find(|(file, _)| file == "source-postgres.md")
            .unwrap();
        assert!(postgres.contains("`SOURCE_POSTGRES_CONNECTION_URL` overrides"));
        assert!(postgres.contains("`disable` \\| `prefer`"), "{postgres}");
    }
}
