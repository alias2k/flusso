//! Mutations of accepted documents, generated from the schema itself.
//!
//! A document is walked beside the schema: every object and list the schema
//! describes is a [`Site`]. At each site the walk adds an unknown key, adds
//! each key the schema knows and the document leaves out, removes each key
//! present, and replaces each value: with one of every other type, with names
//! no identifier rule takes, with numbers at and past each bound the schema
//! states and each integer width, with every token another enumeration of the
//! schema holds, with blank strings of each kind of whitespace, and with other
//! spellings of itself. A table under the root is also rewritten as the list
//! of its values, in the order the loader reads its keys: serde reads a struct
//! from a list field by field. A list is also shortened, lengthened by a copy of its
//! first item and by that item in capitals, and its first
//! item replaced with a list and with a null. [`Extras`] adds what a schema
//! cannot say of itself: the keys a loader reads that the schema leaves out,
//! and the values a loader's own enumerations hold. The mutations are a
//! complete enumeration, not a sample:
//! every mutation of every document is produced, a new option is mutated as
//! soon as one accepted document sets it, and [`Mutations::uncovered`] lists
//! the options none sets.
//!
//! ```
//! use schema_check::{Base, Mutations, Schema, Walk};
//! use serde_json::json;
//!
//! let schema = Schema::draft07(json!({
//!     "$schema": "http://json-schema.org/draft-07/schema#",
//!     "type": "object",
//!     "properties": { "size": { "type": "integer", "maximum": 8 } },
//! }))?;
//! let walk = Walk::new(&schema, |_| None);
//! let bases = [Base { origin: "an example".to_owned(), instance: json!({ "size": 3 }) }];
//!
//! let mutations = Mutations::of(&walk, &bases);
//!
//! let ids: Vec<String> = mutations.cases().map(|case| case.id).collect();
//! assert!(ids.contains(&"(root) remove:size".to_owned()));
//! assert!(ids.contains(&"(root) set:size=number:9".to_owned()));
//! # Ok::<(), String>(())
//! ```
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
const CONDITION_KEYWORDS: &[&str] = &["if", "then", "else", "not", "propertyNames", "dependencies"];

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

impl Site {
    /// How a [`Case::id`] names the site: `<schema pointer>[<context>]`.
    #[must_use]
    pub fn label(&self) -> String {
        let context = self
            .context
            .as_ref()
            .map(|context| format!("[{context}]"))
            .unwrap_or_default();
        let schema = match self.schema.as_str() {
            "" => ROOT,
            pointer => pointer,
        };
        format!("{schema}{context}")
    }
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
    ///
    /// # Panics
    ///
    /// When an alternative of the schema does not compile on its own: a site
    /// it describes would go unmutated with nothing said.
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
                let accepts = every_member
                    || self
                        .schema
                        .refusal_at(&member, instance)
                        .unwrap_or_else(|error| panic!("{error}"))
                        .is_none();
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

/// What a walk mutates beyond what every format can write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Nulls {
    /// The format has a null (YAML): every value is also replaced with it.
    Written,
    /// The format has none (TOML).
    Absent,
}

/// What a loader knows and the schema may not say.
#[derive(Debug, Clone, Default)]
pub struct Extras {
    /// The keys the loader reads at a site, by [`Site::label`], in the order
    /// it reads them. Each one the schema leaves out is added there, as a
    /// string and as a null, and a table rewritten as a list holds its values
    /// in this order.
    pub keys: BTreeMap<String, Vec<String>>,
    /// Named values written wherever the schema enumerates a value, beside
    /// the schema's own tokens.
    pub values: Vec<(String, Value)>,
}

/// The mutations of a set of accepted documents.
#[derive(Debug)]
pub struct Mutations<'a> {
    walk: &'a Walk<'a>,
    sited: Vec<(&'a Base, Vec<Site>)>,
    /// The first value an accepted document gives each `(schema pointer, key)`.
    samples: BTreeMap<(String, String), Value>,
    /// Every string an `enum` or a `const` of the schema holds.
    tokens: BTreeSet<String>,
    nulls: Nulls,
    extras: Extras,
}

impl<'a> Mutations<'a> {
    /// Every mutation of `bases` a format without a null can write.
    #[must_use]
    pub fn of(walk: &'a Walk<'a>, bases: &'a [Base]) -> Self {
        Self::new(walk, bases, Nulls::Absent)
    }

    /// Every mutation of `bases`, each value and list item also replaced with
    /// a null.
    #[must_use]
    pub fn with_nulls(walk: &'a Walk<'a>, bases: &'a [Base]) -> Self {
        Self::new(walk, bases, Nulls::Written)
    }

    fn new(walk: &'a Walk<'a>, bases: &'a [Base], nulls: Nulls) -> Self {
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
        let mut tokens = BTreeSet::new();
        collect_tokens(walk.schema.document(), &mut tokens);
        Self {
            walk,
            sited,
            samples,
            tokens,
            nulls,
            extras: Extras::default(),
        }
    }

    /// The keys `flusso` reads at each site, by [`Site::label`], in the order
    /// its refusal of an unknown key there lists them. A site whose refusal
    /// lists none (a table of the user's own keys, a loader that tries several
    /// shapes) has no entry.
    #[must_use]
    pub fn keys_read_by(
        &self,
        flusso: &dyn Fn(&Value) -> Result<(), String>,
    ) -> BTreeMap<String, Vec<String>> {
        let mut read: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (base, sites) in &self.sited {
            for site in sites {
                let mut instance = base.instance.clone();
                let Some(target) = instance.pointer_mut(&site.instance) else {
                    continue;
                };
                if !target.is_object() {
                    continue;
                }
                insert(target, UNKNOWN_KEY, json!(UNKNOWN_TOKEN));
                let listed = flusso(&instance)
                    .err()
                    .and_then(|refusal| keys_read(&refusal));
                let known = read.entry(site.label()).or_default();
                for key in listed.into_iter().flatten() {
                    if !known.contains(&key) {
                        known.push(key);
                    }
                }
            }
        }
        read.retain(|_, keys| !keys.is_empty());
        read
    }

    /// These mutations, and those `extras` adds.
    #[must_use]
    pub fn also_trying(mut self, extras: Extras) -> Self {
        self.extras = extras;
        self
    }

    /// Every mutated document, one accepted document after another.
    pub fn cases(&self) -> impl Iterator<Item = Case> + '_ {
        self.sited.iter().flat_map(move |(base, sites)| {
            sites.iter().flat_map(move |site| {
                let prefix = site.label();
                self.mutations_at(base, site)
                    .into_iter()
                    .map(move |(mutation, instance)| Case {
                        id: format!("{prefix} {mutation}"),
                        origin: base.origin.clone(),
                        instance,
                    })
            })
        })
    }

    /// Every property the schema declares on a site and no accepted document
    /// sets, as `<schema pointer>: <key>`: an option no mutation reached.
    #[must_use]
    pub fn uncovered(&self) -> Vec<String> {
        let schema = self.walk.schema;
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
                if !self.samples.contains_key(&(pointer.clone(), key.clone())) {
                    uncovered.push(format!("{pointer}: {key}"));
                }
            }
        }
        uncovered
    }

    /// Every mutation of `base` at `site`, as `(mutation, mutated document)`.
    fn mutations_at(&self, base: &Base, site: &Site) -> Vec<(String, Value)> {
        let Some(node) = base.instance.pointer(&site.instance) else {
            return Vec::new();
        };
        let schema = self.walk.schema.document();
        let site_schema = schema.pointer(&site.schema);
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
                let declared = site_schema
                    .and_then(|node| node.get("properties"))
                    .and_then(Value::as_object);
                mutate("add:?".to_owned(), &|target| {
                    insert(target, UNKNOWN_KEY, json!(UNKNOWN_TOKEN));
                });
                for key in declared.into_iter().flat_map(Map::keys) {
                    let sample = self.samples.get(&(site.schema.clone(), key.clone()));
                    if object.contains_key(key) {
                        continue;
                    }
                    match sample {
                        Some(sample) => mutate(format!("add:{key}"), &|target| {
                            insert(target, key, sample.clone());
                        }),
                        None => mutate(format!("add:{key}=string"), &|target| {
                            insert(target, key, json!(UNKNOWN_TOKEN));
                        }),
                    }
                    if self.nulls == Nulls::Written {
                        mutate(format!("add:{key}=null"), &|target| {
                            insert(target, key, Value::Null);
                        });
                    }
                }
                let read_by_loader = self.extras.keys.get(&site.label());
                let as_list = values_in_order(object, read_by_loader.map(Vec::as_slice));
                // The root of a file is a table in every format a config is
                // written in, so only the tables under it have a list form.
                if !site.instance.is_empty() && !as_list.is_empty() {
                    mutate("as:list".to_owned(), &|target| {
                        *target = Value::Array(as_list.clone());
                    });
                }
                let undeclared = read_by_loader.into_iter().flatten().filter(|key| {
                    !object.contains_key(*key)
                        && !declared.is_some_and(|declared| declared.contains_key(*key))
                });
                for key in undeclared {
                    mutate(format!("add:{key}=string"), &|target| {
                        insert(target, key, json!(UNKNOWN_TOKEN));
                    });
                    if self.nulls == Nulls::Written {
                        mutate(format!("add:{key}=null"), &|target| {
                            insert(target, key, Value::Null);
                        });
                    }
                }
                for (key, value) in object {
                    // A key the schema does not name is the user's own (a
                    // sink's name, an index setting), so its mutations share
                    // one label.
                    let is_declared = declared.is_some_and(|declared| declared.contains_key(key));
                    let label = if is_declared { key.as_str() } else { "*" };
                    for (name, renamed) in key_respellings(key).filter(|_| !is_declared) {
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
                    let described = site_schema
                        .and_then(|node| member_schema(node, &site.schema, key))
                        .map(|member| self.described(&member))
                        .unwrap_or_default();
                    for (name, replacement) in self.replacements(value, &described) {
                        mutate(format!("set:{label}={name}"), &|target| {
                            insert(target, key, replacement.clone());
                        });
                    }
                    let reshaped = resizings(value)
                        .into_iter()
                        .chain(self.first_item_replacements(value));
                    for (name, reshaped) in reshaped {
                        mutate(format!("{name}:{label}"), &|target| {
                            insert(target, key, reshaped.clone());
                        });
                    }
                }
            }
            Value::Array(items) => {
                let described = self.described(&child_pointer(&site.schema, "items"));
                for (position, item) in items.iter().enumerate() {
                    for (name, replacement) in self.replacements(item, &described) {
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

    /// A list with its first item wrapped in a list, and with a null in its
    /// place where the format has one: the items a rule on a list's members
    /// turns on, whether or not the schema describes them.
    fn first_item_replacements(&self, current: &Value) -> Vec<(&'static str, Value)> {
        let Some((first, rest)) = current.as_array().and_then(|items| items.split_first()) else {
            return Vec::new();
        };
        let with_first =
            |first: Value| Value::Array([first].into_iter().chain(rest.iter().cloned()).collect());
        let mut replaced = vec![("nest", with_first(json!([first])))];
        if self.nulls == Nulls::Written && !first.is_null() {
            replaced.push(("void", with_first(Value::Null)));
        }
        replaced
    }

    /// What a value is replaced with: one value of each JSON type, an unknown
    /// token, names no identifier rule takes, the numbers `described` puts a
    /// bound at, the tokens of the schema's other enumerations, and other
    /// spellings of the value itself. `current` is left out.
    fn replacements(&self, current: &Value, described: &Described) -> Vec<(String, Value)> {
        let mut replacements: Vec<(String, Value)> = [
            ("boolean", json!(true)),
            ("integer", json!(12345)),
            ("string", json!(UNKNOWN_TOKEN)),
            ("list", json!([])),
            ("table", json!({})),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value))
        .collect();
        if self.nulls == Nulls::Written {
            replacements.push(("null".to_owned(), Value::Null));
        }
        match current {
            Value::String(text) => {
                let spellings = value_respellings(text).map(|(name, text)| (name, json!(text)));
                replacements.extend(spellings.map(|(name, value)| (name.to_owned(), value)));
                if described.enumerated {
                    let tokens = self
                        .tokens
                        .iter()
                        .map(|token| (format!("token:{token}"), json!(token)));
                    replacements.extend(tokens);
                    replacements.extend(self.extras.values.iter().cloned());
                }
            }
            Value::Number(number) => {
                let whole = number
                    .as_i64()
                    .map(|whole| ("whole".to_owned(), json!(whole as f64)));
                replacements.extend(whole);
                replacements.push(("fraction".to_owned(), json!(1.5)));
                let numbers = [0, -1].into_iter().chain(INTEGER_WIDTHS.iter().copied());
                let numbers: BTreeSet<i64> =
                    numbers.chain(described.bounds.iter().copied()).collect();
                replacements.extend(
                    numbers
                        .into_iter()
                        .map(|number| (format!("number:{number}"), json!(number))),
                );
            }
            _ => {}
        }
        replacements.retain(|(_, replacement)| replacement != current);
        replacements
    }

    /// What the sub-schema at `pointer` says of a value, through the
    /// references and combinators it is written in.
    fn described(&self, pointer: &str) -> Described {
        let mut described = Described::default();
        self.describe(pointer, DESCRIBED_DEPTH, &mut described);
        described
    }

    fn describe(&self, pointer: &str, depth: usize, described: &mut Described) {
        let Some(node) = self.walk.schema.document().pointer(pointer) else {
            return;
        };
        if depth == 0 {
            return;
        }
        if let Some(target) = node.get("$ref").and_then(Value::as_str) {
            self.describe(target.trim_start_matches('#'), depth - 1, described);
        }
        described.enumerated |= node.get("enum").is_some() || node.get("const").is_some();
        for (keyword, outside) in BOUND_KEYWORDS {
            if let Some(bound) = node.get(*keyword).and_then(Value::as_i64) {
                described.bounds.insert(bound);
                described.bounds.insert(bound.saturating_add(*outside));
            }
        }
        for keyword in ["allOf", "anyOf", "oneOf"] {
            let members = node.get(keyword).and_then(Value::as_array);
            for position in 0..members.map_or(0, Vec::len) {
                let member = child_pointer(&child_pointer(pointer, keyword), &position.to_string());
                self.describe(&member, depth - 1, described);
            }
        }
    }
}

/// How deep [`Mutations::describe`] follows references: past any chain a
/// value's schema is written in, and an end to a schema that refers to itself.
const DESCRIBED_DEPTH: usize = 8;

/// The keywords that put a bound on a number, each with the step that leaves
/// the range it bounds.
const BOUND_KEYWORDS: &[(&str, i64)] = &[
    ("minimum", -1),
    ("exclusiveMinimum", 1),
    ("maximum", 1),
    ("exclusiveMaximum", -1),
];

/// The largest value of each unsigned integer width a loader reads into, and
/// the first one past it. The widest is `i64`'s, the most TOML holds.
const INTEGER_WIDTHS: &[i64] = &[
    255,
    256,
    65_535,
    65_536,
    4_294_967_295,
    4_294_967_296,
    i64::MAX,
];

/// What a sub-schema says of the value it describes.
#[derive(Debug, Default)]
struct Described {
    /// Each bound it states, and the first number past it.
    bounds: BTreeSet<i64>,
    /// Whether it names the tokens the value may be.
    enumerated: bool,
}

/// Every string an `enum` or a `const` anywhere under `node` holds.
fn collect_tokens(node: &Value, tokens: &mut BTreeSet<String>) {
    match node {
        Value::Object(object) => {
            let listed = object.get("enum").and_then(Value::as_array);
            let named = listed.into_iter().flatten().chain(object.get("const"));
            tokens.extend(named.filter_map(Value::as_str).map(str::to_owned));
            for child in object.values() {
                collect_tokens(child, tokens);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_tokens(item, tokens);
            }
        }
        _ => {}
    }
}

fn insert(target: &mut Value, key: &str, value: Value) {
    if let Some(object) = target.as_object_mut() {
        object.insert(key.to_owned(), value);
    }
}

/// A list one item shorter, one item longer (the added item a copy of its
/// first) and one longer by its first item in capitals: the lengths a rule on
/// a list's size or on repeated items turns on.
fn resizings(current: &Value) -> Vec<(&'static str, Value)> {
    let Some(items) = current.as_array().filter(|items| !items.is_empty()) else {
        return Vec::new();
    };
    let shorter = items.iter().skip(1).cloned().collect();
    let longer = items.iter().chain(items.first()).cloned().collect();
    let mut resized = vec![
        ("shorten", Value::Array(shorter)),
        ("lengthen", Value::Array(longer)),
    ];
    let respelled = items.first().map(in_capitals);
    if let Some(respelled) = respelled.filter(|respelled| Some(respelled) != items.first()) {
        let echoed = items.iter().cloned().chain([respelled]).collect();
        resized.push(("echo", Value::Array(echoed)));
    }
    resized
}

/// `value` with every string under it in capitals: an item a loader that
/// lowercases names reads as a copy, and a rule on repeated items does not.
fn in_capitals(value: &Value) -> Value {
    match value {
        Value::String(text) => json!(text.to_uppercase()),
        Value::Array(items) => items.iter().map(in_capitals).collect(),
        Value::Object(members) => members
            .iter()
            .map(|(key, value)| (key.clone(), in_capitals(value)))
            .collect::<Map<String, Value>>()
            .into(),
        other => other.clone(),
    }
}

/// Spaces a loader that trims by Unicode's rule removes and a regular
/// expression engine's `\s` may not know: an ideographic space and a next-line
/// control.
const WIDE_PADDING: (&str, &str) = ("\u{3000}", "\u{85}");

/// Other spellings of a name a loader that trims and lowercases reads as the
/// same name.
fn same_name_spellings(text: &str) -> [(&'static str, String); 3] {
    let (before, after) = WIDE_PADDING;
    [
        ("upper", text.to_uppercase()),
        ("padded", format!(" {text} ")),
        ("wide", format!("{before}{text}{after}")),
    ]
}

/// Names no identifier rule takes: a qualified one, one with a character
/// outside the set, one starting with a digit, one with a space inside, and
/// one a character too long.
fn not_identifiers() -> [(&'static str, String); 5] {
    [
        ("dotted", "zz.wrong".to_owned()),
        ("dollar", "zz$wrong".to_owned()),
        ("digit", "1zz".to_owned()),
        ("spaced", "zz wrong".to_owned()),
        ("long", "z".repeat(64)),
    ]
}

/// What a key the schema does not name is renamed to: other spellings of
/// itself, names no identifier rule takes, an empty key and a dotted one with
/// an empty segment.
fn key_respellings(key: &str) -> impl Iterator<Item = (&'static str, String)> {
    same_name_spellings(key)
        .into_iter()
        .chain(not_identifiers())
        .chain([("empty", String::new()), ("hollow", "zz..wrong".to_owned())])
}

/// Strings a loader that trims reads as empty, one of each kind of
/// whitespace, and the one Rust's `trim` keeps although other engines call it
/// a space: a byte order mark.
const BLANKS: [(&str, &str); 5] = [
    ("blank", " "),
    ("blank:tab", "\t"),
    ("blank:next_line", "\u{85}"),
    ("blank:wide", "\u{3000}"),
    ("blank:mark", "\u{feff}"),
];

/// Strings holding a character a rule on free text may single out: each line
/// break and the arrow a mapping is written with.
const BROKEN: [(&str, &str); 3] = [
    ("return", "zz\rwrong"),
    ("newline", "zz\nwrong"),
    ("arrow", "zz=>wrong"),
];

/// What a string value is replaced with, beside a value of another type.
fn value_respellings(text: &str) -> impl Iterator<Item = (&'static str, String)> {
    let fixed = BLANKS.into_iter().chain(BROKEN);
    same_name_spellings(text)
        .into_iter()
        .chain(not_identifiers())
        .chain([("empty", String::new())])
        .chain(fixed.map(|(name, text)| (name, text.to_owned())))
}

/// The values of `table` as a loader reading a list field by field takes
/// them: in the order of `read`, up to the first key the table leaves out.
/// Where that order is not known, or names none of the table's keys first,
/// the table's keys in sorted order stand in.
fn values_in_order(table: &Map<String, Value>, read: Option<&[String]>) -> Vec<Value> {
    let read: Vec<Value> = read
        .into_iter()
        .flatten()
        .map_while(|key| table.get(key))
        .cloned()
        .collect();
    if read.is_empty() {
        // Sorted, so the list is the same whether or not this build's JSON
        // maps keep the order a document was written in.
        let sorted: BTreeMap<&String, &Value> = table.iter().collect();
        return sorted.into_values().cloned().collect();
    }
    read
}

/// The keys a loader's refusal of [`UNKNOWN_KEY`] says it reads at that
/// level, in the order it lists them, when the refusal lists them as serde
/// does: `` unknown field `x`, expected one of `a`, `b` ``.
#[must_use]
pub fn keys_read(refusal: &str) -> Option<Vec<String>> {
    let (_, listed) = refusal.split_once(&format!("`{UNKNOWN_KEY}`, expected "))?;
    let listed = listed.lines().next().unwrap_or_default();
    let names = listed.split('`').skip(1).step_by(2);
    Some(names.map(str::to_owned).collect())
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

        let mutations = Mutations::of(&walk, &bases);

        let ids: BTreeSet<String> = mutations.cases().map(|case| case.id).collect();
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
            mutations.uncovered(),
            [
                "/definitions/a: size",
                "/definitions/named: name",
                ": names"
            ]
        );
    }

    #[test]
    fn a_table_under_the_root_is_rewritten_as_the_list_the_loader_reads_field_by_field() {
        let schema = schema();
        let walk = Walk::new(&schema, kind);
        let bases = [Base {
            origin: "one".to_owned(),
            instance: json!({ "port": { "type": "a", "size": 3 }, "names": [{ "name": "x" }] }),
        }];
        let read = ["size".to_owned(), "type".to_owned()];
        let extras = Extras {
            keys: BTreeMap::from([("/definitions/a[a]".to_owned(), read.to_vec())]),
            values: Vec::new(),
        };

        let mutations = Mutations::of(&walk, &bases).also_trying(extras);

        let as_lists: BTreeMap<String, Value> = mutations
            .cases()
            .filter(|case| case.id.ends_with(" as:list"))
            .map(|case| (case.id, case.instance))
            .collect();
        assert_eq!(
            as_lists.into_iter().collect::<Vec<_>>(),
            [
                (
                    "/definitions/a[a] as:list".to_owned(),
                    json!({ "port": [3, "a"], "names": [{ "name": "x" }] })
                ),
                (
                    "/definitions/named as:list".to_owned(),
                    json!({ "port": { "type": "a", "size": 3 }, "names": [["x"]] })
                ),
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

        let mutations = Mutations::of(&walk, &bases);

        let added = mutations
            .cases()
            .find(|case| case.id == "/definitions/a[a] add:size")
            .unwrap_or_else(|| panic!("no added key"));
        assert_eq!(added.origin, "unset");
        assert_eq!(
            added.instance,
            json!({ "port": { "type": "a", "size": 3 } })
        );
    }
}
