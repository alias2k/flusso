use config::yaml::SchemaYaml;
use kernel::{IndexName, IndexSchema, ParseFrom};

use super::*;
use crate::config::TextAnalysis;
use crate::mapping::build_index_body;

/// A schema over `fields`, YAML list items indented by two spaces.
fn schema(fields: &str) -> IndexSchema {
    let yaml = format!("version: 1\ntable: things\nprimary_key: id\nfields:\n{fields}");
    IndexSchema::try_from(SchemaYaml::try_parse(&yaml).unwrap()).unwrap()
}

fn options(auto_subfields: bool) -> IndexOptions {
    IndexOptions {
        number_of_shards: 1,
        number_of_replicas: 1,
        text_analysis: TextAnalysis::Builtin,
        auto_subfields,
        settings: IndexSettings::default(),
    }
}

fn resolved(schema: &IndexSchema) -> Vec<ResolvedField> {
    schema.resolve(IndexName::try_new("things").unwrap()).fields
}

fn cost_of(fields: &str, auto_subfields: bool) -> MappingCost {
    let schema = schema(fields);
    cost(&schema.fields, &resolved(&schema), &options(auto_subfields))
}

/// `yaml` with every line indented `by` more spaces.
fn indented(yaml: &str, by: usize) -> String {
    yaml.lines()
        .map(|line| format!("{}{line}\n", " ".repeat(by)))
        .collect()
}

/// A field of every kind, namesakes included: `twin` twice as a scalar, and
/// `pair` as a text then as a nested join, of which the mapping holds the last.
const LEAVES: &str = r#"  - text: title
    required: false
  - text: body
    required: false
    subfields: false
  - identifier: code
    required: false
  - keyword: sku
    required: false
  - keyword: plain
    required: false
    subfields: false
  - uuid: ref
    required: false
  - enum: priority
    variants: [low, high]
    required: false
  - enum: state
    required: false
  - custom: zone
    postgres: [text]
    opensearch: keyword
    required: false
  - constant: origin
    value: "crm"
  - long: count
    required: false
  - decimal: price
    required: false
  - timestamp: at
    required: false
  - boolean: live
    required: false
  - custom: place
    postgres: [jsonb]
    opensearch: geo_point
    required: false
  - binary: blob
    required: false
  - json: payload
    required: false
  - json: raw
    required: false
    indexed: false
  - map: labels
    values: keyword
    required: false
  - map: notes
    values: text
    required: false
  - map: scores
    values: long
    required: false
  - keyword: hidden
    required: false
    emit: false
  - keyword: quiet
    required: false
    options: { index: false }
  - keyword: label
    required: false
    script: this.sku
  - min: firstTag
    table: tags
    foreign_key: thing_id
    column: label
    value_type: keyword
  - ids: tagIds
    table: tags
    foreign_key: thing_id
    element_type: keyword
  - long: twin
    required: false
  - keyword: twin
    required: false
  - text: pair
    required: false
  - has_many: pair
    table: pairs
    foreign_key: thing_id
    primary_key: id
    fields:
      - keyword: half
        required: false
"#;

/// Every shape the sink renders: on the root, in a group, in a `belongs_to`,
/// in a `has_many` holding another, and under an unindexed join.
fn every_shape() -> String {
    let join = |verb: &str, name: &str, key: &str, extra: &str, below: &str| {
        format!(
            "  - {verb}: {name}\n    table: {name}\n    {key}\n    primary_key: id\n{extra}    \
             fields:\n{}{below}",
            indented(LEAVES, 4)
        )
    };
    let inner = join("has_many", "items", "foreign_key: order_id", "", "");
    [
        LEAVES.to_owned(),
        format!("  - object: account\n    fields:\n{}", indented(LEAVES, 4)),
        join("belongs_to", "owner", "column: owner_id", "", ""),
        join(
            "has_many",
            "audit",
            "foreign_key: thing_id",
            "    indexed: false\n",
            "",
        ),
        join(
            "has_many",
            "orders",
            "foreign_key: thing_id",
            "",
            &indented(&inner, 4),
        ),
    ]
    .concat()
}

/// The indexed fields of a rendered `properties` object, counted from the
/// JSON alone: each property that is no container, and each of its subfields.
fn rendered_fields(properties: &Value) -> usize {
    properties
        .as_object()
        .unwrap()
        .values()
        .map(|property| {
            if property.get("enabled") == Some(&Value::Bool(false)) {
                0
            } else if let Some(children) = property.get("properties") {
                rendered_fields(children)
            } else if matches!(property["type"].as_str(), Some("object" | "nested")) {
                0
            } else {
                usize::from(property.get("index") != Some(&Value::Bool(false)))
                    + property
                        .get("fields")
                        .map_or(0, |fields| fields.as_object().unwrap().len())
            }
        })
        .sum()
}

/// The `nested` properties of a rendered `properties` object, at any depth.
fn rendered_nested(properties: &Value) -> usize {
    properties
        .as_object()
        .unwrap()
        .values()
        .filter(|property| property.get("enabled") != Some(&Value::Bool(false)))
        .filter_map(|property| Some((property, property.get("properties")?)))
        .map(|(property, children)| {
            usize::from(property["type"] == "nested") + rendered_nested(children)
        })
        .sum()
}

#[test]
fn the_count_is_the_fields_of_the_rendered_mapping() {
    let schema = schema(&every_shape());
    let fields = resolved(&schema);
    for auto_subfields in [true, false] {
        let options = options(auto_subfields);
        let body = build_index_body(&fields, &options);
        let properties = &body["mappings"]["properties"];
        let cost = cost(&schema.fields, &fields, &options);
        assert_eq!(
            cost.indexed_fields,
            rendered_fields(properties),
            "auto_subfields = {auto_subfields}"
        );
        assert_eq!(
            cost.levels.len() - 1,
            rendered_nested(properties),
            "auto_subfields = {auto_subfields}"
        );
        assert!(cost.indexed_fields > 100);
    }
}

#[test]
fn each_map_is_counted_as_its_rendered_template() {
    let schema = schema(&every_shape());
    let fields = resolved(&schema);
    for auto_subfields in [true, false] {
        let options = options(auto_subfields);
        let body = build_index_body(&fields, &options);
        let templates = body["mappings"]["dynamic_templates"].as_array().unwrap();
        let mut rendered: Vec<(String, usize)> = templates
            .iter()
            .flat_map(|template| template.as_object().unwrap().values())
            .map(|template| {
                let path = template["path_match"].as_str().unwrap();
                let subfields = template["mapping"]
                    .get("fields")
                    .map_or(0, |fields| fields.as_object().unwrap().len());
                (path.trim_end_matches(".*").to_owned(), 1 + subfields)
            })
            .collect();
        let mut counted: Vec<(String, usize)> = cost(&schema.fields, &fields, &options)
            .levels
            .iter()
            .flat_map(|level| &level.maps)
            .map(|map| (map.path.clone(), map.fields_per_key))
            .collect();
        rendered.sort();
        counted.sort();
        assert_eq!(counted, rendered, "auto_subfields = {auto_subfields}");
        assert_eq!(rendered.len(), 15);
    }
}

#[test]
fn a_string_field_is_counted_with_each_subfield() {
    let cost = cost_of(
        "  - text: title\n    required: false\n  - keyword: sku\n    required: false\n  - uuid: \
         ref\n    required: false\n  - text: body\n    required: false\n    subfields: false\n  - \
         keyword: code\n    required: false\n    subfields: false\n",
        true,
    );
    let root = &cost.levels[0];
    assert_eq!(cost.indexed_fields, 11);
    assert_eq!(root.subfields, 6);
    assert_eq!(
        (root.text.with_subfields, root.text.without_subfields),
        (1, 1)
    );
    assert_eq!(
        (root.keyword.with_subfields, root.keyword.without_subfields),
        (2, 1)
    );
    assert_eq!((root.subfields_optional, root.subfields_droppable), (3, 6));
}

/// The loader refuses `subfields: false` on each of these, so none of their
/// subfields is reported as one the key drops.
#[test]
fn a_field_that_cannot_take_subfields_false_has_nothing_to_drop() {
    for (what, field) in [
        (
            "an enum with variants",
            "  - enum: f\n    variants: [low, high]\n    required: false\n",
        ),
        ("a bare enum", "  - enum: f\n    required: false\n"),
        ("an identifier", "  - identifier: f\n    required: false\n"),
        (
            "a custom keyword",
            "  - custom: f\n    postgres: [text]\n    opensearch: keyword\n    required: false\n",
        ),
        (
            "a custom text",
            "  - custom: f\n    postgres: [text]\n    opensearch: text\n    required: false\n",
        ),
        ("a string constant", "  - constant: f\n    value: \"crm\"\n"),
        (
            "a keyword min",
            "  - min: f\n    table: tags\n    foreign_key: thing_id\n    column: label\n    \
             value_type: keyword\n",
        ),
        (
            "keyword ids",
            "  - ids: f\n    table: tags\n    foreign_key: thing_id\n    element_type: keyword\n",
        ),
    ] {
        let cost = cost_of(field, true);
        let root = &cost.levels[0];
        assert!(root.subfields >= 2, "{what} carries subfields: {root:?}");
        assert_eq!(
            (root.subfields_optional, root.subfields_droppable),
            (0, 0),
            "{what}"
        );
    }
}

#[test]
fn a_script_of_a_string_type_can_drop_its_subfields() {
    let cost = cost_of(
        "  - keyword: label\n    required: false\n    script: this.sku\n",
        true,
    );
    let root = &cost.levels[0];
    assert_eq!((root.subfields_optional, root.subfields_droppable), (1, 2));
}

#[test]
fn a_sink_without_auto_subfields_has_nothing_to_opt_out_of() {
    let cost = cost_of(
        "  - text: title\n    required: false\n  - enum: priority\n    variants: [low, high]\n    \
         required: false\n",
        false,
    );
    let root = &cost.levels[0];
    assert_eq!(cost.indexed_fields, 3, "the enum keeps its sort subfield");
    assert_eq!(root.subfields, 1);
    assert_eq!((root.subfields_optional, root.subfields_droppable), (0, 0));
}

#[test]
fn an_ordered_enum_is_counted_with_its_sort_subfield_and_cannot_opt_out() {
    let cost = cost_of(
        "  - enum: priority\n    variants: [low, high]\n    required: false\n",
        true,
    );
    let root = &cost.levels[0];
    assert_eq!(cost.indexed_fields, 4);
    assert_eq!(root.subfields, 3);
    assert_eq!((root.subfields_optional, root.subfields_droppable), (0, 0));
}

#[test]
fn every_other_kind_is_one_field() {
    let cost = cost_of(
        "  - long: count\n    required: false\n  - decimal: price\n    required: false\n  - \
         timestamp: at\n    required: false\n  - boolean: live\n    required: false\n  - custom: \
         place\n    postgres: [jsonb]\n    opensearch: geo_point\n    required: false\n  - binary: \
         blob\n    required: false\n",
        true,
    );
    let root = &cost.levels[0];
    assert_eq!(cost.indexed_fields, 6);
    assert_eq!(
        (
            root.numbers,
            root.dates,
            root.booleans,
            root.geo,
            root.other
        ),
        (2, 1, 1, 1, 1)
    );
    assert_eq!(root.subfields, 0);
}

#[test]
fn a_leaf_whose_options_turn_indexing_off_counts_only_its_subfields() {
    let cost = cost_of(
        "  - long: count\n    required: false\n    options: { index: false }\n  - keyword: \
         quiet\n    required: false\n    options: { index: false }\n",
        true,
    );
    let root = &cost.levels[0];
    assert_eq!(cost.indexed_fields, 2);
    assert_eq!(root.not_indexed, 2);
    assert_eq!((root.numbers, root.keyword.total()), (0, 0));
}

#[test]
fn an_input_only_field_is_not_mapped_and_shifts_no_pairing() {
    let cost = cost_of(
        "  - keyword: hidden\n    required: false\n    emit: false\n  - enum: state\n    required: \
         false\n  - keyword: sku\n    required: false\n",
        true,
    );
    let root = &cost.levels[0];
    assert_eq!(cost.indexed_fields, 6);
    assert_eq!((root.subfields_optional, root.subfields_droppable), (1, 2));
}

#[test]
fn an_unindexed_join_or_json_is_stored_only_and_nothing_under_it_counts() {
    let cost = cost_of(
        "  - has_many: audit\n    table: audit\n    foreign_key: thing_id\n    primary_key: id\n    \
         indexed: false\n    fields:\n      - text: who\n        required: false\n  - json: raw\n    \
         required: false\n    indexed: false\n  - json: payload\n    required: false\n",
        true,
    );
    assert_eq!(cost.indexed_fields, 0);
    assert_eq!(cost.levels.len(), 1);
    assert_eq!(cost.levels[0].stored_only, 2);
    assert_eq!(cost.levels[0].unmapped_objects, 1);
    assert_eq!(cost.levels[0].joins, 0);
}

#[test]
fn a_map_adds_fields_per_key_and_none_of_its_own() {
    let cost = cost_of(
        "  - map: labels\n    values: keyword\n    required: false\n  - map: notes\n    values: \
         text\n    required: false\n  - map: scores\n    values: long\n    required: false\n",
        true,
    );
    assert_eq!(cost.indexed_fields, 0);
    let per_key: Vec<(&str, &str, usize)> = cost.levels[0]
        .maps
        .iter()
        .map(|map| (map.path.as_str(), map.values.as_str(), map.fields_per_key))
        .collect();
    assert_eq!(
        per_key,
        [
            ("labels", "keyword", 4),
            ("notes", "text", 3),
            ("scores", "long", 1)
        ]
    );
}

const TREE: &str = "  - long: id\n    required: false\n  - object: account\n    fields:\n      - \
                    keyword: tier\n        required: false\n  - belongs_to: owner\n    table: \
                    owners\n    column: owner_id\n    primary_key: id\n    fields:\n      - long: \
                    age\n        required: false\n  - has_many: orders\n    table: orders\n    \
                    foreign_key: thing_id\n    primary_key: id\n    fields:\n      - decimal: \
                    total\n        required: false\n      - has_many: items\n        table: \
                    items\n        foreign_key: order_id\n        primary_key: id\n        \
                    fields:\n          - text: name\n            required: false\n";

#[test]
fn each_nested_field_is_a_level_and_an_object_joins_its_parent() {
    let cost = cost_of(TREE, true);
    let levels: Vec<(&str, usize, usize)> = cost
        .levels
        .iter()
        .map(|level| (level.path.as_str(), level.depth, level.indexed_fields))
        .collect();
    assert_eq!(
        levels,
        [("", 0, 5), ("orders", 1, 1), ("orders.items", 2, 3)]
    );
    assert_eq!(cost.indexed_fields, 9);
}

/// A group is an object and no join: it can't take `indexed: false`.
#[test]
fn only_joins_are_counted_as_able_to_take_indexed_false() {
    let cost = cost_of(TREE, true);
    let joins: Vec<(usize, usize)> = cost
        .levels
        .iter()
        .map(|level| (level.objects, level.joins))
        .collect();
    assert_eq!(joins, [(2, 2), (0, 1), (0, 0)]);
}

/// Two fields named alike at one level are one property, the last one's.
#[test]
fn of_fields_sharing_a_name_only_the_one_the_mapping_holds_is_counted() {
    let scalars = cost_of(
        "  - keyword: twin\n    required: false\n  - long: twin\n    required: false\n",
        true,
    );
    assert_eq!(scalars.indexed_fields, 1);
    assert_eq!(scalars.levels[0].numbers, 1);
    assert_eq!(scalars.levels[0].keyword.total(), 0);

    let join_last = cost_of(
        "  - text: pair\n    required: false\n  - has_many: pair\n    table: pairs\n    \
         foreign_key: thing_id\n    primary_key: id\n    fields:\n      - keyword: half\n        \
         required: false\n",
        true,
    );
    assert_eq!(join_last.levels.len(), 2);
    assert_eq!(join_last.levels[0].indexed_fields, 0);
    assert_eq!(join_last.levels[0].joins, 1);
    assert_eq!(join_last.levels[1].indexed_fields, 3);

    let text_last = cost_of(
        "  - has_many: pair\n    table: pairs\n    foreign_key: thing_id\n    primary_key: id\n    \
         fields:\n      - keyword: half\n        required: false\n  - text: pair\n    required: \
         false\n",
        true,
    );
    assert_eq!(text_last.levels.len(), 1, "no nested level is rendered");
    assert_eq!(text_last.indexed_fields, 3);
    assert_eq!(text_last.levels[0].joins, 0);
}
