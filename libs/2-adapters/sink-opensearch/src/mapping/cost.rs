//! What a mapping costs to index: the fields OpenSearch indexes for each
//! document, counted off the properties this sink renders.
//!
//! OpenSearch's indexing work per document follows the mapping. A string field
//! with subfields is indexed once per subfield, and every row of a `nested`
//! field is a Lucene document of its own, so the fields of a nested level are
//! paid once per row. [`mapping_cost`] counts both, per level.
//!
//! The counts are read from the rendered properties, never derived a second
//! time from the schema: a subfield the sink starts to render is counted the
//! day it is rendered.
//!
//! ```
//! use kernel::AdapterConfig;
//! use sink_opensearch::{OpensearchConfig, mapping_cost};
//!
//! let cost = mapping_cost(&[], &OpensearchConfig::example());
//! assert_eq!(cost.indexed_fields, 0);
//! assert_eq!(cost.levels.len(), 1, "the root level is always there");
//! ```

use kernel::ResolvedField;
use serde::Serialize;
use serde_json::{Map, Value};

use super::{IndexOptions, build_properties, build_property, field_path, map_key_property};
use crate::config::OpensearchConfig;
use crate::settings::IndexSettings;

/// What one index's mapping costs to index on one OpenSearch sink.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct MappingCost {
    /// Every indexed field of every level, each subfield counted.
    pub indexed_fields: usize,
    /// The root level first, then each `nested` level in field order.
    pub levels: Vec<LevelCost>,
}

/// The indexed fields of one level: the root document, or one `nested` field,
/// whose every row is a document of its own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct LevelCost {
    /// The nested field's dotted path; empty for the root.
    pub path: String,
    /// How many `nested` fields enclose this level, itself included.
    pub depth: usize,
    /// The level's indexed fields, each subfield counted; deeper `nested`
    /// levels are their own entries.
    pub indexed_fields: usize,
    /// `text` fields.
    pub text: StringFields,
    /// `keyword` fields: `keyword`, `uuid` and `enum`.
    pub keyword: StringFields,
    /// Numeric fields.
    pub numbers: usize,
    /// `date` fields.
    pub dates: usize,
    /// `boolean` fields.
    pub booleans: usize,
    /// `geo_point` and `geo_shape` fields.
    pub geo: usize,
    /// Fields of any other type (`binary`, `ip`, a `custom` type).
    pub other: usize,
    /// The subfields among `indexed_fields`.
    pub subfields: usize,
    /// String fields whose subfield count `subfields: false` would lower.
    pub subfields_optional: usize,
    /// The subfields `subfields: false` on all of them would drop.
    pub subfields_droppable: usize,
    /// `object` fields with mapped fields, flattened into this level.
    pub objects: usize,
    /// `object` fields with no mapped field under them (a `json` left
    /// indexed): they add no field to any count here.
    pub unmapped_objects: usize,
    /// Fields stored in `_source` and not indexed.
    pub stored_only: usize,
    /// The level's `map` fields: each key a document holds adds fields.
    pub maps: Vec<MapCost>,
}

/// String fields of one kind, split by whether they carry subfields.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct StringFields {
    /// Fields indexed with one subfield or more.
    pub with_subfields: usize,
    /// Fields indexed as themselves alone.
    pub without_subfields: usize,
}

/// One `map` field: its keys aren't known until documents arrive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct MapCost {
    /// The map's dotted path.
    pub path: String,
    /// The OpenSearch type every key is mapped as.
    pub values: String,
    /// The indexed fields each distinct key adds, its subfields counted.
    pub fields_per_key: usize,
}

/// Count what the mapping of `fields` costs on a sink configured as `config`.
#[must_use]
pub fn mapping_cost(fields: &[ResolvedField], config: &OpensearchConfig) -> MappingCost {
    cost(
        fields,
        &IndexOptions {
            number_of_shards: config.number_of_shards.max(1),
            number_of_replicas: config.number_of_replicas,
            text_analysis: config.text_analysis,
            auto_subfields: config.auto_subfields,
            settings: IndexSettings::default(),
        },
    )
}

pub(crate) fn cost(fields: &[ResolvedField], options: &IndexOptions) -> MappingCost {
    let mut levels = vec![LevelCost::default()];
    if let Value::Object(properties) = build_properties(fields, options, "") {
        Walk {
            options,
            levels: &mut levels,
        }
        .level(fields, &properties, "", 0);
    }
    MappingCost {
        indexed_fields: levels.iter().map(|level| level.indexed_fields).sum(),
        levels,
    }
}

struct Walk<'a> {
    options: &'a IndexOptions,
    levels: &'a mut Vec<LevelCost>,
}

impl Walk<'_> {
    /// Count `properties`, the rendering of `fields`, into the level at `at`.
    fn level(
        &mut self,
        fields: &[ResolvedField],
        properties: &Map<String, Value>,
        prefix: &str,
        at: usize,
    ) {
        for field in fields {
            let Some(property) = properties.get(field.name.as_ref()) else {
                continue;
            };
            let path = field_path(prefix, field);
            let kind = property.get("type").and_then(Value::as_str).unwrap_or("");
            if property.get("enabled") == Some(&Value::Bool(false)) {
                self.count(at, |level| level.stored_only += 1);
            } else if let Some(Value::Object(children)) = property.get("properties") {
                let into = if kind == "nested" {
                    let depth = self.levels.get(at).map_or(0, |level| level.depth) + 1;
                    self.levels.push(LevelCost {
                        path: path.clone(),
                        depth,
                        ..LevelCost::default()
                    });
                    self.levels.len() - 1
                } else {
                    self.count(at, |level| level.objects += 1);
                    at
                };
                self.level(&field.children, children, &path, into);
            } else if let Some(values) = &field.mapping.map_values {
                let key = map_key_property(field, values, self.options, &path);
                let map = MapCost {
                    path,
                    values: key
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    fields_per_key: 1 + subfields(&key),
                };
                self.count(at, |level| level.maps.push(map));
            } else if matches!(kind, "object" | "nested") {
                self.count(at, |level| level.unmapped_objects += 1);
            } else {
                let droppable = self.droppable(field, property, &path);
                self.count(at, |level| level.leaf(kind, subfields(property), droppable));
            }
        }
    }

    /// The subfields of `property` that `subfields: false` on `field` drops.
    fn droppable(&self, field: &ResolvedField, property: &Value, path: &str) -> usize {
        let rendered = subfields(property);
        if rendered == 0 || !field.mapping.subfields {
            return 0;
        }
        let mut plain = field.clone();
        plain.mapping.subfields = false;
        rendered.saturating_sub(subfields(&build_property(&plain, self.options, path)))
    }

    fn count(&mut self, at: usize, change: impl FnOnce(&mut LevelCost)) {
        if let Some(level) = self.levels.get_mut(at) {
            change(level);
        }
    }
}

impl LevelCost {
    fn leaf(&mut self, kind: &str, subfields: usize, droppable: usize) {
        self.indexed_fields += 1 + subfields;
        self.subfields += subfields;
        if droppable > 0 {
            self.subfields_optional += 1;
            self.subfields_droppable += droppable;
        }
        match kind {
            "text" => self.text.add(subfields),
            "keyword" => self.keyword.add(subfields),
            "byte" | "short" | "integer" | "long" | "unsigned_long" | "float" | "half_float"
            | "double" | "scaled_float" => self.numbers += 1,
            "date" | "date_nanos" => self.dates += 1,
            "boolean" => self.booleans += 1,
            "geo_point" | "geo_shape" => self.geo += 1,
            _ => self.other += 1,
        }
    }
}

impl StringFields {
    fn add(&mut self, subfields: usize) {
        if subfields > 0 {
            self.with_subfields += 1;
        } else {
            self.without_subfields += 1;
        }
    }

    /// Both groups together.
    #[must_use]
    pub fn total(self) -> usize {
        self.with_subfields + self.without_subfields
    }
}

/// How many subfields a rendered property carries.
fn subfields(property: &Value) -> usize {
    property
        .get("fields")
        .and_then(Value::as_object)
        .map_or(0, Map::len)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests;
