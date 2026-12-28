//! The `flusso.toml` editor schema checked against flusso itself.
//!
//! The schema must never refuse a config flusso loads, and must refuse what
//! flusso refuses wherever a schema can say it. Each test here holds one side
//! of that: the schema on its own (valid draft-07, every reference, default
//! and example in order), every accepted config the repository holds, every
//! mutation of those configs, and every adapter option.
//!
//! # Owns
//!
//! flusso's verdict on a `flusso.toml` ([`accepts`]), the corpus of accepted
//! configs, and the list of what a schema cannot refuse ([`GAPS`],
//! [`UNSAYABLE`]).
//!
//! # Not here
//!
//! The schema checks themselves and the mutation engine: `schema_check`
//! (`dev/schema-check`), shared with the `*.schema.yml` suite in
//! `libs/1-config/tests/index_schema.rs`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use config::toml::ConfigToml;
use kernel::ParseFrom;
use schema_check::{
    Base, Candidates, Comparison, Document, Extras, Gap, Known, Mutations, OnPurpose, Schema,
    Sorted, Walk, corpus,
};
use serde_json::{Map, Value, json};
use sink_opensearch::{OpensearchConfig, OpensearchIndexConfig};
use sink_stdout::StdoutConfig;
use source_postgres::PostgresConfig;
use stream_channel::ChannelConfig;

/// When set, the accepted corpus is written into this directory, one
/// `flusso.toml` per file, for a TOML tool to lint against the schema.
const CORPUS_DIR_VAR: &str = "FLUSSO_SCHEMA_CORPUS_DIR";

/// Mutations flusso refuses and the schema accepts, each with the reason a
/// schema cannot refuse it. A mutation not listed here that the schema lets
/// through fails `a_mutated_config_gets_the_verdict_flusso_gives_it`, and so
/// does an entry that no longer covers anything.
const GAPS: &[Gap] = &[
    Gap {
        pattern: "/definitions/Backoff *:initial_ms*",
        saying: "is below initial_ms",
        reason: "`max_ms` must be at least `initial_ms`, set or defaulted: a rule between two \
                 keys, which draft-07 cannot state without `$data`.",
    },
    Gap {
        pattern: "/definitions/Backoff set:max_ms=number:*",
        saying: "is below initial_ms",
        reason: "the same rule from the other key: a `max_ms` below `initial_ms`, or below its \
                 default when it is not set.",
    },
    Gap {
        pattern: "/definitions/Concurrency set:max_waiting*=*",
        saying: "is below max_waiting_per_index",
        reason: "`max_waiting` must be at least `max_waiting_per_index`: a rule between two keys.",
    },
    Gap {
        pattern: "/definitions/Concurrency *writes*",
        saying: "writes at once live changes take",
        reason: "`backfill_writes` must be at least `writes`, set or defaulted: a rule between \
                 two keys.",
    },
    Gap {
        pattern: "* set:*=whole",
        saying: "invalid type: floating point",
        reason: "`batch_size = 10.0`: to JSON Schema a number with a zero fraction is an \
                 integer, and the loader reads an integer only from one written without a \
                 fraction.",
    },
    Gap {
        pattern: "(root) lengthen:index",
        saying: "duplicate index name",
        reason: "two `[[index]]` entries with one name: `uniqueItems` compares whole entries, \
                 so it would refuse only an entry repeated key for key.",
    },
    Gap {
        pattern: "(root) echo:index",
        saying: "duplicate index name",
        reason: "the same rule for a name repeated in capitals, which the loader lowercases.",
    },
    Gap {
        pattern: "/definitions/sink_opensearch*IndexSettings add:index",
        saying: "is given twice",
        reason: "one setting written both ways, `\"mapping.total_fields.limit\"` beside \
                 `index = { \"mapping.total_fields.limit\" = … }`: a rule between two keys at \
                 different depths.",
    },
    Gap {
        pattern: "(root) remove:sinks",
        saying: "no sink is named",
        reason: UNDECLARED_SINK,
    },
    Gap {
        pattern: "(root) set:sinks=table",
        saying: "no sink is named",
        reason: UNDECLARED_SINK,
    },
    Gap {
        pattern: "/properties/sinks remove:*",
        saying: "no sink is named",
        reason: UNDECLARED_SINK,
    },
    Gap {
        pattern: "/definitions/IndexEntry add:sinks",
        saying: "no sink is named",
        reason: UNDECLARED_SINK,
    },
];

/// Why no schema refuses `[index.sinks.<name>]` for a sink `[sinks]` does not
/// declare, which is what removing or emptying `[sinks]`, or adding per-index
/// options beside another set of sinks, leaves behind.
const UNDECLARED_SINK: &str =
    "which names `[index.sinks]` may hold is the set of keys of another table";

/// Mutations flusso loads and the schema refuses, where the schema is right:
/// what the loader should not accept. Changing the loader is its owner's
/// call, so each stays listed until then.
const QUIRKS: &[Gap] = &[
    Gap {
        pattern: "(root) set:*=list",
        saying: NOT_A_TABLE,
        reason: "`batch = []` loads: serde reads a struct from a list, field by field, and every \
                 field of the tuning tables has a default. A table is the only documented form.",
    },
    Gap {
        pattern: "/definitions/* as:list",
        saying: NOT_A_TABLE,
        reason: "`batch = [64, 10]` and `index = [[\"users\", \"users.schema.yml\", true]]` \
                 load, by the same reading of a list: its values are the struct's fields in \
                 the order it declares them.",
    },
];

/// What the schema says of a list where a table stands.
const NOT_A_TABLE: &str = "is not of type \"object\"";

/// Configs flusso refuses for a reason no mutation above produces and no
/// schema can state, as `(what, config, why)`. Each must stay refused by
/// flusso and accepted by the schema: when either changes, the entry goes.
const UNSAYABLE: &[(&str, &str, &str)] = &[
    (
        "two indexes with one name",
        "[source]\ntype = \"postgres\"\n\
         [[index]]\nname = \"users\"\nschema = \"a.yml\"\nenabled = true\n\
         [[index]]\nname = \"users\"\nschema = \"b.yml\"\nenabled = true\n",
        "`uniqueItems` compares whole entries, not one key of them",
    ),
    (
        "per-index options for a sink that is not declared",
        "[source]\ntype = \"postgres\"\n\
         [[index]]\nname = \"users\"\nschema = \"a.yml\"\nenabled = true\n\
         [index.sinks.primary]\nindex_settings = {}\n",
        "which names `[index.sinks]` may hold is the set of keys of another table",
    ),
    (
        "per-index options for a sink whose adapter takes none",
        "[source]\ntype = \"postgres\"\n\
         [sinks.audit]\ntype = \"stdout\"\n\
         [[index]]\nname = \"users\"\nschema = \"a.yml\"\nenabled = true\n\
         [index.sinks.audit]\n",
        "the options a name takes depend on the `type` of the sink it names, in another table",
    ),
    (
        "an index setting that is both a value and a table",
        "[source]\ntype = \"postgres\"\n\
         [sinks.primary]\ntype = \"opensearch\"\nurl = \"http://localhost:9200\"\n\
         index_settings = { index = { \"a.b\" = 1 }, a = 1 }\n",
        "`a` at the top is `index.a`, and `\"a.b\"` under `index` makes `index.a` a table: a \
         rule between a key and a prefix of another key, at different depths",
    ),
    (
        "a bind address with an octet past 255",
        "[source]\ntype = \"postgres\"\n[server]\npublic_address = \"999.0.0.1:9464\"\n",
        "the schema gives an address a shape, not a range: a pattern that counted to 255 \
         would be unreadable in an editor's message",
    ),
];

fn schema() -> Schema {
    let document = serde_json::from_str(config::CONFIG_SCHEMA).expect("the config schema is JSON");
    Schema::draft07(document).expect("the config schema is draft-07")
}

/// The file every `[[index]]` entry is pointed at before the loader runs, so
/// its verdict never turns on which schema files a config names.
const STUB_SCHEMA: (&str, &str) = ("stub.schema.yml", "version: 1\ntable: stub\nfields: []\n");

/// Why flusso refuses `text` as a `flusso.toml`, judged from the text alone:
/// the parse, the adapters' validation, the checks `build`, `check` and `run`
/// make of the tuning tables, and the loader. Whether the schema files an
/// index names exist is not the config's concern.
fn accepts(text: &str) -> Result<(), String> {
    let draft = ConfigToml::try_parse(text).map_err(|error| error.to_string())?;
    adapters::validate_draft(&draft).map_err(|error| format!("{error:#}"))?;
    let config = config::Config::from(draft);
    let refused = |error: anyhow::Error| format!("{error:#}");
    daemon::backoff(&config).map_err(refused)?;
    daemon::index_budget_share(&config).map_err(refused)?;
    daemon::max_waiting(&config).map_err(refused)?;
    daemon::max_pending_documents(&config).map_err(refused)?;
    daemon::backfill_writes(&config).map_err(refused)?;
    daemon::backfill_write_mib(&config).map_err(refused)?;
    loads(text)
}

/// Why `config::load` refuses `text`, each `[[index]]` reading [`STUB_SCHEMA`].
fn loads(text: &str) -> Result<(), String> {
    let mut config: toml::Table = toml::from_str(text).map_err(|error| error.to_string())?;
    let entries = config.get_mut("index").and_then(toml::Value::as_array_mut);
    for entry in entries.into_iter().flatten() {
        match entry {
            toml::Value::Table(entry) => {
                entry.insert("schema".to_owned(), STUB_SCHEMA.0.into());
            }
            // An entry written as a list is read field by field, and `schema`
            // is the second field of an index entry.
            toml::Value::Array(entry) => {
                if let Some(schema) = entry.get_mut(1) {
                    *schema = STUB_SCHEMA.0.into();
                }
            }
            _ => {}
        }
    }
    let directory = Scratch::new();
    let path = directory.0.join("flusso.toml");
    let text = toml::to_string(&config).expect("a parsed config is TOML");
    std::fs::write(&path, text).expect("write the config");
    std::fs::write(directory.0.join(STUB_SCHEMA.0), STUB_SCHEMA.1).expect("write the stub");
    config::load(&path)
        .map(|_| ())
        .map_err(|error| format!("{:#}", anyhow::Error::from(error)))
}

/// A directory of its own under the system's temporary one, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name = format!(
            "flusso-schema-suite-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let directory = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&directory).expect("create a scratch directory");
        Self(directory)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // A directory left behind costs nothing a test should fail for.
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn accepts_instance(instance: &Value) -> Result<(), String> {
    let text = toml::to_string(instance)
        .unwrap_or_else(|error| panic!("a mutation TOML cannot hold ({error}): {instance}"));
    accepts(&text)
}

fn instance(text: &str) -> Value {
    toml::from_str(text).expect("an accepted config is TOML")
}

/// One config with every registered adapter's example: the source's, the
/// stream's, and one sink per sink adapter.
fn adapter_examples() -> Document {
    let mut config = Map::new();
    let mut sinks = Map::new();
    for description in adapters::descriptions() {
        let mut entry = serde_json::to_value(&description.example)
            .expect("an example is JSON")
            .as_object()
            .cloned()
            .expect("an example is a table");
        entry.insert("type".to_owned(), json!(description.kind));
        match description.port.singleton_entry() {
            Some(name) => config.insert(name.to_owned(), Value::Object(entry)),
            None => sinks.insert(description.kind.clone(), Value::Object(entry)),
        };
    }
    config.insert("sinks".to_owned(), Value::Object(sinks));
    Document {
        origin: "the adapters' examples".to_owned(),
        text: toml::to_string(&config).expect("the examples are TOML"),
    }
}

/// Configs the repository holds that flusso refuses, and why each is there.
/// Every other `flusso*.toml` file, and every Markdown block written in a
/// config's keys, must load: one that does not fails
/// `every_config_file_and_example_loads_or_is_refused_on_purpose`.
const REFUSED_ON_PURPOSE: &[OnPurpose] = &[
    OnPurpose {
        path: "apps/design/src/commit/fixtures/mid-recovery/project/flusso.toml",
        holding: "",
        reason: DESIGNER_FIXTURE,
    },
    OnPurpose {
        path: "apps/design/src/commit/fixtures/mid-save/project/flusso.toml",
        holding: "",
        reason: DESIGNER_FIXTURE,
    },
    OnPurpose {
        path: "apps/design/src/commit/fixtures/recovered-unsettled/project/flusso.toml",
        holding: "",
        reason: DESIGNER_FIXTURE,
    },
    OnPurpose {
        path: "plugin/commands/flusso-new-index.md",
        holding: "name = \"$1\"",
        reason: "a command template: `$1` stands for the index the command is given",
    },
];

/// Why the designer's recovery fixtures are no configs.
const DESIGNER_FIXTURE: &str = "a file of a save cut short, for the designer's recovery tests: \
                                its content is a label, never read as a config";

/// The configs written for this suite, each of which must load.
const SUITE_FIXTURES: &str = "apps/cli/tests/fixtures/schema/";

/// Whether a file is one flusso is meant to load, among the repository's
/// other TOML (manifests, tool settings).
fn is_config_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let is_named = name.starts_with("flusso") && name.ends_with(".toml");
    is_named || path.starts_with(SUITE_FIXTURES)
}

/// Whether a Markdown block is written in a config's keys: TOML whose every
/// top-level key is one of `flusso.toml`'s. A manifest or another tool's
/// settings names other tables.
fn is_config(text: &str) -> bool {
    let schema = schema();
    let known = schema
        .document()
        .get("properties")
        .and_then(Value::as_object);
    let Ok(config) = toml::from_str::<toml::Table>(text) else {
        return false;
    };
    !config.is_empty()
        && config
            .keys()
            .all(|key| known.is_some_and(|known| known.contains_key(key)))
}

/// A manual snippet completed into a whole config, in the ways a page shows
/// part of one. As a config: given the `[source]` it leaves out (or its
/// `type`), an `[[index]]` entry around a lone `[index.sinks.<name>]`, and a
/// `[sinks.<name>]` for each sink an index names and the snippet does not
/// declare. Then as the options of a `[source]`, and of an OpenSearch sink.
fn completions(text: &str) -> Vec<String> {
    let Ok(snippet) = toml::from_str::<toml::Table>(text) else {
        return Vec::new();
    };
    let mut as_source = toml::toml! { type = "postgres" };
    as_source.extend(snippet.clone());
    let mut as_sink = toml::toml! {
        type = "opensearch"
        url = "http://localhost:9200"
    };
    as_sink.extend(snippet.clone());
    let forms = [
        completed_config(snippet),
        toml::toml! { source = as_source },
        completed_config(toml::toml! { [sinks] primary = as_sink }),
    ];
    forms
        .iter()
        .filter_map(|config| toml::to_string(config).ok())
        .collect()
}

fn completed_config(mut config: toml::Table) -> toml::Table {
    if let Some(toml::Value::Table(options)) = config.get("index").cloned() {
        let mut entry = toml::toml! {
            name = "an_index"
            schema = "an_index.schema.yml"
            enabled = true
        };
        entry.extend(options);
        config.insert("index".to_owned(), toml::Value::Array(vec![entry.into()]));
    }
    let named: BTreeSet<String> = config
        .get("index")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.get("sinks")?.as_table())
        .flat_map(toml::Table::keys)
        .cloned()
        .collect();
    let sinks = config
        .entry("sinks")
        .or_insert_with(|| toml::Table::new().into());
    if let Some(sinks) = sinks.as_table_mut() {
        for name in named {
            sinks.entry(name).or_insert_with(|| {
                toml::toml! {
                    type = "opensearch"
                    url = "http://localhost:9200"
                }
                .into()
            });
        }
        if sinks.is_empty() {
            config.remove("sinks");
        }
    }
    let source = config
        .entry("source")
        .or_insert_with(|| toml::toml! { connection_url = "postgres://localhost/app" }.into());
    if let Some(source) = source.as_table_mut() {
        source.entry("type").or_insert_with(|| "postgres".into());
    }
    config
}

/// Every config the repository holds, sorted by what flusso makes of it:
/// `*.toml` files, the `toml` blocks of its Markdown (a fragment tried as its
/// [`completions`]), and the adapters' examples.
fn sorted_corpus() -> Sorted {
    let mut files = corpus::files(&[".toml"]);
    files.push(adapter_examples());
    let blocks = corpus::fenced_blocks(&["toml"]);
    let candidates = Candidates {
        files: &files,
        blocks: &blocks,
        whole_file: &is_config_file,
        whole_block: &is_config,
    };
    candidates.sorted(&accepts, &completions)
}

fn accepted_corpus() -> Vec<Document> {
    sorted_corpus().accepted
}

fn bases() -> Vec<Base> {
    accepted_corpus()
        .into_iter()
        .map(|document| Base {
            instance: instance(&document.text),
            origin: document.origin,
        })
        .collect()
}

/// The `type` of a port entry: the adapter whose options the table holds.
fn adapter_kind(table: &Map<String, Value>) -> Option<String> {
    table.get("type").and_then(Value::as_str).map(str::to_owned)
}

/// Writes `corpus` into `directory`, one config per file, in place of
/// whatever an earlier run left there.
fn write_corpus(directory: &Path, corpus: &[Document]) {
    match std::fs::remove_dir_all(directory) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("clearing {}: {error}", directory.display()),
    }
    std::fs::create_dir_all(directory).expect("create the corpus directory");
    for (position, document) in corpus.iter().enumerate() {
        let text = format!("# From {}.\n{}", document.origin, document.text);
        std::fs::write(directory.join(format!("{position:03}.toml")), text)
            .expect("write a corpus file");
    }
}

#[test]
fn the_config_schema_is_valid_draft_07_and_every_reference_resolves() {
    let schema = schema();

    let unresolved = schema.unresolved_references();

    assert!(unresolved.is_empty(), "{unresolved:#?}");
}

#[test]
fn no_pattern_in_the_config_schema_uses_a_class_shorthand() {
    let schema = schema();

    let shorthand = schema.shorthand_patterns();

    assert!(shorthand.is_empty(), "{shorthand:#?}");
}

#[test]
fn every_default_and_example_in_the_config_schema_passes_it() {
    let schema = schema();

    let refused = schema.refused_annotations();

    assert!(refused.is_empty(), "{refused:#?}");
}

#[test]
fn every_config_file_and_example_loads_or_is_refused_on_purpose() {
    let sorted = sorted_corpus();

    let unexplained = sorted.unexplained(REFUSED_ON_PURPOSE);

    println!("{}", sorted.summary());
    assert_eq!(
        unexplained,
        None,
        "{}",
        unexplained.clone().unwrap_or_default()
    );
}

#[test]
fn every_config_flusso_accepts_passes_the_schema() {
    let schema = schema();
    let corpus = accepted_corpus();

    let refused: Vec<String> = corpus
        .iter()
        .filter_map(|document| {
            let reason = schema.refusal(&instance(&document.text))?;
            Some(format!("{}: {reason}", document.origin))
        })
        .collect();

    let from = |marker: &str| corpus.iter().filter(|d| d.origin.contains(marker)).count();
    let (files, blocks) = (from(".toml"), from(".md:"));
    println!(
        "{} accepted configs: {files} files, {blocks} Markdown blocks, the adapters' examples",
        corpus.len()
    );
    assert!(
        files > 0 && blocks > 0,
        "{files} files and {blocks} Markdown blocks were accepted"
    );
    assert!(
        refused.is_empty(),
        "the schema refuses configs flusso accepts:\n{refused:#?}"
    );
    if let Some(directory) = std::env::var_os(CORPUS_DIR_VAR) {
        write_corpus(Path::new(&directory), &corpus);
    }
}

/// What the loader knows and the schema may leave out: the keys its structs
/// read at each level (from its own refusal of an unknown key), and the index
/// settings flusso owns, at the top of a settings table (with and without the
/// `index.` prefix) and under its `index` table.
fn extras(mutations: &Mutations<'_>) -> Extras {
    let mut keys = mutations.keys_read_by(&accepts_instance);
    assert!(
        keys.get("/definitions/Batch")
            .is_some_and(|keys| keys.iter().any(|key| key == "max_changes")),
        "the loader's refusal of an unknown key no longer lists the keys it reads: {keys:#?}"
    );
    let owned = || sink_opensearch::IndexSettings::owned();
    let bare = || owned().filter_map(|key| key.strip_prefix("index."));
    for settings in [
        "sink_opensearch_IndexSettings",
        "sink_opensearch_index_IndexSettings",
    ] {
        let top = owned().chain(bare()).map(str::to_owned).collect();
        keys.insert(format!("/definitions/{settings}"), top);
        let nested = bare().map(str::to_owned).collect();
        keys.insert(format!("/definitions/{settings}/properties/index"), nested);
    }
    Extras {
        keys,
        values: Vec::new(),
    }
}

#[test]
fn every_listed_disagreement_names_the_refusal_it_is_for() {
    let known = Known {
        gaps: GAPS,
        quirks: QUIRKS,
    };

    assert_eq!(known.unspoken(), Vec::<&str>::new());
}

#[test]
fn a_mutated_config_gets_the_verdict_flusso_gives_it() {
    let schema = schema();
    let walk = Walk::new(&schema, adapter_kind);

    let bases = bases();
    let mutations = Mutations::of(&walk, &bases);
    let extras = extras(&mutations);
    println!("keys the loader reads, by site: {:#?}", extras.keys);
    let mutations = mutations.also_trying(extras);
    let known = Known {
        gaps: GAPS,
        quirks: QUIRKS,
    };
    let comparison = Comparison::of(&schema, mutations.cases(), &accepts_instance, known);

    println!(
        "{} mutations: {} both refuse, {} both accept, {} known gaps, {} known quirks",
        comparison.compared,
        comparison.both_refuse,
        comparison.both_accept,
        comparison.known_gaps,
        comparison.known_quirks
    );
    if let Some(failure) = comparison.failure() {
        panic!("{failure}");
    }
    let uncovered = mutations.uncovered();
    assert!(
        uncovered.is_empty(),
        "no accepted config sets these options, so nothing mutates them; set them in \
         apps/cli/tests/fixtures/schema/:\n{uncovered:#?}"
    );
}

#[test]
fn what_no_schema_can_refuse_is_still_refused_by_flusso() {
    let schema = schema();

    for (what, config, _why) in UNSAYABLE {
        assert!(accepts(config).is_err(), "flusso now accepts: {what}");
        assert_eq!(
            schema.refusal(&instance(config)),
            None,
            "the schema now refuses: {what}"
        );
    }
}

/// Whether the sub-schema at `pointer` is a secret, through the `$ref`,
/// `allOf` and `anyOf` wrappers a field's schema is written in.
fn is_secret(document: &Value, pointer: &str) -> bool {
    let Some(node) = document.pointer(pointer) else {
        return false;
    };
    if node.get(kernel::SECRET_MARKER) == Some(&json!(true)) {
        return true;
    }
    if let Some(target) = node.get("$ref").and_then(Value::as_str) {
        return is_secret(document, target.trim_start_matches('#'));
    }
    ["allOf", "anyOf"].iter().any(|keyword| {
        let members = node
            .get(*keyword)
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        (0..members).any(|member| is_secret(document, &format!("{pointer}/{keyword}/{member}")))
    })
}

/// Every `<schema pointer>/properties/<key>` of the schema that takes a secret.
fn secret_options(schema: &Schema) -> BTreeSet<String> {
    let document = schema.document();
    let mut options = BTreeSet::new();
    for pointer in schema.subschemas() {
        let properties = document
            .pointer(&format!("{pointer}/properties"))
            .and_then(Value::as_object);
        for key in properties.into_iter().flat_map(Map::keys) {
            let option = format!("{pointer}/properties/{key}");
            if is_secret(document, &option) {
                options.insert(option);
            }
        }
    }
    options
}

#[test]
fn a_secret_passes_the_schema_as_a_literal_and_as_an_env_reference() {
    let schema = schema();
    let walk = Walk::new(&schema, adapter_kind);
    let options = secret_options(&schema);
    let mut tried = BTreeSet::new();

    for base in bases() {
        for site in walk.sites(&base.instance) {
            let here = format!("{}/properties/", site.schema);
            for option in options.iter().filter(|option| option.starts_with(&here)) {
                let key = option.trim_start_matches(&here);
                for form in [json!("a literal"), json!({ "env": "A_VARIABLE" })] {
                    let mut config = base.instance.clone();
                    config
                        .pointer_mut(&site.instance)
                        .and_then(Value::as_object_mut)
                        .expect("a site is a table")
                        .insert(key.to_owned(), form.clone());
                    assert_eq!(accepts_instance(&config), Ok(()), "{option} = {form}");
                    assert_eq!(schema.refusal(&config), None, "{option} = {form}");
                }
                tried.insert(option.clone());
            }
        }
    }

    assert!(!options.is_empty());
    assert_eq!(
        tried, options,
        "a secret option no accepted config could be given"
    );
}

/// Keys the generator adds to an adapter's alternative: no config struct has
/// them as a field.
const SCHEMA_ONLY_KEYS: &[&str] = &["type", "backfill"];

/// The field names of a config struct, from a destructure that stops
/// compiling when a field is added.
macro_rules! fields {
    ($config:ident { $($field:ident),+ $(,)? }) => {{
        #[allow(unused_variables, dead_code)]
        fn every_field_is_named(config: $config) {
            let $config { $($field),+ } = config;
        }
        [$(stringify!($field)),+]
    }};
}

#[test]
fn every_adapter_option_is_a_property_of_its_schema() {
    let schema = schema();
    let adapter_fields: [(&str, Vec<&str>); 5] = [
        (
            "source_postgres",
            fields!(PostgresConfig {
                connection_url,
                manage_publication,
                manage_replica_identity,
                slot,
                publication,
                ssl_mode,
                ssl_root_cert,
                ssl_cert,
                ssl_key,
                ssl_sni_hostname,
            })
            .to_vec(),
        ),
        (
            "stream_channel",
            fields!(ChannelConfig { capacity }).to_vec(),
        ),
        (
            "sink_opensearch",
            fields!(OpensearchConfig {
                url,
                username,
                password,
                tls_verify,
                ca_file,
                batch_size,
                max_bytes,
                timeout_secs,
                max_retries,
                pipeline,
                number_of_shards,
                number_of_replicas,
                refresh_interval,
                text_analysis,
                auto_subfields,
                backfill_tuning,
                index_settings,
            })
            .to_vec(),
        ),
        ("sink_stdout", fields!(StdoutConfig { pretty }).to_vec()),
        (
            "sink_opensearch_index",
            fields!(OpensearchIndexConfig { index_settings }).to_vec(),
        ),
    ];

    for (definition, fields) in adapter_fields {
        let properties = schema
            .document()
            .pointer(&format!("/definitions/{definition}/properties"))
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("no definition `{definition}`"));
        let declared: BTreeSet<&str> = properties
            .keys()
            .map(String::as_str)
            .filter(|key| !SCHEMA_ONLY_KEYS.contains(key))
            .collect();
        assert_eq!(declared, fields.into_iter().collect(), "{definition}");
    }
    let registered = adapters::descriptions().len()
        + adapters::descriptions()
            .iter()
            .filter(|description| description.index_schema.is_some())
            .count();
    assert_eq!(
        registered, 5,
        "an adapter was registered: name its config's fields above"
    );
}
