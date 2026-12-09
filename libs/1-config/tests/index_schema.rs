#![allow(
    unused_crate_dependencies,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stdout
)]

//! The `*.schema.yml` editor schema checked against the parser itself.
//!
//! The schema must never refuse an index schema flusso loads, and must refuse
//! what flusso refuses wherever a schema can say it. Each test here holds one
//! side of that: the schema on its own (valid draft-07, every reference,
//! default and example in order), every accepted index schema the repository
//! holds, and every mutation of those.
//!
//! `schema_drift.rs` beside this file keeps the schema's enumerated sets equal
//! to the parser's types; this file checks what the schema decides.
//!
//! # Owns
//!
//! flusso's verdict on a `*.schema.yml` ([`accepts`]), the corpus of accepted
//! index schemas, and the list of what the schema does not refuse ([`GAPS`]).
//!
//! # Not here
//!
//! The schema checks themselves and the mutation engine: `schema_check`
//! (`dev/schema-check`), shared with the `flusso.toml` suite in
//! `apps/cli/src/commands/schema_cmd/suite.rs`.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use config::yaml::SchemaYaml;
use kernel::{IndexSchema, ParseFrom};
use schema_check::{
    Base, Candidates, Comparison, Document, Extras, Gap, Known, Mutations, OnPurpose, Schema,
    Sorted, Walk, corpus, mutate::UNKNOWN_TOKEN,
};
use serde_json::{Map, Value, json};

/// Mutations flusso refuses and the schema accepts, each with the reason the
/// schema does not refuse it. A mutation not listed here that the schema lets
/// through fails `a_mutated_index_schema_gets_the_verdict_flusso_gives_it`,
/// and so does an entry that no longer covers anything.
const GAPS: &[Gap] = &[
    Gap {
        pattern: "* set:*=whole",
        saying: "invalid type: floating point",
        reason: "`version: 1.0` and `limit: 3.0`: to JSON Schema a number with a zero fraction \
                 is an integer, and the loader reads an integer only from one written without \
                 a fraction.",
    },
    Gap {
        pattern: "/definitions/field[*] set:column=*",
        saying: "invalid expression",
        reason: "an aggregate's `column` is an expression: its grammar nests, which a pattern \
                 cannot follow, so the schema takes any text there and the loader's parser \
                 reports where a mistake is.",
    },
    Gap {
        pattern: "/definitions/field[*] set:value_type=*",
        saying: "over an expression needs a numeric `value_type`",
        reason: "whether a `column` is arithmetic or one column in parentheses takes the \
                 expression parser to tell, so the schema asks a numeric `value_type` of no \
                 `sum`, `min` or `max`.",
    },
    Gap {
        pattern: "/definitions/* echo:on",
        saying: "is listed more than once",
        reason: "`{local: a}` beside `{local: A}`: the loader lowercases a name before it \
                 compares the pairs, and `uniqueItems` compares them as written.",
    },
];

/// Mutations flusso loads and the schema refuses, where the schema is right.
const QUIRKS: &[Gap] = &[
    Gap {
        pattern: "(root) set:*=boolean",
        saying: "true is not of type",
        reason: "the loader reads an unquoted `true` as the name `true` for `table`, `schema` \
                 and `primary_key`; a name is a string",
    },
    Gap {
        pattern: "(root) set:table=null",
        saying: "null is not of type \"string\"",
        reason: "the loader reads `table: null` as the table named `null`; a name is a string, \
                 and a table is not optional",
    },
    Gap {
        pattern: "/definitions/field[*] add:field=*",
        saying: "'field' was unexpected",
        reason: "the parser writes a field's name under the key `field` before it reads the \
                 body, over a `field:` the file wrote there, so the key loads and is dropped \
                 (#571); no field kind has such a key",
    },
    Gap {
        pattern: "/definitions/filter/oneOf/* as:list",
        saying: LIST_FOR_A_TABLE,
        reason: "`filters: [[status, eq, paid]]` loads: serde reads a struct from a list, field \
                 by field, so a filter written as the list of its values is the filter. A \
                 table is the only documented form.",
    },
    Gap {
        pattern: "/properties/soft_delete/oneOf/* as:list",
        saying: LIST_FOR_A_TABLE,
        reason: "`soft_delete: [deleted_at]` loads, by the same reading of a list.",
    },
];

/// What the schema says of a list where each shape it knows is a table.
const LIST_FOR_A_TABLE: &str = "is not valid under any of the schemas listed in the";

/// Properties the schema declares that no accepted index schema can set.
const NEVER_SET: &[&str] = &[];

fn schema() -> Schema {
    let document = serde_yaml::from_str(config::INDEX_SCHEMA).expect("the index schema is YAML");
    Schema::draft07(document).expect("the index schema is draft-07")
}

/// Why flusso refuses `text` as a `*.schema.yml`: the parse, then the
/// conversion into the kernel's model. Whether the tables and columns exist
/// is the database's to say.
fn accepts(text: &str) -> Result<(), String> {
    let parsed = SchemaYaml::try_parse(text).map_err(|error| error.to_string())?;
    IndexSchema::try_from(parsed)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn accepts_instance(instance: &Value) -> Result<(), String> {
    let text = serde_yaml::to_string(instance).expect("a mutation is YAML");
    accepts(&text)
}

/// `text` as the schema's validator sees it, when YAML this plain is JSON.
fn instance(text: &str) -> Option<Value> {
    serde_yaml::from_str(text).ok()
}

/// A manual snippet completed into a whole index schema: a list is taken as
/// `fields`, one field as the only field, and a root table is given the
/// `version`, `table` and `fields` it leaves out.
fn completions(text: &str) -> Vec<String> {
    let root = |members: Value| {
        let mut root = json!({ "version": 1, "table": "a_table", "fields": [] });
        if let (Some(root), Some(members)) = (root.as_object_mut(), members.as_object()) {
            root.extend(members.clone());
        }
        serde_yaml::to_string(&root).expect("a completed snippet is YAML")
    };
    match instance(text) {
        Some(fields @ Value::Array(_)) => vec![root(json!({ "fields": fields }))],
        Some(table @ Value::Object(_)) => {
            vec![root(table.clone()), root(json!({ "fields": [table] }))]
        }
        _ => Vec::new(),
    }
}

/// Index schemas the repository holds that flusso refuses, and why each is
/// there. Every other `*.schema.yml` file, and every Markdown block that is a
/// schema, a field or a list of fields, must load: one that does not fails
/// `every_schema_file_and_whole_example_loads_or_is_refused_on_purpose`.
const REFUSED_ON_PURPOSE: &[OnPurpose] = &[
    OnPurpose {
        path: "apps/design/src/commit/fixtures/mid-recovery/project/new/deep/orders.schema.yml",
        holding: "",
        reason: DESIGNER_FIXTURE,
    },
    OnPurpose {
        path: "apps/design/src/commit/fixtures/mid-recovery/project/orders.schema.yml",
        holding: "",
        reason: DESIGNER_FIXTURE,
    },
    OnPurpose {
        path: "apps/design/src/commit/fixtures/mid-recovery/project/users.schema.yml",
        holding: "",
        reason: DESIGNER_FIXTURE,
    },
    OnPurpose {
        path: "apps/design/src/commit/fixtures/mid-save/project/new/deep/orders.schema.yml",
        holding: "",
        reason: DESIGNER_FIXTURE,
    },
    OnPurpose {
        path: "apps/design/src/commit/fixtures/mid-save/project/users.schema.yml",
        holding: "",
        reason: DESIGNER_FIXTURE,
    },
    OnPurpose {
        path: "apps/design/src/commit/fixtures/recovered-unsettled/project/orders.schema.yml",
        holding: "",
        reason: DESIGNER_FIXTURE,
    },
    OnPurpose {
        path: "apps/design/src/commit/fixtures/recovered-unsettled/project/users.schema.yml",
        holding: "",
        reason: DESIGNER_FIXTURE,
    },
    OnPurpose {
        path: "libs/1-config/index.schema.yml",
        holding: "",
        reason: "the editor schema itself, which shares the file name's ending",
    },
    OnPurpose {
        path: "plugin/commands/flusso-new-index.md",
        holding: "table: $2",
        reason: "a command template: `$2` stands for the table the command is given",
    },
];

/// Why the designer's recovery fixtures are no schemas.
const DESIGNER_FIXTURE: &str = "a file of a save cut short, for the designer's recovery tests: \
                                its content is a label, never read as a schema";

/// Whether a Markdown block is meant to load: a schema (a table holding
/// `fields`), one field, or a list of fields. Any other YAML is another
/// tool's.
fn is_schema(text: &str) -> bool {
    let is_field = |item: &Value| {
        item.as_object()
            .is_some_and(|item| field_kind(item).is_some())
    };
    match instance(text) {
        Some(Value::Object(table)) => table.contains_key("fields") || field_kind(&table).is_some(),
        Some(Value::Array(items)) => !items.is_empty() && items.iter().all(is_field),
        _ => false,
    }
}

/// Every index schema the repository holds, sorted by what flusso makes of
/// it: YAML files, and the `yaml` blocks of its Markdown, a fragment tried as
/// its [`completions`].
fn sorted_corpus() -> Sorted {
    let files = corpus::files(&[".yml", ".yaml"]);
    let blocks = corpus::fenced_blocks(&["yaml", "yml"]);
    let candidates = Candidates {
        files: &files,
        blocks: &blocks,
        whole_file: &|path| path.ends_with(".schema.yml") || path.ends_with(".schema.yaml"),
        whole_block: &is_schema,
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
            instance: instance(&document.text)
                .unwrap_or_else(|| panic!("{} is not JSON-shaped YAML", document.origin)),
            origin: document.origin,
        })
        .collect()
}

/// The field type keys: the properties of a field that hold its name.
static TYPE_KEYS: LazyLock<BTreeSet<String>> = LazyLock::new(|| {
    let schema = schema();
    let properties = schema
        .document()
        .pointer("/definitions/field/properties")
        .and_then(Value::as_object)
        .expect("the schema defines a field");
    properties
        .iter()
        .filter(|(_, property)| property.get("$ref") == Some(&json!("#/definitions/field_name")))
        .map(|(key, _)| key.clone())
        .collect()
});

/// The type key of a field: `keyword`, `has_many`, `count`.
fn field_kind(table: &Map<String, Value>) -> Option<String> {
    table.keys().find(|key| TYPE_KEYS.contains(*key)).cloned()
}

/// The key the parser writes a field's name under before it reads the body,
/// over whatever the file put there.
const INJECTED_KEY: &str = "field";

/// What the loader knows and the schema may leave out: the keys its structs
/// read at each level (from its own refusal of an unknown key), the key it
/// injects into every field, and every type it parses (from its own refusal
/// of an unknown one), bare and in the two forms that carry data.
fn extras(mutations: &Mutations<'_>) -> Extras {
    let mut keys = mutations.keys_read_by(&accepts_instance);
    let hop = keys.get("/definitions/via/items");
    assert!(
        hop.is_some_and(|keys| keys.iter().any(|key| key == "foreign_key")),
        "the loader's refusal of an unknown key no longer lists the keys it reads: {keys:#?}"
    );
    for (site, keys) in &mut keys {
        if site.starts_with("/definitions/field[") {
            keys.push(INJECTED_KEY.to_owned());
        }
    }

    let unknown_type = serde_yaml::from_str::<kernel::FlussoType>(UNKNOWN_TOKEN)
        .expect_err("no type is named as the unknown token is")
        .to_string();
    let types: Vec<&str> = unknown_type.split('`').skip(3).step_by(2).collect();
    assert!(types.contains(&"geo_point"), "{unknown_type}");
    let bare = types
        .iter()
        .map(|name| (format!("type:{name}"), json!(name)));
    let with_data = [
        ("type:map{}", json!({ "map": { "values": "keyword" } })),
        (
            "type:custom{}",
            json!({ "custom": { "postgres": ["inet"], "opensearch": "ip" } }),
        ),
    ];
    let with_data = with_data
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value));
    Extras {
        keys,
        values: bare.chain(with_data).collect(),
    }
}

#[test]
fn the_index_schema_is_valid_draft_07_and_every_reference_resolves() {
    let schema = schema();

    let unresolved = schema.unresolved_references();

    assert!(unresolved.is_empty(), "{unresolved:#?}");
}

#[test]
fn no_pattern_in_the_index_schema_uses_a_class_shorthand() {
    let schema = schema();

    let shorthand = schema.shorthand_patterns();

    assert!(shorthand.is_empty(), "{shorthand:#?}");
}

#[test]
fn every_default_and_example_in_the_index_schema_passes_it() {
    let schema = schema();

    let refused = schema.refused_annotations();

    assert!(refused.is_empty(), "{refused:#?}");
}

#[test]
fn every_schema_file_and_whole_example_loads_or_is_refused_on_purpose() {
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
fn every_index_schema_flusso_accepts_passes_the_schema() {
    let schema = schema();
    let corpus = accepted_corpus();

    let refused: Vec<String> = corpus
        .iter()
        .filter_map(|document| match instance(&document.text) {
            Some(instance) => Some(format!(
                "{}: {}",
                document.origin,
                schema.refusal(&instance)?
            )),
            None => Some(format!("{}: not JSON-shaped YAML", document.origin)),
        })
        .collect();

    let blocks = corpus.iter().filter(|d| d.origin.contains(".md:")).count();
    let files = corpus.len() - blocks;
    println!(
        "{} accepted index schemas: {files} files, {blocks} Markdown blocks",
        corpus.len()
    );
    assert!(
        files > 0 && blocks > 0,
        "{files} files and {blocks} Markdown blocks were accepted"
    );
    assert!(
        refused.is_empty(),
        "the schema refuses index schemas flusso accepts:\n{refused:#?}"
    );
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
fn a_mutated_index_schema_gets_the_verdict_flusso_gives_it() {
    let schema = schema();
    let walk = Walk::new(&schema, field_kind);

    let bases = bases();
    let mutations = Mutations::with_nulls(&walk, &bases);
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
    let uncovered: Vec<String> = mutations
        .uncovered()
        .into_iter()
        .filter(|option| !NEVER_SET.contains(&option.as_str()))
        .collect();
    assert!(
        uncovered.is_empty(),
        "no accepted index schema sets these keys, so nothing mutates them; set them in \
         libs/1-config/tests/fixtures/:\n{uncovered:#?}"
    );
}

/// Every name the pattern at `definition` and `loads` disagree on, among one
/// of every character at the start, inside and at the end of a name, and
/// names at the length cap.
fn pattern_disagreements(definition: &str, loads: &dyn Fn(String) -> bool) -> Vec<String> {
    let schema = schema();
    let pointer = format!("/definitions/{definition}");
    let positions = |c: char| [format!("{c}a"), format!("a{c}a"), format!("a{c}")];
    (0..=u32::from(char::MAX))
        .filter_map(char::from_u32)
        .flat_map(positions)
        .chain([
            String::new(),
            "a".repeat(63),
            "a".repeat(64),
            format!(" {} ", "A".repeat(63)),
            "a1".to_owned(),
            "1a".to_owned(),
        ])
        .filter(|name| {
            let passes = schema
                .accepts_at(&pointer, &json!(name))
                .expect("the definition compiles");
            passes != loads(name.clone())
        })
        .map(|name| format!("{name:?}"))
        .collect()
}

#[test]
fn the_identifier_pattern_accepts_exactly_the_names_the_loader_accepts() {
    use kernel::DatabaseSchema;
    use kernel::common::{ColumnName, TableName};

    for definition in ["pg_identifier", "optional_pg_identifier", "column_name"] {
        let disagreements = pattern_disagreements(definition, &|name| {
            let column = ColumnName::try_new(name.clone()).is_ok();
            assert_eq!(column, TableName::try_new(name.clone()).is_ok(), "{name:?}");
            assert_eq!(
                column,
                DatabaseSchema::try_new(name.clone()).is_ok(),
                "{name:?}"
            );
            column
        });

        assert!(disagreements.is_empty(), "{definition}: {disagreements:?}");
    }
}

#[test]
fn the_field_name_pattern_accepts_exactly_the_names_the_loader_accepts() {
    use kernel::common::FieldName;

    let disagreements =
        pattern_disagreements("field_name", &|name| FieldName::try_new(name).is_ok());

    assert!(disagreements.is_empty(), "{disagreements:?}");
}

#[test]
fn a_text_the_loader_reads_as_blank_is_one_character_for_character() {
    let schema = schema();
    let free_text = [
        "/definitions/field/properties/variants/items",
        "/definitions/field/properties/script",
        "/definitions/filter/oneOf/0/properties/raw",
    ];

    for pointer in free_text {
        let disagreements: Vec<String> = (0..=u32::from(char::MAX))
            .filter_map(char::from_u32)
            .filter(|c| {
                let passes = schema
                    .accepts_at(pointer, &json!(c.to_string()))
                    .expect("the sub-schema compiles");
                passes == c.to_string().trim().is_empty()
            })
            .map(|c| format!("{c:?}"))
            .collect();

        assert!(disagreements.is_empty(), "{pointer}: {disagreements:?}");
    }
}
