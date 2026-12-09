//! A draft-07 schema compiled once, and the checks it must pass on its own.
//!
//! ```
//! use schema_check::Schema;
//! use serde_json::json;
//!
//! let schema = Schema::draft07(json!({
//!     "$schema": "http://json-schema.org/draft-07/schema#",
//!     "type": "object",
//!     "properties": { "size": { "$ref": "#/definitions/size" } },
//!     "definitions": { "size": { "type": "integer", "default": 4 } },
//! }))?;
//!
//! assert!(schema.unresolved_references().is_empty());
//! assert!(schema.refused_annotations().is_empty());
//! assert_eq!(schema.refusal(&json!({ "size": 8 })), None);
//! assert!(schema.refusal(&json!({ "size": "large" })).is_some());
//! # Ok::<(), String>(())
//! ```
//!
//! # Owns
//!
//! Meta-validation, reference resolution, the walk over every sub-schema, and
//! the check that each `default` and example fits the sub-schema it sits in.
//!
//! # Not here
//!
//! What an instance means to flusso: the callers decide that, and
//! [`compare`](crate::compare) puts the two verdicts side by side.

use std::cell::RefCell;
use std::collections::BTreeMap;

use jsonschema::Validator;
use serde_json::{Value, json};

/// The `$schema` both editor schemas declare.
pub const DRAFT_07: &str = "http://json-schema.org/draft-07/schema#";

/// Keywords whose value is a map from a name to a sub-schema.
const NAMED_SUBSCHEMAS: &[&str] = &[
    "properties",
    "patternProperties",
    "definitions",
    "dependencies",
];

/// Keywords whose value is one sub-schema.
const SINGLE_SUBSCHEMAS: &[&str] = &[
    "additionalProperties",
    "additionalItems",
    "contains",
    "propertyNames",
    "not",
    "if",
    "then",
    "else",
];

/// Keywords whose value is a list of sub-schemas.
const LISTED_SUBSCHEMAS: &[&str] = &["allOf", "anyOf", "oneOf"];

/// A draft-07 schema with its validator.
#[derive(Debug)]
pub struct Schema {
    document: Value,
    validator: Validator,
    /// One validator per sub-schema pointer asked for, built on first use.
    parts: RefCell<BTreeMap<String, Validator>>,
}

impl Schema {
    /// Compiles `document`.
    ///
    /// # Errors
    ///
    /// When the document declares another dialect than draft-07, is not a
    /// valid draft-07 schema, or cannot be compiled (an unresolved reference
    /// is one cause).
    pub fn draft07(document: Value) -> Result<Self, String> {
        if document.get("$schema").and_then(Value::as_str) != Some(DRAFT_07) {
            return Err(format!("the schema does not declare `$schema: {DRAFT_07}`"));
        }
        jsonschema::draft7::meta::validate(&document)
            .map_err(|error| format!("not a valid draft-07 schema: {error}"))?;
        let validator = jsonschema::draft7::new(&document)
            .map_err(|error| format!("the schema does not compile: {error}"))?;
        Ok(Self {
            document,
            validator,
            parts: RefCell::new(BTreeMap::new()),
        })
    }

    /// The schema document.
    #[must_use]
    pub fn document(&self) -> &Value {
        &self.document
    }

    /// Why the schema refuses `instance`, or `None` when it accepts it.
    #[must_use]
    pub fn refusal(&self, instance: &Value) -> Option<String> {
        refusal(&self.validator, instance)
    }

    /// Why the sub-schema at `pointer` refuses `instance`, or `None` when it
    /// accepts it.
    ///
    /// # Errors
    ///
    /// When `pointer` names no node, or the sub-schema does not compile on its
    /// own beside the root's `definitions`.
    pub fn refusal_at(&self, pointer: &str, instance: &Value) -> Result<Option<String>, String> {
        let mut parts = self.parts.borrow_mut();
        if !parts.contains_key(pointer) {
            let validator = self.part(pointer)?;
            parts.insert(pointer.to_owned(), validator);
        }
        Ok(parts
            .get(pointer)
            .and_then(|validator| refusal(validator, instance)))
    }

    /// Whether the sub-schema at `pointer` accepts `instance`, with no reason
    /// built: for asking about more instances than a message could list.
    ///
    /// # Errors
    ///
    /// As [`refusal_at`](Self::refusal_at).
    pub fn accepts_at(&self, pointer: &str, instance: &Value) -> Result<bool, String> {
        let mut parts = self.parts.borrow_mut();
        if !parts.contains_key(pointer) {
            let validator = self.part(pointer)?;
            parts.insert(pointer.to_owned(), validator);
        }
        Ok(parts
            .get(pointer)
            .is_some_and(|validator| validator.is_valid(instance)))
    }

    fn part(&self, pointer: &str) -> Result<Validator, String> {
        let node = self
            .document
            .pointer(pointer)
            .ok_or_else(|| format!("no schema node at `{pointer}`"))?;
        let standalone = json!({
            "$schema": DRAFT_07,
            "definitions": self.document.get("definitions").cloned().unwrap_or_else(|| json!({})),
            "allOf": [node],
        });
        jsonschema::draft7::new(&standalone)
            .map_err(|error| format!("the sub-schema at `{pointer}` does not compile: {error}"))
    }

    /// Every `$ref` that names no node of this document, with the pointer of
    /// the node holding it.
    #[must_use]
    pub fn unresolved_references(&self) -> Vec<String> {
        let mut unresolved = Vec::new();
        collect_unresolved(&self.document, &self.document, "", &mut unresolved);
        unresolved
    }

    /// The pointer of every sub-schema, the root's (`""`) included.
    #[must_use]
    pub fn subschemas(&self) -> Vec<String> {
        let mut found = Vec::new();
        collect_subschemas(&self.document, String::new(), &mut found);
        found
    }

    /// Every `pattern` written with a class shorthand, as `pointer: pattern`.
    /// Regular expression engines disagree on what `\s`, `\d`, `\w` and
    /// `\b` take (ECMAScript's `\s` holds a byte order mark, Rust's `\d`
    /// every script's digits), so a pattern an editor and a validator must
    /// read alike writes its classes out.
    #[must_use]
    pub fn shorthand_patterns(&self) -> Vec<String> {
        let shorthand = |pattern: &str| {
            let escaped = pattern
                .split("\\\\")
                .flat_map(|part| part.split('\\').skip(1));
            escaped
                .filter_map(|after| after.chars().next())
                .any(|escape| "sSdDwWbB".contains(escape))
        };
        self.subschemas()
            .into_iter()
            .filter_map(|pointer| {
                let pattern = self.document.pointer(&pointer)?.get("pattern")?.as_str()?;
                shorthand(pattern).then(|| format!("`{pointer}`: {pattern}"))
            })
            .collect()
    }

    /// Every `default` and every `examples` entry the sub-schema it sits in
    /// refuses, as `pointer: reason`.
    #[must_use]
    pub fn refused_annotations(&self) -> Vec<String> {
        let mut refused = Vec::new();
        for pointer in self.subschemas() {
            let Some(node) = self.document.pointer(&pointer) else {
                continue;
            };
            let examples = node
                .get("examples")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|example| ("example", example));
            let annotations = node
                .get("default")
                .map(|default| ("default", default))
                .into_iter()
                .chain(examples);
            for (keyword, value) in annotations {
                match self.refusal_at(&pointer, value) {
                    Ok(None) => {}
                    Ok(Some(reason)) => {
                        refused.push(format!("`{pointer}` {keyword} {value}: {reason}"));
                    }
                    Err(error) => refused.push(error),
                }
            }
        }
        refused
    }
}

fn refusal(validator: &Validator, instance: &Value) -> Option<String> {
    let reasons: Vec<String> = validator
        .iter_errors(instance)
        .map(|error| format!("{} at `{}`", error, error.instance_path()))
        .collect();
    (!reasons.is_empty()).then(|| reasons.join("; "))
}

fn collect_unresolved(root: &Value, node: &Value, pointer: &str, unresolved: &mut Vec<String>) {
    match node {
        Value::Object(object) => {
            if let Some(Value::String(reference)) = object.get("$ref") {
                let resolves = reference
                    .strip_prefix('#')
                    .is_some_and(|target| root.pointer(target).is_some());
                if !resolves {
                    unresolved.push(format!("`{reference}` at `{pointer}`"));
                }
            }
            for (key, child) in object {
                collect_unresolved(root, child, &child_pointer(pointer, key), unresolved);
            }
        }
        Value::Array(items) => {
            for (position, item) in items.iter().enumerate() {
                let position = position.to_string();
                collect_unresolved(root, item, &child_pointer(pointer, &position), unresolved);
            }
        }
        _ => {}
    }
}

fn collect_subschemas(node: &Value, pointer: String, found: &mut Vec<String>) {
    let Some(object) = node.as_object() else {
        return;
    };
    for keyword in NAMED_SUBSCHEMAS {
        let named = object.get(*keyword).and_then(Value::as_object);
        for (name, child) in named.into_iter().flatten() {
            let under = child_pointer(&pointer, keyword);
            collect_subschemas(child, child_pointer(&under, name), found);
        }
    }
    for keyword in SINGLE_SUBSCHEMAS {
        if let Some(child) = object.get(*keyword) {
            collect_subschemas(child, child_pointer(&pointer, keyword), found);
        }
    }
    for keyword in LISTED_SUBSCHEMAS {
        let listed = object.get(*keyword).and_then(Value::as_array);
        for (position, child) in listed.into_iter().flatten().enumerate() {
            let under = child_pointer(&pointer, keyword);
            collect_subschemas(child, child_pointer(&under, &position.to_string()), found);
        }
    }
    match object.get("items") {
        Some(Value::Array(tuple)) => {
            for (position, child) in tuple.iter().enumerate() {
                let under = child_pointer(&pointer, "items");
                collect_subschemas(child, child_pointer(&under, &position.to_string()), found);
            }
        }
        Some(child) => collect_subschemas(child, child_pointer(&pointer, "items"), found),
        None => {}
    }
    found.push(pointer);
}

/// The JSON pointer of the member `key` under `pointer`.
#[must_use]
pub fn child_pointer(pointer: &str, key: &str) -> String {
    format!("{pointer}/{}", key.replace('~', "~0").replace('/', "~1"))
}

#[cfg(test)]
mod shorthand_tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_class_shorthand_is_found_and_an_escaped_backslash_is_not_one() {
        let schema = Schema::draft07(json!({
            "$schema": DRAFT_07,
            "properties": {
                "spaced": { "pattern": r"^\s*a$" },
                "digits": { "pattern": r"^[0-9]+\.[0-9]+$" },
                "backslash": { "pattern": r"^\\d$" },
            },
        }))
        .unwrap_or_else(|error| panic!("{error}"));

        let found = schema.shorthand_patterns();

        assert_eq!(found, [r"`/properties/spaced`: ^\s*a$"]);
    }
}
