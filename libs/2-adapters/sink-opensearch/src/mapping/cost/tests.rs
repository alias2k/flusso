use std::collections::BTreeMap;

use kernel::{FieldName, Mapping, MappingType};

use super::*;
use crate::config::TextAnalysis;
use crate::mapping::build_index_body;

fn field(name: &str, mapping_type: MappingType, children: Vec<ResolvedField>) -> ResolvedField {
    ResolvedField {
        name: FieldName::try_new(name).unwrap(),
        mapping: Mapping {
            mapping_type,
            extra: BTreeMap::new(),
            map_values: None,
            decimal: false,
            enum_order: None,
            subfields: true,
            indexed: true,
        },
        nullable: true,
        array: false,
        children,
    }
}

fn leaf(name: &str, mapping_type: MappingType) -> ResolvedField {
    field(name, mapping_type, Vec::new())
}

fn other(name: &str, kind: &str) -> ResolvedField {
    leaf(name, MappingType::Other(kind.to_owned()))
}

fn bare(mut field: ResolvedField) -> ResolvedField {
    field.mapping.subfields = false;
    field
}

fn stored(mut field: ResolvedField) -> ResolvedField {
    field.mapping.indexed = false;
    field
}

fn ordered(name: &str) -> ResolvedField {
    let mut field = leaf(name, MappingType::Keyword);
    field.mapping.enum_order = Some(vec!["low".to_owned(), "high".to_owned()]);
    field
}

fn map(name: &str, values: MappingType) -> ResolvedField {
    let mut field = leaf(name, MappingType::Object);
    field.mapping.map_values = Some(Box::new(leaf("value", values).mapping));
    field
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

/// Every shape the sink renders, on the root, inside an object, and inside a
/// `nested` field holding another.
fn every_shape() -> Vec<ResolvedField> {
    let leaves = || {
        vec![
            leaf("title", MappingType::Text),
            bare(leaf("body", MappingType::Text)),
            leaf("sku", MappingType::Keyword),
            bare(leaf("code", MappingType::Keyword)),
            ordered("priority"),
            bare(ordered("rank")),
            leaf("count", MappingType::Long),
            leaf("price", MappingType::Double),
            leaf("ratio", MappingType::ScaledFloat),
            leaf("at", MappingType::Date),
            leaf("live", MappingType::Boolean),
            other("place", "geo_point"),
            other("blob", "binary"),
            leaf("payload", MappingType::Object),
            stored(leaf("raw", MappingType::Object)),
            map("labels", MappingType::Keyword),
            map("notes", MappingType::Text),
            map("scores", MappingType::Long),
        ]
    };
    let mut fields = leaves();
    fields.push(field("account", MappingType::Object, leaves()));
    fields.push(stored(field("audit", MappingType::Nested, leaves())));
    let mut orders = leaves();
    orders.push(field("items", MappingType::Nested, leaves()));
    orders.push(field("buyer", MappingType::Object, leaves()));
    fields.push(field("orders", MappingType::Nested, orders));
    fields
}

/// The fields of a rendered `properties` object, counted from the JSON alone:
/// each property that is no container, and each of its subfields.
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
                1 + property
                    .get("fields")
                    .map_or(0, |fields| fields.as_object().unwrap().len())
            }
        })
        .sum()
}

#[test]
fn the_count_is_the_fields_of_the_rendered_mapping() {
    let fields = every_shape();
    for auto_subfields in [true, false] {
        let options = options(auto_subfields);
        let body = build_index_body(&fields, &options);
        let cost = cost(&fields, &options);
        assert_eq!(
            cost.indexed_fields,
            rendered_fields(&body["mappings"]["properties"]),
            "auto_subfields = {auto_subfields}"
        );
        assert!(cost.indexed_fields > 0);
    }
}

#[test]
fn each_map_is_counted_as_its_rendered_template() {
    let fields = every_shape();
    for auto_subfields in [true, false] {
        let options = options(auto_subfields);
        let body = build_index_body(&fields, &options);
        let templates = body["mappings"]["dynamic_templates"].as_array().unwrap();
        let rendered: Vec<(String, usize)> = templates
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
        let mut counted: Vec<(String, usize)> = cost(&fields, &options)
            .levels
            .iter()
            .flat_map(|level| &level.maps)
            .map(|map| (map.path.clone(), map.fields_per_key))
            .collect();
        let mut rendered_sorted = rendered.clone();
        rendered_sorted.sort();
        counted.sort();
        assert_eq!(
            counted, rendered_sorted,
            "auto_subfields = {auto_subfields}"
        );
        assert_eq!(rendered.len(), 15);
    }
}

#[test]
fn a_string_field_is_counted_with_each_subfield() {
    let fields = [
        leaf("title", MappingType::Text),
        leaf("sku", MappingType::Keyword),
        bare(leaf("body", MappingType::Text)),
        bare(leaf("code", MappingType::Keyword)),
    ];
    let cost = cost(&fields, &options(true));
    let root = &cost.levels[0];
    assert_eq!(cost.indexed_fields, 8);
    assert_eq!(root.subfields, 4);
    assert_eq!(
        (root.text.with_subfields, root.text.without_subfields),
        (1, 1)
    );
    assert_eq!(
        (root.keyword.with_subfields, root.keyword.without_subfields),
        (1, 1)
    );
    assert_eq!((root.subfields_optional, root.subfields_droppable), (2, 4));
}

#[test]
fn a_sink_without_auto_subfields_has_nothing_to_opt_out_of() {
    let fields = [leaf("title", MappingType::Text), ordered("priority")];
    let cost = cost(&fields, &options(false));
    let root = &cost.levels[0];
    assert_eq!(cost.indexed_fields, 3, "the enum keeps its sort subfield");
    assert_eq!(root.subfields, 1);
    assert_eq!((root.subfields_optional, root.subfields_droppable), (0, 0));
}

#[test]
fn an_ordered_enum_keeps_its_sort_subfield_when_it_opts_out() {
    let cost = cost(&[ordered("priority")], &options(true));
    let root = &cost.levels[0];
    assert_eq!(cost.indexed_fields, 4);
    assert_eq!((root.subfields_optional, root.subfields_droppable), (1, 2));
    let bare = super::cost(&[bare(ordered("priority"))], &options(true));
    assert_eq!(bare.indexed_fields, 2);
    assert_eq!(bare.levels[0].subfields_optional, 0);
}

#[test]
fn every_other_kind_is_one_field() {
    let fields = [
        leaf("count", MappingType::Long),
        leaf("price", MappingType::Double),
        leaf("at", MappingType::Date),
        leaf("live", MappingType::Boolean),
        other("place", "geo_point"),
        other("blob", "binary"),
    ];
    let cost = cost(&fields, &options(true));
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
fn an_unindexed_join_or_json_is_stored_only_and_nothing_under_it_counts() {
    let fields = [
        stored(field(
            "audit",
            MappingType::Nested,
            vec![leaf("who", MappingType::Text)],
        )),
        stored(leaf("raw", MappingType::Object)),
        leaf("payload", MappingType::Object),
    ];
    let cost = cost(&fields, &options(true));
    assert_eq!(cost.indexed_fields, 0);
    assert_eq!(cost.levels.len(), 1);
    assert_eq!(cost.levels[0].stored_only, 2);
    assert_eq!(cost.levels[0].unmapped_objects, 1);
}

#[test]
fn a_map_adds_fields_per_key_and_none_of_its_own() {
    let fields = [
        map("labels", MappingType::Keyword),
        map("notes", MappingType::Text),
        map("scores", MappingType::Long),
    ];
    let cost = cost(&fields, &options(true));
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

#[test]
fn each_nested_field_is_a_level_and_an_object_joins_its_parent() {
    let fields = [
        leaf("id", MappingType::Long),
        field(
            "account",
            MappingType::Object,
            vec![leaf("tier", MappingType::Keyword)],
        ),
        field(
            "orders",
            MappingType::Nested,
            vec![
                leaf("total", MappingType::Double),
                field(
                    "items",
                    MappingType::Nested,
                    vec![leaf("name", MappingType::Text)],
                ),
            ],
        ),
    ];
    let cost = cost(&fields, &options(true));
    let levels: Vec<(&str, usize, usize)> = cost
        .levels
        .iter()
        .map(|level| (level.path.as_str(), level.depth, level.indexed_fields))
        .collect();
    assert_eq!(
        levels,
        [("", 0, 4), ("orders", 1, 1), ("orders.items", 2, 3)]
    );
    assert_eq!(cost.levels[0].objects, 1);
    assert_eq!(cost.indexed_fields, 8);
}
