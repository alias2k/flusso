//! Mutations of accepted documents, generated from the schema itself.
//!
//! A document is walked beside the schema: every object and list the schema
//! describes is a [`Site`]. At each site the walk adds an unknown key, adds
//! each key the schema knows and the document leaves out, removes each key
//! present, and replaces each value with one of another type, an unknown
//! token, and other spellings of itself. The mutations are a complete
//! enumeration, not a sample: a new option is mutated as soon as one accepted
//! document sets it, and [`Mutations::uncovered`] lists the options none sets.
//!
//! # Not here
//!
//! The verdicts: [`compare`](crate::compare) asks the schema and flusso.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use crate::schema::{Schema, child_pointer};

/// The key a mutation adds where no schema names it.
pub const UNKNOWN_KEY: &str = "zz_unknown";

/// The string a mutation writes where a known token or name stood.
pub const UNKNOWN_TOKEN: &str = "zz_wrong";

/// How a [`Case::id`] names the schema's root, whose pointer is empty.
pub const ROOT: &str = "(root)";

/// Sub-schemas that state a condition on a site, not a site of their own.
const CONDITION_KEYWORDS: &[&str] = &["if", "then", "else", "not", "propertyNames"];

/// An accepted document mutations start from.
#[derive(Debug, Clone)]
pub struct Base {
    /// Where the document came from, for failure messages.
    pub origin: String,
    /// The document as the schema's validator sees it.
    pub instance: Value,
}

/// An object or list of a document, with the sub-schema that describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    /// The JSON pointer of the node in the document.
    pub instance: String,
    /// The JSON pointer of the sub-schema, references followed.
    pub schema: String,
    /// What kind of node this is among those one sub-schema describes.
    pub context: Option<String>,
}

/// One mutated document.
#[derive(Debug, Clone)]
pub struct Case {
    /// What was mutated: `<schema pointer>[<context>] <mutation>`, the same
    /// for every document the mutation applies to.
    pub id: String,
    /// The document it started from.
    pub origin: String,
    /// The mutated document.
    pub instance: Value,
}

/// Walks documents beside a schema.
#[derive(Debug, Clone, Copy)]
pub struct Walk<'a> {
    schema: &'a Schema,
    context: fn(&Map<String, Value>) -> Option<String>,
}

impl<'a> Walk<'a> {
    /// A walk over `schema`. `context` names the kind of an object where one
    /// sub-schema describes several (the `type` of a port entry, the type key
    /// of a field), so their mutations are told apart.
    #[must_use]
    pub fn new(schema: &'a Schema, context: fn(&Map<String, Value>) -> Option<String>) -> Self {
        Self { schema, context }
    }

    /// Every site of `instance`, a node before the nodes under it.
    #[must_use]
    pub fn sites(&self, instance: &Value) -> Vec<Site> {
        let mut sites = Vec::new();
        self.visit("", instance, "", &mut sites);
        sites
    }

    fn visit(&self, schema: &str, instance: &Value, at: &str, sites: &mut Vec<Site>) {
        for schema in self.applicable(schema, instance) {
            let Some(node) = self.schema.document().pointer(&schema) else {
                continue;
            };
            match instance {
                Value::Object(object) => {
                    sites.push(Site {
                        instance: at.to_owned(),
                        schema: schema.clone(),
                        context: (self.context)(object),
                    });
                    for (key, child) in object {
                        if let Some(child_schema) = member_schema(node, &schema, key) {
                            self.visit(&child_schema, child, &child_pointer(at, key), sites);
                        }
                    }
                }
                Value::Array(items) if node.get("items").is_some_and(Value::is_object) => {
                    sites.push(Site {
                        instance: at.to_owned(),
                        schema: schema.clone(),
                        context: None,
                    });
                    let item_schema = child_pointer(&schema, "items");
                    for (position, item) in items.iter().enumerate() {
                        let item_at = child_pointer(at, &position.to_string());
                        self.visit(&item_schema, item, &item_at, sites);
                    }
                }
                _ => {}
            }
        }
    }

    /// The sub-schemas that describe `instance` at `schema`: references
    /// followed, every `allOf` member, and the `anyOf`/`oneOf` alternatives
    /// that accept it.
    fn applicable(&self, schema: &str, instance: &Value) -> Vec<String> {
        let Some(node) = self.schema.document().pointer(schema) else {
            return Vec::new();
        };
        if let Some(target) = node.get("$ref").and_then(Value::as_str) {
            return self.applicable(target.trim_start_matches('#'), instance);
        }
        let mut found = Vec::new();
        let describes_members = ["properties", "additionalProperties", "items"]
            .iter()
            .any(|keyword| node.get(*keyword).is_some_and(Value::is_object));
        if describes_members {
            found.push(schema.to_owned());
        }
        for (keyword, every_member) in [("allOf", true), ("anyOf", false), ("oneOf", false)] {
            let members = node.get(keyword).and_then(Value::as_array);
            for position in 0..members.map_or(0, Vec::len) {
                let member = child_pointer(&child_pointer(schema, keyword), &position.to_string());
                let accepts =
                    every_member || matches!(self.schema.refusal_at(&member, instance), Ok(None));
                if accepts {
                    found.extend(self.applicable(&member, instance));
                }
            }
        }
        found
    }
}

/// The sub-schema of the member `key` of an object described by `node`.
fn member_schema(node: &Value, schema: &str, key: &str) -> Option<String> {
    if node.pointer(&child_pointer("/properties", key)).is_some() {
        return Some(child_pointer(&child_pointer(schema, "properties"), key));
    }
    node.get("additionalProperties")
        .is_some_and(Value::is_object)
        .then(|| child_pointer(schema, "additionalProperties"))
}

/// The mutations of a set of accepted documents.
#[derive(Debug)]
pub struct Mutations {
    /// The mutated documents, at most the asked number per [`Case::id`].
    pub cases: Vec<Case>,
    /// Every `(schema pointer, key)` an accepted document sets.
    seen: BTreeSet<(String, String)>,
}

impl Mutations {
    /// Every mutation of `bases`, keeping the first `per_id` documents of each
    /// [`Case::id`].
    #[must_use]
    pub fn of(walk: &Walk<'_>, bases: &[Base], per_id: usize) -> Self {
        let sited: Vec<(&Base, Vec<Site>)> = bases
            .iter()
            .map(|base| (base, walk.sites(&base.instance)))
            .collect();
        let mut samples: BTreeMap<(String, String), Value> = BTreeMap::new();
        for (base, sites) in &sited {
            for site in sites {
                let members = base
                    .instance
                    .pointer(&site.instance)
                    .and_then(Value::as_object);
                for (key, value) in members.into_iter().flatten() {
                    samples
                        .entry((site.schema.clone(), key.clone()))
                        .or_insert_with(|| value.clone());
                }
            }
        }

        let mut kept: BTreeMap<String, usize> = BTreeMap::new();
        let mut cases = Vec::new();
        for (base, sites) in &sited {
            for site in sites {
                for (mutation, instance) in mutations_at(walk.schema, base, site, &samples) {
                    let context = site
                        .context
                        .as_ref()
                        .map(|context| format!("[{context}]"))
                        .unwrap_or_default();
                    let schema = match site.schema.as_str() {
                        "" => ROOT,
                        pointer => pointer,
                    };
                    let id = format!("{schema}{context} {mutation}");
                    let count = kept.entry(id.clone()).or_default();
                    if *count < per_id {
                        *count += 1;
                        cases.push(Case {
                            id,
                            origin: base.origin.clone(),
                            instance,
                        });
                    }
                }
            }
        }
        Self {
            cases,
            seen: samples.into_keys().collect(),
        }
    }

    /// Every property the schema declares on a site and no accepted document
    /// sets, as `<schema pointer>: <key>`: an option no mutation reached.
    #[must_use]
    pub fn uncovered(&self, schema: &Schema) -> Vec<String> {
        let mut uncovered = Vec::new();
        for pointer in schema.subschemas() {
            let is_condition = pointer
                .split('/')
                .any(|segment| CONDITION_KEYWORDS.contains(&segment));
            let properties = schema
                .document()
                .pointer(&pointer)
                .and_then(|node| node.get("properties"))
                .and_then(Value::as_object)
                .filter(|_| !is_condition);
            for key in properties.into_iter().flat_map(Map::keys) {
                if !self.seen.contains(&(pointer.clone(), key.clone())) {
                    uncovered.push(format!("{pointer}: {key}"));
                }
            }
        }
        uncovered
    }
}

/// Every mutation of `base` at `site`, as `(mutation, mutated document)`.
fn mutations_at(
    schema: &Schema,
    base: &Base,
    site: &Site,
    samples: &BTreeMap<(String, String), Value>,
) -> Vec<(String, Value)> {
    let Some(node) = base.instance.pointer(&site.instance) else {
        return Vec::new();
    };
    let mut mutated = Vec::new();
    let mut mutate = |mutation: String, change: &dyn Fn(&mut Value)| {
        let mut instance = base.instance.clone();
        if let Some(target) = instance.pointer_mut(&site.instance) {
            change(target);
            mutated.push((mutation, instance));
        }
    };
    match node {
        Value::Object(object) => {
            let declared = schema
                .document()
                .pointer(&site.schema)
                .and_then(|node| node.get("properties"))
                .and_then(Value::as_object);
            mutate("add:?".to_owned(), &|target| {
                insert(target, UNKNOWN_KEY, json!(UNKNOWN_TOKEN));
            });
            for key in declared.into_iter().flat_map(Map::keys) {
                let sample = samples.get(&(site.schema.clone(), key.clone()));
                if let (false, Some(sample)) = (object.contains_key(key), sample) {
                    mutate(format!("add:{key}"), &|target| {
                        insert(target, key, sample.clone());
                    });
                }
            }
            for (key, value) in object {
                // A key the schema does not name is the user's own (a sink's
                // name, an index setting), so its mutations share one label.
                let is_declared = declared.is_some_and(|declared| declared.contains_key(key));
                let label = if is_declared { key.as_str() } else { "*" };
                for (name, renamed) in respellings(key).filter(|_| !is_declared) {
                    mutate(format!("rename:*={name}"), &|target| {
                        if let Some(object) = target.as_object_mut()
                            && let Some(value) = object.remove(key)
                        {
                            object.insert(renamed.clone(), value);
                        }
                    });
                }
                mutate(format!("remove:{label}"), &|target| {
                    if let Some(object) = target.as_object_mut() {
                        object.remove(key);
                    }
                });
                for (name, replacement) in replacements(value) {
                    mutate(format!("set:{label}={name}"), &|target| {
                        insert(target, key, replacement.clone());
                    });
                }
            }
        }
        Value::Array(items) => {
            for (position, item) in items.iter().enumerate() {
                for (name, replacement) in replacements(item) {
                    mutate(format!("set:[]={name}"), &|target| {
                        if let Some(slot) = target.get_mut(position) {
                            *slot = replacement.clone();
                        }
                    });
                }
            }
        }
        _ => {}
    }
    mutated
}

fn insert(target: &mut Value, key: &str, value: Value) {
    if let Some(object) = target.as_object_mut() {
        object.insert(key.to_owned(), value);
    }
}

/// What a value is replaced with: one value of each JSON type, an unknown
/// token, and other spellings of the value itself. `current` is left out.
fn replacements(current: &Value) -> Vec<(&'static str, Value)> {
    let mut replacements = vec![
        ("boolean", json!(true)),
        ("integer", json!(12345)),
        ("string", json!(UNKNOWN_TOKEN)),
        ("list", json!([])),
        ("table", json!({})),
    ];
    match current {
        Value::String(text) => {
            replacements.extend(respellings(text).map(|(name, text)| (name, json!(text))));
            replacements.push(("empty", json!("")));
        }
        Value::Number(_) => replacements.extend([
            ("zero", json!(0)),
            ("negative", json!(-1)),
            ("fraction", json!(1.5)),
        ]),
        _ => {}
    }
    replacements.retain(|(_, replacement)| replacement != current);
    replacements
}

/// Other spellings of a name: ones a loader that trims and lowercases reads
/// as the same name.
fn respellings(text: &str) -> impl Iterator<Item = (&'static str, String)> {
    [
        ("upper", text.to_uppercase()),
        ("padded", format!(" {text} ")),
    ]
    .into_iter()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::DRAFT_07;

    fn schema() -> Schema {
        Schema::draft07(json!({
            "$schema": DRAFT_07,
            "type": "object",
            "properties": {
                "port": { "oneOf": [
                    { "$ref": "#/definitions/a" },
                    { "$ref": "#/definitions/b" },
                ] },
                "names": { "type": "array", "items": { "$ref": "#/definitions/named" } },
            },
            "definitions": {
                "a": { "type": "object", "required": ["type"], "properties": {
                    "type": { "const": "a" }, "size": { "type": "integer" },
                } },
                "b": { "type": "object", "required": ["type"], "properties": {
                    "type": { "const": "b" },
                } },
                "named": { "type": "object", "properties": { "name": { "type": "string" } } },
            },
        }))
        .unwrap_or_else(|error| panic!("{error}"))
    }

    fn kind(object: &Map<String, Value>) -> Option<String> {
        object
            .get("type")
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    #[test]
    fn a_site_is_the_alternative_that_accepts_the_node() {
        let schema = schema();
        let walk = Walk::new(&schema, kind);

        let sites = walk.sites(&json!({ "port": { "type": "b" }, "names": [{ "name": "x" }] }));

        let found: BTreeSet<(&str, &str)> = sites
            .iter()
            .map(|site| (site.instance.as_str(), site.schema.as_str()))
            .collect();
        assert_eq!(
            found,
            BTreeSet::from([
                ("", ""),
                ("/names", "/properties/names"),
                ("/names/0", "/definitions/named"),
                ("/port", "/definitions/b"),
            ])
        );
    }

    #[test]
    fn every_key_is_added_removed_and_replaced_and_an_unset_option_is_reported() {
        let schema = schema();
        let walk = Walk::new(&schema, kind);
        let bases = [
            Base {
                origin: "one".to_owned(),
                instance: json!({ "port": { "type": "a" } }),
            },
            Base {
                origin: "two".to_owned(),
                instance: json!({ "port": { "type": "b" } }),
            },
        ];

        let mutations = Mutations::of(&walk, &bases, 1);

        let ids: BTreeSet<&str> = mutations
            .cases
            .iter()
            .map(|case| case.id.as_str())
            .collect();
        for expected in [
            "(root) add:?",
            "(root) remove:port",
            "/definitions/a[a] add:?",
            "/definitions/a[a] remove:type",
            "/definitions/a[a] set:type=integer",
            "/definitions/a[a] set:type=upper",
            "/definitions/b[b] set:type=string",
        ] {
            assert!(ids.contains(expected), "no `{expected}` among {ids:?}");
        }
        assert_eq!(
            mutations.uncovered(&schema),
            [
                "/definitions/a: size",
                "/definitions/named: name",
                ": names"
            ]
        );
    }

    #[test]
    fn a_key_one_document_sets_is_added_to_the_others() {
        let schema = schema();
        let walk = Walk::new(&schema, kind);
        let bases = [
            Base {
                origin: "set".to_owned(),
                instance: json!({ "port": { "type": "a", "size": 3 } }),
            },
            Base {
                origin: "unset".to_owned(),
                instance: json!({ "port": { "type": "a" } }),
            },
        ];

        let mutations = Mutations::of(&walk, &bases, 2);

        let added = mutations
            .cases
            .iter()
            .find(|case| case.id == "/definitions/a[a] add:size")
            .unwrap_or_else(|| panic!("no added key"));
        assert_eq!(added.origin, "unset");
        assert_eq!(
            added.instance,
            json!({ "port": { "type": "a", "size": 3 } })
        );
    }
}
